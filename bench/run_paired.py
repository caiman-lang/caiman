#!/usr/bin/env python3
"""Paired benchmark of the Rust reference broker (A) and the Caiman broker (B), per DECISIONS.md 31.2.

Steps: build loadgen, the Rust broker and the Caiman broker; sanity check (both brokers must return
identical fetched data for the same produced data); then the paired, interleaved series
(A, B, A, B, ...), a fresh data directory per run, 1,000 warm-up and 20,000 measured requests.
The fsync series is reduced to 2,000 measured requests only if a pilot run projects one run over
10 minutes. Reports numbers only: no thresholds are applied here.

Outputs: bench/results.txt (table) and scratch/bench_raw.txt (one JSON line per run).
Run from anywhere: python3 bench/run_paired.py
"""
import json
import os
import select
import shutil
import socket
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(REPO / "tools"))
import cflags  # lane 033: the one definition of the default C flags
C_LABEL = cflags.label()  # "C via gcc <flags>", provenance label of every table
SCRATCH = REPO / "scratch"
DATA_ROOT = SCRATCH / "bench" / "data"
LOG_DIR = SCRATCH / "bench" / "logs"
RAW = SCRATCH / "bench_raw.txt"
RESULTS = HERE / "results.txt"
LOADGEN = HERE / "loadgen" / "target" / "release" / "loadgen"
LOADGEN_MANIFEST = HERE / "loadgen" / "Cargo.toml"
RUST_MANIFEST = REPO / "kafka-subset" / "Cargo.toml"
RUST_BIN = REPO / "kafka-subset" / "target" / "release" / "kafka-subset"
CAIMAN_WRAPPER = REPO / "broker" / "caiman-broker"
CAIMAN_BUILD = REPO / "broker" / "build.sh"

RUN_TIMEOUT_S = 120
FSYNC_RUN_TIMEOUT_S = 600  # fsync runs may legitimately take up to the 10-minute budget (31.2 / brief)
READY_TIMEOUT_S = 15
BUILD_TIMEOUT_S = 900
MIN_FREE_BYTES = 15 * 1024**3
RUNS_PER_BROKER = 7
WINDOW_MS = "5"
WARMUP = 1000
FULL_REQUESTS = 20000
REDUCED_REQUESTS = 2000
FSYNC_RUN_BUDGET_S = 600
CLK_TCK = os.sysconf("SC_CLK_TCK")
BROKERS = {"A": "Rust", "B": "Caiman"}

SERIES = [
    {"name": "none-c1", "conns": 1, "policy": "none", "requests": FULL_REQUESTS, "warmup": WARMUP},
    {"name": "none-c8", "conns": 8, "policy": "none", "requests": FULL_REQUESTS, "warmup": WARMUP},
    {"name": "fsync-c8", "conns": 8, "policy": "fsync", "requests": FULL_REQUESTS, "warmup": WARMUP,
     "timeout": FSYNC_RUN_TIMEOUT_S},
]

raw_lines = []
series_notes = {}


def log(msg):
    print(msg, flush=True)


def loadavg():
    return " ".join(Path("/proc/loadavg").read_text().split()[:3])


def check_disk():
    free = shutil.disk_usage(REPO).free
    if free < MIN_FREE_BYTES:
        raise SystemExit("stop: only %.1f GB free (< 15 GB)" % (free / 1e9))


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def build_all():
    steps = [
        (["cargo", "build", "--release", "--quiet", "--manifest-path", str(LOADGEN_MANIFEST)], None),
        (["cargo", "build", "--release", "--quiet", "--manifest-path", str(RUST_MANIFEST)], None),
        (["bash", str(CAIMAN_BUILD)], None),
    ]
    for cmd, _ in steps:
        log("build: " + " ".join(cmd))
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=BUILD_TIMEOUT_S)
        if p.returncode != 0:
            raise SystemExit("build failed: %s\n%s" % (" ".join(cmd), (p.stdout + p.stderr)[-2000:]))
        if p.stdout.strip():
            log(p.stdout.strip())


def broker_cmd(which, data_dir, port, policy):
    flags = ["--data-dir", str(data_dir), "--port", str(port), "--policy", policy, "--window-ms", WINDOW_MS]
    if which == "A":
        return [str(RUST_BIN)] + flags
    return [str(CAIMAN_WRAPPER)] + flags


def read_ready(proc, timeout):
    """Waits for the READY line with a timeout (select on the broker's stdout)."""
    fd = proc.stdout.fileno()
    buf = b""
    deadline = time.monotonic() + timeout
    while b"\n" not in buf:
        left = deadline - time.monotonic()
        if left <= 0:
            raise RuntimeError("no READY line within %d s" % timeout)
        ready, _, _ = select.select([fd], [], [], left)
        if not ready:
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            raise RuntimeError("broker exited before READY (rc=%s)" % proc.poll())
        buf += chunk
    line = buf.split(b"\n", 1)[0].decode(errors="replace").strip()
    if not line.startswith("READY"):
        raise RuntimeError("unexpected first line: %r" % line)
    return line


def run_loadgen(port, conns=1, requests=0, warmup=0, verify=0, timeout=RUN_TIMEOUT_S):
    cmd = [str(LOADGEN), "--port", str(port)]
    if verify:
        cmd += ["--verify", str(verify)]
    else:
        cmd += ["--conns", str(conns), "--requests", str(requests), "--warmup", str(warmup),
                "--records", "100", "--size", "100"]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    lines = [ln for ln in p.stdout.splitlines() if ln.startswith("{")]
    js = json.loads(lines[-1]) if lines else None
    return p.returncode, js, p.stderr.strip()


def proc_status_kb(pid, key):
    for line in Path("/proc/%d/status" % pid).read_text().splitlines():
        if line.startswith(key + ":"):
            return int(line.split()[1])
    return None


def proc_cpu_s(pid):
    s = Path("/proc/%d/stat" % pid).read_text()
    f = s[s.rfind(")") + 2:].split()
    return (int(f[11]) + int(f[12])) / CLK_TCK


def record(rec):
    raw_lines.append(json.dumps(rec, sort_keys=True))
    with open(RAW, "a") as fh:
        fh.write(raw_lines[-1] + "\n")


def kill_broker(proc):
    if proc is None:
        return
    try:
        proc.kill()
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        log("warning: broker pid %d did not exit after SIGKILL" % proc.pid)
    if proc.stdout:
        proc.stdout.close()


def bench_run(which, s, idx, tag_extra=""):
    tag = "%s-%s-%s%d%s" % (s["name"], BROKERS[which], "run", idx, tag_extra)
    data_dir = DATA_ROOT / tag
    errlog = LOG_DIR / (tag + ".stderr")
    rec = {"series": s["name"], "broker": which, "impl": BROKERS[which], "run": idx,
           "conns": s["conns"], "policy": s["policy"], "requests": s["requests"],
           "warmup": s["warmup"], "pilot": bool(tag_extra)}
    check_disk()
    shutil.rmtree(data_dir, ignore_errors=True)
    data_dir.mkdir(parents=True)
    rec["loadavg_before"] = loadavg()
    port = free_port()
    proc = None
    status = None
    with open(errlog, "w") as ef:
        try:
            proc = subprocess.Popen(broker_cmd(which, data_dir, port, s["policy"]),
                                    stdout=subprocess.PIPE, stderr=ef)
            rec["ready"] = read_ready(proc, READY_TIMEOUT_S)
            try:
                rc, js, err = run_loadgen(port, s["conns"], s["requests"], s["warmup"],
                                          timeout=s.get("timeout", RUN_TIMEOUT_S))
            except subprocess.TimeoutExpired:
                rc, js, err = None, None, "run exceeded %d s" % s.get("timeout", RUN_TIMEOUT_S)
            try:
                rec["peak_rss_kb"] = proc_status_kb(proc.pid, "VmHWM")
                rec["broker_cpu_s"] = round(proc_cpu_s(proc.pid), 3)
            except OSError:
                rec["peak_rss_kb"] = None
            if proc.poll() is not None:
                status = "failed: broker exited rc=%s during run" % proc.returncode
            elif rc is None:
                status = "failed: %s" % err
            elif rc != 0 or js is None:
                status = "failed: loadgen rc=%s: %s" % (rc, err[-300:])
            else:
                rec.update({k: js[k] for k in ("ok", "errors", "elapsed_s", "throughput_rps",
                                                "p50_us", "p99_us", "max_us", "self_cpu_s")})
                rec["loadgen_cpu_util"] = round(js["self_cpu_s"] / js["elapsed_s"], 3) if js["elapsed_s"] else None
                status = "ok"
        except Exception as e:  # broker never became ready, or another harness error
            status = "failed: %s" % e
        finally:
            kill_broker(proc)
            if proc is not None and status is None:
                status = "failed: unknown"
    shutil.rmtree(data_dir, ignore_errors=True)
    rec["status"] = status
    rec["loadavg_after"] = loadavg()
    record(rec)
    log("%-9s %s run %d: %s thr=%s p99=%s rss_kb=%s load=%s -> %s" % (
        s["name"], BROKERS[which], idx, tag_extra or "", rec.get("throughput_rps"), rec.get("p99_us"),
        rec.get("peak_rss_kb"), rec["loadavg_before"], status))
    return rec


def sanity():
    got = {}
    for which in ("A", "B"):
        data_dir = DATA_ROOT / ("verify-%s" % which)
        shutil.rmtree(data_dir, ignore_errors=True)
        data_dir.mkdir(parents=True)
        port = free_port()
        proc = None
        with open(LOG_DIR / ("verify-%s.stderr" % which), "w") as ef:
            try:
                proc = subprocess.Popen(broker_cmd(which, data_dir, port, "none"),
                                        stdout=subprocess.PIPE, stderr=ef)
                read_ready(proc, READY_TIMEOUT_S)
                rc, js, err = run_loadgen(port, verify=100)
                got[which] = (rc, js, err)
            except Exception as e:
                got[which] = (None, None, str(e))
            finally:
                kill_broker(proc)
        shutil.rmtree(data_dir, ignore_errors=True)
        record({"sanity": True, "broker": which, "impl": BROKERS[which], "rc": got[which][0],
                "result": got[which][1], "stderr": got[which][2][-300:]})
        log("sanity %s (%s): %s" % (which, BROKERS[which], got[which][1] or got[which][2]))
    ok = True
    for which in ("A", "B"):
        rc, js, _ = got[which]
        ok = ok and rc == 0 and js is not None and js["mismatches"] == 0 and \
            js["checksum_fetched"] == js["checksum_expected"] and js["records_fetched"] == js["records_expected"]
    if ok:
        ok = got["A"][1]["checksum_fetched"] == got["B"][1]["checksum_fetched"]
    return ok, got


def stats(vals):
    if not vals:
        return None
    med = statistics.median(vals)
    rsd = (statistics.stdev(vals) / statistics.mean(vals) * 100.0) if len(vals) > 1 and statistics.mean(vals) else None
    return {"n": len(vals), "med": med, "min": min(vals), "max": max(vals), "rsd": rsd}


def fmt(st, digits=1):
    if st is None:
        return "n/a"
    rsd = "n/a" if st["rsd"] is None else "%.1f" % st["rsd"]
    return "%s [%s, %s] RSD %s%% (n=%d)" % (("%%.%df" % digits) % st["med"], ("%%.%df" % digits) % st["min"],
                                           ("%%.%df" % digits) % st["max"], rsd, st["n"])


def ok_runs(series_name, which):
    return [r for r in raw_lines_parsed() if r.get("series") == series_name and r.get("broker") == which
            and r.get("status") == "ok" and not r.get("pilot")]


def raw_lines_parsed():
    return [r for r in (json.loads(x) for x in raw_lines) if not r.get("sanity")]


def run_series(s):
    consecutive_b_fail = 0
    stop_reason = None
    for idx in range(1, RUNS_PER_BROKER + 1):
        for which in ("A", "B"):
            rec = bench_run(which, s, idx)
            if which == "B":
                consecutive_b_fail = 0 if rec["status"] == "ok" else consecutive_b_fail + 1
                if consecutive_b_fail >= 3:
                    stop_reason = "stopped after 3 consecutive Caiman failures (last: %s)" % rec["status"]
                    break
        if stop_reason:
            break
    if stop_reason:
        series_notes[s["name"]] = stop_reason
        log("series %s: %s" % (s["name"], stop_reason))


def pilot_fsync(s):
    """Pilot run of A with the fsync policy: reduce the measured requests only if one full run would exceed 10 minutes."""
    pilot = dict(s, requests=REDUCED_REQUESTS, timeout=FSYNC_RUN_TIMEOUT_S)
    rec = bench_run("A", pilot, 0, tag_extra="-pilot")
    if rec["status"] != "ok":
        s["requests"] = REDUCED_REQUESTS
        series_notes[s["name"]] = "pilot failed (%s); using %d measured requests" % (rec["status"], REDUCED_REQUESTS)
        return
    projected = (s["warmup"] + FULL_REQUESTS) / rec["throughput_rps"]
    if projected > FSYNC_RUN_BUDGET_S:
        s["requests"] = REDUCED_REQUESTS
        series_notes[s["name"]] = ("pilot projects %.0f s for %d requests (> 600 s); "
                                   "measured requests reduced to %d" % (projected, FULL_REQUESTS, REDUCED_REQUESTS))
    else:
        series_notes[s["name"]] = "pilot projects %.0f s for %d requests; full size used" % (projected, FULL_REQUESTS)
    log("fsync pilot: " + series_notes[s["name"]])


def table(sanity_ok, sanity_got):
    out = []
    out.append("Paired benchmark: A = Rust reference broker (kafka-subset), B = Caiman broker (" + C_LABEL + ").")
    out.append("Protocol: DECISIONS.md 31.2. Produce v3, 100 records x 100 bytes per request, closed loop.")
    out.append("Stats per series over successful runs: median [min, max], RSD = sample stdev / mean.")
    out.append("")
    if sanity_ok:
        out.append("Sanity: PASS (both brokers return identical fetched data; checksum %s, 10,000 records)"
                   % sanity_got["A"][1]["checksum_fetched"])
    else:
        out.append("Sanity: FAIL -> %s" % json.dumps({k: v[1] or v[2] for k, v in sanity_got.items()}))
    out.append("")
    recs = raw_lines_parsed()
    for s in SERIES:
        name = s["name"]
        out.append("== series %s: conns=%d policy=%s measured=%d warm-up=%d"
                   % (name, s["conns"], s["policy"], s["requests"], s["warmup"]))
        if name in series_notes:
            out.append("   note: " + series_notes[name])
        for which in ("A", "B"):
            runs = ok_runs(name, which)
            failed = [r for r in recs if r.get("series") == name and r.get("broker") == which
                      and r.get("status") != "ok" and not r.get("pilot")]
            thr = stats([r["throughput_rps"] for r in runs])
            p99 = stats([r["p99_us"] for r in runs])
            rss = stats([r["peak_rss_kb"] for r in runs if r.get("peak_rss_kb")])
            cpu = stats([r["loadgen_cpu_util"] for r in runs if r.get("loadgen_cpu_util") is not None])
            la_b = [float(r["loadavg_before"].split()[0]) for r in runs]
            la_a = [float(r["loadavg_after"].split()[0]) for r in runs]
            out.append("   %s (%s): runs ok %d, failed %d" % (which, BROKERS[which], len(runs), len(failed)))
            out.append("      throughput req/s : %s" % fmt(thr))
            out.append("      p99 latency us   : %s" % fmt(p99, 0))
            out.append("      peak RSS kB      : %s" % fmt(rss, 0))
            out.append("      loadgen CPU util : %s" % fmt(cpu, 2))
            if la_b:
                out.append("      loadavg 1-min before runs: median %.2f [%.2f, %.2f]; after: median %.2f [%.2f, %.2f]"
                           % (statistics.median(la_b), min(la_b), max(la_b),
                              statistics.median(la_a), min(la_a), max(la_a)))
            for r in failed:
                out.append("      FAILED run %d: %s" % (r["run"], r["status"]))
        a_runs = ok_runs(name, "A")
        b_runs = ok_runs(name, "B")
        if a_runs and b_runs:
            ma = statistics.median([r["throughput_rps"] for r in a_runs])
            mb = statistics.median([r["throughput_rps"] for r in b_runs])
            pa = statistics.median([r["p99_us"] for r in a_runs])
            pb = statistics.median([r["p99_us"] for r in b_runs])
            out.append("   paired ratios: G2 = median(B)/median(A) throughput = %.3f ; G3 = median(B)/median(A) p99 = %.3f"
                       % (mb / ma, pb / pa))
        else:
            out.append("   paired ratios: n/a (no successful runs on one side)")
        out.append("")
    return "\n".join(out)


def main():
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    DATA_ROOT.mkdir(parents=True, exist_ok=True)
    SCRATCH.mkdir(exist_ok=True)
    RAW.write_text("")
    build_all()
    sanity_ok, sanity_got = sanity()
    log("sanity: %s" % ("PASS" if sanity_ok else "FAIL"))
    if not sanity_ok:
        RESULTS.write_text(table(False, sanity_got) + "\nNo measurement was run (sanity failed).\n")
        raise SystemExit(1)
    for s in SERIES:
        if s["policy"] == "fsync":
            pilot_fsync(s)
        log("== series %s" % s["name"])
        run_series(s)
    text = table(True, sanity_got)
    RESULTS.write_text(text + "\n")
    log(text)
    shutil.rmtree(DATA_ROOT, ignore_errors=True)


if __name__ == "__main__":
    main()
