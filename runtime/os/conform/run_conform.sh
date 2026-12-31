#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd "$HERE/../../.." && pwd -P)"
OUT="$ROOT/scratch/conform"
mkdir -p "$OUT"

if [ -n "${CC:-}" ]; then
  COMPILER="$CC"
elif [ "$(uname -s)" = "Darwin" ] && [ -x "$ROOT/tools/macos/bin/cc" ]; then
  COMPILER="$ROOT/tools/macos/bin/cc"
elif command -v cc >/dev/null 2>&1; then
  COMPILER="cc"
else
  COMPILER="gcc"
fi

# Raise soft RLIMIT_NOFILE up to 20000 if hard limit permits (required by CF-11 17,000-handle scaling).
HARD_NOFILE="$(ulimit -Hn)"
SOFT_NOFILE="$(ulimit -Sn)"
if [ "$SOFT_NOFILE" != "unlimited" ] && [ "$SOFT_NOFILE" -lt 20000 ] &&
   { [ "$HARD_NOFILE" = "unlimited" ] || [ "$HARD_NOFILE" -ge 20000 ]; }; then
  ulimit -Sn 20000 2>/dev/null || true
  SOFT_NOFILE="$(ulimit -Sn)"
fi
echo "conform: cc=$COMPILER soft_nofile=$SOFT_NOFILE hard_nofile=$HARD_NOFILE"

BASE_FLAGS="-std=c11 -Wall -Wextra -Werror -Wno-unused-parameter -pthread -DRT_OS_COMPLETION -DRT_OS_PORTABLE"
SAN_FLAGS="-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
OPT_FLAGS="-O2 -g"

SKIPPED=0

run_bin() {
  local label="$1"
  local bin="$2"
  shift 2
  local log="$OUT/${label}.log"
  local rc=0
  if "$bin" "$@" >"$log" 2>&1; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    echo "PASS $label"
  elif [ "$rc" -eq 77 ]; then
    echo "SKIP $label (exit 77; see scratch/conform/${label}.log)"
    cat "$log"
    SKIPPED=1
  else
    echo "FAIL $label (rc=$rc; see scratch/conform/${label}.log)"
    cat "$log"
    exit 1
  fi
}

# 1. Compile all binaries (ASan+UBSan and -O2)
$COMPILER $BASE_FLAGS $SAN_FLAGS -o "$OUT/scripts_hand_asan" "$HERE/scripts_hand.c"
$COMPILER $BASE_FLAGS $OPT_FLAGS -o "$OUT/scripts_hand_opt"  "$HERE/scripts_hand.c"

$COMPILER $BASE_FLAGS $SAN_FLAGS -o "$OUT/scripts_gen_asan" "$HERE/scripts_gen.c"
$COMPILER $BASE_FLAGS $OPT_FLAGS -o "$OUT/scripts_gen_opt"  "$HERE/scripts_gen.c"

for cpu in X86 ARM64 GENERIC; do
  $COMPILER $BASE_FLAGS $SAN_FLAGS "-DRT_CONFORM_CPU_${cpu}" -o "$OUT/crc_${cpu}_asan" "$HERE/crc_conform.c"
  $COMPILER $BASE_FLAGS $OPT_FLAGS "-DRT_CONFORM_CPU_${cpu}" -o "$OUT/crc_${cpu}_opt"  "$HERE/crc_conform.c"
done

# 2. Run scripts_hand (CF-01 .. CF-24) under ASan+UBSan(+LSan) and -O2
ASAN_OPTIONS=detect_leaks=1 run_bin "scripts_hand_asan" "$OUT/scripts_hand_asan"
run_bin "scripts_hand_opt" "$OUT/scripts_hand_opt"

# 3. Dump canonical traces from scripts_gen (-O2)
TRACE_DIR="$OUT/traces"
rm -rf "$TRACE_DIR"
run_bin "scripts_gen_opt_dump" "$OUT/scripts_gen_opt" --dump "$TRACE_DIR"

# 4. Run crc_conform for X86, ARM64, GENERIC under ASan+UBSan(+LSan) and -O2
for cpu in X86 ARM64 GENERIC; do
  ASAN_OPTIONS=detect_leaks=1 run_bin "crc_${cpu}_asan" "$OUT/crc_${cpu}_asan"
  run_bin "crc_${cpu}_opt" "$OUT/crc_${cpu}_opt"
done

# 5. Verify identical traces in scripts_gen under ASan+UBSan(+LSan)
ASAN_OPTIONS=detect_leaks=1 run_bin "scripts_gen_asan_verify" "$OUT/scripts_gen_asan" --verify "$TRACE_DIR"
rm -rf "$TRACE_DIR"

if [ "$SKIPPED" -ne 0 ]; then
  echo "CONFORM: SKIP (exit 77)"
  exit 77
fi
echo "CONFORM: PASS"
