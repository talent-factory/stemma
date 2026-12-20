//! The fetch that brings the statements of a hub into a clone (STEMMA-325, ADR-011, ADR-025):
//! a clone of [`Hub`] through the transport in memory, its entry `fetch`, and what its fold makes
//! of the statements that the entry names.

use std::fs;

use super::*;
use crate::oplog::{Entry, PullEntry, Received};
use crate::policy::RiskLevel;
use crate::protocol::held::HubLines;
use crate::pull::{PullRequest, PullState};
use crate::refs::RefStore;
use crate::remote::{RemoteAddress, RemoteName};
use crate::repository::{
    FetchError, FetchStatementsError, Fetched, GateError, InitOptions, PullError,
};
use crate::transport::{SignedIn, TransportError};

fn origin() -> RemoteName {
    RemoteName::try_new("origin").unwrap()
}

fn actor() -> Actor {
    Actor::human("daniel").unwrap()
}

/// Clones the hub behind `wire` into `dir`.
fn clone_of(dir: &TempDir, wire: &mut dyn Transport) -> (Repository, Fetched) {
    let setup = crate::repository::RemoteSetup::new(
        RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap(),
    );
    Repository::clone_remote(
        dir.path().join("clone"),
        &InitOptions::default(),
        &origin(),
        &setup,
        wire,
        &actor(),
        &AllowAll,
    )
    .unwrap()
}

fn fetch(clone: &Repository, wire: &mut dyn Transport) -> Result<Fetched, FetchError> {
    clone.fetch(&origin(), wire, &actor(), &AllowAll)
}

/// The statements that the entry `fetch` of `fetched` names.
fn named(fetched: &Fetched) -> Vec<Received> {
    fetched
        .entry
        .as_ref()
        .and_then(Entry::change)
        .map(|change| change.received().to_vec())
        .unwrap_or_default()
}

/// Every file of the log and of the set of `clone`, to see that nothing was written.
fn state(clone: &Repository) -> (u64, Vec<StatementHash>, Vec<String>) {
    let last = clone
        .oplog()
        .entries()
        .unwrap()
        .last()
        .map_or(0, Entry::number);
    let hashes = clone.statement_set().hashes().unwrap();
    let remotes = clone
        .refs_store()
        .remote_refs()
        .unwrap()
        .into_iter()
        .map(|(name, value)| format!("{name} {}", value.commit))
        .collect();
    (last, hashes, remotes)
}

/// A new commit on the branch `side` of the hub, so that a fetch has a reference to move.
fn advance(started: &Started, text: &str) {
    let hub = started.wire.side();
    let next = hub.commit("daniel", &[("a.txt", text)], vec![started.root]);
    hub.push(&daniel(), vec![("heads/side", Some(next))]);
}

#[test]
fn a_fetch_brings_an_opening_its_approvals_and_its_checks() {
    let (mut started, held) = opened();
    let feature = started.feature;
    let approved = submit(
        &mut started.wire,
        &approval(held.hash(), feature, &daniel()),
    )
    .unwrap();
    let checked = submit(
        &mut started.wire,
        &check(feature, CheckResult::Pass, &daniel()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, fetched) = clone_of(&dir, &mut started.wire);

    // One entry names the remote references and the three statements, in the order of the hub,
    // each with the identity that the hub gave it.
    let entry = fetched.entry.as_ref().unwrap();
    assert!(!entry.change().unwrap().remotes().is_empty());
    let names: Vec<(StatementHash, Identity)> = named(&fetched)
        .into_iter()
        .map(|line| (line.hash, line.actor))
        .collect();
    assert_eq!(
        names,
        [
            (held.hash(), human("mia")),
            (approved.hash(), human("daniel")),
            (checked.hash(), human("daniel")),
        ]
    );
    assert_eq!(
        fetched.statements,
        [held.hash(), approved.hash(), checked.hash()]
    );

    // The fold of the clone knows the pull request, with the number of the entry and its name
    // everywhere, and the approval and the check of its head, in an enforcing reading as well.
    let register = register_of();
    let evidence = clone.evidence(Some(&register)).unwrap();
    assert_eq!(evidence.pulls.len(), 1);
    let pull = &evidence.pulls[0];
    assert_eq!(pull.id(), held.hash());
    assert_eq!(pull.number(), entry.number());
    assert!(pull.is_open());
    assert_eq!(pull.opener(), &Actor::human("mia").unwrap());
    assert_eq!(evidence.approvals.len(), 1);
    assert_eq!(evidence.checks.len(), 1);

    // The log and the set hold, and a fetch with nothing new writes no entry.
    let entries = clone.oplog().verify().unwrap();
    let verified = clone.verify_statements(&entries, Some(&register)).unwrap();
    assert_eq!((verified.statements, verified.unnamed), (3, 0));
    let again = fetch(&clone, &mut started.wire).unwrap();
    assert!(again.entry.is_none());
    assert!(again.statements.is_empty());
}

#[test]
fn a_closing_ends_the_pull_request_in_the_clone() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    assert!(clone.evidence(None).unwrap().pulls[0].is_open());

    let closed = submit(&mut started.wire, &closing(held.hash(), &mia())).unwrap();
    let fetched = fetch(&clone, &mut started.wire).unwrap();
    // The closing moved no reference: the entry names the statement alone.
    let entry = fetched.entry.as_ref().unwrap();
    assert!(entry.change().unwrap().remotes().is_empty());
    assert_eq!(fetched.statements, [closed.hash()]);
    let evidence = clone.evidence(Some(&register_of())).unwrap();
    assert_eq!(evidence.pulls.len(), 1);
    assert!(!evidence.pulls[0].is_open());

    // The closing is named once: the next fetch, which selects it again, names nothing.
    assert!(fetch(&clone, &mut started.wire).unwrap().entry.is_none());
    // A lost file comes back with the next fetch, and a damaged one is replaced; the entry
    // that names the statement places it again, and no new entry names it a second time.
    let path = clone.statement_set().path_of(&closed.hash());
    fs::remove_file(&path).unwrap();
    let entries = clone.oplog().verify().unwrap();
    assert!(matches!(
        clone.verify_statements(&entries, None),
        Err(crate::repository::StatementCheckError::Missing { hash, .. }) if hash == closed.hash()
    ));
    assert!(clone.evidence(None).unwrap().pulls[0].is_open());
    let fetched = fetch(&clone, &mut started.wire).unwrap();
    assert!(fetched.entry.is_none() && fetched.statements.is_empty());
    assert!(!clone.evidence(None).unwrap().pulls[0].is_open());
    fs::write(&path, "not a statement").unwrap();
    assert!(fetch(&clone, &mut started.wire).unwrap().entry.is_none());
    let entries = clone.oplog().verify().unwrap();
    clone.verify_statements(&entries, None).unwrap();
    // A file too long to be a statement is replaced as well.
    fs::write(&path, vec![b'x'; crate::statements::MAX_STATEMENT_LEN + 1]).unwrap();
    assert!(fetch(&clone, &mut started.wire).unwrap().entry.is_none());
    clone.verify_statements(&entries, None).unwrap();
    assert!(!clone.evidence(None).unwrap().pulls[0].is_open());
}

#[test]
fn a_statement_under_another_key_of_the_hub_is_refused_and_nothing_moves() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    let before = state(&clone);

    // The hub now serves an approval whose lines a stranger signed, and a new branch.
    let approval = approval(held.hash(), started.feature, &daniel());
    let lines = HubLines {
        number: 2,
        time: START,
        register: started.root,
        record: 2,
        actor: human("daniel"),
    };
    let forged = HeldStatement::seal(approval, lines, &stranger()).unwrap();
    started
        .wire
        .side()
        .statements
        .borrow_mut()
        .bytes
        .extend_from_slice(&forged.encode());
    advance(&started, "three\n");

    let error = fetch(&clone, &mut started.wire).unwrap_err();
    assert!(
        matches!(
            &error,
            FetchError::Statements(inner)
                if matches!(**inner, FetchStatementsError::OtherKey { number: 2 })
        ),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("no remote reference moved"),
        "{error}"
    );
    assert_eq!(state(&clone), before);
}

#[test]
fn a_held_statement_of_another_repository_is_refused() {
    let (mut started, _) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    let before = state(&clone);
    let other = "ffeeddccbbaa99887766554433221100".parse().unwrap();
    let checked = Checked::try_new(Some(other), started.root, None, CheckResult::Pass).unwrap();
    let lines = HubLines {
        number: 2,
        time: START,
        register: started.root,
        record: 2,
        actor: human("daniel"),
    };
    let foreign =
        HeldStatement::seal(signed(Body::Check(checked), &daniel()), lines, &hub_key()).unwrap();
    started
        .wire
        .side()
        .statements
        .borrow_mut()
        .bytes
        .extend_from_slice(&foreign.encode());
    let error = fetch(&clone, &mut started.wire).unwrap_err();
    assert!(
        matches!(
            &error,
            FetchError::Statements(inner)
                if matches!(**inner, FetchStatementsError::NotOfRemote { number: 2 })
        ),
        "{error:?}"
    );
    assert_eq!(state(&clone), before);
}

/// A transport that passes every request on and cuts the answer to the reading request of the
/// statements or of the record after `keep` bytes: a carrier that reports an early end as an end.
struct Cut<'a> {
    inner: &'a mut Wire,
    record: bool,
    keep: usize,
    /// Whether the answer of the record leaves out its first entry, whole.
    drop_first: bool,
}

impl Cut<'_> {
    fn cut(answer: Answer<'_>, keep: usize) -> Answer<'static> {
        match answer {
            Answer::Message(body) => {
                let mut bytes = read_all(body);
                bytes.truncate(keep);
                Answer::Message(Box::new(std::io::Cursor::new(bytes)))
            }
            Answer::Error(body) => Answer::Error(Box::new(std::io::Cursor::new(read_all(body)))),
        }
    }
}

impl crate::transport::SignIn for Cut<'_> {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        self.inner.challenge()
    }

    fn answer_challenge(&mut self, request: &mut dyn Read) -> Result<SignedIn<'_>, TransportError> {
        self.inner.answer_challenge(request)
    }
}

impl Transport for Cut<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.inner.refs()
    }

    fn fetch(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        self.inner.ref_update(request)
    }

    fn statements(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let (record, keep) = (self.record, self.keep);
        let answer = self.inner.statements(request)?;
        Ok(if record {
            Self::cut(answer, usize::MAX)
        } else {
            Self::cut(answer, keep)
        })
    }

    fn record(&mut self, request: &mut dyn Read) -> Result<Answer<'_>, TransportError> {
        let (record, keep, drop_first) = (self.record, self.keep, self.drop_first);
        let answer = self.inner.record(request)?;
        if drop_first {
            let Answer::Message(body) = answer else {
                panic!("the record is answered");
            };
            let entries = read_record(&read_all(body)).unwrap();
            let rest: Vec<u8> = entries[1..].iter().flat_map(RecordEntry::encode).collect();
            return Ok(Answer::Message(Box::new(std::io::Cursor::new(rest))));
        }
        Ok(if record {
            Self::cut(answer, keep)
        } else {
            Self::cut(answer, usize::MAX)
        })
    }
}

#[test]
fn a_read_that_ends_in_a_part_of_an_entry_is_damage_and_not_cut_away() {
    let (mut started, held) = opened();
    submit(
        &mut started.wire,
        &approval(held.hash(), started.feature, &daniel()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    advance(&started, "three\n");
    let held_len = held.encode().len();
    let record_len = started.wire.side().record.borrow().bytes.len();
    let before = state(&clone);
    // The first held statement whole and a part of the second, and then the record with a part
    // of its last entry: both are damage, and nothing moves.
    for (record, keep, what) in [
        (false, held_len + 10, "statements"),
        (true, record_len - 10, "record"),
    ] {
        let mut cut = Cut {
            inner: &mut started.wire,
            record,
            keep,
            drop_first: false,
        };
        let error = fetch(&clone, &mut cut).unwrap_err();
        let expected = match &error {
            FetchError::Statements(inner) => match **inner {
                FetchStatementsError::Held(_) => "statements",
                FetchStatementsError::Record(_) => "record",
                _ => "other",
            },
            _ => "other",
        };
        assert_eq!(expected, what, "{error:?}");
        assert_eq!(
            crate::failure::Classify::kind(&error),
            crate::failure::FailureKind::Other
        );
        assert_eq!(state(&clone), before);
    }
    // A record whose chain does not hold, here without its first entry, is refused as well.
    let mut cut = Cut {
        inner: &mut started.wire,
        record: true,
        keep: usize::MAX,
        drop_first: true,
    };
    let error = fetch(&clone, &mut cut).unwrap_err();
    assert!(
        matches!(&error, FetchError::Statements(inner)
            if matches!(**inner, FetchStatementsError::Chain(_))),
        "{error:?}"
    );
    assert_eq!(state(&clone), before);
    // The whole answers move the references.
    assert!(fetch(&clone, &mut started.wire).unwrap().entry.is_some());
}

#[test]
fn an_opening_whose_signature_the_register_does_not_accept_makes_no_pull_request() {
    // Ana's opening is held by the hub; a reader whose register has no key for Ana places it
    // only in the open reading, where the actor is a claim.
    let mut started = started();
    let hub = started.wire.side();
    hub.push(&ana(), vec![("heads/other", Some(started.root))]);
    submit(
        &mut started.wire,
        &opening("other", started.root, &["daniel"], &ana()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    let mut without_ana = Register::with_owner(human("daniel"), daniel().public()).unwrap();
    without_ana
        .add_human(human("mia"), Role::Member, mia().public())
        .unwrap();
    assert!(clone.evidence(Some(&without_ana)).unwrap().pulls.is_empty());
    assert_eq!(clone.evidence(None).unwrap().pulls.len(), 1);
    // `op verify` counts the statement that does not hold here, and it is no damage: the
    // register of the hub may be newer than that of the clone.
    let entries = clone.oplog().verify().unwrap();
    let verified = clone
        .verify_statements(&entries, Some(&without_ana))
        .unwrap();
    assert_eq!((verified.statements, verified.unproven), (1, 1));
    let verified = clone
        .verify_statements(&entries, Some(&register_of()))
        .unwrap();
    assert_eq!(verified.unproven, 0);
    assert_eq!(clone.verify_statements(&entries, None).unwrap().unproven, 0);
}

#[test]
fn the_openings_of_one_fetch_share_its_number_and_a_writer_refuses_it() {
    let (mut started, held) = opened();
    let hub = started.wire.side();
    hub.push(&ana(), vec![("heads/other", Some(started.root))]);
    let other = submit(
        &mut started.wire,
        &opening("other", started.root, &["daniel"], &ana()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, fetched) = clone_of(&dir, &mut started.wire);
    let number = fetched.entry.as_ref().unwrap().number();
    let pulls = clone.pull_requests(None).unwrap();
    assert_eq!(pulls.len(), 2);
    assert!(pulls.iter().all(|pull| pull.number() == number));
    let ids: Vec<StatementHash> = pulls.iter().map(|pull| pull.id()).collect();
    assert_eq!(ids, [held.hash(), other.hash()]);
    let error = clone
        .close_pull(number, &actor(), None, None, &AllowAll)
        .unwrap_err();
    assert!(
        matches!(&error, PullError::SharedNumber { number: n, openings }
            if *n == number && *openings == [held.hash(), other.hash()]),
        "{error:?}"
    );
    // The message names the hashes, by which a writer takes each of them (STEMMA-331).
    let message = error.to_string();
    assert!(
        message.contains(&held.hash().to_string()) && message.contains(&other.hash().to_string()),
        "{message}"
    );
}

/// A clone of a hub with two open pull requests, which one fetch brought: Mia's of `feature`
/// (the commit of Ana) and Ana's of `other` (the root). Both branches exist in the clone, made
/// by Ana; Daniel made the clone, so Zoe is the reviewer who wrote none of it. Returns the
/// clone, the number of the entry `fetch`, the hub, and the two openings.
fn two_fetched(dir: &TempDir) -> (Repository, u64, Started, StatementHash, StatementHash) {
    let (mut started, held) = opened();
    let hub = started.wire.side();
    hub.push(&ana(), vec![("heads/other", Some(started.root))]);
    let other = submit(
        &mut started.wire,
        &opening("other", started.root, &["daniel"], &ana()),
    )
    .unwrap();
    let (clone, fetched) = clone_of(dir, &mut started.wire);
    let number = fetched.entry.as_ref().unwrap().number();
    let operation = crate::oplog::OperationName::try_new("branch").unwrap();
    for (name, commit) in [("feature", started.feature), ("other", started.root)] {
        if clone.refs().branch(&branch(name)).unwrap().is_none() {
            clone
                .update_branch(
                    &operation,
                    &branch(name),
                    None,
                    commit,
                    &Actor::human("ana").unwrap(),
                    &AllowAll,
                )
                .unwrap();
        }
    }
    (clone, number, started, held.hash(), other.hash())
}

#[test]
fn a_clone_approves_closes_and_merges_each_pull_request_of_one_fetch_by_its_hash() {
    let dir = TempDir::new();
    let (clone, number, started, feature, other) = two_fetched(&dir);
    let (daniel, ana, zoe) = (
        actor(),
        Actor::human("ana").unwrap(),
        Actor::human("zoe").unwrap(),
    );

    // Zoe approves both, each by the hash of its opening; each entry names the number of the
    // entry `fetch` and the opening.
    for opening in [feature, other] {
        let entry = clone
            .approve_pull(opening, &zoe, None, None, &AllowAll)
            .unwrap();
        let pull = entry.pull().unwrap();
        assert_eq!((pull.pull(), pull.opening()), (Some(number), Some(opening)));
        let recount = clone.recount_approvals(opening, None).unwrap();
        assert_eq!(recount.count(), 1, "{opening}");
    }
    // Ana closes her own, and the merge of Mia's is recorded as the gate records it.
    let closed = clone
        .close_pull(other, &ana, None, None, &AllowAll)
        .unwrap();
    assert_eq!(closed.pull().unwrap().opening(), Some(other));
    let merged = clone
        .record_pull_merge(feature, &daniel, started.feature, None, &AllowAll)
        .unwrap();
    assert_eq!(merged.pull().unwrap().opening(), Some(feature));

    // The fold tells the two apart, and `op verify` agrees with it.
    let state = |clone: &Repository| -> Vec<(StatementHash, &'static str)> {
        clone
            .pull_requests(None)
            .unwrap()
            .iter()
            .map(|pull| {
                let state = match pull.state() {
                    PullState::Open => "open",
                    PullState::Closed { .. } => "closed",
                    PullState::Merged { .. } => "merged",
                };
                (pull.id(), state)
            })
            .collect()
    };
    assert_eq!(state(&clone), [(feature, "merged"), (other, "closed")]);
    let entries = clone.oplog().verify().unwrap();
    clone.verify_statements(&entries, None).unwrap();

    // A lost closing stands in for the opening of its line: Ana's stays closed.
    let path = clone
        .statement_set()
        .path_of(&closed.pull().unwrap().statement().unwrap());
    fs::remove_file(&path).unwrap();
    assert_eq!(state(&clone), [(feature, "merged"), (other, "closed")]);

    // The number names neither of them, now as before.
    assert!(matches!(
        clone.close_pull(number, &ana, None, None, &AllowAll),
        Err(PullError::SharedNumber { .. })
    ));
}

#[test]
fn a_merge_whose_line_opening_disagrees_with_its_number_records_nothing() {
    let dir = TempDir::new();
    let (clone, number, started, feature, _) = two_fetched(&dir);
    let merge = |opening: Option<StatementHash>| {
        let entry = PullEntry::merge(1, actor(), number, started.feature).unwrap();
        match opening {
            Some(opening) => entry.with_opening(opening).unwrap(),
            None => entry,
        }
    };
    // An entry of an older format names the number alone, which the two openings share: it
    // records nothing, and it is no damage.
    clone.oplog().append_pull(&merge(None)).unwrap();
    assert!(clone
        .pull_requests(None)
        .unwrap()
        .iter()
        .all(PullRequest::is_open));
    let entries = clone.oplog().verify().unwrap();
    clone.verify_statements(&entries, None).unwrap();

    // A line that names no opening of the entry `fetch` records nothing either, and `op verify`
    // reports it.
    let stranger = Statement::unsigned(Body::Closing(Closing::new(None, feature))).hash();
    let written = clone.oplog().append_pull(&merge(Some(stranger))).unwrap();
    assert!(clone
        .pull_requests(None)
        .unwrap()
        .iter()
        .all(PullRequest::is_open));
    let entries = clone.oplog().verify().unwrap();
    assert!(matches!(
        clone.verify_statements(&entries, None),
        Err(crate::repository::StatementCheckError::OpeningDisagrees { number: n, opening })
            if n == written.number() && opening == stranger
    ));
}

#[test]
fn a_line_opening_that_names_a_received_statement_of_another_kind_names_no_pull_request() {
    let (mut started, held) = opened();
    let approved = submit(
        &mut started.wire,
        &approval(held.hash(), started.feature, &daniel()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, fetched) = clone_of(&dir, &mut started.wire);
    let number = fetched.entry.as_ref().unwrap().number();
    // The entry `fetch` received the approval as well, but it is no opening: a merge that names
    // it records nothing, and `op verify` reports it.
    let merge = PullEntry::merge(1, actor(), number, started.feature)
        .unwrap()
        .with_opening(approved.hash())
        .unwrap();
    let written = clone.oplog().append_pull(&merge).unwrap();
    assert!(clone.pull_requests(None).unwrap()[0].is_open());
    let entries = clone.oplog().verify().unwrap();
    assert!(matches!(
        clone.verify_statements(&entries, None),
        Err(crate::repository::StatementCheckError::OpeningDisagrees { number: n, .. })
            if n == written.number()
    ));
}

#[test]
fn an_approval_or_a_closing_whose_line_names_a_sibling_counts_for_none_of_them() {
    let dir = TempDir::new();
    let (clone, number, started, feature, other) = two_fetched(&dir);
    let zoe = Actor::human("zoe").unwrap();
    // An approval of Mia's pull request whose line names Ana's: the entry and its statement
    // disagree, so it counts for neither, and `op verify` reports it.
    let statement = Statement::unsigned(Body::Approval(Approval::new(
        Some(repository_id()),
        feature,
        started.feature,
    )));
    let hash = clone.statement_set().put(&statement).unwrap();
    let entry = PullEntry::approve(1, zoe, number, started.feature)
        .unwrap()
        .with_opening(other)
        .unwrap()
        .with_statement(hash)
        .unwrap();
    let written = clone.oplog().append_pull(&entry).unwrap();
    assert_eq!(clone.recount_approvals(feature, None).unwrap().count(), 0);
    assert_eq!(clone.recount_approvals(other, None).unwrap().count(), 0);
    let entries = clone.oplog().verify().unwrap();
    assert!(matches!(
        clone.verify_statements(&entries, None),
        Err(crate::repository::StatementCheckError::Disagrees { number: n, .. })
            if n == written.number()
    ));

    // A closing of Mia's pull request whose line names Ana's: the statement does not count, and
    // the stand-in ends the pull request that the signed statement closes, not the one of the
    // line.
    let statement =
        Statement::unsigned(Body::Closing(Closing::new(Some(repository_id()), feature)));
    let hash = clone.statement_set().put(&statement).unwrap();
    let entry = PullEntry::close(1, Actor::human("mia").unwrap(), number)
        .unwrap()
        .with_opening(other)
        .unwrap()
        .with_statement(hash)
        .unwrap();
    clone.oplog().append_pull(&entry).unwrap();
    let pulls = clone.pull_requests(None).unwrap();
    let open: Vec<(StatementHash, bool)> = pulls
        .iter()
        .map(|pull| (pull.id(), pull.is_open()))
        .collect();
    assert_eq!(open, [(feature, false), (other, true)]);
    assert!(pulls[0].ended_without_proof());
}

#[test]
fn the_merge_gate_refuses_a_shared_number_and_takes_the_hash() {
    let dir = TempDir::new();
    let (clone, number, started, feature, other) = two_fetched(&dir);
    let main = branch("main");
    // The clone follows the hub: its `main` is the root, as on the hub.
    let operation = crate::oplog::OperationName::try_new("branch").unwrap();
    if clone.refs().branch(&main).unwrap().is_none() {
        clone
            .update_branch(&operation, &main, None, started.root, &actor(), &AllowAll)
            .unwrap();
    }
    let before = clone.refs().branch(&main).unwrap();
    let error = clone
        .merge_gate(number, RiskLevel::Zero, None, &actor(), &AllowAll)
        .unwrap_err();
    assert!(
        matches!(&error, GateError::Pull(PullError::SharedNumber { openings, .. })
            if *openings == [feature, other]),
        "{error:?}"
    );
    assert_eq!(clone.refs().branch(&main).unwrap(), before);
    // By the hash the gate finds Mia's pull request, with a passing run of its head on `main`,
    // and its entry names the opening.
    clone
        .record_check(
            started.feature,
            Some(started.root),
            CheckResult::Pass,
            &Actor::human("zoe").unwrap(),
            None,
            None,
            &AllowAll,
        )
        .unwrap();
    let merged = clone
        .merge_gate(feature, RiskLevel::Zero, None, &actor(), &AllowAll)
        .unwrap();
    assert_eq!(merged.merged.pull().unwrap().opening(), Some(feature));
    let pulls = clone.pull_requests(None).unwrap();
    assert!(!pulls[0].is_open() && pulls[1].is_open());
}

#[test]
fn a_pull_request_that_a_fetch_brought_alone_is_closed_in_the_clone_by_its_number() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, fetched) = clone_of(&dir, &mut started.wire);
    let number = fetched.entry.as_ref().unwrap().number();
    // The opener closes it in the clone, in the open mode: the entry `pr-close` names the number
    // of the entry `fetch`, and its statement the opening that this entry received.
    clone
        .close_pull(number, &Actor::human("mia").unwrap(), None, None, &AllowAll)
        .unwrap();
    let pulls = clone.pull_requests(None).unwrap();
    assert_eq!(pulls[0].id(), held.hash());
    assert!(!pulls[0].is_open());
    let entries = clone.oplog().verify().unwrap();
    clone.verify_statements(&entries, None).unwrap();
}

#[test]
fn a_lost_closing_of_a_fetched_pull_request_with_its_approval_keeps_it_closed() {
    let (mut started, held) = opened();
    let feature = started.feature;
    submit(
        &mut started.wire,
        &approval(held.hash(), feature, &daniel()),
    )
    .unwrap();
    let dir = TempDir::new();
    let (clone, fetched) = clone_of(&dir, &mut started.wire);
    let number = fetched.entry.as_ref().unwrap().number();
    assert_eq!(named(&fetched).len(), 2);

    // The opener closes it in the clone.
    let closed = clone
        .close_pull(number, &Actor::human("mia").unwrap(), None, None, &AllowAll)
        .unwrap();
    let entries = clone.oplog().verify().unwrap();
    clone.verify_statements(&entries, None).unwrap();

    // The closing stands in for its lost statement, for the one opening that the entry `fetch`
    // placed among its two statements: the pull request stays closed.
    let path = clone.statement_set().path_of(&closed.statement().unwrap());
    fs::remove_file(&path).unwrap();
    let pulls = clone.pull_requests(None).unwrap();
    assert_eq!(pulls[0].id(), held.hash());
    assert!(!pulls[0].is_open());
}

#[test]
fn op_verify_counts_a_received_statement_without_a_signature_as_unsigned() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    // An entry `fetch` names an approval without a signature, as of a hub of the open mode.
    let approval = Approval::new(Some(repository_id()), held.hash(), started.feature);
    let hash = clone
        .statement_set()
        .put(&Statement::unsigned(Body::Approval(approval)))
        .unwrap();
    let received = Received {
        hash,
        actor: human("daniel"),
    };
    let change =
        crate::oplog::Change::try_new_fetch(1, actor(), vec![], vec![received], vec![]).unwrap();
    clone.oplog().append(&change).unwrap();
    let entries = clone.oplog().verify().unwrap();
    let verified = clone
        .verify_statements(&entries, Some(&register_of()))
        .unwrap();
    assert_eq!((verified.unsigned, verified.unproven), (1, 0));
}

/// A reviewer who fetched a pull request of a hub reviews it without a local branch of its head:
/// the head is the commit of the remote reference (STEMMA-418). The opener and the author of
/// its commit are still refused (ADR-004 rule 4), and a local branch of that name comes first.
#[test]
fn a_fetched_pull_request_is_reviewed_without_a_local_branch_of_its_head() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    assert!(clone.refs().branch(&branch("feature")).unwrap().is_none());

    // The list knows the pull request, and the recount reads its head from the remote.
    let pulls = clone.pull_requests(None).unwrap();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].id(), held.hash());
    assert_eq!(
        clone.recount_approvals(held.hash(), None).unwrap().count(),
        0
    );

    // Mia opened it and Ana wrote its commit: neither approves it, and nothing is written.
    let before = state(&clone);
    for (reviewer, reason) in [
        ("mia", crate::allowed::SelfApproval::Opener),
        ("ana", crate::allowed::SelfApproval::Author),
    ] {
        let error = clone
            .approve_pull(
                held.hash(),
                &Actor::human(reviewer).unwrap(),
                None,
                None,
                &AllowAll,
            )
            .unwrap_err();
        assert!(
            matches!(&error, PullError::SelfApproval { reason: found, .. } if *found == reason),
            "{reviewer}: {error}"
        );
    }
    assert_eq!(state(&clone), before);

    // Zoe approves the head that the remote reference names, and the approval counts.
    let entry = clone
        .approve_pull(
            held.hash(),
            &Actor::human("zoe").unwrap(),
            None,
            None,
            &AllowAll,
        )
        .unwrap();
    assert_eq!(entry.pull().unwrap().commit(), Some(&started.feature));
    assert_eq!(
        clone.recount_approvals(held.hash(), None).unwrap().count(),
        1
    );

    // A local branch of that name is what a reviewer looks at, and it comes first.
    let operation = crate::oplog::OperationName::try_new("branch").unwrap();
    clone
        .update_branch(
            &operation,
            &branch("feature"),
            None,
            started.root,
            &Actor::human("zoe").unwrap(),
            &AllowAll,
        )
        .unwrap();
    let recount = clone.recount_approvals(held.hash(), None).unwrap();
    assert_eq!(recount.count(), 0);
}

/// Two remotes of the same repository that name different heads for the branch of a pull
/// request leave its head unclear: the approval is refused and nothing is written (STEMMA-418).
#[test]
fn remotes_that_disagree_on_the_head_refuse_the_approval() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    // A second remote of the same repository, whose reference names the root.
    let meta = dir.path().join("clone").join(crate::object::METADATA_DIR);
    fs::copy(meta.join("remotes/origin"), meta.join("remotes/mirror")).unwrap();
    let origin_ref = meta.join("refs/remotes/origin/heads/feature");
    let mut value = crate::remote::RemoteRef::parse(&fs::read(&origin_ref).unwrap()).unwrap();
    value.commit = started.root;
    let mirror_ref = meta.join("refs/remotes/mirror/heads/feature");
    fs::create_dir_all(mirror_ref.parent().unwrap()).unwrap();
    fs::write(&mirror_ref, value.encode()).unwrap();

    let before = state(&clone);
    let error = clone
        .approve_pull(
            held.hash(),
            &Actor::human("zoe").unwrap(),
            None,
            None,
            &AllowAll,
        )
        .unwrap_err();
    let PullError::UnclearHead {
        branch: named,
        heads,
    } = &error
    else {
        panic!("{error}");
    };
    assert_eq!(named, &branch("feature"));
    let mirror = RemoteName::try_new("mirror").unwrap();
    assert_eq!(
        heads,
        &[(mirror, started.root), (origin(), started.feature)]
    );
    assert!(
        error.to_string().contains(&started.root.to_string()),
        "{error}"
    );
    assert_eq!(state(&clone), before);

    // The remote that is named decides, and a remote without the reference gives no head.
    let zoe = Actor::human("zoe").unwrap();
    let other = RemoteName::try_new("other").unwrap();
    let error = clone
        .approve_pull_from(held.hash(), Some(&other), &zoe, None, None, &AllowAll)
        .unwrap_err();
    assert!(
        matches!(&error, PullError::NoSuchHead { remote: Some(named), .. } if *named == other),
        "{error}"
    );
    assert!(error.to_string().contains("the remote `other`"), "{error}");
    assert_eq!(state(&clone), before);
    let entry = clone
        .approve_pull_from(held.hash(), Some(&origin()), &zoe, None, None, &AllowAll)
        .unwrap();
    assert_eq!(entry.pull().unwrap().commit(), Some(&started.feature));
    // The recount names no remote, so it stays unclear until the remotes agree.
    assert!(matches!(
        clone.recount_approvals(held.hash(), None),
        Err(PullError::UnclearHead { .. })
    ));
    value.commit = started.feature;
    fs::write(&mirror_ref, value.encode()).unwrap();
    assert_eq!(
        clone.recount_approvals(held.hash(), None).unwrap().count(),
        1
    );
}

/// A remote of another repository gives no head of the pull request, whether it is named or
/// not; and without any remote reference of the branch the head is missing, with the advice to
/// fetch it (STEMMA-418).
#[test]
fn only_a_remote_of_the_repository_of_the_pull_request_gives_its_head() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    // A remote of another hub, whose branch of the same name is at the root.
    let meta = dir.path().join("clone").join(crate::object::METADATA_DIR);
    let config = fs::read_to_string(meta.join("remotes/origin")).unwrap();
    let foreign = config.replace(REPOSITORY, &"ff".repeat(16));
    assert_ne!(foreign, config);
    fs::write(meta.join("remotes/foreign"), foreign).unwrap();
    let origin_ref = meta.join("refs/remotes/origin/heads/feature");
    let mut value = crate::remote::RemoteRef::parse(&fs::read(&origin_ref).unwrap()).unwrap();
    value.commit = started.root;
    let foreign_ref = meta.join("refs/remotes/foreign/heads/feature");
    fs::create_dir_all(foreign_ref.parent().unwrap()).unwrap();
    fs::write(&foreign_ref, value.encode()).unwrap();

    // Unnamed, it is left out, and the head is clear.
    assert_eq!(
        clone.recount_approvals(held.hash(), None).unwrap().count(),
        0
    );
    // Named, it gives no head, and nothing is written.
    let zoe = Actor::human("zoe").unwrap();
    let before = state(&clone);
    let error = clone
        .approve_pull_from(
            held.hash(),
            Some(&RemoteName::try_new("foreign").unwrap()),
            &zoe,
            None,
            None,
            &AllowAll,
        )
        .unwrap_err();
    assert!(matches!(error, PullError::NoSuchHead { .. }), "{error}");
    assert_eq!(state(&clone), before);
    let entry = clone
        .approve_pull(held.hash(), &zoe, None, None, &AllowAll)
        .unwrap();
    assert_eq!(entry.pull().unwrap().commit(), Some(&started.feature));

    // Without the reference of `origin`, no remote of the repository gives the head.
    fs::remove_file(&origin_ref).unwrap();
    let before = state(&clone);
    let error = clone
        .approve_pull(held.hash(), &zoe, None, None, &AllowAll)
        .unwrap_err();
    assert!(matches!(error, PullError::NoSuchHead { .. }), "{error}");
    assert!(
        error.to_string().contains("fetch it, or make the branch"),
        "{error}"
    );
    assert_eq!(state(&clone), before);
    assert!(matches!(
        clone.recount_approvals(held.hash(), None),
        Err(PullError::NoSuchHead { .. })
    ));
}

/// A remote reference that moves between the signature and the lock refuses the approval, as a
/// branch that moves does: the head is read again under the lock (STEMMA-418). The move comes
/// from the authorizer, which the approval asks between the two.
#[test]
fn a_remote_reference_that_moves_while_approving_refuses_the_approval() {
    struct Moving {
        reference: std::path::PathBuf,
        to: crate::remote::RemoteRef,
    }

    impl crate::Authorizer for Moving {
        fn authorize(
            &self,
            _actor: &Actor,
            _operation: &crate::oplog::OperationName,
            _target: &str,
        ) -> crate::Decision {
            fs::write(&self.reference, self.to.encode()).unwrap();
            crate::Decision::Allow
        }
    }

    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    let meta = dir.path().join("clone").join(crate::object::METADATA_DIR);
    let reference = meta.join("refs/remotes/origin/heads/feature");
    let mut to = crate::remote::RemoteRef::parse(&fs::read(&reference).unwrap()).unwrap();
    to.commit = started.root;

    let before = state(&clone);
    let zoe = Actor::human("zoe").unwrap();
    let error = clone
        .approve_pull(held.hash(), &zoe, None, None, &Moving { reference, to })
        .unwrap_err();
    assert!(matches!(error, PullError::HeadMoved { .. }), "{error}");
    // Only the reference moved: no entry and no statement.
    let after = state(&clone);
    assert_eq!((after.0, &after.1), (before.0, &before.1));
    // A new try approves the new head.
    let entry = clone
        .approve_pull(held.hash(), &zoe, None, None, &AllowAll)
        .unwrap();
    assert_eq!(entry.pull().unwrap().commit(), Some(&started.root));
}

/// A pull request of the clone itself names no hub, so a remote reference of its branch gives
/// no head: without the branch it is still the branch that is missing (STEMMA-418).
#[test]
fn a_pull_request_without_a_hub_takes_no_head_from_a_remote_reference() {
    let (mut started, _) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    let zoe = Actor::human("zoe").unwrap();
    let operation = crate::oplog::OperationName::try_new("branch").unwrap();
    let solo = branch("solo");
    clone
        .update_branch(&operation, &solo, None, started.feature, &zoe, &AllowAll)
        .unwrap();
    let number = clone
        .open_pull(&solo, &zoe, vec![], None, None, None, &AllowAll)
        .unwrap()
        .number();
    assert!(clone
        .pull_requests(None)
        .unwrap()
        .iter()
        .any(|pull| pull.number() == number && pull.repository().is_none()));
    // The remote reference of `origin` for the same name, at the same commit.
    let meta = dir.path().join("clone").join(crate::object::METADATA_DIR);
    fs::create_dir_all(meta.join("refs/remotes/origin/heads")).unwrap();
    fs::copy(
        meta.join("refs/remotes/origin/heads/feature"),
        meta.join("refs/remotes/origin/heads/solo"),
    )
    .unwrap();
    clone
        .delete_branch(
            &operation,
            &solo,
            started.feature.object_id(),
            &zoe,
            &AllowAll,
        )
        .unwrap();

    let before = state(&clone);
    let error = clone
        .approve_pull(number, &Actor::human("ana").unwrap(), None, None, &AllowAll)
        .unwrap_err();
    assert!(matches!(error, PullError::NoSuchBranch { .. }), "{error}");
    assert_eq!(state(&clone), before);
    assert!(matches!(
        clone.recount_approvals(number, None),
        Err(PullError::NoSuchBranch { .. })
    ));
}

/// A commit that reached `main` on the hub is no part of a pull request of that hub, even where
/// the local `main` of the clone lacks it: its author may approve what the pull request brings on
/// top of it (STEMMA-418). The `main` of a remote of another repository does not count.
#[test]
fn a_commit_in_main_of_the_hub_makes_its_author_no_writer_of_the_pull_request() {
    let (mut started, held) = opened();
    let dir = TempDir::new();
    let (clone, _) = clone_of(&dir, &mut started.wire);
    // Daniel's commit on top of Ana's, as the new head of the pull request.
    let objects = clone.objects();
    let tree = objects
        .get_commit(&started.feature)
        .unwrap()
        .unwrap()
        .tree();
    let commit = crate::object::Commit::try_new(
        tree,
        vec![started.feature],
        crate::change::ChangeId::generate().unwrap(),
        actor(),
        2,
        "more",
    )
    .unwrap();
    let more = objects.put_commit(&commit).unwrap();
    let meta = dir.path().join("clone").join(crate::object::METADATA_DIR);
    let origin_ref = meta.join("refs/remotes/origin/heads/feature");
    let mut value = crate::remote::RemoteRef::parse(&fs::read(&origin_ref).unwrap()).unwrap();
    value.commit = more;
    fs::write(&origin_ref, value.encode()).unwrap();
    let ana = Actor::human("ana").unwrap();
    let refused = |clone: &Repository| {
        let error = clone
            .approve_pull(held.hash(), &ana, None, None, &AllowAll)
            .unwrap_err();
        assert!(
            matches!(
                &error,
                PullError::SelfApproval {
                    reason: crate::allowed::SelfApproval::Author,
                    ..
                }
            ),
            "{error}"
        );
    };
    // Ana's commit is not in `main` anywhere the clone knows of: she wrote part of the head.
    refused(&clone);

    // `main` of a remote of another hub holds her commit; that hub judges no such statement.
    let config = fs::read_to_string(meta.join("remotes/origin")).unwrap();
    fs::write(
        meta.join("remotes/foreign"),
        config.replace(REPOSITORY, &"ff".repeat(16)),
    )
    .unwrap();
    value.commit = started.feature;
    let foreign_main = meta.join("refs/remotes/foreign/heads/main");
    fs::create_dir_all(foreign_main.parent().unwrap()).unwrap();
    fs::write(&foreign_main, value.encode()).unwrap();
    refused(&clone);

    // A second remote of the hub, `mirror`, has the same head, and its `main` names a commit that
    // a purge removed (ADR-014): the walk ends there and refuses nothing for it.
    fs::write(meta.join("remotes/mirror"), &config).unwrap();
    let mirror_feature = meta.join("refs/remotes/mirror/heads/feature");
    fs::create_dir_all(mirror_feature.parent().unwrap()).unwrap();
    fs::write(&mirror_feature, fs::read(&origin_ref).unwrap()).unwrap();
    let lost = crate::object::Commit::try_new(
        tree,
        vec![started.root],
        crate::change::ChangeId::generate().unwrap(),
        actor(),
        3,
        "lost",
    )
    .unwrap();
    let lost = objects.put_commit(&lost).unwrap();
    assert!(objects.remove(&lost.object_id()).unwrap());
    value.commit = lost;
    fs::write(meta.join("refs/remotes/mirror/heads/main"), value.encode()).unwrap();
    refused(&clone);

    // The fetch of `origin` shows her commit in `main` of the hub: the pull request brings only
    // Daniel's commit. Named, `mirror` judges by its own `main`, which lacks her commit; unnamed,
    // every remote of the hub counts, and Ana approves.
    value.commit = started.feature;
    fs::write(meta.join("refs/remotes/origin/heads/main"), value.encode()).unwrap();
    let mirror = RemoteName::try_new("mirror").unwrap();
    let error = clone
        .approve_pull_from(held.hash(), Some(&mirror), &ana, None, None, &AllowAll)
        .unwrap_err();
    assert!(matches!(error, PullError::SelfApproval { .. }), "{error}");
    let entry = clone
        .approve_pull(held.hash(), &ana, None, None, &AllowAll)
        .unwrap();
    assert_eq!(entry.pull().unwrap().commit(), Some(&more));
    assert_eq!(
        clone.recount_approvals(held.hash(), None).unwrap().count(),
        1
    );
    // Daniel wrote the head, so he still does not approve it.
    let error = clone
        .approve_pull(held.hash(), &actor(), None, None, &AllowAll)
        .unwrap_err();
    assert!(matches!(error, PullError::SelfApproval { .. }), "{error}");
}
