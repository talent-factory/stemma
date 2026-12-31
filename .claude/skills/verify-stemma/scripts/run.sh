#!/usr/bin/env bash
# Runs one step in the working copy of a run and records it as evidence.
#
# Usage: run.sh <env-file> <label> <stemma arguments>...   runs `stemma <arguments>`
#        run.sh <env-file> <label> --sh '<shell command>'  runs a shell command, e.g. a file edit;
#          it sees STEMMA_ACTOR, STEMMA_BIN, STEMMA_MCP_BIN, WC, SCRATCH, and EVIDENCE
#
# Writes <evidence>/NN-<label>.{cmd,out,err,code} and appends to <evidence>/transcript.log.
# Prints stdout and stderr of the step, then `evidence=<files> exit=<n>` on stderr, and exits
# with <n>.
set -uo pipefail

[ $# -ge 3 ] || { echo "usage: run.sh <env-file> <label> (--sh '<cmd>' | <stemma args>...)" >&2
    exit 2; }
# shellcheck disable=SC1090
. "$1" || { echo "run: cannot read $1" >&2; exit 2; }
label=$2
shift 2

step=$(printf '%02d' $(( $(find "$EVIDENCE" -name '*.cmd' | wc -l) + 1 )))
base="$EVIDENCE/$step-$label"

cd "$WC" || { echo "run: working copy $WC is missing" >&2; exit 2; }
export STEMMA_ACTOR STEMMA_BIN STEMMA_MCP_BIN WC SCRATCH EVIDENCE
if [ "$1" = "--sh" ]; then
    printf '$ %s\n' "$2" >"$base.cmd"
    bash -c "$2" >"$base.out" 2>"$base.err"
else
    printf '$ stemma' >"$base.cmd"
    printf ' %q' "$@" >>"$base.cmd"
    printf '\n' >>"$base.cmd"
    "$STEMMA_BIN" "$@" >"$base.out" 2>"$base.err"
fi
code=$?
echo "$code" >"$base.code"

{
    echo "## $step $label"
    cat "$base.cmd"
    echo "--- stdout"; cat "$base.out"
    echo "--- stderr"; cat "$base.err"
    echo "--- exit=$code"
    echo
} >>"$EVIDENCE/transcript.log"

cat "$base.out"
cat "$base.err" >&2
echo "evidence=$base.* exit=$code" >&2
exit "$code"
