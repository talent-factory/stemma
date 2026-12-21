use std::fs;

use super::*;
use crate::change::sample_change;
use crate::failure::{Classify, FailureKind};
use crate::object::{Blob, Commit, Commit2, FileMode, Kind, Tree, TreeEntry, TreeId};
use crate::repository::derived::entry_path;
use crate::repository::InitOptions;
use crate::store::ObjectStore;
use crate::testutil::TempDir;
use crate::{Actor, AllowAll};

fn actor() -> Actor {
    Actor::human("daniel").unwrap()
}

fn bare(dir: &TempDir) -> Repository {
    Repository::init_bare(dir.path().join("hub"), &actor(), &AllowAll).unwrap()
}

fn empty_tree(repository: &Repository) -> TreeId {
    repository
        .objects()
        .put_tree(&Tree::try_new(vec![]).unwrap())
        .unwrap()
}

/// Stores a commit with `parents`, the date `time`, and the message `message`.
fn commit(repository: &Repository, parents: &[CommitId], time: i64, message: &str) -> CommitId {
    let commit = Commit::try_new(
        empty_tree(repository),
        parents.to_vec(),
        sample_change(),
        actor(),
        time,
        message,
    )
    .unwrap();
    repository.objects().put_commit(&commit).unwrap()
}

fn path(repository: &Repository, commit: CommitId) -> std::path::PathBuf {
    entry_path(&repository.metadata_dir(), MESSAGES, commit, None)
}

/// Removes the object of `commit` from the store, as if it were never there.
fn remove_object(repository: &Repository, commit: CommitId) {
    fs::remove_file(repository.objects().object_path(&commit.object_id())).unwrap();
}

fn search(repository: &Repository, starts: &[CommitId], query: &str) -> Vec<CommitId> {
    repository.search_messages(starts, query, None).unwrap()
}

#[test]
fn a_message_is_split_into_lower_case_words() {
    assert_eq!(
        words("Fix STEMMA-454: Ärger über snake_case, fix again"),
        ["454", "again", "case", "fix", "snake", "stemma", "ärger", "über"]
    );
    assert!(words("").is_empty());
    assert!(words(" -- !").is_empty());
}

#[test]
fn a_search_finds_the_commits_with_every_word_in_the_order_of_log() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "Add the parser");
    let second = commit(&repository, &[first], 2, "Refactor the parser (STEMMA-454)");
    let third = commit(&repository, &[second], 3, "Document the lexer");
    assert_eq!(search(&repository, &[third], "parser"), [second, first]);
    assert_eq!(search(&repository, &[third], "PARSER refactor"), [second]);
    assert_eq!(search(&repository, &[third], "stemma-454"), [second]);
    // A word of the query matches a word that begins with it, not one that contains it.
    assert_eq!(search(&repository, &[third], "refact"), [second]);
    assert!(search(&repository, &[third], "arser").is_empty());
    assert!(search(&repository, &[third], "parser lexer").is_empty());
    // A query without a word matches every commit.
    assert_eq!(search(&repository, &[third], " - "), [third, second, first]);
    // The history starts at the start: a later commit is not found.
    assert!(search(&repository, &[first], "lexer").is_empty());
}

#[test]
fn the_limit_cuts_the_list_of_hits() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "other");
    let third = commit(&repository, &[second], 3, "fix two");
    assert_eq!(
        repository
            .search_messages(&[third], "fix", Some(1))
            .unwrap(),
        [third]
    );
    assert_eq!(
        repository
            .search_messages(&[third], "fix", Some(2))
            .unwrap(),
        [third, first]
    );
    assert!(repository
        .search_messages(&[third], "fix", Some(0))
        .unwrap()
        .is_empty());
}

#[test]
fn several_starts_and_a_merge_list_each_commit_once() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let base = commit(&repository, &[], 1, "fix base");
    let left = commit(&repository, &[base], 2, "fix left");
    let right = commit(&repository, &[base], 3, "fix right");
    let merge = commit(&repository, &[left, right], 4, "merge");
    // The parents come after the merge, the newer first, and the base after both.
    assert_eq!(search(&repository, &[merge], "fix"), [right, left, base]);
    assert_eq!(
        search(&repository, &[left, right, left], "fix"),
        [right, left, base]
    );
    // A start that another start reaches comes after its child.
    assert_eq!(
        search(&repository, &[base, merge], "fix"),
        [right, left, base]
    );
}

#[test]
fn a_cold_and_a_warm_cache_give_the_same_result() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    let merge = commit(&repository, &[second, first], 3, "Merge the fix");
    assert!(!path(&repository, first).exists());
    let cold = search(&repository, &[merge], "fix");
    for commit in [first, second, merge] {
        assert!(path(&repository, commit).is_file(), "{commit}");
    }
    let warm = search(&repository, &[merge], "fix");
    assert_eq!(cold, [merge, second, first]);
    assert_eq!(warm, cold);
}

#[test]
fn a_valid_entry_is_read_and_its_part_taken() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "old words");
    let second = commit(&repository, &[first], 2, "other");
    assert!(search(&repository, &[second], "planted").is_empty());
    // An entry that the search did not write, in the form of the kind: the search believes it.
    let planted = Part {
        timestamp: 1,
        parents: vec![],
        words: vec!["planted".to_owned()],
    };
    fs::write(path(&repository, first), encode(&planted)).unwrap();
    assert_eq!(search(&repository, &[second], "planted"), [first]);
}

#[test]
fn a_damaged_entry_is_computed_again_and_stored_again() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    let entry = path(&repository, first);
    let good = fs::read(&entry).unwrap();
    for damaged in [&b""[..], b"stemma-messages 1\ntime 1\n", b"garbage"] {
        fs::write(&entry, damaged).unwrap();
        assert_eq!(search(&repository, &[second], "fix"), [second, first]);
        assert_eq!(fs::read(&entry).unwrap(), good, "{damaged:?}");
    }
}

#[test]
fn an_unknown_start_or_a_missing_parent_is_refused() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let unknown = CommitId::new(ObjectId::from_digest(blake3::hash(b"unknown")));
    let error = repository
        .search_messages(&[unknown], "x", None)
        .unwrap_err();
    assert!(
        matches!(error, MessageSearchError::UnknownCommit { commit } if commit == unknown),
        "{error}"
    );
    assert_eq!(error.kind(), FailureKind::Other);
    assert!(error.store_error().is_none());

    // A blob is no commit either.
    let blob = repository
        .objects()
        .put_blob(&Blob::new(b"x".to_vec()))
        .unwrap();
    let error = repository
        .search_messages(&[CommitId::new(blob.into())], "x", None)
        .unwrap_err();
    assert!(
        matches!(error, MessageSearchError::UnknownCommit { .. }),
        "{error}"
    );

    let absent = CommitId::new(ObjectId::from_digest(blake3::hash(b"absent")));
    let orphan = commit(&repository, &[absent], 2, "orphan");
    let error = repository
        .search_messages(&[orphan], "x", None)
        .unwrap_err();
    assert!(
        matches!(
            error,
            MessageSearchError::History(HistoryError::Missing { id, child: Some(child) })
                if id == absent && child == orphan
        ),
        "{error}"
    );
    assert_eq!(error.kind(), FailureKind::Damaged);
}

#[test]
fn a_commit_with_a_conflict_is_found_by_its_message() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let base = commit(&repository, &[], 1, "base");
    let store = repository.objects();
    let side = |content: &[u8]| {
        let blob = store.put_blob(&Blob::new(content.to_vec())).unwrap();
        let entry = TreeEntry::file("a", FileMode::File, blob).unwrap();
        store
            .put_tree(&Tree::try_new(vec![entry]).unwrap())
            .unwrap()
    };
    let conflict = Commit2::try_new(
        vec![side(b"left\n"), side(b"one\n"), side(b"right\n")],
        vec![base],
        sample_change(),
        actor(),
        2,
        "Unresolved conflict",
    )
    .unwrap();
    let conflict = CommitId::new(store.put_raw(Kind::Commit2, &conflict.encode()).unwrap());
    assert_eq!(search(&repository, &[conflict], "conflict"), [conflict]);
    assert!(path(&repository, conflict).is_file());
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
        .commit("First change", &actor(), &AllowAll)
        .unwrap()
        .commit;
    let working = repository.refs().working_copy().unwrap();
    assert_ne!(working, committed);
    assert_eq!(search(&repository, &[working], "first"), [committed]);
    assert!(path(&repository, committed).is_file());
    assert!(!path(&repository, working).exists());
}

#[test]
fn the_encoding_is_canonical() {
    let parent = CommitId::new(ObjectId::from_digest(blake3::hash(b"p")));
    let part = Part {
        timestamp: -5,
        parents: vec![parent],
        words: vec!["fix".to_owned(), "über".to_owned()],
    };
    let bytes = encode(&part);
    assert_eq!(
        String::from_utf8(bytes.clone()).unwrap(),
        format!("stemma-messages 1\ntime -5\nparents 1\n{parent}\nwords 2\nfix\nüber\n")
    );
    assert_eq!(decode(&bytes), Some(part));
    let refused = [
        "stemma-messages 2\ntime 1\nparents 0\nwords 0\n".to_owned(),
        "stemma-messages 1\ntime 01\nparents 0\nwords 0\n".to_owned(),
        "stemma-messages 1\ntime +1\nparents 0\nwords 0\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 1\nwords 0\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 2\nb\na\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 2\na\na\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 1\n\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 1\na b\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 1\na".to_owned(),
        "stemma-messages 1\ntime 1\nparents 0\nwords 9999999999\na\n".to_owned(),
        "stemma-messages 1\ntime 1\nparents 18446744073709551615\nwords 0\n".to_owned(),
    ];
    for text in refused {
        assert_eq!(decode(text.as_bytes()), None, "{text:?}");
    }
    assert_eq!(
        decode(b"stemma-messages 1\ntime 1\nparents 0\nwords 0\n"),
        Some(Part {
            timestamp: 1,
            parents: vec![],
            words: vec![],
        })
    );
}

#[test]
fn a_start_that_is_gone_is_refused_although_the_cache_holds_its_entry() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let gone = commit(&repository, &[], 1, "gone");
    assert_eq!(search(&repository, &[gone], "gone"), [gone]);
    remove_object(&repository, gone);
    assert!(path(&repository, gone).is_file());
    let error = repository.search_messages(&[gone], "x", None).unwrap_err();
    assert!(
        matches!(error, MessageSearchError::UnknownCommit { commit } if commit == gone),
        "{error}"
    );
}

#[test]
fn a_damaged_start_is_damage_and_not_an_unknown_commit() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let start = commit(&repository, &[], 1, "start");
    // An object file is read-only: it is replaced, not written over.
    let object = repository.objects().object_path(&start.object_id());
    fs::remove_file(&object).unwrap();
    fs::write(&object, b"garbage").unwrap();
    let error = repository.search_messages(&[start], "x", None).unwrap_err();
    assert!(matches!(error, MessageSearchError::History(_)), "{error}");
    assert_eq!(error.kind(), FailureKind::Damaged);
}

#[test]
fn a_warm_search_reads_no_commit_but_the_starts() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    let third = commit(&repository, &[second], 3, "fix three");
    assert_eq!(search(&repository, &[third], "fix"), [third, second, first]);
    // The walk below the start comes from the cache alone.
    remove_object(&repository, first);
    remove_object(&repository, second);
    assert_eq!(search(&repository, &[third], "fix"), [third, second, first]);
    // A new commit on a cached history is the only one read from the store.
    let fourth = commit(&repository, &[third], 4, "fix four");
    assert_eq!(
        search(&repository, &[fourth], "fix"),
        [fourth, third, second, first]
    );
    assert!(path(&repository, fourth).is_file());
}

#[test]
fn the_order_is_that_of_log_with_equal_dates_and_a_skewed_clock() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let root = commit(&repository, &[], 10, "root");
    // Two children on the same date: the greater ID comes first.
    let left = commit(&repository, &[root], 20, "left");
    let right = commit(&repository, &[root], 20, "right");
    // A child dated before its parent still comes before it.
    let early = commit(&repository, &[right], 5, "early");
    let merge = commit(&repository, &[left, early], 15, "merge");
    let tip = commit(&repository, &[merge], 30, "tip");
    let log: Vec<CommitId> = crate::history::ancestors(
        repository.objects(),
        tip,
        crate::history::Parents::All,
        None,
    )
    .unwrap()
    .into_iter()
    .map(|(id, _)| id)
    .collect();
    assert_eq!(log.len(), 6);
    let cold = search(&repository, &[tip], "");
    assert_eq!(cold, log);
    let warm = search(&repository, &[tip], "");
    assert_eq!(warm, log);
}

#[test]
fn parts_from_the_cache_that_form_a_cycle_are_computed_again() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    // A well-formed entry that names a descendant as a parent.
    let looped = Part {
        timestamp: 1,
        parents: vec![second],
        words: vec!["fix".to_owned(), "one".to_owned()],
    };
    fs::write(path(&repository, first), encode(&looped)).unwrap();
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    assert_eq!(
        repository
            .search_messages(&[second], "fix", Some(1))
            .unwrap(),
        [second]
    );
    // The walk from the store stored the true part again.
    let stored = decode(&fs::read(path(&repository, first)).unwrap()).unwrap();
    assert!(stored.parents.is_empty());
}

#[test]
fn a_combining_mark_ends_a_word_and_is_dropped() {
    // `cafe` with a combining acute accent (U+0301), and the precomposed form.
    assert_eq!(words("cafe\u{301}"), ["cafe"]);
    assert_eq!(words("caf\u{e9}"), ["caf\u{e9}"]);
    assert_eq!(words("nai\u{308}ve"), ["nai", "ve"]);
}

#[test]
fn each_letter_is_lowered_on_its_own() {
    // A final sigma is lowered like any other, so the two forms are one word.
    assert_eq!(words("ΟΔΟΣ"), ["οδοσ"]);
    assert_eq!(words("ΟΔΟΣΟΣ οδοσ"), ["οδοσ", "οδοσοσ"]);
    // The dot that lowering `İ` adds is no letter and is dropped.
    assert_eq!(words("İstanbul"), ["istanbul"]);
}

#[test]
fn an_entry_that_names_a_parent_the_store_lacks_is_computed_again() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    let bogus = CommitId::new(ObjectId::from_digest(blake3::hash(b"bogus")));
    let wrong = Part {
        timestamp: 1,
        parents: vec![bogus],
        words: vec!["fix".to_owned(), "one".to_owned()],
    };
    fs::write(path(&repository, first), encode(&wrong)).unwrap();
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    let stored = decode(&fs::read(path(&repository, first)).unwrap()).unwrap();
    assert!(stored.parents.is_empty(), "the entry is replaced");
}

#[test]
fn a_start_takes_its_part_from_its_commit_and_replaces_a_wrong_entry() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    assert_eq!(search(&repository, &[second], "fix"), [second, first]);
    let wrong = Part {
        timestamp: 2,
        parents: vec![first],
        words: vec!["planted".to_owned()],
    };
    fs::write(path(&repository, second), encode(&wrong)).unwrap();
    assert!(search(&repository, &[second], "planted").is_empty());
    assert_eq!(search(&repository, &[second], "two"), [second]);
    let stored = decode(&fs::read(path(&repository, second)).unwrap()).unwrap();
    assert_eq!(stored.words, ["fix", "two"]);
    // Below the start, the cache is believed: `first` still comes from its entry.
    let planted = Part {
        timestamp: 1,
        parents: vec![],
        words: vec!["planted".to_owned()],
    };
    fs::write(path(&repository, first), encode(&planted)).unwrap();
    assert_eq!(search(&repository, &[second], "planted"), [first]);
}

#[test]
fn the_entries_of_a_cycle_are_removed_although_the_new_ones_cannot_be_stored() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let first = commit(&repository, &[], 1, "fix one");
    let second = commit(&repository, &[first], 2, "fix two");
    let third = commit(&repository, &[second], 3, "fix three");
    assert_eq!(search(&repository, &[third], "fix"), [third, second, first]);
    let looped = Part {
        timestamp: 1,
        parents: vec![second],
        words: vec!["fix".to_owned(), "one".to_owned()],
    };
    fs::write(path(&repository, first), encode(&looped)).unwrap();
    // Another writer holds the lock: nothing is stored.
    let lock = repository.refs_store().lock_held().unwrap();
    assert_eq!(search(&repository, &[third], "fix"), [third, second, first]);
    drop(lock);
    assert!(!path(&repository, first).exists());
}
