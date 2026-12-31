#!/usr/bin/env python3
"""Lane 285 C2 attribution: scheduler, step dispatch and frame alloc/free instructions per broker request, by C line.

Same method as bench/l138_attrib.py (broker C without `#line`, `-g`, callgrind with N requests and with 0, cost per C line,
inlined code kept on its own lines through the fi=/fe= records), but the lines are bucketed by the runtime function whose
body holds them in the emitted C: scheduler (rt_dispatch, rt_run_task, rt_enqueue, rt_push_child, rt_push_frame, and the
generated rt_step_dispatch switch, rt_chain_base), frames (rt_frame_alloc, rt_frame_malloc, rt_frame_free, rt_frame_free_n, rt_frame_release_slow,
rt_frame_class), channel (rt_chan_*), plus `setjmp` by function name. The PLAN_PERF_V1 falsifier sum is
rt_step_dispatch + rt_run_task + frame alloc/free.
Usage: l285_attrib.py --proto PROTO [--direct 0|1] [--kind produce|fetch] [--n 1000] [--out r.json]"""
import argparse, collections, json, os, re, signal, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import l141_measure as M, cflags
ap = argparse.ArgumentParser(); ap.add_argument("--proto", default=os.path.join(REPO, "prototype/target/release/caiman-proto"))
ap.add_argument("--direct", default="1"); ap.add_argument("--kind", default="produce"); ap.add_argument("--n", type=int, default=1000); ap.add_argument("--out"); ap.add_argument("--top", type=int, default=0)
a = ap.parse_args()
W = tempfile.mkdtemp(prefix="attr285", dir=os.path.join(REPO, "scratch"))
c = os.path.join(W, "broker.c"); b = os.path.join(W, "broker-bin")
env = dict(os.environ, CAIMAN_DIRECT_CALLS=a.direct)
subprocess.run([a.proto, "--emit-c", "--no-line", os.path.join(REPO, "broker/broker.cm"), "-o", c], check=True, env=env)
subprocess.run(["gcc"] + cflags.split() + ["-g", "-o", b, c, "-lm"], check=True)
lines = open(c, errors="replace").read().split("\n")

BUCKETS = {"scheduler": ("rt_dispatch", "rt_run_task", "rt_chain_base", "rt_enqueue", "rt_push_child", "rt_push_frame", "rt_step_dispatch"),
           "frames": ("rt_frame_alloc", "rt_frame_malloc", "rt_frame_free", "rt_frame_free_n", "rt_frame_release_slow", "rt_frame_class")}
# The line range of each function definition in the emitted C: from its header line to the first `}` in column 0.
owner = {}
hdr = re.compile(r"^(?=\S)(?:static |RT_SM_NOFP |inline |RT_NOINLINE |__attribute__\S* )*[\w\s\*]*?\b(rt_\w+)\((?!.*;\s*$)")
i = 0
while i < len(lines):
    m = hdr.match(lines[i])
    if m and not lines[i].rstrip().endswith(";"):
        name, j = m.group(1), i
        while j < len(lines) and lines[j] != "}":
            j += 1
        for k in range(i, j + 1):
            owner[k + 1] = name
        i = j + 1
    else:
        i += 1

def bucket(fn):
    for bk, names in BUCKETS.items():
        if fn in names:
            return bk
    if fn and fn.startswith("rt_chan_"):
        return "channel"
    return None

def run(n):
    d = tempfile.mkdtemp(prefix="cg", dir=W)
    pre = lambda dd: ["valgrind", "--tool=callgrind", "--dump-line=yes", "--compress-pos=no", "--compress-strings=no", "--trace-children=yes", "--callgrind-out-file=" + os.path.join(dd, "cg.%p")]
    dd, p = M.run_broker(b, n, a.kind, 1, pre)
    p.send_signal(signal.SIGTERM)
    for k in subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split():
        try: os.kill(int(k), signal.SIGTERM)
        except OSError: pass
    try: p.wait(timeout=600)
    except subprocess.TimeoutExpired: p.kill()
    cost, fncost = collections.Counter(), collections.Counter()
    for f in os.listdir(dd):
        if not f.startswith("cg."): continue
        fl = fn = None; after = False
        for ln in open(os.path.join(dd, f), errors="replace"):
            if ln.startswith(("fl=", "fi=", "fe=")): fl = ln[3:].strip()
            elif ln.startswith("fn="): fn = ln[3:].strip()
            elif ln.startswith("calls="): after = True
            elif ln[:1].isdigit():
                p2 = ln.split()
                if len(p2) < 2: continue
                if after: after = False; continue
                cost[(fl, int(p2[0]))] += int(p2[1]); fncost[fn] += int(p2[1])
    return cost, fncost
c1, f1 = run(a.n); c0, f0 = run(0)
tot = 0
by = collections.Counter(); byfn = collections.Counter()
for key in set(c1) | set(c0):
    fl, ln = key
    v = c1.get(key, 0) - c0.get(key, 0)
    tot += v
    if fl and fl.endswith("broker.c"):
        fn = owner.get(ln)
        bk = bucket(fn)
        if bk:
            by[bk] += v; byfn[fn] += v
sj = sum(v - f0.get(k, 0) for k, v in f1.items() if k and "setjmp" in k)
by["setjmp"] = sj
per = {k: round(v / a.n, 1) for k, v in by.items()}
falsifier = (byfn["rt_step_dispatch"] + byfn["rt_run_task"] + byfn["rt_chain_base"] + by["frames"]) / a.n
res = {"proto": a.proto, "direct": a.direct, "kind": a.kind, "n": a.n, "per_request_total": round(tot / a.n, 1), "buckets": per,
       "functions": {k: round(v / a.n, 1) for k, v in sorted(byfn.items(), key=lambda kv: -kv[1])},
       "scheduler_dispatch_frames": round((by["scheduler"] + by["frames"] + sj) / a.n, 1),
       "falsifier_sum": round(falsifier, 1), "falsifier_share_pct": round(100 * falsifier * a.n / tot, 2)}
if a.top:
    diff = {k: c1.get(k, 0) - c0.get(k, 0) for k in set(c1) | set(c0)}
    for (fl, ln), v in sorted(diff.items(), key=lambda kv: -kv[1])[:a.top]:
        if fl and fl.endswith("broker.c") and 0 < ln <= len(lines):
            print("%7.1f  %5d %-18s %s" % (v / a.n, ln, owner.get(ln, "")[:18], lines[ln - 1].strip()[:100]))
print(json.dumps(res, indent=1))
if a.out:
    json.dump(res, open(a.out, "w"), indent=1)
