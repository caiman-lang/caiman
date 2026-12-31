#!/usr/bin/env python3
"""Seeded mutations of std/*.cm public functions, killed (or not) by prototype/tests/std programs run in the interpreter.
  std_mutate.py [--max 6] [--bin PATH] [--only ID[,ID]] [--op unqualify] [--out FILE] [--files A,B] [--equiv FILE]   writes prototype/tests/std_mutations.json
  std_mutate.py --check-lines [--files A,B]   read-only: exit 1 on a stale citation, a stale equivalent or a missing entry
  std_mutate.py --report [--only ID[,ID]] [--files A,B] [--out FILE]   read-only: kill ratio (killed / killable) and 0.80 bar status
A mutant is one operator swap or constant bump inside one function body. It is killed when a test program that calls the
function no longer meets its `// expect:` line (interpreter only: exit status, no `FAIL`, last printed line `done`, run-error text), or times out.
A mutant the front end rejects is `invalid` and counts neither way. Needs a built prototype (cargo build --release).
--files restricts the run to the named repository-relative files and merges the result into the existing json (the entries of the
other files stay); a piece no test program calls is printed as `untested: ID` and gets no entry (a missing test, not a survivor).
Each survivor is also recorded as `survived_at` {line, text, label}, the stripped original line, so a citation can be checked.
prototype/tests/std_mutations_equiv.json (lane 367) lists mutants shown equivalent, each with a `why`: a survivor that matches
a piece id, the original line text and the label moves to `equivalent`; `mutants`, `killed` and `invalid` keep their meaning."""
import json, os, re, shutil, socket, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import core_map as cm

OPS = [(" <= ", " < "), (" < ", " <= "), (" >= ", " > "), (" > ", " >= "), (" == ", " != "), (" != ", " == "),
       (" + ", " - "), (" - ", " + "), (" && ", " || "), (" || ", " && "), ("true", "false"), ("false", "true"),
       (" + 1", " + 2"), (" - 1", " - 2"), (" * ", " + "), (" / 8", " / 4"), (" - 8", " - 7"), ("Block", "Fail"), ("Fail", "Block"), ("=> v,", "=> v + 1,"), ("=> d,", "=> d + 1,"), (" 16)", " 8)"), (" 0;", " 1;"), ("(0)", "(1)")]


UNQUALIFY = re.compile(r"^(\s*)[A-Z]\w*::([A-Z]\w*)(\(.*?\))?(\s*=>.*)$")


def unqualify_mutants(lines, start, end):
    """The pattern operator of docs/design/TESTING_DESIGN.md 3.2 (lane 040): `Enum::Variant(..) =>` becomes `Variant(..) =>`.
    With the rule of 103.27/103.29 the mutant means the same (an equivalent mutant: it survives); on a checker that treats a bare
    uppercase name as a catch-all binding it changes the behaviour, so a test that notices kills it (docs/measurements/LANE_040_TESTS_DIFF.md)."""
    out = []
    for i in range(start, end):
        m = UNQUALIFY.match(lines[i])
        if m:
            out.append((i, m.group(1) + m.group(2) + (m.group(3) or "") + m.group(4), "unqualify the pattern %s" % m.group(2)))
    return out


def mutants(lines, start, end):
    """Deterministic list of (line index, new text, label) inside lines[start:end] (the function)."""
    out = []
    for i in range(start, end):
        ln = lines[i]
        if ln.lstrip().startswith("//"):
            continue
        for a, b in OPS:
            pos = ln.find(a)
            if pos >= 0:
                out.append((i, ln[:pos] + b + ln[pos + len(a):], "%s -> %s" % (a.strip(), b.strip())))
        if re.match(r"^\s+[a-z_]\w*\(.*\);$", ln) and not ln.lstrip().startswith(("return", "discard", "print")):
            out.append((i, "", "delete the call `%s`" % ln.strip()[:30]))  # a statement call with no value used
        m = re.search(r"(\w+)\)(;?)\s*$", ln)  # a call's last argument: bump it (wrappers have no operators)
        if m and "fn " not in ln:
            new = ln[:m.start()] + (str(int(m.group(1)) + 1) if m.group(1).isdigit() else m.group(1) + " + 1") + ")" + m.group(2)
            out.append((i, new, "last argument %s -> +1" % m.group(1)))
    return out

EQUIV_PATH = "prototype/tests/std_mutations_equiv.json"
KILL_BAR = 0.80


def killable_count(rec):
    """Killable mutants: valid mutants minus those classified as equivalent."""
    return max(0, rec["mutants"] - len(rec.get("equivalent", [])))


def kill_ratio(rec):
    """Killed over killable (mutants - equivalent); 1.0 when there are no killable mutants."""
    killable = killable_count(rec)
    return rec["killed"] / killable if killable > 0 else 1.0


def meets_kill_bar(rec, bar=KILL_BAR):
    return kill_ratio(rec) >= bar


def format_result_line(pid, r, bar=KILL_BAR):
    killable = killable_count(r)
    ratio = kill_ratio(r)
    status = "PASS" if ratio >= bar else "BELOW %.2f" % bar
    return "%-32s mutants %2d killable %2d killed %2d ratio %.2f (%s)%s%s" % (
        pid, r["mutants"], killable, r["killed"], ratio, status,
        "  SURVIVED: " + "; ".join(r["survived"]) if r.get("survived") else "",
        "  EQUIVALENT: " + "; ".join(r["equivalent"]) if r.get("equivalent") else "",
    )


def format_summary_line(results, bar=KILL_BAR):
    tot = sum(r["mutants"] for r in results.values())
    k = sum(r["killed"] for r in results.values())
    sv = sum(len(r.get("survived", [])) for r in results.values())
    eq = sum(len(r.get("equivalent", [])) for r in results.values())
    killable = max(0, tot - eq)
    ratio = k / killable if killable > 0 else 1.0
    below = sum(1 for r in results.values() if not meets_kill_bar(r, bar))
    return (
        "total mutants %d, equivalent %d, killable %d, killed %d, kill ratio %.2f "
        "(bar %.2f, below %d), survivors %d, functions with a kill %d of %d"
        % (tot, eq, killable, k, ratio, bar, below, sv,
           sum(r["killed"] > 0 for r in results.values()), len(results))
    )


def parse_files(arg):
    """The set of repository-relative files named by --files A,B (None: every file)."""
    return None if arg is None else {f.strip() for f in arg.split(",") if f.strip()}


def in_files(piece, files):
    return files is None or piece["file"] in files


def _module_import_name(std_file):
    parts = std_file.replace("\\", "/").split("/")
    if len(parts) >= 3 and parts[0] == "std":
        return "std." + parts[1]
    return "std." + os.path.splitext(os.path.basename(std_file))[0]


def runner_tests(root):
    """Discover Caiman test-runner files under prototype/tests/testing/std/ (recursively)."""
    d = os.path.join(root, "prototype/tests/testing/std")
    out = {}
    if not os.path.isdir(d):
        return out
    for base, _, fs in sorted(os.walk(d)):
        for f in sorted(fs):
            if not f.endswith(".cm"):
                continue
            path = os.path.join(base, f)
            rel = os.path.relpath(path, d).replace("\\", "/")
            text = open(path, encoding="utf-8", errors="replace").read()
            first = text.split("\n", 1)[0]
            m = re.match(r"//\s*expect:\s*(.*)", first)
            if m and m.group(1).strip().startswith("compile"):
                expect = m.group(1).strip()
            elif re.search(r"^\s*(?:test|examples)\b", text, re.M):
                expect = "ok"
            else:
                continue
            out["runner:" + rel] = {
                "file": rel,
                "src": path,
                "expect": expect,
                "calls": set(re.findall(r"\b([A-Za-z_]\w*)\s*\(", text)),
                "imports": set(re.findall(r"^\s*import\s+(std\.[A-Za-z0-9_.]+)\s*;", text, re.M)),
                "runner": True,
                "size": len(text),
            }
    return out


def all_tests(root):
    """Legacy prototype/tests/std programs plus runner files in prototype/tests/testing/std/."""
    out = {}
    for tid, t in cm.std_tests(root).items():
        src = os.path.join(root, "prototype/tests/std", t["file"])
        entry = dict(t)
        entry["src"] = src
        entry["runner"] = False
        entry["size"] = os.path.getsize(src) if os.path.isfile(src) else 0
        out[tid] = entry
    out.update(runner_tests(root))
    return out


def users_of(fn, tests, std_file=None):
    """The test programs that call fn and have an expectation a mutant can be run against."""
    imp = _module_import_name(std_file) if std_file else None
    out = []
    for t in tests.values():
        if fn not in t["calls"]:
            continue
        if not (t["expect"] in ("ok", "c-only ok") or t["expect"].startswith("run ")):
            continue
        if imp is not None and t.get("runner") and "imports" in t and imp not in t["imports"]:
            continue
        out.append(t)
    out.sort(key=lambda t: (t.get("size", 0), t["file"]))
    return out


def fmt(entries):
    return ["line %d: %s" % (e["line"], e["label"]) for e in entries]


def classify(pid, survivors, equiv):
    """survivors: (1-based line, stripped original text, label). A survivor whose piece id, text and label match a sidecar entry is
    equivalent (matched by text, so a line shift keeps it). Returns (survived, equivalent) as lists of {line, text, label}."""
    known = {(e["text"], e["label"]) for e in equiv.get(pid, [])}
    survived, equivalent = [], []
    for line, text, label in survivors:
        (equivalent if (text, label) in known else survived).append({"line": line, "text": text, "label": label})
    return survived, equivalent


def merge_record(old, new, in_scope):
    """The old record without the entries in scope, plus the new ones: the entries of files not in this run stay as they are."""
    out = {k: v for k, v in old.items() if not in_scope(k)}
    out.update(new)
    return out


def check_record(record, equiv, scope, lines_of, mutants_of, tested):
    """Problems found by --check-lines. scope: piece ids of the named files; lines_of(id): the source lines of its file (None if
    the piece is gone); mutants_of(id): the current (line, stripped text, label) mutants; tested: scope ids some test program calls."""
    problems = []
    for pid in sorted(scope):
        if pid in tested and pid not in record:
            problems.append("missing entry: %s" % pid)
        r = record.get(pid)
        lines = lines_of(pid)
        if r is not None and lines is None:
            problems.append("stale citation: %s is not a std piece any more" % pid)
        if r is not None and lines is not None:
            if r["survived"] and len(r.get("survived_at", [])) != len(r["survived"]):
                problems.append("old format: %s has survived strings without survived_at" % pid)
            for e in r.get("survived_at", []) + r.get("equivalent_at", []):
                now = lines[e["line"] - 1].strip() if 1 <= e["line"] <= len(lines) else None
                if now != e["text"]:
                    problems.append("stale citation: %s line %d %s (now: %s)" % (pid, e["line"], e["label"], now))
        have = {(t, lab) for _, t, lab in mutants_of(pid)} if lines is not None else set()
        for e in equiv.get(pid, []):
            if (e["text"], e["label"]) not in have:
                problems.append("stale equivalent: %s %s `%s`" % (pid, e["label"], e["text"]))
    return problems


def fn_span(lines, fn_line):
    """Index range of the function starting at 0-based fn_line (brace matched)."""
    depth, seen = 0, False
    for j in range(fn_line, len(lines)):
        for ch in lines[j]:
            if ch == "{": depth += 1; seen = True
            elif ch == "}": depth -= 1
        if seen and depth == 0:
            return fn_line, j + 1
    return fn_line, len(lines)


# lane 145: a c-only program names its loopback ports as 77xx literals (std_io_22..24). The jobs run in parallel threads, so two
# runs of one program would listen on the same port and one would fail (counted killed). Each c-only run gets free ports
# instead, as host_c.rs does since lane 069.
PORT_LITERAL = re.compile(r"(?<!\w)77\d\d(?!\w)")


def own_ports(prog, workdir):
    """The file to compile: prog with each 77xx literal replaced by a free loopback port (the same literal gets the same port
    within the program), written as m_ports.cm beside prog so that `import std.io` resolves as before. prog itself when it has none."""
    text = open(prog, encoding="utf-8").read()
    got = {}

    def free(m):
        if m.group(0) not in got:
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
                s.bind(("127.0.0.1", 0))
                got[m.group(0)] = str(s.getsockname()[1])
        return got[m.group(0)]

    new = PORT_LITERAL.sub(free, text)
    if not got:
        return prog
    path = os.path.join(workdir, "m_ports.cm")
    open(path, "w", encoding="utf-8").write(new)
    return path


def _run_env(workdir):
    std_dir = os.path.join(os.path.dirname(workdir), "std")
    if os.path.isdir(std_dir):
        env = dict(os.environ)
        env["CAIMAN_STD_ROOT"] = std_dir
        return env
    return None


def check_c(binp, prog, workdir):
    c, exe = os.path.join(workdir, "m.c"), os.path.join(workdir, "m.bin")
    env = _run_env(workdir)
    e = subprocess.run([binp, "--emit-c", own_ports(prog, workdir), "-o", c], cwd=workdir, env=env, capture_output=True, text=True)
    if e.returncode != 0:
        return None
    g = subprocess.run(["gcc", "-O0", "-w", "-o", exe, c, "-lm"], capture_output=True, text=True)
    if g.returncode != 0:
        return None
    try:
        r = subprocess.run([exe], cwd=workdir, capture_output=True, text=True, timeout=20)
    except subprocess.TimeoutExpired:
        return False
    return r.returncode == 0 and "FAIL" not in r.stdout and r.stdout.rstrip().endswith("done")


def check_runner(binp, prog, workdir, size=0):
    env = _run_env(workdir)
    jpath = os.path.join(workdir, "mut_result.jsonl")
    if os.path.exists(jpath):
        os.remove(jpath)
    t_ms = "30000" if size >= 15000 else "10000"
    t_sec = 35 if size >= 15000 else 15
    try:
        r = subprocess.run(
            [binp, "test", prog, "--engine", "interp", "--json", "--out", jpath, "--timeout-ms", t_ms],
            cwd=workdir, env=env, capture_output=True, text=True, timeout=t_sec,
        )
    except subprocess.TimeoutExpired:
        return False
    records = []
    if os.path.isfile(jpath):
        for ln in open(jpath, encoding="utf-8", errors="replace"):
            if ln.strip():
                try:
                    records.append(json.loads(ln))
                except ValueError:
                    pass
        os.remove(jpath)
    if r.returncode == 0:
        return True
    for rec in records:
        if rec.get("engine") == "front-end":
            return None
        reason = rec.get("reason") or ""
        if rec.get("verdict") == "error" and ("parse error" in reason or re.search(r"error\[E\d+\]", reason)) and "runtime error" not in reason:
            return None
    if records:
        return False
    err = r.stderr
    if "parse error" in err or (re.search(r"error\[E\d+\]", err) and "runtime error" not in err):
        return None
    return False


def check_one(binp, prog, workdir, expect, runner=False, size=0):
    if runner:
        return check_runner(binp, prog, workdir, size=size)
    if expect == "c-only ok":
        return check_c(binp, prog, workdir)
    env = _run_env(workdir)
    try:
        r = subprocess.run([binp, prog], cwd=workdir, env=env, capture_output=True, text=True, timeout=20)
    except subprocess.TimeoutExpired:
        return False
    out, err, st = r.stdout, r.stderr, r.returncode
    if "parse error" in err or re.search(r"error\[E\d+\]", err) and "runtime error" not in err:
        return None  # the front end rejects the mutant: invalid
    if expect == "ok":
        return st == 0 and "FAIL" not in out and out.rstrip().endswith("done")
    if expect.startswith("run "):
        msg = expect[4:]
        return st == 1 and (msg in out or msg in err)
    return True


def spread(ms, mx):
    """At most mx mutants, spread over the body."""
    return [ms[k * len(ms) // mx] for k in range(mx)] if len(ms) > mx else ms


def load_json(path):
    return json.load(open(path)) if os.path.isfile(path) else {}


def check_lines(root, files, mx, equiv, out):
    """--check-lines: no mutation run. Reads the record, the sidecar and the current std sources."""
    res = cm.scan(root)
    legacy_tests = cm.std_tests(root)
    tests = all_tests(root)
    all_std = {p["id"]: p for p in res["pieces"] if p["layer"] == "std"}
    pieces = {pid: p for pid, p in all_std.items() if in_files(p, files)}
    stems = None if files is None else {os.path.splitext(os.path.basename(f))[0] for f in files}
    record = load_json(out)
    covered_files = files if files is not None else {all_std[pid]["file"] for pid in record if pid in all_std}
    scope = set(pieces)
    for pid in list(record) + list(equiv):  # a piece that left std is still named by its record or sidecar entry
        if pid not in pieces and (stems is None or pid.split(".")[1:2] and pid.split(".")[1] in stems):
            scope.add(pid)
    cache = {}

    def lines_of(pid):
        if pid not in pieces:
            return None
        f = pieces[pid]["file"]
        if f not in cache:
            cache[f] = open(os.path.join(root, f), encoding="utf-8").read().split("\n")
        return cache[f]

    def mutants_of(pid):
        lines = lines_of(pid)
        s0, e0 = fn_span(lines, pieces[pid]["line"] - 1)
        return [(i + 1, lines[i].strip(), lab) for i, _, lab in spread(mutants(lines, s0, e0), mx)]

    tested = {
        pid for pid, p in pieces.items()
        if users_of(p["fn"], tests if p["file"] in covered_files else legacy_tests, std_file=p["file"])
    }
    problems = check_record(record, equiv, scope, lines_of, mutants_of, tested)
    for pr in problems:
        print(pr)
    print("check-lines: %d pieces, %d entries, %d tested, %d problems" % (len(pieces), sum(1 for k in record if k in scope), len(tested), len(problems)))
    return 1 if problems else 0


def report_ratios(root, files, only, out):
    record = load_json(out)
    pieces = {p["id"]: p for p in cm.scan(root)["pieces"] if p["layer"] == "std"}
    selected = {}
    for pid in sorted(record):
        if only and pid not in only:
            continue
        if files is not None:
            p = pieces.get(pid)
            if p is None or not in_files(p, files):
                continue
        selected[pid] = record[pid]
        print(format_result_line(pid, record[pid]))
    print(format_summary_line(selected))
    return 0 if all(meets_kill_bar(r) for r in selected.values()) else 1


def main(argv):
    root = cm.root_of(argv)
    binp = argv[argv.index("--bin") + 1] if "--bin" in argv else os.environ.get("CAIMAN_PROTO") or os.path.join(root, "prototype/target/release/caiman-proto")
    mx = int(argv[argv.index("--max") + 1]) if "--max" in argv else 6
    only = set(argv[argv.index("--only") + 1].split(",")) if "--only" in argv else None  # piece ids, comma separated
    op = argv[argv.index("--op") + 1] if "--op" in argv else None  # "unqualify": only the pattern operator
    files = parse_files(argv[argv.index("--files") + 1] if "--files" in argv else None)
    equiv = load_json(argv[argv.index("--equiv") + 1] if "--equiv" in argv else os.path.join(root, EQUIV_PATH))
    out = argv[argv.index("--out") + 1] if "--out" in argv else os.path.join(root, "prototype/tests/std_mutations.json")
    if "--check-lines" in argv:
        return check_lines(root, files, mx, equiv, out)
    if "--report" in argv:
        return report_ratios(root, files, only, out)
    res = cm.scan(root)
    tests = all_tests(root)
    os.makedirs(os.path.join(root, "scratch"), exist_ok=True)
    work = tempfile.mkdtemp(prefix="stdmut", dir=os.path.join(root, "scratch"))
    shutil.copytree(os.path.join(root, "std"), os.path.join(work, "std"))
    results = {}
    jobs, untested, scope = [], [], set()
    stems = None if files is None else {os.path.splitext(os.path.basename(f))[0] for f in files}
    for p in res["pieces"]:
        if p["layer"] != "std" or (only and p["id"] not in only) or not in_files(p, files):
            continue
        scope.add(p["id"])
        users = users_of(p["fn"], tests, std_file=p["file"])
        if not users:
            untested.append(p["id"])  # a missing test, not a survivor: no entry
            continue
        path = os.path.join(root, p["file"])
        lines = open(path).read().split("\n")
        s, e = fn_span(lines, p["line"] - 1)
        ms = spread(unqualify_mutants(lines, s, e) if op == "unqualify" else mutants(lines, s, e), mx)
        jobs.append((p, path, lines, ms, users))

    def run_job(job):
        p, path, lines, ms, users = job
        rel = p["file"]
        killed, surv, invalid, eq_killed = 0, [], 0, []
        mdir = tempfile.mkdtemp(prefix="m", dir=work)
        try:
            shutil.copytree(os.path.join(work, "std"), os.path.join(mdir, "std"))
            pdir = os.path.join(mdir, "prog")
            os.makedirs(pdir, exist_ok=True)
            copied = []
            for t in users:
                sub = os.path.join("runner", t["file"]) if t.get("runner") else t["file"]
                dst = os.path.join(pdir, sub)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copy(t["src"], dst)
                copied.append((dst, t["expect"], t.get("runner", False), t.get("size", 0)))
            known = {(e["text"], e["label"]) for e in equiv.get(p["id"], [])}
            for (i, new, label) in ms:
                ml = list(lines); ml[i] = new
                open(os.path.join(mdir, rel), "w").write("\n".join(ml))
                dead = False; bad = False
                for prog, expect, is_runner, sz in copied:
                    ok = check_one(binp, prog, pdir, expect, runner=is_runner, size=sz)
                    if ok is None:
                        bad = True; break
                    if not ok:
                        dead = True; break
                if bad:
                    invalid += 1
                elif dead:
                    killed += 1
                    if (lines[i].strip(), label) in known:
                        eq_killed.append("line %d: %s" % (i + 1, label))
                else:
                    surv.append((i + 1, lines[i].strip(), label))
            survived, equivalent = classify(p["id"], surv, equiv)
            return p["id"], {"mutants": len(ms) - invalid, "invalid": invalid, "killed": killed, "survived": fmt(survived), "survived_at": survived,
                             "equivalent": fmt(equivalent), "equivalent_at": equivalent, "tests_run": len(users)}, eq_killed
        finally:
            shutil.rmtree(mdir, ignore_errors=True)

    with ThreadPoolExecutor(max_workers=6) as ex:
        for cid, r, eqk in ex.map(run_job, jobs):
            results[cid] = r
            print(format_result_line(cid, r))
            for x in eqk:
                print("equivalent killed: %s %s (the sidecar argument is wrong)" % (cid, x))
    shutil.rmtree(work, ignore_errors=True)
    for pid in untested:
        print("untested: %s" % pid)
    print("untested: %d" % len(untested))

    def in_scope(pid):  # old entries replaced by this run: the named files' pieces, or the piece of --only
        if only:
            return pid in only
        return files is None or pid in scope or (pid.split(".") + [""])[1] in stems

    merged = merge_record(load_json(out), results, in_scope)
    json.dump(merged, open(out, "w"), indent=1, sort_keys=True); open(out, "a").write("\n")
    print(format_summary_line(results))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
