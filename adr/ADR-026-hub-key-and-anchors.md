# ADR-026: The key of a hub and the anchors

**Status:** Implemented

Accepted for phase 5. Decided by the author on 2026-11-23 and 2026-11-24 (STEMMA-274)
and carried into the ADRs by STEMMA-280. Built are the signature of the hub over a record entry,
the check of a receipt and the keys of a hub by record number (STEMMA-291, ADR-025), and the
pinning of the key in a clone with the signed list of former keys and the entry `remote-pin`
(STEMMA-297), the anchors in the core: the ID of the log, the anchor and its confirmation,
the operation of the bare repository, `op verify` against the anchors, and the bound of the
register in its log (STEMMA-300), and the commands `remote add`, `clone`, `remote pin`, and
the check of the pinned key by `fetch` (STEMMA-305), and the request `anchor` of the trait
`Transport` with the sending after a push (STEMMA-309), and the commands of the anchors: `op
anchor`, `op verify --hub`, and `remote verify`, with the request that reads the anchors of a
log (STEMMA-313).

## Context

Signatures do not stop cutting the tail of the operation log; only an anchor kept outside the
repository finds it (`stemma op verify --anchor`, ADR-011), and so far that anchor is a copy that a
person keeps. Points 5 and 10 of the hand-over in ADR-003 ask a hub to confirm the last entry, to
order a log that someone else holds (the revocation of a key), and to settle the signature of a
policy copy on a server. ADR-011 says that a hub never sees the log, which can hold a secret until
it is purged (ADR-014).

## Decision

### A hub has one Ed25519 key per instance

The key signs the statements of the hub only: every entry of the record of ref updates (and so the
receipt), the lines that the hub adds to a statement (ADR-025), and the confirmation of an anchor.
It never speaks for an actor (ADR-024).

- The hub signs the hash of a record entry, which covers both parts and so the chain, as a new
  type of proof with a type tag of its own, an SSHSIG signature as the proofs of phase 4. The
  signature stands outside the hash. Every receipt can be checked on its own, and the time becomes
  a signed statement of the hub.
- A receipt and a confirmation are thus proofs that a clone checks without trusting TLS or a proxy
  that terminates it. Two signed entries with the same number and different hashes prove a hub
  that rewrites its record.
- The core never knows the key. The accepting operation receives a signer (bytes in, signature
  out) from the caller, calls it under the lock and writes the entry with its signature in one
  step. The same pattern holds for the anchor: an operation of the core on the bare repository
  checks the signature of the actor, writes the anchor into the destination that the caller
  passes and returns the confirmation. The in-memory `Transport` covers both with a test key.

Rejected: no key (number, time and anchor would be statements that hold only during the
connection), one key per repository (as many secrets as repositories in one process), a signature
of the tip on request only, a hub that signs after the call of the core, and a core that reads the
private key.

### A clone pins the key in the configuration of the remote

The hub names its public key in the list of references. On the first contact (`remote add`,
`clone`) the clone pins it in the configuration of the remote in `.stemma` and shows the
fingerprint; an option takes the expected fingerprint, so the first contact need not be taken on
trust. A different key later is a typed error, and nothing moves. No format in the tree changes.

A human pins a new key again, with a fingerprint from a second channel, and this writes a log
entry. The hub keeps a list of its former keys with the range of record numbers that each signed,
signed by the current key, so old entries stay checkable for a clone that pinned the current key.

How it is built (STEMMA-297):

- **The fingerprint** is the SHA-256 fingerprint in the form of OpenSSH, `SHA256:` and the
  Base64 text of the digest without padding, as `ssh-keygen -l` shows it. Its reader accepts this
  form only.
- **The list of former keys** stands in the list of references as the `former` lines, followed
  by one line `former-signature <SSHSIG signature on one line>` if there is a former key, and by
  none otherwise. The signature is a proof of its own type, `former-keys`, over the `repository`
  line, the `key` line of the current key and the `former` lines, in the order of the ranges:

  ```text
  repository <32 lowercase hexadecimal digits>
  key ssh-ed25519 <base64>
  former <first> <last> ssh-ed25519 <base64>      one or more
  ```

  The current key is part of the payload, so a list that one key signed is never the list of
  another. The repository is part of it as well: the hub has one key for all its repositories,
  but the ranges count the record numbers of one, so the signed block of one repository must not
  pass in the list of another (a holder of a stolen former key could otherwise widen its range).
  The former keys count only for entries of the repository they were signed for. The reader of
  the list checks the signature against the `repository` and `key` lines; a changed range, an
  exchanged key, a moved block and a missing signature are refused there. Whether the `key` line
  is the key of the hub and the repository the one of the remote is decided by the comparison
  with the configuration of the remote. A hub signs the list once, when it
  rotates its key; the core builds the list from what the hub hands it and never signs.
- **The first contact** pins the key of the list in the line `hub-key` of the configuration and
  returns its fingerprint for the command to show. The list of another repository than the one
  of the configuration is a typed error. With an expected fingerprint, a key with
  another fingerprint is a typed error and nothing is pinned. A configuration that holds a key
  keeps it: the same key is no change, another key is the error below.
- **A different key later** is a typed error that names both fingerprints; the remote references
  and the configuration stay. The clone does not follow a rotation even when the list names the
  pinned key as a former key.
- **Every receipt and every confirmation** is checked against the pinned key. Old record entries
  are checked through the keys of the hub by record number: the pinned key as the current key and
  the former keys of a list whose `key` line is the pinned key.
- **An old held anchor** *(STEMMA-313)* is checked the same way. A held anchor names the last
  record entry when the hub held it, so a former key holds an anchor from just before its first
  entry to its last one, and the current key any anchor (`HubKeys::held`). A kept confirmation
  of the old key is checked so before the next anchor is built, and the held anchors of the log
  by `op verify --hub`. The list is asked for only when such an anchor is not one of the pinned
  key, so a push keeps its number of requests.
- **Pinning again** is an operation of a human (an agent is refused), with the fingerprint from
  the second channel and the list that the hub just sent. Under the lock of the references it
  writes the entry `remote-pin` with the old and the new key (ADR-011), then replaces the
  configuration. The same key as the pinned one writes nothing. The entry raises the repository
  format to 18 (ADR-009).
- **The commands** *(STEMMA-305)*. `remote add` and `clone` take the expected fingerprint as
  `--expect-key SHA256:...`, pin the key of the list, and show its fingerprint; a key with
  another fingerprint writes and makes nothing. `remote pin NAME --expect-key SHA256:...` pins
  again. `fetch` refuses a list whose key is not the pinned one and names the call of
  `remote pin`, and it refuses a configuration that pinned no key (`hub-key -`, from before
  the pinning) in the same way, as a clone must not trust a hub while it holds no key; `remote
  pin` pins the first key there.

Rejected: the key in a level 3 file of the tree (the tree would know its remotes, and the first
clone does not have the repository yet), no pinning, and a statement of rotation that the old key
signs and the clone follows on its own (worthless when the old key was stolen).

### The binding of a proof stays with the address of the hub

The signed challenge and the payload of a ref update name the public address of the hub as the
client calls it; the key of the hub is not added. The address is what stops a relay: a foreign hub
that poses as a mirror can name the public key of another hub as its own and pass a challenge or a
ref update on, and the other hub refuses only because the client signed the address that it called
itself. The key authenticates the statements of the hub, not the target of the proofs of the
actors. A move of the hub to another address voids prepared updates, which are signed again; the
same key shows that it is the same hub.

### An anchor names both directions

An anchor is the number and the hash of an entry of a chain, kept by someone who does not write
that chain.

- The receipt of a ref update is an anchor of the record that the clone holds and the hub cannot
  change. The clone checks on every receipt the signature of the hub and that the number grows.
  The full check (read the record from the number the clone knows, check the chain and the
  signatures, find its own receipts again) runs on a command, so `fetch` and `push` keep their
  number of requests.
- Of the operation log the hub confirms the anchor of the tip alone. The clone sends the number
  and the hash of its last entry, signed with the key of the actor as a new type of proof. The hub
  checks the signature against the register at the tip of `main`, keeps the anchor and answers
  with a confirmation that it signs with its own key and that names its time and the number of the
  last record entry.

The hub sees no entry and no secret. The statement of ADR-011 is made precise: a hub never sees an
entry of the log; it confirms the number and the hash of the tip. Only who holds the log can
check: `op verify` against the anchors that the hub holds.

Rejected: nothing of the log (the anchor would stay a copy that a person keeps), and the whole log
as a copy (the log can hold a secret, and a purge would not reach the copy).

### When an anchor is sent, and which log it names

- A push writes its log entry after the receipt and then sends the anchor of the new tip as a
  request of its own, with the same token. The anchor thus covers the `push` entry, which names
  the receipt, so the log and the record bind each other. If the anchor fails, the push has still
  succeeded and the command warns. A command of its own anchors without a push. Sending an anchor
  needs a token, and the hub accepts the anchor only from a key that the register holds as
  active; the token alone does not say that (ADR-024, "The token is issued without the
  register").
- A log belongs to one `.stemma`: one actor can have two clones with the same key, and several
  actors (agents in worktrees) write into one log. `init` and `clone` create a random ID of the
  log, a file in the layout of ADR-009; an existing repository gets it when it is first needed.
  The hub keeps anchors per repository and log ID, each signed by the actor who sends it. Who
  changes the ID begins a new log for the hub, and the old one ends visibly at its last anchor.

Rejected: an anchor on a command only, an anchor on every fetch as well (a public fetch has no
token), the hash of the first entry as the identity of a log (two clones of one actor in the same
second can have the same first entry), and an anchor per key.

How it is built (STEMMA-300):

- **The ID of the log** is the file `log-id` of the layout (ADR-009): `stemma-log-id 1` and 32
  lowercase hexadecimal digits.
- **The anchor** is a message of the protocol whose payload the actor signs as the proof type
  `anchor`:

  ```text
  stemma-protocol 1
  hub <address>                          the address under which the hub is called
  repository <32 hex digits>
  log <32 hex digits>
  tip <number> <hash>                    the last entry of the log
  confirmed <number> <hash>      or      confirmed -
  key ssh-ed25519 <base64>
  signature <SSHSIG signature on one line>
  ```

  It names the address of the hub for the reason of the section above. The confirmed entry lies
  at or before the tip, or the reader refuses the anchor.
- **The held anchor** is what the hub keeps and answers: the anchor, then `number` (its place
  in the list of the log, from 1), `time`, `register` (the tip of `main`), `record` (the number
  of the last record entry, 0 for none), `actor`, `state confirmed` or `state contradicts`, and
  `hub-signature`, the signature of the hub as the proof type `held-anchor` over the hash of
  everything before it. In the state `confirmed` it is the confirmation.
- **The operation of the bare repository** (`Repository::accept_anchor`) takes the anchor, the
  context of the accepting operation (address, repository, record, time, signer) and the
  destination of the list of the log that the caller chose by its ID. It checks the address and
  the repository, takes the lock of the references, reads the record and completes an update
  that stopped, as the accepting operation of a statement does, and asks the register at the tip
  of `main` for the key as an active key. An entry that a confirmed anchor of the list names
  returns that confirmation and appends nothing, so an old anchor sent again, by its sender or
  by anyone who read the list, is no contradiction. Otherwise it compares the anchor with the
  last confirmed anchor: a larger number is confirmed, the same number with another hash or a
  smaller number contradicts. The same contradicting anchor sent again is answered alike and
  appended once. An anchor that two actors of one log build at the same time can thus arrive
  after a later one and stand as contradicting; the rule of the hub cannot tell it from a cut
  log, and the reader of the list sees both.
- **The answers.** A refusal is the error `anchor-refused` with the reason `hub`,
  `repository`, `no-main`, `key`, or `contradicts <number> <hash>`, which names the last
  confirmed anchor of the log. The request `anchors <log ID>` reads the list of a log, answered
  by the held anchors one after the other (`anchors_in`); it is readable by everyone who may
  read the repository.
- **The clone** builds the anchor of its tip (`Repository::anchor`), checks its log against the
  kept confirmation before it signs, and keeps a confirmation after checking it against the
  pinned key, its log ID, the repository and its log (`Repository::keep_confirmation`); the
  kept number only grows. Where it keeps it is decided in ADR-009: `anchors/<remote>`.
- **Sent after a push** *(STEMMA-309)*: `Transport::anchor` carries the anchor, and
  `Repository::push` builds it after its entry, sends it, and keeps the confirmation; a merge
  with a remote does the same after `pr-merge`, and its repair, which sends no update, sends
  none. A failure there is named in the result of the
  push (`AnchorFailure`), which has happened all the same.
- **The commands** *(STEMMA-313)*. The method `Transport::anchors` carries the request
  `anchors <log ID>`, mapped to `POST <repo>/anchors/log` with the request as its body
  (ADR-023). None of the three commands writes an entry of the log.
  - `op anchor [REMOTE] --key KEY_FILE` sends the anchor of the tip without a push and keeps the
    confirmation (`Repository::send_anchor_to`, step 6 of a push on its own). A contradicting
    anchor ends with exit code 5 and names the anchor that the hub confirmed, as the refusal
    `contradicts <number> <hash>` carries it; so does a log that no longer holds the kept
    confirmation, which is found before anything is sent.
  - `op verify --hub REMOTE` checks the log, after the local checks, against the list of the log
    (`Repository::verify_anchors_at`). A cut or rewritten tail is exit code 5; the
    contradicting anchors are shown and are no failure.
  - `remote verify [REMOTE]` is the full check of the record (`Repository::verify_record`). It
    collects the receipts that the entries `push` of the log name for the remote since the last
    entry that added or removed it, reads the list of references for the keys of the hub by
    record number, and reads the record from the smallest receipt (from entry 1 without one).
    Every receipt must be in the record with its hash: a missing number is a cut record, another
    entry that the key of the hub signed a rewritten one. From the first entry read on, that
    entry included, the chain of the repository and of every name, the key of the hub for each
    number, and the standing of each actor are checked (`Chain::verify`, begun after the entry
    that the first one names as `previous`); an actor whose register commit the clone does not
    hold is reported, not refused. Last, the entry that the list names for a reference must be
    one of the entries of that name in the record read, or the one before the first of them:
    the list is read first, so a push in between leaves it at an earlier entry. A record read
    from entry 1 must list every reference of the list. A finding is exit code 5; a failure of
    the store of the clone while it reads a register is not one.
  - The record before the first receipt is not read. A hub that cuts everything after the last
    receipt of a clone and adapts its list is found only by a clone with a later receipt.

### A contradicting anchor is recorded and blocks nothing

The anchors of a log are a list that is only appended to. The payload also names the anchor that
the clone last had confirmed, and the client checks its log against it before it signs, which
finds accidents locally. The hub can see a contradiction only where the same log ID comes with the
same number and another hash, or with a smaller number. It keeps a contradicting anchor as such,
with the signature of the actor as evidence, does not confirm it, and answers with a typed error
that names the anchor it holds. The anchors are readable by everyone who may read the repository.
Ref updates go on, because they count by their proofs.

Rejected: refuse and discard (the signed evidence of the rewritten log is lost), and block ref
updates from the log until an owner decides (an accident such as a restored backup would stop an
actor whose proofs are valid).

### The order across clones is the order of the hub

The register writes the bound of a retired or revoked key as a number of the local log
(`revoked 40`, checked as `number < from`), and every clone has numbers of its own, so the bound
holds only in the log that wrote it.

- A revocation acts across clones from the record entry that moves `main` on the hub to the commit
  that holds it.
- A log entry of another clone stands before the revocation only if an anchor covers it whose
  confirmation names a smaller record number; otherwise it counts as after it. The confirmation of
  an anchor is therefore made under the same lock as a ref update.
- The number in the register counts only in the log that wrote it and names the ID of that log from
  now on, a change of the register format and so a level 3 change. In every other log the bound is
  the `fetch` entry that brought the register commit.

Rejected: the record alone (log entries of other clones would have no order), and the time of the
hub (a clock would decide whether a proof counts).

How it is built (STEMMA-300):

- **The line of a bound** names its log from version 2 of the register on: `retired 12 log <ID>` or
  `revoked 40 log <ID>`, the ID as 32 lowercase hexadecimal digits. A file of version 2 names
  at least one log, so a register has one encoding; a bound of version 1 names none and counts
  by its number in every log, as before. The command `register` writes the ID of its own log.
  A revocation keeps a bound of another log that the key had already: it was written first,
  so it lies earlier in the order of the hub, and two numbers of two logs are not compared. A
  bound of version 1 counts in every log, so it is compared, and the earlier number wins with
  its log.
- **The bound in another log** is resolved by the core (`Register::for_log`,
  `Repository::register_for_log`): the number of the first `fetch` entry whose fetched commit
  holds a register that shows the key retired or revoked in that log, whatever the number, so a
  retirement that a later fetch turned into a revocation counts from the first fetch. If no
  such entry exists, no entry of the log stands before the bound; a fetched commit that the
  store no longer holds is damage, as a purge does not rewrite what a remote reference names and
  replaces every entry that names a commit it rewrites. After a purge of the hub a clone purges
  the old history as well, and the entries `fetch` that named it become stubs, so the first one
  that brought the bound may be a stub. A stub that replaced no approval and lies before the
  first `fetch` entry with the bound, and after the last one that moved the same remote reference
  to a register without it, stands in the place of the bound, the earliest such stub (STEMMA-388,
  decided by the author on 2026-12-12; ADR-014, "A purge reaches the hub first"). A purge before
  such a move shifts no bound; a stub that brought the bound through another reference of the
  same remote is not found, and the bound then moves later.
  The checks of the proofs in `op verify` use this register; the other readers of the register
  (the recount of a pull, the gate of a merge) still compare a bound by its number.
- **The order across clones** is the function `stands_before` of the protocol module: an entry
  of another log lies before the record entry that brought a revocation if a confirmed anchor of
  that log covers it (its tip is the entry or a later one) and names a smaller record number.
  Contradicting anchors and anchors of other logs count for nothing. The function trusts the
  number of the tip, so the caller passes only anchors that the log holds with their hash, as
  `Repository::verify_anchors` checks them.
- **The reader of the list** (`Repository::verify_anchors`) checks what the hub checks when it
  reads it: every held anchor carries the number of its position, and the list holds the
  confirmation that the clone keeps at its number. A relay that leaves out the anchor that
  shows a cut tail is found.
- **A known limit.** The hub asks only whether the key is active; it does not know which actor
  writes in which log, as several actors write in one, and it sees no entry. An active key can
  therefore have a number confirmed for a log that is not its own and that the log never
  reached: the ID of a log is no secret, as the register names it. The real anchors of that log
  then stand as contradicting, and its clone reads a cut tail (`AnchorFinding::Cut`). The
  signature of the actor is in the held anchor, so the list names who did it; an owner revokes
  the key. Binding a log to its actors is left to a later decision.

### The hub holds no copy of a policy

The hub reads `.stemma-policy` from the base commit in the bare repository, through the accepting
operation, as the core does locally. No file of the hub restates the policy of a repository, so
there is nothing to sign; the protection is level 3 in the tree, the same locally and on the hub.
A cache in memory is allowed, because it can be built again from the commit. A policy per
namespace is never a loose file of the hub either (ADR-027).

Rejected: a copy that an owner signs, and a copy that the hub signs.

### A purge leaves a confirmed anchor valid

A stub keeps the hash of the entry it replaces (ADR-011), so a confirmed anchor stays checkable
after a purge. The hub holds a number and a hash only, so nothing is purged there. The purge stays
a local operation without a network, unless the person names a remote (decided in STEMMA-378,
ADR-014; built in STEMMA-389); its `purge` entry is anchored with the next push or with the command.

## Consequences

- A cut or rewritten tail of the operation log shows as a contradicting anchor that every reader
  of the repository sees. It is not prevented.
- A push costs one request and one signature more.
- The register format and the layout change (ADR-009).
- An actor without a clone has no log and so no anchor (ADR-015).

## Open items

- [ ] Log entries from before the hash chain (versions 1 and 2 of the operation log) stay
      uncovered by an anchor of a hub.
- [x] Where a clone keeps its last confirmation: the file `anchors/<remote>`, the held anchor as
      the hub sent it (STEMMA-300, ADR-009).
- [ ] Where the key of a hub lies, and how it is created, protected and backed up. It belongs to
      stemma-hub.
