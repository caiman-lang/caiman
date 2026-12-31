#!/usr/bin/env python3
"""Lane 046: reads bench/child_test/results.tsv (one row per layer, part, run) and writes baseline.tsv
(layer part median total bar pass commit), the table tools/layer_check.sh reads. Median of the three runs (PROTOCOL section 2)."""
import csv, os, statistics, collections
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
D = os.path.join(ROOT, "bench/child_test")
import sys
# aggregate.py            -> baseline.tsv from set `programs` (round 1, the ratchet's table; never rewritten by round 2)
# aggregate.py programs_v3 -> round3.tsv from set `programs_v3` (round 3, lane 045)
# aggregate.py programs_v2 -> round2.tsv from set `programs_v2` (round 2, lane 044)
sset = sys.argv[1] if len(sys.argv) > 1 else "programs"
outname = {"programs": "baseline.tsv", "programs_v2": "round2.tsv", "programs_v3": "round3.tsv"}.get(sset, f"{sset}.tsv")
g = collections.OrderedDict()
for r in csv.DictReader(open(os.path.join(D, "results.tsv")), delimiter="\t"):
    if r["set"] == sset:
        g.setdefault((r["layer"], r["part"]), []).append(r)
with open(os.path.join(D, outname), "w") as f:
    f.write("layer\tpart\tmedian\ttotal\tbar\tpass\tcommit\truns\tscores\n")
    for (L, p), rows in sorted(g.items()):
        sc = [int(r["score"]) for r in rows]; med = statistics.median(sc); bar = int(rows[0]["bar"])
        f.write(f"{L}\t{p}\t{med:g}\t{rows[0]['total']}\t{bar}\t{'yes' if med >= bar else 'no'}\t{rows[0]['commit']}\t{len(sc)}\t{','.join(map(str, sc))}\n")
print(open(os.path.join(D, outname)).read())
