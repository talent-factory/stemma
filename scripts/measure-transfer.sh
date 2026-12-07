#!/usr/bin/env bash
# Measures the transfer and the ref updates of a hub on a Stemma store: STEMMA-323, written up in
# docs/research/stemma-323-store-measurement.md.
#
# Usage: scripts/measure-transfer.sh SOURCE HUB OUT [WRITERS] [ROUNDS] [REPEAT] [GROWTH]
#
#   SOURCE   a working copy with its `.stemma` in the open mode, whose files match its working-copy
#            commit. It is copied and never changed.
#   HUB      the program `stemma-hub`.
#   OUT      a directory that does not exist yet: keys, the data of the hub, the clones, the logs.
#   WRITERS  the writers that merge at the same time (default 4).
#   ROUNDS   the rounds in which every writer merges one pull request (default 5).
#   REPEAT   the repetitions of each single measurement (default 5).
#   GROWTH   the pairs of ref updates of step 9 (default 200).
#
# With MEASURE_RESUME=4 the run goes on in an OUT whose steps 1 to 3 finished, with the clone in
# OUT/clone: the hub starts again on its data, and the steps 4 to 9 run. MEASURE_RESUME=7 runs
# the steps 7 to 9 only, and keeps the clones of the writers that exist.
#
# The hub listens on a loopback port behind scripts/http-timing-proxy.py, which writes one line per
# HTTP request (see there). Every client signs in from the loopback address, so the rate of
# requests without a token is raised to 100000 per minute. A push does not sign in again when its
# upload outlives the token, so the lifetime of a token is raised from 300 to 3600 seconds for
# the first push of a large history. The steps:
#
#  1. The copy becomes enforcing, with `human daniel` as owner, the agent `reviewer` as approver,
#     `human ci` as the writer of the run on the first tip, and the policy lines `level 0 measure/` and `max-unverified 1000`, so that the gate lets
#     the merges of the measurement through after one passing run on the first tip. The first
#     push sends the whole history.
#  2. The whole stream is read REPEAT times with curl straight from the hub, without and with zstd.
#  3. A clone.
#  4. Two fetches into the clone: one commit, then ten commits on a new branch.
#  5. REPEAT branches with one commit are pushed and deleted again (ref updates without the gate).
#  6. REPEAT pull requests are merged one after the other (ref updates of `main` with the gate).
#  7. WRITERS clones merge one pull request each at the same time, ROUNDS times.
#  8. REPEAT times two writers push a branch at the same moment, so that one ref update waits for
#     the other.
#  9. GROWTH times a branch at the tip of `main` is pushed and deleted, without an upload, so that
#     the time of a ref update can be read against the length of the record of the hub.
#
# Every step writes its requests to OUT/requests/<step>.tsv, and the summary goes to
# OUT/summary.txt. `STEMMA_BIN` names the program `stemma` (default: the release build of this
# checkout, built first). Needs python3, curl, ssh-keygen and perl.
set -euo pipefail

if [ $# -lt 3 ]; then
    sed -n '4,18p' "$0" >&2
    exit 2
fi
root=$(cd "$(dirname "$0")/.." && pwd)
source_dir=$(cd "$1" && pwd)
hub_bin=$2
out=$3
writers=${4:-4}
rounds=${5:-5}
repeat=${6:-5}
growth=${7:-200}
if [ -n "${MEASURE_RESUME:-}" ]; then
    [ -d "$out/clone" ] || { echo "measure-transfer: $out holds no clone to resume" >&2; exit 2; }
else
    [ -e "$out" ] && { echo "measure-transfer: $out exists" >&2; exit 2; }
fi
if [ -z "${STEMMA_BIN:-}" ]; then
    cargo build --release --quiet --manifest-path "$root/Cargo.toml" -p stemma-cli
    STEMMA_BIN="$root/target/release/stemma"
fi
st=$STEMMA_BIN
owner="human daniel"
agent="agent reviewer model=measure session=s1 sponsor=daniel"

mkdir -p "$out/keys" "$out/requests"
out=$(cd "$out" && pwd)
keys=$out/keys
requests=$out/requests.tsv
summary=$out/summary.txt
: > "$requests"
[ -n "${MEASURE_RESUME:-}" ] || : > "$summary"

say() { echo "$*" | tee -a "$summary"; }
now() { perl -MTime::HiRes=time -e 'printf "%.6f", time'; }
since() { perl -e "printf '%.3f', $(now) - $1"; }
free_port() { python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
# Starts the record of a step: the proxy appends to an empty file from here on.
begin() { : > "$requests"; }
# Ends the record of the step $1.
end() { cp "$requests" "$out/requests/$1.tsv"; }
# The field $2 (bytes_up 4, bytes_down 5, wait_s 7, download_s 8) of the POST requests of the
# step $1 whose path ends in $3, one per line.
field() { awk -F'\t' -v p="$3" -v f="$2" '$2 == "POST" && $3 ~ p"$" {print $f}' "$out/requests/$1.tsv"; }
median() { sort -g | awk '{a[NR]=$1} END {if (NR == 0) print "-"; else if (NR % 2) print a[(NR+1)/2]; else printf "%.6f\n", (a[NR/2]+a[NR/2+1])/2}'; }
minmax() { sort -g | awk 'NR==1{lo=$1} {hi=$1} END {if (NR) printf "%s..%s", lo, hi; else printf "-"}'; }
# The bytes of the objects of a store, which are the frames of a stream without its first line.
store_bytes() { find "$1" -type f -print0 | xargs -0 stat -f %z | awk '{s+=$1} END {print s+0}'; }

# Clones the repository into OUT/$1, with the result in OUT/$1.json and the errors in OUT/$1.err.
# A clone whose fetch did not finish is completed by a fetch in it, as the command advises;
# `attempts` counts the calls.
clone_into() {
    attempts=1
    if ! (cd "$out" && "$st" clone --actor "$owner" --sign-in --key "$keys/daniel" --json \
        "$address" "$1" > "$out/$1.json" 2> "$out/$1.err"); then
        [ -d "$out/$1/.stemma" ] || { cat "$out/$1.err" >&2; exit 1; }
        until "$st" fetch -C "$out/$1" --actor "$owner" --key "$keys/daniel" \
            > /dev/null 2>> "$out/$1.err"; do
            attempts=$((attempts + 1))
            [ "$attempts" -lt 4 ] || { cat "$out/$1.err" >&2; exit 1; }
        done
        attempts=$((attempts + 1))
    fi
}

cleanup() {
    [ -n "${proxy_pid:-}" ] && kill "$proxy_pid" 2> /dev/null || true
    [ -n "${hub_pid:-}" ] && kill "$hub_pid" 2> /dev/null || true
}
trap cleanup EXIT

say "# measure-transfer $(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "machine: $(sysctl -n machdep.cpu.brand_string 2> /dev/null || uname -m), $(sysctl -n hw.ncpu 2> /dev/null) cores, macOS $(sw_vers -productVersion 2> /dev/null || uname -r)"
say "stemma: $("$st" --version); hub: $("$hub_bin" --version 2>&1 | head -1)"
say "source: $source_dir; writers $writers, rounds $rounds, repeat $repeat, growth $growth"

# Starts the hub on a free port behind the proxy on $proxy_port.
start_hub() {
    hub_port=$(free_port)
    base="http://127.0.0.1:$proxy_port"
    "$hub_bin" serve --data-dir "$out/data" --public-address "$base" --hub-key "$keys/hub" \
    --listen "127.0.0.1:$hub_port" --anonymous-rate 100000 \
        --token-lifetime 3600 >> "$out/hub.log" 2>&1 &
    hub_pid=$!
    python3 -I "$root/scripts/http-timing-proxy.py" "$proxy_port" "$hub_port" "$requests" \
        >> "$out/proxy.log" 2>&1 &
    proxy_pid=$!
    for _ in $(seq 1 100); do
        [ "$(grep -c listening "$out/hub.log")" -gt "$started" ] \
            && [ "$(grep -c listening "$out/proxy.log")" -gt "$started" ] && break
        perl -e 'select undef, undef, undef, 0.1'
    done
    address="$base/tf/measure"
}
src=$out/src

if [ -n "${MEASURE_RESUME:-}" ]; then
    # The steps 1 to 3 ran before: the hub starts again on its data, behind a proxy on the port
    # of its public address, and the run goes on with step 4.
    started=$(grep -c listening "$out/hub.log" || true)
    proxy_port=$(sed -n 's|^address http://127.0.0.1:\([0-9]*\)/.*|\1|p' "$src"/.stemma/remotes/*)
    start_hub
    tip=$(sed -n 's/^want //p' "$out/want-all")
    whole() {
        curl -s -X POST --data-binary "@$2" -H 'Content-Type: application/vnd.stemma.message' \
            -H "Accept-Encoding: $1" "http://127.0.0.1:$hub_port/tf/measure/fetch" -o /dev/null \
            -w '%{http_code} %{size_download} %{time_starttransfer} %{time_total}\n'
    }
    say ""
    say "# resumed at step $MEASURE_RESUME $(date -u +%Y-%m-%dT%H:%M:%SZ)"
else

# 1. The hub, the proxy, and the first push.
for name in daniel reviewer ci hub; do
    ssh-keygen -q -t ed25519 -N '' -C "$name" -f "$keys/$name"
done
"$hub_bin" create-repository --data-dir "$out/data" tf/measure --public \
    --creator "$keys/daniel.pub" > /dev/null
started=0
proxy_port=$(free_port)
start_hub

cp -Rp "$source_dir" "$out/src"
(
    cd "$src"
    "$st" enforce --actor "$owner" --owner-key "$keys/daniel.pub" > /dev/null
    "$st" track --actor "$owner" .stemma-actors/register > /dev/null
    "$st" commit --actor "$owner" -m "Enforce for the measurement" > /dev/null
    "$st" register cosign --actor "$owner" --agent reviewer --role member "$keys/daniel" \
        > "$out/reviewer.cosign"
    "$st" register add-agent --actor "$owner" --agent reviewer --sponsor daniel \
        --cosign "$out/reviewer.cosign" "$keys/reviewer.pub" > /dev/null
    "$st" register add-human --actor "$owner" --human ci "$keys/ci.pub" > /dev/null
    [ -f .stemma-policy ] || echo "stemma-policy 1" > .stemma-policy
    printf 'level 0 measure/\nmax-unverified 1000\n' >> .stemma-policy
    mkdir -p measure
    echo "measurement" > measure/README
    "$st" track --actor "$owner" .stemma-actors/register .stemma-policy measure > /dev/null
    "$st" commit --actor "$owner" -m "Add the reviewer and the level of measure/" > /dev/null
    "$st" remote add --actor "$owner" --sign-in --key "$keys/daniel" origin "$address" > /dev/null
)
begin
t=$(now)
"$st" push -C "$src" --actor "$owner" --key "$keys/daniel" --json origin main > "$out/push.json"
push_s=$(since "$t")
end push
# A passing run on the tip itself, so that the gate has a verified tip of `main`. It counts only
# if its writer is independent of the pull requests, which `human daniel` opens.
"$st" check record -C "$src" --actor "human ci" --key "$keys/ci" --remote origin --result pass \
    main > /dev/null
say ""
say "## first push"
say "result: $(cat "$out/push.json")"
say "total ${push_s}s; upload: wire $(field push 4 /objects) B, hub $(field push 7 /objects)s; ref update: hub $(field push 7 /refs)s"

# 2. The whole stream, straight from the hub.
tip=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
printf 'stemma-protocol 1\nwant %s\n' "$tip" > "$out/want-all"
whole() {
    curl -s -X POST --data-binary "@$2" -H 'Content-Type: application/vnd.stemma.message' \
        -H "Accept-Encoding: $1" "http://127.0.0.1:$hub_port/tf/measure/fetch" -o /dev/null \
        -w '%{http_code} %{size_download} %{time_starttransfer} %{time_total}\n'
}
say ""
say "## whole stream from the hub (curl, $repeat runs; status bytes first-byte total)"
hub_objects=$(echo "$out"/data/repositories/*/repository/objects)
say "store of the hub: $(find "$hub_objects" -type f | wc -l | tr -d ' ') objects, $(store_bytes "$hub_objects") B"
for enc in identity zstd; do
    : > "$out/whole-$enc.txt"
    for _ in $(seq 1 "$repeat"); do whole "$enc" "$out/want-all" >> "$out/whole-$enc.txt"; done
    say "$enc: bytes $(awk 'NR==1{print $2}' "$out/whole-$enc.txt"), total median $(awk '{print $4}' "$out/whole-$enc.txt" | median)s, range $(awk '{print $4}' "$out/whole-$enc.txt" | minmax)s"
done
# The same stream compressed by the zstd program with the window of the hub and with the largest
# window, single-threaded: what a longer window would gain (the first trigger of ADR-023).
if command -v zstd > /dev/null; then
    curl -s -X POST --data-binary "@$out/want-all" -H 'Content-Type: application/vnd.stemma.message' \
        "http://127.0.0.1:$hub_port/tf/measure/fetch" -o "$out/whole.raw"
    for long in 27 31; do
        t=$(now)
        size=$(zstd -q -3 -T1 --long=$long -c "$out/whole.raw" | wc -c | tr -d ' ')
        say "zstd program, level 3, window 2^$long: $size B in $(since "$t")s"
    done
    rm -f "$out/whole.raw"
fi

# 3. A clone.
begin
t=$(now)
clone_into clone
clone_s=$(since "$t")
end clone
say ""
say "## clone"
say "total ${clone_s}s in $attempts calls ($(tr '\n' ' ' < "$out/clone.err")); fetch: wire $(field clone 5 /fetch) B, hub first byte $(field clone 7 /fetch)s, stream $(field clone 8 /fetch)s"
say "result: $(cat "$out/clone.json")"
fi

if [ "${MEASURE_RESUME:-0}" -lt 7 ]; then

# 4. Two fetches: one commit, then ten.
fetch_of() {
    local name=$1 count=$2
    (
        cd "$src"
        "$st" switch --actor "$owner" -c "$name" remotes/origin/heads/main > /dev/null
        for i in $(seq 1 "$count"); do
            echo "$name $i" >> "measure/$name.txt"
            [ "$i" -eq 1 ] && "$st" track --actor "$owner" "measure/$name.txt" > /dev/null
            "$st" commit --actor "$owner" -m "$name $i" > /dev/null
        done
        "$st" push --actor "$owner" --key "$keys/daniel" origin "$name" > /dev/null
    )
    begin
    t=$(now)
    "$st" fetch -C "$out/clone" --actor "$owner" --key "$keys/daniel" --json > "$out/fetch-$name.json"
    local s
    s=$(since "$t")
    end "fetch-$name"
    local new
    new=$(cat "$out"/data/repositories/*/repository/refs/heads/"$name")
    printf 'stemma-protocol 1\nwant %s\nhave %s\n' "$new" "$tip" > "$out/want-$name"
    say "$name ($count commits): total ${s}s; fetch wire $(field "fetch-$name" 5 /fetch) B; raw $(whole identity "$out/want-$name" | cut -d' ' -f2) B; zstd $(whole zstd "$out/want-$name" | cut -d' ' -f2) B; $(cat "$out/fetch-$name.json" | tr -d '\n' | sed 's/"references".*//')"
}
say ""
say "## fetch"
fetch_of fetch1 1
fetch_of fetch10 10

# 5. Branches with one commit, pushed and deleted.
begin
for i in $(seq 1 "$repeat"); do
    (
        cd "$src"
        "$st" switch --actor "$owner" -c "r$i" remotes/origin/heads/main > /dev/null
        echo "r$i" > "measure/r$i.txt"
        "$st" track --actor "$owner" "measure/r$i.txt" > /dev/null
        "$st" commit --actor "$owner" -m "r$i" > /dev/null
        "$st" push --actor "$owner" --key "$keys/daniel" origin "r$i" > /dev/null
        "$st" push --actor "$owner" --key "$keys/daniel" origin --delete "r$i" > /dev/null
    )
done
end branches
say ""
say "## ref updates of a branch (hub time from the last byte of the request to the answer)"
field branches 7 /refs | awk 'NR % 2 == 1' > "$out/branch-create.txt"
field branches 7 /refs | awk 'NR % 2 == 0' > "$out/branch-delete.txt"
say "create with one new commit: median $(median < "$out/branch-create.txt")s, range $(minmax < "$out/branch-create.txt")s"
say "delete: median $(median < "$out/branch-delete.txt")s, range $(minmax < "$out/branch-delete.txt")s"
say "upload of one commit: median $(field branches 7 /objects | median)s"

fi

# Prepares the pull request of branch $2 in the clone $1 and prints its number: one commit, the
# push of the branch, the opening, a passing check, and the approval of the agent.
prepare() {
    local dir=$1 name=$2
    (
        cd "$dir"
        "$st" switch --actor "$owner" -c "$name" remotes/origin/heads/main > /dev/null
        "$st" lease take --actor "$owner" "$name" > /dev/null
        echo "$name" > "measure/$name.txt"
        "$st" track --actor "$owner" "measure/$name.txt" > /dev/null
        "$st" commit --actor "$owner" -m "$name" > /dev/null
        "$st" push --actor "$owner" --key "$keys/daniel" origin "$name" > /dev/null
        local number
        number=$("$st" pr open --actor "$owner" --key "$keys/daniel" --remote origin "$name" \
            | sed -n 's/^Opened pull request \([0-9]*\) .*/\1/p')
        "$st" check record --actor "$owner" --key "$keys/daniel" --remote origin --result pass \
            --base remotes/origin/heads/main "$name" > /dev/null
        "$st" pr approve --actor "$agent" --key "$keys/reviewer" "$number" > /dev/null
        echo "$number"
    )
}

if [ "${MEASURE_RESUME:-0}" -lt 7 ]; then

# 6. Merges one after the other.
say ""
say "## merges of one writer (ref update of main with the gate)"
: > "$out/merge-single.txt"
for i in $(seq 1 "$repeat"); do
    number=$(prepare "$src" "m$i")
    begin
    t=$(now)
    "$st" pr merge -C "$src" --actor "$owner" --key "$keys/daniel" "$number" > "$out/merge-m$i.txt"
    s=$(since "$t")
    end "merge-m$i"
    echo "$(field "merge-m$i" 7 /refs) $s" >> "$out/merge-single.txt"
done
say "ref update of main: median $(cut -d' ' -f1 "$out/merge-single.txt" | median)s, range $(cut -d' ' -f1 "$out/merge-single.txt" | minmax)s"
say "whole pr merge: median $(cut -d' ' -f2 "$out/merge-single.txt" | median)s"

fi

# 7. Writers that merge at the same time. Each clone records, as `human ci`, a passing run on the
# tip it cloned: a run on a tip travels with no fetch, and without it a long history lies beyond
# the bound of `max-unverified` in the clone.
: > "$out/clone-writers.txt"
for w in $(seq 1 "$writers"); do
    t=$(now)
    if [ -d "$out/w$w" ]; then
        printf 'kept' >> "$out/clone-writers.txt"
    else
        clone_into "w$w"
        printf '%s/%s' "$(since "$t")" "$attempts" >> "$out/clone-writers.txt"
    fi
    "$st" check record -C "$out/w$w" --actor "human ci" --key "$keys/ci" --remote origin \
        --result pass remotes/origin/heads/main > /dev/null
    echo >> "$out/clone-writers.txt"
done
say ""
say "## $writers writers merge at the same time, $rounds rounds"
say "their clones (seconds/calls): $(tr '\n' ' ' < "$out/clone-writers.txt")"
: > "$out/merge-many.txt"
for r in $(seq 1 "$rounds"); do
    numbers=()
    for w in $(seq 1 "$writers"); do
        "$st" fetch -C "$out/w$w" --actor "$owner" --key "$keys/daniel" > /dev/null
        numbers+=("$(prepare "$out/w$w" "c${MEASURE_RESUME:-}$r-$w")")
    done
    begin
    pids=()
    for w in $(seq 1 "$writers"); do
        (
            t=$(now)
            code=0
            "$st" pr merge -C "$out/w$w" --actor "$owner" --key "$keys/daniel" \
                "${numbers[$((w - 1))]}" > "$out/many-$r-$w.txt" 2>&1 || code=$?
            attempts=$(sed -n 's/.*landed in attempt \([0-9]*\).*/\1/p' "$out/many-$r-$w.txt")
            echo "$r $w $code ${attempts:-1} $(since "$t")" >> "$out/merge-many.txt"
        ) &
        pids+=($!)
    done
    for pid in "${pids[@]}"; do wait "$pid"; done
    end "many-$r"
done
say "per merge: round writer exit attempts seconds"
sort -k1,1n -k2,2n "$out/merge-many.txt" | tee -a "$summary"
say "landed: $(awk '$3 == 0' "$out/merge-many.txt" | wc -l | tr -d ' ') of $((writers * rounds)); attempts of the landed: $(awk '$3 == 0 {print $4}' "$out/merge-many.txt" | sort -n | uniq -c | awk '{printf "%s x%s  ", $2, $1}')"
for r in $(seq 1 "$rounds"); do field "many-$r" 7 /refs; done > "$out/many-refs.txt"
say "ref updates of main under contention: $(wc -l < "$out/many-refs.txt" | tr -d ' '), hub time median $(median < "$out/many-refs.txt")s, range $(minmax < "$out/many-refs.txt")s"

# 8. Two writers push a branch at the same moment, without
# an upload: the later of the two ref updates waits for the turn of the earlier one.
say ""
say "## two ref updates at the same moment ($repeat pairs; hub time of the earlier and the later)"
: > "$out/pairs.txt"
for i in $(seq 1 "$repeat"); do
    for w in 1 2; do
        "$st" fetch -C "$out/w$w" --actor "$owner" --key "$keys/daniel" > /dev/null
        tip_w=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
        "$st" branch -C "$out/w$w" --actor "$owner" "p${MEASURE_RESUME:-}$i-$w" "$tip_w" > /dev/null
    done
    begin
    "$st" push -C "$out/w1" --actor "$owner" --key "$keys/daniel" origin "p${MEASURE_RESUME:-}$i-1" > /dev/null &
    first_pid=$!
    "$st" push -C "$out/w2" --actor "$owner" --key "$keys/daniel" origin "p${MEASURE_RESUME:-}$i-2" > /dev/null
    wait "$first_pid"
    end "pair-$i"
    awk -F'\t' '$2 == "POST" && $3 ~ /\/refs$/ {print $1, $1 + $4 * 0 + $6, $7}' \
        "$out/requests/pair-$i.tsv" | sort -g | tr '\n' ' ' >> "$out/pairs.txt"
    echo >> "$out/pairs.txt"
done
say "per pair: start, end of request, hub time of each ref update"
tee -a "$summary" < "$out/pairs.txt"

# 9. The time of a ref update against the length of the record.
"$st" fetch -C "$src" --actor "$owner" --key "$keys/daniel" > /dev/null
main_tip=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
first=$(sed -n 's/.*"record_entry":\([0-9]*\).*/\1/p' "$out/push.json")
begin
for i in $(seq 1 "$growth"); do
    "$st" branch -C "$src" --actor "$owner" "g${MEASURE_RESUME:-}$i" "$main_tip" > /dev/null
    "$st" push -C "$src" --actor "$owner" --key "$keys/daniel" --json origin "g${MEASURE_RESUME:-}$i" \
        | sed -n 's/.*"record_entry":\([0-9]*\).*/\1/p' >> "$out/growth-entries.txt"
    "$st" push -C "$src" --actor "$owner" --key "$keys/daniel" origin --delete "g${MEASURE_RESUME:-}$i" > /dev/null
done
end growth
field growth 7 /refs | awk 'NR % 2 == 1' > "$out/growth-create.txt"
field growth 7 /refs | awk 'NR % 2 == 0' > "$out/growth-delete.txt"
say ""
say "## ref update against the length of the record ($growth pairs, create at the tip of main, then delete)"
say "create, first 20: median $(head -20 "$out/growth-create.txt" | median)s; last 20: median $(tail -20 "$out/growth-create.txt" | median)s"
say "delete, first 20: median $(head -20 "$out/growth-delete.txt" | median)s; last 20: median $(tail -20 "$out/growth-delete.txt" | median)s"
paste "$out/growth-entries.txt" "$out/growth-create.txt" "$out/growth-delete.txt" > "$out/growth.tsv"
say "record entries $(head -1 "$out/growth-entries.txt")..$(tail -1 "$out/growth-entries.txt") (the first push was entry $first); entry, create, delete in $out/growth.tsv"
say ""
say "done; requests in $out/requests/"
