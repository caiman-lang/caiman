#!/usr/bin/env python3
"""Lane 138 check C5, 103.72 reversal trigger: the compiler of this lane (frames as C locals) with `-O2` against `-O2 -fpeel-loops`.
Instructions:u (min of 3, scale small) and .text bytes for K1 to K4 and the broker; the wall criteria (1) need host W and are not measured here.
Usage: peel_138.py PROTO OUT.txt"""
import os, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import run_kernels as rk
proto, out = sys.argv[1:3]
W = os.path.join(REPO, "scratch", "peel138"); os.makedirs(W, exist_ok=True)
S = rk.SCALES["small"]; k4in = os.path.join(W, "k4.bin"); rk.generate_k4_input(k4in, S["k4"])
progs = [("K1", "k1/kernel.cm", "k1"), ("K2", "k2/kernel.cm", "k2"), ("K3", "k3/kernel.cm", "k3"), ("K4a", "k4/kernel_a.cm", "k4"), ("K4b", "k4/kernel_b.cm", "k4"), ("K4c", "k4/kernel_c.cm", "k4")]
FL = {"O2": "-O2", "peel": "-O2 -fpeel-loops"}
def icount(binary, args):
    best = None
    for _ in range(3):
        r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "--", binary] + args, capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
        for l in r.stderr.splitlines():
            f = l.split(",")
            if len(f) >= 3 and f[2] == "instructions:u":
                v = int(f[0]); best = v if best is None else min(best, v)
    return best
def text(b):
    return int(subprocess.run(["size", b], capture_output=True, text=True).stdout.split("\n")[1].split()[0])
rows = ["lane 138 peel check: new compiler (%s), instructions:u min of 3 scale small, .text bytes; gcc %s" % (proto, subprocess.run(["gcc", "--version"], capture_output=True, text=True).stdout.split("\n")[0]),
        "program O2_instr      peel_instr    d_instr%  O2_text   peel_text  d_text%"]
def build(c, tag, fl):
    b = c[:-2] + "_" + tag
    subprocess.run(["gcc"] + fl.split() + ["-o", b, c, "-lm"], check=True)
    return b
for name, cm, key in progs:
    src = rk.make_caiman_copy(os.path.join(HERE, cm), S[key], W, name + ".cm")
    c = os.path.join(W, name + ".c"); subprocess.run([proto, "--emit-c", src, "-o", c], check=True)
    args = [str(S[key])] if key in ("k1", "k2") else ([str(S[key]), "same"] if key == "k3" else [k4in, name[-1]])
    r = {t: build(c, t, fl) for t, fl in FL.items()}
    i = {t: icount(b, args) for t, b in r.items()}; x = {t: text(b) for t, b in r.items()}
    rows.append("%-7s %-13s %-13s %+8.2f  %-9d %-9d %+7.2f" % (name, format(i["O2"], ","), format(i["peel"], ","), 100.0 * (i["peel"] - i["O2"]) / i["O2"], x["O2"], x["peel"], 100.0 * (x["peel"] - x["O2"]) / x["O2"]))
bc = os.path.join(W, "broker.c"); subprocess.run([proto, "--emit-c", os.path.join(REPO, "broker/broker.cm"), "-o", bc], check=True)
x = {t: text(build(bc, t, fl)) for t, fl in FL.items()}
rows.append("broker  .text O2 %d peel %d d_text %+.2f%%" % (x["O2"], x["peel"], 100.0 * (x["peel"] - x["O2"]) / x["O2"]))
open(out, "w").write("\n".join(rows) + "\n"); print("\n".join(rows))
