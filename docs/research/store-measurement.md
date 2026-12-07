# Measurement on Stemma stores: stream, clone, fetch, and the ref update of a hub

Research note for STEMMA-323, the measurement that the decisions of phase 5 ask for (STEMMA-270,
question 6; STEMMA-272, question 8; STEMMA-273, questions 13 and 22; STEMMA-278, question 7).
It measures, on real Stemma stores and against a hub of stemma-hub on a loopback address, the
size of the object stream, the duration of a clone and of a fetch, the time that a ref update
holds the hub, the wait of a second writer, and the repetitions of a merge because of `Stale`.
From the numbers it derives thresholds for the triggers that ADR-015, ADR-023 and ADR-025 name
without numbers, and it says for each whether the measurement reaches it. It decides nothing.

## Method

### Machine and programs

- Apple M1 (8 cores, 16 GiB), macOS 27.2.1, APFS on the internal SSD. The hub and every client
  ran on this one machine and shared its cores and its disk. Other sessions of the author used
  the machine at the same time (a ConTeXt build, the tests of another worktree); the load
  average was about 3 during the runs. The numbers are single runs or medians of five, not a
  benchmark.
- `stemma` built with `cargo build --release` from this repository at `818cfd2` (the tip of
  `main` on 2026-12-07) with the scripts of this note, `stemma 0.4.0`.
- `stemma-hub` built with `cargo build --release` from stemma-hub `main` at `c674e6d`
  (2026-12-07), `stemma-hub 0.1.0 (stemma-protocol 1)`, with its pin of `stemma-core` at
  `77f41a4`, in a target directory outside both checkouts.
- curl 7.76.0, zstd 1.5.7 (the program, for the comparison of windows), Python 3.12.4.

### Stores

- **Real.** A copy of the `.stemma` of the root of this repository, as the author left it after
  `just stemma-sync` (operation log entry 45, `main` at the sync of Git `818cfd2`), with the files
  of Git `818cfd2` as its working copy. It holds 15 commits on `main`: the repository was put
  under Stemma late, so its Stemma history is short, while its tree is the whole tree of the
  project.
- **Synthetic.** `scripts/synthetic-history.py "$STEMMA_BIN" synthetic` with its defaults
  (1500 files, 1500 commits, 15 changed files, size 40000, seed 323): 1500 text files of 20 to
  60 kB, 50 to a directory, and 1500 further commits that each edit 15 files (about a tenth of
  the lines of a file replaced, a few lines appended). The words come from a fixed list and a
  seeded generator. The store holds 1501 commits on `main` and 49,432 objects, 1.1 GB, and its
  last tree 63 MB; about 3,000 of the objects belong to the working-copy commits that each
  `commit` leaves behind and that `main` does not reach, so a clone receives 46,439. ADR-015
  allows a history of up to a few gigabytes; this one is about 1 GB raw.

Neither store is enforcing. The measurement copies it, makes the copy enforcing, and adds what
the gate of the hub needs (below); the source stays unchanged. No `stemma` ran in the root of the
repository or in a Git worktree: both stores were copied into a scratch directory under
`$TMPDIR`, and every command ran there.

### Procedure

`scripts/measure-transfer.sh SOURCE HUB OUT WRITERS ROUNDS REPEAT GROWTH` runs the whole
measurement on one store; the runs of this note were

```sh
scripts/measure-transfer.sh real      stemma-hub out-real      4 5 5 200
scripts/measure-transfer.sh synthetic stemma-hub out-synthetic 4 3 5 200
```

with `STEMMA_BIN` naming the release build. The script creates the keys of `human daniel`
(owner), `human ci`, the agent `reviewer` and the hub, creates a public repository with
`stemma-hub create-repository`, and starts `stemma-hub serve` on a loopback port with
`--anonymous-rate 100000`, because every client signs in from the same loopback address, and
`--token-lifetime 3600` (see "Findings"). It puts `scripts/http-timing-proxy.py` in front of the
hub, so that the clients reach the hub only through it; the proxy writes one line per HTTP
request. Then it runs nine steps, numbered as in the script:

1. It makes the copy enforcing (`enforce`, `register cosign` and `register add-agent` for the
   agent, `register add-human` for `human ci`), adds the policy lines `level 0 measure/` and
   `max-unverified 1000`, and pushes `main`: the first push sends the whole history. `human ci`
   records a passing run on the tip, so that the gate has a verified tip.
2. It reads the whole stream five times with curl straight from the hub, without and with zstd,
   and compresses it once more with the zstd program at the window of the hub (2^27) and at the
   largest window (2^31).
3. It clones.
4. It fetches two new branches into the clone, one with one commit, then one with ten.
5. It pushes five branches with one new commit each and deletes them again.
6. It merges five pull requests one after the other, each with one commit under `measure/`, a
   passing check, and the approval of the agent (`pr merge` over the hub).
7. It clones the repository four times more, for four writers. In each of these clones
   `human ci` records a passing run on the tip of `main` (see "Findings"). In each round the four
   writers prepare one pull request each and then merge at the same moment.
8. It lets two writers push a branch at the same moment, five times.
9. It pushes and deletes a branch at the tip of `main` 200 times, without an upload, so that the
   record of the hub grows by 400 entries.

What the proxy measures: `wait` is the time from the last byte of a request to the first byte of
the answer. For a ref update it holds the work of the hub from reading the body to writing the
receipt: reading and checking the signed update, the queue of the repository, the accepting
operation of the core under `refs.lock`, and reading the readers again. The hub writes nothing
before the receipt, so `wait` bounds the holding time of `refs.lock` from above. For an object
stream the hub writes while it walks, so its work counts in `download`. The bytes are those on
the wire, headers included.

The split of the holding time into connectivity, verdict and writing is derived from the
difference between kinds of ref updates, not measured inside the operation:

- a deletion moves no commit, so it checks no connectivity and runs no gate: it is the fixed
  part (reading the record, the authorizer, the entry, the move, the fsyncs);
- a branch with one new commit adds the connectivity check of that commit;
- a move of `main` adds the gate (the verdict) and the test for a fast-forward.

## Results

The real store was measured twice, by earlier versions of the script. The first run (10:49 UTC)
is the one reported; a second run (11:52 UTC) found the same sizes and the same pattern of
repetitions, but ref updates three to five times slower, because another session ran tests on
the machine at the time. Neither run had the passing runs of `human ci` (the first run on the tip
was written by `human daniel`), which does not matter for 17 commits (see "Findings"). The
synthetic store was measured from 12:06 UTC; its merges of
several writers failed there for want of a verified tip in the clones of the writers (see
"Findings") and were measured again at 12:50 UTC with `MEASURE_RESUME=7` on the same hub. The
second writer and the length of the record come from the run at 12:06 UTC, which they do not
depend on. A first attempt on the synthetic store under load (10:59 UTC) is reported where it
differs. The script was hardened after the runs, so that a step stops when it does not see the
requests it expects; the reported runs were checked by hand for the same: every action holds the
expected number of ref updates (one per push or merge, ten per round of four writers, two per
pair), and no request is without an answer.

### Objects and the stream

| | Real | Synthetic |
|---|---|---|
| Commits on `main` after the setup | 17 | 1503 |
| Objects of a clone | 1,192 | 46,439 |
| Stream, raw | 35.2 MB | 1,059.2 MB |
| Stream with zstd as the hub sends it (level 3, window 2^27, long-distance matching) | 2.59 MB (13.6 : 1) | 84.0 MB (12.6 : 1) |
| zstd program, level 3, window 2^27 | 2.64 MB | 84.2 MB |
| zstd program, level 3, window 2^31 | 2.64 MB | 51.8 MB |
| Fetch of 1 commit (4 objects): raw, compressed | 2,684 B, 1,514 B | 809 B, 517 B |
| Fetch of 10 commits (40 objects): raw, compressed | 27,171 B, 3,135 B | 8,421 B, 2,089 B |

The raw stream is the stored encoding of the objects plus its first line, so its size is the sum
of the object files of the hub. On the real store the window covers the whole history, and the
largest window gains nothing. On the synthetic store, eight times larger than the window, the
largest window makes the stream 38 % smaller: the window no longer reaches the earlier versions
of a file. A small fetch is smaller compressed than raw by a factor of two to nine and stays at
a few kilobytes.

### The hub: walk and compression

| | Real | Synthetic |
|---|---|---|
| Whole stream without zstd (curl, median of 5) | 0.077 s | 4.6 s |
| Whole stream with zstd (curl, median of 5) | 0.128 s | 6.8 s |
| First byte of the answer to the fetch of a clone | 0.002 s | 0.14 s |
| Fetch of one commit: first byte of the answer | 1 ms | 42 ms |

The time without zstd is the walk, the reading of the object files and the sending over the
loopback; the difference is the compression: 40 % of the work of the hub on the real store, 32 %
on the synthetic one. In the first attempt on the synthetic store, under load and with a colder
cache, the same reads took 17.2 s and 21.6 s. A small fetch costs the hub the walk below the
known `have` commits: 28 µs per commit of the synthetic history.

### Push, clone, fetch

| | Real | Synthetic |
|---|---|---|
| First push of the whole history | 10.9 s | 378 s |
| of it: the hub stores the upload | 10.4 s (8.7 ms per object) | 247 s in 16 pieces (5.3 ms per object) |
| of it: the ref update of the first push | 0.11 s | 7.8 s |
| Clone | 14.7 s | 367 s |
| of it: the hub writes the stream | 0.16 s | 338 s, paced by the client |
| Four more clones (writers) | 14.8 to 15.7 s | 363 to 370 s |
| Fetch of 1 commit | 0.13 s | 0.33 s |
| Fetch of 10 commits | 0.57 s | 0.64 s |

A clone is bound by the client. The work of the hub, the walk and the compression, takes 0.13 s
and 6.8 s when curl reads the stream at once. On the synthetic store the hub writes the stream
over 338 of the 367 s of the clone, so the client sets the pace and stores the objects at about
7 ms each on this machine (the duration of the clone divided by its objects). On the real store
the stream has passed after 0.16 s, and the remaining 14.5 s are work of the client that the
measurement does not split: the storing of objects that already arrived, the checkout of a
working copy of 35 MB, the sign-in; 12 ms per object is therefore only an upper bound for the
storing there. The receiving side writes every object to a file of its own and flushes each
file, the directories once per batch (`Batch` in `store.rs`, ADR-007); on macOS a flush is a
full flush to the disk. The client was not profiled, so the share of the flushes in the 7 ms is
likely, not measured. The first push of a whole
history holds the hub for the connectivity check of every commit it brings: 7.8 s for 1503
commits.

### The ref update

Hub time of a ref update (`wait`), median of five, early in the record (below entry 50):

| | Real | Synthetic |
|---|---|---|
| Deletion of a branch (the fixed part) | 18 ms | 19 ms |
| A new branch with one new commit | 26 ms | 81 ms |
| A move of `main` by `pr merge` | 46 ms | 519 ms |
| Upload of one commit | 40 ms | 44 ms |
| Whole `pr merge` at the client | 0.28 s | 1.84 s |

The split by difference:

| Part of the holding time | Real (17 commits) | Synthetic (1503 commits) |
|---|---|---|
| Fixed part: reading the record, authorizer, entry, move | 18 ms | 19 ms |
| Connectivity of a new commit | 8 ms | 62 ms (41 µs per commit) |
| Verdict of the gate and the test for a fast-forward | 20 ms | 438 ms (0.29 ms per commit) |

The verdict grows with the history of `main`; the gate reads that history, among others to find
the latest verified tip. Connectivity grows with the history below the
own references, as ADR-023 expects.

### The length of the record

Pushing and deleting a branch at the tip of `main` 200 times (no upload, no gate) grows the
record by 400 entries. A linear fit of the hub time over the number of the entry gives

| | Real | Synthetic |
|---|---|---|
| Creation: growth per entry, value at entry 0 | 98 µs, 25 ms | 95 µs, 25 ms |
| Deletion: growth per entry, value at entry 0 | 99 µs, 19 ms | 96 µs, 20 ms |

The accepting operation reads and checks the whole record under the lock with every call, two
signatures per entry (ADR-025). The second run on the real store, under load, gave 60 to 65 µs
with a far higher base, so the growth is about 0.1 ms per entry on this machine, with the noise
of a shared machine.

### A second writer

Two writers push a branch at the same moment (five pairs). The hub takes the ref updates of one
repository in a queue inside the process, so the later one waits for the earlier one:

| | Real | Synthetic |
|---|---|---|
| Earlier ref update | 30 to 31 ms | 27 to 36 ms |
| Later ref update | 73 to 83 ms | 64 to 80 ms |
| Wait of the later one | 42 to 53 ms | 37 to 44 ms |

The wait is one holding time of the earlier update plus a few milliseconds.

### Merges of several writers at the same time

Four clones each prepare one pull request (one commit, the push of its branch, the opening, a
passing check, the approval of the agent) and then start `pr merge` at the same moment.

Real, five rounds: all 20 merges landed. In each round the writers landed in attempts 1, 2, 3 and
4, so every writer but the first repeated its merge because of `Stale` once for each merge that
landed before it. Mean duration of the call by attempt: 0.76 s, 1.44 s, 1.87 s, 2.22 s; a
repetition costs about 0.5 s (0.35 to 0.7 s), the fetch, the new merge, the upload and the ref
update. Of the
50 ref updates of `main`, 20 were accepted (hub time 0.09 to 0.11 s, with the wait in the queue)
and 30 answered `Stale` (0.02 to 0.03 s).

Synthetic, three rounds: all 12 merges landed, again in attempts 1, 2, 3 and 4 in every round.
Mean duration by attempt: 2.1 s, 3.9 s, 5.7 s, 7.5 s; a repetition costs 1.8 s, most of it the
verdict, which the clone computes before it sends and the hub computes again. Of the 30 ref
updates of `main`, 12 were accepted (0.65 s) and 18 answered `Stale` (0.49 to 0.52 s): on the
synthetic store a stale update waits in the queue behind an accepted one.

## Triggers and thresholds

The thresholds below are proposals derived from the numbers, for the target scale of ADR-015:
a history of up to a few gigabytes, tens of actors, hundreds of merges per day. For the load the
note assumes 500 merges per day, a quarter of them in a peak of two hours (about one merge per
minute), and about three entries of the record per merged change (the push of the branch, the
move of `main`, the deletion of the branch). Each threshold names the number that reaches it, so
that a later measurement can be held against it. Whether a reached trigger leads to a change is
the decision of the ADR that names it, not of this note.

### A pack format (ADR-023, "What would make a pack format necessary")

| Trigger | Proposed threshold | Real | Synthetic | Reached |
|---|---|---|---|---|
| 1. The compression no longer carries | The stream at the window of the hub is more than 1.5 times the stream at the largest window (2^31) | 0.98 (2.59 MB against 2.64 MB) | 1.62 (84.0 MB against 51.8 MB) | On the synthetic store |
| 2. The hub becomes the bottleneck of a clone | The hub works more than 10 % of the duration of a clone, or more than 60 s on one (its send timeout) | 0.13 s of 14.7 s (0.9 %), with the curl time of the whole stream | 6.8 s of 367 s (1.9 %) | No |
| 3. A commit is larger than a connection carries | One commit needs more than the bound of a request (16 GiB of the stream without compression) | every commit below the whole raw stream, 35.2 MB | every commit below the whole raw stream, 1,059 MB | No |
| 4. The store needs packs | Storing a clone takes the client more than 10 ms per object, or more than 5 minutes for a history of 1 GB | at most 12 ms per object, the storing not measured apart (see above) | 7 ms per object, 338 s | On the synthetic store, on this machine |

Trigger 1 is reached on a history eight times the window, as ADR-029 expected. ADR-023 names the
first answer to it: a larger window or another order inside a commit, before deltas. A window of
2^31 costs a decoder 2 GiB per connection. Trigger 4 is reached through the durability of the
store, most likely, more than through the number of files as such: every object costs a full
flush of its file on macOS. One flush per received piece, as a single file, would remove most of
it as a pack would; the measurement does not tell the two answers apart, and it ran on one file
system only.

### The lock of the references (ADR-015, ADR-025)

| Trigger | Proposed threshold | Measured | Reached |
|---|---|---|---|
| Keep the state of the chains between two calls (ADR-025) | The part of the holding time that grows with the record reaches 1 s, about 10,000 entries at 0.1 ms each | +36 to +40 ms over 400 entries, up to entry 472 | Not in the runs; at the assumed load after about a week (1,500 entries a day) |
| Move the pure computations before the lock (ADR-015, ADR-025) | A move of `main` holds the lock 0.5 s or longer, and the verdict and the connectivity check are more than half of it | Real 46 ms; synthetic 519 ms, of it 500 ms pure | On the synthetic store, just |
| A ref update without a global lock (ADR-015, STEMMA-19) | The lock is busy more than half of the peak hour, so that a second writer waits about as long as an update holds | About 1.5 % at the assumed load: one move of `main` (0.5 s) and four other updates or statements (0.1 s) a minute; a second writer waited 37 to 53 ms | No |

The second row is reached by the gate on a long history, not by contention: its verdict reads
the history of `main` with every move. The first row is the largest of the three over time,
because it grows with every entry and never shrinks; at the assumed load it passes the fixed part
of 20 ms after about 200 entries, three hours of operation.

### A queue on the hub (ADR-015)

| Trigger | Proposed threshold | Measured | Reached |
|---|---|---|---|
| Merges fail at the bound of the loop because of `Stale` | More than 1 % of the merges at the assumed load need more than half of `MAX_ATTEMPTS` (8) attempts, or one fails at the bound | Four merges at the same moment land in attempts 1 to 4, none fails | No |

The repetitions are deterministic: of k merges that start within the time of one attempt, the
i-th lands in attempt i, so the bound of 8 fails the ninth of nine simultaneous merges. A first
attempt takes 0.8 s on the real and 2.1 s on the synthetic store, and every repetition about
0.5 s or 1.8 s more. Four merges that start together have all landed after about 8 s on the
synthetic store (2.1 s + 3 × 1.8 s); only a fifth that starts within that window needs a fifth
attempt. At one merge per minute, a window of 8 s holds 0.13 merges on
average, so more than four merges in it are rare (a Poisson probability below 10^-6).

## Findings beside the measurement

The measurement found five things that are not numbers. None of them is fixed here.

1. **A push does not sign in again when its upload outlives the token.** In the first attempt on
   the synthetic store, under load and with the default token lifetime of the hub (300 s), the
   first push failed after 13 pieces of its upload with 401: "the hub no longer accepts the token
   of the sign-in, and a new call signs in again". ADR-023 ("Requests per command") and the
   documentation of `sign_in` say that a command that outlives its token signs in again. The
   measurement raised the lifetime to 3600 s. In the final run the whole first push took 378 s,
   247 s of it the upload, so a history of a few gigabytes passes 300 s on this machine.
2. **A run on a tip does not reach other clones.** `check record` without `--base`, submitted to
   the hub, stays in the clone that wrote it: a fetch in another clone does not bring it, and
   `check list` there does not show it. The gate of that clone counts the whole history of `main`
   as unverified; with more than `max-unverified` commits (at most 1,000) every `pr merge` from it
   waits, although the hub holds the run. The measurement records the run in every clone of a
   writer, after its clone.
3. **The run on the tip counts only from an independent writer.** A run on the tip that the
   opener of the pull request wrote does not count for the latest verified tip
   (`independent_checks`, ADR-019). On the real store this did not show, because 17 commits lie
   below the bound; the measurement records the run as `human ci`.
4. **A clone failed once under load.** In the first attempt on the synthetic store, through the
   proxy and with the machine under load, the hub ended the stream after 194 s with "the client
   stopped reading" (its send timeout is 60 s); the client had stored 7,215 of 46,439 objects. A
   clone straight to the hub succeeded in 467 s, with pauses of up to 20 s in which no object was
   stored. In the final runs no clone failed. The cause is not examined; a fetch in the clone
   goes on, as the command says, and the script does that.
5. **Upload pieces without an answer.** In the same attempt three pieces of the upload got no
   answer and were sent again; the push succeeded. The cause is not examined.

## What was not measured

- Another machine, Linux, Windows, or another file system. The cost of an object in the store
  is a property of `fsync` on APFS and may be far smaller elsewhere.
- TLS, latency and bandwidth of a network: every request ran over the loopback.
- Several clones or fetches at the same time on one hub, and the memory of the hub and of a
  decoder with a larger window.
- The split of the holding time inside the accepting operation: it is derived from the
  difference between kinds of ref updates, not timed inside it. The time of a statement, which
  takes the lock as well, was not measured on its own.
- A real history longer than 17 commits: the import of the Git history of this repository into a
  Stemma store, as in ADR-029, was not repeated; the synthetic store stands for a long history.
  A Git pack of the synthetic history was not made, so trigger 1 is compared with the largest
  window of zstd and not with deltas.
- Private repositories, namespaces, a purge, the removal of unreachable objects, and anchors
  beyond the one request of each push.
- How often merges of real teams start within one attempt of each other; the load above is an
  assumption.
