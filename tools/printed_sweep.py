#!/usr/bin/env python3
"""Printed-output sweep across a scheduler change (lane 470, B-838, ruling 118.11; D5 of the goal).

Usage: printed_sweep.py <base proto> <head proto> [--engine interp|c] [--jobs N] [--timeout S] [--list]

Selects every tracked `.cm` file that uses a channel or a sync, net, http or tls import (the pattern below), runs the base and
the head binary on each under the same conditions (cwd a scratch directory of its own, stdin closed, a timeout, nice 19,
CAIMAN_TRACE unset), compares stdout and the exit status, and prints:

    tracked N with channel use M
    same A
    refused or failing in both B      (equal output, a non-zero exit status in both)
    timeouts T                        (either binary timed out twice: a timeout is re-run once, alone, before it counts)
    noisy N                           (the base differs from ITSELF on a second run, e.g. a memory high-water mark: named, not counted)
    different D                       (and one block per differing program with the first differing line)

Exit status 1 when `different` or `timeouts` is above 0, else 0. Exit status 2 (after the counts, a message on stderr)
when no program was selected, or when no program ran the same in both binaries (`same 0` with `different 0` and `timeouts 0`:
the binaries probably did not start; a sweep that compared nothing is never a pass, lane 570, B-1709). Both binary paths are
made absolute and must be executable files before anything runs (a bare name is looked up on PATH): each program runs in a
scratch directory of its own, where a relative path no longer exists. `--engine c` runs `<binary> --run-c <file>` with
CAIMAN_CFLAGS=-O2 (C via gcc -O2). No gate step runs a real sweep; step printed_sweep_tests (gate and cheap) runs tools/test_printed_sweep.py.
"""
import argparse
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys
import tempfile

PATTERN = re.compile(
    r"\b(send|recv|try_recv|channel|ch_[a-z_]+|sem_[a-z_]+|mutex[a-z_]*)\s*\(|import\s+std\.(sync|http|net|tls)"
)
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def tracked_programs():
    out = subprocess.run(["git", "ls-files", "*.cm"], cwd=ROOT, capture_output=True, text=True, check=True).stdout
    files = [f for f in out.splitlines() if f]
    chosen = []
    for f in files:
        try:
            with open(os.path.join(ROOT, f), encoding="utf-8", errors="replace") as fh:
                text = fh.read()
        except OSError:
            continue
        if PATTERN.search(text):
            chosen.append(f)
    return files, chosen


def run_one(binary, rel, engine, timeout, scratch_root):
    work = tempfile.mkdtemp(prefix="ps-", dir=scratch_root)
    env = dict(os.environ)
    env.pop("CAIMAN_TRACE", None)
    env.pop("CAIMAN_SEED", None)
    cmd = ["nice", "-n", "19", binary]
    if engine == "c":
        env["CAIMAN_CFLAGS"] = "-O2"
        cmd += ["--run-c"]
    cmd.append(os.path.join(ROOT, rel))
    try:
        p = subprocess.run(
            cmd, cwd=work, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout
        )
        return ("ok", p.returncode, p.stdout.decode("utf-8", "replace"))
    except subprocess.TimeoutExpired as e:
        return ("timeout", None, (e.stdout or b"").decode("utf-8", "replace"))
    finally:
        shutil.rmtree(work, ignore_errors=True)


def first_diff(a, b):
    la, lb = a.splitlines(), b.splitlines()
    for i in range(max(len(la), len(lb))):
        x = la[i] if i < len(la) else "<end>"
        y = lb[i] if i < len(lb) else "<end>"
        if x != y:
            return i + 1, x, y
    return 0, "", ""


def resolve_binary(path):
    """The absolute path of a binary given on the command line, or None when it is not an executable file.
    A bare name (no slash) is looked up on PATH first, as a shell would; anything else is made absolute from the cwd."""
    if os.sep not in path:
        found = shutil.which(path)
        if found:
            path = found
    path = os.path.abspath(path)
    return path if os.path.isfile(path) and os.access(path, os.X_OK) else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("base", nargs="?")
    ap.add_argument("head", nargs="?")
    ap.add_argument("--engine", choices=["interp", "c"], default="interp")
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--timeout", type=int, default=30)
    ap.add_argument("--list", action="store_true", help="print the selected programs and exit")
    ap.add_argument("--only", help="substring filter on the program path (for a quick look)")
    a = ap.parse_args()
    files, chosen = tracked_programs()
    if a.only:
        chosen = [f for f in chosen if a.only in f]
    if a.list:
        print("\n".join(chosen))
        return 0
    if not a.base or not a.head:
        ap.error("the following arguments are required: base, head")
    for given in (a.base, a.head):
        if resolve_binary(given) is None:
            print("printed_sweep: %s is not an executable file" % os.path.abspath(given), file=sys.stderr)
            return 2
    a.base, a.head = resolve_binary(a.base), resolve_binary(a.head)
    scratch_root = os.path.join(ROOT, "scratch", "printed_sweep")
    os.makedirs(scratch_root, exist_ok=True)
    same = both_fail = timeouts = 0
    diffs = []
    noisy = []

    def job(rel):
        return rel, run_one(a.base, rel, a.engine, a.timeout, scratch_root), run_one(a.head, rel, a.engine, a.timeout, scratch_root)

    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, a.jobs)) as ex:
        for rel, b, h in ex.map(job, chosen):
            if b[0] == "timeout" or h[0] == "timeout":
                # a loaded host: run the program again, alone, before it counts
                b = run_one(a.base, rel, a.engine, a.timeout, scratch_root) if b[0] == "timeout" else b
                h = run_one(a.head, rel, a.engine, a.timeout, scratch_root) if h[0] == "timeout" else h
            if b[0] == "timeout" or h[0] == "timeout":
                timeouts += 1
                print("timeout: %s (base %s, head %s)" % (rel, b[0], h[0]), file=sys.stderr)
                continue
            if b[1] == h[1] and b[2] == h[2]:
                if b[1] != 0:
                    both_fail += 1
                else:
                    same += 1
                continue
            b2 = run_one(a.base, rel, a.engine, a.timeout, scratch_root)
            if b2 != b:
                noisy.append(rel)
                continue
            n, x, y = first_diff(b[2], h[2])
            diffs.append((rel, b[1], h[1], n, x, y))
    print("tracked %d with channel use %d" % (len(files), len(chosen)))
    print("same %d" % same)
    print("refused or failing in both %d" % both_fail)
    print("timeouts %d" % timeouts)
    print("noisy %d" % len(noisy))
    for rel in noisy:
        print("  noisy (the base differs from itself): %s" % rel)
    print("different %d" % len(diffs))
    for rel, bc, hc, n, x, y in diffs:
        print("  %s: exit base %s head %s; first differing stdout line %d: base %r head %r" % (rel, bc, hc, n, x, y))
    sys.stdout.flush()
    if not chosen:
        print("printed_sweep: no program selected", file=sys.stderr)
        return 2
    if same == 0 and not diffs and not timeouts:
        print("printed_sweep: refused: no program ran the same in both binaries (same 0); the binaries probably did not start",
              file=sys.stderr)
        return 2
    return 1 if diffs or timeouts else 0


if __name__ == "__main__":
    sys.exit(main())
