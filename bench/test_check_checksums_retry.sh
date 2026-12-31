#!/usr/bin/env bash
# Lane 193 C2 (B-046): seeded collision. A python listener the test starts holds the first chosen port; bench/check_checksums.sh
# is run with CS_SEED_PORT set to it, must print exactly one "retry:" line and end with PASS lines and exit 0. The listener is
# stopped by the test. Needs the same builds as check_checksums.sh.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
port=$(( 20000 + RANDOM % 10000 ))
coproc HOLD { exec python3 -c '
import socket, sys, time
s = socket.socket(); s.bind(("127.0.0.1", int(sys.argv[1]))); s.listen(1)
print("HELD", flush=True)
time.sleep(600)' "$port"; }
holder=$HOLD_PID
trap 'kill -KILL "$holder" 2>/dev/null' EXIT
read -r -t 20 line <&"${HOLD[0]}"   # one blocking read: the listener is up
[ "$line" = HELD ] || { echo "listener did not start"; exit 2; }
out=$(CS_SEED_PORT="$port" bash "$HERE/check_checksums.sh" 2>&1); rc=$?
echo "$out"
n=$(echo "$out" | grep -c '^retry:')
p=$(echo "$out" | grep -c '^PASS')
echo "seeded port $port: exit $rc, retry lines $n, PASS lines $p"
[ "$rc" = 0 ] && [ "$n" = 1 ] && [ "$p" = 4 ] && { echo "SEEDED-COLLISION PASS"; exit 0; }
echo "SEEDED-COLLISION FAIL"; exit 1
