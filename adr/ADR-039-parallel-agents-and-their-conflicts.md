# ADR-039: Parallel agents and their conflicts

**Status:** Accepted

**Amends:** ADR-018, ADR-034, ADR-035

Proposed in STEMMA-426, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 to ADR-037 and the research note `docs/research/agent-interfaces.md` (STEMMA-420). It
answers the third open question of chapter 9, the behaviour on conflicts
between agents that work at the same time, and the question that ADR-034 leaves to it (its
consequences): whether the server refuses a second actor on a working copy. The closing task of
the map carries the decision into chapter 9 and creates the slices. It amends ADR-034, decision
5, and ADR-035, decision 6, in one point each: the server checks the owner of the working copy at
its start (decision 2), and the envelope gets a field `cause`, which never enters `result`
(decisions 3 and 4). It amends ADR-018 in
one point: a command with `--json` writes the cause of a failure as an object (decision 4). Each
of the three notes the amendment in its history.
Accepted by the author on 2026-12-29, with the slice STEMMA-489. Built by then: the mapping of the
failures to a cause in `stemma-api` (`crates/stemma-api/src/cause.rs`) and the line of `--json`
in the CLI (STEMMA-478), the check of the owner at the start of the server (STEMMA-480), and the
field `cause` in the envelope of `stemma-mcp` and in the `outputSchema` of each tool, whose
description, like those of `status` and `commit`, names the next step for the kinds that the
five tools meet: `locked`, `stale`, and `not-owner` (decision 8; STEMMA-489). The steps for the
other kinds come with the tools that meet them.
Amended on 2026-12-30 with STEMMA-490, with the approval of the author, in one point that a
review of STEMMA-489 found: the lock of the call log (`calls.lock`, ADR-037) that another process
held for longer than one second failed with code 6 but without a cause, while a held lock of the
references gave `locked`. Two servers of parallel agents that write the call log at once are a
case of this ADR, so `Locked` of the call log is a further source of `locked` in the table of
decision 3, with `file` naming `calls.lock`.
Amended on 2026-12-31 with STEMMA-492, with the approval of the author, in one point that a
review of STEMMA-490 found: `locked` was the same for a lock that a running call holds and for a
lock that stemma cannot tell waiting releases (one that a command on another host made, a lock
file of another form, perhaps left from a crash, or a lock whose guard could not be taken), and
the step of decision 8 told the agent to call again a few times in both. `locked` gets the field `retry`
(decision 3), and the step tells the agent to report at once when it is false (decision 8). A
new field comes without a new `schema`.

## Context

ADR-034 runs one server process per client, bound at its start to one working copy and one
actor, without state between two requests; a request takes the lock of the references as one
command of the CLI would, and a held lock is answered at once with code 6. ADR-035 offers one tool
per operation and answers each call with the envelope `{"schema", "code", "result", "message",
"truncated"}`; the adapter does not retry, and the descriptions tell the model that 6 means
"retry later", 5 "damage, do not retry", and 3 "made, but not finished". ADR-036 gives the agent
its register key as its only credential, and ADR-037 records every call.

Stemma already decides locally against the approach of Jujutsu, which accepts concurrent
operations and merges them afterwards (research note, section 6). What holds:

- **One lock for the references.** A change takes `refs.lock` for its check, its comparison, and
  its write, fails at once with `Locked` if the lock is held, and does not wait (ADR-008). The
  writer of the operation log that loses every race for a number fails with `Contended`. Both are
  code 6 (ADR-018).
- **A reference moves by compare and swap.** `update_branch(name, expected, new, ...)` fails with
  `Stale` if the branch is no longer at `expected`, and HEAD and the working-copy commit have the
  same swap (`StaleHead`, `StaleWorkingCopy`, ADR-008). `commit` fails with `BranchMoved` if the
  branch is not at the parent of the working-copy commit, and names `rebase` as the way to bring
  the two together (ADR-010). All of them are code 1.
- **A branch is checked out in one worktree at most.** A `switch` to a branch that another
  worktree has checked out fails with `CheckedOut`, which names that worktree (ADR-009); code 1.
  Two agents in two worktrees therefore never have the same branch checked out.
- **One write owner per branch, as a target.** ADR-004 (rule 1) lets the first writing operation
  on a branch take its lease and every later one renew it, in a repository whose register lists
  more than one actor; there is no lease in open mode and none on a protected branch. Today only
  `lease take` and `lease override` take a lease, and `commit`, `track`, and the commands that
  move a pointer neither take nor check one (chapter 7). Locally an agent meets the lease in two
  places: `lease take`, which fails with `Held` when another actor holds a valid lease and names
  the holder and the end of the lease, and `pr open`, which needs a valid lease of the caller
  and fails with `NotWriteOwner`, naming only the branch, whenever the caller holds none: when
  another actor holds it, and also when nobody does or the caller's own lease has expired.
  Only a human with the role owner overrides a lease (ADR-004, rule 2). On a hub the write owner
  of an unprotected branch is the identity of the last record entry of its name, and the hub
  refuses another sender with `leased`, which names that identity of the register and the end of
  the lease by the time of the hub (ADR-025). All of these are code 1.
- **One actor per working copy.** A snapshot saves whatever is in the directory, so a command of
  another actor would save the changes of the owner under its own name. The file `working-copy`
  names its owner, and a command of another actor that would take a snapshot is refused with
  `NotOwner` before it reads a file; an agent is told to stop and ask a human, and is never
  offered `--take-over` (ADR-010). This is code 1.
- **The merge gate is an optimistic loop.** It reads the tip of `main`, merges the change onto
  it, applies the rule of the risk level, and moves `main` by compare and swap; on `Stale`, on
  `Locked`, or when a purge removed its commit, it starts again, and after 8 attempts it gives up
  with `Contended`, code 6. A merge onto the tip that is not clean is refused with `Conflict` and
  goes back to its author, who rebases; after a move of `main`, a check of level 2 or 3 counts no
  longer (`NotChecked`); a head that differs from the opening is `BranchMoved` (ADR-019). These
  leave the pull request open, and a branch has at most one open pull request (`AlreadyOpen`).
  With a hub, the gate repeats its loop across the network, bounded, signs again each time, and
  gives up with a `Contended` of its own (ADR-025). The codes of the gate and of the lease are
  mapped in `stemma-cli` today, not in `stemma-core::failure`.
- **A stale ref update is typed.** A hub answers an update whose `previous` or `old` does not
  match with `stale`, which names every such reference with the hash of its last record entry and
  the commit the hub has, either of which may be absent; the expected value is the one of the
  sender's own update (ADR-025).
- **A conflict is data.** A merge that does not decide a place returns a sum of trees, and a
  commit can hold it; a conflict stops neither a merge nor a rebase nor a switch. `status` and
  `log` show it, and their `--json` has the fields for it (ADR-005, ADR-010, chapter 6).

Two things are missing for an agent. First, every case above but the lock and the two
`Contended` reaches the agent as code 1 and a message: ADR-018 tells a caller that needs to tell
these cases apart to read `--json` or the message, and a failure writes no object in `--json`
(only lines written before it, or the object of a code 3, ADR-018). A model reads the message,
which ADR-018 leaves free to change. Second, ADR-034 does not refuse a second process on a working
copy, and the lock does not stop a snapshot of one actor from saving the changes of another
(ADR-010, ADR-034).

## Decision

1. **The interface does not merge concurrent work behind the agent's back.** The rules above stay
   as they are, and the server adds no state, no queue, and no lock between two requests. The
   agent learns of the other agent through the failure of its own call, and decides the next step
   itself, with the tools it has. Jujutsu's approach is not taken over: it would need an
   operation log that may fork, against the one chain that a hub anchors (ADR-011, ADR-026).
2. **The server refuses another actor on a working copy at its start.** Before it offers a tool, the
   server reads the owner from the file `working-copy`. If an owner is recorded and it is not the
   actor of the process, the server does not start: it writes the message of `NotOwner`, which names
   the owner and tells an agent to ask a human, adds that an agent works in a working copy of its
   own (`stemma worktree add`, run by the human who sets up agents; ADR-035, decision 4), and ends
   with code 1. No tool call has happened, so there is no envelope and no cause. A server with
   `--read-only` starts, as it offers no tool that takes a snapshot (ADR-035, decision 9). A working
   copy without an owner (format 4, or format 5 raised by a purge before its first change) starts
   the server, and its first snapshot records the owner as today. The check is a courtesy: the owner
   can change while the server runs, through a `--take-over` of a human, and every request that
   takes a snapshot is checked again by the core. A second process of the same actor on the same
   working copy is not refused: the log names the right actor, and the server has no state that
   could see the first process (ADR-034, decision 6).
3. **A failure of the cases above carries its cause as data.** The layer `stemma-api` turns these
   failures into an object `cause` with a field `kind` and the fields of that kind, and the
   envelope of ADR-035 gets the field `cause`, present only on a failure that has one. The field
   `code` keeps its value of ADR-018; the cause tells the cases of one code apart, it does not
   replace the code. The first kinds:

   | `kind` | From | Code | Fields |
   |---|---|---|---|
   | `locked` | `Locked` of the references, `Locked` of the call log (amended by STEMMA-490), `Contended` of the log writer | 6 | `file` (the lock file), or none for the log writer; `retry` (amended by STEMMA-492) |
   | `stale` | `Stale`, `StaleHead`, `StaleWorkingCopy`, `BranchMoved` of `commit`, the `stale` answer of a hub | 1 | `refs`: one item per reference with `ref`, `expected`, `found`; for a hub also `remote`, `expected_entry`, and `entry` |
   | `checked-out` | `CheckedOut` | 1 | `branch`, `worktree` |
   | `lease-held` | `Held` of the local lease, the refusal `leased` of a hub | 1 | `branch`, `expires`; `holder` (local) or `identity` and `remote` (hub) |
   | `no-lease` | `NotWriteOwner` of `pr open` | 1 | `branch` |
   | `not-owner` | `NotOwner` of a snapshot | 1 | `owner` |
   | `gate-conflict` | `Conflict` of the merge gate | 1 | `pull`, `tip` |
   | `not-checked` | `NotChecked` of the merge gate | 1 | `pull`, `level`, `tip` |
   | `pull-moved` | `BranchMoved` of the merge gate | 1 | `pull` |
   | `gate-contended` | `Contended` of the merge gate, local or through a hub | 6 | `pull`, `attempts` |

   `ref` is the qualified name of a reference (`heads/<name>`, or `tags/<name>` for a hub), or
   `HEAD`, or `working-copy`. `expected` and `found` are a commit ID as `--json` writes it, a branch
   name for HEAD when it names one, or null when there is none: a branch that does not exist, a
   first commit, or a value that the hub left out. For `BranchMoved` of `commit`, `ref` is the
   branch, `found` its tip, and `expected` the list of the parents of the working-copy commit, which
   has two after a merge. For a hub, `expected` and `expected_entry` are the `old` and the
   `previous` of the sender's own update, and `entry` is the hash of the last record entry that the
   hub has, so that a caller sees which of the two differed. `holder` and `owner` are the actor in
   the form of ADR-002, as the operation log writes it; `identity` is the identity of the register
   that the hub names, as an object with its kind (human or agent) and its ID (ADR-025). `expires`
   is in seconds since the Unix epoch. `retry` is whether stemma knows that waiting can release
   the lock: `true` when a running process holds it (`LockHolder::Running`), also another call
   of the same process (`LockHolder::ThisProcess`), and for the log writer; `false` for a lock of
   another host, a lock file of another form (such as the empty one that a crash leaves), and a
   lock whose guard could not be taken. Then stemma cannot tell whether the holder still runs, so
   a human checks it before removing the file.
   The list is part of the contract: a new kind is added without
   raising `schema`, as a new field is (ADR-018), and a caller that meets a kind it does not know
   acts on the code. Renaming or removing a kind or one of its fields raises `schema`. The other
   failures have no cause and stay as they are.
4. **The CLI writes the same cause with `--json`.** A command that ends with a failure that has a
   cause writes the object `{"schema": 1, "cause": {...}}` on the standard output when `--json` is
   given, as its last line after any line that it wrote before the failure (ADR-018), and then ends
   with the code; the message stays on the standard error stream. Without `--json` nothing changes.
   In the envelope the cause is the field `cause` only: `result` holds what it holds without this
   decision (the items written before the failure, or nothing), and the cause line is no item of a
   list, so the parameter `limit` and the field `truncated` (ADR-035, decision 8) do not count it.
   This amends ADR-035, decision 6, where `result` is the object of `--json`. This keeps the
   contract on both sides (ADR-034, decision 2): a test of a tool compares the cause of its envelope
   with the line of the command, and a script tells the cases apart without parsing a message, as
   ADR-018 asks of it. It amends ADR-018, after which a failure with `--json` wrote no object of its
   own.
5. **Nothing is retried that the agent did not ask for again.** The adapter and the layer retry
   no call (ADR-035, decision 7), also not on code 6, and wait for no lease: a lease runs up to
   24 hours (ADR-004), and a process that waited would hold its client. The only loop that a
   caller sees is the one that an operation defines for itself and that recomputes its input on
   each turn: the merge gate, locally and across a hub (ADR-019, ADR-025). The short retries
   inside one write, for a number of the log and for the guard of the lock (ADR-008, ADR-011),
   stay as they are. A move that names an expected value is never repeated with a new one,
   because the agent made its change against the old one.
6. **The interface offers no rebase of its own.** A `stale` or `gate-conflict` is not answered by
   a rebase that the server starts: a rebase writes a new commit under the name of the agent, may
   hold a conflict, and voids the approvals of a pull request (ADR-004, rule 4). The agent calls
   the tool `rebase` (ADR-035) when it decides to, and the result tells it what happened.
7. **A conflict after a rebase or a merge is a result, not a failure.** `merge`, `rebase`, and
   `switch` end with code 0 when the new commit holds a conflict, as the CLI does. Their object of
   `--json`, which the slice that offers their tool adds (ADR-035, consequences), lists the paths
   in conflict with the number of sides of each, in the fields that `status --json` has already
   (ADR-010). The agent resolves a conflict by writing the files and calling `commit`, or
   `status` to take the snapshot. After a rebase or a switch the change ID stays; after a merge
   the resolution is a new commit on top of the merge commit (chapter 6).
8. **The descriptions name the next step.** The description of every tool that can fail with a
   cause, and the description of `cause` in its `outputSchema`, tell the model what each kind
   asks of it. These are recommendations, not rules of the core:

   | Case | `kind` | What the agent does next |
   |---|---|---|
   | Another call holds the lock | `locked` | With `retry` true, calls again after a short wait, a few times; then reports. With `retry` false, reports at once (amended by STEMMA-492). |
   | A reference moved between the read and the swap | `stale` | Reads the branch (`log`), and either rebases its work onto it (`rebase`) or starts a branch of its own. |
   | Another worktree has the branch checked out | `checked-out` | Creates a branch of its own (`branch_create`) and switches to it, or reports to its human. |
   | Another actor holds the lease | `lease-held` | Does not wait and does not take over: creates a branch of its own from the tip (`branch_create`) and moves its work there (`switch`), or reports to its human. |
   | The agent holds no valid lease of the branch | `no-lease` | Reports to its human, who takes the lease or opens the pull request; a branch of its own does not help, as it has no lease either. |
   | Another actor owns the working copy | `not-owner` | Stops and reports to its human; it never takes over. |
   | Another change merged first and the merge onto `main` is not clean | `gate-conflict` | Rebases its branch onto `main` and resolves the conflict; then, while it holds a valid lease (`lease_show`), closes the old pull request (`pr_close`) and opens a new one for the new head; without one it reports to its human, as a closed pull request cannot be opened again without the lease. |
   | Another change merged first and the checks no longer count | `not-checked` | Asks for the checks on the new tip, from an actor that is independent of the change or from its human, and merges again once they are recorded; a check that it records itself does not count at the levels 2 and 3 (ADR-019). |
   | Its branch moved after the opening | `pull-moved` | As for `gate-conflict`: closes and opens again while it holds a valid lease, and reports otherwise. |
   | Too many changes merged at once | `gate-contended` | Calls `pr_merge` again later. |
   | The hub has a newer state | `stale` with `remote` | Fetches (`fetch`), rebases onto the fetched branch, and pushes again. |

## Cases covered

| Case | Where it is decided | What the agent sees |
|---|---|---|
| Two agents, one working copy, different actors | Start of the server (decision 2), snapshot (ADR-010) | No server, or code 1 with `not-owner` |
| Two processes of one actor on one working copy | Not refused (decision 2) | Code 6 with `locked` when both write at once, or code 1 with `stale` when one moves HEAD or the working-copy commit between the read and the swap of the other |
| Two agents in two worktrees of one repository want the same branch | One worktree per branch (ADR-009) | Code 1 with `checked-out` |
| An agent opens a pull request for a branch whose lease it does not hold | Lease (ADR-004), `pr open` | Code 1 with `no-lease` |
| An agent writes a branch whose lease another actor holds, once writes take the lease | Lease (ADR-004, rule 1, not yet built) | Code 1 with `lease-held` |
| Two calls at the same moment | Lock of the references (ADR-008) | Code 6 with `locked` and `retry` true |
| A lock that a command on another host made, or a lock file of another form, such as the empty one that a crash leaves | Lock of the references or of the call log (ADR-008) | Code 6 with `locked` and `retry` false |
| Two servers write the call log at the same moment | Lock of the call log (ADR-037) | Code 6 with `locked` and `retry` true after one second; code 3 without a cause for a change whose entry fails after the operation |
| Another change merged first | Merge gate (ADR-019) | A merge that lands, or code 1 with `gate-conflict` or `not-checked` |
| Many changes merge at once | Merge gate (ADR-019, ADR-025) | Code 6 with `gate-contended` |
| Another actor pushed first | Ref update on the hub (ADR-025) | Code 1 with `stale` and `remote` |
| Another actor writes the branch on the hub | Write owner on the hub (ADR-004, ADR-025) | Code 1 with `lease-held` and `remote` |
| A rebase or a merge meets the change of another | Conflict model (chapter 6) | Code 0, the conflicts in the result |

## Consequences

- An agent tells the cases of the table above apart by a field, and reads the message only to
  report it. The message stays free to change (ADR-018).
- The CLI gains an object on a failure with `--json`. A script that took an empty standard output
  for a failure keeps working on the code; one that parsed every line of the standard output as a
  result sees a last line with `cause` and no result. The command line reference names the
  change.
- The layer maps the error types of the core to the kinds. The mapping of the gate and the lease
  to their codes, which `stemma-cli` holds today, moves into the layer with them (ADR-034,
  decision 1). A new error variant of the core that belongs to one of the cases needs its kind in
  the same slice; the mapping is tested, as the classification of `stemma-core::failure` is.
- A host needs one working copy and one entry of its configuration per agent (ADR-034); with this
  decision a mistake in that set-up shows at the start of the server, not at the first write.
- Two processes of one actor on one working copy stay possible and unsupported: a snapshot of one
  saves the changes of the other under the same actor, and the call log (ADR-037) tells the two
  apart only by their process identifiers.
- Until the writing commands take the lease (ADR-004, chapter 7), an agent meets the lease
  locally only when it opens a pull request, as `no-lease`, and cannot take one through a tool
  (`lease take` is later, ADR-035, decision 5). A pull request that it closes after a conflict
  can be opened again only while it holds a lease; otherwise its human does it.
- A call refused by the limit per actor, or by a 429 of a hub, answers with code 6 and the
  envelope field `limit` of ADR-038 (decisions 7 and 8), not with a cause: the local limit stops
  the operation before it runs, and a hub that answers 429 has judged nothing of the request, so
  none of the cases above arises. Code 6 with `limit` is a limit, code 6 with a cause of
  the kind `locked` or `gate-contended` is a held lock or a lost race, and one answer carries
  only one of the two fields.
- An agent may give up a branch whose lease another agent holds and leave a branch of its own,
  which is cheap; a human merges or removes it.

## Alternatives

- **Accept concurrent operations and merge them afterwards, as Jujutsu does.** Rejected: see
  decision 1. The trigger to revisit: an operation log that may fork for another reason.
- **The server waits for a lock or a lease.** Rejected: a lock is held for one change and clears
  by itself, so a retry by the agent costs little; a lease runs for hours, and a server that waits
  blocks its client without a sign. ADR-035 (decision 7) keeps the adapter from retrying.
- **The server rebases on `stale` and tries again.** Rejected: see decision 6. The agent made its
  change against a state, and a silent rebase would commit under its name a result that it did
  not see, with a conflict perhaps.
- **A code of ADR-018 per case instead of a cause.** Rejected: the codes are few on purpose and
  describe what a caller does in general (retry, do not retry, look at the result); the cases of
  code 1 differ in the next step, which a field carries better. A new code would also change the
  CLI for every script.
- **The cause in the envelope only, not in the CLI.** Rejected: the CLI and the API would answer
  the same failure differently, against ADR-034 (decision 2), and a test of a tool could not
  compare it with the command.
- **A lock of the working copy held by the server for its lifetime.** Rejected: it is state
  between two requests (ADR-034, decision 6), it stays behind when a process dies, and the owner
  of the working copy already says who may write.
- **A field `next` with the tool to call.** Rejected: the next step depends on the task of the
  agent, which the server does not know; the descriptions recommend it (decision 8), and the data
  stays a statement of what happened.

## Open items

- The JSON schema of each kind, which the slices write with the tools that can return it.
- The writing commands that take and renew the lease (ADR-004, rule 1); they make `lease-held`
  the common local case and add no kind. Until then, whether `lease_take` comes as a tool
  earlier than ADR-035 (decision 5) plans, so that an agent can open a pull request again
  after a conflict without its human.
- Whether a refusal of a hub other than those of decision 3 gets a kind of its own (a namespace,
  a purge of the hub that this clone has not followed); until then it has no cause.
- Whether the gate's `Paused` (a red tip, the unverified window, a reservation; ADR-019) gets a
  kind, once an agent meets it.
- The agents without a clone (ADR-040) commit with an ordinary update of a reference (its
  decision 2), so `stale` and `lease-held` reach them through the client layer of its decision 7.
  Whether its new refusals (`unknown-at`, `gone`, `no-path`, and the gate's `not-the-merge` and
  `no-pull`) get a kind is left to the slice that ADR-040 (decision 9) opens.
