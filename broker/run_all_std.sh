#!/usr/bin/env bash
# Builds the Caiman broker, then runs the unchanged kafka-subset client (tests/client.py) against it:
# K (functional + restart), D (100 SIGKILL trials, fsync), and N (same trials, policy none, informational).
# Data dirs go under scratch/broker-std-test (git-ignored) and are deleted per trial.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
ROOT="$REPO/scratch/broker-std-test"
BIN="$HERE/caiman-broker-std"
CLIENT="$REPO/kafka-subset/tests/client.py"
TRIALS="${TRIALS:-100}"
fail=0

"$HERE/build_std.sh" >/dev/null || { echo "FAIL build"; exit 1; }
mkdir -p "$ROOT"

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode K
rc_k=$?
[ $rc_k -eq 0 ] && echo "K: PASS" || { echo "K: FAIL"; fail=1; }

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode D --trials "$TRIALS" --seed 1000
rc_d=$?
[ $rc_d -eq 0 ] && echo "D: PASS" || { echo "D: FAIL"; fail=1; }

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode N --trials "$TRIALS" --seed 1000
echo "N: informational (exit $?)"

# No broker may be left running (the wrapper execs the binary, so match the binary path).
if pgrep -f "$HERE/../scratch/broker_std/caiman-broker-bin" >/dev/null; then echo "FAIL leftover broker process"; fail=1; fi
rm -rf "$ROOT"
exit $fail
