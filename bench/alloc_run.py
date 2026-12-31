#!/usr/bin/env python3
"""Lane 020: run an --alloc-profile broker under a workload and keep its alloc_report.json (python3 standard library only).

  bench/alloc_run.py --exe scratch/a20/broker_prof --mode produce|fetch|connect --n 20000 --out bench/alloc/NAME.json

The broker is started with CAIMAN_ALLOC_REPORT, CAIMAN_STATS=1 and the workload in its environment, driven by loadgen2
(produce, fetch) or by a connect/close loop (connect: N connections that each open and close, no request), stopped with
SIGTERM (the runtime writes the report there), and the report gets the provenance fields (DECISIONS 73.1). The CAIMAN_STATS
line is read as well, so the totals can be compared. Exit 1 if the report's totals differ from the stats line."""
import argparse, hashlib, json, os, re, signal, socket, subprocess, sys, tempfile, time, datetime

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # lane 033: the one definition of the default C flags
LG = os.path.join(HERE, "loadgen2/target/release/loadgen2")
KEYS = [("allocs", "allocs"), ("frees", "frees"), ("live", "live"), ("bytes_new", "bytes_new"),
        ("peak_live_bytes", "peak_live_bytes"), ("bytes_copied", "bytes_copied"), ("bytes_zeroed", "bytes_zeroed")]


def git(*a):
    return subprocess.run(["git", "-C", REPO] + list(a), capture_output=True, text=True).stdout.strip()


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True, help="the broker binary built from `--emit-c --alloc-profile` (run through broker/caiman-broker)")
    ap.add_argument("--mode", choices=["produce", "fetch", "connect"], required=True)
    ap.add_argument("--n", type=int, default=20000)
    ap.add_argument("--conns", type=int, default=64)
    ap.add_argument("--records", type=int, default=100)
    ap.add_argument("--size", type=int, default=100)
    ap.add_argument("--sample", type=int, default=0, help="CAIMAN_ALLOC_SAMPLE (dispatches between growth samples)")
    ap.add_argument("--cpu-broker", type=int, default=-1)
    ap.add_argument("--cpu-loadgen", type=int, default=-1)
    ap.add_argument("--flags", default="", help="compile flags, for the provenance (default: gcc + the default C flags of tools/cflags.py)")
    ap.add_argument("--label", default="", help="build label for tools/graph.py (tools/graph_builds.tsv)")
    ap.add_argument("--source-commit", default="", help="commit whose broker.cm was built (default: HEAD)")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    d = tempfile.mkdtemp(prefix="alloc", dir=os.path.join(REPO, "scratch"))
    port = 20000 + (os.getpid() * 7 + int(time.time() * 1000)) % 10000
    rep = os.path.join(d, "alloc_report.json")
    env = dict(os.environ)
    env.update({"CAIMAN_BROKER_BIN": os.path.abspath(a.exe), "CAIMAN_ALLOC_REPORT": rep, "CAIMAN_STATS": "1", "CAIMAN_ALLOC_WORKLOAD": a.mode, "CAIMAN_ALLOC_REQUESTS": str(a.n)})
    if a.sample:
        env["CAIMAN_ALLOC_SAMPLE"] = str(a.sample)
    pin = ["taskset", "-c", str(a.cpu_broker)] if a.cpu_broker >= 0 else []
    pinl = ["taskset", "-c", str(a.cpu_loadgen)] if a.cpu_loadgen >= 0 else []
    out = open(os.path.join(d, "out"), "w")
    err = open(os.path.join(d, "err"), "w")
    p = subprocess.Popen(pin + [os.path.join(REPO, "broker/caiman-broker"), "--data-dir", os.path.join(d, "data"), "--port", str(port), "--policy", "none"], stdout=out, stderr=err, env=env)
    for _ in range(300):
        if "READY" in open(os.path.join(d, "out")).read():
            break
        time.sleep(0.05)
    else:
        p.kill()
        raise SystemExit("broker did not start: " + open(os.path.join(d, "err")).read())
    lg_json = {}
    if a.mode == "connect":
        # N connections that open and close at once; `conns` at a time stay open.
        done = 0
        while done < a.n:
            socks = []
            for _ in range(min(a.conns, a.n - done)):
                s = socket.create_connection(("127.0.0.1", port))
                socks.append(s)
            for s in socks:
                s.close()
            done += len(socks)
            time.sleep(0.01)
        time.sleep(0.3)
    else:
        args = ["--conns", str(a.conns), "--pipeline", "1", "--requests", str(a.n), "--warmup", "0", "--records", str(a.records), "--size", str(a.size)]
        if a.mode == "fetch":
            args = ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--seed", "1"] + args
        lg = subprocess.run(pinl + [LG, "--port", str(port)] + args, capture_output=True, text=True, timeout=1800)
        try:
            lg_json = json.loads(lg.stdout.strip().splitlines()[-1])
        except Exception:
            pass
        if lg.returncode != 0:
            print("loadgen failed:", lg.stderr[-500:], file=sys.stderr)
    time.sleep(0.2)
    # the broker may be the child of taskset (which execs into it): signal the process itself
    p.send_signal(signal.SIGUSR1)   # on-demand report while running
    time.sleep(0.5)
    mid = json.load(open(rep)) if os.path.exists(rep) else None
    p.send_signal(signal.SIGTERM)
    p.wait(timeout=60)
    errtext = open(os.path.join(d, "err")).read()
    m = re.search(r"stats: .*", errtext)
    stats = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", m.group(0))} if m else {}
    report = json.load(open(rep))
    prov = report.setdefault("provenance", {})
    prov.update({
        "compiler_commit": git("rev-parse", "--short", "HEAD"),
        "label": a.label, "source_commit": a.source_commit or git("rev-parse", "--short", "HEAD"),
        "broker_sha256": sha256(a.exe)[:12],
        "flags": (a.flags or "gcc " + cflags.default_cflags()) + " (--alloc-profile)",
        "host": os.uname().nodename + " " + (subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip() or "?"),
        "workload": a.mode, "requests": a.n, "conns": a.conns, "records": a.records, "size": a.size,
        "date": datetime.date.today().isoformat(), "loadgen_errors": lg_json.get("errors"),
        "usr1_report_written": mid is not None,
    })
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    json.dump(report, open(a.out, "w"), indent=1)
    bad = [(k, report["totals"].get(k), stats.get(sk)) for k, sk in KEYS if report["totals"].get(k) != stats.get(sk)]
    sites = report["sites"]
    s_allocs = sum(s["count"] for s in sites.values())
    print(json.dumps({"out": a.out, "totals": report["totals"], "sum_site_counts": s_allocs, "stats_mismatch": bad,
                      "sites": len(sites), "growth_samples": len(report["growth"]["at"])}))
    import shutil
    shutil.rmtree(d, ignore_errors=True)
    sys.exit(1 if bad or s_allocs != report["totals"]["allocs"] else 0)


main()
