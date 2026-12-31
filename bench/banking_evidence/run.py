#!/usr/bin/env python3
"""Checker for the banking evidence twins (lane 384). It is not a benchmark and it measures nothing.

    run.py --check-prereg   validate prereg.json against the table of the lane and print its sha256
    run.py --build          build the Rust twin, the Java twin and the C build of the example engine
    run.py --diff           generate the differential files and compare the four output line kinds of the
                            Rust twin, the Java twin, the independent Python model and the engine, byte for byte
    run.py --provenance     print the versions, flags and file hashes an evidence run must quote

The evidence run (bars of prereg.json, host W) is a later item. Build outputs and generated files go under
scratch/banking_evidence (git-ignored) and are removed after use.
"""
import hashlib
import json
import os
import resource
import subprocess
import sys
from datetime import date

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
SCRATCH = os.path.join(ROOT, "scratch", "banking_evidence")
PREREG = os.path.join(HERE, "prereg.json")
SPEC = os.path.join(ROOT, "docs", "spec", "STREAM_TWIN_SPEC.md")
RUST_DIR = os.path.join(HERE, "twin_rust")
RUST_SRC = os.path.join(RUST_DIR, "src", "main.rs")
RUST_TOML = os.path.join(RUST_DIR, "Cargo.toml")
RUST_LOCK = os.path.join(RUST_DIR, "Cargo.lock")
JAVA_SRC = os.path.join(HERE, "twin_java", "Twin.java")
CASES = os.path.join(HERE, "cases", "edges.txt")
CASES_MAX = os.path.join(HERE, "cases", "edges_max.txt")
GEN = os.path.join(ROOT, "prototype", "tests", "stream_346", "gen_events.py")
MODEL = os.path.join(ROOT, "prototype", "tests", "stream_346", "model.py")
APP = os.path.join(ROOT, "examples", "apps", "stream_engine", "main.cm")
CFLAGS = os.path.join(ROOT, "tools", "default_cflags.txt")

RUST_TARGET = os.path.join(SCRATCH, "rust_target")
RUST_BIN = os.path.join(RUST_TARGET, "release", "stream-twin-rust")
JAVA_CLASSES = os.path.join(SCRATCH, "java_classes")
CAIMAN_TARGET = os.path.join(SCRATCH, "caiman_target")
ENGINE_DIR = os.path.join(SCRATCH, "engine")
ENGINE_BIN = os.path.join(ENGINE_DIR, "stream_engine")
DIFF_DIR = os.path.join(SCRATCH, "diff")

LINE_KINDS = ("alert ", "counters ", "resume ", "keys ")
RUN_LIMIT_S = 600
NO_TIMING = "the evidence run is a later item (lane 353 shape); this harness never times"

# The table of the lane (D4), written here independently of prereg.json so that the check compares two copies.
EXPECTED = {
    "M1": {"n": 10, "host": "W", "terms": {"M1.a": (">=", 0.50)}},
    "M2": {"n": 10, "host": "W", "terms": {"M2.a": ("<=", 2.00)}},
    "M3": {"n": 2, "host": "W", "terms": {"M3.a": ("<=", 1.10), "M3.b": ("<=", 1.5), "M3.c": ("<=", 0.5)}},
    "M4": {"n": 100, "host": "W", "terms": {"M4.a": (">=", 100), "M4.b": ("<=", 2.0)}},
    "M5": {"n": 100, "host": "any", "terms": {"M5.a": (">=", 100), "M5.b": (">=", 20)}},
    "M6": {"n": 6, "host": "any", "terms": {"M6.a": (">=", 6)}},
    "M7": {"n": 3, "host": "any", "terms": {"M7.a": (">=", 3)}},
}
MEASURE_KEYS = ("id", "name", "method", "unit", "direction", "bar", "n", "host", "source")
TOP_KEYS = ("measures", "baselines", "claims", "not_measured", "rules")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def sha256_text(text):
    return hashlib.sha256(text.encode("utf-8", "surrogateescape")).hexdigest()


def run(cmd, cwd=None, env=None, check=True, limit=None, scoped=False, timeout=RUN_LIMIT_S):
    """Runs a command with a wall limit; `limit` caps the address space, `scoped` uses a memory-capped scope
    (for the JVM and the sanitizer build, which cannot run under an address-space cap)."""
    if scoped:
        cmd = ["systemd-run", "--user", "--scope", "-q", "-p", "MemoryMax=6G", "-p", "MemorySwapMax=0", "--"] + list(cmd)

    def cap():
        if limit:
            resource.setrlimit(resource.RLIMIT_AS, (limit, limit))

    p = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, timeout=timeout, preexec_fn=cap)
    if check and p.returncode != 0:
        sys.stderr.write("command failed (%d): %s\n%s\n%s\n" % (
            p.returncode, " ".join(cmd), p.stdout.decode("utf-8", "replace")[-2000:], p.stderr.decode("utf-8", "replace")[-2000:]))
        raise SystemExit(1)
    return p


def out1(cmd):
    p = subprocess.run(cmd, capture_output=True, cwd=ROOT)
    text = (p.stdout + p.stderr).decode("utf-8", "replace").strip()
    return text.splitlines()[0] if text else "(no output)"


def git(*args):
    return subprocess.run(["git"] + list(args), capture_output=True, cwd=ROOT).stdout.decode().strip()


# ---------------------------------------------------------------- --check-prereg
def check_prereg():
    with open(PREREG, "rb") as f:
        raw = f.read()
    data = json.loads(raw)
    problems = []
    for k in TOP_KEYS:
        if k not in data:
            problems.append("missing top-level key " + k)
    ms = data.get("measures", [])
    ids = [m.get("id") for m in ms]
    if ids != list(EXPECTED):
        problems.append("measures are %s, expected exactly %s" % (ids, list(EXPECTED)))
    rows = []
    for m in ms:
        mid = m.get("id")
        for k in MEASURE_KEYS:
            if k not in m:
                problems.append("%s: missing field %s" % (mid, k))
        want = EXPECTED.get(mid)
        if not want:
            continue
        if m.get("n") != want["n"]:
            problems.append("%s: n is %r, expected %r" % (mid, m.get("n"), want["n"]))
        if m.get("host") != want["host"]:
            problems.append("%s: host is %r, expected %r" % (mid, m.get("host"), want["host"]))
        terms = {t["id"]: t for t in m.get("bar", {}).get("terms", [])}
        if set(terms) != set(want["terms"]):
            problems.append("%s: terms are %s, expected %s" % (mid, sorted(terms), sorted(want["terms"])))
        for tid, (op, val) in want["terms"].items():
            t = terms.get(tid)
            if t is None:
                continue
            if t.get("op") != op or t.get("value") != val:
                problems.append("%s: bar is %s %r, expected %s %r" % (tid, t.get("op"), t.get("value"), op, val))
            rows.append((mid, m.get("name"), tid, t.get("op"), t.get("value"), m.get("n"), m.get("host")))
    base = data.get("baselines", {})
    for k in ("B1", "B2", "common_rule", "workload"):
        if k not in base:
            problems.append("baselines: missing " + k)
    claim = data.get("claims", {}).get("only_comparative_sentence")
    if claim != "competitive with a naive Rust broker, using less memory":
        problems.append("claims: the comparative sentence is not the one of DECISIONS 62.3")
    if data.get("claims", {}).get("label") != "C via gcc -O2":
        problems.append("claims: the label is not 'C via gcc -O2'")
    print("prereg.json sha256 %s" % hashlib.sha256(raw).hexdigest())
    print("%-3s %-34s %-5s %-3s %-6s %-4s %s" % ("id", "measure", "term", "op", "bar", "n", "host"))
    for mid, name, tid, op, val, n, host in rows:
        print("%-3s %-34s %-5s %-3s %-6s %-4s %s" % (mid, name, tid, op, val, n, host))
    print("measures: %s" % " ".join(ids))
    if problems:
        for p in problems:
            print("PREREG PROBLEM: " + p)
        print("PREREG: FAIL")
        return 1
    print("PREREG: OK (seven measures, every bar, n and host equal to the table of the lane)")
    return 0


# ---------------------------------------------------------------- --build
def compiler_bin():
    env = os.environ.get("CAIMAN_PROTO_BIN")
    if env:
        return env
    return os.path.join(CAIMAN_TARGET, "release", "caiman-proto")


def build():
    os.makedirs(SCRATCH, exist_ok=True)
    with open(RUST_TOML) as f:
        toml = f.read()
    dep = toml.split("[dependencies]", 1)[1].split("[", 1)[0].strip()
    print("Cargo.toml [dependencies] section: %r" % dep)
    if dep:
        print("BUILD: FAIL (the Rust twin must have no dependencies)")
        return 1
    env = dict(os.environ, CARGO_TARGET_DIR=RUST_TARGET)
    run(["cargo", "build", "--release", "--offline", "--manifest-path", os.path.join(RUST_DIR, "Cargo.toml")],
        env=env, limit=4000000000, timeout=600)
    print("built " + RUST_BIN)
    if os.path.exists(RUST_LOCK):
        names = [l.split('"')[1] for l in open(RUST_LOCK) if l.startswith("name = ")]
        print("Cargo.lock packages: %s" % names)
        if names != ["stream-twin-rust"]:
            print("BUILD: FAIL (Cargo.lock names more than the package itself)")
            return 1
    os.makedirs(JAVA_CLASSES, exist_ok=True)
    p = run(["javac", "-Xlint:all", "-d", JAVA_CLASSES, JAVA_SRC], scoped=True, timeout=300)
    warn = (p.stdout + p.stderr).decode("utf-8", "replace").strip()
    print("javac -Xlint:all output: %r" % warn)
    if warn:
        print("BUILD: FAIL (javac printed a warning)")
        return 1
    # the C build of the example engine, the way prototype/tests/stream_346.rs does it
    cc = compiler_bin()
    if not os.path.exists(cc):
        print("building the compiler into " + CAIMAN_TARGET)
        run(["cargo", "build", "--release", "--offline", "--bin", "caiman-proto", "--manifest-path",
             os.path.join(ROOT, "prototype", "Cargo.toml")],
            env=dict(os.environ, CARGO_TARGET_DIR=CAIMAN_TARGET), limit=12000000000, timeout=3000)
    os.makedirs(ENGINE_DIR, exist_ok=True)
    c_file = os.path.join(ENGINE_DIR, "stream_engine.c")
    run([cc, "--emit-c", APP, "-o", c_file], timeout=300)
    run(["gcc", "-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o", ENGINE_BIN, c_file, "-lm"],
        timeout=600, scoped=True)
    print("built " + ENGINE_BIN)
    print("BUILD: OK")
    return 0


# ---------------------------------------------------------------- --diff
def diff_set():
    """(name, generator arguments or a committed file, MAX_KEYS or None). Sizes and seeds are those of prereg.json;
    G-k3 and GM are added to the lane's set (the hand-made file with a table of 3, and a start at the largest time)."""
    return [
        ("A1", ["--seed", "1", "--n", "20000"], None),
        ("A2", ["--seed", "2", "--n", "20000"], None),
        ("A3", ["--seed", "3", "--n", "20000"], None),
        ("B", ["--seed", "4", "--n", "200000", "--churn", "0.02"], None),
        ("C", ["--seed", "5", "--n", "20000", "--crlf"], None),
        ("D", ["--seed", "6", "--n", "20000", "--no-final-newline"], None),
        ("E", ["--seed", "7", "--n", "20000", "--bad-rate", "0.2"], None),
        ("F", ["--seed", "8", "--hostile"], None),
        ("G", CASES, None),
        ("G-k3", CASES, 3),
        ("GM", CASES_MAX, None),
        ("A1-k16", ["--seed", "1", "--n", "20000"], 16),
        ("B-k16", ["--seed", "4", "--n", "200000", "--churn", "0.02"], 16),
        ("E-k16", ["--seed", "7", "--n", "20000", "--bad-rate", "0.2"], 16),
        ("S", ("saturation", 4300000), None),
    ]


def write_saturation_file(path, n):
    """One key, n events of the largest amount at one time: every sum and product of the engine reaches 2^62."""
    line = b"7,1000000,1099511627776\n"
    with open(path, "wb") as f:
        for _ in range(n // 100000):
            f.write(line * 100000)
        f.write(line * (n % 100000))


def four_kinds(text):
    keep = [l for l in text.split("\n") if l.startswith(LINE_KINDS)]
    return "".join(l + "\n" for l in keep)


def counters_of(text):
    for l in text.split("\n"):
        if l.startswith("counters "):
            return {kv.split("=")[0]: int(kv.split("=")[1]) for kv in l.split()[1:]}
    return {}


def run_rust(path, mk):
    cmd = [RUST_BIN, path] + ([str(mk)] if mk else [])
    p = run(cmd, limit=4000000000, check=False)
    return p.stdout.decode("utf-8", "surrogateescape"), p.returncode, p.stderr


def run_java(path, mk):
    cmd = ["java", "-Xmx512m", "-cp", JAVA_CLASSES, "Twin", path] + ([str(mk)] if mk else [])
    p = run(cmd, scoped=True, check=False)
    return p.stdout.decode("utf-8", "surrogateescape"), p.returncode, p.stderr


def run_model(path, mk):
    cfg = ["max_keys=%d" % mk, "sweep_every=%d" % mk] if mk else []
    p = run(["python3", "-I", MODEL] + cfg + [path], limit=4000000000, check=False)
    return p.stdout.decode("utf-8", "surrogateescape"), p.returncode, p.stderr


def run_engine(path, mk):
    cmd = [ENGINE_BIN, "file", path, "4096"] + ([str(mk)] if mk else [])
    env = dict(os.environ, ASAN_OPTIONS="detect_leaks=1")
    p = run(cmd, env=env, scoped=True, check=False, cwd=ENGINE_DIR)
    err = p.stderr.decode("utf-8", "replace")
    if "AddressSanitizer" in err or "runtime error:" in err:
        return "SANITIZER REPORT: " + err[:300], 1, p.stderr
    return p.stdout.decode("utf-8", "surrogateescape"), p.returncode, p.stderr


def diff():
    os.makedirs(DIFF_DIR, exist_ok=True)
    have_engine = os.path.exists(ENGINE_BIN)
    for need in (RUST_BIN, os.path.join(JAVA_CLASSES, "Twin.class")):
        if not os.path.exists(need):
            print("missing %s: run --build first" % need)
            return 2
    print("engine: %s" % ("present (gcc -O0, ASan and UBSan, file mode, chunk 4096)" if have_engine else "ABSENT: diff against the Python model only"))
    failures = 0
    totals = {k: 0 for k in ("read", "applied", "late", "future", "bad", "refused", "evicted", "sweeps", "alerts", "saturated")}
    alerts_a = {}
    for name, gen_args, mk in diff_set():
        if isinstance(gen_args, str):
            path = gen_args
            if not os.path.exists(path):
                print("%-7s missing %s" % (name, path))
                failures += 1
                continue
        elif isinstance(gen_args, tuple):
            path = os.path.join(DIFF_DIR, name + ".txt")
            write_saturation_file(path, gen_args[1])
        else:
            path = os.path.join(DIFF_DIR, name + ".txt")
            run(["python3", "-I", GEN, path] + gen_args)
        results = {}
        for who, fn in (("rust", run_rust), ("java", run_java), ("model", run_model)) + ((("engine", run_engine),) if have_engine else ()):
            text, rc, err = fn(path, mk)
            results[who] = (four_kinds(text), rc, text)
        ref_who = "engine" if have_engine else "model"
        ref = results[ref_who][0]
        bad = [w for w, (t, rc, _) in results.items() if t != ref or rc != 0 or not t]
        n_lines = ref.count("\n")
        digest = sha256_text(ref)
        c = counters_of(ref)
        if name in ("A1", "A2", "A3"):
            alerts_a[name] = c.get("alerts", 0)
        for k in totals:
            totals[k] += c.get(k, 0)
        status = "PASS" if not bad else "FAIL (differs from %s: %s)" % (ref_who, ",".join(bad))
        print("%-7s lines=%-6d sha256=%s %s" % (name, n_lines, digest, status))
        if bad:
            failures += 1
            for w in bad:
                t = results[w][0]
                a, b = t.split("\n"), ref.split("\n")
                for i in range(max(len(a), len(b))):
                    if i >= len(a) or i >= len(b) or a[i] != b[i]:
                        print("    first difference (%s vs %s) at compared line %d:\n      %s: %s\n      %s: %s" % (
                            w, ref_who, i + 1, w, a[i] if i < len(a) else "(end)", ref_who, b[i] if i < len(b) else "(end)"))
                        break
        if not isinstance(gen_args, str):
            os.remove(path)
    print("totals over the set: " + " ".join("%s=%d" % kv for kv in totals.items()))
    print("alert lines in A1, A2, A3: %s" % alerts_a)
    weak = [k for k in alerts_a if alerts_a[k] < 5] + [k for k in ("late", "future", "bad", "refused", "evicted", "saturated") if totals[k] < 1]
    if len(alerts_a) < 3:
        weak.append("A1 to A3 missing")
    if weak:
        print("the set is too weak to prove anything: %s" % weak)
        failures += 1
    verdict = "PASS" if not failures else "FAIL"
    if verdict == "PASS" and not have_engine:
        verdict = "PASS (engine absent)"
    print("DIFF: " + verdict)
    return 0 if not failures else 1


# ---------------------------------------------------------------- --provenance
def provenance():
    print("harness: bench/banking_evidence/run.py (checker; nothing is measured)")
    print("date: %s" % date.today().isoformat())  # a label for the record, not a measurement
    print("compiler commit: %s" % git("rev-parse", "HEAD"))
    print("tree clean: %s" % ("yes" if not git("status", "--porcelain") else "no"))
    print("rustc: %s" % out1(["rustc", "--version"]))
    print("cargo: %s" % out1(["cargo", "--version"]))
    print("javac: %s" % out1(["javac", "-version"]))
    jv = subprocess.run(["java", "-version"], capture_output=True).stderr.decode().strip().splitlines()
    print("java: %s" % " | ".join(jv))
    print("gcc: %s" % out1(["gcc", "--version"]))
    print("flags (tools/default_cflags.txt): %s" % open(CFLAGS).read().split("\n")[0].strip())
    for label, path in (("prereg.json", PREREG), ("spec STREAM_TWIN_SPEC.md", SPEC), ("twin_rust/src/main.rs", RUST_SRC),
                        ("twin_rust/Cargo.toml", RUST_TOML), ("twin_rust/Cargo.lock", RUST_LOCK),
                        ("twin_java/Twin.java", JAVA_SRC), ("cases/edges.txt", CASES), ("cases/edges_max.txt", CASES_MAX)):
        print("sha256 %-26s %s" % (label, sha256_file(path) if os.path.exists(path) else "(absent)"))
    return 0


def main(argv):
    if any(a in ("--time", "--table") for a in argv):
        sys.stderr.write(NO_TIMING + "\n")
        return 2
    modes = {"--check-prereg": check_prereg, "--build": build, "--diff": diff, "--provenance": provenance}
    if len(argv) != 1 or argv[0] not in modes:
        sys.stderr.write("usage: run.py --check-prereg | --build | --diff | --provenance\n")
        return 2
    return modes[argv[0]]()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
