#!/usr/bin/env bash
# Builds `stemma` and `stemma-mcp` from this checkout, makes a fresh scratch run outside every
# repository, and prints the path of its env file on stdout (build output goes to stderr).
#
# Usage: launch.sh [--seed]
#   --seed  also run `stemma init`, track `seed.txt`, and commit it as `seed` in the working copy.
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

echo "launch: building stemma and stemma-mcp in $repo" >&2
cargo build --quiet --manifest-path "$repo/Cargo.toml" -p stemma-cli -p stemma-mcp >&2
target=$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo/Cargo.toml" \
    | jq -r .target_directory)
stemma_bin="$target/debug/stemma"
mcp_bin="$target/debug/stemma-mcp"

run_id="$(date +%Y%m%dT%H%M%S)-$$"
scratch=$(cd "$(mktemp -d "${TMPDIR:-/tmp}/stemma-verify.XXXXXX")" && pwd -P)
wc="$scratch/wc"
mkdir "$wc"

# The isolation rule: never inside the checkout, never in a Git work tree, never below a `.stemma`.
fail() { rm -rf "$scratch"; echo "launch: $1" >&2; exit 1; }
case "$scratch/" in "$repo"/*) fail "scratch $scratch lies inside the checkout $repo" ;; esac
if git -C "$scratch" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    fail "scratch $scratch lies in a Git work tree"
fi
dir="$scratch"
while [ "$dir" != "/" ]; do
    [ -e "$dir/.stemma" ] && fail "scratch $scratch lies below the Stemma repository $dir"
    dir=$(dirname "$dir")
done

evidence_root="${STEMMA_VERIFY_EVIDENCE_ROOT:-$HOME/.cache/stemma-verify}"
evidence="$evidence_root/$run_id"
mkdir -p "$evidence"
actor="agent verify-$run_id model=${STEMMA_VERIFY_MODEL:-unknown} session=$run_id sponsor=verify"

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
    printf 'REVISION=%q\n' "$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || echo unknown)"
} >"$env_file"

if $seed; then
    (
        cd "$wc"
        export STEMMA_ACTOR="$actor"
        "$stemma_bin" init >/dev/null
        echo seed >seed.txt
        "$stemma_bin" track seed.txt >/dev/null
        "$stemma_bin" commit -m seed >/dev/null
    ) || { echo "launch: seeding failed" >&2; exit 1; }
    echo "launch: seeded $wc with one commit" >&2
fi

echo "launch: run $run_id ready; working copy $wc, evidence $evidence" >&2
echo "$env_file"
