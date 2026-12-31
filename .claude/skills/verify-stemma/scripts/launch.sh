#!/usr/bin/env bash
# Builds `stemma` and `stemma-mcp` from this checkout, makes a fresh scratch run outside every
# repository, and prints the path of its env file on stdout (build output goes to stderr).
# On any failure it prints no path, removes the scratch it made, and exits 1.
#
# Usage: launch.sh [--seed]
#   --seed  also run `stemma init`, track `seed.txt`, and commit it as `seed` in the working copy;
#           these steps are recorded as evidence like the steps of run.sh.
#
# Environment (optional):
#   STEMMA_VERIFY_EVIDENCE_ROOT  where the evidence of runs is kept
#                                (default: $HOME/.cache/stemma-verify)
#   STEMMA_VERIFY_MODEL          the model of the actor (default: unknown)
set -euo pipefail

seed=false
case "${1:-}" in
    --seed) seed=true ;;
    "") ;;
    *) echo "usage: launch.sh [--seed]" >&2; exit 2 ;;
esac

repo=$(cd "$(dirname "$0")/../../../.." && pwd -P)
[ -f "$repo/Cargo.toml" ] && [ -d "$repo/crates/stemma-cli" ] || {
    echo "launch: $repo is not the Stemma checkout" >&2; exit 1; }

scratch=""
# Removes the scratch only if it is one that this script made: a directory named
# stemma-verify.* outside the checkout. Never anything else.
remove_scratch() {
    [ -n "$scratch" ] || return 0
    case "$(basename "$scratch")" in stemma-verify.*) ;; *) return 0 ;; esac
    case "$scratch/" in "$repo"/*) return 0 ;; esac
    rm -rf "$scratch"
}
fail() { echo "launch: $1" >&2; remove_scratch; exit 1; }
trap 'fail "failed at line $LINENO"' ERR

echo "launch: building stemma and stemma-mcp in $repo" >&2
cargo build --quiet --manifest-path "$repo/Cargo.toml" -p stemma-cli -p stemma-mcp >&2
target=$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo/Cargo.toml" \
    | jq -er .target_directory)
stemma_bin="$target/debug/stemma"
mcp_bin="$target/debug/stemma-mcp"
[ -x "$stemma_bin" ] && [ -x "$mcp_bin" ] \
    || fail "no binaries at $target/debug (is a build target set in the cargo config?)"

run_id="$(date +%Y%m%dT%H%M%S)-$$"
made=$(mktemp -d "${TMPDIR:-/tmp}/stemma-verify.XXXXXX") || fail "mktemp failed"
[ -n "$made" ] && [ -d "$made" ] || fail "mktemp made no directory"
scratch=$(cd "$made" && pwd -P) || fail "cannot resolve $made"
case "$(basename "$scratch")" in
    stemma-verify.*) ;;
    *) scratch=""; fail "scratch $made resolved to an unexpected path" ;;
esac

# The isolation rule: never inside the checkout, never in a Git work tree, never below a `.stemma`.
case "$scratch/" in "$repo"/*) fail "scratch $scratch lies inside the checkout $repo" ;; esac
if git -C "$scratch" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    fail "scratch $scratch lies in a Git work tree"
fi
dir="$scratch"
while [ "$dir" != "/" ]; do
    [ -e "$dir/.stemma" ] && fail "scratch $scratch lies below the Stemma repository $dir"
    dir=$(dirname "$dir")
done
wc="$scratch/wc"
mkdir "$wc"

evidence_root="${STEMMA_VERIFY_EVIDENCE_ROOT:-$HOME/.cache/stemma-verify}"
evidence="$evidence_root/$run_id"
mkdir -p "$evidence"
actor="agent verify-$run_id model=${STEMMA_VERIFY_MODEL:-unknown} session=$run_id sponsor=verify"

# The revision that was built; `-dirty` when the working tree had changes, which cargo built too.
revision=$(git -C "$repo" rev-parse --short HEAD)
[ -z "$(git -C "$repo" status --porcelain)" ] || revision="$revision-dirty"

env_file="$evidence/run.env"
{
    printf 'RUN_ID=%q\n' "$run_id"
    printf 'REPO=%q\n' "$repo"
    printf 'STEMMA_BIN=%q\n' "$stemma_bin"
    printf 'STEMMA_MCP_BIN=%q\n' "$mcp_bin"
    printf 'SCRATCH=%q\n' "$scratch"
    printf 'WC=%q\n' "$wc"
    printf 'EVIDENCE=%q\n' "$evidence"
    printf 'STEMMA_ACTOR=%q\n' "$actor"
    printf 'REVISION=%q\n' "$revision"
} >"$env_file"

if $seed; then
    run="$(dirname "$0")/run.sh"
    "$run" "$env_file" seed-init init >/dev/null 2>&1 || fail "seeding: init failed"
    "$run" "$env_file" seed-write --sh 'echo seed > seed.txt' >/dev/null 2>&1 \
        || fail "seeding: writing seed.txt failed"
    "$run" "$env_file" seed-track track seed.txt >/dev/null 2>&1 || fail "seeding: track failed"
    "$run" "$env_file" seed-commit commit -m seed >/dev/null 2>&1 || fail "seeding: commit failed"
    echo "launch: seeded $wc with one commit (steps 01 to 04 of the evidence)" >&2
fi

trap - ERR
echo "launch: run $run_id ready; working copy $wc, evidence $evidence" >&2
echo "$env_file"
