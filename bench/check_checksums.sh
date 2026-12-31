#!/usr/bin/env bash
# Lane 003 C2: loadgen2 verify and fetch checksums for the three brokers (naive Rust reference, tuned Rust twin,
# Caiman), each on a fresh data dir with policy none. Prints one line per broker and mode and PASS/FAIL (equal).
# Build first: broker/build.sh, cargo build --release in kafka-subset, bench/tuned-rust, bench/loadgen2.
# Start-up (lane 193, B-046): the port is random in 20000..29999; a broker that does not print READY in 10 s or exits (for
# example "address in use") is killed and started again on a new random port, at most 3 attempts per broker and mode, each
# retry reported. Port 0 is not usable: the three brokers print the port they were given in READY, not the bound one.
# CS_SEED_PORT=<p> forces the first attempt of the first start only (for the seeded-collision test, bench/test_check_checksums_retry.sh).
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
LG="$HERE/loadgen2/target/release/loadgen2"
ROOT="$REPO/scratch/cs"
declare -A BIN=( [naive]="$REPO/kafka-subset/target/release/kafka-subset" [tuned]="$HERE/tuned-rust/target/release/tuned-kafka-subset" [caiman]="$REPO/broker/caiman-broker" )
fail=0
pid=""
port=""
retries=0
# start_broker <binary> <data dir> <label>: sets $pid and $port; returns 1 after 3 failed attempts.
start_broker() {
  local bin="$1" d="$2" label="$3" attempt i
  for attempt in 1 2 3; do
    if [ -n "${CS_SEED_PORT:-}" ]; then port="$CS_SEED_PORT"; unset CS_SEED_PORT; else port=$(( 20000 + RANDOM % 10000 )); fi
    "$bin" --data-dir "$d" --port "$port" --policy none >"$d/out" 2>"$d/err" &
    pid=$!
    for i in $(seq 1 100); do   # bounded start-up wait, not a poll of work; ends early when the broker exits
      grep -q READY "$d/out" 2>/dev/null && return 0
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.1
    done
    echo "retry: $label start attempt $attempt on port $port gave no READY ($(head -c 120 "$d/err" | tr '\n' ' '))"
    retries=$(( retries + 1 ))
    kill -KILL "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; pid=""
    rm -rf "$d"; mkdir -p "$d"
  done
  return 1
}
cleanup() { [ -n "$pid" ] && kill -KILL "$pid" 2>/dev/null; }
trap cleanup EXIT
for mode in verify fetch; do
  for b in naive tuned caiman; do
    d="$ROOT/$b-$mode"; rm -rf "$d"; mkdir -p "$d"
    if ! start_broker "${BIN[$b]}" "$d" "$mode $b"; then echo "FAIL $mode $b: no start after 3 attempts"; fail=1; : > "$ROOT/$b-$mode.sum"; continue; fi
    if [ "$mode" = verify ]; then args="--verify 200 --records 100 --size 100"; else args="--mode fetch --conns 4 --requests 400 --warmup 20 --sample-every 1 --fetch-batches 100 --seed 7"; fi
    out=$(timeout 120 "$LG" --port "$port" $args 2>&1); rc=$?
    echo "$out" | grep -i "checksum\|mismatch\|error\|ok" | sed "s/^/$mode $b: /" | head -4
    echo "$mode $b: exit $rc"
    kill -TERM "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; pid=""
    echo "$out" | grep -io "checksum[^,}]*" | head -1 > "$ROOT/$b-$mode.sum"
  done
  for b in tuned caiman; do
    if cmp -s "$ROOT/naive-$mode.sum" "$ROOT/$b-$mode.sum" && [ -s "$ROOT/naive-$mode.sum" ]; then echo "PASS $mode checksum $b == naive"; else echo "FAIL $mode checksum $b != naive"; fail=1; fi
  done
done
echo "start-up retries: $retries"
rm -rf "$ROOT"
exit $fail
