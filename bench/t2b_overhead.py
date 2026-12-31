#!/usr/bin/env python3
"""Lane 198 T2b: instructions:u per request, release vs profile build (PROFILING.md section 11, P2), standard library only.
  t2b_overhead.py [--broker broker/broker.cm] [--rounds 10] [--n 2000] [--modes produce,fetch] [--out JSON]
                  [--compiler prototype/target/release/caiman-proto] [--keep scratch/t2b]
  t2b_overhead.py --smoke                      (rounds 1, n 200)
Builds the broker twice from the same compiler: release (--emit-c + tools/cflags.py flags) and profile (--emit-c --profile
+ the same flags + -g -fno-omit-frame-pointer -Wno-unused-*), both dynamically linked, sampler off at run time. One
measurement starts the broker (as bench/callgrind_run.py does), waits up to 60 s for READY, attaches perf stat
instructions:u to it, runs loadgen2 with the callgrind_run.py arguments, stops the broker and divides the instructions by
the completed count. Rounds alternate the order (release first on even rounds). Statistic: median of the per-pair ratios.
Build outputs and the raw numbers stay in --keep; run directories under scratch/ are removed."""
import argparse, datetime, hashlib, json, os, select, shutil, signal, statistics, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # the one definition of the default C flags (tools/cflags.py)
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)


def sh(*cmd):
    return subprocess.run(cmd, capture_output=True, text=True, cwd=REPO).stdout.strip()


def loadgen():
    """bench/loadgen2; calls require_loadgen before any build or fallback so missing loadgen2 exits with one line."""
    local = os.path.join(HERE, "loadgen2"); exe = os.path.join(local, "target/release/loadgen2")
    require_loadgen(exe)
    return exe, "bench/loadgen2"


def lg_args(mode, n):  # the same arguments as bench/callgrind_run.py one()
    if mode == "produce":
        return ["--conns", "64", "--pipeline", "1", "--requests", str(n), "--warmup", "64", "--records", "100", "--size", "100"]
    return ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--conns", "64", "--pipeline", "1",
            "--requests", str(n), "--warmup", "64", "--seed", "1"]


def wait_ready(p, timeout=60):
    """Blocks on the broker's stdout pipe until READY (select with the remaining time; no sleep loop)."""
    end, seen = time.time() + timeout, b""
    while b"READY" not in seen:
        left = end - time.time()
        if left <= 0 or not select.select([p.stdout], [], [], left)[0]:
            raise RuntimeError("no READY from the broker within %d s" % timeout)
        chunk = os.read(p.stdout.fileno(), 4096)
        if not chunk:
            raise RuntimeError("broker exited before READY")
        seen += chunk


def one(exe, mode, n, lg, scratch):
    """One measurement. Returns (instructions:u of the broker process, completed requests). perf stat wraps the broker
    (PROFILING.md 11.2: start-up and shut-down are counted for both builds alike)."""
    require_loadgen(lg)
    d = tempfile.mkdtemp(prefix="t2b", dir=scratch)
    port = 20000 + (os.getpid() * 13 + int(time.time() * 1000)) % 12000  # below the ephemeral range (32768): a port that a
    # loadgen client socket still holds makes the broker's bind fail, exit 2 before READY (lane 198b)
    env = dict(os.environ, CAIMAN_TRACE="off"); env.pop("CAIMAN_PROF", None)
    perf_csv, p, b = os.path.join(d, "perf.csv"), None, None
    try:
        p = subprocess.Popen(["perf", "stat", "-e", "instructions:u", "-x,", "-o", perf_csv, "--"] + broker_argv(exe, os.path.join(d, "seg"), port),
                             stdout=subprocess.PIPE, stderr=open(os.path.join(d, "err"), "w"), env=env)
        wait_ready(p)
        b = int(open("/proc/%d/task/%d/children" % (p.pid, p.pid)).read().split()[0])  # the broker under perf
        r = subprocess.run([lg, "--port", str(port)] + lg_args(mode, n), capture_output=True, text=True, timeout=1800)
        if r.returncode != 0:
            raise RuntimeError("loadgen2 exit %d: %s" % (r.returncode, r.stderr.strip()[-300:]))
        done = n
        for line in reversed(r.stdout.splitlines()):
            if line.startswith("{"):
                done = json.loads(line).get("ok", n); break
        os.kill(b, signal.SIGTERM)
        try:
            p.wait(timeout=120)
        except subprocess.TimeoutExpired:
            p.send_signal(signal.SIGINT); p.wait(timeout=60)
        fields = open(perf_csv).read().strip().splitlines()[-1].split(",")
        if fields[2] != "instructions:u" or not fields[0].strip().isdigit():
            raise RuntimeError("perf did not count instructions:u: " + ",".join(fields))
        return int(fields[0]), done
    finally:
        if p is not None and p.poll() is None:  # failure path: nothing may be left running
            for pid in (b, p.pid):
                try:
                    os.kill(pid, signal.SIGKILL)
                except (TypeError, OSError):
                    pass
            p.wait()
        shutil.rmtree(d, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description="T2b: instructions:u per request, release vs profile broker (P2).")
    ap.add_argument("--broker", default="broker/broker.cm"); ap.add_argument("--rounds", type=int, default=10)
    ap.add_argument("--n", type=int, default=2000); ap.add_argument("--modes", default="produce,fetch")
    ap.add_argument("--out", default=""); ap.add_argument("--compiler", default="prototype/target/release/caiman-proto")
    ap.add_argument("--keep", default="scratch/t2b"); ap.add_argument("--smoke", action="store_true")
    a = ap.parse_args()
    if a.smoke:
        a.rounds, a.n = 1, 200
    ab = lambda p: os.path.abspath(os.path.join(REPO, p))
    cm, comp, keep, scratch = ab(a.broker), ab(a.compiler), ab(a.keep), ab("scratch")
    modes = a.modes.split(",")
    if any(m not in ("produce", "fetch") for m in modes):
        raise SystemExit("--modes takes produce and/or fetch")
    if not os.path.exists(comp):
        raise SystemExit("compiler not built: " + comp + " (run cargo build --release in prototype/)")
    lg, lg_from = loadgen()
    os.makedirs(keep, exist_ok=True); os.makedirs(scratch, exist_ok=True)
    exes, prov = {}, {}
    for tag, prof in (("rel", False), ("prof", True)):
        c, exe = os.path.join(keep, tag + ".c"), os.path.join(keep, tag)
        emit = [comp, "--emit-c"] + (["--profile"] if prof else []) + [cm, "-o", c]
        e = subprocess.run(emit, capture_output=True, text=True)
        if e.returncode:
            raise SystemExit("emit failed (%s): %s" % (tag, e.stderr.strip()))
        flags = cflags.split() + (["-g", "-fno-omit-frame-pointer", "-Wno-unused-function", "-Wno-unused-variable"] if prof else [])
        g = subprocess.run(["gcc"] + flags + ["-o", exe, c, "-lm"], capture_output=True, text=True)
        if g.returncode:
            raise SystemExit("gcc failed (%s): %s" % (tag, g.stderr.strip()[-500:]))
        exes[tag] = exe
        prov[tag + "_c_sha256"] = hashlib.sha256(open(c, "rb").read()).hexdigest()[:12]
        prov[tag + "_flags"] = " ".join(flags)
    prov.update(broker_sha256=hashlib.sha256(open(cm, "rb").read()).hexdigest()[:12], compiler=comp,
                compiler_commit=sh("git", "rev-parse", "--short", "HEAD"), dirty=bool(sh("git", "status", "--porcelain")),
                gcc=subprocess.run(["gcc", "--version"], capture_output=True, text=True).stdout.splitlines()[0],
                host=os.uname().nodename + " " + (sh("sh", "-c", "lscpu | sed -n 's/^Model name: *//p'") or "?"),
                perf=sh("perf", "--version"), loadgen=lg_from, date=datetime.datetime.now().isoformat(timespec="seconds"))
    print(json.dumps(prov))
    res = {"schema": "caiman-t2b/1", "method": "PROFILING.md section 11, P2", "n": a.n, "rounds": a.rounds, "provenance": prov, "modes": {}}
    for mode in modes:
        print("\n%s  (n=%d, %d rounds)" % (mode, a.n, a.rounds))
        print("%5s %-14s %14s %14s %9s" % ("round", "order", "release i/req", "profile i/req", "ratio %"))
        rows = []
        for r in range(a.rounds):
            order = ["rel", "prof"] if r % 2 == 0 else ["prof", "rel"]
            got = {t: one(exes[t], mode, a.n, lg, scratch) for t in order}
            per = {t: got[t][0] / got[t][1] for t in got}
            ratio = (per["prof"] / per["rel"] - 1) * 100
            rows.append({"round": r, "order": "release,profile" if order[0] == "rel" else "profile,release",
                         "release": {"instructions": got["rel"][0], "completed": got["rel"][1], "per_req": per["rel"]},
                         "profile": {"instructions": got["prof"][0], "completed": got["prof"][1], "per_req": per["prof"]},
                         "ratio_pct": ratio})
            print("%5d %-14s %14.1f %14.1f %+9.2f" % (r, rows[-1]["order"], per["rel"], per["prof"], ratio))
        med = statistics.median(x["ratio_pct"] for x in rows)
        verdict = "PASS" if med < 2.0 else "MISS"
        print("median ratio %+.2f %%  (below +2.0: %s)" % (med, verdict))
        res["modes"][mode] = {"pairs": rows, "median_ratio_pct": med, "verdict": verdict}
    if a.out:
        with open(ab(a.out), "w") as f:
            json.dump(res, f, indent=1)
        print("wrote", ab(a.out))


if __name__ == "__main__":
    main()
