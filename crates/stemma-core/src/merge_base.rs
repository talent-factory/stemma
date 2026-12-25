//! The best common ancestors of two commits (the merge bases), as a pure function over the object
//! store.
//!
//! The function walks the full ancestor sets of both tips, intersects them, and removes every
//! candidate that is an ancestor of another one. It uses no commit date, keeps no cache, and
//! changes no format: a commit date is self-reported (see [`crate::object::Commit`]) and cannot
//! order a walk, and the cost of the full walk is linear in the commits reachable from the two
//! tips.
//!
//! A caller that needs the merge base often, and must keep the cost of each call bounded, uses
//! [`merge_bases_within`]: the same walk, which gives up once it would read more commits than the
//! caller allows. It still reads every commit that either tip reaches, so on a long history it
//! gives up even for a near fork.
//!
//! A repository with a cache of derived data finds the same result with a walk that ends at the
//! fork: [`Repository::merge_bases`](crate::repository::Repository::merge_bases) orders the walk
//! by the generation number of each commit, the length of the longest path from it to a root
//! (ADR-033). The walk of this module that it uses, `merge_bases_by_generation`, takes the
//! generation numbers that the cache holds and computes the others from the store.
//!
//! A history with a criss-cross merge has more than one best common ancestor. The function returns
//! all of them, and the caller combines them.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::rc::Rc;

use crate::history::{read_commit, HistoryError};
use crate::object::CommitId;
use crate::store::ObjectStore;

/// Returns the best common ancestors of two commits, sorted by ID.
///
/// A commit counts as an ancestor of itself. The result is empty if the two commits share no
/// ancestor, has one commit for a linear history or a simple fork, and has the ancestor itself if
/// one of the two commits is an ancestor of the other. No commit of the result is an
/// ancestor of another one, and `merge_bases(store, a, b)` equals `merge_bases(store, b, a)`.
///
/// # Errors
///
/// Returns [`HistoryError::Missing`] if the store lacks a commit that the walk reaches, and
/// [`HistoryError::Read`] if the store cannot return one intact.
pub fn merge_bases(
    store: &dyn ObjectStore,
    a: CommitId,
    b: CommitId,
) -> Result<Vec<CommitId>, HistoryError> {
    match bases(&mut Walk::new(store, None), a, b) {
        Ok(found) => Ok(found),
        Err(Stop::History(error)) => Err(error),
        Err(Stop::Limit) => unreachable!("a walk without a limit never reaches one"),
    }
}

/// Returns the best common ancestors of two commits like [`merge_bases`], but reads at most
/// `max_commits` commits from the store.
///
/// The walk reads each commit once, and it counts every commit it reads, the two tips included.
/// It returns `Ok(None)` as soon as it would read one more commit than `max_commits`, so the
/// cost of a call is bounded by the limit and not by the length of the history. Within the limit
/// the result is `Some` of exactly the result of [`merge_bases`]; `Some` of an empty list means,
/// as there, that the two commits share no ancestor. A limit of 0 always gives `None`, because
/// the walk reads at least one tip, and so does a limit of 1 for two different commits. The walk
/// does not depend on the order of the arguments: `merge_bases_within(store, a, b, k)` and
/// `merge_bases_within(store, b, a, k)` read the same commits and give the same outcome, an error
/// included.
///
/// The walk reads every commit that either tip reaches, so the result is `Some` only if the limit
/// covers all of them, however near the fork of the two tips is. The limit caps the cost of a
/// call by giving up; it does not find a near base more cheaply.
///
/// # Errors
///
/// The errors of [`merge_bases`], for a commit that the walk reads within the limit. The walk reads
/// both tips first, so a missing or damaged tip is an error whenever the limit holds both tips. A
/// commit that the walk would reach only after `max_commits` reads is not read, so a missing or
/// damaged parent there gives `Ok(None)` and no error.
pub fn merge_bases_within(
    store: &dyn ObjectStore,
    a: CommitId,
    b: CommitId,
    max_commits: usize,
) -> Result<Option<Vec<CommitId>>, HistoryError> {
    match bases(&mut Walk::new(store, Some(max_commits)), a, b) {
        Ok(found) => Ok(Some(found)),
        Err(Stop::History(error)) => Err(error),
        Err(Stop::Limit) => Ok(None),
    }
}

/// The algorithm of [`merge_bases`] over a walk, with or without a limit on its reads.
fn bases(walk: &mut Walk<'_>, a: CommitId, b: CommitId) -> Result<Vec<CommitId>, Stop> {
    // The walk starts at the smaller ID, so that both orders of the arguments read the same commits
    // in the same order and end in the same outcome: the same result, the same error, or the
    // limit. The tips are read before either walk, so that a wrong argument is an error whenever
    // the limit holds both tips and never looks like a limit that is too small.
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    walk.tips(a, b)?;
    let from_a = walk.ancestors(&[a])?;
    let from_b = walk.ancestors(&[b])?;
    // Sorted for the result, which the function promises in the order of the IDs.
    let mut candidates: Vec<CommitId> = from_a.intersection(&from_b).copied().collect();
    candidates.sort();

    // A candidate that is an ancestor of another one is not a best ancestor. The proper ancestors
    // of all candidates are the ancestors of their parents, found in one walk. Every candidate and
    // all of its ancestors are in `from_a`, so every lookup here is a hit in the memory of the
    // walk: it cannot fail on a damaged history and reads nothing against the limit. The `?`
    // stays, so that a later change that breaks this fails loudly.
    let mut parents = Vec::new();
    for candidate in &candidates {
        parents.extend_from_slice(&walk.parents(*candidate, None)?);
    }
    let shadowed = walk.ancestors(&parents)?;

    candidates.retain(|candidate| !shadowed.contains(candidate));
    Ok(candidates)
}

/// Why a walk stops before its result: the history fails, or the walk would read more commits
/// than its limit allows.
enum Stop {
    History(HistoryError),
    Limit,
}

impl From<HistoryError> for Stop {
    fn from(error: HistoryError) -> Self {
        Self::History(error)
    }
}

/// Reads the parents of commits from a store and remembers them, so that no commit is read twice.
/// The memory cannot go stale: a commit is addressed by its content and never changes.
struct Walk<'a> {
    store: &'a dyn ObjectStore,
    parents: HashMap<CommitId, Rc<[CommitId]>>,
    /// The most commits the walk reads, or `None` for no limit. The memory holds every commit read
    /// so far, so its size is the count that the limit caps.
    max_commits: Option<usize>,
}

impl<'a> Walk<'a> {
    fn new(store: &'a dyn ObjectStore, max_commits: Option<usize>) -> Self {
        Self {
            store,
            parents: HashMap::new(),
            max_commits,
        }
    }

    /// The parents of `id`. `child` is the commit that `id` was reached from, for the error: a
    /// commit that is absent is a defect of the history if it is a parent, and a wrong argument
    /// if it is a tip. Stops with [`Stop::Limit`] instead of a read that would exceed the limit.
    fn parents(&mut self, id: CommitId, child: Option<CommitId>) -> Result<Rc<[CommitId]>, Stop> {
        if let Some(known) = self.parents.get(&id) {
            return Ok(Rc::clone(known));
        }
        if self
            .max_commits
            .is_some_and(|max| self.parents.len() >= max)
        {
            return Err(Stop::Limit);
        }
        let commit = read_commit(self.store, id, child)?;
        let parents: Rc<[CommitId]> = commit.parents().into();
        self.parents.insert(id, Rc::clone(&parents));
        Ok(parents)
    }

    /// Reads the two tips, or stops with [`Stop::Limit`] before any read if the limit cannot hold
    /// both of them.
    fn tips(&mut self, a: CommitId, b: CommitId) -> Result<(), Stop> {
        let count = if a == b { 1 } else { 2 };
        if self.max_commits.is_some_and(|max| max < count) {
            return Err(Stop::Limit);
        }
        self.parents(a, None)?;
        self.parents(b, None)?;
        Ok(())
    }

    /// The commits reachable from `starts` through parents, the starts included.
    fn ancestors(&mut self, starts: &[CommitId]) -> Result<HashSet<CommitId>, Stop> {
        let mut seen = HashSet::new();
        let mut pending = Vec::new();
        for &start in starts {
            if seen.insert(start) {
                pending.push((start, None));
            }
        }
        while let Some((id, child)) = pending.pop() {
            for &parent in self.parents(id, child)?.iter() {
                if seen.insert(parent) {
                    pending.push((parent, Some(id)));
                }
            }
        }
        Ok(seen)
    }
}

/// What [`merge_bases_by_generation`] found: the bases, and the generation numbers that it
/// computed from the store because the cache did not have them.
#[derive(Debug)]
pub(crate) struct ByGeneration {
    /// The bases, sorted by ID: the result of [`merge_bases`].
    pub(crate) bases: Vec<CommitId>,
    /// The generation number of every commit that the walk computed, in the order of computation.
    pub(crate) computed: Vec<(CommitId, u64)>,
}

/// Why [`merge_bases_by_generation`] stops without a result.
#[derive(Debug)]
pub(crate) enum GenerationStop {
    /// The history fails, as in [`merge_bases`].
    History(HistoryError),
    /// A generation number from the cache does not fit the parents of its commit: it is not one
    /// more than the greatest generation number of the parents. Only a damaged entry does that.
    Inconsistent(CommitId),
}

/// The flags of the walk ordered by generation: reached from the first tip, from the second, and
/// below a base that the walk found.
const FROM_A: u8 = 1;
const FROM_B: u8 = 2;
const STALE: u8 = 4;

/// Returns the best common ancestors of two commits like [`merge_bases`], with a walk that ends
/// at the fork instead of at the roots.
///
/// The generation number of a commit is the length of the longest path from it to a root: 0 for
/// a root, otherwise one more than the greatest generation number of its parents. A commit has a
/// greater generation number than each of its ancestors, so a walk that always takes the commit
/// with the greatest generation number next has seen every child of a commit before the commit
/// itself. The walk marks each commit with the tips that reach it; a commit that both reach is a
/// base unless a base above it already reached it, and everything below a base is marked as
/// such. The walk ends when every commit it still holds lies below a base. Its cost follows the
/// commits between the tips and their bases, not the length of the history.
///
/// `cached` returns the generation number of a commit if the cache holds it. A commit without
/// one gets its number from its parents, computed from the store down to the commits whose
/// number is known, or to the roots: a cold cache costs one full walk, as [`merge_bases`] does.
/// The numbers computed so are returned for the caller to store. The parents of every commit
/// come from the store, and each commit is read at most once.
///
/// Every commit that enters the queue is checked: its number must be one more than the greatest
/// number of its parents. A number from the cache that fails the check, or that cannot grow by
/// one, ends the walk with [`GenerationStop::Inconsistent`]; the caller then walks again without
/// the cache. The check sees one level below the queue, so one wrong entry in a cache that is
/// otherwise right either fails it or changes nothing in the result. It cannot see an entry
/// further below: a number computed from a wrong entry there fits its parents, and the walk
/// believes it, as ADR-017 believes a damaged entry that is well formed. Such an entry can
/// change the result; a walk that ends at the fork cannot tell it from a right one without
/// reading the history below the fork.
///
/// # Errors
///
/// [`GenerationStop::History`] with the errors of [`merge_bases`] for every commit that the walk
/// reads. A walk that ends at the fork does not read the commits below it, so it does not notice
/// an ancestor there whose object is lost, if the cache holds the numbers that reach past it.
pub(crate) fn merge_bases_by_generation(
    store: &dyn ObjectStore,
    a: CommitId,
    b: CommitId,
    cached: &mut dyn FnMut(CommitId) -> Option<u64>,
) -> Result<ByGeneration, GenerationStop> {
    // The same order of the tips as in `bases`, so that both orders of the arguments read the
    // same commits and fail with the same error.
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    let mut numbers = Numbers {
        walk: Walk::new(store, None),
        known: HashMap::new(),
        cached,
        computed: Vec::new(),
    };
    numbers.walk.tips(a, b).map_err(history)?;

    let mut flags: HashMap<CommitId, u8> = HashMap::from([(a, FROM_A)]);
    *flags.entry(b).or_insert(0) |= FROM_B;
    // The commit that each commit was reached from, for the error about a missing parent.
    let mut reached_from: HashMap<CommitId, CommitId> = HashMap::new();
    let mut queue = BinaryHeap::new();
    for tip in [a, b] {
        if !queue.iter().any(|&(_, queued)| queued == tip) {
            let generation = numbers.checked(tip, None)?;
            queue.push((generation, tip));
        }
    }
    // How many commits in the queue are not below a base. The walk ends when none is left.
    let mut active = queue.len();
    let mut found = Vec::new();
    while active > 0 {
        let (_, id) = queue.pop().expect("an active commit is in the queue");
        let mut mark = flags[&id];
        if mark & STALE == 0 {
            active -= 1;
        }
        // The check read the parents when the commit entered the queue.
        let child = reached_from.get(&id).copied();
        let parents = numbers.walk.parents(id, child).map_err(history)?;
        if mark & (FROM_A | FROM_B) == FROM_A | FROM_B && mark & STALE == 0 {
            found.push(id);
            mark |= STALE;
        }
        // A right number is greater than the number of each ancestor, so a commit is taken from
        // the queue after all its descendants that the tips reach: the marks of a commit are
        // complete when it is taken, and a commit is queued once.
        for &parent in parents.iter() {
            match flags.get_mut(&parent) {
                Some(marks) => {
                    if *marks & STALE == 0 && mark & STALE != 0 {
                        active -= 1;
                    }
                    *marks |= mark;
                }
                None => {
                    let number = numbers.checked(parent, Some(id))?;
                    flags.insert(parent, mark);
                    reached_from.insert(parent, id);
                    queue.push((number, parent));
                    if mark & STALE == 0 {
                        active += 1;
                    }
                }
            }
        }
    }
    found.sort();
    Ok(ByGeneration {
        bases: found,
        computed: numbers.computed,
    })
}

/// The error of a walk without a limit.
fn history(stop: Stop) -> GenerationStop {
    match stop {
        Stop::History(error) => GenerationStop::History(error),
        Stop::Limit => unreachable!("a walk without a limit never reaches one"),
    }
}

/// The generation numbers of a walk: those it knows, the source of the cached ones, and those it
/// computed.
struct Numbers<'a, 'c> {
    walk: Walk<'a>,
    known: HashMap<CommitId, u64>,
    cached: &'c mut dyn FnMut(CommitId) -> Option<u64>,
    computed: Vec<(CommitId, u64)>,
}

impl Numbers<'_, '_> {
    /// The generation number of `id`, reached from `child`, checked against its parents: it must
    /// be one more than their greatest number, or 0 for a root. Returns
    /// [`GenerationStop::Inconsistent`] for a number that fails the check.
    fn checked(&mut self, id: CommitId, child: Option<CommitId>) -> Result<u64, GenerationStop> {
        let number = self.generation(id, child)?;
        let parents = self.walk.parents(id, child).map_err(history)?;
        let mut highest = None;
        for &parent in parents.iter() {
            highest = highest.max(Some(self.generation(parent, Some(id))?));
        }
        let expected = match highest {
            None => Some(0),
            Some(highest) => highest.checked_add(1),
        };
        if expected == Some(number) {
            Ok(number)
        } else {
            Err(GenerationStop::Inconsistent(id))
        }
    }

    /// The generation number of `id`, reached from `child`: known, from the cache, or computed
    /// from the numbers of its parents. The computation keeps its own stack, so that a long
    /// history does not grow the call stack.
    fn generation(&mut self, id: CommitId, child: Option<CommitId>) -> Result<u64, GenerationStop> {
        let mut pending = vec![(id, child, false)];
        while let Some((next, child, expanded)) = pending.pop() {
            if self.known.contains_key(&next) {
                continue;
            }
            if expanded {
                // Every parent is known now: it was pushed above this commit.
                let parents = self.walk.parents(next, child).map_err(history)?;
                let number = match parents.iter().map(|parent| self.known[parent]).max() {
                    None => 0,
                    // Only a number from the cache can be that large.
                    Some(highest) => highest
                        .checked_add(1)
                        .ok_or(GenerationStop::Inconsistent(next))?,
                };
                self.known.insert(next, number);
                self.computed.push((next, number));
                continue;
            }
            if let Some(number) = (self.cached)(next) {
                self.known.insert(next, number);
                continue;
            }
            pending.push((next, child, true));
            for &parent in self.walk.parents(next, child).map_err(history)?.iter() {
                if !self.known.contains_key(&parent) {
                    pending.push((parent, Some(next), false));
                }
            }
        }
        Ok(self.known[&id])
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::error::Error;

    use super::*;
    use crate::change::sample_change;
    use crate::object::{Blob, BlobId, Commit, Kind, ObjectId, Tree, TreeId};
    use crate::properties::{cases, seed, Rng, DEFAULT_CASES, DEFAULT_SEED};
    use crate::store::{sealed, RawObject, ReadError, StoreError};
    use crate::testutil::{FaultyStore, TempDir, DISK_MESSAGE};
    use crate::Actor;

    /// Stores a commit with the given parents. `n` makes the commit unique.
    fn commit(store: &dyn ObjectStore, parents: &[CommitId], n: i64) -> CommitId {
        let tree = store.put_tree(&Tree::try_new(vec![]).unwrap()).unwrap();
        let commit = Commit::try_new(
            tree,
            parents.to_vec(),
            sample_change(),
            Actor::human("daniel").unwrap(),
            n,
            format!("commit {n}"),
        )
        .unwrap();
        store.put_commit(&commit).unwrap()
    }

    fn sorted(mut ids: Vec<CommitId>) -> Vec<CommitId> {
        ids.sort();
        ids
    }

    /// A store that counts the objects it returns, to show that the walk reads each commit once.
    struct CountingStore<'a> {
        inner: &'a dyn ObjectStore,
        reads: Cell<usize>,
    }

    impl sealed::Sealed for CountingStore<'_> {}

    impl ObjectStore for CountingStore<'_> {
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
            self.reads.set(self.reads.get() + 1);
            self.inner.get(id)
        }

        fn contains(&self, id: &ObjectId) -> Result<bool, StoreError> {
            self.inner.contains(id)
        }
    }

    /// A store that fails to read one object and serves everything else, to fail the read of a
    /// parent while the tip reads fine.
    struct FailingAt<'a> {
        inner: &'a dyn ObjectStore,
        id: ObjectId,
    }

    impl sealed::Sealed for FailingAt<'_> {}

    impl ObjectStore for FailingAt<'_> {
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
            if *id == self.id {
                Err(StoreError::Io {
                    operation: "read the object file",
                    path: std::path::PathBuf::from("objects/b3/00/faulty"),
                    source: std::io::Error::other(DISK_MESSAGE),
                })
            } else {
                self.inner.get(id)
            }
        }

        fn contains(&self, id: &ObjectId) -> Result<bool, StoreError> {
            self.inner.contains(id)
        }
    }

    #[test]
    fn a_commit_and_itself_have_that_commit_as_the_base() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        assert_eq!(merge_bases(&store, root, root).unwrap(), vec![root]);
    }

    #[test]
    fn the_ancestor_is_the_base_when_one_side_is_an_ancestor_of_the_other() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let middle = commit(&store, &[root], 1);
        let tip = commit(&store, &[middle], 2);
        assert_eq!(merge_bases(&store, root, tip).unwrap(), vec![root]);
        assert_eq!(merge_bases(&store, tip, middle).unwrap(), vec![middle]);
    }

    #[test]
    fn a_fork_has_the_commit_where_it_forks_as_the_only_base() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let fork = commit(&store, &[root], 1);
        let left = commit(&store, &[fork], 2);
        let right = commit(&store, &[fork], 3);
        let left_tip = commit(&store, &[left], 4);
        assert_eq!(merge_bases(&store, left_tip, right).unwrap(), vec![fork]);
        assert_eq!(merge_bases(&store, right, left_tip).unwrap(), vec![fork]);
    }

    #[test]
    fn histories_without_a_common_ancestor_have_no_base() {
        let dir = TempDir::new();
        let store = dir.store();
        let one = commit(&store, &[], 0);
        let other = commit(&store, &[], 1);
        assert_eq!(merge_bases(&store, one, other).unwrap(), vec![]);
    }

    #[test]
    fn a_merge_commit_is_the_base_of_what_continues_after_it() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let left = commit(&store, &[root], 1);
        let right = commit(&store, &[root], 2);
        let merge = commit(&store, &[left, right], 3);
        let one = commit(&store, &[merge], 4);
        let two = commit(&store, &[merge], 5);
        assert_eq!(merge_bases(&store, one, two).unwrap(), vec![merge]);
        // `left` is an ancestor of `merge`, so it is the base. `root` is common as well, and
        // `left` shadows it.
        assert_eq!(merge_bases(&store, merge, left).unwrap(), vec![left]);
    }

    #[test]
    fn a_criss_cross_has_two_bases() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let a = commit(&store, &[root], 1);
        let b = commit(&store, &[root], 2);
        // Each side merges the other one: neither merge is an ancestor of the other.
        let x = commit(&store, &[a, b], 3);
        let y = commit(&store, &[b, a], 4);
        let expected = sorted(vec![a, b]);
        assert_eq!(merge_bases(&store, x, y).unwrap(), expected);
        assert_eq!(merge_bases(&store, y, x).unwrap(), expected);
    }

    #[test]
    fn a_long_linear_history_is_walked_in_full_and_reads_each_commit_once() {
        const LENGTH: i64 = 2_000;
        let dir = TempDir::new();
        let store = dir.store();
        let mut tip = commit(&store, &[], 0);
        let mut middle = tip;
        for n in 1..LENGTH {
            tip = commit(&store, &[tip], n);
            if n == LENGTH / 2 {
                middle = tip;
            }
        }
        let counting = CountingStore {
            inner: &store,
            reads: Cell::new(0),
        };
        assert_eq!(merge_bases(&counting, tip, middle).unwrap(), vec![middle]);
        // A linear cost, not a quadratic one: the walk reads each commit once.
        assert_eq!(counting.reads.get(), LENGTH as usize);
    }

    #[test]
    fn a_branching_history_is_walked_in_full_and_reads_each_commit_once() {
        // Small, because every commit is a durable write. The number of paths doubles with each
        // diamond, so a walk without a set of seen commits is hopeless at this size already.
        const DIAMONDS: i64 = 50;
        let dir = TempDir::new();
        let store = dir.store();
        // A chain of diamonds: every step forks into two commits and merges them again, so every
        // commit except the tip and its two parents is reachable over more than one path.
        let mut tip = commit(&store, &[], 0);
        let mut middle = tip;
        let mut n = 1;
        for step in 0..DIAMONDS {
            let left = commit(&store, &[tip], n);
            let right = commit(&store, &[tip], n + 1);
            tip = commit(&store, &[left, right], n + 2);
            n += 3;
            if step == DIAMONDS / 2 {
                middle = tip;
            }
        }
        let counting = CountingStore {
            inner: &store,
            reads: Cell::new(0),
        };
        assert_eq!(merge_bases(&counting, tip, middle).unwrap(), vec![middle]);
        // The root and three commits for each diamond are reachable from the tip.
        assert_eq!(counting.reads.get(), 1 + 3 * DIAMONDS as usize);
    }

    #[test]
    fn an_absent_tip_is_reported_for_either_argument() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let present = commit(&store, &[], 1);
        for (a, b) in [(present, absent), (absent, present)] {
            let error = merge_bases(&store, a, b).unwrap_err();
            assert!(
                matches!(error, HistoryError::Missing { id, child: None } if id == absent),
                "{error}"
            );
            assert!(error.to_string().contains(&absent.to_string()));
            assert!(error.store_error().is_none());
        }
    }

    #[test]
    fn an_absent_parent_is_reported_with_the_commit_that_names_it() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let child = commit(&store, &[absent], 1);
        let tip = commit(&store, &[child], 2);
        let error = merge_bases(&store, tip, tip).unwrap_err();
        assert!(
            matches!(
                error,
                HistoryError::Missing { id, child: Some(c) } if id == absent && c == child
            ),
            "{error}"
        );
        let text = error.to_string();
        assert!(text.contains(&absent.to_string()), "{text}");
        assert!(text.contains(&child.to_string()), "{text}");
    }

    #[test]
    fn an_absent_parent_on_one_side_fails_before_a_result_is_returned() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let root = commit(&store, &[], 1);
        // `a` is intact down to the common ancestor `root`; `b` names `root` and an absent commit as its parents.
        let a = commit(&store, &[root], 2);
        let b = commit(&store, &[root, absent], 3);
        for (x, y) in [(a, b), (b, a)] {
            let error = merge_bases(&store, x, y).unwrap_err();
            assert!(
                matches!(
                    error,
                    HistoryError::Missing { id, child: Some(c) } if id == absent && c == b
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn the_messages_of_a_missing_commit_name_the_commit_and_its_child_in_the_right_places() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let child = commit(&store, &[absent], 1);
        let present = commit(&store, &[], 2);

        let tip = merge_bases(&store, present, absent).unwrap_err();
        assert_eq!(
            tip.to_string(),
            format!("commit {absent} is not in the object store")
        );

        let parent = merge_bases(&store, child, child).unwrap_err();
        assert_eq!(
            parent.to_string(),
            format!("commit {absent}, a parent of commit {child}, is not in the object store")
        );
    }

    #[test]
    fn a_read_error_on_a_parent_is_reported_with_its_message_once() {
        let dir = TempDir::new();
        let store = dir.store();
        let parent = commit(&store, &[], 0);
        let tip = commit(&store, &[parent], 1);
        let failing = FailingAt {
            inner: &store,
            id: parent.into(),
        };
        let error = merge_bases(&failing, tip, tip).unwrap_err();
        assert!(matches!(error, HistoryError::Read(_)), "{error}");
        let text = error.to_string();
        assert!(text.ends_with(DISK_MESSAGE), "{text}");
        assert_eq!(text.matches(DISK_MESSAGE).count(), 1, "{text}");
        assert!(error.store_error().is_some());
    }

    #[test]
    fn a_commit_with_a_body_that_is_not_canonical_is_no_store_error() {
        let dir = TempDir::new();
        let store = dir.store();
        let broken = CommitId::new(store.put_raw(Kind::Commit, b"not a commit").unwrap());
        let error = merge_bases(&store, broken, broken).unwrap_err();
        assert!(
            matches!(error, HistoryError::Read(ReadError::Commit { id, .. }) if id == broken),
            "{error}"
        );
        assert!(error.store_error().is_none());
    }

    #[test]
    fn a_failing_store_is_reported_with_its_message_once_and_keeps_its_cause() {
        let dir = TempDir::new();
        let root = commit(&dir.store(), &[], 0);
        let store = FaultyStore::new(dir.store(), true, false);
        let error = merge_bases(&store, root, root).unwrap_err();
        assert!(matches!(error, HistoryError::Read(_)));
        let text = error.to_string();
        assert!(text.ends_with(DISK_MESSAGE), "{text}");
        assert_eq!(text.matches(DISK_MESSAGE).count(), 1, "{text}");
        // The chain follows the convention of the crate: one link below the message.
        let first = error.source().expect("the cause of the cause");
        assert_eq!(first.to_string(), "the deepest cause");
        assert!(first.source().is_none());
        assert!(error.store_error().is_some());
    }

    #[test]
    fn a_limit_of_zero_gives_no_result_even_for_a_commit_and_itself() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let counting = CountingStore {
            inner: &store,
            reads: Cell::new(0),
        };
        assert_eq!(merge_bases_within(&counting, root, root, 0).unwrap(), None);
        assert_eq!(counting.reads.get(), 0);
        assert_eq!(
            merge_bases_within(&store, root, root, 1).unwrap(),
            Some(vec![root])
        );
    }

    #[test]
    fn a_walk_over_the_limit_stops_after_reading_that_many_commits() {
        const LENGTH: i64 = 40;
        const LIMIT: usize = 10;
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let mut tip = root;
        for n in 1..LENGTH {
            tip = commit(&store, &[tip], n);
        }
        let counting = CountingStore {
            inner: &store,
            reads: Cell::new(0),
        };
        assert_eq!(
            merge_bases_within(&counting, tip, root, LIMIT).unwrap(),
            None
        );
        // The cost follows the limit, not the length of the history.
        assert_eq!(counting.reads.get(), LIMIT);
        // The whole history fits into a limit of its length, and not into one less.
        assert_eq!(
            merge_bases_within(&store, tip, root, LENGTH as usize).unwrap(),
            Some(vec![root])
        );
        assert_eq!(
            merge_bases_within(&store, tip, root, LENGTH as usize - 1).unwrap(),
            None
        );
    }

    #[test]
    fn a_limited_walk_reports_a_defect_within_the_limit_and_not_beyond_it() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let child = commit(&store, &[absent], 1);
        let tip = commit(&store, &[child], 2);
        // `tip` and `child` are read; the next read would be the absent commit.
        assert_eq!(merge_bases_within(&store, tip, tip, 2).unwrap(), None);
        let error = merge_bases_within(&store, tip, tip, 3).unwrap_err();
        assert!(
            matches!(
                error,
                HistoryError::Missing { id, child: Some(c) } if id == absent && c == child
            ),
            "{error}"
        );
    }

    #[test]
    fn an_absent_tip_is_an_error_in_either_order_once_the_limit_holds_both_tips() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let root = commit(&store, &[], 1);
        let tip = commit(&store, &[root], 2);
        // The tips are read before the walks, so the history of `tip` cannot fill the limit and
        // hide the absent tip in either order.
        for (a, b) in [(tip, absent), (absent, tip)] {
            let error = merge_bases_within(&store, a, b, 2).unwrap_err();
            assert!(
                matches!(error, HistoryError::Missing { id, child: None } if id == absent),
                "{error}"
            );
            // A limit that cannot hold both tips reads nothing.
            let counting = CountingStore {
                inner: &store,
                reads: Cell::new(0),
            };
            assert_eq!(merge_bases_within(&counting, a, b, 1).unwrap(), None);
            assert_eq!(counting.reads.get(), 0);
        }
    }

    #[test]
    fn a_damaged_history_gives_the_same_outcome_in_either_order_at_every_limit() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        // One side has a long intact history, the other a parent that the store lacks. Which of
        // the two the walk reaches first decides between the limit and the error; the walk must
        // decide it the same way for both orders of the arguments.
        let mut long = commit(&store, &[], 1);
        for n in 2..8 {
            long = commit(&store, &[long], n);
        }
        let damaged = commit(&store, &[absent], 8);
        let (mut over, mut errors) = (0, 0);
        for max in 0..=10 {
            let one = merge_bases_within(&store, long, damaged, max);
            let two = merge_bases_within(&store, damaged, long, max);
            assert_eq!(format!("{one:?}"), format!("{two:?}"), "limit {max}");
            over += usize::from(matches!(one, Ok(None)));
            errors += usize::from(one.is_err());
        }
        // Both outcomes occur, so the test compares more than one kind of result.
        assert!(
            over > 0 && errors > 0,
            "{over} over the limit, {errors} errors"
        );
        let one = merge_bases(&store, long, damaged).unwrap_err();
        let two = merge_bases(&store, damaged, long).unwrap_err();
        assert_eq!(format!("{one:?}"), format!("{two:?}"));
    }

    /// Every ancestor of `id`, `id` included, computed without the store.
    fn reference_ancestors(history: &[Vec<usize>], id: usize) -> HashSet<usize> {
        let mut seen = HashSet::from([id]);
        let mut pending = vec![id];
        while let Some(next) = pending.pop() {
            for &parent in &history[next] {
                if seen.insert(parent) {
                    pending.push(parent);
                }
            }
        }
        seen
    }

    /// The generation number of `id` by the definition: the length of the longest path to a root.
    fn reference_generation(history: &[Vec<usize>], id: usize) -> u64 {
        history[id]
            .iter()
            .map(|&parent| reference_generation(history, parent) + 1)
            .max()
            .unwrap_or(0)
    }

    /// The bases by the definition: common ancestors that are no proper ancestor of another one.
    fn reference_bases(history: &[Vec<usize>], a: usize, b: usize) -> Vec<usize> {
        let from_a = reference_ancestors(history, a);
        let from_b = reference_ancestors(history, b);
        let common: Vec<usize> = from_a.intersection(&from_b).copied().collect();
        let mut best: Vec<usize> = common
            .iter()
            .copied()
            .filter(|&c| {
                !common
                    .iter()
                    .any(|&other| other != c && reference_ancestors(history, other).contains(&c))
            })
            .collect();
        best.sort_unstable();
        best
    }

    #[test]
    fn generated_histories_agree_with_the_definition_and_keep_the_laws() {
        const COMMITS: usize = 40;
        let histories = (cases() / 400).max(1);
        // How often the generator produced the interesting results, so that the test cannot pass
        // on trivial histories only. Checked for the default seed and at least the default number
        // of cases, which contain such pairs; another seed may not, and the fixed tests above
        // cover these results anyway.
        let (mut none, mut several, mut shadowed) = (0, 0, 0);
        for round in 0..histories {
            let mut rng = Rng::new(seed(), 0x6D62 + round as u64);
            let dir = TempDir::new();
            let store = dir.store();
            // Commit i has zero, one, or two distinct parents among the commits before it, so the
            // generated graphs contain forks, merges, several roots, and criss-crosses.
            let mut shape: Vec<Vec<usize>> = Vec::new();
            let mut ids: Vec<CommitId> = Vec::new();
            for i in 0..COMMITS {
                let mut parents = Vec::new();
                if i > 0 {
                    for _ in 0..rng.below(3) {
                        let parent = rng.below(i);
                        if !parents.contains(&parent) {
                            parents.push(parent);
                        }
                    }
                }
                let parent_ids: Vec<CommitId> = parents.iter().map(|&p| ids[p]).collect();
                ids.push(commit(&store, &parent_ids, i as i64));
                shape.push(parents);
            }
            for _ in 0..200 {
                let (a, b) = (rng.below(COMMITS), rng.below(COMMITS));
                let found = merge_bases(&store, ids[a], ids[b]).unwrap();
                let expected = sorted(
                    reference_bases(&shape, a, b)
                        .into_iter()
                        .map(|i| ids[i])
                        .collect(),
                );
                assert_eq!(
                    found,
                    expected,
                    "seed {}, round {round}, {a} and {b}",
                    seed()
                );
                none += usize::from(found.is_empty());
                several += usize::from(found.len() >= 2);
                // Another common ancestor shadows a common ancestor that is not a base, so the pair
                // has more common ancestors than bases. The bases are a subset of them.
                let common = reference_ancestors(&shape, a)
                    .intersection(&reference_ancestors(&shape, b))
                    .count();
                shadowed += usize::from(common > found.len());
                // Symmetry.
                assert_eq!(merge_bases(&store, ids[b], ids[a]).unwrap(), found);
                // The limited walk reads every commit that either tip reaches, counted without the
                // store. With that many reads it gives the result in either order, and with one
                // less it gives none.
                let read = reference_ancestors(&shape, a)
                    .union(&reference_ancestors(&shape, b))
                    .count();
                for (x, y) in [(a, b), (b, a)] {
                    assert_eq!(
                        merge_bases_within(&store, ids[x], ids[y], read).unwrap(),
                        Some(found.clone())
                    );
                    assert_eq!(
                        merge_bases_within(&store, ids[x], ids[y], read - 1).unwrap(),
                        None,
                        "seed {}, round {round}, {x} and {y}",
                        seed()
                    );
                }
                // The walk ordered by generation gives the same result, with a cold cache, which
                // computes every number from the store, and with a warm one, which holds the
                // numbers that the cold walk computed.
                let cold = merge_bases_by_generation(&store, ids[a], ids[b], &mut |_| None)
                    .unwrap_or_else(|_| panic!("seed {}, round {round}, {a} and {b}", seed()));
                assert_eq!(
                    cold.bases,
                    found,
                    "seed {}, round {round}, {a} and {b}",
                    seed()
                );
                for &(id, number) in &cold.computed {
                    let index = ids.iter().position(|other| *other == id).unwrap();
                    assert_eq!(number, reference_generation(&shape, index));
                }
                let warm_numbers: HashMap<CommitId, u64> = cold.computed.into_iter().collect();
                for (x, y) in [(a, b), (b, a)] {
                    let warm = merge_bases_by_generation(&store, ids[x], ids[y], &mut |id| {
                        warm_numbers.get(&id).copied()
                    })
                    .unwrap_or_else(|_| panic!("seed {}, round {round}, {x} and {y}", seed()));
                    assert_eq!(
                        warm.bases,
                        found,
                        "seed {}, round {round}, {x} and {y}",
                        seed()
                    );
                    assert!(warm.computed.is_empty());
                }
                // One damaged entry, too low, too high, or the greatest number, in a cache that
                // is otherwise right, either stops the walk or changes nothing in its result.
                let damaged = ids[rng.below(COMMITS)];
                if let Some(&number) = warm_numbers.get(&damaged) {
                    let wrong = match rng.below(4) {
                        0 => number.saturating_sub(1 + rng.below(3) as u64),
                        1 => number + 1 + rng.below(3) as u64,
                        2 => 0,
                        _ => u64::MAX,
                    };
                    let mut numbers = warm_numbers.clone();
                    numbers.insert(damaged, wrong);
                    match merge_bases_by_generation(&store, ids[a], ids[b], &mut |id| {
                        numbers.get(&id).copied()
                    }) {
                        Ok(walked) => assert_eq!(
                            walked.bases,
                            found,
                            "seed {}, round {round}, {a} and {b}, {wrong} for {number}",
                            seed()
                        ),
                        Err(GenerationStop::Inconsistent(_)) => {}
                        Err(GenerationStop::History(error)) => panic!("{error}"),
                    }
                }
                // The result is an antichain: no base is an ancestor of another one.
                let bases: Vec<usize> = found
                    .iter()
                    .map(|id| ids.iter().position(|other| other == id).unwrap())
                    .collect();
                for &x in &bases {
                    for &y in &bases {
                        assert!(
                            x == y || !reference_ancestors(&shape, y).contains(&x),
                            "seed {}, round {round}, {x} below {y}",
                            seed()
                        );
                    }
                }
                // The ancestor is the base if one side is an ancestor of the other.
                if reference_ancestors(&shape, a).contains(&b) {
                    assert_eq!(found, vec![ids[b]]);
                }
                if reference_ancestors(&shape, b).contains(&a) {
                    assert_eq!(found, vec![ids[a]]);
                }
            }
        }
        if seed() == DEFAULT_SEED && cases() >= DEFAULT_CASES {
            assert!(none > 0, "no generated pair without a common ancestor");
            assert!(several > 0, "no generated pair with several bases");
            assert!(shadowed > 0, "no generated pair with a shadowed candidate");
        }
    }

    /// A long `main` and a short branch from near its tip: the tip of `main`, the tip of the
    /// branch, the fork, and the root.
    fn long_main_and_short_branch(
        store: &dyn ObjectStore,
        length: i64,
        branch: i64,
    ) -> (CommitId, CommitId, CommitId, CommitId) {
        let root = commit(store, &[], 0);
        let mut main = root;
        for n in 1..length {
            main = commit(store, &[main], n);
        }
        let fork = main;
        for n in length..length + 2 {
            main = commit(store, &[main], n);
        }
        let mut side = fork;
        for n in 0..branch {
            side = commit(store, &[side], length + 2 + n);
        }
        (main, side, fork, root)
    }

    #[test]
    fn a_warm_walk_by_generation_reads_the_divergence_and_not_the_history() {
        const LENGTH: i64 = 2_000;
        let dir = TempDir::new();
        let store = dir.store();
        let (main, side, fork, _) = long_main_and_short_branch(&store, LENGTH, 3);
        let counting = CountingStore {
            inner: &store,
            reads: Cell::new(0),
        };
        let cold = merge_bases_by_generation(&counting, main, side, &mut |_| None).unwrap();
        assert_eq!(cold.bases, vec![fork]);
        // A cold walk reads each commit once, as the full walk does.
        assert_eq!(counting.reads.get(), LENGTH as usize + 5);
        assert_eq!(cold.computed.len(), LENGTH as usize + 5);
        let numbers: HashMap<CommitId, u64> = cold.computed.into_iter().collect();
        counting.reads.set(0);
        let warm =
            merge_bases_by_generation(&counting, main, side, &mut |id| numbers.get(&id).copied())
                .unwrap();
        assert_eq!(warm.bases, vec![fork]);
        // The two commits of `main` above the fork, the three of the branch, the fork, and the
        // parent of the fork, which is checked when it enters the queue.
        assert_eq!(counting.reads.get(), 7);
    }

    #[test]
    fn a_cached_number_that_does_not_fit_its_parents_stops_the_walk() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let left = commit(&store, &[root], 1);
        let right = commit(&store, &[root], 2);
        let numbers = HashMap::from([(root, 0), (left, 1), (right, 5)]);
        let stop =
            merge_bases_by_generation(&store, left, right, &mut |id| numbers.get(&id).copied())
                .unwrap_err();
        assert!(
            matches!(stop, GenerationStop::Inconsistent(id) if id == right),
            "{stop:?}"
        );
    }

    #[test]
    fn a_walk_by_generation_reports_an_absent_tip_or_parent_as_the_full_walk_does() {
        let dir = TempDir::new();
        let store = dir.store();
        let other = TempDir::new();
        let absent = commit(&other.store(), &[], 0);
        let child = commit(&store, &[absent], 1);
        let present = commit(&store, &[], 2);
        for (a, b) in [(present, absent), (absent, present), (child, present)] {
            let full = merge_bases(&store, a, b).unwrap_err();
            let GenerationStop::History(by_generation) =
                merge_bases_by_generation(&store, a, b, &mut |_| None).unwrap_err()
            else {
                panic!("a history error");
            };
            assert_eq!(format!("{by_generation:?}"), format!("{full:?}"));
        }
    }

    #[test]
    fn a_number_that_is_too_low_on_a_parent_that_is_never_taken_changes_no_result() {
        // `z` merges `w` and `q`, and both tips have `z` and `p` as parents. The cache says 0 for
        // `w`, whose number is 2: `z` still fits its parents (1 + max(0, 2) = 3), and `w` only
        // enters the queue below the base `z`.
        let dir = TempDir::new();
        let store = dir.store();
        let r = commit(&store, &[], 0);
        let p = commit(&store, &[r], 1);
        let w = commit(&store, &[p], 2);
        let s = commit(&store, &[r], 3);
        let q = commit(&store, &[s], 4);
        let z = commit(&store, &[w, q], 5);
        let a = commit(&store, &[z, p], 6);
        let b = commit(&store, &[z, p], 7);
        assert_eq!(merge_bases(&store, a, b).unwrap(), vec![z]);
        let numbers = HashMap::from([
            (r, 0),
            (p, 1),
            (w, 0),
            (s, 1),
            (q, 2),
            (z, 3),
            (a, 4),
            (b, 4),
        ]);
        let stop = merge_bases_by_generation(&store, a, b, &mut |id| numbers.get(&id).copied())
            .unwrap_err();
        assert!(
            matches!(stop, GenerationStop::Inconsistent(id) if id == w),
            "{stop:?}"
        );
    }

    #[test]
    fn the_greatest_number_in_the_cache_stops_the_walk_and_overflows_nothing() {
        let dir = TempDir::new();
        let store = dir.store();
        let root = commit(&store, &[], 0);
        let child = commit(&store, &[root], 1);
        let other = commit(&store, &[root], 2);
        // The root has the greatest number, so its children have none.
        let numbers = HashMap::from([(root, u64::MAX)]);
        let stop =
            merge_bases_by_generation(&store, child, other, &mut |id| numbers.get(&id).copied())
                .unwrap_err();
        assert!(
            matches!(stop, GenerationStop::Inconsistent(id) if id == child || id == other),
            "{stop:?}"
        );
    }
}
