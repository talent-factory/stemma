# MCP server

An agent host starts `stemma-mcp` for one working copy and one actor, lists its tools, and calls
them over stdio; every answer carries the envelope with the exit code of the CLI, and every call
lands in the call log.

## Sub-features

- `mcp-list` lists the tools with input and output schemas.
- `mcp-read-only` offers only the tools with `readOnlyHint` under `--read-only`.
- `mcp-envelope-ok` answers a successful call with `code` 0, a `result`, and `isError` false.
- `mcp-envelope-error` answers a failed call with the exit code as `code`, a `message`, and
  `isError` true.
- `mcp-write` changes the repository through a tool (for example `commit`) like the CLI does.
- `mcp-call-log` records every call; `stemma op calls` lists it.
- `mcp-start-refusal` ends the server at its start with exit 1 for a wrong actor or a foreign
  owner.

## How to get to it (user POV)

- A host configuration with the command `stemma-mcp` and the arguments
  `--actor "<actor>" -C <working copy>` (or `STEMMA_ACTOR`), optionally `--read-only` and
  `--key <file>`.
- The host sends JSON-RPC lines: `tools/list` and `tools/call` with `name` and `arguments`, each
  with `_meta` of revision 2026-07-28.

## Driving it with verify-stemma

Preconditions:

- Seeded: `launch.sh --seed`.
- No merge with a conflict in this run: after one, the server does not start (see the Gotchas of
  [Branches and merge](./branches-merge.md)).

- **List.** Run `$S/mcp.sh "$ENV" list -- tools/list`. Exit 0, `id 1 tools/list tools=27`
  (all tools but `push`, which needs `--key`). The names are in `.out`:
  `jq -r '.result.tools[].name' "$EVIDENCE/<NN>-list.out"`.
- **Read-only.** Run `$S/mcp.sh "$ENV" list-ro --read-only -- tools/list`. Exit 0, `tools=12`,
  each with `"readOnlyHint":true`.
- **Read.** Run `$S/mcp.sh "$ENV" read --read-only -- 'log={"limit":1}'`. Exit 0,
  `id 1 log code=0 isError=false`; `structuredContent.result[0].working_copy` is `true` and
  `content[0].text` parses to the same object.
- **Write.** Run `$S/run.sh "$ENV" write-m --sh 'printf "m\n" > m.txt'`, then
  `$S/mcp.sh "$ENV" write -- 'track={"paths":["m.txt"]}' 'commit={"message":"via mcp"}'`.
  Exit 0, both `code=0`. Read back with the CLI: `$S/run.sh "$ENV" log-after log -n 2 --json`
  shows `"message":"via mcp"` with the run's actor as `author`.
- **Failure.** Run `$S/mcp.sh "$ENV" fail -- 'commit={"message":"  "}'`. Exit 0 (the server
  ran), `id 1 commit code=1 isError=true`, `message` starts with `stemma:`.
- **Read-only refuses a write.** Run
  `$S/mcp.sh "$ENV" ro-write --read-only -- 'commit={"message":"x"}'`. Exit 0,
  `jsonrpc-error=-32602` with the message that the tool `commit` is not offered
  by a server started with `--read-only`.
- **Call log.** Run `$S/run.sh "$ENV" calls op calls -n 4`. Exit 0; the newest entries are
  `commit code 1`, `commit code 0` with `oplog <n>`, `track code 0`, and `log code 0`, each with
  the run's actor; the refused read-only request has no entry.
- **Foreign actor.** Start the server as another agent (one command):

  ```sh
  $S/run.sh "$ENV" foreign --sh \
    'STEMMA_ACTOR="agent other-1 model=unknown session=x sponsor=verify" \
     "$STEMMA_MCP_BIN" -C "$WC" </dev/null'
  ```

  Exit 1, stderr
  `stemma-mcp: the working copy belongs to ...`, no answer on stdout.
- **Proof.** The `.requests.jsonl` and `.out` files of each MCP step, and the `op calls` step.

## Gotchas

- A request that the server refuses as a JSON-RPC error (an unknown or withheld tool) writes no
  entry of the call log; only a call that ran does.
- There is no `initialize`; a request without `_meta` and its `protocolVersion` is refused.
  `mcp.sh` adds it.
- The server exits 0 when its input ends, whatever the tools answered: the tool's outcome is
  `structuredContent.code`, not the exit code of the process.
- The argument names come from `inputSchema` in `tools/list` (for example `paths` for `track`);
  check them there before writing a request: an unknown argument answers `code=2`, as wrong
  arguments do on the CLI.
- The working copy belongs to the run's actor. A server started with another actor and without
  `--read-only` ends at its start with exit 1; that is `mcp-start-refusal`, not a broken run.
- The count of tools changes when tools are added; compare with `tools.rs` and the tests in
  `crates/stemma-mcp/tests/server.rs`, not with a number remembered from an older run.
