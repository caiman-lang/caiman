#!/usr/bin/env python3
"""Lane 049: noise of instructions:u across separate `caiman-proto bench` invocations (BENCH_DESIGN section 6, experiment 1).
  bench_noise.py PATH [--runs 5] [-j 4] [--bin prototype/target/release/caiman-proto] [--out FILE.json]
Each invocation is a fresh process tree (new pilot, new N, new binary build). Per row, spread = (max - min) / median of the
per-call instruction count over the runs, in percent. Prints the distribution; exit 0. Standard library only."""
import json, os, statistics, subprocess, sys

def main(argv):
    path = argv[0]
    runs = int(argv[argv.index("--runs") + 1]) if "--runs" in argv else 5
    binp = argv[argv.index("--bin") + 1] if "--bin" in argv else "prototype/target/release/caiman-proto"
    out = argv[argv.index("--out") + 1] if "--out" in argv else None
    jobs = argv[argv.index("-j") + 1] if "-j" in argv else "1"
    extra = ["-j", jobs]
    per = {}
    meta = {}
    for _ in range(runs):
        text = subprocess.run([binp, "bench", path, "--json"] + extra, capture_output=True, text=True).stdout
        for l in text.splitlines():
            if not l.startswith("{"):
                continue
            r = json.loads(l)
            if r["verdict"] != "pass" or r["per_call"] is None or r["per_call"]["instr"] is None:
                continue
            per.setdefault(r["unit"] + " " + r["name"], []).append((r["per_call"]["instr"], r["n"], r["flags"], r["metric_source"], r["provenance"]["load_avg"]))
    rows = []
    for k, v in per.items():
        xs = [x[0] for x in v]
        med = statistics.median(xs)
        spread = 100.0 * (max(xs) - min(xs)) / med if med else 0.0
        rows.append({"row": k, "runs": len(xs), "median_instr": med, "spread_pct": spread, "min": min(xs), "max": max(xs),
                     "n": sorted({x[1] for x in v}), "flags": sorted({f for x in v for f in x[2]}), "load": [x[4] for x in v]})
    sp = sorted(r["spread_pct"] for r in rows)
    summary = {"rows": len(rows), "runs": runs, "spread_pct_median": statistics.median(sp) if sp else None,
               "spread_pct_max": max(sp) if sp else None, "rows_over_0_1_pct": sum(1 for s in sp if s > 0.1),
               "rows_over_0_01_pct": sum(1 for s in sp if s > 0.01), "rows_exact": sum(1 for s in sp if s == 0.0)}
    for r in sorted(rows, key=lambda r: -r["spread_pct"]):
        print("%-60s median %12.2f  spread %.5f%%  N %s %s" % (r["row"][:60], r["median_instr"], r["spread_pct"], r["n"], ",".join(r["flags"])))
    print(json.dumps(summary))
    if out:
        json.dump({"summary": summary, "rows": rows}, open(out, "w"), indent=1)
        open(out, "a").write("\n")

if __name__ == "__main__":
    main(sys.argv[1:])
