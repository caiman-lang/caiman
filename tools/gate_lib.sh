# Step runner for tools/gate.sh (lane 069, G5). Sourced, never executed. Needs REPO and LOGS (a directory) set by the caller.
#   Bounded steps: every step runs under `timeout`; a step over its limit is a TIMEOUT line (and a failure), never a hang.
#   Limit: GATE_STEP_TIMEOUT seconds, else 3600 times the load factor (1 to 3: 1-minute load average over cores, rounded up;
#   GATE_LOAD_FACTOR overrides). The longest step seen on a loaded laptop is diff_c at 2013 s.
#   No flake retries (G5): every failing or timed-out step fails once with FAIL or TIMEOUT and sets FAILED=1.
#   Summary: gate_summary prints the slowest steps.
FAILED=${FAILED:-0}

line() { # status name [detail]
  printf '%-5s %s%s\n' "$1" "$2" "${3:+ ($3)}"
}

gate_load_factor() {
  if [ -n "${GATE_LOAD_FACTOR:-}" ]; then echo "$GATE_LOAD_FACTOR"; return; fi
  local load cores
  load=$(cut -d' ' -f1 /proc/loadavg 2>/dev/null || echo 0)
  cores=$(nproc 2>/dev/null || echo 1)
  awk -v l="$load" -v c="$cores" 'BEGIN { f = int(l / c); if (f < l / c) f++; if (f < 1) f = 1; if (f > 3) f = 3; print f }'
}

gate_step_limit() {
  echo "${GATE_STEP_TIMEOUT:-$(( 3600 * $(gate_load_factor) ))}"
}

# gate_attempt name limit cmd...: one bounded run with output in $LOGS/name.log; sets ATT_RC (124 = timeout) and ATT_SECS.
gate_attempt() {
  local name="$1" limit="$2"; shift 2
  if [ "$(type -t "$1")" = function ]; then export -f "$1"; fi
  export LOGS REPO
  local t0; t0=$(date +%s)
  timeout -k 30 "$limit" bash -c '"$@"' _ "$@" >"$LOGS/$name.log" 2>&1
  ATT_RC=$?
  [ $ATT_RC -eq 137 ] && ATT_RC=124   # killed by the -k after the TERM was ignored: still a timeout
  ATT_SECS=$(( $(date +%s) - t0 ))
}

gate_record() { printf '%s\t%s\n' "$2" "$1" >>"$LOGS/steps.tsv"; } # name secs

gate_fail_line() { # name rc secs limit
  if [ "$2" -eq 124 ]; then
    line TIMEOUT "$1" "no end within ${4}s, killed after ${3}s, see scratch/gate/$1.log"
  else
    line FAIL "$1" "${3}s, see scratch/gate/$1.log"
  fi
}

run() { # name command... : blocking; output to $LOGS/name.log
  local name="$1"; shift
  local limit; limit=$(gate_step_limit)
  gate_attempt "$name" "$limit" "$@"
  local rc=$ATT_RC secs=$ATT_SECS
  gate_record "$name" "$secs"
  if [ $rc -eq 0 ]; then line PASS "$name" "${secs}s"; return 0; fi
  gate_fail_line "$name" $rc "$secs" "$limit"
  FAILED=1
  return 1
}

gate_summary() {
  [ -s "$LOGS/steps.tsv" ] && { echo "slowest steps:"; sort -t"$(printf '\t')" -k1,1nr "$LOGS/steps.tsv" | head -6 | awk -F'\t' '{ printf "  %6ds %s\n", $1, $2 }'; }
  return 0
}
