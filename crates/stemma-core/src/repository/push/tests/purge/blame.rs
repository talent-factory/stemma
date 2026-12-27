//! Tests of a blame in a clone that holds a tip of a purge of the hub without the parent below it
//! (STEMMA-467): the lines that reach the missing parent are marked as boundary lines and nothing
//! of the walk that depends on them is stored; a missing parent below history that the hub still
//! serves stays damage.

use super::*;
use crate::history::HistoryError;
use crate::repository::blame::BLAME;
use crate::repository::derived::entry_path;
use crate::repository::{Blame, BlameError, HubPurge};
use crate::testutil::write_remote_ref;

/// The path of the file that the tests blame.
const TEXT: &str = "docs/text.md";

impl Purging {
    /// A commit of Daniel on `parent` whose file [`TEXT`] holds `text`, stored on the hub.
    fn text_on(&mut self, parent: CommitId, text: &str) -> CommitId {
        let register = register_of().encode();
        let files = self.m.f.files_with(&register, &[(TEXT, text)]);
        let commit = self.m.f.commit("daniel", &files, vec![parent]);
        self.upload(commit);
        commit
    }

    /// Purges `main` of the hub through `tips`, each the old and the new tip of one purge.
    fn purge_through(&mut self, tips: &[(CommitId, CommitId)]) {
        for &(old, new) in tips {
            let purge = Purge::try_new(Some(repository_id()), old, new, REASON).unwrap();
            let purge = Statement::sign(Body::Purge(purge), &daniel()).unwrap();
            self.submit(&purge).unwrap();
            self.send(vec![self.main_to(new, Some(purge.hash()))], &daniel())
                .unwrap();
        }
    }

    /// Fetches into the clone and returns the purges that the fetch recorded.
    fn fetch_purges(&mut self) -> Vec<HubPurge> {
        let clone = self.m.f.clone.clone();
        clone
            .fetch(&origin(), &mut self.m.f.wire, &human("ana"), &AllowAll)
            .unwrap()
            .purges
    }
}

/// Each line as its origin, its number there, and whether it is a boundary line.
fn lines(blame: &Blame) -> Vec<(CommitId, usize, bool)> {
    blame
        .lines()
        .iter()
        .map(|line| (line.origin(), line.origin_line(), line.is_boundary()))
        .collect()
}

fn stored(clone: &Repository, commit: CommitId) -> bool {
    entry_path(&clone.metadata_dir(), BLAME, commit, Some(TEXT.as_bytes())).is_file()
}

/// A clone that holds a tip of two purges of the hub without its parent (STEMMA-413).
struct Lost {
    p: Purging,
    clone: Repository,
    root: CommitId,
    /// The missing parent, with [`TEXT`] as `one`, `two`.
    between: CommitId,
    /// The tip of both purges on `between`, with [`TEXT`] as `one`, `two`, `three`.
    rewritten: CommitId,
    /// The object file of `between`, and its bytes, to put it back.
    path: std::path::PathBuf,
    object: Vec<u8>,
}

impl Lost {
    /// The first purge moves `main` to a rewritten history of two commits, the second one from
    /// there back to the root, so no reference of the hub reaches the rewritten commit any more.
    /// The clone fetches both purges after it lost the parent of the rewritten commit, as a crash
    /// while a batch is put in place can leave it.
    fn new() -> Self {
        let mut p = Purging::new();
        let (root, merged) = (p.root(), p.merged);
        let between = p.text_on(root, "one\ntwo\n");
        let rewritten = p.text_on(between, "one\ntwo\nthree\n");
        p.purge_through(&[(merged, rewritten), (rewritten, root)]);
        // A local branch of the clone names the new tip, so the check of the fetch finds every
        // listed commit complete without a read of the history below the own references.
        p.m.f.set("base", root);
        let clone = p.m.f.clone.clone();
        let path = clone.objects().object_path(&between.object_id());
        let object = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(p.fetch_purges().len(), 2);
        Self {
            p,
            clone,
            root,
            between,
            rewritten,
            path,
            object,
        }
    }

    /// A commit of the clone with `parents` whose file [`TEXT`] holds `text`; the hub never sees
    /// it.
    fn local(&self, parents: Vec<CommitId>, text: &str) -> CommitId {
        let register = register_of().encode();
        let files = self.p.m.f.files_with(&register, &[(TEXT, text)]);
        self.p.m.f.commit("mia", &files, parents)
    }
}

#[test]
fn a_blame_that_reaches_a_purge_tip_without_its_parent_marks_the_boundary_and_stores_nothing() {
    let lost = Lost::new();
    let (clone, between, rewritten) = (&lost.clone, lost.between, lost.rewritten);
    let above = lost.local(vec![rewritten], "zero\none\ntwo\nthree\n");
    // A commit above that leaves the file as it is takes the value of its parent.
    let unchanged = lost.local(vec![above], "zero\none\ntwo\nthree\n");

    // The lines that reach the missing parent are boundary lines of the rewritten commit, which
    // may have brought them or taken them from below; the line of the commit above is its own.
    let expected = [
        (above, 1, false),
        (rewritten, 1, true),
        (rewritten, 2, true),
        (rewritten, 3, true),
    ];
    assert_eq!(lines(&clone.blame(unchanged, TEXT).unwrap()), expected);
    assert_eq!(lines(&clone.blame(above, TEXT).unwrap()), expected);
    let before = clone.blame_before(above, TEXT).unwrap().unwrap();
    assert_eq!(lines(&before), expected[1..]);
    // The blame before the boundary itself is unknown: its first parent is missing.
    let error = clone.blame_before(rewritten, TEXT).unwrap_err();
    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::Missing { id, child: Some(child) })
                if id == between && child == rewritten
        ),
        "{error:?}"
    );
    // Neither the boundary nor a commit whose value took a line from it is stored.
    for commit in [rewritten, above, unchanged] {
        assert!(!stored(clone, commit), "{commit}");
    }

    // Once the clone holds the parent again, the blame is whole and stored.
    std::fs::write(&lost.path, &lost.object).unwrap();
    let blame = clone.blame(unchanged, TEXT).unwrap();
    assert_eq!(
        lines(&blame),
        [
            (above, 1, false),
            (between, 1, false),
            (between, 2, false),
            (rewritten, 3, false),
        ]
    );
    for commit in [between, rewritten, above, unchanged] {
        assert!(stored(clone, commit), "{commit}");
    }
}

#[test]
fn a_merge_with_a_parent_at_the_boundary_is_a_boundary_unless_an_earlier_parent_holds_the_blob() {
    let lost = Lost::new();
    let (clone, between) = (&lost.clone, lost.between);
    // A commit of the clone that holds the same file as the missing parent.
    let twin = lost.local(vec![lost.root], "one\ntwo\n");
    // The first parent with the same blob comes before the missing one: the merge takes its
    // value, which is whole and stored.
    let after_twin = lost.local(vec![twin, between], "one\ntwo\n");
    // The missing parent comes first and might hold the same blob: every line is a boundary.
    let after_gap = lost.local(vec![between, twin], "one\ntwo\n");
    // No parent holds the blob, and the missing one might have brought any line, also one that
    // the held parent explains: every line is a boundary.
    let changed = lost.local(vec![twin, between], "one\ntwo\nfour\n");

    let blame = clone.blame(after_twin, TEXT).unwrap();
    assert_eq!(lines(&blame), [(twin, 1, false), (twin, 2, false)]);
    assert!(stored(clone, after_twin));
    let blame = clone.blame(after_gap, TEXT).unwrap();
    assert_eq!(lines(&blame), [(after_gap, 1, true), (after_gap, 2, true)]);
    assert!(!stored(clone, after_gap));
    let blame = clone.blame(changed, TEXT).unwrap();
    assert_eq!(
        lines(&blame),
        [(changed, 1, true), (changed, 2, true), (changed, 3, true)]
    );
    assert!(!stored(clone, changed));
}

#[test]
fn a_parent_missing_below_a_remote_reference_of_the_clone_is_damage() {
    let lost = Lost::new();
    let (clone, between, rewritten) = (&lost.clone, lost.between, lost.rewritten);
    // A remote reference that the clone holds now reaches the missing parent, although no entry
    // of a purge recorded it: the hub still serves that history, so the parent is no boundary.
    write_remote_ref(&clone.metadata_dir(), "origin/heads/kept", rewritten);

    let error = clone.blame(rewritten, TEXT).unwrap_err();

    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::Missing { id, child: Some(child) })
                if id == between && child == rewritten
        ),
        "{error:?}"
    );
}

#[test]
fn a_parent_missing_below_history_that_the_hub_still_serves_is_damage() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    // The purge moves `main` to a rewritten history of two commits, and `main` stays there.
    let between = p.text_on(root, "one\n");
    let rewritten = p.text_on(between, "one\ntwo\n");
    p.purge_through(&[(merged, rewritten)]);
    let clone = p.m.f.clone.clone();
    assert_eq!(p.fetch_purges().len(), 1);
    // The clone loses the parent of the new tip afterwards, which the remote reference `main`
    // reaches: no boundary, but damage.
    std::fs::remove_file(clone.objects().object_path(&between.object_id())).unwrap();

    let error = clone.blame(rewritten, TEXT).unwrap_err();

    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::Missing { id, child: Some(child) })
                if id == between && child == rewritten
        ),
        "{error:?}"
    );
    assert!(!stored(&clone, rewritten));
}
