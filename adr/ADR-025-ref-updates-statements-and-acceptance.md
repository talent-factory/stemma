# ADR-025: Ref updates, signed statements, and the acceptance on a hub

**Status:** Accepted

Accepted for phase 5. Decided by the author on 2026-11-23 and 2026-11-24 (STEMMA-56
for the ref update and its record, STEMMA-273 for the enforcement, with the addenda of STEMMA-274,
STEMMA-276 and STEMMA-278) and carried into the ADRs by STEMMA-280. Nothing of it was measured.
Built are the formats of the ref update and of the record with their writers and strict readers
(STEMMA-291, see "The formats as built"), the signed statements with the set of a clone, the
entries of the log that name them, and the fold (STEMMA-290, see "The statements as built"), and
the accepting operation for branches and tags (STEMMA-296, see "The accepting operation as
built"), and the lines that a hub adds to a statement, the request that submits one, the two
reading requests and `accept_statement` (STEMMA-299, see "The statements on a hub as built"),
and the gate on a hub for a move of `main` (STEMMA-303, see "The gate on a hub as built"),
the commands that submit and read statements (STEMMA-312, see "The commands of the statements as
built"), and the client side of a push and the merge of a pull request with a remote
(STEMMA-309, see "The push and the merge with a remote as built"), and the purge of `main` on
a hub with its statement and its acceptance rule (STEMMA-310, see "The purge on a hub as
built"), and the fetch that brings the statements of a hub into a clone (STEMMA-325, see "The
statements on a hub as built"). The side of a clone in a purge of `main` was decided on 2026-12-11
(STEMMA-378, see "The purge from a clone"); its rules on the hub are built (STEMMA-384, see
"The purge from a clone"), and so are the fetch that recognizes the purge (STEMMA-386) and the
guard of a clone that has not followed it (STEMMA-387), and the commands `purge --remote`
(STEMMA-389) and `purge --follow` (STEMMA-390). The statements that a purge voids and the
commits that it removed are fixed on the hub when it accepts the purge (STEMMA-399, see "The
purge on a hub as built"). The reason `frozen` of a ref update and of a statement came with the
requests of a namespace (ADR-030, STEMMA-360, see "A frozen repository"), and the statement
that sets the visibility of a repository with its
rule and its command (ADR-030, decision 22, STEMMA-364, see "The visibility of a repository as
built"). A
statement to a repository of a namespace whose rules cannot be told is answered as a ref update
is, with `update namespace-rules` and 409 (STEMMA-370, see "The statements on a hub as built").
The owner override on a hub is not built. The names of functions that are not built yet are a
direction for the slices.
ADR-031 amends it with a preview of the verdict about `main` that writes nothing
(STEMMA-452).

## Context

Locally the authorizer refuses what the register and the policy do not allow, but only for
processes that go through the core (ADR-003). Points 1, 2 and 8 of the hand-over in ADR-003 ask a
hub for a signed record of ref updates, for the enforcement of protected branches on a server, and
for the escalation when tests are weakened at the gate. In phase 4 the pull request, the approvals
and the check results live in the operation log (ADR-011), and a hub never sees that log. ADR-015
demands that the hub runs the same operations of the core as the CLI and does not merge.

## Decision

### A ref update is a signed proof that counts once

A ref update is a new type of proof with a type tag of its own: an SSHSIG signature with the key
of the register entry, as the proofs of phase 4, independent of the token (ADR-024). The signed
payload is line-oriented text in a fixed order:

- the public address of the hub, as in the challenge;
- the ID that the hub assigned to the repository (ADR-027);
- per reference its qualified name (`heads/<name>` or `tags/<name>`), `previous`, `old` and `new`
  (a commit or `-`, so creating and deleting are the same update), and a line for the evidence
  that the move rests on: the hash of the opening of a pull request (a merge), the hash of a purge
  statement or of an owner override, otherwise `-`;
- the public key.

`previous` is the hash of the last record entry of this reference name, or `-` for a name that the
hub never saw. It takes the place of the bare commit ID as `expected`, so an update does not count
again when the old value of the reference returns (A, B, A). The chain of a name survives its
deletion. `old` is redundant to `previous` and makes an entry readable on its own. A tag knows
only `-` to a commit and a commit to `-` (ADR-008).

The payload holds no time, no name of the actor and no message: the actor follows from the key and
the register, and the time is set by the hub. The list of references names the ID in a line; the
client keeps it in the configuration of the remote and notices when another repository lies under
the same address. The payload binds the repository by its ID, so a rename voids
no prepared update, and an update with `previous -` cannot be replayed into a new repository that
took over an old name.

One payload may carry several references under one signature, all or nothing: the hub checks all
of them under the one lock of ADR-008 and moves no reference if one check fails, and the answer
names every refused reference with its reason.

The signature counts against the register at the tip of `main` on the hub before the update. If
the update moves `main` itself, that is the old value and never the pushed commit; the first push
stays the exception of ADR-024.

Rejected: one chain per repository as the value that the actor signs (every foreign push makes a
prepared update `Stale`), a nonce of the hub per update (one more request, and state beside the
record), the name of the actor and the time of the client in the payload, the signed entry `push`
of the operation log as the update (against ADR-011), one reference per request, and the address
of the repository in place of its ID.

### The record of ref updates

An entry of the record has two parts and a signature:

1. The signed payload of the actor, byte for byte as received.
2. The lines of the hub: a running number in the repository, the time of the hub, the commit of
   `main` whose register it used, the commits of the policies by which the verdict was reached as
   a list (ADR-027), per reference whether the move was a fast-forward, the identity of the actor
   from the register (a statement of the hub, no proof), and the hash of the previous entry of the
   repository.
3. The signature of the hub over the hash of the entry (ADR-026). It stands outside the hash, so
   `previous` does not depend on it.

All entries of a repository thus form a hash chain in the manner of ADR-011 that the hub alone
writes. It fixes the order across all references, and no actor signs it. The hash of an entry
covers both parts, so `previous` is bound to the number and the time as well.

- One entry is written for one request, before the first move, so a stop between two moves is
  completed from the entry (the order of ADR-011). The entry is the next link in the chain of
  every name it lists.
- The record holds moves only. An entry arises exactly when references move, so the chains have no
  links without effect and a sender cannot fill the record with refused requests. Refusals belong
  to the operational log of the hub, which is no format of the protocol.
- The record is evidence of what happened and keeps nothing alive. It is not a root of the removal
  of unreachable objects (ADR-007), so a rewritten history can leave the hub. A reader of the
  record always checks the chains and the signatures, and checks that the key was in the register
  only where the register commit is still present; the rest is reported as no longer checkable,
  not as damaged.
- The answer to an accepted update is the whole entry, as a receipt. The client checks that it
  contains its payload unchanged and the signature of the hub, and only then moves its remote
  references.
- The record is readable through the protocol, a range by numbers, by everyone who may read the
  repository. A clone holds no copy of it.
- A stale update is a 409 whose error message names every reference whose `previous` does not
  match, with its current state on the hub (the commit and the hash of the entry, or `-`). The
  client moves no remote reference and does not repeat on its own, because it would have to sign
  again and the actor decides first.

The format, the writer and the strict reader of the record live in `stemma-core`, as those of the
operation log do. The core writes the entry into a destination that the caller passes; the layout
of ADR-009 gets no file that only the hub knows.

Rejected: an entry type for refused requests, the record as a root of the removal, a record that
only the operator reads, a record that travels with every fetch, and a hub that writes the entry
between two calls of the core.

### The formats as built

Built in STEMMA-291, in `stemma_core::protocol::record`. Both formats are line-oriented text by
the rules of ADR-023: a line ends with a line feed, and a field is separated by one space. New
with these formats is that a value that is not there is written `-`.

```text
stemma-protocol 1                                   the ref update
hub <address of the hub>
repository <32 lower-case hexadecimal digits>
ref <qualified name> <previous> <old> <new>         one or more pairs of `ref` and `evidence`,
evidence <hash of a statement>                      in the order of the qualified names
key ssh-ed25519 <base64>
signature <SSHSIG signature on one line>

<the ref update, from its first line on>            the record entry, and so the receipt
number <n>
time <seconds since the Unix epoch>
register <commit>
policy <commit>                                     zero or more
fast-forward <qualified name> <yes or no>           one for each `ref` line, in the same order
actor <human or agent> <id>
previous <hash of the entry before, or `-`>
hub-signature <SSHSIG signature on one line>
```

- **The payload.** The actor signs the lines from `hub` to `key`, as a proof with the type tag
  `ref-update`. The first line and the `signature` line are the message around it. The address of
  the hub is the part of the address of a remote before `/<namespace>/<repository>` (ADR-023), by
  the same rule of spelling. The references stand in the order of the bytes of their qualified
  names, each once, at least one. The evidence has the form of an object ID; how the hash of a
  statement is computed belongs to the slice of the statements.
- **A move.** A reader and the constructor refuse the same three things: `old` equal to `new`,
  which includes `-` and `-` (the record holds moves only); a tag with a commit before and after
  (ADR-008); and an `old` that names a commit while `previous` is `-`, because a name that the
  hub never saw has no value.
- **A signature on one line.** A signature is the Base64 body of the armored SSHSIG form without
  its line breaks, as the `cosign` line of the register writes it. A reader refuses every text
  that is not what the writer writes for the signature it read.
- **The entry.** The first part is the ref update byte for byte as received, its first line and
  the signature of the actor included, so a receipt begins with the message that the client
  sent. The hash of an entry is the BLAKE3 hash of the line `stemma-record-hash 1` and
  everything before the `hub-signature` line. It covers the signature of the actor too: a reader
  checks that signature without the hub, and the hub cannot exchange it afterwards. The hub
  signs the text of the hash as a proof with the type tag `record-entry`.
- **The lines of the hub.** The number counts from 1. The first entry of a repository names
  `previous -`, and no other entry does. The policies stand in the order in which the hub names
  them. `fast-forward` names each reference of the update again and says `yes` only for a
  reference that exists before and after the move: a reference that is created or deleted is
  never a fast-forward. The actor is the identity of the register, `human <id>` or `agent <id>`.
- **Requirement 5 of the accepting operation.** The entry holds one part that an actor signs, the
  payload of the ref update. Everything else is a statement of the hub under its one signature.

The readers hold the rule of ADR-005 and check the signatures as well: the signature of the actor
against the key of the payload, and the signature of the hub against the key that it names. A
signature of the actor that names another key than the `key` line is refused as such, apart from
one that names that key and does not verify, so a sender can tell a wrong key from a changed
payload.
A value of either type therefore carries signatures that verify.

Whether the keys are the right ones is asked apart: the key of the hub against the key that the
clone pinned and the former keys with their ranges (ADR-026), and the key of the actor against
the register of the register commit.
That last check answers "no longer checkable" where the commit, its tree, a tree on the path of
the register or the register file itself is gone.
It refuses where the commit is there and records an open conflict, which `main` never holds
(ADR-019), where it holds no register, where the register does not hold the key as an active key
of the actor, and where the register cannot be read: the store fails, the path of the register is
taken by something that is no file, or the register is not valid.
A store cannot tell an object that was removed from one that never was there, so "no longer
checkable" leaves the actor a statement of the hub alone.

The chains have one rule in one place (`Chain`). It holds the number and the hash of the last
entry, and for every name the hash of its last entry with the commit that this entry left; a
deleted name stays without a commit. An update continues the record if it names the repository
of the record and every reference names the last entry of its name as `previous` and the commit
that it left as `old`. The writer (`Chain::append`) and the reader (`Chain::accept`) both ask
this question, so an entry that was written past the writer is refused when it is read. The
writer takes the destination as a byte sink and the signer of the hub as a function from bytes
to a signature (ADR-026); every refusal comes before the first byte is written. The writer
flushes and does not sync: the caller makes the destination durable before the receipt leaves
the hub, and cuts it back to its old length after a failed write.

- A reader that begins in the middle of a record, such as a clone with a receipt, does not know
  the names of the entries before. It takes the first update of a name as it is and checks the
  later ones; the chain of the repository is checked from the first entry that it reads. Such a
  chain reads only: the writer refuses it, because the reader of the whole record checks every
  name.
- The chain does not compare the address of the hub in a payload. A hub may move to another
  address (ADR-026), so one record can name several; that an update names the address under
  which the hub was called is asked by the accepting operation, which knows that address.
- An entry that carries the number of the last entry and has another hash is reported as a
  rewritten record. Two such entries prove the rewrite where the key of the hub for that number
  signed both (ADR-026).
- A record is its entries one after the other, as the writer appends them to one destination.
  An entry ends with its `hub-signature` line, so a reader splits a record there and reads each
  entry once.
  The message that carries a range of the record through the protocol comes with its request.
- The answer to a stale update is typed in the core (every reference that does not match, with
  the hash of its last entry and its commit); the error message that carries it is `stale` (see
  "The accepting operation as built").

Example messages are checked in beside those of ADR-023 (`ref-update`, `receipt`). Their keys
come from fixed seeds of the tests, so their signatures are reproducible; nobody may trust them.

### The evidence is signed statements, and the log records the act

The opening of a pull request, an approval, a check result, a closing, an owner override and a
purge of `main` are signed statements of their own: new types of proof with type tags of their
own, line-oriented, types of `stemma_core::protocol`. They bind the repository, the pull request
and the commits, and no number, chain or time of a clone.

- The hash of the signed opening names the pull request. The opening names the repository ID, the
  branch, the head, the reviewers, `repairs` and the public key. Nobody assigns the name, it holds
  without a hub, and a hub that is taken over cannot move an approval to another pull request. An
  ended opening is final: the same opening is not accepted twice, and the next pull request needs
  a new head. What "the same" means is in "The hash" below; with a token key it differs.
- A clone holds a set of statements (new files of the layout, ADR-009), and the hub holds one per
  repository. The local gate and the accepting operation fold the same set with the same function.
- The log keeps recording what the clone did: the entries `pr-open`, `pr-approve` and `check` name
  the hash of the statement they made, and `fetch` names the statements received (ADR-011). One
  form holds everywhere, also without a remote; a statement then names no repository of a hub and
  counts locally only.
- A statement is submitted to the hub with a request of its own. The hub checks it, keeps it with
  its own signed lines (a running number, the time, the register commit, the number of the last
  record entry) and serves it to everyone who may read the repository. A fetch brings the
  statements of open pull requests into the clone.
- "Merged" is no statement. It follows from the record entry of `main` whose evidence line names
  the pull request. Move and merge are one step under one lock, so the state "open while `main`
  holds the change" (ADR-011) does not exist on the hub. Closing stays a signed statement of the
  opener or an owner.

No entry of the operation log reaches the hub. The statement of ADR-011 holds in the precise form
of ADR-026: a hub never sees an entry of the log.

Rejected: the log entries byte for byte with their proof files (the number and chain of one clone
would be bound to the hub, and an approval from another clone would name a pull number that does
not exist there), evidence as objects in the store (ADR-011), a running number of the hub as the
name of a pull request, two forms of evidence side by side, and "merged" as a statement of its
own.

### The statements as built

Built in STEMMA-290, in `stemma_core::protocol::statement`, for the opening of a pull request, an
approval, a check result, a closing, and an owner override, and in STEMMA-310 for the purge of
`main` on a hub (see "The purge on a hub as built"). A statement is line-oriented text by the rules of ADR-023, and a value that is
not there is written `-`, as in the ref update.

```text
stemma-protocol 1
statement <kind>
repository <32 lower-case hexadecimal digits, or `-`>
<the lines of the kind>
key ssh-ed25519 <base64>                         or `key -`
signature <SSHSIG signature on one line>         or `signature -`

pr-opening       branch <name>
                 commit <head>
                 reviewer <human or agent> <id>   zero or more, in ascending order
                 repairs <commit, or `-`>
pr-approval      pull <hash of the opening>
                 commit <head>
check-result     commit <commit>
                 base <commit, or `-`>
                 result <pass or fail>
pr-closing       pull <hash of the opening>
owner-override   branch <name>
                 holder <human or agent> <id>
                 commit <commit, or `-`>
                 reason <one line>
purge            old <commit>
                 new <commit>
                 reason <one line>
visibility       visibility <public or private>
                 previous <hash of the last held visibility statement, or `-`>
```

- **The payload and the type tag.** The key signs the lines from `repository` to `key`, as a
  proof whose type tag is the word of the kind: `pr-opening`, `pr-approval`, `check-result`,
  `pr-closing`, or `owner-override`. None of them is a tag of phase 4, so the signature of an
  approval of phase 4 (`approval`, over the number of a pull request in one log) never stands
  for a statement. The line `statement` is no part of the payload; the type tag stands for it,
  so a statement whose kind was changed carries a signature that does not verify.
- **The repository.** `repository` is the ID that the hub assigned (ADR-027), or `-` for a
  statement that names no repository of a hub and counts locally only. The writers of a clone
  write `-` until the slice that submits statements gives them the ID of a remote.
- **No actor, no number, no time.** The actor follows from the key and the register. In a clone
  the entry of the log that names the statement gives it its number, its time, and its actor
  (ADR-011); on a hub the lines of the hub do.
- **The opening.** The branch is not `main`. The reviewers are identities of the register
  (`human <id>` or `agent <id>`), in the ascending order of their text, each once, at most 32.
  That the opener is none of them is a rule of the fold, which knows the opener.
- **The check result.** `base` is the tip of `main` that the commit was merged onto for the
  run, or `-` for a run on the commit as it is; it is never the commit itself.
- **The owner override.** It names the branch, the holder whose write ownership is overridden,
  the commit at the tip of the branch (or `-` for a branch that does not exist), and the
  reason: one line of 1 to 1,024 bytes without a control character, without a line or
  paragraph separator, and without a space at its ends. The commit binds the statement to one state of the branch. The local entry
  `lease-override` does not name it yet (ADR-011).
- **The hash.** The hash of a statement is the BLAKE3 hash of the line `stemma-statement-hash 1`
  and the whole message, the signature included. It has the form of an object ID and is the
  evidence that a ref update names. The hash of the opening names the pull request. The hash
  covers the signature, so the same opening signed by another key is another pull request. An
  Ed25519 signature is deterministic, so signing the same payload again gives the same
  statement; that is what makes "the same opening is not accepted twice" a question of one
  hash. A signature of a token key holds a counter (ADR-020), so signing the same payload again
  gives another statement with another hash where the token counts up, as an opening with another
  key or other reviewers does. After an ended pull request, the same choice signed again is then
  another opening and is accepted. Only the holder of the key can make it. A statement that was
  made is submitted again as it is, not signed again, so a lost answer makes no second one.
- **A statement without a signature.** A repository in the open mode has no register and no
  key (ADR-003), and its evidence has the same form: a statement with `key -` and
  `signature -`, both or neither. It proves nothing. It counts where the verdict is reached
  without a register, and whoever holds a register refuses it, a hub among them. This keeps
  one form of evidence where phase 4 had entries without a proof.
- **The reader.** It holds the rule of ADR-005 and checks the signature of a signed statement
  against the key that the statement names. A signature that names another key than the `key`
  line is refused as such, apart from one that names that key and does not verify. Whether the
  key is the right one is asked apart, against a register (`Register::verify_statement`).
- **The set.** A clone keeps its statements as files named by their hash (ADR-009); the type
  takes its directory from the caller, so a hub keeps its set with the same code.
- **The fold.** `evidence::fold` takes the statements in the order of whoever holds them, each
  with its number, its time, and its actor, and the merges that the holder knows ("merged" is
  no statement), and returns the pull requests with their state, the approvals, and the
  checks. A clone calls it with the entries of its log as that order (ADR-011), and the local
  gate reads its result (ADR-019); a hub calls the same function with its lines. The fold is
  tolerant: it skips a closing or a merge of a pull request that it does not
  know, whatever follows the end of a pull request, an opening that is placed a second time,
  and an opening whose opener is one of its reviewers. It lists every approval and every
  check as it is, and where the statement of a closing or of a failing run cannot be read, a
  clone places it from the lines of its entry, because what says something against a change
  must not vanish with a file. Such a stand-in may only make things stricter where a register
  is asked (ADR-011). An enforcing clone places an opening only if its register accepts
  the signature for the opener. Which approvals and checks count is
  decided by the rules of phase 4, unchanged, which now ask the register for the signature of
  the statement.

Example messages are checked in beside the others (`statement-pr-opening`,
`statement-pr-approval`, `statement-check-result`, `statement-pr-closing`,
`statement-owner-override`, `statement-purge`, `statement-visibility`, `statement-unsigned`),
with keys from fixed seeds; nobody may trust them.

### What the hub checks when a statement is submitted

The rules of the local writer of phase 4, against the register at the tip of `main`:

- the signature and an active key;
- an opening by the write owner only, with the branch at this head on the hub and at most one open
  pull request per branch;
- an approval only for the current head of an open pull request and never one's own;
- a check result that names commits that a reference of the hub reaches;
- a closing by the opener or an owner.

A check that does not count for a change stays as what it is, and the verdict at the merge counts
everything again. Statements count towards the quota of the repository.

### How `main` moves on a hub

The clone builds the merge commit and the hub checks it again. The gate runs in the clone as today
and builds `M` on the state `T` of the remote; the push moves `main` from `T` to `M`. The hub
recomputes:

- `M` has the single parent `T`, and its tree is the clean merge of the head `H` onto `T`, a pure
  function that creates no commit;
- the level, from `.stemma-policy` of `T` (the base commit, as locally), from the paths of the
  difference between `T` and `M` and from the escalation over old and new blobs (rule 10 of
  ADR-004), combined with the namespace policy by the maximum (ADR-027). The ref update names no
  level, and an `M` that changes `.stemma-policy` is judged by the old policy;
- the approvals and the check results, folded from the statements and counted against the register
  of `T`. `M` has the single parent `T`, so the base commit of ADR-003 and the tip of `main`
  before the update are the same commit: one rule for the sender, the ref update and the evidence;
- all bounds of ADR-019 (the pause at a red tip with the exemption of a repair, the reservation,
  `max_unverified`), computed over the order and the time in the lines of the hub.

The hub never merges and never creates a commit (ADR-015). Check results are statements of
registered actors; the hub runs no foreign code and knows no runner outside the register. The
result stays the statement of that actor, and nobody proves the run.

In a repository whose `main` follows a remote, `pr merge` fetches, judges locally and builds `M`
without a move, sends the ref update, and only after the receipt moves `main` and the remote
reference, with their entries. A refusal leaves unnamed objects only and nothing to take back. On
`Stale` the command repeats the loop of ADR-019 across the network, bounded, and signs again each
time. Offline, commits, branches, opening a pull request, approving and checks stay possible; only
the move of the shared `main` waits for the hub. Without a remote the gate stays as today.

Rejected: a hub that runs the gate and creates `M`, a hub that checks the role and the
fast-forward only, a level that the sender names, a runner that the hub trusts, and a local move
that is taken back after a refusal.

### Branches, tags and a purge on a hub

- The write owner of an unprotected branch on the hub is the actor of the last record entry of
  that name. The lease runs from the time of the hub in that entry, with the duration from the
  policy at the tip of `main`. The hub gets no new state, and every reader of the record can
  recompute it. Before the expiry a push of another actor is refused; after it, whoever has a role
  that may write takes the branch (rule 1 of ADR-004). The local lease stays for actors that share
  a clone.
- The owner override is a signed statement with a reason that the hub keeps and shows to all
  readers of the repository (rule 9 of ADR-004, ADR-027).
- The write owner may make any move on an unprotected branch, and the record says that it was no
  fast-forward (the way of ADR-019 for a rebase).
- After the first push (ADR-024), `main` moves from `T` to `M` only. The one exception is the
  purge: a human owner by the register of `T` presents, with the ref update, a signed purge
  statement (the old tip, the new tip, a reason), and the new history must carry a register that
  holds this owner. The hub applies no gate, the entry is visible to all readers, and statements
  about removed commits no longer count (ADR-014). An entry of a purge that moved a branch does
  not count for its write ownership (STEMMA-384, see "The purge from a clone").
- A tag is set and deleted by the same rule as locally: the authorizer grants `tag` or `untag` by
  the register at the tip of `main`. The chain of the name survives the deletion, so the record
  shows that a tag was deleted and set again.

### The accepting operation

The core has two entries and one shared verdict:

- `Repository::accept_ref_update` takes the update and a context and returns the receipt or a
  typed refusal.
- `accept_statement` takes a statement and the context and returns the lines of the hub or a
  refusal.

The context carries the address of the hub, the repository ID, the destination of the record and
of the statements, the time, the signer of the hub (ADR-026), and the namespace policy with the
demanded owners (ADR-027). The operation tells the cases apart itself: `main` (recompute the gate,
or a purge), a branch (write ownership), a tag (`tag` and `untag`); all references of an update,
all or nothing. The verdict about `main` is a pure function over the commits, the register and the
policy of `T`, the namespace policy and the statements, which `merge_gate` calls locally too. The
rule stands in one place, and the in-memory `Transport` covers it in the public CI (ADR-022).

The operation is one call that takes `refs.lock` itself in the middle, as `merge_gate` does:

- Before the lock only pure functions over immutable objects may run, against the `T` that the
  update names: form and signature, the tree merge, the difference, the level and the escalation.
- Under the lock stands everything that depends on mutable state: `previous`, the connectivity
  (ADR-023), register and authorizer, the fold of the statements and the bounds, the record entry
  with its signature, and the move.
- Submitting a statement takes the lock as well, so statements and ref updates have one order.
- The first version may compute everything under the lock. The trigger for moving work before it
  is the measured holding time.

The upload of objects runs without the lock (ADR-007), and reading takes no lock: a fetch reads
references and objects while a push runs, and the list of references is not a snapshot across all
references, which is enough because the client names only commits that the hub had. The gate needs
no ref update without a global lock; the open item of ADR-015 stays open, with the measured
waiting time as its trigger.

Six properties are requirements on the slices, so that a later hub can compute for an agent
without a clone (ADR-015):

1. The tree merge and the verdict about `main` stay pure functions that are callable on a bare
   repository without the lock, without creating a commit and without moving a reference.
2. The accepting operation never demands from the sender what only a clone has: no log, no
   anchor, no ID of a log.
3. The upload and the connectivity check do not presuppose that every object comes from the
   sender.
4. The store of a bare repository may receive objects from a computation as well as from an
   upload, and the quota and the removal treat them as every unnamed object.
5. The record entry needs no second kind of signed part.
6. Every later request is a new protocol number and changes no existing request.

### The accepting operation as built

Built in STEMMA-296 for branches and tags: `Repository::accept_ref_update` in `stemma-core`, with
the reasons of a refusal in `stemma_core::protocol::refusal`. The owner override is not built;
the purge is (see "The purge on a hub as built"), `accept_statement` is (see "The statements on a hub as built"), and so is the
gate on a hub (see "The gate on a hub as built").

**The call.** It takes the ref update and a context: the address under which the hub was called,
the ID of the repository, the destination of the record, the time of the hub, and the signer of
the hub. It returns the record entry, which is the receipt, or an error. Two errors are answers
to the sender, `Stale` and `Refused`; every other error is a failure of the hub (the lock is
held, the record cannot be read or written or is damaged, the store or the signer fails). The
call works on a bare repository only: a repository with a working copy moves its references
through the operation log (ADR-011).

A policy at the tip of `main` that is missing, no file or not valid refuses the reference
(`policy`), because the sender can read that commit; a policy that the store cannot return is a
failure of the hub, classified as damage where an object on the way to it is missing or not in
canonical form. The commit of a first push that records an open conflict is refused as
`bad-register`: `main` never holds such a commit (ADR-019).

**The time of the hub does not step back.** The leases are counted by the time in the entries,
so an entry never carries an earlier time than the entry before it; the same second is allowed.
The rule stands in the chain: the writer refuses such an entry before it writes, which the
accepting operation reports as a failure of the hub, and the reader of a record refuses it too.
A chain that began in the middle knows no time until it has read an entry. A hub whose clock
stepped back below the last entry therefore accepts no update until its clock has passed it;
the leases are judged by that clock until then.

**The destination of the record** is a trait with two methods: read the whole record, and append
the bytes of one entry durably. The operation reads the record under the lock before it judges,
so a second process of the hub cannot write between that reading and the entry. This first
version reads and checks the whole record with every call, which is linear in the entries; the
trigger for keeping
the state of the chains between two calls is the measured holding time of the lock.
STEMMA-323 measured about 0.1 ms per entry on a hub on one machine
(`docs/research/store-measurement.md`) beside a fixed part of about 20 ms. Its
proposed threshold is a growth of 1 s, about 10,000 entries; at the load that the measurement
assumes for the target scale of ADR-015 (about 1,500 entries a day) a hub reaches it within a
week.

**The order.** Before the lock: the address and the ID against the payload, and nothing of the
repository. The signature was checked when the update was read, so only pure functions run
before the lock, as the rule above demands. The lock of the references opens a write with the
proof of the authorizer only (ADR-002), and the question to the authorizer depends on the
register at the tip of `main`, which is read under the lock. The operation therefore takes the
lock as a value that opens no write and turns it into the lock of a writer with the proof, once
all checks of the update have passed. For an earlier update that stopped, the question is asked
again by the register that its entry names, and its moves are made with that proof. Under the
lock:

1. The record is read and its chains are checked.
2. An update that stopped after its entry is completed (see below), and every branch and tag
   must be where the record leaves it. A reference that is elsewhere was moved past the
   operation; the call fails and repairs nothing.
3. `previous` and `old` of every reference against the chain of its name (`Stale`).
4. The names of new references: a reserved prefix (ADR-008), and a name that another reference
   holds in the file system, in the store or in the update itself, also one that differs in the
   case of ASCII letters only.
5. The connectivity of every new commit (ADR-023).
6. The sender: the entry of the register at the tip of `main` before the update that holds the
   key of the update as an active key. Without a `main`, the register of the commit that the
   update sets `main` to, in which the key must be an active key of an owner (ADR-024).
7. For every reference the authorizer, with the operation `push` for a branch, `tag` to set a
   tag and `untag` to delete one, and for a branch the write ownership.
8. The record entry with the signature of the hub, made durable by the destination.
9. The moves, the deletions first, and the receipt.

All refusals come before step 8, so only accepted updates are recorded, and a refused update
moves none of its references. Step 2 may write before a refusal: it makes the moves of an
earlier, accepted update.

**Branches.** The write owner is the actor of the last record entry of the name that is no entry
of a purge which moved the branch (see "The purge from a clone"), and the lease
ends at the time of that entry plus the duration that `.stemma-policy` at the tip of `main`
names. Another actor is refused before that time, with the holder and the end of the lease, and
takes the branch from that time on. Every accepted move of a name is its next entry, so a move of
the write owner begins a new lease. A name whose last entry deleted the branch has no write
owner: nothing is there to own, and the chain of the name still shows who deleted it. The entry
names the commit of the policy in a `policy` line exactly when the verdict rested on it, which
is when a lease had ended and another actor took the branch; a move of the write owner and the
creation of a free name read no policy.

**Tags.** A tag has no write owner. It is set and deleted by the authorizer, and it never moves
from one commit to another (ADR-008).

**`main`.** The first push sets it, alone or with further references, which are judged by the
register of the pushed commit as well. A repository without `main` accepts no update that does
not set it. Every later update of `main` goes through the gate on a hub, for an owner too (see
"The gate on a hub as built"); the deletion of `main` is refused with `gate -`, as no move to a
merge.

**The actor.** The payload names no actor. The identity follows from the key, which stands once
in a register. The authorizer is the one of an enforcing repository, as locally, so it is asked
with an actor: for an agent, the model and the session, which are no part of the identity, are
`-`, and the sponsor is the one of the register entry.

**A stop between the entry and the moves.** The entry is durable before the first reference
moves (the order of ADR-011), so a process that ends in between leaves an accepted update whose
references stand partly at their old values. The next call for the repository reads the last
entry under the lock and makes its moves again before it judges its own update, with the proof
of the authorizer for the actor of that entry by the register that the entry names. An entry
whose moves that register does not allow (no register, the key not an active key of the actor
that the entry names, or a move that its authorizer refuses) was not written by the operation;
the call fails. No earlier entry
can be incomplete, because every call completes the last one before it appends. A reference of
the last entry that is at neither its old nor its new value was not left by a stop; the call
fails. A call whose storage fails after the entry reports that the entry is written and names
it, and the hub sends no receipt. The list of references shows the update once the next call
has completed its moves; until then a reference of it can still stand at its old value.

**The answers.** Both are kinds of the error message of ADR-023, read under number 1 only:

```text
stemma-protocol 1                                   a stale update (409)
error stale
ref <qualified name> <entry> <commit>               one or more, in the order of the names

stemma-protocol 1                                   a refused update (403, or 422)
error refused
update <hub, repository, key, no-main or frozen> <fact>  one `update` line,
ref <qualified name> <reason> <facts>               or one or more `ref` lines
```

- `stale` names every reference whose `previous` or `old` does not match, with the hash of the
  last entry of its name and its commit, each `-` where there is none. A reference of the update
  that matches is not named.
- `refused` with an `update` line refuses the update as a whole: `hub <address>` and
  `repository <id>` name what the hub is where the update names another, `key <commit>` names
  the commit of `main` whose register does not hold the key, `no-main -` answers an update
  that does not set `main` in a repository without one, and `frozen <reason>` an update to a
  repository that an owner of its namespace froze, with the reason of the freeze (ADR-030,
  STEMMA-360). `namespace-rules <reason>` answers an update to a repository of a namespace
  whose rules cannot be told for a fault of the data, with 409; the hub also answers the list
  of references and a statement so (ADR-027, ADR-023, STEMMA-367, STEMMA-370).
- `refused` with `ref` lines names every refused reference with its reason: `denied <operation>`,
  `leased <human or agent> <id> <end of the lease>`, `gate -`, `reserved -`, `no-register -`,
  `bad-register <text>`, `not-owner -`, `bad-policy <text>` (a first push whose commit holds no
  policy that can be used, ADR-024, ADR-027, STEMMA-367), `conflict <the name in the way>`,
  `incomplete <text>`, `policy <text>`, `namespace-owner <human or agent> <id>` (ADR-027,
  STEMMA-311), `purge <verdict> <facts>` (STEMMA-310, see "The purge on a hub as built"), and
  `purged <commit>` for a branch or a tag that would bring back a former tip of `main`, or a
  commit, that a purge removed (STEMMA-384, STEMMA-399, see "The purge from a clone").
  A reference that is not named was not refused itself, and it did not move either. A refusal with an `incomplete` reference is the 422 of ADR-023: the client uploads
  once more.
- After a refusal of the names or of the connectivity of the commit of a first push, the other
  references are not judged, because their register lies in that commit.

A reason fits its reference, for the constructor and for the reader: `gate`, `no-register`,
`bad-register`, `not-owner`, `bad-policy` and `namespace-owner` are reasons of `heads/main`,
`leased` and `policy` of another
branch, `purged` of a branch other than `main` or of a tag, and `denied` names `push` for a
branch and `tag` or `untag` for a tag. The name of a
`conflict` is a reference of the same kind or a directory of them, written as a branch name.

The reasons are one type, `Refused`, which the hub answers and the client reads. The holder of a
lease is an identity there, as the record names it, where the local refusal names the actor of
the lease file.

### The statements on a hub as built

Built in STEMMA-299: `Repository::accept_statement` in `stemma-core`, the held statement, the
range and the reasons of a refusal in `stemma_core::protocol::held`, and the three requests in
`Transport`.

```text
<the statement, from its first line to its `signature` line>   a held statement, and so the
number <n>                                                     answer to a submission
time <seconds since the Unix epoch>
register <commit>
record <n>
actor <human or agent> <id>
hub-signature <SSHSIG signature on one line>

stemma-protocol 1                                              the request that reads the
range <first number> <last number, or `-` for the end>         statements or the record

stemma-protocol 1                                              a refused statement (403)
error statement-refused
refused <reason> <facts>

stemma-protocol 1                                              a repository that the requester
error not-readable                                             may not read
```

- **The lines of the hub.** The running number counts the statements of the repository from 1,
  the time is the time of the hub, `register` is the tip of `main` whose register was used, and
  `record` is the number of the last record entry. The `actor` line is the identity that the
  register names for the key, as in a record entry: a statement of the hub and no proof. The
  four lines of the decision above are joined by it, because a reader places a statement with
  an actor and should not need the register of an old commit for that.
- **The hash and the signature.** The hash of a held statement is the BLAKE3 hash of the line
  `stemma-held-hash 1` and everything before the `hub-signature` line, the statement with its
  signature included. The hub signs the text of the hash as a proof with the type tag
  `held-statement`, as it signs a record entry. The reader judges the form of the whole message
  first, then the signature of the actor, then the one of the hub.
- **The order of the hub.** A held statement comes after the record entry that its `record`
  line names and before the next one, and the held statements among themselves by their
  numbers. It lies before a record entry whose number is larger than its `record` line
  (`HeldStatement::lies_before`), so before a retirement or a revocation that this entry
  brought to `main`. The fold of a hub takes the held statements and the merges of the record in
  this one order; a merge is an entry that moves `main` with an opening as its evidence. The
  fold takes the actor of each step from the identity in its lines; a step whose identity a
  later register no longer holds still counts, so a closing or a merge of a removed actor does
  not open its pull request again.
- **The destination.** The hub keeps its held statements one after the other in a destination
  that it passes with every call (`StatementDestination`), as it keeps the record; the layout of
  ADR-009 gets no file. It is a parameter of `accept_statement` beside the context of the ref
  update, so the context keeps the form that the ref update built.
- **The order of the call.** Before the lock: the repository that the statement names, which
  must be the one it was sent to (a statement with `repository -` counts locally only and is
  refused), a signature, and a kind that this version accepts. An owner override is refused as
  a kind of its own (`kind owner-override`) until the slice of the override on a hub. Under the
  lock the call reads the record, completes an update that stopped, checks that the references
  agree with the record, as the ref update does, and reads the held statements. A statement that
  the hub holds already is answered with the lines that it holds it with, so a sender whose
  answer was lost submits again; an opening whose pull request ended is final, and the same
  opening submitted again is refused with `not-open`, as the local writer refuses it. A change to
  public of a namespace repository is refused before the lock with `namespace-repository`, also
  when a hub of before held it (see "The visibility of a repository as built"). Then the
  key must be an
  active key of the register at the tip of `main`, the authorizer must allow `pr-open`,
  `pr-approve`, `pr-close` or `check`, and the rules of the kind hold:
  - an opening: the opener is none of its reviewers, the branch is at the head of the opening on
    the hub, the opener is the write owner of the branch where a lease applies (the actor of the
    last record entry of the branch that is no entry of a purge which moved it, STEMMA-384,
    before the end of the lease that the policy at the tip of `main` names), the branch has no open pull request, every reviewer is in the register, and a
    repaired commit is reached by a reference;
  - an approval: the pull request is known and open, its branch is at the approved head on the
    hub, and the approver is neither the opener nor a writer of a commit that the pull request
    brings: its author, or the actor of the record entry that first brought it under a branch or
    a tag, the rule of the local writer with the record in the place of the log;
  - a check result: the commit and the base are reached by a branch or a tag;
  - a closing: the pull request is known and open, and the closer is the opener or an owner.
- **A check that does not count** for a change is accepted all the same; the verdict at the
  merge counts everything again.
- **The time** of a held statement is never earlier than the time of the last held statement or
  of the last record entry, by the rule of the record; a hub whose clock stepped back accepts no
  statement until it has passed them.
- **The reasons** of `statement-refused` are `repository <id>`, `unsigned -`, `no-main -`,
  `key <commit>`, `kind <kind>`, `denied <operation>`, `not-write-owner -`,
  `head <commit or ->`, `already-open <pull>`, `unknown-reviewer <identity>`, `self-review -`,
  `no-pull -`, `not-open -`, `self-approval -`, `not-closer -`, `unreachable <commit>`,
  `policy <text>`, `not-owner -` for a purge (STEMMA-310) and a visibility statement
  (STEMMA-364), `frozen <reason>` for a repository that an owner of its namespace froze (ADR-030,
  STEMMA-360), and for a visibility statement `previous <hash or ->`, `unchanged -`, and
  `private-only -` (ADR-030, decision 22, STEMMA-364), and `namespace-repository -` (ADR-027,
  STEMMA-414).
- **Rules of the namespace that cannot be told** *(STEMMA-370)*. A statement to a repository of
  a namespace whose rules cannot be told for a fault of the data is answered with
  `error refused` and the line `update namespace-rules <reason>` (`Refused::NamespaceRules`)
  and the status 409, as a ref update is (ADR-023, ADR-027), and not with `statement-refused`.
  The hub reads the namespace only after the right to write, and after the check for a freeze
  and a deletion, which keep their own answers; a failure of the hub while it reads the
  namespace stays 500 without a body. The client reads the list of references before it
  submits, which the hub answers with the same 409, so a statement meets the answer only if the
  rules break after the list was read. Either way the client reports the error of the hub as
  for a ref update: the reason, and that only the owners of the namespace can repair the
  namespace policy.
- **The reading requests.** The statements and the record are read by a range of numbers
  (`held_in`, `record_in`). Whether the requester may read the repository is an input of the
  caller, which knows its sign-in and its namespaces (ADR-024, ADR-027); a requester that may
  not is answered `not-readable`, which says as little about a repository that does not exist.
  The reading takes no lock. The destination of the statements and that of the record answer
  only what an append made durable, never the bytes of an append that runs or that failed, so a
  reader never serves a held statement or an entry that the hub then denies holding; a part of
  an entry that a crash left is damage, which the reader reports. A held statement or an entry
  that does not carry the number of its place is damage too, for the reader as for the
  writer, and so is a held statement whose `record` line or time lies before the one of the
  statement before it, or whose `record` line names an entry that the record does not hold.
- **The fetch.** `statements_of_open_pulls` selects from the held statements and the record the
  openings of the open pull requests, the approvals that name them, the checks of their heads,
  and every closing: the set of a clone only grows, so a clone that holds an opening from an
  earlier fetch learns its end only from the closing. That a merge ended a pull request the
  clone learns from the record, which the entry `fetch` reads as well. The actor of a step is
  the one that the register at the tip of `main` names for its identity, else the one of the
  register commit in its lines; where neither holds it, the identity alone, which the gate on
  a hub asks the register about itself. *Built in STEMMA-325*: every fetch reads the held
  statements and the record from number 1 on, after the objects and before the lock. A part of
  an entry at the end of either answer is damage, and no reference moves. Every held statement
  must name the repository of the remote and carry the signature of the key of the hub at its
  time, as for a submission, and the record must hold its chains and the signatures of the keys
  of the hub (`Chain::verify`); the register for the selection is the one at the `main` of the
  list. Under the lock the clone puts the selected statements that no entry names yet into its
  set (`Repository::keep_received_statements`), and again those whose file is missing or
  damaged, and writes the new ones, with the merges of the record that end a pull request it
  holds open, into the entry `fetch` (ADR-011, "The statements of the entry `fetch`"). The lines
  of the hub are not kept in the clone: the entry places the statements by its own number, and
  in the order of the hub inside it. A side that is served without a hub (`serve::Answering`)
  answers both reading requests with nothing.

Example messages are checked in beside the others (`held-statement`, `range`,
`range-to-the-end`, `error-statement-refused`, `error-not-readable`).

### The gate on a hub as built

Built in STEMMA-303: the verdict about `main` as one function of `stemma-core`
(`Repository::judge_main`, crate-internal), which `merge_gate_by_policy` calls in a clone and
`accept_ref_update` calls on a hub, and the reason `gate <verdict> <facts>` of a refused `main`.

**The verdict.** It reads the object store and what its caller passes, and nothing else: the fold
of the statements, the order in which the caller holds them, the heads of its branches, the
register and the policy of `T`, further policies, and the time of the caller. It takes no lock,
reads no log and no record, creates no commit and moves no reference; the tree merge writes blobs
and trees only, so the requirement 1 above holds. In this order: the branch is at the head of the
opening, the merge of the head onto `T` is clean (a merge that changes nothing means that `main`
holds the change), the level is the maximum over the policies of the level of the paths and of
the escalation for weakened tests over the old and the new blobs, a check counts by the rule
table of ADR-019, the approvals suffice, and the bounds of ADR-019 hold. The approvals are asked
where a register and a policy are: as many approvals of registered agents as the policies name
for the level (the highest number of all of them), and at the levels 2 and 3 one approval of a
registered human, at level 3 of an owner. They are counted by the recount of phase 4, with the
writers of the change of the holder: the log in a clone, the record on a hub. A caller that gives
its own level (`merge_gate`) gets no escalation and no approvals, as before. The bounds take
`max_unverified` and `N` as the strictest value of the policies.

**The signatures.** The holder judges them. A clone asks the register for the number of the entry
of its log, as before. A hub asks the register of `T`, and a key that is not active there counts
by the order of the hub: a retired key for a statement that lies before the first record entry
that moved `main` to a commit whose register holds the key as no longer active, a revoked key the
same for every kind but an approval, whose statements of a revoked key never count.

**On a hub.** The context carries the destination of the held statements and the namespace of
the repository (`AcceptContext::with_statements`, `with_namespace`, ADR-027): its policy counts
beside the policy of `T` by the maximum, its commit stands in the `policy` lines of the entry
after the commit of `T`, and the owners that it demands must stand in the register of the first
push and of every `M` (`namespace-owner`). For a move of `main` after the first push, the operation asks the authorizer
for `push` and then the gate: `M` is a commit with the single parent `T`, its evidence line names
an opening that the hub holds and whose pull request is open, the hub folds its held statements
and the merges of its record in its order, and the tree of `M` is the tree that the verdict
computes. The register and the policy of `M` must be readable, as every later update reads the
register of the tip and every later move of `main` its policy: a merge that removed or broke one
of them would leave nothing that could move `main` to repair it. Nothing that the sender claims
enters it: the update names no level, and an `M` that
changes `.stemma-policy` is judged by the policy of `T`. An accepted entry names the commit of the
policy of `T` in its `policy` line, as the verdict rests on it. The first version computes all of
it under the lock; moving the tree merge and the verdict before the lock waits for the measured
holding time. STEMMA-323 measured the verdict and the test for a fast-forward at 20 ms on a
history of 17 commits and at 438 ms on 1503 commits (a move of `main` holds the hub 46 ms and
519 ms); the threshold that it proposes, and that the long history just reaches, stands in
ADR-015. A hub without a destination of statements holds none, so every move of `main` is
refused for want of a pull request. Held statements that cannot be read are
`AcceptError::Statements`, and a store that fails under the verdict `AcceptError::Verdict`. A
register that a held line or an entry of the record names and that cannot be read is
`AcceptError::Register`: the verdict would count a key as ended there and refuse, which reads as
final, though a repeat may find the store whole. All three are failures of the hub. The local
refusal for want of approvals (`GateError::NotApproved`) names each approval that does not count,
with the reason of the recount or that level 3 asks for an owner; the wire form keeps the counts.

**The refusal.** `ref heads/main gate -` stays the refusal of a move that is no merge, the
deletion of `main`. Every verdict of the gate is `ref heads/main gate <verdict> <facts>`:

```text
no-pull -                          the evidence names no opening that the hub holds
not-open -                         the pull request is closed or merged
parents -                          M is no commit with the single parent T
not-the-merge -                    the tree of M is not the clean merge
branch-moved <commit or ->         the branch is not at the head of the opening
conflict -                         the merge onto T has a conflict
policy <text>                      the policy of T cannot be used
level <text>                       the level cannot be told, or the change changes nothing
unusable <text>                    the register or the policy of M cannot be used
not-checked <level> <source>       no result of a check counts
not-approved <level> <source> <agents> <agents needed> <humans> <humans needed>
red-tip <commit>                   the first red tip
unverified <commits> <bound>       the unverified window
reserved <pull> <end>              the pull request that holds the reservation
```

`source` is `paths` or `weakened`, where the escalation for weakened tests set the level. The
refusal carries the facts that the sender acts on; the statements that do not count, each with
its reason, are not listed in it, because every reader sees them and recomputes the recount.
The example `error-refused-gate` is checked in beside the others.

### The commands of the statements as built

Built in STEMMA-312, as a proposal that the review confirms: `Repository::open_pull_for` and
`record_check_for`, `statements_of_pull`, `submit_statements` and `held_statements` in
`stemma-core`, and the commands `pr submit` and `pr show` with the options `--remote` and
`--offline` (chapter 12).

- **The repository of a statement.** A statement names the repository of a hub only if the
  command says so: `pr open --remote <name>` and `check record --remote <name>` take the ID of
  the remote. The approvals and the closing of a pull request name the repository that its
  opening names, so a pull request is for one hub or for the clone only, and never half of each.
- **At once, or later.** The command writes its entry first, so the statement counts in the clone at
  once, and then submits: `pr open` and `check record` their own statement, `pr approve` and
  `pr close` every statement of the pull request (the opening, the checks of a head of it, the
  approvals, and the closing, in the order of their entries), as `pr submit` does. A check of a
  commit that is no head of a pull request is sent by no later command. `--offline` skips the
  submission; `pr submit` makes it later. A submission is safe to repeat, because the hub answers a
  statement that it holds with its lines, so the clone keeps no record of what it sent. After the
  entry, a hub that cannot be reached or whose answer broke off is exit 3, any other failure keeps
  its code (an answer outside the protocol 1, a busy hub 6, damage 5), and a refusal of the
  statement of the command is exit 1; the entry stays. An opening that the hub answers with
  `not-open` is held for a pull request that ended there, and is no refusal for the command.
- **Refused before the entry.** A statement for a hub in an open repository (it would be
  unsigned), and without `--offline` a remote without a pinned hub key or a sign-in remote
  without a key, are refused before the entry is written. With `--offline` and without
  `--remote`, `pr approve` and `pr close` write their statement in a clone where no single
  remote has the repository of the opening.
- **The checks of an answer.** Both the submission and the reading take the list of references
  first. A held statement must be the submitted one and carry the signature of the key of the
  hub at its time: the pinned key, or a former key of the list whose range holds the number of
  its `record` line or the next one, as the hub accepted it between the two.
- **The name of a pull request for people.** A pull request is named by its number in the clone
  or by a prefix of at least 8 hexadecimal digits of the hash of its opening; `pr list` shows 12.
  Decimal digits alone are a number, so a prefix of only such digits takes `b3:`.
  The hash holds in every clone and on the hub, offline as well. The running number of the hub
  is no name: it exists only once the hub holds the opening, and two hubs count differently.
- **HTTP.** `stemma-remote` carries the three requests as `POST <repo>/statements`,
  `POST <repo>/statements/range` and `POST <repo>/record/range`, the range as the body
  (STEMMA-326, ADR-023 "Mapping to HTTP"); the hub serves them with STEMMA-315.
- **Not yet.** The submission of an owner override, which the hub refuses as a kind of its
  own. The statements of other clones come into the set with a fetch (STEMMA-325).

### The push and the merge with a remote as built

Built in STEMMA-309: `Repository::push` and `Repository::merge_gate_remote` in `stemma-core`,
through `Transport`, with the requests `upload` and `anchor` beside the ref update. The command
surface comes with its slices.

- **The update.** Each move takes `previous` and `old` from the remote reference of its name,
  the last state of the hub that the clone saw, and the clone signs the payload with the key of
  its actor. A reference whose remote reference has the new value already is left out, and a
  push that moves nothing sends no request. A push whose entry `push` would be larger than an
  entry of the log may be (64 KiB, a few hundred references) is refused before anything is
  sent (`PushError::TooLarge`), as the clone could not record its receipt. The receipt must
  hold the update byte for byte and be signed by the pinned key of the hub
  (`RecordEntry::check_receipt`, ADR-026); otherwise nothing moves in the clone
  (`PushError::Receipt`). That the number of the receipt grows from
  receipt to receipt is not checked yet.
- **The answers.** A refusal whose reference is `incomplete` uploads once more and sends the
  same update again, once; a second one is reported. `Stale` moves nothing and is reported
  with the state of each stale reference on the hub (`PushError::Stale`); a push does not
  repeat on its own, as the actor decides what to sign after a fetch. Every other refusal is
  reported with its typed reason (`PushError::Refused`). A failure of the carrier on the ref
  update, or an answer of success whose receipt cannot be read or checked, leaves it unknown
  whether the hub accepted (`PushError::outcome_unknown`); a fetch says it.
- **After the receipt.** Under the lock the configuration of the remote is read again, one
  entry `push` names the remote references and the receipt, and they move to the commit of the
  move with the hash of the receipt as their record entry (ADR-008, ADR-011). A failure there
  carries the receipt (`PushError::Unrecorded`): the hub moved, and a fetch brings the remote
  references along. The anchor of the new tip of the log follows as a request of its own
  (ADR-026); a failure there leaves the push standing and is named in its result.
- **The merge with a remote.** `merge_gate_remote` fetches, takes `T` from the remote
  reference of `main`, judges the pull request with the verdict of the local gate
  (`judge_main`) by the policy of `T`, the namespace policy that the fetch kept for this remote
  (ADR-027), and the statements of the clone, writes `M` with the single parent `T` without a
  move, and sends the move of `main` with the hash of the opening as its evidence through the
  steps of a push. Only after the receipt does one entry `push` move
  the local `main` and the remote reference of `main` to `M`, and then `pr-merge` is written.
  `Stale` starts the loop again with a new fetch and a new signature, at most `MAX_ATTEMPTS`
  times (`RemoteMergeError::Contended`); a refusal of the hub leaves `M` unnamed and nothing to
  take back. The local `main` moves only from the value that it had when the attempt began
  (`RemoteMerge::main_followed` says whether it did), also when another worktree has it checked
  out, as in the local gate, and one with commits that the hub does not hold is refused before
  anything is sent. A change that the hub holds already, after a call that stopped after its
  receipt or lost the answer, is recorded as merged without an update, and the local `main`
  follows the hub with an entry `gate-merge`. The clone judges by its own statements, so the opening,
  the approvals and the results must be on the hub as well; binding the statements of a clone
  to the ID of the repository of a hub belongs to the commands of a pull request with a remote
  (see the open items).

### The purge on a hub as built

Built in STEMMA-310: the statement `purge` in `stemma_core::protocol::statement` (`Purge`, type
tag `purge`), its rules in `accept_statement`, the purge path of `accept_ref_update`, the reason
`purge <verdict> <facts>` (`PurgeRefusal`), and the rule that statements about removed commits
no longer count.

- **Presented with the ref update.** The owner submits the purge statement with the request that
  submits a statement, and the hub holds it with its lines, so every reader of the repository
  sees it with its reason. The ref update then names its hash in the evidence line of
  `heads/main`. No request changes and no request is added (requirement 6); a held purge that
  no update names moves nothing, as it is bound to the old tip. When the statement is
  submitted, the hub asks for an active key, the authorizer for `purge` on `main`, a human owner
  by the register at the tip of `main` (`not-owner -`; the register gives the role of an owner to
  humans only), and
  `main` at the old tip (`head <commit>`).
- **The move.** A move of `main` whose evidence names a held purge statement goes past the gate;
  every other move of `main` after the first push goes through it, so a rewind without a held
  statement is refused by the gate (`gate parents -`). The authorizer is asked for `push`, as
  for every branch. Then, in this order:

  ```text
  not-owner -              the sender is no human owner by the register of T
  signer -                 the statement is signed by another identity than the update
  tips -                   the statement names another old or new tip than the move
  used -                   a record entry named the statement before
  unusable <text>          the register or the policy of the new tip cannot be used
  owner-missing -          the register of the new tip does not hold the sender as an owner
  tag <name>               a tag that stays after the update reaches a removed commit
  branch <name>            a branch other than `main` that stays after the update reaches one
  ```

  The removed commits are those that the old tip reaches and the new tip does not. A tag that
  the same update deletes (by `untag`) does not stay, and one that it sets does. A branch that
  the same update deletes does not stay, and one that it sets or moves stays at its new commit
  (`branch` came with STEMMA-384). The owners that
  a namespace demands stand in the register of the new tip as in every `M` (ADR-027). The entry
  names no policy of `T`, as the purge rests on none; in a namespace it names the commit of the
  namespace policy, whose owners were asked, as for every move of `main`. Its
  `fast-forward` line says `no` where the new tip is no descendant of the old one.
- **Statements about removed commits.** A held statement that lies before the entry of a purge
  and names a commit that reaches a commit which the new tip does not reach and the old tip
  reaches no longer counts (since STEMMA-384; before, only a statement that named such a commit
  itself): the fold of the gate, the rules of `accept_statement`, and the selection of a fetch
  (`statements_of_open_pulls`) leave it out. The removal of unreachable objects takes the old
  history from the store of the hub, so there a commit that the store no longer holds and that
  no branch and no tag reaches counts as removed as well; one that a reference reaches and the
  store lacks is damage, and so is a branch or a tag whose own commit is missing. The store of a
  clone may lack any commit, so `statements_of_open_pulls` counts an absent commit as kept; the
  selection of a fetch passes what the listed references reach instead, by the same rule as the
  hub (since STEMMA-386, "The purge from a clone"). Where that store fails, the fetch fails
  before its remote references or its log move (since STEMMA-405; before, it left out every
  statement that lies before a purge and names a commit, and reported success);
  `statements_of_open_pulls`, which has no way to report the error, still leaves them out.
  A clone can still hold the old or the new tip of a purge without a parent: a crash while a
  batch of objects is put in place, or a hub that sends a child before its parent, leaves it so,
  and the hub no longer serves the removed history. Where no listed reference reaches that tip,
  the walk cannot judge the purge, so the selection of a fetch voids every statement before it
  that names a commit which neither the new tip (as far as the walk reaches above the missing
  parent) nor the present tip of `main` reaches, and the fetch goes on (since STEMMA-413,
  decided by the author on 2026-12-19; before, every fetch of that clone failed and a resumed
  fetch failed again). The fold of the clone applies the same rule, and the guard of a clone
  that has not followed the purge ends its walks at the missing parent: a commit that reaches it
  counts as kept below the new history and as removed below the old history only. The follow
  cannot rewrite a commit without its parent and fails; a new clone is the way out. A missing
  parent below a tip that a listed reference reaches still fails the fetch, as the hub still
  holds that history. A hub keeps treating a missing parent as damage, as its store holds the
  whole history of its references. Rejected: counting a commit as kept where the walk of the
  old tip ends at the missing parent, which can count a statement that the hub voids, and
  keeping the failure, which leaves the clone no way out but a new clone.
  Since STEMMA-386 the history of the present tip of `main`, its last value in the record, counts as
  kept for every purge, on the hub and in a clone: no purge removed a commit that it reaches, as a
  rewritten commit has a new ID. Without it, a second purge that removed the new tip of the first
  left the kept history of the first empty once that tip was gone, and a statement about any commit
  of the kept history counted as removed. A statement that the hub accepted after the purge was
  judged by the new history and keeps counting. A pull request whose opening is left out is unknown,
  so its branch can be opened again, and its merge in the record is skipped.
- **The verdict is fixed when the hub accepts the purge** *(decided by the author on 2026-12-19,
  STEMMA-399)*. The walk needs the old history, and the removal of unreachable objects can take
  part of it and keep the rest: it keeps what a young object reaches (ADR-007). A young commit
  that no reference names and that forks at `F` below the old tip `O`, such as the head of a
  branch that the purge deleted, keeps `F` and its history, while `O` goes. The walk then finds
  no commit that the old tip reaches, and a statement about the young commit counts again until
  its grace period ends, whatever the order of the walk; the gate could accept the merge of a
  pull request that the purge voided and bring `F` back into `main`. Nor does the rule of the
  former tips refuse a branch that is set again on the young commit, which reaches `F` and no
  former tip. So the hub fixes what the purge removed once, under the lock of the accepting
  operation, with the lock open for the write and before it appends the entry, while the old
  history is complete. It writes into `purges/` of the bare repository (ADR-009) the file
  `<hash of the purge statement>.void`, the void statements by the rule above, judged with what
  the references reach before the moves as `live`, and the file `<hash>.removed`, the commits
  that the old tip reaches and the new tip does not; with the first purge that gets them, it
  writes `since`, the number of its entry. The two lists hold their members in their text form,
  sorted, each followed by a newline, and nothing for an empty set; `since` holds the number and
  a newline. Every later judgement on the hub, the fold of the gate and the rules of
  `accept_statement`, reads `.void` (which makes the fixing of an older purge, below, the one
  file that a statement may write), and the rule that the removed history does not come back
  refuses a branch or a tag that reaches a commit in `.removed` as it refuses one that reaches a
  former tip. The removal of unreachable objects needs the same lock, so it never runs between
  the files and the entry; an append that fails after the files are written leaves files that no
  entry names, and the next acceptance of the same statement writes them again. A purge before
  `since`, one that a hub accepted before the files existed, gets them on the first question that
  needs them while the store still holds its old tip, as the walk is complete then; after that
  it is walked, and the former tips alone stand for its removed commits. A file that cannot be
  read or written is a failure of the hub (`StatementError::VoidedIo`); a purge with such a
  failure writes no entry. A file that is not in the canonical form is damage
  (`StatementError::Voided`), and so is a missing file of a purge from `since` on, as this
  program writes both for every purge. The files are trusted over the walk, because the walk
  cannot be repeated once the old objects are gone: they cannot be rebuilt then, and a damaged
  one is restored from a backup of the bare repository; a lost `since` lets a lost file go
  unnoticed. What the references reach is walked only for a commit that the store lacks, so a
  judgement on a hub whose store holds every commit that it reads does not walk them. The
  selection of a fetch in a clone judges as before, by the listed references. Rejected: the void
  statements in the signed record or in a message of the protocol, which changes the protocol
  (see the selection of a fetch in "The purge from a clone"), and a documented window, as the
  window can undo a purge.
- **Registers that the purge removed.** The lines of a held statement and of a record entry
  name the register commit of their time, which may be a removed tip. On the hub such a commit
  is no damage: the actor of the identity is the identity alone, where the register at the tip
  no longer holds it, and an entry that moved `main` to a removed commit ends a key that no
  longer is active at the tip, as a register that is not known does.
- **The old objects** leave the store with the removal of unreachable objects (STEMMA-292),
  whose roots are the references alone. The `register` line of the entry of a purge names the
  old tip, so the removal keeps the commits and the register of the last entry only while one of
  its references is not at its new commit, as only the completion of a stopped update needs
  them (ADR-007).

What this slice found, and what "The purge from a clone" answers:

- A branch that reaches a removed commit keeps the old objects on the hub, as no rule asks for
  its deletion; only tags are asked for. Once the removal of unreachable objects
  has taken the old tip, a commit of the old history that such a branch keeps can no longer be
  told from a commit that the old tip never reached, so a statement about it counts again.
  Answered and built in STEMMA-384: the hub asks for such branches as for tags.
- No command signs a purge. The push of the core carries the hash of a statement as the evidence
  of a move (`PushTarget::evidence`, STEMMA-309), but no command submits a purge statement or names
  one. The entry `push` of a clone records a move of `main` that is no fast-forward like any other.
  Answered and built in STEMMA-389: `purge --remote`, whose entry `push` names the purge.
- A clone that fetches after a purge receives a `main` that is no descendant of its remote
  reference. The fetch moves the remote reference, as it checks no fast-forward, and says nothing
  of the purge; the local `main` still holds the old history. The statements of the clone about
  removed commits stay in its set and count in its local gate, which knows no purge. Answered
  and built in STEMMA-386: the fetch recognizes and records the purge, and the local fold leaves
  those statements out.

### The purge from a clone

Decided by the author on 2026-12-11 (STEMMA-378). The rules of the hub are built (STEMMA-384), and
so is the fetch that recognizes a purge with the local fold (STEMMA-386), the guard of the clone
(STEMMA-387), the local purge after a purge on the hub (STEMMA-388), the command
`purge --remote` (STEMMA-389, "The command as built" below), and `purge --follow` (STEMMA-390).
ADR-014 ("A purge reaches the hub first") holds what a local purge does with remote references
and statements.

- **The command** is `stemma purge BLOB --remote <name>`, with a reason and the key of the owner.
  Without `--apply` it shows the plan. With `--apply` the steps are: a fetch; the plan of the local
  purge, whose refusals (a local tag without `--move-tags`, a reference of another remote, an open
  conflict) end the command before anything is sent; the rewrite of `main` of the hub and of every
  reference of it that has to change, as new commits that nothing names yet; the upload; the purge
  statement; the ref update, which names the hash of the statement as the evidence of
  `heads/main`; after the receipt the entry `push` with the remote references; and then the local
  purge (ADR-014), unless a branch or a pull request holds it back (below). `Stale` ends the
  command and it does not repeat on its own, unlike a merge: the person agreed to a plan for
  another tip, and the statement is bound to it. Rejected: a local purge first and the hub after
  it, as the purge would have to remove the state that the update is signed against; and an option
  of `push`, which would leave the rewrite of the shared history to the person.
- **Branches are asked for as tags are.** The hub refuses a purge while a branch that stays after
  the update reaches a removed commit, with the new verdict `purge branch <name>`. The same update
  deletes the branch or moves it to a commit that reaches none. The command proposes the
  move to the rewritten version of the branch, so that the work on it stays. A tag knows no move on
  a hub, so the update deletes it, and a later one can set it again. This closes the gap of the
  statements that count again, up to the limit of the rule on former tips below.
  Rejected: a warning only, which leaves the secret on the hub and the local purge of every
  clone refused.
- **The purge moves the branch of another actor.** For a branch that reaches a removed commit, and
  only in the update of an accepted purge, the hub does not ask for the write ownership: the lease
  of another actor does not stop the owner. Otherwise an agent could hold up the removal of a
  secret for as long as its lease runs (60 minutes by default, 24 hours at most). Any other
  branch moves by its ordinary rule.
- **The command as built (STEMMA-389).** `Repository::purge_remote` takes the steps above in
  this order: the refusal of an agent, the authorizer for `purge`, the blob, the reason, the
  authorizer for `push` and `submit`, and the pinned key, all before the fetch; the fetch, which
  writes its entry; the plan, whose refusals end the command with the number of that entry
  (`Planned`); the rewritten commits into the store, and then the guard of a purge that the clone
  has not followed, which walks their history; the statement, signed; the upload; the submission;
  the ref update; the entry `push`; the anchor; the local purge. The upload comes before the
  submission, so the hub holds no statement whose new tip it lacks. A refusal of the statement
  (`Outcome::Refused`) ends the command with no reference of the hub and no local branch moved.
  An open pull request whose head the plan rewrites does not end it: the plan of the remote names
  it (`RemotePurge::open_pulls`), as decided above, and the local purge refuses it after the
  receipt unless the purge voided it. `main` of the hub must hold the blob (`NotOnMain`): a purge
  statement moves `main` only, and a branch or a tag that alone holds it is moved or deleted with
  `push`. The ref update moves `main` with the evidence, sets every other branch of the remote
  whose commit the plan rewrites to its rewritten commit, and deletes every such tag. The clone
  cannot tell the write owner of a branch of the hub, which only the record gives, so it does
  not judge the lease itself: a branch that the hub refuses with `leased` and that reaches no
  removed commit is left out, and the same update without it is sent once more, with the same
  statement, which no update has used yet. The result names each one with the holder and the
  end of the lease from the refusal. Any other refusal, and `Stale`, ends the command. After the
  receipt the entry `push` names the purge in the line `purge` (ADR-011), so the clone is
  guarded and folds as after a fetch until the local purge makes a stub of the entry. Then
  `apply_purge_with` runs; a left-out branch (`RemoteReference`) or an open pull request whose
  head it rewrites and that the purge did not void (`OpenPullRequest`) holds it back, which is
  part of the result and not an error of the core. The command line ends with exit code 3 then,
  which has precedence over 5 and 6 once the hub holds the purge, and `stemma purge BLOB
  --apply` finishes the purge of the clone once the branch is moved or the pull request is
  closed; a journal that the local purge left names `--resume` instead. Without `--apply`,
  `plan_remote_purge` plans by the remote references as they are and sends nothing; it marks
  each branch that holds the blob only in commits of its own, as its move depends on a lease
  that only the hub knows.
- **A branch that holds the blob only in commits of its own** reaches no removed commit, such as the
  branch that brought the secret to `main`, as a merge keeps one parent. The command takes it into
  the update if the ordinary rule allows the move, so if the owner is its write owner or its lease
  has ended. Otherwise it leaves the branch out, because its lease would refuse the whole update,
  and says that the secret stays on the hub in this branch, with the holder and the end of the
  lease. `main` is clean at once; the local purge follows when the branch is moved or deleted. An
  open pull request on such a branch is not void and does not stop the purge of the hub either:
  the command names it, and the local purge follows when a person has closed it. Rejected: an
  exemption from the lease here too, as the hub cannot check that the branch holds the blob, and
  an owner could move any branch in a purge.
- **A statement about a commit that reaches a removed commit is void**, on the hub and in a
  clone. The rule as built voids a statement that names a removed commit itself. An opening names
  the head of its branch, which `main` does not reach, so the pull request of a branch that forked
  from the removed history would stay open. Once the old objects are gone the hub counts such a
  head as removed already, so for these branches the new rule also makes the verdict the same
  before and after.
- **The removed history does not come back.** After a purge the hub refuses an update that
  sets a branch or a tag to a commit that reaches a former tip of `main` which the present `main`
  does not reach. Without this rule one push of a clone that has not followed would undo the purge.
  The former tips are the values of `main` in the record, so the hub gets no state of its own, and
  the rule holds also after the old objects are gone. The record names the tips of `main` and
  not the commits below them, so the hub also refuses a commit that reaches a commit that a purge
  removed, as it fixed them with the purge (STEMMA-399, see "The purge on a hub as built"): a
  branch that forked inside the removed history is recognized as well. Its limit: for a purge
  that a hub accepted before it fixed them, and whose old tip was gone when they were first
  asked for, the former tips alone count, and a branch that forked below them is not
  recognized. The rule knows commits and not the blob: a branch that holds the blob in commits
  of its own can bring it back.
- **Built on the hub (STEMMA-384).** The verdict `purge branch <name>` with the check of the
  branches after the tags (`PurgeRefusal::Branch`); the pass of the lease for a branch whose
  commit before the update reaches a removed commit, decided before the references are judged
  and taken back where the purge is refused, so such a branch then gets its ordinary verdict
  too; the voiding of a statement about a commit that reaches a removed commit, by a walk from
  that commit that stops at the history of the new tip and counts an absent commit as on the hub
  (removed where no reference reaches it) and as in a clone (kept); and the rule of the former
  tips with the reason `purged <commit>` (`RefusalReason::Purged`), which names the first former
  tip that the commit reaches. That rule walks the whole history of the present `main` once per
  update that sets a branch or a tag, and only where an entry moved `main` other than by a
  fast-forward. The write owner after a purge was decided by the author on 2026-12-11 (see the
  open items): an entry of a purge that moved a branch does not count for its write ownership,
  for a ref update and for an opening alike. The checked-in examples are
  `error-refused-purge-branch` and `error-refused-purged`.
- **A clone recognizes the purge in the fetch.** An entry of the record that moved `main` with a
  held purge statement as its evidence is a purge. The remote reference moves as today. The fetch
  reports the purge with its owner and its reason and records it in the entry `fetch` with the old
  and the new tip; this is a new line and so a new format version (ADR-009, ADR-011).
  The entry `push` of `purge --remote` records the same.
- **The fetch records a purge once** *(settled with the author on 2026-12-12, STEMMA-386)*. It
  names the purges that lie after the record entry of the remote reference `main` before the
  fetch, up to the record entry that the list names for `main`. A later fetch finds them before
  its remote reference, so the log never names the old tip a second time, and a local purge may
  replace the entry by a stub without the next fetch writing it again. A new clone, without that
  remote reference and without a statement in its log, held nothing of the old history and names
  none; a clone without the remote reference whose log places statements, such as one whose
  remote was removed and added again, names every purge. A restore of the entry moves
  the remote reference back, and the next fetch names the purge again. The tips of the line are
  no roots of a local purge (ADR-011), as a clone may never have held the old tip. Rejected:
  telling a recorded purge by the lines of the log, which a local purge replaces by a stub.
- **The clone is guarded until it has purged itself.** `merge`, `rebase`, `pr merge` and `push`
  refuse while they would bring removed commits along. A `rebase` of the old `main` onto the new one
  would replay the removed commits, and with them the secret. The way on is a local purge
  by a person, with the blob ID or with `stemma purge --follow <name>` (ADR-014). No fetch moves a
  local branch (ADR-008). Rejected: a fetch that rewrites the clone, which removes history that
  nobody asked to remove.
- **The guard as built (STEMMA-387).** Each of the four commands asks
  `Repository::refuse_unfollowed` for the commits that it would bring along, before it writes
  or sends anything: `merge` the tips of both branches unless the branch has the other one
  already, before the snapshot; `rebase` the tip and the target unless the branch has the target
  already, before the snapshot; `pr merge` the head
  of the pull request and the tip of `main` in the local gate, and with a hub, in each attempt
  after its fetch, the local `main` before the check that it lies below the tip of the hub (so
  the refusal names the purge, not `Diverged`) and the head before `M`; `push` the new commit of
  every reference that moves. A commit is refused if its history reaches a removed commit of a
  purge that an entry `fetch` recorded: one that the old history reaches and the new history
  does not, by the rule of the local fold. The old history is what the old tip and the old
  commit of the remote reference `main` of the same entry reach, so a clone that never held the
  old tip is guarded by the former tip that it held. The new history is what the new tip and the
  new commit of that remote reference reach; the remote references of today are left out, as
  another remote, or one not fetched since, may still name the old history. Unlike the fold, the
  walk counts a commit that the command names and the store lacks as kept, since absence proves
  nothing in a clone, while a missing parent of a held commit is damage; a purge whose old
  history the store no longer holds is skipped without a walk. The refusal is
  `UnfollowedError::Refused` inside the error of each command (`MergeBranchError`,
  `RebaseError`, `GateError`, `PushError`), exit code 1; it names the commit, the old and the
  new tip, the owner, and the way on, `stemma purge BLOB --apply` with the blob ID from the
  owner. After the local purge the branches name the rewritten commits and the entries `fetch`
  that named the old history are stubs, so all four commands work again. The guard also catches
  a branch that forked inside the old history below the old tip, which the rule of the former
  tips on the hub does not; like that rule, it knows commits and not the blob. It knows only the
  purges that a fetch recorded, so a `push` from a clone that has not fetched since the purge is
  judged by the hub alone.
- **The local fold leaves out** a statement about a removed commit, by the rule of the hub ("The
  purge on a hub as built"), with the recorded tips of the purge, also for the statements that
  were made in the clone. Built in STEMMA-386: a statement that an entry before the entry `fetch`
  of the purge places lies before it. The removed commits are those that the old tip reaches and
  the new tip does not; where the clone never held the old tip, the old commit of the remote
  reference `main` of the same entry, a former tip of `main`, reaches them. A commit that the
  store of the clone lacks counts as removed in the fold, as only a purge or damage takes a
  commit away that a placed statement names. So the local gate and the hub reach the same
  verdict about a pull request whose branch forked from the removed history: it is unknown.
- **The selection of a fetch judges an absent commit by the list** *(settled with the author on
  2026-12-12, STEMMA-386)*. Once every listed commit passed the check of the fetch, the store of
  the clone holds the whole history of the references of the hub, so the selection passes what
  they reach as `live`: a commit that the clone lacks and that no listed reference reaches counts
  as removed, as on the hub after the removal of unreachable objects. A clone that purged itself,
  or never held the old tip, does not get the void statements back. As long as the hub still
  holds the old objects it judges a statement about a commit that no reference reaches and that
  reaches no removed commit, such as the head of a deleted branch, by the commit itself, and the
  clone without that commit leaves it out: the clone is stricter until the removal. The hub keeps
  its own verdict through that grace period, as it fixed it with the purge (STEMMA-399, see "The
  purge on a hub as built"). Rejected: voiding every statement before a purge that names an
  absent commit without the list, which is coarser, and a list of void statements from the hub,
  which changes the protocol.

### A frozen repository

Decided in ADR-030 (decision 7) and built in STEMMA-360. An owner of a namespace freezes a
repository with a statement of the namespace (ADR-027). While it is frozen, the hub refuses
every ref update to it with `error refused` and the line `update frozen <reason>`, and every
statement with `error statement-refused` and the line `refused frozen <reason>`, both with 403.
The reason is the one of the freeze, one line without a control character
(`refusal::Refused::Frozen`, `held::StatementRefusal::Frozen`). The hub checks the freeze after
the right to read and before the register: a sender that may not read the repository learns
nothing of it, and a sender that may read it learns why nothing moves before the hub reads the
register. The freeze is data of the hub that the fold of the namespace yields
(`NamespaceState::repositories`); the accepting operations of this ADR take no part in it, so
the hub asks it before it calls them.

### The visibility of a repository as built

Decided in ADR-030 (decision 22) and built in STEMMA-364 on the side of the core and the client.
A human owner by the register at the tip of `main` sets the visibility of a repository with the
statement `visibility` (`VisibilityChange`, type tag `visibility`), submitted to the statements
endpoint of the repository and held in its list, which every reader sees.

- **The lines.** `visibility public|private` and `previous`, the hash of the last held visibility
  statement of the repository, or `-` for the first. `previous` binds the statement to one state,
  as `after` binds a statement of a namespace: an old statement replayed after a later one is
  refused. The statement names no commit, so no purge voids it.
- **The rule** in `accept_statement`, after the checks of every statement (the repository, the
  signature, an active key of the register at the tip of `main`, and the answer to a held text):
  the signer is a human owner (`not-owner -`); `previous` names the last visibility statement
  that the hub holds (`previous <that hash or ->`); the visibility is not the own one already
  (`unchanged -`); and a change to public is refused while the namespace has "private only"
  (`private-only -`), a change to private never. A change to public of a namespace repository
  (`AcceptContext::with_namespace_repository`) is refused before the lock, after the kind,
  whoever signs it (`namespace-repository -`, ADR-027, STEMMA-414). No authorizer is asked. The
  own visibility and "private only" are data of the hub, which passes them with
  `AcceptContext::with_visibility` (`CurrentVisibility`); a hub that passes none refuses the
  statement with `kind visibility`. The last held visibility statement is found by the accepting
  operation among the held statements, under the lock (`last_visibility`). The freeze is checked
  by the hub before, as for every statement ("A frozen repository").
- **The fetch.** The selection of a fetch brings every held visibility statement into the set of
  a clone; the fold of the evidence ignores it.
- **The client.** `Repository::submit_visibility` reads the statements of the hub, signs after
  the last visibility statement, submits, and checks the held answer against the keys of the hub;
  nothing is written into the clone. The command is `stemma remote visibility` (ADR-030,
  decision 23). The checked-in examples are `statement-visibility`,
  `error-statement-refused-previous`, `error-statement-refused-private-only`, and
  `error-statement-refused-namespace-repository`.

### A refusal names its reason, and only the evidence is shared

Everything that the register, the policy, the write ownership or the gate refuses is a 403 with
the full typed reason, per refused reference: the role, the holder of the lease and its expiry,
the computed level with the reason of an escalation, the approvals and checks counted and missing,
every statement that does not count with its reason, the bound, or that `M` is not the clean
merge. Nothing leaks: who gets a 403 may read and could compute all of it. The type belongs to
`stemma_core::protocol` and is the same as the local refusal.

A refusal is recorded in no shared format. Visible to all readers is what the verdict rests on:
the statements, the record and the repository, from which every clone recomputes why a pull
request cannot merge.

### The order of the hub

A statement stands in the order of the hub directly: it lies before a retirement or a revocation
if its lines name a smaller record number than the entry that moved `main` there. A statement
names no log, so evidence from a log with a contradicting anchor (ADR-026) still counts; only a
revocation on `main` takes the effect from the statements of a key.

## Consequences

- A process that writes a reference, a statement or a log entry past the core never reaches the
  hub without a key, and `main` moves from `T` to `M` only with the gate recomputed. Two states
  reach `main` without the gate: the first push into an empty repository, whose register must
  hold the key of the request as an owner (ADR-024), and the purge of a human owner. Points 2 and
  8 of the hand-over in ADR-003 are met.
- The formats of phase 4 get a portable form: the payload of an approval and the proof of a check
  become statements, the entries `pr-open`, `pr-approve` and `check` name a hash, and the fold of
  the gate reads from the statements. This is a new format version (ADR-009, ADR-011).
- The hub holds signed statements about a repository. It sees who opened, approved and checked
  what, and no log.
- A clone comes to the same verdict as the hub, except for what arrived since its fetch.
- One lock per repository serializes ref updates and statements. At hundreds of merges per day
  this is accepted.

## Open items

- [x] How clones follow a `main` that was purged on the hub, how a purge treats remote references
      in a clone, and what becomes of the statements of a clone about removed commits: decided in
      STEMMA-378 (see "The purge from a clone", and ADR-014, "A purge reaches the hub first"). Until
      it is built, a local purge makes stubs of the entries and leaves the set alone:
      the statement of a stub stays as a file that no entry names and counts for nothing
      (STEMMA-290). It names the IDs of removed commits, as the name of a purged blob does on
      the command line (ADR-011).
- [x] How the selection of a fetch leaves out the void statements in a clone that no longer holds,
      or never held, the old tip of a purge: an absent commit counts as kept there. Settled with
      the author on 2026-12-12 and built in STEMMA-386: what the listed references reach is
      `live` (see "The purge from a clone").
- [x] How a later fetch knows that the clone has followed. The entry that records the purge names
      the old tip, so the local purge makes a stub of it, and every fetch reads the record from
      number 1 on. Writing the old tip again would keep what the purge removes (ADR-014), and the
      recorded tip must be no root of the plan where the clone does not hold it. Settled with the
      author on 2026-12-12 and built in STEMMA-386: a fetch records only the purges after the
      record entry of the remote reference `main`, and the tips of the line are no roots. The
      guard has the same question for removed commits in a clone that never held the old tip;
      the former tips in the record can serve it (STEMMA-378). Built in STEMMA-387: the guard
      takes the old commit of the remote reference `main` of the entry `fetch`, as the fold does.
- [x] A branch that holds the blob only in commits of its own (found in the review of STEMMA-378).
      Decided by the author on 2026-12-11: the command takes it along if the ordinary rule allows
      the move, and otherwise leaves it out and names it (see "The purge from a clone").
- [ ] The verdict about a pull request whose branch held the blob only in commits of its own. When
      the purge moved the branch, its old head counts until the old objects are gone and as removed
      afterwards, so the verdict depends on when the hub removes them (STEMMA-378).
- [ ] Statements that a clone makes after it fetched the purge and before it purged itself, such as
      an opening on a branch that forked from the old `main`. They lie after the purge, so the rule
      does not void them, and the guard does not cover `pr open`, `pr approve` and `check record`.
      Such an opening would stop the local purge (STEMMA-378).
- [x] The guard ends with the entry `fetch` that recorded a purge, and a local purge makes a stub
      of that entry as soon as it rewrites the old tip or the old commit of the remote reference.
      A local purge of another blob than the one of the hub, or of one of two purges that the
      same fetch recorded, lifts the guard while the clone still holds removed commits
      (found in the review of STEMMA-387). The local purge after a purge on the hub (STEMMA-388)
      left it open, and `purge --follow` (STEMMA-390) narrowed it: it derived every blob of the
      recorded purges and purged them one after another, so a stop halfway left blobs that the
      guard no longer knew. Decided by the author on 2026-12-19 and built in STEMMA-407:
      `purge --follow` purges all derived blobs in one local purge, which takes every blob or,
      until its entry is written, none, and which `stemma purge --resume` finishes as a whole
      (ADR-014, "`purge --follow` as built"). The guard stands until the stubs of that purge are
      written; by then every pointer of the clone already names the new history, and the journal
      keeps every local writer out until `--resume` has deleted the old history. A purge by hand
      stays open in the next item.
- [ ] A local purge of another blob than the ones of the hub, or a person who purges one of the
      derived blobs by hand with `stemma purge BLOB --apply`, still makes a stub of the entry
      `fetch` and lifts the guard while the clone holds removed commits (split off from the item
      above in STEMMA-407). `purge --follow` is the way that keeps the guard.
- [ ] A pull request that only the clone closed, without submitting the closing. When the purge
      replaced the entry `fetch` of its opening, the next fetch names the opening after the closing,
      and the fold would read the pull request as open again (STEMMA-378).
- [x] Who the write owner of a branch is after a purge moved it. By the rule of the last record
      entry it would be the owner who purged, so the former write owner would wait for the end of
      that lease. Decided by the author on 2026-12-11 and built in STEMMA-384: the entry of a
      purge that moved the branch does not count, so the write owner stays the actor of the entry
      before it, with the lease from the time of that entry. A branch that the purge set and that
      had no commit before belongs to the owner who purged.
      The slice of the rule for branches decides it (STEMMA-378).
- [ ] The statements that the writers of a clone make name no repository of a hub
      (`repository -`), so they count locally only. Which remote gives a statement its ID, and
      whether a statement made before the first push is signed again, belongs to the slice that
      submits statements.
- [x] An opening counts in an enforcing clone only with a signature that the register accepts
      for its opener: the clone asks before it places the opening, so the fold stays one
      function without a register (STEMMA-290, ADR-011). A closing is placed whatever its
      signature, because it ends a pull request; one that the register does not accept is a
      stand-in, which may only make things stricter, so the gate keeps the reservation of the
      pull request it ended (ADR-011, ADR-019). `op verify` reports it, and a hub checks every
      statement when it is submitted.
- [x] The writers of a clone take the number of a pull request or the hash of its opening.
      Several openings that one fetch brought share the number of its entry (STEMMA-325); a
      writer refuses such a number with their hashes and takes the hash of one of them, and the
      entries `pr-close`, `pr-approve`, and `pr-merge` name the opening in the line `opening`
      since format 24, so the fold tells the openings of one fetch apart (STEMMA-331, ADR-011).
- [x] A local purge does not look at the commits that received statements name: the entry
      `fetch` names them by hash only (STEMMA-325). Decided in STEMMA-378: the plan reads them, and
      such an entry becomes a stub (ADR-014); built in STEMMA-388.
- [ ] How commands name a pull request for people (a prefix of the hash, a running number in the
      lines of the hub). It belongs to the command surface.
- [ ] A policy that names the writers of checks. Possible later without a break, because it only
      tightens.
- [ ] A list of refused attempts per namespace is not built (ADR-027).
- [ ] A run on a tip (`check record` without a base) that one clone submits to the hub does not
      reach another clone: after a fetch there, `check list` does not show it. The gate of that
      clone finds no verified tip and counts the whole history of `main` as unverified, so on a
      history longer than `max-unverified` (at most 1,000) every `pr merge` from it waits,
      although the hub holds the run. Found in STEMMA-323.
