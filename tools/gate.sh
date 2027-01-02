#!/usr/bin/env bash
# One-command gate: PASS/FAIL per line, nonzero exit if any blocking line fails.
# GATE_FAST=1 skips the broker K/D run (and prints that it did). Logs: scratch/gate/*.log (git-ignored).
# GATE_ROOT=<dir> runs the gate on another checkout (used to demonstrate a failing gate on a scratch copy).
# Every step has a time limit (GATE_STEP_TIMEOUT seconds, else 3600 x the load factor 1..3): a step over it prints TIMEOUT.
# No flake retries (G5): every failing or timed-out step fails once with no retry.
set -u
REPO="${GATE_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)}"
cd "$REPO" || exit 2
LOGS="$REPO/scratch/gate"
mkdir -p "$LOGS"
: >"$LOGS/steps.tsv"
START=$(date +%s)
FAILED=0

# line, run (bounded by a per-step timeout, no retries), and the summary: tools/gate_lib.sh (lane 069, G5)
. "$(dirname "${BASH_SOURCE[0]}")/gate_lib.sh"

# 1. build with zero warnings (cargo replays cached warnings, so this is stable on a warm tree)
build_zero_warnings() {
  ( cd prototype && cargo check --all-targets --color never ) >"$LOGS/cargo_build.out" 2>&1 || { cat "$LOGS/cargo_build.out"; return 1; }
  cat "$LOGS/cargo_build.out"
  ! grep -q '^warning' "$LOGS/cargo_build.out" || return 1
  ( cd prototype && cargo build --release --color never -q )
}
run cargo_build_zero_warnings build_zero_warnings

# 2. cargo test: unit tests and bins, then each integration test binary on its own line (--release for speed, zero coverage loss)
run cargo_test_unit bash -c 'cd prototype && CAIMAN_WRITE_RULE_MUTATIONS="$PWD/tests/rule_mutations.json" cargo test --release --bins --color never'
for f in prototype/tests/*.rs; do
  t=$(basename "$f" .rs)
  case "$t" in
    diff_c)       label=differential_corpus ;;
    emit_scaling) label=emit_scaling ;;
    alloc_runtime) label=alloc_profile_growth ;; # lane 020: profile build, totals = stats, seeded leaks, the loop-count growth check
    *)            label="test_$t" ;;
  esac
  run "$label" bash -c "cd prototype && cargo test --release --test $t --color never"
done

# 2a. the test runner's own units (lane 039): tests/testing on both engines, fresh process per unit, C via cc -O0.
# tests/testing/demo/ holds files that fail on purpose (the runner's tests read them); it is not run here.
# Lane 462 (B-1310, DECISIONS 117.462): the units run as N steps, each `--shard K/N` of the same set (N and the path list live
# in tools/matrix_gen.py only), so each step has its own limit and a failing unit names its shard; runner_shards_cover proves
# that every unit is in exactly one shard; runner_shards_seeded shows a failing unit fails only its own shard.
RUNNER_BIN=prototype/target/release/caiman-proto
RUNNER_N=$(python3 tools/matrix_gen.py --runner-shards 2>/dev/null)
case "$RUNNER_N" in ''|*[!0-9]*|0) line FAIL runner_shards "matrix_gen.py --runner-shards printed '${RUNNER_N}'"; FAILED=1; RUNNER_N=0 ;; esac
export RUNNER_N
for k in $(seq 1 "$RUNNER_N"); do
  run "test_runner_units_${k}of${RUNNER_N}" python3 tools/matrix_gen.py --run-units "${k}/${RUNNER_N}" --bin "$RUNNER_BIN"
done
[ "$RUNNER_N" -gt 0 ] && run runner_shards_cover python3 tools/matrix_gen.py --check-shards "$RUNNER_N" --bin "$RUNNER_BIN"
run runner_shards_seeded bash tools/test_runner_shards.sh

# 2a'. the gate's own step runner (lane 069, G5): a hung step is TIMEOUT; every failing or timed-out step fails once with no retry
run gate_lib_seeded bash tools/test_gate_lib.sh

# 2b. C runtime unit tests (runtime/tests): the runtime alone under ASan+UBSan, plus plain -O2 builds
run runtime_c_tests bash runtime/tests/run.sh

# 2c. platform layer (DECISIONS 103.11, lane 025): no platform name outside runtime/os/ (the rule), a seeded violation
# fails (the rule is active), and the portable rt_os (RT_OS=portable: poll reactor, read/send instead of sendfile,
# table CRC) passes the differential corpus. The portable runtime unit tests are part of runtime_c_tests above.
run platform_boundary python3 tools/check_platform.py
run platform_rule_seeded bash tools/test_check_platform.sh
run unchecked_guard_seeded bash tools/test_unchecked_guard.sh   # lane 062: the unchecked profile cannot feed baselines
run differential_corpus_portable env RT_OS=portable CAIMAN_DIFF_SCRATCH="$REPO/scratch/diff_c_portable" bash -c 'cd prototype && cargo test --release --test diff_c --color never'
# 2c. short seeded fuzz run (lane 026): 300 generated programs through the AST interpreter and the MIR executor, the C backend
# (-O0 and -O2, plain) on every 12th; the sanitizer builds and the long run are manual (tools/fuzz/run.py). Fixed seeds.
run fuzz_tools_tests python3 tools/fuzz/test_fuzz.py
run prof_tool_tests python3 tools/test_prof.py
run merge_predictions_tests python3 tools/test_merge_predictions.py   # lane 193 (B-262)
# the helper tools' own tests (lane 910; gate lines lane 929, B-2257): the steps of the same names in tools/cheap_steps.sh, same commands.
# cheap_steps_tests is the whole self-test (about 2 minutes, GATE_FAST=1 or not): env -u drops a CHEAP_STEPS_NESTED left in the
# caller's shell, which would make the self-test skip its seeded-red checks and still pass.
run cheap_steps_tests env -u CHEAP_STEPS_NESTED python3 tools/test_cheap_steps.py
run core_map_tests python3 tools/test_core_map.py
run printed_sweep_tests python3 tools/test_printed_sweep.py
run labels_check bash -c 'python3 tools/labels_check.py && python3 tools/labels_check.py --self-test'
run labels_tests python3 tools/test_labels.py
run tour_check bash tools/check_tour.sh
# the second load generator under bench/ (std only, no network): its unit tests (golden request bytes, murmur2 vectors, key spread, per-partition
# verification) and clippy with warnings as errors (lane 410, B-950)
loadgen2_tests() {
  local m=bench/loadgen2/Cargo.toml
  cargo test --manifest-path "$m" --color never || return 1
  cargo clippy --manifest-path "$m" --all-targets --color never -- -D warnings
}
run loadgen2_tests loadgen2_tests
run fuzz_short bash -c '(cd prototype && cargo build --release --color never -q) && FUZZ_SAN_O0_EVERY=0 FUZZ_SAN_O2_EVERY=0 python3 tools/fuzz/run.py --seeds 9000..9299 --c-every 12 --keep "'"$LOGS"'/fuzz_bugs" --fail-on-bug'

# 2d. arena soundness search (lane 110): generated programs through the checker and, when accepted, the ASan+UBSan C build
# (tools/arena_fuzz). Fails on a BUG outside tools/arena_fuzz/known_bad.txt, on a ledger row that stopped being BUG, on a
# form the generator misses, or over 300 s. GATE_FAST=1 runs the fast seed set (150 programs), else the full one (900).
# The interpreter and the MIR executor carry the arena guard by default (ARENA_SOUNDNESS_DESIGN.md section 4): the release binary is the guarded one.
run arena_fuzz_tests python3 tools/arena_fuzz/test_arena_fuzz.py
run arena_fuzz bash -c '(cd prototype && cargo build --release --color never -q) && python3 tools/arena_fuzz/run.py --gate "$([ "${GATE_FAST:-0}" = 1 ] && echo fast || echo full)"'

# 3. broker K and D (N informational)
if [ "${GATE_FAST:-0}" = 1 ]; then
  line SKIP broker_K_D "GATE_FAST=1: broker/run_all.sh not run"
else
  gate_attempt broker "$(gate_step_limit)" bash broker/run_all.sh
  rc=$ATT_RC; t0=$(( $(date +%s) - ATT_SECS )); gate_record broker "$ATT_SECS"
  k=$(grep -c '^K: PASS' "$LOGS/broker.log"); d=$(grep -c '^D: PASS' "$LOGS/broker.log"); b=$(grep -c '^B: PASS' "$LOGS/broker.log")
  if [ $rc -eq 0 ] && [ "$k" = 1 ] && [ "$d" = 1 ] && [ "$b" = 1 ]; then
    line PASS broker_K_D "${ATT_SECS}s"
  elif [ $rc -eq 124 ]; then
    line TIMEOUT broker_K_D "no end within $(gate_step_limit)s, see scratch/gate/broker.log"; FAILED=1
  else
    line FAIL broker_K_D "rc=$rc, see scratch/gate/broker.log"; FAILED=1
  fi
  line INFO broker_N "$(grep '^N:' "$LOGS/broker.log" | tail -1)"
fi

# 3b. broker K and D on the portable rt_os (same programs, portable runtime text; emitted by RT_OS=portable)
if [ "${GATE_FAST:-0}" = 1 ]; then
  line SKIP broker_K_D_portable "GATE_FAST=1: broker/run_all.sh not run"
else
  gate_attempt broker_portable "$(gate_step_limit)" env RT_OS=portable bash broker/run_all.sh
  rc=$ATT_RC; gate_record broker_portable "$ATT_SECS"
  k=$(grep -c '^K: PASS' "$LOGS/broker_portable.log"); d=$(grep -c '^D: PASS' "$LOGS/broker_portable.log")
  if [ $rc -eq 0 ] && [ "$k" = 1 ] && [ "$d" = 1 ]; then
    line PASS broker_K_D_portable "${ATT_SECS}s"
  elif [ $rc -eq 124 ]; then
    line TIMEOUT broker_K_D_portable "no end within $(gate_step_limit)s, see scratch/gate/broker_portable.log"; FAILED=1
  else
    line FAIL broker_K_D_portable "rc=$rc, see scratch/gate/broker_portable.log"; FAILED=1
  fi
fi

# 4. word cap
words=$(cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w)
if [ "$words" -le 9000 ]; then line PASS word_cap "$words of 9000"; else line FAIL word_cap "$words of 9000"; FAILED=1; fi

# 5. decisions index: regenerate, must equal the file in the tree, and be stable on a second run
idx_check() {
  python3 tools/decisions_index.py >"$LOGS/idx1.md" || return 1
  python3 tools/decisions_index.py >"$LOGS/idx2.md" || return 1
  cmp -s "$LOGS/idx1.md" "$LOGS/idx2.md" || { echo "not idempotent"; return 1; }
  cmp -s "$LOGS/idx1.md" DECISIONS_INDEX.md || { echo "DECISIONS_INDEX.md is stale: run python3 tools/decisions_index.py > DECISIONS_INDEX.md"; return 1; }
}
run decisions_index idx_check

# 6. core map (DECISIONS 103.2): every public std function has an entry, a test id and a baseline field; CORE_MAP.json and
# docs/generated/CORE_MAP.md equal a fresh generation made in a temporary directory, so the step writes no tracked file and
# prints the stale file itself (lane 929, B-2255; the cheap step core_map runs the same two commands)
core_map_check() {
  python3 tools/core_map.py --check || return 1
  python3 tools/core_map.py --check-generated || return 1
}
run core_map core_map_check

# 6'. bench core (lane 049, DECISIONS 103.50): the writer, reason codes, ratchet and graph diff on fixtures; then every row of bench/core
# is measured (release C, instructions:u) and compared with the committed baselines: a rise of more than max(3 percent, 50
# instructions) fails (an improvement is printed; `core_map.py baselines --from <results> --write` records it). A host without the
# PMU measures through callgrind (slower, same numbers); rows of another metric source or gcc major are rebase-needed and skipped.
run bench_core_python python3 -W ignore tools/test_bench_core.py
bench_ratchet() {
  local bin=prototype/target/release/caiman-proto
  [ -x "$bin" ] || return 1
  "$bin" bench bench/core -j 4 --out "$LOGS/bench_results.json" >"$LOGS/bench_ratchet.out" 2>&1 || { tail -30 "$LOGS/bench_ratchet.out"; return 1; }
  python3 tools/core_map.py baselines --from "$LOGS/bench_results.json"
}
run bench_ratchet bench_ratchet

# 6a. coverage matrix (lane 040, DECISIONS 103.22): the universe comes from the calculus and the error codes; the runner index is
# regenerated and must equal the committed one; BLOCKING = a new rule, code or public function without a unit test, and the
# empty-cell ratchet (tools/matrix_baseline.json); the seeded tests show both rules fire. REPORTING = the counts, next to the kill rate.
matrix_check() {
  python3 tools/test_matrix_gen.py || return 1
  python3 tools/matrix_gen.py --merge-index "$RUNNER_N" || return 1
  git diff --quiet -- prototype/tests/test_index.jsonl prototype/tests/rule_mutations.json || { echo "test_index.jsonl or rule_mutations.json is stale: run python3 tools/matrix_gen.py --refresh-index and commit"; return 1; }
  python3 tools/matrix_gen.py --check || return 1
}
# the index refresh is RUNNER_N steps (lane 462), each the raw runner records of one shard; coverage_matrix merges them
for k in $(seq 1 "$RUNNER_N"); do
  run "matrix_index_${k}of${RUNNER_N}" python3 tools/matrix_gen.py --refresh-index-shard "${k}/${RUNNER_N}" --bin "$RUNNER_BIN"
done
run coverage_matrix matrix_check

# 6b. language guide examples (lane 028): every examples/guide program runs in the interpreter and in C and matches its .expected
run guide_examples bash tools/guide_check.sh
run recipes_selftest python3 tools/check_recipes.py --self-test   # lane 312 (QS-021)
run recipes_check python3 tools/check_recipes.py --check
# 6a. layers as a checkable property (lane 045, SIMPLICITY_DOCTRINE section 7): the vocabulary of every layer 0 to 3 diagnostic
# (child-test programs and 20 one-token mutants each) and the child-test scores against baseline.tsv; seeded violations fail.
run layer_check_seeded bash tools/test_layer_check.sh
run layer_check bash tools/layer_check.sh
# 6a. complexity ratchet (lane 045): keywords, contextual words, grammar productions, error codes and warnings may not grow past
# tools/layers/complexity_counts.tsv; a raise needs a decision id in its commit message (checked against main when it exists).
ratchet_check() {
  python3 tools/complexity_ratchet.py --self-test || return 1
  if git rev-parse --verify -q main >/dev/null; then python3 tools/complexity_ratchet.py --git "$(git merge-base main HEAD)"; else python3 tools/complexity_ratchet.py; fi
}
run complexity_ratchet ratchet_check

# 6b. board, backlog and docs (lane 031): BOARD.md covers every lane, BACKLOG.md is well formed, DOCS_MAP is complete, headers lint
docs_check_all() {
  python3 tools/board.py --self-test >/dev/null 2>&1 || { echo "board.py self-test failed"; return 1; }
  python3 tools/board.py --check || return 1
  python3 tools/backlog_check.py --self-test >/dev/null 2>&1 || { echo "backlog_check.py self-test failed"; return 1; }
  python3 tools/backlog_check.py || return 1
  # backlog tool (Stream, Category, Pri; the rule table; the views report): tests on a fixture, stale report fails
  python3 tools/backlog_rules.py --self-test >/dev/null 2>&1 || { echo "backlog_rules.py self-test failed"; return 1; }
  python3 tools/test_backlog.py >/dev/null 2>&1 || { echo "test_backlog.py failed (run it for the output)"; return 1; }
  python3 tools/backlog.py report --check || return 1
  python3 tools/docs_check.py || return 1
  python3 tools/docs_lint.py --self-test >/dev/null 2>&1 || { echo "docs_lint.py self-test failed"; return 1; }
  python3 tools/docs_lint.py || return 1
  # lane 032: links resolve; no new .md at the root outside the allow-list (seeded in the self-test)
  python3 tools/links_check.py --self-test >/dev/null 2>&1 || { echo "links_check.py self-test failed"; return 1; }
  python3 tools/links_check.py || return 1
  python3 tools/docs_move.py --self-test >/dev/null 2>&1 || { echo "docs_move.py self-test failed"; return 1; }
  python3 tools/docs_move.py --check || return 1
}
run docs_board_backlog docs_check_all

# 6c. pipeline contract (PIPELINE_OPERATING_MODEL section 5): .claude/workflows/pipelines.json against the workflow files (meta, agents <= 9,
# node --check, no unregistered file) and the schemas; the checker and the state tool run their seeded self-tests first
pipeline_contract_check() {
  python3 tools/pipeline_check.py --self-test >/dev/null 2>&1 || { echo "pipeline_check.py self-test failed (run it for the output)"; return 1; }
  python3 tools/pipeline_state.py --self-test >/dev/null 2>&1 || { echo "pipeline_state.py self-test failed (run it for the output)"; return 1; }
  python3 tools/pipeline_check.py || return 1
  # the operator-run tools of model section 6 (render documents from stage output, fetch the source, check merge scope) and the launcher: seeded self-tests
  python3 tools/pipeline_render.py --self-test >/dev/null 2>&1 || { echo "pipeline_render.py self-test failed (run it for the output)"; return 1; }
  python3 tools/fetch_source.py --self-test >/dev/null 2>&1 || { echo "fetch_source.py self-test failed (run it for the output)"; return 1; }
  python3 tools/merge_check.py --self-test >/dev/null 2>&1 || { echo "merge_check.py self-test failed (run it for the output)"; return 1; }
  bash tools/test_launch_lane.sh >/dev/null 2>&1 || { echo "test_launch_lane.sh failed (run it for the output)"; return 1; }
  # everything a lane reads as instructions (G1 bundle): the shared lane rules must stay clean for the scanner
  python3 tools/goal_scan.py lanes/COMMON.md >/dev/null 2>&1 || { echo "goal_scan.py flags lanes/COMMON.md (run it for the output)"; return 1; }
  # goal_scan.py (lane goal files: deterministic deny scan before launch); its self-test also fails when the deny-pattern copies in plan-write.js and implement-wave.js drift
  python3 tools/goal_scan.py --self-test >/dev/null 2>&1 || { echo "goal_scan.py self-test failed (run it for the output)"; return 1; }
  # the real goal-file corpus must stay clean (advisory screen, zero false positives; the two old known lines are in tools/goal_scan_allow.txt)
  python3 tools/goal_scan.py lanes/queue/*.md >/dev/null 2>&1 || { echo "goal_scan.py flags a goal file in lanes/queue (run it for the output)"; return 1; }
}
run pipeline_contract pipeline_contract_check

# 7. git status (informational)
if [ -z "$(git status --porcelain --untracked-files=no)" ]; then line INFO git_status "clean"; else line INFO git_status "tracked files modified"; fi

gate_summary
echo "runtime: $(( $(date +%s) - START ))s"
if [ $FAILED -eq 0 ]; then echo "GATE: PASS"; else echo "GATE: FAIL"; fi
exit $FAILED
