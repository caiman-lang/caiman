#!/usr/bin/env bash
# Builds the Caiman broker, then runs the unchanged kafka-subset client (tests/client.py) against it:
# K (functional + restart), D (100 SIGKILL trials, fsync), and N (same trials, policy none, informational).
# Data dirs go under scratch/broker-test (git-ignored) and are deleted per trial.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
ROOT="$REPO/scratch/broker-test"
BIN="$HERE/caiman-broker"
CLIENT="$REPO/kafka-subset/tests/client.py"
TRIALS="${TRIALS:-100}"
fail=0

# BROKER_VARIANT=registry runs the registry variant (lane 035 S7) built into scratch/broker_registry; default is unchanged.
if [ "${BROKER_VARIANT:-}" = "registry" ]; then
    export BROKER_SRC="$HERE/broker_registry.cm" BROKER_OUT="$REPO/scratch/broker_registry"
fi
OUTDIR="${BROKER_OUT:-$REPO/scratch/broker}"
export CAIMAN_BROKER_BIN="$OUTDIR/caiman-broker-bin"
"$HERE/build.sh" >/dev/null || { echo "FAIL build"; exit 1; }
mkdir -p "$ROOT"

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode K
rc_k=$?
[ $rc_k -eq 0 ] && echo "K: PASS" || { echo "K: FAIL"; fail=1; }

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode D --trials "$TRIALS" --seed 1000
rc_d=$?
[ $rc_d -eq 0 ] && echo "D: PASS" || { echo "D: FAIL"; fail=1; }

# B: I/O-shape tests (lane 012): clients that close after a Fetch, and 2,200 simultaneous connections.
python3 "$REPO/bench/b5b_broker_test.py" "$OUTDIR/caiman-broker-bin"
rc_b=$?
[ $rc_b -eq 0 ] && echo "B: PASS" || { echo "B: FAIL"; fail=1; }

# P: pipelined requests (2, 8, 64 deep) and frames split across reads (lane 141).
python3 "$REPO/bench/l141_pipeline_test.py" "$OUTDIR/caiman-broker-bin"
rc_p=$?
[ $rc_p -eq 0 ] && echo "P: PASS" || { echo "P: FAIL"; fail=1; }

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode N --trials "$TRIALS" --seed 1000
echo "N: informational (exit $?)"

# No broker may be left running (the wrapper execs the binary, so match the binary path).
if pgrep -f "$OUTDIR/caiman-broker-bin" >/dev/null; then echo "FAIL leftover broker process"; fail=1; fi
rm -rf "$ROOT"
exit $fail
