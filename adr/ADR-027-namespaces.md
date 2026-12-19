# ADR-027: Namespaces

**Status:** Accepted

Accepted for phase 5. Decided by the author on 2026-11-24 (STEMMA-276, with the
addendum of STEMMA-278) and carried into the ADRs by STEMMA-280. The core side of the namespace
policy is built (STEMMA-311, see "The namespace policy as built"), and so are the names, the
statements of a namespace and their fold (STEMMA-298, see "The statements of a namespace as
built"), and the messages and the endpoints of the requests of a namespace (STEMMA-360, see "The
requests of a namespace as built", decided in ADR-030) with the commands of a client
(STEMMA-322, ADR-030, "As built"), and the release of an old name and the visibility of a
repository (STEMMA-364, ADR-030, decisions 20 to 23, see "The release of an old name and the
visibility as built"). The founding commit and the answer to rules that cannot be told came
with STEMMA-367 (see "The namespace policy as built"), the same answer to a statement with
STEMMA-370. That a namespace repository is never public was decided on 2026-12-16 and built in
the client by STEMMA-410 and in the accepting operation by STEMMA-414 (see "A namespace
repository holds the rules" and "The release of an old name and the visibility as built"). The
rest is not built, and nothing of it was measured.

## Context

Locally there is one policy per repository (ADR-003). Points 6 and 7 of the hand-over in ADR-003
ask a hub for policies per namespace with their floor at level 3 (rules 5 and 8 of ADR-004) and
for the visibility of an owner override per course (rule 9). A hub also needs names, an answer to
who may create and read a repository, and a way to stop a repository after a takeover (ADR-003).

This ADR records the rules that a clone and the core must know. The files in which a hub keeps its
accounts and namespaces, its settings and its operation belong to stemma-hub.

## Decision

### A namespace is flat

A namespace is a record with an ID of its own and a name, and every repository belongs to exactly
one. The address of a repository is always `<hub>/<namespace>/<repository>`, two components, so it
cannot be confused with the endpoints below it (ADR-023). An organisation, a course and a project
are the same thing and no type; an organisation with three courses creates three namespaces.
Exactly one namespace policy holds for a repository. A later parent field stays possible, because
a name only points to an ID.

Rejected: a tree of organisation, course and project (a chain of policies per repository,
addresses of variable depth, and inherited reading as a new source of leaks), a pure path prefix
(a rename would change rights), and two fixed levels.

### A namespace repository holds the rules

Every namespace has exactly one Stemma repository of its own on the hub, under a reserved name. It
holds the namespace policy as a file and its register; the human owners of this register are the
owners of the namespace. A change takes the ordinary way: a pull request, level 3, the record and
the anchors. What changes often or what not every reader should see (names, readers, bounds) stays
data of the hub.

An account reserves the name of a namespace with a signed request, and the hub assigns the ID. The
namespace comes to be with the first push of its namespace repository, which the hub accepts only
if the register holds the key of the request as an owner: the rule of ADR-024 for every
repository. The founding commit also holds `.stemma-policy` and `.stemma-namespace-policy`
(STEMMA-367, see "The namespace policy as built"). After that the owners are the human owners
in this register alone, and the hub keeps no second list of owners. A reservation that is not
completed lapses. An agent has no account and creates no namespace.

A namespace repository is never public. Its readers are the ones that the section on reading
below names, and the visibility statement of a repository (ADR-030, decision 22) does not apply
to it: a change to public is refused, whoever signs it. *(Decided by the author on 2026-12-16,
STEMMA-410.)* The reason: the register of the namespace repository names the owners of the
namespace and their keys, in a course those of the teachers, and one wrong statement would show
them to everyone. It names them always, not only where the namespace policy demands them in
every register (see the limit for the owners under "Accounts, grants and reading").

Rejected: a namespace repository for everything (entering thirty students as readers would be
level 3 commits), an ordinary repository that carries the policy, a namespace that only the
operator creates, and a personal namespace per account.

### The register stays the only source of roles

Owners of a namespace have rights above the repository only: create, rename, delete, readers,
bounds. The namespace policy may demand with one line that the register of every repository of the
namespace holds the human owners of the namespace repository as owners. The hub then only refuses:
a first push, and every update of `main`, whose register does not hold them. `op verify` comes to
the same result without the hub, because the role stands in the register.

The price: when an owner of the namespace changes, every repository brings its register into line
(level 3), and a removed owner stays entered until then.

Rejected: no demand (a course could not guarantee the owner override of rule 9 of ADR-004), and
owners of the namespace that count as owners everywhere without a register entry (the hub would
allow more than the register).

### Both policies are evaluated, and the stricter counts

The accepting operation (ADR-025) reads `.stemma-policy` of `T` and the namespace policy at the
tip of `main` of the namespace repository and takes the maximum per change: the level over the
touched paths, the number of approvals, the tighter bounds.

- The namespace policy is a file with a fixed name in the root of the namespace repository,
  `.stemma-namespace-policy` (STEMMA-311), apart from the `.stemma-policy` of that repository,
  which rules the namespace repository alone. It has the format `stemma-policy` with the same
  rules of validity, so by its form it can only raise.
- The core takes the name into the list that is always level 3 and that no policy lowers (rule 8
  of ADR-004). The file has no signature of its own: it changes as every level 3 file does.
- The version at the tip of `main` at the moment of the ref update counts, so a raise acts on open
  pull requests at once. The floors of the core hold in the combination, because a maximum never
  falls below them.
- The lines of the hub in a record entry name the commits of the policies as a list, and a fetch
  brings the namespace policy into the clone, so the local gate comes to the same verdict. A
  namespace policy and the demand for owners are enforced by the hub alone; a clone evaluates the
  namespace policy it last fetched.

Rejected: a containment check (whether one list of patterns is at least as strict as another is no
simple pure function, and every raise would need a level 3 commit in every repository), a
namespace policy that replaces the policy of the repository, and an additional signature of an
owner.

### Accounts, grants and reading

- An account is data of the whole hub and no register: a register answers who may change a
  repository, and an account never grants anything there. An account is the same in every
  namespace, and the binding to a register stays the equality of the key (ADR-024).
- A namespace knows two grants, each to an account name: `create` (the account may create
  repositories in the namespace, within the bounds) and `read` (it reads every private repository
  of the namespace). An owner of the namespace grants and withdraws with a signed statement, a new
  type of proof that binds the hub, the namespace ID, the account and the right. The hub checks it
  against the register at the tip of `main` of the namespace repository and appends it with its
  own signed lines; the list is the fold of these statements, in the order of the hub. It is
  visible to the owners and to every account in its own lines. Owners have
  both rights by themselves. There are no readers per single repository: the register serves that.
- Who may read a repository (it is public, the register of `main`, or the grant `read`) reads all
  its branches and tags, the record, the statements and the anchors. What not everyone should see
  belongs in a repository of its own.
- The namespace repository has a rule of its own: it is read by the actors of its own register, by
  the owners of the namespace, by the accounts with the grant `read`, and by every key that is
  active in the register of a repository of the namespace. Before that repository has a `main`,
  the key of its creator counts instead, and only while the account of the creator may create
  repositories in the namespace (as an owner, or with the grant `create`). That a repository of the namespace is public gives nobody this right,
  with or without a token; the register of a public repository counts like every other.
  *(Decided by the author on 2026-12-11, STEMMA-398; it replaces the rule under "Rejected".)*
  - The reason: one public repository would otherwise let anyone read the names and the keys of
    the owners, in a course those of the teachers. Demanding a token would not help, because a hub
    gives one to every key that is not blocked (ADR-024).
  - A clone does not need the namespace repository for the gate: the list of references brings
    the namespace policy with its commit (line `namespace-policy`, ADR-023).
  - The limit: a reader of a public repository who stands in no register of the namespace and
    has no grant cannot check where that policy comes from. They have the word of the hub for it.
  - The limit for the owners: where the namespace policy demands them
    (`demand-namespace-owners`), the register of every repository of the namespace names the
    human owners of the namespace and their active keys. A public repository therefore still
    shows them to everyone who reads it; only "private only" hides them there.
  - The limit for a withdrawn `create`: the creator of an empty repository may still make its
    first push (ADR-024), then stands in a register and reads the namespace repository again. An
    owner of the namespace closes that by deleting the empty repository.
- An owner of the namespace may set "private only" with a signed statement. The hub then refuses
  to make a repository of this namespace public and treats those that are public as private while
  the setting holds. A namespace cannot make a repository public.
- A human owner by the register at the tip of `main` of a repository changes its visibility with a
  signed statement of the repository (ADR-025, ADR-030, decision 22), inside a namespace or
  outside one. While "private only" holds, a change to public is refused and a change to private
  is allowed; when the setting is lifted, a repository whose own visibility is public is public
  again.
- The namespace repository is the exception: it is never public, and a change to public is
  refused, whoever signs it, also while "private only" is lifted. *(Decided by the author on
  2026-12-16, STEMMA-410; it continues the decision of 2026-12-11, STEMMA-398.)* Its readers stay
  the ones named above. A clone does not need it for the gate (line `namespace-policy` of the
  list of references, ADR-023), so nothing that a clone checks is lost; the limit for a reader
  of a public repository who stands in no register stays as named above.

Rejected: a coarse role from the token of the identity provider, a list changed with the token
alone (the token is transport and no proof), readers per repository in addition, reading per
reference (ADR-015: every clone holds the full store), and a namespace repository that everyone
reads who may read a repository of the namespace, so without a token if one of them is public.
That was the rule until 2026-12-11. Its reason, that a clone could not recompute the namespace
policy otherwise, does not carry: a clone takes the policy from the list of references and does
not read the namespace repository for it. Rejected as well, for now: an opt-in by the owners
of a namespace that makes its namespace repository public, for projects that want to show their
rules (STEMMA-410). It would put the names and the keys of the owners in front of everyone with
one statement, and nothing that a clone checks needs it. It can come later as a decision of its
own.

### Names and IDs

- A name is one component of `a-z`, `0-9` and the hyphen inside it, 1 to 64 characters, beginning
  with a letter or a digit. The hub refuses everything else with a typed error and normalises
  nothing. Loosening the rule later breaks nothing; tightening it would.
- Reserved are the names of the endpoints (`challenge`, `token`, `refs`, `fetch`, `objects`,
  `anchors`, `statements`, `record`), the fixed name of the namespace repository, `namespace`,
  and one name for later endpoints, `api`, for namespaces and repositories alike (both fixed by
  STEMMA-298).
- Namespaces share one name space on the hub and repositories one per namespace; account names
  follow the same rule in a name space of their own.
- The ID of a repository is 128 random bits, written in lower-case hexadecimal, assigned by the
  hub when the repository is created explicitly, before the first push, and never used again. A
  namespace gets an ID of the same form.
- A repository is renamed by an owner of its namespace and a namespace by one of its owners, each
  with a signed statement. The ID, the record and prepared updates stay valid. The old name stays
  taken and answers readers with a typed error that names the new name, until an owner releases
  it with a signed statement (ADR-030, decision 20); the client reports this and does not change
  its configuration on its own. A released name answers as a missing one and is free at once.

Rejected: the rule of a branch name of ADR-008 (it allows capitals), Unicode with normalisation, a
running number as the ID, and the hash of the first register as the ID.

### Deleting, freezing, and the limits of a namespace

- An owner of the namespace deletes a repository with a signed statement that names the ID. From
  then on the hub does not serve it and answers as for a missing one, but keeps it for a grace
  period in which an owner of the namespace can restore it. The ID is never assigned again, and
  the name stays taken until the period ends. A namespace can be deleted only when it holds no
  repository but its namespace repository. The
  owners of a repository do not delete it: creating and deleting are rights above the repository.
- A repository cannot change its namespace in phase 5.
- An owner of the namespace freezes a repository with a signed statement and a reason and lifts
  the freeze in the same way. While it holds, the hub refuses every ref update and every statement
  to this repository; reading goes on, and the state is visible to all readers. This only refuses,
  so `op verify` does not change.
- A role of the namespace never sets a repository back: the hub would allow a move that the
  register does not cover. The way back is ordinary proofs (ADR-003).
- Three bounds hold beside the quota per repository (an upper bound on the bytes of the whole
  store, named and unnamed objects together): the number of repositories per namespace, the
  sum of the bytes of all repositories of a namespace, and the number of namespaces that an
  account created. They are settings of the hub. The namespace policy sets no bounds: they are
  operation and no rule of a repository.

### An owner override is seen by the readers of the repository

The override reaches the hub as the signed statement of ADR-025 and is seen by exactly the readers
of the repository. In addition the hub serves per namespace a derived list of all overrides,
filtered to the repositories that the requester may read: a fold over the statements, with no new
format. A teacher sees the whole course, a student sees their own repositories, and nobody learns
that a foreign private repository exists. An override cannot be deleted or hidden on the hub, not
by an owner either. Rule 9 of ADR-004 is met.

Refused attempts are not shown per namespace in phase 5. The trigger for later is a course that
asks for it explicitly; it would then be a list of the hub that changes no format of the protocol.

### What the model keeps open for a further layer

Three properties allow a policy of a whole instance or of a customer as a third layer without a
break (point 9 of the hand-over in ADR-003, which stays out of scope):

1. The combination is the maximum over any number of policies of the same format, not a special
   rule for exactly two.
2. The lines of the hub in the record name the commits of the policies as a list, today with one
   entry, the commit of the namespace policy.
3. Every further policy is again content of a Stemma repository with a register and level 3, never
   a setting of an operator.

### The namespace policy as built

*(STEMMA-311)* The core holds the rules of this section that a clone and the core must know;
what a hub keeps of a namespace stays with stemma-hub.

- **The file.** `.stemma-namespace-policy` in the root of the tip of `main` of the namespace
  repository. It has the format of the policy file with its rules of validity (ADR-004), and
  version 2 of that format adds the line `demand-namespace-owners`. The reader refuses the line
  in a file of version 1, and a program that knows only version 1 refuses the header
  `stemma-policy 2`, so the change of the format is versioned and an older program never reads
  a policy without the line. The line is valid in the policy file of a repository as well and
  has no effect there. The core takes the name into the list that is always level 3 (rule 8 of
  ADR-004), in every repository, so no policy lowers it.
- **What a hub reads.** `Repository::namespace` reads, on the namespace repository, the file at
  the tip of `main`, the commit of that tip, and the demanded owners: if the policy has the line,
  every human with the role owner in the register of that tip, with each of its active keys
  (`Namespace`). The hub passes the value with every ref update of a repository of the
  namespace (`AcceptContext::with_namespace`) and with its list of references
  (`ListFacts::with_namespace`). Every error of the reading (no `main`, no file, an invalid
  file, no register, or a demand that finds no human owner with an active key) means that the
  rules cannot be told: the hub refuses the update, the statement, and the list, and never treats
  the repository as outside a namespace.
- **The founding commit** *(STEMMA-367)*. The namespace policy is mandatory; there is no default
  policy for a missing file, which would let a namespace come to be without the rules that its
  owners meant to set. The hub tells the accepting operation that the target is a namespace
  repository (`AcceptContext::with_namespace_repository`). The core then refuses every new tip
  of `main` that does not set a namespace that `Repository::namespace` could read (the file, its
  validity, the register, and a human owner with an active key where the policy demands the
  owners): the first push with the reason `bad-policy` of `main` (ADR-024), a merge with the
  verdict `unusable` of the gate, and a purge with the verdict `unusable` of `purge`. The first
  push needs `.stemma-policy` as well, as in every repository on a hub (ADR-024). A minimal
  founding commit holds three files: the register with the key of the reservation as an owner,
  `.stemma-policy`, and `.stemma-namespace-policy`, a policy file that needs the format
  `stemma-policy 2` if it holds `demand-namespace-owners`. `stemma namespace reserve` names them. So no accepted update
  leaves a namespace whose rules cannot be told; a namespace that a hub founded before this rule
  without the file is a matter of the hub (STEMMA-366).
- **Rules that cannot be told** *(STEMMA-367)*. `NamespaceError::is_failure` tells a failure of
  the hub (the references or an object of the store cannot be read) from a fault of the data
  (every other variant). A failure is the error of the hub, which answers it with 500 and
  without a body of the protocol. A fault of the data is answered to the list of references, to
  a ref update, and to a statement (`POST <repo>/statements`) of a repository of the namespace
  with the error `refused` and the line `update namespace-rules <reason>`
  (`Refused::NamespaceRules`, `NamespaceError::refused`) and the status 409 (ADR-023). The hub
  sends it to the list only after the right to read, and to a ref update and a statement only
  after the right to write and after the check for a freeze and a deletion, which keep their own
  answers; so a sender that may not read the repository still gets the 404 of a missing
  repository. The statement came with
  STEMMA-370, decided by the author on 2026-12-07, after the hub answered it so (STEMMA-366).
  The client shows the reason and that only the owners of the namespace can repair the
  namespace policy, for a statement as for a ref update.
- **The combination.** The verdict about `main` combines any number of policies of the same
  format by the maximum per change (`Combined`): the highest level that a policy gives a path,
  and the highest escalation for weakened tests, with the union of the reasons of every policy
  that gives that level, each reason once and ordered by signal, path, and detail (STEMMA-408);
  the most agent approvals for the level; the smallest `reservation` and `max-unverified`. The
  lease and the levels of the operations stay with the policy of the repository. The order of
  the policies does not matter, neither for a value nor for the reasons of an escalation, and no
  further policy lowers what another one asks for. A path that a namespace policy does not name has
  level 2 by it, as by every policy, so a namespace policy that should raise single paths names
  the others with their lower levels; it cannot name all paths at once, because such a line
  would lower the policy files.
- **The demanded owners.** Where the namespace demands them, the accepting operation refuses a
  first push and every update of `main` whose register (the pushed one, or that of `M`) does not
  hold each demanded owner: the same identity with the role owner, and each of its active keys
  in the namespace repository as an active key of that identity. The name alone would be a claim
  of whoever wrote the register. The reason is `namespace-owner <identity>` (ADR-025). A key
  that an owner of the namespace adds therefore has to reach every register of the namespace
  before its next update of `main`, which is the price named below.
- **The record.** The `policy` lines of a record entry name the commit of `T` and, after it, the
  commit of the namespace repository whose namespace policy the verdict read; a first push into
  a namespace names the latter alone.
- **The clone.** The list of references names the namespace policy in the line
  `namespace-policy <commit> <hexadecimal policy>` (ADR-023). A fetch keeps it in
  `namespaces/<remote>` (ADR-009, layout version 22) before the remote references move, and
  removes the file when the list names none; `remote add` does the same with the list of its
  first contact, before it writes the configuration. The local gate combines the kept policies
  of the configured remotes with the policy of `T`, so a clone and the hub reach the same
  verdict from the same namespace policy. The tests run both on one change and compare. The
  merge with a remote (`merge_gate_remote`, STEMMA-309) counts only the kept policy of the
  remote that it sends to, as that hub judges by its own.
- **One human owner.** A level 3 change of a namespace repository whose register has one human
  owner, a course with one teacher, is workable under the rule of phase 4 without a change: an
  agent of the teacher writes and opens the pull request, the teacher approves it as the owner,
  and a second agent of the teacher records the check, which counts because its sponsor is not
  the opener. A change that the teacher writes and opens alone cannot land: the hub refuses the
  approval of the opener, the checks of the agents of the opener do not count, and no other
  owner can approve. Such a course needs a second human owner, or the teacher lets an agent
  write the change.

### The statements of a namespace as built

*(STEMMA-298)* The module `protocol::namespace` of the core holds the names, the statements, the
form in which a hub holds them, and their fold.

- **Names.** `Name` holds the rule of names above; `RESERVED` lists the reserved names, with
  `NAMESPACE_REPOSITORY` (`namespace`) and `LATER_ENDPOINTS` (`api`). A statement never names a
  reserved name as a new name of a namespace or a repository. An account name follows the rule
  and reserves nothing, because accounts have a name space of their own. A namespace ID has the
  form of a repository ID.
- **The statements.** Eleven kinds, each a type of proof of its own: `namespace-reservation`,
  `namespace-grant`, `namespace-withdrawal`, `repository-rename`, `namespace-rename`,
  `repository-deletion`, `repository-restoration`, `repository-freeze` (with a reason by the rule
  of the reason of an owner override), `freeze-lifting`, `private-only` (`on` or `off`), and
  `name-release` (an old name, with the repository ID for one of a repository; STEMMA-364).
  Every statement names the address of the hub. The reservation names the name, the account and
  the time of the client, and is signed by a key of the account before the namespace has an ID.
  Every other kind names
  the namespace ID, the repository ID where it is about one, and the line `after <n>`: the number
  of the last held statement of the namespace that the owner saw. There is no unsigned form.
- **Why `after`.** A grant, its withdrawal and a second grant of the same right have the same
  text without it, so an old grant could be replayed after its withdrawal. With `after` a hub
  accepts a statement only directly after the statement that it names, which refuses a replay
  and the statement of an owner who did not see the statement of another owner before it. That
  owner reads the list and signs again. Rejected: a nonce (the hub would keep every nonce
  forever) and a refusal of a statement whose hash the hub holds (a second grant after a
  withdrawal would then be impossible).
- **Why the reservation has a time.** A reservation comes before the list, so it cannot name
  `after`. Its `time` line makes two reservations of the same name by the same account two texts. A
  hub is to accept a reservation only within a window around its own time and to refuse one whose
  hash it holds, so a reservation that lapsed cannot be replayed by someone who read it. The window,
  and the hashes it keeps for that window, are settings and data of the hub and come with the hub
  side. ADR-030 (decision 10) narrows the held hash: while the namespace of the reservation exists,
  a repetition is answered with the held reservation, so a client may send it again after a broken
  connection, also when the namespace was renamed and its old name released. Only the replay of a
  reservation whose namespace lapsed is refused, with the reason `lapsed`, checked right after
  `window` (ADR-030, decision 21).
- **The held form.** A hub appends a statement with the lines `namespace` (for the reservation
  the ID that it assigns), `number` (from 1, the reservation first), `time`, `register` (the tip of
  `main` of the namespace repository whose register it checked) and `actor` (the human owner it
  found there), and signs the hash of both as a proof of the type `held-namespace-statement`. The
  reservation names `-` for the register and the actor: the hub checked its key against the
  account. The check against the register is `protocol::namespace::owner`: the key of the
  statement is an active key of an entry with the role owner.
- **The fold.** `protocol::namespace::fold` folds the held statements of a namespace, in the order
  of the hub, into its state: its names, the account that reserved it, the grants per account,
  "private only", the released old names, and per repository that a statement names its new names,
  its released old names, whether it is deleted, and the reason of a freeze. It is a pure function
  of the list, so a client that reads the list reaches the state of the hub. It refuses:
  - a list that does not begin with the reservation as number 1, a reservation after it, and a
    gap in the numbers;
  - a statement of another hub or namespace, and a stale `after`;
  - a statement that changes nothing (a right granted twice, a freeze of a frozen repository, a
    restoration of one that is not deleted);
  - a rename, a freeze or a lifting of a deleted repository;
  - a new name that a statement of the list gave before in the same name space: a namespace
    name is checked against the names of the namespace, a repository name against the names
    that renames gave its repositories. Until a release frees a name, such a name stays taken
    in the list;
  - a release of the current name, of a name that the list never gave the namespace or that a
    rename gave another repository (`not-old-name`), of a name released already, and of a
    deleted repository (ADR-030, decision 20). A name of a repository that the list does not
    know passes, because the names at creation are data of the hub.

  A restored repository keeps a freeze until it is lifted. A hub asks `NamespaceState::admit`
  before it accepts a statement and `NamespaceState::apply` after it sealed it. `Ok` from
  `admit` is necessary, not sufficient: whether a named repository exists in the namespace is
  data of the hub.
- **Not in the list.** The accounts and their keys, the repositories and their names at creation,
  the visibility of a repository at creation, the lapse of a reservation, the grace period of a
  deletion, the uniqueness of a name among the namespaces of a hub, and the deletion of a namespace
  are data of the hub. The refusal of a namespace statement as an error message and the endpoint
  that reads the list came with STEMMA-360 (see "The requests of a namespace as built").
- **The error of a renamed repository.** The protocol carries it as `error renamed` with the line
  `name <namespace>/<repository>`, answered with 404 (ADR-023, STEMMA-329). `remote add`,
  `remote pin`, `fetch`, `clone`, `push`, `pr merge` over the hub and the submission of a
  statement report the new name and its address with exit code 1 and change no configuration.
  When the hub sends it is data of the hub (STEMMA-321).

### The requests of a namespace as built

*(STEMMA-360)* The requests of a namespace and their errors are decided in ADR-030 (decisions 6
to 14) and built in the core, with the transport in memory and over HTTP; the hub answers them
in its own repository.

- **The endpoints.** `POST <hub>/api/namespaces` reserves a namespace;
  `POST <hub>/<namespace>/api/statements` submits a statement of an owner and
  `GET <hub>/<namespace>/api/statements` reads the whole list, to owners only;
  `POST <hub>/<namespace>/api/repositories` creates a repository and
  `GET <hub>/<namespace>/api/repositories` lists the readable ones; and
  `GET <hub>/<namespace>/api/overrides` lists the owner overrides of the readable repositories.
  The traits are `HubTransport::reserve_namespace` and the methods of `NamespaceTransport`.
- **The refusals.** A refused request is `error namespace-refused` with one line
  `refused <reason> <facts>` and 403 (`protocol::namespace::Refused`).
  `Refused::of_statement` maps a refusal of the fold or of `owner` to its reason, with the tip of
  `main` of the namespace repository for `not-owner`, or `no-main` without one.
  `NamespaceRefusal::Deleted` carries the ID of the repository for it.
- **The creation of a repository** carries `name` and `visibility` (`NewRepository`) and is
  answered with `repository <ID>` (`CreatedRepository`). A reserved name is no new repository.
- **The list of repositories** is `RepositoryList`, the lines
  `repository <name> <ID> public|private` in the order of the names, each followed by
  `frozen <reason>` if the repository is frozen.
  The **list of owner overrides** is `OverrideList`: held statements of ADR-025 one after another,
  sorted by repository ID and number, so no new format arises, as the section on overrides above
  demands.
- **A frozen repository** refuses a ref update and a statement with the reason `frozen` (ADR-025,
  "A frozen repository"). A renamed namespace answers under its old name with
  `error namespace-renamed` and 404. The bytes of a namespace are the bound `namespace` of
  `too-large` with 413.

### The release of an old name and the visibility as built

*(STEMMA-364)* ADR-030 decides both (decisions 20 to 23); the core and the client build them, and
the hub answers them in its own repository.

- **The release.** `Act::NameRelease` is the eleventh kind, submitted with the other statements
  of an owner. The fold keeps the released names of the namespace and of each repository and
  removes them from the taken names, so a later rename or creation may give the name again; a
  rename of the same namespace or repository that does takes it off its released names.
  `namespace::Refused` gains `not-old-name <name>` and `lapsed -`. The command is
  `stemma namespace release` (chapter 12), and `namespace show` names the released names.
- **The visibility.** A statement of the repository of the new kind `visibility` (ADR-025),
  with `visibility public|private` and `previous`, the hash of the last held visibility statement
  or `-`. The hub passes the own visibility and "private only" to the accepting operation; the
  core finds the last visibility statement among the held statements itself. The refusals are
  `previous`, `unchanged`, and `private-only` in `statement-refused`. The command is
  `stemma remote visibility` (chapter 12). The list of repositories keeps its format and names the
  own visibility.
- **A namespace repository is never public** *(STEMMA-410)*. The client tells it by its address:
  the last component is the reserved name `namespace` (`RemoteAddress::names_namespace_repository`),
  which no other repository can have. It reads the path as a hub or a proxy may resolve it:
  percent-decoded as a whole (so `%2F` separates too), split at `/` and `\`, with `.` and `..`
  resolved, and without regard to case. `Repository::submit_visibility` refuses a change to public
  of such a remote with `SubmitError::NamespaceRepository` before anything is sent, and
  `stemma remote visibility` refuses it before the sign-in, with exit code 1. A change to private
  goes to the hub as before. *(STEMMA-414)* The accepting operation refuses it as well, for a
  client of another making or an older `stemma`: the hub passes
  `AcceptContext::with_namespace_repository`, which the founding commit reads already, and
  `accept_statement` refuses a change to public with `namespace-repository -` (403) before the
  lock, whoever signs it, also while "private only" is lifted. `CurrentVisibility` keeps its two
  fields. `stemma remote visibility` names the reason with exit code 1, behind its own check.
  The refusal takes effect once the hub passes the context (STEMMA-411). A client older than the
  reason cannot read it and reports an answer that it cannot read; the hub holds nothing either
  way.

## Consequences

- A course is a namespace: the teacher owns the namespace repository, sets the namespace policy
  and may demand to be an owner of every repository of the course.
- The policy format gets the line that demands the owners of the namespace, and rule 8 of ADR-004
  names one more file, which is a level 3 change of the core.
- New types of proof arise: the reservation of a namespace, the grant and its withdrawal, the
  rename, the deletion and its restoration, the freeze and its lifting, "private only", the
  release of an old name, and the visibility of a repository (ADR-030).
- A change of the owners of a namespace is expensive where the namespace demands them in every
  register.

## Open items

- [x] How a level 3 change is approved in a namespace repository with a single human owner. The
      rule of phase 4 applies unchanged and is workable when an agent of the teacher writes the
      change (STEMMA-311, "The namespace policy as built").
- [ ] The change of a namespace by a repository. The model does not rule it out, because the ID
      stays, but it would need the consent of both sides and changes the namespace policy that
      holds without a commit.
- [x] Whether an owner may make the namespace repository itself public with a statement
      `visibility` (ADR-030, decision 22). No: a namespace repository is never public
      (2026-12-16, STEMMA-410, see "A namespace repository holds the rules").
- [x] The refusal by the hub of a change to public of a namespace repository: the reason
      `namespace-repository -` of `statement-refused`, and the context of the accepting
      operation that names a namespace repository (`with_namespace_repository`, not a field of
      `CurrentVisibility`). Built in the core by STEMMA-414; the hub passes the context with
      STEMMA-411.
- [ ] A list of refused attempts per namespace (trigger: a course asks for it).
- [ ] The settings of a hub (who may create a namespace, the bounds, the grace periods) and its
      file formats belong to stemma-hub.
- [ ] The hub side of the statements of a namespace: the window of a reservation and the hashes
      it keeps, the answers to a release of an old name and to the replay of a lapsed
      reservation (ADR-030, decisions 20 and 21), and the deletion of a namespace (STEMMA-298
      and STEMMA-364 built the core side). The endpoint and the error message for the list are
      built (STEMMA-360, ADR-030).
- [ ] The lines of the list of statements for a sender that is no owner: it might see the
      statements that concern its own account (ADR-030, decision 10). Not decided.
