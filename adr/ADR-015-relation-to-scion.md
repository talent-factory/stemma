# ADR-015: Relation to Scion

**Status:** Accepted

Accepted. The decisions marked *(confirmed)* were agreed with the author on
2026-10-23 (STEMMA-17). The open items at the end are questions for later phases; none of them
changes a decision above. The decisions of phase 5 on merges on the hub (STEMMA-278) and on the
lock on the hub (STEMMA-272, STEMMA-273) were added on 2026-11-24; STEMMA-323 measured their
triggers on 2026-12-07 (see the open items).

## Context

In October 2026 Anthropic described Scion, an in-house version control system that replaced Git
for its monorepo (`anthropic2026redesigning`). Stemma is designed for agents as well, so the
question is which of its ideas Stemma shares and which it does not. Neither the book nor the
ADRs answered it so far.

The statements below were checked against the original article on 2026-10-23:

- Scion assumes that the server is always reachable, because "nearly all" of its clients are
  agents and jobs that are online by definition. Every commit, rebase, and merge happens on the
  server; the client keeps a bounded object cache and can compute very little on its own.
- The working copy is optional and sparse by design, and the protocol is centred on sparse and
  virtualized checkouts that materialize files on demand. The data of the repository is
  distributed; no fully materialized copy exists anywhere, not even on the server.
- All source control data is content-addressed and never changes once stored. Blame, path
  history, and the skip lists of the commit graph are derived data, defined recursively from
  their values for the parents.
- Scion discourages references other than the main branch and release branches, because global
  state that every server has to agree on is a looming scaling problem. Moving a reference is a
  compare-and-swap on a single row, separate from creating the changeset, so a commit takes no
  lock.
- Every query that the client uses is also exposed through the API, and many writes are too, so
  many jobs need no local repository at all.
- Three tiers (a daemon per node, a regional cache, and the authoritative server) answer the
  same requests. The article reports a growth from about 2,500 merged changes per day in May
  2026 to more than 30,000 in September. It calls Scion "by no means a suitable replacement for
  git for general use" and says that its concepts "really only make sense for truly enormous
  monorepos". It offers no public release.

Stemma starts from other premises: a full local object store, the working copy as a commit
(ADR-010), a local operation log (ADR-011), and branches with one write owner (ADR-004).

## Decision

### Target scale *(confirmed)*

Stemma aims at small teams: one repository with a history of up to a few gigabytes, tens of
actors (humans and agents), and hundreds of merges per day. These are orders of magnitude, not
limits that the code enforces. Monorepo scale is not a goal; by the article's own account, it is
the scale for which Scion's concepts are made.

### Local first *(confirmed)*

Every clone holds the full object store and a working copy, and every command works without a
server: today `track`, `commit`, `status`, and the operation log, later `merge` as well. At the
target scale a full store is cheap, and Stemma is also used in teaching, where students work on
their own machines and not always online. Scion's premise that nearly all clients are online
holds for Anthropic's agents and jobs, not for these users.

### The first hub stores and enforces; it does not merge *(confirmed)*

The first hub of Phase 5 stores objects and references and enforces permissions (ADR-003) and
the write ownership of branches (ADR-004). Commits and merges stay local: a clone builds the
merge commit, and the hub checks it again with the accepting operation of the core (ADR-025).
Commits and merges on the server, for agents that work without a clone as in Scion, are not
built in Phase 5; they come in Phase 6, together with API parity (STEMMA-278). When they come, the
hub runs the same operations of the core as the CLI; there is no second implementation of a
merge. "The same operations of the core" means the pure functions of the tree merge and of the
verdict of the gate. The hub creates no commit: it computes and delivers, and the actor composes
the commit and signs (see the open items).

### Short-lived branches with a lease *(confirmed)*

Agents work on named branches with one owner and a lease (ADR-004). A branch lives briefly and
is not continued after its merge (ADR-006); whether it is deleted then is open (ADR-008,
STEMMA-52). Scion discourages such references because global state threatens to limit its
scale across many servers. At the target scale one hub holds the references, so that cost does
not arise. A reference moves by compare-and-swap, as in Scion (ADR-008).

### Adopted from Scion *(confirmed)*

- **API parity.** Every query and every operation of the CLI is also an operation of the API
  (Phase 6). No function exists only in the CLI.
- **Derived data.** Blame, path history, and indexes of the log, once they exist, are recomputed
  from the commits and are never the source of truth (STEMMA-18).

Stemma shares with Scion the content-addressed, immutable data. It was the basis of Stemma
before the article (ADR-001, ADR-005, ADR-007); this ADR confirms it.

### Commits without a global lock: a goal, not the current state *(confirmed)*

Today one lock, `refs.lock`, serializes every command that writes to a repository, from its
first object to its last move of a reference (ADR-008, ADR-014). Writers do not conflict over
objects, because objects are content-addressed (ADR-007), but a second writer fails with
`Locked` while the first one runs. At the target scale, with one writer per clone, this is
acceptable. Commits without a global lock, with the move of a reference as the only serialized
step, as in Scion, are a goal for the hub, where many actors write to one repository
(STEMMA-19). Phase 5 is decided to reach the goal for the hub without rebuilding the lock
(STEMMA-272, STEMMA-273; not implemented yet): the upload of objects runs without the lock, and
`refs.lock` covers the ref update only, that is the connectivity check, the accepting operation,
the record entry and the compare-and-swap (ADR-025). No finer lock and no ref update without a
lock is built.

### Rejected for now *(confirmed)*

- Sparse and virtualized checkouts.
- Tiered caches between client and server.
- Infrastructure that is driven by scale, such as a distributed database as the store.

At the target scale they cost more than they save. The formats do not block them: trees are
content-addressed, so a later sparse checkout could fetch subtrees on demand. A new ADR revisits
the question if the target scale changes.

Stemma takes no code and no protocol from Scion.

## Consequences

- The design stays simple enough for one machine and for teaching. A clone works offline.
- Every actor needs the full history on disk. Above the target scale, clones and the first fetch
  become slow; Stemma accepts that.
- Branches as global state remain, which keeps ownership and review (ADR-004) easy to express.
- API parity holds for commands that exist before Phase 6 as well: each one rests on an
  operation of the core that the API can call later, not on logic in the CLI alone.
- Until STEMMA-19 is solved, two commands that write to the same repository at the same time do
  not both succeed; the second one fails with `Locked` and is retried.

## Open items

- Which measurements would trigger a review of the target scale, for example the size of the
  history or the merges per day that a hub has to serve. STEMMA-37 measured the cost of a
  snapshot and gives a first point of reference.
- Whether a later hub performs merges for agents without a clone. Decided for Phase 5
  (STEMMA-278): not in Phase 5; Phase 6, in the form that the hub computes and the actor signs.
  The direction, which Phase 6 confirms when it builds: on request the hub computes the merge
  tree of the head `H` onto the tip `T` with the pure function of the core and answers with the
  ID of the tree and a preview of the verdict of the gate; the agent composes the commit itself,
  uploads it and signs an ordinary ref update. The actor is the register entry whose key signs
  the ref update. Such an actor has no operation log and so no anchor (ADR-026); the record of
  the hub is the only trace of its acts, and it trusts the preview. Reading without a clone
  stays bound to a reference (ADR-023). The first hub keeps six properties open for this
  (ADR-025) and reserves one name for later endpoints (ADR-027). Rejected, with a trigger: a
  signed merge order with a queue on the hub, from which the hub creates the commit. Its trigger
  is a measured number of repetitions of a merge because of `Stale` at which merges regularly
  fail at the bound of the loop; it would then need an ADR of its own, because it changes the
  sentence that the hub never creates a commit.
  Answered by ADR-040 (accepted on 2026-12-30): phase 6 builds no request for agents without a
  clone; the requests are fixed in the direction above, the preview carries the merge tree, the
  gate checks the merge again, and each request comes with its trigger.
  Measured in STEMMA-323 (`docs/research/store-measurement.md`): of k merges that start at
  the same moment, the i-th lands in attempt i, so the bound of 8 attempts fails the ninth of
  nine; four writers at once landed every merge in attempts 1 to 4, and a repetition costs
  about 0.5 s on a short and 1.8 s on a long history. The proposed threshold is more than 1 % of
  the merges needing more than four attempts, or one merge failing at the bound, at the load of
  the target scale. It is not reached: at one merge per minute in a peak, more than four merges
  within 8 s, the time that four merges take on the long history, are rarer than one in a
  million windows.
- Concurrent commits and merges without a global lock on the hub (STEMMA-19). Stays open: the
  gate of the hub does not need it (ADR-025). The trigger is a measured waiting time for
  `refs.lock`; the pure computations of the accepting operation are moved before the lock
  first.
  Measured in STEMMA-323: a ref update holds the hub 18 to 81 ms for a branch and 46 ms (a
  history of 17 commits) to 519 ms (1503 commits) for a move of `main`, and a second writer
  waits for one holding time (37 to 53 ms). The proposed threshold for a ref update without a
  global lock is a lock that is busy more than half of the peak hour; at the target scale it is
  busy about 1.5 %, so it is not reached. The proposed threshold for moving the pure
  computations before the lock is a move of `main` that holds the lock 0.5 s or longer, more than
  half of it in the verdict and the connectivity check; it is reached, just, on the long history,
  where they take 500 of 519 ms. The holding time also grows by about 0.1 ms per entry of the
  record of the hub, which every call reads whole (ADR-025); that growth is the largest of the
  three over time, because it never shrinks: at the load that the measurement assumes it passes
  the fixed part of about 20 ms after about 200 entries.
- A measurement on Stemma stores, once `fetch` exists (STEMMA-270): the number of objects, the
  size of the stream, the duration of a clone and of a fetch, the holding time of `refs.lock` on
  the hub, and the count of repetitions of a merge because of `Stale`. Its numbers give the
  thresholds for a pack format (ADR-023) and for the two triggers above.
  Done in STEMMA-323 on the Stemma history of this repository and on a synthetic history of
  1503 commits and 1.06 GB raw, against a hub on a loopback address
  (`docs/research/store-measurement.md`, `scripts/measure-transfer.sh`). The numbers
  and the proposed thresholds stand in the two items above and in ADR-023; the measurement
  decides nothing.
