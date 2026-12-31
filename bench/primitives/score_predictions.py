#!/usr/bin/env python3
"""Calibration summary of the registered predictions in predictions.json (python3 standard library only).
Convention: outcome 'hit' = the claimed range or event occurred; 'miss' = it did not (so a low-probability event that did not occur
is a 'miss' of the claim with p small, and contributes (p - 0)^2). pending = not yet testable; untestable = cannot be scored.
Duplicates (duplicate_of set) and items without a stated probability are excluded from the Brier score."""
import json, os, sys
HERE = os.path.dirname(os.path.abspath(__file__))
data = json.load(open(os.path.join(HERE, "predictions.json")))["items"]

scored = [x for x in data if x["outcome"] in ("hit", "miss") and not x.get("duplicate_of") and not x.get("leg_of")]
prob = [x for x in scored if x["p"] is not None]
nop = [x for x in scored if x["p"] is None]

def brier(items):
    return sum((x["p"] - (1.0 if x["outcome"] == "hit" else 0.0)) ** 2 for x in items) / len(items) if items else float("nan")

print("REGISTERED PREDICTIONS: %d items" % len(data))
for o in ("hit", "miss", "pending", "untestable"):
    print("  %-10s %3d" % (o, sum(1 for x in data if x["outcome"] == o)))
print("  duplicates excluded from scoring: %d; legs of a conjunction (listed, scored once through the conjunction): %d" % (sum(1 for x in data if x.get("duplicate_of")), sum(1 for x in data if x.get("leg_of"))))
print()
print("SCORED WITH A STATED PROBABILITY (n=%d)" % len(prob))
if prob:
    b = brier(prob)
    base = sum(1.0 if x["outcome"] == "hit" else 0.0 for x in prob) / len(prob)
    print("  Brier score: %.3f   (always-0.5 forecaster: 0.250; constant base-rate %.2f forecaster: %.3f; 0 is perfect)" % (b, base, base * (1 - base)))
    print("  mean stated probability %.2f against observed hit rate %.2f" % (sum(x["p"] for x in prob) / len(prob), base))
    print("  hit rate by probability bucket (bucket: n, mean p, hits, hit rate):")
    for lo, hi in ((0.0, 0.3), (0.3, 0.5), (0.5, 0.7), (0.7, 1.01)):
        bs = [x for x in prob if lo <= x["p"] < hi]
        if bs:
            h = sum(1 for x in bs if x["outcome"] == "hit")
            print("    [%.1f, %.1f)  n=%2d  mean p=%.2f  hits=%2d  hit rate=%.2f" % (lo, min(hi, 1.0), len(bs), sum(x["p"] for x in bs) / len(bs), h, h / len(bs)))
    print("  by evidence class (n, mean p, hit rate, Brier):")
    for cl in sorted(set(x["evidence_class"] for x in prob)):
        bs = [x for x in prob if x["evidence_class"] == cl]
        h = sum(1 for x in bs if x["outcome"] == "hit")
        print("    %-18s n=%2d  mean p=%.2f  hit rate=%.2f  Brier=%.3f" % (cl, len(bs), sum(x["p"] for x in bs) / len(bs), h / len(bs), brier(bs)))
    print("  caution: n is small and the items are not independent (several share one cause: the CRC cost, the host, the series); read as a record, not an estimate.")
print()
mod = [x for x in scored if x["id"].startswith("M87")]
print("COST-MODEL PREDICTIONS (87.2) scored so far: %d, hits %d (instructions inside the placeholder band, point +8.8%%), misses %d (cycles)" % (len(mod), sum(1 for x in mod if x["outcome"] == "hit"), sum(1 for x in mod if x["outcome"] == "miss")))
print()
print("SCORED WITHOUT A STATED PROBABILITY (intervals and targets), n=%d: hits %d, misses %d" % (len(nop), sum(1 for x in nop if x["outcome"] == "hit"), sum(1 for x in nop if x["outcome"] == "miss")))
for x in nop:
    print("  %-10s %-6s %s | claimed %s | measured %s" % (x["id"], x["outcome"], x["text"][:70], x["claimed"][:40], (x["measured"] or "")[:50]))
print()
print("MISS LIST (every scored miss, probability, claimed vs measured)")
for x in scored:
    if x["outcome"] == "miss":
        print("  %-9s p=%-5s [%s] %s\n      claimed: %s\n      measured: %s\n      %s" % (x["id"], x["p"], x["evidence_class"], x["text"][:110], x["claimed"], x["measured"], x["reason"][:200]))
print()
unt = [x for x in data if x["outcome"] == "untestable"]
print("UNTESTABLE (%d), with the reason" % len(unt))
for x in unt:
    print("  %-9s %s -- %s" % (x["id"], x["text"][:70], x["reason"][:160]))
print()
pend = [x for x in data if x["outcome"] == "pending"]
print("PENDING: %d items, grouped by what is missing" % len(pend))
groups = {}
for x in pend:
    key = x["reason"].split(";")[0][:60]
    groups.setdefault(key, []).append(x["id"])
for k, v in sorted(groups.items(), key=lambda kv: -len(kv[1])):
    print("  %2d  %s: %s" % (len(v), k, ", ".join(v[:8]) + (" ..." if len(v) > 8 else "")))
