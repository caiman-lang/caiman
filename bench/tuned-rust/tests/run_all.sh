#!/usr/bin/env bash
# Builds the tuned broker, then runs the UNCHANGED kafka-subset/tests/client.py:
# K (functional + restart) and D (100 SIGKILL trials, fsync), and N (same trials, policy none,
# informational only). Data dirs go under scratch/tuned-rust (git-ignored) and are deleted at the end.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
CLIENT="$REPO/kafka-subset/tests/client.py"
ROOT="$REPO/scratch/tuned-rust"
BIN="$HERE/target/release/tuned-kafka-subset"
TRIALS="${TRIALS:-100}"
fail=0

cargo build --release --manifest-path "$HERE/Cargo.toml" >/dev/null 2>&1 || { echo "FAIL build"; exit 1; }
mkdir -p "$ROOT"

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode K
rc_k=$?
[ $rc_k -eq 0 ] && echo "K: PASS" || { echo "K: FAIL"; fail=1; }

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode D --trials "$TRIALS" --seed 1000
rc_d=$?

python3 "$CLIENT" --bin "$BIN" --root "$ROOT" --mode N --trials "$TRIALS" --seed 1000

# No broker may be left running.
if pgrep -f "$BIN" >/dev/null; then echo "FAIL leftover broker process"; fail=1; fi
rm -rf "$ROOT"
[ $rc_d -eq 0 ] || fail=1
exit $fail
