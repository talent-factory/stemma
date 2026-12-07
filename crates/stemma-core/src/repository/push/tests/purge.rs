//! Tests of the purge of `main` on a hub (ADR-014, ADR-025, STEMMA-310). The purge statement and
//! the ref update travel to the hub through [`MemoryTransport`], whose other side is the [`Hub`]
//! of the push tests: a bare repository that answers both requests through the accepting
//! operations of the core.

use std::time::{Duration, SystemTime};

use super::*;
use crate::protocol::held::StatementRefusal;
use crate::protocol::refusal::PurgeRefusal;
use crate::protocol::statement::Purge;
use crate::repository::{held_in, statements_of_open_pulls, ReadAccess};

/// The reason of the purges of these tests.
const REASON: &str = "a key of the payment provider was committed";

/// A hub whose `main` went from the root through one merge `M`, and the clone that merged it.
struct Purging {
    m: Merging,
    /// The merge, the tip of `main` that the purge removes.
    merged: CommitId,
}

impl Purging {
    fn new() -> Self {
        let mut m = Merging::new();
        m.approve(true);
        let merged = m.merge().unwrap().commit;
        assert_eq!(m.f.hub().branch("main"), Some(merged));
        Self { m, merged }
    }

    fn f(&mut self) -> &mut Fixture {
        &mut self.m.f
    }

    fn hub(&self) -> &Hub {
        self.m.f.hub()
    }

    fn root(&self) -> CommitId {
        self.m.root
    }

    /// A purge statement of `main` from its tip to `new`, signed by `signer`.
    fn statement(&self, new: CommitId, signer: &Seeded) -> Statement {
        let purge = Purge::try_new(Some(repository_id()), self.merged, new, REASON).unwrap();
        Statement::sign(Body::Purge(purge), signer).unwrap()
    }

    /// Submits a statement through the transport.
    fn submit(&mut self, statement: &Statement) -> Result<HeldStatement, ErrorMessage> {
        let encoded = statement.encode();
        match self
            .f()
            .wire
            .submit_statement(&mut encoded.as_slice())
            .unwrap()
        {
            Answer::Message(body) => Ok(HeldStatement::parse(&read_all(body)).unwrap()),
            Answer::Error(body) => Err(ErrorMessage::parse(&read_all(body)).unwrap()),
        }
    }

    /// Sends the moves as one ref update of `signer` through the transport.
    fn send(&mut self, moves: Vec<Move>, signer: &Seeded) -> Result<RecordEntry, ErrorMessage> {
        let update = RefUpdatePayload::try_new(address(), repository_id(), moves, signer.public())
            .unwrap()
            .sign(signer)
            .unwrap();
        let encoded = update.encode();
        match self.f().wire.ref_update(&mut encoded.as_slice()).unwrap() {
            Answer::Message(body) => Ok(RecordEntry::parse(&read_all(body)).unwrap()),
            Answer::Error(body) => Err(ErrorMessage::parse(&read_all(body)).unwrap()),
        }
    }

    /// The move of `main` to `new` with the evidence.
    fn main_to(&self, new: CommitId, evidence: Option<StatementHash>) -> Move {
        self.hub().move_of("heads/main", new, evidence)
    }

    /// Stores a commit of the clone on the hub as an upload does, without a reference.
    fn upload(&mut self, commit: CommitId) {
        let stream = {
            let tips = [commit].into_iter().collect();
            let had = [self.root()].into_iter().collect();
            let mut upload = self.m.f.clone.upload_of(&tips, &had).unwrap();
            upload.next_piece(PIECE_BYTES).unwrap().unwrap().bytes
        };
        self.hub()
            .repository
            .receive_objects(stream.as_slice(), Bounds::default())
            .unwrap();
    }

    /// A commit on the root with `register` in the place of the register of these tests,
    /// stored on the hub.
    fn rewritten(&mut self, register: &str) -> CommitId {
        let files = self
            .m
            .f
            .files_with(register, &[("docs/rewritten.md", "clean\n")]);
        let commit = self.m.f.commit("daniel", &files, vec![self.root()]);
        self.upload(commit);
        commit
    }
}

fn read_all(mut body: crate::transport::Body<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes).unwrap();
    bytes
}

/// The reason for which the hub refused `heads/main`.
fn refusal_of_main(answer: Result<RecordEntry, ErrorMessage>) -> RefusalReason {
    match answer {
        Err(ErrorMessage::Refused(Refused::References(refused))) => refused
            .reason_of(&name("heads/main"))
            .expect("`main` is refused")
            .clone(),
        other => panic!("{other:?}"),
    }
}

fn statement_refusal(answer: Result<HeldStatement, ErrorMessage>) -> StatementRefusal {
    match answer {
        Err(ErrorMessage::StatementRefused(refusal)) => refusal,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_owner_purges_main_past_the_gate_and_every_reader_sees_why() {
    let mut p = Purging::new();
    let root = p.root();
    let statement = p.statement(root, &daniel());

    let held = p.submit(&statement).unwrap();
    let receipt = p
        .send(vec![p.main_to(root, Some(statement.hash()))], &daniel())
        .unwrap();

    // `main` went back past the gate, and the entry names the purge as its evidence.
    assert_eq!(p.hub().branch("main"), Some(root));
    let [moved] = receipt.update().payload().moves() else {
        panic!("one move");
    };
    assert_eq!(moved.old_commit(), Some(p.merged));
    assert_eq!(moved.evidence(), Some(statement.hash()));
    assert_eq!(receipt.actor(), &Identity::human("daniel").unwrap());
    assert!(
        receipt.policies().is_empty(),
        "the purge rests on no policy"
    );
    assert_eq!(p.hub().entries().last(), Some(&receipt));
    // The statement with its reason is held for every reader of the repository.
    let range = crate::protocol::held::Range::try_new(1, None).unwrap();
    let read = held_in(
        &mut *p.hub().statements.borrow_mut(),
        &range,
        ReadAccess::Granted,
    )
    .unwrap();
    assert!(read.contains(&held));
    let Body::Purge(purge) = held.statement().body() else {
        panic!("a purge");
    };
    assert_eq!(purge.reason(), REASON);
    // The old merge leaves the store with the removal of unreachable objects.
    let later = SystemTime::now() + Duration::from_secs(365 * 24 * 3600);
    p.hub()
        .repository
        .remove_unreachable_objects_at(&mut *p.hub().record.borrow_mut(), Duration::ZERO, later)
        .unwrap();
    assert_eq!(
        p.hub().repository.objects().get_commit(&p.merged).unwrap(),
        None
    );
    // The statement is bound to the old tip, so it does not move `main` a second time.
    let rewritten = p.rewritten(&register_of().encode());
    let error = p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    );
    assert!(
        matches!(
            refusal_of_main(error),
            RefusalReason::Purge(PurgeRefusal::Tips)
        ),
        "the old tip is gone"
    );
}

#[test]
fn a_purge_to_a_rewritten_history_is_accepted() {
    let mut p = Purging::new();
    let rewritten = p.rewritten(&register_of().encode());
    let statement = p.statement(rewritten, &daniel());
    p.submit(&statement).unwrap();

    p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    )
    .unwrap();

    assert_eq!(p.hub().branch("main"), Some(rewritten));
}

#[test]
fn an_agent_neither_submits_a_purge_nor_sends_one() {
    let mut p = Purging::new();
    let root = p.root();
    let own = p.statement(root, &bot());
    assert_eq!(
        statement_refusal(p.submit(&own)),
        StatementRefusal::NotOwner
    );

    // Nor with the statement of an owner.
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();
    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &bot());

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::NotOwner)
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

#[test]
fn a_human_who_is_no_owner_neither_submits_a_purge_nor_sends_one() {
    let mut p = Purging::new();
    let root = p.root();
    let own = p.statement(root, &mia());
    assert_eq!(
        statement_refusal(p.submit(&own)),
        StatementRefusal::NotOwner
    );

    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();
    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &mia());

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::NotOwner)
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

#[test]
fn a_new_history_whose_register_lacks_the_owner_is_refused() {
    let mut p = Purging::new();
    // Ana owns the register of the new history, and Daniel is not in it.
    let register = Register::with_owner(Identity::human("ana").unwrap(), ana().public())
        .unwrap()
        .encode();
    let rewritten = p.rewritten(&register);
    let statement = p.statement(rewritten, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    );

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::OwnerMissing)
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

// The founding commit of a namespace (STEMMA-367).

#[test]
fn a_purge_of_a_namespace_repository_that_removes_the_namespace_policy_is_refused() {
    let mut p = Purging::new();
    // The root holds the register and the policy, and no namespace policy.
    p.hub().namespace_repository.set(true);
    let root = p.root();
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel());

    let reason =
        crate::protocol::Reason::try_new("the new tip holds no .stemma-namespace-policy").unwrap();
    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Unusable(reason))
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

#[test]
fn a_purge_of_a_namespace_repository_that_keeps_the_namespace_policy_is_accepted() {
    let mut p = Purging::new();
    p.hub().namespace_repository.set(true);
    let register = register_of().encode();
    let files = p.m.f.files_with(
        &register,
        &[(policy::NAMESPACE_FILE_NAME, "stemma-policy 1\n")],
    );
    let kept = p.m.f.commit("daniel", &files, vec![p.root()]);
    p.upload(kept);
    let statement = p.statement(kept, &daniel());
    p.submit(&statement).unwrap();

    p.send(vec![p.main_to(kept, Some(statement.hash()))], &daniel())
        .unwrap();

    assert_eq!(p.hub().branch("main"), Some(kept));
    assert_eq!(p.hub().repository.namespace().unwrap().commit(), kept);
}

#[test]
fn a_new_history_without_a_register_is_refused_as_unusable() {
    let mut p = Purging::new();
    let files = [
        (policy::FILE_NAME, POLICY),
        ("src/lib.rs", "pub fn one() {}\n"),
    ];
    let bare = p.m.f.commit("daniel", &files, vec![p.root()]);
    p.upload(bare);
    let statement = p.statement(bare, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(vec![p.main_to(bare, Some(statement.hash()))], &daniel());

    assert!(
        matches!(
            refusal_of_main(answer),
            RefusalReason::Purge(PurgeRefusal::Unusable(_))
        ),
        "a new tip without a register"
    );
}

#[test]
fn a_rewind_without_a_purge_statement_goes_through_the_gate_and_is_refused() {
    let mut p = Purging::new();
    let root = p.root();

    // No evidence at all.
    let answer = p.send(vec![p.main_to(root, None)], &daniel());
    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Verdict(GateRefusal::Parents)
    );
    // A purge statement that the hub does not hold.
    let statement = p.statement(root, &daniel());
    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel());
    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Verdict(GateRefusal::Parents)
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
    assert_eq!(p.hub().entries().len(), 3);
}

#[test]
fn a_statement_that_names_other_tips_than_the_move_is_refused() {
    let mut p = Purging::new();
    let root = p.root();
    let rewritten = p.rewritten(&register_of().encode());
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    );

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Tips)
    );
    // A statement for another old tip is refused when it is submitted.
    let other = Purge::try_new(Some(repository_id()), root, rewritten, REASON).unwrap();
    let other = Statement::sign(Body::Purge(other), &daniel()).unwrap();
    assert_eq!(
        statement_refusal(p.submit(&other)),
        StatementRefusal::Head(Some(p.merged))
    );
}

#[test]
fn a_tag_that_holds_the_old_history_is_deleted_first_or_in_the_same_update() {
    let mut p = Purging::new();
    let root = p.root();
    let merged = p.merged;
    p.f().push("tags/v1", merged).unwrap().unwrap();
    // A tag on the history that stays is no obstacle.
    p.f().push("tags/v0", root).unwrap().unwrap();
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel());
    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Tag(branch("v1")))
    );
    assert_eq!(p.hub().branch("main"), Some(merged));

    // Deleted in the same update, by the rule of `untag`.
    let untag = Move::try_new(
        name("tags/v1"),
        p.hub().chain().entry_of(&name("tags/v1")),
        Some(merged),
        None,
        None,
    )
    .unwrap();
    p.send(
        vec![p.main_to(root, Some(statement.hash())), untag],
        &daniel(),
    )
    .unwrap();
    assert_eq!(p.hub().branch("main"), Some(root));
    assert_eq!(
        p.hub().repository.refs().tags().unwrap(),
        [(branch("v0"), root)]
    );
}

#[test]
fn statements_about_removed_commits_no_longer_count() {
    let mut p = Purging::new();
    let root = p.root();
    let merged = p.merged;
    // Mia opens a pull request that declares to repair the merge that the purge removes.
    let register = register_of().encode();
    let files = p.m.f.files_with(&register, &[("docs/b.md", "b\n")]);
    let head = p.m.f.commit("mia", &files, vec![root]);
    p.m.f.set("fix", head);
    let target = PushTarget::new(name("heads/fix"), Some(head));
    p.f()
        .push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    let opening = Opening::try_new(
        Some(repository_id()),
        branch("fix"),
        head,
        vec![],
        Some(merged),
    )
    .unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    p.submit(&opening).unwrap();
    let held_before = |p: &Purging| {
        let range = crate::protocol::held::Range::try_new(1, None).unwrap();
        held_in(
            &mut *p.hub().statements.borrow_mut(),
            &range,
            ReadAccess::Granted,
        )
        .unwrap()
    };
    let open = |p: &Purging| {
        statements_of_open_pulls(
            &held_before(p),
            &p.hub().entries(),
            &register_of(),
            p.hub().repository.objects(),
        )
        .iter()
        .any(|held| held.hash() == opening.hash())
    };
    assert!(open(&p));

    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();
    p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel())
        .unwrap();

    // The opening names the removed merge, so its pull request is no longer known: an approval
    // of it is refused, and a fetch does not bring it.
    assert!(!open(&p));
    let approval = Approval::new(Some(repository_id()), opening.hash(), head);
    let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();
    assert_eq!(
        statement_refusal(p.submit(&approval)),
        StatementRefusal::NoPull
    );
    // The hub keeps to it after the removal of unreachable objects took the merge from its
    // store: what no reference reaches and the store no longer holds was removed. The selection
    // of a fetch reads the store of a clone, which may lack any commit, so there an absent
    // commit proves nothing and the opening is selected again; what a clone does with it is open.
    remove_unreachable(&p);
    assert!(open(&p));
    assert_eq!(
        statement_refusal(p.submit(&approval)),
        StatementRefusal::NoPull
    );
    // A new opening of the same branch is possible again.
    let again = Opening::try_new(Some(repository_id()), branch("fix"), head, vec![], None).unwrap();
    let again = Statement::sign(Body::Opening(again), &mia()).unwrap();
    p.submit(&again).unwrap();
}

/// Removes the objects that nothing reaches, at a time long after the grace period.
fn remove_unreachable(p: &Purging) {
    let later = SystemTime::now() + Duration::from_secs(365 * 24 * 3600);
    p.hub()
        .repository
        .remove_unreachable_objects_at(&mut *p.hub().record.borrow_mut(), Duration::ZERO, later)
        .unwrap();
}

/// The register of these tests without Mia.
fn register_without_mia() -> Register {
    let mut register =
        Register::with_owner(Identity::human("daniel").unwrap(), daniel().public()).unwrap();
    register
        .add_human(
            Identity::human("ana").unwrap(),
            Role::Member,
            ana().public(),
        )
        .unwrap();
    let sponsor = Identity::human("daniel").unwrap();
    let payload = register::sponsorship_payload(&agent("bot"), Role::Member, &sponsor);
    let cosign = signature::sign(&daniel(), PayloadKind::Sponsorship, &payload).unwrap();
    register
        .add_agent(agent("bot"), Role::Member, sponsor, bot().public(), cosign)
        .unwrap();
    register
}

#[test]
fn the_gate_judges_after_the_old_history_and_its_registers_left_the_store() {
    let mut p = Purging::new();
    let merged = p.merged;
    // After the merge Mia opens a pull request, which the hub holds by the register of `M`.
    let register = register_of().encode();
    let files = p.m.f.files_with(&register, &[("docs/c.md", "c\n")]);
    let head = p.m.f.commit("mia", &files, vec![p.root()]);
    p.m.f.set("later", head);
    let target = PushTarget::new(name("heads/later"), Some(head));
    p.f()
        .push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    let opening =
        Opening::try_new(Some(repository_id()), branch("later"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    let held = p.submit(&opening).unwrap();
    assert_eq!(held.register(), merged);
    // The new history holds no Mia, and the removal takes `M` and its register.
    let rewritten = p.rewritten(&register_without_mia().encode());
    let statement = p.statement(rewritten, &daniel());
    p.submit(&statement).unwrap();
    p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    )
    .unwrap();
    remove_unreachable(&p);
    assert_eq!(
        p.hub().repository.objects().get_commit(&merged).unwrap(),
        None
    );

    // A move of `main` with her opening is judged by the gate, which folds the statements, and
    // the hub does not fail for the register that the purge removed.
    let without = register_without_mia().encode();
    let files =
        p.m.f
            .files_with(&without, &[("docs/c.md", "not the merge\n")]);
    let child = p.m.f.commit("daniel", &files, vec![rewritten]);
    p.upload(child);
    let answer = p.send(vec![p.main_to(child, Some(opening.hash()))], &daniel());

    let reason = refusal_of_main(answer);
    assert!(
        matches!(reason, RefusalReason::Verdict(ref verdict) if *verdict != GateRefusal::Parents
            && *verdict != GateRefusal::NoPull),
        "{reason:?}"
    );
    // Her statement after the purge is judged as well, and a statement of another kind too.
    let approval = Approval::new(Some(repository_id()), opening.hash(), head);
    let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();
    p.submit(&approval).unwrap();
}

#[test]
fn a_tag_that_the_same_update_sets_on_the_old_history_is_refused() {
    let mut p = Purging::new();
    let root = p.root();
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();
    let tag = Move::try_new(name("tags/keep"), None, None, Some(p.merged), None).unwrap();

    let answer = p.send(
        vec![p.main_to(root, Some(statement.hash())), tag],
        &daniel(),
    );

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Tag(branch("keep")))
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

#[test]
fn a_purge_that_stopped_after_its_entry_keeps_its_new_tip_until_it_is_completed() {
    let mut p = Purging::new();
    let rewritten = p.rewritten(&register_of().encode());
    let statement = p.statement(rewritten, &daniel());
    p.submit(&statement).unwrap();
    p.send(
        vec![p.main_to(rewritten, Some(statement.hash()))],
        &daniel(),
    )
    .unwrap();
    // The entry is written and `main` did not move: the process ended in between.
    let repository = &p.hub().repository;
    let file = repository.metadata_dir().join("refs/heads/main");
    std::fs::write(&file, crate::refs::encode_branch(&p.merged)).unwrap();

    remove_unreachable(&p);

    // Nothing but the last entry names the new tip, and it stays for the completion.
    assert!(p
        .hub()
        .repository
        .objects()
        .get_commit(&rewritten)
        .unwrap()
        .is_some());
    let target = PushTarget::new(name("heads/other"), Some(p.root()));
    p.f()
        .push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    assert_eq!(p.hub().branch("main"), Some(rewritten));
}

/// The register of these tests, in which Ana is an owner beside Daniel.
fn register_with_ana_as_owner() -> Register {
    let mut register =
        Register::with_owner(Identity::human("daniel").unwrap(), daniel().public()).unwrap();
    register
        .add_human(Identity::human("ana").unwrap(), Role::Owner, ana().public())
        .unwrap();
    register
        .add_human(
            Identity::human("mia").unwrap(),
            Role::Member,
            mia().public(),
        )
        .unwrap();
    register
}

#[test]
fn an_owner_cannot_send_the_purge_statement_of_another_owner() {
    let mut p = Purging::new();
    // A first purge brings a register in which Ana is an owner as well.
    let rewritten = p.rewritten(&register_with_ana_as_owner().encode());
    let first = p.statement(rewritten, &daniel());
    p.submit(&first).unwrap();
    p.send(vec![p.main_to(rewritten, Some(first.hash()))], &daniel())
        .unwrap();
    // Daniel signs the next purge, and Ana sends it.
    let root = p.root();
    let purge = Purge::try_new(Some(repository_id()), rewritten, root, REASON).unwrap();
    let statement = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
    p.submit(&statement).unwrap();

    let answer = p.send(vec![p.main_to(root, Some(statement.hash()))], &ana());

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Signer)
    );
    assert_eq!(p.hub().branch("main"), Some(rewritten));
    // Daniel himself may send it.
    p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel())
        .unwrap();
    assert_eq!(p.hub().branch("main"), Some(root));
}

#[test]
fn a_purge_statement_counts_once_even_when_main_returns_to_its_old_tip() {
    let mut p = Purging::new();
    let root = p.root();
    let merged = p.merged;
    let first = p.statement(root, &daniel());
    p.submit(&first).unwrap();
    p.send(vec![p.main_to(root, Some(first.hash()))], &daniel())
        .unwrap();
    // A second purge brings `main` back to the merge, which the store still holds.
    let back = Purge::try_new(Some(repository_id()), root, merged, REASON).unwrap();
    let back = Statement::sign(Body::Purge(back), &daniel()).unwrap();
    p.submit(&back).unwrap();
    p.send(vec![p.main_to(merged, Some(back.hash()))], &daniel())
        .unwrap();
    assert_eq!(p.hub().branch("main"), Some(merged));

    // The first statement fits the move again, and a record entry named it already.
    let answer = p.send(vec![p.main_to(root, Some(first.hash()))], &daniel());

    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Used)
    );
    assert_eq!(p.hub().branch("main"), Some(merged));
}

#[test]
fn a_purge_to_a_commit_that_records_an_open_conflict_is_refused_as_unusable() {
    let mut p = Purging::new();
    let (conflicted, _) = crate::testutil::conflicted_commit(&p.hub().repository);
    let statement = p.statement(conflicted, &daniel());
    p.submit(&statement).unwrap();

    let answer = p.send(
        vec![p.main_to(conflicted, Some(statement.hash()))],
        &daniel(),
    );

    let reason = crate::protocol::Reason::try_new("the new tip records an open conflict").unwrap();
    assert_eq!(
        refusal_of_main(answer),
        RefusalReason::Purge(PurgeRefusal::Unusable(reason))
    );
    assert_eq!(p.hub().branch("main"), Some(p.merged));
}

#[test]
fn a_reference_whose_commit_is_missing_after_a_purge_is_damage() {
    let mut p = Purging::new();
    let root = p.root();
    let statement = p.statement(root, &daniel());
    p.submit(&statement).unwrap();
    p.send(vec![p.main_to(root, Some(statement.hash()))], &daniel())
        .unwrap();
    // The commit of `feature` is lost from the store, while the branch still names it.
    let head = p.m.head;
    let path = p.hub().repository.objects().object_path(&head.object_id());
    std::fs::remove_file(path).unwrap();
    let approval = Approval::new(Some(repository_id()), p.m.opening, head);
    let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();

    // A statement and a ref update fail as failures of the hub, not as a purge that took it.
    let hub = address();
    let signer = hub_key();
    let error = {
        let mut record = p.hub().record.borrow_mut();
        let mut statements = p.hub().statements.borrow_mut();
        let context =
            AcceptContext::new(&hub, repository_id(), &mut *record, p.hub().tick(), &signer);
        p.hub()
            .repository
            .accept_statement(&approval, context, &mut *statements)
            .unwrap_err()
    };
    assert!(
        matches!(error, crate::repository::StatementError::History(_)),
        "{error:?}"
    );
    assert!(error.answer().is_none());
    let child = p.rewritten(&register_of().encode());
    let update = RefUpdatePayload::try_new(
        address(),
        repository_id(),
        vec![p.main_to(child, Some(p.m.opening))],
        daniel().public(),
    )
    .unwrap()
    .sign(&daniel())
    .unwrap();
    // The connectivity check walks the references and finds the missing commit first.
    let error = p.hub().accept(&update).unwrap_err();
    assert!(
        matches!(
            error,
            AcceptError::Connectivity(_) | AcceptError::History(_)
        ),
        "{error:?}"
    );
    assert!(error.answer().is_none());
    assert_eq!(p.hub().branch("main"), Some(root));
}
