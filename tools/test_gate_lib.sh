#!/usr/bin/env bash
# Seeded tests for tools/gate_lib.sh (lane 069, G5): a hung step ends as TIMEOUT, and every failing or flaky step fails once with no retry.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
REPO="$HERE"; LOGS="$T/logs"; mkdir -p "$LOGS"
GATE_STEP_TIMEOUT=3; GATE_LOAD_FACTOR=1
. "$HERE/tools/gate_lib.sh"
bad=0
expect() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else echo "FAIL $1"; bad=1; fi
}
count_file() { cat "$T/$1" 2>/dev/null | wc -l; }

out=$(run passes true); expect "pass is PASS" "$([[ $out == PASS*passes* ]] && echo ok)"

out=$(run fail_once bash -c "echo x >>$T/n_fail; exit 1"); expect "failure is FAIL" "$([[ $out == FAIL*fail_once* ]] && echo ok)"
expect "failure is run once" "$([ "$(count_file n_fail)" = 1 ] && echo ok)"

start=$(date +%s); out=$(run hangs sleep 120); el=$(( $(date +%s) - start ))
expect "a hang is a TIMEOUT line" "$([[ $out == TIMEOUT*hangs* ]] && echo ok)"
expect "a hang ends near the limit (${el}s)" "$([ $el -lt 20 ] && echo ok)"

FAILED=0
run flaky_once bash -c "echo x >>$T/n_once; [ \$(wc -l <$T/n_once) -ge 2 ]" >"$T/flaky.out"
out=$(cat "$T/flaky.out")
expect "seeded flaky step emits FAIL" "$([[ $out == FAIL*flaky_once* ]] && echo ok)"
expect "seeded flaky step never emits retry-pass or PASS" "$([[ $out != *FLAKE"-"PASS* && $out != PASS* ]] && echo ok)"
expect "seeded flaky step runs exactly once" "$([ "$(count_file n_once)" = 1 ] && echo ok)"
expect "FAILED is set to 1 by seeded flaky step" "$([ "$FAILED" = 1 ] && echo ok)"

FAILED=0
f() { return 0; }
run a_function f >/dev/null; expect "a shell function can be a step" "$([ $FAILED = 0 ] && echo ok)"
run fail_twice false >/dev/null
expect "FAILED is set by a failing step" "$([ $FAILED = 1 ] && echo ok)"

expect "summary lists slowest steps" "$([[ $(gate_summary) == *slowest* ]] && echo ok)"
exit $bad
