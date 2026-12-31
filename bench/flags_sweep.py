#!/usr/bin/env python3
"""Lane 033: gcc flag rows x (K1..K4, Produce, Fetch, .text size, gcc time, checksums), standard library only.

  flags_sweep.py kernels|broker|gcctime|wall|loops [--repeats 3] [--rows r0,r1,...] --out scratch/l033/<name>.json

Rows are flag sets for the C the compiler emits (the emitted C does not depend on the flags, so each program is
emitted once). Instruction counts are callgrind `Collected` lines at the small scale of run_kernels.py (deterministic on
a loaded host); the broker rows use bench/callgrind_run.py (per request, Produce 100 records and Fetch). Wall clock is
`perf stat` cycles:u and is indicative only. Every output carries provenance (DECISIONS 73.1)."""
import argparse, datetime, json, os, re, subprocess, sys, tempfile, resource, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools")); sys.path.insert(0, os.path.join(HERE, "kernels"))
PROTO = os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
SCR = os.path.join(REPO, "scratch", "l033")
SMALL = {"k1": 100_000, "k2": 10_000, "k3": 10_000, "k4": 65_536}
FULL = {"k1": 10_000_000, "k2": 1_000_000, "k3": 500_000, "k4": 2_097_152}  # K4 at half of run_kernels full: a 2^28-byte file exceeds the arena budget of kernel_a by the 16-byte header
# row name -> flags. r0 is the baseline every delta is against; "pl" rows add one neighbour to the peel base.
ROWS = {
    "O2": "-O2",
    "peel": "-O2 -fpeel-loops",
    "unroll": "-O2 -funroll-loops",
    "peel_unroll": "-O2 -fpeel-loops -funroll-loops",
    "peel_nosi": "-O2 -fpeel-loops -fno-semantic-interposition",
    "peel_noplt": "-O2 -fpeel-loops -fno-plt",
    "peel_fp": "-O2 -fpeel-loops -fno-omit-frame-pointer",
    "peel_native": "-O2 -fpeel-loops -march=native",   # labelled non-portable, never a default
    "O3": "-O3",                                        # reference only
}
PROGS = {"K1": ("k1/kernel.cm", "k1"), "K2": ("k2/kernel.cm", "k2"), "K3": ("k3/kernel.cm", "k3"),
         "K4a": ("k4/kernel_a.cm", "k4"), "K4b": ("k4/kernel_b.cm", "k4"), "K4c": ("k4/kernel_c.cm", "k4")}

def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-800:]))
    return r

def prov(extra=None):
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    host = os.uname().nodename + " " + subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip()
    p = {"compiler_commit": g("rev-parse", "--short", "HEAD"), "gcc": sh(["gcc", "-dumpfullversion"]).stdout.strip(), "host": host,
         "loadavg": os.getloadavg()[0], "date": datetime.date.today().isoformat(), "label": "C via gcc <row flags>"}
    p.update(extra or {}); return p

def ir(binpath, args):
    r = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=/dev/null", binpath] + args,
                       capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
    m = re.search(r"Collected : (\d+)", r.stderr)
    if not m:
        sys.exit("no Collected line for %s: %s" % (binpath, r.stderr[-500:]))
    return int(m.group(1))

def text_size(b):
    return int(sh(["size", b]).stdout.splitlines()[1].split()[0])

def prepare_kernels(sizes, tag):
    import run_kernels as rk
    d = os.path.join(SCR, "k_" + tag); os.makedirs(d, exist_ok=True)
    k4in = os.path.join(SCR, "k4_input_%s.bin" % tag)
    if not os.path.exists(k4in):
        rk.generate_k4_input(k4in, sizes["k4"])
    out = {}
    for name, (rel, key) in PROGS.items():
        cm = rk.make_caiman_copy(os.path.join(HERE, "kernels", rel), sizes[key], d, name + ".cm")
        c = os.path.join(d, name + ".c"); sh([PROTO, "--emit-c", cm, "-o", c])
        out[name] = (c, [k4in] if key == "k4" else [])
    return d, out

def kernels(a):
    d, progs = prepare_kernels(SMALL, "small")
    res = {}
    for row in a.rows:
        for name, (c, args) in progs.items():
            b = os.path.join(d, "%s_%s" % (name, row)); sh(["gcc"] + ROWS[row].split() + ["-o", b, c, "-lm"])
            irs = [ir(b, args) for _ in range(a.repeats)]
            chk = [l for l in subprocess.run([b] + args, capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off")).stdout.splitlines() if l.startswith("chk ")]
            res["%s/%s" % (name, row)] = {"ir": irs, "text": text_size(b), "chk": chk}
            print(name, row, irs, res["%s/%s" % (name, row)]["text"], flush=True)
    return res

def broker(a):
    cm = os.path.join(REPO, "broker", "broker.cm"); c = os.path.join(SCR, "broker.c"); os.makedirs(SCR, exist_ok=True)
    sh([PROTO, "--emit-c", cm, "-o", c])
    res = {}
    for row in a.rows:
        b = os.path.join(SCR, "broker_" + row); sh(["gcc"] + ROWS[row].split() + ["-o", b, c, "-lm"]); res["text/" + row] = text_size(b)
        for mode in ("produce", "fetch"):
            runs = []
            for _ in range(a.repeats):
                for attempt in range(3):
                    r = subprocess.run([sys.executable, os.path.join(HERE, "callgrind_run.py"), "--c", c, "--cm", cm, "--mode", mode, "--n", "2000",
                                        "--cflags", ROWS[row] + " -g"], capture_output=True, text=True, timeout=3000)
                    if r.returncode == 0: break
                else:
                    sys.exit("callgrind_run failed 3 times: " + r.stderr[-400:])
                runs.append(json.loads(r.stdout.strip().splitlines()[-1])["total"])
            res["%s/%s" % (mode, row)] = runs
            print(mode, row, runs, flush=True)
    return res

def cpu_of(cmd):
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, st, ru = os.wait4(p.pid, 0)
    if st != 0: sys.exit("failed: " + " ".join(cmd))
    return ru.ru_utime + ru.ru_stime

def gcctime(a):
    os.makedirs(SCR, exist_ok=True)
    gen = os.path.join(REPO, "prototype", "tools", "gen.py")
    big = os.path.join(SCR, "p100k.cm"); cbig = os.path.join(SCR, "p100k.c")
    if not os.path.exists(cbig):
        open(big, "w").write(sh([sys.executable, gen, "--lines", "100000", "--c-subset"]).stdout)
        sh([PROTO, "--emit-c", big, "-o", cbig])
    cm = os.path.join(REPO, "broker", "broker.cm"); c = os.path.join(SCR, "broker.c")
    sh([PROTO, "--emit-c", cm, "-o", c])
    res = {}
    for row in a.rows:
        for tag, src, reps in (("broker", c, a.repeats), ("p100k", cbig, a.big_repeats)):
            ts = [cpu_of(["gcc"] + ROWS[row].split() + ["-c", "-o", "/dev/null", src]) for _ in range(reps)]
            res["%s/%s" % (tag, row)] = ts; print(tag, row, ts, flush=True)
    return res

def wall(a):
    d, progs = prepare_kernels(FULL, "full")
    res = {}
    for name in a.progs.split(","):
        c, args = progs[name]
        bins = {}
        for row in a.rows:
            b = os.path.join(d, "%s_%s" % (name, row)); sh(["gcc"] + ROWS[row].split() + ["-o", b, c, "-lm"]); bins[row] = b
        for rnd in range(a.repeats):          # interleaved rounds: a loaded host hits every row alike
            for row, b in bins.items():
                r = subprocess.run(["perf", "stat", "-x,", "-e", "cycles:u,instructions:u", b] + args, capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
                v = {l.split(",")[2]: int(l.split(",")[0]) for l in r.stderr.splitlines() if l.count(",") >= 3 and l.split(",")[0].isdigit()}
                res.setdefault("%s/%s" % (name, row), []).append(v); print(name, row, v, flush=True)
    return res

def loops(a):
    d, progs = prepare_kernels(SMALL, "small")
    res = {}
    srcs = {n: progs[n][0] for n in ("K1", "K4a")}; srcs["broker"] = os.path.join(SCR, "broker.c")
    if not os.path.exists(srcs["broker"]):
        sh([PROTO, "--emit-c", os.path.join(REPO, "broker", "broker.cm"), "-o", srcs["broker"]])
    for n, c in srcs.items():
        for row in ("O2", "peel"):
            r = subprocess.run(["gcc"] + ROWS[row].split() + ["-fopt-info-loop-optimized", "-c", "-o", "/dev/null", c], capture_output=True, text=True)
            res["%s/%s" % (n, row)] = [l for l in r.stderr.splitlines() if "optimized:" in l]
            print(n, row, len(res["%s/%s" % (n, row)]), flush=True)
    return res

ap = argparse.ArgumentParser()
ap.add_argument("phase", choices=["kernels", "broker", "gcctime", "wall", "loops"])
ap.add_argument("--repeats", type=int, default=3); ap.add_argument("--big-repeats", type=int, default=3)
ap.add_argument("--rows", default=",".join(ROWS)); ap.add_argument("--progs", default="K1,K4a")
ap.add_argument("--out", required=True)
a = ap.parse_args(); a.rows = a.rows.split(",")
os.makedirs(SCR, exist_ok=True)
res = {"kernels": kernels, "broker": broker, "gcctime": gcctime, "wall": wall, "loops": loops}[a.phase](a)
json.dump({"provenance": prov({"phase": a.phase, "rows": {r: ROWS[r] for r in a.rows}}), "results": res}, open(a.out, "w"), indent=1)
