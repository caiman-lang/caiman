#!/usr/bin/env python3
"""Lane 062: refuse unchecked builds (--no-checks, --no-overflow-checks, --no-bounds-checks) where baselines are made.
Lane 395: refuse debug-heap builds (--debug-heap, per-block records; DECISIONS 103.8) the same way.

An unchecked build is for measuring the ceiling of check elimination only (DECISIONS 103.8 profiles); a debug-heap build is for chasing one
bug and is never benched. The compiler marks its C output with `CAIMAN_UNCHECKED_BUILD` (and the stats line with `unchecked=`) or with
`CAIMAN_DEBUG_HEAP_BUILD`; this module finds either mark.

  unchecked_guard.py FILE...         exit 1 if any file (C text or binary) carries a mark
  refuse(path, baseline=False)       for scripts: exit with a message if path is unchecked and (baseline is True, or the
                                     caller did not set CAIMAN_ALLOW_UNCHECKED=1, which only the lane 062 measurement does);
                                     a debug-heap build is refused always (no environment variable allows it)"""
import os, sys

MARKS = (b"CAIMAN_UNCHECKED_BUILD", b"stats: unchecked=")
DEBUG_HEAP_MARK = b"CAIMAN_DEBUG_HEAP_BUILD"


def kind(path):
    """'DEBUG-HEAP', 'UNCHECKED' or None for a clean file."""
    with open(path, "rb") as f:
        data = f.read()
    if DEBUG_HEAP_MARK in data:
        return "DEBUG-HEAP"
    return "UNCHECKED" if any(m in data for m in MARKS) else None


def is_unchecked(path):
    return kind(path) is not None


def refuse(path, baseline=False):
    k = kind(path)
    if k == "DEBUG-HEAP":
        sys.exit("refused: %s is a DEBUG-HEAP build (per-block records; never benched, never a baseline or a release artifact)" % path)
    if k == "UNCHECKED" and (baseline or os.environ.get("CAIMAN_ALLOW_UNCHECKED") != "1"):
        sys.exit("refused: %s is an UNCHECKED build (measurement only, never a baseline or a release artifact)" % path)


if __name__ == "__main__":
    bad = [(kind(p), p) for p in sys.argv[1:] if is_unchecked(p)]
    for k, p in bad:
        print(k, p)
    sys.exit(1 if bad else 0)
