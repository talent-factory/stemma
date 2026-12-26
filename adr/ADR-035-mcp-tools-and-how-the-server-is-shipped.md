# ADR-035: The tools of the MCP server and how it is shipped

**Status:** Proposed

Proposed in STEMMA-422, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 and the research note `docs/research/agent-interfaces.md` (STEMMA-420). It waits for
the author. The closing task of the map carries it into chapter 9 and creates the slices. It
answers open question 1 of chapter 9 (how coarse or fine the tools are) and the items of ADR-034
that name STEMMA-422: the tools, their granularity, the bounds of a long list, and how the MCP
adapter is shipped. It settles STEMMA-74 (Symposium) for phase 6.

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
  treats as untrusted. The tool list must not vary per connection; the revision 2026-07-28 has no
  sessions (research note, sections 1.1 and 2).
- GitHub and GitLab arrive between the extremes: bundled reads per object, one write per
  operation, toolsets, and a read-only mode. The reference Git server of MCP has one tool per
  Git command and reaches every repository of the process without `--repository` (section 1).
- A boolean `isError` cannot say "made, but not finished" (3), "damage, do not retry" (5), or
  "a lock is held, retry later" (6), and MCP counts invalid input as an error of the execution,
  where ADR-018 gives it code 2 (section 7).
- `readOnlyHint` does not follow the split into commands with and without an actor: `status` and
  `diff` against the working copy take a snapshot and write an entry of the operation log, while
  `pr show --remote` needs an actor and writes nothing (section 7, ADR-002, ADR-011).
- ADR-004 reserves operations for humans: the owner override (rule 2), the purge (ADR-014), and,
  at level 3, the register, the policy files, and the option `--take-over`. The core enforces
  them through the authorizer and the register (ADR-002), whatever program calls it.
- Several commands take a key file (`--key`) or a directory (`-C`). An argument that names a file
  would let the model choose which key signs.
- STEMMA-74 holds an assessment of Symposium (`cargo agents`, 2026-10-24): it reads the
  dependencies of a Rust workspace and installs the skills and MCP servers that those crates
  ship; for Stemma as a provider it becomes interesting once the crate of the MCP server exists
  and `stemma-core` is published on crates.io. Neither holds today.

## Decision

1. **One tool per operation of the API, split by what it does to the repository.** A tool is one
   form of a command of the CLI: a command whose forms read and write becomes several tools, so
   that each tool has one set of annotations (`tag` becomes `tag_list` and `tag_set`, `branch`
   becomes `branch_list` and `branch_create`). Reads are not bundled into one tool with a
   `method` argument, and no tool runs several operations as one task. An agent composes a task
   from tools, as a person composes it from commands: every step then has its own result, its
   own code, and its own entry in the operation log, and a failure in the middle of a task shows
   which step failed. A task tool would have to report a partial result of several operations,
   which the codes of ADR-018 do not express. The name of a tool is the command in snake case,
   without a prefix: `status`, `op_log`, `pr_open`. A client keeps the tools of two servers apart
   by the name of the server.
2. **A tool takes neither an actor, nor a repository, nor a key.** The actor and the working copy
   are bound at the start of the process (ADR-034, decision 5). A key that signs (`pr`, `push`,
   the hub forms of `fetch` and `pr show`) comes from an option of the server at its start, as
   the actor does; how an agent proves itself towards a hub beyond the key is the question of
   STEMMA-423. A tool takes the other arguments of its command under the names of the long
   options, in snake case (`message`, `first_parent`, `remote`). The options that present a
   result and are no operation are left out: `--json` (a tool always answers with the object),
   `--tui`, and `diff --exit-code` (the object says whether a file differs, so the code 4 does
   not occur in a tool).
3. **The first tools.** The slices offer these 24 tools, in groups, as their commands move into
   `stemma-api`:

   | Group | Tools | `readOnlyHint` | `openWorldHint` |
   |---|---|---|---|
   | Reads without a snapshot | `log`, `op_log`, `op_verify`, `branch_list`, `tag_list`, `worktree_list`, `remote_list`, `lease_show`, `pr_list`, `pr_show` | true | false; true for `pr_show` |
   | Reads with a snapshot | `status`, `diff` | false | false |
   | Writes to the working copy and the branches | `track`, `commit`, `switch`, `branch_create`, `merge`, `rebase` | false | false |
   | Pull requests | `pr_open`, `pr_approve`, `pr_close`, `pr_merge` | false | true |
   | Exchange with a hub | `fetch`, `push` | false | true |

   `op_verify` checks the chain locally; its form with `--hub` is not part of the first list. Every
   tool that is not read-only sets `destructiveHint` to false: none of them removes an object
   or an entry, and every earlier state stays in the store and the operation log (ADR-011).
   `switch` leaves out `--discard`, which drops changes of the working copy, and no tool has
   `--take-over`. The annotations describe the tool to the client; the authorizer and the
   register decide (ADR-002), so an agent whose role may not merge gets the failure of
   `pr_merge`, as from the CLI.
4. **What stays with humans is not a tool.** The server offers no tool for the owner override
   (`lease override`), the purge in every form (`purge`, `--resume`, `--abort`, ADR-014), the
   changes of the register (`register` in every form), `enforce`, `init`, the option
   `--take-over`, the trust in a hub (`remote add`, `remote remove`, `remote pin`,
   `remote visibility`, `op anchor`), the accounts and namespaces of a hub (`account`,
   `namespace`), and `clone` and `worktree add`, which make a working copy outside the one the
   process is bound to. These are the operations that ADR-004 and ADR-014 give to a human, or
   that change what a repository trusts. Leaving them out is no boundary: the authorizer refuses
   them to an agent whatever program calls the core, and an agent with a shell can call the CLI.
   It keeps the tool list from offering a model what it may not do.
5. **Later, not never.** `op_restore`, `tag_set`, `tag_delete`, the rename and the deletion of a
   branch, `lease take` and `lease release`, `worktree remove`, `pr submit`, `activity`, and the
   form of `op verify` with `--hub` are operations that an agent may be allowed, but that no task
   of the first list needs. Each comes as a tool in a slice of its own, with its annotations,
   when a caller asks for it.
6. **A result travels as an envelope with the code.** Every answer of a tool is the object
   `{"schema": 1, "code": N, "result": ..., "message": ..., "truncated": ...}` in
   `structuredContent`, with the same JSON as text. `code` is the exit code of ADR-018 that the
   CLI would end with. `result` is the object of `--json` (ADR-034, decision 2), or the list of
   its objects for a command that writes one line per item; it is absent when the operation has
   no result, as for a failure without an object. `message` is the text that the CLI writes to
   the standard error stream, present whenever `code` is not 0. `isError` is true whenever `code`
   is not 0, including code 3 with a result. The field `schema` of the envelope follows the
   rule of ADR-018: one number with the objects inside it. Every tool declares an `outputSchema`
   for its envelope, so that a client can check a result against the contract.
7. **Errors keep the codes of ADR-018.** Arguments that do not match the input schema of a tool,
   or that the adapter cannot turn into a request, are answered as a result with `isError` and
   code 2, not as a protocol error, so that the model sees them and can correct the call. Only
   an unknown tool and a malformed request are protocol errors. The adapter does not retry: a
   held lock is answered at once with code 6 (ADR-034, decision 6), and the instructions of the
   server tell the model that 6 means "retry later", 5 "damage, do not retry", and 3 "made, but
   not finished; read the message". A limit per actor (STEMMA-425) answers as a result of the
   tool, not as an error of the transport, so that the model sees it.
8. **A long list is bounded, not paged.** The tools whose command writes one line per item
   (`log`, `op_log`, `branch_list`, `tag_list`, `pr_list`, `worktree_list`, `remote_list`) take
   an argument `limit`, with a default of 50 and a maximum of 500; the adapter takes that many
   items from the iterator of the layer (ADR-034, decision 2) and sets `truncated` to true if one
   more exists. `log` and `op_log` show the newest items first, as the CLI does. Paging, that is
   a start after the last item shown, needs an option of the CLI as well (ADR-034, decision 2),
   and comes when a caller needs more than the maximum.
9. **A read-only mode.** The option `--read-only` of the server lists only the tools whose
   `readOnlyHint` is true. The list is fixed at the start of the process and the same for every
   request, as MCP requires. There are no toolsets: 24 tools are a short list.
10. **The adapter is a crate and a binary of its own, `stemma-mcp`.** It depends on `stemma-api`
    (ADR-034, decision 7), on the parsing of JSON, and on the crate that speaks MCP over stdio,
    which its first slice chooses at level 2 with `just deps` (ADR-004, rule 7); the choice
    requires the revision 2026-07-28 and stdio, and needs no HTTP server. `stemma-cli` does not
    depend on it, so the CLI gains no dependency of MCP, and a user who runs no agent builds
    none. The binary carries the version of the workspace, and its start names the actor and the
    working copy as the CLI does. A host starts it from its configuration, for example as the
    command `stemma-mcp --actor "agent ..."` in the working copy of the agent. It is installed
    with `cargo install --path crates/stemma-mcp` until the crates are published.
11. **Not through Symposium in phase 6.** Symposium installs what a crate ships for the projects
    that depend on that crate. The users of the MCP server are agents that work in a Stemma
    repository of any language, not projects that depend on `stemma-core`, and no crate of
    Stemma is on crates.io. The book and the help of `stemma-mcp` describe the configuration of a
    host instead. STEMMA-74 stays open with this trigger: `stemma-core` is to be published on
    crates.io.

## Consequences

- Most commands of the first list have no `--json` yet (`track`, `switch`, `merge`, `rebase`,
  `branch`, `diff`, `lease show`, `worktree list`, `op verify`, the forms of `pr`). Each gets its
  object in the slice that offers its tool, and the CLI gets `--json` for it in the same slice
  (ADR-034, decision 2), with an entry in the command line reference.
- The envelope is a format of its own next to the objects of `--json`; the CLI has no envelope,
  since its exit code and its standard error stream carry what the envelope carries. A test of a
  tool compares its `result` with the output of the command with `--json`.
- The list of tools grows command by command, and one command may give several tools. The tool
  list is part of the contract: renaming or removing a tool or an argument breaks the callers of
  the server as a renamed option breaks a script, and is named in the book as such.
- An agent reaches the operations reserved for humans only through the CLI, where the
  authorizer refuses them to it; the tool list does not suggest them.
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
- **Offering every operation and relying on the authorizer.** Rejected: a model that sees a tool
  tries it, and a refusal of a purge or an owner override costs a call and leaves a trace for
  nothing.
- **Symposium now.** Deferred: see decision 11.

## Open items

- The crate that speaks MCP, or a framing written on the parsing of JSON (the first slice of
  `stemma-mcp`).
- The JSON schemas of the envelope and of each object, which the slices write with their tools.
- Tokens for agents (STEMMA-423), what a call records and where the session comes from
  (STEMMA-424), the limit per actor (STEMMA-425), parallel agents on one working copy
  (STEMMA-426), and the tools of a hub for agents without a clone (STEMMA-427).
- Symposium, when `stemma-core` is published (STEMMA-74).
