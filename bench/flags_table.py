#!/usr/bin/env python3
"""Lane 033: render the flag-sweep JSON files (bench/flags_sweep.py) as markdown tables, deltas against the -O2 row."""
import json, sys, os
D = sys.argv[1] if len(sys.argv) > 1 else "scratch/l033"
def load(n):
    p = os.path.join(D, n + ".json")
    return json.load(open(p)) if os.path.exists(p) else None
def pct(a, b): return "%+.1f%%" % (100.0 * (a - b) / b)
k, b, g, w = load("kernels"), load("broker"), load("gcctime"), load("wall")
rows = list(k["provenance"]["rows"])
flags = k["provenance"]["rows"]
print("Provenance: compiler %s, gcc %s, host %s, loadavg %.1f at write; instructions are callgrind Collected (small scale, 3 repeats, spread %s)." % (
    k["provenance"]["compiler_commit"], k["provenance"]["gcc"], k["provenance"]["host"], k["provenance"]["loadavg"],
    "0 on every cell" if all(len(set(v["ir"])) == 1 for v in k["results"].values()) else "see raw"))
progs = ["K1", "K2", "K3", "K4a", "K4b", "K4c"]
print("\n### Instructions (user, Ir) versus the -O2 row\n")
extra = ["Produce", "Fetch"] if b else []
print("| row | flags | " + " | ".join(progs + extra) + " |"); print("|---|---|" + "---|" * (len(progs) + len(extra)))
def cell(res, key, base): return pct(min(res[key]), min(base))
for r in rows:
    cs = []
    for p in progs:
        cs.append("%s (%d)" % (pct(k["results"][p + "/" + r]["ir"][0], k["results"][p + "/O2"]["ir"][0]), k["results"][p + "/" + r]["ir"][0]) if r != "O2" else "%d" % k["results"][p + "/O2"]["ir"][0])
    if b:
        for m in ("produce", "fetch"):
            key = "%s/%s" % (m, r)
            cs.append(("%s (%.0f)" % (pct(sum(b["results"][key]) / len(b["results"][key]), sum(b["results"][m + "/O2"]) / len(b["results"][m + "/O2"])), sum(b["results"][key]) / len(b["results"][key]))) if (key in b["results"] and r != "O2") else ("%.0f" % (sum(b["results"][key]) / len(b["results"][key])) if key in b["results"] else "n/a"))
    print("| %s | `%s` | %s |" % (r, flags[r], " | ".join(cs)))
print("\n### .text size (bytes, `size`) versus the -O2 row\n")
print("| row | " + " | ".join(progs + (["broker"] if b else [])) + " |"); print("|---|" + "---|" * (len(progs) + (1 if b else 0)))
for r in rows:
    cs = ["%d (%s)" % (k["results"][p + "/" + r]["text"], pct(k["results"][p + "/" + r]["text"], k["results"][p + "/O2"]["text"])) for p in progs]
    if b and "text/" + r in b["results"]:
        cs.append("%d (%s)" % (b["results"]["text/" + r], pct(b["results"]["text/" + r], b["results"]["text/O2"])))
    print("| %s | %s |" % (r, " | ".join(cs)))
print("\n### Checksums (`chk` lines of the small-scale run) equal to the -O2 row\n")
print("| row | " + " | ".join(progs) + " |"); print("|---|" + "---|" * len(progs))
for r in rows:
    print("| %s | %s |" % (r, " | ".join("equal" if k["results"][p + "/" + r]["chk"] == k["results"][p + "/O2"]["chk"] and k["results"][p + "/O2"]["chk"] else "DIFFERENT" for p in progs)))
if g:
    print("\n### gcc CPU seconds (`-c`, user+sys, minimum of repeats) versus the -O2 row\n")
    print("| row | broker.c | 100k-line program (emit_scaling generator) |"); print("|---|---|---|")
    for r in g["provenance"]["rows"]:
        bk, big = g["results"].get("broker/" + r), g["results"].get("p100k/" + r)
        print("| %s | %s | %s |" % (r, "%.2f s (x%.3f)" % (min(bk), min(bk) / min(g["results"]["broker/O2"])) if bk else "n/a",
                                   "%.1f s (x%.3f), n=%d" % (min(big), min(big) / min(g["results"]["p100k/O2"]), len(big)) if big else "n/a"))
if w:
    print("\n### Wall clock, full scale, `perf stat` cycles:u (indicative; interleaved rounds, minimum), versus -O2\n")
    print("| program | row | cycles:u min | vs -O2 | instructions:u min | vs -O2 |"); print("|---|---|---|---|---|---|")
    for key, v in w["results"].items():
        p, r = key.split("/"); base = w["results"][p + "/O2"]
        cy, ins = min(x["cycles:u"] for x in v), min(x["instructions:u"] for x in v)
        bcy, bins = min(x["cycles:u"] for x in base), min(x["instructions:u"] for x in base)
        print("| %s | %s | %d | %s | %d | %s |" % (p, r, cy, pct(cy, bcy), ins, pct(ins, bins)))
