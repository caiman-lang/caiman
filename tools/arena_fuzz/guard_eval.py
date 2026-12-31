#!/usr/bin/env python3
"""How many BUG programs does the arena guard turn into a loud runtime error without ASan?

    python3 tools/arena_fuzz/guard_eval.py [--level fast|full] [--jobs N]

For each ledger seed of the level: build the emitted C with plain gcc -O0 (no sanitizer), run it with the C guard off and
on (the C guard is on under -DRT_FRAME_POISON; off is the same build without it), and run the interpreter (oracle.BIN, guarded by default). Counts: `silent` (no error,
the use-after-free goes unseen), `loud` (runtime error `arena used after its block ended`), `other` (another failure).
"""
import argparse
import collections
import concurrent.futures as cf
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import gen  # noqa: E402
import oracle  # noqa: E402
import run  # noqa: E402

MSG = "arena used after its block ended"


def verdict(rc, err):
    if rc == 0:
        return "silent"
    return "loud" if MSG in err else "other"


def one(seed, guard_c=True):
    src, _ = gen.generate(seed)
    wd = oracle.work_dir("afz_ge_")
    try:
        p = os.path.join(wd, "p.cm")
        open(p, "w").write(src)
        out = {}
        for guard in (False, True):
            env = dict(os.environ, TMPDIR=oracle.WORK_ROOT)
            c = os.path.join(wd, "p%d.c" % guard)
            r = subprocess.run([oracle.BIN, "--emit-c", p, "-o", c], capture_output=True, env=env)
            exe = os.path.join(wd, "p%d" % guard)
            g = subprocess.run(["gcc", "-O0", "-w"] + (["-DRT_FRAME_POISON"] if guard else []) + ["-o", exe, c, "-lm"], capture_output=True, env=env)
            if r.returncode or g.returncode:
                out["c_guard" if guard else "c_off"] = "build-fail"
                continue
            e = subprocess.run([exe], capture_output=True, text=True, env=env, timeout=20)
            out["c_guard" if guard else "c_off"] = verdict(e.returncode, e.stderr)
        e = subprocess.run([oracle.BIN, p], capture_output=True, text=True,
                           env=dict(os.environ, TMPDIR=oracle.WORK_ROOT), timeout=20)
        out["interp"] = verdict(e.returncode, e.stderr)
        return out
    finally:
        import shutil
        shutil.rmtree(wd, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--level", default="fast", choices=["fast", "full"])
    ap.add_argument("--jobs", type=int, default=run.jobs_default())
    a = ap.parse_args()
    seeds = [int(r[1]) for r in run.read_ledger() if r[0] == "seed" and int(r[1]) in run.SEEDS[a.level]]
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        res = list(ex.map(one, seeds))
    print("ledger BUG seeds of level %s: %d" % (a.level, len(seeds)))
    for k in ("c_off", "c_guard", "interp"):
        print("%-13s %s" % (k, dict(sorted(collections.Counter(r.get(k) for r in res).items()))))


if __name__ == "__main__":
    main()
