use std::fs;
use std::time::Instant;

use super::*;
use crate::change::sample_change;
use crate::merge_base::merge_bases;
use crate::object::{Commit, Tree};
use crate::properties::{cases, seed, Rng};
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

/// Stores a commit with `parents`. `n` makes the commit unique.
fn commit(repository: &Repository, parents: &[CommitId], n: i64) -> CommitId {
    let store = repository.objects();
    let tree = store.put_tree(&Tree::try_new(vec![]).unwrap()).unwrap();
    let commit = Commit::try_new(
        tree,
        parents.to_vec(),
        sample_change(),
        actor(),
        n,
        format!("commit {n}"),
    )
    .unwrap();
    store.put_commit(&commit).unwrap()
}

/// A linear `main` of `length` commits and a branch of `branch` commits from two commits below
/// its tip: the tip of `main`, the tip of the branch, the fork, and the root.
fn long_main_and_short_branch(
    repository: &Repository,
    length: i64,
    branch: i64,
) -> (CommitId, CommitId, CommitId, CommitId) {
    let root = commit(repository, &[], 0);
    let mut main = root;
    for n in 1..length - 2 {
        main = commit(repository, &[main], n);
    }
    let fork = main;
    for n in length - 2..length {
        main = commit(repository, &[main], n);
    }
    let mut side = fork;
    for n in 0..branch {
        side = commit(repository, &[side], length + n);
    }
    (main, side, fork, root)
}

fn cached(repository: &Repository, commit: CommitId) -> Option<u64> {
    derived::read(
        &repository.metadata_dir(),
        GENERATION,
        commit,
        None,
        ENTRY_LIMIT,
    )
    .and_then(|bytes| decode(&bytes))
}

fn path(repository: &Repository, commit: CommitId) -> std::path::PathBuf {
    entry_path(&repository.metadata_dir(), GENERATION, commit, None)
}

#[test]
fn an_entry_is_decoded_only_in_the_form_that_encode_gives() {
    assert_eq!(encode(7), b"stemma-generation 1\ngeneration 7\n");
    assert_eq!(decode(&encode(0)), Some(0));
    assert_eq!(decode(&encode(u64::MAX)), Some(u64::MAX));
    assert!(encode(u64::MAX).len() as u64 <= ENTRY_LIMIT);
    for bad in [
        &b""[..],
        b"stemma-generation 1\n",
        b"stemma-generation 1\ngeneration 7",
        b"stemma-generation 1\ngeneration 07\n",
        b"stemma-generation 1\ngeneration +7\n",
        b"stemma-generation 1\ngeneration -1\n",
        b"stemma-generation 1\ngeneration 7\n\n",
        b"stemma-generation 1\ngeneration 7\nmore\n",
        b"stemma-generation 2\ngeneration 7\n",
        b"stemma-generation 1\ngeneration 18446744073709551616\n",
        b"stemma-generation 1\ngeneration \xff\n",
    ] {
        assert_eq!(decode(bad), None, "{:?}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn a_cold_call_stores_every_number_and_a_warm_call_gives_the_same_result() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let (main, side, fork, root) = long_main_and_short_branch(&repository, 50, 3);
    assert_eq!(cached(&repository, main), None);
    let cold = repository.merge_bases(main, side).unwrap();
    assert_eq!(cold, vec![fork]);
    assert_eq!(cold, merge_bases(repository.objects(), main, side).unwrap());
    assert_eq!(cached(&repository, root), Some(0));
    assert_eq!(cached(&repository, fork), Some(47));
    assert_eq!(cached(&repository, main), Some(49));
    assert_eq!(cached(&repository, side), Some(50));
    assert_eq!(repository.merge_bases(side, main).unwrap(), cold);
}

#[test]
fn a_warm_call_does_not_read_the_history_below_the_fork() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let (main, side, fork, root) = long_main_and_short_branch(&repository, 50, 3);
    repository.merge_bases(main, side).unwrap();
    // The root is gone: the full walk fails on it, and the warm walk never reads it.
    fs::remove_file(repository.objects().object_path(&root.object_id())).unwrap();
    assert!(matches!(
        merge_bases(repository.objects(), main, side),
        Err(HistoryError::Missing { id, .. }) if id == root
    ));
    assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
    // Without the cache the walk computes the numbers again and reaches the root.
    derived::remove_all(&repository.metadata_dir()).unwrap();
    assert!(matches!(
        repository.merge_bases(main, side),
        Err(HistoryError::Missing { id, .. }) if id == root
    ));
}

#[test]
fn a_number_that_does_not_fit_its_parents_is_computed_again_and_replaced() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let (main, side, fork, _) = long_main_and_short_branch(&repository, 20, 2);
    repository.merge_bases(main, side).unwrap();
    // The entry of the tip of the branch is well formed and wrong.
    fs::write(path(&repository, side), encode(3)).unwrap();
    assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
    assert_eq!(cached(&repository, side), Some(19));
    // An entry that the decoder refuses is computed again as well.
    fs::write(path(&repository, side), b"garbage").unwrap();
    assert_eq!(repository.merge_bases(side, main).unwrap(), vec![fork]);
    assert_eq!(cached(&repository, side), Some(19));
}

#[test]
fn a_wrong_number_below_a_tip_changes_no_result() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let (main, side, fork, root) = long_main_and_short_branch(&repository, 12, 2);
    let full = merge_bases(repository.objects(), main, side).unwrap();
    assert_eq!(full, vec![fork]);
    // Every commit of `main` below its tip, in turn, holds a number that is too low or too high,
    // in a cache that is otherwise right.
    let mut below = Vec::new();
    let mut at = repository.objects().get_commit(&main).unwrap().unwrap();
    while let Some(&parent) = at.parents().first() {
        below.push(parent);
        at = repository.objects().get_commit(&parent).unwrap().unwrap();
    }
    assert_eq!(below.last(), Some(&root));
    for (index, &commit) in below.iter().enumerate() {
        repository.merge_bases(main, side).unwrap();
        let right = cached(&repository, commit).unwrap();
        for wrong in [0, right.saturating_sub(1), right + 1, u64::MAX] {
            if wrong == right {
                continue;
            }
            fs::write(path(&repository, commit), encode(wrong)).unwrap();
            assert_eq!(
                repository.merge_bases(main, side).unwrap(),
                full,
                "commit {index} below the tip, {wrong} for {right}"
            );
        }
    }
}

#[test]
fn a_damaged_entry_below_the_queue_is_believed_until_the_cache_is_removed() {
    // `y` lies below `x`, and both tips have `x` and `y` as parents. The only entry says 0 for
    // `z`, whose number is 6. The numbers of `p` and `x` are computed from it and fit their
    // parents, and `z` never enters the queue: no check sees the damage.
    let dir = TempDir::new();
    let repository = bare(&dir);
    let mut y = commit(&repository, &[], 0);
    for n in 1..6 {
        y = commit(&repository, &[y], n);
    }
    let z = commit(&repository, &[y], 6);
    let p = commit(&repository, &[z], 7);
    let x = commit(&repository, &[p], 8);
    let a = commit(&repository, &[x, y], 9);
    let b = commit(&repository, &[x, y], 10);
    let full = merge_bases(repository.objects(), a, b).unwrap();
    assert_eq!(full, vec![x]);
    fs::create_dir_all(path(&repository, z).parent().unwrap()).unwrap();
    fs::write(path(&repository, z), encode(0)).unwrap();
    // The damage is believed: the result differs, and the numbers computed from it are stored.
    assert_ne!(repository.merge_bases(a, b).unwrap(), full);
    assert_eq!(cached(&repository, p), Some(1));
    // Without the cache the numbers come from the store again.
    derived::remove_all(&repository.metadata_dir()).unwrap();
    assert_eq!(repository.merge_bases(a, b).unwrap(), full);
    assert_eq!(cached(&repository, p), Some(7));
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
    assert_eq!(
        repository.merge_bases(working, committed).unwrap(),
        vec![committed]
    );
    assert!(cached(&repository, committed).is_some());
    assert!(!path(&repository, working).exists());
}

#[test]
fn a_held_lock_stores_nothing_and_changes_no_result() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let (main, side, fork, _) = long_main_and_short_branch(&repository, 10, 2);
    let lock = repository.refs_store().lock_held().unwrap();
    assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
    assert_eq!(cached(&repository, main), None);
    drop(lock);
    assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
    assert_eq!(cached(&repository, main), Some(9));
}

#[test]
fn an_absent_tip_is_reported_in_either_order() {
    let dir = TempDir::new();
    let repository = bare(&dir);
    let other = TempDir::new();
    let absent = commit(&bare(&other), &[], 0);
    let present = commit(&repository, &[], 1);
    for (a, b) in [(present, absent), (absent, present)] {
        assert!(matches!(
            repository.merge_bases(a, b),
            Err(HistoryError::Missing { id, child: None }) if id == absent
        ));
    }
}

#[test]
fn generated_histories_give_the_result_of_the_full_walk_with_and_without_the_cache() {
    const COMMITS: usize = 30;
    let histories = (cases() / 2_000).max(1);
    for round in 0..histories {
        let mut rng = Rng::new(seed(), 0x6765 + round as u64);
        let dir = TempDir::new();
        let repository = bare(&dir);
        let mut ids: Vec<CommitId> = Vec::new();
        for i in 0..COMMITS {
            let mut parents = Vec::new();
            if i > 0 {
                for _ in 0..rng.below(3) {
                    let parent = ids[rng.below(i)];
                    if !parents.contains(&parent) {
                        parents.push(parent);
                    }
                }
            }
            ids.push(commit(&repository, &parents, i as i64));
        }
        for _ in 0..60 {
            let (a, b) = (ids[rng.below(COMMITS)], ids[rng.below(COMMITS)]);
            let full = merge_bases(repository.objects(), a, b).unwrap();
            // The cache grows with every pair, so the calls meet it cold, partly warm, and warm.
            assert_eq!(
                repository.merge_bases(a, b).unwrap(),
                full,
                "seed {}, round {round}",
                seed()
            );
            assert_eq!(repository.merge_bases(b, a).unwrap(), full);
        }
        derived::remove_all(&repository.metadata_dir()).unwrap();
        let (a, b) = (ids[COMMITS - 1], ids[COMMITS - 2]);
        assert_eq!(
            repository.merge_bases(a, b).unwrap(),
            merge_bases(repository.objects(), a, b).unwrap()
        );
    }
}

/// The measurement of ADR-033: the cost of a merge base on a long history with a short branch,
/// for the full walk, a cold cache, and a warm one. Run with
/// `cargo test -p stemma-core --release -- --ignored --nocapture measure_merge_bases`;
/// `STEMMA_MEASURE_LENGTH` sets the length of `main` (default 10 000).
#[test]
#[ignore = "a measurement, not a test"]
fn measure_merge_bases_on_a_long_history() {
    let length: i64 = std::env::var("STEMMA_MEASURE_LENGTH")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    let dir = TempDir::new();
    let repository = bare(&dir);
    let built = Instant::now();
    let (main, side, fork, _) = long_main_and_short_branch(&repository, length, 3);
    println!("history of {length} commits built in {:?}", built.elapsed());
    for round in 0..3 {
        let start = Instant::now();
        assert_eq!(
            merge_bases(repository.objects(), main, side).unwrap(),
            vec![fork]
        );
        println!("full walk {round}: {:?}", start.elapsed());
    }
    let start = Instant::now();
    assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
    println!("cold cache (computes and stores): {:?}", start.elapsed());
    for round in 0..3 {
        let start = Instant::now();
        assert_eq!(repository.merge_bases(main, side).unwrap(), vec![fork]);
        println!("warm cache {round}: {:?}", start.elapsed());
    }
}
