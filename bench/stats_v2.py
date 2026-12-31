#!/usr/bin/env python3
"""Statistics and CPU accounting for bench v2 (DECISIONS 72.2). Standard library only.

saturation_check(...)   valid or invalid, with every reason that applies
read_pid_cpu_ns(pid)    CPU ns of a process: the sum over its tasks of /proc/<pid>/task/*/schedstat
                        (first field, ns on cpu); /proc/<pid>/schedstat; utime+stime ticks as the last resort
read_cgroup_cpu_ns(dir) CPU ns of a cgroup v2 directory: cpu.stat usage_usec
paired_ratio_summary()  median of per-round ratios b/a with a percentile bootstrap 95 percent CI
                        (10,000 resamples, fixed seed)
expected_ref(), paired_report()
                        drift reference (lane 001, M0): a reference run (the tuned twin) brackets every round of a
                        point, one run before the rounds' brokers and one after. A run at position p of n gets the
                        reference value interpolated between the two, and each metric is divided by it. Common-mode
                        host drift (turbo, thermal, other load on the host) divides out of every ratio. Each paired
                        ratio is printed raw and drift-normalised, both with the bootstrap interval.
tier_reading()          "excludes" / "contains" of an interval against a threshold (63.2 reading rule)
split_cpu()             user and system microseconds per request from cgroup cpu.stat or utime/stime ticks
self_test()             python3 bench/stats_v2.py --self-test

Known limits: a task that exits before a sample takes its CPU time out of the schedstat sum; callers
must sample while the broker's tasks are alive (loadgen2 keeps its connections open for this).
Ticks have 10 ms resolution with CLK_TCK=100.
"""
import os
import random
import statistics
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BOOTSTRAP_RESAMPLES = 10000
BOOTSTRAP_SEED = 72
MIN_BROKER_UTIL = 0.80        # of the cores the broker can use (see saturation_check)
MAX_LOADGEN_FRACTION = 0.70   # loadgen2 validity rule (loadgen2 README)
MAX_CEILING_SHARE = 0.70      # valid server-bound throughput is below this share of the null-server ceiling


def saturation_check(broker_cpu_ns, wall_ns, loadgen_cpu_fraction, achieved_rps, ceiling_rps, broker_cores=1.0):
    """Returns {"valid": bool, "reason": str, "reasons": [str], "broker_util": float}.

    A throughput comparison is valid only if (a) the broker used at least 0.80 of its cores over the
    window, (b) the load generator used less than 0.70 of its allotment, and (c) the achieved rate is
    below 0.70 of the null-server ceiling. Otherwise the run is client-bound and only the efficiency
    metrics (CPU per record, memory) are reported.
    """
    reasons = []
    if wall_ns is None or wall_ns <= 0:
        return {"valid": False, "reason": "no measured window", "reasons": ["no measured window"], "broker_util": None}
    if broker_cpu_ns is None:
        return {"valid": False, "reason": "no broker CPU sample", "reasons": ["no broker CPU sample"], "broker_util": None}
    util = broker_cpu_ns / wall_ns
    need = MIN_BROKER_UTIL * broker_cores
    if util < need:
        reasons.append("broker CPU %.2f cores is below %.2f: not server-bound" % (util, need))
    if loadgen_cpu_fraction is None or loadgen_cpu_fraction >= MAX_LOADGEN_FRACTION:
        reasons.append("loadgen_cpu_fraction %s is at or above %.2f" % (loadgen_cpu_fraction, MAX_LOADGEN_FRACTION))
    if not ceiling_rps or ceiling_rps <= 0:
        reasons.append("no null-server ceiling")
    elif achieved_rps >= MAX_CEILING_SHARE * ceiling_rps:
        reasons.append("achieved %.0f req/s is at or above %.0f%% of the ceiling %.0f req/s"
                       % (achieved_rps, 100 * MAX_CEILING_SHARE, ceiling_rps))
    return {"valid": not reasons, "reason": "; ".join(reasons) or "ok", "reasons": reasons, "broker_util": util}


def _first_int(path):
    with open(path) as fh:
        return int(fh.read().split()[0])


def read_pid_cpu_ns(pid, proc_root="/proc"):
    """Returns (ns, method). Raises OSError when the process is gone."""
    base = Path(proc_root) / str(pid)
    tasks = base / "task"
    if tasks.is_dir():
        total, seen = 0, 0
        for t in tasks.iterdir():
            try:
                total += _first_int(t / "schedstat")
                seen += 1
            except (OSError, ValueError):
                continue  # the task exited between listing and reading
        if seen:
            return total, "schedstat-tasks"
    try:
        return _first_int(base / "schedstat"), "schedstat-leader"
    except (OSError, ValueError):
        pass
    fields = (base / "stat").read_text()
    fields = fields[fields.rfind(")") + 2:].split()
    ticks = int(fields[11]) + int(fields[12])  # utime + stime
    clk = os.sysconf("SC_CLK_TCK")
    return ticks * 1_000_000_000 // clk, "ticks"


def read_cgroup_cpu_ns(cgroup_dir):
    for line in Path(cgroup_dir, "cpu.stat").read_text().splitlines():
        key, _, val = line.partition(" ")
        if key == "usage_usec":
            return int(val) * 1000
    raise ValueError("no usage_usec in %s/cpu.stat" % cgroup_dir)


def _bootstrap_ci(ratios, n_boot, seed):
    rng = random.Random(seed)
    n = len(ratios)
    meds = sorted(statistics.median([ratios[rng.randrange(n)] for _ in range(n)]) for _ in range(n_boot))
    lo = meds[int(round(0.025 * (n_boot - 1)))]
    hi = meds[int(round(0.975 * (n_boot - 1)))]
    return lo, hi


def paired_ratio_summary(a_vals, b_vals, n_boot=BOOTSTRAP_RESAMPLES, seed=BOOTSTRAP_SEED):
    """Per-round ratios b/a. Returns n, median, ci_low, ci_high (percentile bootstrap of the median), ratios.

    With few rounds the interval is coarse (9 rounds give a few discrete values); it is reported as is.
    """
    if len(a_vals) != len(b_vals) or not a_vals:
        raise ValueError("paired lists must be equal and non-empty")
    ratios = [b / a for a, b in zip(a_vals, b_vals)]
    lo, hi = _bootstrap_ci(ratios, n_boot, seed)
    return {"n": len(ratios), "median": statistics.median(ratios), "ci_low": lo, "ci_high": hi,
            "ci_excludes_1": lo > 1.0 or hi < 1.0, "ratios": ratios}


def expected_ref(pre, post, pos, n_pos):
    """Reference value at position pos (0-based) of n_pos broker runs between the pre and post reference runs."""
    if pre is None or post is None:
        return None
    return pre + (post - pre) * (pos + 1) / (n_pos + 1)


def paired_report(runs, num, den, value, ok, refs=None, n_pos=3, n_boot=BOOTSTRAP_RESAMPLES, seed=BOOTSTRAP_SEED):
    """Paired ratio num/den over rounds, raw and drift-normalised.

    runs: dicts with "round", "broker", "position" (and anything value/ok read). value(rec) -> float or None,
    ok(rec) -> bool (is this run usable for this metric). refs: {round: (pre value or None, post value or None)}
    of the reference metric (same metric as value). Returns {"raw": summary or None, "norm": summary or None,
    "rounds_raw": [...], "rounds_norm": [...]}; a summary is paired_ratio_summary(den, num) (ratio num/den).
    """
    by = {}
    for r in runs:
        if r.get("role", "run") != "run" or not ok(r):
            continue
        v = value(r)
        if v is None or v <= 0:
            continue
        by.setdefault(r["round"], {})[r["broker"]] = (v, r["position"])
    raw_a, raw_b, nor_a, nor_b, rr, rn = [], [], [], [], [], []
    for rnd in sorted(by):
        if num not in by[rnd] or den not in by[rnd]:
            continue
        (vn, pn), (vd, pd) = by[rnd][num], by[rnd][den]
        raw_a.append(vd)
        raw_b.append(vn)
        rr.append(rnd)
        pre, post = (refs or {}).get(rnd, (None, None))
        en, ed = expected_ref(pre, post, pn, n_pos), expected_ref(pre, post, pd, n_pos)
        if en and ed and en > 0 and ed > 0:
            nor_a.append(vd / ed)
            nor_b.append(vn / en)
            rn.append(rnd)
    out = {"raw": paired_ratio_summary(raw_a, raw_b, n_boot, seed) if raw_a else None,
           "norm": paired_ratio_summary(nor_a, nor_b, n_boot, seed) if nor_a else None,
           "rounds_raw": rr, "rounds_norm": rn}
    return out


def tier_reading(lo, hi, threshold):
    """Where an interval sits against a threshold: "above" (excludes, low >= threshold), "below" (excludes,
    high < threshold) or "contains"."""
    if lo >= threshold:
        return "above"
    if hi < threshold:
        return "below"
    return "contains"


def split_cpu(before, after, served):
    """User and system us per request. before/after: dicts with cgroup user_usec/system_usec (preferred) or
    utime_ticks/stime_ticks and clk. Returns {"user_us_per_req", "sys_us_per_req", "method"} or None."""
    if not served or served <= 0:
        return None
    if before.get("user_usec") is not None and after.get("user_usec") is not None:
        u = after["user_usec"] - before["user_usec"]
        s = after["system_usec"] - before["system_usec"]
        method = "cgroup cpu.stat user_usec/system_usec"
    elif before.get("utime_ticks") is not None and after.get("utime_ticks") is not None:
        clk = after.get("clk") or 100
        u = (after["utime_ticks"] - before["utime_ticks"]) * 1e6 / clk
        s = (after["stime_ticks"] - before["stime_ticks"]) * 1e6 / clk
        method = "/proc/<pid>/stat utime/stime ticks"
    else:
        return None
    return {"user_us_per_req": u / served, "sys_us_per_req": s / served, "method": method}


def self_test():
    failures = []

    count = [0]

    def check(name, cond):
        count[0] += 1
        if not cond:
            failures.append(name)

    wall = 15_000_000_000
    ok = saturation_check(int(0.95 * wall), wall, 0.30, 9000, 20000)
    check("saturation valid case", ok["valid"] and ok["reason"] == "ok")
    check("saturation low broker util", not saturation_check(int(0.5 * wall), wall, 0.3, 9000, 20000)["valid"])
    check("saturation loadgen fraction", not saturation_check(int(0.95 * wall), wall, 0.70, 9000, 20000)["valid"])
    check("saturation client bound", not saturation_check(int(0.95 * wall), wall, 0.3, 15000, 20000)["valid"])
    check("saturation no ceiling", not saturation_check(int(0.95 * wall), wall, 0.3, 9000, None)["valid"])
    check("saturation no sample", not saturation_check(None, wall, 0.3, 9000, 20000)["valid"])
    check("saturation reasons listed", len(saturation_check(int(0.5 * wall), wall, 0.9, 9000, 20000)["reasons"]) == 2)

    s1 = paired_ratio_summary([1.0] * 9, [2.0] * 9)
    check("paired constant median", s1["median"] == 2.0 and s1["ci_low"] == 2.0 and s1["ci_high"] == 2.0)
    check("paired ci excludes 1", s1["ci_excludes_1"])
    a = [10, 11, 9, 10.5, 10.2, 9.8, 10.1, 10.4, 9.9]
    b = [9, 9.5, 8.8, 9.2, 9.0, 9.1, 9.3, 8.9, 9.4]
    s2 = paired_ratio_summary(a, b)
    s3 = paired_ratio_summary(a, b)
    check("paired deterministic", s2 == s3)
    check("paired ci contains median", s2["ci_low"] <= s2["median"] <= s2["ci_high"])
    check("paired ratio count", s2["n"] == 9 and len(s2["ratios"]) == 9)
    check("paired ci spans 1 when equal", paired_ratio_summary([1, 2, 3], [1, 2, 3])["ci_excludes_1"] is False)
    try:
        paired_ratio_summary([1, 2], [1])
        failures.append("paired length mismatch not rejected")
    except ValueError:
        pass

    check("expected_ref midpoint", expected_ref(10.0, 20.0, 1, 3) == 15.0)
    check("expected_ref none", expected_ref(None, 20.0, 0, 3) is None)
    check("tier above", tier_reading(0.91, 1.0, 0.90) == "above")
    check("tier below", tier_reading(0.7, 0.89, 0.90) == "below")
    check("tier contains", tier_reading(0.85, 0.95, 0.90) == "contains")
    sp = split_cpu({"user_usec": 100, "system_usec": 50}, {"user_usec": 1100, "system_usec": 550}, 100)
    check("split cgroup", sp and sp["user_us_per_req"] == 10.0 and sp["sys_us_per_req"] == 5.0)
    sp = split_cpu({"utime_ticks": 0, "stime_ticks": 0}, {"utime_ticks": 30, "stime_ticks": 70, "clk": 100}, 100)
    check("split ticks", sp and abs(sp["user_us_per_req"] - 3000.0) < 1e-9 and abs(sp["sys_us_per_req"] - 7000.0) < 1e-9)
    # Drift: every run in round k is scaled by a common factor f_k that grows with position; the drift-normalised
    # ratio must recover the true ratio 0.8 while the raw ratio is biased.
    runs, refs = [], {}
    for rnd in range(1, 10):
        f = [1.0, 1.1, 1.2, 1.3, 1.4]  # reference pre, positions 0..2, reference post
        refs[rnd] = (100.0 * f[0], 100.0 * f[4])
        for pos, (br, true) in enumerate([("B", 80.0), ("C", 100.0), ("A", 40.0)]):
            runs.append({"round": rnd, "broker": br, "position": pos, "role": "run", "v": true * f[pos + 1]})
    rep = paired_report(runs, "B", "C", lambda r: r["v"], lambda r: True, refs)
    check("drift raw is biased", abs(rep["raw"]["median"] - 0.8 * 1.1 / 1.2) < 1e-9)
    check("drift norm recovers 0.8", abs(rep["norm"]["median"] - 0.8) < 1e-9)
    check("drift rounds", len(rep["rounds_raw"]) == 9 and len(rep["rounds_norm"]) == 9)
    rep2 = paired_report(runs, "B", "C", lambda r: r["v"], lambda r: r["round"] != 3, refs)
    check("paired_report skips unusable round", rep2["raw"]["n"] == 8)
    check("no refs gives no norm", paired_report(runs, "B", "C", lambda r: r["v"], lambda r: True)["norm"] is None)

    with tempfile.TemporaryDirectory(dir=_scratch_dir()) as tmp:
        root = Path(tmp)
        (root / "123" / "task" / "123").mkdir(parents=True)
        (root / "123" / "task" / "124").mkdir(parents=True)
        (root / "123" / "task" / "123" / "schedstat").write_text("1000 2 3\n")
        (root / "123" / "task" / "124" / "schedstat").write_text("2000 0 1\n")
        (root / "123" / "schedstat").write_text("1000 2 3\n")
        check("tasks sum", read_pid_cpu_ns(123, str(root)) == (3000, "schedstat-tasks"))
        (root / "9").mkdir()
        (root / "9" / "schedstat").write_text("500 1 1\n")
        check("leader fallback", read_pid_cpu_ns(9, str(root)) == (500, "schedstat-leader"))
        (root / "7").mkdir()
        fields = "7 (x) S " + " ".join(["0"] * 10) + " 30 70"  # utime 30, stime 70 ticks
        (root / "7" / "stat").write_text(fields + "\n")
        ns, method = read_pid_cpu_ns(7, str(root))
        check("ticks fallback", method == "ticks" and ns == 100 * 1_000_000_000 // os.sysconf("SC_CLK_TCK"))
        (root / "cg").mkdir()
        (root / "cg" / "cpu.stat").write_text("usage_usec 5000\nuser_usec 1\n")
        check("cgroup usage_usec", read_cgroup_cpu_ns(root / "cg") == 5_000_000)

    # Live process: the child burns about 0.3 s of CPU, reports, then waits on stdin.
    import subprocess
    code = ("import time\nt = time.time()\nwhile time.time() - t < 0.3:\n    pass\n"
            "print('busy', flush=True)\nimport sys\nsys.stdin.read()\n")
    child = subprocess.Popen([sys.executable, "-I", "-c", code], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             text=True)
    try:
        child.stdout.readline()
        ns, method = read_pid_cpu_ns(child.pid)
        check("live process cpu >= 0.25 s (%s)" % method, ns >= 250_000_000)
    finally:
        child.stdin.close()
        child.wait(timeout=30)

    if failures:
        print("self-test FAILED: " + "; ".join(failures))
        return 1
    print("self-test ok (%d checks)" % count[0])
    return 0


def _scratch_dir():
    d = REPO / "scratch"
    d.mkdir(exist_ok=True)
    return str(d)


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        sys.exit(self_test())
    print(__doc__)
