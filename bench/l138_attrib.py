#!/usr/bin/env python3
"""Lane 138 L6 attribution: how much of a broker request is frame traffic (lines of the emitted C that touch `f->`) and dispatch.

Builds the broker C from broker/broker.cm without `#line` (so callgrind lines are C lines), with `-g`, runs it under callgrind
with N requests and with 0, and prints the per-request instruction count split into: lines with `f->` (upper bound on frame traffic:
a line also holds the arithmetic around the access), the step dispatch (`rt_step_dispatch`, scheduler run loop), and the rest.
Usage: l138_attrib.py --proto PROTO [--locals 0|1] [--kind produce|fetch] [--n 1000]  (CAIMAN_FRAME_LOCALS is set from --locals)"""
import argparse, collections, json, os, re, signal, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(REPO, "tools"))
import l141_measure as M, cflags
ap = argparse.ArgumentParser(); ap.add_argument("--proto", default=os.path.join(REPO, "prototype/target/release/caiman-proto"))
ap.add_argument("--locals", default="1"); ap.add_argument("--kind", default="produce"); ap.add_argument("--n", type=int, default=1000); ap.add_argument("--top", type=int, default=0)
a = ap.parse_args()
W = tempfile.mkdtemp(prefix="attr", dir=os.path.join(REPO, "scratch"))
c = os.path.join(W, "broker.c"); b = os.path.join(W, "broker-bin")
env = dict(os.environ, CAIMAN_FRAME_LOCALS=a.locals)
subprocess.run([a.proto, "--emit-c", "--no-line", os.path.join(REPO, "broker/broker.cm"), "-o", c], check=True, env=env)
subprocess.run(["gcc"] + cflags.split() + ["-g", "-o", b, c, "-lm"], check=True)
lines = open(c, errors="replace").read().split("\n")

def run(n):
    d = tempfile.mkdtemp(prefix="cg", dir=W)
    pre = lambda dd: ["valgrind", "--tool=callgrind", "--dump-line=yes", "--compress-pos=no", "--compress-strings=no", "--trace-children=yes", "--callgrind-out-file=" + os.path.join(dd, "cg.%p")]
    dd, p = M.run_broker(b, n, a.kind, 1, pre)
    kids = subprocess.run(["pgrep", "-f", "callgrind"], capture_output=True, text=True).stdout.split()
    p.send_signal(signal.SIGTERM)
    for k in subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split():
        try: os.kill(int(k), signal.SIGTERM)
        except OSError: pass
    try: p.wait(timeout=300)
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
tot = frame = 0
for (fl, ln), v in c1.items():
    v -= c0.get((fl, ln), 0)
    tot += v
    if fl and fl.endswith("broker.c") and 0 < ln <= len(lines) and "f->" in lines[ln - 1]:
        frame += v
disp = sum(v - f0.get(k, 0) for k, v in f1.items() if "rt_step_dispatch" in k or "rt_run" in k or "rt_sched" in k)
if a.top:
    diff = {k: v - c0.get(k, 0) for k, v in c1.items()}
    for (fl, ln), v in sorted(diff.items(), key=lambda kv: -kv[1])[:a.top]:
        if fl and fl.endswith("broker.c") and 0 < ln <= len(lines):
            print("%7.1f  %s:%d  %s" % (v / a.n, "broker.c", ln, lines[ln - 1].strip()[:110]))
print(json.dumps({"locals": a.locals, "kind": a.kind, "n": a.n, "per_request_total": round(tot / a.n, 1), "lines_with_frame_access": round(frame / a.n, 1),
                  "frame_share_pct": round(100 * frame / tot, 2), "dispatch_fns": round(disp / a.n, 1), "dispatch_share_pct": round(100 * disp / tot, 2)}))
