#!/usr/bin/env python3
"""Lane 021: callgrind instruction counts for three compiler variants, standard library only.

  A = the compiler at the lane's base commit (old __int128 lowering, restrict on)   --base-proto
  B = this tree, new lowering, restrict on (default)
  C = this tree, new lowering, --no-restrict
Restrict effect = B against C. Lowering effect = A against B.

  l021_measure.py --base-proto P --kernels|--broker [--repeats 3] --out scratch/l021/<name>.json

Kernels run at the "small" scale of run_kernels.py (K1 100k rows, K2 10k records, K3 10k round trips, K4 65,536 records),
because callgrind is about 50 times slower than a native run. The count is the `Collected` line of valgrind.
The broker uses bench/callgrind_run.py (per-request self cost by function, Produce 100 records and Fetch)."""
import argparse, json, os, re, subprocess, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
NEW = os.path.join(REPO, "prototype", "target", "release", "caiman-proto")
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # lane 033: the one definition of the default C flags
SCR = os.path.join(REPO, "scratch", "l021")
SMALL = {"k1": 100_000, "k2": 10_000, "k3": 10_000, "k4": 65_536}

def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), r.stderr[-800:]))
    return r

def variants(base):
    return {"A": (base, []), "B": (NEW, []), "C": (NEW, ["--no-restrict"])}

def emit(proto, flags, cm, out_c):
    sh([proto, "--emit-c"] + flags + [cm, "-o", out_c])

def ir(binpath, args):
    r = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=/dev/null", binpath] + args,
                       capture_output=True, text=True, env=dict(os.environ, CAIMAN_TRACE="off"))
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
    out = {}
    for name, (rel, key, args) in progs.items():
        cm = rk.make_caiman_copy(os.path.join(HERE, "kernels", rel), SMALL[key], os.path.join(SCR, "k"), name + ".cm")
        for v, (proto, flags) in variants(a.base_proto).items():
            c = os.path.join(SCR, "k", "%s_%s.c" % (name, v)); b = c[:-2]
            emit(proto, flags, cm, c)
            sh(["gcc"] + cflags.split() + ["-o", b, c, "-lm"])
            out["%s/%s" % (name, v)] = [ir(b, args) for _ in range(a.repeats)]
            print(name, v, out["%s/%s" % (name, v)], flush=True)
    return out

def broker(a):
    out = {}
    cm = os.path.join(REPO, "broker", "broker.cm")
    for v, (proto, flags) in variants(a.base_proto).items():
        if v not in a.variants:
            continue
        c = os.path.join(SCR, "broker_%s.c" % v)
        emit(proto, flags, cm, c)
        for mode in ("produce", "fetch"):
            runs = []
            for _ in range(a.repeats):
                for attempt in range(3):  # a start-up port race or a slow READY under load is retried, not counted
                    r = subprocess.run([sys.executable, os.path.join(HERE, "callgrind_run.py"), "--c", c, "--cm", cm, "--mode", mode, "--n", "2000"],
                                       capture_output=True, text=True, timeout=3000)
                    if r.returncode == 0:
                        break
                else:
                    sys.exit("callgrind_run failed 3 times: " + r.stderr[-400:])
                runs.append(json.loads(r.stdout.strip().splitlines()[-1]))
            out["%s/%s" % (mode, v)] = runs
            print(mode, v, [x["total"] for x in runs], flush=True)
    return out

ap = argparse.ArgumentParser()
ap.add_argument("--base-proto", required=True); ap.add_argument("--variants", default="ABC"); ap.add_argument("--repeats", type=int, default=3)
ap.add_argument("--kernels", action="store_true"); ap.add_argument("--broker", action="store_true"); ap.add_argument("--out", required=True)
a = ap.parse_args()
res = kernels(a) if a.kernels else broker(a)
json.dump(res, open(a.out, "w"), indent=1)
