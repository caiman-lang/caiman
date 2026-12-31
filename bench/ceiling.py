#!/usr/bin/env python3
"""Load generator ceiling against the null server (DECISIONS 72.2). Standard library only.

For each connection count (8, 64, 256) loadgen2 runs closed loop against bench/nullserver for a timed
window (warm-up first) and reports the achieved requests/s, the loadgen CPU fraction and the null
server's CPU in cores. The ceiling is the highest achieved rate with no errors. A broker run is
server-bound only when its achieved rate is below 70 percent of this ceiling (stats_v2.saturation_check).

Usage: python3 bench/ceiling.py [--duration 5] [--warmup-seconds 1] [--threads 4]
Writes nothing into bench/. Every server it starts is stopped.
"""
import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import harness_v2 as h  # noqa: E402
import stats_v2  # noqa: E402

CONNS = (8, 64, 256)


def measure(duration_s=5.0, warmup_s=1.0, threads=4, conns=CONNS, out_dir=None):
    h.build(h.LOADGEN2_MANIFEST, h.LOADGEN2)
    h.build(h.NULLSERVER_MANIFEST, h.NULLSERVER)
    out_dir = Path(out_dir or (h.SCRATCH / "ceiling"))
    rows = []
    for c in conns:
        port = h.free_port()
        proc, _ = h.start([str(h.NULLSERVER), "--port", str(port)], out_dir / ("nullserver-c%d.stderr" % c))
        try:
            rc, js, err = h.run_loadgen(
                ["--port", port, "--conns", c, "--threads", threads, "--duration", duration_s,
                 "--warmup-seconds", warmup_s, "--records", 100, "--size", 100, "--cpu-pid", proc.pid],
                timeout=duration_s * 10 + 120)
            row = {"conns": c, "rc": rc, "err": err[-200:]}
            if js is not None:
                ns = js.get("broker_cpu_ns")
                row.update({"achieved_rps": js["achieved_rps"], "errors": js["errors"], "dropped": js["dropped"],
                            "loadgen_cpu_fraction": js["loadgen_cpu_fraction"],
                            "null_server_cores": (ns / (js["wall_s"] * 1e9)) if ns is not None else None})
            rows.append(row)
        finally:
            h.stop(proc)
    good = [r for r in rows if r.get("achieved_rps") is not None and r.get("errors") == 0]
    best = max(good, key=lambda r: r["achieved_rps"]) if good else None
    return {"rows": rows, "ceiling_rps": best["achieved_rps"] if best else None,
            "at_conns": best["conns"] if best else None,
            "loadgen_cpu_fraction": best["loadgen_cpu_fraction"] if best else None,
            "null_server_cores": best["null_server_cores"] if best else None}


def format_result(res):
    lines = ["ceiling (loadgen2 vs null server, closed loop, timed):"]
    for r in res["rows"]:
        if "achieved_rps" not in r:
            lines.append("  conns %d: FAILED rc=%s %s" % (r["conns"], r["rc"], r["err"]))
            continue
        lines.append("  conns %3d: achieved %10.1f req/s  loadgen_cpu_fraction %.3f  null server %s cores  errors %d"
                     % (r["conns"], r["achieved_rps"], r["loadgen_cpu_fraction"],
                        "n/a" if r["null_server_cores"] is None else "%.2f" % r["null_server_cores"], r["errors"]))
    if res["ceiling_rps"] is None:
        lines.append("  ceiling: none (no clean run)")
    else:
        lines.append("  ceiling: %.1f req/s at %d conns; loadgen_cpu_fraction there %.3f (valid below 0.70)"
                     % (res["ceiling_rps"], res["at_conns"], res["loadgen_cpu_fraction"]))
        if res["null_server_cores"] is not None and res["null_server_cores"] >= stats_v2.MIN_BROKER_UTIL:
            lines.append("  note: the null server used %.2f cores there; its own limit may be the ceiling"
                         % res["null_server_cores"])
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--duration", type=float, default=5.0)
    ap.add_argument("--warmup-seconds", type=float, default=1.0)
    ap.add_argument("--threads", type=int, default=4)
    a = ap.parse_args()
    res = measure(a.duration, a.warmup_seconds, a.threads)
    print(format_result(res))


if __name__ == "__main__":
    main()
