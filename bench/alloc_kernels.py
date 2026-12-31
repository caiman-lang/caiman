#!/usr/bin/env python3
"""Lane 020: allocation reports of the kernels K1 to K4 (small scale) with the --alloc-profile build, python3 standard library only.

  bench/alloc_kernels.py [--scale small|full] [--out bench/alloc] [--proto PATH]

Each kernel is built with `caiman-proto --emit-c --alloc-profile`, `gcc -O2`, run once with CAIMAN_STATS=1 and
CAIMAN_ALLOC_REPORT, and its report is checked against the stats line (totals equal, site counts add up). The report gets
provenance (compiler commit, binary hash, flags, host). K4 reads a generated input under scratch/ (deleted afterwards).
Exit 1 if any report disagrees with its stats line."""
import argparse, hashlib, importlib.util, json, os, re, subprocess, sys, datetime

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "tools"))
import cflags  # lane 033: the one definition of the default C flags
spec = importlib.util.spec_from_file_location("run_kernels", os.path.join(HERE, "kernels/run_kernels.py"))
rk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rk)

KERNELS = [  # name, source, extra args
    ("k1", "k1/kernel.cm", []), ("k1_std", "k1/kernel_std.cm", []), ("k2", "k2/kernel.cm", []), ("k3", "k3/kernel.cm", []),
    ("k4_a", "k4/kernel_a.cm", ["INPUT", "verify"]), ("k4_b", "k4/kernel_b.cm", ["INPUT", "verify"]), ("k4_c", "k4/kernel_c.cm", ["INPUT"]),
]
KEYS = ["allocs", "frees", "live", "bytes_new", "peak_live_bytes", "bytes_copied", "bytes_zeroed"]


def git(*a):
    return subprocess.run(["git", "-C", REPO] + list(a), capture_output=True, text=True).stdout.strip()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scale", choices=["small", "full"], default="small")
    ap.add_argument("--out", default=os.path.join(REPO, "bench/alloc"))
    ap.add_argument("--label", default="L021", help="build label for tools/graph.py (tools/graph_builds.tsv)")
    ap.add_argument("--source-commit", default="", help="commit whose kernels are built (default: HEAD)")
    ap.add_argument("--proto", default=os.path.join(REPO, "prototype/target/debug/caiman-proto"))
    a = ap.parse_args()
    sc = rk.SCALES[a.scale]
    work = os.path.join(REPO, "scratch", "alloc_kernels")
    os.makedirs(work, exist_ok=True)
    os.makedirs(a.out, exist_ok=True)
    nrec = sc["k4"]
    k4_input = os.path.join(work, "k4_input_%d.bin" % nrec)
    rk.generate_k4_input(k4_input, nrec)
    bad = 0
    for name, src, extra in KERNELS:
        n = sc["k1"] if name.startswith("k1") else sc["k2"] if name == "k2" else sc["k3"]
        d = os.path.join(work, name)
        os.makedirs(d, exist_ok=True)
        text = open(os.path.join(HERE, "kernels", src)).read()
        text = re.sub(r"^static N: Int = \d+;", "static N: Int = %d;" % n, text, flags=re.M)
        # The same repository-relative path as in the tree (bench/kernels/<src>) under a `.git` marker, so the site ids
        # (package.function:kind:ordinal) equal those of `--emit-allocs` on the committed kernel.
        os.makedirs(os.path.join(d, ".git"), exist_ok=True)
        cm = os.path.join(d, "bench", "kernels", src)
        os.makedirs(os.path.dirname(cm), exist_ok=True)
        open(cm, "w").write(text)
        c = os.path.join(d, name + ".c")
        subprocess.run([a.proto, "--emit-c", "--alloc-profile", cm, "-o", c], check=True)
        exe = os.path.join(d, name)
        subprocess.run(["gcc"] + cflags.split() + ["-o", exe, c, "-lm"], check=True)
        rep = os.path.join(d, "alloc_report.json")
        args = [k4_input if x == "INPUT" else x for x in extra]
        env = dict(os.environ, CAIMAN_TRACE="off", CAIMAN_STATS="1", CAIMAN_ALLOC_REPORT=rep, CAIMAN_ALLOC_WORKLOAD=name,
                   CAIMAN_ALLOC_REQUESTS="1")
        r = subprocess.run([exe] + args, capture_output=True, text=True, env=env, timeout=1200, cwd=d)
        if r.returncode != 0:
            print(f"{name}: exit {r.returncode}: {r.stderr[-300:]}")
            bad += 1
            continue
        m = re.search(r"stats: .*", r.stderr)
        stats = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", m.group(0))}
        report = json.load(open(rep))
        report["provenance"].update({
            "compiler_commit": git("rev-parse", "--short", "HEAD"), "label": a.label, "source_commit": a.source_commit or git("rev-parse", "--short", "HEAD"), "binary_sha256": hashlib.sha256(open(exe, "rb").read()).hexdigest()[:12],
            "flags": "gcc %s (--alloc-profile)" % cflags.default_cflags(), "workload": f"{name} {a.scale}", "requests": 1,
            "host": os.uname().nodename + " " + (subprocess.run(["sh", "-c", "lscpu | sed -n 's/^Model name: *//p'"], capture_output=True, text=True).stdout.strip() or "?"),
            "date": datetime.date.today().isoformat()})
        mism = [(k, report["totals"][k], stats.get(k)) for k in KEYS if report["totals"][k] != stats.get(k)]
        s_allocs = sum(s["count"] for s in report["sites"].values())
        ok = not mism and s_allocs == report["totals"]["allocs"]
        bad += 0 if ok else 1
        json.dump(report, open(os.path.join(a.out, f"kernel_{name}_{a.scale}.json"), "w"), indent=1)
        print(json.dumps({"kernel": name, "allocs": report["totals"]["allocs"], "sum_sites": s_allocs, "live": report["totals"]["live"],
                          "bytes_zeroed": report["totals"]["bytes_zeroed"], "mismatch": mism, "ok": ok}))
    if os.path.exists(k4_input):
        os.remove(k4_input)
    sys.exit(1 if bad else 0)


main()
