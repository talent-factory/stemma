//! Tests of the report on what a key did on a hub (ADR-003, STEMMA-314). The record and the
//! statements come from the [`Hub`] of the push tests through [`MemoryTransport`]: Mia pushes the
//! branch `feature` and opens a pull request, Ana checks its head, the agent `bot` approves it,
//! and Daniel merges it into `main` on the hub.

use super::*;
use crate::protocol::held::{HubLines, Range};
use crate::protocol::statement::Purge;
use crate::repository::{ActivityError, KeyActivity, SubmitError};
use crate::Decision;

/// An authorizer that refuses everything.
struct DenyAll;

impl Authorizer for DenyAll {
    fn authorize(&self, _: &Actor, _: &OperationName, _: &str) -> Decision {
        Decision::Deny
    }
}

/// The hub after the merge: entry 1 sets `main`, entry 2 is the push of `feature` by Mia, and
/// entry 3 the merge by Daniel.
fn merged() -> (Merging, CommitId) {
    let mut m = Merging::new();
    m.approve(true);
    let merged = m.merge().unwrap().commit;
    assert_eq!(m.f.hub().entries().len(), 3);
    (m, merged)
}

fn report(f: &mut Fixture, key: &Seeded, range: Range) -> Result<KeyActivity, ActivityError> {
    f.clone.key_activity(
        &origin(),
        &key.public(),
        range,
        &mut f.wire,
        &human("daniel"),
        &AllowAll,
    )
}

fn numbers(activity: &KeyActivity) -> Vec<u64> {
    activity
        .moves
        .iter()
        .map(|moved| moved.entry.number())
        .collect()
}

fn range(first: u64, last: Option<u64>) -> Range {
    Range::try_new(first, last).unwrap()
}

#[test]
fn the_report_of_an_approving_key_names_its_approval_and_the_merge_that_rested_on_it() {
    let (mut m, merged) = merged();

    let activity = report(&mut m.f, &bot(), Range::all()).unwrap();

    assert_eq!(activity.last, 3);
    assert!(activity.moves.is_empty(), "the agent moved no reference");
    let [approval] = activity.statements.as_slice() else {
        panic!("one statement: {:?}", activity.statements);
    };
    assert!(matches!(approval.statement().body(), Body::Approval(_)));
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert_eq!(rested.moved.entry.number(), 3);
    assert_eq!(rested.evidence, m.opening);
    assert_eq!(rested.statements, [approval.hash()]);
    assert!(rested.moved.checkable());
    let [moved] = rested.moved.entry.update().payload().moves() else {
        panic!("one move");
    };
    assert_eq!(moved.new_commit(), Some(merged));
}

#[test]
fn the_report_of_a_key_that_moved_a_branch_and_opened_names_both_and_the_merge() {
    let (mut m, _) = merged();

    let mia = report(&mut m.f, &mia(), Range::all()).unwrap();
    let ana = report(&mut m.f, &ana(), Range::all()).unwrap();
    let daniel = report(&mut m.f, &daniel(), Range::all()).unwrap();

    // Mia pushed `feature` and opened; the merge rests on the opening.
    assert_eq!(numbers(&mia), [2]);
    assert!(mia.moves[0].checkable());
    let [opening] = mia.statements.as_slice() else {
        panic!("one statement");
    };
    assert_eq!(opening.hash(), m.opening);
    assert_eq!(mia.rested.len(), 1);
    assert_eq!(mia.rested[0].statements, [m.opening]);
    // The check of Ana is of the head of the opening, so the merge rests on it as well.
    assert!(ana.moves.is_empty());
    assert_eq!(ana.statements.len(), 1);
    assert_eq!(ana.rested.len(), 1);
    // Daniel set `main` and merged, and signed no statement, so nothing rests on him.
    assert_eq!(numbers(&daniel), [1, 3]);
    assert!(daniel.statements.is_empty());
    assert!(daniel.rested.is_empty());
}

#[test]
fn a_range_takes_the_entries_by_number_and_the_statements_by_the_entry_after_them() {
    let (mut m, _) = merged();

    // The opening was held after entry 2, so it lies in a range that begins at entry 3.
    let late = report(&mut m.f, &mia(), range(3, Some(3))).unwrap();
    let early = report(&mut m.f, &mia(), range(1, Some(2))).unwrap();
    let first = report(&mut m.f, &daniel(), range(1, Some(1))).unwrap();
    let past = report(&mut m.f, &daniel(), range(9, None)).unwrap();

    assert!(late.moves.is_empty());
    assert_eq!(late.statements.len(), 1);
    assert_eq!(late.rested.len(), 1);
    assert_eq!(numbers(&early), [2]);
    assert!(early.statements.is_empty());
    assert!(early.rested.is_empty(), "no statement of the range");
    assert_eq!(numbers(&first), [1]);
    assert_eq!(past.last, 3);
    assert!(past.moves.is_empty() && past.statements.is_empty() && past.rested.is_empty());
}

#[test]
fn an_entry_whose_commits_a_purge_removed_is_no_longer_checkable_and_no_damage() {
    let (mut m, merged) = merged();
    let root = m.root;
    // Daniel purges `main` back to the root, past the transport.
    let purge = Purge::try_new(Some(repository_id()), merged, root, "a key leaked").unwrap();
    let statement = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
    m.f.hub().submit(&statement);
    let moved =
        m.f.hub()
            .move_of("heads/main", root, Some(statement.hash()));
    let update =
        RefUpdatePayload::try_new(address(), repository_id(), vec![moved], daniel().public())
            .unwrap()
            .sign(&daniel())
            .unwrap();
    m.f.hub().accept(&update).unwrap();
    // A new clone of the hub never held the merge.
    let dir = TempDir::new();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    let (fresh, _) = Repository::clone_remote(
        dir.path().join("fresh"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        &mut m.f.wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap();

    let activity = fresh
        .key_activity(
            &origin(),
            &daniel().public(),
            Range::all(),
            &mut m.f.wire,
            &human("ana"),
            &AllowAll,
        )
        .unwrap();

    assert_eq!(numbers(&activity), [1, 3, 4]);
    assert!(activity.moves[0].checkable());
    assert_eq!(activity.moves[1].gone, [merged], "the merge is gone");
    assert_eq!(
        activity.moves[2].gone,
        [merged],
        "the purge names it as old"
    );
    // The purge rests on the purge statement of Daniel.
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert_eq!(rested.moved.entry.number(), 4);
    assert_eq!(rested.statements, [statement.hash()]);
    assert!(!rested.moved.checkable());
}

/// A transport to the hub that answers the record without the entry `gap`, and the held
/// statements as `held` leaves them.
struct Tampered<'a> {
    wire: &'a mut Wire,
    gap: Option<u64>,
    held: fn(&mut Vec<HeldStatement>),
}

/// The transport that answers the record without the entry of this number.
fn gap(wire: &mut Wire, number: u64) -> Tampered<'_> {
    Tampered {
        wire,
        gap: Some(number),
        held: |_| {},
    }
}

/// The transport that answers the held statements as `held` leaves them.
fn statements_as(wire: &mut Wire, held: fn(&mut Vec<HeldStatement>)) -> Tampered<'_> {
    Tampered {
        wire,
        gap: None,
        held,
    }
}

impl crate::transport::SignIn for Tampered<'_> {
    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.challenge()
    }

    fn answer_challenge(
        &mut self,
        request: &mut dyn io::Read,
    ) -> Result<crate::transport::SignedIn<'_>, TransportError> {
        self.wire.answer_challenge(request)
    }
}

impl Transport for Tampered<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.wire.refs()
    }

    fn fetch(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.wire.ref_update(request)
    }

    fn statements(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let mut bytes = Vec::new();
        match self.wire.statements(request)? {
            Answer::Message(mut body) => body.read_to_end(&mut bytes).unwrap(),
            error => return Ok(error),
        };
        let mut held = crate::protocol::held::read_held(&bytes).unwrap();
        (self.held)(&mut held);
        let bytes: Vec<u8> = held.iter().flat_map(HeldStatement::encode).collect();
        Ok(Answer::Message(Box::new(io::Cursor::new(bytes))))
    }

    fn record(&mut self, _: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let mut bytes = Vec::new();
        for entry in self.wire.side().entries() {
            if Some(entry.number()) != self.gap {
                bytes.extend(entry.encode());
            }
        }
        Ok(Answer::Message(Box::new(io::Cursor::new(bytes))))
    }
}

#[test]
fn a_record_with_a_gap_is_damage_and_no_report() {
    let (mut m, _) = merged();

    let error =
        m.f.clone
            .key_activity(
                &origin(),
                &mia().public(),
                Range::all(),
                &mut gap(&mut m.f.wire, 2),
                &human("daniel"),
                &AllowAll,
            )
            .unwrap_err();

    assert!(matches!(error, ActivityError::Chain(_)), "{error:?}");
    assert!(error.is_hub_damage());
}

#[test]
fn the_report_is_refused_without_the_authorizer_and_for_a_remote_that_does_not_exist() {
    let (mut m, _) = merged();
    let unknown = RemoteName::try_new("elsewhere").unwrap();

    let denied = m.f.clone.key_activity(
        &origin(),
        &mia().public(),
        Range::all(),
        &mut m.f.wire,
        &human("daniel"),
        &DenyAll,
    );
    let missing = m.f.clone.key_activity(
        &unknown,
        &mia().public(),
        Range::all(),
        &mut m.f.wire,
        &human("daniel"),
        &AllowAll,
    );

    assert!(matches!(
        denied,
        Err(ActivityError::Read(SubmitError::Denied { .. }))
    ));
    assert!(matches!(
        missing,
        Err(ActivityError::Read(SubmitError::NoSuchRemote(_)))
    ));
}

/// A statement of `signer` with this body, submitted to the hub past the transport.
fn submit(m: &Merging, body: Body, signer: &Seeded) -> StatementHash {
    let statement = Statement::sign(body, signer).unwrap();
    m.f.hub().submit(&statement);
    statement.hash()
}

#[test]
fn a_check_of_another_commit_carries_no_merge() {
    // The hub refuses an approval of another head than that of the opening, so only the
    // check can name another commit.
    let mut m = Merging::new();
    m.approve(true);
    let other = Checked::try_new(Some(repository_id()), m.root, None, CheckResult::Pass).unwrap();
    let other = submit(&m, Body::Check(other), &bot());
    m.merge().unwrap();

    let activity = report(&mut m.f, &bot(), Range::all()).unwrap();

    assert_eq!(activity.statements.len(), 2);
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert_eq!(rested.statements.len(), 1, "only the approval of the head");
    assert!(!rested.statements.contains(&other));
}

#[test]
fn a_statement_after_the_merge_is_reported_and_carries_nothing() {
    let (mut m, merged) = merged();
    let late = Checked::try_new(Some(repository_id()), merged, None, CheckResult::Pass).unwrap();
    let late = submit(&m, Body::Check(late), &bot());

    let all = report(&mut m.f, &bot(), Range::all()).unwrap();
    let after = report(&mut m.f, &bot(), range(4, None)).unwrap();
    let closed = report(&mut m.f, &bot(), range(1, Some(3))).unwrap();

    // The check was held after entry 3, the last one: an open range takes it.
    assert!(all.statements.iter().any(|held| held.hash() == late));
    assert_eq!(all.rested.len(), 1);
    assert!(!all.rested[0].statements.contains(&late));
    assert_eq!(after.statements.len(), 1);
    assert_eq!(after.statements[0].hash(), late);
    assert!(after.rested.is_empty());
    assert!(closed.statements.iter().all(|held| held.hash() != late));
}

#[test]
fn a_merge_after_the_range_that_rests_on_a_statement_in_it_is_reported() {
    let mut m = Merging::new();
    // The approval is held after entry 2, then Daniel pushes another branch as entry 3, and
    // the merge is entry 4.
    m.approve(true);
    let root = m.root;
    m.f.set("extra", root);
    let target = PushTarget::new(name("heads/extra"), Some(root));
    m.f.push_by(&daniel(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    m.merge().unwrap();
    assert_eq!(m.f.hub().entries().len(), 4);

    let activity = report(&mut m.f, &bot(), range(1, Some(3))).unwrap();

    // The approval lies in the range by the entry after it, and the merge after the range
    // rests on it.
    assert_eq!(activity.statements.len(), 1);
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert_eq!(rested.moved.entry.number(), 4);
    assert_eq!(rested.statements, [activity.statements[0].hash()]);
}

#[test]
fn an_entry_without_the_signature_of_the_hub_is_damage() {
    let (mut m, _) = merged();
    // The hub signs the next receipt with another key; the clone refuses it, and the entry
    // stays in the record of the hub.
    m.f.hub().rogue.set(true);
    let head = m.head;
    m.f.set("other", head);
    let target = PushTarget::new(name("heads/other"), Some(head));
    assert!(m.f.push_by(&mia(), &[target], PIECE_BYTES).is_err());
    m.f.hub().rogue.set(false);

    let error = report(&mut m.f, &mia(), Range::all()).unwrap_err();

    assert!(matches!(error, ActivityError::WrongHubKey(4)), "{error:?}");
    assert!(error.is_hub_damage());
}

#[test]
fn a_statement_that_names_an_entry_after_the_record_is_damage() {
    let (mut m, merged) = merged();
    let late = Checked::try_new(Some(repository_id()), merged, None, CheckResult::Pass).unwrap();
    submit(&m, Body::Check(late), &bot());

    // The record is answered without its last entry, which the check names.
    let error =
        m.f.clone
            .key_activity(
                &origin(),
                &bot().public(),
                Range::all(),
                &mut gap(&mut m.f.wire, 3),
                &human("daniel"),
                &AllowAll,
            )
            .unwrap_err();

    assert!(
        matches!(error, ActivityError::StatementOrder(_)),
        "{error:?}"
    );
    assert!(error.is_hub_damage());
}

/// The report of `key` on the held statements as `held` leaves them, as Daniel asks for it.
fn report_on(
    f: &mut Fixture,
    key: &Seeded,
    held: fn(&mut Vec<HeldStatement>),
) -> Result<KeyActivity, ActivityError> {
    f.clone.key_activity(
        &origin(),
        &key.public(),
        Range::all(),
        &mut statements_as(&mut f.wire, held),
        &human("daniel"),
        &AllowAll,
    )
}

#[test]
fn a_failed_check_and_a_run_on_the_head_alone_carry_no_merge() {
    let mut m = Merging::new();
    m.approve(true);
    let failed = Checked::try_new(
        Some(repository_id()),
        m.head,
        Some(m.root),
        CheckResult::Fail,
    )
    .unwrap();
    let failed = submit(&m, Body::Check(failed), &bot());
    let alone = Checked::try_new(Some(repository_id()), m.head, None, CheckResult::Pass).unwrap();
    let alone = submit(&m, Body::Check(alone), &bot());
    m.merge().unwrap();

    let activity = report(&mut m.f, &bot(), Range::all()).unwrap();

    assert_eq!(activity.statements.len(), 3);
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert!(!rested.statements.contains(&failed));
    assert!(!rested.statements.contains(&alone));
    assert_eq!(rested.statements.len(), 1, "only the approval");
}

#[test]
fn the_kind_of_each_statement_that_a_merge_rested_on_is_kept() {
    let (mut m, _) = merged();

    let ana = report(&mut m.f, &ana(), Range::all()).unwrap();

    let [check] = ana.statements.as_slice() else {
        panic!("one statement of Ana: {:?}", ana.statements);
    };
    assert!(matches!(check.statement().body(), Body::Check(_)));
    assert_eq!(ana.rested[0].statements, [check.hash()]);
    assert_eq!(ana.rested[0].evidence, m.opening);
}

#[test]
fn statements_whose_numbers_do_not_rise_are_damage() {
    let (mut m, _) = merged();

    let error = report_on(&mut m.f, &bot(), |held| held.reverse()).unwrap_err();

    assert!(
        matches!(error, ActivityError::StatementOrder(_)),
        "{error:?}"
    );
    assert!(error.is_hub_damage());
}

/// Leaves out the first statement, the opening of the pull request.
fn without_the_opening(held: &mut Vec<HeldStatement>) {
    held.remove(0);
}

#[test]
fn a_merge_that_the_hub_took_after_the_statements_were_read_asks_for_another_report() {
    // The statements all lie before the merge, entry 3; without the opening they show no sign
    // of it, as if the hub took the opening and the merge after they were read.
    let (mut m, _) = merged();

    let error = report_on(&mut m.f, &bot(), without_the_opening).unwrap_err();

    assert!(matches!(error, ActivityError::Moved(3)), "{error:?}");
    assert!(!error.is_hub_damage());
}

#[test]
fn a_merge_whose_evidence_the_hub_does_not_hold_before_it_is_damage() {
    // A statement after the merge shows that the statements reach past it, so the opening is
    // missing from them.
    let (mut m, merged) = merged();
    let late = Checked::try_new(Some(repository_id()), merged, None, CheckResult::Pass).unwrap();
    submit(&m, Body::Check(late), &bot());

    let error = report_on(&mut m.f, &bot(), without_the_opening).unwrap_err();

    assert!(matches!(error, ActivityError::Unheld(3)), "{error:?}");
    assert!(error.is_hub_damage());
}

#[test]
fn an_approval_of_another_pull_request_on_the_same_head_carries_no_merge() {
    let mut m = Merging::new();
    // Mia opens a second pull request on the same head from another branch, and the bot
    // approves both; the merge of the first rests only on its own approval.
    let head = m.head;
    m.f.set("twin", head);
    let target = PushTarget::new(name("heads/twin"), Some(head));
    m.f.push_by(&mia(), &[target], PIECE_BYTES)
        .unwrap()
        .unwrap();
    let twin = Opening::try_new(Some(repository_id()), branch("twin"), head, vec![], None).unwrap();
    let twin = submit(&m, Body::Opening(twin), &mia());
    let other = submit(
        &m,
        Body::Approval(Approval::new(Some(repository_id()), twin, head)),
        &bot(),
    );
    m.approve(true);
    m.merge().unwrap();

    let activity = report(&mut m.f, &bot(), Range::all()).unwrap();

    assert_eq!(activity.statements.len(), 2);
    let [rested] = activity.rested.as_slice() else {
        panic!("one move of `main`: {:?}", activity.rested);
    };
    assert!(!rested.statements.contains(&other));
    assert_eq!(
        rested.statements.len(),
        1,
        "only the approval of the merged opening"
    );
}

/// Seals the last statement again with the key of the hub, as if the hub had held it after
/// the first entry: its number still rises, and the entry it names falls.
fn named_earlier(held: &mut Vec<HeldStatement>) {
    let last = held.pop().unwrap();
    let lines = HubLines {
        record: 1,
        ..last.lines().clone()
    };
    held.push(HeldStatement::seal(last.statement().clone(), lines, &hub_key()).unwrap());
}

#[test]
fn statements_whose_entries_fall_are_damage() {
    let (mut m, _) = merged();

    let error = report_on(&mut m.f, &bot(), named_earlier).unwrap_err();

    assert!(
        matches!(error, ActivityError::StatementOrder(_)),
        "{error:?}"
    );
    assert!(error.is_hub_damage());
}
