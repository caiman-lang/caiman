#!/usr/bin/env bash
# Kill trials for examples/apps/stream_recover (lane 347, check C3; tick lines added in B-1980). Builds the C binary the way
# broker/build.sh does, runs one uninterrupted reference over a generated input of 200,000 events with periodic tick lines
# and a silence jump bridged by a tick (snapshot every 5,000 lines), then 100 trials: each starts the program, kills it with
# `kill -9` (one to three times per trial) at a seeded moment, reruns it to completion, and compares the result with the
# reference: the sink file byte for byte, no repeated sink key, the final `state crc32c`, the record count, and exit code 0 of
# the last run. A kill is also classified by the last progress line the killed process printed.
# The moment of a kill is: after the K-th progress line of the process (K drawn from the seed, 3 draws in 8 aimed at rare phases; read through a blocking pipe read,
# not a timer, so a loaded host cannot move it past the end of the run) plus a seeded extra delay of 0 to 9 ms (a snapshot or the compute between two snapshots lasts a few ms to a few tens of ms).
# Usage: bash examples/apps/stream_recover/kill_trials.sh [TRIALS] [EVENTS]      (defaults 100 and 200000; the seed is 347)
# Everything is written under scratch/stream_recover_kt/ (git-ignored) and removed at the end when all trials pass.
set -u -o pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../../.." && pwd -P)"
PROTO="${PROTO:-${CARGO_TARGET_DIR:-$REPO/prototype/target}/release/caiman-proto}"
TRIALS="${1:-100}"
EVENTS="${2:-200000}"
SEED=347
SNAP_EVERY=5000
CHUNK=65536
W="$REPO/scratch/stream_recover_kt"
. "$REPO/tools/cflags.sh"
rm -rf "$W"; mkdir -p "$W"

file_size() {
  wc -c < "$1" | tr -d ' '
}

cpu_count() {
  nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 1
}

now_sec() {
  python3 -c 'import time; print(time.time())'
}

run_final() {
  if command -v timeout >/dev/null 2>&1; then
    timeout 300 "$@"
  else
    python3 -c 'import subprocess, sys; sys.exit(subprocess.run(sys.argv[1:], timeout=300).returncode)' "$@"
  fi
}

echo "== provenance"
echo "compiler commit: $(git -C "$REPO" rev-parse --short HEAD) (binary $PROTO, built from this tree's prototype/src)"
echo "flags: C via cc $CAIMAN_CFLAGS -Wall -lm"
echo "cc: $(cc --version | head -1)"
echo "host: $(uname -srm), $(cpu_count) cpus, $(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "seed: $SEED, trials: $TRIALS, events: $EVENTS, snapshot every $SNAP_EVERY events"

echo "== build"
"$PROTO" --emit-c "$HERE/main.cm" -o "$W/main.c" || { echo "emit-c failed"; exit 1; }
cc $CAIMAN_CFLAGS -Wall -o "$W/bin" "$W/main.c" -lm 2> "$W/cc.log" || { cat "$W/cc.log"; echo "cc failed"; exit 1; }
BIN="$W/bin"

python3 "$REPO/prototype/tests/stream_346/gen_events.py" "$W/raw.txt" --seed "$SEED" --n "$EVENTS" --churn 0.01 || { echo "generator failed"; exit 1; }
python3 - "$W/raw.txt" "$W/input.txt" <<'PY' || { echo "tick injection failed"; exit 1; }
import sys
raw_path, out_path = sys.argv[1], sys.argv[2]
lines = open(raw_path, "rb").read().splitlines()
silence_at = len(lines) // 2
tick_every = max(1, min(250, max(1, len(lines) // 20)))
shift = 0
cur_ts = 1_000_000
out = bytearray()
for i, raw in enumerate(lines):
    if i == silence_at and i > 0:
        shift = 7_200_000
        cur_ts += shift
        out.extend(f"t,{cur_ts}\n".encode("ascii"))
    parts = raw.split(b",")
    wrote = False
    if len(parts) == 3 and all(p.isdigit() and 1 <= len(p) <= 18 for p in parts):
        k, ts, amt = int(parts[0]), int(parts[1]), int(parts[2])
        if k <= (1 << 62) and ts < (1 << 42) - 7_200_000 and amt <= (1 << 40):
            ts2 = ts + shift
            if cur_ts < ts2 <= cur_ts + 3_600_000:
                cur_ts = ts2
            out.extend(f"{k},{ts2},{amt}\n".encode("ascii"))
            wrote = True
    if not wrote:
        out.extend(raw + b"\n")
    if (i + 1) % tick_every == 0:
        out.extend(f"t,{cur_ts}\n".encode("ascii"))
open(out_path, "wb").write(out)
PY
TICK_COUNT=$(grep -c '^t,' "$W/input.txt" || true)
[ "$TICK_COUNT" -gt 0 ] || { echo "no tick lines generated"; exit 1; }
echo "input: $(wc -l < "$W/input.txt" | tr -d ' ') lines ($TICK_COUNT ticks), $(file_size "$W/input.txt") bytes"

# last line of a log that starts with a progress label, as a phase name
phase_of() {
  local last
  last="$(grep -E '^(recover begin|recovered resume=|snap begin|snap done|final begin|final done|done)' "$1" | tail -1)"
  case "$last" in
    "") echo "0 before recovery" ;;
    "recover begin"*) echo "1 during recovery" ;;
    "recovered resume="*) echo "2 running before the first snapshot of the run" ;;
    "snap done"*) echo "3 between snapshots" ;;
    "snap begin"*) echo "4 during a snapshot" ;;
    "final begin"*) echo "5 during the final snapshot" ;;
    "final done"*|"done"*) echo "6 at the end" ;;
  esac
}

echo "== reference (never killed)"
mkdir -p "$W/ref"
T0=$(now_sec)
"$BIN" run "$W/input.txt" "$W/ref" 0 "$SNAP_EVERY" "$CHUNK" > "$W/ref.out" 2>&1
RC=$?
T1=$(now_sec)
REFT=$(python3 -c "print(round($T1 - $T0, 3))")
echo "reference exit $RC in ${REFT}s"
[ "$RC" -eq 0 ] || { tail -5 "$W/ref.out"; echo "reference failed"; exit 1; }
REF_CRC="$(grep '^state crc32c=' "$W/ref.out")"
REF_REC="$(grep '^records ' "$W/ref.out")"
REF_SINK="$W/ref/sink.log"
echo "reference: $REF_REC, $REF_CRC, sink $(file_size "$REF_SINK") bytes"

# dup.py: exit 0 when no (partition, offset, digest) key repeats and every record is a good 80-byte frame
cat > "$W/dup.py" <<'PY'
import struct, sys, zlib
b = open(sys.argv[1], "rb").read()
if len(b) % 80: sys.exit(2)
seen = set()
for i in range(0, len(b), 80):
    size, crc = struct.unpack(">II", b[i:i+8])
    body = b[i+8:i+80]
    if size != 72 or len(body) != 72: sys.exit(3)
    s = struct.unpack(">9q", body)
    k = (s[1], s[2], s[3])
    if k in seen: sys.exit(4)
    seen.add(k)
PY

PROG='^(recover begin|recovered resume=|snap begin|snap done|final begin|final done|done)'
TOTAL=$(grep -cE "$PROG" "$W/ref.out")
echo "progress lines in a full run: $TOTAL"

# run_killed DIR OUTFILE K EXTRA_MS: starts the program with its output on a FIFO, reads it line by line (a blocking read), and
# sends SIGKILL EXTRA_MS after the K-th progress line. Prints "killed" or "finished" (the program ended first).
run_killed() {
  local dir="$1" out="$2" k="$3" extra="$4" n=0 fired=0 line pid landed=finished
  rm -f "$dir/fifo"; mkfifo "$dir/fifo"
  : > "$out"
  "$BIN" run "$W/input.txt" "$dir" 0 "$SNAP_EVERY" "$CHUNK" > "$dir/fifo" 2>&1 &
  pid=$!
  while IFS= read -r line; do
    printf '%s\n' "$line" >> "$out"
    if [ "$fired" -eq 0 ] && [[ "$line" =~ $PROG ]]; then
      n=$((n + 1))
      if [ "$n" -ge "$k" ]; then
        fired=1
        sleep "$(printf '0.%03d' "$extra")"
        if kill -9 "$pid" 2>/dev/null; then landed=killed; fi
      fi
    fi
  done < "$dir/fifo"
  wait "$pid" 2>/dev/null
  rm -f "$dir/fifo"
  echo "$landed"
}

echo "== $TRIALS trials (bash RANDOM seeded $SEED)"
RANDOM=$SEED
: > "$W/phases.log"
OK=0
FAILED=0
FINISHED_FIRST=0
TRIAL=0
while [ "$TRIAL" -lt "$TRIALS" ]; do
  TRIAL=$((TRIAL + 1))
  D="$W/t$TRIAL"; rm -rf "$D"; mkdir -p "$D"
  NK=$((1 + RANDOM % 3))
  KLOG=""
  DONE_SNAPS=0
  for K in $(seq 1 "$NK"); do
    # lines the run still has to print: a run restarts from the last completed snapshot
    LEFT=$((TOTAL - 2 * DONE_SNAPS)); [ "$LEFT" -lt 3 ] && LEFT=3
    # K-th progress line: 3 in 8 draws aim at a rare phase (the start of recovery, the start of the run, the last lines), else uniform
    KK=$((1 + RANDOM % LEFT))
    EXTRA=$((RANDOM % 10))
    case $((RANDOM % 8)) in
      0) KK=1; EXTRA=$((RANDOM % 3)) ;;
      1) KK=2 ;;
      2) KK=$LEFT ;;
    esac
    LANDED="$(run_killed "$D" "$D/kill$K.out" "$KK" "$EXTRA")"
    P="$(phase_of "$D/kill$K.out")"
    if [ "$LANDED" = killed ]; then printf '%s\n' "$P" >> "$W/phases.log"; else FINISHED_FIRST=$((FINISHED_FIRST + 1)); fi
    G="$(grep -E '^snap done gen=' "$D/kill$K.out" | tail -1 | sed 's/snap done gen=\([0-9]*\).*/\1/')"
    [ -n "$G" ] && [ "$((G + 1))" -gt "$DONE_SNAPS" ] && DONE_SNAPS=$((G + 1))
    KLOG="$KLOG [$K: after progress line $KK +${EXTRA}ms $LANDED, last line: $P]"
  done
  run_final "$BIN" run "$W/input.txt" "$D" 0 "$SNAP_EVERY" "$CHUNK" > "$D/final.out" 2>&1
  FRC=$?
  WHY=""
  [ "$FRC" -eq 0 ] || WHY="$WHY final exit $FRC;"
  cmp -s "$D/sink.log" "$REF_SINK" || WHY="$WHY sink differs from the reference;"
  python3 "$W/dup.py" "$D/sink.log" || WHY="$WHY repeated key or bad record (dup.py $?);"
  [ "$(grep '^state crc32c=' "$D/final.out")" = "$REF_CRC" ] || WHY="$WHY state crc differs;"
  [ "$(grep '^records ' "$D/final.out" | sed 's/ skipped=.*//')" = "$(echo "$REF_REC" | sed 's/ skipped=.*//')" ] || WHY="$WHY record count differs;"
  if [ -z "$WHY" ]; then
    OK=$((OK + 1))
    [ "$TRIAL" -le 3 ] && echo "trial $TRIAL ok: $NK kill(s):$KLOG"
    rm -rf "$D"
  else
    FAILED=$((FAILED + 1))
    echo "TRIAL $TRIAL FAILED (seed $SEED, $NK kills):$WHY"
    echo "  kills:$KLOG"
    echo "  final output tail:"; tail -4 "$D/final.out" | sed 's/^/    /'
  fi
done

echo "== kills by phase (from the last progress line of the killed process)"
if [ -s "$W/phases.log" ]; then
  sort "$W/phases.log" | uniq -c | awk '{count=$1; $1=""; sub(/^ /, ""); printf "  %s %s\n", count, $0}' | sort -k2
  NPH=$(sort -u "$W/phases.log" | wc -l | tr -d ' ')
  KILLED=$(wc -l < "$W/phases.log" | tr -d ' ')
else
  NPH=0
  KILLED=0
fi
echo "kills that landed: $KILLED, runs that finished before their kill point: $FINISHED_FIRST"
echo "distinct phases hit: $NPH"
echo "trials $TRIALS ok $OK"
LEFT="$(pgrep -af "$W/bin" | grep -v pgrep || true)"
[ -z "$LEFT" ] || { echo "processes left behind:"; echo "$LEFT"; FAILED=$((FAILED + 1)); }
if [ "$FAILED" -eq 0 ] && [ "$OK" -eq "$TRIALS" ]; then
  [ "$NPH" -ge 5 ] || { echo "FAILED: the kills landed in only $NPH phases (5 are required)"; exit 1; }
  rm -rf "$W"
  exit 0
fi
echo "kept $W for inspection"
exit 1
