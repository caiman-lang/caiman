#!/bin/sh
# Container entrypoint for the Caiman broker, fenced series (DECISIONS.md 45.1).
# Same flags and flag translation as broker/caiman-broker, in POSIX sh because alpine ships no bash:
#   caiman-broker.sh --data-dir D --port P --policy fsync|none [--window-ms W]
# It execs the static binary with the program's positional arguments and CAIMAN_TRACE=off.
# CAIMAN_BIN overrides the binary path; the host self-check runs this same script with it.
set -eu

BIN="${CAIMAN_BIN:-/usr/local/bin/caiman-broker-bin}"
data_dir=""
port=""
policy="fsync"
window="5"
while [ $# -gt 0 ]; do
    case "$1" in
        --data-dir) data_dir="${2:-}"; shift 2 ;;
        --port) port="${2:-}"; shift 2 ;;
        --policy) policy="${2:-}"; shift 2 ;;
        --window-ms) window="${2:-}"; shift 2 ;;
        *) echo "caiman-broker: unknown argument: $1" >&2; exit 64 ;;
    esac
done
if [ -z "$data_dir" ] || [ -z "$port" ]; then
    echo "usage: caiman-broker --data-dir DIR --port PORT [--policy fsync|none] [--window-ms W]" >&2
    exit 64
fi
case "$port" in
    ''|*[!0-9]*) echo "caiman-broker: --port must be a number: $port" >&2; exit 64 ;;
esac
case "$policy" in
    fsync|none) ;;
    batch-fsync)
        echo "caiman-broker: policy batch-fsync is not implemented in the Caiman broker (see broker/NOT_IMPLEMENTED.md)" >&2
        exit 2 ;;
    *) echo "caiman-broker: unknown policy: $policy" >&2; exit 64 ;;
esac
mkdir -p "$data_dir"
CAIMAN_TRACE=off
export CAIMAN_TRACE
# Lane 012 (B5b): epoll and sendfile on by default; CAIMAN_EPOLL=0 / CAIMAN_SENDFILE=0 in the container env switch them off.
export CAIMAN_EPOLL="${CAIMAN_EPOLL:-1}"
exec "$BIN" "$data_dir/00000000000000000000.log" "$port" "$policy" "$window" "${CAIMAN_SENDFILE:-1}"
