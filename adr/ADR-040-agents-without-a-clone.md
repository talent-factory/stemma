# ADR-040: Agents without a clone

**Status:** Accepted

Proposed in STEMMA-427, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 to ADR-037 and the research note `docs/research/agent-interfaces.md` (STEMMA-420),
which leaves this question out. It waits for the author. The closing task of the map carries it
into chapter 9 and creates the slices. It answers the open item of ADR-015 on merges on the hub
for agents without a clone: whether phase 6 builds them, and in which requests. It confirms the
direction that ADR-015 fixed in phase 5 (STEMMA-278) and changes none of its sentences. It
answers the open item of ADR-031 on the request of a preview, the question of ADR-034
(decision 3) of how the hub reaches the result types of the API, and the question of ADR-037
of what the hub records of these requests. ADR-015 and ADR-031 note the answers in their history
when this ADR is accepted.
Accepted on 2026-12-30 with STEMMA-483, the last slice of the local API of phase 6: as decision
1 says, phase 6 builds none of its requests, and each comes with its trigger (decision 9).
ADR-015 and ADR-031 note the answers in their open items.

## Context

ADR-015 keeps a clone local first: every clone holds the full object store and a working copy,
and the hub stores, enforces, and merges nothing. Its open item fixes the direction for agents
that work without a clone, as in Scion: on request the hub computes the merge tree of the head
`H` onto the tip `T` with the pure function of the core and answers with the ID of the tree and
a preview of the verdict of the gate; the agent composes the commit itself, uploads it, and
signs an ordinary ref update. The hub creates no commit and never signs for an actor. The limits
are named there: such an actor has no operation log and so no anchor (ADR-026), the record of
the hub is the only trace of its acts, and it trusts the preview. Reading without a clone stays
bound to a reference (ADR-023).

What exists today:

- The transfer protocol (ADR-023) has the list of references, a fetch of everything reachable
  from a `want` and not from a `have`, an idempotent upload of objects, and the ref update
  (ADR-025). A `want` is bound to a reference, and no endpoint serves an object by its ID alone,
  since the hub cannot check cheaply that an object is reachable from a reference. Every message
  begins with `stemma-protocol <n>`; the number is 1.
- ADR-025 keeps six properties open for this ticket: the tree merge and the verdict stay pure
  functions on a bare repository; the accepting operation demands no log, no anchor, and no ID of
  a log; the upload and the connectivity check do not presuppose that every object comes from
  the sender; the store may receive objects from a computation; the record entry needs no second
  kind of signed part; and every later request is a new protocol number and changes no existing
  request.
- ADR-031 built the preview in the core: `Repository::preview_main` answers what the gate on a
  hub would decide now for an open pull request, with the tree of `M` (`Merge`), `Landed`, or
  the refusal and its reason, against a named tip `T`. It writes nothing: the tree merge stores
  into an overlay in memory that is dropped with the answer. The request on the wire is open.
- ADR-027 reserves one name for later endpoints, `api`, for namespaces and repositories alike.
  ADR-030 puts the requests of a namespace below `<hub>/<namespace>/api/`.
- ADR-034 runs the API next to a working copy and leaves the requests of the hub for agents
  without a clone to this ticket. ADR-037 keeps the call log local, in `.stemma/calls/`.

STEMMA-323 measured a clone of the Stemma history of this repository (35 MB raw) at 14.7 s and
one of a synthetic history of 1.06 GB at 367 s, on one machine with a hub on a loopback address
(`docs/research/store-measurement.md`). A fetch of a few commits costs a fraction of that. An
agent that keeps its clone between tasks pays the clone once.

## Decision

1. **Phase 6 builds the local API only; the requests of this ADR come later.** Phase 6 builds
   the layer, the MCP server, the call log, and the limits next to a working copy (ADR-034 to
   ADR-037). It builds no request for agents without a clone, on the hub or in a client. At the
   target scale of ADR-015 a clone is cheap and is paid once per machine, every agent of phase 6
   works in a working copy of its own (ADR-010, ADR-034), and the local API is the larger and
   more urgent part. This ADR fixes the requests so that the slice that builds them needs no new
   design, and so that the six properties of ADR-025 stay requirements until then. The triggers
   to build them are in decision 9.
2. **A commit without a clone needs no new request.** An agent that has read the trees it
   changes (decision 3) builds its blobs, trees, and commit in memory with the functions of the
   core, uploads the new objects with the upload of ADR-023, and signs a ref update of its branch
   (ADR-025). The connectivity check finds the unchanged objects in the store of the hub, which
   property 3 of ADR-025 allows. The `previous` of the ref update is the hash of the last record
   entry of the name (ADR-025): for a reference that exists, from the list of references, which
   names it; for a name that was deleted, from the record, which the agent reads with
   `POST <repo>/record/range`, since the chain of a name survives its deletion; `-` only for a
   name that the hub never saw. The write ownership, the lease,
   and the authorizer judge the update as they judge every other (ADR-004, ADR-025).
3. **Reading without a clone is a request bound to a reference.** `POST <repo>/api/read` names
   a reference, a commit `at`, and a path in the tree of that commit. It answers with an object
   stream of ADR-023: the commit, every tree on the path, and the object at its end, a tree or a
   blob; for an empty path, the commit and its root tree. The stream has the first line and the
   framing of ADR-023, but an order and a check of its own: the commit first, then the trees down
   the path, then the object at its end, so that the client checks each object on arrival
   against the ID that its parent names. There is no check of connectivity, which a stream of one
   path would fail, and the reader of a fetch is not reused. The client checks the commit against
   the ID that it named as `at`: the current tip from the list of
   references, an earlier value from the record entries, which it reads with
   `POST <repo>/record/range` (ADR-023).
   - `at` is the current tip of the reference, or, for `main` alone, an earlier value of `main`
     that the record of the hub names after the last rewind of `main`. An agent that reads many
     files of one commit reads them all at one `at`, while `main` moves. After the first push
     `main` moves only through the gate, onto an `M` with the single parent `T` (ADR-025), and
     it rewinds only for a purge (ADR-014); so every value since the last rewind is an ancestor
     of the tip, and the hub checks `at` against the record instead of by a walk while it keeps
     the rule of ADR-023 that it serves only what a reference reaches. A branch can be moved
     elsewhere by its write owner, so for a branch, and for a tag, `at` is the current tip.
   - A commit that is not allowed as `at` is refused with the error `unknown-at`; a value of
     `main` from before its last rewind, or an object that a purge removed below `at`, with the
     error `gone`. Neither says whether the store holds the object unnamed, as the refusal of a
     `want` does not (ADR-023).
   - A path that does not exist in the tree is refused with the error `no-path`, which names the
     path and the ID of the last tree on it that exists. The agent reads that tree with the
     shorter path.
   - The read is a reading request as a fetch is: without a token for a public repository, with
     the sign-in of ADR-024 for a private one, and with `not-readable` for a requester who may
     not read (ADR-023). It writes nothing and takes no lock.
   - The history of a path, a blame, and a diff are not requests of their own. A diff of two
     commits that the agent read is computed on its side with the functions of the core.
4. **The preview of ADR-031 becomes a request, and its answer carries the merge tree.**
   `POST <repo>/api/preview` names the pull request by the hash of its opening and answers with
   the answer of `Repository::preview_main`: `merge` with the tip `T` and the ID of the tree of
   `M`, `landed` with `T`, or `refused` with its reason and, where there is one, `T`. An answer
   `merge` is followed by an object stream with every tree and blob of the merge tree that the
   tree of `T` and the tree of the head do not hold at the same path, the comparison by path
   that a fetch uses as well. The hub does not ask its store which of them it holds, so the
   answer does not tell whether the store holds an object unnamed, such as one of a refused push
   (ADR-023). The agent checks that they hash to the tree that the answer names and uploads them
   with `M`, since the connectivity check runs before the gate (ADR-025). The preview stores
   nothing. The gate stores the merge tree when it judges the move of `main`, as it does for a
   clone (ADR-031), so property 4 of ADR-025 is in use there already; this ADR adds no other
   object that the hub computes and stores. The preview is a reading request with the same
   access as decision 3: the objects are computed from the head and from `T`, which the
   requester may read.
5. **A merge without a clone is the merge of a pull request into `main`, and the gate checks it
   again.** The agent opens and, where it may, approves with the statements of ADR-025, which it
   signs and submits with the existing request. It asks for the preview, builds `M` with the
   single parent `T`, the tree of the answer, and its own actor line, as a clone does
   (ADR-025), uploads `M` with the objects of decision 4, and signs the move of `main`: its
   `previous` and `old` are those of the `T` that the preview named, and its `evidence` line
   names the opening of the pull request, without which the gate refuses with `no-pull`
   (ADR-025). The gate on the hub runs the same verdict on its own state and refuses an `M` whose
   tree is not the merge (`not-the-merge`), and the compare-and-swap refuses a move whose `T` is
   no longer the tip (`Stale`). The trust that ADR-015 names is therefore bounded: a wrong or
   stale preview costs a refusal and a new attempt, never a wrong `main`. The preview is no approval
   (ADR-031, decision 4). A merge of one branch into another branch than `main` is not offered;
   the gate judges only `main`, and an agent that needs it works in a clone.
6. **The new requests lie below `<repo>/api/` and come with a new protocol number.** The name
   `api` is reserved for this (ADR-027); a new name directly below `<repo>/` would need a new
   reserved name, and a tighter name rule breaks names that exist. The two requests and their
   answers form the next protocol number at the time of the slice (property 6 of ADR-025). The
   messages of number 1 keep their form and their number, so a client that does not use the new
   requests is not affected. A hub of number 1 has no route below `<repo>/api/` and answers 404
   without a message of the protocol, which the client reports as a transport error with its
   status, as rule 3 of ADR-023 asks of every response without a readable message; its message
   adds that the hub may not offer the request. A hub of the new number answers a request below
   `<repo>/api/` that it does not know with `unsupported-version`. `unknown-at`, `gone`, and
   `no-path` are kinds of the error message, each with its fact lines, and travel with status
   404, like `unknown-want` (ADR-023).
7. **The hub answers in protocol messages, not in the JSON of the API.** The requests are
   messages of `stemma_core::protocol`: lines and the object stream, read by the strict readers
   of ADR-023. The hub therefore needs neither `stemma-api` nor its encoders, which answers the
   question of ADR-034 (decision 3). The JSON object of a result arises on the client: when the
   layer offers a read or a preview as an operation, it decodes the message and encodes the
   object, with the same encoder as the local operation that answers the same thing, so an agent
   reads one format (ADR-034, decision 2).
8. **The record stays the only trace of the hub, and it records writes only.** A read and a
   preview append no record entry and no held statement, as a fetch does not (ADR-023,
   ADR-031, decision 3). The acts of an agent without a clone are its ref updates in the record, its
   statements that the hub holds, and the actor lines of its commits, with model and session
   (ADR-002); its signature binds each of them to its key and its register entry. It has no
   operation log and so no anchor (ADR-026); the record is protected by the chain and the key of
   the hub, not by an anchor of the agent. Whether the hub logs reads for its operator is a
   matter of the hub and outside the protocol. The requests count against the bounds of the hub
   like every other request, with 429 and 503 (ADR-023); a preview costs a verdict, which the
   hub bounds (ADR-031).
9. **The triggers to build.** Any one of these opens the slice:
   - an agent host that offers no disk for a clone, used for this project or for a user of it;
   - a measured clone or fetch at the start of a task that an agent cannot avoid by keeping its
     clone, of more than 60 s, or of more than 10 % of the duration of the task, on a real host;
   - the hub needs the preview for readers in a browser or a tool (ADR-031); then the request of
     decision 4 may come alone, as a slice of the hub, before the rest.

   The slice builds the requests in `stemma-core` and the transport, their answers on the hub,
   and a client: the MCP server of ADR-034 bound to the address of a remote and an actor with a
   key instead of a working copy, with the tools for reading, the preview, the statements, and
   the commit of decision 2.

## Consequences

- Phase 6 stays local: every agent of phase 6 works in a clone, and its acts are in its
  operation log and its call log as well as in the record of the hub.
- The direction of ADR-015 is confirmed in each point: the hub computes and delivers, the agent
  composes and signs, and the hub creates no commit. It stores what it computes only where the
  gate does already.
- An agent without a clone downloads the merge tree once and uploads it once. For a merge that
  changes few files that is a few objects; a merge that rewrites many files costs their bytes
  twice.
- An agent without a clone cannot browse history beyond the current tips and the values of
  `main` in the record; it reads states, not a log.
- The protocol gains two requests and three kinds of error under a new number, and the hub
  keeps no state between two requests (ADR-023).

## Alternatives

- **Build the requests in phase 6.** Rejected for now: no trigger of decision 9 is reached, and
  the client without a working copy changes the binding of ADR-034 (decision 5), the place of the
  call log (ADR-037), and the key of the server (ADR-035, ADR-036), which phase 6 builds first for
  a working copy.
- **A merge request that stores the merge tree on the hub at the preview (property 4 of
  ADR-025).** Rejected: it makes a preview a write that needs a right and a quota, and it stores
  objects for every preview, also for a merge that never comes, where the gate stores them only
  for a move of `main` that arrives. The agent can upload the objects itself. The cost of the
  bytes twice is the trigger to revisit.
- **A signed merge order with a queue, from which the hub creates the commit.** Rejected by
  ADR-015 with its own trigger, which STEMMA-323 measured and found not reached; unchanged.
- **Reading by object ID.** Rejected by ADR-023: the hub cannot check cheaply that the object is
  reachable from a reference, and it would serve the unnamed objects of a refused push.
- **A shallow fetch (one commit and its trees).** Rejected: a fetch rests on the rule that who has
  a commit has everything below it (ADR-015, ADR-023), and a clone with a cut history would break
  the `have` of every later fetch.
- **Reading only at the current tip.** Rejected for `main`: on a `main` that moves several times
  an hour an agent that reads many files would restart its reads at every move.
- **Any earlier value that the record names, of every reference.** Rejected: an earlier value of
  a branch that was moved elsewhere, or of a deleted name, is reachable from no reference, and
  serving it would widen the rule of ADR-023.
- **The answers of the hub in the JSON of the API.** Rejected: the hub would need `stemma-api`
  and a second format next to the protocol, and the strict readers of ADR-023 would not cover it.

## Open items

- The wire form of the two requests and their answers, with the encoding of a path in a line,
  in the slice that builds them (ADR-023, ADR-005).
- Where the call log of a server without a working copy lives (ADR-037), and which actor
  checks it does at its start without a register at hand (ADR-036, decision 8).
- Whether reading needs a request for the history of a path, or a log of a reference beyond its
  values in the record.
- Whether the preview should also say if the register and the policy of the merge tree can be
  used (ADR-031, open item); an agent without a clone learns it only from a refusal of the gate.
