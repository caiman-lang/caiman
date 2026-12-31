#!/usr/bin/env python3
"""Context run (lane 064): the Rust twins of Tier A and B rebuilt with -C overflow-checks=on, so integer overflow is checked as in Caiman
(array indexing is already bounds checked). Prints instructions:u (min of 3) next to the default Rust twin. Output: bench/algos/results_rust_checked.txt"""
import os, re, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)
import run_suite as rs
OUT = os.path.join(REPO, "scratch", "algos", "rchk"); os.makedirs(OUT, exist_ok=True)
lines = ["Rust twins with and without -C overflow-checks=on (instructions:u, M; min of 3; loaded laptop)", "program   rust_M  rust_checked_M  checked/default"]
for tier, table, d in (("A", rs.P, "tierA"), ("B", rs.PB, "tierB")):
    for name, (sf, af, *_r) in table.items():
        src = os.path.join(HERE, d, name + ".rs")
        res = []
        for tag, extra in (("d", []), ("c", ["-C", "overflow-checks=on"])):
            exe = os.path.join(OUT, name + "_" + tag)
            subprocess.run(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64"] + extra + ["-o", exe, src], check=True, capture_output=True)
            res.append(min(rs.perf([exe] + af)[0] for _ in range(3)))
        lines.append("%-9s %7.1f %9.1f %17.2f" % (name, res[0] / 1e6, res[1] / 1e6, res[1] / res[0]))
open(os.path.join(HERE, "results_rust_checked.txt"), "w").write("\n".join(lines) + "\n")
print("\n".join(lines))
