#!/usr/bin/env bash
# Starts `stemma-mcp` on the working copy of a run, sends requests over stdio as a host does,
# and records requests, answers, and the server's stderr as evidence.
#
# Usage: mcp.sh <env-file> <label> [server options] -- <request>...
#   server options  passed to stemma-mcp, e.g. --read-only or --key <file>
#   request         `tools/list`, or `<tool>=<JSON arguments>`, e.g. 'log={"limit":1}';
#                   at least one
#
# Each request gets the id of its position (1, 2, ...) and the `_meta` of revision 2026-07-28.
# Writes <evidence>/NN-<label>.{cmd,requests.jsonl,out,err,code}; prints one summary line per
# request (`id <n> <tool> code=<envelope code> isError=<bool>`, the JSON-RPC error, or
# `NO ANSWER`), one line per answer that matches no request, then `evidence=<files> exit=<n>`.
# Exit code: that of the server, or 124 if it exited 0 but a request got no answer, an answer
# matched no request, or the answers were not JSON lines, or if the server ran longer than
# STEMMA_VERIFY_MCP_TIMEOUT seconds (default 60) and was ended (`TIMEOUT` line); 125 for a
# failure of the helper itself (bad arguments, `-C` or an argument that names the repository,
# evidence not writable), which says nothing about the server.
set -uo pipefail

helper_fail() { echo "mcp: $1" >&2; exit 125; }
[ $# -ge 4 ] || helper_fail "usage: mcp.sh <env-file> <label> [server options] -- <request>..."
# shellcheck disable=SC1090
. "$1" || helper_fail "cannot read $1"
label=$2
shift 2
case "$label" in *[!A-Za-z0-9._-]*|"") helper_fail "label '$label' is not [A-Za-z0-9._-]+" ;; esac

server_args=()
while [ $# -gt 0 ] && [ "$1" != "--" ]; do server_args+=("$1"); shift; done
[ "${1:-}" = "--" ] || helper_fail "missing -- before the requests"
shift
[ $# -ge 1 ] || helper_fail "no request after --"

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
for arg in ${server_args[@]+"${server_args[@]}"}; do
    refuse_directory "$arg"
    names_root "$arg" && helper_fail "'$arg' names the repository $root"
done
for request in "$@"; do
    names_root "$request" && helper_fail "'$request' names the repository $root"
done
limit=${STEMMA_VERIFY_MCP_TIMEOUT:-60}
case "$limit" in
    ''|*[!0-9]*|0) helper_fail "STEMMA_VERIFY_MCP_TIMEOUT '$limit' is not a number > 0" ;;
esac

step=$(printf '%02d' $(( $(find "$EVIDENCE" -name '*.cmd' | wc -l) + 1 )))
base="$EVIDENCE/$step-$label"
: >"$base.cmd" 2>/dev/null || helper_fail "cannot write evidence $base.cmd"
meta='{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
  "io.modelcontextprotocol/clientInfo":{"name":"verify-stemma","version":"1"},
  "io.modelcontextprotocol/clientCapabilities":{}}'

: >"$base.requests.jsonl"
id=0
for request in "$@"; do
    id=$((id + 1))
    if [ "$request" = "tools/list" ]; then
        jq -cn --argjson id "$id" --argjson meta "$meta" \
            '{jsonrpc:"2.0",id:$id,method:"tools/list",params:{_meta:$meta}}'
    else
        tool=${request%%=*}
        arguments=${request#*=}
        [ "$tool" != "$request" ] || arguments='{}'
        jq -cn --argjson id "$id" --argjson meta "$meta" --arg tool "$tool" \
            --argjson arguments "$arguments" \
            '{jsonrpc:"2.0",id:$id,method:"tools/call",
              params:{name:$tool,arguments:$arguments,_meta:$meta}}' 2>/dev/null \
            || { rm -f "$base.cmd" "$base.requests.jsonl"
                 helper_fail "arguments of $tool are not JSON: $arguments"; }
    fi >>"$base.requests.jsonl"
done

{
    printf '$ STEMMA_ACTOR=%q stemma-mcp -C %q' "$STEMMA_ACTOR" "$WC"
    [ ${#server_args[@]} -eq 0 ] || printf ' %q' "${server_args[@]}"
    printf ' < %s\n' "$(basename "$base.requests.jsonl")"
} >"$base.cmd"
STEMMA_ACTOR="$STEMMA_ACTOR" "$STEMMA_MCP_BIN" -C "$WC" ${server_args[@]+"${server_args[@]}"} \
    <"$base.requests.jsonl" >"$base.out" 2>"$base.err" &
server=$!
# The watchdog ends only the server it was given, by PID: TERM, then KILL after two seconds.
# Its own output goes to /dev/null, so that a caller reading ours does not wait for its sleep.
timeout_mark="$base.timeout"
(
    trap 'kill "$nap" 2>/dev/null; exit 0' TERM
    sleep "$limit" & nap=$!; wait "$nap"
    kill -0 "$server" 2>/dev/null || exit 0
    : >"$timeout_mark"
    kill -TERM "$server" 2>/dev/null
    sleep 2 & nap=$!; wait "$nap"
    kill -KILL "$server" 2>/dev/null
) </dev/null >/dev/null 2>&1 &
watchdog=$!
wait "$server" 2>/dev/null   # no job message of bash when the watchdog killed it
code=$?
kill -TERM "$watchdog" 2>/dev/null
wait "$watchdog" 2>/dev/null
timed_out=false
if [ -e "$timeout_mark" ]; then timed_out=true; rm -f "$timeout_mark"; fi
echo "$code" >"$base.code" || helper_fail "cannot write evidence $base.code"

# One line per request, in request order, then the answers that match no request.
summary=$(jq -rn --slurpfile requests "$base.requests.jsonl" --slurpfile answers "$base.out" '
    ($requests | map({key: (.id | tostring), value: (.params.name // .method)}) | from_entries)
      as $tools
    | ($requests[] | .id as $id
        | ([$answers[] | select(.id == $id)]) as $mine
        | if ($mine | length) == 0 then "id \($id) \($tools[$id | tostring]) NO ANSWER"
          elif ($mine | length) > 1 then "id \($id) \($tools[$id | tostring]) SEVERAL ANSWERS"
          else $mine[0]
            | if .error then
                "id \($id) \($tools[$id | tostring]) jsonrpc-error=\(.error.code) \(.error.message)"
              elif .result.tools then "id \($id) tools/list tools=\(.result.tools | length)"
              else "id \($id) \($tools[$id | tostring]) code=\(.result.structuredContent.code)"
                + " isError=\(.result.isError)"
              end
          end),
      ($answers[] | select((.id | tostring) as $i | $tools | has($i) | not)
        | "UNMATCHED answer id=\(.id) \(.error.message // "")")' 2>&1)
summary_status=$?

# A server that ended at its start writes no answers; its own exit code already says so.
if $timed_out; then
    summary="TIMEOUT: the server ran longer than ${limit}s and was ended"$'\n'"$summary"
    code=124
elif [ $summary_status -ne 0 ]; then
    summary="SUMMARY FAILED (answers are not JSON lines): $summary"
    [ "$code" -ne 0 ] || code=124
elif [ "$code" -eq 0 ] && printf '%s\n' "$summary" \
        | grep -qE '^id [0-9]+ [^ ]+ (NO ANSWER|SEVERAL ANSWERS)$|^UNMATCHED answer '; then
    code=124
fi

{
    echo "## $step $label"
    cat "$base.cmd"
    echo "--- requests"; cat "$base.requests.jsonl"
    echo "--- answers"; cat "$base.out"
    echo "--- stderr"; cat "$base.err"
    echo "--- summary"; echo "$summary"
    echo "--- exit=$code"
    echo
} >>"$EVIDENCE/transcript.log" || helper_fail "cannot append to $EVIDENCE/transcript.log"

echo "$summary"
cat "$base.err" >&2
echo "evidence=$base.* exit=$code" >&2
exit "$code"
