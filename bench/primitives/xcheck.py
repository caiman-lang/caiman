#!/usr/bin/env python3
"""Cross-check of the in-process counters against `perf stat -e cycles:u,instructions:u` on the whole process.
For a cell with fixed repetition length K, per-op = (total(R2 reps) - total(R1 reps)) / ((R2 - R1) * K), using the
minimum total over several runs of each. Writes xcheck.json."""
import json, os, subprocess
HERE = os.path.dirname(os.path.abspath(__file__))
CPU = os.environ.get("PRIM_CPU", "10")
R1, R2, TRIES = 30, 90, 7
CELLS = ["crc:crc_hw:10000:", "crc:crc_table:10000:", "mem:memcpy:11000:hot", "alloc:malloc_free:4096:", "alloc:pool_alloc_free:11000:", "call:sm_step_seq"]
res = json.load(open(os.path.join(HERE, "results.json")))["cells"]
def total(key, reps, k):
    best = None
    for _ in range(TRIES):
        p = subprocess.run(["perf", "stat", "-x,", "-e", "cycles:u,instructions:u", "taskset", "-c", CPU, os.path.join(HERE, "prim"),
                            "--only", key, "--reps", str(reps), "--k", str(k)], capture_output=True, text=True)
        v = {}
        for l in p.stderr.splitlines():
            f = l.split(",")
            if len(f) > 2 and f[2].startswith(("cycles", "instructions")):
                v[f[2].split(":")[0]] = float(f[0])
        if best is None or v["cycles"] < best["cycles"]: best = v
    return best
out = []
for key in CELLS:
    g, n, s, _ = (key.split(":") + [""] * 4)[:4]
    cell = [c for c in res if c["group"] == g and c["name"] == n and (not s or str(c["size"]) == s)][0]
    k = cell["K"]
    a, b = total(key, R1, k), total(key, R2, k)
    cyc = (b["cycles"] - a["cycles"]) / ((R2 - R1) * k); ins = (b["instructions"] - a["instructions"]) / ((R2 - R1) * k)
    out.append({"cell": key, "K": k, "perf_stat_cyc_per_op": cyc, "perf_stat_ins_per_op": ins,
                "inproc_cyc_min": cell["cyc_min"], "inproc_ins_min": cell["ins_min"]})
    print(out[-1])
json.dump(out, open(os.path.join(HERE, "xcheck.json"), "w"), indent=1)
