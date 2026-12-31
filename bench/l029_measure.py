#!/usr/bin/env python3
"""Lane 029: per-step measurements of the broker (callgrind instructions and CAIMAN_STATS counters), standard library only.

  l029_measure.py --step NAME=PROTO,BROKER_CM[,DEFINE] [--step ...] [--repeats 3] [--stats-n 20000] --out scratch/a29/NAME.json

Each step is a compiler binary and a broker source. For every step: `--emit-c` of the source, then
 (1) callgrind user instructions per request, Produce (100 records) and Fetch, via bench/callgrind_run.py (n = 2000, `gcc -O2 -g`),
     `--repeats` times (the host is shared and loaded: instruction counts are the measure);
 (2) CAIMAN_STATS=1 runs of the plain `cc -O2` build with loadgen2 at two sizes, so the counters per request are
     (large - small) / (n_large - n_small): allocations, frees, bytes zeroed, bytes copied, peak live bytes."""
import argparse, json, os, re, signal, socket, subprocess, sys, tempfile, time, shutil
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
LG = os.path.join(HERE, "loadgen2/target/release/loadgen2")
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)

def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-800:]))
    return r

def stats_run(binpath, mode, n):
    require_loadgen(LG)
    d = tempfile.mkdtemp(prefix="st29", dir=os.path.join(REPO, "scratch"))
    s = socket.socket(); s.bind(("127.0.0.1", 0)); port = s.getsockname()[1]; s.close()
    env = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_STATS="1")
    out = open(os.path.join(d, "o"), "w"); err = open(os.path.join(d, "e"), "w")
    p = subprocess.Popen(broker_argv(binpath, os.path.join(d, "seg"), port), stdout=out, stderr=err, env=env)
    for _ in range(300):
        if "READY" in open(os.path.join(d, "o")).read(): break
        time.sleep(0.05)
    else:
        p.kill(); sys.exit("no READY")
    if mode == "produce":
        a = ["--conns", "64", "--pipeline", "1", "--requests", str(n), "--warmup", "0", "--records", "100", "--size", "100"]
    else:
        a = ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--conns", "64", "--pipeline", "1", "--requests", str(n), "--warmup", "0", "--seed", "1"]
    r = subprocess.run([LG, "--port", str(port)] + a, capture_output=True, text=True, timeout=1800)
    if r.returncode != 0:
        sys.exit("loadgen failed: " + r.stderr[-300:])
    time.sleep(0.2)
    p.send_signal(signal.SIGTERM); p.wait(timeout=60)
    m = re.search(r"stats: .*", open(os.path.join(d, "e")).read())
    if not m:
        sys.exit("no stats line")
    st = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", m.group(0))}
    shutil.rmtree(d, ignore_errors=True)
    return st

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--step", action="append", required=True)
    ap.add_argument("--repeats", type=int, default=3); ap.add_argument("--stats-n", type=int, default=20000)
    ap.add_argument("--skip-callgrind", action="store_true")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    res = {}
    os.makedirs(os.path.join(REPO, "scratch", "a29"), exist_ok=True)
    for spec in a.step:
        name, rest = spec.split("=", 1); fields = rest.split(","); proto, cm = fields[0], fields[1]
        c = os.path.join(REPO, "scratch", "a29", "m_%s.c" % name); b = c[:-2]
        sh([proto, "--emit-c", cm, "-o", c])
        if len(fields) > 2:  # a #define put in front of the generated C (e.g. RT_NO_FRAME_POOL)
            text = open(c).read()
            open(c, "w").write("".join("#define %s 1\n" % d for d in fields[2:]) + text)
        sh(["gcc", "-O2", "-o", b, c, "-lm"])
        r = {"proto": proto, "cm": cm, "c_sha256_12": __import__("hashlib").sha256(open(c, "rb").read()).hexdigest()[:12]}
        for mode in ("produce", "fetch"):
            lo, hi = 2000, 2000 + a.stats_n
            s1, s2 = stats_run(b, mode, lo), stats_run(b, mode, hi)
            per = {k: round((s2[k] - s1[k]) / (hi - lo), 3) for k in ("allocs", "frees", "bytes_zeroed", "bytes_copied") if k in s1 and k in s2}
            r[mode + "_stats_per_request"] = per
            if not a.skip_callgrind:
                runs = []
                for _ in range(a.repeats):
                    for attempt in range(3):
                        q = subprocess.run([sys.executable, os.path.join(HERE, "callgrind_run.py"), "--c", c, "--cm", cm, "--mode", mode, "--n", "2000"], capture_output=True, text=True, timeout=3000)
                        if q.returncode == 0: break
                    else:
                        sys.exit("callgrind_run failed 3 times: " + q.stderr[-400:])
                    runs.append(json.loads(q.stdout.strip().splitlines()[-1]))
                r[mode + "_ir_total"] = [x["total"] for x in runs]
                r[mode + "_rows"] = runs[0]["rows"]
            print(name, mode, r.get(mode + "_ir_total"), per, flush=True)
        res[name] = r
    res["_provenance"] = {"host": os.uname().nodename, "date": time.strftime("%Y-%m-%d"), "flags": "gcc -O2 (callgrind: -O2 -g -fno-omit-frame-pointer)", "repeats": a.repeats,
                          "git_head": subprocess.run(["git", "-C", REPO, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()}
    json.dump(res, open(a.out, "w"), indent=1)

main()
