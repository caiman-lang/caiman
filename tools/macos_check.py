#!/usr/bin/env python3
"""The macOS regression check (DECISIONS 118.67, docs/SETUP.md section 5). Ends with `MACOS: PASS` or `MACOS: FAIL`.

Steps, in order (every step runs even after a FAIL):
  build_zero_warnings   cargo build --all-targets: no `^warning` line
  unit                  cargo test --release --bins
  cheap                 tools/cheap_steps.sh (CHEAP: PASS)
  runtime_c             runtime/tests/run.sh, macos set: every run PASS; a SKIP only if expectations.tsv lists it
  examples              every examples/*.cm with a .expected file, interpreter and --run-c, output equal to the file
  integration           every prototype/tests/*.rs binary but diff_c (diff_c too with --corpus); each `test NAME ... ok|ignored`
                        line is compared with tools/macos/expectations.tsv
  apple_clang_smoke     every examples/*.cm with a .expected file, on --run-c only, with Apple clang (/usr/bin/clang) as the C
                        compiler and no Homebrew or mise directory on PATH; SKIP (not FAIL) when /usr/bin/clang is missing
A test that FAILED, a listed test whose result changed (ok to ignored, or ignored to ok), or a listed test that no longer exists is a
FAIL. A new test that passes is a note: record it. `--record` writes expectations.tsv from this run only from a full run (no --only) in
which every step that ran passed and no guard fired, so the file changes only with the change that explains it. One exception, the very
first record (no expectations.tsv yet): runtime_c then fails only because its skips are not listed yet, so that alone does not refuse.
An unknown --only step, a missing option value or --jobs below 1 is a usage error (exit 2). A step that crashes is a FAIL, not a stop.

  tools/macos_check.sh [--corpus] [--record] [--only step,step] [--jobs N]
Runs outside an agent sandbox: the tests need /tmp and loopback ports. C builds use tools/macos/bin (Homebrew LLVM clang).

Guards (macOS enforces no RLIMIT_AS, BACKLOG B-2129, so a run the Linux cap ends would grow until the machine runs out of memory):
every command runs in its own process group, and the whole group is killed when it ends or times out (no orphan outlives its
step); a watchdog reads the physical footprint of every process in those groups each second and kills a process past
PROC_CAP_GIB, and every group, past TOTAL_CAP_GIB in all. A guard kill is printed as `GUARD:` and fails the check. SIGTERM, SIGHUP and
Ctrl-C end the check at once and kill every group (no pool join); a watchdog error is printed and the watchdog goes on.
Test threads per binary are capped (RUST_TEST_THREADS) so --jobs binaries at once do not oversubscribe the machine.
"""
import ctypes, os, re, signal, subprocess, sys, json, threading, time
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROTO = os.path.join(ROOT, "prototype")
KAFKA_SUBSET = os.path.join(ROOT, "kafka-subset")
EXPECT = os.path.join(ROOT, "tools", "macos", "expectations.tsv")
LOGS = os.path.join(ROOT, "scratch", "macos_check")
TIMINGS = os.path.join(LOGS, "timings.tsv")
STEPS = ["build_zero_warnings", "unit", "cheap", "runtime_c", "examples", "integration", "apple_clang_smoke"]
APPLE_CLANG = "/usr/bin/clang"  # the macOS system compiler: what a Mac user's `cc` is (no LeakSanitizer on Apple Silicon)
APPLE_CLANG_PATH = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]  # the whole PATH of that run: no Homebrew, no tools/macos/bin, no mise
TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|ignored|FAILED)(?:, .*)?$")
BIN_TIMEOUT = 2400  # seconds per integration binary; diff_c and diff_c_mir get 6 h
PROC_CAP_GIB = 6     # one process (a test's child) above this physical footprint is killed
TOTAL_CAP_GIB = 20   # all guarded processes together above this: every guarded group is killed
# Default LPT priority weights (seconds from baseline 9036f8f67) so the heaviest binaries start first.
HEAVY_HINTS = {
    "diff_c": 10000.0, "fuzz_tail": 1630.0, "diff_c_mir": 1206.0, "mir_diff": 384.0, "regex_424": 379.0,
    "acl_428": 242.0, "tick_sweep": 233.0, "stream_347_sim": 211.0, "leaks_baseline": 198.0, "rules_348": 194.0,
    "alloc_static": 184.0, "test_runner": 139.0, "leak_583": 134.0, "leak_545": 131.0, "leak_492": 117.0,
    "leak_540": 102.0, "unwind_590": 96.0, "tail_sweep": 92.0, "examples_std": 80.0, "leak_495": 79.0,
    "emit_c_identity": 74.0, "seeded_c_077": 64.0, "tls_ffi": 58.0, "mir_late_527": 68.0, "unwind_533": 68.0,
    "ml_339": 112.0, "regex_309": 49.0, "fs_lock_replace_075": 48.0, "obs_349": 46.0, "std_lib": 43.0,
    "kafka_345": 43.0, "http_333": 41.0, "rest_334": 25.0,
}
# Timing-sensitive integration binaries run serially after the parallel pool so host load never skews them.
SERIAL_INTEGRATION = {"host_c", "bench_399", "broker_s1", "mlnn_pkg", "mlnn_aot_e2e"}
# Binaries that spawn their own internal thread pools and compile/exec thousands of C files; running two at once
# saturates macOS syspolicyd/AV scanning, so they run sequentially on one dedicated worker alongside the normal pool.
INTERNAL_POOL_HEAVY = {"diff_c", "fuzz_tail", "diff_c_mir", "mir_diff"}
HEAVY_EXCLUSIVE = INTERNAL_POOL_HEAVY
# DECISIONS 118.70 (CI-03 Option A): heavy integration binaries run in default PR mode only when the diff from
# --diff-base touches their area, or unconditionally with --full (and nightly).
DIFF_TRIGGERED_HEAVY = {
    "fuzz_tail": (
        "prototype/src/cgen",
        "prototype/tests/fuzz_tail",
        "prototype/tests/repros_065",
    ),
    "diff_c_mir": (
        "prototype/src/cgen",
        "prototype/src/mir",
        "prototype/src/lower.rs",
        "prototype/src/templower.rs",
        "prototype/tests/diff_c_mir.rs",
        "prototype/tests/mir_c_scope.txt",
    ),
    "mir_diff": (
        "prototype/src/mir",
        "prototype/src/lower.rs",
        "prototype/src/templower.rs",
        "prototype/src/types.rs",
        "prototype/src/checker.rs",
        "prototype/tests/mir_diff.rs",
    ),
    "regex_424": (
        "std/regex.cm",
        "prototype/tests/regex_424.rs",
        "prototype/tests/programs/regex",
    ),
}


class RusageV2(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in (
        "user", "system", "pkg_idle", "interrupt", "pageins", "wired", "resident", "phys_footprint", "start", "exit",
        "c_user", "c_system", "c_pkg_idle", "c_interrupt", "c_pageins", "c_elapsed", "io_read", "io_written")]


_libc = ctypes.CDLL(None, use_errno=True)


def footprint(pid):
    r = RusageV2()
    return r.phys_footprint if _libc.proc_pid_rusage(pid, 2, ctypes.byref(r)) == 0 else 0


class Guard:
    """The process groups of the running commands and the watchdog over them."""

    def __init__(self):
        self.groups, self.lock, self.kills = set(), threading.Lock(), []
        threading.Thread(target=self.watch, daemon=True).start()
        import atexit
        atexit.register(self.close)

    def close(self):
        """At exit, even after an exception: no guarded group outlives the check."""
        with self.lock:
            groups = set(self.groups)
        for g in groups:
            kill_group(g)

    def add(self, pgid):
        with self.lock:
            self.groups.add(pgid)

    def end(self, pgid):
        with self.lock:  # discard and kill together: the watchdog never signals a group id the system may have reused
            self.groups.discard(pgid)
            kill_group(pgid)  # whatever the command left behind in its group

    def note(self, msg):
        with self.lock:
            self.kills.append(msg)
        print("GUARD: " + msg, flush=True)

    def watch(self):
        while True:
            time.sleep(1)
            try:
                self.scan()
            except Exception as x:  # a dead watchdog would leave every group unguarded
                print(f"GUARD: watchdog error {type(x).__name__}: {x}", flush=True)

    def scan(self):
        with self.lock:
            groups = set(self.groups)
        if not groups:
            return
        ps = subprocess.run(["ps", "-axo", "pid=,pgid=,comm="], capture_output=True, text=True, timeout=10).stdout
        total = 0
        for l in ps.splitlines():
            f = l.split(None, 2)
            if len(f) < 3 or not f[1].isdigit() or int(f[1]) not in groups:
                continue
            pid, fp = int(f[0]), footprint(int(f[0]))
            total += fp
            if fp > PROC_CAP_GIB << 30:
                with self.lock:
                    live = int(f[1]) in self.groups  # the group may have ended since the snapshot
                    if live:
                        try:
                            os.kill(pid, signal.SIGKILL)
                        except (ProcessLookupError, PermissionError):
                            live = False
                if live:
                    self.note(f"killed pid {pid} ({f[2]}) at {fp / 2**30:.1f} GiB, over the {PROC_CAP_GIB} GiB process cap")
        if total > TOTAL_CAP_GIB << 30:
            self.note(f"all guarded processes use {total / 2**30:.1f} GiB, over the {TOTAL_CAP_GIB} GiB cap: killing every group")
            for g in groups:
                with self.lock:
                    if g in self.groups:  # kill_group takes no lock, so holding it here is safe
                        kill_group(g)


GUARD = None


def kill_group(pgid):
    """SIGKILL every process of a group. macOS killpg fails with EPERM when the group holds only zombies or a process it may
    not signal, so each member left is then killed one by one; errors on a member that is gone or not ours are ignored."""
    try:
        os.killpg(pgid, signal.SIGKILL)
        return
    except (ProcessLookupError, PermissionError):
        pass
    try:
        ps = subprocess.run(["ps", "-axo", "pid=,pgid="], capture_output=True, text=True, timeout=10).stdout
    except (OSError, subprocess.TimeoutExpired):
        return
    for l in ps.splitlines():
        f = l.split()
        if len(f) == 2 and f[1] == str(pgid):
            try:
                os.kill(int(f[0]), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass


def guarded(cmd, cwd, env_, timeout, shell=False, stderr=subprocess.STDOUT):
    """Runs cmd in a new process group under the guard; returns (stdout, rc), stderr merged unless `stderr` says otherwise.
    rc 124 on timeout."""
    p = subprocess.Popen(cmd, cwd=cwd, env=env_, shell=shell, stdout=subprocess.PIPE, stderr=stderr, text=True,
                         errors="replace", start_new_session=True)
    GUARD.add(p.pid)
    try:
        out, _ = p.communicate(timeout=timeout)
        rc = p.returncode
    except subprocess.TimeoutExpired:
        kill_group(p.pid)
        try:
            out, _ = p.communicate(timeout=15)
        except subprocess.TimeoutExpired:  # a descendant that left the group still holds the pipe
            out = "macos_check: timed out; output lost, a descendant escaped the process group\n"
        rc = 124
    finally:
        GUARD.end(p.pid)
    return out or "", rc


def env():
    e = dict(os.environ)
    macos_bin = os.path.join(ROOT, "tools", "macos", "bin")
    parts = [p for p in e.get("PATH", "").split(os.pathsep) if p and p != macos_bin]
    e["PATH"] = os.pathsep.join([macos_bin] + parts)
    e.setdefault("RUST_TEST_THREADS", str(max(2, (os.cpu_count() or 8) // 4)))
    return e


def proto_release_bin():
    target_dir = os.environ.get("CARGO_TARGET_DIR") or os.path.join(PROTO, "target")
    if not os.path.isabs(target_dir):
        target_dir = os.path.join(PROTO, target_dir)
    return os.path.join(target_dir, "release", "caiman-proto")


def sh(cmd, cwd=ROOT, timeout=None, log=None):
    t0 = time.time()
    out, rc = guarded(cmd, cwd, env(), timeout or 7200, shell=isinstance(cmd, str))
    if log:
        with open(os.path.join(LOGS, log), "w") as f:
            f.write(out)
    return rc, out, time.time() - t0


def line(status, name, note=""):
    print(f"{status:<5} {name}" + (f" ({note})" if note else ""), flush=True)


def read_expect():
    rows = {}
    if os.path.exists(EXPECT):
        for l in open(EXPECT):
            if l.startswith("#") or not l.strip():
                continue
            b, t, r = l.rstrip("\n").split("\t")[:3]
            rows[(b, t)] = r
    return rows


def step_build():
    rc, out, s = sh("cargo check --all-targets --color never", cwd=PROTO, log="build.log")
    w = [l for l in out.splitlines() if l.startswith("warning")]
    rrc, rs = 0, 0.0
    if rc == 0 and not w:
        rrc, _, rs = sh("cargo build --release --color never", cwd=PROTO, log="build_release.log")
    krc, ks = 0, 0.0
    if rc == 0 and not w and rrc == 0 and os.path.isdir(KAFKA_SUBSET):
        krc, _, ks = sh("cargo build --release --color never", cwd=KAFKA_SUBSET, log="kafka_subset_build.log")
    ok = rc == 0 and not w and rrc == 0 and krc == 0
    note = f"{s + rs + ks:.0f}s"
    if not ok:
        if rrc != 0:
            note += f", release build rc={rrc}, see scratch/macos_check/build_release.log"
        elif krc != 0:
            note += f", kafka-subset rc={krc}, see scratch/macos_check/kafka_subset_build.log"
        else:
            note += f", rc={rc}, {len(w)} warnings, see scratch/macos_check/build.log"
    line("PASS" if ok else "FAIL", "build_zero_warnings", note)
    return ok


def step_unit():
    rc, out, s = sh("cargo test --release --bins --color never", cwd=PROTO, log="unit.log")
    r = [l for l in out.splitlines() if l.startswith("test result")]
    line("PASS" if rc == 0 else "FAIL", "unit", f"{s:.0f}s, {r[-1] if r else 'no result'}")
    return rc == 0


def step_cheap():
    rc, out, s = sh("bash tools/cheap_steps.sh", log="cheap.log")
    ok = rc == 0 and "CHEAP: PASS" in out
    line("PASS" if ok else "FAIL", "cheap", f"{s:.0f}s" + ("" if ok else ", see scratch/macos_check/cheap.log"))
    return ok


def step_runtime(expect):
    rc, out, s = sh("bash runtime/tests/run.sh", log="runtime_c.log")
    fails = [l for l in out.splitlines() if l.startswith("FAIL ")]
    skips = sorted(l.split()[1] for l in out.splitlines() if l.startswith("SKIP test_"))
    allowed = sorted(t for (b, t), r in expect.items() if b == "runtime_c" and r == "skip")
    n_pass = sum(1 for l in out.splitlines() if l.startswith("PASS "))
    soft = not fails and rc in (0, 77) and n_pass > 0  # sound but for the skips: the first --record may go on
    ok = soft and skips == allowed
    note = f"{s:.0f}s, {n_pass} PASS, skips {skips}"
    if skips != allowed:
        note += f", expected skips {allowed}"
    line("PASS" if ok else "FAIL", "runtime_c", note + (f", {len(fails)} FAIL, see scratch/macos_check/runtime_c.log" if fails else ""))
    return ok, skips, soft


def step_examples():
    t0 = time.time()
    bin_ = proto_release_bin()
    rc, _, _ = sh("cargo build --release --color never", cwd=PROTO)
    ex = os.path.join(ROOT, "examples")
    bad, n = [], 0
    before = set(os.listdir(ex))
    try:
        for f in sorted(os.listdir(ex)):
            if not f.endswith(".cm") or not os.path.exists(os.path.join(ex, f[:-3] + ".expected")):
                continue
            want = open(os.path.join(ex, f[:-3] + ".expected")).read()
            for mode in ([], ["--run-c"]):
                n += 1
                out, erc = guarded([bin_, *mode, f], ex, env(), 300, stderr=subprocess.DEVNULL)
                if erc != 0 or out.rstrip("\n") != want.rstrip("\n"):  # a run that fails differs, whatever it printed
                    bad.append(f + (" (C)" if mode else " (interpreter)"))
    finally:
        for f in set(os.listdir(ex)) - before:  # run outputs the examples write next to themselves
            subprocess.run(["rm", "-rf", os.path.join(ex, f)])
    ok = rc == 0 and not bad and n > 0  # no example run at all is not a pass
    line("PASS" if ok else "FAIL", "examples", f"{time.time() - t0:.0f}s, {n - len(bad)} of {n} runs equal" + ("; no examples found" if n == 0 else "") + (f"; differ: {', '.join(bad)}" if bad else ""))
    return ok


def apple_clang_env(cc, shim_dir):
    """The environment of an Apple clang run. `--run-c` runs `cc` found on PATH (prototype/src/main.rs has no compiler variable),
    so `shim_dir` holds a `cc` link to the compiler and comes first on a PATH that has no Homebrew or mise directory."""
    os.makedirs(shim_dir, exist_ok=True)
    link = os.path.join(shim_dir, "cc")
    if os.path.lexists(link):
        os.remove(link)
    os.symlink(cc, link)
    e = dict(os.environ)
    e["PATH"] = os.pathsep.join([shim_dir] + APPLE_CLANG_PATH)
    return e


def run_apple_clang(cc, ex, bin_, shim_dir):
    """Runs every examples/*.cm that has a .expected file on --run-c with compiler `cc`; one PASS or FAIL line. False on a FAIL."""
    name = "apple_clang_smoke"
    e = apple_clang_env(cc, shim_dir)
    ver, vrc = guarded([os.path.join(shim_dir, "cc"), "--version"], ex, e, 60)
    if vrc != 0:
        line("FAIL", name, f"{cc} --version exited {vrc}")
        return False
    bad, n = [], 0
    before = set(os.listdir(ex))
    try:
        for f in sorted(os.listdir(ex)):
            if not f.endswith(".cm") or not os.path.exists(os.path.join(ex, f[:-3] + ".expected")):
                continue
            with open(os.path.join(ex, f[:-3] + ".expected")) as fh:
                want = fh.read()
            n += 1
            out, erc = guarded([bin_, "--run-c", f], ex, e, 300, stderr=subprocess.DEVNULL)
            if erc != 0 or out.rstrip("\n") != want.rstrip("\n"):  # a run that fails differs, whatever it printed
                bad.append(f)
    finally:
        for f in set(os.listdir(ex)) - before:  # run outputs the examples write next to themselves
            subprocess.run(["rm", "-rf", os.path.join(ex, f)])
    ok = not bad and n > 0  # no example run at all is not a pass
    line("PASS" if ok else "FAIL", name, f"{n - len(bad)} of {n} --run-c runs equal" + ("; no examples found" if n == 0 else "") + (f"; differ: {', '.join(bad)}" if bad else ""))
    print(f"      cc={cc} ({ver.splitlines()[0] if ver.strip() else 'no version text'}); PATH={e['PATH']}", flush=True)
    return ok


def step_apple_clang(cc=APPLE_CLANG):
    """Builds the prototype release binary, then runs the examples on --run-c with Apple clang (see run_apple_clang)."""
    name = "apple_clang_smoke"
    if not os.access(cc, os.X_OK):
        line("SKIP", name, f"no C compiler at {cc}; this step needs the macOS system clang (Xcode command line tools)")
        return True
    rc, _, s = sh("cargo build --release --color never", cwd=PROTO, log="apple_clang_build.log")
    if rc != 0:
        line("FAIL", name, f"cargo build --release exited {rc}, see scratch/macos_check/apple_clang_build.log")
        return False
    return run_apple_clang(cc, os.path.join(ROOT, "examples"), proto_release_bin(),
                           os.path.join(LOGS, "apple_cc"))


def read_timings():
    weights = dict(HEAVY_HINTS)
    if os.path.exists(TIMINGS):
        for l in open(TIMINGS):
            if l.startswith("#") or not l.strip():
                continue
            parts = l.rstrip("\n").split("\t")
            if len(parts) >= 2:
                try:
                    weights[parts[0]] = float(parts[1])
                except ValueError:
                    pass
    return weights


def test_binaries(corpus, debug=False):
    cmd = "cargo test --no-run --message-format=json --color never" if debug else "cargo test --release --no-run --message-format=json --color never"
    rc, out, s = sh(cmd, cwd=PROTO, log="integration_build.log")
    bins = []
    for l in out.splitlines():
        try:
            m = json.loads(l)
        except ValueError:
            continue
        if m.get("reason") == "compiler-artifact" and m.get("executable") and m["target"]["kind"] == ["test"]:
            if m["target"]["name"] != "diff_c" or corpus:
                bins.append((m["target"]["name"], m["executable"]))
    return rc, sorted(bins), s


def binary_env_and_limit(name, threads, ncpu=None):
    e = env()
    e["CARGO_MANIFEST_DIR"] = PROTO
    e["RUST_TEST_THREADS"] = str(threads)
    if name == "diff_c_mir":
        cpus = os.cpu_count() if ncpu is None else ncpu
        e.setdefault("CAIMAN_DIFF_C_MIR_JOBS", str(min(6, max(3, (cpus or 8) // 2))))
    limit = 6 * 3600 if name in ("diff_c", "diff_c_mir") else BIN_TIMEOUT
    return e, limit


def run_binary(item):
    name, exe, threads = item
    t0 = time.time()
    e, limit = binary_env_and_limit(name, threads)
    try:
        out, rc = guarded([exe, "--color", "never"], PROTO, e, limit)
    except Exception as x:  # a failure of the check itself fails this binary, not the whole run
        out, rc = f"macos_check: {name}: {type(x).__name__}: {x}", 125
    elapsed = time.time() - t0
    with open(os.path.join(LOGS, f"it_{name}.log"), "w") as f:
        f.write(out)
    res = {}
    for l in out.splitlines():
        m = TEST_LINE.match(l)
        if m:
            res[m.group(1)] = {"ok": "ok", "ignored": "ignored", "FAILED": "FAILED"}[m.group(2)]
    return name, rc, res, elapsed


def diff_triggered_skips(full, diff_base):
    """DECISIONS 118.70: returns the subset of DIFF_TRIGGERED_HEAVY not touched since merge-base(diff_base, HEAD).
    Fails safe (returns empty set = runs all) if --full is set or git diff cannot be computed."""
    if full:
        return set()
    ref = diff_base
    if ref is None:
        for cand in ("origin/main", "main"):
            p = subprocess.run(["git", "rev-parse", "--verify", "--quiet", cand + "^{commit}"],
                               cwd=ROOT, capture_output=True, text=True)
            if p.returncode == 0:
                ref = cand
                break
    if not ref:
        return set()
    mb = subprocess.run(["git", "merge-base", ref, "HEAD"], cwd=ROOT, capture_output=True, text=True)
    if mb.returncode != 0 or not mb.stdout.strip():
        return set()
    base_sha = mb.stdout.strip()
    diff = subprocess.run(["git", "diff", "--name-only", base_sha], cwd=ROOT, capture_output=True, text=True)
    if diff.returncode != 0:
        return set()
    changed = {l.strip() for l in diff.stdout.splitlines() if l.strip()}
    st = subprocess.run(["git", "status", "--porcelain", "-uall"], cwd=ROOT, capture_output=True, text=True)
    if st.returncode == 0:
        for l in st.stdout.splitlines():
            if l.startswith("?? ") and len(l) > 3:
                changed.add(l[3:].strip())
    skipped = set()
    for binary, prefixes in DIFF_TRIGGERED_HEAVY.items():
        if not any(any(p.startswith(pref) for pref in prefixes) for p in changed):
            skipped.add(binary)
    return skipped


def step_integration(expect, corpus, jobs, debug=False, full=False, diff_base=None):
    t0 = time.time()
    rc, bins, build_s = test_binaries(corpus, debug=debug)
    skipped_heavy = diff_triggered_skips(full, diff_base)
    if skipped_heavy:
        bins = [(n, e) for n, e in bins if n not in skipped_heavy]
    weights = read_timings()
    ncpu = os.cpu_count() or 8
    # Keep total concurrent test threads <= ncpu (avoid oversubscribing clang + macOS syspolicyd/AV scanning).
    heavy_bins = [(n, e, 1) for n, e in bins if n in HEAVY_EXCLUSIVE]
    heavy_bins.sort(key=lambda x: (-weights.get(x[0], 0.0), x[0]))
    has_internal_pool_heavy = any(n in INTERNAL_POOL_HEAVY for n, _ in bins)
    if has_internal_pool_heavy:
        effective_jobs = min(3, max(2, ncpu // 4)) if jobs is None else jobs
        normal_jobs = max(1, effective_jobs - 1) if heavy_bins else effective_jobs
        base_threads = max(2, min(3, ncpu // max(1, effective_jobs * 2)))
        heavy_threads = max(base_threads, min(3, ncpu // max(1, effective_jobs)))
    else:
        effective_jobs = min(4, max(3, ncpu // 4)) if jobs is None else jobs
        normal_jobs = max(1, effective_jobs - 1) if heavy_bins else effective_jobs
        base_threads = 2
        heavy_threads = 2
    par_bins = [(n, e, heavy_threads if weights.get(n, 0.0) >= 100.0 else base_threads)
                for n, e in bins if n not in SERIAL_INTEGRATION and n not in HEAVY_EXCLUSIVE]
    ser_bins = [(n, e, max(2, ncpu // 4)) for n, e in bins if n in SERIAL_INTEGRATION]
    # LPT order: heaviest binaries first so no straggler sits alone at the tail.
    par_bins.sort(key=lambda x: (-weights.get(x[0], 0.0), x[0]))
    heavy_results, heavy_err = [], []
    def run_heavy():
        try:
            for item in heavy_bins:
                heavy_results.append(run_binary(item))
        except BaseException as x:
            heavy_err.append(x)
    heavy_thread = threading.Thread(target=run_heavy) if heavy_bins else None
    if heavy_thread:
        heavy_thread.start()
    pool = ThreadPoolExecutor(max_workers=normal_jobs)
    try:
        results = list(pool.map(run_binary, par_bins))
    except BaseException:  # Ctrl-C or SIGTERM: kill the running groups first, so no worker is waited for
        GUARD.close()
        pool.shutdown(wait=False, cancel_futures=True)
        raise
    pool.shutdown()
    if heavy_thread:
        heavy_thread.join()
        if heavy_err:
            raise heavy_err[0]
        results.extend(heavy_results)
    for item in ser_bins:
        results.append(run_binary(item))
    results.sort(key=lambda r: r[0])
    try:
        with open(TIMINGS, "w") as f:
            f.write("# binary\tseconds\n")
            for name, _, _, elapsed in sorted(results, key=lambda r: -r[3]):
                f.write(f"{name}\t{elapsed:.2f}\n")
    except OSError:
        pass
    got, problems, notes = {}, [], []
    if rc != 0 or not bins:
        problems.append(f"cargo test --no-run: exit {rc}, {len(bins)} test binaries found")
    for name, rc, res, _ in results:
        if rc not in (0,) and not any(v == "FAILED" for v in res.values()):
            problems.append(f"{name}: exit {rc} with no failing test line (crash or timeout), see scratch/macos_check/it_{name}.log")
        for t, r in res.items():
            got[(name, t)] = r
    ran = {n for n, _, _, _ in results}
    tdir = os.path.join(PROTO, "tests")
    expected = ({f[:-3] for f in os.listdir(tdir) if f.endswith(".rs")}
                - {"runtime_c"} - (set() if corpus else {"diff_c"}) - skipped_heavy)
    for name in sorted(expected - ran):
        problems.append(f"{name}: a test file with no binary run")
    for (b, t), r in sorted(got.items()):
        want = expect.get((b, t))
        if r == "FAILED":
            problems.append(f"{b}::{t} FAILED")
        elif want is None:
            notes.append(f"{b}::{t} is new ({r}): record it")
        elif want != r:
            problems.append(f"{b}::{t} is {r}, expected {want}")
    for (b, t), r in sorted(expect.items()):
        if b in ran and (b, t) not in got:
            problems.append(f"{b}::{t} is listed ({r}) but did not run")
    n_ok = sum(1 for r in got.values() if r == "ok")
    n_ign = sum(1 for r in got.values() if r == "ignored")
    total_s = time.time() - t0
    top5 = ", ".join(f"{n}:{el:.0f}s" for n, _, _, el in sorted(results, key=lambda r: -r[3])[:5])
    skip_note = f", diff-skipped {len(skipped_heavy)} ({','.join(sorted(skipped_heavy))}; pass --full to run)" if skipped_heavy else ""
    line("PASS" if not problems else "FAIL", "integration",
         f"{total_s:.0f}s (build {build_s:.0f}s), {len(bins)} binaries, {n_ok} ok, {n_ign} ignored, {len(problems)} problems{skip_note}; top: {top5}")
    for p in problems[:60]:
        print("      " + p)
    if len(problems) > 60:
        print(f"      ... and {len(problems) - 60} more")
    for n in notes[:20]:
        print("note: " + n)
    return not problems, got, ran, skipped_heavy


USAGE = "usage: macos_check.py [--corpus] [--full] [--diff-base REF] [--record] [--debug] [--only step,step] [--jobs N]"


def parse(argv):
    """(corpus, full, diff_base, record, debug, only, jobs); ValueError with the reason on a bad command line."""
    corpus, full, diff_base, record, debug, only, jobs, i = False, False, None, False, False, None, None, 0
    while i < len(argv):
        a = argv[i]
        if a == "--corpus":
            corpus = True
        elif a == "--full":
            full = True
        elif a == "--record":
            record = True
        elif a == "--debug":
            debug = True
        elif a in ("--only", "--jobs", "--diff-base"):
            if i + 1 >= len(argv) or argv[i + 1].startswith("--"):
                raise ValueError(f"{a} needs a value")
            i += 1
            if a == "--only":
                only = argv[i].split(",")
                bad = [x for x in only if x not in STEPS]
                if bad:
                    raise ValueError(f"unknown step {', '.join(bad)}; steps: {', '.join(STEPS)}")
            elif a == "--diff-base":
                diff_base = argv[i]
            else:
                if not argv[i].isdigit() or int(argv[i]) < 1:
                    raise ValueError("--jobs needs a whole number of 1 or more")
                jobs = int(argv[i])
        else:
            raise ValueError(f"unknown argument {a}")
        i += 1
    return corpus, full, diff_base, record, debug, only, jobs


def call(name, fn):
    """A step that raises is a FAIL of that step (None), not the end of the check."""
    try:
        return fn()
    except Exception as x:
        line("FAIL", name, f"check error: {type(x).__name__}: {x}")
        return None


def die(signum, frame):
    sys.exit(130)  # a normal exit, so atexit runs Guard.close and no group outlives the check


def main(argv):
    try:
        corpus, full, diff_base, record, debug, only, jobs = parse(argv)
    except ValueError as x:
        print(f"macos_check: {x}\n{USAGE}", file=sys.stderr)
        return 2
    if sys.platform != "darwin":
        print("macos_check: this check is for macOS hosts; on Linux run tools/gate.sh", file=sys.stderr)
        return 2
    os.makedirs(LOGS, exist_ok=True)
    global GUARD
    GUARD = Guard()
    signal.signal(signal.SIGTERM, die)
    signal.signal(signal.SIGHUP, die)
    first = not os.path.exists(EXPECT)
    expect = read_expect()
    fns = {"build_zero_warnings": step_build, "unit": step_unit, "cheap": step_cheap, "examples": step_examples,
           "runtime_c": lambda: step_runtime(expect),
           "integration": lambda: step_integration(expect, corpus, jobs, debug=debug, full=full, diff_base=diff_base),
           "apple_clang_smoke": step_apple_clang}
    t0, res, failed = time.time(), {}, []
    for name in STEPS:
        if only is None or name in only:
            r = res[name] = call(name, fns[name])
            if not (r is True or (isinstance(r, tuple) and r[0] is True)):
                failed.append(name)
    ok = not failed
    skips = res["runtime_c"][1] if res.get("runtime_c") else []
    got, ran, skipped_heavy = (res["integration"][1], res["integration"][2], res["integration"][3]) if res.get("integration") else ({}, set(), set())
    if record:
        # Every step that ran must have passed. The one exception is the very first record: runtime_c then fails only because its
        # skips are not listed yet (no FAIL line, rc 0 or 77, at least one PASS: `soft`), and integration has only 'is new' notes.
        soft = bool(res.get("runtime_c")) and res["runtime_c"][2]
        blocking = [n for n in failed if not (first and n == "runtime_c" and soft)]
        if only is not None or blocking or GUARD.kills or skipped_heavy or any(r == "FAILED" for r in got.values()):
            print("record: refused (a step failed, a guard fired, --only was given, or heavy suites were diff-skipped; pass --full to record)")
            ok = False
        else:
            keep = {k: v for k, v in expect.items() if k[0] not in ran and k[0] != "runtime_c"}  # diff_c rows survive a run without --corpus
            rows = {**keep, **got, **{("runtime_c", s): "skip" for s in skips}}
            with open(EXPECT, "w") as f:
                f.write("# binary\ttest\tresult  (tools/macos_check.py --record; DECISIONS 118.67). Change only with the change that explains it.\n")
                for (b, t), r in sorted(rows.items()):
                    f.write(f"{b}\t{t}\t{r}\n")
            print(f"record: wrote {len(rows)} rows to tools/macos/expectations.tsv")
            ok = True  # only the excused first-record runtime_c skips (if any) were failing
    if GUARD.kills:
        print(f"guard: {len(GUARD.kills)} kill(s); the check fails")
        ok = False
    print(f"runtime: {time.time() - t0:.0f}s")
    print("MACOS: PASS" if ok else "MACOS: FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
