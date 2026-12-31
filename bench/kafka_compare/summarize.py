#!/usr/bin/env python3
"""Summary of lane 014 records: per cell, per-broker medians with bootstrap 95% intervals, paired Caiman/Kafka
ratios per round with bootstrap intervals, invalid runs listed, and the pre-registered thresholds T1 to T5
(PREREGISTER.md) scored. Standard library only; uses bench/stats_v2.py for the bootstrap.

    summarize.py --series cpu DIR [DIR ...]     (each DIR holds records.jsonl; later DIRs are appended)
Prints to stdout; the committed files are results_cpu.txt and results_disk.txt.
Lane 217: when the records hold a third arm N (run.py --third-tag), each cell also prints N's medians and the paired
ratios N/K and N/B; without N the output is unchanged.
"""
import argparse
import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import stats_v2 as st  # noqa: E402

METRICS = [("mb_per_s", "MB/s", 1, +1), ("records_per_s", "records/s", 0, +1), ("achieved_rps", "req/s", 0, +1),
           ("cpu_s_per_gb", "CPU-s/GB", 2, -1), ("p50_us", "p50 us", 0, -1), ("p99_us", "p99 us", 0, -1),
           ("p999_us", "p999 us", 0, -1), ("peak_kb", "peak RSS kB", 0, -1), ("util_cores", "broker cores used", 2, 0)]
THRESHOLDS = [  # id, text, series, cell, metric, op, bound
    ("T1", "cpu, K1KB-1p, 4 conns: Caiman MB/s / Kafka >= 0.50", "cpu", "core-4c-none", "mb_per_s", ">=", 0.50),
    ("T2", "cpu, K1KB-1p, 4 conns: Caiman CPU-s/GB / Kafka <= 1.0", "cpu", "core-4c-none", "cpu_s_per_gb", "<=", 1.0),
    ("T3", "cpu, open loop 50% of own peak, 4 conns: Caiman p99 / Kafka <= 2.0", "cpu", "open50-4c", "p99_us", "<=", 2.0),
    ("T4", "cpu, K1KB-1p, 4 conns: Caiman peak RSS / Kafka <= 0.25", "cpu", "core-4c-none", "peak_kb", "<=", 0.25),
    ("T5", "disk, fsync, K1KB-1p, 4 conns: Caiman MB/s / Kafka >= 0.80", "disk", "core-4c-fsync", "mb_per_s", ">=", 0.80),
]


def load(dirs):
    recs = []
    for d in dirs:
        p = Path(d) / "records.jsonl"
        if p.exists():
            recs += [json.loads(ln) for ln in p.read_text(encoding="utf-8").splitlines() if ln.strip()]
    return [r for r in recs if not r.get("smoke")]


def med_ci(vals):
    if len(vals) < 2:
        return (vals[0], None, None) if vals else (None, None, None)
    lo, hi = st._bootstrap_ci(vals, st.BOOTSTRAP_RESAMPLES, st.BOOTSTRAP_SEED)
    return statistics.median(vals), lo, hi


def pairs(recs, cell, key, num="B", den="K"):
    by = {}
    for r in recs:
        if r["cell"] == cell and r.get("valid") and r.get(key) is not None:
            by.setdefault(r["round"], {})[r["broker"]] = r[key]
    rounds = sorted(k for k, v in by.items() if den in v and num in v)
    return [by[k][den] for k in rounds], [by[k][num] for k in rounds]


def fmt(x, d):
    return "n/a" if x is None else ("%.*f" % (d, x))


def ratio(recs, cell, key, num="B", den="K"):
    k, b = pairs(recs, cell, key, num, den)
    if not k:
        return None
    return st.paired_ratio_summary(k, b)


def ratio_text(rs):
    return "%s [%s, %s] (%d)" % (fmt(rs["median"], 3), fmt(rs["ci_low"], 3), fmt(rs["ci_high"], 3), rs["n"]) if rs else "n/a"


def median_text(vals, d):
    m, lo, hi = med_ci(vals)
    return "%s [%s, %s]" % (fmt(m, d), fmt(lo, d), fmt(hi, d)) if m is not None else "n/a"


def score(rs, op, bound):
    if rs is None:
        return "no data"
    ok_med = rs["median"] >= bound if op == ">=" else rs["median"] <= bound
    ok_all = rs["ci_low"] >= bound if op == ">=" else rs["ci_high"] <= bound
    return "MET" if ok_med and ok_all else ("NOT MET" if not ok_med else "UNDECIDED (median satisfies, interval does not)")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--series", required=True, choices=["cpu", "disk"])
    ap.add_argument("--loose", action="store_true",
                    help="count a run whose only invalidity is loadgen_cpu_fraction >= 0.70 as valid (labelled, for fetch rows)")
    ap.add_argument("dirs", nargs="+")
    a = ap.parse_args()
    recs = [r for r in load(a.dirs) if r["series"] == a.series]
    if a.loose:
        for r in recs:
            if not r.get("valid") and r["status"].startswith("invalid: loadgen_cpu_fraction") and ";" not in r["status"]:
                r["valid"] = True
                r["loose"] = True
    cells = []
    for r in recs:
        if r["cell"] not in cells:
            cells.append(r["cell"])
    print("Lane 014 results, series %s (data dir %s). Caiman = B5b (B), Kafka 4.3.1 (K). Ratios are Caiman / Kafka, "
          "paired per round, median with bootstrap 95%% interval (10,000 resamples)." % (
              a.series, "tmpfs" if a.series == "cpu" else "on disk"))
    if any(r["broker"] == "N" for r in recs):
        print("Third arm N (run.py --third-tag): a second Caiman image in the same rounds (orders KBN, BNK, NKB); its "
              "ratios N/K and N/B are paired per round like C/K.")
    for cell in cells:
        rows = [r for r in recs if r["cell"] == cell]
        sample = rows[0]
        valid = [r for r in rows if r.get("valid")]
        print("\n== %s: %s, %d conns, %d B values x %d records, policy %s%s ==" % (
            cell, sample["mode"], sample["conns"], sample["size"], sample["records"], sample["policy"],
            ", open loop (rate per broker %s)" % sorted({(r["broker"], round(r["rate"], 1)) for r in rows if r.get("rate")})
            if sample.get("rate") else ", closed loop"))
        print("runs %d, valid %d%s" % (len(rows), len(valid), " (of which %d valid only under --loose: loadgen fraction at or above 0.70, "
              "so the generator may limit the rate)" % sum(1 for r in valid if r.get("loose")) if any(r.get("loose") for r in valid) else ""))
        print("%-18s %28s %28s   %s" % ("metric", "Kafka median [95%]", "Caiman median [95%]", "ratio C/K [95%] (n pairs)"))
        for key, label, d, _ in METRICS:
            cols = [median_text([r[key] for r in valid if r["broker"] == w and r.get(key) is not None], d) for w in "KB"]
            print("%-18s %28s %28s   %s" % (label, cols[0], cols[1], ratio_text(ratio(recs, cell, key))))
        if any(r["broker"] == "N" for r in rows):
            print("valid runs per arm: %s" % ", ".join("%s %d of %d" % (w, sum(1 for r in valid if r["broker"] == w),
                                                                       sum(1 for r in rows if r["broker"] == w))
                                                      for w in "KBN"))
            print("%-18s %28s   %-30s %s" % ("metric", "Caiman N median [95%]", "ratio N/K [95%] (n pairs)",
                                             "ratio N/B [95%] (n pairs)"))
            for key, label, d, _ in METRICS:
                col = median_text([r[key] for r in valid if r["broker"] == "N" and r.get(key) is not None], d)
                print("%-18s %28s   %-30s %s" % (label, col, ratio_text(ratio(recs, cell, key, "N", "K")),
                                                 ratio_text(ratio(recs, cell, key, "N", "B"))))
        gcs = [r for r in valid if r["broker"] == "K" and r.get("gc_pauses") is not None]
        if gcs:
            print("Kafka GC (cumulative over the container's life, medians): pauses %s, total pause ms %s; last pause line: %s" % (
                fmt(statistics.median(r["gc_pauses"] for r in gcs), 0), fmt(statistics.median(r["gc_pause_ms"] for r in gcs), 0),
                gcs[-1].get("gc_last", "").strip()))
        low = [r for r in valid if r.get("util_cores") is not None and r["broker"] == "B" and r["util_cores"] < 0.80 and not r.get("rate")]
        if low and not sample.get("rate"):
            print("note: Caiman used under 0.80 core in %d of its valid closed-loop runs (median %.2f): its throughput is then not "
                  "server-bound (generator, loopback or latency limited), so MB/s ratios show a floor for Caiman; CPU-s/GB still counts." % (
                      len(low), statistics.median(r["util_cores"] for r in low)))
        low_n = [r for r in valid if r.get("util_cores") is not None and r["broker"] == "N" and r["util_cores"] < 0.80 and not r.get("rate")]
        if low_n and not sample.get("rate"):
            print("note: Caiman N used under 0.80 core in %d of its valid closed-loop runs (median %.2f), read as for Caiman above." % (
                len(low_n), statistics.median(r["util_cores"] for r in low_n)))
        inv = [r for r in rows if not r.get("valid")]
        if inv:
            print("INVALID runs (excluded):")
            for r in inv:
                print("  round %d broker %s: %s" % (r["round"], r["broker"], r["status"]))
    print("\n== Pre-registered thresholds (PREREGISTER.md) ==")
    for tid, text, series, cell, key, op, bound in THRESHOLDS:
        if series != a.series:
            continue
        rs = ratio(recs, cell, key)
        print("%s  %s: ratio %s -> %s" % (tid, text, "%s [%s, %s] n=%d" % (fmt(rs["median"], 3), fmt(rs["ci_low"], 3),
              fmt(rs["ci_high"], 3), rs["n"]) if rs else "n/a", score(rs, op, bound)))


if __name__ == "__main__":
    main()
