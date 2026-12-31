#!/usr/bin/env python3
"""Build and run the four kernels (K1 to K4) as Caiman programs and frozen Rust twins.

Usage (from anywhere):
  python3 bench/kernels/run_kernels.py --scale small      # smoke: correctness only, writes results.txt
  python3 bench/kernels/run_kernels.py --scale full       # the measured sizes; run on a quiet machine
  python3 bench/kernels/run_kernels.py --only k5 --scale full   # K5 dispatch only (lane 035 S4); skips K1 to K4

What it does:
  1. Builds each Caiman program: caiman-proto --emit-c, then gcc with the default C flags (tools/cflags.py). For --scale small the static N of the
     Caiman copy is replaced (the language has no string to Int conversion) and the copy lives in scratch/.
  2. Builds the C launcher used for measured runs (see RUSAGE_RUN_C), then each Rust twin: rustc -C opt-level=3 -C target-cpu=x86-64 (edition 2021).
  3. Generates the K4 input (256 MiB at full scale, 4 MiB at small) under scratch/ if missing. It is deleted
     at the end unless --keep-input is given.
  4. Runs every variant 5 times, interleaved (one round runs each variant once, five rounds). Per run: wall
     time (perf_counter), utime and stime, peak RSS (ru_maxrss, the child's VmHWM), minor faults, loadavg
     before and after. Caiman runs get CAIMAN_TRACE=off and CAIMAN_STATS=1.
  5. Compares the "chk" lines: each Caiman variant against its Rust twin, and K4 variants against each other.
  6. Writes bench/kernels/results.txt and the raw per-run lines to scratch/bench_kernels/raw_<scale>.txt.

Each measured run goes through the C launcher so that peak RSS is the kernel program's own.
Nothing here is run in the background; every child is waited for, and killed if the runner fails first.
Stdlib only. K1 with checks off is not built: no build flag exists for it (cgen.rs has no switch for checked
integer arithmetic or Bytes bounds checks), so it is skipped and reported as skipped.
"""
import argparse
import datetime
import os
import platform
import re
import json
import statistics
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
PROTO = os.environ.get("CAIMAN_PROTO") or os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # lane 033: the one definition of the default C flags
import unchecked_guard  # lane 062
SCRATCH = os.path.join(REPO, "scratch", "bench_kernels")
BUILD = os.path.join(SCRATCH, "build")
RESULTS = os.path.join(HERE, "results.txt")

SCALES = {
    # K1 rows, K2 records, K3 round trips (2 messages each), K4 records of 64 bytes (file = 64 * records),
    # K5 dispatch calls per order (lane 035 S4; see run_k5).
    "full": {"k1": 10_000_000, "k2": 1_000_000, "k3": 500_000, "k4": 4_194_304, "k5": 10_000_000},
    "small": {"k1": 100_000, "k2": 10_000, "k3": 10_000, "k4": 65_536, "k5": 100_000},
}
RUNS = 5
RUST_FLAGS = ["--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64"]
# Lane 209 (B-476): printed in the header of every table that sets Caiman against a Rust twin (fixed text).
RUST_TWIN_NOTE = "Rust twin handicap: the Rust twins build at opt-level=3, which fully unrolls constant 0..8 loops; the Caiman C build does not (DECISIONS 103.22 (1)); the twins are unchanged."
CHK_RE = re.compile(r"^chk (\d) (\d{20})$")


def die(msg):
    print("error: " + msg, file=sys.stderr)
    sys.exit(1)


def run(cmd, **kw):
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, **kw)
    if r.returncode != 0:
        die("command failed (%d): %s\n%s" % (r.returncode, " ".join(cmd), r.stderr))
    return r


def make_caiman_copy(src, n, dst_dir, name):
    """Copy a kernel with its static N replaced (small scale); returns the path to compile."""
    text = open(src).read()
    if re.search(r"^static N: Int = \d+;", text, re.M) is None:
        return src  # K4 programs take their size from the file
    text2 = re.sub(r"^static N: Int = \d+;", "static N: Int = %d;" % n, text, flags=re.M)
    path = os.path.join(dst_dir, name)
    with open(path, "w") as f:
        f.write(text2)
    return path


def build_caiman(src, out_bin, label):
    if not os.path.exists(PROTO):
        die("missing %s: build the prototype first (cargo build --release in prototype/)" % PROTO)
    c_path = out_bin + ".c"
    run([PROTO, "--emit-c", src, "-o", c_path])
    unchecked_guard.refuse(c_path, baseline=True)  # lane 062: the kernel series never takes an unchecked build
    run(["gcc"] + cflags.split() + ["-o", out_bin, c_path, "-lm"])
    return out_bin


def build_rust(src, out_bin):
    run(["rustc"] + RUST_FLAGS + ["-o", out_bin, src])
    return out_bin


def generate_k4_input(path, nrec):
    """Deterministic 64-byte records: key = i (4 bytes BE), value = ((i * 0x9E3779B97F4A7C15) mod 2^64) >> 2
    (8 bytes BE), 52 filler bytes = (i + j) mod 256 for byte j of the record."""
    if os.path.exists(path) and os.path.getsize(path) == 64 * nrec:
        return
    tmp = path + ".part"
    pads = [bytes(((r + j) & 255) for j in range(12, 64)) for r in range(256)]
    mask = (1 << 64) - 1
    mult = 0x9E3779B97F4A7C15
    pack = struct.Struct(">IQ").pack
    with open(tmp, "wb") as f:
        chunk = []
        for i in range(nrec):
            v = ((i * mult) & mask) >> 2
            chunk.append(pack(i, v) + pads[i & 255])
            if len(chunk) == 4096:
                f.write(b"".join(chunk))
                chunk = []
        f.write(b"".join(chunk))
    os.replace(tmp, path)


# A tiny C launcher. Peak RSS needs it: a child's ru_maxrss includes the RSS of the process that forked it
# at the moment of its exec (Linux records the pre-exec mm), and a Python parent is 15 MB, so every child
# of Python reports at least that. This launcher is ~1 MB, so the number it reports is the kernel's peak for
# the kernel program. It forks, waits with wait4(2) (no polling) and writes one JSON line.
RUSAGE_RUN_C = r"""
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    pid_t pid = fork();
    if (pid < 0) return 3;
    if (pid == 0) {
        execv(argv[2], argv + 2);
        _exit(127);
    }
    int status = 0;
    struct rusage ru;
    if (wait4(pid, &status, 0, &ru) < 0) return 4;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    int rc = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    double wall = (double)(t1.tv_sec - t0.tv_sec) + 1e-9 * (double)(t1.tv_nsec - t0.tv_nsec);
    FILE *f = fopen(argv[1], "w");
    if (!f) return 5;
    fprintf(f, "{\"wall\": %.9f, \"utime\": %.6f, \"stime\": %.6f, \"maxrss_kib\": %ld, \"minflt\": %ld, \"rc\": %d}\n",
            wall, ru.ru_utime.tv_sec + 1e-6 * ru.ru_utime.tv_usec, ru.ru_stime.tv_sec + 1e-6 * ru.ru_stime.tv_usec,
            ru.ru_maxrss, ru.ru_minflt, rc);
    fclose(f);
    return 0;
}
"""


def build_launcher():
    src = os.path.join(BUILD, "rusage_run.c")
    with open(src, "w") as f:
        f.write(RUSAGE_RUN_C)
    out = os.path.join(BUILD, "rusage_run")
    run(["gcc", "-O2", "-o", out, src])  # the launcher is not kernel code: stays -O2
    return out


def timed_run(launcher, argv, env, stdout_path, stderr_path, tag):
    """One measured run through the C launcher; the kernel's rusage comes back in a JSON file."""
    json_path = os.path.join(SCRATCH, tag + ".json")
    before = os.getloadavg()
    with open(stdout_path, "w") as so, open(stderr_path, "w") as se:
        p = subprocess.Popen([launcher, json_path] + argv, stdout=so, stderr=se, env=env)
        try:
            p.wait()
        except BaseException:
            p.kill()
            raise
    after = os.getloadavg()
    with open(json_path) as f:
        m = json.load(f)
    os.remove(json_path)
    if p.returncode != 0:
        die("launcher failed for %s (%d)" % (tag, p.returncode))
    m["cpu"] = m["utime"] + m["stime"]
    m["load_before"] = before[0]
    m["load_after"] = after[0]
    return m


def parse_chk(path):
    lines = []
    with open(path) as f:
        for line in f:
            line = line.rstrip("\n")
            if CHK_RE.match(line):
                lines.append(line)
    return lines


def parse_stats(path):
    with open(path) as f:
        for line in f:
            m = re.search(r"peak_live_bytes=(\d+)", line)
            if m:
                return int(m.group(1))
    return None


def rsd(xs):
    if len(xs) < 2:
        return 0.0
    m = statistics.mean(xs)
    return 100.0 * statistics.stdev(xs) / m if m else 0.0


def summary(xs):
    return (statistics.median(xs), min(xs), max(xs), rsd(xs))


# ---- K5: dispatch (lane 035 S4) ----------------------------------------------------------------------------
# Four Caiman kernels (enum match, static generic, sealed dyn, registry: lane 035 S6) in two orders (sorted blocks,
# shuffled), three Rust twins (enum match, Box<dyn> in a Vec, dense fn-pointer table) and three Go twins (interface slice,
# map[int]func, dense func array). Every variant of
# one order must print the same chk line. Instructions: perf stat -e instructions:u, one run per round (5 rounds),
# median; per call = median / N. Wall and CPU come from the same launcher as K1 to K4.
K5_ORDERS = [("shuf", 1, "shuffled"), ("sort", 0, "sorted")]  # (tag, SHUFFLED flag for Caiman, argv word for twins)


def make_k5_copy(src, n, shuffled, dst_dir, name):
    """Copy a K5 kernel with static N and SHUFFLED replaced (both scales; the default N is the full size)."""
    text = open(src).read()
    text2, c1 = re.subn(r"^static N: Int = \d+;", "static N: Int = %d;" % n, text, flags=re.M)
    text2, c2 = re.subn(r"^static SHUFFLED: Int = \d+;", "static SHUFFLED: Int = %d;" % shuffled, text2, flags=re.M)
    if c1 != 1 or c2 != 1:
        die("K5 copy of %s: static N or SHUFFLED not found" % src)
    path = os.path.join(dst_dir, name)
    with open(path, "w") as f:
        f.write(text2)
    return path


def build_go(src, out_bin):
    run(["go", "build", "-o", out_bin, src])
    return out_bin


def perf_instructions(argv, env):
    """User-space instructions of one run, from perf stat -e instructions:u (no sampling; the child is counted)."""
    out = os.path.join(SCRATCH, "perf_instr.txt")
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "-o", out, "--"] + argv,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    if r.returncode != 0:
        die("perf stat failed for %s" % " ".join(argv))
    with open(out) as f:
        for line in f:
            fields = line.strip().split(",")
            if len(fields) >= 3 and fields[2] == "instructions:u":
                if not fields[0].isdigit():
                    die("perf did not count instructions (%s): %s" % (fields[0], line.strip()))
                return int(fields[0])
    die("no instructions:u line in perf output")


def tool_line(cmd):
    try:
        r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        return r.stdout.strip().splitlines()[0] if r.stdout.strip() else "unknown"
    except OSError:
        return "not installed"


def run_k5(args):
    """Build, run and check K5 at the given scale. Returns True when every order's variants print equal chk lines."""
    n = SCALES[args.scale]["k5"]
    smoke = args.scale == "small"
    os.makedirs(BUILD, exist_ok=True)
    src_dir = os.path.join(SCRATCH, "src_" + args.scale)
    os.makedirs(src_dir, exist_ok=True)
    k5 = os.path.join(HERE, "k5")
    start_load = os.getloadavg()
    launcher = build_launcher()

    bins = {}
    zero_bins = {}  # the same programs with N = 0: the fixed start-up cost, subtracted from the total
    for tag, shuffled, _word in K5_ORDERS:
        for form in ("match", "generic", "dyn", "registry"):
            src = make_k5_copy(os.path.join(k5, "kernel_%s.cm" % form), n, shuffled, src_dir,
                               "k5_%s_%s.cm" % (form, tag))
            bins["caiman-%s-%s" % (form, tag)] = build_caiman(src, os.path.join(BUILD, "k5_%s_%s" % (form, tag)),
                                                             "k5")
            src0 = make_k5_copy(os.path.join(k5, "kernel_%s.cm" % form), 0, shuffled, src_dir,
                                "k5_%s_%s_zero.cm" % (form, tag))
            zero_bins["caiman-%s-%s" % (form, tag)] = build_caiman(
                src0, os.path.join(BUILD, "k5_%s_%s_zero" % (form, tag)), "k5 zero")
    rust_bin = build_rust(os.path.join(k5, "twin.rs"), os.path.join(BUILD, "k5_rust"))
    go_bin = build_go(os.path.join(k5, "twin.go"), os.path.join(BUILD, "k5_go"))

    cenv = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_STATS="1")
    renv = dict(os.environ)
    variants = []  # (name, order tag, argv, is_caiman)
    zero = {}      # name -> argv of the same program with N = 0
    for tag, shuffled, word in K5_ORDERS:
        for form in ("match", "generic", "dyn", "registry"):
            name = "caiman-%s-%s" % (form, tag)
            variants.append((name, tag, [bins[name]], True))
            zero[name] = [zero_bins[name]]
        for form in ("enum", "dyn", "registry"):
            name = "rust-%s-%s" % (form, tag)
            variants.append((name, tag, [rust_bin, word, str(n), form], False))
            zero[name] = [rust_bin, word, "0", form]
        for form in ("iface", "map", "registry"):
            name = "go-%s-%s" % (form, tag)
            variants.append((name, tag, [go_bin, word, str(n), form], False))
            zero[name] = [go_bin, word, "0", form]

    raw_path = os.path.join(SCRATCH, "raw_k5_%s.txt" % args.scale)
    results = {}  # name -> list of runs
    instr = {}    # name -> list of instruction counts
    start = {}    # name -> list of instruction counts of the N = 0 run (start-up)
    chks = {}
    with open(raw_path, "w") as raw:
        raw.write("# name round wall_s utime_s stime_s cpu_s maxrss_kib load_before load_after rc instructions:u chk\n")
        for rnd in range(1, args.runs + 1):
            for name, _tag, argv, is_caiman in variants:
                tag = "K5_%s_r%d" % (name, rnd)
                out_p = os.path.join(SCRATCH, tag + ".out")
                err_p = os.path.join(SCRATCH, tag + ".err")
                m = timed_run(launcher, argv, cenv if is_caiman else renv, out_p, err_p, tag)
                if m["rc"] != 0:
                    die("%s exited with %d (see %s)" % (tag, m["rc"], err_p))
                chk = parse_chk(out_p)
                results.setdefault(name, []).append(m)
                chks[name] = chk
                raw.write("%s %d %.6f %.6f %.6f %.6f %d %.2f %.2f %d - %s\n" % (
                    name, rnd, m["wall"], m["utime"], m["stime"], m["cpu"], m["maxrss_kib"],
                    m["load_before"], m["load_after"], m["rc"], " | ".join(chk)))
                print("K5 %-18s round %d  wall %.3f s  cpu %.3f s" % (name, rnd, m["wall"], m["cpu"]), file=sys.stderr)
        for rnd in range(1, args.runs + 1):
            for name, _tag, argv, is_caiman in variants:
                env = cenv if is_caiman else renv
                ni = perf_instructions(argv, env)
                n0 = perf_instructions(zero[name], env)
                instr.setdefault(name, []).append(ni)
                start.setdefault(name, []).append(n0)
                raw.write("# instr %s round %d total %d start-up %d\n" % (name, rnd, ni, n0))

    # ---- checks: one chk line per variant, equal within an order ------------------------------------
    ok = True
    checks = []
    for tag, _shuffled, _word in K5_ORDERS:
        names = [v[0] for v in variants if v[1] == tag]
        lines = [chks[nm] for nm in names]
        same = all(l == lines[0] and len(l) == 1 for l in lines)
        ok = ok and same
        checks.append("K5 %s: all %d variants %s  (%s)" % (
            tag, len(names), "EQUAL" if same else "DIFFERENT", "; ".join(lines[0])))

    # ---- report ---------------------------------------------------------------------------------------
    try:
        head = subprocess.run(["git", "-C", REPO, "rev-parse", "HEAD"], stdout=subprocess.PIPE, text=True).stdout.strip()
    except OSError:
        head = "unknown"
    lines = []
    lines.append("# K5 dispatch (lane 035 S4), written by bench/kernels/run_kernels.py --only k5 (or the all run)")
    lines.append("# scale %s%s; N = %d calls per run; rounds %d interleaved; date %s"
                 % (args.scale, " (SMOKE: correctness only)" if smoke else "", n, args.runs,
                    datetime.date.today().isoformat()))
    lines.append("# provenance: compiler commit (git rev-parse HEAD) %s; flags '%s' (label: %s)"
                 % (head, cflags.default_cflags(), cflags.label()))
    lines.append("# toolchain: %s; %s; %s" % (tool_line(["gcc", "--version"]), tool_line(["rustc", "--version"]),
                                              tool_line(["go", "version"])))
    lines.append("# host: %s; loadavg at start %.2f %.2f %.2f" % (platform.node(), *start_load))
    lines.append("# " + RUST_TWIN_NOTE)
    lines.append("# columns: median (min..max) over %d rounds; instructions = perf stat instructions:u of the whole run"
                 % args.runs)
    lines.append("# instr/call = (total - start-up) / N, start-up = the same program run with N = 0 (paired, same round);")
    lines.append("# wall and cpu ns/call = median time / N, start-up included (about 1 ms against 0.1 s or more)")
    lines.append("%-22s %-13s %-14s %-22s %-16s %-12s %-18s %s" % (
        "variant", "instr/call", "instr total", "start-up instr", "wall ns/call", "cpu ns/call", "wall RSD %",
        "load before->after"))
    for name, tag, _argv, _c in variants:
        ms = results[name]
        ins = instr[name]
        s0 = start[name]
        w = summary([m["wall"] for m in ms])
        c = summary([m["cpu"] for m in ms])
        per = [(a - b) / n for a, b in zip(ins, s0)]
        im = statistics.median(ins)
        lines.append("%-22s %-13.3f %-14s %-22s %-16s %-12s %-18.1f %.2f->%.2f" % (
            name, statistics.median(per), "%d (%d..%d)" % (im, min(ins), max(ins)),
            "%d (%d..%d)" % (statistics.median(s0), min(s0), max(s0)),
            "%.2f (%.2f..%.2f)" % (w[0] * 1e9 / n, w[1] * 1e9 / n, w[2] * 1e9 / n),
            "%.2f" % (c[0] * 1e9 / n), w[3], ms[0]["load_before"], ms[-1]["load_after"]))
    lines.append("")
    lines.append("# checksums (chk lines)")
    lines.extend("  " + c for c in checks)
    lines.append("")
    report = "\n".join(lines) + "\n"
    rep_path = os.path.join(SCRATCH, "k5_report_%s.txt" % args.scale)
    with open(rep_path, "w") as f:
        f.write(report)
    print(report)
    return ok


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--scale", choices=sorted(SCALES), default="full")
    ap.add_argument("--runs", type=int, default=RUNS, help="interleaved rounds per variant (default 5)")
    ap.add_argument("--keep-input", action="store_true", help="keep the K4 input file under scratch/")
    ap.add_argument("--only", choices=["all", "k5"], default="all",
                    help="all (default): K1 to K4, then K5; k5: K5 only, report in scratch/ (no results.txt)")
    args = ap.parse_args()
    if args.only == "k5":
        sys.exit(0 if run_k5(args) else 2)
    sizes = SCALES[args.scale]
    smoke = args.scale == "small"
    verify = smoke  # the smoke run also reads results back (A and B); timed runs do not

    os.makedirs(BUILD, exist_ok=True)
    src_dir = os.path.join(SCRATCH, "src_" + args.scale)
    os.makedirs(src_dir, exist_ok=True)
    k = os.path.join(HERE)
    start_load = os.getloadavg()

    # ---- build -------------------------------------------------------------------------------
    bins = {}
    bins["k1_caiman"] = build_caiman(make_caiman_copy(os.path.join(k, "k1", "kernel.cm"), sizes["k1"], src_dir, "k1.cm"),
                                     os.path.join(BUILD, "k1_caiman"), "k1")
    bins["k2_caiman"] = build_caiman(make_caiman_copy(os.path.join(k, "k2", "kernel.cm"), sizes["k2"], src_dir, "k2.cm"),
                                     os.path.join(BUILD, "k2_caiman"), "k2")
    bins["k3_caiman"] = build_caiman(make_caiman_copy(os.path.join(k, "k3", "kernel.cm"), sizes["k3"], src_dir, "k3.cm"),
                                     os.path.join(BUILD, "k3_caiman"), "k3")
    for v in "abc":
        bins["k4_caiman_" + v] = build_caiman(os.path.join(k, "k4", "kernel_%s.cm" % v),
                                              os.path.join(BUILD, "k4_caiman_" + v), "k4" + v)
    launcher = build_launcher()
    bins["k1_rust"] = build_rust(os.path.join(k, "k1", "twin.rs"), os.path.join(BUILD, "k1_rust"))
    bins["k2_rust"] = build_rust(os.path.join(k, "k2", "twin.rs"), os.path.join(BUILD, "k2_rust"))
    bins["k3_rust"] = build_rust(os.path.join(k, "k3", "twin.rs"), os.path.join(BUILD, "k3_rust"))
    bins["k4_rust"] = build_rust(os.path.join(k, "k4", "twin.rs"), os.path.join(BUILD, "k4_rust"))

    # ---- K4 input ----------------------------------------------------------------------------
    nrec = sizes["k4"]
    k4_input = os.path.join(SCRATCH, "k4_input_%d.bin" % nrec)
    generate_k4_input(k4_input, nrec)
    k4_bytes = 64 * nrec

    # ---- variants: (kernel, name, argv, is_caiman) ---------------------------------------------
    vflag = ["verify"] if verify else []
    variants = [
        ("K1", "caiman", [bins["k1_caiman"]], True),
        ("K1", "rust", [bins["k1_rust"], str(sizes["k1"])], False),
        ("K2", "caiman", [bins["k2_caiman"]], True),
        ("K2", "rust", [bins["k2_rust"], str(sizes["k2"])], False),
        ("K3", "caiman", [bins["k3_caiman"]], True),
        ("K3", "rust-same", [bins["k3_rust"], str(sizes["k3"]), "same"], False),
        ("K3", "rust-mpsc", [bins["k3_rust"], str(sizes["k3"]), "mpsc"], False),
        ("K4", "caiman-A", [bins["k4_caiman_a"], k4_input] + vflag, True),
        ("K4", "caiman-B", [bins["k4_caiman_b"], k4_input] + vflag, True),
        ("K4", "caiman-C", [bins["k4_caiman_c"], k4_input], True),
        ("K4", "rust-a", [bins["k4_rust"], k4_input, "a"] + vflag, False),
        ("K4", "rust-b", [bins["k4_rust"], k4_input, "b"] + vflag, False),
        ("K4", "rust-c", [bins["k4_rust"], k4_input, "c"], False),
    ]
    base_env = dict(os.environ)
    cenv = dict(base_env, CAIMAN_TRACE="off", CAIMAN_STATS="1")
    renv = dict(base_env)

    # ---- run, interleaved: each round runs every variant once --------------------------------
    raw_path = os.path.join(SCRATCH, "raw_%s.txt" % args.scale)
    raw = open(raw_path, "w")
    raw.write("# kernel variant round wall_s utime_s stime_s cpu_s maxrss_kib minflt load_before load_after rc peak_live_bytes chk\n")
    results = {}  # (kernel, variant) -> list of run dicts
    chks = {}     # (kernel, variant) -> chk lines of the last run
    try:
        for rnd in range(1, args.runs + 1):
            for kern, name, argv, is_caiman in variants:
                tag = "%s_%s_r%d" % (kern, name, rnd)
                out_p = os.path.join(SCRATCH, tag + ".out")
                err_p = os.path.join(SCRATCH, tag + ".err")
                m = timed_run(launcher, argv, cenv if is_caiman else renv, out_p, err_p, tag)
                if m["rc"] != 0:
                    die("%s exited with %d (see %s)" % (tag, m["rc"], err_p))
                peak = parse_stats(err_p) if is_caiman else None
                chk = parse_chk(out_p)
                results.setdefault((kern, name), []).append(m)
                chks[(kern, name)] = chk
                raw.write("%s %s %d %.6f %.6f %.6f %.6f %d %d %.2f %.2f %d %s %s\n" % (
                    kern, name, rnd, m["wall"], m["utime"], m["stime"], m["cpu"], m["maxrss_kib"], m["minflt"],
                    m["load_before"], m["load_after"], m["rc"], peak if peak is not None else "-",
                    " | ".join(chk)))
                print("%s %-10s round %d  wall %.3f s  cpu %.3f s" % (kern, name, rnd, m["wall"], m["cpu"]),
                      file=sys.stderr)
    finally:
        raw.close()

    # ---- compare checksums ---------------------------------------------------------------------
    checks = []
    pairs = [("K1", "caiman", "rust"), ("K2", "caiman", "rust"),
             ("K3", "caiman", "rust-same"), ("K3", "caiman", "rust-mpsc")]
    for kern, a, b in pairs:
        ok = chks[(kern, a)] == chks[(kern, b)] and len(chks[(kern, a)]) > 0
        checks.append("%s %s vs %s: %s  (%s)" % (kern, a, b, "EQUAL" if ok else "DIFFERENT",
                                                  "; ".join(chks[(kern, a)])))
    k4_names = ["caiman-A", "caiman-B", "caiman-C", "rust-a", "rust-b", "rust-c"]
    tag1 = {n: [c for c in chks[("K4", n)] if c.startswith("chk 1 ")] for n in k4_names}
    same_k4 = all(tag1[n] == tag1["caiman-A"] and len(tag1[n]) == 1 for n in k4_names)
    checks.append("K4 all six variants, tag 1 fold: %s  (%s)" % ("EQUAL" if same_k4 else "DIFFERENT",
                                                               "; ".join(tag1["caiman-A"])))
    for n_c, n_r in [("caiman-A", "rust-a"), ("caiman-B", "rust-b"), ("caiman-C", "rust-c")]:
        checks.append("K4 %s vs %s (all lines): %s" % (n_c, n_r, "EQUAL" if chks[("K4", n_c)] == chks[("K4", n_r)]
                                                       else "DIFFERENT"))

    # ---- report ---------------------------------------------------------------------------------
    lines = []
    lines.append("# Kernel bench results, written by bench/kernels/run_kernels.py")
    lines.append("# scale: %s%s" % (args.scale, "  (SMOKE: correctness only, not a measurement)" if smoke else ""))
    lines.append("# sizes: K1 %d rows; K2 %d records; K3 %d round trips (%d messages); K4 %d records = %d bytes"
                 % (sizes["k1"], sizes["k2"], sizes["k3"], 2 * sizes["k3"], nrec, k4_bytes))
    lines.append("# rounds per variant: %d, interleaved; date %s; loadavg at start %.2f %.2f %.2f"
                 % (args.runs, datetime.date.today().isoformat(), *start_load))
    lines.append("# columns: median (min..max), RSD = sample stdev / mean in %; wall and CPU (utime+stime) in s;")
    lines.append("# peak RSS = ru_maxrss of the child (VmHWM) in MiB; minflt = minor faults; load = 1-min loadavg before->after")
    lines.append("# K1 checks-off build: SKIPPED (no flag exists in the toolchain; checks are always on)")
    lines.append("# " + RUST_TWIN_NOTE)
    lines.append("")
    hdr = "%-10s %-10s %-26s %-22s %-24s %-14s %-12s %s" % (
        "kernel", "variant", "wall_s median (min..max)", "wall RSD %", "cpu_s median (min..max)", "cpu RSD %",
        "peakRSS MiB", "minflt median / load before->after")
    lines.append(hdr)
    for kern, name, _argv, _c in variants:
        ms = results[(kern, name)]
        w = summary([m["wall"] for m in ms])
        c = summary([m["cpu"] for m in ms])
        rss = statistics.median([m["maxrss_kib"] for m in ms]) / 1024.0
        flt = statistics.median([m["minflt"] for m in ms])
        lb = "%.2f->%.2f" % (ms[0]["load_before"], ms[-1]["load_after"])
        lines.append("%-10s %-10s %-26s %-22.1f %-24s %-14.1f %-12.1f %d  %s" % (
            kern, name, "%.3f (%.3f..%.3f)" % (w[0], w[1], w[2]), w[3],
            "%.3f (%.3f..%.3f)" % (c[0], c[1], c[2]), c[3], rss, flt, lb))
    lines.append("")
    lines.append("# K4 peak RSS, for the DECISIONS.md 52.2 predictions (not evaluated here)")
    for name in ["caiman-A", "caiman-B", "caiman-C", "rust-a", "rust-b", "rust-c"]:
        ms = results[("K4", name)]
        peak = statistics.median([m["maxrss_kib"] for m in ms]) / 1024.0
        lines.append("  %-9s peak RSS median %.1f MiB (file %.1f MiB)" % (name, peak, k4_bytes / 1048576.0))
    cstat = [parse_stats(os.path.join(SCRATCH, "K4_caiman-%s_r1.err" % v)) for v in "ABC"]
    if all(x is not None for x in cstat):
        lines.append("  Caiman peak_live_bytes (CAIMAN_STATS, round 1): A %d, B %d, C %d" % tuple(cstat))
    lines.append("")
    lines.append("# checksums (chk lines, 20 digits each)")
    lines.extend("  " + c for c in checks)
    lines.append("")
    with open(RESULTS, "w") as f:
        f.write("\n".join(lines) + "\n")
    print("\n".join(lines))

    # ---- cleanup -----------------------------------------------------------------------------------
    if not args.keep_input and os.path.exists(k4_input):
        os.remove(k4_input)
    k5_ok = run_k5(args)
    if not (all("EQUAL" in c for c in checks) and k5_ok):
        sys.exit(2)


if __name__ == "__main__":
    main()
