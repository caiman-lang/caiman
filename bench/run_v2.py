#!/usr/bin/env python3
"""Bench v2 (DECISIONS 72.2 and 72.3 step 4): LOCAL host-process runs. Standard library only.

Brokers: A = naive Rust kafka-subset, B = Caiman broker (broker/caiman-broker, binary already built by
broker/build.sh), C = tuned Rust twin (bench/tuned-rust). All with policy none, 64 connections, 4 loadgen
threads, 100 records of 100 bytes per Produce.

Steps:
  1. preflight: build kafka-subset, tuned-rust, loadgen2, nullserver; the Caiman binary must exist.
  2. sanity: loadgen2 --verify 100 on each broker (fresh data) and a fetch run whose checksum must be equal
     across the three brokers.
  3. ceiling: bench/ceiling.py (null server, 8/64/256 connections).
  4. saturation: closed loop, timed window, rounds with rotated order (round r starts with broker (r-1) mod 3).
  5. open loop at 25, 50, 75 and 90 percent of the slower broker's median saturation rate (rounds rotated).
  6. summary: per series, per broker medians, a valid/invalid flag per run, paired ratios with a bootstrap CI,
     each ratio raw and drift-normalised.

Lane 001 (M0) additions: (a) user and system CPU per request: utime/stime ticks and the summed task schedstat of the
broker read before and after the loadgen run (whole run, divided by warm-up + measured requests served), reported as
user-us/request and system-us/request; (b) a reference run (the tuned twin, role "ref") before and after the three
broker runs of every round of every series; each metric is divided by the reference value interpolated by position
(stats_v2.paired_report), so common-mode host drift divides out; raw and normalised ratios are both printed.

Runs are reported, never judged here: a flag says whether the run meets the 72.2 validity rules.
Outputs: bench/results_v2.txt (or --out) and scratch/bench_v2/raw.jsonl (one line per run).
Smoke: --smoke (2 rounds, 3 s windows, 1 s warm-up). Smoke output is not a result.
"""
import argparse
import json
import shutil
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import ceiling as ceil  # noqa: E402
import harness_v2 as h  # noqa: E402
import stats_v2 as st  # noqa: E402

REPO = HERE.parent
KAFKA_BIN = REPO / "kafka-subset" / "target" / "release" / "kafka-subset"
KAFKA_MANIFEST = REPO / "kafka-subset" / "Cargo.toml"
TUNED_BIN = HERE / "tuned-rust" / "target" / "release" / "tuned-kafka-subset"
TUNED_MANIFEST = HERE / "tuned-rust" / "Cargo.toml"
CAIMAN_WRAPPER = REPO / "broker" / "caiman-broker"
CAIMAN_BIN = REPO / "scratch" / "broker" / "caiman-broker-bin"
BROKERS = [("A", "Rust reference (kafka-subset)"), ("B", "Caiman broker"), ("C", "tuned Rust twin")]
FRACTIONS = (25, 50, 75, 90)
CONNS, THREADS, RECORDS, SIZE = 64, 4, 100, 100
PAIRS = [("B", "A"), ("C", "A"), ("B", "C")]
RESULTS = HERE / "results_v2.txt"
RAW = h.SCRATCH / "raw.jsonl"
DATA = h.SCRATCH / "data"
LOGS = h.SCRATCH / "logs"

raw = []


def record(rec):
    raw.append(rec)
    with open(RAW, "a") as fh:
        fh.write(json.dumps(rec, sort_keys=True) + "\n")


def log(msg):
    print(msg, flush=True)


def broker_cmd(which, data_dir, port):
    common = ["--data-dir", str(data_dir), "--port", str(port), "--policy", "none", "--window-ms", "5"]
    if which == "A":
        return [str(KAFKA_BIN)] + common
    if which == "B":
        return [str(CAIMAN_WRAPPER)] + common
    return [str(TUNED_BIN)] + common


def preflight():
    h.build(KAFKA_MANIFEST, KAFKA_BIN)
    h.build(TUNED_MANIFEST, TUNED_BIN)
    h.build(h.LOADGEN2_MANIFEST, h.LOADGEN2)
    h.build(h.NULLSERVER_MANIFEST, h.NULLSERVER)
    if not CAIMAN_BIN.exists():
        raise SystemExit("missing %s: build it with broker/build.sh first (not run by this script)" % CAIMAN_BIN)


def fresh_data(tag):
    d = DATA / tag
    shutil.rmtree(d, ignore_errors=True)
    d.mkdir(parents=True)
    return d


def sanity():
    """Verify on fresh brokers, and an equal fetch checksum across the three brokers. Returns (ok, notes)."""
    notes, checks, fetch_sums = [], [], {}
    for which, name in BROKERS:
        for kind in ("verify", "fetch"):
            tag = "sanity-%s-%s" % (which, kind)
            data = fresh_data(tag)
            proc = None
            try:
                port = h.free_port()
                proc, _ = h.start(broker_cmd(which, data, port), LOGS / (tag + ".stderr"))
                if kind == "verify":
                    rc, js, err = h.run_loadgen(["--port", port, "--verify", 100], timeout=300)
                    good = rc == 0 and js is not None and js.get("mismatches") == 0 and \
                        js.get("checksum_fetched") == js.get("checksum_expected")
                else:
                    rc, js, err = h.run_loadgen(["--port", port, "--mode", "fetch", "--conns", 4, "--threads", 2,
                                                 "--requests", 400, "--warmup", 40, "--fetch-batches", 20,
                                                 "--sample-every", 1], timeout=300)
                    good = rc == 0 and js is not None and js.get("fetch_mismatches") == 0
                    fetch_sums[which] = js.get("fetch_checksum") if js else None
                record({"sanity": kind, "broker": which, "rc": rc, "result": js, "stderr": err[-300:]})
            except Exception as e:  # a broker that does not start is a failed check
                good = False
                notes.append("sanity %s %s: error %s" % (which, kind, e))
            finally:
                h.stop(proc)
                shutil.rmtree(data, ignore_errors=True)
            checks.append(good)
            notes.append("sanity %s %s: %s" % (which, kind, "pass" if good else "FAIL"))
    sums = set(fetch_sums.values())
    same = len(sums) == 1 and None not in sums and len(fetch_sums) == len(BROKERS)
    notes.append("fetch checksum across brokers: %s" % (", ".join(sorted(str(v) for v in sums)) or "none"))
    return all(checks) and same, notes


def read_cpu_sample(pid):
    """(schedstat ns summed over tasks, utime ticks, stime ticks) of the broker; None entries when unreadable."""
    try:
        ns, _ = st.read_pid_cpu_ns(pid)
    except OSError:
        ns = None
    try:
        text = Path("/proc/%d/stat" % pid).read_text()
        f = text[text.rfind(")") + 2:].split()
        return ns, int(f[11]), int(f[12])
    except (OSError, ValueError, IndexError):
        return ns, None, None


def broker_run(which, series, rnd, window, warm, rate, ceiling_rps, role="run", slot=None, position=None):
    tag = "%s-%s-r%d%s" % (series, which, rnd, "-" + slot if slot else "")
    data = fresh_data(tag)
    port = h.free_port()
    rec = {"series": series, "broker": which, "impl": dict(BROKERS)[which], "round": rnd, "window_s": window,
           "warmup_s": warm, "rate": rate, "conns": CONNS, "loadavg_before": h.loadavg(), "role": role,
           "slot": slot, "position": position}
    proc = None
    try:
        proc, _ = h.start(broker_cmd(which, data, port), LOGS / (tag + ".stderr"))
        args = ["--port", port, "--conns", CONNS, "--threads", THREADS, "--records", RECORDS, "--size", SIZE,
                "--duration", window, "--warmup-seconds", warm, "--cpu-pid", proc.pid]
        if rate is not None:
            args += ["--rate", rate]
        c0 = read_cpu_sample(proc.pid)
        rc, js, err = h.run_loadgen(args, timeout=window * 4 + warm + 120)
        c1 = read_cpu_sample(proc.pid)
        rec["rss_kb"] = h.vmhwm_kb(proc.pid)
        if proc.poll() is not None:
            rec["status"] = "failed: broker exited rc=%s during run" % proc.returncode
        elif js is None:
            rec["status"] = "failed: loadgen rc=%s: %s" % (rc, err[-200:])
        else:
            rec["status"] = "ok"
            rec["loadgen_rc"] = rc
            rec.update({k: js.get(k) for k in (
                "ok", "errors", "dropped", "requests", "offered_rps", "achieved_rps", "ok_window", "wall_s",
                "records_window", "requests_per_s", "p50_us", "p99_us", "p999_us", "loadgen_cpu_fraction",
                "valid_by_cpu", "broker_cpu_ns", "latency_from_intended")})
            rec["ceiling_rps"] = ceiling_rps
            served = (js.get("warmup") or 0) + (js.get("ok") or 0) + (js.get("errors") or 0)
            clk = js.get("clk_tck") or 100
            if served and None not in (c0[1], c0[2], c1[1], c1[2]):
                sp = st.split_cpu({"utime_ticks": c0[1], "stime_ticks": c0[2]},
                                  {"utime_ticks": c1[1], "stime_ticks": c1[2], "clk": clk}, served)
                rec["served"] = served
                rec["user_us_per_req"], rec["sys_us_per_req"] = sp["user_us_per_req"], sp["sys_us_per_req"]
            if served and c0[0] is not None and c1[0] is not None:
                rec["sched_us_per_req"] = (c1[0] - c0[0]) / 1000.0 / served
    except Exception as e:
        rec["status"] = "failed: %s" % e
    finally:
        h.stop(proc)
        shutil.rmtree(data, ignore_errors=True)
    rec["loadavg_after"] = h.loadavg()
    rec["valid"], rec["reason"] = judge(rec, series)
    rec["valid_eff"] = bool(rec.get("status") == "ok" and rec.get("valid_by_cpu") and not rec.get("errors")
                            and rec.get("broker_cpu_ns"))
    record(rec)
    log("%-8s %s r%d %s rate=%s -> %s %s" % (series, which, rnd, slot or "", rate, rec["status"],
                                          "valid" if rec["valid"] else "invalid: " + rec["reason"]))
    return rec


def judge(rec, series):
    """Validity flags (72.2). Saturation: the saturation rule. Open loop: the generator was not the
    bottleneck and every measured request completed by the drain end. Efficiency: generator not saturated."""
    if rec.get("status") != "ok":
        return False, rec.get("status", "failed")
    if rec.get("broker_cpu_ns") is None:
        return False, "no broker CPU sample"
    wall_ns = rec["wall_s"] * 1e9
    if series == "sat":
        v = st.saturation_check(rec["broker_cpu_ns"], wall_ns, rec["loadgen_cpu_fraction"], rec["achieved_rps"],
                                rec.get("ceiling_rps"), broker_cores=1.0)
        return v["valid"], v["reason"]
    reasons = []
    if not rec["valid_by_cpu"]:
        reasons.append("loadgen_cpu_fraction %.3f >= 0.70" % rec["loadgen_cpu_fraction"])
    if rec["dropped"]:
        reasons.append("%d dropped" % rec["dropped"])
    if rec["errors"]:
        reasons.append("%d errors" % rec["errors"])
    return not reasons, "; ".join(reasons) or "ok"


def round_runs(series, rnd, window, warm, rate, ceiling):
    """Pre reference, the three brokers in rotated order, post reference (all run in sequence)."""
    out = [broker_run("C", series, rnd, window, warm, rate, ceiling, role="ref", slot="pre")]
    for pos, (which, _) in enumerate(rotated(rnd)):
        out.append(broker_run(which, series, rnd, window, warm, rate, ceiling, position=pos))
    out.append(broker_run("C", series, rnd, window, warm, rate, ceiling, role="ref", slot="post"))
    return out


def rotated(rnd):
    k = (rnd - 1) % len(BROKERS)
    return BROKERS[k:] + BROKERS[:k]


def efficiency(rec):
    """Records completed in the window per broker CPU-second."""
    if not rec.get("broker_cpu_ns"):
        return None
    return rec["records_window"] / (rec["broker_cpu_ns"] / 1e9)


def values(runs, key, valid_only=True):
    return [r[key] for r in runs if r.get(key) is not None and (r["valid"] or not valid_only)]


def _refs(recs, series, fn, validkey):
    """{round: (pre value, post value)} of the reference runs of one series for one metric."""
    out = {}
    for r in recs:
        if r["series"] != series or r["role"] != "ref" or not r.get(validkey) or fn(r) is None:
            continue
        cur = list(out.get(r["round"], (None, None)))
        cur[0 if r["slot"] == "pre" else 1] = fn(r)
        out[r["round"]] = tuple(cur)
    return out


def _ci(s):
    if s is None:
        return "n/a (no round with both runs usable)"
    return "median %.3f, 95%% CI [%.3f, %.3f], n=%d, CI excludes 1: %s" % (
        s["median"], s["ci_low"], s["ci_high"], s["n"], "yes" if s["ci_excludes_1"] else "no")


def summarize_series(series, recs, rounds, lines):
    lines.append("== series %s" % series)
    srecs = [r for r in recs if r["series"] == series]
    per = {}
    for which, name in BROKERS:
        runs = [r for r in srecs if r["broker"] == which and r["role"] == "run"]
        per[which] = runs
        ok = [r for r in runs if r["status"] == "ok"]
        valid = [r for r in runs if r["valid"]]
        lines.append("   %s %s: runs ok %d, valid %d, failed %d" % (
            which, name, len(ok), len(valid), len(runs) - len(ok)))
        eff = [efficiency(r) for r in ok if efficiency(r) is not None]
        rss = [r["rss_kb"] for r in ok if r.get("rss_kb")]
        lines.append("      records per broker CPU-second: %s" % _fmt(eff, 0))
        lines.append("      broker user us/request       : %s" % _fmt(values(runs, "user_us_per_req", False), 2))
        lines.append("      broker system us/request     : %s" % _fmt(values(runs, "sys_us_per_req", False), 2))
        lines.append("      schedstat on-CPU us/request  : %s (cross-check of user + system)"
                     % _fmt(values(runs, "sched_us_per_req", False), 2))
        lines.append("      peak RSS kB (VmHWM)         : %s" % _fmt(rss, 0))
        if series == "sat":
            lines.append("      achieved req/s, all ok runs : %s" % _fmt(values(runs, "achieved_rps", valid_only=False), 1))
            lines.append("      p99 us, closed loop (secondary, coordinated omission applies): %s"
                         % _fmt(values(runs, "p99_us"), 0))
        else:
            lines.append("      achieved req/s              : %s" % _fmt(values(runs, "achieved_rps"), 1))
            lines.append("      p50 us from intended time   : %s" % _fmt(values(runs, "p50_us"), 0))
            lines.append("      p99 us from intended time   : %s" % _fmt(values(runs, "p99_us"), 0))
            lines.append("      p999 us from intended time  : %s" % _fmt(values(runs, "p999_us"), 0))
        for r in runs:
            lines.append("      round %d: %s" % (r["round"], "valid" if r["valid"] else "INVALID (%s)" % r["reason"]))
    refs = [r for r in srecs if r["role"] == "ref"]
    lines.append("   reference (tuned twin) runs: ok %d of %d" % (sum(1 for r in refs if r["status"] == "ok"), len(refs)))
    rr = _refs(recs, series, efficiency, "valid_eff")
    both = sorted(k for k, v in rr.items() if v[0] and v[1])
    if both:
        lines.append("      reference records per CPU-second, within-round drift post/pre: %s"
                     % _ci(st.paired_ratio_summary([rr[k][0] for k in both], [rr[k][1] for k in both])))
    lines.append("   paired ratios, num/den of per-round values (B = Caiman, C = tuned twin, A = naive Rust), "
                 "raw and drift-normalised:")
    # name, value, validity key. Efficiency, user/system and RSS need only a healthy generator.
    metrics = [("records per CPU-second", efficiency, "valid_eff"),
               ("user us/request", lambda r: r.get("user_us_per_req"), "valid_eff"),
               ("system us/request", lambda r: r.get("sys_us_per_req"), "valid_eff"),
               ("peak RSS", lambda r: r.get("rss_kb"), "valid_eff")]
    if series == "sat":
        metrics.append(("achieved req/s", lambda r: r.get("achieved_rps"), "valid"))
    else:
        metrics += [("p50 us", lambda r: r.get("p50_us"), "valid"), ("p99 us", lambda r: r.get("p99_us"), "valid"),
                    ("p999 us", lambda r: r.get("p999_us"), "valid")]
    for name, fn, vk in metrics:
        for num, den in PAIRS:
            rep = st.paired_report(srecs, num, den, fn, lambda r, v=vk: bool(r.get(v)), _refs(recs, series, fn, vk))
            lines.append("      %s %s/%s raw : %s" % (name, num, den, _ci(rep["raw"])))
            lines.append("      %s %s/%s norm: %s" % (name, num, den, _ci(rep["norm"])))
    lines.append("")


def _fmt(vals, digits):
    if not vals:
        return "n/a"
    med = statistics.median(vals)
    return "%.*f median [%.*f, %.*f] (n=%d)" % (digits, med, digits, min(vals), digits, max(vals), len(vals))


def write_results(path, header, sanity_notes, ceil_res, base_rate, recs, rounds, smoke, sat_medians=None):
    lines = []
    if smoke:
        lines.append("SMOKE RUN: correctness of the pipeline only. Not a result; do not quote numbers from it.")
    lines.append("Bench v2, LOCAL host-process runs (DECISIONS 72.2). Shared, loaded machine: no performance claim.")
    lines.append("Brokers: A = %s; B = %s; C = %s. Policy none, %d conns, %d loadgen threads, %d x %d B per Produce."
                 % (BROKERS[0][1], BROKERS[1][1], BROKERS[2][1], CONNS, THREADS, RECORDS, SIZE))
    lines.append("Rounds: %d; order rotated each round. Load average at start: %s" % (rounds, header))
    lines.append("Sanity:")
    lines.extend("   " + n for n in sanity_notes)
    lines.append("")
    lines.append(ceil.format_result(ceil_res))
    lines.append("")
    if sat_medians:
        lines.append("Saturation medians used for the open-loop base (all ok saturation runs, valid or not): %s"
                     % ", ".join("%s %s" % (w, "n/a" if m is None else "%.1f req/s" % m) for w, m in sat_medians))
        inv = [r for r in recs if r["series"] == "sat" and r["status"] == "ok" and not r["valid"]]
        if inv:
            lines.append("   %d saturation run(s) were invalid (not server-bound or client-bound): their rates "
                         "are lower bounds, and the base rate can be lowered by them." % len(inv))
    lines.append("Open-loop rates: %s of the slower broker's median saturation rate %.1f req/s (min over A, B, C)."
                 % (", ".join("%d%%" % f for f in FRACTIONS), base_rate or 0.0))
    lines.append("")
    summarize_series("sat", recs, rounds, lines)
    for f in FRACTIONS:
        summarize_series("open%d" % f, recs, rounds, lines)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--rounds", type=int, default=9)
    ap.add_argument("--window-s", type=float, default=15.0)
    ap.add_argument("--warmup-s", type=float, default=3.0)
    ap.add_argument("--ceiling-s", type=float, default=5.0)
    ap.add_argument("--ceiling-warmup-s", type=float, default=1.0)
    ap.add_argument("--smoke", action="store_true", help="2 rounds, 3 s windows, 1 s warm-up; writes under scratch/")
    ap.add_argument("--out", default=None)
    a = ap.parse_args()
    if a.smoke:
        a.rounds, a.window_s, a.warmup_s, a.ceiling_s, a.ceiling_warmup_s = 2, 3.0, 1.0, 2.0, 0.5
    out = Path(a.out) if a.out else (h.SCRATCH / "results_v2_smoke.txt" if a.smoke else RESULTS)
    h.SCRATCH.mkdir(parents=True, exist_ok=True)
    LOGS.mkdir(parents=True, exist_ok=True)
    RAW.write_text("")
    preflight()
    header = h.loadavg()
    ok, notes = sanity()
    log("sanity: %s" % ("PASS" if ok else "FAIL"))
    if not ok:
        write_results(out, header, notes, {"rows": [], "ceiling_rps": None}, None, [], a.rounds, a.smoke)
        raise SystemExit("sanity failed; see %s" % out)
    ceil_res = ceil.measure(a.ceiling_s, a.ceiling_warmup_s, THREADS)
    log(ceil.format_result(ceil_res))
    if ceil_res["ceiling_rps"] is None:
        raise SystemExit("no ceiling measured; stopping")
    ceiling = ceil_res["ceiling_rps"]
    recs = []
    for rnd in range(1, a.rounds + 1):
        recs.extend(round_runs("sat", rnd, a.window_s, a.warmup_s, None, ceiling))
    medians = []
    for which, _ in BROKERS:
        vals = [r["achieved_rps"] for r in recs if r["broker"] == which and r.get("achieved_rps")
                and r["role"] == "run"]
        medians.append(statistics.median(vals) if vals else None)
    base_rate = min(m for m in medians if m) if all(medians) else None
    if base_rate is None:
        log("saturation rates incomplete; open-loop series skipped")
    else:
        for f in FRACTIONS:
            rate = round(base_rate * f / 100.0, 1)
            series = "open%d" % f
            for rnd in range(1, a.rounds + 1):
                recs.extend(round_runs(series, rnd, a.window_s, a.warmup_s, rate, ceiling))
    write_results(out, header, notes, ceil_res, base_rate, recs, a.rounds, a.smoke,
                  sat_medians=list(zip([w for w, _ in BROKERS], medians)))
    log("wrote %s" % out)


if __name__ == "__main__":
    main()
