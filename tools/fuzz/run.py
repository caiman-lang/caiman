#!/usr/bin/env python3
"""Three-way differential, long-run, valgrind-corpus, and parser-fuzz driver (lanes 026, 146; B-506, B-072, B-464).

    python3 tools/fuzz/run.py --seeds 0..299 [--jobs N] [--budget SECONDS] [--keep DIR] [--no-c]
    python3 tools/fuzz/run.py --seeds 40000..60000 --jobs 6 --budget 6000 --wall-budget 7200 --rerun-timeouts --max-failures 10
    python3 tools/fuzz/run.py --valgrind-corpus [--per-mode 10] [--base-seed 148000] [--json FILE]
    python3 tools/fuzz/run.py --parsers [--parser-list json,frame,...] [--parser-count 200000] [--parser-corpus DIR]

Program fuzzing: for each seed, generate a program (tools/fuzz/gen.py), then run:
  1. the AST interpreter         caiman-proto FILE
  2. the MIR executor            caiman-proto --run-mir FILE
  3. the C backend, gcc -O0 and -O2, each with -fsanitize=address,undefined   caiman-proto --emit-c FILE -o X.c
Classes:
  agree            all engines equal
  expected-reject  the front end rejects the program (non-benign rejections become `rejects-valid`)
  rejects-valid    the front end rejects a program the generator believes valid
  bug-miscompile   stdout or status differs between engines (AST vs MIR vs C -O0 vs C -O2)
  bug-sanitizer    ASan or UBSan report in a C run
  bug-crash        a Rust panic or a signal in any engine, or `cgen:` internal errors other than `unsupported`
  unsupported      the C backend reports `cgen: unsupported`
  timeout          an engine exceeded its time limit
"""
import argparse
import collections
import concurrent.futures as cf
import hashlib
import json
import os
import random
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)
import gen  # noqa: E402

BIN = os.environ.get("CAIMAN_BIN") or os.environ.get("CAIMAN_PROTO") or os.path.join(ROOT, "prototype", "target", "release", "caiman-proto")
# The interpreter and the MIR executor are the oracle; CAIMAN_ORACLE_BIN points them at another build.
ORACLE = os.environ.get("CAIMAN_ORACLE_BIN", BIN)
_MAC_GCC = os.path.join(ROOT, "tools", "macos", "bin", "gcc")
CC = os.environ.get("CC") or (_MAC_GCC if sys.platform == "darwin" and os.path.isfile(_MAC_GCC) else "gcc")
SAN = ["-fsanitize=address,undefined", "-fno-sanitize-recover=undefined"]
T_RUN = 10
T_CC = 60


def _caiman_env(extra=None):
    env = dict(os.environ)
    env.setdefault("CAIMAN_STD_ROOT", os.path.join(ROOT, "std"))
    if extra:
        env.update(extra)
    return env


def sh(cmd, timeout, cwd=None, env=None):
    run_env = _caiman_env(env) if env is None else env
    try:
        p = subprocess.run(cmd, capture_output=True, timeout=timeout, cwd=cwd, env=run_env)
        return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        return "timeout", (e.stdout or b"").decode("utf-8", "replace"), (e.stderr or b"").decode("utf-8", "replace")


def denote(s):
    return s


def crashed(rc, err):
    if isinstance(rc, int) and (rc < 0 or rc in (101, 134, 139)):
        return True
    return "panicked at" in err or "internal compiler error" in err or "RUST_BACKTRACE" in err


def rejected(rc, out, err):
    return rc in (1, 2) and re.search(r"^error(\[E\d+\])?:", err, re.M) and "runtime error in" not in err


def failure_kind(err):
    m = re.search(r"runtime error in (?:riverflow \d+ \(`[^`]*`\)|`[^`]*`): (.*)", err)
    return m.group(1) if m else None


def compile_c(src, outdir, tag, opt, san):
    exe = os.path.join(outdir, "prog_" + tag)
    rc, out, err = sh([CC, opt, *(SAN if san else []), "-w", "-o", exe, src, "-lm"], T_CC)
    return rc, err, exe


# Every program is built once without sanitizers (-O0 and -O2 alternate by seed); every SAN_O0_EVERY-th
# seed also at -O0 and every SAN_O2_EVERY-th seed also at -O2 with ASan+UBSan.
C_EVERY = 1
SAN_O0_EVERY = int(os.environ.get("FUZZ_SAN_O0_EVERY", "8"))
SAN_O2_EVERY = int(os.environ.get("FUZZ_SAN_O2_EVERY", "40"))


def builds_for(seed):
    alt = (seed // C_EVERY) % 2 if seed is not None else 0
    b = [("O0", "-O0", False)] if alt == 0 else [("O2", "-O2", False)]
    if seed is not None and SAN_O0_EVERY and seed % SAN_O0_EVERY == 0:
        b.append(("O0s", "-O0", True))
    if seed is not None and SAN_O2_EVERY and seed % SAN_O2_EVERY == 0:
        b.append(("O2s", "-O2", True))
    return b


SAN_RE = re.compile(r"AddressSanitizer|LeakSanitizer|UndefinedBehaviorSanitizer|\.c:\d+:\d+: runtime error:")

# Seeded runs (B-506): sim programs run under three scheduler seeds, sched programs under sixteen; each seed runs
# the interpreter, the MIR executor and every compiled C build (with CAIMAN_SEED) and the outputs must agree.
SIM_SEEDS = (1, 2, 3)
SCHED_SEEDS = tuple(range(1, 17))
SEEDED_MODES = ("sim", "sched")


def strip_trace_hash(text):
    """The output of a seeded run without its `trace-hash:` lines (the only part the seeded engines may differ in)."""
    return "".join(line for line in text.splitlines(True) if not line.startswith("trace-hash:"))


def run_program(path, outdir, use_c=True, seed=None, builds=None, mode=None):
    """Runs the engines on one program file. Returns (cls, detail, info)."""
    exes = {}
    cls, detail, info = run_program_core(path, outdir, use_c, seed, builds, exes)
    if mode in SEEDED_MODES and cls in ("agree", "unsupported"):
        core = (cls, detail)
        cls, detail, info = run_seeded(path, outdir, mode, exes, info)
        if cls == "agree" and core[0] == "unsupported":
            cls, detail = core
    return cls, detail, info


def run_seeded(path, outdir, mode, exes, info):
    """Runs the program under each scheduler seed on interp, MIR, and compiled C builds in exes."""
    seeds = SIM_SEEDS if mode == "sim" else SCHED_SEEDS
    outs = set()
    env = _caiman_env()
    for sd in seeds:
        runs = {
            "interp": sh([ORACLE, "--seed", str(sd), path], T_RUN, env=env),
            "mir": sh([ORACLE, "--run-mir", "--seed", str(sd), path], T_RUN, env=env),
        }
        for tag, exe in exes.items():
            runs["c-" + tag] = sh([exe], T_RUN, cwd=outdir, env=dict(env, CAIMAN_SEED=str(sd)))
        if any(r[0] == "timeout" for r in runs.values()):
            return "timeout", "seeded s=%d" % sd, info
        ref = runs["interp"]
        outs.add(ref[1])
        bad = [name for name, r in runs.items() if (r[0], strip_trace_hash(r[1])) != (ref[0], strip_trace_hash(ref[1]))]
        san = [name for name, r in runs.items() if name.startswith("c-") and SAN_RE.search(r[2])]
        if san:
            return "bug-sanitizer", "seeded s=%d: %s: %s" % (sd, ", ".join(san), runs[san[0]][2].strip()[:300]), info
        if bad:
            return "bug-miscompile", "seeded s=%d: %s" % (sd, ", ".join(bad)), info
        if any(crashed(r[0], r[2]) for r in runs.values()):
            return "bug-crash", "seeded s=%d: a crash" % sd, info
    info["traces"] = len(outs)
    return "agree", "", info


def run_program_core(path, outdir, use_c, seed, builds, exes):
    """The engine comparison of run_program; compiled C executables go into exes."""
    info = {}
    env = _caiman_env()
    a_rc, a_out, a_err = sh([ORACLE, path], T_RUN, env=env)
    if a_rc == "timeout":
        return "timeout", "ast", info
    if crashed(a_rc, a_err):
        return "bug-crash", "ast: rc=%s %s" % (a_rc, a_err[-300:]), info
    if rejected(a_rc, a_out, a_err):
        code = re.search(r"error\[(E\d+)\]", a_err)
        info["code"] = code.group(1) if code else "none"
        msg = re.search(r"^error[^\n]*", a_err, re.M).group(0)
        info["msg"] = re.sub(r"`[^`]*`", "X", re.sub(r"\d+", "N", msg))
        m_rc, m_out, m_err = sh([ORACLE, "--run-mir", path], T_RUN, env=env)
        if not rejected(m_rc, m_out, m_err):
            return "bug-miscompile", "AST rejects, --run-mir does not (rc=%s)" % m_rc, info
        return "expected-reject", info["msg"], info
    info["fail"] = failure_kind(a_err)
    info["rc"] = a_rc
    m_rc, m_out, m_err = sh([ORACLE, "--run-mir", path], T_RUN, env=env)
    if m_rc == "timeout":
        return "timeout", "mir", info
    if crashed(m_rc, m_err):
        return "bug-crash", "mir: rc=%s %s" % (m_rc, m_err[-300:]), info
    if (a_rc, a_out, denote(a_err)) != (m_rc, m_out, denote(m_err)):
        return "bug-miscompile", "ast vs mir: rc %s/%s stdout %s stderr %s" % (
            a_rc, m_rc, "same" if a_out == m_out else "DIFF", "same" if denote(a_err) == denote(m_err) else "DIFF"), info
    o_rc, o_out, o_err = sh([ORACLE, "--run-mir", path], T_RUN, env=dict(env, CAIMAN_MIR_OPT="1"))
    if o_rc != "timeout" and (a_rc, a_out, denote(a_err)) != (o_rc, o_out, denote(o_err)):
        return "bug-miscompile", "ast vs mir-opt: rc %s/%s" % (a_rc, o_rc), info
    try:
        with open(path) as fh:
            feats = fh.readline()
    except OSError:
        feats = ""
    if "spawn" in feats or "channel" in feats:
        for sd in (1, 7):
            x = sh([ORACLE, "--seed", str(sd), path], T_RUN, env=env)
            y = sh([ORACLE, "--run-mir", "--seed", str(sd), path], T_RUN, env=env)
            if x[0] == "timeout" or y[0] == "timeout":
                break
            if (x[0], x[1], denote(x[2])) != (y[0], y[1], denote(y[2])):
                return "bug-miscompile", "ast vs mir under --seed %d" % sd, info
    if not use_c:
        return "agree", "", info
    c_src = os.path.join(outdir, "prog.c")
    e_rc, e_out, e_err = sh([BIN, "--emit-c", path, "-o", c_src], T_CC, env=env)
    if e_rc != 0:
        if "cgen: unsupported" in e_err:
            return "unsupported", e_err.strip()[-200:], info
        if crashed(e_rc, e_err):
            return "bug-crash", "emit-c: %s" % e_err[-300:], info
        return "bug-crash", "emit-c failed on an accepted program: %s" % (e_err.strip()[-300:] or e_out[-300:]), info
    runs = {}
    for tag, opt, san in (builds if builds is not None else builds_for(seed)):
        c_rc, c_err, exe = compile_c(c_src, outdir, tag, opt, san)
        if c_rc == "timeout":
            return "timeout", "gcc %s" % opt, info
        if c_rc != 0:
            return "bug-crash", "gcc %s failed: %s" % (opt, c_err.strip()[-300:]), info
        r_rc, r_out, r_err = sh([exe], T_RUN, cwd=outdir, env=dict(env, ASAN_OPTIONS="detect_leaks=1"))
        if r_rc == "timeout":
            return "timeout", "c " + opt, info
        runs[tag] = (r_rc, r_out, r_err)
        exes[tag] = exe
        if SAN_RE.search(r_err):
            return "bug-sanitizer", "%s %s: %s" % (tag, opt, r_err.strip()[:300]), info
        if isinstance(r_rc, int) and r_rc < 0:
            return "bug-crash", "c %s died with signal %d" % (opt, -r_rc), info
        if (r_rc, r_out) != (a_rc, a_out):
            return "bug-miscompile", "ast vs c %s%s: rc %s/%s stdout %s" % (opt, " san" if san else "", a_rc, r_rc, "same" if r_out == a_out else "DIFF"), info
    return "agree", "", info


MUTANT_CODES = {"use_after_move": "E0102", "assign_let": "E0112", "mutate_borrow": "E0113", "alias_var": "E1409", "missing_effect": "E0301",
                "pkg_hidden": "E1501", "pkg_no_depends": "E1502", "pkg_layer": "E1504", "move_in_loop": "E0114", "slice_then_mutate": "E0118",
                "mix_widths": "E1401", "const_overflow": "E0505", "unknown_name": "E1402", "wrong_arity": "E1403", "use_after_send": "E0102",
                "bad_return_type": "E1401", "resource_unclosed": "E0107", "resource_use_after_close": "E0107", "move_borrow_param": "E0106",
                "send_cell": "E0202", "escape_slice": "E0113", "scope_exit_use": "E1402", "nonexhaustive_match": "E1407", "arena_escape": "E0202",
                "var_arg_not_var": "E0113", "moved_in_branch": "E0102", "lent_then_change_arg": "E0118"}


def run_mutant(path, mutant=None):
    """A mutant carries one rule violation; every engine's front end must reject it."""
    env = _caiman_env()
    a_rc, a_out, a_err = sh([ORACLE, path], T_RUN, env=env)
    if crashed(a_rc, a_err):
        return "bug-crash", "ast: rc=%s %s" % (a_rc, a_err[-300:]), {}
    if rejected(a_rc, a_out, a_err):
        m_rc, m_out, m_err = sh([ORACLE, "--run-mir", path], T_RUN, env=env)
        if not rejected(m_rc, m_out, m_err):
            return "bug-accepts-unsound", "AST rejects, --run-mir accepts", {}
        codes = re.findall(r"error\[(E\d+)\]", a_err)
        want = MUTANT_CODES.get(mutant)
        if want and want not in codes:
            return "mutant-masked", "rejected for another reason: %s" % ",".join(codes[:3]), {"code": "other"}
        return "mutant-rejected", want or "no code", {"code": want or "none"}
    return "bug-accepts-unsound", "the checker accepts a program with a rule violation (rc=%s)" % a_rc, {}


def one(seed, keep, use_c, mutants=False, mode=None):
    tmp_root = os.environ.get("FUZZ_TMP", os.path.join(ROOT, "scratch", "fuzz_tmp"))
    os.makedirs(tmp_root, exist_ok=True)
    d = tempfile.mkdtemp(prefix="fz_%d_" % seed, dir=tmp_root)
    try:
        try:
            src = gen.write(seed, d, mutants, mode)
        except RecursionError:
            return seed, "bug-generator", "generator recursion", {}, [], 0.0
        feats = re.match(r"// features: (.*)", src)
        feats = feats.group(1).split(",") if feats and feats.group(1) else []
        t0 = time.time()
        if mutants:
            m = re.search(r"// mutant: (\w+)", src)
            mname = m.group(1) if m else "?"
            cls, detail, info = run_mutant(os.path.join(d, "main.cm"), mname)
            info["mutant"] = mname
        else:
            cls, detail, info = run_program(os.path.join(d, "main.cm"), d, use_c and seed % C_EVERY == 0, seed, mode=mode)
        dt = time.time() - t0
        if cls.startswith("bug") or cls == "timeout" or (cls == "expected-reject" and not benign_reject(info)):
            if cls == "expected-reject":
                cls = "rejects-valid"
            if keep:
                kd = os.path.join(keep, str(seed))
                os.makedirs(kd, exist_ok=True)
                subprocess.run(["cp", "-r", os.path.join(d, "main.cm"), kd], check=False)
                for sub_dir in ("lib", "app"):
                    if os.path.isdir(os.path.join(d, sub_dir)):
                        subprocess.run(["cp", "-r", os.path.join(d, sub_dir), kd], check=False)
                with open(os.path.join(kd, "detail.txt"), "w") as f:
                    f.write("%s\n%s\n" % (cls, detail))
        info["mode"] = mode or "default"
        return seed, cls, detail, info, feats, dt
    finally:
        subprocess.run(["rm", "-rf", d], check=False)


BENIGN = ()


def benign_reject(info):
    return info.get("code") in BENIGN


def parse_range(s):
    a, b = s.split("..")
    return range(int(a), int(b) + 1)


# ---------------- B-464: Valgrind (-DRT_NO_FRAME_POOL) & long-run helpers ----------------

VG_CMD = ["valgrind", "-q", "--error-exitcode=99", "--leak-check=full", "--errors-for-leak-kinds=definite"]
VG_ERR_RE = re.compile(r"==\d+== (Invalid|Conditional|Use of uninit|Mismatched|.*definitely lost)")


def classify_valgrind(v_rc, v_out, v_err, a_rc, a_out):
    if v_rc == "timeout":
        return "timeout", "valgrind"
    if v_rc == 99 or ("==" in v_err and VG_ERR_RE.search(v_err)):
        lines = "\n".join(line for line in v_err.splitlines() if line.startswith("=="))
        return "valgrind-error", lines[:400]
    if (v_rc, v_out) != (a_rc, a_out):
        return "differs", "rc %s/%s stdout %s" % (a_rc, v_rc, "same" if v_out == a_out else "DIFF")
    return "clean", ""


def collect_valgrind_corpus(per_mode=10, base_seed=148000, corpus_dir=None):
    items = []
    fixed = corpus_dir or os.path.join(ROOT, "prototype", "tests", "fuzz_corpus", "fixed")
    if os.path.isdir(fixed):
        for f in sorted(os.listdir(fixed)):
            if f.endswith(".cm"):
                items.append(("corpus/" + f, os.path.join(fixed, f), None, None))
    if per_mode > 0:
        for mi, mode in enumerate((None,) + gen.MODES):
            for k in range(per_mode):
                s = base_seed + 100 * mi + k
                items.append(("%s/%d" % (mode or "default", s), None, s, mode))
    return items


def check_valgrind_program(path, work, use_valgrind=True):
    env = _caiman_env()
    a_rc, a_out, a_err = sh([BIN, path], 60, env=env)
    if a_rc == "timeout":
        return "timeout", "interpreter"
    if re.search(r"^error(\[E\d+\])?:", a_err, re.M) and "runtime error in" not in a_err:
        return "rejected", a_err.strip().splitlines()[0][:120]
    c = os.path.join(work, "prog.c")
    e_rc, _, e_err = sh([BIN, "--emit-c", path, "-o", c], 120, env=env)
    if e_rc != 0:
        return ("unsupported" if "cgen: unsupported" in e_err else "emit-fail"), e_err.strip()[-120:]
    exe = os.path.join(work, "prog")
    g_rc, _, g_err = sh([CC, "-O0", "-g", "-DRT_NO_FRAME_POOL", "-w", "-o", exe, c, "-lm"], 300, env=env)
    if g_rc != 0:
        return "gcc-fail", g_err.strip()[-120:]
    cmd = (VG_CMD + [exe]) if use_valgrind else [exe]
    v_rc, v_out, v_err = sh(cmd, 600 if use_valgrind else T_RUN, cwd=work, env=env)
    return classify_valgrind(v_rc, v_out, v_err, a_rc, a_out)


def run_valgrind_corpus(per_mode=10, base_seed=148000, corpus_dir=None, json_path=None, use_valgrind=True):
    tmp_root = os.environ.get("FUZZ_TMP", os.path.join(ROOT, "scratch", "fuzz_tmp"))
    os.makedirs(tmp_root, exist_ok=True)
    vg_ver = "skipped"
    if use_valgrind:
        if shutil.which("valgrind"):
            vg_ver = subprocess.run(["valgrind", "--version"], capture_output=True, text=True).stdout.strip()
        else:
            use_valgrind = False
            vg_ver = "not-installed"
    items = collect_valgrind_corpus(per_mode=per_mode, base_seed=base_seed, corpus_dir=corpus_dir)
    results = {}
    for name, path, seed, mode in items:
        work = tempfile.mkdtemp(prefix="vg_", dir=tmp_root)
        try:
            src = os.path.join(work, "main.cm")
            if path is None:
                gen.write(seed, work, False, mode)
            else:
                shutil.copy(path, src)
            cls, detail = check_valgrind_program(src, work, use_valgrind=use_valgrind)
        finally:
            shutil.rmtree(work, ignore_errors=True)
        results[name] = [cls, detail]
    counts = {}
    for cls, _ in results.values():
        counts[cls] = counts.get(cls, 0) + 1
    gcc_ver = subprocess.run([CC, "--version"], capture_output=True, text=True).stdout.splitlines()[0]
    summary = {
        "kind": "valgrind-corpus",
        "counts": counts,
        "programs": results,
        "valgrind": vg_ver,
        "gcc": gcc_ver,
        "flags": "-O0 -g -DRT_NO_FRAME_POOL",
    }
    if json_path:
        os.makedirs(os.path.dirname(os.path.abspath(json_path)), exist_ok=True)
        with open(json_path, "w") as f:
            json.dump(summary, f, indent=1, sort_keys=True)
    return summary


# ---------------- B-072: Byte-level mutation fuzzer for broker wire & std parsers ----------------

CLIENT_ID = b"fz"
TOPIC = "events"


def crc32c(data):
    """CRC-32C (Castagnoli) matching Kafka record batches and runtime/rt_crc.h."""
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if (crc & 1) else 0)
    return crc ^ 0xFFFFFFFF


def _be(fmt, *vals):
    return struct.pack(">" + fmt, *vals)


def _nstr(s):
    if s is None:
        return _be("h", -1)
    b = s.encode("utf-8")
    return _be("h", len(b)) + b


def _nbytes(b):
    if b is None:
        return _be("i", -1)
    return _be("i", len(b)) + b


def _varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _zigzag(n):
    return (n << 1) ^ (n >> 63)


def _record_batch(values, base_offset=0):
    recs = bytearray()
    for i, val in enumerate(values):
        body = bytearray()
        body.append(0)
        body += _varint(_zigzag(i * 10))
        body += _varint(_zigzag(i))
        body += _varint(_zigzag(-1))
        body += _varint(_zigzag(len(val)))
        body += val
        body += _varint(0)
        recs += _varint(len(body)) + body
    tail = (
        _be("h", 0)
        + _be("i", len(values) - 1)
        + _be("q", 1700000000000)
        + _be("q", 1700000000000 + len(values) * 10)
        + _be("q", -1)
        + _be("h", -1)
        + _be("i", -1)
        + _be("i", len(values))
        + bytes(recs)
    )
    after_len = b"\xff\xff\xff\xff\x02" + _be("I", crc32c(tail)) + tail
    return _be("q", base_offset) + _be("i", len(after_len)) + after_len


def _request_frame(api_key, api_ver, corr, body, client_id=CLIENT_ID):
    msg = _be("hhi", api_key, api_ver, corr) + _be("h", len(client_id)) + client_id + body
    return _be("i", len(msg)) + msg


def broker_frames():
    batch = _record_batch([b"alpha", b"beta"], base_offset=0)
    batch1 = _record_batch([b"gamma"], base_offset=0)
    api_versions = _request_frame(18, 0, 1, b"")
    meta = [
        _request_frame(3, 1, 2, _be("i", 1) + _nstr(TOPIC)),
        _request_frame(3, 1, 3, _be("i", 0)),
    ]
    produce_body = (
        _nstr(None) + _be("h", -1) + _be("i", 5000) + _be("i", 1) + _nstr(TOPIC)
        + _be("i", 1) + _be("i", 0) + _nbytes(batch)
    )
    produce = [
        _request_frame(0, 3, 5, produce_body),
        _request_frame(0, 3, 6, _nstr(None) + _be("h", 1) + _be("i", 1000) + _be("i", 1) + _nstr(TOPIC)
                       + _be("i", 1) + _be("i", 0) + _nbytes(batch1)),
    ]
    fetch_body = (
        _be("i", -1) + _be("i", 0) + _be("i", 1) + _be("i", 1 << 20) + struct.pack(">b", 0)
        + _be("i", 1) + _nstr(TOPIC) + _be("i", 1) + _be("i", 0) + struct.pack(">q", 0) + _be("i", 1 << 20)
    )
    fetch = [
        _request_frame(1, 4, 7, fetch_body),
        _request_frame(1, 4, 8, _be("i", -1) + _be("i", 500) + _be("i", 1) + _be("i", 4096) + b"\x00"
                       + _be("i", 1) + _nstr(TOPIC) + _be("i", 1) + _be("i", 0) + struct.pack(">q", 0) + _be("i", 4096)),
    ]
    return {"meta": [api_versions] + meta, "produce": produce, "fetch": fetch}


def broker_frame_seeds():
    f = broker_frames()
    return f["meta"] + f["produce"] + f["fetch"]


def broker_header_region(seed):
    return (0, 4 + 10 + len(CLIENT_ID))


def kafka_responses():
    entries = [(0, 0, 3), (1, 0, 4), (3, 0, 1), (18, 0, 0)]
    av = _be("h", 0) + _be("i", len(entries))
    for key, lo, hi in entries:
        av += _be("hhh", key, lo, hi)
    md = (
        _be("i", 1) + _be("i", 0) + _nstr("127.0.0.1") + _be("i", 9092) + _nstr(None)
        + _be("i", 0)
        + _be("i", 1) + _be("h", 0) + _nstr(TOPIC) + struct.pack(">b", 0)
        + _be("i", 1) + _be("h", 0) + _be("i", 0) + _be("i", 0)
        + _be("i", 1) + _be("i", 0) + _be("i", 1) + _be("i", 0)
    )
    pr = _be("i", 1) + _nstr(TOPIC) + _be("i", 1) + _be("i", 0) + _be("h", 0) + struct.pack(">q", 0) + struct.pack(">q", -1) + _be("i", 0)
    batch = _record_batch([b"v1", b"v22"], base_offset=0)
    ft = _be("i", 1) + _be("i", 1) + _nstr(TOPIC) + _be("i", 1) + _be("i", 0) + _be("h", 0) + struct.pack(">q", 2) + struct.pack(">q", 2) + _be("i", 0) + _nbytes(batch)
    return {
        "api_versions": _be("i", 7) + av,
        "metadata": _be("i", 7) + md,
        "produce": _be("i", 7) + pr,
        "fetch": _be("i", 7) + ft,
    }


JSON_DOCS = [
    b'{"a":[1,2,{"b":null}],"c":"\\u00e9\\ud83d\\ude00","d":-1.5e10,"e":true}',
    b"[]",
    b"{}",
    b'"plain string"',
    b'"esc \\" \\\\ \\/ \\b \\f \\n \\r \\t"',
    b"12345678901234567890",
    b"-0.25",
    b"0",
    b"[[[[1]]]]",
    b'{"k":{"k":{"k":[true,false,null]}}}',
    b"[1e308, -0, 2.5E-3, 0.0]",
    b'  {"sp" :  [ 1 , 2 ] }  ',
    '{"u":"héllo 世界"}'.encode("utf-8"),
    b'[{"id":1,"name":"u1","tags":["t0","t1"],"amount":12.5},{"id":2,"name":"u2","tags":[],"amount":0}]',
]

JSONSTREAM_DOCS = JSON_DOCS + [
    b'1 2 {"x":1}\n[3]\n"s"',
    b'{"a":1}\n{"a":2}\n{"a":3}\n',
]


def frame_seeds():
    bodies = [b"", b"a", b"hello world", bytes(range(40)), b"x" * 300]
    fr32 = b"".join(_be("I", len(b)) + b for b in bodies)
    frv = b"".join(_varint(len(b)) + b for b in bodies)
    frs = b"".join(_be("H", len(b)) + b for b in bodies if len(b) < 65536)
    frc = b"".join(_be("I", len(b)) + _be("I", crc32c(b)) + b for b in bodies)
    recs = [(b"k", b"v"), (b"", b"value"), (b"key2", b""), (b"k3", bytes(range(20)))]
    frr = b"".join(_varint(len(_varint(len(k)) + k + v)) + _varint(len(k)) + k + v for k, v in recs)
    return {"fr32": fr32, "frv": frv, "frs": frs, "frc": frc, "frr": frr}


EXTREME_U8 = [0, 1, 2, 0x20, 0x22, 0x5C, 0x7F, 0x80, 0xFF]
EXTREME_I16 = [0, 1, -1, 127, 128, 255, 32767, -32768]
EXTREME_I32 = [0, 1, -1, 2, 255, 256, 65535, 65536, 0x7FFFFFFF, -0x80000000, 1 << 24, 1 << 30]
INTERESTING_TOKENS = [b'"', b"\\", b"{", b"}", b"[", b"]", b":", b",", b"null", b"true", b"false", b"-1", b"1e999", b"\\u", b"\x00", b"\xff"]


def mutate_bytes(rng, seed_list, region_of=None):
    """Deterministic byte-level mutator; when region_of is given, keeps edits inside [lo, hi)."""
    seed = rng.choice(seed_list)
    b = bytearray(seed)
    lo, hi = region_of(seed) if region_of else (0, len(b))
    lo = max(0, min(lo, len(b)))
    hi = max(lo, min(hi, len(b)))
    ops = rng.choice([1, 1, 2, 3, 4])
    for _ in range(ops):
        if lo >= hi:
            if region_of is None:
                b.append(rng.choice(EXTREME_U8))
                hi = len(b)
            continue
        k = rng.randrange(9)
        pos = rng.randrange(lo, hi)
        if k == 0:
            b[pos] ^= 1 << rng.randrange(8)
        elif k == 1:
            b[pos] = rng.choice(EXTREME_U8) if rng.random() < 0.5 else rng.randrange(256)
        elif k == 2 and pos + 2 <= hi:
            b[pos:pos + 2] = struct.pack(">h", rng.choice(EXTREME_I16))
        elif k == 3 and pos + 4 <= hi:
            b[pos:pos + 4] = struct.pack(">i", rng.choice(EXTREME_I32))
        elif k == 4 and region_of is None:
            ins = rng.choice(INTERESTING_TOKENS) if rng.random() < 0.5 else bytes(rng.randrange(256) for _ in range(rng.choice([1, 4, 16])))
            b[pos:pos] = ins
            hi = len(b)
        elif k == 5 and region_of is None and len(b) > 1:
            n = rng.choice([1, 2, 4, 8])
            del b[pos:min(len(b), pos + n)]
            hi = len(b)
        elif k == 6 and region_of is None:
            b = b[:pos]
            hi = len(b)
        elif k == 7 and region_of is None and len(seed_list) > 1:
            other = rng.choice(seed_list)
            if other:
                a = rng.randrange(len(other))
                c = rng.randrange(a, min(len(other), a + 64) + 1)
                b[pos:pos] = other[a:c]
                hi = len(b)
        else:
            b[pos] = rng.randrange(256)
    return bytes(b)


def fix_broker_prefix(rng, data, region_of=None):
    """Half of the body-parser mutants get a valid u32 size prefix so mutations reach request headers/bodies."""
    if region_of is not None or len(data) < 4 or rng.random() >= 0.5:
        return data
    return struct.pack(">I", len(data) - 4) + data[4:]


def reduce_bytes(data, pred, max_tests=1500):
    """Shrinks a failing byte sequence via ddmin + tail truncation while pred(candidate) remains True."""
    calls = 0

    def check(cand):
        nonlocal calls
        if calls >= max_tests:
            return False
        calls += 1
        return bool(pred(bytes(cand)))

    cur = bytes(data)
    if not check(cur):
        return cur
    # 1. ddmin on byte chunks
    n = 2
    while len(cur) >= 2 and calls < max_tests:
        size = max(1, len(cur) // n)
        removed = False
        i = 0
        while i < len(cur) and calls < max_tests:
            cand = cur[:i] + cur[i + size:]
            if cand and check(cand):
                cur = cand
                removed = True
            else:
                i += size
        if not removed:
            if size == 1:
                break
            n = min(len(cur), n * 2)
        else:
            n = max(2, n - 1)
    # 2. try zeroing non-zero bytes if still large
    if len(cur) <= 256:
        b = bytearray(cur)
        for i in range(len(b)):
            if calls >= max_tests:
                break
            if b[i] != 0:
                orig = b[i]
                b[i] = 0
                if not check(b):
                    b[i] = orig
        cur = bytes(b)
    return cur


_ASAN_RE = re.compile(r"ERROR:\s*(AddressSanitizer|LeakSanitizer|UndefinedBehaviorSanitizer):\s*([^\n]+)")
_UBSAN_RE = re.compile(r"runtime error:\s*([^\n]+)")


def classify_parser_output(rc, text):
    if rc == "timeout":
        return "hang", "timeout"
    m = _ASAN_RE.search(text)
    if m:
        kind = m.group(2).split()[0].rstrip(":")
        return kind, m.group(0)[:200]
    m = _UBSAN_RE.search(text)
    if m:
        return "ubsan: " + m.group(1).split(":")[0].strip(), m.group(0)[:200]
    if "error: runtime error in" in text:
        return "caiman-runtime-failure", text.strip().splitlines()[-1][:200]
    if isinstance(rc, int) and rc < 0:
        return "signal-%d" % (-rc), "signal %d" % (-rc)
    if isinstance(rc, int) and rc != 0:
        return "exit-%d" % rc, text.strip().splitlines()[-1][:200] if text.strip() else "exit %d" % rc
    return None


def encode_parser_records(records):
    return b"".join(struct.pack(">IB", len(payload), pid) + payload for pid, payload in records)


def decode_parser_records(buf):
    pos = 0
    out = []
    while pos < len(buf):
        if pos + 5 > len(buf):
            raise ValueError("truncated record header")
        ln, pid = struct.unpack(">IB", buf[pos:pos + 5])
        pos += 5
        if pos + ln > len(buf):
            raise ValueError("truncated record payload")
        out.append((pid, buf[pos:pos + ln]))
        pos += ln
    return out


STD_PARSER_HARNESS_CM = """// Byte-level mutation fuzz harness for std parsers (B-072): json, jsonstream, frame, kafka.
import std.data;
import std.json;
import std.jsonstream;
import std.frame;
import std.kafka;

fn mix(a: Int, x: Int): Int {
    (a * 31 + x % 1000003 + 1000003) % 1000000007
}

fn i_verify(acc: Int): Bool {
    acc % 2 == 0
}

fn run_json(p: borrow Bytes): Int {
    if !js_valid(p) {
        return 1;
    }
    var acc = js_kind(p, 0) * 3 + js_bool_at(p, 0) + 5;
    if js_is_null(p, 0) {
        acc = mix(acc, 1);
    }
    acc = mix(acc, js_arr_len(p, 0));
    acc = mix(acc, js_obj_len(p, 0));
    match js_int_at(p, 0) {
        Some(v) => { acc = acc + v % 1000; },
        None => { acc = acc + 2; },
    }
    match js_float_at(p, 0) {
        Some(f) => { acc = acc + 1; },
        None => { acc = acc + 3; },
    }
    let s = js_str_get(p, 0);
    acc = mix(acc, bytes_len(s));
    var canon = bytes_new(0);
    if js_canon(p, 0, canon) {
        acc = mix(acc, bytes_len(canon));
    }
    acc
}

fn run_jsonstream(p: borrow Bytes, i: Int): Int {
    let n = bytes_len(p);
    let window = if i % 3 == 0 { 256 } else { 128 };
    var s = jsr_new(window, 64, i % 2 == 0);
    var out = bytes_new(0);
    var off = 0;
    var acc = 0;
    var zero_feeds = 0;
    var steps = 0;
    while true {
        steps = steps + 1;
        if steps > 4 * n + 200 {
            acc = mix(acc, 9999);
            break;
        }
        let ev = jsr_next(s);
        if ev == 0 {
            if off >= n {
                jsr_end(s);
            } else {
                let chunk = 1 + (i * 7 + off) % 19;
                var take = n - off;
                if take > chunk {
                    take = chunk;
                }
                let got = jsr_feed(s, p, off, take);
                off = off + got;
                if got == 0 {
                    zero_feeds = zero_feeds + 1;
                    if zero_feeds > 8 {
                        acc = mix(acc, 7777);
                        break;
                    }
                } else {
                    zero_feeds = 0;
                }
            }
        } else if ev == -1 || ev == 11 {
            break;
        } else {
            acc = mix(acc, ev);
            if ev == 5 || ev == 6 {
                if jsr_str_into(s, out) {
                    acc = mix(acc, bytes_len(out));
                }
                bytes_clear(out);
            }
            if ev == 7 {
                match jsr_int(s) {
                    Some(v) => { acc = acc + v % 1000; },
                    None => { acc = acc + 1; },
                }
            }
        }
    }
    acc = mix(acc, jsr_err(s) * 7);
    acc = mix(acc, jsr_offset(s) % 1000);
    acc = mix(acc, jsr_depth(s));
    acc
}

fn run_frame(p: borrow Bytes): Int {
    var acc = 0;
    var pos = 0;
    while pos < 4 {
        acc = mix(acc, fr32_size(p, pos));
        acc = mix(acc, fr32_next(p, pos));
        acc = mix(acc, frv_state(p, pos));
        acc = mix(acc, frv_size(p, pos));
        acc = mix(acc, frv_body_pos(p, pos));
        acc = mix(acc, frv_next(p, pos));
        acc = mix(acc, frs_size(p, pos));
        acc = mix(acc, frs_next(p, pos));
        acc = mix(acc, frc_size(p, pos));
        acc = mix(acc, frc_next(p, pos));
        acc = mix(acc, frr_key_len(p, pos));
        acc = mix(acc, frr_val_len(p, pos));
        acc = mix(acc, frr_key_pos(p, pos));
        acc = mix(acc, frr_val_pos(p, pos));
        acc = mix(acc, frr_next(p, pos));
        pos = pos + 1;
    }
    acc = mix(acc, fr32_count(p));
    acc = mix(acc, frv_count(p));
    if fr32_valid(p) {
        acc = mix(acc, 1);
    }
    if frv_valid(p) {
        acc = mix(acc, 2);
    }
    acc = mix(acc, bytes_len(fr32_get(p, 0)));
    acc = mix(acc, bytes_len(frv_get(p, 0)));
    acc = mix(acc, bytes_len(frc_get(p, 0)));
    acc
}

fn run_kafka(p: borrow Bytes, id: Int): Int {
    let n = bytes_len(p);
    var r = kf_res_new();
    var acc = kf_resp_corr(p, 0, n);
    if id == 3 {
        acc = mix(acc, kf_api_versions_parse(r, p, 0, n));
        acc = mix(acc, kf_err(r));
        acc = mix(acc, kf_av_error(r));
        acc = mix(acc, kf_av_count(r));
        acc = mix(acc, kf_api_max(r, p, 1));
        acc = mix(acc, kf_api_min(r, p, 1));
        acc = mix(acc, kf_api_max(r, p, 18));
    } else if id == 4 {
        acc = mix(acc, kf_metadata_parse(r, p, 0, n));
        acc = mix(acc, kf_err(r));
        acc = mix(acc, kf_md_brokers(r));
        acc = mix(acc, kf_md_controller(r));
        acc = mix(acc, kf_md_topics(r));
        acc = mix(acc, kf_md_topic_error(r));
        acc = mix(acc, kf_md_partitions(r));
        acc = mix(acc, kf_md_p0_error(r));
        acc = mix(acc, kf_md_leader(r));
        acc = mix(acc, kf_md_host_at(r));
        acc = mix(acc, kf_md_host_len(r));
        acc = mix(acc, kf_md_port(r));
    } else if id == 5 {
        acc = mix(acc, kf_produce_parse(r, p, 0, n));
        acc = mix(acc, kf_err(r));
        acc = mix(acc, kf_pr_topics(r));
        acc = mix(acc, kf_pr_error(r));
        acc = mix(acc, kf_pr_base(r));
        acc = mix(acc, kf_pr_throttle(r));
    } else {
        acc = mix(acc, kf_fetch_parse(r, p, 0, n));
        acc = mix(acc, kf_err(r));
        acc = mix(acc, kf_ft_topics(r));
        acc = mix(acc, kf_ft_error(r));
        acc = mix(acc, kf_ft_hw(r));
        acc = mix(acc, kf_ft_lso(r));
        acc = mix(acc, kf_ft_data_at(r));
        acc = mix(acc, kf_ft_data_len(r));
        acc = mix(acc, kf_ft_throttle(r));
        let dat = kf_ft_data_at(r);
        let dlen = kf_ft_data_len(r);
        if dat >= 0 && dlen > 0 {
            var s = kf_rec_new(p, dat, dlen, i_verify(acc));
            var key = bytes_new(0);
            var steps = 0;
            while true {
                steps = steps + 1;
                if steps > 100000 {
                    acc = mix(acc, 5555);
                    break;
                }
                let st = kf_rec_next(s);
                if st <= 0 {
                    break;
                }
                acc = mix(acc, kf_rec_offset(s));
                acc = mix(acc, kf_rec_timestamp(s));
                acc = mix(acc, kf_rec_header_count(s));
                if kf_rec_has_key(s) {
                    acc = mix(acc, kf_rec_key_into(s, key));
                    bytes_clear(key);
                }
                if kf_rec_has_value(s) {
                    acc = mix(acc, kf_rec_value_into(s, key));
                    bytes_clear(key);
                }
                if kf_rec_partial(s) {
                    acc = mix(acc, 1);
                }
            }
            acc = mix(acc, kf_rec_err(s));
            acc = mix(acc, kf_rec_err_offset(s));
        }
    }
    acc
}

fn dispatch(id: Int, p: borrow Bytes): Int {
    if id == 0 {
        run_json(p)
    } else if id == 1 {
        run_jsonstream(p, bytes_len(p))
    } else if id == 2 {
        run_frame(p)
    } else {
        run_kafka(p, id)
    }
}

fn read_all(all: var Bytes): Result[IoError, Int] with Disk, Suspend {
    var chunk = bytes_new(65536);
    while true {
        let n = stdin_read(chunk, 0, 65536)?;
        if n == 0 {
            break;
        }
        bytes_push_copy(all, chunk, 0, n);
    }
    Ok(bytes_len(all))
}

fn run(): Result[IoError, Int] with Disk, Suspend {
    var all = bytes_with_cap(1048576);
    let total = read_all(all)?;
    var pos = 0;
    var count = 0;
    var sum = 0;
    var bad = 0;
    while pos + 5 <= total {
        let len = bytes_get_be(all, pos, 4);
        let id = widen(bytes_get(all, pos + 4));
        if len < 0 || pos + 5 + len > total {
            bad = bad + 1;
            break;
        }
        var p = bytes_new(len);
        bytes_copy(p, 0, all, pos + 5, len);
        let r = dispatch(id, p);
        sum = (sum * 31 + r % 1000003 + 1000003) % 1000000007;
        count = count + 1;
        pos = pos + 5 + len;
    }
    if pos != total {
        bad = bad + 1;
    }
    print("records", count, "sum", sum, "bad", bad);
    Ok(count)
}

pub fn main() with Disk, Suspend {
    print(run());
}
"""

STD_PARSERS = {
    "json": 0,
    "jsonstream": 1,
    "frame": 2,
    "kafka.api_versions": 3,
    "kafka.metadata": 4,
    "kafka.produce": 5,
    "kafka.fetch": 6,
}
DEFAULT_PARSERS = ["broker_frame", "broker_meta", "broker_produce", "broker_fetch", "json", "jsonstream", "frame", "kafka"]
PARSER_SAN_ENV = _caiman_env({
    "ASAN_OPTIONS": "detect_leaks=0:abort_on_error=0:handle_segv=1:symbolize=1",
    "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
    "CAIMAN_TRACE": "off",
})


def _free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _send_broker_input(port, data, timeout=2.0):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    except OSError:
        return "refused"
    try:
        try:
            s.sendall(data)
        except OSError:
            pass
        try:
            s.shutdown(socket.SHUT_WR)
        except OSError:
            pass
        s.settimeout(timeout)
        while True:
            try:
                chunk = s.recv(65536)
            except socket.timeout:
                return "timeout"
            except OSError:
                return "closed"
            if not chunk:
                return "closed"
    finally:
        s.close()


_AV_MSG = struct.pack(">hhi", 18, 0, 1) + struct.pack(">h", 2) + b"fz"
_AV_FRAME = struct.pack(">i", len(_AV_MSG)) + _AV_MSG


def _broker_answers_api_versions(port, timeout=2.0):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    except OSError:
        return False
    try:
        s.sendall(_AV_FRAME)
        s.settimeout(timeout)
        head = b""
        while len(head) < 8:
            chunk = s.recv(8 - len(head))
            if not chunk:
                return False
            head += chunk
        return struct.unpack(">ii", head)[1] == 1
    except OSError:
        return False
    finally:
        s.close()


class _FuzzBroker:
    def __init__(self, binary, root, tag):
        self.binary, self.root, self.tag = binary, root, tag
        self.gen = 0
        self.proc = None
        self.port = None
        self.dir = None
        self.err_off = 0
        self.errf = None

    def _stderr_path(self):
        return os.path.join(self.dir, "stderr.txt")

    def start(self):
        self.gen += 1
        self.dir = os.path.join(self.root, "%s-%d" % (self.tag, self.gen))
        shutil.rmtree(self.dir, ignore_errors=True)
        os.makedirs(self.dir)
        self.port = _free_port()
        self.errf = open(self._stderr_path(), "wb")
        self.proc = subprocess.Popen(
            [self.binary, os.path.join(self.dir, "00000000000000000000.log"), str(self.port), "none", "5", "0"],
            stdout=subprocess.PIPE, stderr=self.errf, env=PARSER_SAN_ENV,
        )
        line = self.proc.stdout.readline().decode("utf-8", "replace")
        if not line.startswith("READY"):
            self.stop()
            raise RuntimeError("broker did not become ready: %r" % line)
        self.err_off = 0

    def stop(self):
        if self.proc is not None:
            if self.proc.poll() is None:
                self.proc.kill()
            self.proc.wait()
            if self.proc.stdout is not None:
                self.proc.stdout.close()
            self.proc = None
        if self.errf is not None:
            self.errf.close()
            self.errf = None

    def restart(self):
        self.stop()
        if self.dir:
            shutil.rmtree(self.dir, ignore_errors=True)
        self.start()

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def new_stderr(self):
        if not self.dir or not os.path.exists(self._stderr_path()):
            return ""
        with open(self._stderr_path(), "rb") as f:
            f.seek(self.err_off)
            chunk = f.read()
            self.err_off += len(chunk)
        return chunk.decode("utf-8", "replace")

    def run(self, data, timeout=2.0):
        st = _send_broker_input(self.port, data, timeout)
        text = self.new_stderr()
        if not self.alive():
            rc = self.proc.returncode
            found = classify_parser_output(rc, text) or ("exit-%d" % rc, "")
            return found[0], found[1], text[-4000:]
        if text:
            found = classify_parser_output(0, text)
            if found is not None:
                return found[0], found[1], text[-4000:]
        if st == "timeout":
            st2 = _send_broker_input(self.port, data, timeout)
            if st2 == "timeout" and not _broker_answers_api_versions(self.port, timeout):
                return "hang", "connection timed out and ApiVersions probe failed", self.new_stderr()[-4000:]
        return None


def _build_san_binary(src_path, name, build_dir, rebuild=False):
    os.makedirs(build_dir, exist_ok=True)
    binp = os.path.join(build_dir, name)
    if not rebuild and os.path.exists(binp) and os.path.getmtime(binp) >= os.path.getmtime(src_path):
        return binp
    c_path = os.path.join(build_dir, name + ".c")
    env = _caiman_env()
    subprocess.run([BIN, "--emit-c", src_path, "-o", c_path], check=True, env=env, capture_output=True, text=True)
    subprocess.run([CC, "-O1", "-g", *SAN, "-w", "-o", binp, c_path, "-lm"], check=True, env=env, capture_output=True, text=True)
    return binp


def _run_std_batch(binp, records, timeout=60):
    payload = encode_parser_records(records)
    try:
        p = subprocess.run([binp], input=payload, capture_output=True, timeout=timeout, env=PARSER_SAN_ENV)
        err = p.stderr.decode("utf-8", "replace")
        found = classify_parser_output(p.returncode, err)
        if found is None:
            return None
        return found[0], found[1], err[-4000:]
    except subprocess.TimeoutExpired as e:
        err = (e.stderr or b"").decode("utf-8", "replace")
        return "hang", "batch timeout (%ds)" % timeout, err[-4000:]


def _isolate_std_finding(binp, pid, batch, out_dir, corpus_dir, name, max_findings):
    findings = []
    for _, payload in batch:
        got = _run_std_batch(binp, [(pid, payload)], timeout=10)
        if got is not None:
            cls, detail, tail = got
            reduced = reduce_bytes(payload, lambda cand: _run_std_batch(binp, [(pid, cand)], timeout=10) is not None, max_tests=400)
            findings.append((cls, payload, reduced, detail, tail))
            if len(findings) >= max_findings:
                break
    return findings


def _save_parser_finding(out_dir, corpus_dir, parser_name, cls, raw, reduced, detail, tail):
    safe_cls = re.sub(r"[^\w.-]+", "_", cls).strip("_")[:60] or "unknown"
    digest = hashlib.sha1(raw).hexdigest()[:12]
    d = os.path.join(out_dir, parser_name, safe_cls)
    os.makedirs(d, exist_ok=True)
    raw_path = os.path.join(d, digest + ".bin")
    with open(raw_path, "wb") as f:
        f.write(raw)
    with open(os.path.join(d, digest + ".txt"), "w") as f:
        f.write("%s\n%s\n%s\n" % (cls, detail, tail))
    red_path = None
    if corpus_dir:
        cd = os.path.join(corpus_dir, parser_name, safe_cls)
        os.makedirs(cd, exist_ok=True)
        red_path = os.path.join(cd, hashlib.sha1(reduced).hexdigest()[:12] + ".bin")
        with open(red_path, "wb") as f:
            f.write(reduced)
    return {"class": cls, "raw": raw_path, "reduced": red_path, "raw_bytes": len(raw), "reduced_bytes": len(reduced), "detail": detail[:200]}


def run_parser_fuzz(
    parsers=None,
    count=2000,
    seed=146,
    jobs=4,
    out_dir=None,
    corpus_dir=None,
    build_dir=None,
    batch_size=2000,
    rebuild=False,
    json_path=None,
):
    parsers = list(parsers or DEFAULT_PARSERS)
    out_dir = out_dir or os.path.join(ROOT, "scratch", "fuzz_parsers", "findings")
    build_dir = build_dir or os.path.join(ROOT, "scratch", "fuzz_parsers", "build")
    os.makedirs(out_dir, exist_ok=True)
    os.makedirs(build_dir, exist_ok=True)

    expanded = []
    for p in parsers:
        if p == "kafka":
            expanded.extend(["kafka.api_versions", "kafka.metadata", "kafka.produce", "kafka.fetch"])
        else:
            expanded.append(p)

    need_std = any(p in STD_PARSERS for p in expanded)
    need_broker = any(p.startswith("broker_") for p in expanded)
    std_bin = None
    broker_bin = None
    if need_std:
        h_cm = os.path.join(build_dir, "std_parser_harness.cm")
        if rebuild or not os.path.exists(h_cm):
            with open(h_cm, "w") as f:
                f.write(STD_PARSER_HARNESS_CM)
        std_bin = _build_san_binary(h_cm, "std_parser_harness", build_dir, rebuild=rebuild)
    if need_broker:
        broker_bin = _build_san_binary(os.path.join(ROOT, "broker", "broker.cm"), "broker-asan", build_dir, rebuild=rebuild)

    f_seeds = frame_seeds()
    k_seeds = kafka_responses()
    std_seed_map = {
        "json": JSON_DOCS,
        "jsonstream": JSONSTREAM_DOCS,
        "frame": list(f_seeds.values()),
        "kafka.api_versions": [k_seeds["api_versions"]],
        "kafka.metadata": [k_seeds["metadata"]],
        "kafka.produce": [k_seeds["produce"]],
        "kafka.fetch": [k_seeds["fetch"]],
    }
    b_frames = broker_frames()
    broker_seed_map = {
        "broker_frame": (broker_frame_seeds(), broker_header_region),
        "broker_meta": (b_frames["meta"], None),
        "broker_produce": (b_frames["produce"], None),
        "broker_fetch": (b_frames["fetch"], None),
    }

    t0 = time.time()
    parser_stats = {}
    saved_findings = []

    # 1. std parser campaigns
    for pname in [p for p in expanded if p in STD_PARSERS]:
        pid = STD_PARSERS[pname]
        slist = std_seed_map[pname]
        rng = random.Random("%d:%s" % (seed, pname))
        batches = []
        rem = count
        while rem > 0:
            n = min(batch_size, rem)
            batches.append([(pid, mutate_bytes(rng, slist)) for _ in range(n)])
            rem -= n
        crashes = hangs = rt_fails = 0
        with cf.ThreadPoolExecutor(max_workers=max(1, jobs)) as ex:
            for batch, res in zip(batches, ex.map(lambda b: _run_std_batch(std_bin, b), batches)):
                if res is None:
                    continue
                for cls, raw, reduced, detail, tail in _isolate_std_finding(std_bin, pid, batch, out_dir, corpus_dir, pname, 5):
                    if cls == "hang":
                        hangs += 1
                    elif cls == "caiman-runtime-failure":
                        rt_fails += 1
                    else:
                        crashes += 1
                    saved_findings.append(_save_parser_finding(out_dir, corpus_dir, pname, cls, raw, reduced, detail, tail))
        parser_stats[pname] = {"inputs": count, "crashes": crashes, "hangs": hangs, "runtime_failures": rt_fails}

    # 2. broker wire parser campaigns
    for pname in [p for p in expanded if p.startswith("broker_")]:
        slist, region_of = broker_seed_map[pname]
        rng = random.Random("%d:%s" % (seed, pname))
        inputs = [fix_broker_prefix(rng, mutate_bytes(rng, slist, region_of=region_of), region_of) for _ in range(count)]
        crashes = hangs = rt_fails = 0
        broot = os.path.join(build_dir, "broker_runs")
        os.makedirs(broot, exist_ok=True)
        br = _FuzzBroker(broker_bin, broot, pname)
        br.start()
        try:
            prev = None
            for idx, data in enumerate(inputs):
                if not br.alive():
                    rc = br.proc.returncode
                    text = br.new_stderr()
                    found = classify_parser_output(rc, text) or ("exit-%d" % rc, "")
                    cls = "after-input-" + found[0]
                    crashes += 1
                    if prev is not None:
                        saved_findings.append(_save_parser_finding(out_dir, corpus_dir, pname, cls, prev, prev, "died after previous input", text[-4000:]))
                    br.restart()
                elif idx and idx % 5000 == 0:
                    br.restart()
                prev = data
                res = br.run(data, timeout=2.0)
                if res is not None:
                    cls, detail, tail = res
                    if cls == "hang":
                        hangs += 1
                    elif cls == "caiman-runtime-failure":
                        rt_fails += 1
                    else:
                        crashes += 1

                    def _repro(cand):
                        rb = _FuzzBroker(broker_bin, broot, pname + "_red")
                        rb.start()
                        try:
                            return rb.run(cand, timeout=2.0) is not None
                        finally:
                            rb.stop()
                            if rb.dir:
                                shutil.rmtree(rb.dir, ignore_errors=True)

                    reduced = reduce_bytes(data, _repro, max_tests=120)
                    saved_findings.append(_save_parser_finding(out_dir, corpus_dir, pname, cls, data, reduced, detail, tail))
                    br.restart()
        finally:
            br.stop()
        parser_stats[pname] = {"inputs": count, "crashes": crashes, "hangs": hangs, "runtime_failures": rt_fails}

    dt = round(time.time() - t0, 2)
    summary = {
        "kind": "parser-fuzz",
        "seed": seed,
        "seconds": dt,
        "total_inputs": sum(s["inputs"] for s in parser_stats.values()),
        "total_findings": len(saved_findings),
        "parsers": parser_stats,
        "findings": saved_findings,
        "corpus_dir": corpus_dir,
    }
    if json_path:
        os.makedirs(os.path.dirname(os.path.abspath(json_path)), exist_ok=True)
        with open(json_path, "w") as f:
            json.dump(summary, f, indent=1, sort_keys=True)
    return summary


def _loadavg():
    try:
        return [round(x, 2) for x in os.getloadavg()]
    except OSError:
        return None


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="0..299")
    ap.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 4) - 2))
    ap.add_argument("--budget", type=float, default=0, help="stop starting new programs after this many seconds")
    ap.add_argument("--wall-budget", type=float, default=0, help="overall wall-clock cap including timeout reruns")
    ap.add_argument("--rerun-timeouts", action="store_true", help="re-run any timeout seed once at jobs=1")
    ap.add_argument("--max-failures", type=int, default=0, help="stop submitting new seeds after N distinct failures (0=unlimited)")
    ap.add_argument("--keep", default=os.path.join(ROOT, "scratch", "fuzz_bugs"))
    ap.add_argument("--no-c", action="store_true")
    ap.add_argument("--c-every", type=int, default=1, help="build the C backend only for every N-th seed (the short gate run uses 12)")
    ap.add_argument("--mutants", action="store_true", help="rule-violation mutants: every one must be rejected")
    ap.add_argument("--mode", default=None, choices=gen.MODES, help="opt-in generator mode (gen.MODES); default: plain generator")
    ap.add_argument("--json", default=None)
    ap.add_argument("--fail-on-bug", action="store_true")
    # Valgrind (-DRT_NO_FRAME_POOL) corpus options (B-464)
    ap.add_argument("--valgrind-corpus", action="store_true", help="build fixed corpus + generated seeds with -DRT_NO_FRAME_POOL and run under valgrind")
    ap.add_argument("--per-mode", type=int, default=10)
    ap.add_argument("--base-seed", type=int, default=148000)
    ap.add_argument("--corpus-dir", default=None)
    ap.add_argument("--no-valgrind", action="store_true", help="compile and run -DRT_NO_FRAME_POOL binaries directly without valgrind")
    # Parser mutation fuzz options (B-072)
    ap.add_argument("--parsers", action="store_true", help="run byte-level mutation fuzzing on broker wire and std parsers under ASan+UBSan")
    ap.add_argument("--parser-list", default=",".join(DEFAULT_PARSERS))
    ap.add_argument("--parser-count", type=int, default=2000)
    ap.add_argument("--parser-seed", type=int, default=146)
    ap.add_argument("--parser-batch", type=int, default=2000)
    ap.add_argument("--parser-out", default=None)
    ap.add_argument("--parser-corpus", default=None)
    ap.add_argument("--parser-build", default=None)
    ap.add_argument("--parser-rebuild", action="store_true")
    args = ap.parse_args(argv)

    if args.valgrind_corpus:
        s = run_valgrind_corpus(
            per_mode=args.per_mode,
            base_seed=args.base_seed,
            corpus_dir=args.corpus_dir,
            json_path=args.json,
            use_valgrind=not args.no_valgrind,
        )
        print("valgrind-corpus (%s): %s" % (s["valgrind"], json.dumps(s["counts"], sort_keys=True)))
        ok = all(c in ("clean", "unsupported", "rejected") for c, _ in s["programs"].values())
        sys.exit(0 if ok else 1)

    if args.parsers:
        plist = [x.strip() for x in args.parser_list.split(",") if x.strip()]
        s = run_parser_fuzz(
            parsers=plist,
            count=args.parser_count,
            seed=args.parser_seed,
            jobs=args.jobs,
            out_dir=args.parser_out,
            corpus_dir=args.parser_corpus,
            build_dir=args.parser_build,
            batch_size=args.parser_batch,
            rebuild=args.parser_rebuild,
            json_path=args.json,
        )
        print("parser-fuzz: inputs=%d findings=%d in %.2fs" % (s["total_inputs"], s["total_findings"], s["seconds"]))
        for k, v in sorted(s["parsers"].items()):
            print("  %-20s inputs=%d crashes=%d hangs=%d rt_fail=%d" % (k, v["inputs"], v["crashes"], v["hangs"], v["runtime_failures"]))
        sys.exit(1 if s["total_findings"] else 0)

    if args.mode and args.mutants:
        ap.error("--mode and --mutants cannot be combined")
    global C_EVERY
    C_EVERY = max(1, args.c_every)
    os.makedirs(os.path.join(ROOT, "scratch", "fuzz_tmp"), exist_ok=True)
    seeds = list(parse_range(args.seeds))
    t0 = time.time()
    load_start = _loadavg()
    classes = {}
    codes = {}
    runfail = {}
    feat_count = {}
    mutant_table = {}
    sched_multi = 0
    bugs = []
    distinct_failures = set()
    done = 0
    incomplete = False
    stopped_reason = None

    with cf.ThreadPoolExecutor(max_workers=args.jobs) as ex:
        pending = set()
        it = iter(seeds)
        exhausted = False
        while True:
            over_budget = bool(args.budget and (time.time() - t0) >= args.budget)
            over_wall = bool(args.wall_budget and (time.time() - t0) >= args.wall_budget)
            over_fail = bool(args.max_failures and len(distinct_failures) >= args.max_failures)
            if not exhausted and (over_budget or over_wall or over_fail):
                exhausted = True
                incomplete = True
                stopped_reason = "max_failures" if over_fail else ("wall_budget" if over_wall else "budget")
            while not exhausted and len(pending) < args.jobs * 2:
                try:
                    s = next(it)
                except StopIteration:
                    exhausted = True
                    break
                pending.add(ex.submit(one, s, args.keep, not args.no_c, args.mutants, args.mode))
            if not pending:
                break
            finished, pending = cf.wait(pending, return_when=cf.FIRST_COMPLETED)
            for f in finished:
                seed, cls, detail, info, feats, _dt = f.result()
                done += 1
                classes[cls] = classes.get(cls, 0) + 1
                if cls == "agree" or cls.startswith("bug"):
                    k = info.get("fail") or "ok"
                    runfail[k] = runfail.get(k, 0) + 1
                if "code" in info and "msg" in info:
                    codes[info["msg"]] = codes.get(info["msg"], 0) + 1
                if "mutant" in info:
                    mk = info["mutant"] + ":" + cls + (":" + info.get("code", "") if cls == "mutant-rejected" else "")
                    mutant_table[mk] = mutant_table.get(mk, 0) + 1
                for ft in feats:
                    feat_count[ft] = feat_count.get(ft, 0) + 1
                if info.get("traces", 0) >= 2:
                    sched_multi += 1
                if cls.startswith("bug") or cls in ("rejects-valid", "timeout"):
                    bugs.append((seed, cls, detail))
                    if cls != "timeout":
                        distinct_failures.add((cls, " ".join(detail.split()[:6])))
                    print("seed %d: %s: %s" % (seed, cls, detail[:200]), flush=True)

    timeout_reruns = []
    if args.rerun_timeouts and not args.mutants:
        timeout_seeds = [b[0] for b in bugs if b[1] == "timeout"]
        kept_bugs = [b for b in bugs if b[1] != "timeout"]
        for s in timeout_seeds:
            if args.wall_budget and (args.wall_budget - (time.time() - t0)) <= 30:
                timeout_reruns.append({"seed": s, "status": "skipped-wall-cap"})
                kept_bugs.append((s, "timeout", "skipped lone rerun: wall cap"))
                continue
            _, rcls, rdetail, _, _, rdt = one(s, args.keep, not args.no_c, False, args.mode)
            timeout_reruns.append({"seed": s, "class": rcls, "seconds": round(rdt, 2)})
            classes["timeout"] = max(0, classes.get("timeout", 0) - 1)
            if classes["timeout"] == 0:
                classes.pop("timeout", None)
            classes[rcls] = classes.get(rcls, 0) + 1
            if rcls.startswith("bug") or rcls in ("rejects-valid", "timeout"):
                kept_bugs.append((s, rcls, rdetail))
        bugs = kept_bugs

    dt = time.time() - t0
    load_end = _loadavg()
    try:
        commit = subprocess.run(["git", "-C", ROOT, "rev-parse", "--short", "HEAD"], capture_output=True).stdout.decode().strip()
        dirty = bool(subprocess.run(["git", "-C", ROOT, "status", "--porcelain", "--untracked-files=no", "prototype/src"], capture_output=True).stdout.strip())
    except OSError:
        commit, dirty = "?", False
    gcc_line = subprocess.run([CC, "--version"], capture_output=True).stdout.decode().splitlines()[0]
    summary = {
        "commit": commit + ("+dirty-src" if dirty else ""),
        "gcc": gcc_line,
        "jobs": args.jobs,
        "programs": done,
        "seconds": round(dt, 1),
        "wall_seconds": round(dt, 1),
        "load_start": load_start,
        "load_end": load_end,
        "incomplete": incomplete,
        "stopped_early_reason": stopped_reason,
        "timeout_reruns": timeout_reruns,
        "classes": classes,
        "completion": runfail,
        "reject_messages": codes,
        "features": dict(sorted(feat_count.items())),
        "mutants": mutant_table,
        "bugs": bugs,
        "seeds": args.seeds,
        "mode": args.mode or "default",
        "sched_programs_with_2plus_traces": sched_multi,
        "engines": "ast,mir,mir-opt,mir-seeded" + ("" if args.no_c else ",c (plain, -O0 and -O2 alternating); asan+ubsan every %d (O0) and %d (O2)" % (SAN_O0_EVERY, SAN_O2_EVERY)),
    }
    print("programs: %d in %.1fs" % (done, dt))
    for k in sorted(classes):
        print("  %-16s %d" % (k, classes[k]))
    print("  completion:", json.dumps(runfail, sort_keys=True))
    if args.json:
        with open(args.json, "w") as f:
            json.dump(summary, f, indent=1, sort_keys=True)
    bad = [b for b in bugs if b[1].startswith("bug")]
    if args.fail_on_bug and bad:
        sys.exit(1)


if __name__ == "__main__":
    main()
