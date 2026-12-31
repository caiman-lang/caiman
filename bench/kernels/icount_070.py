#!/usr/bin/env python3
"""Lane 070 check C4: K1 to K4 instructions:u, scale small, min of 3, baseline compiler vs lane 070 compiler (same gcc flags,
same input). Usage: icount_070.py BASE_PROTO NEW_PROTO OUT.txt"""
import os, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import run_kernels as rk, cflags
base, new, out = sys.argv[1:4]
W = os.path.join(REPO, "scratch", "icount070"); os.makedirs(W, exist_ok=True)
S = rk.SCALES["small"]; k4in = os.path.join(W, "k4.bin"); rk.generate_k4_input(k4in, S["k4"])
progs = [("K1", "k1/kernel.cm", "k1", lambda: [], {}), ("K2", "k2/kernel.cm", "k2", lambda: [], {}), ("K3", "k3/kernel.cm", "k3", lambda: [], {}),
         ("K4a", "k4/kernel_a.cm", "k4", lambda: [k4in], {}), ("K4b", "k4/kernel_b.cm", "k4", lambda: [k4in], {}), ("K4c", "k4/kernel_c.cm", "k4", lambda: [k4in], {})]
def icount(binary, args):
    best = None
    for _ in range(3):
        r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "--", binary] + args, capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
        for l in r.stderr.splitlines():
            f = l.split(",")
            if len(f) >= 3 and f[2] == "instructions:u":
                v = int(f[0]); best = v if best is None else min(best, v)
    return best
rows = ["K1 to K4 instructions:u, scale small, min of 3, baseline compiler (%s) vs lane 070 compiler (%s), gcc %s" % (base, new, cflags.default_cflags()),
        "kernel  baseline       new            delta%"]
for name, cm, key, args, _ in progs:
    src = rk.make_caiman_copy(os.path.join(HERE, cm), S[key], W, name + ".cm")
    res = []
    for tag, proto in (("b", base), ("n", new)):
        c = os.path.join(W, name + tag + ".c"); b = os.path.join(W, name + tag)
        subprocess.run([proto, "--emit-c", src, "-o", c], check=True)
        subprocess.run(["gcc"] + cflags.default_cflags().split() + ["-o", b, c, "-lm"], check=True)
        res.append(icount(b, [str(S[key])] if key in ("k1", "k2") else ([str(S[key]), "same"] if key == "k3" else [k4in, name[-1]])))
    rows.append("%-7s %-14s %-14s %+.3f" % (name, format(res[0], ","), format(res[1], ","), 100.0 * (res[1] - res[0]) / res[0]))
open(out, "w").write("\n".join(rows) + "\n"); print("\n".join(rows))
