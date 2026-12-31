#!/usr/bin/env python3
"""Lane 141 L1: paired cycles:u and instructions:u of the CRC arms (bench/primitives/crc_fuse_bench.c), split as base.
Usage: python3 bench/l141_crc_paired.py [--reps 9] [--n 20000] [--mode hot|cold]   (build scratch/crc_fuse first)"""
import argparse, json, statistics, subprocess, sys
T95 = {4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365, 8: 2.306, 9: 2.262, 10: 2.228, 11: 2.201, 12: 2.179}
def run(arm, n, mode):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "cycles:u,instructions:u", "./scratch/crc_fuse", arm, str(n), mode],
                       capture_output=True, text=True)
    v = {}
    for ln in r.stderr.splitlines():
        p = ln.split(",")
        if len(p) > 2 and not p[0].startswith("<"):
            v[p[2].split(":")[0]] = int(p[0])
    return v
def ci(xs):
    m = statistics.mean(xs); h = T95[len(xs) - 1] * statistics.stdev(xs) / len(xs) ** 0.5
    return m, h
ap = argparse.ArgumentParser(); ap.add_argument("--reps", type=int, default=9); ap.add_argument("--n", type=int, default=20000)
ap.add_argument("--mode", default="hot"); a = ap.parse_args()
arms = ["split", "blocked", "fused"]; res = {x: [] for x in arms}
for r in range(a.reps):
    order = arms if r % 2 == 0 else arms[::-1]
    for x in order:
        res[x].append(run(x, a.n, a.mode))
out = {"mode": a.mode, "reps": a.reps, "n": a.n, "arms": {}}
for x in arms:
    out["arms"][x] = {"cycles_mean": statistics.mean(v["cycles"] for v in res[x]), "instr_mean": statistics.mean(v["instructions"] for v in res[x])}
for x in ("blocked", "fused"):
    for k in ("cycles", "instructions"):
        d = [100.0 * (b[k] - s[k]) / s[k] for s, b in zip(res["split"], res[x])]
        m, h = ci(d)
        out["arms"][x][k + "_pct_vs_split"] = {"mean": m, "ci95_half": h, "excludes_zero": abs(m) > h}
print(json.dumps(out, indent=1))
