#!/usr/bin/env python3
"""Classifies every program of tools/arena_fuzz/corpus (H3) with the oracle and writes corpus_classes.tsv.

    python3 tools/arena_fuzz/classify_corpus.py [--jobs N] [--out FILE]

Columns: path (relative to the corpus), class, detail. A summary of the counts goes to stdout.
"""
import argparse
import collections
import concurrent.futures as cf
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import oracle  # noqa: E402

CORPUS = os.path.join(HERE, "corpus")


def corpus_files():
    out = []
    for dp, _, fs in os.walk(CORPUS):
        for f in fs:
            if f.endswith(".cm"):
                out.append(os.path.relpath(os.path.join(dp, f), CORPUS))
    return sorted(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--out", default=os.path.join(HERE, "corpus_classes.tsv"))
    a = ap.parse_args()
    files = corpus_files()
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        res = list(ex.map(lambda r: oracle.classify(os.path.join(CORPUS, r)), files))
    with open(a.out, "w") as f:
        for r, (c, d) in zip(files, res):
            f.write("%s\t%s\t%s\n" % (r, c, d))
    for part in ("escapes", "probes"):
        cnt = collections.Counter(c for r, (c, d) in zip(files, res) if r.startswith(part + "/"))
        print(part, dict(sorted(cnt.items())))


if __name__ == "__main__":
    main()
