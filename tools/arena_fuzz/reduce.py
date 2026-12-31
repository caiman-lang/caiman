#!/usr/bin/env python3
"""Minimiser for an arena BUG program (lane 110, H2).

    python3 tools/arena_fuzz/reduce.py FILE.cm [-o OUT.cm]
    python3 tools/arena_fuzz/reduce.py --seed N [-o OUT.cm]

Delta debugging on statements: first whole lines (ddmin), then the `;`-separated statements inside a line, then
unused-looking lines again, keeping a candidate only while the oracle gives the same class and the same detail (for
BUG_ASAN, the ASan error kind). The metadata comment and blank lines are dropped first. Aim: under 20 lines.
"""
import argparse
import os
import re
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import oracle  # noqa: E402


def segments(line):
    """Splits a line at `; ` into statements, keeping the separator with the left part."""
    parts = re.split(r"(?<=;) ", line)
    return parts


def reduce_text(text, target=None, check=None, wd=None):
    """Returns the reduced program text. `check(text) -> (class, detail)`; `target` is the pair to preserve."""
    own = wd is None
    wd = wd or oracle.work_dir("afz_red_")
    path = os.path.join(wd, "r.cm")

    def classify(t):
        with open(path, "w") as f:
            f.write(t)
        return oracle.classify(path, workdir=None)

    check = check or classify
    lines = [ln for ln in text.splitlines() if ln.strip() and not ln.startswith("//")]
    target = target or check("\n".join(lines) + "\n")
    if target[0] not in ("BUG_ASAN", "BUG_DIFF"):
        raise SystemExit("reduce: the program is %s, not a BUG" % (target,))

    def ok(ls):
        return check("\n".join(ls) + "\n") == target

    # pass 1: ddmin over lines
    n = 2
    while len(lines) >= 2:
        size = max(1, len(lines) // n)
        chunks = [lines[i:i + size] for i in range(0, len(lines), size)]
        shrunk = False
        for i in range(len(chunks)):
            cand = [ln for j, c in enumerate(chunks) if j != i for ln in c]
            if cand and ok(cand):
                lines, n, shrunk = cand, max(n - 1, 2), True
                break
        if not shrunk:
            if size == 1:
                break
            n = min(len(lines), n * 2)
    # pass 2: statements inside a line
    changed = True
    while changed:
        changed = False
        for i, ln in enumerate(lines):
            segs = segments(ln)
            if len(segs) < 2:
                continue
            for k in range(len(segs)):
                cand_line = " ".join(segs[:k] + segs[k + 1:])
                cand = lines[:i] + [cand_line] + lines[i + 1:]
                if cand_line.strip() and ok(cand):
                    lines, changed = cand, True
                    break
            if changed:
                break
    # pass 3: lines once more (a statement removal can free a helper)
    i = 0
    while i < len(lines):
        cand = lines[:i] + lines[i + 1:]
        if cand and ok(cand):
            lines = cand
        else:
            i += 1
    if own:
        import shutil
        shutil.rmtree(wd, ignore_errors=True)
    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file", nargs="?")
    ap.add_argument("--seed", type=int)
    ap.add_argument("-o")
    a = ap.parse_args()
    if a.seed is not None:
        import gen
        text = gen.generate(a.seed)[0]
    else:
        text = open(a.file).read()
    out = reduce_text(text)
    if a.o:
        open(a.o, "w").write(out)
    else:
        sys.stdout.write(out)
    sys.stderr.write("reduced to %d lines\n" % len(out.splitlines()))


if __name__ == "__main__":
    main()
