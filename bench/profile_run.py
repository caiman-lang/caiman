#!/usr/bin/env python3
"""Lane 003: per-request user-space counters of a broker (PROFILE_B3 method), python3 standard library only.

For each repeat: start the broker under `perf stat` pinned to one CPU, drive it with loadgen2 (closed loop, 64
connections, pipeline 1) pinned to another, stop it with SIGTERM, read the perf counters (instructions:u, cycles:u,
...) and, for Caiman, the CAIMAN_STATS line. A baseline run (64 requests, no warm-up) is subtracted, so a per-request
figure is (run - baseline) / (requests + warmup - 64). Output: one JSON object per workload on stdout.

  profile_run.py --label b4 --bin broker/caiman-broker [--env K=V ...] --mode produce|fetch [--n 40000] [--repeats 3]
Provenance fields (compiler commit, broker hash, flags, host) are given by the caller with --prov and echoed."""
import argparse, json, os, re, shutil, signal, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
LG = os.path.join(HERE, "loadgen2/target/release/loadgen2")
EVENTS = ["instructions:u", "cycles:u", "branches:u", "branch-misses:u", "cache-misses:u", "cache-references:u", "page-faults"]

def run_once(binpath, env_extra, mode, requests, warmup, cpu_b, cpu_l, bflags, records=100, size=100, conns=64):
    d = tempfile.mkdtemp(prefix="prof", dir=os.path.join(REPO, "scratch"))
    port = 20000 + (os.getpid() * 7 + int(time.time() * 1000)) % 10000
    perf_out = os.path.join(d, "perf.txt")
    env = dict(os.environ)
    env.update(env_extra)
    out = open(os.path.join(d, "out"), "w")
    err = open(os.path.join(d, "err"), "w")
    cmd = ["perf", "stat", "-x,", "-e", ",".join(EVENTS), "-o", perf_out, "--", "taskset", "-c", str(cpu_b), binpath,
           "--data-dir", os.path.join(d, "data"), "--port", str(port), "--policy", "none"] + bflags
    p = subprocess.Popen(cmd, stdout=out, stderr=err, env=env)
    for _ in range(300):
        if "READY" in open(os.path.join(d, "out")).read():
            break
        time.sleep(0.05)
    else:
        p.kill(); raise SystemExit("broker did not start: " + open(os.path.join(d, "err")).read())
    if mode == "produce":
        args = ["--conns", str(conns), "--pipeline", "1", "--requests", str(requests), "--warmup", str(warmup), "--records", str(records), "--size", str(size)]
    else:
        args = ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--conns", str(conns), "--pipeline", "1",
                "--requests", str(requests), "--warmup", str(warmup), "--records", "100", "--size", "100", "--seed", "1"]
    lg = subprocess.run(["taskset", "-c", str(cpu_l), LG, "--port", str(port)] + args, capture_output=True, text=True, timeout=900)
    # the broker is the child of perf (taskset and the wrapper exec into it): SIGTERM runs its clean stop
    for q in subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split():
        os.kill(int(q), signal.SIGTERM)
    p.wait(timeout=60)
    res = {}
    for line in open(perf_out):
        f = line.strip().split(",")
        if len(f) >= 3 and f[0].replace(".", "").isdigit():
            res[f[2]] = float(f[0])
    stats = {}
    m = re.search(r"stats: .*", open(os.path.join(d, "err")).read())
    if m:
        for k, v in re.findall(r"(\w+)=(\d+)", m.group(0)):
            stats[k] = int(v)
    js = {}
    try:
        js = json.loads(lg.stdout.strip().splitlines()[-1])
    except Exception:
        pass
    shutil.rmtree(d, ignore_errors=True)
    return res, stats, js, lg.returncode

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", required=True)
    ap.add_argument("--bin", required=True)
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--mode", choices=["produce", "fetch"], required=True)
    ap.add_argument("--n", type=int, default=40000)
    ap.add_argument("--warmup", type=int, default=64)
    ap.add_argument("--repeats", type=int, default=3)
    ap.add_argument("--cpu-broker", type=int, default=4)
    ap.add_argument("--cpu-loadgen", type=int, default=6)
    ap.add_argument("--conns", type=int, default=64)
    ap.add_argument("--records", type=int, default=100)
    ap.add_argument("--size", type=int, default=100)
    ap.add_argument("--prov", default="")
    ap.add_argument("--bflags", default="")
    a = ap.parse_args()
    env = dict(e.split("=", 1) for e in a.env)
    bflags = a.bflags.split()
    rows = []
    for r in range(a.repeats):
        base, bstats, _, _ = run_once(a.bin, env, a.mode, a.conns, 0, a.cpu_broker, a.cpu_loadgen, bflags, a.records, a.size, a.conns)
        run, rstats, js, rc = run_once(a.bin, env, a.mode, a.n, a.warmup, a.cpu_broker, a.cpu_loadgen, bflags, a.records, a.size, a.conns)
        denom = a.n + a.warmup - a.conns
        row = {k: (run.get(k, 0) - base.get(k, 0)) / denom for k in run}
        row["errors"] = js.get("errors")
        row["lg_exit"] = rc
        if rstats:
            row["stats"] = {k: (rstats.get(k, 0) - bstats.get(k, 0)) / denom for k in rstats if k not in ("live", "peak_live_bytes")}
            row["stats"]["live_end"] = rstats.get("live")
            row["stats"]["peak_live_bytes"] = rstats.get("peak_live_bytes")
        if js.get("fetch_checksum"):
            row["fetch_checksum"] = js["fetch_checksum"]
        rows.append(row)
    print(json.dumps({"label": a.label, "mode": a.mode, "n": a.n, "warmup": a.warmup, "repeats": rows, "prov": a.prov}))

main()
