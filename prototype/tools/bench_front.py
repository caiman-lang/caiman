#!/usr/bin/env python3
"""M1 front-end scaling bench.

Builds the release binary, generates 1k, 10k and 100k line programs under scratch/ (git-ignored),
runs `caiman-proto --time-front` 7 times per size (one process at a time), and prints a table of
median, min, max and relative standard deviation (sample stdev / mean, in percent) per series.

Series: lex (lexer::lex alone), parse (parser::parse, which lexes internally), check
(checker::check + types::check), total (parse + check, i.e. the whole front end, without
double-counting lex), and ns/line (total divided by the line count, per run).

Raw per-run lines go to scratch/m1_raw.txt. The table goes to stdout.
Usage: python3 prototype/tools/bench_front.py > prototype/tools/m1_results.txt
"""
import os
import statistics
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
PROTO = os.path.join(ROOT, "prototype")
SCRATCH = os.path.join(ROOT, "scratch")
BIN = os.path.join(PROTO, "target", "release", "caiman-proto")
GEN = os.path.join(PROTO, "tools", "gen.py")
SIZES = [1000, 10000, 100000]
RUNS = 7


def stats(xs):
    mean = statistics.fmean(xs)
    rsd = (statistics.stdev(xs) / mean * 100.0) if mean else 0.0
    return statistics.median(xs), min(xs), max(xs), rsd


def main():
    os.makedirs(SCRATCH, exist_ok=True)
    subprocess.run(["cargo", "build", "--release"], cwd=PROTO, check=True)
    raw = []
    tables = []
    for n in SIZES:
        path = os.path.join(SCRATCH, f"front_{n}.cm")
        with open(path, "w") as f:
            subprocess.run([sys.executable, GEN, "--lines", str(n)], stdout=f, check=True)
        series = {"lex": [], "parse": [], "check": [], "total": [], "ns/line": []}
        for r in range(1, RUNS + 1):
            out = subprocess.run([BIN, "--time-front", path], capture_output=True, text=True, check=True).stdout.strip()
            raw.append(f"size={n} run={r} {out}")
            d = dict(kv.split("=", 1) for kv in out.split())
            lex, parse, check, lines = int(d["lex_ns"]), int(d["parse_ns"]), int(d["check_ns"]), int(d["lines"])
            if lines != n:
                raise SystemExit(f"generator produced {lines} lines for N={n}")
            total = parse + check
            series["lex"].append(lex)
            series["parse"].append(parse)
            series["check"].append(check)
            series["total"].append(total)
            series["ns/line"].append(total / lines)
        rows = [f"N = {n} lines, {RUNS} runs (times in ns; ns/line is total / lines)"]
        rows.append(f"{'series':<10}{'median':>16}{'min':>16}{'max':>16}{'rsd %':>9}")
        for name in ["lex", "parse", "check", "total", "ns/line"]:
            med, lo, hi, rsd = stats(series[name])
            if name == "ns/line":
                rows.append(f"{name:<10}{med:>16.1f}{lo:>16.1f}{hi:>16.1f}{rsd:>9.2f}")
            else:
                rows.append(f"{name:<10}{med:>16,.0f}{lo:>16,.0f}{hi:>16,.0f}{rsd:>9.2f}")
        tables.append("\n".join(rows))
    with open(os.path.join(SCRATCH, "m1_raw.txt"), "w") as f:
        f.write("\n".join(raw) + "\n")
    print("\n\n".join(tables))


if __name__ == "__main__":
    main()
