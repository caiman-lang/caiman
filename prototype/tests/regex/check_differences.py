#!/usr/bin/env python3
"""Lane 423 (B-1102, DECISIONS 117.423 D1): checks known_differences.tsv against PCRE2.

Usage: python3 prototype/tests/regex/check_differences.py      (from anywhere; needs gcc and libpcre2-8, nothing else)

known_differences.tsv rows (tab separated): id, family (empty-loop or invalid-utf), pattern, text, PCRE2 answer, engine answer.
Pattern and text are written as in the corpus rows (%HH is a byte). The script builds gen_pcre2 the way run_all.sh does
(scratch/regex309/gen_pcre2), asks it for the answer of every row, and asserts for every row that
  - the recorded PCRE2 answer equals the recomputed one (so a new PCRE2 release that changes an answer is noticed),
  - the recorded engine answer differs from the PCRE2 answer (a row that agrees now is a fixed difference: delete the row),
  - the ids are unique, the families are the two of D1, and each family has at least 3 rows; at least 8 rows in all.
The engine answers themselves are pinned by regex_423_differences.cm (written from the same file by make_cm.py --known-differences),
which fails when the engine changes. Exit 0 when all hold; it prints the row count.
"""
import os
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
WORK = REPO / "scratch" / "regex309"
FAMILIES = ("empty-loop", "invalid-utf")


def main():
    rows = []
    for ln in open(HERE / "known_differences.tsv", encoding="utf-8"):
        if not ln.strip():
            continue
        f = ln.rstrip("\n").split("\t")
        if len(f) != 6:
            print("FAIL: bad row %r" % ln[:60])
            return 1
        rows.append(f)
    bad = 0
    ids = [r[0] for r in rows]
    if len(set(ids)) != len(ids):
        print("FAIL: duplicate row ids")
        bad += 1
    for fam in FAMILIES:
        n = sum(1 for r in rows if r[1] == fam)
        if n < 3:
            print("FAIL: family %s has %d rows, at least 3 needed" % (fam, n))
            bad += 1
    if any(r[1] not in FAMILIES for r in rows):
        print("FAIL: a row has a family outside %s" % (FAMILIES,))
        bad += 1
    if len(rows) < 8:
        print("FAIL: %d rows, at least 8 needed" % len(rows))
        bad += 1
    WORK.mkdir(parents=True, exist_ok=True)
    gen = WORK / "gen_pcre2"
    subprocess.run(["gcc", "-O2", "-o", str(gen), str(HERE / "gen_pcre2.c"), "-lpcre2-8"], check=True)
    inp = WORK / "known_differences_in.tsv"
    inp.write_text("".join("\t".join([r[0], "diff", r[2], r[3], "P"]) + "\n" for r in rows), encoding="utf-8")
    res = subprocess.run([str(gen), str(inp)], capture_output=True, text=True, check=True)
    final = {}
    for ln in res.stdout.splitlines():
        f = ln.split("\t")
        final[f[0]] = f[4]
    version = subprocess.run([str(gen), "--version"], capture_output=True, text=True, check=True).stdout.strip()
    for r in rows:
        got = final.get(r[0])
        if got is None:
            print("FAIL: row %s: PCRE2 gave no answer" % r[0])
            bad += 1
        elif got != r[4]:
            print("FAIL: row %s: recorded PCRE2 answer %r, recomputed %r" % (r[0], r[4], got))
            bad += 1
        if r[4] == r[5]:
            print("FAIL: row %s: PCRE2 and engine answers are equal (%r): the difference is gone, delete the row" % (r[0], r[4]))
            bad += 1
    if bad:
        return 1
    print("check_differences: %d rows (%s), every recorded %s answer recomputed and different from the engine's" % (
        len(rows), ", ".join("%s %d" % (fam, sum(1 for r in rows if r[1] == fam)) for fam in FAMILIES), version))
    return 0


if __name__ == "__main__":
    sys.exit(main())
