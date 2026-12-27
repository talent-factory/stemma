# Stemma

Stemma is a version control system for humans and agents. Its core records content, history, and
every change to its pointers, together with the actor who made it.

Each term names the German word that the book uses in parentheses. The book's terminology table
in `docs/agents/book-style.md` lists the same pairs.

What an entry says about a hub, a remote, a namespace, or "from phase 5 on" is decided
(ADR-022 to ADR-027); chapter 8 of the book lists what is built.

## Content and history

**Object**:
An immutable piece of content in the store, addressed by the hash of its encoding. It is a blob,
a tree, or a commit. (Objekt)
_Avoid_: Record, item

**Object ID**:
The hash of an object's encoding with the algorithm as prefix, such as `b3:` for BLAKE3.
(Objekt-ID)
_Avoid_: SHA, checksum

**Content addressing**:
Storing an object under the hash of its encoding, so that equal content is stored once and a
changed byte is found on read. (Inhaltsadressierung)
_Avoid_: Hash storage

**Merkle graph**:
The directed acyclic graph of trees and commits that name their parts by object ID, so that an
ID fixes everything it reaches. (Merkle-Graph)
_Avoid_: Merkle tree (for the commit graph), hash tree

**Atomic replacement**:
Writing a file under a temporary name, flushing it, renaming or linking it to its path, and
flushing the directory, so that the path names the complete old or the complete new content.
(atomares Ersetzen)
_Avoid_: Atomic write (for the whole procedure)

**Blob**:
An object that holds the content of one file. (Blob)
_Avoid_: File object

**Tree**:
An object that lists the entries of one directory by name, mode, and object ID. (Tree, Baum)
_Avoid_: Directory object

**Commit**:
An object that names a tree, its parents, a change ID, an actor, a time, and a message. (Commit)
_Avoid_: Revision, changeset

**Change ID**:
A random identifier that a commit keeps when the same change is rewritten. (Change-ID)
_Avoid_: Change hash

**History**:
The graph of commits and their parents. (Verlauf)
_Avoid_: Historie, log (for the commit graph)

**Merge base**:
A best common ancestor of two commits: a commit that both have as an ancestor (each counts as its
own) and that is no ancestor of another such commit. There can be none, one, or several.
(Merge-Basis)
_Avoid_: Common ancestor (alone), fork point

**Generation number**:
The length of the longest path from a commit to a root of the history: 0 for a root, otherwise
one more than the greatest generation number of the parents. It is derived data and orders the
search for the merge base. (Generationsnummer)
_Avoid_: Depth, height

**Criss-cross merge**:
A history in which two merges each take in the other side, so that the two commits have several
merge bases. (Criss-Cross-Merge)

**Conflict**:
A state that two or more changes made to the same place and that nothing has decided. It is data
in the commit, a sum of trees, and not a mark in a file (ADR-005). (Konflikt)
_Avoid_: Merge conflict (alone), marker conflict

**Sum of trees**:
The list of trees of a conflict as add, remove, add, and so on: take the first tree, and apply
the change from each removed tree to the added tree after it. Equal added and removed terms
cancel, so a conflict never nests. One tree is no conflict. (Summe von Trees)
_Avoid_: Merge list, tree list (for the algebra)

**Conflict view**:
The one tree that shows a commit with an open conflict to the working directory, `status`,
`diff`, and the checkout layer: at each conflicted path a file with the text of the markers, at
every other path its value. A snapshot keeps a conflicted path only if its file equals that text;
any other text resolves the path. (Konfliktansicht)
_Avoid_: Marker file, conflict tree

**Tree merge**:
The merge of two commits as a function on their trees: it sums the trees of the two commits and of
their merge bases, decides every path, and returns a sum of trees, which is one tree if nothing
conflicts. It writes blobs and trees, and no commit and no pointer. (Tree-Merge)
_Avoid_: Merge (alone, for this function)

**Line merge**:
The merge of the contents of one file. The lines of the base that every comparison with the base
matches (_fixed lines_, Fixzeilen) divide the file into pieces (_Zwischenstücke_), and each piece
is decided as a sum of its own. One undecided piece makes the whole file a conflict. (Zeilen-Merge)
_Avoid_: Text merge, anchor (the anchor is a number and a hash of the log)

**Merge commit**:
A commit with two parents, made by `merge` when neither side is an ancestor of the other. (Merge-Commit)

**Fast-forward**:
A merge in which the branch moves to the tip of the other side and no commit is made. (Fast-Forward)

**Rebase**:
The commits of a branch are written again on a new target; the working-copy commit moves with
them. (Rebase, neu aufspielen)

**Term**:
One tree in a sum of trees, added or removed. (Term)

**Merge gate**:
The rule that decides whether a change lands on `main`. It reads the tip of `main`, merges the
change onto it, applies the rule of the risk level to the check results it holds, and moves
`main` by compare and swap; a conflict never lands (ADR-019). (Merge-Gate)
_Avoid_: Merge queue (a queue holds a lock while it tests)

**Check result**:
A statement that the tree of one commit passed or failed a set of tests, together with the tip of
`main` that the commit was merged onto for the test. (Prüfergebnis)
_Avoid_: Build status

**Verified tip**:
The newest commit of `main` that a finished run of the checks covered. The commits after it are the
unverified window. (geprüfte Spitze)

**Unverified window**:
The commits of `main` after the verified tip. Its size is bounded by `max-unverified` of the policy
(10 by default) plus what lands during one run; at that size all merges wait until a run on the tip
has started; the repairing change is exempt. The log records finished runs only, so the gate waits
until a finished run covers a newer commit. (Fenster ungeprüfter Commits)

**Reservation**:
The claim that a change of level 2 or 3 gets after `N` invalidated runs in a row (3 by default),
so that every other change, except the repair of a red tip, waits until it is merged, failed, or
closed. A run is invalidated when `main` moved while it ran. The reservation ends after twice the
duration of its last check run; at most one exists. The log has no start of a run, so the duration
is the time since the entry before it, and a reservation lasts one hour at most. (Reservierung)

**Check run**:
One execution of the tests on one commit. Its recorded outcome is a check result; a run on the tip
of `main` itself has no base. (Prüfung, Lauf)
_Avoid_: Build

**Last green tip**:
The newest commit of `main` that a finished run without a base covered with success. A later
failed run on the same commit does not undo it; the gate then looks for the first red tip.
(letzte grüne Spitze)

**Red tip**:
The oldest commit after the last green tip that a finished run covered with failure. While the
newest verified commit is red, a change of level 2 or 3 lands only if it repairs a commit after the
last green tip, up to and including the red tip. (rote Spitze)
_Avoid_: Broken main

**Bound**:
A rule of the merge gate that makes a change wait: the pause at a red tip, the window of unverified
commits, and the reservation. The policy sets the values of the last two; changing them is level 3.
(Schranke)
_Avoid_: Limit

**Preview of the verdict**:
What the gate on a hub would decide now for an open pull request: the tree that the merge commit
must have, that `main` holds the change already, or the reason of the refusal. It writes nothing
and is no approval; the gate decides again when the move of `main` arrives (ADR-031). (Vorschau
des Urteils)
_Avoid_: Dry run, pre-approval

**Approval**:
A reviewer signs the head of a pull request. It binds that head, so a new commit on the branch
voids it, and a reviewer never approves their own work. The signed part is a statement that
names the pull request by the hash of its opening, and the entry `pr-approve` names the hash of
that statement (ADR-025). (Freigabe)
_Avoid_: Review (for the entry)

**Head of a pull request**:
The commit at the tip of the branch when the pull request was opened or approved. A clone
without a branch of that name reads the head of a pull request of a hub from the remote
reference `remotes/<remote>/heads/<branch>`. (Kopf)

**Clean merge**:
A tree merge that returns one tree, not a sum of several. (sauberer Merge)
_Avoid_: Trivial merge

**Semantic conflict**:
Two changes that merge cleanly and break each other; only a run of the checks on the merged tip
finds it. (semantischer Konflikt)
_Avoid_: Logical conflict

## Working copy

**Working directory**:
The directory on disk that holds the files of a repository and its `.stemma` folder.
(Arbeitsverzeichnis)
_Avoid_: Working folder, Arbeitsordner

**Working copy**:
The editable state of a repository, recorded as a commit. (Arbeitskopie)
_Avoid_: Checkout, workspace

**Working-copy commit**:
The commit that holds the state of the working directory; every command replaces it with a new
one when a tracked file changed. (Working-Copy-Commit)
_Avoid_: Arbeitskopie-Commit, WC commit, draft commit

**Snapshot**:
Recording the tracked files of the working directory into the working-copy commit. (Snapshot)
_Avoid_: Schnappschuss, autosave

**Worktree**:
An additional working directory of a repository, with its own HEAD, working-copy commit, and
owner. The working directory of the repository itself is the main worktree. (Worktree)
_Avoid_: Workspace, second checkout

**Owner of the working copy**:
The one actor whose changes a snapshot saves; another actor takes the working copy over
explicitly (ADR-010). (Eigentümer der Arbeitskopie)
_Avoid_: Owner (of a file in the file system)

**Tracked file**:
A file that the tree of the working-copy commit lists, and that a snapshot therefore saves.
(verfolgte Datei)
_Avoid_: Staged file, added file

**Untracked file**:
A file in the working directory that the tree of the working-copy commit does not list and the
exclusion file does not exclude; `status` shows it with `?`. (unverfolgte Datei)
_Avoid_: New file, unstaged file

**Exclusion file**:
The file `.stemmaignore`, whose patterns keep paths out of `track` and out of the untracked files
of `status`. (Ausschlussdatei)
_Avoid_: Ignore list

## Pointers and the operation log

**Pointer**:
A name for a commit: a branch, HEAD, a tag (which never moves), or the reference to the
working-copy commit.
(Zeiger)
_Avoid_: Ref (in prose)

**Branch**:
A pointer to a commit that moves forward with each `commit`. (Branch)

**HEAD**:
The pointer that names the current branch. (HEAD)

**Move**:
Setting a pointer from an old value to a new one. (Zeigerbewegung)
_Avoid_: Zug, update (of a pointer)

**Reference lock**:
The file `refs.lock` with an operating system lock on `refs.lock.guard`; a command that writes
holds it from its first object to its last move, so only one command writes at a time.
(Sperre der Referenzen)
_Avoid_: Lock (in prose), mutex

**Orphaned lock**:
A reference lock whose holder ended without releasing it (`kill -9`, a crash): `refs.lock` stays,
but the operating system lock on `refs.lock.guard` is free. The next command of the same host
that writes takes it over; while the journal of a purge exists, only `purge --resume` and
`--abort` do. (verwaiste Sperre)
_Avoid_: dead lock, stale lock (in prose)

**Operation**:
One command's change to the pointers of a repository, recorded as one entry. (Operation)

**Operation log**:
The local, numbered record of every operation, kept outside the history. (Operation Log)
_Avoid_: Operationslog, journal, reflog

**Entry**:
One record of the operation log: the operation, its actor and time, and the old and new value of
each pointer it moves. (Eintrag)
_Avoid_: Logeintrag, event

**Write-ahead rule**:
An entry is written and flushed before the pointer that it names moves, so every value a pointer
had is the old or new value of an entry, as long as only the core moves pointers and no purge
ran: a purge moves pointers to rewritten commits without naming them (ADR-014).
(Write-Ahead-Regel)
_Avoid_: Write-Ahead-Log (for the operation log)

**Outcome**:
Whether the moves of an entry took effect, as far as the log can tell. (Ausgang)

**Hash chain**:
The link from each entry to the hash of the entry before it. (Hash-Kette)

**Anchor**:
The number and hash of an entry of a chain, kept by someone who does not write that chain, to
detect a rewritten chain. It names both directions: a hub confirms the anchor of the tip of an
operation log, and the receipt of a ref update is an anchor of the record of the hub that the
clone holds (ADR-011, ADR-026). (Anker)

**Stub**:
An entry whose operation and object IDs were removed, keeping its number, time, and actor.
(Stub)
_Avoid_: Tombstone, deleted entry

**Restore**:
An operation that puts the old values of an entry's pointers and the matching files back.
(Restore)
_Avoid_: Undo, revert

**Purge**:
An operation that removes a blob from every commit that holds it and from the operation log.
On a hub it is the one move of `main` past the gate: a human owner submits a purge statement
(the old tip, the new tip, a reason) and sends the ref update that names its hash (ADR-014,
ADR-025). (Purge)
_Avoid_: Delete, scrub

**Journal**:
The record of a purge in progress, from which it resumes or aborts, and the record of a fetch in
progress, which names the commits that arrived completely so that the next fetch resumes.
(Journal)
_Avoid_: Operation log (for this record)

**Root (of a purge)**:
A commit from which the plan of a purge starts its walk: the working-copy commit, a branch, a
detached HEAD, or a commit that an entry of the log names. (Wurzel)

**Memo**:
The hash table in which the plan of a purge keeps the rewritten version of every tree and commit
it has seen, so that each is rewritten once. (Memo)

**Undo, redo (of a purge)**:
The terms of database recovery for the two directions of the journal: `--abort` removes the new
objects before the `purge` entry (undo), `--resume` finishes the steps after it (redo). Used only
in this sense, never for a restore. (Undo, Redo)

**Commit record**:
In database recovery, the log record that completes a transaction; the `purge` entry plays its
role for a purge. (Commit-Satz)
_Avoid_: Commit (for this record)

**Retention**:
The rule for how many snapshot entries the operation log keeps. (Aufbewahrung)

**Call log**:
The local, hash-chained record of every call through the agent interface, reads included: the
actor, the operation, the exit code, and the entries of the operation log that the call wrote,
kept next to the operation log and never exchanged (ADR-037). (Aufrufprotokoll)
_Avoid_: Audit log, operation log (for this record)

**Limit per actor**:
The number of calls, and of writes among them, that one actor may make through the agent
interface in a minute and in an hour, counted from the call log and set by the policy of the
repository within bounds of the code; the policy may also set one for all agents of a sponsor. A
brake on a loop, not a boundary (ADR-038). (Aufruflimit)
_Avoid_: Rate limit, quota (for this limit)

**Cause**:
The object that a failure of the agent interface, and of a command with `--json`, carries next
to its exit code in the cases of ADR-039: a `kind`, such as `stale`, `lease-held` or `locked`,
and the fields of that kind, so that a caller tells the cases of one code apart without reading
the message. The cause of an error in the general sense, such as the source chain of an error,
is not meant. (Ursachenangabe)
_Avoid_: Error code, reason (for this object)

**Agent interface**:
The way an agent reaches the operations of Stemma through defined tools: the API layer and the
MCP server on it, as opposed to the command line that an agent may also run in a shell
(ADR-034). (Agenten-Schnittstelle)
_Avoid_: Agent API, bot interface

**API layer**:
The crate `stemma-api` that holds, for every operation of the command line, the request, the
result, the call into the core, the JSON encoding of the result, and the mapping of a failure to
its exit code; the command line and the MCP server call it as a library, each in its own process
(ADR-034). (API-Schicht)
_Avoid_: API server (for the layer), backend

**MCP server**:
The program `stemma-mcp` that offers the operations of the API layer as tools over the Model
Context Protocol; a client starts it as a subprocess over stdio, one process per client, bound
at its start to one working copy and one actor (ADR-034, ADR-035). (MCP-Server)
_Avoid_: MCP adapter (in prose), agent server

**Tool**:
One operation of the API layer as the MCP server offers it, with a name, an input schema, and
hints; a command whose forms read and write becomes several tools (ADR-035). (Werkzeug)
_Avoid_: Function, endpoint (for a tool)

**Envelope**:
The object that every answer of a tool is: `schema`, the exit code, the result of `--json`, the
message, and the fields `truncated`, `cause`, and `limit` where they apply (ADR-035, ADR-038,
ADR-039). (Umschlag)
_Avoid_: Wrapper, response object

**Process identifier**:
The 128 random bits that the MCP server draws at its start and writes into every entry of the
call log, so that the calls of one process stay together (ADR-037). (Prozesskennung)
_Avoid_: Session, PID (for this value)

## Actors and permissions

**Actor**:
The human or agent on whose behalf an operation runs. (Akteur)
_Avoid_: User, author (for an agent)

**Agent**:
An actor that is a program, named with its model, session, and sponsor. (Agent)
_Avoid_: Bot

**Authorizer**:
The component that decides whether an actor may run an operation on a target; the core asks it
before every operation that changes a repository or plans a change. (Autorisierer)

**Actor register**:
The file in a repository that binds each actor identity, human or agent, to its public keys. It
is the trust anchor for proofs. (Akteursregister)
_Avoid_: Keyring, user list

**Proof**:
A signature of a record by the key that the actor register binds to the acting identity. Only the
operations whose rule depends on who acts need one. (Beweis)
_Avoid_: Login, session, token

**Open mode**:
The state of a repository without an actor register: the actor is a claim that the log records and
nobody checks. A repository leaves it once and cannot go back. (Offener Modus)

**Retired key**:
A key that the actor register no longer allows for new records; the records it signed before stay
valid. (Ausgemusterter Schlüssel)
_Avoid_: Expired key

**Revoked key**:
A key that the actor register withdraws because it may be compromised; only the records that stand
in the operation log before the revocation count, and its approvals become void. (Widerrufener
Schlüssel)

**Sponsor**:
The human who is accountable for an agent's actions. The sponsor co-signs the register entry of the
agent, and revoking a key of the sponsor revokes the keys of their agents. (Sponsor)
_Avoid_: Owner, principal

**Co-signature**:
The signature of a sponsor over the register entry of an agent: the agent, its role, and the
sponsor. The owner who changes the register signs the entry by approving the commit. (Mitzeichnung)

**Lease**:
The time-limited right of one actor to write to a branch. The core enforces it, every writing
operation renews it, and it lasts 60 minutes by default. (Lease)
_Avoid_: Lock (for a branch)

**Write owner**:
The one actor that holds the lease of a branch and may write to it. On a hub it is the actor of
the last record entry of that branch name, with a lease that runs from the time of the hub in
that entry; a branch that was deleted has none (ADR-025). (Schreibinhaber)
_Avoid_: Owner of a branch

**Owner override**:
Taking a branch over before its lease expires. Only a human with the owner role may do it, signed
and with a reason; it leaves an entry in the operation log that names no commit, so the purge never
touches it, and it never bypasses the merge gate. On a hub it is a signed statement that every
reader of the repository sees (ADR-027). (Owner-Override)

**Pull request**:
The request of a write owner to merge a branch into `main`. It has no object of its own: its
evidence is signed statements, and its state (open, merged, closed) is what the statements and
the entry of its merge add up to. The hash of the signed opening names it in every clone and on
a hub; the number of its `pr-open` entry is its name in the log of one clone, which the commands
show. An ended pull request is final, so the next one of a branch needs a new head (ADR-025).
(Pull Request)
_Avoid_: Merge request

**Risk level**:
A level from 0 to 3 that decides how many independent reviews a change needs. (Risikostufe)
_Avoid_: Severity, tier

**Policy**:
The rules of a repository, including its risk levels per path, in the file `.stemma-policy` of
the base commit. Where a repository belongs to a namespace, its policy and the namespace policy
are both evaluated and the stricter counts (ADR-027). (Policy)

**Policy floor**:
A minimum risk level in the policy that cannot be lowered. The policy file, the register files
and the file of a namespace policy are always level 3. (Mindeststufe)
_Avoid_: Boden

**Token key**:
A key of the type `sk-ssh-ed25519@openssh.com`, the type for a key whose private part lies on a
hardware token. The verifier demands the flag "user present" on every signature of such a key, so
a process cannot use a key on a token without a touch. The type does not prove that the key lies
on hardware (ADR-020). A register that holds one has version 3 (ADR-009). Not the token of a hub.
(Hardware-Schlüssel)
_Avoid_: Security key, FIDO key

## Network and hub

The terms of this section belong to phase 5 and are decided in ADR-022 to ADR-027. Chapter 8 of the
book lists what the core and the client build; the hub itself is the project stemma-hub.

**Clone**:
A repository on the machine of an actor, with the full object store and a working copy
(ADR-015). It may know a remote. (Klon)

**Hub**:
A server that stores repositories and enforces their rules in addition to the local enforcement.
It accepts ref updates, writes their record, keeps the statements and the anchors, and never
merges and never signs for an actor. A hub is known by its address and its key. It is built in
stemma-hub, not in this repository. (Hub)
_Avoid_: Server (for the role), origin

**Stemmata**:
The plural of Stemma, as a name for the hub: the place where the family trees of many projects
come together. It explains the name only; the term in use is Hub. The domain of the project,
`stemmata.dev`, is named after the plural, which says nothing about where a hub runs. The project
and the program are always called Stemma and `stemma`. (Stemmata)
_Avoid_: Stemmata (for the program or the project)

**Remote**:
A repository on a hub as a clone knows it: a name, the address, the repository ID, and the pinned
key of the hub, kept in one file per remote, `.stemma/remotes/<name>` (ADR-009). A remote is
always a hub: a clone never accepts a push and is never the authority
over a shared branch. (Remote)

**Remote reference**:
The state of a branch or a tag on a hub as the clone last saw it: the commit and the record entry.
Only `fetch` and `push` move it (ADR-008). Its qualified name is `remotes/<remote>/heads/<name>`
or `remotes/<remote>/tags/<name>`. (Remote-Referenz)
_Avoid_: Remote-tracking branch

**Bare repository**:
A repository without a working copy, `HEAD`, index, and operation log, as a hub holds it
(ADR-009). (Bare-Repository)

**Transport**:
The trait of the core through which `fetch` and `push` exchange messages. It is pure I/O; the
HTTP client in `stemma-remote` and an in-memory variant for tests implement it (ADR-022).
(Transport)

**Protocol version**:
The number `stemma-protocol <n>`, the first line of every message between a clone and a hub. It is
independent of the repository format. The first number is 1, and from the first release that
carries the protocol on, every change of a message is a new number (ADR-023). (Protokollversion)

**Object stream**:
The body of a fetch or an upload: whole objects in the encoding of the store, ancestors first,
without deltas (ADR-023). (Objektstrom)
_Avoid_: Pack

**Account**:
A name on a hub with a set of public keys and no secret of its own. It is needed only above a
repository: to create one, for a namespace, and to read without a register entry. An agent has
none (ADR-024). (Konto)
_Avoid_: User, login

**Identity provider**:
The OIDC service that proves the human behind an account to a hub. The hub is its client and runs
the device flow of RFC 8628 when a key is bound to an account or removed from it; the client of
stemma never speaks to it and never sees one of its tokens (ADR-024). (Identitätsanbieter)
_Avoid_: Login provider, IdP (in prose)

**Handle**:
The opaque value that a hub issues for a binding or a removal of a key that runs, and that the
client polls with. The hub maps it in memory to the device code of the identity provider, which
never leaves the hub. It proves nothing and is kept out of every output, as the token is
(ADR-030). (Handle)
_Avoid_: Device code, session

**Sign-in**:
The signed challenge that yields a token, once per command (ADR-024). (Anmeldung)
_Avoid_: Login

**Upload**:
The first step of a push: the object stream goes to the hub, which stores the objects unnamed
until a ref update names them (ADR-023). (Upload)

**Challenge**:
The message of a hub for a sign-in: its address and a nonce. The key of the sender signs both
once per command, so the signature is bound to the address of the hub. It yields a token
(ADR-024). (Challenge)

**Token**:
A short-lived credential of a hub that says which key speaks. It is transport: it never enters a
repository and is no proof (ADR-024). (Token)
_Avoid_: Session, proof

**Ref update**:
A signed request of an actor to move, create, or delete one or several references on a hub, all
or nothing. It names per reference the last record entry of that name, so it counts once
(ADR-025). (Ref-Update)
_Avoid_: Push (for the signed request)

**Record of ref updates**:
The hash chain of all accepted ref updates of a repository, written and signed by the hub alone.
It fixes the order across all references and keeps no commit alive (ADR-025). (Aufzeichnung der
Ref-Updates)
_Avoid_: Reflog, protocol, journal

**Record entry**:
One entry of the record: the ref update of the actor as received, with its signature, the lines
of the hub (number, time, register commit, policy commits, whether each move was a fast-forward,
the actor, the hash of the previous entry), and the signature of the hub. (Eintrag der
Aufzeichnung)

**Receipt**:
The record entry that a hub returns for an accepted ref update. The clone checks it and only then
moves its remote references; it is an anchor of the record. (Quittung)

**Statement**:
A signed proof that stands on its own and binds a repository, not the log of a clone: the opening
of a pull request, an approval, a check result, a closing, an owner override, a purge of `main`,
and the statements of a namespace owner. A clone and a hub fold the same statements with one
function (ADR-025). The first six are built, the purge on a hub only; a clone keeps the others
in its set of statements, and the entry of the log that names the hash of one gives it its
number, its time, and its actor.
In the open mode a statement carries no key and no signature and counts only there.
The statements of a namespace are built as well; they are always signed, bind the hub and the
namespace instead of a repository, and a hub keeps them in a list per namespace (ADR-027).
(signierte Erklärung)
_Avoid_: Claim, attestation

**Set of statements**:
The statements that a clone or a hub holds, one file per statement, named by its hash. It has no
order of its own: the entries of the log order it in a clone, the lines of the hub on a hub
(ADR-009, ADR-025). (Menge der Erklärungen)

**Lines of the hub**:
What a hub adds when it accepts something, signed with the key of the hub. For a record entry: a
running number, its time, the register commit, the policy commits, whether each move was a
fast-forward, the actor, and the hash of the previous entry. For a statement: a running number,
its time, the register commit, the number of the last record entry, and the actor; the statement
with these lines is a held statement (ADR-025). (Zeilen des Hubs)

**Order of the hub**:
The order that the numbers in the lines of the hub fix across clones. A revocation acts from the
record entry that moves `main` to it, and a statement lies before it if its lines name a smaller
record number (ADR-026). (Ordnung des Hubs)

**Accepting operation**:
The operation of the core that judges a ref update or a statement on a bare repository and fixes
the order of the checks, so that a hub composes none itself (ADR-025). For a ref update it writes
the record entry, moves the references, all or none, and returns the receipt or a typed refusal;
for a statement it keeps the statement with the lines of the hub and returns it, or a typed
refusal. (annehmende Operation)

**Key of the hub**:
The one Ed25519 key of a hub instance. It signs only what the hub itself says (record entries,
the lines of the hub, confirmations of an anchor), never for an actor; a clone pins it in the
configuration of the remote (ADR-026). (Schlüssel des Hubs)

**Confirmation (of an anchor)**:
The signed answer of a hub to an anchor of an operation log; it names the time of the hub and the
number of the last record entry (ADR-026). (Bestätigung)

**Log ID**:
The random ID of the operation log of one `.stemma`. A hub keeps anchors per repository and log
ID (ADR-026). (Log-ID)

**Namespace**:
A flat group of repositories on a hub with an ID, a name, and one namespace policy, such as an
organisation, a course, or a project. The address of a repository is
`<hub>/<namespace>/<repository>` (ADR-027). (Namespace)
_Avoid_: Organisation, group (as a type)

**Namespace repository**:
The one Stemma repository of a namespace that holds its register and the namespace policy. The
human owners of its register are the owners of the namespace. It has the reserved name
`namespace`. Being able to read a public repository of the namespace gives no right to read it
(ADR-027). (Namespace-Repository)

**Namespace policy**:
A policy file in the namespace repository that holds for every repository of the namespace. It is
combined with the policy of a repository by the maximum, so it can only raise, and it is always
level 3 (ADR-027). (Namespace-Policy)

**Founding commit**:
The commit of the first push into a namespace repository, with which the namespace comes into
being. It holds the actor register with the key of the reservation as owner, `.stemma-policy`,
and `.stemma-namespace-policy`; without one of them the hub refuses the push (ADR-027).
(Gründungs-Commit)

**Grant**:
The right `create` or `read` that an owner of a namespace gives to an account with a signed
statement (ADR-027). The grants of a namespace are the fold of its held statements in the
order of the hub; its owners hold both rights without one. (Gewährung)

**Freeze**:
The state in which a hub refuses every ref update and every statement to a repository while
reading goes on. An owner of the namespace sets and lifts it with a signed statement; no role of
the namespace sets a repository back (ADR-027). (Einfrieren)

**Operator**:
Whoever runs a hub. The operator can block a key and set bounds, and can change no register.
(Betreiber)

## Behaviour

**Strict reader**:
A reader that accepts only what the writer would have written, so that every object has exactly
one encoding. (strenger Leser)
_Avoid_: Validating parser

**Plan**:
What a command would change, shown without writing anything: `purge` without `--apply`, and
`op restore --dry-run`. (Plan)
_Avoid_: Preview, simulation

**Best effort**:
A step whose failure does not fail the command; the next command tries again.
(nach bestem Bemühen)
_Avoid_: auf Verdacht

**Derived data**:
A value that is a function of a commit and its ancestors, such as a blame or an index of the log,
kept in the cache `.stemma/derived/` outside the object model. It can be deleted and computed
again, and a purge removes it (ADR-017). (abgeleitete Daten)
_Avoid_: Index (for the cache as a whole), metadata

## Diff

**Hunk**:
A group of changes of an edit script together with the unchanged lines around it. Changes whose
context lines overlap or touch share one hunk. (Hunk)
_Avoid_: Chunk, block

**Context line**:
An unchanged line that a hunk shows before or after a change. The diff uses three. (Kontextzeile)

**Change group**:
A maximal run of changed lines on one side of a diff. The slide step moves a group along the
unchanged lines that equal its edge lines. (Änderungsgruppe)
_Avoid_: Change block

**Side of a diff**:
One of the two compared versions, the old and the new. A side is a commit, or the
working-copy commit as it stands after a snapshot. (Seite eines Diffs)

**Pager**:
The program named in `PAGER` that shows the coloured output of `diff` page by page on a terminal.
(Pager)

**Terminal interface**:
The read-only view of `diff --tui` in the crate `stemma-tui`, which browses the files and hunks of
a diff (ADR-016). (Terminal-Oberfläche, TUI)
_Avoid_: display
