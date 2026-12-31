#!/usr/bin/env python3
"""Lane 014 runner: Caiman B5b against Apache Kafka 4.3.1, same container profile, same client (bench/loadgen2).
Standard library only. Runs on host W with `--engine wslc` (the series) or anywhere with `--engine docker`
(smoke tests, never results). Design and thresholds: PREREGISTER.md (committed before the first run).

Every run: a fresh broker container (--cpus 4 --memory 8G), a warm-up loadgen invocation (Kafka 60 s, Caiman 3 s,
discarded), a cgroup sample, the measured loadgen invocation (2 s warm-up + 15 s window, closed loop or --rate),
a second cgroup sample. CPU per GB is the cgroup usage delta around the measured invocation, so the JVM warm-up
is not in it. Rounds alternate the broker order (K then B, B then K). Records go to <out>/records.jsonl, one
JSON line per run; --resume skips runs already recorded.

    run.py --engine wslc --out-dir D --series cpu --plan core --rounds 9
    plans: core (K1KB 1/4/16 connections), sweep (100 B and 10 KB at 1/4 connections), fetch, open (needs core)
    series: cpu (data dir tmpfs, policy none) or disk (data dir on disk, policy none and fsync)
Options of lane 217 (without them the runner behaves as before): --third-tag T adds a third arm N =
caiman-fenced-any-T:local (orders KBN, BNK, NKB by round, pre-warm 3 s; plans core, sweep and fetch); --lg-tag T takes
loadgen2-fenced-T:local (default: the --tag value); --core-limit starts every container with --ulimit core=1.
B-480 (lane 217): a `stop` that times out is followed by kill and remove, the run's record says failed and the series
goes on; when the container name is still taken after that, the series ends (exit with a message), records kept.
"""
import argparse
import json
import queue
import re
import statistics
import subprocess
import sys
import threading
import time
from datetime import datetime
from pathlib import Path

NET, BROKER, LG = "cbench-net", "cbench-broker", "cbench-lg"
PORT, DATA_DIR = 9092, "/var/tmp/cbench-data"
BROKER_CPUS, BROKER_MEM, LG_CPUS, THREADS = "4", "8G", "4", "4"
WINDOW_S, MEASURED_WARM_S = 15, 2
PRE_WARM_S = {"K": 60, "B": 3, "N": 3}
READY_TIMEOUT_S, RUN_TIMEOUT_S, STOP_TIMEOUT_S = 120, 600, 60
KILL_TIMEOUT_S = REMOVE_TIMEOUT_S = 60
# B-480 (lane 217): container listings tried in turn when a name may still be taken (`wslc list -a`, lane 007;
# `docker ps -a`); the first that answers decides, and when none answers the name counts as taken.
LIST_ARGS = (("list", "-a"), ("ps", "-a"))
RUN_EXTRA = []  # --core-limit: ["--ulimit", "core=1"] on every container this runner starts (tools/w_lane/README.md)
TAKEN = []  # B-480: names still taken after a kill and a remove; the series ends at the next container start
ENC = {"encoding": "utf-8", "errors": "replace"}
NAMES = {"K": "Apache Kafka 4.3.1 (KRaft, single broker)", "B": "Caiman B5b (C via gcc -O2)",
         "N": "Caiman, the third arm of --third-tag (C via gcc -O2)"}
# value size -> records per Produce request (PREREGISTER.md addendum: about 2 KB per request, 10 KB for the 10 KB values)
SIZE_RECORDS = {100: 20, 1000: 2, 10000: 1}
FETCH_BATCHES = 1000

ENGINE = "wslc"


def log(msg):
    print(datetime.now().strftime("%H:%M:%S"), msg, flush=True)


def ctr(*args, timeout=120):
    if ENGINE == "docker" and args and args[0] == "remove":
        args = ("rm", "-f") + args[1:]
    cmd = [ENGINE, *args]
    if args and args[0] == "run":
        cmd[2:2] = RUN_EXTRA
    try:
        return subprocess.run(cmd, capture_output=True, timeout=timeout, **ENC)
    except subprocess.TimeoutExpired as e:
        raise RuntimeError("%s %s timed out after %d s" % (ENGINE, " ".join(args[:2]), timeout)) from e


class SeriesEnd(RuntimeError):
    """B-480: a container name stayed taken after a kill and a remove; the series ends here and its records are kept."""


def check_taken():
    """B-480: no container starts while one of our names stayed taken (the next run would fail on the name)."""
    if TAKEN:
        raise SeriesEnd("container name %s still taken after kill and remove: the series ends, its records are kept"
                        % ", ".join(TAKEN))


def name_taken(name):
    """B-480: True when a container listing shows `name`, or when no listing answers."""
    for args in LIST_ARGS:
        try:
            p = ctr(*args, timeout=60)
        except RuntimeError:
            continue
        if p.returncode == 0:
            return re.search(r"(?<![\w.-])%s(?![\w.-])" % re.escape(name), p.stdout) is not None
    return True


def halt(name, stop=True, kill=False):
    """B-480, first half of ending a container: `stop` (unless stop=False), then `kill` when the stop timed out or
    kill=True. A timeout never raises here. Returns (problems, killed)."""
    problems = []
    if stop:
        try:
            ctr("stop", name, timeout=STOP_TIMEOUT_S)
        except RuntimeError as e:
            problems.append(str(e))
            kill = True
    if kill:
        try:
            p = ctr("kill", name, timeout=KILL_TIMEOUT_S)
            if p.returncode != 0:
                problems.append("%s kill %s: rc=%s %s" % (ENGINE, name, p.returncode, p.stderr.strip()[-200:]))
        except RuntimeError as e:
            problems.append(str(e))
    return problems, kill


def remove_checked(name, check):
    """B-480, second half: `remove`. When it fails after a kill, a timeout or a problem (check), a listing decides
    whether the name is still taken; then it goes to TAKEN. Returns the problems; empty in the normal case."""
    problems = []
    try:
        removed = ctr("remove", name, timeout=REMOVE_TIMEOUT_S).returncode == 0
    except RuntimeError as e:
        problems.append(str(e))
        removed = False
    if (check or problems) and not removed and name_taken(name):
        problems.append("container name %s still taken after kill and remove" % name)
        if name not in TAKEN:
            TAKEN.append(name)
    return problems


def end_container(name, stop=True, kill=False):
    """B-480: stop (or not), kill on a stop timeout (or when asked), remove; the calls of before when nothing hangs."""
    problems, killed = halt(name, stop, kill)
    return problems + remove_checked(name, killed or bool(problems))


def stop_failed(rec, problems):
    """B-480: a run whose stop timed out, or whose container name stayed taken, is recorded as failed."""
    if problems:
        rec["stop_error"] = "; ".join(problems)
        prior = rec.get("status") or ("failed: %s" % rec["run_error"] if "run_error" in rec else None)
        rec["status"] = "failed: stop: %s%s" % (rec["stop_error"], "; before the stop: %s" % prior if prior else "")


def remove_ours():
    """Stop and remove our containers; B-480: a stop that times out is followed by kill and remove, never an exception."""
    for n in (BROKER, LG):
        problems = end_container(n)
        if problems:
            log("clean-up of %s: %s" % (n, "; ".join(problems)))


def remove_network():
    try:
        ctr("network", "remove", NET, timeout=60)
    except RuntimeError as e:
        log("network remove: %s" % e)


def ensure_network():
    if not re.search(r"\b%s\b" % NET, ctr("network", "list", timeout=60).stdout):
        p = ctr("network", "create", NET, timeout=60)
        if p.returncode != 0:
            raise RuntimeError("network create failed: " + p.stderr.strip())


class Broker:
    """A broker container in a helper process; READY is awaited with bounded blocking queue reads."""

    def __init__(self, image, flags, extra=()):
        check_taken()
        cmd = [ENGINE, "run", *RUN_EXTRA, "--name", BROKER, "--network", NET, "--cpus", BROKER_CPUS, "--memory",
               BROKER_MEM, *extra, image, *flags]
        self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **ENC)
        self.lines, self.err = queue.Queue(), []
        threading.Thread(target=self._out, daemon=True).start()
        threading.Thread(target=self._errp, daemon=True).start()

    def _out(self):
        for line in self.proc.stdout:
            self.lines.put(line.rstrip("\r\n"))
        self.lines.put(None)

    def _errp(self):
        for line in self.proc.stderr:
            self.err.append(line.rstrip("\r\n"))

    def wait_ready(self, timeout):
        end = time.monotonic() + timeout
        while True:
            left = end - time.monotonic()
            if left <= 0:
                return None
            try:
                line = self.lines.get(timeout=left)
            except queue.Empty:
                return None
            if line is None:
                return None
            if line.startswith("READY"):
                return line

    def stop(self):
        """stop, wait for the client, remove. B-480: a stop that times out is followed by kill; never raises on a
        timeout. Returns the problems (empty when every call returned in time); a run with any is recorded as failed."""
        problems, killed = halt(BROKER)
        try:
            self.proc.wait(timeout=STOP_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        problems += remove_checked(BROKER, killed or bool(problems))
        if problems:
            log("stop of %s: %s" % (BROKER, "; ".join(problems)))
        return problems


SAMPLE_SH = ("cat /sys/fs/cgroup/cpu.stat; echo @@status; P=$(pidof java || echo 1); "
             "grep -E 'VmHWM|VmRSS' /proc/$P/status; echo @@gc; "
             "[ -f /var/tmp/kafka-gc.log ] && { grep -c 'Pause' /var/tmp/kafka-gc.log; "
             "grep 'Pause' /var/tmp/kafka-gc.log | awk '{s+=$NF+0} END {print s+0}'; "
             "grep 'Pause' /var/tmp/kafka-gc.log | tail -n 1; }; true")


def sample():
    p = ctr("exec", BROKER, "sh", "-c", SAMPLE_SH, timeout=120)
    if p.returncode != 0:
        raise RuntimeError("exec sample: " + p.stderr.strip())
    parts = re.split(r"^@@(?:status|gc)\s*$", p.stdout, flags=re.M)
    if len(parts) != 3:
        raise RuntimeError("sample output has %d parts" % len(parts))
    cg = dict(ln.split() for ln in parts[0].splitlines() if len(ln.split()) == 2)
    hwm = re.search(r"VmHWM:\s+(\d+)", parts[1])
    rss = re.search(r"VmRSS:\s+(\d+)", parts[1])
    out = {"usage_usec": int(cg["usage_usec"]), "user_usec": int(cg["user_usec"]),
           "system_usec": int(cg["system_usec"]), "nr_throttled": int(cg.get("nr_throttled", 0)),
           "vmhwm_kb": int(hwm.group(1)) if hwm else None, "vmrss_kb": int(rss.group(1)) if rss else None}
    gc = [ln for ln in parts[2].splitlines() if ln.strip()]
    if len(gc) >= 3:
        out["gc_pauses"], out["gc_pause_ms"], out["gc_last"] = int(gc[0]), float(gc[1]), gc[2][-160:]
    return out


def run_loadgen(image, args):
    check_taken()
    try:
        p = ctr("run", "--rm", "--name", LG, "--network", NET, "--cpus", LG_CPUS, image, *args, timeout=RUN_TIMEOUT_S)
    except RuntimeError as e:  # B-480: the client timed out, its container may still run: kill it, then remove it
        raise RuntimeError("; ".join([str(e)] + end_container(LG, stop=False, kill=True))) from e
    js = [ln for ln in p.stdout.splitlines() if ln.startswith("{")]
    return p.returncode, (json.loads(js[-1]) if js else None), p.stderr.strip()[-300:]


def lg_args(cell, duration, warm, rate=None):
    a = ["--host", BROKER, "--port", str(PORT), "--threads", THREADS, "--conns", str(cell["conns"]), "--pipeline", "1",
         "--duration", str(duration), "--warmup-seconds", str(warm), "--records", str(SIZE_RECORDS[cell["size"]]),
         "--size", str(cell["size"]), "--mode", cell["mode"]]
    if cell["mode"] == "fetch":
        a += ["--fetch-batches", str(FETCH_BATCHES), "--fetch-max-bytes", "1048576"]
    if rate:
        a += ["--rate", "%.1f" % rate]
    return a


def host_load():
    try:
        p = subprocess.run(["powershell", "-NoProfile", "-Command",
                            "(Get-Counter '\\Processor(_Total)\\% Processor Time').CounterSamples[0].CookedValue"],
                           capture_output=True, timeout=60, **ENC)
        return round(float(p.stdout.strip().replace(",", ".")), 1)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        try:
            return float(Path("/proc/loadavg").read_text().split()[0])
        except OSError:
            return None


def one_run(cfg, cell, which, rnd, pos, rate, smoke, out_path):
    window, mwarm = (3, 1) if smoke else (WINDOW_S, MEASURED_WARM_S)
    prewarm = 4 if smoke else PRE_WARM_S[which]
    rec = {"series": cfg["series"], "cell": cell["id"], "broker": which, "round": rnd, "position": pos,
           "conns": cell["conns"], "size": cell["size"], "records": SIZE_RECORDS[cell["size"]], "mode": cell["mode"],
           "policy": cell["policy"], "rate": rate, "window_s": window, "prewarm_s": prewarm, "smoke": smoke,
           "host_load_before": host_load()}
    flags = ["--data-dir", DATA_DIR, "--port", str(PORT), "--policy", cell["policy"], "--window-ms", "5"]
    extra = ["--tmpfs", DATA_DIR] if cfg["series"] == "cpu" else []
    b = Broker(cfg["images"][which], flags, extra)
    rec["ready"] = b.wait_ready(READY_TIMEOUT_S)
    if rec["ready"] is None:
        rec["status"] = "failed: no READY"
        rec["broker_stderr"] = b.err[-5:]
        stop_failed(rec, b.stop())
        return finish(rec, out_path)
    lg = s0 = s1 = None
    stopped = []
    try:
        if cell["mode"] == "fetch":
            # every fetch invocation preloads the log from offset 0, so a second invocation would shift the data:
            # one invocation, the broker warm-up is its warm-up (its CPU span then includes the warm-up)
            mwarm = prewarm
        else:
            rcw, wl, errw = run_loadgen(cfg["images"]["LG"], lg_args(cell, prewarm, 0))
            rec["prewarm_rc"], rec["prewarm_errors"] = rcw, (wl or {}).get("errors")
        rec["measured_warm_s"] = mwarm
        s0 = sample()
        rc, lg, err = run_loadgen(cfg["images"]["LG"], lg_args(cell, window, mwarm, rate))
        rec["loadgen_err"] = err
        rec["loadgen_rc"] = rc
        s1 = sample()
    except RuntimeError as e:
        rec["run_error"] = str(e)
    finally:
        stopped = b.stop() + remove_checked(LG, False)
    if lg:
        keys = ("ok", "errors", "unfinished", "dropped", "requests", "warmup", "offered_rps", "achieved_rps", "ok_window",
                "records_window", "wall_s", "mb_per_s", "records_per_s", "p50_us", "p99_us", "p999_us", "max_us",
                "loadgen_cpu_s", "loadgen_cpu_fraction", "valid_by_cpu", "latency_from_intended", "fetch_checksum",
                "fetch_mismatches")
        rec.update({k: lg.get(k) for k in keys})
    if lg and s0 and s1:
        served = (lg.get("warmup") or 0) + (lg.get("ok") or 0) + (lg.get("errors") or 0)
        cpu_s = (s1["usage_usec"] - s0["usage_usec"]) / 1e6
        okw = lg.get("ok_window") or 0
        bytes_per_req = (lg["mb_per_s"] * 1e6 * lg["wall_s"] / okw) if okw else None
        rec.update({"cpu_s": cpu_s, "served": served, "user_s": (s1["user_usec"] - s0["user_usec"]) / 1e6,
                    "sys_s": (s1["system_usec"] - s0["system_usec"]) / 1e6,
                    "nr_throttled": s1["nr_throttled"] - s0["nr_throttled"],
                    "span_wall_s": window + mwarm, "util_cores": cpu_s / (window + mwarm),
                    "peak_kb": s1["vmhwm_kb"], "rss_kb": s1["vmrss_kb"], "bytes_per_req": bytes_per_req})
        if bytes_per_req:
            rec["cpu_s_per_gb"] = cpu_s / (bytes_per_req * served / 1e9)
        for k in ("gc_pauses", "gc_pause_ms", "gc_last"):
            if k in s1:
                rec[k] = s1[k]
    stop_failed(rec, stopped)
    return finish(rec, out_path)


def finish(rec, out_path):
    rec["host_load_after"] = host_load()
    if "status" not in rec:
        reasons = []
        if rec.get("achieved_rps") is None or rec.get("cpu_s") is None:
            reasons.append("failed: %s rc=%s" % (rec.get("run_error", "no loadgen result or CPU sample"), rec.get("loadgen_rc")))
        else:
            if (rec.get("loadgen_cpu_fraction") or 0) >= 0.70:
                reasons.append("loadgen_cpu_fraction %.2f >= 0.70" % rec["loadgen_cpu_fraction"])
            if rec.get("errors"):
                reasons.append("%d errors" % rec["errors"])
            if rec.get("rate") and rec.get("dropped"):
                reasons.append("%d dropped" % rec["dropped"])
            if rec.get("fetch_mismatches"):
                reasons.append("%d fetch mismatches" % rec["fetch_mismatches"])
        rec["status"] = "valid" if not reasons else "invalid: " + "; ".join(reasons)
    rec["valid"] = rec["status"] == "valid"
    with open(out_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(rec) + "\n")
    return rec


def cells_for(plan, series, prior):
    cells = []
    if plan == "core":
        pols = ["none"] if series == "cpu" else ["none", "fsync"]
        cells = [dict(id="core-%dc-%s" % (c, p), conns=c, size=1000, mode="produce", policy=p, rounds_key="core")
                 for p in pols for c in (1, 4, 16)]
    elif plan == "sweep":
        # tmpfs holds about 5 GB of the 8 GB profile: 10 KB values at 4 connections only run on the disk series
        combos = [(100, 1), (100, 4), (10000, 1)] if series == "cpu" else [(10000, 4)]
        cells = [dict(id="sweep-%dB-%dc" % (s, c), conns=c, size=s, mode="produce", policy="none", rounds_key="sec")
                 for s, c in combos]
    elif plan == "fetch":
        cells = [dict(id="fetch-%dB-4c" % s, conns=4, size=s, mode="fetch", policy="none", rounds_key="sec")
                 for s in (100, 1000, 10000)]
    elif plan == "openeq":  # both brokers at the same rate: 50% of the slower broker's peak
        cells = [dict(id="openeq-4c", conns=4, size=1000, mode="produce", policy="none", rounds_key="core")]
    elif plan == "open":
        cells = [dict(id="open50-4c", conns=4, size=1000, mode="produce", policy="none", rounds_key="core")]
    return cells


def open_rates(prior, series):
    """50% of each broker's own median valid peak (closed loop, 4 connections, 1 KB, policy none), and the slower one's."""
    vals = {}
    for r in prior:
        if r.get("series") == series and r.get("cell") == "core-4c-none" and r.get("valid"):
            vals.setdefault(r["broker"], []).append(r["achieved_rps"])
    if set(vals) != {"K", "B"}:
        return None
    med = {k: statistics.median(v) for k, v in vals.items()}
    return {"K": 0.5 * med["K"], "B": 0.5 * med["B"], "median_peak": med}


def main():
    global ENGINE
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", choices=["wslc", "docker"], default="wslc")
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--series", choices=["cpu", "disk"], required=True)
    ap.add_argument("--plan", choices=["core", "sweep", "fetch", "open", "openeq"], required=True)
    ap.add_argument("--rounds", type=int)
    ap.add_argument("--smoke", action="store_true")
    ap.add_argument("--resume", action="store_true")
    ap.add_argument("--core-dir", help="open plan: directory with the records.jsonl of the core plan (peak rates)")
    ap.add_argument("--tag", default="b5b")
    ap.add_argument("--kafka-image", default="kafka-fenced-4.3.1:local")
    ap.add_argument("--third-tag", help="third arm N = caiman-fenced-any-T:local; orders KBN, BNK, NKB by round, "
                    "pre-warm 3 s (plans core, sweep and fetch)")
    ap.add_argument("--lg-tag", help="load generator image loadgen2-fenced-T:local (default: the --tag value)")
    ap.add_argument("--core-limit", action="store_true", help="start every container with --ulimit core=1: the core "
                    "limit 1 aborts the piped crash dumps of the WSL VM (tools/w_lane/README.md)")
    a = ap.parse_args()
    ENGINE = a.engine
    if a.core_limit:
        RUN_EXTRA[:] = ["--ulimit", "core=1"]
    if a.third_tag and a.plan in ("open", "openeq"):
        raise SystemExit("--third-tag: plans core, sweep and fetch only (the open-loop rates are defined for K and B)")
    out = Path(a.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    out_path = str(out / ("records_smoke.jsonl" if a.smoke else "records.jsonl"))
    prior = []
    if Path(out_path).exists():
        prior = [json.loads(ln) for ln in Path(out_path).read_text(encoding="utf-8").splitlines() if ln.strip()]
        if prior and not a.resume:
            raise SystemExit("%s exists; pass --resume to continue it" % out_path)
    cfg = {"series": a.series, "images": {"K": a.kafka_image, "B": "caiman-fenced-any-%s:local" % a.tag,
                                          "LG": "loadgen2-fenced-%s:local" % (a.lg_tag or a.tag)}}
    orders = ["KB", "BK"]  # round r runs orders[r mod len(orders)]
    if a.third_tag:
        cfg["images"]["N"] = "caiman-fenced-any-%s:local" % a.third_tag
        orders = ["KBN", "BNK", "NKB"]
    log("arms: %s; load generator %s; %s" % (", ".join("%s=%s" % (w, cfg["images"][w]) for w in orders[0]),
                                            cfg["images"]["LG"], "core limit: " + " ".join(RUN_EXTRA) if RUN_EXTRA
                                            else "no core limit"))
    rounds = 1 if a.smoke else (a.rounds or 9)
    cells = cells_for(a.plan, a.series, prior)
    rates = None
    if a.plan in ("open", "openeq"):
        core_path = Path(a.core_dir or a.out_dir) / ("records_smoke.jsonl" if a.smoke else "records.jsonl")
        core = [json.loads(ln) for ln in core_path.read_text(encoding="utf-8").splitlines() if ln.strip()] if core_path.exists() else []
        rates = open_rates(core, a.series)
        if rates is None:
            raise SystemExit("open plan needs valid core-4c-none runs of both brokers in %s" % core_path)
        if a.plan == "openeq":
            rates = {"K": min(rates["K"], rates["B"]), "B": min(rates["K"], rates["B"]), "median_peak": rates["median_peak"]}
        log("open-loop rates (req/s): Kafka %.1f, Caiman %.1f (50%% of own median peak %s)" % (rates["K"], rates["B"], rates["median_peak"]))
    done = {(r["cell"], r["round"], r["broker"]) for r in prior}
    remove_ours()
    ensure_network()
    try:
        for cell in cells:
            for rnd in range(rounds):
                order = orders[rnd % len(orders)]
                for pos, which in enumerate(order):
                    if (cell["id"], rnd, which) in done:
                        continue
                    rate = rates[which] if rates else None
                    log("%s %s round %d %s %s" % (a.series, cell["id"], rnd, order, which))
                    r = one_run(cfg, cell, which, rnd, pos, rate, a.smoke, out_path)
                    log("  -> %s rps=%s MB/s=%s p99=%s cpu_s/GB=%s util=%s lgfrac=%s peakKB=%s"
                        % (r["status"], r.get("achieved_rps"), r.get("mb_per_s"), r.get("p99_us"),
                           None if r.get("cpu_s_per_gb") is None else round(r["cpu_s_per_gb"], 3),
                           None if r.get("util_cores") is None else round(r["util_cores"], 2),
                           r.get("loadgen_cpu_fraction"), r.get("peak_kb")))
    except SeriesEnd as e:  # B-480: the records written so far stay; a later --resume skips them
        log("series ended: %s" % e)
        raise SystemExit("run.py: %s (records in %s)" % (e, out_path))
    finally:
        remove_ours()
        remove_network()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
