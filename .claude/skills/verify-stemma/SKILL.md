---
name: verify-stemma
description: Drive the real `stemma` CLI and the `stemma-mcp` server built from this checkout, the way a user or an agent host does, in a disposable scratch repository, and keep the evidence (commands, stdout, stderr, exit codes, JSON-RPC answers). Use to prove that a change to a command, an exit code, a `--json` schema, or an MCP tool behaves as chapter 12 and the ADRs say, before claiming it works.
---

# Verify Stemma

## Isolation comes first

Every drive runs in a fresh scratch directory outside this repository, made by
`scripts/launch.sh`. Never run `stemma` or `stemma-mcp` in the root of the repository (its
working copy belongs to the human, ADR-010) and never in a Git worktree such as
`.claude/worktrees/*` (CLAUDE.md, "Stemma in this repository"). `stemma` looks for `.stemma` in
the directory and every directory above it, so a scratch below a Stemma repository would write
into that repository: `launch.sh` and `doctor.sh` refuse such a scratch. Always pass `-C` or
use the helpers, which run in the scratch working copy; never `cd` into the checkout and call a
binary from there. Do not reuse a scratch of another run, and never drive the human's
`.stemma`.

This skill is the one way an agent may run `stemma` without a request of the human (CLAUDE.md
and `docs/agents/using-stemma.md`, "No `stemma` in a Git worktree"), and only through its helpers
in a scratch that `launch.sh` made. Every other call of `stemma` still needs that request.

## Surface

- Primary: the CLI `stemma` (crate `stemma-cli`), short-lived processes. Every command has an
  exit code (0 success, 1 failure, 2 wrong arguments, 3 result made but not finished, 4 only
  `diff --exit-code` with a difference, 5 damage found, 6 lock held) and most have `--json`
  with one object per line and `"schema":1` (ADR-018). The reference is
  `docs/chapters/12-cli-reference.tex` (German prose; the exit codes are in the paragraph
  "Exit-Codes."); `stemma <command> --help` is the machine-readable source.
- Second: the MCP server `stemma-mcp` (crate `stemma-mcp`), JSON-RPC over stdio, one message
  per line, revision 2026-07-28 with `_meta` on every request and no `initialize`. Each tool
  answer carries an envelope `{"schema":1,"code":<exit code>,"result"|"message",...}` in
  `structuredContent`, the same JSON as text in `content[0].text`, and `isError` equal to
  `code != 0`. Every tool call that runs writes an entry that `stemma op calls` lists; a request
  refused as a JSON-RPC error writes none.
- Others, not covered here: the TUI (crate `stemma-tui`) and the hub (a separate, private
  service). Commands that need a hub (`clone`, `fetch`, `push`, `remote add`, `remote pin`,
  `remote verify`, `remote visibility`, `account`, `namespace`, `activity`, `op anchor`) are out
  of reach without one; report them as unverified. `remote list` and `remote remove` are local.

## Launch

```sh
ENV=$(.claude/skills/verify-stemma/scripts/launch.sh)          # empty working copy
ENV=$(.claude/skills/verify-stemma/scripts/launch.sh --seed)   # init + seed.txt + commit "seed"
```

Run it from the checkout you want to verify. It builds both binaries with
`cargo build -p stemma-cli -p stemma-mcp` (debug, about three minutes cold, seconds warm), makes
`$TMPDIR/stemma-verify.XXXXXX/wc` as the working copy, makes the evidence directory
`~/.cache/stemma-verify/<run-id>/` (override with `STEMMA_VERIFY_EVIDENCE_ROOT`), and prints the
path of `<evidence>/run.env`. Ready means that it printed that path and exited 0; on a failure
it prints no path, removes the scratch it made, and exits 1 (a failed seed step prints its stderr
and keeps its evidence). With `--seed` the seed steps are the evidence steps 01 to 04.
`STEMMA_VERIFY_MODEL` must be one word of visible ASCII. The env file holds `RUN_ID`, `REPO`,
`ROOT` (the root of the repository, which holds every Git worktree), `STEMMA_BIN`,
`STEMMA_MCP_BIN`, `SCRATCH`, `WC`, `EVIDENCE`, `STEMMA_ACTOR`, and `REVISION` (the short commit,
with `-dirty` if the working tree had changes, which the build included); `. "$ENV"` loads them
into a shell. Shell state does not survive between tool calls, so keep the path of `$ENV` and
pass it to every helper.

The actor is `agent verify-<run-id> model=<STEMMA_VERIFY_MODEL or unknown>
session=<run-id> sponsor=verify`: an agent never acts as `human ...`. There is no server to keep
alive: every CLI step and every MCP session is its own process. Teardown is `cleanup.sh`.

## Doctor

```sh
.claude/skills/verify-stemma/scripts/doctor.sh "$ENV"
```

Read-only. It checks that both binaries exist, that `--version` of both matches
`[workspace.package]` of `Cargo.toml`, that cargo's dep-info file of a binary
(`target/debug/stemma.d`, `stemma-mcp.d`) lists the crates of this checkout and no source that
changed after that binary was built (else run `launch.sh` again), that the scratch lies outside
the checkout, outside every Git work tree and below no `.stemma`, that the run's actor owns the
working copy once it is initialized, and that the evidence directory is writable. It ends with
`doctor: run <id> is worth driving` and exit 0, or lists the `FAIL` lines and exits 1. Run it
first, and again whenever a step surprises you.

## Drive

CLI steps go through `run.sh`, which runs in `$WC` with the run's actor:

```sh
S=.claude/skills/verify-stemma/scripts
$S/run.sh "$ENV" init init
$S/run.sh "$ENV" write-a --sh 'printf "hello\n" > a.txt'
$S/run.sh "$ENV" track track a.txt --json
$S/run.sh "$ENV" commit commit -m first --json
$S/run.sh "$ENV" log log --json
```

The first argument after the env file is a label for the evidence; the rest are the arguments of
`stemma`, or `--sh '<command>'` for a change to the files that a user makes with an editor (it
runs in `$WC` and sees `$STEMMA_BIN`, `$WC`, `$SCRATCH`, and `$EVIDENCE`). Each step prints
stdout, stderr, and `evidence=<evidence>/NN-<label>.* exit=<n>`, and exits with `<n>`, so check
the exit code before the output (chapter 12: "es entscheidet der Exit-Code"). Exit 125 is a
failure of the helper itself (a label outside `[A-Za-z0-9._-]`, evidence not writable, or an
argument that the isolation rule refuses: `-C`, `--repository`, or one that names `$ROOT`):
nothing ran, and it says nothing about `stemma`. The check reads the text of the arguments; a
`--sh` command that reaches the repository another way is still forbidden. Read `--json`
output with `jq` from the recorded file, for example `jq -r .commit "$EVIDENCE/04-commit.out"`.

MCP steps go through `mcp.sh`, which starts `stemma-mcp -C $WC`, writes the requests, closes
stdin, and waits for the server to end:

```sh
$S/mcp.sh "$ENV" mcp-read --read-only -- tools/list 'log={"limit":1}'
$S/mcp.sh "$ENV" mcp-commit -- 'commit={"message":"via mcp"}' 'status={}'
```

Options before `--` go to the server (`--read-only`, `--key <file>`); each request after it is
`tools/list` or `<tool>=<JSON arguments>`. It prints one line per answer, such as
`id 2 commit code=0 isError=false` or `id 1 push jsonrpc-error=-32602 ...`, then the evidence
files and `exit=<n>`. The exit code is that of the server, 124 if the server exited 0 but a
request got no answer (`NO ANSWER`), an answer matched no request (`UNMATCHED`), or the output
was not JSON lines, also 124 with a `TIMEOUT` line if the server ran longer than
`STEMMA_VERIFY_MCP_TIMEOUT` seconds (default 60; the helper then ends it by its PID), and 125
for a failure of the helper. A server that ends at its start (wrong actor, foreign owner) exits
1 with the reason on stderr and no answers. Without `--key` the
server offers every tool except `push`; in an open repository no tool needs the key. The tool
names and their input schemas come from `tools/list`; the code is in
`crates/stemma-mcp/src/tools.rs`.

The recipes per feature are in [features/README.md](features/README.md). Pick the feature that
the change touches and drive every entry point it lists.

## Evidence

Everything lands in `$EVIDENCE` (`~/.cache/stemma-verify/<run-id>/`), outside the scratch, so
cleanup leaves it:

- `NN-<label>.cmd`, `.out`, `.err`, `.code` per step; MCP steps add `.requests.jsonl`, and their
  `.out` holds the JSON-RPC answers, one per line.
- `transcript.log`: every step in order with command, output, and exit code. Quote from it in a
  PR or a report.
- `run.env`: the revision (`REVISION`), the binaries, and the actor of the run.

Proof standards:

- Drive the real user path: the built binaries with the arguments a user types or the requests a
  host sends. Never call `stemma-core` or `stemma-api` directly, and never edit `.stemma/`
  by hand except to provoke a damage that a check is meant to find (then say so).
- Prove the action and the resulting state: after a write, read it back through a second command
  (`log --json`, `status --json`, `op log --json`, `branch --json`, `op calls`), not only the
  output of the write.
- Check the side effects: the files in `$WC`, the entries of `op log`, the call log of
  `op calls` after MCP steps.
- Check the exit code against chapter 12 for every failure path, and that a failure printed no
  JSON object of a result.
- `--dry-run` (for example `switch --dry-run`) is documented to write nothing, not even a
  snapshot: prove it by comparing `op log -n 1 --json` before and after, not by trusting the
  name.
- No mocks: the scratch repository is real and disposable. Hub commands stay unverified, not
  faked.
- Report every journey as proved, failed (with the step and the evidence file), or unverified
  (with the reason). A failure of the product is a finding, not a reason to weaken the journey.

## Cleanup

```sh
.claude/skills/verify-stemma/scripts/cleanup.sh "$ENV"
```

It removes `$SCRATCH` (only a directory named `stemma-verify.*` outside the checkout), never the
evidence, and exits 1 if the scratch is still there or the evidence holds nothing but `run.env`.
It kills no process: `run.sh` and `mcp.sh` wait for what they start (`mcp.sh` ends only its own
server, after the timeout). If you started a server yourself in the background, end it by the
PID you kept, never by name (`pkill stemma` would hit the human's sessions). Run cleanup after
every run, the failed ones too, and then report the evidence path. Old evidence stays until
someone removes `~/.cache/stemma-verify/<run-id>`.

## Helpers

All in `.claude/skills/verify-stemma/scripts/`, executable, Bash with `jq`:

| Script | Call | Does |
| --- | --- | --- |
| `launch.sh` | `ENV=$(launch.sh [--seed])` | build, make scratch and evidence, print env file |
| `doctor.sh` | `doctor.sh "$ENV"` | read-only checks, exit 0 or 1 |
| `run.sh` | `run.sh "$ENV" <label> <stemma args>` or `--sh '<cmd>'` | one recorded CLI step |
| `mcp.sh` | `mcp.sh "$ENV" <label> [opts] -- <request>...` | one recorded MCP session |
| `cleanup.sh` | `cleanup.sh "$ENV"` | remove the scratch, keep the evidence |

Several runs can go side by side: each has its own scratch, run id, actor, and evidence
directory. Within one run, call the helpers one after the other, never in parallel: the step
number comes from the evidence already written, so two parallel steps would share it. Runs
share the binaries in `target/`, so do not rebuild while another run drives.
