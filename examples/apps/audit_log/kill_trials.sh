#!/usr/bin/env bash
# Kill trials for the audit log writer (lane 311, C only). Per trial: start the writer on an empty directory, kill -9 it
# after a random delay, verify the log, then restart the writer for 20 more operations (recovery) and verify again.
# A trial is ok when both verifications end with `result OK` (a torn final record is reported as torn_tail, not as
# tampering), every Intent is matched by an Outcome or listed in doubt (intents = outcomes + in_doubt), at most one
# Intent is in doubt (one sequential caller), and no effect exists without a durable Intent (--effects).
# kill -9 alone almost never tears a record (a write of under 100 bytes is one system call), so two crash states a power
# loss can leave are injected AFTER the kill and labelled in the trial line: every 3rd trial appends a strict prefix of a
# frame to the last segment (inject=tear: a torn final record), every 5th other trial creates the next segment file with
# a partial header, 0 to 52 bytes (inject=hdr: a crash between creating a segment and syncing its header).
# Verification 1 passes --allow-empty (a kill before any file exists is a normal state of a trial); verification 2 does
# not, because the resumed writer always wrote entries (lane 382, B-1162).
# Usage: examples/apps/audit_log/kill_trials.sh [TRIALS=100] [SEED=311] [ALGO=2]. The delays come from bash RANDOM seeded with SEED.
# ALGO 2 (default) runs the writer as it is (SHA-256); ALGO 1 forces the placeholder (the writer's test-only fifth argument),
# whose frames are smaller, so the injected partial frames and headers use the sizes of the algorithm (lane 383). The first
# line of the output names the algorithm.
# Everything is written under scratch/audit_log/trial and deleted at the end. Last line: `trials N ok M`.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../../.." && pwd -P)"
TRIALS="${1:-100}"
SEED="${2:-311}"
ALGO="${3:-2}"
if [ "$ALGO" = 1 ]; then HS=53; FR=100; WX="1 1"; else HS=101; FR=148; WX=""; fi   # header frame, first entry frame, writer extras
OUT="$REPO/scratch/audit_log"
DIR="$OUT/trial"
"$HERE/build.sh" >/dev/null || { echo "FAIL build"; exit 1; }
W="$OUT/writer-bin"
V="$OUT/verify-bin"
RANDOM=$SEED
echo "algorithm $ALGO seed $SEED trials $TRIALS host $(uname -srm) cc $(cc --version | head -1) compiler $(git -C "$REPO" log -1 --format=%h -- prototype/src runtime) lane-head $(git -C "$REPO" rev-parse --short HEAD) flags $(. "$REPO/tools/cflags.sh"; echo "$CAIMAN_CFLAGS")"

field() { # field NAME LINE: value of name=value in a verifier line
    echo "$2" | tr ' ' '\n' | awk -F= -v k="$1" '$1==k {print $2}'
}

verify() { # verify DIR [EXTRA]: prints the log line and result line; exit status of the verifier
    local fx=""
    [ -f "$1/effects.bin" ] && fx="--effects $1/effects.bin"
    "$V" "$1" --allow-placeholder $fx ${2:-}
}

ok=0; injected=0; torn=0; indoubt=0; headerless=0; nofile=0; rolled=0
for i in $(seq 1 "$TRIALS"); do
    delay=$((5 + RANDOM % 295))
    roll=$((300 + RANDOM % 2000))
    rm -rf "$DIR"; mkdir -p "$DIR"
    "$W" "$DIR" 1000000 "$roll" $WX >/dev/null 2>&1 &
    pid=$!
    sleep "0.$(printf '%03d' "$delay")"
    kill -9 "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    inject=none
    segs=$(ls "$DIR"/audit-*.log 2>/dev/null | sort | tail -1)
    seg1="$DIR/audit-000001.log"
    if [ -n "$segs" ] && [ "$(stat -c %s "$seg1")" -ge $((HS + FR)) ] && [ "$(stat -c %s "$segs")" -ge "$HS" ]; then
        if [ $((i % 3)) -eq 0 ]; then
            k=$((1 + RANDOM % (FR - 1))); inject=tear
            dd if="$seg1" bs=1 skip="$HS" count=$k 2>/dev/null >>"$segs"
        elif [ $((i % 5)) -eq 0 ]; then
            k=$((RANDOM % HS)); inject=hdr
            n=$(ls "$DIR"/audit-*.log | wc -l)
            dd if="$seg1" bs=1 count=$k 2>/dev/null >"$DIR/audit-$(printf '%06d' $((n + 1))).log"
        fi
    fi
    out1=$(verify "$DIR" --allow-empty); rc1=$?   # a kill before the first file exists leaves an empty directory (lane 382)
    line1=$(echo "$out1" | grep '^log ')
    why=""
    [ "$rc1" -eq 0 ] || why="verify1 rc=$rc1 $(echo "$out1" | grep '^result')"
    e1=$(field entries "$line1"); t1=$(field torn_tail "$line1"); d1=$(field in_doubt "$line1")
    n_i=$(field intents "$line1"); n_o=$(field outcomes "$line1")
    s1=$(field segments "$line1"); f1=$(field files "$line1")
    [ "${n_i:-0}" -eq $(( ${n_o:-0} + ${d1:-0} )) ] || why="$why intents!=outcomes+in_doubt"
    [ "${d1:-0}" -le 1 ] || why="$why in_doubt>1"
    "$W" "$DIR" 20 "$roll" $([ "$ALGO" = 1 ] && echo "1 1") >"$OUT/resume.out" 2>&1; rcw=$?
    [ "$rcw" -eq 0 ] || why="$why resume rc=$rcw"
    out2=$(verify "$DIR"); rc2=$?
    line2=$(echo "$out2" | grep '^log ')
    [ "$rc2" -eq 0 ] || why="$why verify2 rc=$rc2 $(echo "$out2" | grep '^result')"
    e2=$(field entries "$line2"); d2=$(field in_doubt "$line2")
    n_i=$(field intents "$line2"); n_o=$(field outcomes "$line2")
    [ "${n_i:-0}" -eq $(( ${n_o:-0} + ${d2:-0} )) ] || why="$why intents!=outcomes+in_doubt after resume"
    [ "${e2:-0}" -ge $(( ${e1:-0} + 20 )) ] || why="$why resume wrote too little"
    if [ "$inject" = tear ] && [ "${t1:-0}" != 1 ]; then why="$why injected tear not reported as torn_tail"; fi
    if [ "$inject" = hdr ] && [ "${f1:-0}" -le "${s1:-0}" ]; then why="$why injected headerless file not seen"; fi
    [ "$inject" != none ] && injected=$((injected + 1))
    [ "${t1:-0}" = 1 ] && torn=$((torn + 1))
    [ "${d1:-0}" = 1 ] && indoubt=$((indoubt + 1))
    [ "${f1:-0}" -gt "${s1:-0}" ] && headerless=$((headerless + 1))
    [ "${f1:-0}" = 0 ] && nofile=$((nofile + 1))
    [ "${s1:-0}" -gt 1 ] && rolled=$((rolled + 1))
    if [ -z "$why" ]; then
        ok=$((ok + 1)); st=ok
    else
        st="FAIL:$why"
    fi
    echo "trial $i delay=${delay}ms roll=$roll entries=${e1:-?} segments=${s1:-?} torn_tail=${t1:-?} in_doubt=${d1:-?} after_resume_entries=${e2:-?} inject=$inject $st"
done
rm -rf "$DIR" "$OUT/resume.out"
echo "states: injected $injected, torn_tail $torn, in_doubt $indoubt, headerless_last_file $headerless, no_file $nofile, more_than_one_segment $rolled"
echo "trials $TRIALS ok $ok"
[ "$ok" -eq "$TRIALS" ]
