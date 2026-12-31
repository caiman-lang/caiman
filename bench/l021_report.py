#!/usr/bin/env python3
"""Lane 021: markdown tables from the JSON of l021_measure.py (kernels.json, broker_AB.json, broker_C.json)."""
import json, re, statistics, sys
S = "scratch/l021/"
k = json.load(open(S + "kernels.json")); b = json.load(open(S + "broker_AB.json")); b.update(json.load(open(S + "broker_C.json")))
def pct(x, y): return "%+.2f%%" % (100.0 * (x - y) / y)
print("| Kernel (small scale) | A: old lowering | B: new, restrict on | C: new, --no-restrict | B vs A (lowering) | B vs C (restrict) |\n|---|---|---|---|---|---|")
for n in ["K1", "K2", "K3", "K4a", "K4b", "K4c"]:
    m = {v: statistics.median(k["%s/%s" % (n, v)]) for v in "ABC"}
    sp = max(max(k["%s/%s" % (n, v)]) - min(k["%s/%s" % (n, v)]) for v in "ABC")
    print("| %s | %d | %d | %d | %s | %s |" % (n, m["A"], m["B"], m["C"], pct(m["B"], m["A"]), pct(m["B"], m["C"])))
PARSE = r"^(produce_body|owner|handle|call|batch_at|last_delta|sub|is_events)(_step)?$"
def med(runs, f): return statistics.median(f(r) for r in runs)
def parse(r): return sum(v for kx, v in r["rows"].items() if re.match(PARSE, kx))
print("\n| Broker per request (callgrind, n=2000) | A: old lowering | B: new, restrict on | C: new, --no-restrict | B vs A | B vs C |\n|---|---|---|---|---|---|")
for mode in ["produce", "fetch"]:
    t = {v: med(b["%s/%s" % (mode, v)], lambda r: r["total"]) for v in "ABC"}
    print("| %s total | %.0f | %.0f | %.0f | %s | %s |" % (mode, t["A"], t["B"], t["C"], pct(t["B"], t["A"]), pct(t["B"], t["C"])))
    if mode == "produce":
        t = {v: med(b["produce/%s" % v], parse) for v in "ABC"}
        print("| produce parse-stage group | %.0f | %.0f | %.0f | %s | %s |" % (t["A"], t["B"], t["C"], pct(t["B"], t["A"]), pct(t["B"], t["C"])))
print("\nSpread of the three repeats (max - min, percent of the median): " + ", ".join(
    "%s/%s %.2f%%" % (m, v, 100.0 * (max(r["total"] for r in b["%s/%s" % (m, v)]) - min(r["total"] for r in b["%s/%s" % (m, v)])) / med(b["%s/%s" % (m, v)], lambda r: r["total"]))
    for m in ["produce", "fetch"] for v in "ABC"))
print("\nProduce, functions that changed most (A to B, instructions per request, median of 3):")
fa = {}; 
for v in "AB":
    names = set().union(*[set(r["rows"]) for r in b["produce/%s" % v]])
    fa[v] = {n: statistics.median(r["rows"].get(n, 0) for r in b["produce/%s" % v]) for n in names}
d = sorted(((fa["B"].get(n, 0) - fa["A"].get(n, 0), n) for n in set(fa["A"]) | set(fa["B"])), key=lambda x: x[0])
for x, n in d[:6] + d[-3:]:
    print("  %-34s %8.0f -> %8.0f  (%+.0f)" % (n, fa["A"].get(n, 0), fa["B"].get(n, 0), x))
