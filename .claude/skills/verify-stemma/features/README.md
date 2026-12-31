# Stemma verification map

This directory is the maintained source for verifying the user-facing behaviour of `stemma` and
`stemma-mcp`. Read this index before driving, then use the matching feature file as the recipe.

## Baseline preconditions

- A run made by `scripts/launch.sh` (or `launch.sh --seed` where a feature file says so), in a
  scratch directory outside the checkout, outside every Git worktree, and below no `.stemma`.
- `scripts/doctor.sh "$ENV"` ends with `doctor: run <id> is worth driving` and exit 0.
- The actor is the run's `agent verify-<run-id> ...`; it owns the working copy.
- The repository is open (no `--owner-key`, no `enforce`): no lease, no signing.
- Never drive the working copy of the repository root or of a Git worktree, and never one that
  this run did not make.

## Driving conventions

- `S=.claude/skills/verify-stemma/scripts`, called from the checkout.
- Run CLI steps as `$S/run.sh "$ENV" <label> <stemma args>`, file edits as
  `$S/run.sh "$ENV" <label> --sh '<cmd>'`, MCP sessions as
  `$S/mcp.sh "$ENV" <label> [server opts] -- <request>...`.
- Treat every command as literal. Keep quoted names, flags, and JSON unchanged.
- Check the exit code first, then the `--json` output (`"schema":1`), then a second, read-only
  view of the state.
- A recipe that starts from "seeded" uses `launch.sh --seed`: an initialized repository on `main`
  with `seed.txt` tracked and one commit `seed`.

## Proof and skip reporting

- CLI proof is the `NN-<label>.cmd`, `.out`, `.err`, and `.code` files and `transcript.log` in
  the evidence directory.
- MCP proof adds `.requests.jsonl` and the answers in `.out`, plus a `stemma op calls` step that
  shows the call log.
- A mutation is proved by a read-only second view (`log`, `status`, `op log`, `branch`).
- Record the feature file and the entry point with every report.
- Hub commands are unverified without a hub; say so and do not fake a hub.
- Do not report an entry point as verified through a different one (a CLI proof does not prove
  the MCP tool of the same name, and the other way round).

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible
behaviour. It then uses exactly four H2 sections in this order.

1. `Sub-features` lists short IDs with one line for each behaviour.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with verify-stemma` starts with `Preconditions:` and uses labelled bullets that
   pair each user action with an exact command and an observable result.
4. `Gotchas` lists traps that can waste or invalidate a verification run.

Keep implementation details out of the map. Name only user paths, commands, required state, and
observable proof.

## Features

- [Record history](./record-history.md) covers `init`, `track`, the snapshot, `commit`, `log`,
  `status`, and `diff`.
- [Branches and merge](./branches-merge.md) covers `switch -c`, `branch`, fast-forward, merge
  commit, and a merge with a conflict.
- [MCP server](./mcp-server.md) covers `tools/list`, the read-only mode, the envelope of a
  success and of a failure, and the call log.
- [Operation log](./operation-log.md) covers `op log`, `op verify` with and without an anchor,
  and `op restore`.
