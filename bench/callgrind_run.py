#!/usr/bin/env python3
"""Lane 003: callgrind self-cost table per request for a Caiman broker C file (PROFILE_B3 method), standard library only.
  callgrind_run.py --c broker.c --cm broker.cm --mode produce|fetch --n 2000 [--records 100]
                   [--build B5a --out bench/profiles/B5a/cg-produce.callgrind.json --compiler-commit SHA]
Lane 023: the callgrind files are parsed directly (no callgrind_annotate), so the call records survive: with --out the
run also writes a `caiman-callgrind/1` profile (rows = self instructions per request, edges = caller, callee, calls per
request, inclusive instructions per request, provenance per DECISIONS 73.1) that tools/graph.py joins.
Builds the C with the default C flags (tools/cflags.py, CAIMAN_CFLAGS) plus `-g -fno-omit-frame-pointer` (the profile build
keeps frame pointers; override all flags with --cflags), runs it under callgrind (--trace-children=yes) once with n+64
requests and once with 64 (the baseline), and prints per-function self instructions per request (difference / n) as
JSON, largest first. memset/memcpy rep iterations are counted by callgrind as instructions; the caller notes that."""
import argparse, datetime, hashlib, json, os, re, shutil, signal, subprocess, sys, tempfile, time
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # lane 033: the one definition of the default C flags
import unchecked_guard  # lane 062: an unchecked build is never a baseline
from broker_argv import broker_argv, require_loadgen  # lane 483: the broker needs five arguments (B-1533)
LG = os.path.join(HERE, "loadgen2/target/release/loadgen2")


def parse_callgrind(path, cost, edges):
    """Add the self cost per function and the call records of one callgrind output file (events: Ir only).
    Lines `fn=(id) name` start a function, `cfn=` names the callee of the next `calls=` line, and the cost line that
    follows `calls=` is the inclusive cost of that call, not self cost of the caller. Names are compressed as `(id) name`
    the first time and `(id)` afterwards (ids are shared by fn= and cfn=)."""
    names, cur, callee, after_calls, ncalls = {}, None, None, False, 0
    def nm(x):
        m = re.match(r"\((\d+)\)\s*(.*)", x)
        if not m:
            return x
        if m.group(2):
            names[m.group(1)] = m.group(2)
        return names.get(m.group(1), m.group(1))
    for line in open(path, errors="replace"):
        if line.startswith("fn="):
            cur = re.sub(r"'\d+$", "", nm(line[3:].strip())); callee = None
        elif line.startswith("cfn="):
            callee = re.sub(r"'\d+$", "", nm(line[4:].strip()))
        elif line.startswith("calls="):
            ncalls = int(line[6:].split()[0]); after_calls = True
        elif line[:1].isdigit() or line[:1] in "+-*":
            parts = line.split()
            if len(parts) < 2 or cur is None:
                continue
            c = int(parts[1])
            if after_calls:
                e = edges.setdefault((cur, callee), [0, 0])
                e[0] += ncalls; e[1] += c
                after_calls = False
            else:
                cost[cur] = cost.get(cur, 0) + c

def loadgen_args(mode, requests, warmup, records, conns=64):
    if mode == "produce":
        return ["--conns", str(conns), "--pipeline", "1", "--requests", str(requests), "--warmup", str(warmup), "--records", str(records), "--size", "100"]
    return ["--mode", "fetch", "--fetch-batches", "100", "--fetch-max-bytes", "1048576", "--conns", str(conns), "--pipeline", "1", "--requests", str(requests), "--warmup", str(warmup), "--seed", "1"]


def one(binpath, mode, requests, warmup, records, conns=64):
    require_loadgen(LG)
    d = tempfile.mkdtemp(prefix="cg", dir=os.path.join(REPO, "scratch"))
    port = 20000 + (os.getpid() * 13 + int(time.time() * 1000)) % 10000
    out = os.path.join(d, "cg.out")
    env = dict(os.environ, CAIMAN_TRACE="off")
    segment = os.path.join(d, "seg")
    p = subprocess.Popen(["valgrind", "--tool=callgrind", "--trace-children=yes", "--callgrind-out-file=" + out + ".%p"] + broker_argv(binpath, segment, port),
                         stdout=open(os.path.join(d, "o"), "w"), stderr=open(os.path.join(d, "e"), "w"), env=env)
    for _ in range(600):
        if "READY" in open(os.path.join(d, "o")).read(): break
        time.sleep(0.1)
    else:
        p.kill(); raise SystemExit("no READY: " + open(os.path.join(d, "e")).read()[-500:])
    a = loadgen_args(mode, requests, warmup, records, conns=conns)
    subprocess.run([LG, "--port", str(port)] + a, capture_output=True, text=True, timeout=1800)
    p.send_signal(signal.SIGTERM); p.wait(timeout=120)
    cost, edges = {}, {}
    for f in sorted(os.listdir(d)):
        if f.startswith("cg.out."):
            parse_callgrind(os.path.join(d, f), cost, edges)
    shutil.rmtree(d, ignore_errors=True)
    return cost, edges


def build_parser():
    ap = argparse.ArgumentParser()
    ap.add_argument("--c"); ap.add_argument("--mode"); ap.add_argument("--n", type=int, default=2000)
    ap.add_argument("--records", type=int, default=100)
    ap.add_argument("--conns", type=int, default=64, help="concurrent client connections passed to loadgen2 (default 64)")
    ap.add_argument("--cm", help="broker source: the C names map back to the fn names declared in it (lane 051; legacy fN = N-th fn)")
    ap.add_argument("--build", default=""); ap.add_argument("--out", default=""); ap.add_argument("--compiler-commit", default="")
    ap.add_argument("--cflags", default="", help="full gcc flags for the build, default: CAIMAN_CFLAGS default + -g -fno-omit-frame-pointer")
    ap.add_argument("--workload", default="", help="workload id in the profile, default cg-<mode>")
    ap.add_argument("--self-test", action="store_true", help="run CLI, loadgen2 arg, provenance, and parser self-tests")
    return ap


def build_provenance(a, program, build_flags, ver, host, broker_sha, c_sha, commit):
    return {
        "label": a.build,
        "program": program,
        "source_commit": commit,
        "workload": a.workload or "cg-" + a.mode,
        "mode": a.mode,
        "requests": a.n,
        "records": a.records,
        "conns": a.conns,
        "compiler_commit": commit,
        "broker_sha256": broker_sha,
        "c_sha256": c_sha,
        "flags": "gcc %s (%s)" % (" ".join(build_flags), cflags.label(" ".join(f for f in build_flags if f not in ("-g", "-fno-omit-frame-pointer")))),
        "tool": ver,
        "host": host,
        "date": datetime.date.today().isoformat(),
        "note": "instructions are exact on a loaded host; baseline of 64 requests subtracted; rows are self cost, edges are caller, callee, calls per request, inclusive instructions per request (recursion not de-duplicated); memcpy/memset rep iterations count as instructions",
    }


def self_test():
    ap = build_parser()
    a_def = ap.parse_args(["--c", "b.c", "--cm", "b.cm", "--mode", "produce"])
    assert a_def.conns == 64, a_def.conns
    a_one = ap.parse_args(["--c", "b.c", "--cm", "b.cm", "--mode", "fetch", "--conns", "1"])
    assert a_one.conns == 1, a_one.conns
    for bad in ("0", "-4"):
        p_bad = ap.parse_args(["--c", "b.c", "--cm", "b.cm", "--mode", "produce", "--conns", bad])
        assert p_bad.conns < 1
    assert loadgen_args("produce", 100, 64, 50, conns=1)[:2] == ["--conns", "1"]
    lg_f = loadgen_args("fetch", 100, 64, 50, conns=16)
    assert lg_f[lg_f.index("--conns") + 1] == "16"
    prov = build_provenance(a_one, "broker", ["gcc", "-O2"], "valgrind-3.22", "host", "0123456789ab", "fedcba987654", "deadbeef")
    assert prov["conns"] == 1 and prov["mode"] == "fetch"
    with tempfile.TemporaryDirectory() as d:
        cg = os.path.join(d, "cg.out.1")
        with open(cg, "w") as fh:
            fh.write("fn=(1) caller\n0x1 10\ncfn=(2) callee\ncalls=2 0x2\n0x1 25\n")
        cost, edges = {}, {}
        parse_callgrind(cg, cost, edges)
        assert cost == {"caller": 10}, cost
        assert edges == {("caller", "callee"): [2, 25]}, edges
    print("callgrind_run: self-test OK")
    return 0


def main(argv=None):
    ap = build_parser()
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    missing = [opt for opt, val in (("--c", a.c), ("--mode", a.mode), ("--cm", a.cm)) if not val]
    if missing:
        ap.error("the following arguments are required: " + ", ".join(missing))
    if a.conns < 1:
        ap.error("--conns must be >= 1")
    tmp = tempfile.mkdtemp(prefix="cgb", dir=os.path.join(REPO, "scratch"))
    binp = os.path.join(tmp, "b")
    build_flags = a.cflags.split() if a.cflags else cflags.split() + ["-g", "-fno-omit-frame-pointer"]
    unchecked_guard.refuse(a.c, baseline=bool(a.out or a.build))
    subprocess.run(["gcc"] + build_flags + ["-o", binp, a.c, "-lm"], check=True)
    run, run_e = one(binp, a.mode, a.n, 64, a.records, conns=a.conns)
    base, base_e = one(binp, a.mode, 64, 0, a.records, conns=a.conns)
    den = a.n + 64 - 64
    names = re.findall(r"^\s*(?:pub )?fn (\w+)", open(a.cm).read(), re.M)
    def label(k):
        # Lane 051 names: <module>__<fn>[__i<hash>][_step|_new|_drop]; before it: f<N>[_step|_new] (N-th fn in --cm).
        m = re.match(r"f(\d+)(_step|_new)?$", k)
        if m:
            return names[int(m.group(1))] + (m.group(2) or "") if int(m.group(1)) < len(names) else k
        m = re.match(r"\w+?__(\w+?)(?:__i[0-9a-f]{5})?(_step|_new|_drop)?$", k)
        if m and k.count("__") >= 1:
            return m.group(1) + (m.group(2) or "") if m.group(1) in names else k
        return k
    rows = {}
    for k in run:
        if k == "PROGRAM TOTALS":
            continue
        rows[label(k)] = rows.get(label(k), 0) + (run.get(k, 0) - base.get(k, 0)) / den
    rows = {k: round(v, 1) for k, v in sorted(rows.items(), key=lambda kv: -kv[1]) if abs(v) >= 3}
    print(json.dumps({"mode": a.mode, "n": a.n, "conns": a.conns, "total": round(sum(rows.values()), 1), "rows": rows}))
    if a.out:
        ed = {}
        for key in set(run_e) | set(base_e):
            if key[0] == "PROGRAM TOTALS" or key[1] is None:
                continue
            k2 = (label(key[0]), label(key[1]))
            r, b0 = run_e.get(key, [0, 0]), base_e.get(key, [0, 0])
            e = ed.setdefault(k2, [0.0, 0.0])
            e[0] += (r[0] - b0[0]) / den; e[1] += (r[1] - b0[1]) / den
        edges = [[c, t, round(v[0], 2), round(v[1], 1)] for (c, t), v in sorted(ed.items()) if abs(v[0]) >= 0.05]
        def git(*x):
            return subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
        ver = subprocess.run(["valgrind", "--version"], capture_output=True, text=True).stdout.strip()
        host = os.uname().nodename + " " + (subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip() or "?")
        commit = a.compiler_commit or git("rev-parse", "--short", "HEAD")
        broker_sha = hashlib.sha256(open(a.cm, "rb").read()).hexdigest()[:12]
        c_sha = hashlib.sha256(open(a.c, "rb").read()).hexdigest()[:12]
        prof = {
            "schema": "caiman-callgrind/1",
            "provenance": build_provenance(a, os.path.splitext(os.path.basename(a.cm))[0], build_flags, ver, host, broker_sha, c_sha, commit),
            "per": "request",
            "total_self": round(sum(rows.values()), 1),
            "rows": rows,
            "edges": edges,
        }
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        json.dump(prof, open(a.out, "w"), indent=1)
    shutil.rmtree(tmp, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
