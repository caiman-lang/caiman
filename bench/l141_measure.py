#!/usr/bin/env python3
"""Lane 141 measurement: paired instructions:u per Produce (or Fetch), allocations per Produce, syscalls per Produce.

Arms are broker binaries (broker/build.sh output copies). Per rep, each arm runs twice in an interleaved order:
once with 0 requests (start-up and shutdown) and once with N requests of one kind on one connection, under
`perf stat -e instructions:u`. The per-request cost of a rep is (I(N) - I(0)) / N. The arms are paired by rep; the
report gives the mean difference B - A with a 95 percent t interval over the reps.

Usage:
  python3 bench/l141_measure.py icount --a A_BIN --b B_BIN [--n 2000] [--reps 7] [--kind produce|fetch] [--size 1]
  python3 bench/l141_measure.py stats  --a A_BIN --b B_BIN [--n 1000]     (CAIMAN_STATS allocs per request)
  python3 bench/l141_measure.py strace --a A_BIN [--n 1000]               (syscalls per request, strace -c -f)
"""
import argparse, json, os, re, shutil, signal, statistics, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(REPO, "kafka-subset", "tests"))
import client as C  # noqa: E402

WRAP = os.path.join(REPO, "broker", "caiman-broker")
T95 = {1: 12.706, 2: 4.303, 3: 3.182, 4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365, 8: 2.306, 9: 2.262, 10: 2.228,
       11: 2.201, 12: 2.179, 13: 2.160, 14: 2.145, 15: 2.131}


def workload(port, n, kind, size):
    c = C.Conn(port)
    vals = [b"v" * 20 for _ in range(size)]
    batch = C.make_batch(vals, 0)
    for i in range(n):
        err, base = c.produce(batch)
        assert err == 0
        if kind == "fetch":
            err, hw, data = c.fetch(base)
            assert err == 0 and data
    c.close()


def run_broker(binary, n, kind, size, wrap_cmd, env_extra=None):
    """Starts the broker under wrap_cmd (a list), runs the workload, SIGTERMs the broker. Returns (dir, proc)."""
    d = tempfile.mkdtemp(prefix="l141.", dir="/dev/shm")
    port = C.free_port()
    env = dict(os.environ); env["CAIMAN_BROKER_BIN"] = binary; env["LC_ALL"] = "C"
    env.update(env_extra or {})
    cmd = wrap_cmd(d) + [WRAP, "--data-dir", os.path.join(d, "data"), "--port", str(port), "--policy", "none"]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE if env_extra else subprocess.DEVNULL, env=env)
    line = p.stdout.readline().decode().strip()
    if not line.startswith("READY"):
        raise RuntimeError("not ready: %r" % line)
    if n:
        workload(port, n, kind, size)
    return d, p


def broker_pid(p, wrapped):
    if not wrapped:
        return p.pid
    kids = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split()
    if len(kids) != 1:
        raise RuntimeError("expected one broker child, found %r" % kids)
    return int(kids[0])


def icount_run(binary, n, kind, size):
    stat_of = lambda d: ["perf", "stat", "-x,", "-e", "instructions:u", "-o", os.path.join(d, "perf.txt"), "--"]
    d, p = run_broker(binary, n, kind, size, stat_of)
    try:
        os.kill(broker_pid(p, True), signal.SIGTERM)
        p.wait(timeout=60)
    finally:
        if p.poll() is None:
            p.kill(); p.wait()
    count = None
    for ln in open(os.path.join(d, "perf.txt")):
        parts = ln.strip().split(",")
        if len(parts) >= 3 and parts[2].startswith("instructions") and not parts[0].startswith("<"):
            count = int(parts[0])
    shutil.rmtree(d, ignore_errors=True)
    if count is None:
        raise RuntimeError("no instruction count")
    return count


def interval(diffs):
    m = statistics.mean(diffs)
    if len(diffs) < 2:
        return m, 0.0
    se = statistics.stdev(diffs) / (len(diffs) ** 0.5)
    return m, T95.get(len(diffs) - 1, 1.96) * se


def cmd_icount(a):
    per = {"A": [], "B": []}
    for r in range(a.reps):
        order = [("A", a.a), ("B", a.b)] if r % 2 == 0 else [("B", a.b), ("A", a.a)]
        got = {}
        for tag, b in order:
            i0 = icount_run(b, 0, a.kind, a.size)
            i1 = icount_run(b, a.n, a.kind, a.size)
            got[tag] = (i1 - i0) / a.n
        for t in got:
            per[t].append(got[t])
        print("rep %d: A %.1f B %.1f" % (r + 1, got["A"], got["B"]), file=sys.stderr, flush=True)
    diffs = [b - x for x, b in zip(per["A"], per["B"])]
    m, h = interval(diffs)
    out = {"kind": a.kind, "size": a.size, "n": a.n, "reps": a.reps, "A": a.a, "B": a.b, "per_A": per["A"], "per_B": per["B"],
           "mean_A": statistics.mean(per["A"]), "mean_B": statistics.mean(per["B"]), "mean_diff_B_minus_A": m, "ci95_half": h,
           "ci_excludes_zero": abs(m) > h}
    print(json.dumps(out, indent=1))
    if a.out:
        json.dump(out, open(a.out, "w"), indent=1)


def cmd_stats(a):
    for tag, b in (("A", a.a), ("B", a.b)):
        res = []
        for n in (0, a.n):
            d, p = run_broker(b, n, "produce", 1, lambda d: [], {"CAIMAN_STATS": "1"})
            p.send_signal(signal.SIGTERM)
            err = p.stderr.read().decode(); p.wait(timeout=60)
            shutil.rmtree(d, ignore_errors=True)
            res.append(err.strip().splitlines()[-1] if err.strip() else "")
        print(tag, "n=0:", res[0]); print(tag, "n=%d:" % a.n, res[1])
        m = [int(re.search(r"allocs[= ](\d+)", s).group(1)) if re.search(r"allocs[= ](\d+)", s) else None for s in res]
        if None not in m:
            print(tag, "allocs per Produce: %.3f" % ((m[1] - m[0]) / a.n))


def cmd_strace(a):
    res = []
    for n in (0, a.n):
        d, p = run_broker(a.a, n, "produce", 1, lambda d: ["strace", "-c", "-f", "-o", os.path.join(d, "st.txt")])
        os.kill(broker_pid(p, True), signal.SIGTERM)
        p.wait(timeout=120)
        txt = open(os.path.join(d, "st.txt")).read()
        shutil.rmtree(d, ignore_errors=True)
        tot = re.findall(r"^\s*[\d.]+\s+[\d.]+\s+\d+\s+(\d+)\s+(?:\d+\s+)?(\w+)\s*$", txt, re.M)
        res.append({name: int(c) for c, name in tot})
        print("n=%d" % n, res[-1])
    keys = (set(res[0]) | set(res[1])) - {'total'}
    per = {k: (res[1].get(k, 0) - res[0].get(k, 0)) / a.n for k in keys}
    print("per Produce:", {k: round(v, 3) for k, v in sorted(per.items()) if abs(v) > 0.001})
    print("syscalls per Produce: %.3f" % sum(per.values()))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("mode", choices=["icount", "stats", "strace"])
    ap.add_argument("--a", required=True); ap.add_argument("--b")
    ap.add_argument("--n", type=int, default=2000); ap.add_argument("--reps", type=int, default=7)
    ap.add_argument("--kind", default="produce"); ap.add_argument("--size", type=int, default=1)
    ap.add_argument("--out")
    a = ap.parse_args()
    {"icount": cmd_icount, "stats": cmd_stats, "strace": cmd_strace}[a.mode](a)


if __name__ == "__main__":
    main()
