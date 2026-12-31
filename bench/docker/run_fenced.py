#!/usr/bin/env python3
"""Fenced (container) benchmark series, DECISIONS.md 45.1 and 45.2, added to the 31.2 protocol.

Brokers run in containers from the local alpine:latest with static binaries (build_static.sh), with
--network host, --cpuset-cpus, --memory and --memory-swap equal to memory, a read-only root and the data
directory bind-mounted. The load generator runs on the host under taskset, on cores disjoint from the brokers'.

Series:
  F1  1 broker core each, policy none, 8 connections (Rust reference A and Caiman B, interleaved pairs)
  F4  4 broker cores each (same)
  FM  Caiman only, --memory=64m, 80,000 requests; each run records State.OOMKilled (an OOM kill is a fail)
--selfcheck  the same static Caiman (or Rust) binary fenced vs unfenced (host process on the same cores),
             3 short runs each: the 45.1 reversal check.

Broker cores are the least busy cores by /proc/stat utilisation over the interval since the previous
snapshot (no sleep: the interval is whatever ran before). The chosen cores and their utilisation are recorded.
Per run: loadavg before and after, container CPU time (cgroup cpu.stat usage_usec delta over the load run),
peak cgroup memory (memory.peak, which includes page cache charged to the cgroup), OOMKilled.
Container removal: the containers are not started with --rm, because State.OOMKilled is read after the
broker exits; each one is removed with docker rm -f right after the read.

Outputs: bench/docker/results_fenced.txt (table, unless --out says otherwise) and
scratch/bench_fenced_raw.txt (one JSON line per run; --raw overrides). Official runs: no arguments.
Smoke tests pass small values and write to scratch/.
"""
import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
sys.path.insert(0, str(HERE.parent))
import run_paired as rp  # noqa: E402  reuses loadavg, free_port, read_ready, stats, fmt, check_disk, kill_broker, ...

DOCKER_SCRATCH = REPO / "scratch" / "docker"
BIN_DIR = DOCKER_SCRATCH / "bin"
CAIMAN_BIN = BIN_DIR / "caiman-broker-bin"
RUST_BIN = BIN_DIR / "kafka-subset-static"
CAIMAN_ENTRY = HERE / "caiman-broker.sh"
LOADGEN = HERE.parent / "loadgen" / "target" / "release" / "loadgen"
LOADGEN_MANIFEST = HERE.parent / "loadgen" / "Cargo.toml"
DATA_ROOT = DOCKER_SCRATCH / "data"
LOG_DIR = DOCKER_SCRATCH / "logs"
CGROUP_ROOT = Path("/sys/fs/cgroup")
IMAGES = {"A": "rust-fenced:local", "B": "caiman-fenced:local"}
IMPL = {"A": "Rust", "B": "Caiman"}
CONTAINER_PREFIX = "caiman-fenced-"
LG_CORES = 2
FM_TIMEOUT_S = 900
ENV = dict(os.environ, CAIMAN_BIN=str(CAIMAN_BIN))
RAW = REPO / "scratch" / "bench_fenced_raw.txt"
raw_lines = []


def log(msg):
    print(msg, flush=True)


def record(rec):
    line = json.dumps(rec, sort_keys=True)
    raw_lines.append(line)
    with open(RAW, "a") as fh:
        fh.write(line + "\n")


def docker(*args, timeout=60):
    return subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)


def inspect(name, fmt):
    p = docker("inspect", "-f", fmt, name)
    return p.stdout.strip() if p.returncode == 0 else None


def remove_our_containers():
    """Removes only containers whose names carry our prefix (never anyone else's)."""
    p = docker("ps", "-a", "--format", "{{.Names}}")
    names = [n for n in p.stdout.split() if n.startswith(CONTAINER_PREFIX)]
    for n in names:
        docker("rm", "-f", n)
    return names


def read_int(path):
    return int(Path(path).read_text().split()[0])


def read_stat_key(path, key):
    for line in Path(path).read_text().splitlines():
        k, _, v = line.partition(" ")
        if k == key:
            return int(v)
    raise OSError("%s has no %s" % (path, key))


def cgroup_dir(name):
    pid = int(inspect(name, "{{.State.Pid}}"))
    for line in Path("/proc/%d/cgroup" % pid).read_text().splitlines():
        if line.startswith("0::"):
            return CGROUP_ROOT / line[3:].lstrip("/")
    raise OSError("no cgroup v2 path for pid %d" % pid)


# ---- core selection from /proc/stat ----

def read_proc_stat():
    snap = {}
    for line in Path("/proc/stat").read_text().splitlines():
        if line.startswith("cpu") and line[3:4].isdigit():
            f = line.split()
            v = [int(x) for x in f[1:9]]  # user..steal; guest is already counted in user
            snap[int(f[0][3:])] = (sum(v), v[3] + v[4])  # (total, idle + iowait)
    return snap


class Util:
    """Per-core busy percent over the interval since the previous call (no sleeping)."""

    def __init__(self):
        self.prev = read_proc_stat()

    def interval(self):
        """Busy % per core over the interval; a core with no ticks in the interval falls back to busy % since boot."""
        cur = read_proc_stat()
        util, self.last_basis = {}, {}
        for c in sorted(cur):
            dt = cur[c][0] - self.prev[c][0]
            di = cur[c][1] - self.prev[c][1]
            if dt > 0:
                util[c], self.last_basis[c] = round(100.0 * (1 - di / dt), 1), "interval"
            else:
                util[c] = round(100.0 * (1 - cur[c][1] / cur[c][0]), 1) if cur[c][0] else None
                self.last_basis[c] = "since boot"
        self.prev = cur
        return util


def choose_cores(util, n_broker):
    ranked = sorted((c for c in util if util[c] is not None), key=lambda c: (util[c], c))
    if len(ranked) < n_broker + LG_CORES:
        raise SystemExit("need %d cores, have %d" % (n_broker + LG_CORES, len(ranked)))
    return sorted(ranked[:n_broker]), sorted(ranked[n_broker:n_broker + LG_CORES])


def cpuset(cores):
    return ",".join(str(c) for c in cores)


# ---- broker and load generator ----

def broker_args(data_dir, port, policy):
    return ["--data-dir", str(data_dir), "--port", str(port), "--policy", policy, "--window-ms", "5"]


def start_broker(mode, which, tag, data_dir, port, policy, cpus, mem):
    name = (CONTAINER_PREFIX + tag + "-%d" % os.getpid()).lower()
    if mode == "fenced":
        cmd = ["docker", "run", "--name", name, "--network", "host",
               "--cpuset-cpus", cpus, "--memory", mem, "--memory-swap", mem,
               "--read-only", "--user", "%d:%d" % (os.getuid(), os.getgid()),
               "-v", "%s:/data" % data_dir, IMAGES[which]] + broker_args("/data", port, policy)
    else:
        base = [str(RUST_BIN)] if which == "A" else ["sh", str(CAIMAN_ENTRY)]
        cmd = ["taskset", "-c", cpus] + base + broker_args(data_dir, port, policy)
    with open(LOG_DIR / (tag + ".stderr"), "w") as ef:
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=ef, stdin=subprocess.DEVNULL, env=ENV)
    return proc, name


def stop_broker(mode, proc, name, info):
    if mode == "fenced":
        oom = inspect(name, "{{.State.OOMKilled}}")
        info["oomkilled"] = None if oom is None else (oom == "true")
        info["exit_code"] = inspect(name, "{{.State.ExitCode}}")
        running = inspect(name, "{{.State.Running}}")
        info["running_at_stop"] = None if running is None else (running == "true")
        docker("rm", "-f", name)
    rp.kill_broker(proc)


def run_lg(port, lg_cpus, conns, requests, warmup, verify=0, timeout=rp.RUN_TIMEOUT_S):
    cmd = ["taskset", "-c", lg_cpus, str(LOADGEN), "--port", str(port)]
    if verify:
        cmd += ["--verify", str(verify)]
    else:
        cmd += ["--conns", str(conns), "--requests", str(requests), "--warmup", str(warmup),
                "--records", "100", "--size", "100"]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    lines = [ln for ln in p.stdout.splitlines() if ln.startswith("{")]
    js = json.loads(lines[-1]) if lines else None
    return p.returncode, js, p.stderr.strip()


def one_run(mode, which, series, idx, cpus, lg_cpus, requests, warmup, conns, mem, timeout):
    tag = "%s-%s-%s-run%d" % (series, mode, which, idx)
    data_dir = DATA_ROOT / tag
    rec = {"kind": "run", "mode": mode, "series": series, "broker": which, "impl": IMPL[which], "run": idx,
           "cpus": cpus, "lg_cpus": lg_cpus, "conns": conns, "requests": requests, "warmup": warmup,
           "policy": "none", "mem": mem if mode == "fenced" else None,
           "image": IMAGES[which] if mode == "fenced" else None}
    rp.check_disk()
    shutil.rmtree(data_dir, ignore_errors=True)
    data_dir.mkdir(parents=True)
    rec["loadavg_before"] = rp.loadavg()
    port = rp.free_port()
    info, status, proc, name = {}, None, None, None
    try:
        proc, name = start_broker(mode, which, tag, data_dir, port, "none", cpus, mem)
        rec["ready"] = rp.read_ready(proc, rp.READY_TIMEOUT_S)
        cg = cgroup_dir(name) if mode == "fenced" else None
        cpu0 = read_stat_key(cg / "cpu.stat", "usage_usec") if cg else None
        try:
            rc, js, err = run_lg(port, lg_cpus, conns, requests, warmup, timeout=timeout)
        except subprocess.TimeoutExpired:
            rc, js, err = None, None, "run exceeded %d s" % timeout
        if cg:
            try:
                rec["container_cpu_s"] = round((read_stat_key(cg / "cpu.stat", "usage_usec") - cpu0) / 1e6, 3)
                rec["peak_mem_bytes"] = read_int(cg / "memory.peak")
            except OSError as e:
                rec["cgroup_error"] = str(e)
        else:
            try:
                rec["peak_rss_kb"] = rp.proc_status_kb(proc.pid, "VmHWM")
                rec["broker_cpu_s"] = round(rp.proc_cpu_s(proc.pid), 3)
            except (OSError, TypeError):
                pass
        if rc == 0 and js is not None and proc.poll() is None:
            rec.update({k: js[k] for k in ("ok", "errors", "elapsed_s", "throughput_rps",
                                            "p50_us", "p99_us", "max_us", "self_cpu_s")})
            rec["loadgen_cpu_util"] = round(js["self_cpu_s"] / js["elapsed_s"], 3) if js["elapsed_s"] else None
            status = "ok"
        else:
            if rc != 0 and proc.poll() is None:
                try:  # the broker may be dying right now (OOM); one blocking wait, failure path only
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
            if proc.poll() is not None:
                status = "failed: broker exited rc=%s during run" % proc.returncode
            elif rc is None:
                status = "failed: %s" % err
            else:
                status = "failed: loadgen rc=%s: %s" % (rc, err[-300:])
    except Exception as e:  # broker never became ready, or another harness error
        status = "failed: %s" % e
    finally:
        if proc is not None:
            stop_broker(mode, proc, name, info)
        shutil.rmtree(data_dir, ignore_errors=True)
    rec.update(info)
    rec["status"] = status or "failed: unknown"
    rec["loadavg_after"] = rp.loadavg()
    record(rec)
    log("%-4s %-8s %s run %d: thr=%s p99=%s peakMiB=%s oomkilled=%s load=%s -> %s" % (
        series, mode, IMPL[which], idx, rec.get("throughput_rps"), rec.get("p99_us"),
        None if "peak_mem_bytes" not in rec else round(rec["peak_mem_bytes"] / 2**20, 1),
        rec.get("oomkilled"), rec["loadavg_before"], rec["status"]))
    return rec


def sanity(mode, cpus, lg_cpus, mem):
    """Both fenced brokers must return identical fetched data (31.2 sanity requirement)."""
    got = {}
    for which in ("A", "B"):
        tag = "verify-%s-%s" % (mode, which)
        data_dir = DATA_ROOT / tag
        shutil.rmtree(data_dir, ignore_errors=True)
        data_dir.mkdir(parents=True)
        port = rp.free_port()
        proc = name = None
        try:
            proc, name = start_broker(mode, which, tag, data_dir, port, "none", cpus, mem)
            rp.read_ready(proc, rp.READY_TIMEOUT_S)
            got[which] = run_lg(port, lg_cpus, 0, 0, 0, verify=100)
        except Exception as e:
            got[which] = (None, None, str(e))
        finally:
            if proc is not None:
                stop_broker(mode, proc, name, {})
        shutil.rmtree(data_dir, ignore_errors=True)
        record({"kind": "sanity", "mode": mode, "broker": which, "rc": got[which][0],
                "result": got[which][1], "stderr": got[which][2][-300:]})
        log("sanity %s (%s): %s" % (which, IMPL[which], got[which][1] or got[which][2]))
    ok = True
    for which in ("A", "B"):
        rc, js, _ = got[which]
        ok = ok and rc == 0 and js is not None and js["mismatches"] == 0 and \
            js["checksum_fetched"] == js["checksum_expected"] and js["records_fetched"] == js["records_expected"]
    if ok:
        ok = got["A"][1]["checksum_fetched"] == got["B"][1]["checksum_fetched"]
    return ok, got


# ---- series ----

def series_config(args):
    return {
        "F1": {"cores": 1, "brokers": ("A", "B"), "requests": args.requests, "mem": args.f_memory,
               "timeout": rp.RUN_TIMEOUT_S, "stop_rule": True},
        "F4": {"cores": 4, "brokers": ("A", "B"), "requests": args.requests, "mem": args.f_memory,
               "timeout": rp.RUN_TIMEOUT_S, "stop_rule": True},
        "FM": {"cores": 1, "brokers": ("B",), "requests": args.fm_requests, "mem": args.fm_memory,
               "timeout": FM_TIMEOUT_S, "stop_rule": False},
    }


def run_series(name, cfg, args, util):
    snap = util.interval()
    broker, lg = choose_cores(snap, cfg["cores"])
    cpus, lgc = cpuset(broker), cpuset(lg)
    setup = {"kind": "setup", "series": name, "cpus": cpus, "lg_cpus": lgc,
             "util_pct_since_previous_snapshot": {str(c): snap[c] for c in broker + lg},
             "basis": {str(c): util.last_basis[c] for c in broker + lg},
             "loadavg": rp.loadavg()}
    record(setup)
    log("== series %s: broker cpus %s (busy %%: %s); loadgen cpus %s" % (
        name, cpus, [snap[c] for c in broker], lgc))
    notes = []
    fails = 0
    for idx in range(1, args.pairs + 1):
        stopped = None
        for which in cfg["brokers"]:
            rec = one_run("fenced", which, name, idx, cpus, lgc, cfg["requests"], args.warmup,
                          args.conns, cfg["mem"], cfg["timeout"])
            if which == "B" and cfg["stop_rule"]:
                fails = 0 if rec["status"] == "ok" else fails + 1
                if fails >= 3:
                    stopped = "stopped after 3 consecutive Caiman failures (last: %s)" % rec["status"]
                    break
        if stopped:
            notes.append(stopped)
            log("series %s: %s" % (name, stopped))
            break
    return {"name": name, "cpus": cpus, "lg_cpus": lgc, "notes": notes, "setup": setup}


def selfcheck(args, util):
    snap = util.interval()
    broker, lg = choose_cores(snap, 1)
    cpus, lgc = cpuset(broker), cpuset(lg)
    record({"kind": "setup", "series": "SC", "cpus": cpus, "lg_cpus": lgc,
            "util_pct_since_previous_snapshot": {str(c): snap[c] for c in broker + lg},
            "basis": {str(c): util.last_basis[c] for c in broker + lg},
            "loadavg": rp.loadavg()})
    pairs = []
    for idx in range(1, args.sc_runs + 1):
        pair = {}
        for mode in ("fenced", "unfenced"):
            pair[mode] = one_run(mode, args.sc_impl, "SC", idx, cpus, lgc, args.sc_requests,
                                 args.sc_warmup, args.conns, args.f_memory, rp.RUN_TIMEOUT_S)
        pairs.append(pair)
    thr = {m: [p[m]["throughput_rps"] for p in pairs if p[m]["status"] == "ok"] for m in ("fenced", "unfenced")}
    lines = ["Self-check (45.1 reversal trigger): %s, %d runs each, %d connections, %d requests (+%d warm-up), "
             "cores %s (loadgen %s). Fenced = container with --cpuset-cpus and --memory %s; unfenced = same binary "
             "as a host process under taskset on the same cores." % (
                 IMPL[args.sc_impl], args.sc_runs, args.conns, args.sc_requests, args.sc_warmup, cpus, lgc,
                 args.f_memory)]
    for i, p in enumerate(pairs, 1):
        f, u = p["fenced"].get("throughput_rps"), p["unfenced"].get("throughput_rps")
        d = "n/a" if not (f and u) else "%+.1f%%" % ((f / u - 1) * 100)
        lines.append("  run %d: fenced %s req/s (%s), unfenced %s req/s (%s), difference fenced vs unfenced %s" % (
            i, f, p["fenced"]["status"], u, p["unfenced"]["status"], d))
    fs, us = thr["fenced"], thr["unfenced"]
    if fs and us:
        mf, mu = statistics.median(fs), statistics.median(us)
        rsd_f = rp.stats(fs)["rsd"] or 0.0
        rsd_u = rp.stats(us)["rsd"] or 0.0
        diff = (mf / mu - 1) * 100
        noise = max(rsd_f, rsd_u)
        verdict = ("larger than run-to-run noise: container overhead changes the ratio, reversal trigger hit"
                   if abs(diff) > noise else "within run-to-run noise: no reversal signal from this check")
        lines.append("  medians: fenced %.1f, unfenced %.1f req/s; difference %+.1f%%; RSD fenced %.1f%%, "
                     "unfenced %.1f%% -> %s" % (mf, mu, diff, rsd_f, rsd_u, verdict))
    else:
        lines.append("  medians: n/a (no successful runs on one side)")
    text = "\n".join(lines)
    record({"kind": "selfcheck", "text": text})
    return text


# ---- table ----

def table(recs, summaries, sanity_ok, sanity_got, args):
    out = []
    out.append("Fenced benchmark series (DECISIONS.md 45.1, 45.2). Brokers: alpine:latest containers with static "
               "binaries (A = Rust reference kafka-subset, B = Caiman via C -O2 -static); loadgen on the host under taskset.")
    out.append("Protocol: 31.2 paired and interleaved (A, B, A, B, ...), produce v3, 100 records x 100 bytes per request, "
               "closed loop, %d connections, warm-up %d, %d pairs. Stats: median [min, max], RSD = sample stdev / mean."
               % (args.conns, args.warmup, args.pairs))
    out.append("Memory: F1/F4 --memory %s; FM --memory %s. Peak memory is cgroup memory.peak, which includes page cache "
               "charged to the container; the 37.1 RSS measure is separate." % (args.f_memory, args.fm_memory))
    out.append("Container CPU is the cgroup cpu.stat usage_usec delta over the load run (warm-up included).")
    if sanity_ok:
        out.append("Sanity: PASS (both fenced brokers return identical fetched data; checksum %s)"
                   % sanity_got["A"][1]["checksum_fetched"])
    else:
        out.append("Sanity: FAIL -> %s" % json.dumps({k: v[1] or v[2] for k, v in sanity_got.items()}))
    out.append("")
    for s in summaries:
        name = s["name"]
        cfg_req = args.fm_requests if name == "FM" else args.requests
        out.append("== series %s: broker cpus %s, loadgen cpus %s; measured %d, warm-up %d; memory %s"
                   % (name, s["cpus"], s["lg_cpus"], cfg_req, args.warmup, args.fm_memory if name == "FM" else args.f_memory))
        util = s["setup"]["util_pct_since_previous_snapshot"]
        out.append("   busy %% before the series (previous interval, /proc/stat): %s"
                   % ", ".join("core %s=%s" % (c, util[c]) for c in sorted(util, key=int)))
        for n in s["notes"]:
            out.append("   note: " + n)
        for which in ("A", "B"):
            allr = [r for r in recs if r.get("kind") == "run" and r["mode"] == "fenced"
                    and r["series"] == name and r["broker"] == which]
            if not allr:
                continue
            runs = [r for r in allr if r["status"] == "ok"]
            thr = rp.stats([r["throughput_rps"] for r in runs])
            p99 = rp.stats([r["p99_us"] for r in runs])
            cpu = rp.stats([r["container_cpu_s"] for r in allr if r.get("container_cpu_s") is not None])
            mem = rp.stats([r["peak_mem_bytes"] / 2**20 for r in allr if r.get("peak_mem_bytes") is not None])
            oom = sum(1 for r in allr if r.get("oomkilled"))
            la_b = [float(r["loadavg_before"].split()[0]) for r in allr]
            la_a = [float(r["loadavg_after"].split()[0]) for r in allr]
            out.append("   %s (%s): runs %d, ok %d, failed %d; OOMKilled in %d of %d"
                       % (which, IMPL[which], len(allr), len(runs), len(allr) - len(runs), oom, len(allr)))
            out.append("      throughput req/s     : %s" % rp.fmt(thr))
            out.append("      p99 latency us       : %s" % rp.fmt(p99, 0))
            out.append("      container CPU s      : %s" % rp.fmt(cpu, 3))
            out.append("      peak memory MiB      : %s" % rp.fmt(mem, 1))
            if la_b:
                out.append("      loadavg 1-min before: median %.2f [%.2f, %.2f]; after: median %.2f [%.2f, %.2f]"
                           % (statistics.median(la_b), min(la_b), max(la_b),
                              statistics.median(la_a), min(la_a), max(la_a)))
            for r in allr:
                if r["status"] != "ok":
                    out.append("      FAILED run %d: %s (oomkilled=%s, exit=%s)"
                               % (r["run"], r["status"], r.get("oomkilled"), r.get("exit_code")))
        a = [r["throughput_rps"] for r in recs if r.get("kind") == "run" and r["mode"] == "fenced"
             and r["series"] == name and r["broker"] == "A" and r["status"] == "ok"]
        b = [r["throughput_rps"] for r in recs if r.get("kind") == "run" and r["mode"] == "fenced"
             and r["series"] == name and r["broker"] == "B" and r["status"] == "ok"]
        if a and b and name != "FM":
            pa = [r["p99_us"] for r in recs if r.get("kind") == "run" and r["series"] == name and r["broker"] == "A" and r["status"] == "ok"]
            pb = [r["p99_us"] for r in recs if r.get("kind") == "run" and r["series"] == name and r["broker"] == "B" and r["status"] == "ok"]
            out.append("   paired ratios: G2-style median(B)/median(A) throughput = %.3f ; G3-style p99 = %.3f"
                       % (statistics.median(b) / statistics.median(a), statistics.median(pb) / statistics.median(pa)))
        out.append("")
    return "\n".join(out)


def preflight():
    for p in (CAIMAN_BIN, RUST_BIN, CAIMAN_ENTRY):
        if not p.exists():
            raise SystemExit("missing %s: run bench/docker/build_static.sh first" % p)
    if docker("info").returncode != 0:
        raise SystemExit("docker is not reachable")
    for img in IMAGES.values():
        if docker("image", "inspect", img).returncode != 0:
            raise SystemExit("image %s missing: run bench/docker/build_static.sh first" % img)
    if shutil.which("taskset") is None:
        raise SystemExit("taskset is required")
    if not (CGROUP_ROOT / "cgroup.controllers").exists():
        raise SystemExit("cgroup v2 is required")
    if not LOADGEN.exists():
        subprocess.run(["cargo", "build", "--release", "--quiet", "--manifest-path", str(LOADGEN_MANIFEST)],
                       check=True, timeout=rp.BUILD_TIMEOUT_S)


def main():
    global RAW
    ap = argparse.ArgumentParser(description="Fenced (container) benchmark series, DECISIONS.md 45.1 / 45.2.")
    ap.add_argument("--series", default="F1,F4,FM", help="comma list of F1,F4,FM")
    ap.add_argument("--pairs", type=int, default=rp.RUNS_PER_BROKER, help="interleaved pairs (default 7)")
    ap.add_argument("--conns", type=int, default=8)
    ap.add_argument("--requests", type=int, default=rp.FULL_REQUESTS, help="F1/F4 measured requests")
    ap.add_argument("--warmup", type=int, default=rp.WARMUP)
    ap.add_argument("--f-memory", default="2g", help="F1/F4 container memory (memory-swap equal)")
    ap.add_argument("--fm-requests", type=int, default=80000)
    ap.add_argument("--fm-memory", default="64m")
    ap.add_argument("--selfcheck", action="store_true", help="fenced vs unfenced, same binary (45.1 reversal check)")
    ap.add_argument("--sc-runs", type=int, default=3)
    ap.add_argument("--sc-requests", type=int, default=4000)
    ap.add_argument("--sc-warmup", type=int, default=400)
    ap.add_argument("--sc-impl", choices=["A", "B"], default="B")
    ap.add_argument("--out", default=str(HERE / "results_fenced.txt"))
    ap.add_argument("--raw", default=str(REPO / "scratch" / "bench_fenced_raw.txt"))
    args = ap.parse_args()

    series = [s.strip() for s in args.series.split(",") if s.strip()]
    for s in series:
        if s not in ("F1", "F4", "FM"):
            raise SystemExit("unknown series: %s" % s)
    for name, v in (("requests", args.requests), ("warmup", args.warmup), ("fm-requests", args.fm_requests),
                    ("sc-requests", args.sc_requests), ("sc-warmup", args.sc_warmup)):
        if v % args.conns:
            raise SystemExit("--%s must be a multiple of --conns (%d)" % (name, args.conns))

    RAW = Path(args.raw)
    DATA_ROOT.mkdir(parents=True, exist_ok=True)
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    RAW.parent.mkdir(parents=True, exist_ok=True)
    RAW.write_text("")
    del raw_lines[:]
    preflight()
    removed = remove_our_containers()
    if removed:
        log("removed leftover containers from an earlier run: %s" % ", ".join(removed))
    util = Util()
    try:
        if args.selfcheck:
            text = selfcheck(args, util)
            log(text)
            return 0
        snap = util.interval()
        s_broker, s_lg = choose_cores(snap, 1)
        ok, got = sanity("fenced", cpuset(s_broker), cpuset(s_lg), args.f_memory)
        log("sanity: %s" % ("PASS" if ok else "FAIL"))
        if not ok:
            Path(args.out).write_text(table([], [], False, got, args) + "\nNo measurement was run (sanity failed).\n")
            return 1
        cfgs = series_config(args)
        summaries = []
        for name in series:
            summaries.append(run_series(name, cfgs[name], args, util))
        recs = [json.loads(x) for x in raw_lines]
        text = table(recs, summaries, True, got, args)
        Path(args.out).write_text(text + "\n")
        log(text)
        return 0
    finally:
        removed = remove_our_containers()
        if removed:
            log("cleanup removed containers: %s" % ", ".join(removed))
        shutil.rmtree(DATA_ROOT, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
