//! Tests of a blame in a clone that holds a tip of a purge of the hub without the parent below it
//! (STEMMA-467): the lines that reach the missing parent are marked as boundary lines and nothing
//! of the walk that depends on them is stored; a missing parent below history that the hub still
//! serves stays damage.

use super::*;
use crate::history::HistoryError;
use crate::repository::blame::BLAME;
use crate::repository::derived::entry_path;
use crate::repository::{Blame, BlameError, BlameLine, HubPurge};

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

#[test]
fn a_blame_that_reaches_a_purge_tip_without_its_parent_marks_the_boundary_and_stores_nothing() {
    let mut p = Purging::new();
    let (root, merged) = (p.root(), p.merged);
    // The first purge moves `main` to a rewritten history of two commits, the second one from
    // there back to the root, so no reference of the hub reaches the rewritten commit any more.
    let between = p.text_on(root, "one\ntwo\n");
    let rewritten = p.text_on(between, "one\ntwo\nthree\n");
    // A commit of the clone on the rewritten one, which the hub never sees.
    let register = register_of().encode();
    let files =
        p.m.f
            .files_with(&register, &[(TEXT, "zero\none\ntwo\nthree\n")]);
    let above = p.m.f.commit("mia", &files, vec![rewritten]);
    p.purge_through(&[(merged, rewritten), (rewritten, root)]);
    // A local branch of the clone names the new tip, so the check of the fetch finds every
    // listed commit complete without a read of the history below the own references.
    p.m.f.set("base", root);
    // The clone holds the rewritten commit, a tip of both purges, without its parent, as a crash
    // while a batch is put in place can leave it (STEMMA-413).
    let clone = p.m.f.clone.clone();
    let path = clone.objects().object_path(&between.object_id());
    let object = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(p.fetch_purges().len(), 2);

    // The lines that reach the missing parent are boundary lines of the rewritten commit, which
    // may have brought them or taken them from below; the line of the commit above is its own.
    let blame = clone.blame(above, TEXT).unwrap();
    assert_eq!(
        lines(&blame),
        [
            (above, 1, false),
            (rewritten, 1, true),
            (rewritten, 2, true),
            (rewritten, 3, true),
        ]
    );
    let before = clone.blame_before(above, TEXT).unwrap().unwrap();
    assert!(before.lines().iter().all(BlameLine::is_boundary));
    // Neither the boundary nor the commit whose value took a line from it is stored.
    assert!(!stored(&clone, rewritten));
    assert!(!stored(&clone, above));

    // Once the clone holds the parent again, the blame is whole and stored.
    std::fs::write(&path, object).unwrap();
    let blame = clone.blame(above, TEXT).unwrap();
    assert_eq!(
        lines(&blame),
        [
            (above, 1, false),
            (between, 1, false),
            (between, 2, false),
            (rewritten, 3, false),
        ]
    );
    for commit in [between, rewritten, above] {
        assert!(stored(&clone, commit), "{commit}");
    }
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
