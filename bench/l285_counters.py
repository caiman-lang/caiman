"""Lane 285: runtime counters per broker request (C1 step dispatches, C3 frame pool hit rate and leak shape).

Each binary runs once with 0 requests and once with N requests of one kind on one connection (bench/l141_measure.py
harness), with CAIMAN_STATS=1; the stats line printed at SIGTERM is parsed and the per-request delta (N minus 0, over
N) of every counter is printed, with the steady-state pool hit rate (frames_pooled / frames_alloc of the delta) and the
end values of `live` and `peak_live_bytes`.

Usage: python3 bench/l285_counters.py --n 1000 [--kind produce|fetch] LABEL=BIN [LABEL=BIN ...] [--out r.json]
"""
import argparse, json, os, re, shutil, signal, sys

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import l141_measure as M  # noqa: E402

KEYS = ("steps", "dispatches", "frames_call", "frames_spawn", "frames_alloc", "frames_pooled", "frames_inline", "allocs", "live", "peak_live_bytes")


def stats_line(binary, n, kind):
    d, p = M.run_broker(binary, n, kind, 1, lambda d: [], {"CAIMAN_STATS": "1"})
    p.send_signal(signal.SIGTERM)
    err = p.stderr.read().decode()
    p.wait(timeout=120)
    shutil.rmtree(d, ignore_errors=True)
    line = [s for s in err.splitlines() if s.startswith("stats:")][-1]
    return {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=1000)
    ap.add_argument("--kind", default="produce")
    ap.add_argument("--out")
    ap.add_argument("arms", nargs="+")
    a = ap.parse_args()
    out = {"n": a.n, "kind": a.kind, "arms": {}}
    for arm in a.arms:
        label, binary = arm.split("=", 1)
        s0, s1 = stats_line(binary, 0, a.kind), stats_line(binary, a.n, a.kind)
        per = {k: (s1.get(k, 0) - s0.get(k, 0)) / a.n for k in KEYS if k in s1}
        hit = per["frames_pooled"] / per["frames_alloc"] if per.get("frames_alloc") else None
        out["arms"][label] = {"n0": s0, "n": s1, "per_request": per, "pool_hit_rate": hit}
        print("%-6s per %s: %s" % (label, a.kind, " ".join("%s=%.3f" % (k, v) for k, v in per.items())))
        print("%-6s pool hit rate (steady state) %s; end live=%s peak_live_bytes=%s" % (label, "n/a" if hit is None else "%.4f" % hit, s1.get("live"), s1.get("peak_live_bytes")))
    if a.out:
        json.dump(out, open(a.out, "w"), indent=1)


if __name__ == "__main__":
    main()
