#!/usr/bin/env bash
# valgrind (memcheck) on emitted C, inside the Linux container: a step of tools/container/pre_push.sh.
# The sample is fixed: prototype/tests/programs/c588_*.cm, c589_*.cm and tce_15_ok_mutual_tail_even_odd.cm, each emitted for the
# linux and the portable back end (RT_OS), built with the default C flags plus -g and no sanitizer, and run under
# `valgrind --error-exitcode=99 --leak-check=full --errors-for-leak-kinds=definite,indirect`.
# A unit passes when valgrind reports no error, the exit status equals the interpreter's and the output equals the interpreter's.
# One line per failing unit, then `valgrind_sample: N units, P passed, F failed`. Exit 1 on any failure or on fewer than 58 units.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
BIN="${CAIMAN_BIN:-}"
if [ -z "$BIN" ]; then
  for c in "$REPO/prototype/target/release/caiman-proto" "$REPO/prototype/target/debug/caiman-proto"; do
    [ -x "$c" ] && { BIN="$c"; break; }
  done
fi
[ -x "$BIN" ] || { echo "valgrind_sample: no caiman-proto binary (the build step makes it)"; exit 1; }
W="$REPO/scratch/valgrind_sample"
rm -rf "$W" && mkdir -p "$W"
FLAGS="$(cat "$REPO/tools/default_cflags.txt") $(cat "$REPO/tools/fp_cflags.txt")"
JOBS="${VALGRIND_JOBS:-$(nproc 2>/dev/null || echo 4)}"
[ "$JOBS" -gt 8 ] && JOBS=8
[ "$JOBS" -lt 1 ] && JOBS=1

cd "$REPO/prototype" || exit 1
SRCS=(tests/programs/c588_*.cm tests/programs/c589_*.cm tests/programs/tce_15_ok_mutual_tail_even_odd.cm)

run_src() {
  local src="$1"
  local b
  b="$(basename "$src" .cm)"
  local irc=0
  "$BIN" "$src" >"$W/$b.interp.out" 2>"$W/$b.interp.err" || irc=$?
  local os u rc
  for os in linux portable; do
    u="$b.$os"
    if ! RT_OS=$os "$BIN" --emit-c "$src" -o "$W/$u.c" 2>"$W/$u.emit.err"; then
      echo "FAIL $u (emit, see scratch/valgrind_sample/$u.emit.err)" >"$W/$u.status"
      continue
    fi
    if ! gcc $FLAGS -g -o "$W/$u" "$W/$u.c" -lm 2>"$W/$u.cc.err"; then
      echo "FAIL $u (gcc, see scratch/valgrind_sample/$u.cc.err)" >"$W/$u.status"
      continue
    fi
    rc=0
    timeout 300 valgrind -q --error-exitcode=99 --leak-check=full --errors-for-leak-kinds=definite,indirect "$W/$u" >"$W/$u.out" 2>"$W/$u.vg" || rc=$?
    if [ "$rc" -eq "$irc" ] && cmp -s "$W/$u.out" "$W/$b.interp.out"; then
      echo "PASS" >"$W/$u.status"
    else
      echo "FAIL $u (valgrind exit $rc, interpreter exit $irc, see scratch/valgrind_sample/$u.vg)" >"$W/$u.status"
    fi
  done
}

export BIN W FLAGS
export -f run_src
printf '%s\0' "${SRCS[@]}" | xargs -0 -P "$JOBS" -n 1 bash -c 'run_src "$1"' _

N=0; P=0; F=0
for src in "${SRCS[@]}"; do
  b="$(basename "$src" .cm)"
  for os in linux portable; do
    N=$((N + 1)); u="$b.$os"
    st="$(cat "$W/$u.status" 2>/dev/null || echo "FAIL $u (missing status)")"
    if [ "$st" = "PASS" ]; then
      P=$((P + 1))
    else
      echo "$st"
      F=$((F + 1))
    fi
  done
done
echo "valgrind_sample: $N units, $P passed, $F failed ($(valgrind --version))"
[ "$F" -eq 0 ] && [ "$N" -ge 58 ]
