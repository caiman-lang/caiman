#!/usr/bin/env python3
"""Lane 198 T3b (docs/spec/PROFILING.md section 11, P3): sampler CPU profile vs perf task-clock:u on Produce, plus the
sampler's syscall-wrapper share vs the system-time share (getrusage). Standard library only.

  t3b_compare.py run --binary BIN --out DIR [--runs 3] [--min-samples 1500] [--chunk 100000]
  t3b_compare.py compare DIR --binary BIN [--json OUT]

BIN is a static profile build of the broker (caller builds it). `run` starts BIN with CAIMAN_PROF=cpu at 100 Hz, attaches
`perf record -e task-clock:u -F 1000`, drives loadgen2 Produce chunks until the broker's CPU reaches min_samples/100*1.15 s,
then SIGTERMs it and takes its rusage from wait4. `compare` reads DIR and prints the P3 (a) and (b) verdicts.
Names are ELF symbols from `nm -n -S --defined-only BIN` on both sides. [unknown] (pc 0 or outside a symbol) is counted in
the sample totals but is not ranked; shares on both sides are over resolved, non-wrapper samples."""
import argparse, bisect, datetime, glob, json, os, re, shutil, signal, statistics, subprocess, sys, tempfile, threading, time
from collections import Counter
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)

REPO = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=True,
                      cwd=os.path.dirname(os.path.abspath(__file__))).stdout.strip()
SCRATCH = os.path.join(REPO, "scratch")
LOADGEN = os.path.join(REPO, "bench/loadgen2/target/release/loadgen2")
MIN_CPU_SAMPLES = 1500  # P3: at least 1500 CPU samples per run; below that the run is INVALID
TOP_N, MIN_COMMON, MAX_GAP = 10, 7, 5.0

# PROFILING.md 11.1: the C library entries that the runtime's syscall wrappers call, plus glibc's internal entries.
WRAPPER_LIBC = ("mmap munmap signal sigaction setitimer _exit open close fcntl write pread fdatasync fstat ftruncate rename "
                "read send sendfile socket setsockopt bind listen accept accept4 connect getsockopt epoll_create1 epoll_ctl "
                "epoll_wait poll syscall ioctl").split()
WRAPPER_NAMES = {"__syscall_cancel_arch", "__syscall_cancel", "__internal_syscall_cancel"}  # PROFILING.md 11.1
WRAPPER_RE = re.compile(r"^(__GI_)?(__libc_|__)?(%s)(64)?(_nocancel)?$" % "|".join(map(re.escape, WRAPPER_LIBC)))
PERF_RE = re.compile(r"^\s*(\d+(?:\.\d+)?)%\s+\[[.k]\]\s+(\S.*?)\s*$")


def is_wrapper(name):
    return name in WRAPPER_NAMES or bool(WRAPPER_RE.match(name))


class Symbols:
    """ELF text symbols by address (nm -n -S). A pc is named by the symbol that contains it; None when none does."""

    def __init__(self, binary):
        out = subprocess.run(["nm", "-n", "-S", "--defined-only", binary], capture_output=True, text=True, check=True).stdout
        rows, self.anchor = [], None
        for line in out.splitlines():
            p = line.split()
            if len(p) == 4:
                addr, size, typ, name = int(p[0], 16), int(p[1], 16), p[2], p[3]
            elif len(p) == 3:
                addr, size, typ, name = int(p[0], 16), 0, p[1], p[2]
            else:
                continue
            if name == "rt_prof_anchor":
                self.anchor = addr
            if typ in "tTwWiI":
                rows.append((addr, 0 if typ.isupper() else 1, size, name))
        rows.sort(key=lambda r: (r[0], r[1]))  # global names first at equal addresses; nm order otherwise
        self.addrs, self.sizes, self.names, seen = [], [], [], set()
        for addr, _, size, name in rows:
            if addr not in seen:
                seen.add(addr); self.addrs.append(addr); self.sizes.append(size); self.names.append(name)

    def name(self, addr):
        i = bisect.bisect_right(self.addrs, addr) - 1
        if i < 0 or (self.sizes[i] and addr >= self.addrs[i] + self.sizes[i]):
            return None
        return self.names[i]


def cpu_seconds(pid, tck):
    f = open("/proc/%d/stat" % pid).read().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) / tck  # utime + stime, fields 14 and 15 of /proc/PID/stat


def parse_summary(stdout):
    for line in reversed(stdout.splitlines()):
        if line.startswith("{"):
            d = json.loads(line)
            return d.get("ok"), d.get("errors")
    return None, None


def sampler_counts(raw, syms):
    """Per leaf name: sample count (cpu entries; pc[0] is the leaf). Returns (Counter, total samples)."""
    base = 0
    if syms.anchor is not None and raw.get("binary", {}).get("anchor"):
        base = int(raw["binary"]["anchor"], 16) - syms.anchor  # PIE bias, as tools/prof.py resolve_raw
    counts, total = Counter(), 0
    for smp in raw.get("cpu", []):
        total += smp["n"]
        pc = smp.get("pc") or []
        name = syms.name(int(pc[0], 16) - base) if pc and int(pc[0], 16) else None
        counts[name or "[unknown]"] += smp["n"]
    return counts, total


def cmd_run(a):
    binary, out = os.path.abspath(a.binary), os.path.abspath(a.out)
    if not os.path.isfile(binary) or not os.access(binary, os.X_OK):
        raise SystemExit("not an executable: " + binary)
    require_loadgen(LOADGEN)
    os.makedirs(out, exist_ok=True); os.makedirs(SCRATCH, exist_ok=True)
    tck = os.sysconf("SC_CLK_TCK")
    for i in range(1, a.runs + 1):
        print("run %d/%d" % (i, a.runs), flush=True)
        run_one(i, binary, out, a, tck)


def run_one(i, binary, out, a, tck):
    d = tempfile.mkdtemp(prefix="t3b_run%d_" % i, dir=SCRATCH)
    seg, raw_path = os.path.join(d, "seg"), os.path.join(out, "run%d.prof.raw.json" % i)
    data, txt = os.path.join(out, "run%d.perf.data" % i), os.path.join(out, "run%d.perf.txt" % i)
    port = 20000 + (os.getpid() * 13 + int(time.time() * 1000) + i) % 12000  # below the ephemeral range (lane 198b)
    env = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_PROF="cpu", CAIMAN_PROF_HZ="100", CAIMAN_PROF_OUT=raw_path)
    prof = perf = None
    try:
        with open(os.path.join(out, "run%d.broker.err" % i), "w") as err:
            prof = subprocess.Popen(broker_argv(binary, seg, port), stdout=subprocess.PIPE, stderr=err,
                                    env=env, text=True)
            timer = threading.Timer(60, prof.kill); timer.start()  # 60 s to READY, then the broker is killed
            try:
                while True:
                    line = prof.stdout.readline()
                    if not line:
                        raise RuntimeError("broker exited or was killed before READY")
                    if "READY" in line:
                        break
            finally:
                timer.cancel()
            with open(os.path.join(out, "run%d.perf.err" % i), "w") as perr:
                perf = subprocess.Popen(["perf", "record", "-e", "task-clock:u", "-F", "1000", "-p", str(prof.pid),
                                         "-o", data], stdout=subprocess.DEVNULL, stderr=perr)
            time.sleep(1.0)  # the one fixed wait: perf is attached before the load starts
            t0 = datetime.datetime.now().isoformat(timespec="seconds")
            target, chunks, reqs = a.min_samples / 100 * 1.15, 0, 0
            while cpu_seconds(prof.pid, tck) < target:
                if prof.poll() is not None:
                    raise RuntimeError("broker exited during the load")
                r = subprocess.run([LOADGEN, "--port", str(port), "--conns", "64", "--pipeline", "1", "--requests",
                                    str(a.chunk), "--warmup", "64", "--records", "100", "--size", "100"],
                                   capture_output=True, text=True, timeout=1800)
                ok, errors = parse_summary(r.stdout)
                if r.returncode != 0 or errors != 0 or ok is None:
                    raise RuntimeError("loadgen2 failed: exit %d errors %s: %s" % (r.returncode, errors, r.stderr[-300:]))
                chunks += 1; reqs += ok
                if os.path.exists(seg):
                    os.truncate(seg, 0)  # bounded disk use; out of band, no load is running
            cpu_end = cpu_seconds(prof.pid, tck)
            prof.send_signal(signal.SIGTERM)
            _, status, ru = os.wait4(prof.pid, 0)
            prof.returncode = os.waitstatus_to_exitcode(status)
            t1 = datetime.datetime.now().isoformat(timespec="seconds")
            try:
                perf.wait(timeout=120)  # perf ends when its target exits
            except subprocess.TimeoutExpired:
                perf.send_signal(signal.SIGINT); perf.wait(timeout=60)
        rep = subprocess.run(["perf", "report", "-i", data, "--stdio", "--sort", "sym", "--no-children", "-F",
                              "overhead,sym"], capture_output=True, text=True)
        if rep.returncode:
            raise RuntimeError("perf report failed: " + rep.stderr[-300:])
        open(txt, "w").write(rep.stdout)
        scr = subprocess.run(["perf", "script", "-i", data, "-F", "ip"], capture_output=True, text=True)
        perf_samples = len(scr.stdout.splitlines())
        raw = json.load(open(raw_path))
        cpu_samples = sum(s["n"] for s in raw.get("cpu", []))
        meta = {"run": i, "binary": binary, "port": port, "min_samples": a.min_samples, "chunk": a.chunk,
                "requests": reqs, "chunks": chunks, "cpu_target_s": target, "broker_cpu_s_at_stop": cpu_end,
                "rusage_user_s": ru.ru_utime, "rusage_sys_s": ru.ru_stime, "cpu_samples": cpu_samples,
                "perf_samples": perf_samples, "started": t0, "stopped": t1}
        json.dump(meta, open(os.path.join(out, "run%d.meta.json" % i), "w"), indent=1)
        print("  requests %d chunks %d cpu samples %d perf samples %d user %.2f s sys %.2f s" % (
            reqs, chunks, cpu_samples, perf_samples, ru.ru_utime, ru.ru_stime), flush=True)
    finally:
        for p in (prof, perf):
            if p is not None and p.poll() is None:
                p.kill(); p.wait()
        shutil.rmtree(d, ignore_errors=True)


def perf_shares(path):
    raw = {}
    for line in open(path):
        m = PERF_RE.match(line)
        if m:
            raw[m.group(2)] = raw.get(m.group(2), 0.0) + float(m.group(1))
    res = {k: v for k, v in raw.items() if not k.startswith("0x")}
    tot = sum(res.values()) or 1.0
    return {k: v / tot for k, v in res.items()}


def top_by_median(runs, key):
    names = set().union(*(r[key] for r in runs))
    med = {n: statistics.median(r[key].get(n, 0.0) for r in runs) for n in names}
    ranked = sorted(((n, m) for n, m in med.items() if n != "[unknown]"), key=lambda kv: (-kv[1], kv[0]))
    return med, ranked[:TOP_N]


def cmd_compare(a):
    binary = os.path.abspath(a.binary)
    syms = Symbols(binary)
    runs = []
    for mpath in sorted(glob.glob(os.path.join(os.path.abspath(a.dir), "run*.meta.json"))):
        meta = json.load(open(mpath)); i = meta["run"]
        base = os.path.join(os.path.abspath(a.dir), "run%d" % i)
        counts, total = sampler_counts(json.load(open(base + ".prof.raw.json")), syms)
        wrap = sum(v for k, v in counts.items() if is_wrapper(k))
        resolved = {k: v for k, v in counts.items() if k != "[unknown]" and not is_wrapper(k)}
        denom = sum(resolved.values()) or 1
        u, s = meta["rusage_user_s"], meta["rusage_sys_s"]
        wshare, sshare = wrap / total, s / (u + s)
        runs.append({"run": i, "valid": total >= MIN_CPU_SAMPLES, "cpu_samples": total, "perf_samples": meta["perf_samples"],
                     "requests": meta["requests"], "chunks": meta["chunks"], "rusage_user_s": u, "rusage_sys_s": s,
                     "unknown_share": counts.get("[unknown]", 0) / total,
                     "wrapper_share": wshare, "sys_share": sshare, "gap_b_pp": abs(wshare - sshare) * 100,
                     "sampler": {k: v / denom for k, v in resolved.items()},
                     "perf": perf_shares(base + ".perf.txt")})
    if not runs:
        raise SystemExit("no run*.meta.json in " + a.dir)
    smed, stop = top_by_median(runs, "sampler")
    pmed, ptop = top_by_median(runs, "perf")
    common = [n for n, _ in stop if n in {p for p, _ in ptop}]
    rows = [(n, 100 * smed[n], 100 * pmed.get(n, 0.0), 100 * (smed[n] - pmed.get(n, 0.0))) for n in common]
    max_gap = max((abs(r[3]) for r in rows), default=0.0)
    a_pass = len(common) >= MIN_COMMON and max_gap <= MAX_GAP
    b_gaps = [r["gap_b_pp"] for r in runs]
    b_pass = all(g <= MAX_GAP for g in b_gaps)
    invalid = [r["run"] for r in runs if not r["valid"]]
    overall = "INVALID (runs below %d CPU samples: %s)" % (MIN_CPU_SAMPLES, invalid) if invalid else \
        ("PASS" if a_pass and b_pass else "MISS")
    print("%-4s %-5s %10s %10s %9s %9s %9s %8s %8s %8s" % ("run", "valid", "cpu smp", "perf smp", "requests", "user s",
                                                         "sys s", "wrap %", "sys %", "gap pp"))
    for r in runs:
        print("%-4d %-5s %10d %10d %9d %9.2f %9.2f %8.2f %8.2f %8.2f" % (
            r["run"], "yes" if r["valid"] else "INVALID", r["cpu_samples"], r["perf_samples"], r["requests"],
            r["rusage_user_s"], r["rusage_sys_s"], 100 * r["wrapper_share"], 100 * r["sys_share"], r["gap_b_pp"]))
    print("\n(a) top %d by median self share (wrapper leaves removed from the sampler, shares renormalised)" % TOP_N)
    print("%-32s %10s %10s %10s %s" % ("symbol", "sampler %", "perf %", "gap pp", "common"))
    for n, s, p, g in rows:
        print("%-32s %10.2f %10.2f %+10.2f yes" % (n, s, p, g))
    print("sampler top %d: %s" % (TOP_N, [n for n, _ in stop]))
    print("perf top %d:    %s" % (TOP_N, [n for n, _ in ptop]))
    print("(a) common %d of %d (need >= %d), max |gap| %.2f pp (need <= %.1f): %s" % (
        len(common), TOP_N, MIN_COMMON, max_gap, MAX_GAP, "PASS" if a_pass else "MISS"))
    print("(b) per-run |wrapper share - sys share|: %s pp; median %.2f; need every run <= %.1f: %s" % (
        ["%.2f" % g for g in b_gaps], statistics.median(b_gaps), MAX_GAP, "PASS" if b_pass else "MISS"))
    print("overall: %s" % overall)
    if a.json:
        res = {"schema": "caiman-t3b/1", "method": "PROFILING.md section 11, P3", "binary": binary,
               "min_cpu_samples": MIN_CPU_SAMPLES, "runs": runs,
               "a": {"top_sampler": stop, "top_perf": ptop, "common": common,
                     "rows": [{"symbol": n, "sampler_pct": s, "perf_pct": p, "gap_pp": g} for n, s, p, g in rows],
                     "max_abs_gap_pp": max_gap, "pass": a_pass},
               "b": {"gaps_pp": b_gaps, "median_gap_pp": statistics.median(b_gaps), "pass": b_pass},
               "overall": overall}
        json.dump(res, open(os.path.abspath(a.json), "w"), indent=1)
        print("wrote", os.path.abspath(a.json))


def main():
    ap = argparse.ArgumentParser(description="Lane 198 T3b: sampler vs perf and wrapper vs sys share (P3).")
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--binary", required=True); r.add_argument("--out", required=True)
    r.add_argument("--runs", type=int, default=3); r.add_argument("--min-samples", type=int, default=1500)
    r.add_argument("--chunk", type=int, default=100000)
    c = sub.add_parser("compare")
    c.add_argument("dir"); c.add_argument("--binary", required=True); c.add_argument("--json", default="")
    a = ap.parse_args()
    (cmd_run if a.cmd == "run" else cmd_compare)(a)


if __name__ == "__main__":
    main()
