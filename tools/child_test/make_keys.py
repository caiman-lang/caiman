#!/usr/bin/env python3
"""Lane 046: builds programs and answer keys from tools/child_test/programs/L<n>.txt (and programs_heldout/).
Source format: `### pNN` (a predict program) and `### fNN orig` / `### fNN mut` (a working program and its one-token mutant).
For each program the REAL compiler decides the key: run with the interpreter and through C (gcc), strip the trace
(each `prints:` line to its text, other `step` lines dropped), require both engines to agree, and write
  key/<set>/L<n>/<id>.out   (the program output; a final line `ERROR` if the run stops with a runtime error;
                              the single line `ERROR` if the program does not compile)
  key/<set>/L<n>/<id>.msg   (Part B: the real compiler stderr for the mutant, verbatim; also `.stdout` is not kept)
  gen/<set>/L<n>/<id>.cm    (the program shown to the agent: p = the program, f = the mutant)
  gen/<set>/L<n>/<id>.orig.cm (Part B only)
Usage: make_keys.py [--set programs|programs_heldout|programs_v2|programs_v3|programs_v4|all] [--all-sets] [--include-v4] [--fast] [--jobs N] [--check] [layer ...]
  (needs CHILD_TEST_BIN, CAIMAN_PROTO, or prototype/target/release/caiman-proto)
  without --check: rebuilds gen/ and key/ of the layers (default L0 to L3) in the tree.
  --check (lane 361): rebuilds into a temporary directory, prints `DRIFT <path>` for each file that differs from the committed one
  (a missing or an extra file counts) and `<set>: N differ`; exit 1 on any difference, 0 otherwise; changes nothing in the tree.
  --set all / --all-sets: runs across programs, programs_heldout, programs_v2, programs_v3 (plus programs_v4 with --include-v4).
  --fast: skips the `--run-c` cross-check during build/check (interpreter + compile errors only, for quick checks; default runs both engines).
  --jobs N: bounded worker threads for program checks (default min(8, cpu_count)).
Environment (tests only): CHILD_TEST_BIN = the compiler binary, CAIMAN_PROTO = fallback binary, CHILD_TEST_ROOT = the directory that holds the sets, gen/ and key/."""
import concurrent.futures, os, re, signal, subprocess, sys, shutil, tempfile, threading

HERE = os.environ.get("CHILD_TEST_ROOT") or os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
BIN = os.environ.get("CHILD_TEST_BIN") or os.environ.get("CAIMAN_PROTO") or os.path.join(ROOT, "prototype/target/release/caiman-proto")
if not os.environ.get("CAIMAN_STD_ROOT"):
    _std = os.path.join(ROOT, "std")
    if os.path.isdir(_std):
        os.environ["CAIMAN_STD_ROOT"] = _std
TIMEOUT = 120
ALL_SETS = ["programs", "programs_heldout", "programs_v2", "programs_v3"]
_PROC_LOCK = threading.Lock()
_ACTIVE_PROCS = set()
_STOP_EVENT = threading.Event()


def _terminate_active():
    _STOP_EVENT.set()
    with _PROC_LOCK:
        procs = list(_ACTIVE_PROCS)
    for p in procs:
        try:
            p.terminate()
        except OSError:
            pass
    for p in procs:
        try:
            p.wait(timeout=1)
        except Exception:
            try:
                p.kill()
            except OSError:
                pass

def parse(path):
    items, cur, name, kind = {}, None, None, None
    for line in open(path):
        m = re.match(r"### (\w+)(?: (orig|mut))?\s*$", line)
        if m:
            name, kind = m.group(1), m.group(2) or "p"
            items.setdefault(name, {})[kind] = []
            cur = items[name][kind]
        elif cur is not None:
            cur.append(line)
    return {n: {k: "".join(v) for k, v in d.items()} for n, d in items.items()}

def strip_trace(out):
    return out.splitlines()

def run(path, mode):
    if _STOP_EVENT.is_set():
        raise SystemExit(128 + signal.SIGTERM)
    cmd = [BIN, path] if mode == "interp" else [BIN, "--run-c", path]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=ROOT)
    with _PROC_LOCK:
        _ACTIVE_PROCS.add(p)
    try:
        if _STOP_EVENT.is_set():
            p.terminate()
        so, se = p.communicate(timeout=TIMEOUT)
        return p.returncode, so, se
    except subprocess.TimeoutExpired:
        p.kill()
        p.communicate()
        return 124, "", "timeout"
    finally:
        with _PROC_LOCK:
            _ACTIVE_PROCS.discard(p)

def outcome(path, fast=False):
    """-> (kind, lines, stderr) kind in ok|runtime|compile; both engines must agree (unless --fast skips C cross-check)."""
    modes = ("interp",) if fast else ("interp", "c")
    res = []
    for mode in modes:
        rc, so, se = run(path, mode)
        if rc != 0 and "runtime error" not in (so + se):
            res.append(("compile", [], se))
        else:
            res.append(("ok" if rc == 0 else "runtime", strip_trace(so), se))
    if len(res) > 1 and res[0][:2] != res[1][:2]:
        raise SystemExit(f"ENGINES DISAGREE on {path}: {res[0][:2]} vs {res[1][:2]}")
    return res[0]

def keytext(kind, lines):
    if kind == "compile":
        return "ERROR\n"
    return "".join(l + "\n" for l in lines) + ("ERROR\n" if kind == "runtime" else "")

def _build_one(task):
    L, gen, key, name, v, fast = task
    if "p" in v:
        shown = v["p"]; truth = v["p"]
    else:
        shown, truth = v["mut"], v["orig"]
    with open(os.path.join(gen, name + ".cm"), "w") as f: f.write(shown)
    tpath = os.path.join(gen, name + (".orig.cm" if "p" not in v else ".cm"))
    if "p" not in v:
        with open(tpath, "w") as f: f.write(truth)
    kind, lines, se = outcome(tpath, fast=fast)
    if "p" not in v and kind != "ok":
        raise SystemExit(f"{L}/{name}: original does not run cleanly ({kind}): {se[-300:]}")
    with open(os.path.join(key, name + ".out"), "w") as f: f.write(keytext(kind, lines))
    if "p" not in v:
        mk, ml, mse = outcome(os.path.join(gen, name + ".cm"), fast=fast)
        if mk != "compile":
            raise SystemExit(f"{L}/{name}: mutant compiles ({mk}); Part B mutants must fail to compile")
        with open(os.path.join(key, name + ".msg"), "w") as f: f.write(mse)
    return f"{L}/{name}: {kind}"

def build(sset, layers, out_root=None, quiet=False, jobs=None, fast=False):
    """Writes gen/ and key/ of the layers under out_root (default: the tree)."""
    out_root = out_root or HERE
    sets = [sset] if isinstance(sset, str) else list(sset)
    tasks = []
    for s in sets:
        for L in layers:
            src = os.path.join(HERE, s, L + ".txt")
            items = parse(src)
            gen, key = (os.path.join(out_root, d, s, L) for d in ("gen", "key"))
            for d in (gen, key):
                shutil.rmtree(d, ignore_errors=True); os.makedirs(d)
            for name, v in sorted(items.items()):
                tasks.append((L, gen, key, name, v, fast))
    workers = jobs if jobs is not None else min(8, os.cpu_count() or 4)
    if workers <= 1 or len(tasks) <= 1:
        for t in tasks:
            msg = _build_one(t)
            if not quiet:
                print(msg, flush=True)
        return
    ex = concurrent.futures.ThreadPoolExecutor(max_workers=workers)
    try:
        futs = [ex.submit(_build_one, t) for t in tasks]
        for fut in futs:
            msg = fut.result()
            if not quiet:
                print(msg, flush=True)
    except BaseException:
        _terminate_active()
        ex.shutdown(wait=False, cancel_futures=True)
        raise
    else:
        ex.shutdown(wait=True)

def files_of(d):
    return {n: os.path.join(d, n) for n in os.listdir(d)} if os.path.isdir(d) else {}

def check(sset, layers, jobs=None, fast=False):
    """Rebuilds into a temporary directory and compares every file of gen/ and key/ with the tree -> list of DRIFT lines (or dict if list given)."""
    single = isinstance(sset, str)
    sets = [sset] if single else list(sset)
    drift_by_set = {s: [] for s in sets}
    # lane 920 (B-2254): SIGTERM (what `timeout` sends) becomes an exception, so the finally below runs and the scratch directory is removed
    def ended(signum, frame):
        _terminate_active()
        raise SystemExit(128 + signum)
    previous = signal.signal(signal.SIGTERM, ended)
    tmp = None
    try:
        _STOP_EVENT.clear()
        # inside the tree: the compiler finds `import std...` by walking up from the program, so a directory under /tmp would not resolve
        tmp = tempfile.mkdtemp(prefix=".make_keys_check_", dir=HERE)
        build(sets, layers, tmp, quiet=True, jobs=jobs, fast=fast)
        for s in sets:
            drift = drift_by_set[s]
            for L in layers:
                for d in ("gen", "key"):
                    new, old = files_of(os.path.join(tmp, d, s, L)), files_of(os.path.join(HERE, d, s, L))
                    for n in sorted(set(new) | set(old)):
                        rel = f"{d}/{s}/{L}/{n}"
                        if n not in old:
                            drift.append(f"DRIFT {rel} (not in the tree)")
                        elif n not in new:
                            drift.append(f"DRIFT {rel} (not built)")
                        else:
                            with open(new[n], "rb") as a, open(old[n], "rb") as b:
                                if a.read() != b.read():
                                    drift.append(f"DRIFT {rel}")
    finally:
        if tmp is not None:
            shutil.rmtree(tmp, ignore_errors=True)
        signal.signal(signal.SIGTERM, previous)
    return drift_by_set[sets[0]] if single else drift_by_set

def main():
    args = sys.argv[1:]
    sset, all_sets, include_v4, do_check, fast, jobs = "programs", False, False, False, False, None
    while args and args[0].startswith("--"):
        if args[0] == "--set":
            if len(args) < 2:
                raise SystemExit("--set needs a value")
            sset, args = args[1], args[2:]
            if sset == "all":
                all_sets = True
        elif args[0] == "--all-sets":
            all_sets, args = True, args[1:]
        elif args[0] == "--include-v4":
            include_v4, args = True, args[1:]
        elif args[0] == "--fast":
            fast, args = True, args[1:]
        elif args[0] == "--jobs":
            if len(args) < 2:
                raise SystemExit("--jobs needs an integer")
            jobs, args = int(args[1]), args[2:]
        elif args[0] == "--check":
            do_check, args = True, args[1:]
        else:
            raise SystemExit(f"unknown option {args[0]}; usage in the header of {os.path.basename(__file__)}")
    layers = args or ["L0", "L1", "L2", "L3"]
    sets = (list(ALL_SETS) + (["programs_v4"] if include_v4 else [])) if all_sets else [sset]
    if not do_check:
        for s in sets:
            build(s, layers, jobs=jobs, fast=fast)
        return 0
    drift_by_set = check(sets, layers, jobs=jobs, fast=fast)
    total = 0
    for s in sets:
        drift = drift_by_set[s]
        for line in drift:
            print(line)
        print(f"{s}: {len(drift)} differ")
        total += len(drift)
    return 1 if total else 0

if __name__ == "__main__":
    sys.exit(main())
