#!/usr/bin/env bash
# Lane 003: syscalls per request by strace -c (cross-check of the CAIMAN_STATS counters, within 5 percent).
# strace_run.sh <broker-wrapper> produce|fetch <requests>   (64 connections; baseline 64 requests subtracted)
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
BIN="$1"; MODE="$2"; N="$3"
LG="$HERE/loadgen2/target/release/loadgen2"
run() { # requests warmup -> prints "name count" lines
  local d; d=$(mktemp -d "$REPO/scratch/st.XXXXXX"); local port=$((20000 + RANDOM % 10000))
  CAIMAN_TRACE=off strace -f -c -o "$d/st.txt" "$BIN" --data-dir "$d/data" --port "$port" --policy none >"$d/out" 2>"$d/err" &
  local spid=$!
  for i in $(seq 1 100); do grep -q READY "$d/out" && break; sleep 0.1; done
  if [ "$MODE" = produce ]; then a="--conns 64 --pipeline 1 --requests $1 --warmup $2 --records 100 --size 100"; else a="--mode fetch --fetch-batches 100 --fetch-max-bytes 1048576 --conns 64 --pipeline 1 --requests $1 --warmup $2 --seed 1"; fi
  taskset -c 6 "$LG" --port "$port" $a >/dev/null 2>&1
  pkill -TERM -P "$spid" 2>/dev/null; wait "$spid" 2>/dev/null
  awk '$NF ~ /^[a-z_0-9]+$/ && $NF != "total" && $4 ~ /^[0-9]+$/ {print $NF, $4}' "$d/st.txt"
  rm -rf "$d"
}
run $N 64 | sort > "$REPO/scratch/st_main.txt"; run 64 0 | sort > "$REPO/scratch/st_base.txt"
join <(cat "$REPO/scratch/st_main.txt") <(cat "$REPO/scratch/st_base.txt") | awk -v n=$((N+64-64)) '{d=($2-$3)/n; if (d>0.005||d<-0.005) printf "%s %.3f\n", $1, d; t+=d} END {printf "TOTAL %.3f\n", t}'
