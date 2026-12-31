#!/usr/bin/env python3
"""Lane 209 S6 (B-522): K3 PGO-trained against its flags-only control at today's default flags (stdlib only).

  pgo_control_209.py PROTO OUT.json [--repeats 3]

K3 (bench/kernels/k3/kernel.cm) at the small scale of run_kernels.py, emitted once by PROTO, is built three ways:
  O2       tools/default_cflags.txt (-O2), the reference;
  control  -O2 plus every optimisation flag gcc enables with -fprofile-use except the four that read the profile
           (-fbranch-probabilities, -fprofile-values, -fvpt, -fprofile-reorder-functions): the union of the installed
           gcc's manual list and the `gcc -Q --help=optimizers` difference with and without -fprofile-use (CONTROL below);
  trained  -O2 -fprofile-generate, one training run of the same program, then -O2 -fprofile-use (a missing profile is
           an error).
Each build runs under callgrind `--repeats` times (Ir, the `Collected` line); the function list of one run of each build
(callgrind_annotate, self cost and calls) names what the profile changed. The script also checks that the control's
`-Q --help=optimizers` state equals the trained build's except the profile-reading flags, records .text sizes and
the chk lines (identical in all builds), and writes everything with provenance (DECISIONS 73.1) to OUT.json."""
import datetime, hashlib, json, os, re, shutil, subprocess, sys
HERE = os.path.dirname(os.path.abspath(__file__)); REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools")); sys.path.insert(0, os.path.join(HERE, "kernels"))
import cflags, run_kernels as rk
W = os.path.join(REPO, "scratch", "l209", "pgo")
# gcc 16.2.1 manual, -fprofile-use: the flags it enables (the four profile readers are left out, see the docstring)
MANUAL = ["-funroll-loops", "-fpeel-loops", "-ftracer", "-finline-functions", "-fipa-cp", "-fipa-cp-clone", "-fipa-bit-cp",
          "-fpredictive-commoning", "-fsplit-loops", "-funswitch-loops", "-fgcse-after-reload", "-ftree-loop-vectorize",
          "-ftree-slp-vectorize", "-fvect-cost-model=dynamic", "-ftree-loop-distribute-patterns"]
PROFILE_READERS = ["-fbranch-probabilities", "-fprofile-values", "-fvpt", "-fprofile-reorder-functions"]
# `gcc -Q --help=optimizers -O2` against the same with -fprofile-use (gcc 16.2.1): set besides the manual's list, and the
# two speculative transformations that -fprofile-use turns off
QDIFF = ["-floop-interchange", "-floop-unroll-and-jam", "-ftree-loop-distribution", "-funroll-completely-grow-size",
         "-fversion-loops-for-strides", "-fno-devirtualize-speculatively", "-fno-speculatively-call-stored-functions"]
# Naming -funroll-loops (already enabled at -O2 by this gcc, `-Q`) also turns on -fweb and -frename-registers, which the
# trained build does not have: the control turns them off again, so its optimiser state equals the trained build's
# except the profile readers (checked below). CONTROL_DOC is the documented list as it is (a second, reported variant).
CONTROL = MANUAL + QDIFF + ["-fno-web", "-fno-rename-registers"]
CONTROL_DOC = MANUAL + QDIFF


def sh(cmd, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(cmd), (r.stderr or r.stdout)[-1500:]))
    return r


def q_state(extra):
    out = {}
    for line in sh(["gcc", "-Q", "--help=optimizers"] + cflags.split() + extra).stdout.splitlines():
        f = line.split()
        if len(f) >= 2 and f[0].startswith("-f"):
            out[f[0]] = f[-1]
    return out


def env():
    e = dict(os.environ, CAIMAN_TRACE="off", LC_ALL="C")
    for k in ("CAIMAN_STATS", "CAIMAN_STATS_JSON"):
        e.pop(k, None)
    return e


def ir(binary):
    r = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=/dev/null", binary], capture_output=True, text=True, env=env())
    m = re.search(r"Collected : (\d+)", r.stderr)
    if r.returncode != 0 or not m:
        sys.exit("callgrind failed for %s: %s" % (binary, r.stderr[-500:]))
    return int(m.group(1))


def functions(binary, tag):
    """Self Ir and calls per function of one callgrind run."""
    out = os.path.join(W, "cg_%s.out" % tag)
    r = subprocess.run(["valgrind", "--tool=callgrind", "--callgrind-out-file=" + out, binary], capture_output=True, text=True, env=env())
    if r.returncode != 0:
        sys.exit("callgrind failed: " + r.stderr[-400:])
    ann = sh(["callgrind_annotate", "--inclusive=no", "--threshold=100", out]).stdout
    rows = {}
    for line in ann.splitlines():
        m = re.match(r"\s*([\d,]+)\s+\([^)]*\)\s+(?:\S+:)?(\S+)", line)
        if m and "PROGRAM" not in line:
            rows[m.group(2).split("'")[0]] = rows.get(m.group(2).split("'")[0], 0) + int(m.group(1).replace(",", ""))
    calls, names, callee = {}, {}, None  # callgrind compresses names: `cfn=(id) name` once, `cfn=(id)` after
    for line in open(out):
        if line.startswith(("fn=", "cfn=")):
            m = re.match(r"c?fn=\((\d+)\)\s*(.*)", line.strip())
            if m and m.group(2):
                names[m.group(1)] = m.group(2)
            if line.startswith("cfn=") and m:
                callee = names.get(m.group(1), m.group(1)).split(".")[0].split("'")[0]
        elif line.startswith("calls=") and callee:
            calls[callee] = calls.get(callee, 0) + int(line[6:].split()[0])
            callee = None
    calls = {fn: calls.get(fn, 0) for fn in ("rt_chan_recv", "rt_chan_send", "rt_dispatch", "rt_run_task", "rt_enqueue")}
    return {k: v for k, v in sorted(rows.items(), key=lambda kv: -kv[1])[:25]}, calls


def text_size(b):
    return int(sh(["size", b]).stdout.splitlines()[1].split()[0])


def chk(b):
    return [l for l in subprocess.run([b], capture_output=True, text=True, env=env()).stdout.splitlines() if l.startswith("chk ")]


def main(a):
    proto, out = a[0], a[1]
    repeats = int(a[a.index("--repeats") + 1]) if "--repeats" in a else 3
    shutil.rmtree(W, ignore_errors=True); os.makedirs(W)
    cm = rk.make_caiman_copy(os.path.join(HERE, "kernels", "k3", "kernel.cm"), rk.SCALES["small"]["k3"], W, "K3.cm")
    c = os.path.join(W, "K3.c"); sh([proto, "--emit-c", cm, "-o", c])
    base = cflags.split()
    # the control's optimiser state equals the trained build's except the profile readers
    qc, qt = q_state(CONTROL), q_state(["-fprofile-use"])
    differ = sorted(k for k in set(qc) | set(qt) if qc.get(k) != qt.get(k))
    bins = {}
    bins["O2"] = os.path.join(W, "K3_O2"); sh(["gcc"] + base + ["-o", bins["O2"], c, "-lm"])
    bins["control"] = os.path.join(W, "K3_control"); sh(["gcc"] + base + CONTROL + ["-o", bins["control"], c, "-lm"])
    bins["control_doc"] = os.path.join(W, "K3_control_doc"); sh(["gcc"] + base + CONTROL_DOC + ["-o", bins["control_doc"], c, "-lm"])
    prof = os.path.join(W, "profile"); obj = os.path.join(W, "K3.o")  # one object path: the .gcda name follows it
    gen = os.path.join(W, "K3_gen")
    sh(["gcc"] + base + ["-fprofile-generate=" + prof, "-c", "-o", obj, c]); sh(["gcc", "-fprofile-generate=" + prof, "-o", gen, obj, "-lm"])
    train = subprocess.run([gen], capture_output=True, text=True, env=env())
    if train.returncode != 0:
        sys.exit("training run failed: " + train.stderr[-400:])
    bins["trained"] = os.path.join(W, "K3_trained")
    sh(["gcc"] + base + ["-fprofile-use=" + prof, "-Werror=missing-profile", "-c", "-o", obj, c]); sh(["gcc", "-o", bins["trained"], obj, "-lm"])
    res = {}
    for tag, b in bins.items():
        irs = [ir(b) for _ in range(repeats)]
        fns, calls = functions(b, tag)
        res[tag] = {"ir": irs, "text": text_size(b), "chk": chk(b), "functions": fns, "calls": calls}
        print(tag, irs, "text", res[tag]["text"], "calls", calls, flush=True)
    ctl, trn = min(res["control"]["ir"]), min(res["trained"]["ir"])
    summary = {"trained_vs_control_pct": round(100.0 * (trn - ctl) / ctl, 2), "control_vs_O2_pct": round(100.0 * (ctl - min(res["O2"]["ir"])) / min(res["O2"]["ir"]), 2),
               "trained_vs_O2_pct": round(100.0 * (trn - min(res["O2"]["ir"])) / min(res["O2"]["ir"]), 2),
               "trained_vs_control_doc_pct": round(100.0 * (trn - min(res["control_doc"]["ir"])) / min(res["control_doc"]["ir"]), 2),
               "chk_identical": res["O2"]["chk"] == res["control"]["chk"] == res["control_doc"]["chk"] == res["trained"]["chk"],
               "q_state_differs_only_in_profile_readers": set(differ) <= set(PROFILE_READERS), "q_state_differ": differ}  # -Q does not list -fprofile-values
    print(json.dumps(summary), flush=True)
    g = lambda *x: subprocess.run(["git", "-C", REPO] + list(x), capture_output=True, text=True).stdout.strip()
    prov = {"lane_commit": g("rev-parse", "--short", "HEAD"), "proto": proto, "proto_sha256": hashlib.sha256(open(proto, "rb").read()).hexdigest()[:12],
            "c_sha256": hashlib.sha256(open(c, "rb").read()).hexdigest()[:12], "gcc": sh(["gcc", "-dumpfullversion"]).stdout.strip(),
            "valgrind": sh(["valgrind", "--version"]).stdout.strip(), "host": os.uname().nodename + " " + subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip(),
            "loadavg": os.getloadavg(), "date": datetime.datetime.now().isoformat(timespec="minutes"), "scale": "small (K3 %d round trips)" % rk.SCALES["small"]["k3"],
            "flags": {"O2": " ".join(base), "control": " ".join(base + CONTROL), "control_doc": " ".join(base + CONTROL_DOC), "trained": " ".join(base) + " -fprofile-generate, one training run, -fprofile-use"},
            "profile_readers_left_out": PROFILE_READERS, "label": "C via gcc -O2 (+ the control flags or the profile)"}
    json.dump({"provenance": prov, "summary": summary, "results": res}, open(out, "w"), indent=1)


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    main(sys.argv[1:])
