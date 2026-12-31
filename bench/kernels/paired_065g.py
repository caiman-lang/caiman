#!/usr/bin/env python3
"""Lane 065g paired K0 measurement: two compiler binaries (065f = noinline on every tail-call function, 065g = rule R),
5 rounds, the binaries alternating inside each round; instructions:u from `perf stat`; min and median per kernel.
Then B3/B4 in debug (-O0) and sanitizer builds with the 065g compiler (returns, per-level instructions).
Usage: python3 bench/kernels/paired_065g.py OLD_caiman-proto NEW_caiman-proto"""
import os, re, statistics, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags
OUT = os.path.join(REPO, "scratch", "k0g"); os.makedirs(OUT, exist_ok=True)
K0 = os.path.join(HERE, "k0")
ROWS = [("fib", ["32"], None), ("tak", ["18", "12", "6"], None), ("ack", ["9"], None), ("deep", ["1000000"], 1000000),
        ("evenodd", ["10000000"], 10000000), ("sum_acc", ["10000000"], 10000000)]
FIXED = 6600
def sh(c):
    r = subprocess.run(c, capture_output=True, text=True)
    if r.returncode: sys.exit("failed %s\n%s" % (c, r.stderr[-1500:]))
def build(proto, k, tag, flags):
    c = "%s/%s_%s.c" % (OUT, k, tag); b = "%s/%s_%s" % (OUT, k, tag)
    sh([proto, "--emit-c", "%s/%s.cm" % (K0, k), "-o", c]); sh(["gcc"] + flags + ["-o", b, c, "-lm"]); return b
def perf(cmd):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u"] + cmd, capture_output=True, text=True, env=dict(os.environ, LC_ALL="C", CAIMAN_TRACE="off"))
    ins = [int(l.split(",")[0]) for l in r.stderr.splitlines() if "instructions" in l][0]
    return ins, r.returncode, r.stdout.strip().splitlines()[-1:] 
old, new = sys.argv[1], sys.argv[2]
rel = cflags.split()
bins = {(k, t): build(p, k, t, rel) for k, _, _ in ROWS for t, p in (("old", old), ("new", new))}
res = {key: [] for key in bins}
for rnd in range(5):
    for k, args, _ in ROWS:
        for t in (("old", "new") if rnd % 2 == 0 else ("new", "old")):
            ins, rc, out = perf([bins[(k, t)]] + args)
            assert rc == 0, (k, t, rc)
            res[(k, t)].append(ins)
print("kernel      old(065f) min / median          new(065g) min / median        new/old(min)  per-level new (min)")
for k, args, lv in ROWS:
    o, n = res[(k, "old")], res[(k, "new")]
    pl = "%.2f" % ((min(n) - FIXED) / lv) if lv else ""
    print("%-8s %14s / %-14s %14s / %-14s %8.4f  %s" % (k, format(min(o), ","), format(int(statistics.median(o)), ","), format(min(n), ","), format(int(statistics.median(n)), ","), min(n) / min(o), pl))
for prof, fl in (("debug -O0", ["-O0"]), ("sanitizer", ["-O0", "-fsanitize=address,undefined"])):
    for k, args, lv in ROWS:
        if k not in ("evenodd", "sum_acc"): continue
        b = build(new, k, "new_" + prof.split()[0], fl)
        ins, rc, out = perf([b] + args)
        print("%s %s: rc %d out %s instructions %s per-level %.2f" % (prof, k, rc, out, format(ins, ","), (ins - FIXED) / lv))
