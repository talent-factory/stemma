#!/usr/bin/env bash
# Removes the scratch directory of a run (the working copy with its .stemma) and keeps the
# evidence. Kills nothing: the helpers start no process that outlives its call.
#
# Usage: cleanup.sh <env-file>
# Exit code 0 when the scratch is gone and the evidence is still there, 1 otherwise.
set -uo pipefail

[ $# -eq 1 ] || { echo "usage: cleanup.sh <env-file>" >&2; exit 2; }
# shellcheck disable=SC1090
. "$1" || { echo "cleanup: cannot read $1" >&2; exit 1; }

# Remove only what launch.sh made: a directory named stemma-verify.* outside the checkout.
case "$(basename "$SCRATCH")" in
    stemma-verify.*) ;;
    *) echo "cleanup: refusing to remove $SCRATCH, which launch.sh did not make" >&2; exit 1 ;;
esac
case "$SCRATCH/" in "$REPO"/*)
    echo "cleanup: refusing to remove $SCRATCH inside the checkout" >&2; exit 1 ;;
esac
case "$EVIDENCE/" in "$SCRATCH"/*)
    echo "cleanup: refusing, the evidence $EVIDENCE lies inside the scratch" >&2; exit 1 ;;
esac

rm -rf "$SCRATCH"
if [ -e "$SCRATCH" ]; then echo "cleanup: $SCRATCH is still there" >&2; exit 1; fi
echo "cleanup: removed $SCRATCH"

files=$(find "$EVIDENCE" -type f | wc -l | tr -d ' ')
if [ "$files" -gt 1 ] && [ -s "$EVIDENCE/transcript.log" ]; then
    echo "cleanup: evidence kept in $EVIDENCE ($files files, transcript.log)"
else
    echo "cleanup: no evidence beyond run.env in $EVIDENCE" >&2
    exit 1
fi
