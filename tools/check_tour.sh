#!/usr/bin/env bash
# Runs every example of docs/TOUR.md with the release interpreter and compares stdout+stderr with
# docs/tour_expected/NN.out. Then compares each recorded output block of docs/TOUR.md (the lines after the
# first `$ ` line of the fenced block after its marker, up to the closing fence) with the same NN.out.
# TOUR_MD overrides the document (default docs/TOUR.md), so a test can point at a mutated copy.
# Usage: tools/check_tour.sh [--update]  (--update rewrites the expected files and skips the TOUR.md check).
# Builds prototype/target/release/caiman-proto if it is missing. Exit 0 only if all ten programs and all ten
# TOUR.md blocks match.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
BIN="$REPO/prototype/target/release/caiman-proto"
[ -x "$BIN" ] || (cd "$REPO/prototype" && cargo build --release >/dev/null 2>&1) || { echo "FAIL build"; exit 1; }
UPDATE=0; [ "${1:-}" = "--update" ] && UPDATE=1
TOUR_MD="${TOUR_MD:-$REPO/docs/TOUR.md}"
# The recorded outputs were made with the scheduler trace and the compile notes on (CAIMAN_TRACE=on, as
# docs/spec/LANGUAGE_GUIDE.md section 0 describes); without it the interpreter prints only the plain lines.
export CAIMAN_TRACE=on
# id | extra flags | program (relative to the repo)
TOUR=(
"01||prototype/tests/programs/rule_tests_mat_2_ok_all_variants_no_wild.cm"
"02||prototype/tests/programs/width_int8_add_overflow.cm"
"03||prototype/examples/result_try.cm"
"04||prototype/examples/undeclared_net.cm"
"05||prototype/examples/producer_consumer.cm"
"06||prototype/tests/programs/bytes_2_ok_big_endian_round_trip.cm"
"07||prototype/tests/programs/bytes_9_ok_send_moves_the_buffer.cm"
"08||prototype/tests/programs/arena_budget_3_run_one_byte_over.cm"
"09||prototype/examples/disk_write.cm"
"10|--seed 1|lang-value/class4_scheduling_dependent_test/faulty.cm"
)
# Prints the recorded output block of TOUR_MD for one id (without its `$ ` command line). Exit 3 if the
# marker is missing; exit 0 otherwise.
md_block() {
  awk -v marker="Command and recorded output (\`docs/tour_expected/$1.out\`):" '
    index($0, marker) { want = 1; next }
    want == 1 && /^```/ { want = 2; next }
    want == 2 && /^```/ { found = 1; exit }
    want == 2 && !cmd && /^\$ / { cmd = 1; next }
    want == 2 { print }
    END { exit (found ? 0 : 3) }
  ' "$TOUR_MD"
}
fail=0
for row in "${TOUR[@]}"; do
  IFS='|' read -r id flags prog <<<"$row"
  got="$(cd "$REPO" && "$BIN" $flags "$prog" 2>&1)"
  exp="$REPO/docs/tour_expected/$id.out"
  if [ $UPDATE -eq 1 ]; then printf '%s\n' "$got" >"$exp"; echo "updated $id"; continue; fi
  if [ "$got" == "$(cat "$exp" 2>/dev/null)" ]; then echo "ok   $id $prog"; else echo "FAIL $id $prog"; fail=1; fi
done
[ $UPDATE -eq 1 ] && exit 0
for row in "${TOUR[@]}"; do
  IFS='|' read -r id _ prog <<<"$row"
  exp="$REPO/docs/tour_expected/$id.out"
  block="$(md_block "$id")"; rc=$?
  if [ $rc -eq 0 ] && [ "$block" == "$(cat "$exp" 2>/dev/null)" ]; then echo "ok   md $id $prog"; else echo "FAIL md $id $prog"; fail=1; fi
done
exit $fail
