#!/usr/bin/env bash
# Fast (~5s) multi-target cross-build check via pinned zig cc (docs/plans/ZIG_TOOLCHAIN_PROBE.md, GATE_OPTIMIZATION_SPEC.md CI-06).
# Tier 2 cross-build evidence ONLY — never reported as Tier 1 native execution (DECISIONS 118.64, VERIFICATION_PLAN G1).
#
#   bash tools/zig_cross_check.sh            # x86_64-linux-gnu + aarch64-linux-gnu (full emitted C) + x86_64-windows-gnu (reduced musttail probe)
#   bash tools/zig_cross_check.sh --windows  # x86_64-windows-gnu reduced musttail probe only
#
# Exit codes: 0 = ZIG_CROSS: PASS, 1 = ZIG_CROSS: FAIL, 77 = SKIP (zig not installed).
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
WINDOWS_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --windows) WINDOWS_ONLY=1 ;;
    -h|--help) sed -n '2,8p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "zig_cross_check.sh: unknown option $arg" >&2; exit 2 ;;
  esac
done

if ! command -v zig >/dev/null 2>&1; then
  echo "SKIP zig_cross (zig not installed on PATH)"
  exit 77
fi

OUT="$ROOT/scratch/zig_cross"
mkdir -p "$OUT/cache" "$OUT/out" "$OUT/log"
export ZIG_GLOBAL_CACHE_DIR="$OUT/cache/global"
export ZIG_LOCAL_CACHE_DIR="$OUT/cache/local"

BIN="${CAIMAN_BIN:-$ROOT/prototype/target/release/caiman-proto}"
if [ ! -x "$BIN" ]; then
  (cd "$ROOT/prototype" && cargo build --release --bin caiman-proto --color never -q) || {
    echo "FAIL zig_cross (failed to build caiman-proto)"
    echo "ZIG_CROSS: FAIL"
    exit 1
  }
fi

SRC="tests/programs/tce_15_ok_mutual_tail_even_odd.cm"
CFLAGS="$(cat "$ROOT/tools/default_cflags.txt") $(cat "$ROOT/tools/fp_cflags.txt")"
ZIG_VER="$(zig version 2>/dev/null || echo unknown)"
FAILED=0
T0=$(date +%s)

# 1. Emit full Linux C (uses RT_OS=linux; must contain __attribute__((musttail))).
if ! (cd "$ROOT/prototype" && RT_OS=linux "$BIN" --emit-c "$SRC" -o "$OUT/full_linux.c") >"$OUT/log/emit.txt" 2>&1; then
  echo "FAIL emit_linux_c (see scratch/zig_cross/log/emit.txt)"
  echo "ZIG_CROSS: FAIL"
  exit 1
fi
if ! grep -q -F '__attribute__((musttail))' "$OUT/full_linux.c"; then
  echo "FAIL emit_musttail_present (no __attribute__((musttail)) in emitted C)"
  echo "ZIG_CROSS: FAIL"
  exit 1
fi

# 2. Full emitted C cross-builds for Linux targets (aarch64-linux-gnu, x86_64-linux-gnu).
if [ "$WINDOWS_ONLY" = 0 ]; then
  for tgt in x86_64-linux-gnu aarch64-linux-gnu; do
    # shellcheck disable=SC2086
    if zig cc -target "$tgt" $CFLAGS "$OUT/full_linux.c" -lm -o "$OUT/out/full_$tgt" >"$OUT/log/full_$tgt.txt" 2>&1 && [ -s "$OUT/out/full_$tgt" ]; then
      echo "PASS full_${tgt} (zig $ZIG_VER, Tier 2 cross-build)"
    else
      echo "FAIL full_${tgt} (see scratch/zig_cross/log/full_${tgt}.txt)"
      FAILED=1
    fi
  done
fi

# 3. Reduced musttail probe for x86_64-windows-gnu (upgrades to full emitted C when Windows OS layer P6 lands).
cat >"$OUT/shim_head.c" <<'SHIM'
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
static void rt_fail_s(const char* s) { fprintf(stderr, "%s\n", s); exit(1); }
int eq0(int64_t a, int64_t b) { return a == b; }
#define RT_STACK_CHECK(name) ((void)0)
SHIM
cat >"$OUT/shim_tail.c" <<'SHIM'
int main(void) {
    printf("%s\n", P1_EVEN(INT64_C(100000)) ? "true" : "false");
    printf("%s\n", P1_ODD(INT64_C(100000)) ? "true" : "false");
    return 0;
}
SHIM
grep -E '^bool [A-Za-z0-9_]+__(even|odd)__[a-z0-9]+\(int64_t v1\);$' "$OUT/full_linux.c" >"$OUT/protos.c"
awk '/^__attribute__\(\(noinline\)\) bool [A-Za-z0-9_]+__even__/{on=1} /^static rt_unit [A-Za-z0-9_]+__main__[A-Za-z0-9_]+__body\(void\)/{on=0} on' "$OUT/full_linux.c" >"$OUT/fns.c"
EVEN="$(grep -oE '[A-Za-z0-9_]+__even__[a-z0-9]+' "$OUT/protos.c" | head -1)"
ODD="$(grep -oE '[A-Za-z0-9_]+__odd__[a-z0-9]+' "$OUT/protos.c" | head -1)"
cat "$OUT/shim_head.c" "$OUT/protos.c" "$OUT/fns.c" "$OUT/shim_tail.c" >"$OUT/reduced.c"

if [ -z "$EVEN" ] || [ -z "$ODD" ] || [ "$(grep -c -F '__attribute__((musttail))' "$OUT/reduced.c")" != 2 ]; then
  echo "FAIL reduced_x86_64-windows-gnu (probe extraction failed)"
  FAILED=1
else
  RDEFS="-DP1_EVEN=$EVEN -DP1_ODD=$ODD"
  # shellcheck disable=SC2086
  if zig cc -target x86_64-windows-gnu -O2 -ffp-contract=off $RDEFS "$OUT/reduced.c" -o "$OUT/out/reduced_x86_64-windows-gnu.exe" >"$OUT/log/win_O2.txt" 2>&1 \
     && [ -s "$OUT/out/reduced_x86_64-windows-gnu.exe" ] \
     && zig cc -target x86_64-windows-gnu -O0 -S $RDEFS "$OUT/reduced.c" -o "$OUT/out/reduced_win.s" >"$OUT/log/win_S.txt" 2>&1 \
     && [ "$(grep -cE '^[[:space:]]+jmp[[:space:]]+.*__(even|odd)__' "$OUT/out/reduced_win.s")" -ge 2 ]; then
    echo "PASS reduced_x86_64-windows-gnu (zig $ZIG_VER, PE32+ + musttail jmp, Tier 2 cross-build)"
  else
    echo "FAIL reduced_x86_64-windows-gnu (see scratch/zig_cross/log/win_O2.txt)"
    FAILED=1
  fi
fi

ELAPSED=$(( $(date +%s) - T0 ))
if [ "$FAILED" = 0 ]; then
  echo "ZIG_CROSS: PASS (${ELAPSED}s, zig $ZIG_VER; Tier 2 cross-build only)"
  exit 0
else
  echo "ZIG_CROSS: FAIL (${ELAPSED}s)"
  exit 1
fi
