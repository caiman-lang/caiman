#!/usr/bin/env python3
"""Lane 012: kernel-side cost per request of a Caiman broker binary, python3 standard library only.

  b5b_measure.py --bin PATH --mode produce|fetch --root tmpfs|disk [--n 20000] [--repeats 3] [--env K=V ...]

Two measurements, each as (run of N requests) minus (baseline run of 64 requests), divided by N:
  * syscalls per request: `strace -f -c` of the broker (counts only; strace distorts time, so it is a separate run);
  * user and system CPU time per request: /proc/<broker pid>/stat utime and stime deltas (ticks, CLK_TCK) over the
    fixed request count; no strace, no perf. Both runs pin the broker to CPU 4 and loadgen2 to CPU 6.
Data directory: `tmpfs` = /dev/shm/b5b.*, `disk` = scratch/b5b/data.* on the repository file system (DECISIONS 99.3).
Output: one JSON line per repeat on stdout. Policy none (as PROFILE_B4/B5a)."""
import argparse, json, os, re, shutil, signal, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
LG = os.path.join(HERE, "loadgen2/target/release/loadgen2")
WRAP = os.path.join(REPO, "broker/caiman-broker")
TICK = os.sysconf("SC_CLK_TCK")


def lg_args(mode, n, warm):
    if mode == "produce":
        return ["--conns", "64", "--pipeline", "1", "--requests", str(n), "--warmup", str(warm), "--records", "100", "--size", "100"]
    return ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--conns", "64", "--pipeline", "1",
            "--requests", str(n), "--warmup", str(warm), "--seed", "1"]


def data_root(root):
    if root == "tmpfs":
        return tempfile.mkdtemp(prefix="b5b.", dir="/dev/shm")
    p = os.path.join(REPO, "scratch/b5b")
    os.makedirs(p, exist_ok=True)
    return tempfile.mkdtemp(prefix="data.", dir=p)


def one(binpath, env_extra, mode, root, n, warm, strace):
    d = data_root(root)
    port = 20000 + (os.getpid() * 7 + int(time.time() * 1000)) % 10000  # below the ephemeral range
    env = dict(os.environ)
    env.update(env_extra)
    env["CAIMAN_BROKER_BIN"] = binpath
    env["CAIMAN_TRACE"] = "off"
    cmd = ["taskset", "-c", "4", WRAP, "--data-dir", os.path.join(d, "data"), "--port", str(port), "--policy", "none"]
    st = os.path.join(d, "st.txt")
    if strace:
        cmd = ["strace", "-f", "-c", "-o", st] + cmd
    outp = os.path.join(d, "out")
    p = subprocess.Popen(cmd, stdout=open(outp, "w"), stderr=open(os.path.join(d, "err"), "w"), env=env)
    for _ in range(300):
        if "READY" in open(outp).read():
            break
        time.sleep(0.05)
    else:
        p.kill()
        raise SystemExit("broker did not start: " + open(os.path.join(d, "err")).read())
    pid = p.pid
    lg = subprocess.run(["taskset", "-c", "6", LG, "--port", str(port)] + lg_args(mode, n, warm), capture_output=True, text=True, timeout=900)
    res = {}
    if not strace:
        f = open("/proc/%d/stat" % pid).read().rsplit(")", 1)[1].split()
        res["utime"], res["stime"] = int(f[11]), int(f[12])
        res["cpu_ns"] = int(open("/proc/%d/schedstat" % pid).read().split()[0])
    if strace:
        # the broker is a child of strace: stop it with SIGTERM so strace prints the table
        for q in subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split():
            os.kill(int(q), signal.SIGTERM)
    else:
        p.send_signal(signal.SIGTERM)
    p.wait(timeout=60)
    if strace:
        for line in open(st):
            w = line.split()
            if len(w) >= 5 and w[-1].replace("_", "").isalnum() and w[3].isdigit() and w[-1] != "total":
                res[w[-1]] = int(w[3])
    try:
        res["lg"] = json.loads(lg.stdout.strip().splitlines()[-1])
    except Exception:
        res["lg"] = {}
    shutil.rmtree(d, ignore_errors=True)
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--mode", default="produce")
    ap.add_argument("--root", default="tmpfs")
    ap.add_argument("--n", type=int, default=20000)
    ap.add_argument("--repeats", type=int, default=3)
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--label", default="")
    a = ap.parse_args()
    env = dict(e.split("=", 1) for e in a.env)
    for r in range(a.repeats):
        out = {"label": a.label, "mode": a.mode, "root": a.root, "n": a.n, "env": env}
        base = one(a.bin, env, a.mode, a.root, 64, 0, False)
        full = one(a.bin, env, a.mode, a.root, a.n, 0, False)
        out["user_us_per_req"] = (full["utime"] - base["utime"]) * 1e6 / TICK / a.n
        out["sys_us_per_req"] = (full["stime"] - base["stime"]) * 1e6 / TICK / a.n
        out["cpu_us_per_req_schedstat"] = (full["cpu_ns"] - base["cpu_ns"]) / 1e3 / a.n
        out["errors"] = full["lg"].get("errors")
        sb = one(a.bin, env, a.mode, a.root, 64, 0, True)
        sf = one(a.bin, env, a.mode, a.root, a.n, 0, True)
        sc = {}
        for k in sf:
            if k == "lg":
                continue
            v = (sf[k] - sb.get(k, 0)) / a.n
            if abs(v) > 0.005:
                sc[k] = round(v, 3)
        out["syscalls_per_req"] = sc
        out["syscalls_total"] = round(sum(sc.values()), 3)
        print(json.dumps(out), flush=True)


main()
