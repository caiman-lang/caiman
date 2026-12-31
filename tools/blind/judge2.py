#!/usr/bin/env python3
"""Lane 036 (round 2) judge, derived from the fixed lane 028 judge. Usage: judge2.py <task R1..R6> <sandbox dir> [solution path]  -> prints JSON verdict.
Checks 1-4 of lanes/done/036-RUBRIC.md for the final program in the sandbox (process check 5 is done by the runner).
Hidden cases: lanes/done/036-hidden/<task>/caseNN. Runs from the sandbox root (includes are relative to it)."""
import json, os, re, shutil, subprocess, sys, tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
task, sb = sys.argv[1], os.path.abspath(sys.argv[2])
hid = os.path.join(ROOT, "lanes/done/036-hidden", task)
FILE_TASKS = ("R4", "R6")   # real-file input: interpreter output not judged (round 1 finding F1)
sol = os.path.join(sb, "task", "app", "main.cm") if task == "R6" else os.path.join(sb, "task", "solution.cm")
if len(sys.argv) > 3: sol = os.path.abspath(sys.argv[3])
real = os.path.join(sb, ".bin", "caiman-proto-real")
res = {"task": task, "solution": sol, "compiles": False, "cases": {}, "notes": []}
TIMEOUT = 60

def sh(cmd, cwd, env=None, timeout=TIMEOUT):
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, timeout=timeout, env=env)
        return p.returncode, p.stdout, p.stderr.decode(errors="replace")
    except subprocess.TimeoutExpired:
        return 124, b"", "timeout"

if not os.path.exists(sol):
    res["notes"].append("no solution file"); print(json.dumps(res, indent=1)); sys.exit(0)

jd = os.path.join(sb, ".judge"); shutil.rmtree(jd, ignore_errors=True); os.makedirs(jd)
cfile, bin_ = os.path.join(jd, "prog.c"), os.path.join(jd, "prog")
sbx = sb if len(sys.argv) <= 3 else os.path.abspath(os.environ.get("JUDGE_CWD", sb))
rc, out, err = sh([real, "--emit-c", sol, "-o", cfile], sbx)
if rc != 0:
    res["notes"].append("emit-c failed: " + err[-600:]); print(json.dumps(res, indent=1)); sys.exit(0)
rc, out, err = sh(["gcc", "-O0", "-g", "-fsanitize=address,undefined", "-w", "-o", bin_, cfile, "-lm"], sb)
if rc != 0:
    res["notes"].append("gcc failed: " + err[-600:]); print(json.dumps(res, indent=1)); sys.exit(0)
res["compiles"] = True

if task == "R6":
    rc, out, err = sh([real, "--emit-contexts", sol], sb)
    res["contexts"] = (out.decode(errors="replace") + err)[-800:]
    sd = os.path.dirname(os.path.dirname(sol))   # task dir: app/ and geom/ are siblings
    tomls = [r for r, d, f in os.walk(sd) if "caiman.toml" in f]
    res["manifests_present"] = len(tomls) >= 2
    res["manifest_dirs"] = tomls

def argv_for(line, wd):
    toks = line.split()
    return [os.path.join(wd, t) for t in toks] if task in FILE_TASKS else toks

for name in sorted(os.listdir(hid)):
    cd = os.path.join(hid, name)
    exp = open(os.path.join(cd, "expected"), "rb").read()
    steps = open(os.path.join(cd, "steps")).read().splitlines()
    r = {"interp": False, "c": False, "sanitizer_clean": True, "detail": ""}
    for mode in ("interp", "c"):
        wd = tempfile.mkdtemp(prefix="blind_", dir=jd)
        for f in os.listdir(cd):
            if f not in ("steps", "expected"):
                shutil.copy(os.path.join(cd, f), wd)
        got, fail = b"", ""
        for line in steps:
            args = argv_for(line, wd)
            if mode == "interp":
                rc, o, e = sh([real, sol] + args, sb)
                if rc != 0: fail = f"exit {rc}: {e[-300:]}"
            else:
                env = dict(os.environ, ASAN_OPTIONS="detect_leaks=0")
                rc, o, e = sh([bin_] + args, sb, env)
                if "Sanitizer" in e or "runtime error" in e:
                    r["sanitizer_clean"] = False; fail = "sanitizer: " + e[:400]
                elif rc != 0: fail = f"exit {rc}: {e[-300:]}"
            if mode == "interp":  # the interpreter prints a trace to stdout/stderr? keep stdout only
                pass
            got += o
        ok = (got == exp) and not fail
        r[mode] = ok
        if not ok:
            r["detail"] += f"[{mode}] {fail or 'stdout differs'}; got {got[:200]!r} want {exp[:200]!r}\n"
        shutil.rmtree(wd, ignore_errors=True)
    res["cases"][name] = r
allc = res["cases"].values()
# Erratum 1: file-input tasks are not judged on interpreter output (simulated disk); front end acceptance only
if task not in FILE_TASKS:
    res["interp_all"] = all(c["interp"] for c in allc)
else:
    res["interp_all"] = True
    res["notes"].append("interpreter output not judged for file-input tasks (rubric erratum 1); interp results are informational")
res["c_all"] = all(c["c"] for c in allc)
res["sanitizer_clean"] = all(c["sanitizer_clean"] for c in allc)
res["pass_blocking_1_to_4"] = res["compiles"] and res["interp_all"] and res["c_all"] and res["sanitizer_clean"] and (task != "R6" or res.get("manifests_present"))
print(json.dumps(res, indent=1))
