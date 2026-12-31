#!/usr/bin/env bash
# Builds and runs the C runtime unit tests (runtime/tests/test_*.c) with gcc under ASan+UBSan, and once more without
# sanitizers (-O2) so the size-class pool, which is off under ASan, is exercised. Extra variants: the reactor test with
# CAIMAN_EPOLL=1 and unset, and the sendfile test with -DRT_SF_FORCE_FALLBACK. On Linux the whole set runs twice: on the
# linux rt_os and on the portable one (-DRT_OS_PORTABLE, runtime/os/portable/). On Darwin the set runs on the macos rt_os
# only (-DRT_OS_MACOS, runtime/os/macos/); the linux and portable sets are SKIP lines there (linux needs Linux; strict
# POSIX hides flock and INADDR_LOOPBACK on macOS). Any other host: the portable set only. Output: one PASS, FAIL or SKIP line per run.
# Binaries and logs go to scratch/runtime_tests/ (git-ignored). Exit status: 1 if any run fails; otherwise 77 if a test
# could not run on this host (it exited 77 and printed its reasons as SKIP lines: a skip, not a pass); otherwise 0.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
OUT="$HERE/../../scratch/runtime_tests"
mkdir -p "$OUT"
CC="${CC:-gcc}"
WARN="-Wall -Wextra -Wno-unused-parameter -Werror"
# clang (Apple's cc and gcc on macOS) does not know the gcc-only groups the runtime's pragmas name (-Wstringop-overflow).
if $CC --version 2>/dev/null | grep -q clang; then WARN="$WARN -Wno-unknown-warning-option"; fi
HOST_OS="$(uname -s)"
SAN="-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer"
. "$(dirname "${BASH_SOURCE[0]}")/../../tools/cflags.sh"   # lane 033: plain builds use the default C flags
PLAIN="$CAIMAN_CFLAGS -g"
FAILED=0
SKIPPED=0
if [ -n "${RT_JOBS:-}" ]; then
  JOBS="$RT_JOBS"
elif command -v nproc >/dev/null 2>&1; then
  JOBS="$(nproc)"
elif command -v sysctl >/dev/null 2>&1; then
  JOBS="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
else
  JOBS=4
fi
[ "$JOBS" -gt 8 ] && JOBS=8
[ "$JOBS" -lt 1 ] && JOBS=1

QUEUE_DIR="$OUT/_queue"
rm -rf "$QUEUE_DIR" && mkdir -p "$QUEUE_DIR"
JOB_IDX=0

enqueue() { # name source flags serial(0|1) env...
  local name="$1" src="$2" flags="$3" serial="$4"; shift 4
  if [ -n "${RT_FILTER:-}" ]; then
    case "$name" in *"$RT_FILTER"*) ;; *) return 0 ;; esac
  fi
  JOB_IDX=$((JOB_IDX + 1))
  local id
  printf -v id '%04d_%s' "$JOB_IDX" "$name"
  local f="$QUEUE_DIR/$id.job"
  {
    printf 'NAME=%q\n' "$name"
    printf 'SRC=%q\n' "$src"
    printf 'FLAGS=%q\n' "$flags"
    printf 'SERIAL=%q\n' "$serial"
    printf 'ENVS=('
    local e
    for e in "$@"; do printf '%q ' "$e"; done
    printf ')\n'
  } >"$f"
}

compile_one() {
  local f="$1"
  # shellcheck disable=SC1090
  . "$f"
  if $CC -std=gnu11 -pthread $WARN $FLAGS -o "$OUT/$NAME" "$HERE/$SRC" >"$OUT/$NAME.build.log" 2>&1; then
    echo 0 >"$f.brc"
  else
    echo 1 >"$f.brc"
  fi
}

exec_one() {
  local f="$1"
  # shellcheck disable=SC1090
  . "$f"
  [ "$(cat "$f.brc" 2>/dev/null || echo 1)" = 0 ] || return 0
  local cwd="$OUT/cwd_$NAME"
  rm -rf "$cwd" && mkdir -p "$cwd"
  local rc=0
  ( cd "$cwd" && env "${ENVS[@]}" timeout 300 "$OUT/$NAME" >"$OUT/$NAME.log" 2>&1 ) || rc=$?
  echo "$rc" >"$f.erc"
  rm -rf "$cwd"
}

flush_queue() {
  local f
  local all_jobs=() par_jobs=() ser_sig_jobs=() ser_other_jobs=()
  for f in "$QUEUE_DIR"/*.job; do
    [ -e "$f" ] || continue
    all_jobs+=("$f")
    if grep -q '^SERIAL=1$' "$f"; then
      case "$f" in *test_sigterm_lsan*) ser_sig_jobs+=("$f") ;; *) ser_other_jobs+=("$f") ;; esac
    else
      par_jobs+=("$f")
    fi
  done
  [ ${#all_jobs[@]} -eq 0 ] && return 0

  export HERE OUT CC WARN
  export -f compile_one exec_one
  # 1. Compile all binaries in parallel
  printf '%s\0' "${all_jobs[@]}" | xargs -0 -P "$JOBS" -n 1 bash -c 'compile_one "$1"' _
  # 2. Execute timing-sensitive binaries serially first on a quiet slate (sigterm_lsan before 70k-fd reactor tests)
  for f in ${ser_sig_jobs[@]+"${ser_sig_jobs[@]}"} ${ser_other_jobs[@]+"${ser_other_jobs[@]}"}; do
    exec_one "$f"
  done
  # 3. Execute non-timing-sensitive binaries in parallel (each in its own cwd)
  if [ ${#par_jobs[@]} -gt 0 ]; then
    printf '%s\0' "${par_jobs[@]}" | xargs -0 -P "$JOBS" -n 1 bash -c 'exec_one "$1"' _
  fi
  # 4. Report results in deterministic order
  for f in "${all_jobs[@]}"; do
    # shellcheck disable=SC1090
    . "$f"
    local brc
    brc="$(cat "$f.brc" 2>/dev/null || echo 1)"
    if [ "$brc" -ne 0 ]; then
      echo "FAIL $NAME (build, see scratch/runtime_tests/$NAME.build.log)"; FAILED=1; continue
    fi
    local rc
    rc="$(cat "$f.erc" 2>/dev/null || echo 1)"
    if [ "$rc" -eq 0 ]; then
      echo "PASS $NAME ($(grep -c '^ok ' "$OUT/$NAME.log") tests)"
    elif [ "$rc" -eq 77 ]; then # lane 145 (B-124): a test could not run on this host; its reasons are the SKIP: lines of its log
      echo "SKIP $NAME (exit 77, see scratch/runtime_tests/$NAME.log)"; grep '^SKIP: ' "$OUT/$NAME.log" | sed 's/^/     /'; SKIPPED=1
    else
      echo "FAIL $NAME (see scratch/runtime_tests/$NAME.log)"; tail -5 "$OUT/$NAME.log" | sed 's/^/     /'; FAILED=1
    fi
  done
  rm -rf "$QUEUE_DIR" && mkdir -p "$QUEUE_DIR"
}

# Lane 145 (B-124): the reactor tests need a soft descriptor limit of at least 20000 (2,200 connections need 4664). Only the
# soft limit is raised, and only when the hard limit allows it (plain `ulimit -n N` would set the hard limit too); no limit
# is ever lowered. A test that still cannot run exits 77 and is reported as SKIP (build_run), never as a pass.
HARD_NOFILE="$(ulimit -Hn)"
SOFT_NOFILE="$(ulimit -Sn)"
if [ "$SOFT_NOFILE" != unlimited ] && [ "$SOFT_NOFILE" -lt 20000 ] &&
   { [ "$HARD_NOFILE" = unlimited ] || [ "$HARD_NOFILE" -ge 20000 ]; }; then
  ulimit -Sn 20000 2>/dev/null || true
  SOFT_NOFILE="$(ulimit -Sn)"
fi
echo "descriptor limits: soft $SOFT_NOFILE hard $HARD_NOFILE (the reactor tests want a soft limit of at least 20000)"
run_set() { # suffix extra-flags : the whole set on one rt_os implementation
  local sfx="$1" osf="$2"
  for src in "$HERE"/test_*.c; do
    local t="$(basename "$src" .c)"
    case "$t" in
      test_sync_macos) # B-2127: macOS only; built in the macos set (-DRT_OS_MACOS), nowhere else
        if [ "$osf" = "-DRT_OS_MACOS" ]; then
          enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 0 CAIMAN_EPOLL=1
          enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 0 CAIMAN_EPOLL=1
        fi ;;
      test_sigterm_lsan) # timing-sensitive: run serially
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 1 CAIMAN_EPOLL=1
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 1 CAIMAN_EPOLL=1 ;;
      test_ctx_stack) # timing-sensitive (grace drain + LSan subprocesses): run serially
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 1 CAIMAN_EPOLL=1
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 1 CAIMAN_EPOLL=1 ;;
      test_sched) # timing-sensitive (2500 ms ASan idle-scheduler bound): run serially
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 1 CAIMAN_EPOLL=1
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 1 CAIMAN_EPOLL=1 ;;
      test_reactor) # load-sensitive (high fd count): run serially
        enqueue "${t}_asan_epoll$sfx" "$t.c" "$SAN $osf" 1 CAIMAN_EPOLL=1
        enqueue "${t}_asan_poll$sfx" "$t.c" "$SAN $osf" 1 CAIMAN_EPOLL=0
        enqueue "${t}_plain_epoll$sfx" "$t.c" "$PLAIN $osf" 1 CAIMAN_EPOLL=1 ;;
      test_sendfile)
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 0 CAIMAN_EPOLL=1
        enqueue "${t}_asan_fallback$sfx" "$t.c" "$SAN $osf -DRT_SF_FORCE_FALLBACK" 0 CAIMAN_EPOLL=0
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 0 CAIMAN_EPOLL=1 ;;
      test_rc)
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 0 CAIMAN_EPOLL=1
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 0 CAIMAN_EPOLL=1
        enqueue "${t}_tsan$sfx" "$t.c" "-O1 -g -fsanitize=thread $osf" 0 CAIMAN_EPOLL=1 ;;   # lane 120: L2, 3 threads, one shared tree
      *)
        enqueue "${t}_asan$sfx" "$t.c" "$SAN $osf" 0 CAIMAN_EPOLL=1
        enqueue "${t}_plain$sfx" "$t.c" "$PLAIN $osf" 0 CAIMAN_EPOLL=1 ;;
    esac
  done
  flush_queue
}
# The linux rt_os (epoll, sendfile, accept4) builds only on Linux; on another host (macOS) its set is one SKIP line, and the
# result is the portable set's. That host is one tier 1 leg, not the whole gate (G1; docs/SETUP.md section 5).
case "$HOST_OS" in
  Linux)
    run_set "" ""
    # The second rt_os implementation (runtime/os/portable: POSIX only, no epoll, no sendfile, no hardware CRC) runs the same set.
    run_set "_portable" "-DRT_OS_PORTABLE" ;;
  Darwin)
    # On macOS the set is the macos rt_os (runtime/os/macos, portable plus the Darwin names); the others are SKIP lines.
    echo "SKIP linux rt_os set (host $HOST_OS: runtime/os/linux needs Linux; the macos set below is this host's result)"
    echo "SKIP portable rt_os set (host $HOST_OS: the portable layer builds on macOS since lane 812 and prototype/tests/portable_host_build.rs runs it; the macos set is this host's result)"
    run_set "_macos" "-DRT_OS_MACOS" ;;
  *)
    echo "SKIP linux rt_os set (host $HOST_OS: runtime/os/linux needs Linux; the portable set below is this host's result)"
    run_set "_portable" "-DRT_OS_PORTABLE" ;;
esac
if [ $FAILED -ne 0 ]; then echo "RUNTIME TESTS: FAIL"; exit 1; fi
if [ $SKIPPED -ne 0 ]; then echo "RUNTIME TESTS: SKIP (exit 77): a test could not run on this host (the reasons are above); this is not a pass"; exit 77; fi
echo "RUNTIME TESTS: PASS"
