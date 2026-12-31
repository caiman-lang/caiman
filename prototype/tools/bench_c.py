#!/usr/bin/env python3
"""C backend compile-budget bench (split emission, DECISIONS-free measurement).

Builds the release binary, generates `--c-subset` programs of 1k, 10k and 100k lines, and measures per size,
RUNS times each (one process at a time unless stated):
  (a) front end: `caiman-proto --time-front` (parse + check, lex is inside parse).
  (b) split emission: wall time of the whole `--emit-c-split` process (includes the front end).
      emit-only estimate = (b) - (a), per run.
  (c) clean build, SERIAL: `gcc -O2 -c` of every chunk and main.c, one at a time, then `gcc` link. Primary.
      clean build, PARALLEL: the same compiles with 12 workers, then link. Reported separately.
      monolithic: `--emit-c` single file (emit wall reported too), then one `gcc -O2` compile and link.
  (d) incremental: two series. Each run restores a copy of the baseline snapshot (sources and objects),
      generates the program with `--mutate K` (K = a function near the middle, series A; near a fifth of
      the file, series B), re-runs `--emit-c-split` into the same directory, detects changed files by SHA-256,
      recompiles only the changed chunks with `gcc -O2 -c`, relinks. The timed sequence is emit + hash +
      compile + link; front and emit-only are estimates from a separate `--time-front` run.
Every run that changes files reports the changed-file list. A single subprocess over TIMEOUT_S ends the
bench and the table shows the numbers so far.

Raw per-run lines go to scratch/c_raw.txt. Generated sources and objects go to scratch/c_bench_work/ and are
deleted at the end. The table goes to stdout.
Usage: python3 prototype/tools/bench_c.py > prototype/tools/c_results.txt
"""
import concurrent.futures
import hashlib
import os
import re
import shutil
import statistics
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
PROTO = os.path.join(ROOT, "prototype")
SCRATCH = os.path.join(ROOT, "scratch")
WORK = os.path.join(SCRATCH, "c_bench_work")
RAW = os.environ.get("BENCH_RAW", os.path.join(SCRATCH, "c_raw.txt"))  # output path only; the protocol is unchanged
BIN = os.path.join(PROTO, "target", "release", "caiman-proto")
GEN = os.path.join(PROTO, "tools", "gen.py")
CC = "gcc"
SIZES = [int(x) for x in os.environ.get("BENCH_SIZES", "1000,10000,100000").split(",")]
RUNS = 5
CHUNK_FNS = 280          # about 2,000 source lines per chunk at 100k (about 50 chunks)
PAR_JOBS = 12
TIMEOUT_S = 600


class Stop(Exception):
    """A single command passed TIMEOUT_S: the bench ends and reports what it has."""


raw_lines = []


def log(line):
    raw_lines.append(line)
    with open(RAW, "a") as f:
        f.write(line + "\n")


def timed(cmd, cwd=None):
    """Run one command; return (elapsed seconds, stdout). A failing command aborts the bench."""
    t = time.perf_counter()
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=TIMEOUT_S)
    except subprocess.TimeoutExpired:
        raise Stop(f"command over {TIMEOUT_S} s: {' '.join(cmd)}")
    el = time.perf_counter() - t
    if p.returncode != 0:
        raise SystemExit(f"failed ({p.returncode}): {' '.join(cmd)}\n{p.stderr[:2000]}")
    return el, p.stdout


def stats(xs):
    mean = statistics.fmean(xs)
    rsd = (statistics.stdev(xs) / mean * 100.0) if len(xs) > 1 and mean else 0.0
    return statistics.median(xs), min(xs), max(xs), rsd


def sha(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def units(dirpath):
    """Compile units of a split build: m<k>.c in order, then main.c."""
    ms = sorted((f for f in os.listdir(dirpath) if re.fullmatch(r"m\d+\.c", f)), key=lambda f: int(f[1:-2]))
    return ms + ["main.c"]


def snapshot_hashes(dirpath):
    return {f: sha(os.path.join(dirpath, f)) for f in os.listdir(dirpath) if f.endswith((".c", ".h"))}


def compile_one(dirpath, unit):
    return timed([CC, "-O2", "-c", unit], cwd=dirpath)[0]


def link(dirpath, prog, objs):
    return timed([CC, "-o", prog] + objs + ["-lm"], cwd=dirpath)[0]


def gen(n, mutate, out):
    cmd = [sys.executable, GEN, "--lines", str(n), "--c-subset"]
    if mutate is not None:
        cmd += ["--mutate", str(mutate)]
    with open(out, "w") as f:
        p = subprocess.run(cmd, stdout=f, stderr=subprocess.PIPE, text=True)
    if p.returncode != 0:
        raise SystemExit(f"gen failed: {p.stderr}")


def mutate_candidates(n, src):
    """Function numbers whose header is near 1/2 and 1/5 of the file, nearest first."""
    lines = open(src).read().split("\n")
    hdr = [(i, int(m.group(1))) for i, l in enumerate(lines) for m in [re.match(r"fn f(\d+)\(", l)] if m]
    def near(target):
        return [k for _, k in sorted(hdr, key=lambda t: abs(t[0] - target))]
    return near(len(lines) // 2), near(len(lines) // 5)


def pick_mutation(n, src, cands, tag):
    """The first candidate for which gen.py --mutate succeeds (the body has an integer literal)."""
    for k in cands:
        probe = os.path.join(WORK, f"probe_{tag}.cm")
        p = subprocess.run([sys.executable, GEN, "--lines", str(n), "--c-subset", "--mutate", str(k)],
                           stdout=open(probe, "w"), stderr=subprocess.PIPE, text=True)
        if p.returncode == 0:
            return k
    raise SystemExit(f"no mutable function found for {tag}")


def front(src):
    _, out = timed([BIN, "--time-front", src])
    d = dict(kv.split("=", 1) for kv in out.split())
    return (int(d["parse_ns"]) + int(d["check_ns"])) / 1e6, int(d["lines"])


def bench_size(n):
    res = {}
    d = os.path.join(WORK, str(n))
    os.makedirs(d)
    src = os.path.join(d, "prog.cm")
    gen(n, None, src)
    lines = sum(1 for _ in open(src))
    if lines != n:
        raise SystemExit(f"generator produced {lines} lines for N={n}")

    # (a) front end, on the same program
    fe = []
    for r in range(1, RUNS + 1):
        ms, _ = front(src)
        fe.append(ms)
        log(f"size={n} series=front_ms run={r} value={ms:.3f}")
    res["front"] = fe

    # Baseline split emission into base/, timed (b) into a scratch directory of its own.
    base = os.path.join(d, "base")
    emit_t = []
    for r in range(1, RUNS + 1):
        tmp = os.path.join(d, "emit_tmp")
        shutil.rmtree(tmp, ignore_errors=True)
        el, _ = timed([BIN, "--emit-c-split", src, "--out-dir", tmp, "--chunk-fns", str(CHUNK_FNS)])
        emit_t.append(el * 1e3)
        log(f"size={n} series=split_emit_ms run={r} value={el * 1e3:.3f}")
    shutil.rmtree(tmp, ignore_errors=True)
    res["split_emit"] = emit_t
    res["emit_only"] = [e - f for e, f in zip(emit_t, fe)]
    timed([BIN, "--emit-c-split", src, "--out-dir", base, "--chunk-fns", str(CHUNK_FNS)])
    cu = units(base)
    res["n_units"] = len(cu)
    res["n_chunks"] = len(cu) - 1

    # (c) clean builds. Serial is primary; parallel and monolithic are separate series.
    ser, ser_cc, ser_link = [], [], []
    prog = os.path.join(base, "prog")
    for r in range(1, RUNS + 1):
        for f in os.listdir(base):
            if f.endswith(".o"):
                os.remove(os.path.join(base, f))
        per = [(u, compile_one(base, u)) for u in cu]
        t_cc = sum(t for _, t in per)
        t_link = link(base, prog, [u[:-2] + ".o" for u in cu])
        ser.append((t_cc + t_link) * 1e3)
        ser_cc.append(t_cc * 1e3)
        ser_link.append(t_link * 1e3)
        log(f"size={n} series=clean_serial_ms run={r} value={(t_cc + t_link) * 1e3:.3f} cc_ms={t_cc * 1e3:.3f} link_ms={t_link * 1e3:.3f} units_ms=" + ",".join(f"{u}:{t * 1e3:.0f}" for u, t in per))
    res["clean_serial"] = ser
    res["clean_serial_cc"] = ser_cc
    res["clean_serial_link"] = ser_link
    out_serial = subprocess.run([prog], capture_output=True).stdout
    interp = subprocess.run([BIN, src], capture_output=True, text=True).stdout
    interp_lines = [l for l in interp.split("\n") if l]
    got = [l for l in out_serial.decode().split("\n") if l]
    res["split_output_matches_interp"] = got == interp_lines
    log(f"size={n} check split_prog_stdout_equals_interpreter={res['split_output_matches_interp']}")

    par = []
    for r in range(1, RUNS + 1):
        for f in os.listdir(base):
            if f.endswith(".o"):
                os.remove(os.path.join(base, f))
        t = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(max_workers=PAR_JOBS) as ex:
            futs = [ex.submit(compile_one, base, u) for u in cu]
            for fu in futs:
                fu.result()
        t_link = link(base, prog, [u[:-2] + ".o" for u in cu])
        el = (time.perf_counter() - t) * 1e3
        par.append(el)
        log(f"size={n} series=clean_parallel_j{PAR_JOBS}_ms run={r} value={el:.3f} link_ms={t_link * 1e3:.3f}")
    res["clean_parallel"] = par

    # Baseline objects are the output of one serial clean build; the snapshot is copied before each incremental run.
    snap = os.path.join(d, "snap")
    for f in os.listdir(base):
        if f.endswith(".o"):
            os.remove(os.path.join(base, f))
    for u in cu:
        compile_one(base, u)
    link(base, prog, [u[:-2] + ".o" for u in cu])
    shutil.copytree(base, snap)
    base_hashes = snapshot_hashes(snap)

    # (d) incremental, two series.
    cand_mid, cand_fifth = mutate_candidates(n, src)
    for tag, cands in [("A_mid", cand_mid), ("B_fifth", cand_fifth)]:
        k = pick_mutation(n, src, cands, f"{n}_{tag}")
        mut = os.path.join(d, f"mut_{tag}.cm")
        gen(n, k, mut)
        interp_mut = [l for l in subprocess.run([BIN, mut], capture_output=True, text=True).stdout.split("\n") if l]
        rows = {"total": [], "front": [], "emit_only": [], "hash": [], "cc": [], "link": []}
        changed_log = []
        for r in range(1, RUNS + 1):
            work = os.path.join(d, f"work_{tag}")
            shutil.rmtree(work, ignore_errors=True)
            shutil.copytree(snap, work)
            fe_r, _ = front(mut)
            t_emit, _ = timed([BIN, "--emit-c-split", mut, "--out-dir", work, "--chunk-fns", str(CHUNK_FNS)])
            t0 = time.perf_counter()
            now = snapshot_hashes(work)
            changed = sorted(f for f in now if base_hashes.get(f) != now[f])
            t_hash = time.perf_counter() - t0
            if "rt.h" in changed or "main.c" in changed:
                to_build = units(work)
            else:
                to_build = [c for c in changed if c.startswith("m")]
            t_cc = sum(compile_one(work, u) for u in to_build)
            objs = [u[:-2] + ".o" for u in units(work)]
            t_link = link(work, os.path.join(work, "prog"), objs)
            total = (t_emit + t_hash + t_cc + t_link) * 1e3
            rows["total"].append(total)
            rows["front"].append(fe_r)
            rows["emit_only"].append(t_emit * 1e3 - fe_r)
            rows["hash"].append(t_hash * 1e3)
            rows["cc"].append(t_cc * 1e3)
            rows["link"].append(t_link * 1e3)
            changed_log.append(changed)
            log(f"size={n} series=incr_{tag}_ms run={r} value={total:.3f} front_ms={fe_r:.3f} emit_only_ms={t_emit * 1e3 - fe_r:.3f} hash_ms={t_hash * 1e3:.3f} cc_ms={t_cc * 1e3:.3f} link_ms={t_link * 1e3:.3f} mutate_K={k} changed={' '.join(changed)} compiled={len(to_build)}")
            if r == 1:
                got = [l for l in subprocess.run([os.path.join(work, "prog")], capture_output=True, text=True).stdout.split("\n") if l]
                ok = got == interp_mut
                log(f"size={n} check incr_{tag}_prog_stdout_equals_interpreter={ok}")
                res[f"incr_{tag}_output_ok"] = ok
            shutil.rmtree(work, ignore_errors=True)
        res[f"incr_{tag}"] = rows
        res[f"incr_{tag}_K"] = k
        res[f"incr_{tag}_changed"] = changed_log
    # Monolithic last, so that a slow single-file compile cannot cut the other series short.
    # Monolithic: emit-c (wall), then one gcc -O2 compile and link.
    mono_dir = os.path.join(d, "mono")
    os.makedirs(mono_dir)
    mono_c = os.path.join(mono_dir, "mono.c")
    mono_emit, mono_cc = [], []
    try:
        for r in range(1, RUNS + 1):
            el_e, _ = timed([BIN, "--emit-c", src, "-o", mono_c])
            el_c, _ = timed([CC, "-O2", "mono.c", "-o", "mono_prog", "-lm"], cwd=mono_dir)
            mono_emit.append(el_e * 1e3)
            mono_cc.append(el_c * 1e3)
            log(f"size={n} series=mono_emit_ms run={r} value={el_e * 1e3:.3f}")
            log(f"size={n} series=mono_cc_O2_ms run={r} value={el_c * 1e3:.3f}")
    except Stop as e:
        res["mono_note"] = str(e)
        log(f"size={n} series=mono_cc_O2 STOPPED: {e}")
    res["mono_emit"] = mono_emit
    res["mono_cc"] = mono_cc
    shutil.rmtree(mono_dir, ignore_errors=True)

    return res


def row(name, xs):
    med, lo, hi, rsd = stats(xs)
    return f"  {name:<46}{med:>12,.1f}{lo:>12,.1f}{hi:>12,.1f}{rsd:>8.2f}"


def table(n, res):
    head = f"  {'series (ms)':<46}{'median':>12}{'min':>12}{'max':>12}{'rsd %':>8}"
    out = [f"N = {n} lines (--c-subset), {RUNS} runs per series, CHUNK_FNS={CHUNK_FNS}, {res.get('n_chunks', '?')} chunks + rt.h + main.c", head]
    out.append(row("(a) front end, parse + check", res["front"]))
    out.append(row("(b) split emission, whole process", res["split_emit"]))
    out.append(row("    emit only (b - a, per run)", res["emit_only"]))
    out.append(row("(c) clean build, serial cc -O2 + link [primary]", res["clean_serial"]))
    out.append(row("    of which cc (sum of compiles)", res["clean_serial_cc"]))
    out.append(row("    of which link", res["clean_serial_link"]))
    out.append(row(f"(c') clean build, parallel -j{PAR_JOBS} + link", res["clean_parallel"]))
    if res["mono_emit"]:
        out.append(row("(c'') monolithic --emit-c wall (info)", res["mono_emit"]))
    if res["mono_cc"]:
        out.append(row("(c'') monolithic cc -O2 + link (one file)", res["mono_cc"]))
    if "mono_note" in res:
        out.append(f"    monolithic cc -O2 stopped: {res['mono_note']}")
    for tag, label in [("A_mid", "mid"), ("B_fifth", "one fifth")]:
        if f"incr_{tag}" not in res:
            out.append(f"(d) incremental {label}: not run (stopped)")
            continue
        r = res[f"incr_{tag}"]
        out.append(f"(d) incremental, mutate K={res[f'incr_{tag}_K']} ({label} of file): one-function change")
        out.append(row("    total: emit + hash + cc + link", r["total"]))
        out.append(row("      front end (est., separate run)", r["front"]))
        out.append(row("      emit only (est.)", r["emit_only"]))
        out.append(row("      hash", r["hash"]))
        out.append(row("      cc (changed chunks)", r["cc"]))
        out.append(row("      link", r["link"]))
        changed = res[f"incr_{tag}_changed"]
        sets = sorted({" ".join(c) for c in changed})
        out.append(f"    changed files per run: {' | '.join(sets)}")
        out.append(f"    prog stdout equals interpreter (mutated program, run 1): {res.get(f'incr_{tag}_output_ok')}")
    out.append(f"  split prog stdout equals interpreter: {res.get('split_output_matches_interp')}")
    return "\n".join(out)


def main():
    os.makedirs(SCRATCH, exist_ok=True)
    if os.path.exists(RAW):
        os.remove(RAW)
    subprocess.run(["cargo", "build", "--release"], cwd=PROTO, check=True, capture_output=True)
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(WORK)
    tables = []
    try:
        for n in SIZES:
            res = bench_size(n)
            tables.append(table(n, res))
    except Stop as e:
        tables.append(f"STOPPED: {e}")
    finally:
        shutil.rmtree(WORK, ignore_errors=True)
    print("\n\n".join(tables))


if __name__ == "__main__":
    main()
