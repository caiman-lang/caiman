#!/usr/bin/env python3
"""Lane 062: the checks-off ceiling. Callgrind instruction counts for four builds of one compiler, standard library only.

  base = default output, ovf = --no-overflow-checks, bnd = --no-bounds-checks, both = --no-checks (unchecked profile: measurement
  only; CEILING_L062.md has the protocol and the pre-registered rule).

  l062_measure.py kernels|broker [--repeats 3] [--proto P] [--out scratch/l062/NAME.json]
  l062_measure.py report [--kernels J] [--broker J]       markdown tables on stdout

Kernels run at the "small" scale of run_kernels.py (as bench/l021_measure.py); the count is valgrind's `Collected` line. Each
variant's binary is also run natively and its stdout (the `chk` checksum lines) must equal the base's. The broker uses
bench/callgrind_run.py (Produce of 100 records and Fetch, n = 2000), with CAIMAN_ALLOW_UNCHECKED=1 and no --out, so nothing is
written as a baseline."""
import argparse, json, os, re, statistics, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # the one definition of the default C flags
SCR = os.path.join(REPO, "scratch", "l062")
SMALL = {"k1": 100_000, "k2": 10_000, "k3": 10_000, "k4": 65_536}
VARIANTS = {"base": [], "ovf": ["--no-overflow-checks"], "bnd": ["--no-bounds-checks"], "both": ["--no-checks"]}
RULE_KERNELS = ["K1", "K2", "K3", "K4a"]
ENV = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_ALLOW_UNCHECKED="1")


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-800:]))
    return r


def ir(binpath, args):
    r = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=/dev/null", binpath] + args, capture_output=True, text=True, env=ENV)
    m = re.search(r"Collected : (\d+)", r.stderr)
    if not m:
        sys.exit("no Collected line for %s: %s" % (binpath, r.stderr[-500:]))
    return int(m.group(1))


def kernels(a):
    os.makedirs(os.path.join(SCR, "k"), exist_ok=True)
    k4in = os.path.join(SCR, "k4_input.bin")
    sys.path.insert(0, os.path.join(HERE, "kernels"))
    import run_kernels as rk
    rk.generate_k4_input(k4in, SMALL["k4"])
    progs = {"K1": ("k1/kernel.cm", "k1", []), "K2": ("k2/kernel.cm", "k2", []), "K3": ("k3/kernel.cm", "k3", []),
             "K4a": ("k4/kernel_a.cm", "k4", [k4in]), "K4b": ("k4/kernel_b.cm", "k4", [k4in]), "K4c": ("k4/kernel_c.cm", "k4", [k4in])}
    out, same = {}, {}
    for name, (rel, key, args) in progs.items():
        cm = rk.make_caiman_copy(os.path.join(HERE, "kernels", rel), SMALL[key], os.path.join(SCR, "k"), name + ".cm")
        ref = None
        for v, flags in VARIANTS.items():
            c = os.path.join(SCR, "k", "%s_%s.c" % (name, v)); b = c[:-2]
            sh([a.proto, "--emit-c"] + flags + [cm, "-o", c])
            sh(["gcc"] + cflags.split() + ["-o", b, c, "-lm"])
            run = subprocess.run([b] + args, capture_output=True, text=True, env=ENV)
            ref = run.stdout if ref is None else ref
            same["%s/%s" % (name, v)] = (run.returncode == 0 and run.stdout == ref)
            out["%s/%s" % (name, v)] = [ir(b, args) for _ in range(a.repeats)]
            print(name, v, out["%s/%s" % (name, v)], "output-equal" if same["%s/%s" % (name, v)] else "OUTPUT DIFFERS", flush=True)
    out["_output_equal"] = same
    out["_provenance"] = provenance(a)
    return out


def broker(a):
    out = {}
    cm = os.path.join(REPO, "broker", "broker.cm")
    for v, flags in VARIANTS.items():
        c = os.path.join(SCR, "broker_%s.c" % v)
        sh([a.proto, "--emit-c"] + flags + [cm, "-o", c])
        for mode in ("produce", "fetch"):
            runs = []
            for _ in range(a.repeats):
                for attempt in range(3):  # a start-up port race or a slow READY under load is retried, not counted
                    r = subprocess.run([sys.executable, os.path.join(HERE, "callgrind_run.py"), "--c", c, "--cm", cm, "--mode", mode, "--n", "2000"],
                                       capture_output=True, text=True, timeout=3000, env=ENV)
                    if r.returncode == 0:
                        break
                else:
                    sys.exit("callgrind_run failed 3 times: " + r.stderr[-400:])
                runs.append(json.loads(r.stdout.strip().splitlines()[-1]))
            out["%s/%s" % (mode, v)] = runs
            print(mode, v, [x["total"] for x in runs], flush=True)
    out["_provenance"] = provenance(a)
    return out


def provenance(a):
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    return {"commit": g("rev-parse", "--short", "HEAD"), "dirty": bool(g("status", "--porcelain", "prototype", "runtime")),
            "gcc": sh(["gcc", "--version"]).stdout.splitlines()[0], "cflags": cflags.split(), "repeats": a.repeats,
            "valgrind": sh(["valgrind", "--version"]).stdout.strip(), "scale": SMALL, "host": os.uname().nodename + " (shared, loaded; instruction counts only)"}


def pct(x, y):
    return 100.0 * (x - y) / y


def spread(xs):
    return 100.0 * (max(xs) - min(xs)) / statistics.median(xs)


def report(a):
    k = json.load(open(a.kernels)); prov = k["_provenance"]
    print("Provenance: commit %s%s, %s, flags `%s`, %s, %d repeats, %s.\n" % (prov["commit"], " + uncommitted prototype changes" if prov["dirty"] else "", prov["gcc"], " ".join(prov["cflags"]), prov["valgrind"], prov["repeats"], prov["host"]))
    print("| Kernel (small scale) | base Ir | no overflow | no bounds | both off | ovf delta | bnd delta | both delta | spread (max over cells) | output equal |\n|---|---|---|---|---|---|---|---|---|---|")
    both = {}
    for n in ["K1", "K2", "K3", "K4a", "K4b", "K4c"]:
        m = {v: statistics.median(k["%s/%s" % (n, v)]) for v in VARIANTS}
        sp = max(spread(k["%s/%s" % (n, v)]) for v in VARIANTS)
        eq = all(k["_output_equal"]["%s/%s" % (n, v)] for v in VARIANTS)
        both[n] = pct(m["both"], m["base"])
        print("| %s | %d | %d | %d | %d | %+.2f%% | %+.2f%% | %+.2f%% | %.2f%% | %s |" % (n, m["base"], m["ovf"], m["bnd"], m["both"], pct(m["ovf"], m["base"]), pct(m["bnd"], m["base"]), both[n], sp, "yes" if eq else "NO"))
    mean = statistics.mean(-both[n] for n in RULE_KERNELS)
    print("\nCombined ceiling (rule input) = mean of the both-off reduction over %s = **%.2f percent** (largest single kernel %.2f)." % (", ".join(RULE_KERNELS), mean, max(-both[n] for n in RULE_KERNELS)))
    print("Verdict by the pre-registered rule: " + ("under 3 percent: check elimination is dropped" if mean < 3 else "3 to 10 percent: only range-fact elimination for loops with a statically known bound" if mean <= 10 else "above 10 percent: the MIR pass goes in the plan, target %.1f percent" % mean))
    if a.broker:
        b = json.load(open(a.broker))
        print("\n| Broker per request (n = 2000) | base | no overflow | no bounds | both off | ovf delta | bnd delta | both delta | spread (max) |\n|---|---|---|---|---|---|---|---|---|")
        for mode in ("produce", "fetch"):
            m = {v: statistics.median(r["total"] for r in b["%s/%s" % (mode, v)]) for v in VARIANTS}
            sp = max(spread([r["total"] for r in b["%s/%s" % (mode, v)]]) for v in VARIANTS)
            print("| %s | %.0f | %.0f | %.0f | %.0f | %+.2f%% | %+.2f%% | %+.2f%% | %.2f%% |" % (mode, m["base"], m["ovf"], m["bnd"], m["both"], pct(m["ovf"], m["base"]), pct(m["bnd"], m["base"]), pct(m["both"], m["base"]), sp))


ap = argparse.ArgumentParser()
ap.add_argument("what", choices=["kernels", "broker", "report"]); ap.add_argument("--repeats", type=int, default=3)
ap.add_argument("--proto", default=os.path.join(REPO, "prototype", "target", "release", "caiman-proto"))
ap.add_argument("--out"); ap.add_argument("--kernels", default=os.path.join(SCR, "kernels.json")); ap.add_argument("--broker")
a = ap.parse_args()
if a.what == "report":
    report(a)
else:
    os.makedirs(SCR, exist_ok=True)
    json.dump(kernels(a) if a.what == "kernels" else broker(a), open(a.out or os.path.join(SCR, a.what + ".json"), "w"), indent=1)
