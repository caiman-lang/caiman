#!/usr/bin/env bash
# Lane 045: seeded failure tests for tools/layer_check.sh. A stub compiler that prints an offending line must make the check
# FAIL (one run per offence kind), a clean stub must PASS the vocabulary part, and a score below the baseline must FAIL.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
fail=0
stub() { # name, stderr line
  printf '#!/usr/bin/env bash\nprintf "%%s\\n" %q >&2\nexit 1\n' "$2" >"$TMP/$1"; chmod +x "$TMP/$1"
}
expect() { # label, expected exit (0|1), stub name, needle that must appear in the report (offences only), sets (default programs_v2)
  LAYER_CHECK_BIN="$TMP/$3" python3 "$HERE/layer_check.py" --per-program 1 --sets "${5:-programs_v2}" --no-scores >"$TMP/out.txt" 2>&1
  local rc=$?
  if { [ "$2" = 0 ] && [ $rc -eq 0 ]; } || { [ "$2" = 1 ] && [ $rc -ne 0 ] && grep -q -- "$4" "$TMP/out.txt"; }; then echo "PASS $1"; else echo "FAIL $1 (exit $rc)"; sed -n 1,4p "$TMP/out.txt"; fail=1; fi
}
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/clean"; chmod +x "$TMP/clean"
stub rule 'error[E1401]: type mismatch: expected Int, found integer (R-TYP-1) at line 2'
stub word 'error: value was moved at line 2'
stub code 'error[E0113]: something at line 2'
stub note 'note: inferred effects of private `f`: []'
stub riverflow 'error: runtime error in riverflow 0 (`main`): integer overflow'
expect "a silent compiler passes" 0 clean ""
expect "rule id in the text fails" 1 rule internal-rule-id
expect "banned word fails" 1 word "term:moved"
expect "code outside the layer fails" 1 code "code-outside-layer:E0113"
expect "note line fails" 1 note note-line
expect "riverflow in a run-time error fails" 1 riverflow "term:riverflow"
# lane 170: the trigger set (B-505). A trigger whose message has a layer 9 term fails; a compiler that gives a trigger another
# code, or none, fails; the real compiler's triggers pass (only when the release build exists).
stub trigword 'error[E1402]: unknown name, the value was moved at line 3'
expect "a layer 9 term in a trigger message fails" 1 trigword "term:moved" triggers
expect "a trigger that produces no code fails" 1 clean "trigger-expected-only" triggers
stub othercode 'error[E1401]: type mismatch at line 3'
expect "a trigger that produces another code fails" 1 othercode "trigger-expected-only" triggers
REAL="$HERE/../prototype/target/release/caiman-proto"
BIN="${LAYER_CHECK_BIN:-${CAIMAN_PROTO:-$REAL}}"
if [ -x "$BIN" ]; then
  ln -s "$BIN" "$TMP/real"
  expect "the real compiler passes every trigger (L0..L4 including manifest-backed W1612)" 0 real "" triggers
  LAYER_CHECK_BIN="$TMP/real" python3 "$HERE/layer_check.py" --sets triggers --no-scores --audit-fix >"$TMP/audit.txt" 2>&1
  if [ $? -eq 0 ] && grep -q "fix audit over" "$TMP/audit.txt"; then
    echo "PASS --audit-fix reports fix counts over triggers"
  else
    echo "FAIL --audit-fix"
    cat "$TMP/audit.txt"
    fail=1
  fi
fi
# B-505: L4 coverage completeness check passes on real CODES.tsv and detects uncovered L4 codes.
python3 - "$HERE" <<'PY'
import sys, importlib.util, os
here = sys.argv[1]
spec = importlib.util.spec_from_file_location("lc", os.path.join(here, "layer_check.py")); lc = importlib.util.module_from_spec(spec); spec.loader.exec_module(lc)
probs, n_trig, n_ex = lc.check_l4_coverage()
assert not probs and n_trig >= 77 and n_ex == 10, (probs, n_trig, n_ex)
bad_codes = dict(lc.CODES)
bad_codes[4] = set(bad_codes[4]) | {"E9999"}
bad_probs, _, _ = lc.check_l4_coverage(codes=bad_codes)
assert any("E9999" in p for p in bad_probs), bad_probs
assert os.path.isfile(os.path.join(here, "layers", "triggers", "L4", "W1612", "caiman.toml"))
print(f"PASS L4 coverage ({n_trig} triggers, {n_ex} exemptions, catches uncovered E9999)")
PY
[ $? -eq 0 ] || fail=1
# a score below the baseline fails
cp "$HERE/../bench/child_test/baseline.tsv" "$TMP/baseline.tsv"
python3 - "$HERE" "$TMP" <<'PY'
import sys, importlib.util, os
here, tmp = sys.argv[1], sys.argv[2]
spec = importlib.util.spec_from_file_location("lc", os.path.join(here, "layer_check.py")); lc = importlib.util.module_from_spec(spec); spec.loader.exec_module(lc)
d = os.path.join(tmp, "bench", "child_test"); os.makedirs(d)
open(os.path.join(d, "baseline.tsv"), "w").write("layer\tpart\tmedian\ttotal\tbar\tpass\tcommit\truns\tscores\nL0\tA\t9\t10\t10\tno\tx\t3\t9,9,9\nL1\tA\t10\t10\t9\tyes\tx\t3\t10,10,10\n")
open(os.path.join(d, "round9.tsv"), "w").write("layer\tpart\tmedian\ttotal\tbar\tpass\tcommit\truns\tscores\nL0\tA\t8\t10\t10\tno\tx\t3\t8,8,8\nL1\tA\t10\t10\t9\tyes\tx\t3\t10,10,10\n")
lc.ROOT = tmp
p, name = lc.score_check()
print("PASS score below the baseline fails" if p else "FAIL score below the baseline was not caught")
sys.exit(0 if p else 1)
PY
[ $? -eq 0 ] || fail=1
exit $fail
