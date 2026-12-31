#!/usr/bin/env python3
"""Paired instruction counts of the broker's api-key routing (lane 035 S7): default (match) vs registry variant.

Per run: the broker starts under `perf stat -e instructions:u` (user-space instructions of the broker process and its
threads), one client connection sends ITER rounds of four requests (ApiVersions, Metadata, Produce 1 record, Fetch of
that record), then the broker gets SIGTERM and perf reports. A run with ITER = 0 is start-up and shutdown only; the
per-request cost is (I(ITER) - I(0)) / (4 * ITER). The variants are interleaved (default, registry, default, ...) and
the series repeats REPS times; the table reports medians, and the spread of identical repeats as the noise band.

Usage: python3 broker/icount_paired.py [--iter 2000] [--reps 5] [--out scratch/l035_icount.json] [--per-kind]
       python3 broker/icount_paired.py --self-test
Needs both binaries: scratch/broker/caiman-broker-bin (default) and scratch/broker_registry/caiman-broker-bin.

--per-kind (lane 411, B-1083) runs a second series after the mean series, with the same --iter and --reps and the
variants interleaved inside each repeat. The kinds are api_versions, metadata, produce (one record) and fetch (the
record produced in set-up, at its base offset). One run measures one kind: connect, one Produce of one record (set-up,
the same in every case, so a Fetch has data), then ITER requests of that kind, then SIGTERM. The cost of a request of
a kind is (I(ITER) - I(0)) / ITER, where I(0) is the same run with ITER = 0 in the same repeat. It prints one line per
kind and variant (`kind <name> <variant> instr/request median ... reps ... spread ...%`), then `mean of kinds
<variant>` (the mean of the four medians, to compare with the mean series), and the gap between the two in percent.
The kinds are isolated runs, so a state effect (a Fetch of a cold index) can make them not exactly additive.
The JSON file gets the keys `per_kind`, `per_kind_raw`, `mean_of_kinds` and `mean_series_gap_pct`; without the flag the
output and the keys are as before. --self-test checks the arithmetic (per_kind_stats) on made-up counts; it needs
neither perf nor a broker.
"""
import argparse, contextlib, io, json, os, platform, shutil, signal, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(REPO, "kafka-subset", "tests"))
import client as C  # noqa: E402

WRAP = os.path.join(HERE, "caiman-broker")
VARIANTS = {
    "match": os.path.join(REPO, "scratch", "broker", "caiman-broker-bin"),
    "registry": os.path.join(REPO, "scratch", "broker_registry", "caiman-broker-bin"),
}
# Optional extras, interleaved in the same repeats when present: the attempt 1 registry binary and a byte-identical copy
# of the default binary (the noise control).
for _n, _d in (("registry_a1", "broker_registry_a1"), ("match_copy", "broker_copy")):
    _b = os.path.join(REPO, "scratch", _d, "caiman-broker-bin")
    if os.path.exists(_b):
        VARIANTS[_n] = _b


KINDS = ("api_versions", "metadata", "produce", "fetch")


def one_run(binary, iters, kind=None):
    """Instructions of one broker run. kind None: the mean series (iters rounds of all four requests, and no
    connection at all when iters is 0). A kind: connect and one Produce always, then iters requests of that kind."""
    d = tempfile.mkdtemp(prefix="l035ic.", dir="/dev/shm")
    port = C.free_port()
    stat = os.path.join(d, "perf.txt")
    env = dict(os.environ); env["CAIMAN_BROKER_BIN"] = binary
    cmd = ["perf", "stat", "-x,", "-e", "instructions:u", "-o", stat, "--",
           WRAP, "--data-dir", os.path.join(d, "data"), "--port", str(port), "--policy", "none"]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
    try:
        line = p.stdout.readline().decode().strip()
        if not line.startswith("READY"):
            raise RuntimeError("not ready: %r" % line)
        if kind is not None:
            c = C.Conn(port)
            err, base = c.produce(C.make_batch([b"v%08d" % 0], 0))  # set-up, the same for every kind
            assert err == 0
            for i in range(iters):
                if kind == "api_versions":
                    err, _ = c.api_versions()
                    assert err == 0
                elif kind == "metadata":
                    c.metadata("events")
                elif kind == "produce":
                    err, _ = c.produce(C.make_batch([b"v%08d" % i], 0))
                    assert err == 0
                else:
                    err, hw, data = c.fetch(base)
                    assert err == 0 and data
            c.close()
        elif iters:
            c = C.Conn(port)
            for i in range(iters):
                err, _ = c.api_versions()
                assert err == 0
                c.metadata("events")
                err, base = c.produce(C.make_batch([b"v%08d" % i], 0))
                assert err == 0
                err, hw, data = c.fetch(base)
                assert err == 0 and data
            c.close()
        # perf reports only when its child exits, so the broker (perf's child) gets SIGTERM, not perf
        kids = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split()
        if len(kids) != 1:
            raise RuntimeError("expected one broker child of perf, found %r" % kids)
        os.kill(int(kids[0]), signal.SIGTERM)
        p.wait(timeout=60)
    finally:
        if p.poll() is None:
            p.kill(); p.wait()
    count = None
    with open(stat) as f:
        for ln in f:
            parts = ln.strip().split(",")
            if len(parts) >= 3 and parts[2].startswith("instructions") and parts[0] not in ("<not counted>", "<not supported>"):
                count = int(parts[0])
    if count is None:
        with open(stat) as f:
            raise RuntimeError("no instruction count from perf: %r" % f.read()[:300])
    shutil.rmtree(d, ignore_errors=True)
    return count


def med(xs):
    return statistics.median(xs)


def per_kind_stats(raw, iters):
    """raw: {variant: {kind: {"base": [counts], "work": [counts]}}} -> per variant the per-kind repeats, median and
    spread in percent of the median, and the mean of the per-kind medians."""
    out = {}
    for v, kinds in raw.items():
        res = {}
        for k in KINDS:
            reps = [(w - b) / iters for w, b in zip(kinds[k]["work"], kinds[k]["base"])]
            m = med(reps)
            res[k] = {"repeats": reps, "median": m, "spread_pct": 100.0 * (max(reps) - min(reps)) / m if m else 0.0}
        out[v] = {"kinds": res, "mean_of_kinds": sum(res[k]["median"] for k in KINDS) / len(KINDS)}
    return out


def _loadavg():
    try:
        return "%.2f %.2f %.2f" % os.getloadavg()
    except OSError:
        try:
            with open("/proc/loadavg") as f:
                return " ".join(f.read().split()[:3])
        except OSError:
            return "unknown"


def _compiler_commit():
    try:
        r = subprocess.run(["git", "-C", REPO, "rev-parse", "--short=12", "HEAD"], capture_output=True, text=True, timeout=5)
        if r.returncode == 0 and r.stdout.strip():
            return r.stdout.strip()
    except Exception:
        pass
    return "unknown"


def provenance():
    return {
        "host": platform.node() or os.uname().nodename,
        "loadavg": _loadavg(),
        "commit": _compiler_commit(),
    }


def self_test():
    assert KINDS == ("api_versions", "metadata", "produce", "fetch"), KINDS
    def kind(base, work):
        return {"base": base, "work": work}
    raw = {"x": {
        "api_versions": kind([100, 100, 100], [1100, 1100, 1100]),      # odd reps, zero spread: 10 each
        "metadata": kind([100, 200, 100], [2100, 2400, 2300]),          # reps 20, 22, 22 -> median 22
        "produce": kind([0, 0, 0, 0], [400, 200, 500, 600]),            # even reps: 4, 2, 5, 6 -> median 4.5
        "fetch": kind([50, 50, 50, 50], [350, 250, 450, 350])}}         # 3, 2, 4, 3 -> median 3
    st = per_kind_stats(raw, 100)["x"]
    k = st["kinds"]
    assert [x for x in k] == list(KINDS)
    assert k["api_versions"]["median"] == 10.0 and k["api_versions"]["spread_pct"] == 0.0
    assert k["api_versions"]["repeats"] == [10.0, 10.0, 10.0]
    assert k["metadata"]["median"] == 22.0 and abs(k["metadata"]["spread_pct"] - 100.0 * 2 / 22) < 1e-9, k["metadata"]
    assert k["produce"]["median"] == 4.5 and abs(k["produce"]["spread_pct"] - 100.0 * 4 / 4.5) < 1e-9, k["produce"]
    assert k["fetch"]["median"] == 3.0 and abs(k["fetch"]["spread_pct"] - 100.0 * 2 / 3) < 1e-9, k["fetch"]
    assert abs(st["mean_of_kinds"] - (10 + 22 + 4.5 + 3) / 4) < 1e-9, st["mean_of_kinds"]
    z = per_kind_stats({"y": {x: kind([5, 5], [5, 5]) for x in KINDS}}, 7)["y"]  # zero median: no division by zero
    assert z["mean_of_kinds"] == 0.0 and all(z["kinds"][x]["spread_pct"] == 0.0 for x in KINDS)

    # Stub-based test of main() with --per-kind: catches per-kind base wiring mutant `one_run(b, 0)` vs `one_run(b, 0, k)`.
    global VARIANTS, one_run
    orig_variants = dict(VARIANTS)
    orig_one_run = one_run
    tmp_dir = tempfile.mkdtemp(prefix="icount_selftest.")
    try:
        bins = {}
        for v in ("match", "registry"):
            p = os.path.join(tmp_dir, v)
            with open(p, "w") as fh:
                fh.write("")
            bins[v] = p
        out_json = os.path.join(tmp_dir, "out.json")
        kind_bases = {"api_versions": 500, "metadata": 600, "produce": 700, "fetch": 800}
        kind_slopes = {"api_versions": 5, "metadata": 6, "produce": 7, "fetch": 8}
        calls = []

        def stub_one_run(binary, iters, kind=None):
            calls.append((binary, iters, kind))
            scale = 1 if binary == bins["registry"] else 2
            if kind is None:
                return 1000 + (0 if iters == 0 else 4 * iters * 10 * scale)
            base = kind_bases[kind] * scale
            if iters == 0:
                return base
            return base + iters * kind_slopes[kind] * scale

        VARIANTS = bins
        one_run = stub_one_run
        buf = io.StringIO()
        err_buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(err_buf):
            main(["--iter", "10", "--reps", "2", "--per-kind", "--out", out_json])
        printed = buf.getvalue()
        assert "host " in printed and "load " in printed and "commit " in printed, printed
        with open(out_json) as fh:
            doc = json.load(fh)
        for key in ("host", "loadavg", "commit", "per_kind", "per_kind_raw", "mean_of_kinds", "mean_series_gap_pct"):
            assert key in doc, (key, doc.keys())
        for v, scale in (("registry", 1), ("match", 2)):
            for kd in KINDS:
                assert doc["per_kind_raw"][v][kd]["base"] == [kind_bases[kd] * scale] * 2, doc["per_kind_raw"][v][kd]
                assert doc["per_kind"][v][kd]["median"] == float(kind_slopes[kd] * scale), doc["per_kind"][v][kd]
        assert any(c == (bins["match"], 0, "api_versions") for c in calls), calls
    finally:
        VARIANTS = orig_variants
        one_run = orig_one_run
        shutil.rmtree(tmp_dir, ignore_errors=True)
    print("icount_paired self-test ok")


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--iter", type=int, default=2000)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--out", default=os.path.join(REPO, "scratch", "l035_icount.json"))
    ap.add_argument("--per-kind", action="store_true", help="also measure each request kind on its own")
    ap.add_argument("--self-test", action="store_true", help="check the arithmetic on made-up counts and exit")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    for v, b in VARIANTS.items():
        if not os.path.exists(b):
            sys.exit("missing binary for %s: %s" % (v, b))
    prov = provenance()
    raw = {v: {"base": [], "work": []} for v in VARIANTS}
    for r in range(a.reps):
        for v, b in VARIANTS.items():  # interleaved within each repeat
            raw[v]["base"].append(one_run(b, 0))
            raw[v]["work"].append(one_run(b, a.iter))
        print("rep %d done" % (r + 1), file=sys.stderr, flush=True)
    per = {}
    for v in VARIANTS:
        reqs = 4 * a.iter
        per_rep = [(w - bs) / reqs for w, bs in zip(raw[v]["work"], raw[v]["base"])]
        per[v] = {"per_request_reps": per_rep, "median": med(per_rep),
                  "base_median": med(raw[v]["base"]), "work_median": med(raw[v]["work"]),
                  "spread_pct": 100.0 * (max(per_rep) - min(per_rep)) / med(per_rep)}
    ratio = per["registry"]["median"] / per["match"]["median"]
    out = {"host": prov["host"], "loadavg": prov["loadavg"], "commit": prov["commit"],
           "iter": a.iter, "requests_per_run": 4 * a.iter, "reps": a.reps, "raw": raw, "per_request": per,
           "ratio_registry_over_match": ratio, "binaries": VARIANTS}
    pk = None
    if a.per_kind:
        raw_pk = {v: {k: {"base": [], "work": []} for k in KINDS} for v in VARIANTS}
        for r in range(a.reps):
            for v, b in VARIANTS.items():  # interleaved within each repeat
                for k in KINDS:
                    raw_pk[v][k]["base"].append(one_run(b, 0, k))
                    raw_pk[v][k]["work"].append(one_run(b, a.iter, k))
            print("per-kind rep %d done" % (r + 1), file=sys.stderr, flush=True)
        pk = per_kind_stats(raw_pk, a.iter)
        out["per_kind_raw"] = raw_pk
        out["per_kind"] = {v: pk[v]["kinds"] for v in VARIANTS}
        out["mean_of_kinds"] = {v: pk[v]["mean_of_kinds"] for v in VARIANTS}
        out["mean_series_gap_pct"] = {v: 100.0 * (pk[v]["mean_of_kinds"] - per[v]["median"]) / per[v]["median"] for v in VARIANTS}
    with open(a.out, "w") as f:
        json.dump(out, f, indent=1)
    print("host %s  load %s  commit %s" % (prov["host"], prov["loadavg"], prov["commit"]))
    for v in VARIANTS:
        print("%-9s instr/request median %.1f  reps %s  spread %.2f%%" % (
            v, per[v]["median"], ", ".join("%.1f" % x for x in per[v]["per_request_reps"]), per[v]["spread_pct"]))
    print("ratio registry/match %.4f" % ratio)
    for v in VARIANTS:
        if v not in ("match", "registry"):
            print("ratio %s/match %.4f  (delta %+.1f instr/request)" % (v, per[v]["median"] / per["match"]["median"], per[v]["median"] - per["match"]["median"]))
    if pk:
        for v in VARIANTS:
            for k in KINDS:
                e = pk[v]["kinds"][k]
                print("kind %-12s %-9s instr/request median %.1f  reps %s  spread %.2f%%" % (
                    k, v, e["median"], ", ".join("%.1f" % x for x in e["repeats"]), e["spread_pct"]))
            print("mean of kinds %-9s %.1f  (mean series median %.1f, gap %+.2f%%)" % (
                v, pk[v]["mean_of_kinds"], per[v]["median"], out["mean_series_gap_pct"][v]))


if __name__ == "__main__":
    main()
