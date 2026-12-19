# ADR-023: The transfer protocol

**Status:** Accepted

Accepted for phase 5. Decided by the author on 2026-11-23 and 2026-11-24 (STEMMA-270
for the format, STEMMA-272 for the mapping to HTTP, with the addenda of STEMMA-56, STEMMA-273,
STEMMA-274 and STEMMA-276) and carried into the ADRs by STEMMA-280. The module
`stemma_core::protocol` exists with the first number and the first four messages (STEMMA-283, see
"The first number is 1"), with the ref update and its receipt (STEMMA-291, ADR-025) and with the
two errors that answer a ref update (STEMMA-296), with the submission of a statement, the
reading of the statements and of the record by a range, and their two errors (STEMMA-299,
ADR-025), and the mapping of these requests to HTTP in `stemma-remote` (STEMMA-326), and the
receiving side of an object stream exists in `stemma_core::receive` (STEMMA-289, see "The
receiving side"), and the answering side of the list of references and of a fetch exists in
`stemma_core::serve` (STEMMA-288, see "The answering side"), and the fetch and the clone of a
clone exist as `Repository::fetch` and `Repository::clone_remote` (STEMMA-295), the push as
`Repository::push` (STEMMA-309), with their commands (STEMMA-305, STEMMA-317). The repeated
request to a busy hub is not built (see "Open items"). The status of `unknown-want` and the
error of a 404 on the list of references and on a fetch were settled by the reading path of the hub (STEMMA-302), confirmed by
the author on 2026-11-30 and recorded by STEMMA-340 (see "Mapping to HTTP"). The errors
`too-large` and `key-blocked` were added by STEMMA-354 (see "Error" and "Mapping to HTTP").
The requests above the repository, their paths, their sign-in, and the error families
`namespace-refused` and `account-refused` are decided in ADR-030 (STEMMA-363); the requests of
an account and the status 502 of a provider that the hub cannot reach are built (STEMMA-341).
The reasons of `namespace-refused`, the error `namespace-renamed`, the bound `namespace` of
`too-large`, and the reason `frozen` of a ref update and of a statement came with the requests
of a namespace (STEMMA-360, see "Error" and "Mapping to HTTP"). The reasons `not-old-name` and
`lapsed` of `namespace-refused` and `previous`, `unchanged`, and `private-only` of
`statement-refused` came with the release of an old name and the visibility of a repository
(ADR-030, decisions 20 to 22, STEMMA-364), and `namespace-repository` of `statement-refused`
with the refusal of a public namespace repository (ADR-027, STEMMA-414). The reason
`bad-policy` of a first push and the line `update namespace-rules <reason>` of `refused`, with
the status 409 for the list of references and a ref update, came with STEMMA-367 (see "Error"
and "Mapping to HTTP"); the same answer to a statement was decided by the author on 2026-12-07
(STEMMA-370), after the hub gave it (STEMMA-366).
The numbers under "Basis" give a direction, not a threshold.

## Context

Chapter 8 of the book named "single objects over HTTP, addressed by their hash" as the scope and
left the format open; ADR-007 leaves pack files and compression open. A research note
(`docs/research/stemma-267-object-transfer.md`) found two families of protocols: either the server
computes the difference from the commit graph and sends one stream, or the server only answers
lookups by ID and the client finds the difference. In every protocol it read, reference updates are
compare-and-swap, objects arrive before the reference moves, and the identity of the actor is not
part of the protocol.

ADR-015 fixes the premises: every clone holds the full object store, and a history has up to a few
gigabytes. ADR-022 fixes where the types live (`stemma_core::protocol`) and who owns the number.

### Basis

No `.stemma` was at hand, so the Git history of this repository (`main`) served as an
approximation: 330 commits, 4483 objects (2041 trees, 2112 blobs), 22 objects for one new commit
and 113 for ten, object size median 1.1 KB and maximum 371 KB. All objects as one stream:

| Form | Size |
|---|---|
| Raw | 103.3 MB |
| gzip per object | 26.2 MB |
| gzip over the stream | 25.1 MB |
| zstd level 3 | 13.7 MB |
| zstd level 19 | 3.5 MB |
| zstd level 3 with a window of 128 MB (0.1 s of CPU time) | 2.4 MB |
| Git pack with deltas | 7.4 MB |

It is one history, with Git trees instead of Stemma trees, and a window that covers the whole
history.

## Decision

### The unit of a request is a batch of whole objects

One request carries a stream of objects, each in the encoding of ADR-005 and ADR-007
(`<kind> <length>`, a NUL byte, the body), without deltas. The receiver stores them through the
existing write path, so no second storage format arises. The object stays the unit that is
addressed by its hash, but it is not the unit of a request.

Rejected: one object per request (about 4500 requests for a clone of this repository, 10^5 to
10^6 at the target scale, with clients that speak HTTP/1.1 only), and a pack with deltas (a delta
format, the choice of bases and their resolution; possible later, because a delta changes no
object ID).

### A fetch is the list of references and one round with `want` and `have`

1. The client reads the references in one request: the whole list, without a prefix filter.
2. It sends the commits it wants and the commits it has (the tips of its branches, its tags and
   its remote references) in one request. The hub ignores a `have` it does not know, walks the graph
   and answers with the stream of all objects that are reachable from the `want` commits and not
   from the known `have` commits.

There is no second round and there are no acknowledgements. A clone is the same request without
`have`. This rests on ADR-015: who has a commit has everything below it. The hub may send too
much, never too little; a duplicate is harmless.

A `want` is bound to a reference: the hub serves only what is reachable from a reference of a
repository that the requester may read (ADR-024). Reading is per repository, all references alike
(ADR-027). No endpoint serves an object by its ID alone, in a public repository either: it could
not check cheaply that the object is reachable from a reference, and it would serve the unnamed
objects of a refused push to anyone who knows the ID.

Rejected: a walk by the client (as many rounds as the graph is deep), and a negotiation in
several rounds (it can be added as a new protocol number if measurements show that one round
regularly sends too much).

### A push is an idempotent upload, then a small ref update

1. The client computes the difference against its remote references and sends without asking:
   everything reachable from the new tip and not from its remote references, the same computation
   as for a fetch with the roles exchanged. The hub hashes the objects, stores them unnamed and
   confirms once they are durable. The request is idempotent; the client may split a large push
   at commit boundaries into several requests and continues after an interruption at the first
   piece that was not confirmed.
2. A small ref update follows (ADR-025). Only here the hub calls the accepting operation, which
   checks connectivity under the lock and performs the compare-and-swap.

A stale remote reference shows as `Stale` in the compare-and-swap (ADR-008), and the client
fetches first. The client sends too much when the hub has objects by a way the client does not
know; that costs bytes and nothing else. A refused push leaves unnamed objects on the hub, which
are never served. Fetch and push mirror each other (the same stream, order, check and way of
resumption), and the core needs no quarantine area.

*Built in STEMMA-309* on the client side: `Repository::push` with the request `upload` of
`Transport`. The upload is computed by `Repository::upload_of`, the walk of the answering side
with the commits of the remote references of the remote as `have`. It is cut into pieces of
about 64 MiB of bodies (`PIECE_BYTES`) at commit boundaries, each a stream of its own with its
first line, and an object goes once across the pieces. A piece whose request fails on the
carrier is sent again, in at most three attempts in all (`PIECE_ATTEMPTS`); within one pass a
piece that was confirmed is not sent again. A failure that no repeat mends (a request that the
transport does not carry, no answer of the protocol) ends the push at once. A push that stops
keeps no journal: the next push computes the same upload from the remote references, which did
not move, and the hub stores what it has already once more, as the request is idempotent. A
refusal of the ref update with an `incomplete` reference (422) uploads once more, this time
without `have` lines, so that what the hub lost below a remote reference arrives as well, and
sends the same update again, once.

*Built in STEMMA-317* over HTTP: `HttpTransport` sends the upload to `POST <repo>/objects`, which
answers 204 once the objects are durable, and the anchor to `POST <repo>/anchors`. The command
`push` names one or several references under one signature and reads no references before it.

Rejected: a question to the hub before sending (it can be added as an optional request later), a
negotiation of common commits, one request with objects and ref update (a quarantine area in the
sealed store, and a first push of a large history as one request that must pass whole), and an
upload session with state on the hub.

### The whole stream is compressed, as a property of the transport

The HTTP body carries a content encoding that is negotiated, with zstd (ADR-029), and every side
must accept an uncompressed body. The store stays as ADR-007 defines it. The messages of
`stemma_core::protocol` know no compression, and the in-memory `Transport` needs none. The long
window is the reason why the format can do without deltas. A sender compresses at level 3 with
a window of 2^27 bytes (128 MiB) and long-distance matching, measured on a Stemma store
(STEMMA-304, ADR-029). Every receiver takes a window up to 2^27 bytes and refuses a frame with a
larger one; the bound is a rule of the protocol, so no header carries it and a sender keeps to
it without asking.

Rejected: no compression, compression per object inside the protocol, and a compressed store
whose bytes are sent as they are.

### The receiver checks hash, strict reading and full connectivity

Both sides check. The receiver repeats the walk of the sender: from the new tips down to commits
that are reachable from its own references, comparing the trees with those of the parents. Every
object it meets must be present, of the right kind and readable by the strict readers of ADR-005
(trees, `commit`, `commit2`). The walk covers objects that were in the store before as well,
because such an object may be left from an interrupted transfer. Only then does the client move
its remote references, and only then does the hub call the accepting operation.

- The frame of an object carries no ID. The receiver computes it, so a damaged object is another
  object and the walk reports the expected one as missing.
- An object that the walk does not reach stays in the store unnamed and is no error (ADR-007,
  ADR-011).
- The receiver sets upper bounds for the size of an object and of a request and refuses with a
  typed error. The values are named under "The receiving side".
- The connectivity check does not presuppose that every object comes from the sender: a commit
  whose trees lie in the store already is accepted (ADR-015).

The check concerns objects and their connectivity only. The evidence for permission and gate is
the subject of ADR-025.

Rejected: the hash alone, and a full check on the hub only (ADR-015 local first; ADR-003: a
verification without the hub keeps its meaning).

### The order of the stream is part of the format, so a transfer resumes

Ancestors come first, and for each commit its new blobs and trees come before the commit itself.
Every beginning of the stream that ends with a commit is therefore a complete state.

- The client checks connectivity commit by commit and records in `.stemma` which commits arrived
  completely: a journal of a running fetch, as `purge-pending` is for a purge, and a new file of
  the layout (ADR-009).
- After an interruption it sends the same request with these commits as further `have` lines. The
  resumption is an ordinary fetch, the protocol gets no new element, and the hub keeps no state.
- The remote references move at the end only.
- The resumption has priority over an order that helps compression. The order inside one commit
  is left to the sender, so a response need not be reproducible byte by byte.

Known limit: a single commit that is larger than a connection carries cannot be resumed.

Rejected: discard and start again, keep without resumption, and a response cut into pieces of a
bounded size (thousands of requests in a row for a large clone).

### The receiving side

The receiving side is built (STEMMA-289) in `stemma_core::receive`: `Repository::receive_objects`
for the upload on a hub, `Repository::check_connectivity` for the check of a ref update, and
`Repository::begin_fetch` with the type `Fetch` for the client.

- **The bounds.** The body of an object has at most 1 GiB (`MAX_OBJECT_LEN`), because the store
  holds an object in memory (ADR-007), and a stream has at most 16 GiB (`MAX_REQUEST_LEN`),
  because a clone is one stream and a history has up to a few gigabytes (ADR-015). Both are the
  defaults of `Bounds`, and a caller, such as a hub with a quota, names other ones. They count
  the bytes that the messages carry, after the compression of the transport is taken off, so a
  small compressed body cannot pass a long stream. A longer object is refused before its body is
  read (`StreamError::TooLarge`) and a longer stream at the bound
  (`ReceiveError::RequestTooLarge`). What arrived whole before the refusal stays in the store
  unnamed.
- **The walk.** The own references are the branches, the tags and the remote references. A commit
  that one of them reaches is taken as complete and is not checked. The history below the
  references is read only until a commit is found in it, so a commit that a reference names
  costs nothing; the answer that a new commit is not part of it needs all of that history, one
  read of every commit below the own references per check (see the open items). For every other
  commit the walk reads the commit, then its parents, then its trees, and descends only into an
  entry that no tree of a parent has with the same ID at the same path. A parent or a tree of a parent
  that cannot be read prunes nothing. Of a blob the walk reads the header of the file and not
  the body: a blob has no strict reader, an object of a stream was hashed on arrival, and a body
  that no longer matches its ID is the matter of a full read, as in the scan of a purge
  (ADR-014).
- **Durable in batches.** The objects of a stream are written to temporary files. At a commit of
  the stream, once 1024 objects or 64 MiB have gathered, and at the end of the stream they are
  flushed and moved into place as one batch of the store (ADR-007). A fetch checks the commits
  of a batch only after that. When the stream is cut off, the same is done for everything that
  was read whole before the error is reported.
- **No lock, and a directory of its own in `tmp/`.** A receiving operation names no object and
  holds no lock of the references. Its temporary files lie in
  `tmp/receive-<pid>-<n>-<random>/`, which the writer that takes the lock leaves, because it
  removes files and not directories (ADR-011). The operation holds a lock of the system on the
  file `guard` in that directory while it runs and removes the directory at its end. A directory
  whose guard is free was left by a process that ended: every receiving operation removes such
  directories at its start, and `Repository::remove_receive_leftovers` does it on request, for a
  hub that starts. The lock decides and not an age, as for `refs.lock` (ADR-008). On a file
  system without locks of files the directory is used without one, and a cleanup that cannot
  lock or open a guard leaves the directory. A directory without a guard is removed only while
  it is empty: its operation ended before it made the guard.
- **The journal `fetch-pending`.** The file lies in the metadata directory (ADR-009) and has the
  first line `stemma-fetch 1` and one line `commit <id>` per commit that arrived completely, in the
  order of arrival. A fetch holds a lock of the system on it, so a second fetch in the same
  repository is refused while the first runs. A lock that is busy is tried again for up to 250 ms
  first (STEMMA-374): a fetch that failed keeps its journal, and a child that another thread of it
  forked shares the file until it calls `exec`. A fetch that ends removes the name of the journal
  while it holds the lock; a lock on a file whose name no longer leads to it does not count, and the
  journal is opened again, at most 16 times in all, after which the fetch runs on the file without a
  name, and its lines are lost with it. The name is compared by the device and the number of the
  file on Unix and by its existence elsewhere, so outside Unix the race is narrowed and not closed
  (see the open items). On a file system without locks of files two fetches run at once: they may
  lose lines of each other or remove the journal of the other, which costs a second transfer of
  those commits, and a line that they tear makes the next fetch refuse the journal until the file is
  removed by hand.
  A commit that a reference reaches, or that this fetch found complete already (at its start
  from the journal, or since), gets no line; a recorded commit that did not hold at the start
  gets a second line when it arrives again. A line is written, and the file flushed, only
  after the objects of the commit are durable and the commit passed the check. The journal is a
  hint and no proof: the next fetch checks every recorded commit again and sends as `have` those
  that still hold and that no other of them has as a parent. A recorded commit that lost an
  object since, as after a purge, or that reaches an object whose file is damaged, is fetched
  again. A last line without a line feed that is the beginning of a line a fetch writes was
  left by a process that ended while it wrote, and is cut off when the journal is opened;
  every other content, also in a last line without a line feed, is refused with the number of
  its line. The journal is removed after the remote references have moved.
- **`have`.** A fetch sends the commits of its branches, its tags and its remote references, and
  the commits of the journal that still hold and that no other of them has as a parent. The
  tags were added to the decision above by this slice, because the walk takes them as complete
  too.
- **The check and the lock.** `Fetch::check` does not read a commit again that the fetch found
  complete before, at its start from the journal or while it received, without the lock of the
  references. A purge between that read
  and the move of a remote reference is not seen by it. The fetch of STEMMA-295 checks once
  more under the lock when a purge entry or a stub was written since the fetch began, or when
  `purge-pending` existed then, as its `--abort` removes objects and writes no entry. It trusts
  the first check otherwise: a purge writes its entry before it removes an object, and no purge
  runs while the fetch holds the lock (ADR-014).

Known limit: a process that is killed loses the objects that were not yet flushed. A batch is
closed only at a commit, so that is fewer than 1024 objects and less than 64 MiB, and on top
every object of the commit at which a threshold is reached, however large that commit is. They
arrive again with the next fetch.

### The answering side

The answering side is built (STEMMA-288) in `stemma_core::serve`: `Repository::answer_refs` for
the list of references and `Repository::answer_fetch` for a fetch request, with the type
`Answering` that joins both to the in-memory `Transport` (ADR-022). Both run on every repository,
bare or with a working copy, take no lock, keep no state and leave no file.

- **The list.** It names the branches and the tags of the store. The ID of the repository, the
  keys of the hub and the record entry of each name are not kept by a store; the caller passes
  them (`ListFacts`), a hub the ID and the entries from its record (`Chain`, ADR-025) and its
  keys as `HubKeys`, whose ranges were checked when they were built. A reference without a
  record entry cannot be listed and fails the call (`ListError`). The references are read one
  after the other, so the list is no snapshot (ADR-025), and a reference is not compared with
  the record.
- **`want`.** Every `want` must be reachable from a branch or a tag, the references that the list
  names, which is what "a reference of the repository" means for a fetch. A remote reference
  of a clone names nothing that is served. The refusal comes before the first byte of the
  stream and names the first such commit in the order of the IDs. It is the same for a commit
  that the store lacks and for one that it holds unnamed, and it costs the same walk for both,
  so it does not say whether an object exists.
- **`have`.** A `have` is known if a branch or a tag reaches it. One that the store does not
  hold is ignored after one lookup. One that the store holds unnamed is ignored too, after the
  walk below the references did not find it: its history may have gaps, and it would tell the
  requester that an unnamed object exists.
- **The commits.** Sent are the commits that a `want` reaches and no known `have` reaches. The
  walk does not stop at a `have` only: it first collects everything below the known `have`
  commits, because a `want` can reach a commit below a `have` by a way around it, as after a
  merge, and would then send the history of the merged branch down to the root again.
- **The trees and blobs.** For each commit the walk sends the trees and blobs that no tree of a
  parent holds with the same ID at the same path, the comparison of the connectivity check of
  the receiver, and no object twice in one stream. An object that the receiver has by another
  way, such as a blob that returns to an older content, is sent again: too much, never too
  little.
- **The order.** Commits stand after their parents, the parents of a merge in the order in which
  it names them, and the `want` commits in the order of their IDs. Inside a commit a tree stands
  after what it names. Every beginning of the stream that ends with a commit is then complete
  for a receiver that has the `have` commits: the parents of the commit stand before it or lie
  below a `have`, and every object of its trees is held by a parent at the same path, stands
  before it, or was left out with an earlier commit of the stream, which is complete.
- **Failures.** A `want` that no reference reaches is the one refusal, the error
  `unknown-want`, which travels with 404 (see "Mapping to HTTP").
  Every other error is a failure of the answering side and no message of the
  protocol. The commits are walked before the stream begins, so a commit that is missing then
  fails the call before the first byte. A commit, a tree or a blob that is missing when it is
  written, as after a purge that ran beside the fetch, cuts the stream off; the receiver keeps
  what arrived whole and resumes. A parent or a tree of a parent that cannot be read then fails
  nothing and prunes nothing, as on the receiving side.
- **The cost.** The walk over the commits reads every commit that it sends, and every commit
  below the known `have` commits, once, also for a fetch that brings one commit. A `want` or a
  `have` that is no tip of a reference costs the history below the references on top, until it
  is found, and all of that history if it is not found: a `want` that is refused, and a `have`
  that the store holds unnamed. Writing the stream reads each commit that is sent once more, its parents, its new
  trees and blobs, and the trees of the parents at the changed paths. See the open items.

### One number covers every message

`stemma-protocol <n>` is the first line of every message itself, not an HTTP header, so it belongs
to the types of `stemma_core::protocol` and is covered by the in-memory `Transport` and the
checked-in example messages.

- Every small message is line-oriented text as `format`, `HEAD` and the entries of the log are:
  the first line, then lines `<keyword> <value>` in a fixed order, read by a reader that accepts
  only what the writer writes. The object stream stays binary and begins with the same first line.
- There are no capability lists and no optional fields. From the first release that carries the
  protocol on, every change of a message is a new number (see "The first number is 1").
- Not covered, because they belong to the transport: TLS, the carriage of the token, the content
  encoding, and URL paths and status codes.
- The number is independent of `stemma-repository`, which does not travel, and of the object
  kinds. An older client that meets a kind it does not know fails with a typed error and moves no
  reference: in the reader of the stream, which refuses a frame of an unknown kind, or in the
  connectivity check. It learns this on receipt, not on the first request. An ADR that introduces
  an object kind says whether it raises the protocol number. The hash algorithm needs no field
  (ADR-001).

Rejected: a new object kind always raises the number, and a negotiation of capabilities.

### The messages

| Message | Content |
|---|---|
| List of references | The repository ID, the public key of the hub with the list of its former keys (ADR-026), and per reference its commit and its record entry (ADR-025) |
| Fetch request | `want` and `have` lines |
| Object stream | The first line, then the framed objects in the order above |
| Ref update and its answer | The signed payload of ADR-025; the answer is the record entry as a receipt |
| Challenge, answer, token | The three messages of the sign-in (ADR-024) |
| Statement and its answer | A signed statement; the answer is the lines of the hub (ADR-025) |
| Record and statements, read | A range by numbers (ADR-025) |
| Anchor and its confirmation | ADR-026 |
| Statements of a namespace | ADR-027 |
| Error | The first line, then the kind of the error with its facts |

The token travels in the `Authorization` header of a request and in no request message, so
fetch, upload and ref update look the same for a public and a private repository, and no stored
or logged message holds a secret. The one message that holds the token is the answer of the hub
to a sign-in; the transport reads it and keeps the token (ADR-022). The trait `Transport` has the
two requests of the sign-in as its step (STEMMA-294).

### The first number is 1

The first protocol number is 1 (`stemma_core::protocol::VERSION`), set by STEMMA-283. It is the
protocol of phase 5: the slices of the phase add their messages and lines to it, and from the
first release that carries the protocol on, every change of a message is a new number.

A reader judges the first line before anything else of a message, so a message of another number
is refused as such whatever follows. The one exception is the reader of the error: a second line
`error unsupported-version` is read under every number, and strictly (see "Error" below).

A small message has no line that names its type; the request says which message is expected, and
each reader refuses the messages of the others. No message carries a count or an end mark: a
list of references that is cut after a whole line from the `key` line on (but between a `former`
line and the `former-signature` line, which must follow), a fetch request that is cut after a
whole line from its first `want` on, and a stream that is cut between two frames
read as shorter messages. A cut before a line that must be there is refused as a missing line,
and so is every cut of an error message; a cut inside a line or a frame is refused as cut off.
The carrier must report a body that ends early, as HTTP does by the length of the body, and an
error arrives in place of the message asked for, told apart by the status.

A line ends with a line feed, a field is separated by one space, and a number of a small message
is decimal from 1 without a sign or a leading zero. The first four messages:

```text
stemma-protocol 1                                   the list of references
repository <32 lower-case hexadecimal digits>
key ssh-ed25519 <base64>
former <first> <last> ssh-ed25519 <base64>          zero or more
former-signature <SSHSIG signature on one line>     once if there is a former key
namespace-policy <commit> <hexadecimal policy>      once if the repository is in a namespace
ref heads/<name> <commit> <record entry>            zero or more, then tags/<name>

stemma-protocol 1                                   the fetch request
want <commit>                                       one or more
have <commit>                                       zero or more

stemma-protocol 1                                   the object stream
<kind> <length> NUL <body>                          zero or more

stemma-protocol <highest version spoken>            the error
error unsupported-version
spoken <version> <version> ...

stemma-protocol 1                                   the refusal of a fetch request
error unknown-want
want <commit>

stemma-protocol 1                                   the old name of a renamed repository
error renamed
name <namespace>/<repository>

stemma-protocol 1                                   a bound that a request exceeds
error too-large
bound object|request|quota|namespace
limit <bytes>

stemma-protocol 1                                   a key that the operator blocked
error key-blocked

stemma-protocol 1                                   the old name of a renamed namespace
error namespace-renamed
name <namespace>
```

- **List of references.** A key is an Ed25519 public key in the OpenSSH form without a comment.
  Where a message of this protocol carries the key of an actor, its type is `ssh-ed25519` or
  `sk-ssh-ed25519@openssh.com` (ADR-020); the examples show the first. The protocol keeps its
  number, because no release up to 0.4.0 spoke it.
  A former key names the range of record numbers that it signed (ADR-026); the ranges ascend and
  share no number. The current key signs the former keys, and the line `former-signature`
  follows them; the reader checks it against the `repository` and `key` lines (ADR-026). The references stand in the order of the bytes of their qualified names, each
  once; the record entry is the hash of the last record entry of the name (ADR-025), in the form
  of an object ID. The list holds the references that exist: a deleted name is not listed, and a
  client that creates it again learns its chain from the `Stale` answer.
- **Fetch request.** `want` and `have` are sets, each written in the order of the IDs, each commit
  once. A request without a `want` is refused.
- **Object stream.** The frame is the header of the store (ADR-007): the kind, the length of the
  body in decimal (`0` for an empty body), a NUL byte, the body, and no ID. The stream has no
  count and no end mark, so a stream that ends between two frames is complete for its reader;
  what is missing shows in the connectivity check. The reader checks the frames only, refuses an
  unknown kind, and refuses a body above the bound of the receiver before it reads it.
- **Error.** The second line names the kind, and the lines after it carry its facts. The first
  kinds are `unsupported-version` with the line `spoken`, and `malformed` with one line
  `reason <text>` for a message that could not be read. `unsupported-version` is the one message
  that is read across numbers: its form never changes, and its first line carries the highest
  version that its sender speaks, so a client of another number still learns the list. The
  versions of `spoken` ascend, each once, at least one, and the first line carries the last of
  them. A reason is one line that is not empty and holds no control character and no line or
  paragraph separator. `unknown-want` answers a fetch request with a `want` that no branch and
  no tag of the repository reaches, with one line `want <commit>` for the first such commit in the
  order of the IDs (STEMMA-288, see "The answering side"). A ref update that is not accepted is
  answered with `stale` or with `refused`; their lines stand in ADR-025 ("The accepting operation
  as built"). A refused statement is answered with `statement-refused` and one line
  `refused <reason> <facts>`, and a reading request of a requester that may not read the
  repository with `not-readable` without a further line; both stand in ADR-025 ("The statements
  on a hub as built"). `not-readable` also answers a request for the list of references and a
  fetch request of a requester that may not read the repository, or of a repository that does
  not exist (STEMMA-340, see "Mapping to HTTP").
  The old name of a renamed repository answers every request of a reader
  with `renamed` and one line `name <namespace>/<repository>`, the new name (ADR-027,
  STEMMA-329); the reader refuses a line without the slash and a part that is no valid name.
  The client reports the new name and the new address and changes no configuration on its own.
  A request above a bound of the receiver is answered with `too-large` and two lines (STEMMA-354).
  `bound` names the bound: `object` for the body of one object, `request` for the length of the
  request, `quota` for the space that the hub grants the repository, `namespace` for the space
  that it grants the namespace (ADR-030, STEMMA-360). `limit` gives its value in
  bytes, decimal without a sign or a leading zero (`0` alone is one); for `quota` and `namespace`
  it is the whole quota, not the space left. The receiver of a stream
  answers a body above its bound with `bound object` (`StreamError::answer`). A key that the
  operator of the hub blocked is answered with `key-blocked` without a further line (ADR-024,
  "A blocked key"). A refused request of a namespace or of an account is answered with
  `namespace-refused` or `account-refused` and one line `refused <reason> <facts>` (ADR-030,
  STEMMA-363); the reader refuses a reason that it does not know. The reasons of
  `namespace-refused` are those of ADR-030 (decisions 6, 8 and 13, `namespace::Refused`,
  STEMMA-360), with `not-old-name <name>` for a release of an old name and `lapsed -` for the
  replay of a reservation whose namespace lapsed (decisions 20 and 21, STEMMA-364). The old name
  of a renamed namespace answers the requests of the namespace with `namespace-renamed` and one
  line `name <namespace>`, the new name (ADR-030, decision 14). A ref update to a frozen
  repository is refused with `update frozen <reason>`, and a statement with
  `refused frozen <reason>`; both stand in ADR-025. A repository of a namespace whose rules
  cannot be told for a fault of the data (ADR-027, "The namespace policy as built") answers the
  list of references, a ref update, and a statement with `refused` and the line
  `update namespace-rules <reason>` (STEMMA-367, STEMMA-370); a statement gets this error and
  not `statement-refused`, because the rules of the namespace, not the statement, are at fault.
  The first push of a commit without a policy that can be used is refused with the reason
  `bad-policy <reason>` of `main` (ADR-024). A
  visibility statement is refused with `previous <hash or ->`, `unchanged -`, or
  `private-only -` (ADR-025, ADR-030, decision 22, STEMMA-364), and one that makes a namespace
  repository public with `namespace-repository -` (ADR-027, STEMMA-414). A client older than a
  reason reads it as an answer that it cannot read.
- **Statements and ranges.** The held statement that answers a submission, and the range by
  which the statements and the record are read, are messages of number 1 as well; their lines
  and rules stand in ADR-025 ("The statements on a hub as built"). The answer to a range is the
  held statements or the record entries of the range one after the other.
- **Ref update and receipt.** The ref update and the record entry that answers it are messages
  of number 1 as well; their lines and rules stand in ADR-025 ("The formats as built").
- **Sign-in.** The challenge, the signed challenge and the token answer are messages of number
  1 as well; their lines and rules stand in ADR-024 ("The sign-in as built").

Example messages are checked in under `crates/stemma-core/protocol-examples/` and are reachable
as `stemma_core::protocol::examples`, so a hub reads them through its dependency (ADR-022). They
are also the seeds of the fuzz target `protocol`.

### Mapping to HTTP

The address of a remote is the address of the repository, `<hub>/<namespace>/<repository>`
(ADR-027), and every endpoint of a repository lies below it.

| Request | Meaning |
|---|---|
| `POST <repo>/challenge` | Empty body; answers the challenge |
| `POST <repo>/token` | The answer of the client; answers the token and its lifetime |
| `GET <repo>/refs` | The list of references |
| `POST <repo>/fetch` | `want` and `have`; answers the object stream |
| `POST <repo>/objects` | The object stream; answers 204 once the objects are durable |
| `POST <repo>/refs` | The ref update; answers the receipt |
| `POST <repo>/statements` | A signed statement; answers the statement as the hub holds it |
| `POST <repo>/statements/range` | A range by numbers; answers the held statements of the range |
| `POST <repo>/record/range` | A range by numbers; answers the record entries of the range |
| `POST <repo>/anchors` | Sending an anchor; answers its confirmation |
| `POST <repo>/anchors/log` | The ID of a log; answers the anchors that the hub holds for it |

Above the repository lie the requests of a namespace (ADR-027): reserving a namespace, creating a
repository, submitting and reading the statements of a namespace, the list of the owner overrides
of a namespace, and the repositories of a namespace that the requester may read; and the requests
of an account (ADR-024). Their paths and methods are in ADR-030: they lie below `<hub>/api/` and
`<hub>/<namespace>/api/`, each prefix with its own sign-in, and a refusal is an error of the
family `namespace-refused` or `account-refused`, with 403 unless its reason names another
status. Rule 1 below holds for the requests of a repository; ADR-030 gives the reason for the
two further prefixes. The anchors of a log are read with a `POST` whose
body is the request `anchors <log ID>`, as `AnchorsRequest::encode` writes it, for the reason
of the two reading requests by a range below (STEMMA-313).

The two reading requests by a range are a `POST` with the range as its body, as
`Range::encode` writes it, the same message that the in-memory transport carries (STEMMA-326).
So the client reads no message for them, as for every request but the token answer, and the
range has one form on the wire, which the hub is to read with `Range::parse`.
The paths lie below `statements` and `record`, so that `POST <repo>/statements`
stays the submission and the names of ADR-027 stay free for later requests of the same
resource.

Rejected: a `GET` with the range in the query (`?first=1&last=5`), because the client would have
to read the range from the message and write a second form of it that the hub reads by other
rules.

Headers:

- The token travels as `Authorization: Bearer <token>`.
- The client sends `Accept-Encoding: zstd`, and the hub answers with `Content-Encoding: zstd` or
  uncompressed. The hub names `Accept-Encoding: zstd` in its responses, and the client compresses
  an upload only after it has seen that.
- The client follows no redirect and reports a 3xx as an error with the new address, so a token
  never goes to another host.
- Every response carries `Cache-Control: no-store`, also the list of references, which a proxy
  could otherwise store by its own heuristics and deliver stale.

Status codes are the coarse class only:

| Status | Meaning |
|---|---|
| 200, 204 | Success |
| 400 | A message that cannot be read, or an unknown protocol version (the answer names the versions the hub speaks) |
| 401 with `WWW-Authenticate: Bearer` | A token that is missing, expired or invalid where one is needed; and a refused sign-in, whose answer has no body (ADR-024, "A refused sign-in") |
| 403 | A sender that is known and sees the repository, and an action that is refused (register, policy, write ownership, gate, a frozen repository), or a count of a namespace exceeded; a key that the operator blocked on the whole hub, whose body is the error `key-blocked`; and a refused request of a namespace or an account, whose body is `namespace-refused` or `account-refused` (ADR-030) |
| 404 | A repository or a namespace that is missing or that the sender with a token may not read or see, whose body is the error `not-readable`; a `want` that no reference reaches, whose body is the error `unknown-want`; the old name of a renamed repository, whose body is the error `renamed`; and the old name of a renamed namespace, whose body is the error `namespace-renamed` (ADR-030) |
| 409 | A ref update that is `Stale`; and the list of references, a ref update, or a statement (`POST <repo>/statements`) of a repository of a namespace whose rules cannot be told, whose body is `refused` with `update namespace-rules` (STEMMA-367, STEMMA-370) |
| 413 | An object, a request, the quota of a repository or of a namespace exceeded, whose body is the error `too-large` with the bound and its limit |
| 415 | An unknown content encoding |
| 422 | A ref update whose objects are missing or not connected; the client uploads once more. The body is an `error refused` with a reference that is `incomplete` |
| 429 with `Retry-After` | The limit on requests without a valid token |
| 502 | The hub could not reach the identity provider of its accounts, whose body is `account-refused` with the reason `provider` (ADR-030); a later call can succeed |
| 503 with `Retry-After` | The hub is busy; the client retries a bounded number of times |

Three rules:

1. The sign-in lies below the path of the repository, so the client knows one address. The hub
   answers `challenge` and `token` for every path alike, without looking whether the repository
   exists.
2. Without a token the hub answers 401 for everything that is not public, a private and a missing
   repository alike. With a token both a missing repository and a missing right to read are 404
   with the error `not-readable`, on the list of references and on a fetch as on the reading
   requests of ADR-025. Neither answer reveals that a repository exists.
   The client remembers per remote that a sign-in
   is needed, which it learns once through a 401; this is kept in the configuration of the remote.
3. The typed error stands in the body. The client decides by the error message, and a response
   without a readable message, such as the page of a proxy, is a transport error with its status.
   The type of a refusal is the same as the local one (ADR-025).

The client ends with exit code 1 on a 403 (nothing was written) and on a 409, with a hint to
fetch; a 503 is exit code 6.

Rejected: a sign-in below a path of the hub (the client would have to find the root of the hub,
which is ambiguous behind a proxy with a path prefix), 404 without a token (the client would not
learn that a sign-in could help), and the kind of an error from the status alone (it has no
counterpart in the in-memory `Transport`).

The error `unknown-want` travels with 404 (STEMMA-340): the request is well formed, so 400 does
not fit, and what it asks for is not there for this reader, which is what a 404 says. The body
tells it apart from a repository that is missing, as rule 3 asks, and the answer is the same for
a commit that the store lacks and for one that it holds unnamed. Rejected: 400 (the client would
take a fetch of a branch that moved meanwhile for a broken message) and 409 (it names a ref
update that is `Stale`, and a fetch changes nothing).

The error `not-readable` on the list of references and on a fetch (STEMMA-340) is the answer
that ADR-025 already gives to the reading of the statements and of the record. One kind for a
missing repository and a missing right to read keeps rule 2 in the body as well: a body that
told the two apart would reveal a private repository that the status hides. Rejected: a 404
without a body (the client would have no typed error, against rule 3) and a kind of its own for a
missing repository (it would reveal exactly what rule 2 hides).

The error `renamed` travels with 404 (STEMMA-329): no repository lies at the old address any
more, and the typed error in the body names the new name, as rule 3 asks. Rejected: a 3xx with
the new address (the client follows no redirect and reads no body of a 3xx, and the new name would
not be a typed error), and 410 (the old name is not gone for good; an owner can release it, and
then it can name another repository). The hub sends `renamed` only to a sender that may read the
repository, so rule 2 holds: a private repository answers 401 without a token, and a sender
with a token who may not read it gets the 404 of a missing repository.

The error `too-large` travels with 413 (STEMMA-354): the status already named an object, a
request and a quota, and the body tells the three apart and names the limit, so the client can
report which bound the hub holds and that a repetition fails as well while the bound stays. The
limits of an object and of a request are facts of the hub that every sender meets alike; the
quota is a fact of the repository. Neither reveals anything that rule 2 hides, because the hub
answers `too-large` to an upload only after it found that the sender may write there.
Rejected:
the size that the request reached (a receiver that refuses a stream at the bound does not know
it), and a kind per bound (three kinds with the same lines and the same action of the client).
The bound `namespace` (STEMMA-360, ADR-030 decision 13) is a fact of the namespace and follows
the same rule: the hub sends it only after it checked the right to write.

The line `update namespace-rules` travels with 409 (STEMMA-367): the request is well formed and the
sender may read the repository, but the state of the namespace repository conflicts with it, and
only the owners of the namespace can resolve that by repairing the namespace policy. The hub sends
it to the list only after the right to read is established, and to a ref update only after the right
to write and the check for a freeze and a deletion, so rule 2 holds: a sender that may not read the
repository gets the 404 of a missing repository. A failure of the hub while it reads the namespace
(the storage, the file system) is no message of the protocol and keeps its status of a failure, 500
without a body. Rejected: 500 (the client would report a failure of the hub that a later call cannot
mend), 403 (the client would read an action that is refused for this sender, while no sender gets
further), and 422 (it tells the client to upload once more). It shares the status with `Stale`; the
body tells them apart, as rule 3 asks.

A statement to such a repository gets the same answer (STEMMA-370, decided by the author on
2026-12-07). The hub sends it only after the right to write, after the reading of the statement and
the checks that answer it before its repository is judged (a blocked key, a quota of the repository
or of its namespace), and after the check for a freeze and a deletion, which keep their own answers
(403 with `statement-refused` and `frozen`, 404 with `not-readable`). A client that submits a
statement reads the list of references first, which the hub answers with the same 409, so the
statement meets the answer only if the rules break after the list was read. The client reads
`refused` on the statements endpoint as on a ref update: it shows the reason and that only the
owners of the namespace can repair the namespace policy, and ends with exit code 1. Rejected: 500
for a statement while the list and the ref update answer 409 (the same fault would look like a
failure of the hub on one path only), and a reason of `statement-refused` of its own (two names for
one fault, which only the owners of the namespace can repair, not the sender of the statement).

The error `key-blocked` travels with 403 (STEMMA-354): the sender is known, and the hub refuses
what it asks. It answers only a sender that proved the key and does not depend on the
repository; ADR-024 ("A blocked key") gives the reasons and what it does not reveal.

### Requests per command

The sign-in costs two requests, once per command. A token must be valid when a request begins,
not until it ends, so a long response does not fail on the lifetime; a command that outlives its
token signs in again.

| Command | Requests |
|---|---|
| Fetch or clone of a public repository | 4: list, objects, statements, record; 3 if no object is missing |
| Fetch or clone of a private repository | 6: the same and the sign-in |
| Push | 5: sign-in, upload, ref update, and the anchor of the new tip of the log (ADR-026) |
| Push without new objects | 4: the same without the upload |

A fetch and a clone also read the statements and the record of the hub (ADR-025, STEMMA-325);
the numbers above include both, the first design counted 2 and 4 without them. The
namespace policy (ADR-027) adds none: the list of references names it in the line
`namespace-policy`, with the commit of the namespace repository and the policy in its canonical
form as lowercase hexadecimal digits of its bytes, so that the whole policy stands in one line
and a cut list never carries a part of it (STEMMA-311).

### No cache in the first version

A public repository is read with the same requests as a private one, without the
sign-in and without a token; there is no second way of delivery. A
later cache works on the clone, not on the object: a new GET endpoint with a precomputed stream,
followed by an ordinary fetch, as a new protocol number that changes no existing request.

Rejected: a static endpoint per object, a precomputed clone stream now, and a clone as a GET with
`Cache-Control: public` (the hub cannot call a stored entry back, so a repository that became
private or a history that was removed would still be delivered).

### What would make a pack format necessary

The triggers were named without numbers; the measurement on Stemma stores of STEMMA-323
(`docs/research/store-measurement.md`) proposes a threshold for each and says whether
it is reached. It measured the Stemma history of this repository (17 commits, 1192 objects,
35 MB raw) and a synthetic history (1503 commits, 46,439 objects, 1.06 GB raw) on one machine
(Apple M1, macOS, APFS), with a hub on a loopback address.

1. The compression of the stream no longer carries, because the history is larger than the window
   and the ratio falls clearly behind what deltas would reach. First a larger window and another
   order inside a commit are tried, then deltas between objects.
   *Proposed threshold:* the stream at the window of the hub is more than 1.5 times the stream at
   the largest window of zstd (2^31). Measured: 0.98 on the short history (2.59 MB against
   2.64 MB), 1.62 on the synthetic one (84.0 MB against 51.8 MB). Reached on the synthetic
   history, eight times the window.
2. The hub becomes the bottleneck of a clone, through the walk over loose objects and a
   compression per clone. The answer is a precomputed, stored stream that the hub serves as a
   file: a pack as a file, even without deltas.
   *Proposed threshold:* the hub works more than 10 % of the duration of a clone, or more than
   60 s on one. Measured: 0.13 s of 14.7 s and 6.8 s of 367 s (walk 68 %, compression 32 %). Not
   reached.
3. A single commit is larger than a connection carries. The answer is a unit that is addressable
   by bytes, as in 2.
   *Proposed threshold:* one commit needs more than the bound of a request (16 GiB of the stream
   without compression). Every commit measured is smaller than its whole raw stream, 35.2 MB
   and 1,059 MB. Not reached.
4. The store itself needs packs (ADR-007: many small files), after which sending the stored bytes
   pays.
   *Proposed threshold:* storing a clone takes the client more than 10 ms per object, or more than
   5 minutes for a history of 1 GB. Measured: 7 ms per object, 338 s for the synthetic history;
   on the short history the clone took 12 ms per object, but its stream had passed after 0.16 s,
   so the storing was not measured apart there. Reached on the synthetic history on this
   machine, most likely through the flush of the file of every object, which is a full flush on
   macOS (the directories are flushed once per batch, ADR-007); one flush per piece would also
   answer it, and the measurement does not tell the two answers apart.

No triggers are the number of round trips, which the batch solves, and a changed target scale,
which needs a new ADR on the whole (ADR-015). In each case no object ID changes; a pack format is
a new protocol number and, where it concerns the store, a new version of `stemma-repository`.

## Consequences

- A clone and a fetch cost a fixed number of requests, whatever the size of the history.
- The hub keeps no state between two requests of a transfer. An interrupted transfer is repeated
  as an ordinary request.
- The format has one storage form. What travels is what the store holds, and the store of a hub
  is the store of a clone.
- A fetch can deliver more than the client lacks. At the target scale that costs bytes only.
- The protocol is strict and has no room for extensions. A new feature costs a new number, and a
  hub that serves two numbers serves two sets of messages.

## Open items

- [x] A measurement on Stemma stores, once `fetch` exists: the number of objects, the size of the
      stream, the duration of a clone and of a fetch, the holding time of `refs.lock` on the hub
      and the count of repetitions of a merge because of `Stale` (ADR-015, ADR-025). Its numbers
      give the thresholds of the pack triggers.
      Done in STEMMA-323 (`docs/research/store-measurement.md`): the thresholds and
      what reaches them stand in "What would make a pack format necessary", the numbers of the
      lock in ADR-015.
- [x] The level and the window of the compression, the bound that a receiver names for the window
      and how the sender learns it. Decided in ADR-029: level 3, a window of 2^27 bytes, and
      the same bound as a fixed rule of the protocol, so a sender learns it without a request. The media types are set by the HTTP client
      (ADR-028, "As built").
- [x] The bounds for the size of an object and of a request: 1 GiB and 16 GiB as the defaults of
      the receiver (STEMMA-289), see "The receiving side".
- [ ] The cost of the connectivity check for a new commit: one read of every commit below the own
      references per check, on a hub once per ref update. A walk that descends from the new tips
      first and asks only at the commits it reaches, or a cache of the commits that are known
      to be reachable, would avoid it; the measurement above says whether it is needed.
      Measured in STEMMA-323: 8 ms for a history of 17 commits, 62 ms for 1503 commits (about
      41 µs per commit) per ref update, and 7.8 s for the first push of the 1503 commits. Below
      the threshold of ADR-015 for the work under the lock on its own; together with the verdict
      of the gate it reaches it on the long history.
- [ ] The cost of the walk of the answering side: one read of every commit below the known
      `have` commits per fetch. A generation number per commit, or a cache of the commits below
      a reference, would let the walk stop early; the measurement above says whether it is
      needed.
      Measured in STEMMA-323: a fetch of one commit costs the hub 1 ms on a history of 17
      commits and 42 ms on 1503 commits (about 28 µs per commit); the client takes 0.13 s and
      0.33 s for the whole fetch. Not needed at the measured scale.
- [x] The status code of the error `unknown-want`. It belongs to the slice that carries a fetch
      over HTTP.
      Decided in STEMMA-340, from the reading path of the hub (STEMMA-302): 404, see "Mapping
      to HTTP".
- [x] The command line adds the advice for a missing repository to every 404 (`with_status`),
      also to one whose body is `unknown-want`, so a fetch of a branch that moved meanwhile
      would be reported as a missing repository. It should report a 404 by its body. Doc
      comments still name the state before STEMMA-340: `Status::NotFound`, `ErrorMessage` and
      `ErrorMessage::NotReadable`, the module `protocol::sign_in` (the error of a refused
      sign-in) and `SignInSide::token` (`actor` as a question of the hub). Both follow in
      STEMMA-355.
      Done in STEMMA-355: a fetch answered with 404 and `unknown-want` names the commit, says
      that a reference of the hub may have moved since its list was read, and ends with code 6,
      the code of a later call that can succeed. `not-readable` and a 404 without a readable
      body keep the advice for a missing repository, and `renamed` names the new address. A
      clone fetches after it made the repository, so its `unknown-want` is an unfinished clone
      (code 3). The doc comments name the state of STEMMA-340.
- [ ] The journal of a fetch outside Unix: a fetch that locks the file of a fetch that ended,
      after a third one made a new journal under the name, runs beside the third and removes
      its journal when it ends, because only the existence of the name is checked there. Both
      cost a second transfer. Closing it needs the identity of the file on
      Windows (`GetFileInformationByHandle`), or a journal that is emptied in place of being
      removed, so that its file never changes.
- [x] The kind of the error message for a bound that was exceeded (see "Error"). The receiver
      refuses with a typed error of the core. The request `upload` of `Transport` is built
      (STEMMA-309), and a push reports any error message that answers it.
      Decided in STEMMA-354: `too-large` with the bound and its limit, with 413, and
      `StreamError::answer` gives it for the bound of an object. `ReceiveError::answer`
      gives the message of the stream for `ReceiveError::Stream` and `too-large` with
      `bound request` for `RequestTooLarge`, and `ReceiveError::exceeds_bound` says that
      the status is 413. The hub builds the quota on its own, because the receiver does not
      know it.
- [ ] A push does not sign in again when its upload outlives the token, although "Requests per
      command" says that a command that outlives its token signs in again. With the default
      lifetime of 300 s the first push of a history of 1 GB failed after 13 pieces with 401, on
      a loaded machine (STEMMA-323; with a lifetime of 3600 s the whole first push took 378 s,
      247 s of it the upload).
- [ ] A hub that answers 413 before it has read the whole upload and closes the connection
      leaves the client a failure of the carrier (a documented limit of `stemma-remote`):
      the error `too-large` is lost, and `push` repeats the piece as if the carrier had failed.
      The receiver refuses an object above its bound from the header of its frame, so this is
      the likely case. Either the hub reads the request to its end (up to a bound) before it
      answers, or the client reads the answer after a failed write and does not repeat a piece
      once an answer has begun. Found in the review of STEMMA-354.
- [x] Whether `push` reads the references first to report a stale state early. It belongs to the
      command surface.
      Decided in STEMMA-317: it does not. The hub answers a stale update with the state of each
      stale reference (409), the same report one request later, and a read before the update
      would not keep another writer from moving in between.
- [x] The list of references carries the former keys without the signature of the current key
      over them (ADR-026). The signature, its payload and its type tag belong to the slice that
      pins the key, which adds the line to protocol 1.
      Done in STEMMA-297: the line `former-signature` (ADR-026, "How it is built").
- [ ] The bounded repetition of a request that a busy hub (503) refuses, which "Mapping to HTTP"
      gives the client, is not built: the commands end with code 6.
- [ ] Whether the list of references needs a last line or a count, so that a list that is cut
      after a whole line is refused by its reader and not only by the carrier. A list that is
      cut reads as a list with fewer references.
- [ ] Whether the list of references should name deleted names with their last record entry, so
      that a client can create one again without a `Stale` answer first.
