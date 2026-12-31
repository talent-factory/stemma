# ADR-037: The call log

**Status:** Accepted

**Amends:** ADR-002, ADR-018

Proposed in STEMMA-424, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 and the research note `docs/research/agent-interfaces.md` (STEMMA-420). The closing
task of the map carries it into chapter 9 and creates the slices. Accepted by the author on
2026-12-28, with the first slice, STEMMA-477: it builds the call log in `stemma-core`
(`crates/stemma-core/src/calls.rs`: the format, the chain, the tip, the lock with its guard, the
scratch, and the limit of 64 KiB), the writer and the classes of the arguments in `stemma-api`
(`crates/stemma-api/src/calls.rs`), the numbers of the entries of the operation log that the
core reports as it writes them (`oplog::capture_written`), and `stemma op calls`. The MCP adapter
that opens the writer (STEMMA-422) and the check of the session at the start of the server
(decision 7) are not built yet; the prune with `calls-start` (decision 9) is built in
STEMMA-479, read more closely at the end of decision 9. The slice reads
three points of decision 5 more closely: a call changed something if it wrote entries of the
operation log, or if it succeeded and its operation may change something outside it (a
statement sent to a hub), so a failed operation that wrote entries is answered with code 3 as
well; a tip behind by more than one entry is no damage either, as long as it names the hash of
its entry, as for the operation log; and an entry that is in place but not known to be flushed
counts as written. The time and the duration of an entry are taken under the lock of the call
log, so a wait for it counts in the duration. The check before the operation takes the lock of
the call log for a moment and releases it before it reads (decision 8 has it read without the
lock): a lock that stays held, left on another host or in a form without a guard, then refuses
the call before a write runs, with code 6, and not only after it. It
answers the open item of ADR-034 on where the session of an agent comes from (decision 5 there),
and the open item of ADR-011 on a view of what one session did, for the calls of the agent
interface. It amends ADR-002 in one point, a second role fixed in the core (only a human
prunes the call log, decision 9), and ADR-018 in one point, a further case of code 3 (decision
5); both note the amendment in their history when this ADR is accepted. It takes the tools from
ADR-035 (one tool per operation, the key fixed at the start of the server) and the
authentication from ADR-036 (no token of the local server, no signature per call, a check of
the binding at the start), and answers the question that ADR-036 leaves to it: what an entry
records of that check (decision 4).
ADR-038 (accepted on 2026-12-29) amends it in three points: the line `operation` names the
operation of the layer, one per tool (decision 3 there; the tools built so far name it so
already); an entry gains the line `limited` after `code` (decisions 7 and 8 there); and an
entry with `limited actor` or `limited sponsor` names an operation that did not run, so the call
log never names an operation as run that did not run (decision 5 here), where `limited hub`
marks a call that ran.
The review of the book after phase 6 (STEMMA-71) corrected the example entry of decision 8:
it showed a line `argument branch main`, but the tool `commit` has no argument `branch`, so the
entry the writer records has only the line `argument message -`.

## Context

Chapter 9 sets the goal that every call of an agent is authorized and logged, and names the
fields: the actor, the model version, and the session. ADR-034 puts the agent interface into one
layer, `stemma-api`, which the CLI and the MCP adapter call in process. Its MCP server runs
locally next to a working copy, over stdio, one process per client, bound at its start to one
working copy and one actor, with no state between two requests. Every call therefore passes one
place that can record it.

What exists today:

- The operation log (ADR-011) records every change of a pointer: the actor (with model, session,
  and sponsor for an agent, ADR-002), the time, the operation, and the old and new values. It is
  local and never exchanged with the history (ADR-005), hash-chained, and its tip is anchored on
  a hub (ADR-026). Its entries are the roots of the garbage collection. It names no file of the
  working tree and no file content, so that a secret is not kept there beyond what the commits
  keep, and a purge replaces the entries that name a purged commit by stubs (ADR-014). It does
  hold some local text: the directory of a worktree (`location`), the address of a remote, and
  the reason of a lease override (ADR-011).
- An entry is written under the lock of the references, before the pointer moves. A command
  that only reads writes nothing and takes no lock; the read commands have no actor and call no
  hook (ADR-002). `status` and `diff` against the working copy write a snapshot entry when the
  working copy changed.
- The actor of the command line comes from `--actor` or `STEMMA_ACTOR` and is a claim
  (ADR-002). The fields of an actor are visible ASCII without spaces (ADR-005); the session is
  any such text. Every commit carries the actor line, so the session of an agent is part of a
  history that may be public.

The research note (section 4 and 7) reports: the MCP specification asks clients to log tool use
for audit; no host has an audit event of its own for an MCP call; the local GitHub server logs
tool name, duration, and outcome, "never arguments or results"; GitLab logs method and path of
the requests of its agents; no source records a model version or a session as a field; GitHub's
coding agent puts a link to the session logs into every commit message. MCP of the revision
2026-07-28 has no sessions, so nothing in the protocol supplies the session of an agent.

## Decision

1. **The call log is a log of its own, local, next to the operation log.** It is the directory
   `.stemma/calls/`, one log for all worktrees of a repository, as the operation log is. It is
   not part of the operation log: a read would then write an entry under the lock of the
   references, which every read command avoids today, a held lock would make a read fail with
   code 6, and the arguments of a call would stand next to the roots of the garbage collection,
   which a purge has to rewrite. It is not an object of the repository, it is never pushed, and
   no hub receives it (ADR-005). The operation log stays the record of changes; the call log
   records calls and points to the entries of the operation log that a call wrote (decision 4).
2. **It records the calls of the agent interface, reads and writes alike.** Every tool call that
   reaches the MCP server writes one entry, also a call that fails, is refused by the authorizer,
   or has arguments that do not parse (code 2). One tool runs one operation of the layer
   (ADR-035, decision 1), so one call writes one entry. A call whose arguments do not match its
   tool fails in the adapter before the layer, with code 2 (ADR-034, decision 7; ADR-035,
   decision 7); the adapter writes its entry through the same writer, with the operation of the
   tool and no `argument` line. An unknown tool and a malformed request are errors of the
   protocol, not calls of a tool (ADR-035, decision 7), and write no entry. The CLI writes no
   entry:
   its writes are in the operation log with their actor, and its reads have no actor (ADR-002)
   and must keep working on a repository that the caller cannot write. The writer of the log is
   part of the layer; the MCP adapter opens the layer with it, the CLI without it. The call log
   is therefore a record of the agent interface, not a control: an agent that runs the CLI in a
   shell leaves only its entries in the operation log.
3. **The actor, its model, and its session are fixed when the process starts.** They come from
   the actor text of `--actor` or `STEMMA_ACTOR`, as ADR-034 (decision 5) fixes the actor. A
   request carries no actor, no model, and no session; a field of that name in the metadata of
   a request is ignored and not recorded. The model and the session of an entry are thus the
   same as those of the entries that the call writes in the operation log. A host that starts
   the server from a fixed entry of its configuration names the same session for every
   conversation; whoever needs one session per conversation starts the server through a
   launcher that sets `STEMMA_ACTOR` with the session of the host. To keep the calls of one
   process together even then, the server draws a **process identifier** at its start, 128
   random bits from the random source of the operating system, and writes it into every entry.
4. **An entry holds what the server knows and what the agent declares, kept apart.**
   - Checked by the server: the number, the time at which the entry is written, the duration of the
     call in milliseconds, the process identifier, the hash of the entry before it, the operation of
     the layer that ran (the name of the command, such as `commit` or `op-log`), the exit code of
     ADR-018 that the answer carries, and the numbers of the entries of the operation log that the
     call wrote. The core reports the numbers it writes; the layer does not read them from the tip,
     which another writer may move in between. The order of the numbers is the order in which the
     calls ended, so the time of an entry grows with its number as far as the clock does, and the
     start of a call is its time less its duration.
   - Declared by the agent: the actor line with model, session, and sponsor. It is a claim, as
     for the CLI (ADR-002); stdio adds no proof (ADR-034).
   - Checked by the server at its start: the binding of the process (ADR-036, decision 8), in
     the line `binding`. It is `binding key <fingerprint>` when the server checked, in an
     enforcing repository, that the actor names a register entry whose sponsor matches and that
     its key is an active key of that entry, with the SSH fingerprint of the key;
     `binding entry` when it checked the entry and the sponsor without a key, as a read-only
     server may start; and `binding claim` in open mode, where nothing is checked. The model and
     the session stay claims in every case, since the register does not hold them. The line is
     the same in every entry of a process; it stands in each so that an entry is read alone.
   - Not checked per call, and not signed: the server checks nothing about the actor after its
     start, and an entry carries no signature of the actor (ADR-036, decision 3).
   - The arguments, recorded by class (decision 6).
   - Not recorded: the result. A result can hold file content, messages, and paths, and it is
     large; the exit code and the entries of the operation log say what the call did.
5. **The log is checked before the operation, and the entry is written after it.** Before an
   operation runs, the server checks that the call log can take an entry. It reads the tip
   before it lists the directory, as the readers of the operation log do (ADR-011), so a writer
   at work cannot make the tip look ahead, and it checks that the last entry links to the entry
   before it. A tip that is missing or one behind is no damage: a writer that stopped between
   its link and its tip leaves it so, and the next writer writes the tip. A tip ahead of the
   log or a broken link is damage and refuses the call with code 5, an I/O failure refuses it
   with code 1, and the operation does not run, also for a write. After the operation, and
   before the answer, the writer writes the entry (decision 8). If that write fails although
   the check passed, the answer depends on what the operation answered:
   - a read is answered with the failure of the log and without its result;
   - an operation that failed keeps its own code (1, 5, or 6), as no change was made;
   - an operation that changed something is answered with code 3 (ADR-018), with its object if
     it made one, and with the message alone where ADR-018 has none, such as a `commit` that
     moved only one pointer.

   A process that stops between the operation and the entry leaves no entry; a write of such a
   call is still in the operation log with its actor. The call log thus never names an
   operation that did not run, a read is answered only once it is recorded, and a write runs
   only on a call log that could take its entry a moment before.
6. **An argument is recorded only if its class is recordable.** Each field of a request type of
   `stemma-api` has a class, and the class decides:
   - recorded with its value: the ID of a commit, the name of a branch, a tag, a remote, or a
     worktree, a number, a flag, and a value of a fixed set (such as a format);
   - recorded as given but without its value (`-`): a path or a path filter, a message (of a
     commit, a pull request, a purge statement), a URL, any other free text, file content, the
     ID of a blob or a tree, and every credential.

   A new field is of the second class until its slice names it recordable, so a forgotten
   class keeps a value out of the log, not in it. The rule stands on its own: the operation log
   holds some local text (see "Context"), but the call log records the arguments of every read, so
   it records no value whose purpose is to carry text or content. A name of a branch, a tag, a
   remote, or a worktree is recorded although an agent chooses it, as the history and the operation
   log name it already; a name that holds a secret is a fault there first. A blob ID is the hash of
   a content, and a short secret is found from it by trying (ADR-014 keeps it out of its audit for
   that reason); a tree ID is close to it. A commit ID depends on a content only through its trees
   and parents, as the hash of a body in the operation log does (ADR-011). A credential never
   reaches a tool as an argument: the key is an option of the server at its start (ADR-035,
   decision 2), and the token of a hub stays in the server for one request (ADR-036, decision 6);
   the rule keeps either out of the log should a later tool take one.
7. **A session that looks like a link is refused when the server starts.** The session of an
   agent goes into every commit it makes and may become public. A link to the transcript of a
   session would publish where the transcript lives, and the transcript holds the whole
   conversation. The server therefore refuses at its start an actor whose session contains `:`
   or `/`, with code 1, before it answers any request. An identifier such as a UUID, a ULID, or
   a hexadecimal string passes. The rule is a check of the server, not a change of the actor
   format of ADR-005: the core and the CLI still read every existing actor line, and an agent
   that runs the CLI is not stopped. The commit message is free text and not covered; a trailer
   with such a link is a rule of a project, as this repository makes for itself.
8. **The format is strict text and hash-chained, and a lock of its own orders the writers.** One
   file per entry, `calls/<n>`, with *n* as twelve decimal digits from 1, and a size limit of 64 KiB
   per entry, which the writer keeps, as in the operation log (ADR-011). Next to the directory, not
   in it, lie the tip `.stemma/calls-tip` (`stemma-calls-tip 1`, the number and the hash of the last
   entry), the start `.stemma/calls-start` (decision 9), the lock `.stemma/calls.lock` with its
   guard `.stemma/calls.lock.guard`, formed as `refs.lock` and `refs.lock.guard` (ADR-008, ADR-009),
   and the scratch `.stemma/calls-tmp/`; the reader of `calls/` reports any other name in it, as the
   reader of `oplog/` does. The hash of an entry is BLAKE3 over `stemma-call-hash 1` and the text of
   the entry; there are no stubs, so no envelope is needed.
   - **The lock of the call log.** The writer takes `calls.lock`, a lock of its own, not the
     lock of the references, and holds it for one entry: it reads the tip and the last entry,
     writes the entry to a temporary file in `.stemma/calls-tmp/`, flushes it, links it to the
     next number, flushes the directory, and replaces the tip. A writer that finds the lock held
     tries again for up to one second before it answers code 6; the lock is held for a few
     milliseconds, so a read rarely meets it. The check before the operation (decision 5) reads
     without the lock. A lock that a stopped process left is taken over through its guard, as
     the lock of the references is (ADR-008). The first writer in a repository creates
     `calls/` and `calls-tmp/` under the lock; a repository without them has an empty call log.
   - **Why a lock.** Without one, two processes would write the tip out of order, and a tip
     behind the log is a finding of the operation log (ADR-011); a prune could also remove the
     temporary file of a writer at work. Under the lock the tip only grows, and the holder
     empties `calls-tmp/` of what a stopped writer left before it writes, as the holder of the
     lock of the references empties `tmp/` (ADR-011). The scratch is not `tmp/` itself, which
     that holder empties without this lock.
   - An entry:

   ```text
   stemma-call 1
   number 17
   time 1767000000
   actor agent claude-1 model=claude-opus-5-5 session=0d6f3c8e sponsor=daniel
   previous b3:7f0c…91aa
   process 9b2e41f07c5d4a8e3f61b0c2d7e9a154
   binding key SHA256:Xq3…0Ff
   operation commit
   argument message -
   code 0
   duration-ms 42
   oplog 418-419
   ```

   - The lines come in this order. `worktree <name>` follows `binding` for a call in a linked
     worktree, which the operation log marks in the same way; `argument` lines are sorted by
     name and appear for every argument that was given; `oplog` lists ranges and is left out
     when the call wrote no entry. A call whose arguments do not match its tool has no
     `argument` line and code 2.
   - A reader accepts exactly this form and refuses an unknown line, so a later line comes with
     a new version of the encoding.
9. **Retention: nothing is removed automatically; a human prunes from the front.** The call log
   keeps no object alive, so its size is its own: a few hundred bytes per call. A prune is an
   operation with an actor that asks the authorizer as every write does (ADR-002); it takes the
   lock of the call log, writes the file `calls-start` with the number and the hash of the
   first kept entry, the actor of the prune, and its time, and then removes the older entries,
   so that the chain is checked from there and a stop in between leaves entries that the start
   already excludes. Only a human may prune, fixed in the core as for a purge (ADR-014): the
   call log is the trace of the calls of agents, and an agent must not remove its own. A purge
   does not touch the call log: it names no blob or tree ID (decision 6), and its commit IDs keep
   nothing alive. A prune keeps at least the last entry, so the chain has a tip to check.
   **Damage at the end is repaired by hand.** No command repairs a tip ahead of the log or a
   broken link, as for the operation log (ADR-011). The message of code 5 names the file and
   the step: a human who has understood the loss moves `calls/`, `calls-tip`, and `calls-start`
   aside, and the next writer starts a new log with `previous -`. A command for it is an open
   item.
   *Built in STEMMA-479:* the command is `stemma op prune-calls --before <n>`, a command of its
   own, since `op calls` has no actor; entry *n* becomes the first one. The authorizer is asked
   for the operation `prune-calls` with the target `entry <n>`. The start file is
   `stemma-calls-start 1` with the lines `number`, `hash`, `actor`, and `time`, in this order and
   canonical; the reader refuses a start with an agent as its actor or with entry 1, which the
   prune does not write. Under the lock the prune checks the whole chain, as `op calls` does,
   writes the tip for the last entry, and flushes it and `calls/` before the start, so a tip
   never names an entry before the start and the kept entries survive with it. A
   reader ignores the entries before the start and checks the hash of the first kept entry
   against it, as its link names an entry that is gone. A reader without the lock may meet a
   prune at work (an entry it listed is gone, or a tip from before the prune meets a start from
   after it), so a reader that finds damage reads the log once more and reports the damage only
   if the second reading finds it too. A prune with the first entry that the log already has
   flushes the start again, removes what a stopped prune left, and flushes `calls/` again. A
   failure of the storage after the start is in place answers code 3 (ADR-018); damage stays
   code 5, as a second run does not repair it. The prune writes no entry of the operation log: its actor and
   time are in the start, and the operation log records changes of the repository, which a
   prune is not.
10. **The command to read it is `stemma op calls`.** It has no actor, like `op log`: it lists
    the entries newest first, with `-n`, filters by `--session`, `--actor`, and `--process`, and
    writes one JSON object per line with `--json` (ADR-018). It checks the chain of the entries
    it shows and the tip, as `op log` does. Its synopsis and its exit codes come with its slice
    and the command line reference. *Built in STEMMA-477:* it reads every entry and checks the
    chain from entry 1 to the tip, so damage anywhere is code 5; `--actor` matches the
    identifier of the actor, a human or an agent, and is a filter, not read from `STEMMA_ACTOR`;
    `--process` takes the 32 hexadecimal digits of a process identifier.

## Consequences

- The goal of chapter 9, every call logged, holds for the agent interface. Reads are visible
  for the first time, which matters most for an agent that reads a file it should not.
- A call of an agent costs one more file, two flushes, and a new tip, also for a read. The
  lock of the call log is held only for that, so reads of several processes wait on one another
  for milliseconds and never on the lock of the references.
- The MCP server fails closed: a damaged call log stops every call of the agent interface
  before its operation runs, until a human prunes it or repairs it. A write whose entry fails
  after the check is the one case of a change without its entry, and its answer says so with
  code 3. The CLI keeps working.
- The view "what did this session do" exists for the agent interface (`op calls --session`);
  its writes lead to the operation log through the line `oplog`.
- The limit per actor (STEMMA-425) can count from the call log; locally the actor stays a
  claim, so a limit there is a brake, not a boundary.
- The call log is not anchored on a hub. Whoever can write `.stemma` can rewrite it and compute
  its chain again; the chain finds damage and accidents, not an attack.

## Alternatives

- **New entry kinds in the operation log.** Rejected: it would take the lock of the references
  for reads, make reads fail with code 6, put arguments next to the roots of the garbage
  collection, and add read entries to the chain that a hub anchors. A link from the call to its
  entries (`oplog`) gives the same reading without these costs.
- **The call log on the hub.** Rejected: the server runs locally and reaches a hub only through
  `fetch`, `push`, and the requests of ADR-030 (ADR-034), and the log would carry the names of
  worktrees, the commit IDs that an agent read, and the work of a session to a machine of
  another party. The requests for agents without a
  clone are requests of the hub (ADR-034), and what the hub records
  of them is a question of STEMMA-427.
- **Writes only.** Rejected: the operation log records the writes already; what an agent read
  is the new information, and the cost of an entry is small.
- **Also the calls of the CLI.** Rejected for phase 6: the read commands have no actor, would
  have to write into a repository that they now only read, and would grow the log with every
  `log` of a person. The trigger to revisit: an agent host that runs the CLI as its tool.
- **The arguments as a hash.** Rejected: a hash of a short secret is guessed by trying, and a
  hash of a path or a message helps no reader of the log.
- **Model and session per request.** Rejected: the entries of the operation log name the actor
  of the process, and a call log that named another model for the same write would contradict
  them. A host that changes the model during a conversation starts a new process.
- **A lock-free writer, as the publication of the operation log allows.** Rejected: the hard
  link orders the entries, but not the tip and not a prune (decision 8).
- **One entry before the operation and one after.** Rejected: the second write can be lost, and
  a call without its outcome would need the same reading of outcomes as the operation log
  (ADR-011). Writing once, before the answer, costs only the calls of a process that stops.

## Open items

- Whether a step that carries its own proof (ADR-036, decision 5) names it in the entry, beyond
  the binding at the start. A signature on the entry is left out (decision 4, ADR-036); a hub
  that checks a proof per call would reopen it.
- Whether `op verify` checks the call log too, and whether its tip is ever anchored.
- *Decided with STEMMA-477:* the repository format does not rise with `calls/` (ADR-009). An
  older program that ignores the directory loses nothing, and no version refuses a name in
  `.stemma/` that it does not know. The layout of ADR-009 lists `calls/`, `calls-tip`,
  `calls-start`, `calls.lock`, `calls.lock.guard`, and `calls-tmp/`.
- A command that repairs a damaged call log, or starts a new one, in place of the step by hand
  (decision 9).
- Whether a request may declare a model in its metadata as a line of its own, kept apart from
  the actor, for a host that changes the model inside one process.
- How long a call log may grow before an automatic retention is worth its rules; measured with
  a real session of an agent, as for the operation log (ADR-011).
