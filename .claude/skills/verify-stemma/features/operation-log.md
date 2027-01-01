# Operation log

Every command that changes something writes a numbered entry to a hash-chained operation log; a
user lists it, checks the chain and an anchor kept from earlier, and puts back the state before
an entry.

## Sub-features

- `oplog-list` lists the entries, newest first, with operation, actor, and moved references.
- `oplog-verify` checks the chain and prints `anchor <number>:<hash>` of the last entry.
- `oplog-anchor` checks the log against an anchor kept from before; a wrong anchor ends with 5.
- `oplog-restore` puts back HEAD, the working copy, and the branches before an entry.

## How to get to it (user POV)

- `stemma op log [-n N] [--json]`, `stemma op verify [--anchor <number>:<hash>]`,
  `stemma op restore <number>`.
- The MCP tools `op_log` and `op_verify` are separate entry points.

## Driving it with verify-stemma

Preconditions:

- Seeded: `launch.sh --seed`, so the log has the entries `init`, `track`, and `commit`.
- No merge with a conflict in this run (see Gotchas).

- **List.** Run `$S/run.sh "$ENV" oplog op log --json`. Exit 0, three lines, `number` 3, 2, 1
  with `operation` `commit`, `track`, `init`, each with the run's actor and `"took_effect":true`.
- **Verify.** Run `$S/run.sh "$ENV" verify op verify`. Exit 0, stdout
  `Checked 3 entries of the operation log: the hash chain holds.` and
  `anchor 3:b3:<64 hex>`. Keep the anchor:
  `A=$(sed -n 's/^anchor //p' "$EVIDENCE/<NN>-verify.out")`.
- **Grow and check the anchor.** Run `$S/run.sh "$ENV" edit --sh 'printf "x\n" >> seed.txt'`,
  `$S/run.sh "$ENV" commit commit -m more --json`, then
  `$S/run.sh "$ENV" verify-anchor op verify --anchor "$A"`. Exit 0, stdout
  `Entry 3 still has the hash of the anchor.` and a new `anchor 5:...`.
- **Wrong anchor.** Run (one command):

  ```sh
  $S/run.sh "$ENV" verify-wrong op verify --anchor \
    3:b3:0000000000000000000000000000000000000000000000000000000000000000
  ```

  Exit 5, stderr
  `entry 3 has the hash ..., not the hash ... of the anchor`.
- **Restore.** Note `N` from `op log -n 1 --json` (the `commit` of `more`), then run
  `$S/run.sh "$ENV" restore op restore <N>`. Exit 0, stdout
  `Restored the state before entry <N> as entry <N+1>` and `To undo it: stemma op restore <N+1>`.
  Read back: `log -n 2 --json` shows `seed` as the parent of the working copy, not `more`, and
  `op log -n 1 --json` has `"operation":"restore"`.
- **Proof.** The `verify`, `verify-anchor`, `verify-wrong`, and `restore` steps with their exit
  codes, and the read-back steps after the restore.

## Gotchas

- Known failure (found by the first run of this skill, 2026-12-31): after a `merge` whose merge
  commit records a conflict, `op verify` ends with exit 5 and
  `object b3:... is a commit2, not a commit`, although nothing was damaged; a clean merge
  verifies. `stemma-mcp` fails to start in that working copy for the same reason. Do not drop
  the journey; report it as failed with the evidence until it is fixed.
- `op restore` has no `--json`; `op restore <N> --json` ends with exit 2.
- `op restore N` puts back the state *before* entry N, not after it. The `commit` of `more`
  first saved the edit as its own snapshot entry (N-1), so after restoring N the file still holds
  the edit; only the commit is gone.
- Entries of `lease`, `pr`, and `check` are no restore points; `op restore` refuses them.
- `op verify` needs no actor and changes nothing; `op anchor` and `op verify --hub` need a hub
  and stay unverified here.
