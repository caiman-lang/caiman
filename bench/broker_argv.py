#!/usr/bin/env python3
"""The one place that builds the argument list of the Caiman broker binary for the bench scripts (lane 483, B-1533, B-1560).

broker/broker.cm `main` reads arg(0) segment path, arg(1) port, arg(2) policy (`fsync` or `none`), arg(3) window ms (unused)
and arg(4) the sendfile flag (1 = sendfile Fetch, 0 = pread plus send); since lane 313 it exits 2 with `argument is not an
integer` before READY when arg(4) is missing. A script that starts the binary itself (not through broker/caiman-broker,
which adds a shell and passes `${CAIMAN_SENDFILE:-1}`) uses `broker_argv`; a caller that wraps the binary in `perf stat`,
`strace` or `valgrind` puts those words in front of the returned list. bench/test_broker_argv.py fails on a hand-built
four-argument list anywhere under bench/.

The sendfile flag defaults to 0, the old meaning of a missing fifth argument, so points recorded before and after lane 313
stay comparable (DECISIONS 117.483). A script that wants sendfile passes `sendfile=1` and says so in its output."""
import os

POLICIES = ("none", "fsync")
LOADGEN_MESSAGE = "loadgen2 is not built: run (cd bench/loadgen2 && cargo build --release)"


def _is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def broker_argv(binary, segment, port, policy="none", window_ms=5, sendfile=0):
    """[binary, segment, port, policy, window_ms, sendfile] as strings. ValueError names the argument that is wrong."""
    if not _is_int(port) or not 0 <= port <= 65535:
        raise ValueError("broker port must be an int in 0..65535, got %r" % (port,))
    if policy not in POLICIES:
        raise ValueError("broker policy must be one of %s, got %r" % (" or ".join(POLICIES), policy))
    if not _is_int(window_ms) or window_ms < 0:
        raise ValueError("broker window_ms must be a non-negative int, got %r" % (window_ms,))
    if not _is_int(sendfile) or sendfile not in (0, 1):
        raise ValueError("broker sendfile flag must be 0 or 1, got %r" % (sendfile,))
    return [str(binary), str(segment), str(port), policy, str(window_ms), str(sendfile)]


def require_loadgen(path):
    """Stop with one line (no stack trace) when the loadgen2 binary is absent or not executable. Builds nothing."""
    if not (os.path.isfile(path) and os.access(path, os.X_OK)):
        raise SystemExit(LOADGEN_MESSAGE)
