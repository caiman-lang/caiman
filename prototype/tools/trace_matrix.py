#!/usr/bin/env python3
"""Generate prototype/TRACE_MATRIX.md (DECISIONS.md 47.1): layer inventory, upward and downward
matrices, and holes. Python 3 standard library only. Do not edit the output by hand.

Run from anywhere:  python3 prototype/tools/trace_matrix.py [--no-rust-cov] [--keep-scratch]

Sources read: prototype/src/*.rs, prototype/tests/*.rs, prototype/tests/programs/*.cm,
prototype/examples/*.cm, tests/host/*.cm, broker/*.cm, bench/, docs/spec/CORE_CALCULUS.md (repo root), docs/spec/ERROR_CODES.md,
prototype/RULE_FINDINGS.md (coverage table).

Measured data, in two parts:
  - Corpus (gcov): every program in tests/programs and examples is emitted with the existing
    caiman-proto binary (target/release, else target/debug; never rebuilt here), compiled with
    gcc -O0 --coverage, run (20 s timeout, stdin from /dev/null), and read with gcov -j. Programs
    that use tcp_* (fixed-port sockets) or arg( are emitted and compiled but not run.
  - Rust (optional): a copy of prototype/src is built with -C instrument-coverage in
    scratch/trace/rust (separate target dir) and its unit tests are run; llvm-cov reports line
    counts. Any failure here is recorded in the output and the Rust columns say so.

Scratch files live in scratch/trace/ (git-ignored) and are removed at the end unless
--keep-scratch is given. The script removes a stale scratch/trace/ before it starts.
"""
import argparse
import concurrent.futures as cf
import glob
import gzip
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROTO = HERE.parent
REPO = PROTO.parent
SCRATCH = REPO / "scratch" / "trace"
OUT = PROTO / "TRACE_MATRIX.md"
CORE = REPO / "docs/spec/CORE_CALCULUS.md"
CODES = REPO / "docs/spec/ERROR_CODES.md"  # the error-code table (DECISIONS.md 70.9)
FINDINGS = PROTO / "RULE_FINDINGS.md"
RUN_TIMEOUT = 20

# ---------------------------------------------------------------- text helpers

ITEM_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(fn|mod)\s+(\w+)")
RAW_OPEN_RE = re.compile(r'r(#*)"')
CHAR_RE = re.compile(r"'(?:\\.[^'\n]*|[^'\\\n])'")


def clean_lines(text):
    """Code-only lines. A small scanner, not a regex: string contents (normal, raw, and C) are
    blanked to '""', char literals to "''", and // and /* */ comments are removed. Newlines are
    kept, so line indexes match the raw text. Lifetimes ('a) are left as they are."""
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif text.startswith("/*", i):
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append("\n" * text.count("\n", i, j))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            out.append('""' + "\n" * text.count("\n", i, j))
            i = j + 1
        elif c == "r" and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")) and RAW_OPEN_RE.match(text, i):
            hashes = RAW_OPEN_RE.match(text, i).group(1)
            close = '"' + hashes
            j = text.find(close, i + len(hashes) + 2)
            j = n if j < 0 else j + len(close)
            out.append('""' + "\n" * text.count("\n", i, j))
            i = j
        elif c == "'":
            m = CHAR_RE.match(text, i)
            if m:
                out.append("''")
                i = m.end()
            else:
                out.append(c)
                i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out).split("\n")


def item_spans(clean, kinds=("fn", "mod")):
    """(kind, name, first_line, last_line) for Rust items, by brace matching on clean lines."""
    spans = []
    n = len(clean)
    for i, ln in enumerate(clean):
        m = ITEM_RE.match(ln)
        if not m or m.group(1) not in kinds:
            continue
        depth, started, end = 0, False, None
        for j in range(i, n):
            for ch in clean[j]:
                if ch == "{":
                    depth += 1
                    started = True
                elif ch == "}":
                    depth -= 1
            if started and depth <= 0:
                end = j
                break
            if not started and clean[j].rstrip().endswith(";"):
                end = j
                break
        spans.append((m.group(1), m.group(2), i, n - 1 if end is None else end))
    return spans


def innermost(spans, n):
    """Map each line index to the innermost span name (None outside any span)."""
    owner = [None] * n
    for kind, name, s, e in sorted(spans, key=lambda t: (t[2], -t[3])):
        for k in range(s, min(e, n - 1) + 1):
            owner[k] = name
    return owner


def c_def_spans(runtime):
    """Spans of C function definitions in the embedded runtime (top-level, brace matched)."""
    clean = clean_lines(runtime)
    spans = []
    n = len(clean)
    rx = re.compile(r"^[A-Za-z_][\w\s\*]*?\b(rt_\w+)\s*\(")
    for i, ln in enumerate(clean):
        m = rx.match(ln)
        if not m or ln.rstrip().endswith(";"):
            continue
        depth, started, end = 0, False, n - 1
        for j in range(i, n):
            for ch in clean[j]:
                if ch == "{":
                    depth += 1
                    started = True
                elif ch == "}":
                    depth -= 1
            if started and depth <= 0:
                end = j
                break
        spans.append((m.group(1), i, end))
    return spans


def table(headers, rows):
    def cell(x):
        return str(x).replace("|", "\\|").replace("\n", " ")

    lines = ["| " + " | ".join(headers) + " |", "|" + "---|" * len(headers)]
    for r in rows:
        lines.append("| " + " | ".join(cell(c) for c in r) + " |")
    return "\n".join(lines)


def short(names, k=4):
    names = sorted(names)
    if not names:
        return "-"
    shown = ", ".join(f"`{x}`" for x in names[:k])
    return shown + (f" (+{len(names) - k})" if len(names) > k else "")


# ---------------------------------------------------------------- source model


class Src:
    """One Rust file: raw lines, clean lines, item spans, test attribution."""

    def __init__(self, path, layer_of_tests):
        self.path = path
        self.name = path.name
        self.raw = path.read_text(encoding="utf-8").split("\n")
        self.text = "\n".join(self.raw)
        self.clean = clean_lines(self.text)
        self.spans = item_spans(self.clean)
        self.test_lines = set()
        self.tests = []  # dicts: name, body, layer
        for kind, name, s, e in self.spans:
            is_test_fn = kind == "fn" and any(
                "#[test]" in self.raw[k] for k in range(max(0, s - 3), s)
            )
            is_test_mod = kind == "mod" and "test" in name
            if is_test_fn or is_test_mod:
                self.test_lines.update(range(s, e + 1))
            if is_test_fn:
                self.tests.append(
                    {
                        "file": self.name,
                        "name": name,
                        "body": "\n".join(self.raw[s : e + 1]),
                        "layer": layer_of_tests(self.name),
                    }
                )

    def nontest_raw(self):
        for i, ln in enumerate(self.raw):
            if i not in self.test_lines:
                yield i, ln


def layer_of_tests(fname):
    # Tests in the crate's own modules are L1 unit tests; tests/*.rs are integration tests.
    if fname == "diff_c.rs":
        return "L3"
    if fname in ("host_c.rs", "split_c.rs", "sim_cli.rs"):
        return "L4"
    return "L1"


def load_sources():
    src = {}
    for p in sorted((PROTO / "src").glob("*.rs")):
        src[p.name] = Src(p, layer_of_tests)
    integ = {}
    for p in sorted((PROTO / "tests").glob("*.rs")):
        integ[p.name] = Src(p, layer_of_tests)
    return src, integ


def all_tests(src, integ):
    out = []
    for s in list(src.values()) + list(integ.values()):
        out.extend(s.tests)
    return out


def test_mentions(tests, rx):
    return [t for t in tests if rx.search(t["body"])]


def call_rx(name):
    # A builtin is called as name(...), not as a method (x.name(...)) or a longer identifier.
    return re.compile(r'(?<![\w.])' + re.escape(name) + r"\s*\(")


# ---------------------------------------------------------------- inventories


def parse_enum_variants(src, enum_name):
    s = src.raw
    start = None
    for i, ln in enumerate(s):
        if re.match(r"^(pub\s+)?enum\s+" + enum_name + r"\b", ln):
            start = i
            break
    if start is None:
        raise SystemExit(f"enum {enum_name} not found")
    out = []
    for ln in s[start + 1 :]:
        if ln.startswith("}"):
            break
        m = re.match(r"^    ([A-Z]\w*)\b", ln)
        if m:
            out.append(m.group(1))
    return out


def string_literals(body):
    return re.findall(r'"(\w+)"', body)


def builtin_table(src):
    """Builtin names from the type checker's tables: checker.rs builtin_effects, is_host_builtin,
    is_bytes_builtin, and the arms of types.rs fn call."""
    names = set()
    checker = src["checker.rs"]
    types = src["types.rs"]
    for kind, name, s, e in checker.spans:
        if kind == "fn" and name in ("builtin_effects", "is_host_builtin", "is_bytes_builtin"):
            for ln in checker.raw[s : e + 1]:
                # Left of "=>" only: the right side holds effect names such as "Net" or "Disk".
                names.update(string_literals(ln.split("=>")[0]))
    for kind, name, s, e in types.spans:
        if kind == "fn" and name == "call":
            arm = re.compile(r'^ {12}((?:"\w+"\s*\|\s*)*"\w+")\s*(=>|if)')
            for ln in types.raw[s : e + 1]:
                m = arm.match(ln)
                if m:
                    names.update(string_literals(m.group(1)))
    return sorted(names)


def core_rules():
    text = CORE.read_text(encoding="utf-8")
    ids = sorted(set(re.findall(r"^\*\*(R-[A-Z]+-\d+)\*\*", text, re.M)), key=rule_key)
    codes = {}
    table = CODES.read_text(encoding="utf-8")
    for m in re.finditer(r"^\| (E\d{4}) \| ([^|]*)\|", table, re.M):
        codes[m.group(1)] = sorted(set(re.findall(r"R-[A-Z]+-\d+", m.group(2))))
    return ids, codes


def rule_key(rid):
    p, n = rid.split("-", 1)[1].rsplit("-", 1)
    return (p, int(n))


def findings_table():
    text = FINDINGS.read_text(encoding="utf-8")
    a = text.index("## Coverage table")
    b = text.index("## Totals")
    rows = {}
    for ln in text[a:b].split("\n"):
        m = re.match(r"^\| (R-[A-Z]+-\d+) \| ([^|]*)\| ([^|]*)\| ([^|]*)\|", ln)
        if m:
            rows[m.group(1)] = {
                "status": m.group(2).strip(),
                "ok": m.group(3).strip(),
                "fail": m.group(4).strip(),
            }
    return rows


def rule_prefix(rid):
    return rid[2:].lower().replace("-", "_") + "_"


# ---------------------------------------------------------------- corpus (gcov)


def program_job(path, bin_path, cdir):
    name = path.stem
    d = cdir / name
    d.mkdir(parents=True, exist_ok=True)
    rec = {"name": name, "status": "", "run": False, "static": set(), "exec": set(), "emitted": True}
    src = path.read_text(encoding="utf-8")
    skip = None
    if re.search(r"(?<![\w.])tcp_\w+\s*\(", src):
        skip = "uses tcp_* (fixed-port sockets)"
    elif re.search(r"(?<![\w.])arg\s*\(", src):
        skip = "reads program args"
    try:
        em = subprocess.run(
            [bin_path, "--emit-c", str(path), "-o", str(d / "p.c")],
            capture_output=True, text=True, timeout=60,
        )
    except subprocess.TimeoutExpired:
        rec["status"] = "emit timeout"
        rec["emitted"] = False
        return rec
    if em.returncode != 0:
        first = (em.stderr.strip().splitlines() or ["no message"])[0]
        rec["status"] = "refused at emit (parse or check error): " + first[:110]
        rec["emitted"] = False
        return rec
    cc = subprocess.run(
        ["gcc", "-O0", "--coverage", "-w", "-o", str(d / "p"), str(d / "p.c"), "-lm", "-lpthread"],
        capture_output=True, text=True, timeout=120,
    )
    if cc.returncode != 0:
        rec["status"] = "gcc failed: " + (cc.stderr.strip().splitlines() or [""])[0][:110]
        return rec
    if skip:
        rec["status"] = "compiled, not run: " + skip
    else:
        try:
            r = subprocess.run(
                ["./p"], cwd=d, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL, timeout=RUN_TIMEOUT,
            )
            rec["status"] = f"ran (exit {r.returncode})"
            rec["run"] = True
        except subprocess.TimeoutExpired:
            rec["status"] = f"ran, killed at {RUN_TIMEOUT} s (no gcda)"
            rec["run"] = True
    subprocess.run(["gcov", "-j", "-o", str(d), "p.c"], cwd=d, capture_output=True, timeout=60)
    gz = glob.glob(str(d / "*.gcov.json.gz"))
    if gz:
        data = json.load(gzip.open(gz[0], "rt"))
        for f in data.get("files", []):
            if f.get("file", "").endswith("p.c"):
                for fn in f.get("functions", []):
                    rec["static"].add(fn["name"])
                    if fn.get("execution_count", 0) > 0:
                        rec["exec"].add(fn["name"])
    else:
        rec["status"] += "; gcov produced no data"
    return rec


def run_corpus(bin_path, programs, scratch):
    cdir = scratch / "corpus"
    cdir.mkdir(parents=True, exist_ok=True)
    workers = max(2, min(8, os.cpu_count() or 2))
    recs = {}
    with cf.ThreadPoolExecutor(max_workers=workers) as ex:
        futs = {ex.submit(program_job, p, bin_path, cdir): p for p in programs}
        for fu in cf.as_completed(futs):
            p = futs[fu]
            try:
                recs[p.stem] = fu.result()
            except Exception as e:  # keep going; the matrix records the failure
                recs[p.stem] = {"name": p.stem, "status": f"harness error: {e}", "run": False,
                                "static": set(), "exec": set(), "emitted": False}
    return recs


# ---------------------------------------------------------------- Rust measured coverage


SYSTEM_TC = {"cargo": "cargo", "rustc": "rustc", "profdata": "llvm-profdata", "cov": "llvm-cov", "path": None}


def normalise(msg):
    """Make a tool message reproducible: no process ids, temp names or absolute paths."""
    msg = re.sub(r"prof-\d+\.profraw", "prof-N.profraw", msg)
    msg = re.sub(r"(?:/[\w.\-]+)+", "<path>", msg)
    return " ".join(msg.split())


def toolchain_1_90():
    """rustup's 1.90 toolchain (LLVM 20.1.8): its rustc and its own llvm-profdata and llvm-cov match,
    so it is the fallback when the system rustc's profile format is not readable by the system tools."""
    base = Path.home() / ".rustup" / "toolchains" / "1.90-x86_64-unknown-linux-gnu"
    b = base / "bin"
    t = base / "lib" / "rustlib" / "x86_64-unknown-linux-gnu" / "bin"
    need = [b / "cargo", b / "rustc", t / "llvm-profdata", t / "llvm-cov"]
    if not all(x.exists() for x in need):
        return None
    return {"cargo": str(b / "cargo"), "rustc": str(b / "rustc"), "profdata": str(t / "llvm-profdata"),
            "cov": str(t / "llvm-cov"), "path": str(b)}


def start_rust_cov(rd, tc):
    """Copy src and examples (include_str! reads ../examples) into rd and start the instrumented
    unit-test build in the background. Returns the Popen."""
    if rd.exists():
        shutil.rmtree(rd)
    rd.mkdir(parents=True)
    shutil.copytree(PROTO / "src", rd / "src")
    shutil.copytree(PROTO / "examples", rd / "examples")
    for f in ("Cargo.toml", "Cargo.lock"):
        shutil.copy(PROTO / f, rd / f)
    env = dict(os.environ)
    env["RUSTFLAGS"] = "-C instrument-coverage"
    env["CARGO_TARGET_DIR"] = str(rd / "target")
    env["RUSTC"] = tc["rustc"]
    if tc["path"]:
        env["PATH"] = tc["path"] + os.pathsep + env.get("PATH", "")
    return subprocess.Popen(
        [tc["cargo"], "test", "--bin", "caiman-proto", "--no-run", "--message-format=json", "--quiet"],
        cwd=rd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )


def finish_rust_cov(proc, rd, tc, src_names):
    """Wait for the build, run the unit tests with a profile, merge and export line counts.
    Returns {basename: {line: count}}. Raises RuntimeError with the tool's message on failure."""
    out, err = proc.communicate(timeout=400)
    if proc.returncode != 0:
        raise RuntimeError("cargo test --no-run failed: " + err.strip()[-300:])
    exe = None
    for ln in out.splitlines():
        try:
            msg = json.loads(ln)
        except ValueError:
            continue
        if (msg.get("reason") == "compiler-artifact" and msg.get("profile", {}).get("test")
                and msg.get("executable") and msg.get("target", {}).get("name") == "caiman-proto"):
            exe = msg["executable"]
    if not exe:
        raise RuntimeError("no test executable in cargo output")
    env = dict(os.environ)
    env["LLVM_PROFILE_FILE"] = str(rd / "prof-%p.profraw")
    subprocess.run([exe], cwd=rd, env=env, capture_output=True, timeout=300)
    profs = glob.glob(str(rd / "prof-*.profraw"))
    if not profs:
        raise RuntimeError("the instrumented test run wrote no profile")
    merged = rd / "merged.profdata"
    m = subprocess.run([tc["profdata"], "merge", "-sparse", *profs, "-o", str(merged)],
                       capture_output=True, text=True)
    if m.returncode != 0:
        raise RuntimeError("llvm-profdata merge: " + m.stderr.strip().splitlines()[0][:300])
    x = subprocess.run([tc["cov"], "export", "-format=text", f"-instr-profile={merged}", exe],
                       capture_output=True, text=True, timeout=300)
    if x.returncode != 0:
        raise RuntimeError("llvm-cov export: " + x.stderr.strip().splitlines()[0][:300])
    data = json.loads(x.stdout)
    counts = {}
    for f in data["data"][0]["files"]:
        base = Path(f["filename"]).name
        if base not in src_names:
            continue
        d = {}
        for seg in f["segments"]:
            line, count, has_count = seg[0], seg[2], seg[3]
            if has_count:
                d[line] = max(d.get(line, 0), count)
        counts[base] = d
    if not counts:
        raise RuntimeError("llvm-cov reported no src files")
    return counts


def build_corpus_binary(scratch):
    """Build caiman-proto from a snapshot of the current source into scratch/ (own target dir, debug
    profile). Returns (path, note). Falls back to the prototype/target binary, marked stale, if the build fails."""
    snap = scratch / "bin-src"
    if snap.exists():
        shutil.rmtree(snap)
    snap.mkdir(parents=True)
    shutil.copytree(PROTO / "src", snap / "src")
    shutil.copytree(PROTO / "examples", snap / "examples")
    for f in ("Cargo.toml", "Cargo.lock"):
        shutil.copy(PROTO / f, snap / f)
    target = scratch / "bin-target"
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target)
    try:
        r = subprocess.run(["cargo", "build", "--bin", "caiman-proto", "--quiet"], cwd=snap, env=env,
                           capture_output=True, text=True, timeout=400)
        built = target / "debug" / "caiman-proto"
        if r.returncode == 0 and built.exists():
            return built, "built from a snapshot of the working tree at run time (debug profile, scratch target dir)"
        why = (r.stderr.strip().splitlines() or ["no output"])[-1][:160]
    except (OSError, subprocess.SubprocessError) as e:
        why = str(e)[:160]
    for cand in (PROTO / "target" / "release" / "caiman-proto", PROTO / "target" / "debug" / "caiman-proto"):
        if cand.exists():
            return cand, f"STALE fallback {cand.relative_to(REPO)} (snapshot build failed: {why})"
    sys.exit("no caiman-proto binary: the snapshot build failed and prototype/target has none")


def tool_version(cmd):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=20)
        lines = [x.strip() for x in (r.stdout or r.stderr).strip().splitlines()]
        pick = [x for x in lines if re.search(r"\d+\.\d+", x)]
        return (pick or lines)[0]
    except (OSError, subprocess.SubprocessError, IndexError):
        return "not available"


# ---------------------------------------------------------------- main build


def embedded_runtime():
    """The C runtime text as build.rs embeds it: runtime/rt.h's includes in order, whole-line // comments dropped."""
    rd = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "runtime")
    out = []
    for line in open(os.path.join(rd, "rt.h")).read().splitlines():
        mm = re.fullmatch(r'#include "([^"]+)"', line)
        if mm:
            out += [l for l in open(os.path.join(rd, mm.group(1))).read().splitlines() if not l.lstrip().startswith("//")]
    return "\n".join(out) + "\n"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--no-rust-cov", action="store_true", help="skip the optional Rust line coverage")
    ap.add_argument("--keep-scratch", action="store_true", help="keep scratch/trace/ after the run")
    args = ap.parse_args()

    if SCRATCH.exists():
        shutil.rmtree(SCRATCH)
    SCRATCH.mkdir(parents=True)

    bin_path, bin_note = build_corpus_binary(SCRATCH)

    # The optional Rust build starts in the background (system toolchain); the corpus runs meanwhile.
    rust_notes = []
    rust_cov, rust_proc, rust_tc_used = None, None, None
    rd1 = SCRATCH / "rust"
    if not args.no_rust_cov:
        try:
            rust_proc = start_rust_cov(rd1, SYSTEM_TC)
        except (OSError, shutil.Error) as e:
            rust_notes.append(f"system toolchain not started: {e}")

    src, integ = load_sources()
    tests = all_tests(src, integ)
    test_names = {t["name"] for t in tests}
    test_by_name = {t["name"]: t for t in tests}

    # L0 primitives
    cgen = src["cgen.rs"].text
    runtime = embedded_runtime()
    rt_spans = c_def_spans(runtime)
    rt_defs = sorted({name for name, _s, _e in rt_spans})
    rt_callers = {r: set() for r in rt_defs}
    for name, s, e in rt_spans:
        body_names = set(re.findall(r"\b(rt_\w+)\b", "\n".join(runtime.split("\n")[s : e + 1])))
        for other in body_names:
            if other != name and other in rt_callers:
                rt_callers[other].add(name)
    toks = parse_enum_variants(src["lexer.rs"], "Tok")

    # Rust's own rt_ references from emitter code (outside the RUNTIME text)
    cgen_outside = cgen
    cg_raw = cgen_outside.split("\n")
    cg_spans = item_spans(clean_lines(cgen_outside))
    cg_owner = innermost(cg_spans, len(cg_raw))
    rt_emit_refs = {r: {} for r in rt_defs}
    for i, ln in enumerate(cg_raw):
        for r in set(re.findall(r"\b(rt_\w+)", ln)):
            if r in rt_emit_refs:
                fn = cg_owner[i] or "(top level)"
                rt_emit_refs[r][fn] = rt_emit_refs[r].get(fn, 0) + 1

    # AST and interp components
    expr_variants = parse_enum_variants(src["parser.rs"], "ExprKind")
    stmt_variants = parse_enum_variants(src["parser.rs"], "Stmt")
    op_variants = parse_enum_variants(src["interp.rs"], "Op")
    types_fns = [s for s in src["types.rs"].spans if s[0] == "fn"]
    checker_fns = [s for s in src["checker.rs"].spans if s[0] == "fn"]

    # L2 features
    rule_ids, err_codes = core_rules()
    table_rows = findings_table()
    builtins = builtin_table(src)

    # Corpus
    programs = sorted((PROTO / "examples").glob("*.cm")) + sorted((PROTO / "tests" / "programs").glob("*.cm"))
    corpus = run_corpus(bin_path, programs, SCRATCH)

    if rust_proc is not None:
        try:
            rust_cov = finish_rust_cov(rust_proc, rd1, SYSTEM_TC, set(src.keys()))
            rust_tc_used = "system rustc (1.95, LLVM 22) with system llvm-profdata/llvm-cov (LLVM 23)"
        except (RuntimeError, OSError, subprocess.SubprocessError, ValueError, KeyError) as e:
            rust_notes.append(f"attempt 1 (system toolchain): {normalise(str(e))}")
    if rust_cov is None and not args.no_rust_cov:
        tc = toolchain_1_90()
        if tc is None:
            rust_notes.append("attempt 2 (rustup 1.90, LLVM 20) not available")
        else:
            try:
                rd2 = SCRATCH / "rust-190"
                rust_cov = finish_rust_cov(start_rust_cov(rd2, tc), rd2, tc, set(src.keys()))
                rust_tc_used = "rustup 1.90 rustc with its matching llvm-profdata/llvm-cov (LLVM 20.1.8)"
            except (RuntimeError, OSError, subprocess.SubprocessError, ValueError, KeyError) as e:
                rust_notes.append(f"attempt 2 (rustup 1.90): {normalise(str(e))}")
    if args.no_rust_cov:
        rust_notes.append("not run (--no-rust-cov)")
    rust_note = "; ".join(rust_notes) if rust_notes else "not run"

    def rust_line(file, line):
        if rust_cov is None or file not in rust_cov:
            return None
        return rust_cov[file].get(line)

    def rust_hit_any(sites):
        """sites: (file, line). True when any site ran, False when all measured zero, None when unmeasured."""
        seen = [rust_line(f, l) for f, l in sites]
        if any(v is not None and v > 0 for v in seen):
            return True
        if any(v is not None for v in seen):
            return False
        return None

    # --- program-level facts
    prog_info = {}
    for p in programs:
        rec = corpus.get(p.stem, {"status": "missing", "run": False, "static": set(), "exec": set(), "emitted": False})
        m2 = re.match(r"^rule_tests_([a-z]+)_(\d+)_(ok|fail|run)", p.stem)
        rid = f"R-{m2.group(1).upper()}-{m2.group(2)}" if m2 else None
        kind = m2.group(3) if m2 else "-"
        prog_info[p.stem] = {"path": p, "rule": rid, "kind": kind, **rec}
    ran = [k for k, v in prog_info.items() if v["run"]]

    # Downward: which programs execute each rt_ function (measured) and which statically compile it
    rt_exec_count = {r: 0 for r in rt_defs}
    rt_static_run = {r: 0 for r in rt_defs}
    rt_static_skip = {r: 0 for r in rt_defs}
    for k, v in prog_info.items():
        for r in rt_defs:
            if r in v["exec"]:
                rt_exec_count[r] += 1
            if r in v["static"]:
                if v["run"]:
                    rt_static_run[r] += 1
                else:
                    rt_static_skip[r] += 1

    # --- rule-level facts (name-based)
    rule_tests = {}
    for rid in rule_ids:
        pre = rule_prefix(rid)
        ok = {t["name"] for t in tests if t["name"].startswith(pre) and re.search(r"_ok(_|$)", t["name"])}
        fail = {t["name"] for t in tests if t["name"].startswith(pre) and re.search(r"_fail(_|$)", t["name"])}
        row = table_rows.get(rid)
        if row:
            for col, bucket in (("ok", ok), ("fail", fail)):
                nm = row[col].strip("` ")
                if nm in test_names:
                    bucket.add(nm)
        rule_tests[rid] = {"ok": ok, "fail": fail}

    # Rule implementation sites: non-test raw lines naming the rule id, outside rule_tests.rs
    rule_sites = {rid: [] for rid in rule_ids}
    for fname, s in src.items():
        if fname in ("rule_tests.rs", "sim_tests.rs"):
            continue
        for i, ln in s.nontest_raw():
            for rid in set(re.findall(r"R-[A-Z]+-\d+", ln)):
                if rid in rule_sites:
                    rule_sites[rid].append((fname, i + 1))
    code_sites = {}
    for code in err_codes:
        code_sites[code] = []
        for fname, s in src.items():
            if fname in ("rule_tests.rs", "sim_tests.rs"):
                continue
            for i, ln in s.nontest_raw():
                if re.search(r'"' + code + r'"', ln):
                    code_sites[code].append((fname, i + 1))
    code_test_mentions = {}
    for code in err_codes:
        rx = re.compile(r'"' + code + r'"')
        code_test_mentions[code] = [t for t in tests if rx.search(t["body"])]

    rule_program_names = {}
    for k, v in prog_info.items():
        if v["rule"]:
            rule_program_names.setdefault(v["rule"], []).append(k)

    rule_fail_measured = {}
    for rid in rule_ids:
        codes = [c for c, rs in err_codes.items() if rid in rs]
        vals = [rust_hit_any(code_sites[c]) for c in codes]
        if rust_cov is None:
            rule_fail_measured[rid] = None
        elif any(vals):
            rule_fail_measured[rid] = True
        elif codes:
            rule_fail_measured[rid] = False
        else:
            rule_fail_measured[rid] = None

    # --- builtin facts
    b_chk_sites, b_int_sites, b_cg_fns, b_arm_sites = {}, {}, {}, {}
    cg_raw_all = cgen.split("\n")
    cg_fn_of_line = innermost(item_spans(clean_lines(cgen)), len(cg_raw_all))
    cg_fn_rt = {}
    for fname, s in src.items():
        owner = innermost(s.spans, len(s.raw))
        for i, ln in s.nontest_raw():
            for b in builtins:
                if re.search(r'"' + b + r'"', ln):
                    if fname == "checker.rs":
                        b_chk_sites.setdefault(b, []).append((fname, i + 1))
                    elif fname == "interp.rs":
                        b_int_sites.setdefault(b, []).append((fname, i + 1))
                    if fname in ("types.rs", "interp.rs", "checker.rs") and re.match(
                        r'^\s*(?:"\w+"\s*\|\s*)*"' + b + r'"\s*(\||=>|if)', ln
                    ):
                        b_arm_sites.setdefault(b, []).append((fname, i + 1))
    for i, ln in enumerate(cg_raw_all):
        for b in builtins:
            if re.search(r'"' + b + r'"', ln):
                fn = cg_fn_of_line[i] or "(top level)"
                b_cg_fns.setdefault(b, set()).add(fn)
    cg_fn_rt_map = {}
    cg_all_spans = item_spans(clean_lines(cgen))
    for kind, name, s_, e_ in cg_all_spans:
        if kind == "fn":
            names = set(re.findall(r"\b(rt_\w+)\b", "\n".join(cg_raw_all[s_ : e_ + 1])))
            cg_fn_rt_map[name] = names & set(rt_defs)
    b_rt_deps = {}
    for b in builtins:
        deps = set()
        for fn in b_cg_fns.get(b, ()):
            deps |= cg_fn_rt_map.get(fn, set())
        b_rt_deps[b] = deps

    b_unit = {b: test_mentions([t for t in tests if t["layer"] == "L1"], call_rx(b)) for b in builtins}
    b_unit_str = {b: test_mentions([t for t in tests if t["layer"] == "L1"], re.compile(r'"' + b + r'"')) for b in builtins}
    b_l4 = {b: test_mentions([t for t in tests if t["layer"] == "L4"], call_rx(b)) for b in builtins}
    b_programs = {}
    host_cm = sorted((PROTO / "tests" / "host").glob("*.cm"))
    broker_cm = sorted((REPO / "broker").glob("*.cm"))
    for b in builtins:
        rx = call_rx(b)
        b_programs[b] = [k for k, v in prog_info.items() if rx.search(v["path"].read_text(encoding="utf-8"))]
    b_host = {b: [p.name for p in host_cm if call_rx(b).search(p.read_text(encoding="utf-8"))] for b in builtins}
    b_broker = {b: [p.name for p in broker_cm if call_rx(b).search(p.read_text(encoding="utf-8"))] for b in builtins}
    b_measured_arm = {}
    for b in builtins:
        b_measured_arm[b] = rust_hit_any(b_arm_sites.get(b, [])) if b_arm_sites.get(b) else None

    # --- AST / token / op components
    tok_test = {}
    lex_par_tests = [t for t in tests if t["file"] in ("lexer.rs", "parser.rs")]
    for v in toks:
        rx = re.compile(r"\bTok::" + v + r"\b")
        tok_test[v] = test_mentions(lex_par_tests, rx)
    lex_prop_tests = [t["name"] for t in lex_par_tests if re.search(r"round|prop", t["name"])]

    def ast_refs(variant, kind):
        rx = re.compile(r"\b" + kind + r"::" + variant + r"\b")
        fns = {"cgen": set(), "types": set(), "interp": set(), "parser": set()}
        for fname, key in (("cgen.rs", "cgen"), ("types.rs", "types"), ("interp.rs", "interp"), ("parser.rs", "parser")):
            s = src[fname]
            owner = innermost(s.spans, len(s.raw))
            for i, ln in s.nontest_raw():
                if rx.search(s.clean[i]):
                    fns[key].add(owner[i] or "(top level)")
        return fns

    ast_info = {}
    for v in expr_variants:
        ast_info[("ExprKind", v)] = ast_refs(v, "ExprKind")
    for v in stmt_variants:
        ast_info[("Stmt", v)] = ast_refs(v, "Stmt")
    ast_tests = {}
    for (kind, v) in ast_info:
        rx = re.compile(r"\b" + kind + r"::" + v + r"\b")
        ast_tests[(kind, v)] = test_mentions(tests, rx)

    op_info = {}
    interp = src["interp.rs"]
    for v in op_variants:
        rx = re.compile(r"\bOp::" + v + r"\b")
        sites = [(interp.name, i + 1) for i, ln in interp.nontest_raw() if rx.search(interp.clean[i])]
        op_info[v] = {"sites": sites, "hit": rust_hit_any(sites)}

    # --- component test presence (name-based)
    comp_tests = {}
    for fname, s in list(src.items()) + [("tests/" + k, v) for k, v in integ.items()]:
        comp_tests[fname] = len(s.tests)

    # =========================================================== holes
    holes = []

    def hole(tier, kind, item, detail, evidence):
        holes.append({"tier": tier, "kind": kind, "item": item, "detail": detail, "evidence": evidence})

    KIND_ORDER = {
        "H1 rt_ not executed by any corpus program": 1,
        "H2 Op not executed by unit tests": 2,
        "H3 builtin with no test at any layer": 3,
        "H4 rule missing OK or FAIL test": 4,
        "H5 rule not implemented or skipped": 5,
        "H6 builtin with no L1 unit test": 6,
        "H7 AST variant with no L1 unit test": 7,
        "H8 token kind with no lexer or parser test": 8,
        "H9 error code with no test": 9,
        "H10 rt_ reached only by corpus (no L0 test)": 10,
        "H11 component with no unit test": 11,
        "H12 lexer and parser have no property test (47.2)": 12,
    }

    def rt_evidence():
        return "measured (gcov, corpus) + name-based (no C unit test exists)"

    for r in rt_defs:
        if rt_exec_count[r] == 0:
            why = []
            if rt_static_skip[r]:
                why.append(f"statically reached only by {rt_static_skip[r]} skipped program(s)")
            elif rt_static_run[r]:
                why.append(f"statically reached by {rt_static_run[r]} run program(s), never executed")
            else:
                why.append("not emitted by any corpus program")
            hole(1, "H1 rt_ not executed by any corpus program", r, "; ".join(why), "measured (gcov)")
        else:
            hole(10, "H10 rt_ reached only by corpus (no L0 test)", r,
                 f"executed by {rt_exec_count[r]} program(s); no C unit test", rt_evidence())

    for v in op_variants:
        if rust_cov is None:
            continue
        if op_info[v]["hit"] is False:
            hole(1, "H2 Op not executed by unit tests", "Op::" + v,
                 "its construction and dispatch lines are never run by the unit tests", "measured (Rust llvm-cov)")

    evidence_name = "name-based (grep of src, tests, programs)"
    for b in builtins:
        l1 = bool(b_unit[b]) or bool(b_unit_str[b])
        measured_l1 = b_measured_arm[b] is True
        l3 = bool(b_programs[b])
        l4 = bool(b_l4[b] or b_host[b] or b_broker[b])
        if not l1 and not measured_l1 and not l3 and not l4:
            hole(2, "H3 builtin with no test at any layer", b,
                 "no unit test, no program, no host or broker source uses it", evidence_name)
        elif not l1 and not measured_l1:
            hole(4, "H6 builtin with no L1 unit test", b,
                 f"only reached by {len(b_programs[b])} program(s) and {len(b_host[b]) + len(b_broker[b])} host/broker source(s) (47.3)",
                 evidence_name)

    for rid in rule_ids:
        row = table_rows.get(rid)
        ok_n, fail_n = len(rule_tests[rid]["ok"]), len(rule_tests[rid]["fail"])
        progs = rule_program_names.get(rid, [])
        if (row and row["status"].startswith(("skipped", "not implemented"))) or not rule_sites[rid]:
            status = row["status"] if row else "no row in RULE_FINDINGS coverage table"
            hole(3, "H5 rule not implemented or skipped", rid,
                 f"status: {status[:80]}; implementation sites: {len(rule_sites[rid])}", "name-based (table)")
        elif ok_n == 0 or fail_n == 0:
            miss = [x for x, c in (("OK", ok_n), ("FAIL", fail_n)) if c == 0]
            hole(3, "H4 rule missing OK or FAIL test", rid,
                 "missing " + " and ".join(miss) + " unit test; " + f"{len(progs)} corpus program(s) named for it",
                 "name-based (table and fn names)")

    for c in err_codes:
        if code_sites[c] and not code_test_mentions[c]:
            hole(3, "H9 error code with no test", c,
                 "no test body contains the code literal", "name-based (grep of test bodies)")

    for (kind, v), info in ast_info.items():
        if not ast_tests[(kind, v)]:
            hole(3, "H7 AST variant with no L1 unit test", f"{kind}::{v}",
                 "no unit test names it; the corpus is its only test", "name-based (grep of test bodies)")

    for v in toks:
        if not tok_test[v]:
            hole(3, "H8 token kind with no lexer or parser test", "Tok::" + v,
                 "no lexer or parser test names it", "name-based (grep of test bodies)")

    for fname in ("cgen.rs", "layout.rs", "main.rs"):
        n = comp_tests.get(fname, 0)
        if n == 0:
            hole(4, "H11 component with no unit test", fname,
                 "0 unit tests in this file; reached only through the corpus (diff_c.rs) or host tests",
                 "name-based (test count)")

    if not lex_prop_tests:
        hole(4, "H12 lexer and parser have no property test (47.2)", "lexer.rs, parser.rs",
             "no round-trip or property test in either file", "name-based")

    holes.sort(key=lambda h: (h["tier"], KIND_ORDER[h["kind"]], h["item"]))
    kind_counts = {}
    for h in holes:
        kind_counts[h["kind"]] = kind_counts.get(h["kind"], 0) + 1

    # =========================================================== output
    L = []
    w = L.append
    w("# TRACE_MATRIX: layers, upward and downward matrices, holes")
    w("")
    w("Status: current")
    w("Area: verification")
    w("Generated by: prototype/tools/trace_matrix.py")
    w("")
    w("Generated by `prototype/tools/trace_matrix.py` (DECISIONS.md 47.1). Do not edit by hand; run the script.")
    w("")
    w(f"Inputs: `caiman-proto` corpus binary: {bin_note}, "
      f"`{tool_version(['gcc', '--version'])}`, `{tool_version(['rustc', '-V'])}`, `{tool_version(['llvm-cov', '--version'])}`.")
    w("")
    w("Measured data: corpus gcov (every program in `prototype/tests/programs` and `prototype/examples`). "
      "Rust line coverage: " + (f"measured (instrumented unit tests, llvm-cov; {rust_tc_used})." if rust_cov is not None
                               else f"**not available** ({rust_note}); Rust columns are name-based."))
    w("")
    w("The corpus binary is built from the working tree at the time of the run, so the results describe the "
      "source as it was then. Re-run the script after the source changes.")
    w("")

    # 1 Layer inventory
    w("## 1. Layer inventory")
    w("")
    n_run = len(ran)
    n_refused = sum(1 for v in prog_info.values() if not v["emitted"])
    n_skip = sum(1 for v in prog_info.values() if v["emitted"] and not v["run"])
    n_fail_run = sum(1 for v in prog_info.values() if v["run"] and "killed" in v["status"])
    rows = [
        ["L0", "C runtime functions (`rt_*` defined in `RUNTIME`, cgen.rs)", len(rt_defs),
         f"{sum(1 for r in rt_defs if rt_emit_refs[r])} referenced by emitters; {len(rt_defs) - sum(1 for r in rt_defs if rt_emit_refs[r])} only by other runtime code or unused"],
        ["L0", "Token kinds (`Tok`, lexer.rs)", len(toks), f"{sum(1 for v in toks if tok_test[v])} named by a lexer or parser test"],
        ["L1", "Checker rule functions (types.rs + checker.rs fns naming a rule id or E-code)",
         sum(1 for fname in ("types.rs", "checker.rs") for kind, name, s, e in src[fname].spans
             if kind == "fn" and re.search(r"R-[A-Z]+-\d+|E\d{4}", "\n".join(src[fname].raw[s : e + 1]))),
         f"of {sum(1 for fname in ('types.rs', 'checker.rs') for kind, *_ in src[fname].spans if kind == 'fn')} functions in types.rs and checker.rs"],
        ["L1", "Interpreter operations (`Op` variants, interp.rs)", len(op_variants),
         (f"{sum(1 for v in op_variants if op_info[v]['hit'] is True)} run by unit tests (measured)" if rust_cov is not None else "Rust coverage not measured")],
        ["L1", "Emitter cases: AST variants handled by cgen.rs (`ExprKind` + `Stmt`)",
         len(expr_variants) + len(stmt_variants),
         f"{len(expr_variants)} ExprKind + {len(stmt_variants)} Stmt; cgen references {sum(1 for k, v in ast_info.items() if v['cgen'])} of them"],
        ["L1", "Unit tests in src/*.rs (checker, types, parser, lexer, interp, rule_tests, sim_tests, main)",
         sum(comp_tests[k] for k in comp_tests if not k.startswith("tests/")),
         f"rule_tests.rs: {comp_tests.get('rule_tests.rs', 0)}; cgen.rs and layout.rs: 0"],
        ["L2", "Calculus rules (`**R-XXX-n**` in docs/spec/CORE_CALCULUS.md)", len(rule_ids),
         f"{sum(1 for r in rule_ids if table_rows.get(r, {}).get('status') == 'tested')} marked tested in RULE_FINDINGS; "
         f"{sum(1 for r in rule_ids if not table_rows.get(r))} with no coverage row"],
        ["L2", "Builtins (checker tables + types.rs `call` arms)", len(builtins),
         f"{sum(1 for b in builtins if b_programs[b])} used by at least one corpus or example program"],
        ["L3", "Programs: examples/ and tests/programs/", len(programs),
         f"{n_run} run; {n_skip} compiled but not run (tcp_*/arg()); {n_refused} refused by the checker (negative tests)"],
        ["L4", "Broker programs (broker/*.cm) and host test programs (tests/host/*.cm)",
         len(broker_cm) + len(host_cm), f"host_c.rs tests: {comp_tests.get('tests/host_c.rs', 0)}; broker K/D/N driven by broker/run_all.sh"],
        ["L4", "Integration tests (tests/*.rs)", sum(comp_tests[k] for k in comp_tests if k.startswith("tests/")),
         "diff_c.rs (corpus differential, L3), host_c.rs, split_c.rs, sim_cli.rs"],
        ["L4", "Benchmark scripts (bench/, excluding the Rust loadgen build output)",
         sum(1 for p in (REPO / "bench").rglob("*") if p.is_file() and "target" not in p.parts and p.suffix in (".py", ".sh", ".rs", ".cm") ),
         "bench/run_paired.py, bench/docker/*, bench/loadgen (Rust); they drive the broker, not builtins by name"],
    ]
    w(table(["Layer", "Item", "Count", "Notes"], rows))
    w("")
    w(f"Holes found: {len(holes)} (by kind below). Rule ids: {len(rule_ids)}; builtins: {len(builtins)}; rt_ functions: {len(rt_defs)}.")
    w("")

    # 2 Upward matrix
    w("## 2. Upward matrix: features")
    w("")
    w("Name-based columns are grep matches. `L1 measured` is Rust line coverage of the unit tests (n/a when not measured). "
      "A program counts for a rule when its file name starts with `rule_tests_<id>_`.")
    w("")
    w("### 2a. Calculus rules (L2)")
    w("")
    rrows = []
    for rid in rule_ids:
        row = table_rows.get(rid, {})
        codes = [c for c, rs in err_codes.items() if rid in rs]
        rt = rule_tests[rid]
        progs = rule_program_names.get(rid, [])
        pk = {"ok": 0, "fail": 0, "run": 0}
        for k in progs:
            pk[prog_info[k]["kind"]] = pk.get(prog_info[k]["kind"], 0) + 1
        meas = rule_fail_measured.get(rid)
        rrows.append([
            rid,
            (row.get("status", "no row")[:40] or "-"),
            len(rule_sites[rid]),
            ", ".join(codes) or "-",
            f"{len(rt['ok'])} / {len(rt['fail'])}",
            "-" if meas is None else ("yes" if meas else "no"),
            f"{pk.get('ok', 0)} / {pk.get('fail', 0)} / {pk.get('run', 0)}",
        ])
    w(table(["Rule", "RULE_FINDINGS status", "Impl. sites (non-test lines)", "Error codes", "L1 unit tests OK / FAIL (name-based)",
             "L1 measured: fail site reached", "L3 programs OK / FAIL / run"], rrows))
    w("")
    w("### 2b. Builtins (L2)")
    w("")
    brows = []
    for b in builtins:
        brows.append([
            "`" + b + "`",
            len(b_chk_sites.get(b, [])),
            len(b_int_sites.get(b, [])),
            short(b_cg_fns.get(b, set()), 3),
            short(b_rt_deps[b], 4),
            len(b_unit[b]) + len(b_unit_str[b]),
            "-" if b_measured_arm[b] is None else ("yes" if b_measured_arm[b] else "no"),
            len(b_programs[b]),
            len(b_host[b]) + len(b_broker[b]) + len(b_l4[b]),
        ])
    w(table(["Builtin", "checker.rs sites", "interp.rs sites", "cgen emitter fns", "rt_ deps (via emitter)",
             "L1 unit tests (name-based)", "L1 measured: arm reached", "L3 programs", "L4 sources"], brows))
    w("")
    w("### 2c. Components at L1")
    w("")
    crows = []
    for v in toks:
        crows.append(["Tok::" + v, "lexer", len(tok_test[v]), "-", "-"])
    for (kind, v), info in ast_info.items():
        crows.append([f"{kind}::{v}", "parser / cgen / types / interp",
                      len(ast_tests[(kind, v)]),
                      short(info["cgen"], 2), short(info["interp"] | info["types"], 2)])
    for v in op_variants:
        meas = op_info[v]["hit"]
        crows.append(["Op::" + v, "interp", "-", "-", "-" if meas is None else ("run by unit tests" if meas else "not run by unit tests")])
    w(table(["Component", "Layer / where", "Unit tests naming it (name-based)", "cgen fns", "interp or types fns / measured"], crows))
    w("")

    # 3 Downward matrix
    w("## 3. Downward matrix: runtime functions (L0) and the corpus")
    w("")
    w("`emitter fns` lists the cgen.rs functions that write each `rt_` name into emitted C. "
      "`corpus executed` is measured with gcov over the programs that were run; "
      "`static (skipped)` counts skipped programs whose compiled C contains the function. "
      "No C unit test exists for any `rt_` function, so the L0 test count is 0 for all of them.")
    w("")
    drows = []
    for r in rt_defs:
        drows.append([
            "`" + r + "`",
            short(set(rt_emit_refs[r].keys()), 3),
            len(rt_callers[r]),
            rt_exec_count[r],
            rt_static_skip[r],
            "0",
        ])
    w(table(["rt_ function", "emitter fns (static reference)", "runtime callers", "corpus programs executing it (measured)",
             "static (skipped programs)", "L0 tests"], drows))
    w("")
    w("### Program results (L3)")
    w("")
    prows = []
    for k in sorted(prog_info):
        v = prog_info[k]
        nrt = len(v["exec"] & set(rt_defs))
        prows.append([k, v["kind"], v["rule"] or "-", v["status"], nrt if v["run"] else "-"])
    w(table(["Program", "Kind", "Rule", "Status", "rt_ functions executed"], prows))
    w("")

    # 4 Holes
    w("## 4. Holes")
    w("")
    w("A hole is an operation reached only by a higher layer, or with no test at its own layer (DECISIONS.md 47.1, 47.3). "
      "Ranking: tier 1 (measured zero) first, then tier 2 (no test at any layer, or a rule without an OK or FAIL test), "
      "then tier 3 (naming gaps), then tier 4 (coverage only through higher layers).")
    w("")
    w("### Counts by kind")
    w("")
    krows = []
    for k in sorted(KIND_ORDER, key=lambda x: KIND_ORDER[x]):
        ev = "measured" if k.startswith(("H1 ", "H2 ")) else "name-based"
        if k.startswith("H10"):
            ev = "measured (corpus) + name-based"
        krows.append([k, kind_counts.get(k, 0), ev])
    w(table(["Kind", "Holes", "Evidence"], krows))
    w("")
    w(f"Total holes: {len(holes)}.")
    w("")
    w("### Top 10")
    w("")
    top = [[i + 1, h["kind"], h["item"], h["detail"], h["evidence"]] for i, h in enumerate(holes[:10])]
    w(table(["#", "Kind", "Item", "Detail", "Evidence"], top))
    w("")
    w("### All holes, ranked")
    w("")
    allrows = [[i + 1, h["tier"], h["kind"], h["item"], h["detail"], h["evidence"]] for i, h in enumerate(holes)]
    w(table(["#", "Tier", "Kind", "Item", "Detail", "Evidence"], allrows))
    w("")

    # 5 Method
    w("## 5. Method and limits")
    w("")
    w("- Name-based: a rule is linked to code by its id in comments (non-test lines), to tests by name prefix "
      "(`own_7_ok_...`) and by the OK and FAIL names in RULE_FINDINGS.md, to programs by `rule_tests_<id>_` file names. "
      "A builtin is linked by its string literal in src and by `name(` in test bodies and program sources.")
    w("- Measured (gcov): every `rt_` function is measured per program. A program that was not run contributes only static reach.")
    w("- Programs killed at the 20 s timeout write no gcov data, so their execution counts are zero.")
    w("- Rust measurement attempts: " + (rust_note or "none") + ".")
    w("- Measured (Rust): " + (f"line counts from the instrumented unit tests ({rust_tc_used}); an arm is 'reached' when its line ran."
                              if rust_cov is not None else f"not available: {rust_note}."))
    w("- Not done: C runtime unit tests (none exist; the matrix counts their absence as L0 holes), property tests for the "
      "lexer and parser (47.2; none exist), per-rule ok-path measurement in Rust (only the fail-site is measured).")
    w("- The rule count is the number of `**R-XXX-n**` definitions in docs/spec/CORE_CALCULUS.md. RULE_FINDINGS.md's own count (82) is older.")
    w("")
    OUT.write_text("\n".join(L), encoding="utf-8")

    if rust_proc is not None and rust_cov is None and rust_proc.poll() is None:
        rust_proc.kill()
    if not args.keep_scratch:
        shutil.rmtree(SCRATCH, ignore_errors=True)
    print(f"wrote {OUT}")
    print("counts: rt_=%d tokens=%d rules=%d builtins=%d programs=%d run=%d holes=%d rust=%s" % (
        len(rt_defs), len(toks), len(rule_ids), len(builtins), len(programs), n_run, len(holes),
        "measured" if rust_cov is not None else ("n/a: " + str(rust_note))))
    for k in sorted(KIND_ORDER, key=lambda x: KIND_ORDER[x]):
        print(f"  {kind_counts.get(k, 0):4d}  {k}")


if __name__ == "__main__":
    main()
