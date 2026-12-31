#!/usr/bin/env python3
"""Lane 046: builds the cumulative layer excerpts L0..L3 (parts 0..N) and checks the doctrine line caps (40/80/150/250).
Writes <dir>/L<n>.txt (dir: excerpts, or excerpts_v2 for round 2) and prints line count and sha256."""
import hashlib, os, sys
HERE = os.path.dirname(os.path.abspath(__file__)); D = os.path.join(HERE, sys.argv[1] if len(sys.argv) > 1 else "excerpts")
CAPS = [40, 80, 150, 250]
ok = True
for n in range(4):
    text = "".join(open(os.path.join(D, f"part{i}.txt")).read() for i in range(n + 1))
    open(os.path.join(D, f"L{n}.txt"), "w").write(text)
    lines = text.count("\n")
    flag = "OK" if lines <= CAPS[n] else "OVER CAP"
    ok &= lines <= CAPS[n]
    print(f"L{n}: {lines} lines (cap {CAPS[n]}) {flag} sha256={hashlib.sha256(text.encode()).hexdigest()[:16]}")
sys.exit(0 if ok else 1)
