# Branches and merge

A user starts a branch, commits on it, goes back to `main`, and merges the branch: a
fast-forward when `main` is behind, a merge commit when both moved, and a merge commit with the
conflict recorded in the working copy when both changed the same lines.

## Sub-features

- `branch-create` makes a branch with `switch -c` or `branch <name>`.
- `branch-list` lists the branches with their tips and which one is current.
- `branch-switch` moves HEAD and carries the working-copy changes along.
- `merge-ff` moves `main` to the branch tip without a commit.
- `merge-commit` makes a merge commit with two parents.
- `merge-conflict` makes a merge commit whose conflict shows in `status` and in the file.

## How to get to it (user POV)

- `stemma switch -c <name>`, `stemma switch <name>`, `stemma branch [<name>]`,
  `stemma merge <branch>`, each with `--json`.
- `stemma switch --dry-run <name>` shows the plan and writes nothing.
- The MCP tools `switch`, `branch_create`, `branch_list`, and `merge` are separate entry points.

## Driving it with verify-stemma

Preconditions:

- Seeded: `launch.sh --seed`, so `main` has the commit `seed` with `seed.txt`.

- **Branch.** Run `$S/run.sh "$ENV" switch-feature switch -c feature --json`. Exit 0,
  `"branch":"feature"`, `"already_on":false`.
- **Commit on it.** Run `$S/run.sh "$ENV" write-b --sh 'printf "b\n" > b.txt'`,
  `$S/run.sh "$ENV" track-b track b.txt --json`, and
  `$S/run.sh "$ENV" commit-b commit -m "add b" --json`. Exit 0 each.
- **Back to main.** Run `$S/run.sh "$ENV" switch-main switch main --json`. Exit 0; `b.txt` is
  gone from `$WC` (check with `--sh 'ls'`).
- **Fast-forward.** Run `$S/run.sh "$ENV" merge-ff merge feature --json`. Exit 0,
  `"kind":"fast-forward"`, `"conflicts":[]`; `b.txt` is back.
- **List.** Run `$S/run.sh "$ENV" branches branch --json`. Exit 0, one line per branch;
  `main` has `"current":true` and the same `commit` as `feature`.
- **Conflict.** Change the same line on two branches:
  `$S/run.sh "$ENV" switch-side switch -c side --json`,
  `$S/run.sh "$ENV" edit-side --sh 'printf "side\n" > seed.txt'`,
  `$S/run.sh "$ENV" commit-side commit -m side --json`,
  `$S/run.sh "$ENV" back-main switch main --json`,
  `$S/run.sh "$ENV" edit-main --sh 'printf "main\n" > seed.txt'`,
  `$S/run.sh "$ENV" commit-main commit -m main-side --json`, then
  `$S/run.sh "$ENV" merge-conflict merge side --json`. Exit 0, `"kind":"merge-commit"`,
  `"conflicts":[{"path":"seed.txt","sides":2}]`.
- **Conflict state.** Run `$S/run.sh "$ENV" status-conflict status --json` and
  `$S/run.sh "$ENV" show-seed --sh 'cat seed.txt'`. `"clean":false` with the same
  `conflicts`; the file holds the markers `<<<<<<< conflict`, `+++++++ side 1`,
  `------- base 1`, `+++++++ side 2`, `>>>>>>>`.
- **Still verifiable.** Run `$S/run.sh "$ENV" verify-conflict op verify` and
  `$S/mcp.sh "$ENV" mcp-conflict --read-only -- 'op_verify={}' 'log={"limit":1}'`. Exit 0 each,
  `code=0` for both requests: HEAD names the merge commit with the conflict.
- **Proof.** `log --json -n 3` shows the merge commit with two `parents`; `transcript.log` holds
  every step.

## Gotchas

- A merge with a conflict ends with exit 0: the conflict is recorded in the commit, not refused.
  Check `conflicts`, not the exit code.
- `switch` carries uncommitted changes to the target; use `--discard` only on purpose.
- `branch -d` deletes a branch whether merged or not; `op restore` brings it back.
- A merge commit with a conflict is a `commit2`. The register and the policy of such a commit
  are those of the sum of its trees (STEMMA-499: before, `op verify` ended with exit 5 and
  `stemma-mcp` did not start, "is a commit2, not a commit"). A register or policy file that is
  itself in conflict is refused, never one of its sides.
