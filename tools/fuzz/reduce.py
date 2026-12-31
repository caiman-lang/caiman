#!/usr/bin/env python3
"""Test-case reducer (lane 026): shrinks a generated program while the bug class stays the same.

    python3 tools/fuzz/reduce.py DIR [-o OUT.cm] [--class bug-miscompile] [--tag O0]

DIR holds main.cm (and lib/ for a package program) as written by run.py --keep. The predicate re-runs the engines
(run.run_program with only the failing C build) and requires the same class and the same first words of the detail.
Passes: line-wise delta debugging, then removal of brace-balanced blocks and unwrapping, then literal shrinking.
Programs stay one statement per line, so line-wise reduction is effective.
"""
import argparse
import os
import re
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import run  # noqa: E402


def signature(cls, detail):
    return cls, " ".join(detail.split()[:6])


class Pred:
    def __init__(self, srcdir, target, builds):
        self.srcdir, self.target, self.builds = srcdir, target, builds
        self.work = tempfile.mkdtemp(prefix="fzr_", dir=os.path.join(run.ROOT, "scratch", "fuzz_tmp"))
        self.calls = 0
        self.cache = {}

    def __call__(self, lines):
        text = "\n".join(lines) + "\n"
        if text in self.cache:
            return self.cache[text]
        self.calls += 1
        shutil.rmtree(self.work, ignore_errors=True)
        os.makedirs(self.work)
        for sub_dir in ("lib", "app"):
            if os.path.isdir(os.path.join(self.srcdir, sub_dir)):
                shutil.copytree(os.path.join(self.srcdir, sub_dir), os.path.join(self.work, sub_dir))
        with open(os.path.join(self.work, "main.cm"), "w") as f:
            f.write(text)
        use_c = self.builds != []
        cls, detail, _ = run.run_program(os.path.join(self.work, "main.cm"), self.work, use_c, None, self.builds)
        ok = signature(cls, detail) == self.target
        self.cache[text] = ok
        return ok


def ddmin(lines, pred):
    n = 2
    while len(lines) >= 2:
        size = max(1, len(lines) // n)
        removed = False
        i = 0
        while i < len(lines):
            cand = lines[:i] + lines[i + size:]
            if cand and pred(cand):
                lines = cand
                removed = True
            else:
                i += size
        if not removed:
            if size == 1:
                break
            n = min(len(lines), n * 2)
        else:
            n = max(2, n - 1)
    return lines


def match_close(lines, i):
    depth = 0
    for j in range(i, len(lines)):
        depth += lines[j].count("{") - lines[j].count("}")
        if depth == 0 and j > i:
            return j
        if depth < 0:
            return None
    return None


def block_pass(lines, pred):
    changed = True
    while changed:
        changed = False
        i = 0
        while i < len(lines):
            if lines[i].rstrip().endswith("{") and not lines[i].lstrip().startswith("}"):
                j = match_close(lines, i)
                if j is not None:
                    for cand in (lines[:i] + lines[j + 1:], lines[:i] + lines[i + 1:j] + lines[j + 1:]):
                        if cand and pred(cand):
                            lines = cand
                            changed = True
                            break
            i += 1
    return lines


def literal_pass(lines, pred):
    for i in range(len(lines)):
        for m in list(re.finditer(r"(?<![\w.])\d{2,}(?![\w.])", lines[i]))[::-1]:
            for rep in ("0", "1"):
                new = lines[i][:m.start()] + rep + lines[i][m.end():]
                cand = lines[:i] + [new] + lines[i + 1:]
                if pred(cand):
                    lines = cand
                    break
    return lines


def reduce(srcdir, target, builds):
    with open(os.path.join(srcdir, "main.cm")) as f:
        lines = f.read().rstrip("\n").split("\n")
    pred = Pred(srcdir, target, builds)
    if not pred(lines):
        raise SystemExit("the original does not show %s" % (target,))
    for _ in range(3):
        before = len(lines)
        lines = ddmin(lines, pred)
        lines = block_pass(lines, pred)
        lines = literal_pass(lines, pred)
        if len(lines) == before:
            break
    shutil.rmtree(pred.work, ignore_errors=True)
    return lines, pred.calls


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir")
    ap.add_argument("-o", default=None)
    ap.add_argument("--reject", action="store_true", help="reduce a program the front end rejects (a rejects-valid candidate)")
    ap.add_argument("--tag", default=None, help="C build to keep: O0, O2, O0s, O2s (default: from the detail)")
    args = ap.parse_args()
    main_cm = os.path.join(args.dir, "main.cm")
    # classify the original with all builds that matter
    detail_file = os.path.join(args.dir, "detail.txt")
    work = tempfile.mkdtemp(prefix="fzr0_", dir=os.path.join(run.ROOT, "scratch", "fuzz_tmp"))
    all_builds = [("O0", "-O0", False), ("O2", "-O2", False), ("O0s", "-O0", True), ("O2s", "-O2", True)]
    for sub_dir in ("lib", "app"):
        if os.path.isdir(os.path.join(args.dir, sub_dir)):
            shutil.copytree(os.path.join(args.dir, sub_dir), os.path.join(work, sub_dir))
    shutil.copy(main_cm, os.path.join(work, "main.cm"))
    # try the cheap classes first: no C, then each build alone
    target = None
    builds = None
    for b in ([[]] + [[x] for x in all_builds]):
        if args.tag and b and b[0][0] != args.tag:
            continue
        cls, detail, _ = run.run_program(os.path.join(work, "main.cm"), work, bool(b), None, b)
        if cls.startswith("bug") or cls in ("timeout",) or (args.reject and cls == "expected-reject"):
            target, builds = signature(cls, detail), b
            break
    shutil.rmtree(work, ignore_errors=True)
    if target is None:
        raise SystemExit("could not reproduce")
    print("reducing:", target, "builds:", [x[0] for x in builds])
    lines, calls = reduce(args.dir, target, builds)
    out = args.o or os.path.join(args.dir, "reduced.cm")
    with open(out, "w") as f:
        f.write("\n".join(lines) + "\n")
    print("reduced to %d lines in %d predicate calls -> %s" % (len(lines), calls, out))


if __name__ == "__main__":
    main()
