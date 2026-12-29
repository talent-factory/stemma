# ADR-034: The API layer and where it runs

**Status:** Accepted

**Amends:** ADR-022

Proposed in STEMMA-421, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on the research note `docs/research/agent-interfaces.md` (STEMMA-420). The tickets STEMMA-422 to
STEMMA-427 build on it; the closing task of the map carries it into chapter 9 and creates the
slices. It amends ADR-022 in one point: the wiring of `stemma-core` and `stemma-remote` moves
from the CLI into `stemma-api` (decision 7). ADR-022 notes the amendment in its history.
Accepted by the author on 2026-12-27, with the first slice, STEMMA-475: it adds the crate
`stemma-api` and moves into it every command that has `--json`, with the mapping of a failure to
its code and the wiring of `stemma-remote`. The second slice, STEMMA-476, moves the commands
without `--json` with their request and result types, and the mapping of the merge gate and the
lease to their codes (ADR-039). Their JSON comes with the tools that offer them: decision 2
counts a command as added to the API when a tool offers it, as ADR-035 reads it in its
consequences. The MCP adapter is built by STEMMA-480, the first slice of ADR-035, which
amends decision 5 of this ADR in one point: the key of a call comes from the start of the server,
not from each call (ADR-035, decision 2). ADR-039 (accepted on 2026-12-29) amends decision 5 in
one further point: a server that is not read-only does not start on a working copy of another
owner (ADR-039, decision 2). ADR-036, accepted with STEMMA-487, amends decision 5 in a further
point: in an enforcing repository a server that is not read-only does not start without a key,
and there every server that is given a key proves at its start that it holds it (ADR-036,
decision 8).

## Context

Chapter 9 names an API server on the core, with the same operations as the CLI, and an MCP
server as an adapter that offers the API as tools. ADR-015 adopted API parity from Scion: every
query and every operation of the CLI is also an operation of the API, and no function exists
only in the CLI. ADR-018 made three things a contract for programs: the JSON output of `--json`,
the line `anchor N:hash`, and the exit codes.

Four questions are open, and the later tickets of the map need their answers:

- whether the server runs next to a working copy, as a part of the hub, or both, and over which
  transport (stdio, a Unix socket, HTTP on a loopback address);
- whether there is one process per agent or one shared server, and how that respects the rule
  of ADR-010 that every actor works in a working copy of its own;
- what "the same operations as the CLI" means in the code, and how the contract of ADR-018
  becomes the format of the API;
- which crate holds the API and what it depends on.

The state of the code, read for this ADR:

- The operations live in `stemma-core`: those on a repository are methods of `Repository`
  (ADR-009, ADR-015, ADR-022), and the requests above the repository are functions of
  `stemma_core::transport` (ADR-030). The core has no JSON and no network dependency.
  `stemma-core::failure` classifies every failure (ADR-018).
- The glue between the parsed arguments and the core, the reading of the actor, the mapping of
  a failure class to its exit code (`by_kind`, `CliError::exit_code`), the text output, and
  every JSON encoder sit in `stemma-cli`: in `cli.rs`, its submodules under `cli/`, and
  `op_log.rs`. The encoders are written by hand; no crate of the workspace depends on `serde`.
  `serde` and `serde_json` are in `Cargo.lock` only because `tree-sitter`, which `stemma-tui`
  reaches through `tree-sitter-highlight`, uses `serde_json` as a build dependency.
- `stemma-remote` holds the HTTP client of `Transport` (ADR-022, ADR-028); the CLI wires it to
  the core for `fetch`, `push`, and the requests above the repository (ADR-030).

The research note (summary and sections 1.1, 2, and 3.1) reports: the MCP specification
defines stdio, where the client starts the server as a subprocess, and Streamable HTTP, which
must validate the header `Origin` and should bind only to `localhost` when it runs locally; the
security page recommends stdio for a server that runs locally, "to limit access to just the MCP
client"; a stdio server takes its credentials from the environment; and the revision 2026-07-28
has no sessions, so state that a server needs travels as an explicit handle. Both large hosts
run a hosted server for their own API; GitHub also ships a local stdio server, one process per
client, and GitLab reaches stdio only through the proxy `mcp-remote`.

## Decision

1. **The API is a layer in a crate of its own, `stemma-api`, called in process.** It holds, for
   every operation of the CLI, the request (the arguments after parsing, as a type), the result
   (a type), the call that runs the operation on the core, and the JSON encoding of the result.
   It also holds the mapping of a failure of an operation to its code of ADR-018, on the
   classification of `stemma-core::failure` (`by_kind` and the cases of code 3 that the core
   reports). The CLI and the MCP adapter (STEMMA-422) each link this layer as a library and call
   it in their own process; neither calls the core for an operation past it. The glue that
   `cli.rs` and `cli/*.rs` hold today between `clap` and the core, and the JSON encoders of
   `cli.rs`, `cli/*.rs`, and `op_log.rs`, move into it. The CLI keeps the parsing of arguments
   (code 2), the text output, the writing of its own output and the code 3 of a write that
   fails, the signal codes, the pager, and the terminal interface of `diff --tui`: they present
   an operation and are no operation.
2. **The JSON of the API is the JSON of `--json`.** The result of an operation is the object
   that the command writes with `--json`, made by the same encoder, with the same field `schema`
   (ADR-018). A command that writes one line per item (`log`, `op log`) gets its items from the
   layer one by one, through an iterator, so that the CLI keeps writing each line as it comes
   and stops when the pipe closes; how the API bounds or pages such a list for a tool is left
   to STEMMA-422. A result that comes with a code other than 0, such as code 4 of
   `diff --exit-code` (a file differs), is answered with the object and the code together. A
   failure is answered with its code of ADR-018 and its message, where the CLI writes the message
   to the standard error stream and ends with the code. A result that exists but could not be
   made durable or written (code 3) is answered with the object and the code together, as the
   CLI writes the object first; a code 3 without a result, such as a `commit` that moved only one
   pointer, is answered with the code and the message only (ADR-018). A command that has no
   `--json` yet gets its object in the slice that adds it to the API, and the CLI gets `--json`
   for it in the same slice: the contract grows on both sides at once, and a caller can test an
   answer of the API with the command line.
3. **The server runs locally, next to a working copy; it is not a part of the hub.** It opens a
   repository on the disk of the machine that runs it, as the CLI does, and reaches a hub only
   through the operations that the CLI has for that (`fetch`, `push`, and the requests of
   ADR-030), over `stemma-remote`. The hub keeps its own requests over the transfer protocol and
   its sign-in (ADR-023, ADR-024). The requests for agents without a clone (STEMMA-427, ADR-015)
   are requests of the hub in that sense, not of this server; where such a request answers with
   what a local operation answers, it uses the same object, so that an agent reads one format.
   How the hub reaches the result types and encoders without the HTTP client of
   `stemma-remote` (a feature of `stemma-api` that leaves it out, or a crate of the types alone)
   is left to STEMMA-427.
4. **The transport is stdio, and the wire is MCP.** The client starts the server as a
   subprocess and speaks to it over its standard input and output; the server opens no socket
   and no port. The protocol on that wire is the one of the MCP adapter (STEMMA-422); the API
   has no wire protocol of its own in phase 6. A program that is no agent uses the CLI with
   `--json`, which answers with the same objects and codes (decision 2).
5. **One process per client, bound to one working copy and one actor at its start.** The process
   takes the working copy from its working directory, or from an option, and the actor from
   `--actor` or `STEMMA_ACTOR`, with no default, as the CLI does (ADR-002); its key comes from
   the same places as for the CLI (ADR-024). A request names neither an actor nor a repository,
   so one process cannot act for two actors in one working copy (ADR-010). A second agent gets a
   working copy of its own with `stemma worktree add` and a process of its own there. The actor
   of an agent names its session (ADR-002); a host that starts the server from a fixed entry of
   its configuration would name the same session for every conversation. Where the session
   comes from when a host starts the process, and whether a request may carry it, is left to
   STEMMA-424, which decides what a call records.
6. **The server keeps no state between two requests.** Each request opens the repository and runs
   as one command of the CLI would: it takes the lock of the references for as long as such a
   command takes it, and a held lock is answered with code 6 (ADR-008, ADR-018). A command of the
   CLI between two requests is therefore seen by the next request. This also fits the revision
   of MCP without sessions.
7. **`stemma-api` depends on `stemma-core` and `stemma-remote` alone.** `stemma-cli` calls
   its operations through `stemma-api`; the wiring of the core and `stemma-remote`, which
   ADR-022 gives to the CLI, moves with them. The CLI keeps its dependency on `stemma-core` for
   the types that its text output and `diff --tui` present, and for the fault injection of its
   tests. `stemma-core` stays without JSON, and without a network dependency (ADR-022). The
   hand-written encoders move unchanged, so the objects of schema 1 stay the same bytes, which
   the existing tests of `--json` check. The layer parses no JSON: the arguments of a tool
   arrive at the MCP adapter, which parses them and builds the request. The slice that adds
   `stemma-api` therefore adds no dependency from outside the workspace; the dependencies of
   MCP and of the parsing of JSON (`serde_json` is in `Cargo.lock` already, through
   `tree-sitter`) come with the adapter, whose slice is level 2 (ADR-004, rule 7) and runs
   `just deps`.

## Consequences

- API parity (ADR-015) holds by construction for every operation that has moved: the CLI is one
  caller of the layer, and the MCP adapter is the other.
- `cli.rs` shrinks, and the move is a large slice of its own before the first tool: every
  command passes through the layer before the MCP adapter offers it. The slices may move the
  commands in groups; a command that has not moved is not offered as a tool.
- Every caller of an operation passes one layer, which is the place where the call log
  (STEMMA-424) and the limit per actor (STEMMA-425) can see each call.
- An agent pays the start of a process once per session of its client, not once per call, and
  holds no lock between calls.
- The actor of a local server is a claim, as for the CLI (ADR-002); stdio adds no proof. What a
  token adds for agents, and where, is the question of STEMMA-423.
- Two processes on one working copy are not refused by this decision, and ADR-010 does not
  support them. The lock of the references does not make them safe: a request that finds it held
  fails at once with code 6 and is retried by its client (ADR-008, ADR-018), and the lock does not
  stop a snapshot of one actor from saving the changes of the other under its own name
  (ADR-010). Whether the server refuses a second actor on a working copy is a question of
  STEMMA-426.

## Alternatives

- **A Unix socket or HTTP on a loopback address, one server for several clients.** Rejected for
  phase 6. A shared server has to tell its callers apart, which a local process cannot prove
  without a credential of its own, and it would hold several actors next to one working copy.
  HTTP on a loopback address must also validate `Origin` against DNS rebinding. The trigger to
  revisit: a measured cost of the start of a process that matters to a client, or a caller that
  needs many calls a second and speaks no MCP.
- **The API on the hub, or on both sides.** Rejected: an operation on a working copy needs the
  working copy, and the hub has none (ADR-009, ADR-022). The hub computes and delivers for agents
  without a clone through its own requests (ADR-015, STEMMA-427).
- **A wire protocol of the API of its own (JSON-RPC over stdio) next to MCP.** Rejected for phase
  6: it would need its own framing, version, and errors next to those of MCP and of ADR-018, for a
  caller that the CLI with `--json` serves already.
- **The layer in `stemma-core`.** Rejected: the core would gain JSON, which nothing in it needs,
  and, for `fetch` and `push`, the HTTP client, which ADR-022 keeps out of it.
- **The layer in `stemma-cli`, with the MCP adapter as a module of the CLI.** Rejected: the
  request and result types would then be reachable only through a binary crate, and the hub
  could not use the objects (decision 3).
- **The MCP adapter calls the CLI as a subprocess per call.** Rejected: a process start and a
  parse of text per call, and the adapter would depend on the text of messages, which ADR-018
  leaves free.

## Open items

- Whether the API gets a wire of its own; see the trigger under "Alternatives".
- The tools, their granularity, and how the MCP adapter is shipped (STEMMA-422).
- Tokens for agents (STEMMA-423), the call log (STEMMA-424), the limit per actor (STEMMA-425),
  parallel agents on one working copy (STEMMA-426), and agents without a clone (STEMMA-427).
- How a tool bounds or pages a long list such as `log` or `op log` (STEMMA-422); the layer
  hands out the items one by one (decision 2).
- Where the session of an agent comes from when a host starts the server (STEMMA-424,
  decision 5).
