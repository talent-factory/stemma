# ADR-033: Generation numbers for the merge base

**Status:** Implemented

**Amends:** ADR-017

Decided by the author in STEMMA-470, which asks for the generation number that ADR-017 names as
"a later optimisation if a measurement asks for it". Built in the same issue (see "As built").

## Context

`merge_bases` walks the full ancestor sets of both tips (ADR-017, "Alternatives considered").
Its cost is linear in the commits that either tip reaches, however near the fork of the two
tips is. `merge_bases_within` (STEMMA-469) bounds the cost of a call by giving up, but it still
reads every commit down to the roots, so on a long history it gives up even for a branch one
commit away from `main`. A caller that asks for the merge base of a branch and `main` often
pays for the whole history on every call.

The measurement that ADR-017 waits for, taken in STEMMA-470 on a release build: a linear `main`
of 10 000 commits and a branch of three commits that forks two commits below its tip. The full
walk takes 0.25 to 0.39 s per call and reads all 10 005 commits, of which the walk by
generation needs seven.

A commit date cannot order the walk: it is self-reported (ADR-005) and may be wrong, and a walk
by date that stops early can then miss a base or return one that is not the best. A generation
number is not reported by anyone: it follows from the graph.

## Decision

1. **The generation number is derived data.** The generation number of a commit is the length
   of the longest path from it to a root: 0 for a root, otherwise one more than the greatest
   generation number of its parents. It is a function of the commit and its ancestors, so it
   lives in the cache of ADR-017 as the kind `generation` (version 1), without a sub-key
   (ADR-032): one file per commit, `derived/generation-v1/b3/<2>/<62>`. Every rule of ADR-017
   for an entry holds: computed on demand, stored best effort under the lock of the
   references, never for the working-copy commit of a worktree, removed by the purge.
2. **The walk is ordered by generation and ends at the fork.** `Repository::merge_bases` takes
   the commits in the order of their generation numbers, the greatest first, and marks each
   with the tips that reach it. A commit has a greater number than each of its ancestors, so
   every child of a commit is taken before the commit, and its marks are complete when it is
   taken. A commit that both tips reach is a base unless it lies below a base already found;
   the walk marks what lies below a base and ends when every commit it holds lies below one.
3. **The result does not change.** The result is that of `merge_bases`: every best common
   ancestor, sorted by ID, for either order of the arguments. The function `merge_bases` over
   the object store stays as it is, for the callers that have a store and no repository. As
   ADR-017 foresaw, the generation number changes the inputs of the function (a handle to the
   cache, and the format version that the first entry raises), not its result.
4. **Without an entry the walk computes it.** A commit without an entry gets its number from
   its parents, computed from the store down to the commits whose number is known, or to the
   roots: a cold cache costs one full walk, as `merge_bases` does, and stores the numbers for
   the next call. A store that fails, or a lock that is held, costs time and no correctness.
5. **A number that does not fit is not believed; any other is.** The walk checks every commit
   when it enters the queue: its number must be one more than the greatest number of its
   parents, and that sum must not overflow. An entry that fails the check makes the call walk
   again without the cache, and the numbers of that walk replace the entries. The check sees
   one level below the queue, so one wrong entry in a cache that is otherwise right either
   fails it or changes nothing in the result. A wrong entry further below is believed, as
   ADR-017 believes every damaged entry that is well formed: the numbers computed from it fit
   their parents, so no check sees it, and it can change the result and is stored with them.
   A walk that ends at the fork cannot tell such an entry from a right one without reading the
   history below the fork, which is the cost it saves. Removing `derived/`, or a purge,
   repairs it.

## As built

Built in STEMMA-470 in `stemma-core`: `merge_base::merge_bases_by_generation` is the walk over
a store and a source of cached numbers, and `repository/generation.rs` holds the kind, its
encoding, and `Repository::merge_bases`.

- **The encoding.** Text: `stemma-generation 1` and `generation <n>`, each on its own line. The
  decoder encodes the number again and compares the bytes, so a sign, a leading zero, or a
  further line is refused. A reader reads at most 64 bytes.
- **The parents come from the store.** The entry holds the number only. The walk reads each
  commit that enters its queue from the store, so a damaged entry cannot invent an edge or a
  cycle; it reads each commit at most once. The check on entry, not on the take, was a finding
  of the review: a number that is too low on a parent that is queued below a base and never
  taken passed a check on the take and let the walk report a second, wrong base. A second
  review found the limit of any such check: an entry two levels below the queue, and the
  numbers computed from it, pass it. The test
  `a_damaged_entry_below_the_queue_is_believed_until_the_cache_is_removed` holds that case.
- **The measurement.** The ignored test `measure_merge_bases_on_a_long_history` builds the
  history above; on a release build the full walk takes 0.25 to 0.39 s, the first call of
  `Repository::merge_bases` 2.0 s (it computes and writes 10 005 entries), and every later call
  0.3 ms.
- **What a warm walk does not see.** It does not read the commits below the fork, so it does not
  notice an ancestor there whose object is lost; a cold walk and `merge_bases` report it as
  `HistoryError::Missing`.
- **The callers.** The operations that merge, rebase, accept, or push keep calling `merge_bases`
  over the store. Several of them ask while they hold the lock of the references, under which no
  entry can be stored; moving them to the cached walk is left to a later issue.
  `Repository::merge_bases` is for a caller that asks for the merge base without the lock, such
  as the API (ADR-015).

## Consequences

- A merge base on a warm cache costs the commits between the tips and their bases, not the
  history. The first call on a long history costs a full walk and one write per commit.
- The cache holds one more small file per commit that a merge base reached.
- The result of a merge base depends on the graph and, through a damaged entry that is well
  formed, on the cache, as every query on the cache of ADR-017 does; a date never changes it.
  The full walk `merge_bases` over the store does not read the cache.

## Alternatives

- **A commit date as the order of the walk.** Rejected: it is self-reported and may be wrong
  (above).
- **The parents in the entry, as the index of commit messages holds them.** A warm walk would
  read no commit. A damaged entry could then name a parent that is none and change the result of
  a merge, which the index of messages can only reorder. Rejected; the read of the commit costs
  little against the walk it saves.
- **A number that is stored in the commit.** Git keeps it in a separate file as well; in the
  commit it would change the object model and every ID. Rejected, as ADR-017 rejects derived
  data in objects.
- **A bound of the walk instead of a cache.** `merge_bases_within` does that, and it gives up on a
  long history even for a near fork (above).
