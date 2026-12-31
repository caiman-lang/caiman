#!/usr/bin/env python3
"""Lane 142 S1: measure `static` emission (lane 030 `--facts=static`, ported onto the train head) against the default, standard library only.

  l142_static.py kernels --base B --static S [--runs 7] --out scratch/l142/kernels.json
  l142_static.py corpus  --base B --static S [--jobs 2]  --out scratch/l142/corpus.json
  l142_static.py gcc100k --base B --static S              --out scratch/l142/gcc100k.json

B and S are caiman-proto binaries of the same commit; S has the `--facts=static` flag. Pre-registered rule (lane file S1, fixed before any run):
`static` becomes a default only if ALL hold: (1) K3 and the other kernels move by at most +1.0 percent instructions:u (paired, 5 or more runs,
95 percent interval); (2) a -Werror build of the corpus has 0 new diagnostics; (3) gcc time or text falls by at least 20 percent.
Readings fixed here before the first run: (1) passes for a kernel when the UPPER end of the 95 percent t-interval of the paired relative
difference is at most +1.0; (2) the corpus is tests/programs plus examples, every program that both builds emit with no error, compiled
`gcc -O2 -Wall -Wextra -c`; a diagnostic is new when its (program, warning option) pair appears with static and not without; (3) text is the
`size` text column of `gcc -O2 -c` on the generated 100k-line program (deterministic) and user CPU of one gcc run each (load noise)."""
import argparse, json, math, os, re, subprocess, sys, tempfile, statistics
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
SCR = os.path.join(REPO, "scratch", "l142")
SMALL = {"k1": 100_000, "k2": 10_000, "k3": 10_000, "k4": 65_536}
T975 = {4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365, 8: 2.306, 9: 2.262, 10: 2.228, 14: 2.145}


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-800:]))
    return r


def emit(proto, flags, cm, out_c):
    sh([proto, "--emit-c"] + flags + [cm, "-o", out_c])


def instr(binpath, args):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u", binpath] + args, capture_output=True, text=True,
                       env=dict(os.environ, CAIMAN_TRACE="off"))
    for line in r.stderr.splitlines():
        f = line.split(",")
        if len(f) > 2 and "instructions" in f[2] and f[0].isdigit():
            return int(f[0])
    sys.exit("no instructions:u in perf output: " + r.stderr[-300:])


def interval(base, stat):
    d = [(s - b) * 100.0 / b for b, s in zip(base, stat)]
    n = len(d); m = statistics.mean(d); sd = statistics.stdev(d) if n > 1 else 0.0
    h = T975.get(n - 1, 1.96) * sd / math.sqrt(n)
    return {"n": n, "mean_pct": round(m, 3), "lo_pct": round(m - h, 3), "hi_pct": round(m + h, 3)}


def kernels(a):
    sys.path.insert(0, os.path.join(HERE, "kernels"))
    import run_kernels as rk
    os.makedirs(os.path.join(SCR, "k"), exist_ok=True)
    k4in = os.path.join(SCR, "k4_input.bin")
    rk.generate_k4_input(k4in, SMALL["k4"])
    progs = {"K1": ("k1/kernel.cm", "k1", []), "K2": ("k2/kernel.cm", "k2", []), "K3": ("k3/kernel.cm", "k3", []),
             "K4a": ("k4/kernel_a.cm", "k4", [k4in]), "K4b": ("k4/kernel_b.cm", "k4", [k4in]), "K4c": ("k4/kernel_c.cm", "k4", [k4in])}
    out = {}
    for name, (rel, key, args) in progs.items():
        cm = rk.make_caiman_copy(os.path.join(HERE, "kernels", rel), SMALL[key], os.path.join(SCR, "k"), name + ".cm")
        bins = {}
        for tag, proto, fl in (("base", a.base, []), ("static", a.static, ["--facts=static"])):
            c = os.path.join(SCR, "k", "%s_%s.c" % (name, tag)); b = c[:-2]
            emit(proto, fl, cm, c)
            sh(["gcc", "-O2", "-o", b, c, "-lm"])
            bins[tag] = b
        base, stat = [], []
        for i in range(a.runs):  # paired and interleaved; the order alternates so a load drift does not favour one side
            order = ("base", "static") if i % 2 == 0 else ("static", "base")
            got = {t: instr(bins[t], args) for t in order}
            base.append(got["base"]); stat.append(got["static"])
        out[name] = {"base": base, "static": stat, **interval(base, stat)}
        print(name, out[name]["mean_pct"], out[name]["lo_pct"], out[name]["hi_pct"], flush=True)
    return out


def programs():
    res = []
    for d in ("prototype/tests/programs", "prototype/examples"):
        p = os.path.join(REPO, d)
        res += sorted(os.path.join(p, f) for f in os.listdir(p) if f.endswith(".cm"))
    return res


WARN = re.compile(r"\[(-W[\w+-]+)\]")


def corpus_one(a, cm):
    name = os.path.basename(cm)
    d = tempfile.mkdtemp(prefix="c142", dir=SCR)
    got = {}
    for tag, proto, fl in (("base", a.base, []), ("static", a.static, ["--facts=static"])):
        c = os.path.join(d, tag + ".c")
        r = subprocess.run([proto, "--emit-c"] + fl + [cm, "-o", c], capture_output=True, text=True, timeout=300)
        if r.returncode != 0 or not os.path.exists(c):
            return name, None
        g = subprocess.run(["gcc", "-O2", "-Wall", "-Wextra", "-c", "-o", "/dev/null", c], capture_output=True, text=True, timeout=600)
        got[tag] = {"rc": g.returncode, "warn": sorted(set(WARN.findall(g.stderr))), "n": len(WARN.findall(g.stderr)),
                    "errors": len(re.findall(r"error:", g.stderr))}
    subprocess.run(["rm", "-rf", d])
    return name, got


def corpus(a):
    os.makedirs(SCR, exist_ok=True)
    progs = programs()
    with ThreadPoolExecutor(a.jobs) as ex:
        rows = list(ex.map(lambda p: corpus_one(a, p), progs))
    built = {n: g for n, g in rows if g is not None}
    new = {n: sorted(set(g["static"]["warn"]) - set(g["base"]["warn"])) for n, g in built.items()}
    new = {n: w for n, w in new.items() if w}
    worse = {n: (g["base"]["rc"], g["static"]["rc"]) for n, g in built.items() if g["static"]["rc"] != g["base"]["rc"]}
    res = {"programs": len(progs), "built_both": len(built), "no_emit": len(progs) - len(built),
           "total_warnings_base": sum(g["base"]["n"] for g in built.values()), "total_warnings_static": sum(g["static"]["n"] for g in built.values()),
           "new_diagnostic_pairs": sum(len(w) for w in new.values()), "programs_with_new": new, "rc_changed": worse}
    print(json.dumps({k: v for k, v in res.items() if k not in ("programs_with_new",)}), flush=True)
    return res


def gcc100k(a):
    os.makedirs(SCR, exist_ok=True)
    big = os.path.join(SCR, "p100k.cm")
    open(big, "w").write(sh([sys.executable, os.path.join(REPO, "prototype", "tools", "gen.py"), "--lines", "100000", "--c-subset"]).stdout)
    out = {}
    for tag, proto, fl in (("base", a.base, []), ("static", a.static, ["--facts=static"])):
        c = os.path.join(SCR, "p100k_%s.c" % tag); o = c[:-2] + ".o"
        emit(proto, fl, big, c)
        p = subprocess.Popen(["gcc", "-O2", "-c", "-o", o, c], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        _, st, ru = os.wait4(p.pid, 0)
        if st != 0:
            sys.exit("gcc failed on " + c)
        sz = sh(["size", o]).stdout.split("\n")[1].split()
        out[tag] = {"gcc_user_s": round(ru.ru_utime, 1), "text": int(sz[0]), "loadavg": os.getloadavg()[0]}
        os.remove(o); os.remove(c)
        print(tag, out[tag], flush=True)
    out["text_change_pct"] = round((out["static"]["text"] - out["base"]["text"]) * 100.0 / out["base"]["text"], 2)
    out["gcc_time_change_pct"] = round((out["static"]["gcc_user_s"] - out["base"]["gcc_user_s"]) * 100.0 / out["base"]["gcc_user_s"], 2)
    return out


ap = argparse.ArgumentParser()
ap.add_argument("mode", choices=["kernels", "corpus", "gcc100k"])
ap.add_argument("--base", required=True); ap.add_argument("--static", required=True)
ap.add_argument("--runs", type=int, default=7); ap.add_argument("--jobs", type=int, default=2); ap.add_argument("--out", required=True)
a = ap.parse_args()
os.makedirs(SCR, exist_ok=True); os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
res = {"kernels": kernels, "corpus": corpus, "gcc100k": gcc100k}[a.mode](a)
res["_provenance"] = {"base": a.base, "static": a.static, "gcc": sh(["gcc", "--version"]).stdout.splitlines()[0],
                      "flags": "gcc -O2 (kernels, gcc100k), gcc -O2 -Wall -Wextra -c (corpus)", "host": os.uname().nodename,
                      "commit": sh(["git", "-C", REPO, "rev-parse", "--short", "HEAD"]).stdout.strip()}
json.dump(res, open(a.out, "w"), indent=1)
print("DONE", a.out, flush=True)
