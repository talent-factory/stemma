# ADR-024: Authentication towards a hub

**Status:** Implemented

Accepted for phase 5. Decided by the author on 2026-11-23 (STEMMA-271) and carried
into the ADRs by STEMMA-280. The three messages of the sign-in, its type of proof, the check of a
signed challenge against a register, and the step of the sign-in in `Transport` are built
(STEMMA-294, see "The sign-in as built"), and `stemma-remote` carries the token over HTTP
(STEMMA-301); the hub, its nonce, its token and its accounts belong to stemma-hub. The answer to a refused sign-in and the issue of a token
without the register were settled by the reading path of the hub (STEMMA-302), confirmed by the
author on 2026-11-30 and recorded by STEMMA-340 (see "A refused sign-in" and "The token is issued
without the register"). The answer to a blocked key, the error `key-blocked`, was added by
STEMMA-354 (see "A blocked key"). STEMMA-352 narrowed the limit on a web interface of the hub
to an interface that approves or changes anything in a repository or its settings, after the
author decided on 2026-11-30 (STEMMA-339) that a read-only web interface is left to stemma-hub
(see "An authentication at the hub never replaces a proof"). STEMMA-308 decided on 2026-11-30
that a key is bound to an account and removed from it through the device flow of the identity
provider, and STEMMA-341 built its messages, requests and commands on the side of the client
(ADR-030, decisions 15 to 18; see "Binding a key to an account"). STEMMA-367 added that the
commit of the first push holds a policy that can be used, and, in a namespace repository, a
namespace policy (see "The register at the tip of `main` on the hub counts").

## Context

Phase 4 proves an actor locally: the actor register in the repository binds an identity, human or
agent, to an Ed25519 key, and a proof is an SSHSIG signature over a typed payload, with no
sessions and no tokens (ADR-003, ADR-020). A hub must know who sends an HTTP request, for writing
and for reading a private repository, and it must not weaken what a verification without the hub
means.

## Decision

### The sender is a register entry and an account, bound by the key

- An account of the hub is a name with a set of Ed25519 public keys. It has no secret of its own.
- In a repository the sender is the register entry that holds the key of the request. The binding
  is the equality of the key, so there is no mapping table that only the hub holds.
- For everything that changes a repository the register alone counts. An account can grant nothing
  that the register does not grant; it is needed only above the repository: to create a
  repository, for a namespace, and to read without a register entry (ADR-027).
- The human behind an account is proven by an identity provider (OIDC; Tessera for the instance of
  Talent Factory, and the implementation is replaceable) at sign-in and when a key is bound to the
  account. The provider need not be reachable for a `fetch` or a `push`.

Rejected: the register entry alone (readers and the creation of a repository have no sender), and
an account with a credential of its own (a second secret per actor and a mapping that only the hub
knows).

### The register at the tip of `main` on the hub counts

- The register at the tip of `main` on the hub checks the sender of a `push`: not the register at
  the old value of the reference and never the one in the pushed commit. A revocation acts for all
  branches once it lies on the `main` of the hub, and a new member can push once the change of the
  register is merged there.
- The first `push` into an empty repository is made by the account that created it. The hub
  accepts it only if the pushed register holds the key of the request as an owner; after that the
  rule above applies.
- The commit of the first `push` also holds a `.stemma-policy` that can be used, as the gate
  reads it: the file is there and valid (STEMMA-367). Every later move of `main` goes through
  the gate, which refuses a tip without a policy, so a repository founded without one could
  never move `main` again; a pull request that adds the file would be refused for the same
  reason. The core refuses such a first push with the reason `bad-policy` of `main`, after the
  reasons of the register (`no-register`, `bad-register`, `not-owner`), so a sender that is no
  owner learns nothing about the policy. In a namespace repository the commit must also set a
  namespace that can be read (ADR-027, "The namespace policy as built"); the same reason carries
  what is missing.
- The hub accepts only enforcing repositories. Open mode stays a local state:
  `enforce --owner-key` comes before the first `push`, and a `push` that removes the register of
  `main` is refused, so the step has no way back on the hub either.
- A revocation has places that are independent of one another. A revocation in the register
  counts for the repository; the removal of a key from an account counts above the repository; a
  block of a key on the whole hub is an emergency measure of the operator that refuses requests,
  changes no register and voids no earlier signature.

### A signed challenge yields a short-lived token

1. The hub issues a nonce.
2. The key signs it once per command through `ssh-keygen -Y sign`, as locally. The signature is a
   new type of proof with a type tag of its own that binds the address of the hub as the client
   calls it, the nonce and the key, so it never counts as a log entry or an approval.
3. The hub answers with a token for the requests that follow.

The token is not a proof in the sense of the glossary. It never enters a repository, proves
nothing afterwards, lives only in the process of the command and is not written to disk. It says
only which key speaks. What the key may do, the hub checks on every request against the register
of `main`, so a revocation acts at once (see "The token is issued without the register").

- TLS is mandatory for every address that crosses a network (ADR-028).
- The hub derives the nonce from a secret of its own and keeps no session state. The lifetime of
  the token is short (minutes) and a setting of the hub. The clock of the hub occurs in no
  repository.
- A replayed challenge is refused without state, within a time window of seconds. The signature
  binds the address of the hub, so another hub cannot pass a challenge on. The binding stays with
  the address also now that the hub has a key (ADR-026).
- Reading and uploading objects can be repeated without harm, because objects are addressed by
  their hash. A ref update counts once by its own construction (ADR-025).

Rejected: a signature per request (its cost grows with the number of requests per command, and a
key with a passphrase or on a hardware token asks every time), and a token of the identity
provider for every request (a second credential per agent, a mapping from subject to account, a
stored token, and a hub that depends on the provider for every request).

### The sign-in as built

Built in STEMMA-294, in `stemma_core::protocol::sign_in`. The three messages are line-oriented
text by the rules of ADR-023:

```text
stemma-protocol 1                                   the challenge
hub <address of the hub>
nonce <32 to 128 lower-case hexadecimal digits>

stemma-protocol 1                                   the signed challenge
hub <address of the hub>
nonce <the nonce of the challenge>
key ssh-ed25519 <base64>
signature <SSHSIG signature on one line>

stemma-protocol 1                                   the token answer
token <token>
lifetime <seconds>
```

- **Challenge.** The hub names the address under which the client calls it, in the form of the
  ref update (ADR-025): the part of the address of a remote before the namespace, kept as it is
  and compared byte for byte. The nonce is 16 to 64 bytes of the hub. A client reads nothing from
  it.
- **Signed challenge.** The answer of the client repeats the address and the nonce, because the
  hub keeps no state between the two requests, and adds the public key and the signature. The
  lines from `hub` to `key` are the payload. The signature is a proof of the type `challenge`:
  the signed bytes begin with the header `stemma-proof`, `challenge`, `1` (ADR-020), so the
  signature verifies as no log entry, approval, sponsorship, ref update or record entry, and none
  of those verifies as a sign-in. The reader checks the signature for the key of the message, as
  the reader of a ref update does.
- **Token answer.** The token is what an `Authorization: Bearer` header carries (ADR-023): at
  least one letter, digit, `-`, `.`, `_`, `~`, `+` or `/`, then any number of `=`. Its content is
  the hub's. The lifetime is in seconds, from 1, and counts from the answer.

The rules that the core holds:

- **The client signs only for the address that it calls.** A client signs through
  `Challenge::answer`. It takes the address that the client calls and refuses a challenge that
  names another one before the signer is asked, so nothing is signed for it and a hardware token
  is not touched. The procedure of the sign-in (`stemma_core::transport::sign_in`) signs in no
  other way.
- **The hub checks the address and the nonce.** `SignedChallenge::check` refuses a
  challenge that was signed for another address than that of the hub, and one whose nonce the
  hub does not accept. The core cannot judge a nonce, because the hub alone knows its secret and
  its clock; the check therefore takes the judgement of the hub as an argument, so that it
  cannot be left out. The hub issues a token after `check` alone (see "The token is issued
  without the register"). `SignedChallenge::actor` is the check of the core for a caller that
  wants the identity behind a key at once: it asks a register after `check` and returns the
  identity whose entry holds the key as an active key; an unknown, a retired and a revoked key
  are refused alike, because none of them signs anything new. It judges the three in this
  order.
- **The token shows in no output.** The type of the token has no `Display` form, its `Debug`
  form does not show it, and no error of a reader quotes it. The core writes it to no file and to
  no log. The token answer is the one message that holds a secret; it is read by the transport,
  which keeps the token in memory and hands the caller the lifetime alone (ADR-022).

The address in the challenge is redundant to the address that the client calls. It is there so
that a client that reaches a hub under a name that the hub does not know as its own learns that
from a typed error before it signs, and not from a refusal without a reason.

### The token is issued without the register

Decided in STEMMA-340, from the reading path of the hub (STEMMA-302). The hub answers a signed
challenge that passes `check` with a token and asks no register and no account. The token says
only which key speaks; the rights of that key are checked on every request that carries it,
against the register at the tip of `main` and against the accounts and the namespace (ADR-027).
A revocation in the register therefore acts on the next request, not at the next sign-in.

- The sign-in lies below the path of the repository, and the hub answers it without looking
  whether the repository exists (ADR-023, "Mapping to HTTP", rule 1). A sign-in that asked the
  register would tell a key that a repository is there.
- What a key may do depends on the request: a public repository needs no right, a private one
  the register or a grant of the namespace, a write the register of `main`. A sign-in knows none
  of these, so a check there would be a second check and not the one that counts.
- A key that no register and no account knows gets a token as well. It gains no right by it:
  every request that needs one is refused, the reading of a private repository with the 404 of a
  missing one (ADR-023).

Rejected: a token only for a key that the register of the repository holds as active (the
sign-in would reveal the repository, and the check on every request is needed anyway, because a
key can be revoked while its token lives), and a token that carries the rights of the key (a
revocation would act only when the token runs out).

### A refused sign-in

Decided in STEMMA-340, from the reading path of the hub (STEMMA-302). A signed challenge that
cannot be read is answered with 400 and the error `malformed`, like every message that cannot be
read (ADR-023). The signature is checked when the message is read (`SignedChallenge::parse`),
so a signature that another key made or that does not verify is a message that cannot be read
as well, and its reason says so. A signed challenge that `check` refuses, because it was signed
for another address or its nonce does not count, is answered with 401 and
`WWW-Authenticate: Bearer`, and without a body.
The protocol has no error kind for a refused sign-in.

- Because the token is issued without the register, `check` names the only two refusals of the
  protocol, and neither needs a reason for the sender. A block of a key on the whole hub is a
  measure of the operator, not a refusal of `check`; it is answered with an error kind of its
  own (see "A blocked key"). The client refuses a challenge for another address
  before it signs (`Challenge::answer`), so the hub sees one only from a client that does not
  keep that rule, or from a challenge that was passed on. A nonce that does not count has
  expired or was not issued by the hub, and the remedy is the same in both cases: a new sign-in.
- The 401 answers the request `token`, and the client knows which request it sent. It learns
  from the status that the sign-in was refused, and a typed error would tell it nothing that it
  could act on.
- An error kind is part of protocol 1 and of every hub that speaks it; one that changes no
  action of the client is not worth that.
- Rule 3 of ADR-023 lets the client decide by the error message, and it takes a response
  without one for a transport error with its status. The empty 401 is such a response, and it
  is enough here because the request `token` has one failure that the client acts on. A 404
  is different: it answers a missing repository, a `want` that no reference reaches and a
  renamed repository, which call for different actions, so its body is needed. Over a
  transport without HTTP, a refused sign-in is a failure of the step of the sign-in
  (`Refusal::Failed`), which says the same.

Rejected: an error kind `sign-in-refused`, with or without the reason (the reason helps no
honest client, and it tells a dishonest one whether its address or its nonce failed).

### A blocked key

Decided in STEMMA-354, from the report of the hub (STEMMA-306). A request whose key the operator
blocked on the whole hub is answered with 403 and the error `key-blocked`, which has no further
line (ADR-023). It answers the request `token` of a signed challenge that the hub could read and
`check` accepted, and every request with a token whose key is blocked meanwhile.

- The client acts on it differently than on a 401: a new sign-in with the same key fails again,
  and only the operator lifts the block. Without a kind, the 403 without a body would be a
  transport error that names no reason, and the client could not tell a block from a refusal
  of the register. That is the action that an error kind must change (see "A refused sign-in").
- It reveals no more than the block that the key already meets. The hub sends it only to a
  sender that proved the key, by the signature of the challenge or by a token that such a
  signature earned, so only the holder of the key learns that it is blocked. It carries neither
  the reason nor the time of the block, and it does not depend on the repository of the
  request: the hub answers it before it looks at the repository, so the body says nothing
  about whether a repository exists, and rule 2 of ADR-023 holds.
- The block stays what it was: a measure of the operator that refuses requests, changes no
  register and voids no earlier signature.

Rejected: a 401 (the client would sign in again and meet the same block), a 403 without a body
(the client could not name the reason, against rule 3 of ADR-023), and a line with the reason of
the block (it is a matter between the operator and the holder of the key, and would make the
error a channel of the operator inside protocol 1).

### Binding a key to an account

A key is bound to an account of the hub, and removed from it, through the OAuth 2.0 Device
Authorization Grant (RFC 8628) that the hub runs as a confidential OIDC client of its identity
provider (STEMMA-308). The messages, the paths and the reasons of a refusal are those of ADR-030
(decisions 15 to 18); the hub defines no protocol (ADR-022).

- **Bind.** The client signs in with the key as for every request, which proves that it holds
  the key, and sends the start of a binding with the token to `POST <hub>/api/account/bind`. The
  key to bind is the key of the token. The hub starts the device authorization at its provider
  and answers with the verification URI, the user code, the interval, the expiry, and a handle of
  its own. The client shows the URI and the code and polls with the handle until the hub has the
  ID token of the provider, has checked its claims, and has bound the key. The first binding of a
  subject of the provider names the account (the rule of names of ADR-027); a later one may omit
  the name and must not name another.
- **Remove.** The start of a removal names the key and carries no token, so that a lost key can
  be removed. The provider proves the human, and the hub removes the key from the account of
  that subject; a key in the account of another subject, or in none, is `not-bound`.
- The client never sees or stores a token of the provider, and the device code never leaves the
  hub: the client holds the handle alone. A key belongs to at most one account on a hub.
- A blocked key (see "A blocked key") is refused before a binding and may still be removed.

Rejected: a browser flow with a redirect to the client (a command line has no address to redirect
to), and a client that speaks to the provider itself (the client would hold a token of the
provider, and every client would need the configuration of the provider of each hub).

### An agent has no account

An agent is a register entry only. It acts in every repository whose register names it and
nowhere else; it creates no repository and manages no namespace. The sponsor stays bound in one
place, the co-signature, and the identity provider holds no technical users for agents.

An agent in CI uses the key of its register entry, loaded into an `ssh-agent` as a secret of the
CI. The protection is the revocation in the register and the role of the agent, which is never
owner. A time-limited delegation by the sponsor for a key that the run creates is deliberately not
built: it needs a clock in a proof and a chain behind the sponsor. The hub issues no keys.

### Reading is per repository and private by default

- A public repository is read without a challenge, a private one only with a token. Writing is
  always authenticated.
- A private repository is read by whoever stands in the register of `main` with an active key,
  human or agent, and by the accounts that the namespace grants reading (ADR-027). An agent has no
  account, so it reads only where the register names it. The one exception is the namespace
  repository: the keys that are active in the register of another repository of the namespace
  read it as well, and before that repository has a `main` the key of its creator while its
  account may create repositories (ADR-027, "Accounts, grants and reading").
- A private repository answers a sender without the right to read like a missing one (ADR-023).
- The visibility is a setting of the repository on the hub, changed only by an owner according to
  the register of `main`. It does not stand in `.stemma-policy`, because the core cannot enforce
  reading locally.
- A change of the visibility is a signed statement `visibility` of a human owner by the register
  at the tip of `main` (ADR-025, ADR-030, decision 22). A namespace cannot make a repository
  public; "private only" only restricts (ADR-027).
- The right to read is checked at the start of each request, and a response that is already
  streaming when the visibility changes finishes. The next request of a sender without the right
  gets 401 without a token and 404 with `not-readable` with one, as for a missing repository,
  with no hint of the change. Readers with a right (the register of `main`, a grant `read`, the
  owners of the namespace) go on, and their tokens stay valid. The protocol does not change for
  it (ADR-030, decision 22).

Rejected: reading that is always authenticated (no public project or course material on the hub),
and everything readable anonymously.

### An authentication at the hub never replaces a proof

Token and signed challenge are transport and leave no trace in a repository. `op verify` comes to
the same result with and without the hub, and a hub that is taken over can forge no approval and
no log entry. The hub checks the same proofs again with the operation of the core (ADR-025) and
accepts nothing only because the sender is authenticated.

The hub adds:

- the evidence of which key sends a request;
- accounts above the repository, a name and keys, whose humans the identity provider proves;
- the control of reading: visibility and the readers of a private repository;
- refusal in addition to the local enforcement. It may refuse more than the register and never
  allow more.

In the repository stay:

- the register as the only trust anchor for who may change what;
- every proof (log entry, approval, co-signature), made with the key of the actor;
- the revocation of a key.

The hub never writes an identity into a register, never assigns a key to an actor that the
register does not name, never signs on behalf of an actor, and never accepts a proof that
`op verify` would refuse without the hub. A web interface of the hub can show but not approve,
unless the signature is made on the machine of the actor. Phase 5 builds no web interface that
approves or changes anything in a repository or in its settings on the hub, such as its
visibility or its readers. Whether the hub shows a repository in a read-only web interface is
left to stemma-hub. Such an interface changes neither the protocol nor the rule above, and it
shows a private repository only to the readers that "Reading is per repository and private by
default" names. The key of the hub (ADR-026) signs the statements of the hub only and never
speaks for an actor.

Rejected: a hub that vouches for a signed-in account with a key of its own, for all levels or for
the low ones only.

## Consequences

- An actor has one secret, its key, for the repository and for the hub.
- A hub that is taken over can forge no approval and no log entry, and it cannot make a change
  count that the register does not cover.
- A key in a file or in an `ssh-agent` is the actor for every process of the operating system
  user; the token adds nothing to that and takes nothing from it. The limits are named in ADR-003.
- A human with a hardware token key touches it once per signature, and so once per sign-in
  (ADR-020).

## Open items

- [x] The kind of error message that answers a refused sign-in: a signed challenge for another
      address, a nonce that the hub does not accept, or a key that the register and the accounts
      do not know. The core refuses with a typed error (`Refused`); the message on the wire
      comes with the slice that builds the answering side of a hub, and it decides whether the
      three cases are told apart to the sender.
      Decided in STEMMA-340: none. A refused sign-in is 401 without a body, and a key that the
      register does not know is no refusal of the sign-in; see "A refused sign-in" and "The
      token is issued without the register".
- [x] The command line reports a 401 that answers the sign-in itself with the advice to add
      the remote with `--sign-in` and to pass `--key`, although that remote already signs in
      with a key. It should say that the hub refused the sign-in and that a new one can
      succeed.
      Decided in STEMMA-354: the core tells the two requests apart (`SignInError::Transport`
      for the request for a challenge, `SignInError::Token` for the signed challenge). A 401
      to the signed challenge says that the hub refused the sign-in and that a new one can
      succeed, with code 6, the code of a later call that can succeed. A 401 to a command that
      holds a token says that the hub no longer accepts the token and that a new call signs in
      again, also code 6. A 401 to the request for a challenge, which carries no key and which
      no hub of protocol 1 answers so, is code 1 and says that no key was sent. Only a 401 to a
      command without a sign-in keeps the advice to add the remote with `--sign-in`.
- [ ] The bound of a client for the answers of a sign-in is 64 KiB for the challenge and for an
      error (`MAX_SIGN_IN_MESSAGE`). The token answer is read by the transport, and the slice
      of the HTTP transport sets its bound.
- [ ] The token is not wiped from memory when the transport is dropped. It lives for minutes,
      and a process that reads the memory of the command reads the key file as well (ADR-003).
- [x] The steps by which an account is created and a key is bound through the identity provider.
      It belongs to stemma-hub.
      Decided in STEMMA-308 and built on the side of the client in STEMMA-341: the device flow
      of RFC 8628, which the hub runs; see "Binding a key to an account" and ADR-030 (decisions
      15 to 18). The first binding of a subject creates its account. The connection of the
      endpoints to the provider belongs to stemma-hub.
