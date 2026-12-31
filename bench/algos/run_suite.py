#!/usr/bin/env python3
"""Tier A algorithm suite (lane 064): nine programs as Caiman (--emit-c, gcc with tools/cflags.py) and C (gcc -O2), Rust, Go twins.
Primary measure: instructions:u from `perf stat` on a loaded laptop. Runs are paired and interleaved: round r runs every variant of
a program once; the ratio Caiman / Rust is taken inside a round, then summarised over rounds (min, median, max).
Usage: python3 bench/algos/run_suite.py [--rounds 7] [--tier A|B|C|D] [--only fib,tak] [--small] [--callgrind] [--suffix _l206]
  --small      smoke sizes: checks the checksums only, writes nothing to results
  --callgrind  callgrind top functions per program at smoke size (gives readable ranking, not counts of the full run)
  --suffix     appended to the results file name (lane 206: results_tierA_l206.txt keeps the lane 064 file as it is)
Builds go under scratch/algos (git-ignored). Writes bench/algos/results_tierA.txt (full runs only). Stdlib only.
Lane 206: a table name may build from another source (SRC_OF: dispatch variants share the dispatch twins, fanin1..fanin8 are one
fanin source with K senders); MSGS rows also print instructions:u per message."""
import argparse, datetime, os, re, statistics, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
PROTO = os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags
SRC = os.path.join(HERE, "tierA")
TIER = "A"
OUT = os.path.join(REPO, "scratch", "algos")
# name: (statics full, args full, statics small, args small, expected checksum small, expected full or None)
P = {
    "fib":      ({"N": 32}, ["32"], {"N": 22}, ["22"], 17711, 2178309),
    "tak":      ({"X": 18, "Y": 12}, ["18", "12"], {"X": 14, "Y": 10}, ["14", "10"], None, 18),
    "ack":      ({"N": 9}, ["9"], {"N": 5}, ["5"], None, 4093),
    "collatz":  ({"N": 300000}, ["300000"], {"N": 10000}, ["10000"], None, 4420230631),
    "nqueens":  ({"N": 13}, ["13"], {"N": 8}, ["8"], 92, 73712),
    "sieve":    ({"N": 5000000}, ["5000000"], {"N": 100000}, ["100000"], 9592, 348513),
    "towers":   ({"N": 25}, ["25"], {"N": 12}, ["12"], None, None),
    "permute":  ({"N": 10}, ["10"], {"N": 6}, ["6"], None, None),
    "fannkuch": ({"N": 10}, ["10"], {"N": 7}, ["7"], 22816, 7319638),
}
PB = {
    "mandelbrot": ({"N": 800}, ["800"], {"N": 100}, ["100"], None, 254099),
    "matmul":     ({"N": 120}, ["120"], {"N": 30}, ["30"], None, 6220146076),
    "knucleotide": ({"N": 2000000}, ["2000000"], {"N": 50000}, ["50000"], None, 1329199194112),
    "quicksort":  ({"N": 200000}, ["200000"], {"N": 5000}, ["5000"], None, 13976861210660667),
    # lane 206 (docs/design/ALGO_SUITE_SPECS.md, "Lane 206 additions")
    "bintrees":   ({"N": 14}, ["14"], {"N": 6}, ["6"], 4016, 3123888),
    "mergesort":  ({"N": 500000}, ["500000"], {"N": 5000}, ["5000"], 8770359652810, 87324988273586145),
    "heap":       ({"N": 500000}, ["500000"], {"N": 5000}, ["5000"], 8770359652810, 87324988273586145),
    "levenshtein": ({"L": 2000, "P": 5}, ["2000", "5"], {"L": 100, "P": 3}, ["100", "3"], 165, 5215),
    "bfs":        ({"V": 20000, "D": 8, "R": 20}, ["20000", "8", "20"], {"V": 500, "D": 4, "R": 2}, ["500", "4", "2"], 43930000144554, 19816980052592513),
}
PC = {"dispatch": ({"N": 10000000}, ["10000000", "0"], {"N": 100000}, ["100000", "0"], None, 406450),
      # lane 206: sealed dyn and registry variants (twins: dispatch.rs/.go modes 1 and 2), AWFY List and Bounce
      "dispatch_dyn": ({"N": 10000000}, ["10000000", "1"], {"N": 100000}, ["100000", "1"], None, 406450),
      "dispatch_reg": ({"N": 10000000}, ["10000000", "2"], {"N": 100000}, ["100000", "2"], None, 406450),
      "list":       ({"R": 1000}, ["1000"], {"R": 10}, ["10"], 100, 10000),
      "bounce":     ({"R": 2000}, ["2000"], {"R": 10}, ["10"], 13310, 2662000)}
PD = {
    "pingpong":   ({"N": 1000000}, ["1000000"], {"N": 1000}, ["1000"], None, 500000500000),
    "threadring": ({"N": 1000000}, ["1000000"], {"N": 1000}, ["1000"], 1000 % 503 + 1, 37),
    # lane 206 (A3): closed-loop fan-in, k senders into one channel, n = 250,000 messages each
    "fanin1": ({"K": 1, "N": 250000}, ["1", "250000"], {"K": 1, "N": 1000}, ["1", "1000"], 500500, 31250125000),
    "fanin2": ({"K": 2, "N": 250000}, ["2", "250000"], {"K": 2, "N": 1000}, ["2", "1000"], 2001000, 125000250000),
    "fanin4": ({"K": 4, "N": 250000}, ["4", "250000"], {"K": 4, "N": 1000}, ["4", "1000"], 8002000, 500000500000),
    "fanin8": ({"K": 8, "N": 250000}, ["8", "250000"], {"K": 8, "N": 1000}, ["8", "1000"], 32004000, 2000001000000),
}
# table name -> (Caiman source, twin source) where they differ from the name (lane 206)
SRC_OF = {"dispatch_dyn": ("dispatch_dyn", "dispatch"), "dispatch_reg": ("dispatch_reg", "dispatch"),
          "fanin1": ("fanin", "fanin"), "fanin2": ("fanin", "fanin"), "fanin4": ("fanin", "fanin"), "fanin8": ("fanin", "fanin")}
# table name -> messages per run (fanin: k senders x n messages each), for the per-message figure (lane 206, A3)
MSGS = {"fanin1": 250000, "fanin2": 500000, "fanin4": 1000000, "fanin8": 2000000}
TIER_D_LABEL = "green scheduler against OS threads, user instructions only, not a speed claim"
CHK = re.compile(r"chk 1 (\d{20})")

# Lane 209 (B-476): the fixed note every Caiman-against-Rust table carries.
RUST_TWIN_NOTE = "Rust twin handicap: the Rust twins build at opt-level=3, which fully unrolls constant 0..8 loops; the Caiman C build does not (DECISIONS 103.22 (1)); the twins are unchanged."

def sh(cmd, env=None, check=True):
    r = subprocess.run(cmd, capture_output=True, text=True, env=env)
    if check and r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-2000:]))
    return r

def perf(cmd):
    env = dict(os.environ, LC_ALL="C", CAIMAN_TRACE="off")
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u,task-clock"] + cmd, capture_output=True, text=True, env=env)
    ins = None
    for l in r.stderr.splitlines():
        f = l.split(",")
        if len(f) > 3 and "instructions" in f[2]: ins = int(f[0])
    m = CHK.findall(r.stdout)
    return ins, (int(m[0]) if m else None), r.returncode

def to_helper(text):
    """Variant: the body of main moves into `fn run(): Int` (a plain function); main only calls emit(1, run())."""
    i = text.index("pub fn main() {")
    body = text[i + len("pub fn main() {"):]
    j = body.index("emit(1, ")
    k = body.index(");\n}", j)
    expr = body[j + len("emit(1, "):k]
    rest = body[k + len(");\n}"):]
    new = "fn run(): Int {" + body[:j] + expr + "\n}\n\npub fn main() {\n    emit(1, run());\n}" + rest
    return text[:i] + new

def build(name, statics, tag, helper=False, base=None):
    d = os.path.join(OUT, tag); os.makedirs(d, exist_ok=True)
    src, twin = SRC_OF.get(name, (name, name))
    text = open(os.path.join(SRC, src + ".cm")).read()
    for k, v in statics.items():
        text = re.sub(r"^static %s: Int = \d+;" % k, "static %s: Int = %d;" % (k, v), text, flags=re.M)
    if helper: text = to_helper(text)
    cm = os.path.join(d, name + ".cm"); open(cm, "w").write(text)
    cfile = os.path.join(d, name + "_cm.c")
    sh([PROTO, "--emit-c", cm, "-o", cfile])
    bexe = None
    if base:
        bc = os.path.join(d, name + "_base.c"); bexe = os.path.join(d, name + "_base")
        sh([base, "--emit-c", cm, "-o", bc]); sh(["gcc"] + cflags.split() + ["-o", bexe, bc, "-lm"])
    exe = {"caiman": os.path.join(d, name + "_caiman"), "c": os.path.join(d, name + "_c"),
           "rust": os.path.join(d, name + "_rs"), "go": os.path.join(d, name + "_go")}
    sh(["gcc"] + cflags.split() + ["-o", exe["caiman"], cfile, "-lm"])
    if os.path.exists(os.path.join(SRC, twin + ".c")): sh(["gcc", "-O2", "-o", exe["c"], os.path.join(SRC, twin + ".c")])
    else: exe["c"] = None
    sh(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C", "target-cpu=x86-64", "-o", exe["rust"], os.path.join(SRC, twin + ".rs")])
    sh(["go", "build", "-o", exe["go"], os.path.join(SRC, twin + ".go")], env=dict(os.environ, GOFLAGS="-buildvcs=false"))
    exe["base"] = bexe
    return exe

def ver(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True)
    return (r.stdout or r.stderr).splitlines()[0].strip()

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rounds", type=int, default=7); ap.add_argument("--tier", default="A"); ap.add_argument("--base", help="baseline caiman-proto (e.g. before lane 063): adds a caiman-base variant"); ap.add_argument("--only"); ap.add_argument("--small", action="store_true"); ap.add_argument("--callgrind", action="store_true"); ap.add_argument("--helper", action="store_true", help="body of main moved into a plain function (variant)")
    ap.add_argument("--suffix", default="", help="appended to the results file name, e.g. _l206")
    a = ap.parse_args()
    global SRC, TIER, P
    TIER = a.tier
    if TIER == "B": SRC = os.path.join(HERE, "tierB"); P = PB
    if TIER == "C": SRC = os.path.join(HERE, "tierC"); P = PC
    if TIER == "D": SRC = os.path.join(HERE, "tierD"); P = PD
    os.makedirs(OUT, exist_ok=True)
    names = a.only.split(",") if a.only else list(P)
    small = a.small or a.callgrind
    tag = TIER + ("small" if small else "full") + ("_helper" if a.helper else "")
    rows, fail = [], 0
    for name in names:
        sf, af, ss, as_, exp_small, exp_full = P[name]
        statics, args = (ss, as_) if small else (sf, af)
        exe = build(name, statics, tag, a.helper, a.base)
        cmds = {"caiman": [exe["caiman"]], "rust": [exe["rust"]] + args, "go": [exe["go"]] + args}
        if exe["base"]: cmds["caiman-base"] = [exe["base"]]
        if exe["c"]: cmds["c"] = [exe["c"]] + args
        res = {v: [] for v in cmds}; chks = {}
        for r in range(1 if small else a.rounds):
            for v, c in cmds.items():
                ins, chk, rc = perf(c)
                res[v].append(ins); chks.setdefault(v, set()).add(chk)
                if rc != 0: print("%s %s rc=%d" % (name, v, rc))
        vals = set().union(*chks.values())
        exp = exp_small if small else exp_full
        ok = len(vals) == 1 and None not in vals and (exp is None or vals == {exp})
        if not ok: fail += 1
        print("%-12s chk %s %s" % (name, sorted(vals, key=str), "OK" if ok else "MISMATCH"), flush=True)
        if a.callgrind:
            cg = os.path.join(OUT, "cg_%s.out" % name)
            sh(["valgrind", "--tool=callgrind", "--callgrind-out-file=" + cg, exe["caiman"]], env=dict(os.environ, CAIMAN_TRACE="off"))
            top = sh(["callgrind_annotate", cg]).stdout.splitlines()
            print("\n".join(top[:0]))
            open(os.path.join(OUT, "cg_%s.txt" % name), "w").write("\n".join(top[:45]) + "\n")
        rows.append((name, res, ok))
    if small or fail:
        sys.exit(1 if fail else 0)
    branch = ver(["git", "-C", REPO, "rev-parse", "--abbrev-ref", "HEAD"])
    prov = ["Tier " + TIER + " suite%s (lane 064 runner). instructions:u from perf stat; %d paired interleaved rounds; ratio taken inside a round." % (" [VARIANT: body of main moved into a plain function]" if a.helper else "", a.rounds),
            "date %s; host %s; loadavg %s" % (datetime.date.today(), ver(["uname", "-srm"]), open("/proc/loadavg").read().split()[:3]),
            "compiler commit %s (branch %s); gcc %s with %s (tools/default_cflags.txt); rustc %s; %s" % (ver(["git", "-C", REPO, "rev-parse", "--short", "HEAD"]), branch, ver(["gcc", "--version"]), " ".join(cflags.split()), ver(["rustc", "--version"]), ver(["go", "version"])),
            "Caiman = %s; C twin = C via gcc -O2; Rust -C opt-level=3 -C target-cpu=x86-64; Go stock. Caiman run with CAIMAN_TRACE=off." % cflags.label(),
            RUST_TWIN_NOTE,
            "caiman spread = (max - min) / min of the Caiman instructions:u over the rounds, in percent."]
    if TIER == "D": prov.append("Tier D label: %s." % TIER_D_LABEL)
    prov += ["", "program      caiman_M   c_M     rust_M   go_M   | caiman/rust: min  median  max | caiman/c | caiman spread | bar %s" % ("3.0" if TIER == "B" else ("2.0" if TIER == "A" else "none"))]
    bar = 3.0 if TIER == "B" else 2.0
    for name, res, ok in rows:
        mn = {v: min(x) for v, x in res.items()}
        rr = [c / r for c, r in zip(res["caiman"], res["rust"])]
        rc = [c / r for c, r in zip(res["caiman"], res["c"])] if "c" in res else [0.0]
        spread = (max(res["caiman"]) - mn["caiman"]) * 100.0 / mn["caiman"]
        prov.append("%-12s %8.1f %7.1f %8.1f %7.1f | %.2f %.2f %.2f | %.2f | %.3f%% | %s" % (name, mn["caiman"] / 1e6, mn.get("c", 0) / 1e6, mn["rust"] / 1e6, mn["go"] / 1e6, min(rr), statistics.median(rr), max(rr), statistics.median(rc), spread, ("n/a (no pre-registered bar)" if TIER in "CD" else ("within" if statistics.median(rr) <= bar else "ABOVE"))))
        prov.append("             rounds, instructions:u: %s" % "; ".join("%s %s" % (v, " ".join(str(x) for x in xs)) for v, xs in res.items()))
        if name in MSGS:
            pm = {v: sorted(x / MSGS[name] for x in res[v]) for v in ("caiman", "rust", "go")}
            prov.append("             per message (%d messages), min/median/max: %s; %s" % (MSGS[name], "; ".join("%s %.1f/%.1f/%.1f" % (v, x[0], statistics.median(x), x[-1]) for v, x in pm.items()), TIER_D_LABEL))
        if "caiman-base" in res: prov.append("          baseline compiler %.1f M; this compiler / baseline = %.3f; baseline / rust = %.2f" % (min(res["caiman-base"]) / 1e6, min(res["caiman"]) / min(res["caiman-base"]), min(res["caiman-base"]) / min(res["rust"])))
    open(os.path.join(HERE, "results_tier%s%s%s%s.txt" % (TIER, "_helper" if a.helper else "", "_vs_base" if a.base else "", a.suffix)), "w").write("\n".join(prov) + "\n")
    print("\n".join(prov))

if __name__ == "__main__":
    main()
