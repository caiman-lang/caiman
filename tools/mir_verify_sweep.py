#!/usr/bin/env python3
"""MIR verifier sweep over the tracked corpus (lane 165, check C3).

Runs `caiman-proto --emit-mir` (front end, lowering, verifier: prototype/src/mir_cli.rs) on every tracked .cm file outside
bench/ and scratch/, one process per file with a time limit, and writes one row per file: path, exit code, class.
Exit 0 is lowered and verified; 1 the front end rejects; 2 an unsupported form (a Vec form is its own class) or a
usage error; 3 the MIR verifier reports an error; `timeout` the time limit. A rejected file also records the sorted
error codes it gets, so two runs can be compared verdict by verdict.

  python3 tools/mir_verify_sweep.py BIN OUT.tsv [--base BASE.tsv] [--jobs N] [--timeout S]

When running an external or copied binary outside its build checkout, the toolchain's std root must point at the target
worktree (`CAIMAN_STD_ROOT=<worktree>/std`) so `std/caiman.toml` is accepted instead of failing with `E1501`. This script
automatically sets `CAIMAN_STD_ROOT=<root>/std` when `CAIMAN_STD_ROOT` is unset and `<root>/std` exists, and propagates an
explicit `CAIMAN_STD_ROOT` from the environment.

With --base, every file that exits 0 in BASE must exit 0 now, and every verifier error (3) on a file the front end
accepts is listed; either makes the exit status 1. Every file whose verdict (class and codes) differs from BASE, or that
BASE does not have, is listed too (not an error by itself).
"""
import argparse
import concurrent.futures
import os
import re
import subprocess
import sys


def tracked(root, from_fs=False):
    if not from_fs and os.path.exists(os.path.join(root, ".git")):
        out = subprocess.run(["git", "ls-files", "*.cm"], cwd=root, capture_output=True, text=True, check=True).stdout
        return sorted(p for p in out.splitlines() if not p.startswith(("bench/", "scratch/")))
    found = []
    for dp, dns, fns in os.walk(root):
        rel_d = os.path.relpath(dp, root).replace(os.sep, "/")
        dns[:] = [d for d in sorted(dns) if d not in (".git", "bench", "scratch", "target")]
        if rel_d.startswith(("bench", "scratch")):
            continue
        for fn in fns:
            if fn.endswith(".cm"):
                p = fn if rel_d == "." else f"{rel_d}/{fn}"
                found.append(p)
    return sorted(found)


def sample_files(files, n):
    if n <= 0 or n >= len(files):
        return files
    step = len(files) / n
    return [files[int(i * step)] for i in range(n)]


def build_env(root):
    env = dict(os.environ)
    if not env.get("CAIMAN_STD_ROOT"):
        std_dir = os.path.join(root, "std")
        if os.path.isdir(std_dir):
            env["CAIMAN_STD_ROOT"] = std_dir
    return env


def run_one(binary, root, path, timeout, env=None):
    try:
        r = subprocess.run([binary, "--emit-mir", path], cwd=root, env=env, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return path, "timeout", "timeout", ""
    err = r.stderr
    code = str(r.returncode)
    if r.returncode == 0:
        cls = "ok"
    elif r.returncode == 1:
        cls = "rejected"
    elif r.returncode == 2 and "unsupported: a Vec" in err:
        cls = "vec"
    elif r.returncode == 2:
        cls = "unsupported"
    elif r.returncode == 3:
        cls = "verify"
    else:
        cls = "other"
    if cls == "verify":
        first = next((l for l in err.splitlines() if l.startswith("mir verify:")), "")
    elif cls == "rejected":
        first = " ".join(sorted(set(re.findall(r"error\[(E\d+)\]", err))))
    else:
        first = ""
    return path, code, cls, first


def load(tsv):
    rows = {}
    with open(tsv) as f:
        for line in f:
            p, code, cls, first = (line.rstrip("\n").split("\t") + [""])[:4]
            rows[p] = (code, cls, first if cls == "rejected" else "")
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("out")
    ap.add_argument("--base")
    ap.add_argument("--root", help="repository or exported tree root (default: git toplevel)")
    ap.add_argument("--sample", type=int, default=0, help="deterministic evenly-spaced sample of N files (0 = all)")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=float, default=10.0)
    a = ap.parse_args()
    if a.root:
        root = os.path.abspath(a.root)
        files = tracked(root, from_fs=True)
    else:
        root = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=True).stdout.strip()
        files = tracked(root)
    files = sample_files(files, a.sample)
    binary = os.path.abspath(a.binary)
    env = build_env(root)
    with concurrent.futures.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        rows = list(ex.map(lambda p: run_one(binary, root, p, a.timeout, env=env), files))
    with open(a.out, "w") as f:
        for p, code, cls, first in rows:
            f.write(f"{p}\t{code}\t{cls}\t{first}\n")
    counts = {}
    for _, _, cls, _ in rows:
        counts[cls] = counts.get(cls, 0) + 1
    print(f"files {len(rows)}: " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())))
    bad = 0
    for p, _, cls, first in rows:
        if cls == "verify":
            print(f"VERIFY {p}: {first}")
            bad += 1
    if a.base:
        base = load(a.base)
        now = {p: code for p, code, _, _ in rows}
        for p, code, cls, first in rows:
            verdict = (code, cls, first if cls == "rejected" else "")
            if p not in base:
                print(f"NEW {p}: {cls} {verdict[2]}".rstrip())
            elif base[p] != verdict:
                print(f"VERDICT {p}: base {base[p][1]} {base[p][2]}, now {cls} {verdict[2]}")
        lost = [p for p, (code, _, _) in sorted(base.items()) if code == "0" and p in now and now[p] != "0"]
        for p in lost:
            print(f"LOST {p}: exit 0 in the base, not now")
        gained = [p for p, code in sorted(now.items()) if code == "0" and base.get(p, ("?",))[0] != "0"]
        for p in gained:
            print(f"GAINED {p}: exit 0 now, not in the base")
        print(f"base: exit 0 in base {sum(1 for c, _, _ in base.values() if c == '0')}, lost {len(lost)}, gained {len(gained)}")
        bad += len(lost)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
