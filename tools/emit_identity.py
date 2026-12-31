#!/usr/bin/env python3
"""Checks that two compilers emit byte-identical C for every program (lane 020, C1: the allocation profiler is compiled out).

usage: tools/emit_identity.py BASE_BIN NEW_BIN [FILE.cm ...]   (default: the corpus, examples and the broker)
Programs that fail the front end in both compilers are skipped. Exit 1 on any difference or any one-sided failure."""
import subprocess, sys, pathlib

root = pathlib.Path(__file__).resolve().parent.parent
base, new = sys.argv[1], sys.argv[2]
files = [pathlib.Path(a) for a in sys.argv[3:]]
if not files:
    out = subprocess.run(["git", "ls-files", "*.cm"], cwd=root, capture_output=True, text=True, check=True).stdout.split()
    files = [root / f for f in out]
same = skipped = 0
bad = []
for f in files:
    a = subprocess.run([base, "--emit-c", str(f)], capture_output=True, text=True)
    b = subprocess.run([new, "--emit-c", str(f)], capture_output=True, text=True)
    if a.returncode != 0 and b.returncode != 0:
        skipped += 1
    elif a.returncode != b.returncode or a.stdout != b.stdout:
        bad.append(str(f))
    else:
        same += 1
print(f"emit-c identical: {same}, both fail the front end: {skipped}, different: {len(bad)}")
for f in bad:
    print("DIFF", f)
sys.exit(1 if bad else 0)
