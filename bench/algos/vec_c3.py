#!/usr/bin/env python3
"""Lane 121 check C3: Vec[Int] matmul and quicksort (C via gcc, tools/cflags.py) vs the Rust twins in tierB, instructions:u, paired rounds.
Usage: python3 bench/algos/vec_c3.py [--rounds 3]. Writes nothing; prints the table. Stdlib only."""
import argparse, os, statistics, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "tools")); import cflags
PROTO = os.path.join(REPO, "prototype/target/release/caiman-proto"); OUT = os.path.join(REPO, "scratch/c3"); B = os.path.join(HERE, "tierB")
def sh(c, **k):
    r = subprocess.run(c, capture_output=True, text=True, **k)
    if r.returncode: sys.exit("failed %s\n%s" % (c, r.stderr[-1500:]))
    return r
def perf(c):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "--"] + c, capture_output=True, text=True, env=dict(os.environ, LC_ALL="C", CAIMAN_TRACE="off"))
    for l in r.stderr.splitlines():
        f = l.split(",")
        if len(f) > 2 and "instructions" in f[2]: return int(f[0]), r.stdout.strip()
ap = argparse.ArgumentParser(); ap.add_argument("--rounds", type=int, default=3); a = ap.parse_args()
os.makedirs(OUT, exist_ok=True)
for name, arg in (("matmul", "120"), ("quicksort", "200000")):
    cm = os.path.join(B, name + "_vec.cm"); c = os.path.join(OUT, name + "_vec.c"); exe = os.path.join(OUT, name + "_vec"); rs = os.path.join(OUT, name + "_rs")
    sh([PROTO, "--emit-c", cm, "-o", c]); sh(["gcc"] + cflags.split() + ["-o", exe, c, "-lm"])
    sh(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64", "-o", rs, os.path.join(B, name + ".rs")])
    interp = sh([PROTO, cm], env=dict(os.environ, CAIMAN_TRACE="off")).stdout.strip()
    rat, ci, ri = [], [], []
    for _ in range(a.rounds):
        x, ox = perf([exe]); y, oy = perf([rs, arg])
        assert ox == oy == interp, (ox, oy, interp)
        rat.append(x / y); ci.append(x); ri.append(y)
    print("%s: vec C %.1f M, rust %.1f M (medians), ratio median %.3f (rounds %s); interp==C==rust output: %s" % (name, statistics.median(ci)/1e6, statistics.median(ri)/1e6, statistics.median(rat), ["%.3f" % r for r in rat], interp))
