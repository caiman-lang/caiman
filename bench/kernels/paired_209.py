#!/usr/bin/env python3
"""Lane 209 check C2: the cost of always-on runtime counters, base compiler against lane compiler (stdlib only).

  paired_209.py counts PROTO OUT.json                 CAIMAN_STATS=1 stats lines per row (the cost model's event counts)
  paired_209.py paired BASE_PROTO NEW_PROTO OUT.json [--rounds 5]
                                                      instructions:u with CAIMAN_STATS unset, paired interleaved rounds

Rows: K1, K2, K3 and K4a at the small scale of run_kernels.py (the scale of bench/flags_sweep.py and icount_070.py), and
broker Produce in the bench/flags_sweep.py shape (bench/callgrind_run.py workload: 64 connections, pipeline 1, 100 records
of 100 bytes per request): instructions:u of the broker process for n + 64 requests (64 warmup) minus a run of 64, over n
(n = 2000). The broker runs under `perf stat` from its start; its READY line is read through a blocking pipe and SIGTERM
ends it (the clean stop). Each round runs every row once per compiler, the order of the two compilers alternating between
rounds. Every binary is built with the default C flags (tools/cflags.py, "C via gcc -O2"). Provenance per DECISIONS 73.1
is written with the results."""
import datetime, hashlib, json, os, re, signal, socket, statistics, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools")); sys.path.insert(0, os.path.join(REPO, "bench"))
import run_kernels as rk, cflags
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)
W = os.path.join(REPO, "scratch", "l209", "paired")
LG = os.path.join(REPO, "bench", "loadgen2", "target", "release", "loadgen2")
BROKER_CM = os.path.join(REPO, "broker", "broker.cm")
CHK_RE = re.compile(r"^chk (\d) (\d{20})$")
S = rk.SCALES["small"]
KERNELS = [("K1", "k1/kernel.cm", "k1"), ("K2", "k2/kernel.cm", "k2"), ("K3", "k3/kernel.cm", "k3"), ("K4a", "k4/kernel_a.cm", "k4")]
N_REQ, WARM, RECORDS = 2000, 64, 100
LOAD_START = os.getloadavg()  # the run's start (provenance records the end as well)


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-1500:]))
    return r


def env_of(stats):
    e = dict(os.environ, CAIMAN_TRACE="off", LC_ALL="C")
    for k in ("CAIMAN_STATS", "CAIMAN_STATS_JSON", "CAIMAN_PROF"):
        e.pop(k, None)
    if stats:
        e["CAIMAN_STATS"] = "1"
    return e


def build(proto, tag):
    """Every row's binary for one compiler: {row: (binary, argv tail)}."""
    d = os.path.join(W, tag); os.makedirs(d, exist_ok=True)
    k4in = os.path.join(W, "k4_small.bin"); rk.generate_k4_input(k4in, S["k4"])
    out = {}
    for name, rel, key in KERNELS:
        cm = rk.make_caiman_copy(os.path.join(HERE, rel), S[key], d, name + ".cm")
        c = os.path.join(d, name + ".c"); b = os.path.join(d, name)
        sh([proto, "--emit-c", cm, "-o", c]); sh(["gcc"] + cflags.split() + ["-o", b, c, "-lm"])
        args = [str(S[key])] if key in ("k1", "k2") else ([str(S[key]), "same"] if key == "k3" else [k4in])
        out[name] = (b, args)
    c = os.path.join(d, "broker.c"); b = os.path.join(d, "broker")
    sh([proto, "--emit-c", BROKER_CM, "-o", c]); sh(["gcc"] + cflags.split() + ["-o", b, c, "-lm"])
    out["Produce"] = (b, [])
    return out


def perf_count(path):
    for line in open(path):
        f = line.strip().split(",")
        if len(f) >= 3 and f[2].startswith("instructions") and f[0].isdigit():
            return int(f[0])
    sys.exit("no instructions:u line in %s: %s" % (path, open(path).read()[-400:]))


def parse_chk(text):
    return [line for line in text.splitlines() if CHK_RE.match(line)]


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def kernel_run(binary, args, stats):
    """(instructions:u, stderr, chk lines) of one kernel run."""
    with tempfile.NamedTemporaryFile(prefix="perf", dir=W, delete=False) as t:
        out = t.name
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "-o", out, "--", binary] + args, capture_output=True, text=True, env=env_of(stats))
    if r.returncode != 0:
        sys.exit("kernel failed: %s\n%s" % (binary, r.stderr[-800:]))
    n = perf_count(out); os.unlink(out)
    return n, r.stderr, parse_chk(r.stdout)


def broker_run(binary, requests, warmup, stats):
    """(instructions:u of the broker process, its stderr) for one load of `requests` Produce requests."""
    require_loadgen(LG)
    d = tempfile.mkdtemp(prefix="br", dir=W)
    port = free_port()
    out = os.path.join(d, "perf.txt"); err = os.path.join(d, "err")
    p = subprocess.Popen(["perf", "stat", "-x,", "-e", "instructions:u", "-o", out, "--"] + broker_argv(binary, os.path.join(d, "seg"), port),
                         stdout=subprocess.PIPE, stderr=open(err, "w"), text=True, env=env_of(stats))
    for line in p.stdout:  # blocking read of the READY line
        if "READY" in line:
            break
    else:
        p.wait(); sys.exit("broker gave no READY: " + open(err).read()[-500:])
    kids = open("/proc/%d/task/%d/children" % (p.pid, p.pid)).read().split()
    a = ["--conns", "64", "--pipeline", "1", "--requests", str(requests), "--warmup", str(warmup), "--records", str(RECORDS), "--size", "100"]
    lg = subprocess.run([LG, "--port", str(port)] + a, capture_output=True, text=True, timeout=1800)
    if lg.returncode != 0:
        p.kill(); sys.exit("loadgen failed: " + lg.stderr[-500:])
    os.kill(int(kids[0]), signal.SIGTERM)
    p.stdout.read(); p.wait(timeout=120)
    n = perf_count(out); e = open(err).read()
    subprocess.run(["rm", "-rf", d])
    return n, e


def stats_of(text):
    for line in text.splitlines():
        if line.startswith("stats: "):
            return {k: int(v) for k, v in (x.split("=") for x in line[len("stats: "):].split())}
    return None


def provenance(extra):
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    host = os.uname().nodename + " " + subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip()
    p = {"lane_commit": g("rev-parse", "--short", "HEAD"), "gcc": sh(["gcc", "-dumpfullversion"]).stdout.strip(), "cflags": cflags.default_cflags(),
         "label": cflags.label(), "host": host, "loadavg_start": LOAD_START, "loadavg_end": os.getloadavg(), "date": datetime.datetime.now().isoformat(timespec="minutes"),
         "broker_sha256": hashlib.sha256(open(BROKER_CM, "rb").read()).hexdigest()[:12], "scale": "small (run_kernels.py)",
         "broker_shape": "Produce, 64 conns, pipeline 1, %d records of 100 bytes, n = %d (+%d warmup) minus a run of %d" % (RECORDS, N_REQ, WARM, WARM)}
    p.update(extra); return p


def counts(proto, out):
    bins = build(proto, "counts")
    res = {}
    for name, (b, args) in bins.items():
        if name == "Produce":
            _, e1 = broker_run(b, N_REQ + WARM, WARM, True)
            _, e0 = broker_run(b, WARM, 0, True)
            s1, s0 = stats_of(e1), stats_of(e0)
            res[name] = {"per_request": {k: round((s1[k] - s0[k]) / N_REQ, 3) for k in s1}, "run": s1, "baseline_run": s0}
        else:
            _, e, chk = kernel_run(b, args, True)
            if not chk:
                sys.exit("no chk lines from %s" % name)
            res[name] = {"run": stats_of(e), "chk": chk}
        print(name, json.dumps(res[name])[:600], flush=True)
    json.dump({"provenance": provenance({"phase": "counts", "proto": proto}), "results": res}, open(out, "w"), indent=1)


def paired(base, new, out, rounds):
    bins = {"base": build(base, "base"), "new": build(new, "new")}
    raw = {r: {"base": [], "new": []} for r in bins["base"]}
    chks = {}
    for rnd in range(rounds):
        for row in raw:
            for side in (("base", "new") if rnd % 2 == 0 else ("new", "base")):
                b, args = bins[side][row]
                if row == "Produce":
                    i1, _ = broker_run(b, N_REQ + WARM, WARM, False)
                    i0, _ = broker_run(b, WARM, 0, False)
                    raw[row][side].append(round((i1 - i0) / N_REQ, 1))
                else:
                    n, _, chk = kernel_run(b, args, False)
                    if not chk:
                        sys.exit("no chk lines from %s (%s round %d)" % (row, side, rnd))
                    if row not in chks:
                        chks[row] = chk
                    elif chk != chks[row]:
                        sys.exit("chk mismatch for %s (%s round %d): expected %r, got %r" % (row, side, rnd, chks[row], chk))
                    raw[row][side].append(n)
                print(rnd, row, side, raw[row][side][-1], flush=True)
    summary = {}
    for row, v in raw.items():
        mb, mn = statistics.median(v["base"]), statistics.median(v["new"])
        pr = [n / b for b, n in zip(v["base"], v["new"])]
        summary[row] = {"base_median": mb, "base_spread_pct": round(100.0 * (max(v["base"]) - min(v["base"])) / mb, 3),
                        "new_median": mn, "new_spread_pct": round(100.0 * (max(v["new"]) - min(v["new"])) / mn, 3),
                        "rise_pct_of_medians": round(100.0 * (mn - mb) / mb, 3),
                        "paired_rise_pct": [round(100.0 * (x - 1), 3) for x in pr],
                        "paired_rise_pct_median": round(100.0 * (statistics.median(pr) - 1), 3)}
        print(row, json.dumps(summary[row]), flush=True)
    prov = provenance({"phase": "paired", "base_proto": base, "new_proto": new, "rounds": rounds,
                       "base_proto_sha256": hashlib.sha256(open(base, "rb").read()).hexdigest()[:12],
                       "new_proto_sha256": hashlib.sha256(open(new, "rb").read()).hexdigest()[:12]})
    json.dump({"provenance": prov, "raw": raw, "summary": summary, "chk": chks}, open(out, "w"), indent=1)


if __name__ == "__main__":
    os.makedirs(W, exist_ok=True)
    a = sys.argv[1:]
    if a[:1] == ["counts"] and len(a) == 3:
        counts(a[1], a[2])
    elif a[:1] == ["paired"] and len(a) in (4, 6):
        paired(a[1], a[2], a[3], int(a[5]) if len(a) == 6 and a[4] == "--rounds" else 5)
    else:
        sys.exit(__doc__)
