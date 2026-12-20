# ADR-030: Requests above the repository

**Status:** Implemented

Accepted for phase 5. Decided by the author on 2026-12-05 in the review of STEMMA-360
(the requests of a namespace) and STEMMA-341 (the accounts of a hub), which were cut into a
shared slice and two slices on top of it (decision 19). The shared slice is built (STEMMA-363):
the two prefixes of the path space, the trait `SignIn` with the sign-in below every prefix, the traits `HubTransport`
and `NamespaceTransport` without further methods, the roles of the in-memory transport and of
`HttpTransport`, and the frame of the two error families without reasons (see "As built"). The
requests and the reasons of an account (decisions 15 to 18) are built on the side of the client
(STEMMA-341), and so are those of a namespace (decisions 6 to 14, STEMMA-360) with their
commands (STEMMA-322). Decisions 20 to 23, the release of an old name and the visibility of a
repository, were decided by the author on 2026-12-06 and are built on the side of the client
(STEMMA-364).

## Context

The protocol of ADR-023 speaks to one repository: every endpoint lies below
`<hub>/<namespace>/<repository>`, and the sign-in lies there too, so that a client knows one
address. Phase 5 needs requests that name no repository. ADR-027 names the requests of a
namespace (reserving a namespace, creating a repository, submitting and reading the statements of
a namespace, the list of its repositories and of its owner overrides) and reserves the name `api`
for them, and ADR-024 binds a key to an account of the hub through the device flow of RFC 8628.
ADR-023 leaves the methods and the paths of these requests to the slices that build them, and the
hub may not define protocol (ADR-022). So the two slices need one path space, one way to sign in,
one form of their errors, and one shape of the traits of the core before either can be built.

ADR-022 left open how the other side learns which key speaks: the in-memory transport kept the
token and handed it to no side, because no request of the repository needed a sender.

## Decision

### The path space

1. **Two prefixes.** Requests to the hub as a whole lie below `<hub>/api/`, and requests to one
   namespace below `<hub>/<namespace>/api/`. The paths of a repository stay
   `<hub>/<namespace>/<repository>/...` (ADR-023). `api` is a reserved name for namespaces and
   repositories alike (ADR-027), so no namespace is called `api` and no repository is called
   `api`, and the three spaces do not collide.
2. **Names in the path, IDs in the signed body.** A path names a namespace or a repository by its
   name only. An ID stands only in the signed body of a request. The hub checks that the IDs of
   the body match the names of the path, and a mismatch is a typed error of the family of the
   request.
3. **The sign-in below each prefix.** `POST .../api/challenge` and `POST .../api/token` carry the
   messages of ADR-024 unchanged. The `hub` line of the challenge is `<hub>`, the address under
   which the client calls the hub, for every prefix alike. The hub answers both requests without
   looking whether the namespace exists, as it does below a repository (ADR-023, rule 1).
4. **Methods.** A read without parameters is a `GET` without a body. Everything else is a `POST`
   whose body is a message of the core. There is no query, no `PUT`, and no `DELETE`.

| Request | Meaning | Decision |
|---|---|---|
| `POST <hub>/api/challenge`, `POST <hub>/api/token` | The sign-in for the requests of the hub | 3 |
| `POST <hub>/<ns>/api/challenge`, `POST <hub>/<ns>/api/token` | The sign-in for the requests of a namespace | 3 |
| `POST <hub>/api/namespaces` | The reservation of a namespace | 10 |
| `POST <hub>/<ns>/api/statements` | Submitting a statement of the namespace, a release among them | 10, 20 |
| `GET <hub>/<ns>/api/statements` | The whole list of the statements, to owners only | 10 |
| `POST <hub>/<ns>/api/repositories` | Creating a repository | 8 |
| `GET <hub>/<ns>/api/repositories` | The readable repositories of the namespace | 11 |
| `GET <hub>/<ns>/api/overrides` | The owner overrides of readable repositories | 12 |
| `POST <hub>/api/account/bind` | Starting to bind the key of the token to an account | 15 |
| `POST <hub>/api/account/remove-key` | Starting to remove a key from its account | 15 |
| `POST <hub>/api/account/poll` | Asking for the state of a binding or a removal | 15 |

Rejected: the sign-in only below a repository (a client that creates its first repository or
reserves a namespace has no repository to sign in below), a sign-in at the root of the hub alone
(the reason of ADR-023 against it stays: below a proxy with a path prefix the client would have
to find the root, while every prefix here is the address that the client calls, extended by
names it knows), IDs in the path (the client would have to know them before it asks, and two
spellings of one request would exist), and a query (the client would write a second form of a
value beside the message, as ADR-023 rejects for the range).

### The error families

5. **Two families.** A request of a namespace that the hub refuses is answered with
   `error namespace-refused`, and one of an account with `error account-refused`. Each carries one
   line `refused <reason> <facts>`: the word of the reason, a space, and its facts, `-` for none.
   The status is 403 unless a reason names another. Errors that cut across the requests keep
   their own kinds: `malformed`, `unsupported-version`, `not-readable`, `key-blocked`,
   `too-large`, and a 401 without a body.

```text
stemma-protocol 1                     stemma-protocol 1
error namespace-refused               error account-refused
refused <reason> <facts>              refused <reason> <facts>
```

Rejected: one kind per reason (dozens of kinds with the same line and the same action of the
client), and one family for both (the reasons of an account and of a namespace share nothing,
and a client of one would have to know the reasons of the other).

### The requests of a namespace

6. **Reasons of `namespace-refused` for the statements of an owner:** `hub <called>`,
   `namespace <id>`, `kind <kind>` (in place of the reasons `Reservation` and `Account` of the
   fold), `stale <last>`, `redundant -`, `deleted <repository ID>`, `name-taken <name>`,
   `not-owner <commit>`, `no-main -`, and `unknown-repository <id>`. `not-owner` is checked
   before anything that would reveal a repository or a name.
7. **Frozen.** A ref update to a frozen repository is refused with the new reason
   `update frozen <reason>` in `error refused`, and a statement with `frozen <reason>` in
   `statement-refused`, both with 403. The hub checks it after the right to read and before the
   register.
8. **Creating a repository.** `POST <hub>/<ns>/api/repositories` carries a token and no
   signature. The body is `name <repository>` and `visibility public|private`, and the answer is
   `repository <ID>` with 200. An owner of the namespace and an account with the right `create`
   may create one. The refusals are `not-creator -`, `name-taken`, `private-only -`, and
   `count repositories <limit>`. An invalid or reserved name is `malformed` with 400. A repetition
   by the same account with the same visibility, before the repository has a `main`, answers the
   same ID.
9. **A namespace is hidden like a private repository.** A sender that is no owner, has no grant,
   and may read no repository of the namespace gets 401 without a token and 404 with
   `not-readable` with one, the same answer as for a namespace that is missing or has lapsed. The
   reasons of `namespace-refused` come only after that check. `name-taken` at a reservation
   reveals names to the creators that the hub lists, and that is accepted.
10. **Statements.** A statement is submitted with `POST <hub>/<ns>/api/statements`, and the
    answer is the statement as the hub holds it; a repetition returns the held one. The
    reservation goes to `POST <hub>/api/namespaces`, because the namespace has no name on the
    hub before it. `GET <hub>/<ns>/api/statements` returns the whole list, without a range, to
    owners only; others get `not-owner`.
11. **The list of repositories.** `GET <hub>/<ns>/api/repositories` returns lines
    `repository <name> <ID> public|private`, sorted by name, each followed directly by
    `frozen <reason>` when the repository is frozen. It lists the repositories that the sender
    may read, without deleted ones, without old names, and without the namespace repository. An
    empty list is valid. The strict reader refuses a wrong order, a repetition, and a `frozen`
    line that follows no repository.
12. **The list of owner overrides.** `GET <hub>/<ns>/api/overrides` returns the held statements
    of the kind owner-override one after another, with no new format, sorted by repository ID
    and then by number, for readable repositories only. The list stays empty until the hub
    accepts overrides.
13. **Reservations and counts.** A reservation is refused with 403 and the reasons `kind`, `hub`,
    `account <name>` (one reason for a missing account and an inactive key), `not-creator -`,
    `window <hub time in seconds>`, `lapsed -` (decision 21), `name-taken`, and
    `count namespaces <limit>`. `key-blocked` comes first. A count in general is
    `count repositories|namespaces <limit>` with 403. The bytes of a namespace are a new bound
    `namespace` of `too-large` with 413, sent only after the right to write is checked (ADR-023).
14. **A renamed namespace.** The old name answers the requests of the namespace with a new kind
    `namespace-renamed` and the line `name <namespace>`, with 404, and only to a sender who sees
    the namespace. The paths of a repository below the old name answer with the existing
    `renamed` and the whole new path.

### The requests of an account

15. **Paths.** `POST <hub>/api/account/bind` carries a token, and the key to bind is the key of
    the token. `POST <hub>/api/account/remove-key` carries no token, so that a lost key can be
    removed. `POST <hub>/api/account/poll` carries no token and the handle alone. The hub issues
    an opaque handle by the character rule of the token and maps it in memory to the device code,
    the key, the name, and the expiry. The device code never leaves the hub. The handle has no
    `Display` and no `Debug` output. A restart of the hub loses the open bindings.
16. **Messages.** The start of a binding is `name <account>|-`, and the start of a removal is
    `key ssh-ed25519 <base64>`. The answer to a start has the lines `uri`, `code`, `interval`,
    `expires`, and `handle`. A poll is `handle <h>`, and its answer is `pending <seconds>` (the
    hub absorbs a `slow_down` of the provider), `bound <account>`, or `removed <account>`. The
    URI is an absolute `https` address (`http` towards a loopback address for tests) of visible
    ASCII, at most 2048 bytes. The code is visible ASCII of 1 to 64 bytes. The numbers start
    from 1. There is no `verification_uri_complete`.
17. **Reasons of `account-refused` (403):** `name-missing -`, `name-taken <name>`,
    `name-differs <own account>`, `key-elsewhere -` (binding only), `not-bound -` (removal; it
    covers a foreign account and no account), `expired -` (also an unknown handle), `denied -`,
    and `no-provider -`; `provider -` travels with 502. A reason that depends on the subject of
    the provider comes at the poll; `no-provider` and `provider` may come at the start. An
    invalid name is `malformed` with 400. `key-blocked` comes first on a binding, and a blocked
    key may still be removed. Binding a key that is already active in the own account answers
    `bound`.
18. **Commands.** `stemma account bind <hub> --key <key> [--name <name>]` and
    `stemma account remove-key <hub> <key>` (a file or an OpenSSH line, not signed). They print
    the URI and the code on standard error, poll at the interval, and end with `bound` or
    `removed`. Ctrl-C aborts without effect. The JSON output follows ADR-018. The exit code is 0
    on success, 1 on a refusal (also `expired` and `denied`), and 6 on `provider` or 503. No
    configuration is written.

### The release of an old name and the visibility of a repository

20. **The release of an old name.** An owner of the namespace releases an earlier name with a new
    statement of the namespace, `name-release`, a type of proof of its own. It names exactly one
    name: `name <old name>` for an old name of the namespace, and `repository <ID>` with
    `name <old name>` for one of a repository. It carries `after <n>`, goes through the fold, and
    is submitted with `POST <hub>/<ns>/api/statements`; there is no new request and no new path.
    From the held statement on, the answers `renamed` and `namespace-renamed` for the old name
    end, and the old name answers as a missing repository or namespace: 401 without a token, 404
    with `not-readable` with one. The name is free at once, without a waiting time: in its
    namespace for a creation and a rename, and on the hub for a reservation by every account that
    the hub lists as a creator. A takeover is covered by the repository ID that a remote pins (a
    clone refuses a list of another ID) and by the ref updates, which bind the ID.
    Only an earlier name can be released, never the current one (the name of the reservation or
    at creation, or of an earlier rename). The new reason `not-old-name <name>` refuses the
    current name and a name that was never one of the namespace or the repository; `redundant -`
    a name released already; `deleted <ID>` a deleted repository, whose names stay taken until
    the grace period ends. `not-owner` comes first. The fold checks what it knows: the name of a
    repository at its creation is data of the hub, so the fold lets a name of a repository that
    it does not know pass, and the hub refuses it with `not-old-name` (necessary, not
    sufficient). The fold removes a released name from the taken names and keeps it as released
    for the namespace or the repository, so that the hub and `namespace show` see it; a later
    rename of the same namespace or repository that gives the name again takes it off that list.
21. **The replay of a reservation whose namespace lapsed.** The new reason `lapsed -` (403)
    refuses a reservation whose hash the hub holds while its namespace lapsed. The hub checks it
    right after `window`. While the namespace exists, renamed and with its old name released as
    well, a repetition within the window still answers the held reservation (decision 10).
22. **The visibility of a repository.** A human owner by the register at the tip of `main` (no
    agent) sets it with a new statement of the repository (ADR-025), `visibility`, with the lines
    `visibility public|private` and `previous <hash>|-`. It is submitted to the existing
    statements endpoint of the repository and held in its list, which every reader sees. It
    applies to a repository outside a namespace as well. `previous` names the hash of the last
    held visibility statement of the repository, `-` for the first, so that an old statement
    cannot be replayed after a later one. The new reasons of `statement-refused` are
    `previous <hash>|-` (with the current last one), `unchanged -` (the repository has that
    visibility already; the visibility at creation is data of the hub), and `private-only -`
    (403): a change to public is refused while the namespace has "private only", and a change to
    private is always allowed. A repository without `main` is refused with `no-main`, a frozen
    one with `frozen <reason>`, and a key that the register does not hold with `key`. A
    repetition of the same text answers the held statement. The namespace repository is never
    public: a change to public of it is refused, whoever signs it (ADR-027, 2026-12-16,
    STEMMA-410). The client refuses it before it sends anything, and the hub refuses it with the
    reason `namespace-repository -` (403, STEMMA-414). The hub checks it with the form of the
    statement, after `kind` and before the register, so before `no-main`, `key`, `not-owner`,
    `previous`, `unchanged`, and `private-only`, and also for a repetition of a text that a hub
    of before held. A change to private of the namespace repository is judged as for any other
    repository.
    The namespace keeps only "private only" and cannot make a repository public (ADR-027,
    ADR-024). When "private only" is lifted, a repository whose own visibility is public is public
    again. The list of repositories (decision 11) names the own visibility, and its format does not
    change; `namespace list` shows that a public repository acts as private under "private only".
    The right to read is checked at the start of each request, and a response that is already
    streaming finishes. The next request of a sender without the right gets 401 or 404
    `not-readable`, as for a missing repository, with no hint of the change. Readers with a right
    (the register, a grant `read`, the owners of the namespace) go on, and tokens stay valid.
    This needs no change of the protocol; ADR-024 records it.
23. **Commands.** `stemma namespace release <hub> <namespace> <old-name> [--repository <current
    name>] --key KEY [--ca-file F] [--json]` releases an old name of the namespace, or with
    `--repository` one of that repository, whose ID comes from the list of repositories; it is an
    act of an owner like the others (`act_on_namespace`) and has their exit codes: 0 on success;
    1 for a refusal, a hidden or renamed namespace, and a repository name that the list does not
    name; 2 for a usage error, an invalid name among them; 6 for `stale`, 503, 429, 502, and a
    refused sign-in. `stemma remote visibility <remote> public|private --key KEY [--json]` runs in
    a clone: it signs in to the repository of the remote, reads its statements, takes the last
    visibility statement as `previous`, signs, and submits, and it checks the held answer against
    the pinned key of the hub and the repository ID. The held statement reaches the clone with the
    next fetch, and nothing else is written. Its exit codes: 0 on success; 1 for a refusal
    (`namespace-repository`, `private-only`, `unchanged`, `not-owner`, `key`, `no-main`,
    `frozen`, `previous -`), a renamed repository, a statement that cannot be signed, and a hub
    that cannot be reached; 2 for a usage error; 5 for damage of the configuration of the
    remote; 6 for `previous <hash>`, 503, 429, 502, and a refused sign-in. Neither command writes
    a configuration.

Rejected: a request or a path of its own for the release (the statements endpoint of the
namespace carries every act of an owner, and the fold judges it with the others), a waiting time
before a released name is free (the pinned repository ID and the ref updates already refuse a
repository that took over the name), a visibility that the namespace sets (the namespace would
make repositories public that their owners keep private; it keeps "private only", which only
restricts), and a visibility statement without `previous` (an old statement could be submitted
again after a later one and turn the visibility back).

### The traits of the core

19. **One trait per role, and the sign-in as a trait of its own.** Beside `Transport`, which
    speaks to a repository, stand `HubTransport` and `NamespaceTransport`. The two requests of
    the sign-in, `challenge` and `answer_challenge`, form the trait `SignIn`, which all three
    extend, and `transport::sign_in` takes any of them, so that the rule "sign only for the
    called address" stands in one place. The in-memory transport plays every role, with a side
    for each (`OtherSide`, `HubSide`, `NamespaceSide`); a side of a hub or a namespace receives
    the key that signed in as `Option<&PublicKey>`, never the token. `HttpTransport` is opened
    for one of the three roles.

The cut: the shared slice first (this ADR, `SignIn`, the empty traits, the prefixes over HTTP,
the frame of the error families, the path space in chapter 8), then the slices of a namespace
and of an account in parallel. The documents that the two slices amend are ADR-023 (mapping,
error kinds, the status table with 502), ADR-025 (frozen), ADR-027 (endpoints), ADR-024 (the
flow of an account), and ADR-022 (the traits).

Rejected for the traits: more methods on `Transport` (a transport to a repository would carry
requests that have no repository, and a caller could send them to the path of one), a
`MemoryTransport` that hands the token to its side (the side would learn a secret that a hub
over HTTP reads only to find the key, and the in-memory hub would differ from the real one), and
a separate sign-in procedure per role (the rule of the address would stand three times).

## As built

The shared slice (STEMMA-363):

- `stemma_core::transport::SignIn` holds `challenge` and `answer_challenge`, and `Transport`,
  `HubTransport`, and `NamespaceTransport` extend it. `HubTransport` and `NamespaceTransport`
  had no further method in this slice; STEMMA-360 adds those of a namespace (below).
  `sign_in` takes `&mut dyn SignIn`.
- `MemoryTransport` is opened for a repository (`new`, with an `OtherSide`), for a hub (`hub`,
  with a `HubSide`), or for a namespace (`namespace`, with a `NamespaceSide`). The role decides
  which part of the side answers the sign-in. The transport keeps the key of the signed
  challenge that its token was issued for, beside the token, and changes it with the token
  (`signed_in`); the methods that the two slices add to `HubSide` and `NamespaceSide` take it.
  Opened for a hub or a namespace, it refuses every request of a repository with a failure of
  the carrier of the kind `Unsupported`, as `HttpTransport` does, so that a test in memory meets
  the same contract as a client over HTTP.
- `HttpTransport::hub` and `HttpTransport::namespace` open a transport below `<hub>/api` and
  `<hub>/<namespace>/api`, with the rules of address, CA file, and proxy of `HttpTransport::new`.
  A request of a repository on a transport of another role fails with a failure of the carrier of
  the kind `Unsupported`, and nothing is sent.
- `ErrorMessage::NamespaceRefused` and `ErrorMessage::AccountRefused` carry the types
  `protocol::namespace::Refused` and `protocol::account::Refused`. In this slice both had no
  value: the writer of the frame and its reader exist. The reader refuses a `refused` line
  without a reason or without facts with `Malformed::Fields`, and a reason that it does not know
  with `Malformed::Refusal`. The slices add the reasons as variants of these types; STEMMA-360
  added those of a namespace and maps the `NamespaceRefusal` of the fold to them (below).

The slice of the accounts (STEMMA-341):

- `stemma_core::protocol::account` holds the messages of decision 16 with a writer and a strict
  reader each: `BindStart`, `RemovalStart`, `Started`, `Poll`, and `PollAnswer`, and the parts
  `VerificationUri`, `UserCode`, and `Handle`. A rule of a part is
  `ParseError::Account` with an `AccountProblem`; an invalid name is such a problem, which the
  hub answers with `malformed`. `Handle` follows the character rule of the token and, as the
  token, has no `Display` form; its `Debug` form is `Handle(..)`, without its text, which is how
  this slice reads "no `Debug` output" of decision 15, so that a message that holds a handle can
  still derive `Debug`. A URI with a user part, a backslash, or a port that is not digits in its
  authority is refused, since a browser could read another host in it than the rule of `http`
  towards a loopback host checked.
- `account::Refused` has the reasons of decision 17. A reason without facts takes `-` alone, and
  other facts are `Malformed::Fields`. The protocol names no status; `Refused::Provider` travels
  with 502, every other reason with 403 (ADR-023).
- `HubTransport` has `bind_account`, `remove_key`, and `poll_account`, and `HubSide` the three
  answers. Among the requests of an account, a side receives the key of the token for a binding
  only, since the removal and the poll carry no token; `MemoryTransport` refuses the three on a transport of another role.
- `transport::bind_key` and `transport::remove_key` are the procedure of the client: the start,
  one call of `DeviceFlow::show`, and polls with the handle, each after `DeviceFlow::wait`, the
  interval first and the seconds of each `pending` after it, each cut at the expiry that the hub
  named in its answer to the start, so that a `pending` cannot hold the client longer than the
  code counts; the expiry itself is the hub's and the client does not bound it. A hub that still
  answers `pending` once the waits reach the expiry is `AccountError::Overdue`.
- `HttpTransport` maps them to `POST <hub>/api/account/bind`, `.../remove-key`, and
  `.../poll`, and sends the token with the binding alone. `Status::BadGateway` is the class of
  502.
- The commands `stemma account bind` and `stemma account remove-key` (decision 18) take
  `--ca-file` and `--json` as well; `bind` takes its key with `--key KEY_FILE`, which signs in,
  and `remove-key` takes a file or an OpenSSH line. The exit code is 6 also for 429 and for a
  token that the hub no longer accepts, as for the other commands of the network. Ctrl-C ends a
  command with 130, as for every command. It has no effect before the human confirms; after the
  confirmation the hub may finish at the next poll, so a failure after the start says that a new
  call shows the state, and only a refusal says that nothing was changed.

The requests of a namespace (STEMMA-360):

- `protocol::namespace::Refused` holds the reasons of `namespace-refused` of decisions 6, 8 and
  13: `hub`, `namespace`, `kind`, `stale`, `redundant`, `deleted`, `name-taken`, `not-owner`,
  `no-main`, `unknown-repository`, `not-creator`, `private-only`, `count`, `account`, and
  `window`, all with 403. `count` names `repositories` or `namespaces` and the limit; a limit of
  `0` is read, as for the limit of `too-large`. `window` carries the time of the hub in seconds.
  A reservation that the hub holds already is no refusal while its namespace exists: decision
  10 answers it with the held one. The replay of one whose namespace lapsed is `lapsed`
  (decision 21, STEMMA-364).
  `Refused::of_statement` maps a refusal of the fold
  (`NamespaceRefusal`) to its reason; `NamespaceRefusal::Deleted` carries the ID of the
  repository for it, and `Reservation` and `Account` become `kind` with the kind of the
  statement.
- `refusal::Refused::Frozen` and `held::StatementRefusal::Frozen` carry the reason of the freeze
  as a `Reason` (decision 7); ADR-025 ("A frozen repository") names the order of the checks.
- `NewRepository`, `CreatedRepository`, `RepositoryList` with `ListedRepository`, and
  `OverrideList` are the messages of decisions 8, 11 and 12, each with a strict reader. The empty
  list of repositories is the first line alone, the same bytes as an empty object stream; the
  client tells them apart by its request. The list of overrides is held statements of ADR-025
  one after another, as decision 12 demands, and its reader refuses a held statement that is no
  owner override of a repository and one out of the order of repository ID and number.
- `ErrorMessage::NamespaceRenamed` (`error namespace-renamed`, `name <namespace>`) and
  `Bound::Namespace` (`bound namespace`) are decisions 14 and 13.
- `HubTransport::reserve_namespace` and the methods `submit_statement`, `statements`,
  `create_repository`, `repositories`, and `overrides` of `NamespaceTransport` carry the
  requests. `HubSide` and `NamespaceSide` have a method each, which takes the key that signed in;
  a side that does not implement one fails, as a hub that does not know the request does. The
  in-memory transport reads each request with its reader before it asks the side, as for the
  requests of a repository, and refuses every request of another role than its own with a
  failure of the carrier of the kind `Unsupported`. `HttpTransport` sends a read without
  parameters as a `GET` and everything else as a `POST` below the prefix of its role.
- The checked-in examples are `new-repository`, `created-repository`, `repositories`,
  `error-namespace-refused`, `error-namespace-refused-count`, `error-namespace-renamed`,
  `error-refused-frozen`, `error-statement-refused-frozen`, and `error-too-large-namespace`.

The commands of a namespace (STEMMA-322):

- `stemma_core::transport` holds the procedure of the client over any `HubTransport` or
  `NamespaceTransport`: `reserve_namespace`, `submit_namespace_statement`, `namespace_state`
  (reads the whole list and folds it), `act_on_namespace`, `create_repository`,
  `namespace_repositories`, and `namespace_overrides`, with `NamespaceError`. An act of an owner
  reads the list, signs with `after` equal to its last number, asks `NamespaceState::admit`, and
  sends nothing that the fold refuses. The procedure checks that the list is that of the
  namespace asked for by name, that the hub holds the statement that was sent under the expected
  number (a reservation as number 1, an act as the one after the list), and that every held
  statement of an answer carries the same key of the hub; whether that key is the key of the hub
  is not checked, because no remote pins a key for a namespace. An error of the reading before an
  act is `NamespaceError::List` and means that nothing was sent, so that a command can tell it
  from a failure after the submission.
- The commands `stemma namespace reserve`, `create`, `list`, `overrides`, `show`, `grant`,
  `withdraw`, `rename`, `rename-repository`, `delete`, `restore`, `freeze`, `unfreeze`, and
  `private-only` (chapter 12). Each takes the hub and the namespace as arguments, `--key` for the
  key that signs in and, for a reservation or an act of an owner, signs the statement (optional for
  `list` and `overrides`), `--ca-file`, and `--json`. A repository is named by its name and found in
  the list of repositories; `restore` takes the ID, because the list leaves deleted repositories
  out. The exit code is 0 on success; 1 on a refusal, a hidden or renamed namespace, a statement
  that the fold does not admit or that cannot be signed, a repository name that the list of
  repositories does not name, a list of the statements of a namespace by another name, a held
  statement that another key of the hub signed than the list or that it holds under another number
  than the expected one, a request for a challenge that the hub refused, an unreadable key, and a
  hub that cannot be reached or gives no answer of the protocol; 2 for a usage error, among them an
  invalid name, a reserved new name, and a reason of a freeze that breaks its rule; and 6 for
  `stale`, 503, 429, 502, a refused sign-in, and a token that the hub no longer accepts. No
  configuration is written, and a renamed namespace is reported with its new name.
- The release of an old name and a change of the visibility are built by STEMMA-364 (below).

The release of an old name and the visibility of a repository (STEMMA-364):

- `NamespaceKind::NameRelease` with its own type of proof (`name-release`) and
  `Act::NameRelease { repository, name }`; the reader takes the `repository` line as optional.
  `NamespaceState` keeps the released names of the namespace (`released`) and
  `RepositoryState` those of a repository; `admit` refuses with
  `NamespaceRefusal::NotOldName`, `Redundant`, and `Deleted` as decision 20 says, and lets a
  name of a repository pass that the list does not know. A name that a rename gave another
  repository is refused as no old name, because the name space of the repositories gives a name
  once. A reserved name is read, as it was never a new name; the fold refuses it as no old name
  of the namespace, and for a repository the hub refuses it.
- `namespace::Refused` gains `NotOldName` (`not-old-name <name>`) and `Lapsed` (`lapsed -`);
  `Refused::of_statement` maps `NotOldName` of the fold.
- `StatementKind::Visibility` with the body `VisibilityChange` (`visibility`, `previous`) and
  its own type of proof (`visibility`). `StatementRefusal` gains `Previous`, `Unchanged`, and
  `PrivateOnly`; `not-owner` names the signer of a visibility statement as well as that of a
  purge.
- `AcceptContext::with_visibility` passes `CurrentVisibility` (the own visibility of the
  repository and "private only" of its namespace) to `Repository::accept_statement`; without it a
  visibility statement is refused as a kind that the hub does not accept. The last held
  visibility statement is not passed in: the accepting operation finds it among the held
  statements under the lock (`last_visibility`), so that it cannot differ from what the hub
  holds. The rule asks no authorizer. The freeze stays data of the hub, which refuses a statement
  to a frozen repository before it calls the core (decision 7).
- `StatementRefusal::NamespaceRepository` (`namespace-repository -`, STEMMA-414): the hub tells
  the accepting operation that the repository is a namespace repository with
  `AcceptContext::with_namespace_repository`, which the founding commit uses already, so
  `CurrentVisibility` keeps its two fields. `accept_statement` refuses a change to public of such
  a repository before the lock, beside the kind, so that no key, register, or held statement is
  read for it. The example is `error-statement-refused-namespace-repository`.
- A fetch brings every held visibility statement into the set of the clone; the fold of the
  evidence ignores it.
- `Repository::submit_visibility` is the procedure of the client: it reads the statements of
  the hub, signs after the last visibility statement, submits, and checks the held answer. A
  failure after the statement was sent is `SubmitError::Sent`, so that a command can say that the
  hub may hold it; an error message of the hub is `SubmitError::Refused`, as the hub did not
  take the statement.
- `remote visibility` ends `previous -` with exit code 1, not 6: the hub holds no visibility
  statement although the reading named one, so its statements went back, which no other owner
  causes and no later call mends. A statement that cannot be signed is exit code 1 as well.
- The commands `stemma namespace release` and `stemma remote visibility` (decision 23, chapter
  12). `namespace show` names the released names. `remote visibility` takes `-C` and `--actor` as
  the other commands of a remote do.
- `namespace list` shows that a public repository acts as private (decision 22): where the list
  names a public repository and the sender signed in with `--key`, it reads the statements of
  the namespace and folds them for "private only". Only owners read them, so for a sender that
  the hub refuses with `not-owner`, or with `no-main` while the namespace repository has no
  register, the setting stays unknown (`null` in the JSON form, a line that says so in the text
  form) and the list is printed as it is; every other failure of that reading fails the command,
  with a message that names the reading. The JSON field `private_only_read` tells the cases
  apart: `read`, `refused` for an unknown setting, and `skipped` without `--key` or without a
  public repository.
- The checked-in examples are `namespace-statement-name-release`, `statement-visibility`,
  `error-namespace-refused-not-old-name`, `error-namespace-refused-lapsed`,
  `error-statement-refused-private-only`, and `error-statement-refused-previous`; STEMMA-414
  adds `error-statement-refused-namespace-repository`.

## Consequences

- A client reaches every request of phase 5 through three kinds of address, each of which it can
  form from the address of the hub and the names it knows.
- The hub serves the sign-in below every prefix, with no state between the two requests, as it
  does below a repository.
- A new request above the repository adds a method to `HubTransport` or `NamespaceTransport`, a
  path below its prefix, and its messages; the transports and the sign-in stay.
- The error families grow by reasons, not by kinds. A reason is a change of the message and so of
  the protocol version after its first release (ADR-023).
- A hub that restarts loses the bindings of accounts that are not finished; the client polls into
  `expired` and starts again.

## Open items

- [ ] Lines of the list of statements for non-owners: a sender that is no owner might see the
      statements that concern its own account (decision 10). Not decided.
- [ ] The status of a reason that names another status than 403 is set by the slice that adds
      the reason; so far only `provider` (502) is decided.
