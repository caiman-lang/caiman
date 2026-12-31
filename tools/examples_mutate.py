#!/usr/bin/env python3
"""Lane 048: mutation check of new-form units against std function bodies.
  examples_mutate.py --std std/data.cm --tests DIR [--max 8] [--only FN] [--bin PATH] [-j 4] [--out FILE]
Per public function (`fn name`, no leading underscore) of the std file: mutants of its body (std_mutate operator set plus dropped early
return, `if c {` -> `if false {` / `if true {`), each run against `caiman-proto test DIR --engine interp` in a scratch copy.
Killed = at least one unit fails (or the run times out); invalid = the front end rejects the mutant (errors, no failure); survived otherwise.
Prints survivors and the kill rate (killed / (killed + survived)); --out writes JSON. A function with no mutants counts for nothing."""
import json, os, re, shutil, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import std_mutate as sm

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RES = re.compile(r"(\d+) passed; (\d+) failed; (\d+) todo; (\d+) errors")


def extra(lines, s, e):
    out = []
    for i in range(s, e):
        ln = lines[i]
        if ln.lstrip().startswith("//"):
            continue
        if re.match(r"^\s+return\b.*;\s*$", ln):
            out.append((i, "", "drop the early return `%s`" % ln.strip()[:30]))
        m = re.match(r"^(\s*(?:\} else )?if )(.+?)( \{)\s*$", ln)
        if m:
            out.append((i, m.group(1) + "false" + m.group(3), "drop the branch `%s`" % m.group(2)[:30]))
            out.append((i, m.group(1) + "true" + m.group(3), "force the branch `%s`" % m.group(2)[:30]))
    return out


def run_tests(binp, work, tests, timeout=90):
    try:
        r = subprocess.run([binp, "test", tests, "--engine", "interp", "-j", "1"], cwd=work, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return "killed", None
    m = RES.search(r.stdout + r.stderr)
    if not m:
        return "invalid", None
    p, f, t, er = map(int, m.groups())
    if f > 0:
        return "killed", (p, f, er)
    if er > 0:
        return "invalid", (p, f, er)
    return "survived", (p, f, er)


def main(argv):
    arg = lambda k, d=None: argv[argv.index(k) + 1] if k in argv else d
    std = arg("--std"); tests = os.path.abspath(arg("--tests")); mx = int(arg("--max", "8")); only = arg("--only")
    binp = os.path.abspath(arg("--bin", os.path.join(ROOT, "prototype/target/release/caiman-proto")))
    jobs_n = int(arg("-j", "4"))
    src = open(os.path.join(ROOT, std)).read().split("\n")
    fns = [(m.group(1), i) for i, l in enumerate(src) for m in [re.match(r"fn (\w+)\(", l)] if m and not m.group(1).startswith("_")]
    def copy_src(w):
        shutil.copytree(os.path.join(ROOT, "std"), os.path.join(w, "std"))
        d = os.path.dirname(std)
        if d and d != "std":
            shutil.copytree(os.path.join(ROOT, d), os.path.join(w, d))

    base = tempfile.mkdtemp(prefix="exm", dir=os.path.join(ROOT, "scratch"))
    # baseline: the new units must pass on the real std first
    w0 = os.path.join(base, "base"); os.makedirs(w0)
    copy_src(w0); shutil.copytree(tests, os.path.join(w0, "tests"))
    st, info = run_tests(binp, w0, "tests")
    if st != "survived":
        print("BASELINE NOT GREEN:", st, info); return 2
    print("baseline: %d units pass" % info[0])
    jobs = []
    for name, i in fns:
        if only and name not in only.split(","):
            continue
        s, e = sm.fn_span(src, i)
        ms = sm.mutants(src, s, e) + extra(src, s, e)
        if len(ms) > mx:
            ms = [ms[k * len(ms) // mx] for k in range(mx)]
        jobs.append((name, i + 1, ms))

    def run_job(job):
        name, line, ms = job
        w = tempfile.mkdtemp(prefix="j", dir=base)
        copy_src(w); shutil.copytree(tests, os.path.join(w, "tests"))
        r = {"line": line, "mutants": 0, "killed": 0, "invalid": 0, "survived": []}
        for (i, new, label) in ms:
            ml = list(src); ml[i] = new
            open(os.path.join(w, std), "w").write("\n".join(ml))
            st, _ = run_tests(binp, w, "tests")
            if st == "invalid": r["invalid"] += 1; continue
            r["mutants"] += 1
            if st == "killed": r["killed"] += 1
            else: r["survived"].append("line %d: %s" % (i + 1, label))
        shutil.rmtree(w, ignore_errors=True)
        return name, r

    res = {}
    with ThreadPoolExecutor(max_workers=jobs_n) as ex:
        for name, r in ex.map(run_job, jobs):
            res[name] = r
            if r["survived"]:
                print("%-26s %d/%d  SURVIVED: %s" % (name, r["killed"], r["mutants"], "; ".join(r["survived"])))
    shutil.rmtree(base, ignore_errors=True)
    tot = sum(r["mutants"] for r in res.values()); k = sum(r["killed"] for r in res.values())
    nomut = [n for n, r in res.items() if r["mutants"] == 0]
    print("%s: mutants %d, killed %d, survived %d, invalid %d, kill rate %.1f%%; functions with no valid mutant: %d" %
          (std, tot, k, tot - k, sum(r["invalid"] for r in res.values()), 100.0 * k / tot if tot else 0, len(nomut)))
    if arg("--out"):
        json.dump({"file": std, "mutants": tot, "killed": k, "functions": res}, open(arg("--out"), "w"), indent=1, sort_keys=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
