#!/usr/bin/env python3
"""Lane 066 check C3: every language or std gap found by tools/caiman/backlog.cm has a minimal program under
tools/caiman/gaps/ that still shows it. Each file says, in comments, what it shows:
  // expect: compile error: TEXT    the compiler refuses the program and its message contains TEXT
  // expect: run: TEXT              the program runs and prints a line containing TEXT
  // args: A B                      command-line arguments for the run (default none)
  // mode: test                     run `caiman-proto test FILE` instead of running the program
  // pending: lane NNN              the gap is known to close when lane NNN merges (three digits, at most one header):
                                    until lanes/done/NNN-HANDOFF.md exists the result is printed as `PENDING gNN (lane NNN):
                                    shows its gap` (or `... no longer shows`) and is not a failure; once that file exists
                                    the header excuses nothing, so the file must be updated (lane 360, B-1056)
When a gap is closed its program stops showing it and this test fails: update the BACKLOG row, then the file.
tests/gap_probes.rs runs this script in the gate.
Usage: python3 tools/caiman/test_gaps.py
Environment: CAIMAN_PROTO overrides the compiler path; GAPS_DIR the directory of the probes (default tools/caiman/gaps);
GAPS_DONE_DIR the directory that holds the NNN-HANDOFF.md files (default lanes/done); the last two are for the tests.
"""
import glob
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
PROTO = os.environ.get("CAIMAN_PROTO", os.path.join(REPO, "prototype", "target", "release", "caiman-proto"))
GAPS = os.environ.get("GAPS_DIR", os.path.join(HERE, "gaps"))
DONE = os.environ.get("GAPS_DONE_DIR", os.path.join(REPO, "lanes", "done"))


def header(text, key):
    m = re.search(r"^// %s: (.*)$" % key, text, re.M)
    return m.group(1).strip() if m else None


def pending_lane(text):
    """The lane number of the `// pending:` header: None when absent, False when malformed or repeated."""
    found = re.findall(r"^//(\s*)pending:(.*)$", text, re.M)
    if not found:
        return None
    space, rest = found[0]
    m = re.fullmatch(r" lane (\d{3})\s*", rest) if space == " " else None
    return m.group(1) if len(found) == 1 and m else False


def main():
    bad = 0
    files = sorted(glob.glob(os.path.join(GAPS, "g*.cm")))
    for f in files:
        text = open(f, encoding="utf-8").read()
        expect, args, mode = header(text, "expect"), header(text, "args"), header(text, "mode")
        name = os.path.basename(f)
        if not expect:
            print("FAIL %s: no `// expect:` line" % name)
            bad += 1
            continue
        lane = pending_lane(text)
        if lane is False:
            print("FAIL %s: a `// pending:` header is `// pending: lane NNN` (three digits), once" % name)
            bad += 1
            continue
        cmd = [PROTO] + (["test"] if mode == "test" else []) + [f] + (args.split() if args and mode != "test" else [])
        r = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO)
        out = r.stdout + r.stderr
        kind, _, want = expect.partition(": ")
        if kind == "compile error":
            ok = r.returncode != 0 and want in out
        else:
            ok = r.returncode == 0 and want in r.stdout
        if lane and not os.path.exists(os.path.join(DONE, "%s-HANDOFF.md" % lane)):
            print("PENDING %s (lane %s): %s" % (name.split("_")[0], lane, "shows its gap" if ok else "no longer shows its gap"))
            continue
        if not ok:
            bad += 1
            print("FAIL %s: expected %r; rc=%d output=%r" % (name, expect, r.returncode, out[:200]))
    print("%d gap programs, %d no longer show their gap" % (len(files), bad))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
