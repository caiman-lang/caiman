#!/usr/bin/env bash
# Five seeded mutants, inside the Linux container (tools/container/run.sh): each one takes one fix of train T69's gated head out
# of prototype/src and runs the gate step of the test target that pins that fix, with the step runner of the gate
# (tools/gate_lib.sh, sourced, not changed). The same steps run first on the unchanged tree.
# A mutant is the diff `git diff <before> <fix> -- prototype/src` applied in reverse; the commit ids are those of this
# repository's history (docs/plans/MERGE_TRAINS.md, section T69). A diff that no longer applies is printed STALE and fails.
# Expected, from the laptop's records (docs/plans/LINUX_VM_RECORD.md section 6 names each source): PASS on the unchanged
# tree (gate G-T69 on 1bb1a5d5c), FAIL on every mutant.
# Output: one `CLEAN` line and one `MUTANT` line per row with the verdict, the counts of the cargo result line and the names
# of the failing tests, then `MUTANTS: SAME` (every verdict is the expected one) or `MUTANTS: DIFFERENT`. Exit 1 unless SAME.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$REPO" || exit 2
[ "$(uname -s)" = Linux ] || { echo "mutants.sh runs inside the Linux container (tools/container/run.sh)" >&2; exit 2; }
[ -z "$(git status --porcelain -- prototype/src)" ] || { echo "mutants.sh: prototype/src has local changes" >&2; exit 2; }
OUT="${CAIMAN_VM_OUT:-$REPO/scratch/mutants}"
LOGS="$REPO/scratch/gate"
mkdir -p "$OUT" "$LOGS"
: >"$LOGS/steps.tsv"
exec > >(tee "$OUT/mutants.log") 2>&1
ulimit -c 0
FAILED=0
export GATE_STEP_TIMEOUT="${GATE_STEP_TIMEOUT:-900}"
. "$REPO/tools/gate_lib.sh"

# id | test target | commit before the fix | last commit of the fix | what the fix is
ROWS='M1|mir_ops_exit_var_arg_593|24252f777^|24252f777|ruling 118.62: mir_lower charges a var argument tick where its TakeVar runs
M2|leak_588|d42bf1f5e|0f4d8dc3e|lane 588 D1: a statement value is a read position (cgen stmt_raw)
M3|leak_589|4fa097e28^|4fa097e28|lane 589 D1 and D2: a late var read is retained through a marker (cgen)
M4|leak_592|0c5dcfd18|123018733|lane 592 D2 and D3: templower binds an inert operand first (templower, types)
M5|leak_591|980094be3^|980094be3|lane 591 D1 and D2: == and != free the operands only they hold (cgen)'

counts() { grep '^test result' "$LOGS/$1.log" | tail -1 | sed 's/^test result: //; s/; 0 ignored.*//'; }
failing() { grep -E '^test .* \.\.\. FAILED$' "$LOGS/$1.log" | sed 's/^test //; s/ \.\.\. FAILED$//' | sort | tr '\n' ' '; }

echo "mutants: commit $(git rev-parse HEAD), $(uname -m), $(gcc --version | head -1), $(rustc --version)"
SAME=1
while IFS='|' read -r id target before fix what; do
  if run "clean_test_$target" bash -c "cd prototype && cargo test --test $target --color never"; then v=PASS; else v=FAIL; SAME=0; fi
  echo "CLEAN  $id test_$target $v ($(counts "clean_test_$target")) expected PASS"
done <<<"$ROWS"
while IFS='|' read -r id target before fix what; do
  git diff "$before" "$fix" -- prototype/src >"$OUT/$id.patch"
  sum=$(sha256sum "$OUT/$id.patch" | cut -c1-16)
  if [ ! -s "$OUT/$id.patch" ] || ! git apply -R --check "$OUT/$id.patch" 2>"$OUT/$id.apply.err"; then
    echo "MUTANT $id test_$target STALE (the diff $before..$fix does not apply in reverse, see $id.apply.err) expected FAIL"; SAME=0; continue
  fi
  git apply -R "$OUT/$id.patch"
  if run "${id}_test_$target" bash -c "cd prototype && cargo test --test $target --color never"; then v=PASS; SAME=0; else v=FAIL; fi
  echo "MUTANT $id test_$target $v ($(counts "${id}_test_$target")) expected FAIL; patch sha256 $sum, $(git diff --shortstat -- prototype/src | sed 's/^ //'); $what"
  echo "       failing: $(failing "${id}_test_$target")"
  failing "${id}_test_$target" | tr ' ' '\n' | sed '/^$/d' >"$OUT/$id.failing.txt"
  git checkout -q -- prototype/src
  [ -z "$(git status --porcelain -- prototype/src)" ] || { echo "mutants.sh: prototype/src not restored after $id" >&2; exit 2; }
done <<<"$ROWS"
# the unchanged tree again, so the last build in the container is the real one
run clean_rebuild bash -c 'cd prototype && cargo build --color never' >/dev/null || SAME=0
mkdir -p "$OUT/logs" && cp "$LOGS"/*.log "$OUT/logs"/ 2>/dev/null || true
if [ $SAME -eq 1 ]; then echo "MUTANTS: SAME"; exit 0; else echo "MUTANTS: DIFFERENT"; exit 1; fi
