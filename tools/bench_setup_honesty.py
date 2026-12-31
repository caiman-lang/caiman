#!/usr/bin/env python3
"""Lane 049, falsifying experiment 3: the setup subtraction (B minus A) must not depend on how expensive the setup is.
Runs bench/experiments/l049/setup_honesty.cm (each block: the same call with a setup of three sizes) and prints, per block,
the three per-call costs and the largest deviation in percent. Bar (set before the run): every block within 2 percent."""
import json, subprocess, sys
binp = "prototype/target/release/caiman-proto"
text = subprocess.run([binp, "bench", "bench/experiments/l049/setup_honesty.cm", "--json", "--no-resources", "--rounds", "3", "-j", "4"], capture_output=True, text=True).stdout
blocks = {}
for l in text.splitlines():
    if l.startswith("{"):
        r = json.loads(l)
        blocks.setdefault(r["reached"][0], []).append(r)
worst = 0.0
bad = 0
for f, rs in blocks.items():
    v = [r["per_call"]["instr"] for r in rs]
    s = [r["per_call"]["setup_instr"] for r in rs]
    dev = 100.0 * (max(v) - min(v)) / max(min(v), 1e-9)
    worst = max(worst, dev)
    bad += dev > 2.0
    print("%-14s B-A %s   setup %s   deviation %.2f%%   flags %s" % (f, v, [round(x) for x in s], dev, sorted({x for r in rs for x in r["flags"]})))
print("blocks %d, over 2 percent: %d, worst %.2f%%" % (len(blocks), bad, worst))
sys.exit(1 if bad else 0)
