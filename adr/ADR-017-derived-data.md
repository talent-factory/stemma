# ADR-017: Derived data

**Status:** Implemented

Accepted. Decisions marked *(confirmed)* agreed with the author on
2026-10-27 (STEMMA-18). Nothing here was implemented then. Phase 2 shipped without a cache: the diff
reads both sides anew on every call and writes nothing under `.stemma/derived/`. `log` of phase 3
(STEMMA-164) ships without one as well, as the alternatives below allow. The first slice that
needs derived data, such as blame or the history of a path, turns it into code. The ADR amends ADR-009 (the layout
names `derived/`) and ADR-014 (step 8 of the purge deletes it). The open items below are questions
for later slices; none of them changes a decision above. STEMMA-454 built the cache with its first
kind, blame, and raised the format to 28, and then the second kind, the index of commit messages
(see "As built"). ADR-032 amends it: a kind may have
a sub-key, such as the path of a blame, and the entry of a commit is then a directory with one
file per sub-key. ADR-033 amends it as well: the generation number of the alternatives below is
built as the third kind, `generation`, and orders the walk of `Repository::merge_bases`
(STEMMA-470).

## Context

ADR-015 adopts one idea of Scion: blame, path history, and indexes of the log are derived data.
They are defined recursively from the values for the parents of a commit, they can change without
touching a stored object, and they are never the source of truth. ADR-015 leaves open where such
data lives, when it is computed, and how it becomes invalid. `log` (phase 3) needs an answer,
because it walks the history and must not walk it again for every call. The diff of phase 2 was
expected to need one as well, but it reads both sides anew on every call and has no use for a
cache.

Four facts of the existing design bound the answer:

- Objects are content-addressed and immutable (ADR-005, ADR-007). A value that is a function of
  one commit and its ancestors cannot become stale because a commit changes; it can only become
  wrong because the algorithm changes.
- The working copy is a commit that is replaced whenever its files change (ADR-010). Its ID
  changes with them, so a value stored for it soon goes stale.
- A purge removes content from the history and from the operation log (ADR-014). A copy of that
  content in a cache would defeat the purge.
- Every writer of `tmp/` holds `refs.lock`, and whoever takes the lock empties `tmp/` (ADR-011,
  STEMMA-31). A new writer must keep that rule true.

## Decision

### Derived data is a cache outside the object model *(confirmed)*

Derived data lives in `.stemma/derived/`, next to `objects/` and not inside it (ADR-009). No
object, no reference, and no entry of the operation log refers to it, and no ID is computed from
it. A repository without the directory is complete; deleting the directory loses time and nothing
else. `Repository::open` does not check it. A clone, a fetch, and a push never copy it: it is
local and can be recomputed.

### The key is the kind, its version, and the commit *(confirmed)*

An entry is a file at `derived/<kind>-v<n>/<algorithm>/<first 2 hex digits>/<remaining hex
digits>`, the path form of ADR-007 for the ID of the commit, so that no colon of an ID ends up in
a file name (ADR-005). The version `n` belongs to the algorithm and the encoding of the kind and
rises when either changes. Entries of an older version are never read; the purge of ADR-014 or a
later cleanup (open items) removes them. Commits do not change, so an entry needs no other
invalidation: a new commit adds entries and invalidates none.

The encoding of every kind is deterministic: the same value gives the same bytes. A decoder
distrusts its input; an entry that it cannot decode is ignored and computed again.

### Computation is deferred and recursive *(confirmed)*

Nothing is computed by `commit`, `track`, or any other writing command. A query asks the core
for the value of a commit; the core reads the entry, or computes it from the entries of the
parents (computing those first, without recursion on the call stack for long histories) and
stores it. Eager computation is rejected because most kinds are never asked for, and a command
would pay for all of them; it is not rejected for the lock, because a query takes the lock as
well (ADR-010). A later command may fill the cache ahead of time; the format does not change
for it.

### Every commit but the working copy is stored *(confirmed)*

The value for the commit of the working copy (ADR-010) is computed from the stored value of its
parent and the changes of the working copy, in memory, and dropped. The value of every other
commit is stored, reachable from a branch or not: no check of reachability is needed, and a
detached HEAD or a rewritten branch needs no rule.

### Writes hold the lock of the references *(confirmed)*

A query reads and computes without a lock. To store its entries it takes `refs.lock`, as every
writer of `tmp/` does (ADR-011), writes each entry to `tmp/`, and moves it into place by a rename,
as objects are (ADR-007). Three rules keep the cache clean:

- A write is best-effort. If the lock is held (including by a purge, `PurgePending`), or if a
  write fails, the query returns its value and stores nothing; the next query computes it again.
- Under the lock, the writer stores an entry only if the object of its commit still exists. A
  purge deletes the commits that its rewrite replaced (ADR-014), so a query that began before a
  purge cannot put a value for a deleted commit back. The value of a commit that a purge kept
  was computed from a history that the purge did not change, so it holds nothing that the purge
  removed.
- The lock is held for the writes only, not for the computation.

### A purge removes the cache *(confirmed)*

Derived data can hold content that a purge must remove, for example the lines of a blame. Step 8
of the purge deletes `.stemma/derived/` completely, with the delete set and before the journal is
removed. `--resume` repeats it; `--abort` leaves it alone, because nothing has been removed before
the `purge` entry (ADR-014). The next queries recompute what they need.

### The first entry raises the format version *(confirmed)*

The command that stores the first entry raises `.stemma/format` to the next version, under the
lock and by the rule of ADR-009 (a version never sinks). An older program then refuses the
repository instead of opening it and purging without knowing `derived/`, which would leave the
cache in place and report success. A repository that never stores an entry stays at its version.
The version is raised again only if a later ADR changes the cache itself.

### The operations belong to the core *(confirmed)*

Each kind is an operation of `Repository` that the CLI and, later, the API call (ADR-015, API
parity). The format of the value of a kind is decided by the slice that introduces the kind, and
documented in the book chapter of that slice.

## Consequences

- The cache is optional, but the format version is not: the first stored entry makes the
  repository unreadable for older programs, which is the price of a purge that cannot miss it.
- The first query on a long history is slow; later ones are fast. A shared repository on a hub
  (phase 5) can keep its own cache by the same rules.
- A change of an algorithm costs one bump of `n` and no migration.
- A query that stores entries takes the lock for a short time, so it can fail to store while a
  writer holds it. That costs time and no correctness.
- Every kind carries a version, a deterministic encoding, a decoder that distrusts its input,
  and a test that the result with a cold cache equals the result with a warm one.
- The purge becomes slightly more expensive for the next queries, and it does not need to know
  what the cache holds.

## Alternatives considered

- **Store derived data as objects.** It would put a function of the history into the object
  model, give it IDs, and force a purge to rewrite it. Rejected: this is the opposite of
  Scion's definition.
- **Compute eagerly on commit.** Rejected for the kinds that nobody asks for (above).
- **Write without the lock, with a generation mark.** Keeps queries lock-free, but needs a
  scratch directory of its own, a mark that the purge changes, and a check before every rename.
  Rejected for now: the lock is the rule that ADR-011 and ADR-014 already rely on.
- **No cache, compute on every call.** Possible at the target scale (ADR-015) for `log`, but
  blame over a history of thousands of commits is not. The first slice may ship without a cache
  and add it later.
- **A generation number for the merge base.** `merge_bases` walks the full ancestor sets of both
  tips and reads no commit date, which is linear in the size of the history. A generation number
  (the length of the longest path to a root) would end the walk early, but it is derived data
  with a cache of its own. It is a later optimisation if a measurement asks for it. It would
  change the inputs of the function (a handle to the cache, and the format version that the first
  entry raises), not its result.
- **One database file** (for example SQLite). A new dependency (level 2 under ADR-004), a lock
  of its own, and a second durability story. Rejected for now; files by key are enough.

## As built

Built in STEMMA-454 in `stemma-core` (`repository/derived.rs` for the cache,
`repository/blame.rs` for the first kind):

- **The cache.** `Repository::store_derived` stores the entries of one query as the rules above
  say: best effort, under `refs.lock` for the writes only, only for a commit whose object still
  exists, each entry written to `tmp/` and renamed into place. The lock is held for 32 entries at
  a time, because a writer of the references does not wait for it. An entry is not flushed: it
  replaces only a computation, and one that a crash leaves empty or cut short is refused by its
  decoder and computed again. An entry that cannot be written is skipped, and the others are
  stored; a lock that is held when a batch begins ends the writes, and what earlier batches
  stored stays. This narrows "stores nothing" of the rule above to the entries that are not
  written yet. Before the first entry
  the repository rises to format 28 (ADR-009); a repository that never stores one keeps its
  version until its next entry of the log or its next purge, which raise it to 28 as well. A
  reader does not read a link that it finds at the path of an entry, reads at most the limit
  that the query gives (for blame, from the number of lines of the file), and computes an entry
  again that is not a regular file or that the decoder rejects; it reports no error for one.
- **The first kind: blame.** The value of the kind `blame` (version 1) for a commit is the blame
  of every file of the commit. Only the files that a query asked for are stored, so the entry
  of a commit, `derived/blame-v1/b3/<2>/<62>`, is a directory, and the value for one path is the
  file in it that is named by the 64 hexadecimal digits of the BLAKE3 hash of the path: the
  path is the sub-key of ADR-032. The name holds no `/` and no colon of an ID.
- **The value of a blame.** For each line of the file, the commit that brought the line and its
  number there. A commit whose parent holds the same blob at the path has the value of the first
  such parent; otherwise a line that the edit script of the diff keeps from a parent takes the
  value of that line of the parent, the parents tried in their order, and every other line comes
  from the commit itself. A parent without the file, or with a binary or too large file, gives no
  line. A path is followed as it is, without rename detection. A symbolic link is no file to
  blame. A commit with an open conflict is
  read as the tree that shows it (ADR-010), built in memory.
- **The encoding of a blame.** Text: `stemma-blame 1`, `path <path>`, `lines <n>`,
  `origins <k>`, the `k` commit IDs in the order of their first line, and one line
  `<origin index> <first line> <count>` for each maximal run of lines that come from following
  lines of one origin. The decoder accepts only that form: it encodes the value again and
  compares the bytes, and checks the path and that the number of lines is that of the file. An
  entry holds IDs and line numbers, no content of a file.
- **The operations.** `Repository::blame(commit, path)` and `Repository::blame_before(commit,
  path)`, the blame at the first parent: the blame before the change. They take no actor and ask
  no authorizer, as no read does (ADR-002), and they work on a bare repository. The walk keeps
  its own stack, so a long history does not grow the call stack. It stores the value of every
  commit that it passed and did not read from the cache, also of a commit that took the value of
  a parent, except the working-copy commits of all worktrees and a value that holds a boundary
  line (below). It learns once per blob whether
  it is text and how many lines it has. Every object that cannot be read is reported as
  `BlameError::Store`, `Missing`, or `Damaged`, also on the way through the tree that shows a
  conflict; `BlameError::store_error` finds the error of the store, also for a commit.
- **A boundary in a clone** (STEMMA-467). A clone can hold a tip of a purge of the hub
  without the parents below it (STEMMA-413). A missing parent is a known boundary where the
  walk of a purge that the log of the clone recorded ends at it and no remote reference reaches
  it: neither a remote reference `main` that the entry of the purge recorded, the rule of the
  fold and the guard, nor one that the clone holds now, as the hub still serves the history below
  it. The log is read and those tips are walked only when the blame first misses a parent, on
  every call, as no value at a boundary is stored. Where the walk meets a known boundary before a
  parent with the same blob, the commit above it is a boundary: each of its lines is given to
  it and marked (`BlameLine::is_boundary`), as Git marks the lines of a boundary commit, and the
  commits above take the mark with the line. Treating the missing history as the start of the file was
  rejected in the review of STEMMA-454: every older line would fall to the tip of the purge.
  A value that holds a boundary line is not stored, for the boundary as for every commit whose
  value took such a line, because it changes once the clone holds the parents again; then the
  blame is whole and stored. Any other missing parent stays damage (`BlameError::History`). A
  log that cannot be read is `BlameError::Log`, remote references that cannot be read are
  `BlameError::Refs`, and a walk of the tips that fails is `BlameError::History` with its own
  cause, also a parent missing below a recorded remote reference `main`, so that a failure
  neither hides a boundary nor passes for damage. A bare repository is a hub and knows no boundary. `blame_before` of a commit whose
  first parent is a known boundary reports the missing parent as well.
- **The purge.** Step 8 removes `derived/` after the delete set and before the journal (ADR-014).
  A failure stops the purge at that step, and `--resume` repeats it.
- **The removal of unreachable objects** (ADR-007) on a bare repository removes the entries of
  every kind for the commits that it removed, best effort. This settles the first open item for
  a bare repository.
- **The second kind: the index of commit messages.** The index of a commit is the index of its
  parents with the words of its own message. The cache stores the part that each commit adds,
  as the kind `messages` (version 1) without a sub-key: one file per commit,
  `derived/messages-v1/b3/<2>/<62>`. A full index per commit would repeat the index of every
  ancestor and grow with the square of the history; the parts grow with it linearly. A word is a
  maximal run of alphanumeric characters (Unicode), each lowered on its own, so that a final
  `Σ` is `σ` as elsewhere; what the lowering adds that is not alphanumeric, such as the dot of
  `İ`, is dropped. A combining mark is not alphanumeric, so it ends a word and is dropped: a
  decomposed `café` holds the word `cafe`.
- **The encoding of a part.** Text: `stemma-messages 1`, `time <commit date>`, `parents <k>`,
  the `k` parent IDs in their order, `words <n>`, and the `n` words, sorted by their bytes and
  each once. The decoder accepts only that form: it refuses an empty word and one with a space
  or a control character, checks the order, encodes the part again, and compares the bytes. A
  reader reads at most 1 MiB; a part whose encoding is larger is not stored and is computed on
  every search. An entry holds the words of a message and no content of a file; a purge removes it
  with the rest of the cache.
- **The search.** `Repository::search_messages(starts, query, limit)` lists the commits that the
  starts reach whose message holds every word of the query, a word of the query matching a word
  of the message that begins with it, in the order of `stemma log` with all parents, at most
  `limit` of them. A query without a word matches every commit. It reads the starts from the
  store, so that an unknown start is refused although the cache may hold its entry, and takes
  their parts from their commits; an entry of a start that differs is replaced. The part of
  every other commit comes from the cache, or from the commit in the store if the cache has
  none. A warm search therefore reads no other commit: the date orders the list, and the parents
  continue the walk. It also does not notice an ancestor whose object is lost, which a cold
  search and `log` report as `Missing`. The order needs the whole reachable set, so the search
  reads all of it before it lists the first commit. It stores the part of every commit that it
  read from the store, except the working-copy commits of all worktrees. It takes no actor and
  asks no authorizer, and it works on a bare repository. An unknown start is
  `MessageSearchError::UnknownCommit`, a commit of the history that cannot be read
  `MessageSearchError::History`.
- **A damaged entry that is well formed.** Commits form no cycle and name no absent parent in
  an intact store, as their IDs follow from their content. A damaged entry can do both: name a
  descendant as a parent, so that the commits on the cycle are never listed, or a parent that
  the store lacks. The search lists the whole set, also past the limit. If a commit is left
  over, it removes the entries of the commits on the cycle, best effort, so that a write that
  fails does not keep the cycle; if the walk fails, it walks again from the store alone, and
  the parts of that walk replace the entries. Any other damaged but well-formed entry is
  believed, as for blame.
- No command of the command line reads the cache yet; the operations are for the API (ADR-015).

## Open items

- [ ] Whether entries of commits that a rewrite left unreachable in a repository with a working
      copy, and entries of an older version, are removed by a command of their own or only by
      the purge. They cost space and nothing else. On a bare repository, the removal of
      unreachable objects removes the entries of the commits it removes (STEMMA-454).
- [ ] A size bound of the cache, if the directory grows beyond what a machine should carry.
- [x] The first kind to implement, and whether a cache is part of that slice. The format
      version it raises is the next one after the version of the log chain. Settled in
      STEMMA-454: blame, with the cache, at format 28.
- [x] The second kind, an index of the commit messages for a search over them. Settled in
      STEMMA-454: one part per commit, without a sub-key, at the same format 28.
