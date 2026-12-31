#!/usr/bin/env python3
"""K0 recursion kernels. Lane 063 (decision 103.60): fib, ack, deep as Caiman (new compiler and, with --base, a baseline
compiler binary) and C, Rust and Go twins. Lane 065 (`--lane065`, preregister docs/plans/RECURSION_V1_PREREGISTER.md):
adds tak, evenodd (mutual tail), sum_acc (self tail), deep 1 M and 100 M, and the notes-only ack (3, 9), each as Caiman in three builds (release = tools/cflags.py, debug = -O0, sanitizer = -O0 ASan+UBSan) and the
twins in the release build. Instructions:u come from `perf stat` (primary measure on the loaded laptop); the minimum
of 3 runs. Per-level instructions = (instructions - 6600) / levels (the fixed start cost, lane 063). Task-clock is the
median of 3 and indicative only.
Usage: python3 bench/kernels/run_k0.py [--base PATH_TO_BASELINE_caiman-proto] | --lane065 [--stack-mb N]
The results file keeps the lane 063 table and rewrites the "## lane 065" section (bench/kernels/results_k0.txt).
Builds go under scratch/k0 (git-ignored). Inputs are argv for every twin and for every Caiman program."""
import argparse, os, re, resource, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
PROTO = os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags
OUT = os.path.join(REPO, "scratch", "k0")
K0 = os.path.join(HERE, "k0")
RESULTS = os.path.join(HERE, "results_k0.txt")
FIXED = 6600  # fixed startup instructions (lane 063, stack switch at start)
KERN = {"fib": ("32", "7049155"), "ack": ("9", "11 M"), "deep": ("1000000", "1000000")}  # lane 063 table (unchanged)
PROFILES = {"release": None, "debug": ["-O0"], "sanitizer": ["-O0", "-fsanitize=address,undefined"]}
# lane 065 rows: (kernel, argv, levels for per-level, expected chk or None, twins?, label)
LANE65 = [
    ("fib", ["32"], None, 2178309, True, "fib 32"),
    ("tak", ["18", "12", "6"], None, 7, True, "tak 18 12 6"),
    ("evenodd", ["10000000"], 10000000, 1, True, "even/odd 10 M (B3)"),
    ("sum_acc", ["10000000"], 10000000, 50000005000000, True, "sum_acc 10 M (B4)"),
    ("deep", ["1000000"], 1000000, 500000500000, True, "deep 1 M (B5)"),
    ("deep", ["100000000"], None, None, False, "deep 100 M (B5, explicit error)"),
    ("ack", ["9"], None, 4093, True, "ack 3 9 (note)"),
]
TWIN_FLAGS = {"deep": ["-fno-optimize-sibling-calls"]}

def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-2000:]))
    return r

def unlimited_stack():
    resource.setrlimit(resource.RLIMIT_STACK, (resource.RLIM_INFINITY, resource.RLIM_INFINITY))

def perf(cmd, env=None, preexec=None):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u,task-clock"] + cmd, capture_output=True, text=True,
                       env=dict(env or os.environ, LC_ALL="C"), preexec_fn=preexec)
    ins = ms = None
    for l in r.stderr.splitlines():
        f = l.split(",")
        if len(f) > 3 and "instructions" in f[2]: ins = int(f[0])
        if len(f) > 3 and "task-clock" in f[2]: ms = float(f[0])
    chk = re.findall(r"chk 1 (\d+)", r.stdout)
    return ins, ms, (chk[0] if chk else "none"), r.returncode, r.stderr

def caiman(proto, k, stem, flags):
    src = os.path.join(K0, k + ".cm")
    c = os.path.join(OUT, stem + ".c"); b = os.path.join(OUT, stem)
    sh([proto, "--emit-c", src, "-o", c]); sh(["gcc"] + flags + ["-o", b, c, "-lm"])
    return b

def measure(name, cmd, env, preexec=None):
    vals = [perf(cmd, env, preexec) for _ in range(3)]
    ins = min(x[0] for x in vals); ms = sorted(x[1] for x in vals)[1]
    return ins, ms, vals[0][2], vals[0][3], vals[0][4]

def write_results(lines63=None, sections=None):
    """Keeps the lane 063 table (the text before the first "## " heading) and every "## " section, replacing the ones given."""
    old = open(RESULTS).read() if os.path.exists(RESULTS) else ""
    parts = re.split(r"(?m)^(?=## )", old)
    head, blocks = parts[0], {}
    for part in parts[1:]:
        blocks[part.split("\n", 1)[0]] = part
    if lines63 is not None:
        head = "\n".join(lines63) + "\n"
    for title, lines in (sections or {}).items():
        blocks["## " + title] = "## " + title + "\n" + "\n".join(lines) + "\n"
    open(RESULTS, "w").write(head.rstrip("\n") + "\n" + "".join("\n" + b.rstrip("\n") + "\n" for b in blocks.values()))

def main63(a):
    os.makedirs(OUT, exist_ok=True)
    rows = []
    for k, (n, _) in KERN.items():
        v = {}
        if a.base: v["caiman-base"] = [caiman(a.base, k, k + "_base", cflags.split())]
        v["caiman-new"] = [caiman(PROTO, k, k + "_new", cflags.split())]
        cbin = os.path.join(OUT, k + "_c"); extra = ["-fno-optimize-sibling-calls"] if k == "deep" else []
        sh(["gcc"] + cflags.split() + extra + ["-o", cbin, os.path.join(K0, k + ".c")]); v["c-O2"] = [cbin, n]
        rbin = os.path.join(OUT, k + "_rs")
        sh(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64", "-o", rbin, os.path.join(K0, k + ".rs")]); v["rust"] = [rbin, n]
        gbin = os.path.join(OUT, k + "_go")
        sh(["go", "build", "-o", gbin, os.path.join(K0, k + ".go")], env=dict(os.environ, GOFLAGS="-buildvcs=false")); v["go"] = [gbin, n]
        for name, cmd in v.items():
            ins, ms, chk, rc, _ = measure(name, cmd, dict(os.environ, CAIMAN_TRACE="off"))
            rows.append((k, name, ins, ms, chk, rc))
    lines = ["K0 recursion kernels (instructions:u from perf stat, min of 3; task-clock ms median of 3; loaded host; gcc " + " ".join(cflags.split()) + ")",
             "kernel  variant        instructions  task-ms  chk                    rc"]
    for k, name, ins, ms, chk, rc in rows:
        lines.append("%-7s %-13s %13s %8.1f  %s %d" % (k, name, format(ins, ","), ms, chk, rc))
    write_results(lines63=lines)
    print("\n".join(lines))

def main65(a):
    os.makedirs(OUT, exist_ok=True)
    stack_env = {"CAIMAN_STACK_MB": str(a.stack_mb)} if a.stack_mb else {}
    twin_cache = {}
    def twins(k):
        if k not in twin_cache:
            v = {}
            cbin = os.path.join(OUT, k + "_c")
            sh(["gcc"] + cflags.split() + TWIN_FLAGS.get(k, []) + ["-o", cbin, os.path.join(K0, k + ".c"), "-lm"]); v["c-O2"] = cbin
            rbin = os.path.join(OUT, k + "_rs")
            sh(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64", "-o", rbin, os.path.join(K0, k + ".rs")]); v["rust"] = rbin
            if k != "evenodd":
                gbin = os.path.join(OUT, k + "_go")
                sh(["go", "build", "-o", gbin, os.path.join(K0, k + ".go")], env=dict(os.environ, GOFLAGS="-buildvcs=false")); v["go"] = gbin
            twin_cache[k] = v
        return twin_cache[k]
    rows = []
    for k, args, levels, expect, tw, label in LANE65:
        if a.only and not any(o in label for o in a.only.split(",")):
            continue
        for prof, pflags in PROFILES.items():
            if a.profiles and prof not in a.profiles.split(","):
                continue
            flags = cflags.split() if pflags is None else pflags
            b = caiman(PROTO, k, "%s_caiman_%s" % (k, prof), flags)
            env = dict(os.environ, CAIMAN_TRACE="off", **stack_env)
            ins, ms, chk, rc, err = measure("caiman", [b] + args, env)
            rows.append((label, prof, "caiman", ins, levels, ms, chk, expect, rc, err))
            if prof == "release" and tw:
                pre = unlimited_stack if k == "deep" and len(args) and args[0] == "1000000" else None
                for name, bin_ in twins(k).items():
                    ins, ms, chk, rc, err = measure(name, [bin_] + args, dict(os.environ), pre)
                    rows.append((label, prof, name, ins, levels, ms, chk, expect, rc, err))
    hdr = ["K0 lane 065 (instructions:u from perf stat, min of 3; per-level = (instructions - %d) / levels; task-clock median of 3, indicative;"
           % FIXED, " loaded host; gcc " + " ".join(cflags.split()) + "; debug -O0; sanitizer -O0 -fsanitize=address,undefined; CAIMAN_STACK_MB %s)"
           % (a.stack_mb or "default 128"),
           "kernel                         build      variant       instructions  per-level     task-ms  chk / expected                          rc"]
    body = []
    for label, prof, name, ins, levels, ms, chk, expect, rc, err in rows:
        per = "-" if levels is None else "%.2f" % ((ins - FIXED) / levels)
        ok = "" if expect is None else (" ok" if chk.lstrip("0") == str(expect) else " MISMATCH")
        if expect is None and chk == "none": ok = " (no chk: error)"
        body.append("%-30s %-10s %-12s %13s %10s %9.1f  %-30s rc %d%s" % (label, prof, name, format(ins, ","), per, ms, chk + " / " + str(expect), rc, ok))
        if rc != 0 and expect is not None or (rc == 0 and expect is None):
            body.append("    stderr: " + err.strip().replace("\n", " | ")[:400])
    title = "lane 065" if not a.stack_mb else "lane 065 supplementary (CAIMAN_STACK_MB=%d, %s)" % (a.stack_mb, a.only or "all rows")
    write_results(sections={title: hdr + body})
    print("\n".join(hdr + body))

def parse():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base")
    ap.add_argument("--lane065", action="store_true")
    ap.add_argument("--stack-mb", type=int, help="CAIMAN_STACK_MB for the Caiman runs (default: the runtime default, 128)")
    ap.add_argument("--profiles", help="comma list of release,debug,sanitizer (default all)")
    ap.add_argument("--only", help="comma list of substrings of the row labels (default all rows)")
    return ap.parse_args()

if __name__ == "__main__":
    a = parse()
    main65(a) if a.lane065 else main63(a)
