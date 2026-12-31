#!/usr/bin/env python3
"""Lane 063 check C4: K1 to K4 instruction counts (perf stat instructions:u) with a baseline compiler and the new one.
Usage: python3 bench/kernels/compare_k1k4.py BASELINE_caiman-proto [--scale small|full]  -> bench/kernels/results_k1k4_l063.txt
Same sources, same gcc flags, same input; only the compiler binary differs."""
import os, subprocess, sys, importlib.util
HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("rk", os.path.join(HERE, "run_kernels.py"))
src = open(os.path.join(HERE, "run_kernels.py")).read().replace("\nmain()", "\n").replace('if __name__ == "__main__":\n    main()', "")
rk = {"__file__": os.path.join(HERE, "run_kernels.py"), "__name__": "rk"}; exec(compile(src, "rk", "exec"), rk)
base = sys.argv[1]; scale = sys.argv[sys.argv.index("--scale") + 1] if "--scale" in sys.argv else "small"
sizes = rk["SCALES"][scale]; os.makedirs(rk["BUILD"], exist_ok=True)
k4in = os.path.join(rk["SCRATCH"], "k4_input_%d.bin" % sizes["k4"]); rk["generate_k4_input"](k4in, sizes["k4"])
progs = {"K1": ("k1/kernel.cm", []), "K2": ("k2/kernel.cm", []), "K3": ("k3/kernel.cm", []),
         "K4a": ("k4/kernel_a.cm", [k4in]), "K4b": ("k4/kernel_b.cm", [k4in]), "K4c": ("k4/kernel_c.cm", [k4in])}
n = {"K1": sizes["k1"], "K2": sizes["k2"], "K3": sizes["k3"]}
def ins(cmd):
    r = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u"] + cmd, capture_output=True, text=True, env=dict(os.environ, LC_ALL="C", CAIMAN_TRACE="off"))
    for l in r.stderr.splitlines():
        if "instructions" in l: return int(l.split(",")[0])
out = ["K1 to K4 instructions:u, scale %s, min of 3, baseline compiler vs lane 063 compiler (same gcc flags, same input)" % scale, rk["RUST_TWIN_NOTE"], "kernel  baseline       new            delta%"]
for k, (rel, args) in progs.items():
    src_cm = rk["make_caiman_copy"](os.path.join(HERE, rel), n.get(k, 0), rk["BUILD"], "l063_" + k + ".cm") if k in n else os.path.join(HERE, rel)
    res = {}
    for tag, proto in (("base", base), ("new", rk["PROTO"])):
        c = os.path.join(rk["BUILD"], "l063_%s_%s.c" % (k, tag)); b = c[:-2]
        rk["run"]([proto, "--emit-c", src_cm, "-o", c]); rk["run"](["gcc"] + rk["cflags"].split() + ["-o", b, c, "-lm"])
        res[tag] = min(ins([b] + args) for _ in range(3))
    out.append("%-7s %-13s %-13s %+.3f" % (k, format(res["base"], ","), format(res["new"], ","), 100.0 * (res["new"] - res["base"]) / res["base"]))
open(os.path.join(HERE, "results_k1k4_l063.txt"), "w").write("\n".join(out) + "\n"); print("\n".join(out))
