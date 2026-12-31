#!/usr/bin/env python3
"""Verdict sweep: the before/after guard for loader changes (lane 158, check C1). Python 3 standard library only.

  run     --bin BIN --root ROOT --files LIST --out OUT.tsv [--jobs N] [--timeout S] [--repeat-c K] [--repeat-interp K]
  compare BASE.tsv NEW.tsv [--base-dir BASE.tsv.d --new-dir NEW.tsv.d]   exit 1 on a verdict or a non-line-only stdout change
  corpus  --root REPO [--out LIST] [--exclude GLOB]                       the tracked .cm files, counted per directory
  summary X.tsv                                                           verdict totals, timeouts, flaky rows
  --self-test

Per file and mode: a verdict and the sha256 of stdout. Modes: interp = `BIN FILE`; c = `BIN --run-c FILE`; test =
`BIN test FILE`, only for a file with a test or examples item or a first line `// expect: compile`.
Verdict: ok (exit 0); compile:E1401,E1402 (the sorted `error[E....]` codes on stderr, also behind the package gate's
`error: ` prefix; warnings are ignored); compile:parse (`error: parse error at line N`, or an uncoded loader `error: ...`
with exit 2); compile:cgen, compile:cc (C mode: `cgen: ...` from the emitter, `error: cc failed`); exit:N (any other
non-zero exit: `error: runtime error ...`, a program's `exit(N)`); signal:N; timeout; missing (no such file). A run-time
error and a compile error both exit 1: the stderr text above is the only difference. A mode run K times (--repeat-*)
whose runs differ in verdict or stdout is flaky; its verdict is then the set `a|b`. A timeout or a compile rejection
is not repeated. Programs that call tcp_listen use fixed ports: they run one at a time, with a shorter C timeout.
Isolation: stdin is /dev/null; CAIMAN_* and RT_* variables are removed (CAIMAN_TRACE unset = plain output, CAIMAN_CFLAGS
unset = tools/default_cflags.txt), LC_ALL=C, TZ=UTC, TMPDIR private to each run; address space and file size are limited.
interp and test run in ROOT with the path as listed; --run-c runs in an empty private directory (C programs write real
files) with an absolute path, and C runs with one file stem are serialised (the tool names its artifacts by stem).
Test mode masks the elapsed seconds and the C allocation count of its summary line; a timed-out run has the stdout hash `-`. A sibling NAME.args
gives the program arguments (as tools/guide_check.sh reads it).
Defaults: --timeout 600 (fannkuch.cm needs 213 s alone in the interpreter, towers.cm 57 s), --listen-timeout 15,
--unit-timeout 60, --mem-mb 8192 (the interpreter reserves 4 GiB for deep recursion), --jobs 8 (at most 12).
Output: OUT.tsv and OUT.tsv.d/{interp,c,test}/<path>.out|.err (the sha256 of a .out file is the recorded sha), meta.json,
flaky.txt, rows.jsonl (read by --resume).
"""
import argparse
import concurrent.futures
import contextlib
import fnmatch
import hashlib
import io
import json
import os
import re
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter

MODES = ("interp", "c", "test")
COLS = ["path", "interp_verdict", "interp_stdout_sha", "c_verdict", "c_stdout_sha", "test_verdict", "test_stdout_sha", "flaky"]
MAX_JOBS = 12  # the laptop is shared
FSIZE_MB = 64  # largest file one run may write (stdout included): a runaway printer gets SIGXFSZ
# Programs that exhaust memory on purpose get a low address-space cap, so that they stop early and the same way on every run.
LOW_MEM_MB = {"tools/security/probes/p19_str_doubling.cm": 3072}
DROP_ENV = {"CFLAGS", "CPPFLAGS", "LDFLAGS", "CC", "CPATH", "C_INCLUDE_PATH", "LIBRARY_PATH", "GCC_EXEC_PREFIX", "COMPILER_PATH", "TMPDIR"}

# ----------------------------------------------------------------------------------------------------------------
# Verdicts and output normalisation (pure functions, covered by --self-test)

CODE_RE = re.compile(r"^(?:error: )?error\[(E\d+)\]", re.M)
PARSE_RE = re.compile(r"^error: parse error at line \d+", re.M)
CGEN_RE = re.compile(r"^cgen: ", re.M)
CC_RE = re.compile(r"^error: cc failed on ", re.M)
TEST_SUMMARY_RE = re.compile(rb"^test result: .*$", re.M)
TEST_TIME_RE = re.compile(rb", \d+\.\d\ds(?=,|$)")
TEST_ALLOCS_RE = re.compile(rb", \d+ allocs \(C\)$")
LINE_RE = re.compile(r"(\bline )\d+")
LOC_RE = re.compile(r"(\.[A-Za-z]{1,4}):\d+(?::\d+)*")


def classify(mode, rc, timed_out, stderr):
    """The verdict of one run (see the module docstring); rc is the exit status, negative for a signal."""
    if timed_out:
        return "timeout"
    if rc < 0:
        return "signal:%d" % -rc
    if rc == 0:
        return "ok"
    if mode != "test":
        codes = sorted(set(CODE_RE.findall(stderr)))
        if codes:
            return "compile:" + ",".join(codes)
        if PARSE_RE.search(stderr):
            return "compile:parse"
        first = next((ln for ln in stderr.splitlines() if ln.strip()), "")
        if rc == 2 and first.startswith("error: "):  # the loader (real_main exits 2 when read_source fails)
            return "compile:parse"
        if CGEN_RE.search(stderr):
            return "compile:cgen"
        if CC_RE.search(stderr):
            return "compile:cc"
    return "exit:%d" % rc


def mask_test_summary(data):
    """The `test result:` line ends in `, 0.13s, 187 allocs (C)`. The elapsed time varies from run to run, and the allocation
    count varies with files an earlier run left in /tmp (backfill/io_c_files.cm): both are masked."""
    return TEST_SUMMARY_RE.sub(lambda m: TEST_ALLOCS_RE.sub(b", <n> allocs (C)", TEST_TIME_RE.sub(b", <t>s", m.group(0))), data)


def mask_lines(text):
    """Line numbers made equal: the digits after `line ` and after `:` in a `file.ext:N[:M]` location become N."""
    return LOC_RE.sub(r"\1:N", LINE_RE.sub(r"\1N", text))


def has_test_items(text):
    """A `test "` or `examples ` item (the runner's own test also wants a `{` on the line), or a compile-fail header.
    A `bench ` item is not one: `caiman-proto test` prints NO UNITS and exits 1 for a file with only a bench (B-1776, lane 570)."""
    lines = text.split("\n")
    if lines and lines[0].strip().startswith("// expect: compile"):
        return True
    return any(re.match(r"\s*(test\s+\"|examples\s)", ln) for ln in lines)


def listens_on_port(text):
    """The program opens a listening socket: real only in C, on a fixed port, and it waits for a peer that is not there."""
    return "tcp_listen" in text


def verdicts_differ(a, b):
    """Verdict columns differ; a flaky mode holds a set `a|b`, which differs from another only when the sets are disjoint."""
    return not set(a.split("|")) & set(b.split("|"))


# ----------------------------------------------------------------------------------------------------------------
# Running one program

def make_env(tmpdir, state=False):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CAIMAN_", "RT_")) and k not in DROP_ENV}
    env.update(LC_ALL="C", LANG="C", TZ="UTC", RUST_BACKTRACE="0", TMPDIR=tmpdir)
    if state:  # the test runner writes .caiman/failed.txt and times.tsv to the current directory otherwise
        env["CAIMAN_STATE_DIR"] = os.path.join(tmpdir, "state")
    return env


def spawn(cmd, cwd, env, timeout, out_path, err_path, mem_mb):
    """One run in its own process group: stdin /dev/null, stdout and stderr to files. Returns (rc, timed_out, seconds)."""
    t0 = time.time()
    timed_out = False
    with open(out_path, "wb") as fo, open(err_path, "wb") as fe:
        p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=fo, stderr=fe, start_new_session=True)
        try:
            resource.prlimit(p.pid, resource.RLIMIT_AS, (mem_mb << 20, mem_mb << 20))
            resource.prlimit(p.pid, resource.RLIMIT_FSIZE, (FSIZE_MB << 20, FSIZE_MB << 20))
        except (OSError, ValueError, AttributeError):
            pass
        try:
            rc = p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(p.pid, signal.SIGKILL)  # the compiler, cc and the program it runs
            except OSError:
                pass
            rc = p.wait()
    return rc, timed_out, time.time() - t0


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


_stem_locks = {}
_stem_guard = threading.Lock()


def stem_lock(stem):
    with _stem_guard:
        return _stem_locks.setdefault(stem, threading.Lock())


def detect_run_c_dir(binpath):
    """<tree>/scratch/run_c for <tree>/prototype/target/<profile>/caiman-proto: where --keep-artifacts keeps the C files.
    Without it, --run-c works in the private directory of the run (B-734) and removes its files itself."""
    p = os.path.realpath(binpath)
    if os.path.basename(os.path.dirname(os.path.dirname(p))) != "target":
        return None
    tree = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(p))))
    return os.path.join(tree, "scratch", "run_c")


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def program_args(src):
    """The first line of a sibling NAME.args, as tools/guide_check.sh reads it."""
    f = os.path.splitext(src)[0] + ".args"
    try:
        with open(f, encoding="utf-8", errors="replace") as fh:
            return fh.readline().split()
    except OSError:
        return []


def link_repo_args(root, args, work):
    """A program argument that names a file of the tree stays relative; the private directory gets a symlink to it."""
    for a in args:
        if not os.path.isabs(a) and os.path.exists(os.path.join(root, a)):
            dest = os.path.join(work, a)
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            if not os.path.lexists(dest):
                os.symlink(os.path.join(root, a), dest)


def execute(cfg, mode, rel, i, args, listens):
    """Run mode `mode` of program `rel` once (repeat number i); the outputs go to OUT.d/<mode>/<rel>.out|.err[.i+1]."""
    base = os.path.join(cfg["out_d"], mode, rel)
    suffix = "" if i == 0 else ".%d" % (i + 1)
    out_path, err_path = base + ".out" + suffix, base + ".err" + suffix
    os.makedirs(os.path.dirname(base), exist_ok=True)
    work = tempfile.mkdtemp(prefix="w", dir=cfg["work"])
    src = os.path.join(cfg["root"], rel)
    mem_mb = LOW_MEM_MB.get(rel, cfg["mem_mb"])
    try:
        if mode == "interp":
            cmd, cwd, timeout = [cfg["bin"], rel] + args, cfg["root"], cfg["timeout"]
        elif mode == "c":
            link_repo_args(cfg["root"], args, work)
            timeout = min(cfg["timeout"], cfg["listen_timeout"]) if listens else cfg["timeout"]
            cmd, cwd = [cfg["bin"], "--run-c", src] + args, work
        else:
            cmd = [cfg["bin"], "test", rel, "-j", "2", "--timeout-ms", str(cfg["unit_timeout"] * 1000)]
            cwd, timeout = cfg["root"], cfg["test_timeout"]
        env = make_env(work, state=(mode == "test"))
        if mode == "c":
            stem = os.path.splitext(os.path.basename(rel))[0]
            if cfg["run_c_dir"]:  # --keep-artifacts: the files stay in <tree>/scratch/run_c, so runs of one stem take turns
                env.update(CAIMAN_SCRATCH=cfg["run_c_dir"], CAIMAN_KEEP_C="1")
                with stem_lock(stem):
                    rc, timed_out, secs = spawn(cmd, cwd, env, timeout, out_path, err_path, mem_mb)
            else:
                rc, timed_out, secs = spawn(cmd, cwd, env, timeout, out_path, err_path, mem_mb)
        else:
            rc, timed_out, secs = spawn(cmd, cwd, env, timeout, out_path, err_path, mem_mb)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    if mode == "test":
        with open(out_path, "rb") as f:
            data = f.read()
        with open(out_path, "wb") as f:
            f.write(mask_test_summary(data))
    with open(err_path, "rb") as f:
        stderr = f.read(1 << 18).decode("utf-8", "replace")
    # a run stopped by the timeout has an arbitrary prefix of its output: no stdout hash
    return {"verdict": classify(mode, rc, timed_out, stderr), "sha": "-" if timed_out else sha256_file(out_path), "secs": secs,
            "out": out_path, "err": err_path}


def run_mode(cfg, mode, rel, args, repeats, listens):
    """K runs of one mode; flaky when they differ. A timeout and a compile rejection (cc excepted) are not repeated."""
    runs = [execute(cfg, mode, rel, 0, args, listens)]
    v0 = runs[0]["verdict"]
    if not (v0 == "timeout" or (v0.startswith("compile:") and v0 != "compile:cc")):
        runs += [execute(cfg, mode, rel, i, args, listens) for i in range(1, repeats)]
    verdicts = sorted({r["verdict"] for r in runs})
    flaky = len(verdicts) > 1 or len({r["sha"] for r in runs}) > 1
    for r in runs[1:]:
        if not flaky or (r["verdict"] == v0 and r["sha"] == runs[0]["sha"]):
            for p in (r["out"], r["err"]):
                try:
                    os.unlink(p)
                except OSError:
                    pass
    return {"verdict": "|".join(verdicts), "sha": runs[0]["sha"], "flaky": flaky, "secs": round(sum(r["secs"] for r in runs), 2),
            "longest": round(max(r["secs"] for r in runs), 2)}


def sweep_one(cfg, rel):
    """All modes of one program."""
    src = os.path.join(cfg["root"], rel)
    if not os.path.isfile(src):
        gone = {"verdict": "missing", "sha": "-", "flaky": False, "secs": 0}
        return {"path": rel, **{m: dict(gone) for m in cfg["modes"] if m != "test"}}
    text = read_text(src)
    args, listens = program_args(src), listens_on_port(text)
    row = {"path": rel}
    if "interp" in cfg["modes"]:
        row["interp"] = run_mode(cfg, "interp", rel, args, cfg["repeat_interp"], listens)
    if "c" in cfg["modes"]:
        row["c"] = run_mode(cfg, "c", rel, args, cfg["repeat_c"], listens)
    if "test" in cfg["modes"] and has_test_items(text):
        row["test"] = run_mode(cfg, "test", rel, [], cfg["repeat_test"], listens)
    return row


# ----------------------------------------------------------------------------------------------------------------
# TSV

def tsv_row(row):
    cols = [row["path"]]
    for m in MODES:
        d = row.get(m)
        cols += [d["verdict"], d["sha"]] if d else ["-", "-"]
    flaky = [m for m in MODES if row.get(m) and row[m]["flaky"]]
    return "\t".join(cols + ["flaky:" + ",".join(flaky) if flaky else "-"])


def flaky_modes(row):
    """The modes a TSV row marks flaky: `flaky:c,interp` names them, a bare `flaky` means all."""
    v = row["flaky"]
    if v == "-":
        return set()
    return set(v.split(":", 1)[1].split(",")) if ":" in v else set(MODES)


def read_tsv(path):
    rows = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            p = line.rstrip("\n").split("\t")
            if len(p) == len(COLS) and p[0] != "path":
                rows[p[0]] = dict(zip(COLS, p))
    return rows


def write_tsv(path, rows):
    with open(path, "w", encoding="utf-8") as f:
        f.write("\t".join(COLS) + "\n")
        for row in sorted(rows, key=lambda r: r["path"]):
            f.write(tsv_row(row) + "\n")


def kind(verdict):
    return verdict.split(":")[0]


def summarize(rows):
    """Verdict totals per mode (rows as read_tsv gives them), the timeouts and the flaky files."""
    lines = []
    for m in MODES:
        verdicts = [r[m + "_verdict"] for r in rows.values() if r[m + "_verdict"] != "-"]
        c = Counter(kind(v) if "|" not in v else "flaky-verdict" for v in verdicts)
        lines.append("%-6s %s" % (m, "  ".join("%s=%d" % (k, c[k]) for k in sorted(c)) or "(none)"))
    flaky = sorted(p for p, r in rows.items() if r["flaky"] != "-")
    lines.append("flaky rows: %d" % len(flaky))
    for m in MODES:
        t = sorted(p for p, r in rows.items() if "timeout" in r[m + "_verdict"].split("|"))
        if t:
            lines.append("timeouts (%s): %s" % (m, " ".join(t)))
    if flaky:
        lines.append("flaky: " + " ".join(flaky))
    return "\n".join(lines)


# ----------------------------------------------------------------------------------------------------------------
# Commands

def cmd_run(a):
    binp, root = os.path.realpath(a.bin), os.path.realpath(a.root)
    if not os.access(binp, os.X_OK):
        sys.exit("verdict_sweep: %s is not an executable" % binp)
    modes = [m for m in a.modes.split(",") if m]
    if any(m not in MODES for m in modes):
        sys.exit("verdict_sweep: --modes takes interp, c, test")
    if "c" in modes and not shutil.which("cc"):
        sys.exit("verdict_sweep: cc is not on PATH (C mode compiles with it)")
    jobs = a.jobs
    if jobs > MAX_JOBS:
        print("verdict_sweep: --jobs %d is over the limit, using %d" % (jobs, MAX_JOBS), file=sys.stderr)
        jobs = MAX_JOBS
    out = os.path.abspath(a.out)
    out_d = out + ".d"
    files = []
    with open(a.files, encoding="utf-8") as f:
        for ln in f:
            ln = ln.strip()
            if ln and not ln.startswith("#"):
                if os.path.isabs(ln) or ".." in ln.split("/"):
                    sys.exit("verdict_sweep: %s: paths must be relative to ROOT, without .." % ln)
                files.append(ln)
    files = sorted(set(files))
    done = {}
    rows_path = os.path.join(out_d, "rows.jsonl")
    if a.resume and os.path.exists(rows_path):
        with open(rows_path, encoding="utf-8") as f:
            for ln in f:
                r = json.loads(ln)
                done[r["path"]] = r
    elif os.path.isdir(out_d):
        shutil.rmtree(out_d)
    work = os.path.join(out_d, ".work")
    os.makedirs(work, exist_ok=True)
    cfg = {"bin": binp, "root": root, "out_d": out_d, "work": work, "timeout": a.timeout, "mem_mb": a.mem_mb, "modes": modes,
           "repeat_c": max(1, a.repeat_c), "repeat_interp": max(1, a.repeat_interp), "repeat_test": max(1, a.repeat_test),
           "test_timeout": a.test_timeout, "unit_timeout": a.unit_timeout, "listen_timeout": a.listen_timeout,
           "run_c_dir": detect_run_c_dir(binp) if a.keep_artifacts else None}
    try:
        os.nice(5)  # the machine is shared; the children inherit this
    except OSError:
        pass
    todo = [p for p in files if p not in done]
    listeners = [p for p in todo if os.path.isfile(os.path.join(root, p)) and listens_on_port(read_text(os.path.join(root, p)))]
    listener_set = set(listeners)
    others = [p for p in todo if p not in listener_set]
    print("verdict_sweep: %d files (%d to run), %d jobs, timeout %ds, repeats c=%d interp=%d, out %s" %
          (len(files), len(todo), jobs, a.timeout, cfg["repeat_c"], cfg["repeat_interp"], out), file=sys.stderr)
    t0 = time.time()
    errors = []
    pool_size = max(1, jobs - 1) if listeners else jobs
    with open(rows_path, "a", encoding="utf-8") as rows_f, concurrent.futures.ThreadPoolExecutor(max_workers=pool_size) as pool, \
            concurrent.futures.ThreadPoolExecutor(max_workers=1) as one_at_a_time:
        futs = {pool.submit(sweep_one, cfg, p): p for p in others}
        futs.update({one_at_a_time.submit(sweep_one, cfg, p): p for p in listeners})  # fixed ports: never two listeners at once
        n = 0
        for fut in concurrent.futures.as_completed(futs):
            n += 1
            try:
                row = fut.result()
            except Exception as e:  # one broken file must not end the sweep
                errors.append("%s: %r" % (futs[fut], e))
                print("verdict_sweep: harness error on %s: %r" % (futs[fut], e), file=sys.stderr)
                continue
            done[row["path"]] = row
            rows_f.write(json.dumps(row, sort_keys=True) + "\n")
            rows_f.flush()
            if n % 100 == 0 or n == len(todo):
                print("verdict_sweep: %d/%d done, %ds" % (n, len(todo), time.time() - t0), file=sys.stderr)
    rows = [done[p] for p in files if p in done]
    write_tsv(out, rows)
    shutil.rmtree(work, ignore_errors=True)
    flaky = [(r["path"], m, r[m]["verdict"]) for r in rows for m in MODES if r.get(m) and r[m]["flaky"]]
    with open(os.path.join(out_d, "flaky.txt"), "w", encoding="utf-8") as f:
        for p, m, v in flaky:
            f.write("%s\t%s\t%s\n" % (p, m, v))
    cc = subprocess.run(["cc", "--version"], capture_output=True, text=True).stdout.splitlines()[:1] if shutil.which("cc") else []
    meta = {"bin": binp, "bin_sha256": sha256_file(binp), "root": root, "files": len(files), "jobs": jobs, "modes": modes,
            "timeout": a.timeout, "listen_timeout": a.listen_timeout, "test_timeout": a.test_timeout, "unit_timeout": a.unit_timeout,
            "repeat_c": cfg["repeat_c"], "repeat_interp": cfg["repeat_interp"], "repeat_test": cfg["repeat_test"], "mem_mb": a.mem_mb,
            "seconds": round(time.time() - t0), "python": sys.version.split()[0], "cc": cc, "harness_errors": errors}
    with open(os.path.join(out_d, "meta.json"), "w", encoding="utf-8") as f:
        json.dump(meta, f, indent=1, sort_keys=True)
    print(summarize(read_tsv(out)))
    slow = sorted(((r[m].get("longest", 0), m, r["path"]) for r in rows for m in MODES if r.get(m)), reverse=True)
    near = [x for x in slow if x[0] > a.timeout / 4 and x[1] != "test"][:12]
    if near:  # a run this close to the timeout can flip to `timeout` on a slower or busier machine
        items = "  ".join("%s %s %.0fs" % (p, m, t) for t, m, p in near)
        print("slow single runs (over a quarter of --timeout %ds): %s" % (a.timeout, items))
    print("verdict_sweep: %d files in %ds" % (len(files), time.time() - t0), file=sys.stderr)
    return 1 if errors else 0


def stdout_change_class(path, mode, base_d, new_d):
    """(class, first differing line pair): line-only when the two stdout files are equal once line numbers are masked,
    other when not, unknown without the files."""
    try:
        with open(os.path.join(base_d, mode, path + ".out"), encoding="utf-8", errors="replace") as f:
            old = f.read()
        with open(os.path.join(new_d, mode, path + ".out"), encoding="utf-8", errors="replace") as f:
            new = f.read()
    except OSError:
        return "unknown", ""
    if mask_lines(old) == mask_lines(new):
        return "line-only", ""
    a, b = old.split("\n"), new.split("\n")
    i = next((k for k in range(min(len(a), len(b))) if mask_lines(a[k]) != mask_lines(b[k])), min(len(a), len(b)))
    return "other", "line %d: %r -> %r" % (i + 1, (a[i] if i < len(a) else "<end>")[:80], (b[i] if i < len(b) else "<end>")[:80])


def first_stderr_line(d, mode, path):
    try:
        with open(os.path.join(d, mode, path + ".err"), encoding="utf-8", errors="replace") as f:
            return next((ln.strip()[:120] for ln in f if ln.strip()), "")
    except OSError:
        return ""


def compare_rows(base, new, base_d, new_d, out=print):
    """Print the changes; returns (verdict changes, stdout changes, line-only ones, (rows absent from new, rows added in new, flaky rows)).
    A flaky mode (either side) is compared on its verdict only."""
    vchanges = schanges = lineonly = flaky_rows = 0
    only_new = []
    for path in sorted(set(base) | set(new)):
        b, n = base.get(path), new.get(path)
        if b is None:
            only_new.append(path)
            continue
        if n is None:
            vchanges += 1
            out("VERDICT\t%s\tall\tpresent\tabsent\t" % path)
            continue
        flaky = flaky_modes(b) | flaky_modes(n)
        flaky_rows += bool(flaky)
        for m in MODES:
            bv, nv = b[m + "_verdict"], n[m + "_verdict"]
            if verdicts_differ(bv, nv):
                vchanges += 1
                out("VERDICT\t%s\t%s\t%s\t%s\t%s" % (path, m, bv, nv, first_stderr_line(new_d, m, path)))
            bs, ns = b[m + "_stdout_sha"], n[m + "_stdout_sha"]
            if m in flaky or bs == ns or "-" in (bs, ns) or "missing" in (bv, nv):
                continue
            cls, detail = stdout_change_class(path, m, base_d, new_d)
            schanges += 1
            lineonly += cls == "line-only"
            out("STDOUT\t%s\t%s\t%s\t%s -> %s\t%s" % (path, m, cls, bs[:12], ns[:12], detail))
    removed = len(set(base) - set(new))
    return vchanges, schanges, lineonly, (removed, len(only_new), flaky_rows)


def cmd_compare(a):
    base, new = read_tsv(a.base), read_tsv(a.new)
    base_d, new_d = a.base_dir or a.base + ".d", a.new_dir or a.new + ".d"
    v, s, lo, (removed, added, flaky) = compare_rows(base, new, base_d, new_d)
    print("rows: base %d, new %d (absent from new: %d counted as verdict changes, added in new: %d, rows with a flaky mode, which is compared on its verdict only: %d)" %
          (len(base), len(new), removed, added, flaky))
    print("verdict changes: %d" % v)
    print("stdout changes: %d (line-only: %d, other: %d)" % (s, lo, s - lo))
    bad = v > 0 or s - lo > 0
    print("COMPARE: %s" % ("FAIL" if bad else "SAME"))
    return 1 if bad else 0


def group_of(path):
    parts = path.split("/")
    if len(parts) == 1:
        return "(root)"
    if parts[:3] == ["prototype", "tests", "testing"] and len(parts) > 4:
        return "/".join(parts[:4])
    if parts[0] == "prototype" and parts[1] == "tests" and len(parts) > 3:
        return "/".join(parts[:3])
    return "/".join(parts[:2]) if len(parts) > 2 else parts[0]


def cmd_corpus(a):
    out = subprocess.run(["git", "-C", a.root, "ls-files", "-z", "*.cm"], capture_output=True, check=True).stdout
    files = sorted(p for p in out.decode("utf-8").split("\0") if p and not any(fnmatch.fnmatch(p, g) for g in a.exclude))
    if a.out:
        with open(a.out, "w", encoding="utf-8") as f:
            f.write("".join(p + "\n" for p in files))
    for g, n in sorted(Counter(group_of(p) for p in files).items()):
        print("%5d  %s" % (n, g))
    print("%5d  total" % len(files))
    return 0


def cmd_summary(a):
    print(summarize(read_tsv(a.tsv)))
    return 0


# ----------------------------------------------------------------------------------------------------------------
# Self-test

STUB = r'''#!/usr/bin/env python3
import os, sys, time
a = sys.argv[1:]
if a and a[0] == "test":
    print("test result: ok. 1 passed; 0 failed; 1 units, engines interp+c (cc -O0), %.2fs" % (time.time() % 1)); sys.exit(0)
f = a[1] if a and a[0] == "--run-c" else (a[0] if a else "")
n = os.path.basename(f)
if n == "ok.cm":
    print("hello"); sys.exit(0)
if n == "bad.cm":
    sys.stderr.write("error[E1402]: x at line 3\nerror[E1401]: y at line 4\n"); sys.exit(1)
if n == "loop.cm":
    time.sleep(60)
if n == "flaky.cm":
    print(time.time()); sys.exit(0)
if n == "listen.cm":
    print("L"); sys.exit(0)
if n == "boom.cm":
    sys.stderr.write("error: runtime error in `main`: division by zero\n"); sys.exit(1)
if n == "sig.cm":
    os.kill(os.getpid(), 9)
sys.exit(3)
'''


def self_test():
    ok = True

    def check(name, got, want):
        nonlocal ok
        if got != want:
            ok = False
            print("FAIL %s: got %r, want %r" % (name, got, want))

    def quiet(fn, ns):
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return fn(ns)

    pkg = "error: error[E1507]: package `app` depends on `std`\nerror[E1502]: z at line 4 of f.cm\n"
    cases = [
        ("interp", 0, False, "warning[W1501]: package `app` exposes 219 items (limit 200)\n", "ok"),
        ("interp", 1, False, "error[E1402]: a at line 3\nhelp: b\nerror[E1401]: c at line 9\nerror[E1402]: d\n", "compile:E1401,E1402"),
        ("interp", 1, False, "warning[W1501]: w\nerror[E0301]: n at line 3\n", "compile:E0301"),
        ("interp", 1, False, "error: parse error at line 2: expected an expression, found `;`\n", "compile:parse"),
        ("c", 2, False, "error: /x/inc.cm: import nonexist not found\n", "compile:parse"),
        ("interp", 2, False, "error: cannot read m.cm: No such file or directory (os error 2)\n", "compile:parse"),
        ("interp", 2, False, pkg, "compile:E1502,E1507"),
        ("interp", 2, False, "", "exit:2"),
        ("interp", 1, False, "error: runtime error in `main`: integer overflow\n", "exit:1"),
        ("interp", 1, False, "error: no `main` function\n", "exit:1"),
        ("c", 1, False, "cgen: unsupported: a Vec in print or == at line 0\n", "compile:cgen"),
        ("c", 1, False, "error: cc failed on /x/scratch/run_c/p.c\n", "compile:cc"),
        ("interp", 64, False, "", "exit:64"),
        ("interp", -6, False, "memory allocation of 1073741824 bytes failed\n", "signal:6"),
        ("c", None, True, "", "timeout"),
        ("test", 1, False, "error[E1401]: ignored in test mode\n", "exit:1"),
        ("test", 0, False, "", "ok"),
    ]
    for mode, rc, to, err, want in cases:
        check("classify %s rc=%s" % (mode, rc), classify(mode, rc if rc is not None else -9, to, err), want)
    check("mask_test_summary", mask_test_summary(b"FAIL a.cm:3 x\ntest result: ok. 4 passed; 4 units, engines interp+c (cc -O0), 0.13s\n"),
          b"FAIL a.cm:3 x\ntest result: ok. 4 passed; 4 units, engines interp+c (cc -O0), <t>s\n")
    check("mask_test_summary tail", mask_test_summary(b"test result: FAILED. 1 units, engines c (cc -O0), 12.50s, 2 timeouts, 7 allocs (C)\n"),
          b"test result: FAILED. 1 units, engines c (cc -O0), <t>s, 2 timeouts, <n> allocs (C)\n")
    check("mask_test_summary only that line", mask_test_summary(b"FAIL a.cm:3 x, 0.13s, 5 allocs (C)\n"), b"FAIL a.cm:3 x, 0.13s, 5 allocs (C)\n")
    check("mask_lines", mask_lines("error at line 12\ncheck f(2) == 5   (line 17)\nFAIL tests/a/b.cm:16:28  name\nv1.5:3 ratio 12:30\n"),
          "error at line N\ncheck f(2) == 5   (line N)\nFAIL tests/a/b.cm:N  name\nv1.5:3 ratio 12:30\n")
    check("has_test_items test", has_test_items('fn f() {}\ntest "x" {\n}\n'), True)
    check("has_test_items examples", has_test_items('  examples double {\n 1 => 2;\n}\n'), True)
    check("has_test_items compile-fail", has_test_items("// expect: compile E0108\nfn main() {}\n"), True)
    check("has_test_items none", has_test_items('// test "x" {\nfn main() {}\n'), False)
    check("has_test_items bench only", has_test_items('bench m {\n  1 + 1;\n}\n'), False)
    check("has_test_items test and bench", has_test_items('bench m {\n}\ntest "x" {\n}\n'), True)
    check("has_test_items compile-fail and bench", has_test_items("// expect: compile E0108\nbench m {\n}\n"), True)
    check("has_test_items contest", has_test_items("fn contest() {}\n"), False)
    check("verdicts_differ same", verdicts_differ("ok", "ok"), False)
    check("verdicts_differ", verdicts_differ("ok", "exit:1"), True)
    check("verdicts_differ set", verdicts_differ("exit:1|ok", "ok"), False)
    check("verdicts_differ disjoint", verdicts_differ("exit:1|ok", "compile:parse"), True)
    check("group_of", [group_of(p) for p in ("a.cm", "std/io.cm", "examples/guide/x.cm", "prototype/tests/programs/p.cm", "bench/algos/gaps/g.cm")],
          ["(root)", "std", "examples/guide", "prototype/tests/programs", "bench/algos"])

    with tempfile.TemporaryDirectory(prefix="vsweep") as tmp:
        # compare: verdict change, line-only and other stdout changes, a flaky row, a row absent from the new run
        def mk(d, rows):
            tsv = os.path.join(tmp, d + ".tsv")
            with open(tsv, "w") as f:
                f.write("\t".join(COLS) + "\n")
                for p, iv, isha, flaky, text in rows:
                    f.write("\t".join([p, iv, isha, "ok", isha, "-", "-", flaky]) + "\n")
                    for m in ("interp", "c"):
                        o = os.path.join(tsv + ".d", m, p + ".out")
                        os.makedirs(os.path.dirname(o), exist_ok=True)
                        with open(o, "w") as f2:
                            f2.write(text)
            return tsv
        base = mk("b", [("a.cm", "ok", "s1", "-", "x"), ("b.cm", "ok", "s2", "-", "error at line 3\n"), ("c.cm", "ok", "s3", "-", "v 1\n"),
                        ("d.cm", "ok", "s4", "flaky", "t 1\n"), ("e.cm", "ok", "s5", "-", "e\n"), ("f.cm", "ok", "s6", "-", "f\n"),
                        ("h.cm", "ok", "s8", "flaky:c", "h1\n")])
        same = mk("same", [("a.cm", "ok", "s1", "-", "x"), ("b.cm", "ok", "s2", "-", "error at line 3\n"), ("c.cm", "ok", "s3", "-", "v 1\n"),
                           ("d.cm", "ok", "s4", "flaky", "t 1\n"), ("e.cm", "ok", "s5", "-", "e\n"), ("f.cm", "ok", "s6", "-", "f\n"),
                           ("h.cm", "ok", "s8", "flaky:c", "h1\n")])
        new = mk("n", [("a.cm", "ok", "s1", "-", "x"), ("b.cm", "ok", "t2", "-", "error at line 9\n"), ("c.cm", "ok", "t3", "-", "v 2\n"),
                       ("d.cm", "ok", "t4", "flaky", "t 2\n"), ("e.cm", "exit:1", "s5", "-", "e\n"), ("g.cm", "ok", "s7", "-", "g\n"),
                       ("h.cm", "ok", "t8", "flaky:c", "h2\n")])
        lines = []
        check("compare same", compare_rows(read_tsv(base), read_tsv(same), base + ".d", same + ".d", lines.append), (0, 0, 0, (0, 0, 2)))
        lines = []
        v, s, lo, extra = compare_rows(read_tsv(base), read_tsv(new), base + ".d", new + ".d", lines.append)
        # b: both modes line-only; c: both modes other; d: flaky, none; e: verdict change in interp; f: absent; g: added;
        # h: flaky in c only, so only its interp stdout counts
        check("compare totals", (v, s, lo, extra), (2, 5, 2, (1, 1, 2)))
        check("compare lines", sorted(ln.split("\t")[0] + ":" + ln.split("\t")[1] for ln in lines), sorted(
            ["VERDICT:e.cm", "VERDICT:f.cm", "STDOUT:b.cm", "STDOUT:b.cm", "STDOUT:c.cm", "STDOUT:c.cm", "STDOUT:h.cm"]))
        check("compare detail", [ln.split("\t")[5] for ln in lines if ln.startswith("STDOUT\tc.cm\tinterp")], ["line 1: 'v 1' -> 'v 2'"])
        check("cmd_compare exit same", quiet(cmd_compare, argparse.Namespace(base=base, new=same, base_dir=None, new_dir=None)), 0)
        check("cmd_compare exit changed", quiet(cmd_compare, argparse.Namespace(base=base, new=new, base_dir=None, new_dir=None)), 1)

        # run: a stub binary that behaves per file name, to test the plumbing (timeout, flaky, signal, missing, test mode)
        root = os.path.join(tmp, "root")
        os.makedirs(root)
        stub = os.path.join(tmp, "stub")
        with open(stub, "w") as f:
            f.write(STUB)
        os.chmod(stub, 0o755)
        names = ["ok.cm", "bad.cm", "loop.cm", "flaky.cm", "boom.cm", "sig.cm", "t.cm", "listen.cm", "missing.cm"]
        for nme in names[:-1]:
            with open(os.path.join(root, nme), "w") as f:
                f.write('test "x" {\n}\n' if nme == "t.cm" else "// tcp_listen(7)\n" if nme == "listen.cm" else "pub fn main() {}\n")
        lst = os.path.join(tmp, "list.txt")
        with open(lst, "w") as f:
            f.write("".join(n + "\n" for n in names))
        out = os.path.join(tmp, "run.tsv")
        rc = quiet(cmd_run, argparse.Namespace(bin=stub, root=root, files=lst, out=out, jobs=3, timeout=2, mem_mb=2048, modes="interp,c,test",
                                               repeat_c=2, repeat_interp=2, repeat_test=2, test_timeout=20, unit_timeout=5, listen_timeout=15, resume=False, keep_artifacts=True))
        rows = read_tsv(out)
        got = {p: (r["interp_verdict"], r["c_verdict"], r["test_verdict"], r["flaky"]) for p, r in rows.items()}
        check("run harness rc", rc, 0)
        check("run ok", got["ok.cm"], ("ok", "ok", "-", "-"))
        check("run bad", got["bad.cm"][:2], ("compile:E1401,E1402", "compile:E1401,E1402"))
        check("run timeout", got["loop.cm"][:2], ("timeout", "timeout"))
        check("run timeout has no sha", (rows["loop.cm"]["interp_stdout_sha"], rows["loop.cm"]["c_stdout_sha"]), ("-", "-"))
        check("run flaky", (got["flaky.cm"][0], got["flaky.cm"][3]), ("ok", "flaky:interp,c"))
        check("run runtime", got["boom.cm"][0], "exit:1")
        check("run signal", got["sig.cm"][0], "signal:9")
        check("run test mode", (got["t.cm"][2], got["t.cm"][3]), ("ok", "-"))
        check("run listener", got["listen.cm"][:2], ("ok", "ok"))
        check("run missing", got["missing.cm"][:3], ("missing", "missing", "-"))
        check("run compare to itself", quiet(cmd_compare, argparse.Namespace(base=out, new=out, base_dir=None, new_dir=None)), 0)
        check("run sha is the file's", rows["ok.cm"]["interp_stdout_sha"], sha256_file(os.path.join(out + ".d", "interp", "ok.cm.out")))
    print("self-test: %s" % ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if "--self-test" in argv:
        return self_test()
    ap = argparse.ArgumentParser(description="Verdict and stdout sweep over a corpus of .cm programs (see the module docstring).")
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="run the corpus and write OUT.tsv and OUT.tsv.d/")
    r.add_argument("--bin", required=True, help="caiman-proto binary")
    r.add_argument("--root", required=True, help="tree root; the listed paths are relative to it")
    r.add_argument("--files", required=True, help="list of repo-relative .cm paths, one per line")
    r.add_argument("--out", required=True, help="result TSV (the outputs go to OUT.d)")
    r.add_argument("--jobs", type=int, default=8, help="parallel runs, at most %d (one of them is the lane for programs that listen on ports)" % MAX_JOBS)
    r.add_argument("--timeout", type=int, default=600, help="seconds per run of the interpreter and C modes (C includes cc)")
    r.add_argument("--test-timeout", type=int, default=600, help="seconds per run of the test mode")
    r.add_argument("--unit-timeout", type=int, default=60, help="seconds per test unit (the runner's --timeout-ms)")
    r.add_argument("--listen-timeout", type=int, default=15, help="seconds per C run of a program that calls tcp_listen (run one at a time)")
    r.add_argument("--repeat-c", type=int, default=2, help="C runs per file; a difference marks the row flaky")
    r.add_argument("--repeat-interp", type=int, default=2, help="interpreter runs per file")
    r.add_argument("--repeat-test", type=int, default=1, help="test-mode runs per file")
    r.add_argument("--mem-mb", type=int, default=8192, help="address-space limit per run (MiB); the interpreter reserves 4 GiB for deep recursion")
    r.add_argument("--modes", default="interp,c,test", help="modes to run")
    r.add_argument("--resume", action="store_true", help="skip the files already in OUT.d/rows.jsonl")
    r.add_argument("--keep-artifacts", action="store_true", help="keep scratch/run_c/<stem>[.c] of the C runs")
    r.set_defaults(fn=cmd_run)
    c = sub.add_parser("compare", help="compare two result TSVs")
    c.add_argument("base")
    c.add_argument("new")
    c.add_argument("--base-dir")
    c.add_argument("--new-dir")
    c.set_defaults(fn=cmd_compare)
    k = sub.add_parser("corpus", help="list the tracked .cm files")
    k.add_argument("--root", required=True)
    k.add_argument("--out")
    k.add_argument("--exclude", action="append", default=[], help="fnmatch glob on the path (repeatable)")
    k.set_defaults(fn=cmd_corpus)
    s = sub.add_parser("summary", help="totals of a result TSV")
    s.add_argument("tsv")
    s.set_defaults(fn=cmd_summary)
    a = ap.parse_args(argv)
    return a.fn(a)


if __name__ == "__main__":
    sys.exit(main())
