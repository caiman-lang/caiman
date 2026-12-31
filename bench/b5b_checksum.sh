#!/usr/bin/env bash
# Lane 012: loadgen2 verify and fetch checksums of one Caiman broker binary on a fresh data dir (tmpfs or disk);
# compares with the values recorded for the naive Rust reference (PROFILE_B5a): verify 7526c3f77b6a8d00, fetch dfac8ee41581ff3e.
# b5b_checksum.sh BIN [tmpfs|disk] [K=V ...broker env]
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"; REPO="$(cd "$HERE/.." && pwd -P)"
BIN="$1"; ROOT="${2:-tmpfs}"; shift; shift 2>/dev/null
LG="$HERE/loadgen2/target/release/loadgen2"; fail=0
for mode in verify fetch; do
  if [ "$ROOT" = tmpfs ]; then d=$(mktemp -d /dev/shm/b5bck.XXXXXX); else d=$(mktemp -d "$REPO/scratch/b5bck.XXXXXX"); fi
  port=$((20000 + RANDOM % 10000))
  env "$@" CAIMAN_BROKER_BIN="$BIN" "$REPO/broker/caiman-broker" --data-dir "$d" --port "$port" --policy none >"$d/out" 2>"$d/err" &
  pid=$!
  for i in $(seq 1 100); do grep -q READY "$d/out" 2>/dev/null && break; sleep 0.1; done
  if [ "$mode" = verify ]; then args="--verify 200 --records 100 --size 100"; want=7526c3f77b6a8d00; else args="--mode fetch --conns 4 --requests 400 --warmup 20 --sample-every 1 --fetch-batches 100 --seed 7"; want=dfac8ee41581ff3e; fi
  out=$(timeout 120 "$LG" --port "$port" $args 2>&1)
  got=$(echo "$out" | grep -o '"fetch_checksum":"[0-9a-f]*"\|checksum[^,}]*' | head -1)
  if echo "$out" | grep -q "$want"; then echo "PASS $mode $ROOT ($want)"; else echo "FAIL $mode $ROOT want $want got: $got"; echo "$out" | tail -3; fail=1; fi
  kill -TERM "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; rm -rf "$d"
done
exit $fail
