# ADR-038: The limit per actor

**Status:** Accepted

**Amends:** ADR-004, ADR-018, ADR-035, ADR-037

Proposed in STEMMA-425, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 to ADR-037 and the research note `docs/research/agent-interfaces.md` (STEMMA-420). It
waits for the author. It answers the last item of the scope of chapter 9, the limit of the calls
per actor, the open item of ADR-036 on how such a limit counts an agent whose actor is a claim,
and the question of ADR-035 (decision 7) on the code of the answer. STEMMA-425 adds a short note
to chapter 9; the closing task of the map carries the decision fully into chapter 9 and creates
the slices. It amends four decisions, each of which notes the amendment in its history when this
ADR is accepted:

- ADR-004, the format of the policy file: version 3 with the line `limit` (decision 6).
- ADR-018: a limit that is reached is a further case of code 6 (decision 7).
- ADR-035, decision 6: the envelope of a tool gains the field `limit` (decision 7).
- ADR-037: the line `operation` names the operation of the layer, one per tool (decision 3); an
  entry gains the line `limited` (decisions 7 and 8); and an entry with `limited actor` or
  `limited sponsor` names an operation that did not run (decision 7), where `limited hub` marks
  a call that ran (decision 8).

Accepted by the author on 2026-12-29, with its slice, STEMMA-481: the limits, their defaults and
bounds, and the count in `stemma-core` (`crates/stemma-core/src/limit.rs`), version 3 of the
policy format (`policy.rs`), the line `limited` of the call log and the reading from the tip
backwards (`calls.rs`, `FsCallLog::recent`), the classes of the operations and the check in the
writer of the call log in `stemma-api` (`crates/stemma-api/src/calls.rs`), and the field `limit` in
the envelope of `stemma-mcp`. The slice reads four points more closely:

- The line `limited` stays in version 1 of the encoding of an entry (`stemma-call 1`), as this ADR
  adds it before a release carried the call log; no released program reads an entry.
- The policy is the file of the tip of `main`, in both modes. Without `main`, without a file, or
  with a file that cannot be read or does not parse, the defaults hold; in the last case the
  server writes a warning on its standard error stream. A read is not refused for a policy that
  only the operations it judges need, and the limit of an actor is never off.
- A call whose arguments do not match its tool (code 2) writes its entry, which counts, but is
  not checked against the limit, as it runs no operation.
- `retry_tool` comes with the tools of a pull request (STEMMA-483); the one tool that reaches a
  hub today, `pr_show`, writes nothing before it sends, so the call to retry is the same one.

The cost of the count was measured on the slice (see "Consequences").

## Context

Chapter 9 asks for a limit of the calls per actor. ADR-034 puts every call of an agent through
one layer, `stemma-api`, and its MCP server runs locally next to a working copy, over stdio, one
process per client, bound at its start to one working copy and one actor, with no state between
two requests (decisions 5 and 6 there). ADR-034 names that layer as the place where the limit
sees each call.

What already holds:

- The actor of the command line is a claim (ADR-002). In an enforcing repository the server
  checks its binding when it starts: the actor names a register entry with an active key and,
  for an agent, the sponsor of that entry; a server that is not read-only also holds that key
  (ADR-036, decision 8). Per call it checks nothing about the actor (ADR-036, decision 3).
- The call log of ADR-037 records every call through the MCP server, reads included: the time,
  the actor line, the process, the operation, and the exit code. It is one log for all
  worktrees of a repository, written under a lock of its own, and the server checks before
  every operation that it can take an entry; the entry is written after the operation (ADR-037,
  decisions 1, 2, 5 and 8). Its consequences note that a limit per actor can count from it.
- The tools are split by what they do to the repository, one tool per operation of the API
  (ADR-035, decisions 1 and 3). The read-only mode offers only the tools that change nothing
  (ADR-035, decision 9). A tool answers with an envelope that carries the exit code of ADR-018,
  and a limit per actor answers as a result of the tool, not as an error of the transport
  (ADR-035, decisions 6 and 7). The adapter does not retry.
- Code 6 is "retry later": a held lock, or a writer that lost every race for a number; a later
  call can succeed (ADR-018).
- The policy of a repository is the file `.stemma-policy` of the base commit, level 3, so only a
  human owner changes it (ADR-003, ADR-004). It already holds values that the code bounds, such
  as the duration of a lease (ADR-004, rule 1). A namespace policy is combined with it for the
  verdict about `main`, but the lease and the levels of the operations stay with the policy of
  the repository (ADR-027).
- A hub limits the requests without a valid token and answers them with 429 and `Retry-After`
  (ADR-023). The client keeps the seconds of `Retry-After` (ADR-028), and the commands that
  reach a hub end with code 6 on a 429 (ADR-030 and chapter 12 for `fetch` and `push`).

The research note reports (sections 5 and 7): the MCP specification requires a server to
rate-limit tool calls and names no unit and no number. GitHub limits per user, per installation
of an app and per repository, with a lower budget for writes; GitLab limits its MCP endpoint per
user, 60 to 600 calls a minute by plan, "for each user, not for each client or token", and answers
a limit of its security tools as a tool result `rate_limited` rather than an HTTP 429, which a
model sees and can act on. Git and Jujutsu have no limits. A limit per actor needs a proven
identity: on a hub that is a register entry, locally the actor is a claim.

What a local limit is for therefore follows from what it cannot be. It cannot stop an agent that
means harm: the agent runs as the operating system user, reaches the CLI with a shell, and can
start the server again with another actor in open mode (ADR-003). It can stop a loop: a model that
calls the same tool again and again, writes commit after commit, or polls a hub, and so fills the
operation log, runs up the cost of its host, and sends a hub requests that no person asked for.

## Decision

1. **The limit is a brake on the agent interface, not a boundary.** It applies to the calls
   through the MCP server, the ones that the call log records (ADR-037, decision 2). The CLI is
   not limited: it writes no entry of the call log, its reads have no actor (ADR-002), and a
   person at the command line is not the loop the limit is for. An agent that runs the CLI in a
   shell is not counted. The limit counts what the server can see and decides nothing that the
   register or the policy does not decide already; a call that it lets through is still judged
   by the core, and the authorizer does not know of the limit.
2. **It counts from the call log; the server keeps no counter.** Before an operation runs, after
   the check of ADR-037 (decision 5) that the call log can take an entry, the server reads the
   entries from the tip backwards until their time lies before the start of the longest window
   that a limit sets, and counts the entries of the actor in each window. Nothing is kept in the
   process between two requests (ADR-034, decision 6), so a process that is stopped and started
   again keeps its count, and two processes of one actor in two worktrees count together, since
   they share one call log (ADR-037, decision 1). A window of *w* seconds holds the entries whose
   time *t* lies in (*now* − *w*, *now*]: an entry exactly *w* seconds old has left it. An entry
   whose time lies after the time of the check, as after a clock that was set back, is not
   counted, and the scan goes on past it: a brake errs towards letting a call through rather than
   locking an actor out until the clock has caught up. A clone has a call log of its own, so the
   calls in two clones are counted apart. A call is counted only once its entry is written, after
   its operation (ADR-037, decision 5), so the calls of the actor that are in flight when another
   call is checked are not yet counted: the limit can be exceeded by as many calls as the actor
   has in flight at once, in all its processes. Taking the lock of the call log for the count
   would not close that gap, and a brake allows it.
3. **What is counted: calls, and among them writes.** Every entry of the call log counts as a
   call, a failed call and a call refused by the authorizer or by a hub included: a loop of
   failing calls is the loop the limit is for. An entry that the local limit refused (the line
   `limited actor` or `limited sponsor`, decision 7) does not count, so an agent that is refused
   and tries again too soon does not push its own window forward. A call is a write if its
   operation belongs to a tool of the groups "Writes to the working copy and the branches",
   "Pull requests and checks", or "Exchange with a hub" of ADR-035 (decision 3). The two reads
   that take a snapshot, `status` and `diff_working_copy`, count as reads: the snapshot records
   the work of the agent rather than a change it asks for, and an agent that checks its working
   copy after every edit must not spend its writes on it. The class belongs to the operation of
   the layer, which ADR-035 (decision 1) makes one per tool. This ADR therefore has the line
   `operation` of ADR-037 name the operation of the layer rather than the command: a command
   with one form keeps its name (`commit`, `op-log`), and a command with several forms names the
   form, as its tool does (`branch-list`, `branch-create`, `diff-working-copy`). An entry is then
   classed by its line `operation` alone, and the classes of the operations are fixed in the
   layer. A tool added later names its class in its slice, and until then counts as a write.
   Bytes are not counted: the call log records no result (ADR-037, decision 4), and the sizes of
   objects and requests are bounded on the hub (ADR-023, 413). A merge counts as one write; how
   often `main` may move is a matter of the gate, not of a limit.
4. **Whom: the actor, and the sponsor of agents as an option.**
   - **Per actor.** The count is per identity of the actor line, its kind and its name, as the
     register names an entry (ADR-002); `model`, `session` and `sponsor` do not split it. A new
     session or a new model of the same agent is the same actor and keeps the count, the same
     reading as the unit "for each user, not for each client or token" of GitLab. In an
     enforcing repository the identity is the one that the check at the start found in the
     register (ADR-036, decision 8; the line `binding` of ADR-037); in open mode it is a claim,
     and a process started under another name counts apart. This answers the open item of
     ADR-036: a claimed actor is counted as what it claims, which a brake can afford.
   - **Per sponsor.** A limit of the sponsor counts the calls of all agents whose actor line names
     that sponsor, but not the calls of the sponsor as an actor. It has no default (decision 5):
     how many agents a person runs side by side is their decision, and a limit per actor already
     brakes each of them. A repository that wants a ceiling for all agents of one person sets it.
   - A human who runs the server under their own actor is counted per actor, as every actor is.
5. **The limits and their defaults.** A limit is a number of calls of one class in one window, per
   actor or per sponsor. There are two windows, a minute and an hour, both sliding: the window
   ends at the time of the check. The defaults, fixed in the core:

   | Scope | Class | Per minute | Per hour |
   |---|---|---|---|
   | Actor | Calls | 120 | 2,400 |
   | Actor | Writes | 30 | 300 |
   | Sponsor | Calls | none | none |
   | Sponsor | Writes | none | none |

   Two calls a second in a burst, and forty a minute over an hour, are more than a model that
   reads its results asks for, and a loop meets them within a minute. They lie in the range of
   the MCP endpoint of GitLab (60 to 600 a minute) and below the 80 writes a minute of GitHub.
   The numbers are a first guess to be measured with a real session of an agent, as the size of
   the operation log was (ADR-011).
6. **The policy of the repository sets them, within bounds that the code fixes.** A line of
   `.stemma-policy` replaces one default: `limit <scope> <class> <count> <window>`, for example
   `limit actor writes 60 minute` or `limit sponsor calls 5000 hour`, with the scope `actor` or
   `sponsor`, the class `calls` or `writes`, and the window `minute` or `hour`. The count is at
   least 1, and at most 10,000 for the window `minute` and 100,000 for `hour`. Each limit acts on
   its own, so a value per hour below the one per minute is allowed, and the smaller one then
   acts first. A policy cannot switch a limit of an actor off, since the MCP specification
   requires a server to limit; it can set a limit of a sponsor where the default has none. The
   line is new, so it comes with version 3 of the format (`stemma-policy 3`), as
   `demand-namespace-owners` came with version 2 (ADR-004). The limits stay with the policy of
   the repository, as the lease does (ADR-027): a namespace policy carries no `limit` line, and
   the server never needs a namespace policy that a clone may have fetched long ago. Since the
   server keeps no state between two requests (ADR-034, decision 6), it reads the policy of the
   base commit for every request, as it reads the register (ADR-036, decision 5), so a changed
   limit acts from the next request whose base commit holds it. The policy file is level 3
   (ADR-004), so an agent cannot raise its own limit, and the limit is visible to every reader of
   the history.
7. **A call over the limit is answered with code 6 and a hint when to retry.** The operation does
   not run. The answer is a result of the tool with `isError` and code 6, as ADR-035 (decision 7)
   asks; code 6 already means "a later call can succeed" (ADR-018), and the commands of the CLI
   end with code 6 on a 429 of a hub, so a caller that treats 6 as "wait and retry" needs no new
   rule. This amends ADR-018: a limit that is reached is a further case of code 6. The envelope
   of ADR-035 (decision 6) gains the field `limit`, present only in this answer:

   ```json
   {"schema": 1, "code": 6,
    "message": "stemma: limit reached: 30 writes per minute for agent claude-1; retry in 12 s",
    "limit": {"scope": "actor", "class": "writes", "allowed": 30, "window": 60,
              "retry_after": 12}}
   ```

   `allowed` is the number that the limit allows in the window, not the number of calls made, and
   `window` is in seconds. `retry_after` is the number of whole seconds, at least 1, until the
   count of the window falls below the limit again, that is until the entry that stands at the
   place *count − allowed + 1* from the oldest leaves the window; after an overshoot (decision 2)
   that is a later entry than the oldest. With that entry at time *t*, it is *t* + *w* − *now*,
   so a call made `retry_after` seconds later finds the entry outside the window (decision 2). If
   several limits are reached, the field names the one with the longest wait, and the message and
   the line `limited` of the entry name the same limit. A new field does not raise `schema`
   (ADR-018). The field tells a client what the message tells a person, so that a program need
   not read the text. The server does not wait and does not retry (ADR-035, decision 7); waiting
   is the choice of the client, which knows whether the person is waiting too.

   The refused call writes its entry in the call log like every call (ADR-037, decision 2), with
   code 6 and one more line after `code`, which this ADR adds to the entry of ADR-037 before its
   slice builds the format:

   ```text
   limited actor writes 30 minute
   ```

   The line names the limit as the policy line does; a limit of a hub is `limited hub`
   (decision 8). It tells a refusal by a limit from a held lock, which is code 6 as well, and it
   keeps a refusal by the local limit out of the count (decision 3). An entry with
   `limited actor` or `limited sponsor` names an operation that did not run, which ADR-037
   (decision 5) says the call log never does; the line says so, as the code of a call that the
   authorizer refused does. ADR-037 reads, once this ADR is accepted, that the call log never
   names an operation as run that did not run. An entry with `limited hub` is a call that ran
   (decision 8).
8. **A limit of the hub reaches the agent in the same form.** The local limit counts before a
   request leaves the machine, and it does not protect a hub: the hub limits what reaches it, by
   its own rules, and answers 429 with `Retry-After` (ADR-023). A tool that reaches a hub (those
   whose `openWorldHint` is true, ADR-035, decision 3) answers such a 429 with code 6, as the
   command does, and with the field `limit` set to `{"scope": "hub", "retry_after": N}`, with the
   seconds of `Retry-After` as the hub gives them (ADR-028); the hub says no more, so the other
   fields are absent. A tool of a pull request or a check (`pr_open`, `pr_approve`, `pr_close`,
   `check_record`) writes its entry and its statement before it sends them, and the command is
   not repeated after that: `pr submit` sends what the hub did not take (chapter 12). Such a tool
   answers the 429, once its entry is written, with code 6 as the command does, and the field
   `limit` adds `"retry_tool": "pr_submit"`; the message names `pr_submit`, as the message of the
   command names `stemma pr submit`. A model that waits and then calls the same tool would open a
   second pull request or approve twice; the field names the tool to call instead. Without
   `retry_tool` the call to retry is the same one. Its entry in the call log carries the line
   `limited hub`. Unlike a refusal by the local limit, that call ran: it reached the hub, and a
   tool of a pull request may have written its statement and its entry of the operation log
   before it was sent. It therefore counts, as a call and, for a write, as a write, so that a
   loop against a hub that refuses it meets the local limit too. A 503 with `Retry-After` is a
   busy hub, not a limit, and keeps code 6 without the field. The two limits are counted apart
   and neither knows the other: a call that passes the local limit may meet the limit of the hub.
   Which requests a hub limits, by what unit, and whether it limits a key with a valid token per
   actor of the register, is the hub's matter; ADR-023 names only the limit on requests without a
   valid token. An agent without a clone has no local server and no call log, so only the hub can
   limit it; its requests count against the bounds of the hub like every other request
   (ADR-040, decision 8).

## Consequences

- The scope item of chapter 9 holds for the agent interface: every actor that calls through the
  MCP server is limited, with defaults, and a repository can change them within bounds.
- The limit needs no state of its own and no file of its own: it reads the call log, which the
  server writes anyway, and the policy, which the core reads anyway. A server is limited only
  where it writes a call log, so the limit and the log come in the same slice or the limit after
  it.
- A call costs one more read of the call log, back to the start of the longest window. With the
  defaults this is up to 2,400 counted entries of one actor and the entries of all other actors
  of the repository in the same hour, each a small file, plus every refused entry of that hour.
  Measured on the slice (release build, an APFS volume of a laptop, the best of five runs of the
  check, the reading back to the start of the hour, and the count): 18 ms on an empty log, most
  of it the lock and its guard of the check of ADR-037; 45 ms with 300 entries in the hour;
  186 ms with 2,400; and 311 ms with 4,800, the default of one actor and as many of others. A
  call thus costs about 60 µs more per entry of the last hour. An agent that calls at the limit
  of 2,400 an hour, over an hour that is full already, spends about 2,400 × 186 ms, some 12 % of
  the hour, on the count; that is the cost that "Alternatives" names as the trigger to keep a
  summary of counts next to the log.
- The limit bounds the operations of a loop, not its entries. An agent that ignores
  `retry_after` and calls at once again runs no operation, but each refused call still writes
  an entry of a few hundred bytes and reads the window. Such a client is the trigger to keep a
  summary of counts next to the log and to bound the entries of refusals (see "Open items").
- A model sees the limit as a result with a code and a hint, the variant that the research note
  recommends, and the same form for a limit of the server and of a hub.
- The limit stops a loop of a well-meaning agent. It does not stop an agent that runs the CLI in
  a shell, that starts its server under another name in open mode, or that writes the call log
  itself; the call log is no boundary either (ADR-037).
- In a repository without a policy line the defaults hold, also in open mode.
- The slice that brings version 3 of the policy format changes the tests that use
  `stemma-policy 3` as an example of an unknown version today.

## Alternatives

- **A counter in the memory of the process.** Rejected: the server keeps no state between two
  requests (ADR-034, decision 6), a restart of the process would reset it, and two processes of
  one actor would count apart.
- **A counter file of its own next to the call log.** Rejected for phase 6: it would hold what the
  call log holds already, need a lock and a repair of its own, and could disagree with the log.
  The trigger to revisit: a measured cost of the count (see "Consequences").
- **Counting bytes.** Rejected: the call log records no result, the sizes that matter to a hub
  are bounded there (ADR-023), and a byte count locally would need a field that ADR-037 keeps
  out on purpose.
- **A class of its own for merges.** Rejected: a merge is a write, and the gate decides how
  `main` moves (ADR-004, ADR-019). A budget for writes that move `main` is the trigger to
  revisit.
- **Weighted calls (a read 1, a write 5), as GitHub's secondary limits count.** Rejected: two
  classes say the same thing in a form that a policy line and a message can name.
- **The limit in the register entry of the agent.** Rejected for phase 6: the register says who
  may act, not how often, and a change of it is a co-signed level 3 statement per agent. The
  policy sets one limit for all actors. The trigger to revisit: an agent that needs a limit of
  its own.
- **The limit in a namespace policy as well, the smaller value winning.** Rejected: a limit is a
  value of the run time, like the lease, which ADR-027 leaves with the policy of the repository,
  and a local server would count by the namespace policy that its clone fetched last.
- **The limit as an option of the server or in the configuration of the host.** Rejected as the
  source of the limit: whoever configures the host may be the process that the limit is meant
  to brake, and the policy is level 3. An option that can only lower a limit for one process is
  an open item.
- **A limit that counts the calls refused by the limit, as GitLab's hour does.** Rejected: an
  agent that tries again before `retry_after` would push its own window forward and could lock
  itself out for as long as it keeps trying.
- **The server waits and retries by itself.** Rejected: the adapter does not retry (ADR-035,
  decision 7), and a tool that blocks without a sign of why is what ADR-035 (decision 2) avoids
  for a hardware token.
- **A code of its own for a limit.** Rejected: code 6 means "retry later" already, the CLI uses
  it for a 429 of a hub, and the field `limit` and the line `limited` tell a limit from a lock.
  The open point of ADR-018 on a code for a lock that does not clear stays where it is.
- **A limit of the CLI as well.** Rejected: its reads have no actor, it writes no call log
  (ADR-037), and a person at the command line is not a loop. The trigger to revisit is the one
  of ADR-037: an agent host that runs the CLI as its tool.

## Open items

- The numbers of the defaults, measured with a real session of an agent.
- A bound on the entries that refused calls write, for a client that ignores `retry_after`, and
  a summary of counts next to the call log, if the count costs too much.
- An option of the server that lowers a limit for one process, never raises it.
- Whether a hub limits requests with a valid token per actor of the register, and whether
  ADR-023 then names that 429 as well, also for the requests of agents without a clone
  (ADR-040).
- Whether `op calls` (ADR-037, decision 10) shows how much of each limit an actor has used.
