#!/usr/bin/env bash
# Builds the release broker, then runs K (functional + restart) and D (100 SIGKILL trials, fsync).
# Also runs N (same trials with policy none) as informational only.
# Data dirs go under scratch/kafka-subset (git-ignored) and are deleted per trial.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
ROOT="$REPO/scratch/kafka-subset"
BIN="$HERE/target/release/kafka-subset"
TRIALS="${TRIALS:-100}"
fail=0

cargo build --release --manifest-path "$HERE/Cargo.toml" >/dev/null 2>&1 || { echo "FAIL build"; exit 1; }
mkdir -p "$ROOT"

python3 "$HERE/tests/client.py" --bin "$BIN" --root "$ROOT" --mode K
rc_k=$?
[ $rc_k -eq 0 ] && echo "K: PASS" || { echo "K: FAIL"; fail=1; }

python3 "$HERE/tests/client.py" --bin "$BIN" --root "$ROOT" --mode D --trials "$TRIALS" --seed 1000
rc_d=$?

python3 "$HERE/tests/client.py" --bin "$BIN" --root "$ROOT" --mode N --trials "$TRIALS" --seed 1000

# No broker may be left running.
if pgrep -f "$BIN" >/dev/null; then echo "FAIL leftover broker process"; fail=1; fi
rm -rf "$ROOT"
[ $rc_d -eq 0 ] || fail=1
exit $fail
