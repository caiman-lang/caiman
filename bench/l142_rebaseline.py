#!/usr/bin/env python3
"""Lane 142 S2: compare every frame-size and allocation prediction that bench/alloc_run.py covers with the numbers of the train head,
and (with --write) register a superseding row for each one that moved. Standard library only.

  python3 bench/l142_rebaseline.py [--write]

Inputs: bench/alloc/l142_{produce_20000,fetch_20000,produce1000_5000,connect_200,connect_2000}.json (alloc_run.py, profile build).
A row is OFF when the new number is more than 10 percent from the row's recorded measured number, or outside the claimed range by more
than 10 percent of the nearest bound (rule fixed before the comparison). OFF rows get `superseded_by`; the new row `L142-<id>` is
retrospective (p null, outside the Brier set) and its outcome says whether the OLD claim holds on the train head."""
import json, os, sys
HERE = os.path.dirname(os.path.abspath(__file__)); A = os.path.join(HERE, "alloc"); P = os.path.join(HERE, "primitives", "predictions.json")
ld = lambda n: json.load(open(os.path.join(A, n)))
prod, fet, p1k, c200, c2000 = ld("l142_produce_20000.json"), ld("l142_fetch_20000.json"), ld("l142_produce1000_5000.json"), ld("l142_connect_200.json"), ld("l142_connect_2000.json")
req = lambda r: r["provenance"]["requests"]
per = lambda r, k: r["totals"][k] / req(r)
def frames(r):
    fr = [v for v in r["sites"].values() if v["kind"] == "frame"]
    return sum(v["count"] for v in fr) / req(r), sum(v["zeroed_bytes"] for v in fr) / req(r)
pf, pz = frames(prod); ff, fz = frames(fet)
# id: (now, unit, claim_lo, claim_hi, recorded, what)   claim bounds None = open
T = {
  "L19-1": (pz, "B zeroed by frame sites per Produce request", 6276, 6476, 6386.8, "frames %.3f per request (claim 4.0 +/- 0.05: holds)" % pf),
 "L19-2": (fz, "B zeroed by frame sites per Fetch request", 8676, 8876, 8818.8, "frames %.3f per request (claim 4.0 +/- 0.05: holds)" % ff),
 "L3-P100-ALLOC": (per(prod, "allocs"), "allocations per Produce(100) request", 6, 12, 6.0, ""),
 "L3-P100-ZERO": (per(prod, "bytes_zeroed"), "bytes zeroed per Produce(100) request", 300, 1000, 5417, ""),
 "L3-P100-COPY": (per(prod, "bytes_copied"), "bytes copied per Produce(100) request (counter bytes_copied)", 31000, 34000, 33120, "the counter composition is not re-derived here (user vs kernel copies unverified)"),
 "L3-P1000-ALLOC": (per(p1k, "allocs"), "allocations per Produce(1000) request", 6, 12, 6.0, ""),
 "L3-P1000-ZERO": (per(p1k, "bytes_zeroed"), "bytes zeroed per Produce(1000) request", 300, 1000, 5426, ""),
 "L3-P1000-COPY": (per(p1k, "bytes_copied"), "bytes copied per Produce(1000) request (counter bytes_copied)", 320000, 340000, 330127, "counter composition not re-derived (unverified)"),
 "L3-F-ZERO": (per(fet, "bytes_zeroed"), "bytes zeroed per Fetch request", 0, 4000, 7432, ""),
 "L3-F-ALLOC": (per(fet, "allocs"), "allocations per Fetch request", 5, 10, 9.1, ""),
 "L29-2": (per(fet, "allocs"), "allocations per Fetch request (Produce %.3f)" % per(prod, "allocs"), 5.07, 5.11, 6.00, ""),
 "L29-8": (per(prod, "bytes_zeroed"), "bytes zeroed per Produce request (Fetch %.1f)" % per(fet, "bytes_zeroed"), 0, 1800, 901, ""),
 "L141-L2-ALLOC": (per(prod, "allocs"), "allocations per Produce request", None, None, 4.02, "claim (fall of 10) was impossible and stays a miss"),
 "L140-FZ": (per(fet, "bytes_zeroed"), "bytes zeroed per Fetch request", 0, 210.2, 100.7, ""),
 "L140-PZ": (per(prod, "bytes_zeroed"), "bytes zeroed per Produce request", 0, 4096, 134.6, ""),
 "SL-PZ": (per(prod, "bytes_zeroed"), "bytes zeroed per Produce request", 0, 1000, 134.6, ""),
 "D86.1-T1": (per(prod, "allocs"), "allocations per Produce request", 0, 12, 31.0, "target 12 was for B3; recorded 31.0 was B3"),
 "L11-MOVE-ALLOC": (per(prod, "allocs"), "allocations per Produce(100) request", 5.0, 5.0, 5.0, "B5a move build"),
}
def off(now, lo, hi, rec):
    d_rec = abs(now - rec) / rec * 100 if rec else 0
    d_claim = 0.0
    if lo is not None and now < lo: d_claim = (lo - now) / lo * 100 if lo else 0
    if hi is not None and now > hi: d_claim = (now - hi) / hi * 100
    return d_rec, d_claim
rows = {r["id"]: r for r in json.load(open(P))["items"]}
out, new_rows = [], []
for rid, t in T.items():
    if t is None: continue
    now, unit, lo, hi, rec, note = t
    d_rec, d_claim = off(now, lo, hi, rec)
    is_off = d_rec > 10 or d_claim > 10
    holds = (lo is None or now >= lo) and (hi is None or now <= hi)
    if rid == "L141-L2-ALLOC": holds = False; is_off = d_rec > 10
    out.append({"id": rid, "metric": unit, "now": round(now, 3), "recorded": rec, "moved_vs_recorded_pct": round(d_rec, 1), "outside_claim_pct": round(d_claim, 1), "off": is_off, "old_claim_holds_now": holds})
    if is_off:
        old = rows[rid]
        new_rows.append({"id": "L142-" + rid, "source": "lane 142 S2 re-baseline (2026-10-17); retrospective row, outside the Brier set (p null). Supersedes " + rid + ". Provenance (DECISIONS 73.1): bench/alloc_run.py profile build, " + str(req(prod)) + " Produce / Fetch requests (Produce(1000): " + str(req(p1k)) + "), 64 conns, compiler = train head 207f6fea (lane 142 worktree, binary built from 207f6fea sources), C via gcc -O2 -fpeel-loops (tools/default_cflags.txt), host laptop i7-10750H (loaded); reports bench/alloc/l142_*.json.",
            "text": "Re-baseline of " + rid + ": " + old["text"], "claimed": old["claimed"], "p": None, "evidence_class": old.get("evidence_class", "cost-model"),
            "measured": "%.4g %s (was %s)%s" % (now, unit, rec, "; " + note if note else ""), "outcome": "hit" if holds else "miss",
            "reason": "Train head after lanes 029 (frame prefix zeroing), 140 (frames clear only dropped places), 141 and 121: the old claim %s on the new number." % ("holds" if holds else "does not hold"),
            "event_occurred": holds, "duplicate_of": None, "claim_semantics": old.get("claim_semantics"), "leg_of": None, "supersedes": rid})
# Two rows that are not a number against a range: a rank (L19-3) and a growth count (L29-1).
sites = sorted(prod["sites"].values(), key=lambda v: -v["zeroed_bytes"])
top, topf = sites[0], next(v for v in sites if v["kind"] == "frame")
l193 = {"id": "L19-3", "metric": "rank 1 site by zeroed bytes (Produce)", "now": "%s %s:%d %.1f B/req; best frame %s:%d %.1f B/req" % (top["kind"], top["function"], top["line"], top["zeroed_bytes"] / req(prod), topf["function"], topf["line"], topf["zeroed_bytes"] / req(prod)),
        "recorded": "produce_body frame 3208 B/req (49.8 percent)", "moved_vs_recorded_pct": None, "outside_claim_pct": None, "off": top["kind"] != "frame" or topf["function"] != "handle", "old_claim_holds_now": False}
l291 = {"id": "L29-1", "metric": "live blocks at exit after 200 / 2000 connect-close cycles", "now": "%d / %d" % (c200["totals"]["live"], c2000["totals"]["live"]), "recorded": "18 / 18", "moved_vs_recorded_pct": round((c2000["totals"]["live"] - 18) / 18 * 100, 1), "outside_claim_pct": 0.0, "off": False, "old_claim_holds_now": c2000["totals"]["live"] - c200["totals"]["live"] <= 6 and c2000["totals"]["live"] < 100}
out += [l193, l291]
for e in (l193, l291):
    if e["off"]:
        old = rows[e["id"]]
        new_rows.append({"id": "L142-" + e["id"], "source": "lane 142 S2 re-baseline (2026-10-17); retrospective row, outside the Brier set (p null). Supersedes " + e["id"] + ". Provenance as L142-L19-1 (the first row).", "text": "Re-baseline of " + e["id"] + ": " + old["text"],
            "claimed": old["claimed"], "p": None, "evidence_class": old.get("evidence_class", "cost-model"), "measured": "%s (was %s)" % (e["now"], e["recorded"]), "outcome": "hit" if e["old_claim_holds_now"] else "miss",
            "reason": "Lane 140 frames clear only dropped places: the produce frame no longer carries the zeroed bytes; frame sizes are unchanged (3208 B).", "event_occurred": e["old_claim_holds_now"], "duplicate_of": None, "claim_semantics": old.get("claim_semantics"), "leg_of": None, "supersedes": e["id"]})
print(json.dumps(out, indent=1))
print("compared", len(out), "rows; off", len(new_rows))
if "--write" in sys.argv:
    d = json.load(open(P)); ids = {r["id"] for r in d["items"]}
    for r in d["items"]:
        if "L142-" + r["id"] in {n["id"] for n in new_rows}: r["superseded_by"] = "L142-" + r["id"]
    for n in new_rows:
        assert n["id"] not in ids; d["items"].append(n)
    json.dump(d, open(P, "w"), indent=2, ensure_ascii=False)
    open(P, "a").write("\n")
