//! Tests of the report on what a key did on a hub (ADR-003, STEMMA-314). The record and the
//! statements come from the [`Hub`] of the push tests through [`MemoryTransport`]: Mia pushes the
//! branch `feature` and opens a pull request, Ana checks its head, the agent `bot` approves it,
//! and Daniel merges it into `main` on the hub.

use super::*;
use crate::protocol::held::Range;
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

/// A transport to the hub that answers the record without its second entry.
struct Gap<'a>(&'a mut Wire);

impl Transport for Gap<'_> {
    fn refs(&mut self) -> Result<Answer<'_>, TransportError> {
        self.0.refs()
    }

    fn fetch(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.0.fetch(request)
    }

    fn ref_update(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.0.ref_update(request)
    }

    fn challenge(&mut self) -> Result<Answer<'_>, TransportError> {
        self.0.challenge()
    }

    fn answer_challenge(
        &mut self,
        request: &mut dyn io::Read,
    ) -> Result<crate::transport::SignedIn<'_>, TransportError> {
        self.0.answer_challenge(request)
    }

    fn statements(&mut self, request: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        self.0.statements(request)
    }

    fn record(&mut self, _: &mut dyn io::Read) -> Result<Answer<'_>, TransportError> {
        let mut bytes = Vec::new();
        for entry in self.0.side().entries() {
            if entry.number() != 2 {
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
                &mut Gap(&mut m.f.wire),
                &human("daniel"),
                &AllowAll,
            )
            .unwrap_err();

    assert!(matches!(error, ActivityError::Chain(_)), "{error:?}");
    assert!(error.is_damaged_record());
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
