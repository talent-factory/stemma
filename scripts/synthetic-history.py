#!/usr/bin/env python3
"""Builds a synthetic Stemma history of text files in a new directory (STEMMA-323).

Usage: synthetic-history.py STEMMA DIR [FILES] [COMMITS] [CHANGED] [SIZE] [SEED]

STEMMA is the program to call, DIR a directory that must not exist yet. The first commit holds
FILES text files (default 1500) of SIZE/2 to 3*SIZE/2 bytes each (SIZE default 40000), 50 to a
directory. Each of the COMMITS further commits (default 1500) edits CHANGED files (default 15,
at most FILES): it replaces about a tenth of the lines of a file and appends a few, so that every
version of a file shares most of its bytes with the one before, as the versions of source files
do. The words come from a fixed list and a generator seeded with SEED (default 323), so a run
with the same arguments builds the same files. The defaults build the synthetic history of
docs/research/store-measurement.md.

The script calls `init`, `track` and `commit` of STEMMA with the actor `human daniel`; it prints
one line every 100 commits and, at the end, the number of all commits (the first one included)
and the bytes of the files of the last one.
"""

import os
import random
import subprocess
import sys

WORDS = (
    "the of and to in is that for it as with be on not this are by at from or an which have "
    "commit tree blob object store reference branch merge hub fetch push clone stream lock "
    "record entry statement policy register actor key signature verdict gate level change "
    "file path line text value error result check base tip head parent child history order "
    "fn let mut pub struct enum impl match return if else for while loop break self Self use "
    "mod crate super where type trait const static ref Some None Ok Err Vec String usize u64"
).split()

ACTOR = "human daniel"


def line(rng):
    n = rng.randint(3, 14)
    indent = " " * (4 * rng.randint(0, 3))
    return indent + " ".join(rng.choice(WORDS) for _ in range(n)) + "\n"


def text(rng, size):
    out, total = [], 0
    while total < size:
        s = line(rng)
        out.append(s)
        total += len(s)
    return out


def edit(rng, lines):
    """Replaces about a tenth of the lines in a few runs and appends a few lines."""
    lines = list(lines)
    budget = max(1, len(lines) // 10)
    while budget > 0 and lines:
        start = rng.randrange(len(lines))
        run = min(budget, rng.randint(1, 8), len(lines) - start)
        for i in range(start, start + run):
            lines[i] = line(rng)
        budget -= run
    for _ in range(rng.randint(1, 5)):
        lines.append(line(rng))
    return lines


def run(stemma, cwd, *args):
    subprocess.run([stemma, *args], cwd=cwd, check=True, stdout=subprocess.DEVNULL)


def main():
    if not 3 <= len(sys.argv) <= 8:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    stemma, root = sys.argv[1], sys.argv[2]
    files = int(sys.argv[3]) if len(sys.argv) > 3 else 1500
    commits = int(sys.argv[4]) if len(sys.argv) > 4 else 1500
    changed = int(sys.argv[5]) if len(sys.argv) > 5 else 15
    size = int(sys.argv[6]) if len(sys.argv) > 6 else 40000
    seed = int(sys.argv[7]) if len(sys.argv) > 7 else 323
    if not 0 < changed <= files:
        print(f"CHANGED is 1 to FILES ({files}), not {changed}", file=sys.stderr)
        sys.exit(2)
    rng = random.Random(seed)
    os.makedirs(root)
    run(stemma, root, "init", "--actor", ACTOR)
    paths, contents = [], {}
    for i in range(files):
        path = os.path.join("src", f"d{i // 50:03d}", f"f{i:05d}.txt")
        paths.append(path)
        contents[path] = text(rng, rng.randint(size // 2, size * 3 // 2))
        os.makedirs(os.path.join(root, os.path.dirname(path)), exist_ok=True)
        with open(os.path.join(root, path), "w", encoding="utf-8") as f:
            f.writelines(contents[path])
    run(stemma, root, "track", "--actor", ACTOR, "src")
    run(stemma, root, "commit", "--actor", ACTOR, "-m", "synthetic 0")
    for n in range(1, commits + 1):
        for path in rng.sample(paths, changed):
            contents[path] = edit(rng, contents[path])
            with open(os.path.join(root, path), "w", encoding="utf-8") as f:
                f.writelines(contents[path])
        run(stemma, root, "commit", "--actor", ACTOR, "-m", f"synthetic {n}")
        if n % 100 == 0:
            print(f"{n} commits", flush=True)
    total = sum(len("".join(c).encode()) for c in contents.values())
    print(f"done: {commits + 1} commits (the first included), {files} files, {total} bytes in the last tree")


if __name__ == "__main__":
    main()
