#!/usr/bin/env bash
# Read-only check of a run made by launch.sh: is it worth driving?
#
# Usage: doctor.sh <env-file>
# Exit code 0 when every check holds, 1 otherwise. Changes nothing.
set -uo pipefail

[ $# -eq 1 ] || { echo "usage: doctor.sh <env-file>" >&2; exit 2; }
# shellcheck disable=SC1090
. "$1" || { echo "doctor: cannot read $1" >&2; exit 1; }

status=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; status=1; }

for bin in "$STEMMA_BIN" "$STEMMA_MCP_BIN"; do
    if [ -x "$bin" ]; then ok "binary $bin"; else bad "binary $bin is missing"; fi
done

want=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p;}' "$REPO/Cargo.toml")
for bin in "$STEMMA_BIN" "$STEMMA_MCP_BIN"; do
    got=$("$bin" --version 2>/dev/null | awk '{print $2}')
    if [ "$got" = "$want" ]; then ok "$(basename "$bin") --version is $got"
    else bad "$(basename "$bin") --version is '$got', Cargo.toml says $want"; fi
done

# Freshness: cargo's dep-info file `<binary>.d` lists every source the binary was built from.
for bin in "$STEMMA_BIN" "$STEMMA_MCP_BIN"; do
    name=$(basename "$bin")
    if [ ! -s "$bin.d" ]; then bad "no dep-info $bin.d; run launch.sh again"; continue; fi
    stale=""
    mine=false
    while IFS= read -r source; do
        [ -n "$source" ] || continue
        case "$source" in "$REPO"/crates/*) mine=true ;; esac
        if [ ! -e "$source" ] || [ "$source" -nt "$bin" ]; then stale=$source; break; fi
    done < <(sed -e 's/^[^:]*: //' -e 's/\\ /@SPACE@/g' "$bin.d" | tr ' ' '\n' \
        | sed 's/@SPACE@/ /g')
    # A shared target directory can hold a binary of another checkout: its sources are elsewhere.
    if [ -z "$stale" ] && ! $mine; then
        bad "$name was not built from the crates of $REPO; run launch.sh again"
    elif [ -z "$stale" ]; then ok "$name is newer than every source it was built from"
    else bad "$stale changed after $name was built; run launch.sh again"; fi
done

case "$SCRATCH/" in "$REPO"/*) bad "scratch $SCRATCH lies inside the checkout" ;;
    *) ok "scratch $SCRATCH lies outside the checkout" ;; esac
if git -C "$SCRATCH" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    bad "scratch $SCRATCH lies in a Git work tree"
else ok "scratch is in no Git work tree"; fi
dir="$SCRATCH"
while [ "$dir" != "/" ]; do
    [ -e "$dir/.stemma" ] && bad "a .stemma in $dir lies above the working copy"
    dir=$(dirname "$dir")
done

if [ -d "$WC" ]; then ok "working copy $WC exists"; else bad "working copy $WC is missing"; fi
if [ -f "$WC/.stemma/working-copy" ]; then
    owner=$(sed -n 's/^owner //p' "$WC/.stemma/working-copy")
    if [ "$owner" = "$STEMMA_ACTOR" ]; then ok "the run's actor owns the working copy"
    else bad "the working copy belongs to '$owner', not to the run's actor"; fi
else
    ok "working copy is not initialized yet (no .stemma)"
fi

if [ -d "$EVIDENCE" ] && [ -w "$EVIDENCE" ]; then ok "evidence directory $EVIDENCE is writable"
else bad "evidence directory $EVIDENCE is not writable"; fi

[ $status -eq 0 ] && echo "doctor: run $RUN_ID is worth driving" || echo "doctor: do not drive"
exit $status
