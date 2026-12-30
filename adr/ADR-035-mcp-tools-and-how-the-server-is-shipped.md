# ADR-035: The tools of the MCP server and how it is shipped

**Status:** Accepted

**Amends:** ADR-034

Proposed in STEMMA-422, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 and the research note `docs/research/agent-interfaces.md` (STEMMA-420). The closing
task of the map carries it into chapter 9 and creates the slices. It answers open question 1 of
chapter 9 (how coarse or fine the tools are) and the items of ADR-034 that name STEMMA-422: the
tools, their granularity, the bounds of a long list, and how the MCP adapter is shipped.
It decides against Symposium for phase 6; STEMMA-74 stays open (decision 11).
It amends ADR-034, decision 5, in one point: the key comes from the start of the server, not from
each call (decision 2). ADR-034 notes the amendment in its history.
Accepted by the author on 2026-12-29, with the first slice, STEMMA-480: it adds the crate and
binary `stemma-mcp` on `stemma-api`, with a framing of JSON-RPC of its own on `serde_json` (one
message per line, the revision 2026-07-28 over stdio, no crate of MCP; decision 10), the start
checks (`crates/stemma-api/src/agent.rs`: the session, a key on a hardware token, the binding of
ADR-036, decision 8, and the owner of ADR-039, decision 2), the envelope with its `outputSchema`
(decision 6), and the first five tools `log`, `op_log`, `status`, `commit`, and `pr_show`, whose
commands have `--json` already. The other tools of decision 3 come with their commands; `tag_list`
and `remote_list` wait for the option `--limit` of their commands (decision 8). ADR-039
(accepted on 2026-12-29) amends decision 6 in one point: the envelope of a failure that has a
cause carries it in the field `cause`, next to `result` and never inside it (ADR-039, decisions
3 and 4; STEMMA-489).
ADR-038 (accepted on 2026-12-29) amends decision 6 in one point: the envelope gains the field
`limit`, present only with code 6 after a limit per actor or a 429 of a hub.
STEMMA-137 completes the group "Reads without a snapshot" with `op_verify` (local form),
`branch_list`, `tag_list`, `worktree_list`, `remote_list`, `lease_show`, `pr_list`,
`check_list`, and `diff_commits`. Their commands get `--json` where they lacked it (`branch` for
its list, `worktree list`, `lease show`, `pr list`, `check list`, `op verify` without `--hub`,
and `diff` in both forms) and `--limit` for every list, with the order of decision 8.
STEMMA-482 adds the groups "Reads with a snapshot" (`diff_working_copy`) and "Writes to the
working copy and the branches" (`track`, `switch`, `branch_create`, `merge`, `rebase`). Their
commands get `--json` (`track`, `switch` without `--dry-run`, `branch NAME`, `merge`,
`rebase`); a conflict after `switch`, `merge`, or `rebase` is code 0 with the paths and their
sides as `status --json` lists them (ADR-039, decision 7). The paths of `track` and
`diff_working_copy` are relative to the root, as for `diff_commits`.
STEMMA-483 adds the groups "Pull requests and checks" and "Exchange with a hub": `pr_open`,
`pr_approve`, `pr_close`, `pr_merge`, `pr_submit`, `check_record`, `fetch`, and `push`, with
`--json` for `pr open`, `pr approve`, `pr close`, `pr merge`, and `check record`. A result that
stands although the command failed after its entry, such as a statement whose submission did not
finish, is in `result` next to the failure, and `pr_merge` passes the key of the server for a pull
request of a hub only, since the command refuses `--key` for one of a clone.

## Context

ADR-034 (Proposed) puts every operation of the CLI into a layer, `stemma-api`, whose result is
the object of `--json` and whose failure carries its code of ADR-018. The MCP adapter calls this
layer in its own process; the process runs locally over stdio, is bound at its start to one
working copy and one actor, and keeps no state between two requests. A command that has not
moved into the layer is not offered as a tool.

Four questions are open for the adapter:

- how coarse or fine a tool is: one per command, one per object with a `method` argument, or one
  per task such as "open a pull request with these changes";
- which operations an agent gets as a tool at all, and which stay with humans;
- how a result and an exit code of ADR-018 travel in MCP;
- how the adapter is built and installed, and whether it is offered through Symposium.

What the sources and the repository say:

- MCP separates a protocol error (unknown tool, malformed request), a JSON-RPC error, from an
  error of the execution, a result with `isError: true` that clients should hand to the model so
  that it can correct itself. A tool may declare an `outputSchema`, and then its result carries
  `structuredContent` that conforms to it, with the serialized JSON as text as well. Annotations
  (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) are hints that a client
  treats as untrusted. The tool list must not vary per connection, but may vary by the
  authorization presented; the revision 2026-07-28 has no sessions and no `initialize`
  handshake (research note, sections 1.1 and 2).
- GitHub and GitLab arrive between the extremes: bundled reads per object, one write per
  operation, toolsets, and a read-only mode. The reference Git server of MCP has one tool per
  Git command and reaches every repository of the process without `--repository` (section 1).
- A boolean `isError` cannot say "made, but not finished" (3), "damage, do not retry" (5), or
  "a lock is held, retry later" (6), and MCP counts invalid input as an error of the execution,
  where ADR-018 gives it code 2 (section 7).
- `readOnlyHint` does not follow the split into commands with and without an actor: `status` and
  `diff` against the working copy take a snapshot and may write an entry of the operation log,
  `diff` between two commits writes nothing, and `pr show --remote` needs an actor and writes
  nothing (section 7, ADR-002, ADR-011).
- Some operations are refused to an agent by the core, whatever program calls it: the purge
  (ADR-014), the option `--take-over`, the owner override (ADR-004, rule 2; only a human holds
  the owner role), `enforce`, `remote pin`, and a change of the register entry of another
  identity, which only an owner makes. Others are open to an agent today: `remote add` and
  `remote remove`, `worktree add`, `op anchor`, the requests of an account or a namespace on a
  hub, and a change of the register entry of the agent itself. ADR-004 puts the register and
  the policy files at level 3, which is the approval of a change that touches them, not a
  refusal at run time.
- Several commands take a key file (`--key`) or a directory (`-C`). An argument that names a file
  would let the model choose which key signs. In the same way, `pr merge --level` sets the level
  that the merge gate checks for a pull request of a clone, with 3, the strictest, as default.
- `push --delete` deletes a branch or a tag on the hub, and `pr open`, `pr approve`, and
  `pr close` with `--offline` leave a statement that `pr submit` sends later (chapter 12). The
  same happens without `--offline` when the hub cannot be reached: the entry is written, the
  command ends with code 3, and its message names `pr submit`. A closed pull request cannot be
  opened again; the next one needs a new head (ADR-004, rule 3).
- `pr list` lists the pull requests in the order of their openings, the oldest first. Only `log`
  and `op log` have an option `--limit`.
- At the levels 2 and 3 the merge gate asks for check results (ADR-019), which `check record`
  writes.
- A key on a hardware token (`sk-ssh-ed25519`) needs a touch for every signature, and the CLI
  announces the touch on its standard error stream (chapter 12). A server over stdio has no
  such channel to the person: its standard error stream goes to the log of the host.
- STEMMA-74 holds an assessment of Symposium (`cargo agents`, 2026-10-24): it reads the
  dependencies of a Rust workspace and installs the skills and MCP servers that those crates
  ship; for Stemma as a provider it becomes interesting once the crate of the MCP server exists
  and `stemma-core` is published on crates.io. Neither holds today.

## Decision

1. **One tool per operation of the API, split by what it does to the repository.** A tool is one
   form of a command of the CLI: a command whose forms read and write becomes several tools, so
   that each tool has one set of annotations (`tag` becomes `tag_list` and `tag_set`, `branch`
   becomes `branch_list` and `branch_create`, `diff` becomes `diff_working_copy` and
   `diff_commits` between two commits). Reads are not bundled into one tool with a `method`
   argument, and no tool runs several operations as one task. An agent composes a task from
   tools, as a person composes it from commands: every step then has its own result, its own
   code, and its own entry in the operation log, and a failure in the middle of a task shows
   which step failed. A task tool would have to report a partial result of several operations,
   which the codes of ADR-018 do not express. The name of a tool is the command in snake case,
   followed, for a command with several forms, by a word for each form (`list`, `set`, `create`,
   `working_copy`, `commits`), without a prefix: `status`, `op_log`, `pr_open`, `tag_list`. A client keeps the
   tools of two servers apart by the name of the server.
2. **A tool takes neither an actor, nor a repository, nor a key.** The actor and the working copy
   are bound at the start of the process (ADR-034, decision 5). A key that signs or signs in
   (`pr`, `push`, `fetch` for a remote with sign-in, `pr show --remote`) comes from one option
   of the server at its start, where the CLI takes `--key` per command; this refines ADR-034,
   decision 5, which names the same places as for the CLI. How an agent proves itself towards a
   hub beyond the key is the question of STEMMA-423. A tool takes the other arguments of its
   command under the names of the long options, in snake case (`message`, `first_parent`,
   `remote`). A positional argument takes the name of its placeholder in the synopsis of
   chapter 12, in English and snake case (`paths`, `branch`, `pull`, `references`), as a list
   where the command takes several. `diff_working_copy` and `diff_commits` take `commits` and
   `paths` as two fields, so that neither the separator `--` nor the prefix `b3:` tells them
   apart. These options are left out:
   - The options that present a result and are no operation are left out: `--json` (a tool
     always answers with the object), `--tui`, and `diff --exit-code` (the object says whether a
     file differs, so the code 4 does not occur in a tool).
   - The options that widen what a call may do are left out: `--take-over` everywhere,
     `switch --discard`, which drops changes of the working copy, `push --delete`, and
     `pr merge --level`, so that the default level 3 holds for a pull request of a clone and a
     lower level stays with a human at the command line.
   - `--offline` of the pull request tools: with a remote, a statement goes to the hub at once,
     and `pr_submit` sends the statements that a hub out of reach left behind (code 3).
     `switch --dry-run` is left out as well.
   - A key on a hardware token: the server refuses one at its start in phase 6, since the touch
     that every signature needs could not be announced to the person, and a tool would block
     without a sign of why. A later slice may add a way to announce it.
3. **The first tools.** The slices offer these 28 tools, in groups, as their commands move into
   `stemma-api`:

   | Group | Tools | `readOnlyHint` | `openWorldHint` |
   |---|---|---|---|
   | Reads without a snapshot | `log`, `op_log`, `op_verify`, `branch_list`, `tag_list`, `worktree_list`, `remote_list`, `lease_show`, `pr_list`, `pr_show`, `check_list`, `diff_commits` | true | false; true for `pr_show` |
   | Reads with a snapshot | `status`, `diff_working_copy` | false | false |
   | Writes to the working copy and the branches | `track`, `commit`, `switch`, `branch_create`, `merge`, `rebase` | false | false |
   | Pull requests and checks | `pr_open`, `pr_approve`, `pr_close`, `pr_merge`, `pr_submit`, `check_record` | false | true |
   | Exchange with a hub | `fetch`, `push` | false | true |

   `op_verify` checks the chain locally; its form with `--hub` is not part of the first list.
   `destructiveHint` is true for `push` and `pr_close`, and false for every other tool that is
   not read-only. The local tools remove no object and no entry, and every earlier state stays
   in the store and the operation log (ADR-011). `pr_approve`, `pr_merge`, `pr_submit`, and
   `check_record` add a statement or move `main` forward, and take nothing back. `push` may move
   a branch on the hub to a commit that does not descend from the old one, and `pr_close` ends a
   pull request for good. `check_record` lets an agent that ran the tests record their result,
   which the gate asks for at the levels 2 and 3; whose result counts is the rule of ADR-019. The annotations describe the
   tool to the client; the authorizer and the register decide (ADR-002), so an agent whose role
   may not merge gets the failure of `pr_merge`, as from the CLI.
4. **What stays with humans is not a tool.** The server offers no tool for these operations, in
   two groups:
   - Refused to an agent by the core: the owner override (`lease override`), the purge in every
     form (`purge`, `--resume`, `--abort`, ADR-014), `--take-over`, `enforce`, `remote pin`, and
     a change of the register entry of another identity.
   - Left out by this decision, although the core lets an agent run them: the other changes of
     the register (`register` in every form), `init`, the rest of the trust in a hub
     (`remote add`, `remote remove`, `remote visibility`, `op anchor`), the accounts and
     namespaces of a hub (`account`, `namespace`), and `clone` and `worktree add`, which make a
     working copy outside the one the process is bound to. They change what a repository
     trusts, or they are the work of the human who sets up agents.

   Leaving them out is no boundary. The first group is refused by the core whatever program
   calls it; the second stays open to an agent with a shell through the CLI. Whether the core
   should refuse the second group to an agent as well is a question for STEMMA-423. Leaving
   them out keeps the tool list from offering a model what it may not, or should not, do
   through this process.
5. **Later, not never.** `op_restore`, `tag_set`, `tag_delete`, the rename and the deletion of a
   branch, `push` with `--delete`, `lease take` and `lease release`, `worktree remove`,
   `--offline`, `switch --dry-run`, `remote verify`, `activity`, a key on a hardware token, and the form of `op verify` with `--hub` are operations that an
   agent may be allowed, but that no task of the first list needs. Each comes as a tool, or as
   an argument of a tool, in a slice of its own, with its annotations, when a caller asks for
   it.
6. **A result travels as an envelope with the code.** Every answer of a tool is the object
   `{"schema": 1, "code": N, "result": ..., "message": ..., "truncated": ...}` in
   `structuredContent`, with the same JSON as text. `code` is the exit code of ADR-018 that the
   CLI would end with. `result` is the object of `--json` (ADR-034, decision 2), or the list of
   its objects for a command that writes one line per item; it is absent when the operation has
   no result, as for a failure without an object. `message` is the text that the CLI writes to
   the standard error stream, warnings at code 0 included; it is absent when that text is empty,
   and present whenever `code` is not 0. `truncated` is present only for a list (decision 8).
   `isError` is true whenever `code` is not 0, including code 3 with a result. The field
   `schema` of the envelope follows the rule of ADR-018: it is the one number of all objects, so
   a change of the envelope that removes, renames, or retypes a field raises it for the objects
   of `--json` as well. Every tool declares an `outputSchema` for its envelope, so that a client
   can check a result against the contract.
7. **Errors keep the codes of ADR-018.** Arguments that do not match the input schema of a tool,
   or that the adapter cannot turn into a request, are answered as a result with `isError` and
   code 2, not as a protocol error, so that the model sees them and can correct the call. Only
   an unknown tool and a malformed request are protocol errors. The adapter does not retry: a
   held lock is answered at once with code 6 (ADR-034, decision 6). The description of every
   tool, and the description of `code` in its `outputSchema`, tell the model that 6 means
   "retry later", 5 "damage, do not retry", and 3 "made, but not finished; read the message".
   A limit per actor (STEMMA-425) answers as a result of the tool, not as an error of the
   transport, so that the model sees it; its code is left to STEMMA-425.
8. **A long list is bounded, not paged.** The tools whose command writes one line per item
   (`log`, `op_log`, `branch_list`, `tag_list`, `pr_list`, `check_list`, `worktree_list`,
   `remote_list`) take an argument `limit`, which is the option `--limit` of the command. `log`
   and `op log` have it; the other commands get it in the slice that offers their tool, as the
   contract grows on both sides at once (ADR-034, decision 2). In a tool it has a default of 50
   and a maximum of 500, where the CLI shows all items, or 20 entries for `op log`, and has no
   maximum. The adapter takes that many items, from the iterator of the layer for `log` and
   `op log` (ADR-034, decision 2) and from the list of the layer for the others, and sets
   `truncated` to true if one more exists. `pr_list` passes the bound into the layer, which recounts
   the approvals of the kept pull requests only. A bound keeps the newest items: `log` writes each
   commit before its parents and `op log` the newest entry first, as the CLI does; `pr_list` and
   `check_list` keep the order of the openings and of the records but take the last items, so that a
   new pull request is never cut off; the lists by name (`branch_list`, `tag_list`, `worktree_list`,
   `remote_list`) take the first items by name. Paging, that is a start after the last item shown,
   needs an option of the CLI as well (ADR-034, decision 2), and comes when a caller needs more than
   the maximum.
9. **A read-only mode.** The option `--read-only` of the server lists only the tools whose
   `readOnlyHint` is true. It offers neither `status` nor `diff_working_copy`, which take a
   snapshot, but offers `diff_commits`. The list is fixed at the start of the process and the
   same for every request, which MCP allows. There are no toolsets: 28 tools are a short list.
10. **The adapter is a crate and a binary of its own, `stemma-mcp`.** It depends on `stemma-api`
    (ADR-034, decision 7), on the parsing of JSON, and on a crate that speaks MCP over stdio or a
    framing of its own, which its first slice chooses at level 2 with `just deps` (ADR-004, rule
    7); the choice requires the revision 2026-07-28 and stdio, and needs no HTTP server.
    `stemma-cli` does not depend on it, so the CLI gains no dependency of MCP, and a user who
    runs no agent builds none. The binary carries the version of the workspace. It takes the
    actor (`--actor` or `STEMMA_ACTOR`) and the working copy (its working directory or `-C`) as
    the CLI does, and the key and `--read-only` as options of its own. A host starts it from its
    configuration, for example as the command `stemma-mcp --actor "agent ..."` in the working
    copy of the agent. It is installed with `cargo install --path crates/stemma-mcp` until the
    crates are published.
11. **Not through Symposium in phase 6.** Symposium installs what a crate ships for the projects
    that depend on that crate. The users of the MCP server are agents that work in a Stemma
    repository of any language, not projects that depend on `stemma-core`, and no crate of
    Stemma is on crates.io. The book and the help of `stemma-mcp` describe the configuration of a
    host instead. STEMMA-74 stays open with this trigger: `stemma-core` is to be published on
    crates.io.

## Consequences

- Most commands of the first list have no `--json` yet (`track`, `switch`, `merge`, `rebase`,
  `branch`, `diff`, `lease show`, `worktree list`, `op verify`, `pr list`, `pr open`,
  `pr approve`, `pr close`, `pr merge`, `check`). Each list command without `--limit` gets the
  option in the same slice (decision 8). Each gets its object in the slice that offers its tool,
  and the CLI gets `--json` for it in the same slice (ADR-034, decision 2), with an entry in the
  command line reference.
- The envelope is a format of its own next to the objects of `--json`; the CLI has no envelope,
  since its exit code and its standard error stream carry what the envelope carries. A test of a
  tool compares its `result` with the output of the command with `--json`.
- The list of tools grows command by command, and one command may give several tools. The tool
  list is part of the contract: renaming or removing a tool or an argument breaks the callers of
  the server as a renamed option breaks a script, and is named in the book as such.
- An agent reaches the operations left out only through the CLI, where the core refuses those of
  the first group of decision 4; the tool list does not suggest any of them.
- A host needs one entry of its configuration per working copy and actor, since the process is
  bound to both at its start.

## Alternatives

- **One tool per task** (for example "commit these paths and open a pull request"). Rejected: a
  task hides several operations, entries, and failures behind one result, and the codes of
  ADR-018 describe one operation. The trigger to revisit: a task that agents repeat often and
  that fails in a way they cannot recover from step by step.
- **One tool per command, with the forms as an argument** (`tag` with an argument `action`), or
  reads bundled per object as GitHub does. Rejected: a tool that reads and writes cannot be
  marked read-only, and the read-only mode could not offer it.
- **No envelope; the object of `--json` alone in `structuredContent`, the code in `isError`.**
  Rejected: a boolean cannot carry the codes 3, 5, and 6, and the object of code 3 would be lost
  or would look like a success.
- **Invalid arguments as a protocol error.** Rejected: a client need not show a protocol error to
  the model, which then cannot correct its call; MCP recommends the result with `isError`.
- **Paging with a cursor.** Deferred: it needs a start option of the CLI for parity, and no caller
  has asked for more than the bound.
- **A subcommand `stemma mcp` of the CLI.** Rejected: the CLI would carry the dependencies of
  MCP for every user, and a level 2 dependency for every build of the CLI.
- **Offering every operation and relying on the core.** Rejected: a model that sees a tool tries
  it; a refusal of a purge or an owner override costs a call for nothing, and the operations of
  the second group of decision 4 are not refused at all.
- **Symposium now.** Deferred: see decision 11.

## Open items

- *Settled in STEMMA-480:* a framing of its own on `serde_json`, without a crate of MCP.
- The JSON schemas of the envelope and of each object, which the slices write with their tools.
- Whether the core refuses the second group of decision 4 to an agent (STEMMA-423).
- Tokens for agents (STEMMA-423), what a call records and where the session comes from
  (STEMMA-424), the limit per actor and its code (STEMMA-425), parallel agents on one working
  copy (STEMMA-426), and the tools of a hub for agents without a clone (STEMMA-427).
- How a server announces the touch of a hardware token, so that such a key can be allowed.
- Symposium, when `stemma-core` is published (STEMMA-74).
