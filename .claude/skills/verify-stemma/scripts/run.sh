#!/usr/bin/env bash
# Runs one step in the working copy of a run and records it as evidence.
#
# Usage: run.sh <env-file> <label> <stemma arguments>...   runs `stemma <arguments>`
#        run.sh <env-file> <label> --sh '<shell command>'  runs a shell command, e.g. a file edit;
#          it sees STEMMA_ACTOR, STEMMA_BIN, STEMMA_MCP_BIN, WC, SCRATCH, and EVIDENCE
#
# <label> is made of letters, digits, `.`, `_`, and `-`.
# Writes <evidence>/NN-<label>.{cmd,out,err,code} and appends to <evidence>/transcript.log.
# Prints stdout and stderr of the step, then `evidence=<files> exit=<n>` on stderr, and exits
# with <n>. A failure of the helper itself (bad arguments, an argument that names the repository
# or is `-C`, evidence not writable) exits 125, which no `stemma` command uses, and runs nothing.
set -uo pipefail

helper_fail() { echo "run: $1" >&2; exit 125; }
[ $# -ge 3 ] || helper_fail "usage: run.sh <env-file> <label> (--sh '<cmd>' | <stemma args>...)"
# shellcheck disable=SC1090
. "$1" || helper_fail "cannot read $1"
label=$2
shift 2
case "$label" in *[!A-Za-z0-9._-]*|"") helper_fail "label '$label' is not [A-Za-z0-9._-]+" ;; esac
[ "$1" != "--sh" ] || [ $# -eq 2 ] || helper_fail "--sh takes exactly one command string"

# The isolation rule (SKILL.md): a step never points at the repository. It runs in $WC, so `-C`
# and `--repository` are refused, and so is every argument that names the root of the
# repository, which holds every Git worktree.
root=${ROOT:-$REPO}
names_root() { case "$1" in *"$root"|*"$root"[!A-Za-z0-9._-]*) return 0 ;; esac; return 1; }
refuse_directory() {
    case "$1" in -C|-C?*|--repository|--repository=*)
        helper_fail "'$1' is not allowed: the step runs in the working copy $WC" ;;
    esac
}
for arg in "$@"; do
    names_root "$arg" && helper_fail "'$arg' names the repository $root"
    [ "$1" = "--sh" ] || refuse_directory "$arg"
done

cd "$WC" 2>/dev/null || helper_fail "working copy $WC is missing"
step=$(printf '%02d' $(( $(find "$EVIDENCE" -name '*.cmd' | wc -l) + 1 )))
base="$EVIDENCE/$step-$label"
: >"$base.cmd" 2>/dev/null || helper_fail "cannot write evidence $base.cmd"
export STEMMA_ACTOR STEMMA_BIN STEMMA_MCP_BIN WC SCRATCH EVIDENCE
if [ "$1" = "--sh" ]; then
    printf '$ %s\n' "$2" >"$base.cmd"
    bash -c "$2" >"$base.out" 2>"$base.err"
else
    { printf '$ stemma'; printf ' %q' "$@"; printf '\n'; } >"$base.cmd"
    "$STEMMA_BIN" "$@" >"$base.out" 2>"$base.err"
fi
code=$?
echo "$code" >"$base.code" || helper_fail "cannot write evidence $base.code"

{
    echo "## $step $label"
    cat "$base.cmd"
    echo "--- stdout"; cat "$base.out"
    echo "--- stderr"; cat "$base.err"
    echo "--- exit=$code"
    echo
} >>"$EVIDENCE/transcript.log" || helper_fail "cannot append to $EVIDENCE/transcript.log"

cat "$base.out"
cat "$base.err" >&2
echo "evidence=$base.* exit=$code" >&2
exit "$code"
