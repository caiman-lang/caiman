#!/usr/bin/env python3
"""Lane 352 (B-350 stage 1) gate numbers: the AST emitter against the MIR emitter (`--from-mir`) on the generated scaling program.

The protocol is that of prototype/tools/bench_c.py (same generator `gen.py --lines N --c-subset`, CHUNK_FNS = 280, RUNS = 5, gcc -O2, the
serial clean build is every `gcc -O2 -c` one at a time and then the link, the parallel one the same compiles with 12 workers), for both
emitters in one session, interleaved run by run (the order alternates), with the 1-minute load average read before and after every run.
Bars (prototype/tools/mir_c_bars.json, written before any result and never changed after):
  (a) bytes of the MIR emitter (m*.c, main.c, rt.h) at most 0.6 times the AST emitter's;
  (b) the MIR emitter's serial clean build at most 120 s (DECISIONS 116.211 R3; registered credence 0.3 that it holds);
  (c) the one-function-edit rebuild at -j12 is NOT measured here (it stays with the R3 measurement of B-355).
The label FINAL needs every load read under 8 (SQUEEZE_COMPILER 2.2), else NON-FINAL with ratios only. The verdict line reads
`R3: trigger fires` when (b) fails on a FINAL reading, `R3: trigger not fired` when (b) holds on a FINAL reading, and
`R3: undecided (NON-FINAL)` otherwise; the ratio MIR over AST of the serial build in the same session is reported either way.

Usage: python3 prototype/tools/bench_c_mir.py > out.txt      (BENCH_SIZES=1000 for a smoke test; sizes other than 100000 are not a gate reading)
Raw per-run lines go to scratch/c_mir_raw.txt; generated sources and objects go to scratch/c_mir_work/ and are deleted run by run.
"""
import concurrent.futures
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
PROTO = os.path.join(ROOT, "prototype")
SCRATCH = os.path.join(ROOT, "scratch")
WORK = os.path.join(SCRATCH, "c_mir_work")
RAW = os.environ.get("BENCH_RAW", os.path.join(SCRATCH, "c_mir_raw.txt"))
BIN = os.environ.get("BENCH_BIN", os.path.join(PROTO, "target", "release", "caiman-proto"))  # BENCH_BIN: a release binary built elsewhere (CARGO_TARGET_DIR); the protocol is unchanged
GEN = os.path.join(PROTO, "tools", "gen.py")
BARS = json.load(open(os.path.join(PROTO, "tools", "mir_c_bars.json")))
CC = "gcc"
SIZES = [int(x) for x in os.environ.get("BENCH_SIZES", "100000").split(",")]
RUNS = BARS["runs"]
CHUNK_FNS = BARS["chunk_fns"]
PAR_JOBS = BARS["parallel_jobs"]
LOAD_MAX = BARS["final_label"]["load_average_1min_max"]
BYTES_RATIO_MAX = BARS["bars"]["a_bytes_ratio_max"]
SERIAL_S_MAX = BARS["bars"]["b_serial_clean_build_s_max"]
TIMEOUT_S = 1800
EMITTERS = [("ast", []), ("mir", ["--from-mir"])]


def log(line):
    os.makedirs(SCRATCH, exist_ok=True)
    with open(RAW, "a") as f:
        f.write(line + "\n")


def load1():
    return os.getloadavg()[0]


def timed(cmd, cwd=None):
    t = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=TIMEOUT_S)
    el = time.perf_counter() - t
    if p.returncode != 0:
        raise SystemExit(f"failed ({p.returncode}): {' '.join(cmd)}\n{p.stderr[:2000]}")
    return el


def units(d):
    ms = sorted((f for f in os.listdir(d) if re.fullmatch(r"m\d+\.c", f)), key=lambda f: int(f[1:-2]))
    return ms + ["main.c"]


def total_bytes(d):
    return sum(os.path.getsize(os.path.join(d, f)) for f in os.listdir(d) if f.endswith((".c", ".h")))


def serial_build(d, cu):
    """Every unit compiled one at a time with -O2, then the link. Returns (seconds, link seconds)."""
    prog = os.path.join(d, "prog")
    t_cc = sum(timed([CC, "-O2", "-c", u], cwd=d) for u in cu)
    t_link = timed([CC, "-o", prog] + [u[:-2] + ".o" for u in cu] + ["-lm"], cwd=d)
    return t_cc + t_link, t_link


def parallel_build(d, cu):
    prog = os.path.join(d, "prog")
    t = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=PAR_JOBS) as ex:
        list(ex.map(lambda u: timed([CC, "-O2", "-c", u], cwd=d), cu))
    timed([CC, "-o", prog] + [u[:-2] + ".o" for u in cu] + ["-lm"], cwd=d)
    return time.perf_counter() - t


def stats(xs):
    return statistics.median(xs), min(xs), max(xs)


def provenance():
    def run(c):
        try:
            return subprocess.run(c, capture_output=True, text=True).stdout.strip()
        except OSError:
            return "?"
    gov = "?"
    try:
        gov = open("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").read().strip()
    except OSError:
        pass
    dirty = "dirty" if run(["git", "-C", ROOT, "status", "--porcelain", "--", "prototype/src"]) else "clean"
    return [
        f"compiler commit: {run(['git', '-C', ROOT, 'rev-parse', 'HEAD'])} (prototype/src {dirty}); binary {BIN}",
        f"flags: gcc -O2 -c per unit, serial and {PAR_JOBS} workers; CHUNK_FNS={CHUNK_FNS}; RUNS={RUNS}; emitters: ast = --emit-c-split, mir = --emit-c-split --from-mir; CAIMAN_MIR_OPT={os.environ.get('CAIMAN_MIR_OPT', '0 (default)')}",
        f"gcc: {run([CC, '--version']).splitlines()[0]}; python {platform.python_version()}",
        f"host: {platform.node()} {platform.release()} {os.cpu_count()} cpus; governor {gov}",
        f"bars file: prototype/tools/mir_c_bars.json (written before any result)",
    ]


def one_run(n, src, which, r):
    """One emitter, one run: emit, bytes, serial clean build, parallel clean build. The directory is deleted at the end."""
    name, flags = which
    d = os.path.join(WORK, f"{n}_{name}")
    shutil.rmtree(d, ignore_errors=True)
    l_before = load1()
    t_emit = timed([BIN, "--emit-c-split"] + flags + [src, "--out-dir", d, "--chunk-fns", str(CHUNK_FNS)])
    cu = units(d)
    nbytes = total_bytes(d)
    ser, link = serial_build(d, cu)
    for f in os.listdir(d):
        if f.endswith(".o"):
            os.remove(os.path.join(d, f))
    par = parallel_build(d, cu)
    out = subprocess.run([os.path.join(d, "prog")], capture_output=True).stdout
    shutil.rmtree(d, ignore_errors=True)
    l_after = load1()
    log(f"size={n} emitter={name} run={r} emit_s={t_emit:.3f} bytes={nbytes} units={len(cu)} serial_s={ser:.3f} link_s={link:.3f} par_s={par:.3f} load_before={l_before:.2f} load_after={l_after:.2f}")
    return dict(emit=t_emit, bytes=nbytes, units=len(cu), serial=ser, par=par, loads=(l_before, l_after), out=out)


def main():
    if not os.path.exists(BIN):
        raise SystemExit(f"build the release binary first: {BIN}")
    os.makedirs(WORK, exist_ok=True)
    print("# bench_c_mir.py (lane 352): the AST emitter against the MIR emitter, C via gcc -O2")
    for l in provenance():
        print("# " + l)
    sizes_note = "" if SIZES == [100000] else " (NOT a gate reading: the gate size is 100000)"
    verdict_lines = []
    for n in SIZES:
        src = os.path.join(WORK, f"prog{n}.cm")
        with open(src, "w") as f:
            subprocess.run([sys.executable, GEN, "--lines", str(n), "--c-subset"], stdout=f, check=True)
        res = {"ast": [], "mir": []}
        for r in range(1, RUNS + 1):
            order = EMITTERS if r % 2 == 1 else EMITTERS[::-1]
            for which in order:
                res[which[0]].append(one_run(n, src, which, r))
        os.remove(src)
        same_out = all(a["out"] == m["out"] for a, m in zip(res["ast"], res["mir"]))
        loads = [x for e in res.values() for run in e for x in run["loads"]]
        final = all(x < LOAD_MAX for x in loads)
        print(f"\n## size {n} lines{sizes_note}")
        print(f"program stdout equal between the two builds in every run: {same_out}")
        print(f"1-minute load average before and after every run: min {min(loads):.2f}, max {max(loads):.2f} ({len(loads)} reads)")
        rows = {}
        for name, _ in EMITTERS:
            rr = res[name]
            ser, par = stats([x["serial"] for x in rr]), stats([x["par"] for x in rr])
            by = rr[0]["bytes"]
            rows[name] = (by, ser, par)
            print(f"{name}: bytes (m*.c, main.c, rt.h) {by}; units {rr[0]['units']}; "
                  f"serial clean build median {ser[0]:.1f} s (range {ser[1]:.1f} to {ser[2]:.1f}); "
                  f"{PAR_JOBS} workers median {par[0]:.1f} s (range {par[1]:.1f} to {par[2]:.1f}); "
                  f"emit median {statistics.median([x['emit'] for x in rr]):.2f} s")
        ratio_bytes = rows["mir"][0] / rows["ast"][0]
        ratio_serial = rows["mir"][1][0] / rows["ast"][1][0]
        ratio_par = rows["mir"][2][0] / rows["ast"][2][0]
        print(f"ratio MIR over AST: bytes {ratio_bytes:.3f}; serial clean build {ratio_serial:.3f}; {PAR_JOBS}-worker clean build {ratio_par:.3f}")
        print(f"bar (a) bytes ratio at most {BYTES_RATIO_MAX}: {'holds' if ratio_bytes <= BYTES_RATIO_MAX else 'misses'}")
        b_holds = rows["mir"][1][0] <= SERIAL_S_MAX
        print(f"bar (b) MIR serial clean build at most {SERIAL_S_MAX} s: {'holds' if b_holds else 'misses'} ({rows['mir'][1][0]:.1f} s)")
        print("bar (c) signature-edit rebuild at -j12 at most 5 s: not measured here (B-355)")
        label = "FINAL" if final else "NON-FINAL"
        print(f"reading: {label} (FINAL needs every load read under {LOAD_MAX})")
        if n == 100000 and final:
            verdict_lines.append("R3: trigger not fired" if b_holds else "R3: trigger fires")
        else:
            verdict_lines.append("R3: undecided (NON-FINAL)")
    print("\n" + verdict_lines[-1])
    shutil.rmtree(WORK, ignore_errors=True)


if __name__ == "__main__":
    main()
