#!/usr/bin/env python3
"""Lane 256 check C3 (B-313): the R12 share, "safepoints plus trace branch cost under 5 percent of instructions" (SQUEEZE_RUNTIME R12).

Usage: r12_safepoints_256.py PROTO OUT.txt [--rounds 3]

Variant A is the C that PROTO emits for K1 and K3 (bench/kernels/k1/kernel.cm and k3/kernel.cm at the sizes of --scale full of
run_kernels.py). Variant B is the same file with every safepoint site removed (the two forms: the step-start check
`if (rt_forced(me)) rt_begin_unwind();` in rt_run_task, and the call-site check `if (rt_forced(rt_cur)) { rt_begin_unwind(); return RT_UNWOUND; }`
emitted before a call from a state-machine body) and rt_tracing() a constant 0. The scheduler's own rt_forced(i) in rt_runnable is not a
safepoint of either form and stays. Both build with the default flags (tools/cflags.py) and run with CAIMAN_TRACE=off. The share of a round
is (A - B) / A in `perf stat -e instructions:u`; a round runs A then B, and the rounds are interleaved. STOP RULE: if B prints other `chk`
lines than A for a kernel, no number is reported for it. Measurement only: nothing of variant B ships."""
import os
import re
import statistics
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # noqa: E402

STEP_START = "    if (rt_forced(me)) rt_begin_unwind();\n"
CALL_SITE = re.compile(r"^if \(rt_forced\(rt_cur\)\) \{ rt_begin_unwind\(\); return RT_UNWOUND; \}\n", re.M)
TRACING_OLD = "    return rt_trace_mode == 1 || rt_trace_mode == 2;\n"
CHK = re.compile(r"^chk \d \d{20}$", re.M)


def variant_b(text, safepoints=True, tracing=True):
    """Returns (text of variant B, number of call sites removed). Refuses a file that does not have the expected shape.
    safepoints=False or tracing=False builds the attribution variants of --split (only one of the two removals)."""
    if text.count(STEP_START) != 1 or text.count(TRACING_OLD) != 1:
        sys.exit("unexpected runtime shape: step-start check %d, rt_tracing body %d" % (text.count(STEP_START), text.count(TRACING_OLD)))
    out, n = text, 0
    if safepoints:
        out = out.replace(STEP_START, "")
        out, n = CALL_SITE.subn("", out)
        if "rt_forced(rt_cur)" in out.replace("static inline int rt_forced", ""):
            sys.exit("a call-site safepoint of another shape is left in the C")
    if tracing:
        out = out.replace(TRACING_OLD, "    return 0;\n")
    return out, n


def icount(binary):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", "--", binary], capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
    chk = CHK.findall(r.stdout)
    for line in r.stderr.splitlines():
        f = line.split(",")
        if len(f) >= 3 and f[2] == "instructions:u" and f[0].isdigit():
            return int(f[0]), chk
    sys.exit("perf gave no instructions:u: " + r.stderr[-300:])


def main():
    proto, out_path = sys.argv[1], sys.argv[2]
    rounds = int(sys.argv[sys.argv.index("--rounds") + 1]) if "--rounds" in sys.argv else 3
    work = os.path.join(REPO, "scratch", "r12_256")
    os.makedirs(work, exist_ok=True)
    flags = cflags.default_cflags()
    rows = []
    for k in ("k1", "k3"):
        src = os.path.join(HERE, k, "kernel.cm")
        a_c, b_c = os.path.join(work, k + ".A.c"), os.path.join(work, k + ".B.c")
        subprocess.run([proto, "--emit-c", src, "-o", a_c], check=True)
        text = open(a_c).read()
        b_text, sites = variant_b(text)
        open(b_c, "w").write(b_text)
        a_bin, b_bin = os.path.join(work, k + ".A"), os.path.join(work, k + ".B")
        for c, b in ((a_c, a_bin), (b_c, b_bin)):
            subprocess.run(["gcc"] + flags.split() + ["-o", b, c, "-lm"], check=True)
        if "--split" in sys.argv:  # attribution, not a check: only the safepoints removed (S), only rt_tracing() constant 0 (T)
            split = {}
            for tag, kw in (("S", dict(tracing=False)), ("T", dict(safepoints=False))):
                c, b = os.path.join(work, k + "." + tag + ".c"), os.path.join(work, k + "." + tag)
                open(c, "w").write(variant_b(text, **kw)[0])
                subprocess.run(["gcc"] + flags.split() + ["-o", b, c, "-lm"], check=True)
                split[tag] = b
            (ia, ca), (is_, cs), (it, ct) = icount(a_bin), icount(split["S"]), icount(split["T"])
            rows.append("%s split: A %d  S (safepoints only) %d = %.4f percent  T (rt_tracing constant 0 only) %d = %.4f percent  checksums equal %s" % (k, ia, is_, (ia - is_) / ia * 100, it, (ia - it) / ia * 100, ca == cs == ct))
        shares, pairs, stopped = [], [], False
        for r in range(rounds):
            (ia, ca), (ib, cb) = icount(a_bin), icount(b_bin)
            if ca != cb or len(ca) < 1:
                stopped = True
                rows.append("%s round %d: STOP, checksum lines differ (A %s, B %s): no R12 number" % (k, r + 1, ca, cb))
                break
            pairs.append((ia, ib))
            shares.append((ia - ib) / ia * 100.0)
        if not stopped:
            rows.append("%s: call-site safepoints removed %d, step-start check removed 1" % (k, sites))
            for i, ((ia, ib), s) in enumerate(zip(pairs, shares)):
                rows.append("%s round %d: A %d  B %d  share %.4f percent" % (k, i + 1, ia, ib, s))
            verdict = "PASS" if max(shares) < 5.0 else ("FAIL" if min(shares) >= 5.0 else "INCONCLUSIVE")
            rows.append("%s share: mean %.4f  min %.4f  max %.4f percent  verdict %s" % (k, statistics.mean(shares), min(shares), max(shares), verdict))
    gcc = subprocess.run(["gcc", "--version"], capture_output=True, text=True).stdout.splitlines()[0]
    commit = subprocess.run(["git", "-C", REPO, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    head = ["R12 safepoint share, lane 256 (C via gcc %s), %s, perf instructions:u, CAIMAN_TRACE=off" % (flags, gcc), "compiler: %s, lane head %s" % (proto, commit),
            "load average at start: " + open("/proc/loadavg").read().strip()]
    open(out_path, "w").write("\n".join(head + rows) + "\n")
    print("\n".join(head + rows))


if __name__ == "__main__":
    main()
