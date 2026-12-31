#!/usr/bin/env bash
# Local leak check (not a benchmark, no performance claims): starts the Caiman broker with policy none and
# CAIMAN_STATS=1, sends N Produce requests with bench/loadgen (one connection), stops the broker with SIGTERM
# and prints the stats line. Run with N = 500 and N = 2000 (or pass N as the first argument): the live block
# count must not grow in proportion to N. Data goes under scratch/leak-check/ (git-ignored). Every process
# started here is killed on exit.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
BROKER="$REPO/broker"
WRAP="$BROKER/caiman-broker"
LOADGEN="$HERE/loadgen/target/release/loadgen"
ROOT="$REPO/scratch/leak-check"
N_LIST="${*:-500 2000}"
pid=""
drain_pid=""

cleanup() {
    [ -n "$pid" ] && kill -KILL "$pid" 2>/dev/null
    [ -n "$drain_pid" ] && kill "$drain_pid" 2>/dev/null
    true
}
trap cleanup EXIT

"$BROKER/build.sh" >/dev/null || { echo "FAIL build"; exit 1; }
cargo build --release --quiet --manifest-path "$HERE/loadgen/Cargo.toml" || { echo "FAIL loadgen build"; exit 1; }
mkdir -p "$ROOT"

for n in $N_LIST; do
    dir="$ROOT/run-$n"
    rm -rf "$dir"
    mkdir -p "$dir/data"
    port=$((20000 + RANDOM % 10000))
    fifo="$dir/stdout.fifo"
    rm -f "$fifo"
    mkfifo "$fifo"
    # The READY line is read with a blocking read and a timeout (no polling).
    CAIMAN_STATS=1 "$WRAP" --data-dir "$dir/data" --port "$port" --policy none >"$fifo" 2>"$dir/stderr.txt" &
    pid=$!
    if ! read -r -t 20 ready <"$fifo"; then echo "FAIL no READY for n=$n"; exit 1; fi
    cat "$fifo" >/dev/null &
    drain_pid=$!
    case "$ready" in READY*) ;; *) echo "FAIL unexpected first line: $ready"; exit 1 ;; esac

    "$LOADGEN" --port "$port" --conns 1 --requests "$n" --warmup 0 --records 100 --size 100 >"$dir/loadgen.json" 2>"$dir/loadgen.err"
    lg_rc=$?

    kill -TERM "$pid"
    wait "$pid" 2>/dev/null
    b_rc=$?
    pid=""
    kill "$drain_pid" 2>/dev/null
    wait "$drain_pid" 2>/dev/null
    drain_pid=""

    stats="$(grep '^stats:' "$dir/stderr.txt" | tail -n 1)"
    echo "requests=$n loadgen_rc=$lg_rc broker_rc=$b_rc"
    echo "  $stats"
    if [ $lg_rc -ne 0 ] || [ $b_rc -ne 0 ] || [ -z "$stats" ]; then echo "  FAIL run n=$n"; exit 1; fi
done
exit 0
