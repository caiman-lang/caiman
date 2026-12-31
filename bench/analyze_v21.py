#!/usr/bin/env python3
"""Lane 013 (methodology v2.1): per-broker medians, the dirty-page cost (disk against tmpfs per broker), the reference-twin
drift check against the B3 disk series of lane 001, and the L007 diagnostic table. Standard library only.
Usage: python3 bench/analyze_v21.py   (reads bench/results_lane013/*.jsonl and bench/results_v2_B3_W_records.jsonl)"""
import json
import statistics as S
from collections import defaultdict
from pathlib import Path

R = Path(__file__).resolve().parent / "results_lane013"


def load(p):
    return [json.loads(x) for x in Path(p).read_text(encoding="utf-8").splitlines() if x.strip().startswith("{")]


def med(xs):
    xs = [x for x in xs if x is not None]
    return S.median(xs) if xs else None


def f(x, n=1):
    return "n/a" if x is None else ("%.*f" % (n, x))


def runs(recs, role="run"):
    return [r for r in recs if r.get("role") == role and r.get("point") in ("H1", "H2", "H3", "H4")]


def table(name, recs):
    print("\n%s: medians over rounds, all runs with an answer (valid / total in brackets); window cores = CPU/req x rate" % name)
    print("  point broker  valid  req/s    cpu us/req  user  sys   cores  p99 us")
    for pt in ("H1", "H2", "H3", "H4"):
        for b in "ABC":
            rs = [r for r in runs(recs) if r["point"] == pt and r["broker"] == b and r.get("achieved_rps")]
            if not rs:
                continue
            v = [r for r in rs if r.get("valid")]
            print("  %-5s %-6s %d/%d  %8s %9s %6s %5s %6s %8s" % (
                pt, b, len(v), len(rs), f(med([r["achieved_rps"] for r in rs]), 0), f(med([r.get("cpu_us_per_req") for r in rs]), 1),
                f(med([r.get("user_us_per_req") for r in rs]), 1), f(med([r.get("sys_us_per_req") for r in rs]), 1),
                f(med([r.get("window_cores") for r in rs]), 2), f(med([r.get("p99_us") for r in rs]), 0)))


def twin_ref(recs):
    d = defaultdict(list)
    for r in recs:
        if r.get("role") == "ref" and r.get("cpu_us_per_req"):
            d[r["point"]].append(r)
    return d


def main():
    cpu3, cpu4, disk4 = (load(R / n) for n in ("records_cpu_B3_W.jsonl", "records_cpu_B4_W.jsonl", "records_disk_B4_W.jsonl"))
    for n, r in (("CPU series (tmpfs) B3", cpu3), ("CPU series (tmpfs) B4", cpu4), ("DISK series B4", disk4)):
        table(n, r)
    print("\nDIRTY-PAGE COST per broker, B4: disk against tmpfs, medians over all rounds (ratio disk/tmpfs)")
    print("  point broker  req/s ratio  cpu us/req ratio  window cores disk -> tmpfs")
    for pt in ("H1", "H2", "H3", "H4"):
        for b in "BC":
            a = [r for r in runs(disk4) if r["point"] == pt and r["broker"] == b and r.get("achieved_rps")]
            t = [r for r in runs(cpu4) if r["point"] == pt and r["broker"] == b and r.get("achieved_rps")]
            if a and t:
                ra, rt = med([r["achieved_rps"] for r in a]), med([r["achieved_rps"] for r in t])
                ca, ct = med([r["cpu_us_per_req"] for r in a]), med([r["cpu_us_per_req"] for r in t])
                wa, wt = med([r["window_cores"] for r in a]), med([r["window_cores"] for r in t])
                print("  %-5s %-6s %6.2f       %6.2f            %s -> %s" % (pt, b, ra / rt, ca / ct, f(wa, 2), f(wt, 2)))
    print("\nTWIN DRIFT: reference twin (broker C, role ref) CPU us/req medians, disk series, B3 (lane 001, 2026-10-12 morning) against B4 (this lane)")
    old = Path(__file__).resolve().parent / "results_v2_B3_W_records.jsonl"
    if old.exists():
        o, n = twin_ref(load(old)), twin_ref(disk4)
        for pt in ("H1", "H2", "H3", "H4"):
            if o.get(pt) and n.get(pt):
                a, b = med([r["cpu_us_per_req"] for r in o[pt]]), med([r["cpu_us_per_req"] for r in n[pt]])
                print("  %-3s B3-series twin %6.1f us   B4-disk-series twin %6.1f us   ratio %.3f" % (pt, a, b, b / a))
    print("\nL007 DIAGNOSTIC (diag_psi_window3.jsonl): broker cores in the window (>= 0.90 on H1, >= 0.80 on H3 is server-bound), cgroup io PSI stall")
    d = load(R / "diag_psi_window3.jsonl")
    g = defaultdict(list)
    for r in d:
        g[(r["b"], r["wl"], r["data"])].append(r)
    for k in sorted(g):
        ok = [r for r in g[k] if r["status"] == "ok"]
        thr = 0.9 if k[1] == "H1" else 0.8
        stall = [r["psi_io_some_frac"] / 1e6 / 4.0 for r in ok]  # field holds microseconds (span unavailable); 4 s = warm-up + window
        print("  %s %s %-5s n=%d/%d  median cores %s  >=%.2f: %d of %d  io-stall share of the 4 s load [%s]" % (
            k[0], k[1], k[2], len(ok), len(g[k]), f(med([r["broker_cores"] for r in ok]), 2), thr,
            sum(r["broker_cores"] >= thr for r in ok), len(ok), " ".join("%.0f%%" % (100 * s) for s in stall)))
    dips = [r for r in d if r["status"] == "ok" and r["data"] == "disk" and r["broker_cores"] < 0.8]
    sh = [r["psi_io_some_frac"] / 1e6 / 4.0 for r in dips]
    print("  disk runs with broker cores < 0.8 (dips): %d, of which io stall > 5%% of the load time: %d; median stall %.0f%%" % (
        len(dips), sum(s > 0.05 for s in sh), 100 * (med(sh) or 0)))
    print("  tmpfs runs with any io stall: %d of %d" % (sum(1 for r in d if r["data"] == "tmpfs" and r["status"] == "ok" and r["psi_io_some_frac"] > 0),
                                                    sum(1 for r in d if r["data"] == "tmpfs" and r["status"] == "ok")))


if __name__ == "__main__":
    main()
