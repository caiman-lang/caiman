#!/usr/bin/env python3
"""How many local channels the C runtime frees in the generated programs (lane 029c, F7).

    python3 tools/fuzz/free_count.py A..B [--jobs N]

Generates each seed, builds it with the C backend (gcc -O0), runs it with CAIMAN_STATS=1 and adds up the `chans_freed=`
counter of the stats line. Prints programs, programs with a request/reply scenario, programs that freed at least one channel,
and the total of freed channels. Uses CAIMAN_BIN like run.py.
"""
import concurrent.futures as cf
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import gen  # noqa: E402
import run  # noqa: E402

# the include search finds `std/` from a directory under the repository, so the programs live in scratch/
SCRATCH = os.path.join(run.ROOT, "scratch", "free_count")
os.makedirs(SCRATCH, exist_ok=True)


def one(seed):
    with tempfile.TemporaryDirectory(dir=SCRATCH) as d:
        out = os.path.join(d, "p")
        try:
            gen.write(seed, out)
        except Exception:
            return (0, 0, 0)
        main = os.path.join(out, "main.cm")
        text = open(main).read()
        feat = text.splitlines()[0] if text else ""
        c = os.path.join(d, "p.c")
        rc, _, _ = run.sh([run.BIN, "--emit-c", main, "-o", c], 60)
        if rc != 0:
            return (0, 0, 0)
        exe = os.path.join(d, "p.exe")
        rc, _, _ = run.sh([run.CC, "-O0", "-w", "-o", exe, c, "-lm"], run.T_CC)
        if rc != 0:
            return (0, 0, 0)
        env = dict(os.environ, CAIMAN_STATS="1")
        rc, _, err = run.sh([exe], run.T_RUN, env=env)
        m = re.search(r"chans_freed=(\d+)", err)
        return (1 if "reqrep" in feat else 0, int(m.group(1)) if m else 0, 1)


def main():
    a, b = sys.argv[1].split("..")
    jobs = int(sys.argv[sys.argv.index("--jobs") + 1]) if "--jobs" in sys.argv else 4
    with cf.ThreadPoolExecutor(jobs) as ex:
        rs = list(ex.map(one, range(int(a), int(b) + 1)))
    ran = sum(r[2] for r in rs)
    rr = sum(r[0] for r in rs)
    with_free = sum(1 for r in rs if r[1] > 0)
    print("programs run %d, with request/reply %d, with a freed channel %d, freed local channels in all %d" % (ran, rr, with_free, sum(r[1] for r in rs)))


if __name__ == "__main__":
    main()
