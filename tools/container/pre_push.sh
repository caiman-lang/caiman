#!/usr/bin/env bash
# The pre-push tier of docs/plans/VERIFICATION_PLAN.md section 4, as the affected-set gate of lane 802 (item P2). It runs INSIDE the
# Linux container that tools/container/run.sh starts, on the clone that script makes, never on the Mac itself.
# Output: one line per step in the format of the gate (the step runner tools/gate_lib.sh is sourced and not changed), the resources
# of the run, a budget line, then `PRE-PUSH: PASS` or `PRE-PUSH: FAIL`. Exit 1 on any FAIL, TIMEOUT or budget miss.
#   Budget (section 4, fixed there): 1800 s of wall time from the first line of this script, cold cargo target included.
#   Memory: the VM is the limit (6 GB, no swap); the script prints MemTotal, SwapTotal, the container's memory.peak (which
#   counts the page cache too) and its out-of-memory counters.
#   CHEAP_LANE=NNN is passed on to tools/cheap_steps.sh (lane mode: the lane's own board row is a note).
# What it does NOT prove is in tools/container/README.md.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$REPO" || exit 2
[ "$(uname -s)" = Linux ] || { echo "pre_push.sh runs inside the Linux container: bash tools/container/run.sh <out-dir> bash tools/container/pre_push.sh" >&2; exit 2; }
OUT="${CAIMAN_VM_OUT:-$REPO/scratch/pre_push}"
LOGS="$REPO/scratch/gate"
mkdir -p "$OUT" "$LOGS"
: >"$LOGS/steps.tsv"
exec > >(tee "$OUT/pre_push.log") 2>&1
ulimit -c 0   # a crashing test child writes no core file into the clone
BUDGET_SECS=1800
START=$(date +%s)
FAILED=0
export GATE_STEP_TIMEOUT="${GATE_STEP_TIMEOUT:-900}"
# Avoid rustup syncing rust-toolchain.toml components (rustfmt) over the network on every ephemeral container run.
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.95.0}"
. "$REPO/tools/gate_lib.sh"

echo "pre-push tier: commit $(git rev-parse HEAD), $(uname -m), $(nproc) cpus, $(gcc --version | head -1), $(rustc --version)"

PAR_TESTS=(private_dir_802 gate_helpers gate_ledger http_333 rest_334 kafka_345 std_lib emit_c_identity
           leak_587 leak_588 leak_589 leak_591 leak_592 mir_ops_exit_var_arg_593)
SERIAL_TESTS=(host_c)
ALL_TESTS=("${PAR_TESTS[@]}" "${SERIAL_TESTS[@]}" diff_c)
# Export as a plain string because bash arrays do not survive export into `run`'s child bash.
PREPUSH_TEST_ARGS=""
for t in "${ALL_TESTS[@]}"; do PREPUSH_TEST_ARGS+=" --test $t"; done
export PREPUSH_TEST_ARGS

# 1. Zero-warning check across ALL targets (cargo check --all-targets), then build ONLY the release binaries we run.
build_zero_warnings() {
  ( cd prototype && cargo check --all-targets --color never ) >"$LOGS/cargo_build.out" 2>&1 || { cat "$LOGS/cargo_build.out"; return 1; }
  cat "$LOGS/cargo_build.out"
  ! grep -q '^warning' "$LOGS/cargo_build.out" || return 1
  # shellcheck disable=SC2086
  ( cd prototype && cargo test --release --no-run --bins $PREPUSH_TEST_ARGS --message-format=json --color never ) >"$LOGS/cargo_test_bins.json" 2>"$LOGS/cargo_test_bins.err" || { cat "$LOGS/cargo_test_bins.err"; return 1; }
}
run cargo_build_zero_warnings build_zero_warnings
export CAIMAN_BIN="${CARGO_TARGET_DIR:-$REPO/prototype/target}/release/caiman-proto"

# Extract compiled test executable paths so parallel steps never contend on Cargo's build lock.
python3 - "$LOGS/cargo_test_bins.json" >"$LOGS/test_bins.tsv" <<'PY'
import json, sys
for line in open(sys.argv[1]):
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if m.get("reason") == "compiler-artifact" and m.get("executable") and m["target"]["kind"] == ["test"]:
        print(f"{m['target']['name']}\t{m['executable']}")
PY

bin_for() { awk -F'\t' -v k="$1" '$1==k {print $2; exit}' "$LOGS/test_bins.tsv"; }

run cargo_test_unit bash -c 'cd prototype && CAIMAN_WRITE_RULE_MUTATIONS="$PWD/tests/rule_mutations.json" cargo test --release --bins --color never'
# test_kafka_345 compares with the reference broker at kafka-subset/target/release/kafka-subset.
build_kafka_subset() {
  ( cd kafka-subset && cargo build --release --color never ) || return 1
  if [ -n "${CARGO_TARGET_DIR:-}" ] && [ -x "$CARGO_TARGET_DIR/release/kafka-subset" ]; then
    mkdir -p "$REPO/kafka-subset/target/release" &&
    cp -f "$CARGO_TARGET_DIR/release/kafka-subset" "$REPO/kafka-subset/target/release/kafka-subset"
  fi
}
run kafka_subset_build build_kafka_subset

# Helpers to run pre-built test binaries and commands in parallel and record each into steps.tsv.
run_par_bin() {
  local name="$1" exe="$2" extra_env="$3"
  local t0 rc=0 limit
  limit="$(gate_step_limit)"
  t0=$(date +%s)
  if [ -z "$exe" ] || [ ! -x "$exe" ]; then
    echo "missing test binary for $name" >"$LOGS/$name.log"
    echo "1 0" >"$LOGS/$name.rc"
    return 0
  fi
  (
    cd "$REPO/prototype" &&
    export CARGO_MANIFEST_DIR="$REPO/prototype" &&
    eval "$extra_env" &&
    timeout -k 10 "$limit" "$exe" --color never
  ) >"$LOGS/$name.log" 2>&1 || rc=$?
  [ "$rc" -eq 137 ] && rc=124
  echo "$rc $(( $(date +%s) - t0 ))" >"$LOGS/$name.rc"
}

run_par_cmd() {
  local name="$1"; shift
  local t0 rc=0 limit
  limit="$(gate_step_limit)"
  t0=$(date +%s)
  timeout -k 30 "$limit" "$@" >"$LOGS/$name.log" 2>&1 || rc=$?
  [ "$rc" -eq 137 ] && rc=124
  echo "$rc $(( $(date +%s) - t0 ))" >"$LOGS/$name.rc"
}

record_par_result() {
  local name="$1" rc secs
  read -r rc secs <"$LOGS/$name.rc" 2>/dev/null || { rc=1; secs=0; }
  gate_record "$name" "$secs"
  if [ "$rc" -eq 0 ]; then
    line PASS "$name" "${secs}s"
  elif [ "$rc" -eq 124 ]; then
    line TIMEOUT "$name" "no end within $(gate_step_limit)s, see scratch/gate/$name.log"; FAILED=1
  else
    line FAIL "$name" "${secs}s, see scratch/gate/$name.log"; FAILED=1
  fi
}

# 2a. Wave 1: 14 non-timing integration tests + valgrind_sample in parallel (bounded to nproc).
CPUS="$(nproc 2>/dev/null || echo 4)"
if [ "$CPUS" -ge 8 ]; then
  DIFF_THREADS=4; VALGRIND_W=2; PAR_WORKERS=3; PAR_THREADS=2
elif [ "$CPUS" -ge 4 ]; then
  DIFF_THREADS=2; VALGRIND_W=1; PAR_WORKERS=2; PAR_THREADS=1
else
  DIFF_THREADS=1; VALGRIND_W=1; PAR_WORKERS=1; PAR_THREADS=1
fi
DIFF_BIN="$(bin_for diff_c)"
export REPO LOGS GATE_STEP_TIMEOUT
export -f run_par_bin gate_step_limit gate_load_factor

VALGRIND_JOBS="$VALGRIND_W" run_par_cmd valgrind_sample bash tools/container/valgrind_sample.sh &
PID_VG=$!
{
  for t in "${PAR_TESTS[@]}"; do
    printf '%s\t%s\t%s\0' "test_$t" "$(bin_for "$t")" "export RUST_TEST_THREADS=$PAR_THREADS"
  done
} | xargs -0 -P "$PAR_WORKERS" -n 1 bash -c 'IFS=$'\''\t'\'' read -r n e ev <<<"$1"; run_par_bin "$n" "$e" "$ev"' _
wait "$PID_VG"

# 2b. Wave 2: differential_sample + differential_sample_portable in parallel with full vCPU share.
run_par_bin differential_sample "$DIFF_BIN" "export CAIMAN_DIFF_C_ONLY=c58 RUST_TEST_THREADS=$DIFF_THREADS" &
PID_DIFF=$!
run_par_bin differential_sample_portable "$DIFF_BIN" "export RT_OS=portable CAIMAN_DIFF_C_ONLY=c58 RUST_TEST_THREADS=$DIFF_THREADS" &
PID_DIFF_PORT=$!
wait "$PID_DIFF" "$PID_DIFF_PORT"

for t in "${PAR_TESTS[@]}"; do record_par_result "test_$t"; done
record_par_result differential_sample
record_par_result differential_sample_portable
record_par_result valgrind_sample

# 3. The C runtime alone under ASan, UBSan, and TSan (contains timing-sensitive test_sched/test_reactor): strictly serial on a quiet VM.
run runtime_c_tests bash runtime/tests/run.sh

# 4. Timing-sensitive integration test (host_c n4) serially on a quiet VM, then cheap static steps.
for t in "${SERIAL_TESTS[@]}"; do
  run "test_$t" bash -c "cd prototype && cargo test --release --test $t --color never"
done
run cheap_steps bash tools/cheap_steps.sh
sed 's/^/      /' "$LOGS/cheap_steps.log" | grep -E '^ +(PASS|FAIL|SKIP|note|CHEAP)' || true

gate_summary
SECS=$(( $(date +%s) - START ))
echo "runtime: ${SECS}s"
{
  echo "wall_seconds $SECS"
  echo "budget_seconds $BUDGET_SECS"
  grep -E '^(MemTotal|SwapTotal):' /proc/meminfo | tr -s ' '
  echo "cgroup memory.peak $(cat /sys/fs/cgroup/memory.peak 2>/dev/null || echo unreadable)"
  echo "cgroup memory.events $(tr '\n' ' ' </sys/fs/cgroup/memory.events 2>/dev/null || echo unreadable)"
  echo "cpus $(nproc)"
  echo "kernel $(uname -r) $(uname -m)"
  echo "gcc $(gcc -dumpfullversion)"
  echo "rustc $(rustc --version)"
  echo "valgrind $(valgrind --version)"
  echo "clang $(clang --version | head -1)"
  echo "zig $(zig version)"
  echo "sqlite $(sqlite3 --version | cut -d' ' -f1)"
  echo "python $(python3 --version)"
} | tee "$OUT/resources.txt"
cp "$LOGS"/steps.tsv "$OUT"/ 2>/dev/null || true
mkdir -p "$OUT/logs" && cp "$LOGS"/*.log "$OUT/logs"/ 2>/dev/null || true
if [ "$SECS" -le "$BUDGET_SECS" ]; then line PASS budget_wall "${SECS}s of ${BUDGET_SECS}s"; else line FAIL budget_wall "${SECS}s of ${BUDGET_SECS}s"; FAILED=1; fi
if grep -q 'oom_kill 0' "$OUT/resources.txt"; then line PASS no_oom_kill "memory.events"; else line FAIL no_oom_kill "see resources.txt"; FAILED=1; fi
if [ $FAILED -eq 0 ]; then echo "PRE-PUSH: PASS"; else echo "PRE-PUSH: FAIL"; fi
exit $FAILED
