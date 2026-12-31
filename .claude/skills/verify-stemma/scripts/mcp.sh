#!/usr/bin/env bash
# Starts `stemma-mcp` on the working copy of a run, sends requests over stdio as a host does,
# and records requests, answers, and the server's stderr as evidence.
#
# Usage: mcp.sh <env-file> <label> [server options] -- <request>...
#   server options  passed to stemma-mcp, e.g. --read-only or --key <file>
#   request         `tools/list`, or `<tool>=<JSON arguments>`, e.g. 'log={"limit":1}'
#
# Each request gets the id of its position (1, 2, ...) and the `_meta` of revision 2026-07-28.
# Writes <evidence>/NN-<label>.{cmd,requests.jsonl,out,err,code}; prints one summary line per
# answer (`id <n> <tool> code=<envelope code> isError=<bool>` or the JSON-RPC error), then
# `evidence=<files> exit=<n>` with the exit code of the server, and exits with it.
set -uo pipefail

[ $# -ge 4 ] || { echo "usage: mcp.sh <env-file> <label> [server options] -- <request>..." >&2
    exit 2; }
# shellcheck disable=SC1090
. "$1" || { echo "mcp: cannot read $1" >&2; exit 2; }
label=$2
shift 2

server_args=()
while [ $# -gt 0 ] && [ "$1" != "--" ]; do server_args+=("$1"); shift; done
[ "${1:-}" = "--" ] || { echo "mcp: missing -- before the requests" >&2; exit 2; }
shift

step=$(printf '%02d' $(( $(find "$EVIDENCE" -name '*.cmd' | wc -l) + 1 )))
base="$EVIDENCE/$step-$label"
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
              params:{name:$tool,arguments:$arguments,_meta:$meta}}' \
            || { echo "mcp: arguments of $tool are not JSON: $arguments" >&2; exit 2; }
    fi >>"$base.requests.jsonl"
done

{
    printf '$ STEMMA_ACTOR=%q stemma-mcp -C %q' "$STEMMA_ACTOR" "$WC"
    [ ${#server_args[@]} -eq 0 ] || printf ' %q' "${server_args[@]}"
    printf ' < %s\n' "$(basename "$base.requests.jsonl")"
} >"$base.cmd"
STEMMA_ACTOR="$STEMMA_ACTOR" "$STEMMA_MCP_BIN" -C "$WC" ${server_args[@]+"${server_args[@]}"} \
    <"$base.requests.jsonl" >"$base.out" 2>"$base.err"
code=$?
echo "$code" >"$base.code"

summary=$(jq -r --slurpfile requests "$base.requests.jsonl" '
    . as $a
    | ($requests[] | select(.id == $a.id) | .params.name // .method) as $tool
    | if .error then "id \(.id) \($tool) jsonrpc-error=\(.error.code) \(.error.message)"
      elif .result.tools then "id \(.id) \($tool) tools=\(.result.tools | length)"
      else "id \(.id) \($tool) code=\(.result.structuredContent.code) isError=\(.result.isError)"
      end' "$base.out" 2>&1)
{
    echo "## $step $label"
    cat "$base.cmd"
    echo "--- requests"; cat "$base.requests.jsonl"
    echo "--- answers"; cat "$base.out"
    echo "--- stderr"; cat "$base.err"
    echo "--- summary"; echo "$summary"
    echo "--- exit=$code"
    echo
} >>"$EVIDENCE/transcript.log"

echo "$summary"
cat "$base.err" >&2
echo "evidence=$base.* exit=$code" >&2
exit "$code"
