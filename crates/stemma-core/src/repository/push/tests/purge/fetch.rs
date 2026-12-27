//! Tests of a fetch after a purge of `main` on the hub (STEMMA-386, ADR-025): the fetch reports
//! the purge once and records its tips in the entry `fetch`, the selection leaves the void
//! statements out where the clone lacks the old history, and the local fold leaves out the
//! statements about removed commits, those that the clone made and those that it received.

use std::cell::Cell;
use std::collections::HashSet;

use super::*;
use crate::history::HistoryError;
use crate::object::{Blob, BlobId, ObjectId, Tree, TreeId};
use crate::oplog::ReceivedPurge;
use crate::refs::RefKind;
use crate::repository::accept::{reached_from_all, selection_of_fetch};
use crate::repository::{
    FetchStatementsError, Fetched, FollowPurgeError, HubPurge, Restored, TagPolicy, UnfollowedError,
};
use crate::store::{sealed, RawObject, StoreError};
use crate::testutil::DISK_MESSAGE;

impl Purging {
    /// Purges `main` of the hub back to the root, with `more` moves in the same update, and
    /// returns the record entry of the purge.
    fn purge_to_root(&mut self, more: Vec<Move>) -> RecordEntry {
        let root = self.root();
        let statement = self.statement(root, &daniel());
        self.submit(&statement).unwrap();
        let mut moves = vec![self.main_to(root, Some(statement.hash()))];
        moves.extend(more);
        self.send(moves, &daniel()).unwrap()
    }

    /// Fetches into `clone` from the hub.
    fn fetch_into(&mut self, clone: &Repository) -> Fetched {
        clone
            .fetch(&origin(), &mut self.m.f.wire, &human("ana"), &AllowAll)
            .unwrap()
    }

    /// Mia forks the branch `fork` from the merge that the purge removes, and opens a pull
    /// request of it on the hub. Returns the head and the opening.
    fn fork_and_open(&mut self) -> (CommitId, Statement) {
        let head = self.child_of("mia", self.merged, "docs/fork.md");
        self.create("heads/fork", head, &mia());
        let opening =
            Opening::try_new(Some(repository_id()), branch("fork"), head, vec![], None).unwrap();
        let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
        self.submit(&opening).unwrap();
        (head, opening)
    }
}

/// Another clone of the hub, made now in `dir`.
fn clone_in(dir: &TempDir, wire: &mut Wire) -> Repository {
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    Repository::clone_remote(
        dir.path().join("other"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap()
    .0
}

/// Whether `clone` holds the pull request of `opening` open, by the register of these tests.
fn holds_open(clone: &Repository, opening: &Statement) -> bool {
    clone
        .pull_requests(Some(&register_of()))
        .unwrap()
        .iter()
        .any(|pull| pull.id() == opening.hash() && pull.is_open())
}

fn format_of(clone: &Repository) -> String {
    std::fs::read_to_string(clone.metadata_dir().join("format")).unwrap()
}

#[test]
fn a_purge_between_two_fetches_is_reported_once_with_its_tips() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    let receipt = p.purge_to_root(vec![]);
    let clone = p.m.f.clone.clone();

    let fetched = p.fetch_into(&clone);

    // The purge is reported with its owner and its reason.
    assert_eq!(
        fetched.purges,
        [HubPurge {
            entry: receipt.number(),
            old: merged,
            new: root,
            owner: Identity::human("daniel").unwrap(),
            reason: REASON.to_owned(),
        }]
    );
    // The entry `fetch` records the old and the new tip in its line `purge`, the new format.
    let entry = fetched.entry.unwrap();
    let change = entry.change().unwrap();
    assert_eq!(
        change.purges(),
        [ReceivedPurge {
            old: merged,
            new: root,
            actor: Identity::human("daniel").unwrap(),
        }]
    );
    let text = String::from_utf8(entry.encode()).unwrap();
    assert!(
        text.contains(&format!("purge {merged} {root} human daniel\n")),
        "{text}"
    );
    assert_eq!(format_of(&clone), "stemma-repository 28\n");
    let read = clone.oplog().verify().unwrap();
    assert_eq!(read.last(), Some(&entry));

    // The next fetch finds the purge before the record entry of its remote reference `main`,
    // and neither reports nor records it again.
    let again = p.fetch_into(&clone);
    assert!(again.purges.is_empty());
    assert!(again.entry.is_none());
    let fresh = p.child_of("mia", root, "docs/fresh.md");
    p.create("heads/fresh", fresh, &mia());
    let later = p.fetch_into(&clone);
    assert!(later.purges.is_empty());
    assert!(later.entry.unwrap().change().unwrap().purges().is_empty());
}

#[test]
fn a_clone_that_never_held_the_old_tip_records_the_purge_and_a_new_clone_does_not() {
    // Ana clones while the pull request is open, before the merge: her clone never holds the
    // merge that the purge removes.
    let mut m = Merging::new();
    m.approve(true);
    let dir = TempDir::new();
    let other = clone_in(&dir, &mut m.f.wire);
    let merged = m.merge().unwrap().commit;
    let mut p = Purging { m, merged };
    let root = p.root();
    p.purge_to_root(vec![]);

    let fetched = p.fetch_into(&other);

    let [purge] = fetched.purges.as_slice() else {
        panic!("one purge: {:?}", fetched.purges);
    };
    assert_eq!((purge.old, purge.new), (merged, root));
    assert_eq!(other.objects().get_commit(&merged).unwrap(), None);
    // The line names a commit that the clone does not hold, and the log still verifies.
    other.oplog().verify().unwrap();
    let entries = other.oplog().entries().unwrap();
    other
        .verify_statements(&entries, Some(&register_of()))
        .unwrap();
    // A clone made after the purge held nothing of the old history: it records no purge.
    let later = TempDir::new();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    let (_, cloned) = Repository::clone_remote(
        later.path().join("later"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        &mut p.m.f.wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap();
    assert!(cloned.purges.is_empty());
    assert!(cloned.entry.unwrap().change().unwrap().purges().is_empty());
}

#[test]
fn the_local_fold_and_the_hub_judge_a_void_pull_request_alike() {
    let mut p = Purging::new();
    let (head, opening) = p.fork_and_open();
    // Daniel's clone made the opening itself; Ana's clone received it with a fetch.
    let entry = PullEntry::open(now(), human("mia"), branch("fork"), head, vec![], None).unwrap();
    by_hand::pull_naming(&p.m.f.clone, &human("mia"), entry, &opening);
    let dir = TempDir::new();
    let other = clone_in(&dir, &mut p.m.f.wire);
    let own = p.m.f.clone.clone();
    assert!(holds_open(&own, &opening));
    assert!(holds_open(&other, &opening));

    p.purge_to_root(vec![p.move_to("heads/fork", None)]);

    // The hub no longer knows the pull request: its head reaches the removed merge.
    let approval = Approval::new(Some(repository_id()), opening.hash(), head);
    let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();
    assert_eq!(
        statement_refusal(p.submit(&approval)),
        StatementRefusal::NoPull
    );
    // Neither clone counts it after the fetch that recorded the purge.
    p.fetch_into(&own);
    p.fetch_into(&other);
    assert!(!holds_open(&own, &opening));
    assert!(!holds_open(&other, &opening));
    for clone in [&own, &other] {
        assert!(
            clone
                .pull_requests(Some(&register_of()))
                .unwrap()
                .iter()
                .all(|pull| pull.id() != opening.hash()),
            "the pull request is unknown, as on the hub"
        );
    }
    // The merged pull request of the feature does not reach the removed merge and stays. Ana's
    // clone came after its merge, so the selection never brought it there.
    let merged_pull = p.m.opening;
    assert!(own
        .pull_requests(Some(&register_of()))
        .unwrap()
        .iter()
        .any(|pull| pull.id() == merged_pull));
}

#[test]
fn two_purges_are_recorded_in_order_and_a_clone_without_the_old_tip_judges_by_its_former_tip() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    let (_, opening) = p.fork_and_open();
    // Ana fetches the opening while `main` is at the merge.
    let dir = TempDir::new();
    let other = clone_in(&dir, &mut p.m.f.wire);
    assert!(holds_open(&other, &opening));
    // A first purge moves `main` from the merge to a child of it, which removes nothing; a
    // second one moves it from that child back to the root and deletes the fork.
    let child = p.child_of("daniel", merged, "docs/child.md");
    let first = Purge::try_new(Some(repository_id()), merged, child, REASON).unwrap();
    let first = Statement::sign(Body::Purge(first), &daniel()).unwrap();
    p.submit(&first).unwrap();
    let one = p
        .send(vec![p.main_to(child, Some(first.hash()))], &daniel())
        .unwrap();
    // Daniel's clone fetches between the two purges.
    let own = p.m.f.clone.clone();
    let between = p.fetch_into(&own);
    assert_eq!(between.purges.len(), 1);
    assert_eq!(between.purges[0].entry, one.number());

    let second = Purge::try_new(Some(repository_id()), child, root, "the second key").unwrap();
    let second = Statement::sign(Body::Purge(second), &daniel()).unwrap();
    p.submit(&second).unwrap();
    let two = p
        .send(
            vec![
                p.main_to(root, Some(second.hash())),
                p.move_to("heads/fork", None),
            ],
            &daniel(),
        )
        .unwrap();

    // Daniel's clone records the second purge alone.
    let after = p.fetch_into(&own);
    assert_eq!(
        after
            .purges
            .iter()
            .map(|purge| purge.entry)
            .collect::<Vec<_>>(),
        [two.number()]
    );
    assert_eq!(after.purges[0].reason, "the second key");
    assert_eq!(after.entry.unwrap().change().unwrap().purges().len(), 1);
    // Ana's clone records both, in the order of the record.
    let fetched = p.fetch_into(&other);
    assert_eq!(
        fetched
            .purges
            .iter()
            .map(|purge| (purge.entry, purge.old, purge.new))
            .collect::<Vec<_>>(),
        [(one.number(), merged, child), (two.number(), child, root)]
    );
    let change = fetched.entry.as_ref().unwrap().change().unwrap();
    assert_eq!(change.purges().len(), 2);
    // Ana never held the child, the old tip of the second purge. The fork reaches the merge,
    // which the remote reference `main` named before the fetch, so the second purge voids it.
    assert_eq!(other.objects().get_commit(&child).unwrap(), None);
    assert!(!holds_open(&other, &opening));
    assert!(!holds_open(&own, &opening));
}

#[test]
fn a_clone_without_the_old_history_does_not_get_the_void_statements() {
    let mut p = Purging::new();
    let (_, opening) = p.fork_and_open();
    p.purge_to_root(vec![p.move_to("heads/fork", None)]);
    // The hub still holds the old objects; a clone made now does not get them, as a clone that
    // purged itself no longer holds them.
    let dir = TempDir::new();
    let address = RemoteAddress::try_new("https://hub.example/talent-factory/stemma").unwrap();
    let (fresh, fetched) = Repository::clone_remote(
        dir.path().join("fresh"),
        &InitOptions::default(),
        &origin(),
        &RemoteSetup::new(address),
        &mut p.m.f.wire,
        &human("ana"),
        &AllowAll,
    )
    .unwrap();
    assert_eq!(fresh.objects().get_commit(&p.merged).unwrap(), None);

    // Where an absent commit counted as kept, the opening came back; the fetch judges it by what
    // the listed references reach, and leaves it out.
    let range = crate::protocol::held::Range::try_new(1, None).unwrap();
    let held = held_in(
        &mut *p.hub().statements.borrow_mut(),
        &range,
        ReadAccess::Granted,
    )
    .unwrap();
    let without_live =
        statements_of_open_pulls(&held, &p.hub().entries(), &register_of(), fresh.objects());
    assert!(without_live.iter().any(|one| one.hash() == opening.hash()));
    assert!(!fetched.statements.contains(&opening.hash()));
    assert!(!holds_open(&fresh, &opening));
}

#[test]
fn a_restore_of_the_entry_brings_the_purge_back_for_the_next_fetch() {
    let mut p = Purging::new();
    let merged = p.merged;
    p.purge_to_root(vec![]);
    let clone = p.m.f.clone.clone();
    let entry = p.fetch_into(&clone).entry.unwrap();
    assert_eq!(entry.change().unwrap().purges().len(), 1);

    let restored = clone
        .restore(entry.number(), false, &human("daniel"), &AllowAll)
        .unwrap();

    // The restore moves the remote references back and names no purge.
    let Restored::Done { entry: undone, .. } = restored else {
        panic!("the restore moved the remote references");
    };
    assert!(undone.change().unwrap().purges().is_empty());
    assert_eq!(p.m.f.remote("heads/main").unwrap().commit, merged);
    // The remote reference `main` lies before the purge again, so the next fetch records it.
    let again = p.fetch_into(&clone);
    assert_eq!(again.purges.len(), 1);
    assert_eq!(again.entry.unwrap().change().unwrap().purges().len(), 1);
}

#[test]
fn a_second_purge_that_removes_the_new_tip_of_the_first_keeps_the_history_of_main() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    // Mia forks from the root, which both purges keep, and opens a pull request.
    let head = p.child_of("mia", root, "docs/side.md");
    p.create("heads/side", head, &mia());
    let opening =
        Opening::try_new(Some(repository_id()), branch("side"), head, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    p.submit(&opening).unwrap();
    let dir = TempDir::new();
    let other = clone_in(&dir, &mut p.m.f.wire);
    assert!(holds_open(&other, &opening));
    // The first purge moves `main` to a rewritten commit, the second one from there to the
    // root: the new tip of the first is removed by the second, and Ana never holds it.
    let rewritten = p.rewritten(&register_of().encode());
    for (old, new) in [(merged, rewritten), (rewritten, root)] {
        let purge = Purge::try_new(Some(repository_id()), old, new, REASON).unwrap();
        let purge = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
        p.submit(&purge).unwrap();
        p.send(vec![p.main_to(new, Some(purge.hash()))], &daniel())
            .unwrap();
    }

    let fetched = p.fetch_into(&other);

    assert_eq!(fetched.purges.len(), 2);
    assert_eq!(other.objects().get_commit(&rewritten).unwrap(), None);
    // The pull request reaches only the root, which `main` still reaches: it counts on the hub
    // and in the clone alike.
    let approval = Approval::new(Some(repository_id()), opening.hash(), head);
    let approval = Statement::sign(Body::Approval(approval), &bot()).unwrap();
    p.submit(&approval).unwrap();
    assert!(holds_open(&other, &opening));
}

mod follow;

/// A store that serves `left` reads (`get` and `contains`) and fails every read after them, so
/// that one judgement of the void statements can succeed and a second one fail.
struct FailingAfter<'a> {
    inner: &'a dyn ObjectStore,
    left: Cell<usize>,
}

impl FailingAfter<'_> {
    /// Takes one read from the budget, or fails once it is spent.
    fn read(&self) -> Result<(), StoreError> {
        let left = self
            .left
            .get()
            .checked_sub(1)
            .ok_or_else(|| StoreError::Io {
                operation: "read the object file",
                path: std::path::PathBuf::from("objects/b3/00/faulty"),
                source: std::io::Error::other(DISK_MESSAGE),
            })?;
        self.left.set(left);
        Ok(())
    }
}

impl sealed::Sealed for FailingAfter<'_> {}

impl ObjectStore for FailingAfter<'_> {
    fn put_blob(&self, blob: &Blob) -> Result<BlobId, StoreError> {
        self.inner.put_blob(blob)
    }

    fn put_tree(&self, tree: &Tree) -> Result<TreeId, StoreError> {
        self.inner.put_tree(tree)
    }

    fn put_commit(&self, commit: &Commit) -> Result<CommitId, StoreError> {
        self.inner.put_commit(commit)
    }

    fn get(&self, id: &ObjectId) -> Result<Option<RawObject>, StoreError> {
        self.read()?;
        self.inner.get(id)
    }

    fn contains(&self, id: &ObjectId) -> Result<bool, StoreError> {
        self.read()?;
        self.inner.contains(id)
    }
}

#[test]
fn a_failing_store_fails_the_selection_of_a_fetch_and_voids_for_the_public_one() {
    let mut p = Purging::new();
    let head = p.m.head;
    let merged_pull = p.m.opening;
    // Mia opens a pull request on the head of the merged one; the purge back to that head keeps
    // both, so a store that serves every read voids neither.
    let side = p.child_of("mia", head, "docs/side.md");
    p.create("heads/side", side, &mia());
    let opening =
        Opening::try_new(Some(repository_id()), branch("side"), side, vec![], None).unwrap();
    let opening = Statement::sign(Body::Opening(opening), &mia()).unwrap();
    p.submit(&opening).unwrap();
    let statement = p.statement(head, &daniel());
    p.submit(&statement).unwrap();
    p.send(vec![p.main_to(head, Some(statement.hash()))], &daniel())
        .unwrap();

    let range = crate::protocol::held::Range::try_new(1, None).unwrap();
    let held = held_in(
        &mut *p.hub().statements.borrow_mut(),
        &range,
        ReadAccess::Granted,
    )
    .unwrap();
    let entries = p.hub().entries();
    let store = p.hub().repository.objects();
    // What the references of the hub reach, as the fetch of a clone passes it after a purge.
    let live = reached_from_all(store, [head, side]).unwrap();
    // Whether the opening is selected and the merge named, where the store fails after `left`
    // reads, or `None` where the selection failed, and how many reads the selection took.
    let verdict = |left: usize, live: Option<&HashSet<CommitId>>| {
        let failing = FailingAfter {
            inner: store,
            left: Cell::new(left),
        };
        let selection = selection_of_fetch(&held, &entries, &register_of(), &failing, live);
        let verdict = selection.ok().map(|selection| {
            let selected = selection
                .statements
                .iter()
                .any(|one| one.hash() == opening.hash());
            let merged = selection
                .merges
                .iter()
                .any(|merge| merge.pull == merged_pull);
            (selected, merged)
        });
        (verdict, left - failing.left.get())
    };
    for live in [None, Some(&live)] {
        // A store that fails at once fails the selection of a fetch (STEMMA-405), one that
        // serves every read voids nothing.
        assert_eq!(verdict(0, live).0, None);
        let (whole, reads) = verdict(usize::MAX, live);
        assert_eq!(
            whole,
            Some((true, true)),
            "a store that serves every read voids nothing"
        );
        // Wherever the store fails, the selection fails, or the opening and the merge get one
        // verdict (STEMMA-400).
        for left in 0..=reads {
            if let (Some((selected, merged)), _) = verdict(left, live) {
                assert_eq!(
                    selected,
                    merged,
                    "after {left} reads, live {}",
                    live.is_some()
                );
            }
        }
    }
    // The public selection has no way to report the error, so a store that fails at once voids
    // every statement before the purge that names a commit, the opening with them.
    let failing = FailingAfter {
        inner: store,
        left: Cell::new(0),
    };
    let selected = statements_of_open_pulls(&held, &entries, &register_of(), &failing);
    assert!(!selected.iter().any(|one| one.hash() == opening.hash()));
}

#[test]
fn a_fetch_whose_store_fails_while_it_judges_the_void_statements_moves_nothing() {
    let mut p = Purging::new();
    // Mia opens a pull request of a branch that forks from the merge, and the purge deletes the
    // branch: no listed reference and no reference of the clone reaches its head, which only the
    // judgement of the void statements reads, for the opening that names it.
    let (head, _) = p.fork_and_open();
    p.purge_to_root(vec![p.move_to("heads/fork", None)]);
    let clone = p.m.f.clone.clone();
    // A local branch names the new tip, so the check of the fetch finds every listed commit
    // complete without a read of the history below the own references.
    p.m.f.set("base", p.root());
    // The file of the head is damaged; the clone reads it nowhere else in the fetch.
    let path = clone.objects().object_path(&head.object_id());
    // Object files are read-only, so the damaged one replaces it.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"not an object").unwrap();
    let remotes = |name: &str| RemoteRefName {
        remote: origin(),
        kind: RefKind::Branch,
        name: BranchName::try_new(name).unwrap(),
    };
    let refs = |clone: &Repository| {
        ["main", "feature", "fork"].map(|name| clone.refs().remote_ref(&remotes(name)).unwrap())
    };
    // The walk of what the listed references reach fails with the same variant; it reads the
    // clone whole here, so only the judgement of the void statements can fail the fetch.
    assert_eq!(p.hub().branch("fork"), None);
    let listed = ["main", "feature"].map(|name| p.hub().branch(name).unwrap());
    reached_from_all(clone.objects(), listed).unwrap();
    let before = refs(&clone);
    let entries = clone.oplog().entries().unwrap();

    let error = clone
        .fetch(&origin(), &mut p.m.f.wire, &human("ana"), &AllowAll)
        .unwrap_err();

    assert!(
        matches!(&error, FetchError::Statements(inner)
            if matches!(**inner, FetchStatementsError::History(_))),
        "{error:?}"
    );
    assert!(error.entry().is_none());
    // Neither the remote references nor the log moved (STEMMA-405).
    assert_eq!(refs(&clone), before);
    assert_eq!(clone.oplog().entries().unwrap(), entries);
}

#[test]
fn a_clone_that_holds_a_purge_tip_without_its_parent_voids_what_the_kept_history_does_not_reach() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    // Mia opens a pull request of a branch at the root, which both purges keep, and one of a
    // branch that forks from the merge, which the first purge removes.
    p.create("heads/side", root, &mia());
    let side = Opening::try_new(Some(repository_id()), branch("side"), root, vec![], None).unwrap();
    let side = Statement::sign(Body::Opening(side), &mia()).unwrap();
    p.submit(&side).unwrap();
    // The clone fetches it before the purges, so its fold places the opening before them.
    let clone = p.m.f.clone.clone();
    p.fetch_into(&clone);
    let (_, fork) = p.fork_and_open();
    // A third branch has a commit of its own on the root. The walk would keep its opening, as
    // its head reaches no removed commit, but the kept history does not reach the head.
    let own = p.child_of("mia", root, "docs/own.md");
    p.create("heads/own", own, &mia());
    let own = Opening::try_new(Some(repository_id()), branch("own"), own, vec![], None).unwrap();
    let own = Statement::sign(Body::Opening(own), &mia()).unwrap();
    p.submit(&own).unwrap();
    // The first purge moves `main` to a rewritten history of two commits, the second one from
    // there back to the root.
    let between = p.child_of("daniel", root, "docs/between.md");
    let rewritten = p.child_of("daniel", between, "docs/rewritten.md");
    // A commit of the clone that forks below the rewritten commit, from its parent.
    let below = p.child_of("mia", between, "docs/below.md");
    let tips = [(merged, rewritten), (rewritten, root)];
    for (index, (old, new)) in tips.into_iter().enumerate() {
        let purge = Purge::try_new(Some(repository_id()), old, new, REASON).unwrap();
        let purge = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
        p.submit(&purge).unwrap();
        let mut moves = vec![p.main_to(new, Some(purge.hash()))];
        if index == 0 {
            moves.push(p.move_to("heads/fork", None));
        }
        p.send(moves, &daniel()).unwrap();
    }
    // A local branch of the clone names the new tip, so the check of the fetch finds every
    // listed commit complete without a read of the history below the own references.
    p.m.f.set("base", root);
    // The clone holds the rewritten commit, a tip of both purges, without its parent, as a
    // crash while a batch is put in place can leave it; no reference of the hub reaches the
    // parent any more, so the fetch does not bring it back.
    std::fs::remove_file(clone.objects().object_path(&between.object_id())).unwrap();
    assert!(clone.objects().get_commit(&rewritten).unwrap().is_some());
    let range = crate::protocol::held::Range::try_new(1, None).unwrap();
    let held = held_in(
        &mut *p.hub().statements.borrow_mut(),
        &range,
        ReadAccess::Granted,
    )
    .unwrap();
    let entries = p.hub().entries();
    // What the listed references of the hub reach, as the fetch passes it.
    let listed = ["main", "feature", "side", "own"].map(|name| p.hub().branch(name).unwrap());
    let live = reached_from_all(clone.objects(), listed).unwrap();

    // The walks of the tips cannot judge the cuts, so the selection voids every statement before
    // them that names a commit outside the kept history, and no more (STEMMA-413).
    let selection = selection_of_fetch(
        &held,
        &entries,
        &register_of(),
        clone.objects(),
        Some(&live),
    )
    .unwrap();
    let selected = |opening: &Statement| {
        selection
            .statements
            .iter()
            .any(|one| one.hash() == opening.hash())
    };
    assert!(selected(&side));
    assert!(!selected(&fork));
    // The cost of the rule (ADR-025): an opening that the walk would keep is void as well.
    assert!(!selected(&own));
    // The public selection has no list, so it cannot rule out that a listed reference reaches
    // the missing parent, and voids every statement before the purges.
    let public = statements_of_open_pulls(&held, &entries, &register_of(), clone.objects());
    let names = |opening: &Statement| public.iter().any(|one| one.hash() == opening.hash());
    assert!(!names(&side) && !names(&fork) && !names(&own));
    // The selection names both purges as unjudged: the rewritten commit is the new tip of the
    // first and the old tip of the second, and its parent is missing.
    let unjudged: Vec<_> = selection
        .unjudged
        .iter()
        .map(|cut| (cut.old, cut.new))
        .collect();
    assert_eq!(unjudged, tips);

    // The fetch goes on and records both purges, where it failed before, and reports that it
    // could not judge them (STEMMA-466).
    let fetched = p.fetch_into(&clone);
    assert_eq!(fetched.purges.len(), 2);
    let reported: Vec<_> = fetched
        .unjudged
        .iter()
        .map(|purge| (purge.old, purge.new))
        .collect();
    assert_eq!(reported, tips);
    let numbers: Vec<_> = fetched.purges.iter().map(|purge| purge.entry).collect();
    let unjudged_numbers: Vec<_> = fetched.unjudged.iter().map(|purge| purge.entry).collect();
    assert_eq!(unjudged_numbers, numbers);
    // A later fetch names them again, as the gap stays, although it records no purge.
    let again = p.fetch_into(&clone);
    assert!(again.purges.is_empty());
    assert_eq!(again.unjudged, fetched.unjudged);
    // The fold of the clone judges by the same rule, also for the opening that an earlier
    // fetch placed before the purges, and the plan of a local purge can read its verdict.
    assert!(!holds_open(&clone, &fork));
    assert!(!holds_open(&clone, &own));
    assert!(holds_open(&clone, &side));
    let log = clone.oplog().entries().unwrap();
    assert!(clone.evidence_and_void(&log, None).unwrap().1.is_ok());
    // The guard lets a commit on the kept history through, and refuses one that reaches the
    // old history or the missing parent below it.
    clone
        .refuse_unfollowed(&[p.hub().branch("own").unwrap()])
        .unwrap();
    for commit in [rewritten, below] {
        let refused = clone.refuse_unfollowed(&[commit]).unwrap_err();
        assert!(
            matches!(refused, UnfollowedError::Refused(_)),
            "{refused:?}"
        );
    }
    // The follow cannot rewrite a commit without its parent and refuses with its own error,
    // which names the first purge, the missing commit, and a new clone as the way out
    // (STEMMA-466).
    let follow = clone.plan_follow(&origin(), &human("ana"), &AllowAll, TagPolicy::Refuse);
    let Err(FollowPurgeError::Unjudged(gap)) = &follow else {
        panic!("{follow:?}");
    };
    assert_eq!((gap.purge.old, gap.purge.new), (merged, rewritten));
    assert_eq!((gap.missing, gap.child), (between, rewritten));
    assert_eq!(gap.remote, origin());
    let error = follow.unwrap_err();
    assert!(!error.made());
    let message = error.to_string();
    assert!(message.contains(&between.to_string()), "{message}");
    assert!(message.contains("make a new clone of the hub"), "{message}");
}

#[test]
fn a_clone_that_lacks_a_parent_below_a_listed_tip_of_a_purge_fails_the_fetch() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    // The purge moves `main` to a rewritten history of two commits, and `main` stays there.
    let between = p.child_of("daniel", root, "docs/between.md");
    let rewritten = p.child_of("daniel", between, "docs/rewritten.md");
    let purge = Purge::try_new(Some(repository_id()), merged, rewritten, REASON).unwrap();
    let purge = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
    p.submit(&purge).unwrap();
    p.send(vec![p.main_to(rewritten, Some(purge.hash()))], &daniel())
        .unwrap();
    let below = p.child_of("mia", between, "docs/below.md");
    // The clone fetches the purge whole, and loses the parent of the new tip afterwards, which
    // the hub still serves.
    let clone = p.m.f.clone.clone();
    assert_eq!(p.fetch_into(&clone).purges.len(), 1);
    std::fs::remove_file(clone.objects().object_path(&between.object_id())).unwrap();
    let refs = |clone: &Repository| clone.refs().remote_refs().unwrap();
    let before = refs(&clone);

    // The guard reports the damage below the remote reference `main` instead of judging a
    // commit that reaches it (STEMMA-413).
    let guarded = clone.refuse_unfollowed(&[below]).unwrap_err();
    assert!(
        matches!(
            guarded,
            UnfollowedError::History(HistoryError::Missing { .. })
        ),
        "{guarded:?}"
    );

    let error = clone
        .fetch(&origin(), &mut p.m.f.wire, &human("ana"), &AllowAll)
        .unwrap_err();

    // The history that a listed reference reaches is damaged, not unjudged (STEMMA-413).
    assert!(
        matches!(&error, FetchError::Statements(inner)
            if matches!(**inner, FetchStatementsError::History(HistoryError::Missing { .. }))),
        "{error:?}"
    );
    assert_eq!(refs(&clone), before);
}
