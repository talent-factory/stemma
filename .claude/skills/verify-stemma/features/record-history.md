# Record history

A user makes a repository, tracks files, names the working-copy commit with a message, and reads
the history back; every command saves the tracked files as a snapshot first.

## Sub-features

- `history-init` makes an empty repository with HEAD on `main`.
- `history-track` adds files to what a snapshot saves.
- `history-snapshot` saves a change of a tracked file when a command runs.
- `history-commit` names the working-copy commit and starts a new, empty one.
- `history-log` lists the commits, the working-copy commit first.
- `history-status` shows changes and untracked files.
- `history-diff` shows the change of the working copy; `--exit-code` ends with 4 on a difference.

## How to get to it (user POV)

- `stemma init`, `stemma track <path>...`, `stemma commit -m <message>`, `stemma log`,
  `stemma status`, `stemma diff`, each with `--json` where it exists (`init` has none).
- The MCP tools `track`, `commit`, `log`, `status`, and `diff_working_copy` are separate entry
  points; see [MCP server](./mcp-server.md).

## Driving it with verify-stemma

Preconditions:

- A run from `launch.sh` without `--seed`; `doctor.sh` reports `working copy is not initialized
  yet`.

- **Init.** Make the repository. Run `$S/run.sh "$ENV" init init`. Exit 0, stdout
  `Initialized empty Stemma repository in .../wc/.stemma`.
- **Untracked file.** Write a file. Run `$S/run.sh "$ENV" write-a --sh 'printf "hello\n" > a.txt'`
  and `$S/run.sh "$ENV" status-untracked status --json`. Exit 0, `"untracked":["a.txt"]`,
  `"changes":[]`, `"clean":false` (`clean` is true only when all four lists are empty).
- **Track.** Run `$S/run.sh "$ENV" track track a.txt --json`. Exit 0,
  `{"schema":1,"added":["a.txt"]}`.
- **Commit.** Run `$S/run.sh "$ENV" commit commit -m first --json`. Exit 0, an object with
  `"commit":"b3:..."`, `"branch":"main"`, `"resumed":false`.
- **Read back.** Run `$S/run.sh "$ENV" log log --json`. Exit 0, two lines: first the new,
  empty working-copy commit (`"working_copy":true`, `"message":""`), whose `parents` hold the
  `commit` of the step before; then that commit with `"message":"first"` and the run's actor as
  `author`.
- **Snapshot of a change.** Change the file and look. Run
  `$S/run.sh "$ENV" edit-a --sh 'printf "more\n" >> a.txt'` and
  `$S/run.sh "$ENV" diff-exit diff --exit-code`. Exit 4, stdout a unified diff of `a.txt` with
  `+more`. Then `$S/run.sh "$ENV" oplog op log -n 1 --json`: `"operation":"snapshot"`.
- **Empty message.** Run `$S/run.sh "$ENV" commit-empty commit -m " " --json`. Exit 1, stderr
  starts with `stemma:`, stdout is empty.
- **No repository.** Run a command in the scratch directory above the working copy, which lies
  below no `.stemma`: `$S/run.sh "$ENV" log-outside --sh '"$STEMMA_BIN" log -C "$SCRATCH"'`.
  Exit 1, stderr `stemma: ... is not in a repository: there is no .stemma ...`.
- **Proof.** `transcript.log` holds the steps above; the `log` step shows `first` with its
  parent link.

## Gotchas

- A new file is not saved until it is tracked; `status` lists it as `untracked`, not under
  `changes`, and it makes `clean` false.
- `log` starts with the working-copy commit, which has an empty message; the named commit is the
  second line.
- `init` has no `--json`; `init --json` ends with exit 2 (wrong arguments).
- Without an actor (no `--actor`, no `STEMMA_ACTOR`) every writing command ends with exit 1
  before it changes anything; `run.sh` always sets the run's actor, so drive `--sh 'env -u
  STEMMA_ACTOR "$STEMMA_BIN" ...'` to prove that path.
- `diff --exit-code` ends with 4 for a difference; 4 is not a failure.
