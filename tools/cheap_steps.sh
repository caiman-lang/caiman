#!/usr/bin/env bash
# The gate steps that take seconds, run before a lane or a train is called ready (lane 357, B-1096, B-1185, DECISIONS 117.357).
# One line per step in the format of tools/gate.sh, then `CHEAP: PASS` or `CHEAP: FAIL`; exit 1 on any FAIL. Every step runs even after a FAIL.
#   bash tools/cheap_steps.sh              the default set: each step took 60 s or less when lane 357 measured it; lane 910 added the helper
#                                          tools' tests (cheap_steps_tests, core_map_tests, printed_sweep_tests, labels_check, labels_tests)
#   bash tools/cheap_steps.sh --matrix     adds coverage_matrix (rewrites the index files: commit them; ~6,600 s at load (6,589-6,755 s in 380a/383a), so not default)
#   bash tools/cheap_steps.sh --leaks      adds leaks_baseline (cargo test --release over the whole runner corpus; heavy, see the brief)
#   bash tools/cheap_steps.sh --list       print the steps and their commands, one step per line, joined by " && "; run nothing
#   bash tools/cheap_steps.sh --only a,b   run only the named steps (re-run one failing step); a list with no step name (`,`, a space) exits 2
#   bash tools/cheap_steps.sh --lane NNN   lane mode (lane 547): in step docs_board_backlog a `board.py --check` failure whose every problem line
#                                          names only lane NNN (or NNNa, NNNb ...) and a column Title, Pri or Validator becomes a printed note
#                                          and the step goes on (BOARD.md is written by the train). Also on with CHEAP_LANE=NNN, or on a branch
#                                          named lane/NNN-... Any other problem line stays a FAIL. The gate and the train never use the mode.
#                                          CHEAP_LANE on a main or train/ branch, or naming another lane than a lane/NNN- branch, exits 2 (lane 557).
#                                          In lane mode a missing caiman-proto makes unchecked_guard_seeded a printed SKIP, not a FAIL (lane 557).
#   CHEAP_STEP_TIMEOUT=N                   seconds each command of a step may run (lane 557): an integer, 0 = no limit. Default 900, 3600 for leaks_baseline,
#                                          and 7200 for coverage_matrix. A command that hits it ends its step as FAIL (rc=124) and the rest run.
# Left out of the default set on purpose: recipes_check (python3 tools/check_recipes.py --check) took 83 s the first time because it builds
# the release binary, 3 s after; run it by hand when a recipe changes. This script is not itself a gate step; its self-test is one (lane 929):
# tools/test_cheap_steps.py fails when a command here no longer appears in tools/gate.sh (lane 929 emptied GATE_EXCEPTIONS and NOT_IN_GATE).
# Needs a built caiman-proto for unchecked_guard_seeded and coverage_matrix: CAIMAN_BIN, else prototype/target/debug, else target/release.
# CHEAP_ROOT=<dir> runs the steps on another checkout (the self-test uses it on a scratch copy); logs go to scratch/cheap/*.log.
set -u
REPO="${CHEAP_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)}"
cd "$REPO" || exit 2
# lane 910: CHEAP_STEPS_NESTED is set when this run is a child of another cheap run (see cheap_steps_tests). Lane 920 (B-2258): its value is the
# token of the parent (an absolute path of scratch/cheap/run-<pid>.token, holding the parent's pid, removed when the parent ends). A value
# that names no running cheap run (a leak from a shell, a stale token) is refused with exit 2: never ignored, never a silent SKIP.
NESTED_IN=""
if [ -n "${CHEAP_STEPS_NESTED:-}" ]; then
  _tok="$CHEAP_STEPS_NESTED"
  _ppid="" _pnonce=""
  if [[ "$_tok" == /* && -f "$_tok" ]]; then
    read -r _ppid _pnonce < "$_tok" 2>/dev/null || true
  fi
  if [[ ! "$_ppid" =~ ^[0-9]+$ ]] || [ -z "$_pnonce" ] || [ "$_pnonce" != "${CHEAP_STEPS_NONCE:-}" ] || ! kill -0 "$_ppid" 2>/dev/null; then
    echo "cheap_steps.sh: CHEAP_STEPS_NESTED=$_tok names no running cheap run (its token/nonce is missing, mismatched, or its pid is not running); unset it" >&2
    exit 2
  fi
  NESTED_IN="$_tok"
fi

MATRIX=0 LEAKS=0 LIST=0 ONLY="" LANE=""
LANE_RE='^[0-9]{3}$'  # a lane id; a letter suffix (547b) is read as its lane 547
while [ $# -gt 0 ]; do
  case "$1" in
    --matrix) MATRIX=1 ;;
    --leaks) LEAKS=1 ;;
    --list) LIST=1 ;;
    --lane) shift; LANE="${1:-}"; [[ "$LANE" =~ $LANE_RE ]] || { echo "cheap_steps.sh: --lane needs a three-digit lane id" >&2; exit 2; } ;;
    --only) shift; ONLY="${1:-}"; [ -n "$ONLY" ] || { echo "cheap_steps.sh: --only needs a step name" >&2; exit 2; } ;;
    -h|--help) awk 'NR>1{if(!/^#/)exit; print}' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "cheap_steps.sh: unknown option $1" >&2; exit 2 ;;
  esac
  shift
done

# CHEAP_STEP_TIMEOUT (lane 557, B-1314): seconds per command; set but not an integer of 0 or more is refused. Empty counts as not set.
if [ -n "${CHEAP_STEP_TIMEOUT:-}" ]; then
  case "$CHEAP_STEP_TIMEOUT" in *[!0123456789]*) _bad=1 ;; *) _bad=0 ;; esac # explicit digits: a locale may let [0-9] match other scripts' digits
  [ "$_bad" = 0 ] || { echo "cheap_steps.sh: CHEAP_STEP_TIMEOUT needs a number of seconds (an integer of 0 or more, 0 = no limit), got '$CHEAP_STEP_TIMEOUT'" >&2; exit 2; }
fi

# Lane mode (lane 547): --lane NNN, else CHEAP_LANE=NNN, else the branch lane/NNN-... of the checkout. A train, gate or main checkout has none
# of the three, so the default stays strict. CHEAP_LANE set to something that is not an id on a non-lane branch is refused, never ignored.
# Lane 557 (B-1927): a CHEAP_LANE id is also refused on a main or train/ branch (a shell that inherited a lane's value would soften the check)
# and on a lane/NNN- branch of another id; `--lane NNN` on the command line is the deliberate way and is not checked.
if [ -z "$LANE" ]; then
  LANE_BRANCH=$(git -C "$REPO" symbolic-ref --short -q HEAD 2>/dev/null || true)
  LANE_BRANCH_RE='^lane/([0-9]{3})[a-z]?-'
  if [[ -n "${CHEAP_LANE:-}" && "${CHEAP_LANE}" =~ $LANE_RE ]]; then
    if [ "$LANE_BRANCH" = main ] || [[ "$LANE_BRANCH" == train/* ]]; then
      echo "cheap_steps.sh: CHEAP_LANE=$CHEAP_LANE is set on branch $LANE_BRANCH; unset it (lane mode is for lane branches; pass --lane NNN to mean it)" >&2; exit 2
    elif [[ "$LANE_BRANCH" =~ $LANE_BRANCH_RE && "${BASH_REMATCH[1]}" != "$CHEAP_LANE" ]]; then
      echo "cheap_steps.sh: CHEAP_LANE=$CHEAP_LANE does not match branch $LANE_BRANCH (lane ${BASH_REMATCH[1]}); unset it or pass --lane NNN" >&2; exit 2
    fi
    LANE="$CHEAP_LANE"
  elif [[ "$LANE_BRANCH" =~ $LANE_BRANCH_RE ]]; then LANE="${BASH_REMATCH[1]}"
  elif [ -n "${CHEAP_LANE:-}" ]; then echo "cheap_steps.sh: CHEAP_LANE needs a three-digit lane id (or run on a lane/NNN- branch)" >&2; exit 2
  fi
fi

BIN="${CAIMAN_BIN:-}"
if [ -z "$BIN" ]; then
  for c in prototype/target/debug/caiman-proto prototype/target/release/caiman-proto; do [ -x "$c" ] && { BIN="$c"; break; }; done
fi
BIN="${BIN:-prototype/target/debug/caiman-proto}"

# step_cmds NAME: the commands of a step, one per line, run in order; the first failing command ends the step.
# Each python3 or bash command is the text of its gate.sh step (tools/test_cheap_steps.py checks that), up to a --bin or --git argument.
step_cmds() {
  case "$1" in
    platform_boundary) echo 'python3 tools/check_platform.py' ;;
    platform_rule_seeded) echo 'bash tools/test_check_platform.sh' ;;
    unchecked_guard_seeded) echo 'bash tools/test_unchecked_guard.sh' ;;
    decisions_index)
      echo 'python3 tools/decisions_index.py | cmp - DECISIONS_INDEX.md'
      echo 'python3 tools/decisions_index.py | cmp - DECISIONS_INDEX.md' ;; # twice: the gate also checks that two runs agree
    core_map) # lane 908 (B-1315): a stale file is a FAIL and nothing is rewritten; --check-generated compares a temporary generation
      echo 'python3 tools/core_map.py --check'
      echo 'python3 tools/core_map.py --check-generated' ;;
    complexity_ratchet)
      echo 'python3 tools/complexity_ratchet.py --self-test'
      echo 'if git rev-parse --verify -q main >/dev/null; then python3 tools/complexity_ratchet.py --git "$(git merge-base main HEAD)"; else python3 tools/complexity_ratchet.py; fi' ;;
    docs_board_backlog)
      echo 'python3 tools/docs_check.py'
      echo 'python3 tools/docs_lint.py --self-test'
      echo 'python3 tools/docs_lint.py'
      echo 'python3 tools/links_check.py --self-test'
      echo 'python3 tools/links_check.py'
      echo 'python3 tools/docs_move.py --self-test'
      echo 'python3 tools/docs_move.py --check' ;;
    coverage_matrix)
      echo 'python3 tools/test_matrix_gen.py'
      echo 'python3 tools/matrix_gen.py --refresh-index --bin "$BIN"'
      echo 'git diff --quiet -- prototype/tests/test_index.jsonl prototype/tests/rule_mutations.json'
      echo 'python3 tools/matrix_gen.py --check' ;;
    leaks_baseline) echo 'cd prototype && cargo test --release --test leaks_baseline' ;;
    # lane 910 (B-1318, B-1448, B-1990, B-2111): the helper tools' own tests; each takes 26 s or less (test_cheap_steps.py is the longest).
    # cheap_steps_tests is skipped inside a nested cheap run (CHEAP_STEPS_NESTED, set for every child): the self-test runs cheap_steps itself.
    cheap_steps_tests) echo 'python3 tools/test_cheap_steps.py' ;;
    core_map_tests) echo 'python3 tools/test_core_map.py' ;;
    printed_sweep_tests) echo 'python3 tools/test_printed_sweep.py' ;; # reads git ls-files *.cm: the self-test sets GIT_DIR on its scratch copies
    labels_check)
      echo 'python3 tools/labels_check.py'
      echo 'python3 tools/labels_check.py --self-test' ;;
    labels_tests) echo 'python3 tools/test_labels.py' ;;
    tour_check) echo 'bash tools/check_tour.sh --self-test && bash tools/check_tour.sh' ;;
    *) return 1 ;;
  esac
}

STEPS="platform_boundary platform_rule_seeded unchecked_guard_seeded decisions_index core_map complexity_ratchet docs_board_backlog cheap_steps_tests core_map_tests printed_sweep_tests labels_check labels_tests tour_check"
[ "$MATRIX" = 1 ] && STEPS="$STEPS coverage_matrix"
[ "$LEAKS" = 1 ] && STEPS="$STEPS leaks_baseline"
if [ -n "$ONLY" ]; then
  STEPS=$(echo "$ONLY" | tr ',' ' ')
  [ -n "${STEPS//[[:space:]]/}" ] || { echo "cheap_steps.sh: --only needs a step name" >&2; exit 2; } # lane 557, B-1313: `,` or a space is no step
  for s in $STEPS; do step_cmds "$s" >/dev/null || { echo "cheap_steps.sh: unknown step $s" >&2; exit 2; }; done
fi

if [ "$LIST" = 1 ]; then
  for s in $STEPS; do
    joined=""
    while IFS= read -r c; do joined="${joined:+$joined && }$c"; done < <(step_cmds "$s")
    printf '%s\t%s\n' "$s" "$joined"
  done
  exit 0
fi

LOGS="$REPO/scratch/cheap"
mkdir -p "$LOGS"
FAILED=0
START=$(date +%s)
line() { printf '%-5s %s%s\n' "$1" "$2" "${3:+ ($3)}"; } # the format of tools/gate.sh

# own_board_rows_only LANE FILE: 0 when FILE (the output of `board.py --check`) has at least one problem line and every line is either a
# `board: lane NNN[a-z]?: <Lane|Title|Pri|Validator> differs (...)` or `board: lane NNN[a-z]? missing from BOARD.md` of this lane or the closing "BOARD.md is stale" line (lane 547, B-2110).
own_board_rows_only() {
  local id="$1" f="$2" n=0 ln re_diff="^board: lane ${1}[a-z]?: (Lane|Title|Pri|Validator) differs " re_miss="^board: lane ${1}[a-z]? missing from BOARD\.md$"
  while IFS= read -r ln || [ -n "$ln" ]; do # the last line counts even without a newline
    case "$ln" in
      "BOARD.md is stale: run python3 tools/board.py --write and commit") ;;
      *) [[ "$ln" =~ $re_diff || "$ln" =~ $re_miss ]] || return 1; n=$((n + 1)) ;;
    esac
  done <"$f"
  [ "$n" -gt 0 ]
}

TIMED_OUT=0
# run_limited LIMIT CMD: run CMD in a child bash under timeout (the command and its children end together; a term-proof one gets KILL after 10 s).
# Sets TIMED_OUT=1 when the limit ended it (rc 124, or 137 after the KILL, and at least LIMIT seconds elapsed); returns the command's rc, 124 then.
run_limited() {
  local limit="$1" t0=$SECONDS rc=0
  TIMED_OUT=0
  timeout -k 10 "$limit" bash -c "$2" || rc=$?
  if [ "$limit" -gt 0 ] && { [ $rc -eq 124 ] || [ $rc -eq 137 ]; } && [ $((SECONDS - t0)) -ge "$limit" ]; then TIMED_OUT=1; rc=124; fi
  return $rc
}

run_step() { # name: commands in order, stop at the first failure; output to $LOGS/name.log
  local name="$1" t0 cmd rc=0 notes=() limit timed_out=0
  case "$name" in coverage_matrix) limit=7200 ;; leaks_baseline) limit=3600 ;; *) limit=900 ;; esac
  [ -n "${CHEAP_STEP_TIMEOUT:-}" ] && limit=$((10#$CHEAP_STEP_TIMEOUT))
  t0=$(date +%s)
  : >"$LOGS/$name.log"
  export REPO BIN CAIMAN_PROTO="$BIN"
  while IFS= read -r cmd; do
    echo "+ $cmd" >>"$LOGS/$name.log"
    if [ -n "$LANE" ] && [ "$cmd" = 'python3 tools/board.py --check' ]; then
      local out="$LOGS/$name.board.out" brc=0
      run_limited "$limit" "$cmd" >"$out" 2>&1 || brc=$?
      cat "$out" >>"$LOGS/$name.log"
      if [ $brc -ne 0 ]; then
        if [ $TIMED_OUT = 1 ]; then rc=$brc; timed_out=1; break
        elif own_board_rows_only "$LANE" "$out"; then
          if grep -qE "^board: lane ${LANE}[a-z]? missing from BOARD\.md$" "$out"; then
            notes+=("note: board row of lane $LANE missing from BOARD.md (BOARD.md is written by the train)")
          fi
          if grep -qE "^board: lane ${LANE}[a-z]?: (Lane|Title|Pri|Validator) differs " "$out"; then
            notes+=("note: board row of lane $LANE differs (BOARD.md is written by the train)")
          fi
        else rc=$brc; break; fi
      fi
      continue
    fi
    run_limited "$limit" "$cmd" >>"$LOGS/$name.log" 2>&1 || { rc=$?; [ $TIMED_OUT = 1 ] && timed_out=1; break; }
  done < <(step_cmds "$name")
  local why=""
  if [ $timed_out = 1 ]; then
    why=" timed out after ${limit}s,"
    echo "TIMEOUT: the command above timed out after ${limit}s (CHEAP_STEP_TIMEOUT) and was ended" >>"$LOGS/$name.log"
  fi
  local secs=$(( $(date +%s) - t0 ))
  if [ $rc -eq 0 ]; then
    line PASS "$name" "${secs}s"
    [ ${#notes[@]} -eq 0 ] || printf '%s\n' "${notes[@]}"
  else
    line FAIL "$name" "${secs}s, rc=$rc,${why} see scratch/cheap/$name.log"
    tail -n 6 "$LOGS/$name.log" | sed 's/^/      /'
    if [ "$name" = docs_board_backlog ] && [ -z "$LANE" ] && grep -q "BOARD.md is stale" "$LOGS/$name.log" 2>/dev/null; then
      echo "      hint: in a lane worktree, pass --lane NNN (or set CHEAP_LANE=NNN) to waive your own lane row; never run python3 tools/board.py --write in a lane (train only, DECISIONS 118.28)"
    fi
    FAILED=1
  fi
}

case "$STEPS" in *unchecked_guard_seeded*|*coverage_matrix*)
  [ -x "$BIN" ] || echo "note: no built caiman-proto at $BIN (steps unchecked_guard_seeded and coverage_matrix need one: cd prototype && cargo build)" ;;
esac
TOKEN="$LOGS/run-$$.token" # lane 920 (B-2258, B-2260): this run's token + nonce, removed on exit; a child that names it is nested
NONCE=$(od -An -N8 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n' || true)
[ -n "$NONCE" ] || NONCE="$$-$(date +%s)-${RANDOM:-0}"
printf '%s %s\n' "$$" "$NONCE" > "$TOKEN"
_PREV_EXIT_CMD=""
_prev_exit_trap=$(trap -p EXIT || true)
if [ -n "$_prev_exit_trap" ]; then
  eval "set -- $_prev_exit_trap"
  _PREV_EXIT_CMD="${3:-}"
fi
_cheap_on_exit() {
  rm -f "$TOKEN"
  [ -z "$_PREV_EXIT_CMD" ] || eval "$_PREV_EXIT_CMD"
}
trap _cheap_on_exit EXIT
export CHEAP_STEPS_NESTED="$TOKEN" CHEAP_STEPS_NONCE="$NONCE" # every step's child sees them: cheap_steps_tests verifies pid + nonce and does not recurse
for s in $STEPS; do
  if [ "$s" = cheap_steps_tests ] && [ -n "$NESTED_IN" ]; then
    line SKIP "$s" "nested cheap run: the self-test runs cheap_steps, so it is not run inside itself (lane 910)"
    continue
  fi
  if [ "$s" = unchecked_guard_seeded ] && [ -n "$LANE" ] && [ ! -x "$BIN" ]; then # lane 557, B-1769: a fresh lane worktree has no build; a train always has one
    line SKIP "$s" "no built caiman-proto at $BIN; set CAIMAN_BIN or build"
    continue
  fi
  run_step "$s"
done
echo "runtime: $(( $(date +%s) - START ))s"
if [ $FAILED -eq 0 ]; then echo "CHEAP: PASS"; else echo "CHEAP: FAIL"; fi
exit $FAILED
