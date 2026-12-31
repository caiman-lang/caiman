#!/usr/bin/env python3
"""Arena soundness search and gate step (lane 110, H2/H3).

    python3 tools/arena_fuzz/run.py --seeds 0..199 [--jobs N] [--json FILE]     # search, print a table
    python3 tools/arena_fuzz/run.py --gate fast|full                            # the gate step `arena_fuzz`
    python3 tools/arena_fuzz/run.py --nightly [--factor 20] [--out-dir DIR]     # 20x seeds, new signatures to files
    python3 tools/arena_fuzz/run.py --init-ledger FAST|FULL                     # rewrite known_bad.txt (generator changed)
    python3 tools/arena_fuzz/run.py --shrink-ledger                             # drop rows that stopped being BUG

The gate fails when (a) a program outside the ledger is BUG, (b) a program on the ledger stopped being BUG and the row
is still there (the ledger only shrinks: a shrink is celebrated by removing the row in the commit that fixed the
checker), (c) the generator misses a form (a rule of forms.py that no program of the seed set uses, or an AST kind
without a rule), (d) the step took more than the budget (300 s: the STOP RULE of the lane goal), (e) more than 2% of the programs
could not be classified (SKIP: disk full, gcc failure), so the oracle would be blind.
Ledger rows: `corpus<TAB>path<TAB>signature<TAB>backlog` and `seed<TAB>N<TAB>signature<TAB>backlog`.
"""
import argparse
import collections
import concurrent.futures as cf
import os
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import escapes  # noqa: E402
import forms  # noqa: E402
import gen  # noqa: E402
import oracle  # noqa: E402

LEDGER = os.path.join(HERE, "known_bad.txt")
CORPUS = os.path.join(HERE, "corpus")
BUDGET_S = 300
# fixed seed sets (set before the first full run; never changed after results exist, only extended by a new decision)
SEEDS = {"fast": range(0, 150), "full": range(0, 900)}
UNMATCHED_BACKLOG = "B-681"


def jobs_default():
    return max(2, min(8, (os.cpu_count() or 4) - 2))


def signature(meta):
    return meta["skel"] + ":" + "+".join(meta["tags"])


def backlog_for(meta):
    hit = escapes.matches(meta["tags"])
    if not hit:
        return UNMATCHED_BACKLOG
    return escapes.BACKLOG.get(hit[0], escapes.DEFAULT_BACKLOG)


def run_one_seed(seed, wd):
    src, meta = gen.generate(seed)
    path = os.path.join(wd, "s%d.cm" % seed)
    with open(path, "w") as f:
        f.write(src)
    cls, detail = oracle.classify(path, bin_=None)
    return {"seed": seed, "cls": cls, "detail": detail, "meta": meta, "forms": sorted(forms.forms_used(src, meta["tags"]))}


def run_seeds(seeds, jobs):
    wd = oracle.work_dir("afz_run_")
    try:
        with cf.ThreadPoolExecutor(jobs) as ex:
            res = list(ex.map(lambda s: run_one_seed(s, wd), seeds))
    finally:
        import shutil
        shutil.rmtree(wd, ignore_errors=True)
    return res


def corpus_files(part=None):
    out = []
    for dp, _, fs in os.walk(CORPUS):
        for f in fs:
            if f.endswith(".cm"):
                out.append(os.path.relpath(os.path.join(dp, f), CORPUS))
    return sorted(r for r in out if part is None or r.startswith(part))


def run_corpus(files, jobs):
    with cf.ThreadPoolExecutor(jobs) as ex:
        return list(zip(files, ex.map(lambda r: oracle.classify(os.path.join(CORPUS, r)), files)))


def read_ledger():
    rows = []
    if os.path.exists(LEDGER):
        for ln in open(LEDGER):
            if ln.strip() and not ln.startswith("#"):
                rows.append(ln.rstrip("\n").split("\t"))
    return rows


def write_ledger(rows, note):
    with open(LEDGER, "w") as f:
        f.write("# arena_fuzz known-bad ledger (lane 110). Programs that are BUG_ASAN or BUG_DIFF on main: the checker accepts them\n")
        f.write("# and the sanitizer (or the interpreter) disagrees. The ledger only shrinks: remove a row when the checker\n")
        f.write("# fix makes the program stop being BUG (run.py --shrink-ledger). %s\n" % note)
        f.write("# kind\tkey\tsignature\tbacklog\n")
        for r in rows:
            f.write("\t".join(r) + "\n")


def is_bug(cls):
    return cls in ("BUG_ASAN", "BUG_DIFF")


def table(res):
    by = collections.defaultdict(collections.Counter)
    for r in res:
        by[r["meta"]["skel"]][r["cls"]] += 1
    lines = ["%-14s %s" % (k, dict(sorted(v.items()))) for k, v in sorted(by.items())]
    tot = collections.Counter(r["cls"] for r in res)
    lines.append("%-14s %s" % ("TOTAL", dict(sorted(tot.items()))))
    return "\n".join(lines)


def rediscovered(res):
    found = collections.defaultdict(list)
    for r in res:
        if r["cls"] == "BUG_ASAN":
            for e in escapes.matches(r["meta"]["tags"]):
                found[e].append(r["seed"])
    return found


def gate(level, jobs):
    t0 = time.time()
    problems = []
    seeds = SEEDS[level]
    files = corpus_files("escapes/") if level == "fast" else corpus_files()
    res = run_seeds(seeds, jobs)
    cres = run_corpus(files, jobs)
    ledger = read_ledger()
    led_seed = {int(r[1]): r for r in ledger if r[0] == "seed"}
    led_corp = {r[1]: r for r in ledger if r[0] == "corpus"}
    for r in res:
        bug, on = is_bug(r["cls"]), r["seed"] in led_seed
        if bug and not on:
            problems.append("(a) seed %d is %s (%s) and is not on the ledger: %s" % (r["seed"], r["cls"], r["detail"], signature(r["meta"])))
        if not bug and on:
            problems.append("(b) seed %d is on the ledger but is now %s: the checker got stricter; remove the row (run.py --shrink-ledger)" % (r["seed"], r["cls"]))
    for f, (cls, detail) in cres:
        bug, on = is_bug(cls), f in led_corp
        if bug and not on:
            problems.append("(a) corpus/%s is %s (%s) and is not on the ledger" % (f, cls, detail))
        if not bug and on:
            problems.append("(b) corpus/%s is on the ledger but is now %s; remove the row (run.py --shrink-ledger)" % (f, cls))
    # (c) forms
    miss = forms.missing_rules()
    if miss:
        problems.append("(c) AST kinds without a generator rule or a reason: %s" % ", ".join(miss))
    used = set()
    for r in res:
        used.update(r["forms"])
    for k, (how, _) in forms.RULES.items():
        if how != "na" and k not in used:
            problems.append("(c) the generator never produced the form %s in %d seeds" % (k, len(seeds)))
    skipped = [x for x in res if x["cls"] == "SKIP"] + [c for c in cres if c[1][0] == "SKIP"]
    if len(skipped) > max(2, (len(res) + len(cres)) // 50):
        problems.append("(e) %d programs could not be classified (SKIP, e.g. %s): the oracle is blind, check disk and gcc" % (
            len(skipped), (skipped[0]["detail"] if isinstance(skipped[0], dict) else skipped[0][1][1])))
    dt = time.time() - t0
    if dt > BUDGET_S:
        problems.append("(d) the step took %.0f s, over the %d s budget (shard or shrink the seed set)" % (dt, BUDGET_S))
    print(table(res))
    cc = collections.Counter(c for _, (c, _) in cres)
    print("corpus (%d files): %s" % (len(cres), dict(sorted(cc.items()))))
    found = rediscovered(res)
    print("known escapes rediscovered by generation: %d of %d  %s" % (len(found), len(escapes.KNOWN), sorted(found)))
    print("arena_fuzz %s: %d programs + %d corpus files in %.0f s, ledger %d rows" % (level, len(res), len(cres), dt, len(ledger)))
    for p in problems:
        print("FAIL " + p)
    return 1 if problems else 0


def build_rows(res, cres):
    rows = []
    for r in res:
        if is_bug(r["cls"]):
            rows.append(["seed", str(r["seed"]), signature(r["meta"]), backlog_for(r["meta"])])
    for f, (cls, detail) in cres:
        if is_bug(cls):
            name = os.path.basename(f)
            esc = [k for k, (_, ex) in escapes.KNOWN.items() if ex == name]
            rows.append(["corpus", f, "corpus:" + (esc[0] if esc else "probe"),
                         escapes.BACKLOG.get(esc[0], escapes.DEFAULT_BACKLOG) if esc else UNMATCHED_BACKLOG])
    return rows


def nightly(factor, out_dir, jobs):
    base = len(SEEDS["full"])
    seeds = range(0, base * factor)
    known_sigs = {r[2] for r in read_ledger() if r[0] == "seed"}
    t0 = time.time()
    res = run_seeds(seeds, jobs)
    print(table(res))
    new = {}
    for r in res:
        if is_bug(r["cls"]) and signature(r["meta"]) not in known_sigs:
            new.setdefault(signature(r["meta"]), r)
    os.makedirs(out_dir, exist_ok=True)
    for sig, r in sorted(new.items()):
        src, _ = gen.generate(r["seed"])
        name = "arena-fuzz-nightly-%s-seed%d.md" % (time.strftime("%Y%m%d"), r["seed"])
        with open(os.path.join(out_dir, name), "w") as f:
            f.write("# Nightly arena fuzz: new BUG signature %s\n\nClass %s (%s). Seed %d of tools/arena_fuzz/gen.py. Not on the ledger.\n"
                    "Reduce with `python3 tools/arena_fuzz/reduce.py --seed %d`; then add a ledger row and a backlog row (no auto-commit).\n\n```\n%s```\n"
                    % (sig, r["cls"], r["detail"], r["seed"], r["seed"], src))
    print("nightly: %d programs in %.0f s, %d new signatures written to %s" % (len(res), time.time() - t0, len(new), out_dir))
    return 0


def parse_range(s):
    a, b = s.split("..")
    return range(int(a), int(b) + 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds")
    ap.add_argument("--jobs", type=int, default=jobs_default())
    ap.add_argument("--json")
    ap.add_argument("--gate", choices=["fast", "full"])
    ap.add_argument("--nightly", action="store_true")
    ap.add_argument("--factor", type=int, default=20)
    ap.add_argument("--out-dir", default=os.path.join(HERE, "..", "..", "lanes", "queue"))
    ap.add_argument("--init-ledger", choices=["fast", "full"])
    ap.add_argument("--shrink-ledger", action="store_true")
    a = ap.parse_args()
    if a.gate:
        sys.exit(gate(a.gate, a.jobs))
    if a.nightly:
        sys.exit(nightly(a.factor, a.out_dir, a.jobs))
    if a.init_ledger:
        res = run_seeds(SEEDS[a.init_ledger], a.jobs)
        cres = run_corpus(corpus_files(), a.jobs)
        rows = build_rows(res, cres)
        write_ledger(rows, "Initialised on main %s." % time.strftime("%Y-%m-%d"))
        print("ledger: %d rows (%d seed, %d corpus)" % (len(rows), sum(r[0] == "seed" for r in rows), sum(r[0] == "corpus" for r in rows)))
        return
    if a.shrink_ledger:
        rows = read_ledger()
        res = {r["seed"]: r for r in run_seeds([int(r[1]) for r in rows if r[0] == "seed"], a.jobs)}
        cres = dict(run_corpus([r[1] for r in rows if r[0] == "corpus"], a.jobs))
        keep = [r for r in rows if is_bug(res[int(r[1])]["cls"] if r[0] == "seed" else cres[r[1]][0])]
        write_ledger(keep, "Shrunk %s." % time.strftime("%Y-%m-%d"))
        print("ledger: %d rows kept, %d removed" % (len(keep), len(rows) - len(keep)))
        return
    seeds = parse_range(a.seeds) if a.seeds else range(0, 100)
    res = run_seeds(seeds, a.jobs)
    print(table(res))
    found = rediscovered(res)
    print("known escapes rediscovered: %d of %d %s" % (len(found), len(escapes.KNOWN), sorted(found)))
    if a.json:
        import json
        json.dump(res, open(a.json, "w"), indent=1)


if __name__ == "__main__":
    main()
