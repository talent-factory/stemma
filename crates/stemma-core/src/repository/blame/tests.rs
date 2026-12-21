use std::fs;

use super::*;
use crate::change::sample_change;
use crate::failure::{Classify, FailureKind};
use crate::object::{Blob, Commit, Commit2, FileMode, Tree, TreeEntry};
use crate::repository::derived::entry_path;
use crate::repository::InitOptions;
use crate::testutil::TempDir;
use crate::{Actor, AllowAll};

fn actor() -> Actor {
    Actor::human("daniel").unwrap()
}

fn bare(dir: &TempDir) -> Repository {
    Repository::init_bare(dir.path().join("hub"), &actor(), &AllowAll).unwrap()
}

/// A file of a test tree: its path and its content.
type File<'a> = (&'a str, &'a [u8]);

/// Stores a tree with the files `files`, each a path and its content. A path with `/` makes the
/// directories on the way.
fn tree(store: &dyn ObjectStore, files: &[(&str, &[u8])]) -> TreeId {
    let mut entries = Vec::new();
    let mut directories: Vec<(&str, Vec<File<'_>>)> = Vec::new();
    for (path, content) in files {
        match path.split_once('/') {
            Some((directory, rest)) => {
                match directories.iter_mut().find(|(name, _)| *name == directory) {
                    Some((_, below)) => below.push((rest, content)),
                    None => directories.push((directory, vec![(rest, content)])),
                }
            }
            None => {
                let blob = store.put_blob(&Blob::new(content.to_vec())).unwrap();
                entries.push(TreeEntry::file(*path, FileMode::File, blob).unwrap());
            }
        }
    }
    for (name, below) in directories {
        entries.push(TreeEntry::directory(name, tree(store, &below)).unwrap());
    }
    store.put_tree(&Tree::try_new(entries).unwrap()).unwrap()
}

/// Stores a commit of `files` with `parents`; `time` makes it unique.
fn commit(
    repository: &Repository,
    parents: &[CommitId],
    time: i64,
    files: &[(&str, &[u8])],
) -> CommitId {
    let store = repository.objects();
    let commit = Commit::try_new(
        tree(store, files),
        parents.to_vec(),
        sample_change(),
        actor(),
        time,
        format!("commit {time}"),
    )
    .unwrap();
    store.put_commit(&commit).unwrap()
}

/// The origin of each line as (commit, line number).
fn origins(blame: &Blame) -> Vec<(CommitId, usize)> {
    blame
        .lines()
        .iter()
        .map(|line| (line.origin(), line.origin_line()))
        .collect()
}

fn entry_exists(repository: &Repository, commit: CommitId, path: &str) -> bool {
    entry_path(
        &repository.metadata_dir(),
        BLAME,
        commit,
        Some(path.as_bytes()),
    )
    .is_file()
}

#[test]
fn each_line_comes_from_the_commit_that_brought_it() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a.txt", b"one\ntwo\nthree\n")]);
    let second = commit(&repository, &[first], 2, &[("a.txt", b"one\nTWO\nthree\n")]);
    let third = commit(
        &repository,
        &[second],
        3,
        &[("a.txt", b"zero\none\nTWO\nthree\nfour")],
    );
    let blame = repository.blame(third, "a.txt").unwrap();
    assert_eq!(blame.commit(), third);
    assert_eq!(blame.path(), "a.txt");
    assert_eq!(
        origins(&blame),
        [(third, 1), (first, 1), (second, 2), (first, 3), (third, 5)]
    );
    let contents: Vec<&[u8]> = blame.lines().iter().map(BlameLine::content).collect();
    assert_eq!(
        contents,
        [&b"zero\n"[..], b"one\n", b"TWO\n", b"three\n", b"four"]
    );
}

#[test]
fn a_cold_and_a_warm_cache_give_the_same_blame() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("src/a.rs", b"a\nb\nc\n")]);
    let second = commit(&repository, &[first], 2, &[("src/a.rs", b"a\nB\nc\n")]);
    let third = commit(
        &repository,
        &[second],
        3,
        &[("src/a.rs", b"a\nB\nc\n"), ("other", b"x\n")],
    );
    let cold = repository.blame(third, "src/a.rs").unwrap();
    // The commits that changed the file, and the start, are stored.
    for stored in [first, second, third] {
        assert!(entry_exists(&repository, stored, "src/a.rs"), "{stored}");
    }
    let warm = repository.blame(third, "src/a.rs").unwrap();
    assert_eq!(cold, warm);
    // Without the cache, the value is computed again and is the same.
    derived::remove_all(&repository.metadata_dir()).unwrap();
    assert_eq!(repository.blame(third, "src/a.rs").unwrap(), cold);
}

#[test]
fn a_valid_entry_is_read_and_its_value_taken() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("src/a.rs", b"x\ny\n")]);
    let second = commit(&repository, &[first], 2, &[("src/a.rs", b"x\nY\n")]);
    repository.blame(second, "src/a.rs").unwrap();
    // An entry that differs from what a computation gives shows that the query read it.
    let path = entry_path(&repository.metadata_dir(), BLAME, second, Some(b"src/a.rs"));
    fs::write(&path, encode("src/a.rs", &[(first, 1), (first, 2)])).unwrap();
    let blame = repository.blame(second, "src/a.rs").unwrap();
    assert_eq!(origins(&blame), [(first, 1), (first, 2)]);
}

#[test]
fn a_cached_parent_ends_the_walk() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\ny\n")]);
    repository.blame(second, "a").unwrap();
    let third = commit(&repository, &[second], 3, &[("a", b"x\ny\nz\n")]);
    // The walk stops at the cached value of `second` and never reads `first`.
    fs::remove_file(repository.objects().object_path(&first.object_id())).unwrap();
    let blame = repository.blame(third, "a").unwrap();
    assert_eq!(origins(&blame), [(first, 1), (second, 2), (third, 3)]);
}

#[test]
fn a_long_history_is_walked_without_recursion() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    // One batch flushes the objects of the history together.
    let lock = repository.refs_store().lock_held().unwrap();
    let batch = repository.objects().batch();
    let mut parents = Vec::new();
    let mut first = None;
    for time in 0..300 {
        let other = time.to_string();
        let tree = tree(&batch, &[("a", b"x\n"), ("b", other.as_bytes())]);
        let next = Commit::try_new(tree, parents, sample_change(), actor(), time, "step").unwrap();
        let id = batch.put_commit(&next).unwrap();
        first.get_or_insert(id);
        parents = vec![id];
    }
    batch.finish().unwrap();
    drop(lock);
    let (first, tip) = (first.unwrap(), parents[0]);
    // A small stack: a walk that recursed once per commit would overflow it.
    let blame = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn_scoped(scope, || repository.blame(tip, "a").unwrap())
            .unwrap()
            .join()
            .unwrap()
    });
    assert_eq!(origins(&blame), [(first, 1)]);
}

#[test]
fn a_damaged_entry_is_computed_again() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\ny\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\nY\n")]);
    let expected = repository.blame(second, "a").unwrap();
    let path = entry_path(&repository.metadata_dir(), BLAME, second, Some(b"a"));
    for damage in [
        &b""[..],
        b"stemma-blame 1\npath b\nlines 2\norigins 1\n",
        b"stemma-blame 1\npath a\nlines 3\norigins 0\n",
        b"\xff\xfe",
        b"stemma-blame 1\npath a\nlines 18446744073709551615\norigins 18446744073709551615\n",
    ] {
        fs::write(&path, damage).unwrap();
        assert_eq!(repository.blame(second, "a").unwrap(), expected);
    }
    // An entry of the wrong length for the file is not taken either.
    let one_line = encode("a", &[(first, 1)]);
    fs::write(&path, one_line).unwrap();
    assert_eq!(repository.blame(second, "a").unwrap(), expected);
    // The query stored the value again, in its canonical form.
    let stored = fs::read(&path).unwrap();
    assert_eq!(decode("a", 2, &stored).unwrap(), [(first, 1), (second, 2)]);
}

#[test]
fn a_new_commit_is_computed_on_the_cached_values_of_its_ancestors() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"1\n2\n3\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"1\nB\n3\n")]);
    repository.blame(second, "a").unwrap();
    // A side branch is cached as well; a merge reads one parent from the cache and computes
    // the other.
    let side = commit(&repository, &[first], 3, &[("a", b"0\n1\n2\n3\n")]);
    let third = commit(&repository, &[second], 4, &[("a", b"1\nB\n3\nC\n")]);
    let merge = commit(
        &repository,
        &[third, side],
        5,
        &[("a", b"0\n1\nB\n3\nC\nM\n")],
    );
    let warm = repository.blame(merge, "a").unwrap();
    assert_eq!(
        origins(&warm),
        [
            (side, 1),
            (first, 1),
            (second, 2),
            (first, 3),
            (third, 4),
            (merge, 6)
        ]
    );
    derived::remove_all(&repository.metadata_dir()).unwrap();
    assert_eq!(repository.blame(merge, "a").unwrap(), warm);
}

#[test]
fn a_start_without_a_change_is_stored_from_the_cached_value_of_its_parent() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\n")]);
    let cold = repository.blame(first, "a").unwrap();
    let second = commit(&repository, &[first], 2, &[("a", b"x\n"), ("b", b"y\n")]);
    assert!(!entry_exists(&repository, second, "a"));
    let blame = repository.blame(second, "a").unwrap();
    assert_eq!(origins(&blame), origins(&cold));
    assert!(entry_exists(&repository, second, "a"));
}

#[test]
fn every_commit_that_the_walk_passed_is_stored() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\n"), ("b", b"1\n")]);
    let third = commit(&repository, &[second], 3, &[("a", b"x\n"), ("b", b"2\n")]);
    repository.blame(third, "a").unwrap();
    for passed in [first, second, third] {
        assert!(entry_exists(&repository, passed, "a"), "{passed}");
    }
}

#[test]
fn a_symbolic_link_is_no_file_to_blame() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let store = repository.objects();
    let blob = store.put_blob(&Blob::new(b"target\n".to_vec())).unwrap();
    let tree = store
        .put_tree(
            &Tree::try_new(vec![
                TreeEntry::file("link", FileMode::Symlink, blob).unwrap()
            ])
            .unwrap(),
        )
        .unwrap();
    let commit = Commit::try_new(tree, vec![], sample_change(), actor(), 1, "link").unwrap();
    let commit = store.put_commit(&commit).unwrap();
    let error = repository.blame(commit, "link").unwrap_err();
    assert!(matches!(error, BlameError::NoSuchFile { .. }), "{error}");
}

#[test]
fn a_merge_takes_the_lines_of_both_parents() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let base = commit(&repository, &[], 1, &[("f", b"1\n2\n3\n")]);
    let left = commit(&repository, &[base], 2, &[("f", b"L\n1\n2\n3\n")]);
    let right = commit(&repository, &[base], 3, &[("f", b"1\n2\n3\nR\n")]);
    let merge = commit(
        &repository,
        &[left, right],
        4,
        &[("f", b"L\n1\n2\n3\nR\nM\n")],
    );
    let blame = repository.blame(merge, "f").unwrap();
    assert_eq!(
        origins(&blame),
        [
            (left, 1),
            (base, 1),
            (base, 2),
            (base, 3),
            (right, 4),
            (merge, 6)
        ]
    );
}

#[test]
fn a_commit_that_leaves_the_file_has_the_value_of_its_parent() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\n"), ("b", b"y\n")]);
    let merge_side = commit(&repository, &[], 3, &[("a", b"other\n")]);
    // A merge that keeps the file of its second parent takes that parent's value.
    let merge = commit(&repository, &[merge_side, second], 4, &[("a", b"x\n")]);
    assert_eq!(
        origins(&repository.blame(second, "a").unwrap()),
        [(first, 1)]
    );
    assert_eq!(
        origins(&repository.blame(merge, "a").unwrap()),
        [(first, 1)]
    );
}

#[test]
fn a_file_that_was_binary_before_starts_at_the_commit_that_made_it_text() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("a", b"x\0y")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\ny\n")]);
    assert_eq!(
        origins(&repository.blame(second, "a").unwrap()),
        [(second, 1), (second, 2)]
    );
    let error = repository.blame(first, "a").unwrap_err();
    assert!(matches!(error, BlameError::Binary { .. }), "{error}");
}

#[test]
fn the_blame_before_a_change_is_the_blame_of_its_first_parent() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("b", b"0\n")]);
    let second = commit(&repository, &[first], 2, &[("a", b"x\n"), ("b", b"0\n")]);
    let third = commit(&repository, &[second], 3, &[("a", b"X\n"), ("b", b"0\n")]);
    assert_eq!(repository.blame_before(first, "b").unwrap(), None);
    assert_eq!(repository.blame_before(second, "a").unwrap(), None);
    let before = repository.blame_before(third, "a").unwrap().unwrap();
    assert_eq!(before, repository.blame(second, "a").unwrap());
    assert_eq!(origins(&before), [(second, 1)]);
}

#[test]
fn a_wrong_path_or_commit_is_refused() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, &[("dir/a", b"x\n")]);
    for path in [
        "", "/dir/a", "dir//a", "dir/./a", "dir/../a", "dir/a/", "a\nb",
    ] {
        let error = repository.blame(first, path).unwrap_err();
        assert!(matches!(error, BlameError::InvalidPath { .. }), "{path:?}");
        let error = repository.blame_before(first, path).unwrap_err();
        assert!(matches!(error, BlameError::InvalidPath { .. }), "{path:?}");
    }
    for path in ["dir", "missing", "dir/a/b"] {
        let error = repository.blame(first, path).unwrap_err();
        assert!(
            matches!(error, BlameError::NoSuchFile { .. }),
            "{path}: {error}"
        );
        assert_eq!(error.kind(), FailureKind::Other);
    }
    // The ID of a blob is no commit either.
    let blob = Blob::new(b"x\n".to_vec()).id().object_id();
    let error = repository.blame(CommitId::new(blob), "dir/a").unwrap_err();
    assert!(matches!(error, BlameError::UnknownCommit { .. }), "{error}");
    assert_eq!(error.kind(), FailureKind::Other);
    let unknown = CommitId::new(ObjectId::from_digest(blake3::hash(b"unknown")));
    let error = repository.blame(unknown, "dir/a").unwrap_err();
    assert!(matches!(error, BlameError::UnknownCommit { .. }), "{error}");
    let error = repository.blame_before(unknown, "dir/a").unwrap_err();
    assert!(matches!(error, BlameError::UnknownCommit { .. }), "{error}");
}

#[test]
fn a_missing_parent_is_damage() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let absent = CommitId::new(ObjectId::from_digest(blake3::hash(b"absent")));
    let orphan = commit(&repository, &[absent], 1, &[("a", b"x\n")]);
    let error = repository.blame(orphan, "a").unwrap_err();
    assert!(
        matches!(
            error,
            BlameError::History(HistoryError::Missing { id, child: Some(child) })
                if id == absent && child == orphan
        ),
        "{error}"
    );
    assert_eq!(error.kind(), FailureKind::Damaged);
}

#[test]
fn a_commit_with_a_conflict_is_blamed_by_the_text_that_shows_it() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let base = commit(&repository, &[], 1, &[("a", b"one\n")]);
    let store = repository.objects();
    let conflict = Commit2::try_new(
        vec![
            tree(store, &[("a", b"left\n")]),
            tree(store, &[("a", b"one\n")]),
            tree(store, &[("a", b"right\n")]),
        ],
        vec![base],
        sample_change(),
        actor(),
        2,
        "conflict",
    )
    .unwrap();
    let conflict = CommitId::new(store.put_raw(Kind::Commit2, &conflict.encode()).unwrap());
    let objects_before = store.ids().unwrap().len();
    let blame = repository.blame(conflict, "a").unwrap();
    assert!(blame.lines().len() > 1, "the markers are lines");
    // The line of the base comes from the parent, every other line from the conflict.
    for (number, line) in blame.lines().iter().enumerate() {
        let expected = if line.content() == b"one\n" {
            (base, 1)
        } else {
            (conflict, number + 1)
        };
        assert_eq!((line.origin(), line.origin_line()), expected, "{line:?}");
    }
    assert!(blame.lines().iter().any(|line| line.content() == b"left\n"));
    // The view of the conflict wrote no object.
    assert_eq!(store.ids().unwrap().len(), objects_before);
}

#[test]
fn the_working_copy_commit_is_not_stored() {
    let dir = TempDir::new();
    let repository =
        Repository::init(dir.path(), &InitOptions::default(), &actor(), &AllowAll).unwrap();
    fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &actor(), &AllowAll)
        .unwrap();
    let committed = repository
        .commit("first", &actor(), &AllowAll)
        .unwrap()
        .commit;
    let working = repository.refs().working_copy().unwrap();
    assert_ne!(working, committed);
    let blame = repository.blame(working, "a.txt").unwrap();
    assert_eq!(origins(&blame), [(committed, 1)]);
    assert!(entry_exists(&repository, committed, "a.txt"));
    assert!(!entry_exists(&repository, working, "a.txt"));
}

#[test]
fn the_working_copy_commit_of_a_linked_worktree_is_not_stored() {
    let dir = TempDir::new();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    let repository = Repository::init(&root, &InitOptions::default(), &actor(), &AllowAll).unwrap();
    fs::write(root.join("a.txt"), "one\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &actor(), &AllowAll)
        .unwrap();
    let committed = repository
        .commit("first", &actor(), &AllowAll)
        .unwrap()
        .commit;
    let path = dir.path().join("linked");
    let feat = crate::refs::BranchName::try_new("feat").unwrap();
    let _added = repository
        .add_worktree(
            &path,
            &crate::repository::WorktreeBranch::Create(feat),
            Some(&actor()),
            &actor(),
            &AllowAll,
        )
        .unwrap();
    let linked = Repository::open(&path).unwrap();
    fs::write(path.join("b.txt"), "two\n").unwrap();
    linked
        .track(&["b.txt".to_owned()], &actor(), &AllowAll)
        .unwrap();
    let working = linked.refs().working_copy().unwrap();
    assert_ne!(working, committed);
    assert_ne!(working, repository.refs().working_copy().unwrap());
    let blame = repository.blame(working, "a.txt").unwrap();
    assert_eq!(origins(&blame), [(committed, 1)]);
    assert!(entry_exists(&repository, committed, "a.txt"));
    assert!(!entry_exists(&repository, working, "a.txt"));
}

#[test]
fn the_first_entry_raises_the_format_of_a_repository_with_a_log() {
    let dir = TempDir::new();
    let repository =
        Repository::init(dir.path(), &InitOptions::default(), &actor(), &AllowAll).unwrap();
    fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    repository
        .track(&["a.txt".to_owned()], &actor(), &AllowAll)
        .unwrap();
    let committed = repository
        .commit("first", &actor(), &AllowAll)
        .unwrap()
        .commit;
    let meta = repository.metadata_dir();
    // A repository from before the ID of the log: the rise writes the ID first (ADR-026).
    fs::write(meta.join("format"), "stemma-repository 18\n").unwrap();
    fs::remove_file(meta.join("log-id")).unwrap();
    repository.blame(committed, "a.txt").unwrap();
    assert_eq!(
        fs::read_to_string(meta.join("format")).unwrap(),
        format!("stemma-repository {}\n", super::super::FORMAT_VERSION)
    );
    assert!(meta.join("log-id").is_file());
    let reopened = Repository::open(dir.path()).unwrap();
    reopened.oplog().verify().unwrap();
}

#[test]
fn the_first_entry_raises_the_format_of_a_bare_repository() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let format = repository.metadata_dir().join("format");
    fs::write(&format, "stemma-repository 15\n").unwrap();
    let first = commit(&repository, &[], 1, &[("a", b"x\n")]);
    repository.blame(first, "a").unwrap();
    assert_eq!(
        fs::read_to_string(&format).unwrap(),
        format!("stemma-repository {}\n", super::super::FORMAT_VERSION)
    );
    Repository::open_bare(dir.path().join("hub")).unwrap();
}

#[test]
fn the_encoding_is_canonical() {
    let a = CommitId::new(ObjectId::from_digest(blake3::hash(b"a")));
    let b = CommitId::new(ObjectId::from_digest(blake3::hash(b"b")));
    let value = [(b, 1), (b, 2), (a, 7), (b, 3), (b, 9)];
    let bytes = encode("p", &value);
    assert_eq!(
        String::from_utf8(bytes.clone()).unwrap(),
        format!(
            "stemma-blame 1\npath p\nlines 5\norigins 2\n{b}\n{a}\n0 1 2\n1 7 1\n0 3 1\n0 9 1\n"
        )
    );
    assert_eq!(decode("p", 5, &bytes).unwrap(), value);
    assert_eq!(decode("q", 5, &bytes), None);
    assert_eq!(decode("p", 4, &bytes), None, "another number of lines");
    // A run that the encoder would have joined is not canonical.
    let split = format!("stemma-blame 1\npath p\nlines 2\norigins 1\n{b}\n0 1 1\n0 2 1\n");
    assert_eq!(decode("p", 2, split.as_bytes()), None);
    for bad in [
        format!("stemma-blame 1\npath p\nlines 1\norigins 1\n{b}\n0 0 1\n"),
        format!("stemma-blame 1\npath p\nlines 1\norigins 1\n{b}\n1 1 1\n"),
        format!("stemma-blame 1\npath p\nlines 1\norigins 1\n{b}\n0 01 1\n"),
        format!("stemma-blame 1\npath p\nlines 1\norigins 1\n{b}\n0 1 2\n"),
        format!("stemma-blame 1\npath p\nlines 01\norigins 1\n{b}\n0 1 1\n"),
        format!("stemma-blame 2\npath p\nlines 1\norigins 1\n{b}\n0 1 1\n"),
        format!("stemma-blame 1\npath p\nlines 1\norigins 1\n{b}\n0 4294967295 2\n"),
        // A count that no file has is refused before anything is allocated for it.
        format!(
            "stemma-blame 1\npath p\nlines {}\norigins 1\n{b}\n0 1 1\n",
            usize::MAX
        ),
    ] {
        assert_eq!(decode("p", 1, bad.as_bytes()), None, "{bad}");
    }
    assert_eq!(decode("p", 0, &encode("p", &[])).unwrap(), []);
}
