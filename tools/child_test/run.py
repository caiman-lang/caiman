#!/usr/bin/env python3
"""Lane 046 child-test harness. Usage: run.py --layer L0 --run 1 [--set programs] [--jobs 4]
For each task of the layer (Part A p01..p10, Part B f01..f05) starts one fresh Haiku agent (`claude -p --model haiku`,
no tools, no settings, no CLAUDE.md, empty temp cwd, replaced system prompt), whose whole input is: task wrapper + the
layer excerpt + the one program (+ the compiler message for Part B). Stores prompt, raw answer and verdict per task in
bench/child_test/raw/<set>/<layer>/run<N>/<id>.json (the prompt IS the record of what the agent could read), then
scores automatically and appends one row per part to bench/child_test/results.tsv."""
import argparse, concurrent.futures as cf, datetime, hashlib, json, os, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BIN = os.path.join(ROOT, "prototype/target/release/caiman-proto")
OUT = os.path.join(ROOT, "bench/child_test")
BARS = {"L0": (10, 5), "L1": (9, 4), "L2": (8, 4), "L3": (8, 4)}
SYSTEM = "You answer using only the text in the user message. You have no tools and no other files."

WRAP_A = """Below is a short guide to a small programming language, then one program. Work out exactly what the program prints.

Answer with the exact lines the program prints, one per line, inside ONE ``` block and nothing else inside the block.
If the program is rejected before it starts, so that nothing runs, the block holds the single line ERROR.
If the program prints some lines and then stops with an error, give those lines and then a last line ERROR.

=== GUIDE ===
{excerpt}
=== PROGRAM ===
{program}"""

WRAP_B = """Below is a short guide to a small programming language, then a program that does not work, and the message the computer gave for it. Fix the program. Change as little as possible.

Answer with the complete corrected program inside ONE ``` block.

=== GUIDE ===
{excerpt}
=== BROKEN PROGRAM ===
{program}
=== MESSAGE FROM THE COMPUTER ===
{message}"""

def sh(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)

def last_block(text):
    blocks = re.findall(r"```[^\n]*\n(.*?)```", text, re.S)
    return blocks[-1] if blocks else None

def norm(s):
    lines = [l.rstrip() for l in s.splitlines()]
    while lines and lines[-1] == "":
        lines.pop()
    return lines

def strip_trace(out):
    return out.splitlines()

def ask(prompt):
    with tempfile.TemporaryDirectory() as d:
        p = sh(["claude", "-p", "--model", "haiku", "--tools", "", "--disable-slash-commands", "--setting-sources", "",
                "--system-prompt", SYSTEM, "--output-format", "json", prompt], cwd=d, timeout=600)
    if p.returncode != 0:
        return None, None, p.stderr[-300:]
    j = json.loads(p.stdout)
    return j.get("result", ""), list(j.get("modelUsage", {}).keys()), None

def judge_fix(code, keylines, tag):
    d = os.path.join(ROOT, "scratch", "ct_tmp"); os.makedirs(d, exist_ok=True)
    f = os.path.join(d, tag + ".cm")
    open(f, "w").write(code)
    for mode in ([], ["--run-c"]):
        p = sh([BIN] + mode + [f], cwd=ROOT, timeout=180)
        if p.returncode != 0:
            if keylines == ["ERROR"] and "runtime error" not in p.stdout + p.stderr:
                continue
            return False, f"{'c' if mode else 'interp'} rc={p.returncode}: {(p.stderr or p.stdout)[-200:]}"
        if norm("\n".join(strip_trace(p.stdout))) != keylines:
            return False, f"{'c' if mode else 'interp'} output differs"
    return True, "ok"

def do_task(a, layer, tid, excerpt):
    gen = os.path.join(HERE, "gen", a.set, layer); key = os.path.join(HERE, "key", a.set, layer)
    program = open(os.path.join(gen, tid + ".cm")).read()
    keylines = norm(open(os.path.join(key, tid + ".out")).read())
    partA = tid.startswith("p")
    if partA:
        prompt = WRAP_A.format(excerpt=excerpt, program=program)
    else:
        prompt = WRAP_B.format(excerpt=excerpt, program=program, message=open(os.path.join(key, tid + ".msg")).read().rstrip())
    tries = []
    for attempt in (1, 2):
        text, models, err = ask(prompt)
        tries.append({"error": err, "answer": text})
        if err is None and text and last_block(text) is not None:
            break
    block = last_block(text) if text else None
    if block is None:
        ok, why = False, "no answer block"
    elif partA:
        ok = norm(block) == keylines; why = "ok" if ok else "output differs"
    else:
        ok, why = judge_fix(block, keylines, f"{layer}_{tid}_{os.getpid()}")
    rec = {"layer": layer, "task": tid, "run": a.run, "ok": ok, "why": why, "models": models, "prompt": prompt,
           "tries": tries, "parsed": block, "key": keylines, "date": datetime.datetime.now().isoformat(timespec="seconds")}
    rd = os.path.join(OUT, "raw", a.set, layer, f"run{a.run}"); os.makedirs(rd, exist_ok=True)
    json.dump(rec, open(os.path.join(rd, tid + ".json"), "w"), indent=1)
    return rec

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--layer", required=True); ap.add_argument("--run", type=int, required=True)
    ap.add_argument("--set", default="programs"); ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--excerpts", default="excerpts", help="directory of L0..L3.txt: excerpts (round 1) or excerpts_v2 (round 2)")
    a = ap.parse_args()
    layer = a.layer
    excerpt = open(os.path.join(HERE, a.excerpts, layer + ".txt")).read()
    sha = hashlib.sha256(excerpt.encode()).hexdigest()
    commit = sh(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT).stdout.strip()
    bin_sha = hashlib.sha256(open(BIN, "rb").read()).hexdigest()[:12]
    load = os.getloadavg()[0]
    tasks = [f"p{i:02d}" for i in range(1, 11)] + [f"f{i:02d}" for i in range(1, 6)]
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        recs = list(ex.map(lambda t: do_task(a, layer, t, excerpt), tasks))
    models = sorted({m for r in recs for m in (r["models"] or [])})
    date = datetime.date.today().isoformat()
    tsv = os.path.join(OUT, "results.tsv")
    new = not os.path.exists(tsv)
    with open(tsv, "a") as f:
        if new:
            f.write("layer\tpart\trun\tscore\ttotal\tbar\tcommit\tmodel\tdate\texcerpt_sha256\tset\tbinary\tload\n")
        for part, pre, total, bar in (("A", "p", 10, BARS[layer][0]), ("B", "f", 5, BARS[layer][1])):
            score = sum(r["ok"] for r in recs if r["task"].startswith(pre))
            f.write(f"{layer}\t{part}\t{a.run}\t{score}\t{total}\t{bar}\t{commit}\t{','.join(models)}\t{date}\t{sha}\t{a.set}\t{bin_sha}\t{load:.1f}\n")
            print(f"{layer} part {part} run {a.run}: {score}/{total} (bar {bar})", flush=True)
    for r in recs:
        if not r["ok"]:
            print("  FAIL", r["task"], r["why"])

if __name__ == "__main__":
    main()
