#!/usr/bin/env bash
# Measures the transfer and the ref updates of a hub on a Stemma store (STEMMA-323), written up in
# docs/research/store-measurement.md.
#
# Usage: scripts/measure-transfer.sh SOURCE HUB OUT [WRITERS] [ROUNDS] [REPEAT] [GROWTH]
#
#   SOURCE   a working copy with its `.stemma` in the open mode, whose files match its working-copy
#            commit. It is copied and never changed.
#   HUB      the program `stemma-hub`.
#   OUT      a directory that does not exist yet: keys, the data of the hub, the clones, the logs.
#   WRITERS  the writers that merge at the same time, at least 2 (default 4).
#   ROUNDS   the rounds in which every writer merges one pull request (default 5).
#   REPEAT   the repetitions of each single measurement (default 5).
#   GROWTH   the pairs of ref updates of step 9 (default 200).
#
# MEASURE_RESUME=4 goes on in an OUT whose steps 1 to 3 finished (OUT/src, OUT/clone,
# OUT/want-all and OUT/hub.log exist): the hub starts again on its data, and the steps 4 to 9 run.
# MEASURE_RESUME=7 runs the steps 7 to 9 only. A resumed run keeps the clones of the writers that
# exist, and its branch names carry the value of MEASURE_RESUME and a hyphen (`g7-1`), so that
# they do not meet the branches of the earlier run.
#
# The hub listens on a loopback port behind scripts/http-timing-proxy.py, which writes one line per
# HTTP request (see there). Every client signs in from the loopback address, so the rate of
# requests without a token is raised to 100000 per minute. A push does not sign in again when its
# upload outlives the token, so the lifetime of a token is raised from 300 to 3600 seconds for
# the first push of a large history. The steps:
#
#  1. The copy becomes enforcing: `human daniel` is the owner, the agent `reviewer` (sponsored by
#     daniel) approves the pull requests, and `human ci` writes the runs on a tip. The policy gets
#     the lines `level 0 measure/` and `max-unverified 1000`. The first push sends the whole
#     history, and `human ci` records a passing run on its tip.
#  2. The whole stream is read REPEAT times with curl straight from the hub, without and with
#     zstd; if the zstd program exists, the raw stream is compressed once at the window of the hub
#     (2^27) and once at 2^31.
#  3. A clone.
#  4. Two fetches into the clone, each of a new branch pushed from the copy: one with one commit,
#     then one with ten.
#  5. REPEAT branches with one commit are pushed and deleted again (ref updates without the gate).
#  6. REPEAT pull requests are merged one after the other (ref updates of `main` with the gate).
#  7. WRITERS clones, each with a passing run of `human ci` on its tip, merge one pull request
#     each at the same time, ROUNDS times.
#  8. REPEAT times two writers push a branch at the same moment, so that one ref update waits for
#     the other.
#  9. GROWTH times a branch at the tip of `main` is pushed and deleted, without an upload, so that
#     the time of a ref update can be read against the length of the record of the hub.
#
# Each timed action writes the requests that pass the proxy to OUT/requests/<name>.tsv (step 2
# talks to the hub directly), and the summary goes to OUT/summary.txt. A step that does not see
# the requests it expects stops the run. `STEMMA_BIN` names the program `stemma` (default: the
# release build of this checkout, built first with cargo). Runs on macOS (`stat -f`, `sysctl`,
# `sw_vers`). Needs python3, curl, ssh-keygen and perl, and zstd for the comparison of windows.
set -euo pipefail
shopt -s inherit_errexit

if [ $# -lt 3 ]; then
    sed -n '4,20p' "$0" >&2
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
resume=${MEASURE_RESUME:-}
# The prefix of the branch names of a resumed run, such as `7-`: `g7-1` does not meet the `g71`
# of the earlier run.
run=${resume:+$resume-}
case $resume in
    '' | 4 | 7) ;;
    *) echo "measure-transfer: MEASURE_RESUME is 4 or 7, not \`$resume\`" >&2; exit 2 ;;
esac
[ "$writers" -ge 2 ] || { echo "measure-transfer: WRITERS is at least 2" >&2; exit 2; }
if [ -n "$resume" ]; then
    for need in src clone want-all hub.log; do
        [ -e "$out/$need" ] || { echo "measure-transfer: $out has no $need to resume" >&2; exit 2; }
    done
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
[ -n "$resume" ] || : > "$summary"

say() { echo "$*" | tee -a "$summary"; }
# Stops the run, also from inside a command substitution: the message goes to the summary and
# to the standard error, never to a captured output.
die() {
    echo "FAILED: $*" | tee -a "$summary" >&2
    exit 1
}
now() { perl -MTime::HiRes=time -e 'printf "%.6f", time'; }
since() { perl -e "printf '%.3f', $(now) - $1"; }
free_port() {
    python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'
}
# The proxy writes the line of a request when the next request of its connection begins or the
# connection closes, so this waits until no connection is open; $1 names the action for the error.
settle() {
    local open=missing
    for _ in $(seq 1 100); do
        open=$(cat "$requests.open" 2> /dev/null || echo missing)
        [ "$open" = 0 ] && break
        perl -e 'select undef, undef, undef, 0.05'
    done
    [ "$open" = 0 ] || die "$1: the proxy still holds connections ($open)"
}
# Starts the record of an action: the lines of earlier connections are written first, and the
# proxy appends to an empty file from here on.
begin() { settle "before the next action"; : > "$requests"; }
# Ends the record of the action $1.
end() {
    settle "$1"
    cp "$requests" "$out/requests/$1.tsv"
}
# The field $2 (bytes_up 4, bytes_down 5, wait_s 7, download_s 8, status 9) of the POST requests
# of the action $1 whose path ends in $3, one per line, in the order in which they began.
field() {
    sort -t$'\t' -k1,1g "$out/requests/$1.tsv" \
        | awk -F'\t' -v p="$3" -v f="$2" '$2 == "POST" && $3 ~ p"$" {print $f}'
}
# Like `field`, but only of the requests that the hub answered with success (2xx).
field_ok() {
    sort -t$'\t' -k1,1g "$out/requests/$1.tsv" \
        | awk -F'\t' -v p="$3" -v f="$2" '$2 == "POST" && $3 ~ p"$" && $9 ~ /^2[0-9][0-9]$/ {print $f}'
}
# Stops the run unless the hub answered every POST request of the action $1 whose path ends in
# $2 with success (2xx).
all_ok() {
    local other
    other=$(field "$1" 9 "$2" | grep -v '^2[0-9][0-9]$' | sort | uniq -c | tr -s ' \n' ' ' || true)
    [ -z "$other" ] || die "$1: requests $2 without success: $other"
}
# Like `field`, but stops the run unless the action holds exactly $4 such requests.
fields() {
    local values count
    values=$(field "$1" "$2" "$3")
    count=$(printf '%s' "$values" | grep -c . || true)
    [ "$count" -eq "$4" ] || die "$1: $count requests $3, expected $4"
    printf '%s\n' "$values"
}
# The median and the range of numbers, one per line. Both fail at a line that is no number and
# at no line at all; that stops the run only where the result is assigned to a variable, so every
# caller assigns it before it prints it.
numbers() { awk '$1 !~ /^[0-9]+(\.[0-9]+)?$/ {print "not a number: [" $0 "]" > "/dev/stderr"; exit 1} {print $1}'; }
median() {
    numbers | sort -g | awk '{a[NR]=$1} END {if (NR == 0) exit 1; if (NR % 2) print a[(NR+1)/2]; else printf "%.6f\n", (a[NR/2]+a[NR/2+1])/2}'
}
minmax() { numbers | sort -g | awk 'NR==1{lo=$1} {hi=$1} END {if (NR == 0) exit 1; printf "%s..%s", lo, hi}'; }
# The bytes of the objects of a store, which are the frames of a stream without its first line.
store_bytes() { find "$1" -type f -print0 | xargs -0 stat -f %z | awk '{s+=$1} END {print s+0}'; }
# Reads a fetch request $2 straight from the hub with the content coding $1: status, bytes, time
# to the first byte, total time. Stops the run unless the hub answers 200.
whole() {
    local line
    line=$(curl -s -X POST --data-binary "@$2" -H 'Content-Type: application/vnd.stemma.message' \
        -H "Accept-Encoding: $1" "http://127.0.0.1:$hub_port/tf/measure/fetch" -o /dev/null \
        -w '%{http_code} %{size_download} %{time_starttransfer} %{time_total}')
    [ "${line%% *}" = 200 ] || die "fetch $2 ($1): $line"
    echo "$line"
}

# Clones the repository into OUT/$1, with the result in OUT/$1.json and the errors in OUT/$1.err.
# A clone whose fetch did not finish leaves its directory, and a fetch in it goes on, as the
# command advises; `attempts` counts the calls, at most four.
clone_into() {
    attempts=1
    if ! (cd "$out" && "$st" clone --actor "$owner" --sign-in --key "$keys/daniel" --json \
        "$address" "$1" > "$out/$1.json" 2> "$out/$1.err"); then
        [ -d "$out/$1/.stemma" ] || die "clone $1: $(cat "$out/$1.err")"
        until "$st" fetch -C "$out/$1" --actor "$owner" --key "$keys/daniel" --json \
            > "$out/$1.json" 2>> "$out/$1.err"; do
            attempts=$((attempts + 1))
            [ "$attempts" -lt 4 ] || die "clone $1: $(cat "$out/$1.err")"
            sleep 5
        done
        attempts=$((attempts + 1))
    fi
}

cleanup() {
    local pids
    pids=$(jobs -p)
    [ -z "$pids" ] || kill $pids 2> /dev/null || true
    for pid in ${proxy_pid:-} ${hub_pid:-}; do
        kill "$pid" 2> /dev/null || true
        wait "$pid" 2> /dev/null || true
    done
}
trap cleanup EXIT
trap 'echo "FAILED at line $LINENO" | tee -a "$summary" >&2' ERR

say "# measure-transfer $(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "machine: $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) cores, macOS $(sw_vers -productVersion)"
say "stemma: $("$st" --version); hub: $("$hub_bin" --version 2>&1 | head -1)"
say "source: $source_dir; writers $writers, rounds $rounds, repeat $repeat, growth $growth"

# Starts the hub on a free port behind the proxy on the port `proxy_port`, and sets `hub_port`,
# `base` and `address`. Each of the two logs gets one more line `listening`.
start_hub() {
    local hub_before proxy_before
    hub_before=$(grep -c listening "$out/hub.log" 2> /dev/null || true)
    proxy_before=$(grep -c listening "$out/proxy.log" 2> /dev/null || true)
    hub_port=$(free_port)
    base="http://127.0.0.1:$proxy_port"
    "$hub_bin" serve --data-dir "$out/data" --public-address "$base" --hub-key "$keys/hub" \
        --listen "127.0.0.1:$hub_port" --anonymous-rate 100000 --token-lifetime 3600 \
        >> "$out/hub.log" 2>&1 &
    hub_pid=$!
    python3 -I "$root/scripts/http-timing-proxy.py" "$proxy_port" "$hub_port" "$requests" \
        >> "$out/proxy.log" 2>&1 &
    proxy_pid=$!
    for _ in $(seq 1 100); do
        [ "$(grep -c listening "$out/hub.log" || true)" -gt "${hub_before:-0}" ] \
            && [ "$(grep -c listening "$out/proxy.log" || true)" -gt "${proxy_before:-0}" ] && break
        perl -e 'select undef, undef, undef, 0.1'
    done
    kill -0 "$hub_pid" 2> /dev/null && kill -0 "$proxy_pid" 2> /dev/null \
        && [ "$(grep -c listening "$out/hub.log" || true)" -gt "${hub_before:-0}" ] \
        && [ "$(grep -c listening "$out/proxy.log" || true)" -gt "${proxy_before:-0}" ] \
        || die "the hub or the proxy did not start: $(tail -3 "$out/hub.log" "$out/proxy.log")"
    address="$base/tf/measure"
}
src=$out/src

if [ -n "$resume" ]; then
    # The steps 1 to 3 ran before: the hub starts again on its data, behind a proxy on the port
    # of its public address.
    proxy_port=$(sed -n 's|^address http://127.0.0.1:\([0-9]*\)/.*|\1|p' "$src/.stemma/remotes/origin")
    [[ $proxy_port =~ ^[0-9]+$ ]] || die "no address of the remote origin in $src"
    start_hub
    tip=$(sed -n 's/^want //p' "$out/want-all")
    say ""
    say "# resumed at step $resume $(date -u +%Y-%m-%dT%H:%M:%SZ)"
else

# 1. The hub, the proxy, and the first push.
for name in daniel reviewer ci hub; do
    ssh-keygen -q -t ed25519 -N '' -C "$name" -f "$keys/$name"
done
"$hub_bin" create-repository --data-dir "$out/data" tf/measure --public \
    --creator "$keys/daniel.pub" > /dev/null
proxy_port=$(free_port)
start_hub

cp -Rp "$source_dir" "$src"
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
all_ok push /objects
pieces=$(field push 4 /objects | grep -c .)
upload_bytes=$(field push 4 /objects | awk '{s+=$1} END {print s}')
upload_hub=$(field push 7 /objects | awk '{s+=$1} END {printf "%.3f", s}')
push_ref=$(fields push 7 /refs 1)
say ""
say "## first push"
say "result: $(cat "$out/push.json")"
say "total ${push_s}s; upload: $pieces pieces, wire $upload_bytes B, hub ${upload_hub}s in all; ref update: hub ${push_ref}s"

# 2. The whole stream, straight from the hub.
tip=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
printf 'stemma-protocol 1\nwant %s\n' "$tip" > "$out/want-all"
say ""
say "## whole stream from the hub (curl, $repeat runs; status bytes first-byte total)"
hub_objects=$(echo "$out"/data/repositories/*/repository/objects)
[ -d "$hub_objects" ] || die "no store of the hub at $hub_objects"
say "store of the hub: $(find "$hub_objects" -type f | wc -l | tr -d ' ') objects, $(store_bytes "$hub_objects") B"
for enc in identity zstd; do
    : > "$out/whole-$enc.txt"
    for _ in $(seq 1 "$repeat"); do whole "$enc" "$out/want-all" >> "$out/whole-$enc.txt"; done
    [ "$(cut -d' ' -f2 "$out/whole-$enc.txt" | sort -u | wc -l)" -eq 1 ] \
        || die "the stream ($enc) had different sizes"
    total=$(cut -d' ' -f4 "$out/whole-$enc.txt" | median)
    range=$(cut -d' ' -f4 "$out/whole-$enc.txt" | minmax)
    say "$enc: bytes $(awk 'NR==1{print $2}' "$out/whole-$enc.txt"), total median ${total}s, range ${range}s"
done
# The same stream compressed by the zstd program with the window of the hub and with the largest
# window, single-threaded: what a longer window would gain (the first trigger of ADR-023).
if command -v zstd > /dev/null; then
    curl -fsS -X POST --data-binary "@$out/want-all" \
        -H 'Content-Type: application/vnd.stemma.message' \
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
fetch_line=$(field_ok clone 5 /fetch | tail -1)
[ -n "$fetch_line" ] || die "clone: no fetch with success"
fetch_first=$(field_ok clone 7 /fetch | tail -1)
fetch_stream=$(field_ok clone 8 /fetch | tail -1)
say ""
say "## clone"
say "total ${clone_s}s in $attempts calls; last fetch: wire $fetch_line B, hub first byte ${fetch_first}s, stream ${fetch_stream}s"
[ "$attempts" -eq 1 ] || say "errors of the calls: $(tr '\n' ' ' < "$out/clone.err")"
say "result: $(cat "$out/clone.json")"
fi

if [ "${resume:-0}" -lt 7 ]; then

# 4. Two fetches, each of a new branch pushed from the copy: one commit, then ten.
fetch_of() {
    local name=$1 count=$2 s new raw zstd_bytes wire first_byte
    (
        cd "$src"
        "$st" switch --actor "$owner" -c "$name" remotes/origin/heads/main > /dev/null
        for i in $(seq 1 "$count"); do
            echo "$name $i" >> "measure/$name.txt"
            if [ "$i" -eq 1 ]; then "$st" track --actor "$owner" "measure/$name.txt" > /dev/null; fi
            "$st" commit --actor "$owner" -m "$name $i" > /dev/null
        done
        "$st" push --actor "$owner" --key "$keys/daniel" origin "$name" > /dev/null
    )
    begin
    t=$(now)
    "$st" fetch -C "$out/clone" --actor "$owner" --key "$keys/daniel" --json > "$out/fetch-$name.json"
    s=$(since "$t")
    end "fetch-$name"
    new=$(cat "$out"/data/repositories/*/repository/refs/heads/"$name")
    printf 'stemma-protocol 1\nwant %s\nhave %s\n' "$new" "$tip" > "$out/want-$name"
    raw=$(whole identity "$out/want-$name" | cut -d' ' -f2)
    zstd_bytes=$(whole zstd "$out/want-$name" | cut -d' ' -f2)
    all_ok "fetch-$name" /fetch
    wire=$(fields "fetch-$name" 5 /fetch 1)
    first_byte=$(fields "fetch-$name" 7 /fetch 1)
    say "$name ($count commits): total ${s}s; fetch wire $wire B, hub first byte ${first_byte}s; raw $raw B; zstd $zstd_bytes B; $(tr -d '\n' < "$out/fetch-$name.json" | sed 's/"references".*//')"
}
say ""
say "## fetch"
fetch_of "fetch${run}1" 1
fetch_of "fetch${run}10" 10

# 5. Branches with one commit, pushed and deleted.
begin
for i in $(seq 1 "$repeat"); do
    (
        cd "$src"
        name="r$run$i"
        "$st" switch --actor "$owner" -c "$name" remotes/origin/heads/main > /dev/null
        echo "$name" > "measure/$name.txt"
        "$st" track --actor "$owner" "measure/$name.txt" > /dev/null
        "$st" commit --actor "$owner" -m "$name" > /dev/null
        "$st" push --actor "$owner" --key "$keys/daniel" origin "$name" > /dev/null
        "$st" push --actor "$owner" --key "$keys/daniel" origin --delete "$name" > /dev/null
    )
done
end branches
all_ok branches /refs
all_ok branches /objects
fields branches 7 /refs $((2 * repeat)) | awk 'NR % 2 == 1' > "$out/branch-create.txt"
fields branches 7 /refs $((2 * repeat)) | awk 'NR % 2 == 0' > "$out/branch-delete.txt"
fields branches 7 /objects "$repeat" > "$out/branch-upload.txt"
say ""
say "## ref updates of a branch (hub time from the last byte of the request to the answer)"
create_median=$(median < "$out/branch-create.txt")
create_range=$(minmax < "$out/branch-create.txt")
delete_median=$(median < "$out/branch-delete.txt")
delete_range=$(minmax < "$out/branch-delete.txt")
upload_median=$(median < "$out/branch-upload.txt")
say "create with one new commit: median ${create_median}s, range ${create_range}s"
say "delete: median ${delete_median}s, range ${delete_range}s"
say "upload of one commit: median ${upload_median}s"

fi

# Prepares the pull request of branch $2 in the clone $1 and prints its number: one commit, the
# lease and the push of the branch, the opening, a passing check, and the approval of the agent.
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
        local opened number
        opened=$("$st" pr open --actor "$owner" --key "$keys/daniel" --remote origin "$name")
        number=$(printf '%s\n' "$opened" | sed -n 's/^Opened pull request \([0-9]*\) .*/\1/p')
        [[ $number =~ ^[0-9]+$ ]] || die "prepare $name: no number in: $opened"
        "$st" check record --actor "$owner" --key "$keys/daniel" --remote origin --result pass \
            --base remotes/origin/heads/main "$name" > /dev/null
        "$st" pr approve --actor "$agent" --key "$keys/reviewer" "$number" > /dev/null
        echo "$number"
    )
}

if [ "${resume:-0}" -lt 7 ]; then

# 6. Merges one after the other.
: > "$out/merge-single.txt"
for i in $(seq 1 "$repeat"); do
    number=$(prepare "$src" "m$run$i")
    begin
    t=$(now)
    "$st" pr merge -C "$src" --actor "$owner" --key "$keys/daniel" "$number" > "$out/merge-m$i.txt"
    s=$(since "$t")
    end "merge-m$i"
    all_ok "merge-m$i" /refs
    ref=$(fields "merge-m$i" 7 /refs 1)
    echo "$ref $s" >> "$out/merge-single.txt"
done
ref_median=$(cut -d' ' -f1 "$out/merge-single.txt" | median)
ref_range=$(cut -d' ' -f1 "$out/merge-single.txt" | minmax)
merge_median=$(cut -d' ' -f2 "$out/merge-single.txt" | median)
say ""
say "## merges of one writer (ref update of main with the gate)"
say "ref update of main: median ${ref_median}s, range ${ref_range}s"
say "whole pr merge: median ${merge_median}s"

fi

# 7. Writers that merge at the same time. Each clone records, as `human ci`, a passing run on its
# tip of `main`: a run on a tip that another clone submitted does not arrive with a fetch
# (ADR-025, open items), and without its own run a clone counts a long history of `main` beyond
# `max-unverified`.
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
        n=$(prepare "$out/w$w" "c$run$r-$w")
        numbers+=("$n")
    done
    begin
    pids=()
    for w in $(seq 1 "$writers"); do
        (
            t=$(now)
            code=0
            "$st" pr merge -C "$out/w$w" --actor "$owner" --key "$keys/daniel" \
                "${numbers[$((w - 1))]}" > "$out/many-$r-$w.txt" 2>&1 || code=$?
            # The command names the attempt only when it needed more than one.
            if [ "$code" -ne 0 ]; then
                attempts=-
            elif grep -q '^Merged pull request' "$out/many-$r-$w.txt"; then
                attempts=$(sed -n 's/.*landed in attempt \([0-9]*\).*/\1/p' "$out/many-$r-$w.txt")
                attempts=${attempts:-1}
            else
                attempts=?
            fi
            echo "$r $w $code $attempts $(since "$t")" >> "$out/merge-many.txt"
        ) &
        pids+=($!)
    done
    for pid in "${pids[@]}"; do wait "$pid"; done
    end "many-$r"
done
say "per merge: round writer exit attempts seconds"
sort -k1,1n -k2,2n "$out/merge-many.txt" | tee -a "$summary"
landed=$(awk '$3 == 0 && $4 ~ /^[0-9]+$/' "$out/merge-many.txt" | wc -l | tr -d ' ')
spread=$(awk '$3 == 0 {print $4}' "$out/merge-many.txt" | sort -n | uniq -c | awk '{printf "%s x%s  ", $2, $1}')
say "landed: $landed of $((writers * rounds)); attempts of the landed: $spread"
# The hub time of the ref updates that moved `main`: one per landed merge. The rejected ones
# (Stale) are counted by status only, since they leave the turn early.
for r in $(seq 1 "$rounds"); do field_ok "many-$r" 7 /refs; done > "$out/many-refs.txt"
for r in $(seq 1 "$rounds"); do field "many-$r" 9 /refs; done | sort | uniq -c > "$out/many-status.txt"
moved=$(grep -c . "$out/many-refs.txt" || true)
[ "$moved" -eq "$landed" ] || die "many: $moved ref updates succeeded, but $landed merges landed"
many_median=$(median < "$out/many-refs.txt")
many_range=$(minmax < "$out/many-refs.txt")
say "ref updates of main under contention by status: $(tr -s ' \n' ' ' < "$out/many-status.txt"); hub time of the $moved that succeeded: median ${many_median}s, range ${many_range}s"

# 8. Two writers push a branch at the same moment, without an upload: the later of the two ref
# updates waits for the turn of the earlier one.
: > "$out/pairs.txt"
for i in $(seq 1 "$repeat"); do
    for w in 1 2; do
        "$st" fetch -C "$out/w$w" --actor "$owner" --key "$keys/daniel" > /dev/null
        tip_w=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
        "$st" branch -C "$out/w$w" --actor "$owner" "p$run$i-$w" "$tip_w" > /dev/null
    done
    begin
    "$st" push -C "$out/w1" --actor "$owner" --key "$keys/daniel" origin "p$run$i-1" > /dev/null &
    first_pid=$!
    code=0
    "$st" push -C "$out/w2" --actor "$owner" --key "$keys/daniel" origin "p$run$i-2" > /dev/null \
        || code=$?
    wait "$first_pid"
    [ "$code" -eq 0 ] || die "pair $i: the second push ended with $code"
    end "pair-$i"
    all_ok "pair-$i" /refs
    fields "pair-$i" 7 /refs 2 > /dev/null
    # The start of each ref update, the end of its request (start plus upload_s), its hub time.
    sort -t$'\t' -k1,1g "$out/requests/pair-$i.tsv" \
        | awk -F'\t' '$2 == "POST" && $3 ~ /\/refs$/ {printf "%s %.6f %s ", $1, $1 + $6, $7}' \
        >> "$out/pairs.txt"
    echo >> "$out/pairs.txt"
done
say ""
say "## two ref updates at the same moment ($repeat pairs)"
say "per pair: start, end of request, hub time of each ref update"
tee -a "$summary" < "$out/pairs.txt"

# 9. The time of a ref update against the length of the record.
"$st" fetch -C "$src" --actor "$owner" --key "$keys/daniel" > /dev/null
main_tip=$(cat "$out"/data/repositories/*/repository/refs/heads/main)
first=$(sed -n 's/.*"record_entry":\([0-9]*\).*/\1/p' "$out/push.json")
: > "$out/growth-entries.txt"
begin
for i in $(seq 1 "$growth"); do
    "$st" branch -C "$src" --actor "$owner" "g$run$i" "$main_tip" > /dev/null
    entry=$("$st" push -C "$src" --actor "$owner" --key "$keys/daniel" --json origin "g$run$i" \
        | sed -n 's/.*"record_entry":\([0-9]*\).*/\1/p')
    [ -n "$entry" ] || die "g$run$i: the push named no record entry"
    echo "$entry" >> "$out/growth-entries.txt"
    "$st" push -C "$src" --actor "$owner" --key "$keys/daniel" origin --delete "g$run$i" > /dev/null
done
end growth
all_ok growth /refs
fields growth 7 /refs $((2 * growth)) | awk 'NR % 2 == 1' > "$out/growth-create.txt"
fields growth 7 /refs $((2 * growth)) | awk 'NR % 2 == 0' > "$out/growth-delete.txt"
paste "$out/growth-entries.txt" "$out/growth-create.txt" "$out/growth-delete.txt" > "$out/growth.tsv"
say ""
say "## ref update against the length of the record ($growth pairs, create at the tip of main, then delete)"
create_first=$(head -20 "$out/growth-create.txt" | median)
create_last=$(tail -20 "$out/growth-create.txt" | median)
delete_first=$(head -20 "$out/growth-delete.txt" | median)
delete_last=$(tail -20 "$out/growth-delete.txt" | median)
say "create, first 20: median ${create_first}s; last 20: median ${create_last}s"
say "delete, first 20: median ${delete_first}s; last 20: median ${delete_last}s"
say "record entries $(head -1 "$out/growth-entries.txt")..$(tail -1 "$out/growth-entries.txt") (the first push was entry ${first:-unknown}); entry, create, delete in $out/growth.tsv"
say ""
say "done; requests in $out/requests/"
