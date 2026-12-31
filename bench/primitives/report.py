#!/usr/bin/env python3
"""results.json -> results.txt (and net columns for call cells)."""
import json, os
HERE = os.path.dirname(os.path.abspath(__file__))
d = json.load(open(os.path.join(HERE, "results.json")))
m, cells = d["meta"], d["cells"]
L = []
P = L.append
P("PRIMITIVE COST TABLE (bench/primitives/prim.c, run_all.py, report.py)")
P("CPU: %s; governor: %s; cpu%s cur_freq %s kHz at end of run (powersave, frequency not fixed: cycles are core cycles)" % (m["cpu_model"], m["governor"], m["pinned_cpu"], m["cur_freq_khz"]))
P("Kernel %s; load average at end %s; pinned with taskset to cpu %s" % (m["kernel"], " ".join(m["load"]), m["pinned_cpu"]))
P("Counters: %s. %d passes x %d repetitions per cell; each repetition runs K operations and divides by K." % (m["counters"], m["passes"], m["reps_per_pass"]))
P("Columns: cyc_min = minimum over all repetitions (the figure used by the model); worst = largest of the per-pass minima (run-to-run spread of the minimum);")
P("med = median of per-pass medians; p90 = 90th percentile (typical load noise); ins = instructions:u (min over repetitions; deterministic to under 1%).")
P("Syscall cells: cycles:u and ins count USER space only (the stub); kernel time is invisible (perf_event_open for kernel mode is refused, perf_event_paranoid=2).")
P("Syscall wall time ns = TSC around the single call (rdtsc pair overhead subtracted), min and median over repetitions; ns is a wall-clock figure on a loaded host, not a cycle count.")
P("Cold memcpy/memset: buffers rotated over a 32 MiB pool (larger than the 256 KiB L2 and the 12 MiB L3); hot: the same buffer every time (<= 100 KB stays in L2, 1 MB in L3).")
P("")
def row(c):
    return c
def fmt(c, per=None):
    s = "%10.1f %10.1f (w %9.1f) %10.1f %10.1f" % (c["cyc_min"], c["cyc_med"], c["cyc_min_worst_pass"], c["cyc_p90"], c["ins_min"])
    return s
def sel(g, name=None):
    return [c for c in cells if c["group"] == g and (name is None or c["name"] == name)]
P("== CRC-32C (per call; cycles per byte in the last columns) ==")
P("%-14s %8s %10s %10s %-12s %10s %10s  %8s %8s" % ("cell", "bytes", "cyc_min", "cyc_med", "(worst)", "cyc_p90", "ins_min", "cyc/B", "ins/B"))
for c in sel("crc"):
    P("%-14s %8d %s  %8.3f %8.3f  reps=%d K=%d" % (c["name"], c["size"], fmt(c), c["cyc_min"] / c["size"], c["ins_min"] / c["size"], c["reps"], c["K"]))
P("crc_hw3_bound: three independent crc32q chains, partial values not combined (a throughput bound for the three-way scheme, not a CRC).")
P("")
P("== memcpy / memset (per call) ==")
P("%-8s %-5s %8s %10s %10s %-12s %10s %10s  %8s" % ("op", "cache", "bytes", "cyc_min", "cyc_med", "(worst)", "cyc_p90", "ins_min", "B/cyc"))
for c in sel("mem"):
    P("%-8s %-5s %8d %s  %8.2f  reps=%d" % (c["name"], c["variant"], c["size"], fmt(c), c["size"] / c["cyc_min"], c["reps"]))
P("")
P("== malloc+free and calloc+free pairs, glibc defaults, steady-state loop (per pair; pool = runtime size-class pool from cgen.rs) ==")
P("%-20s %8s %10s %10s %-12s %10s %10s" % ("op", "bytes", "cyc_min", "cyc_med", "(worst)", "cyc_p90", "ins_min"))
for c in sel("alloc"):
    P("%-20s %8d %s  %s reps=%d" % (c["name"], c["size"], fmt(c), c["variant"], c["reps"]))
P("request_pattern_35: 35 blocks allocated together (2 x 11,000 B, 33 x 24..323 B; about 30 KB) then freed; cyc/ins are per whole pattern.")
P("")
P("== calls and dispatch (net of the empty loop; per call or step) ==")
base = [c for c in sel("call", "loop_empty")][0]
P("loop_empty baseline: cyc_min %.2f ins_min %.2f (subtracted below)" % (base["cyc_min"], base["ins_min"]))
P("%-24s %10s %10s %10s %10s" % ("cell", "net_cyc_min", "net_cyc_med", "net_ins_min", "raw_cyc_min"))
for c in sel("call"):
    if c["name"] == "loop_empty": continue
    P("%-24s %10.2f %10.2f %10.2f %10.2f" % (c["name"], c["cyc_min"] - base["cyc_min"], c["cyc_med"] - base["cyc_med"], c["ins_min"] - base["ins_min"], c["cyc_min"]))
P("sm_step_*: a noinline function with a switch over 8 states doing a few ALU operations, like rt_step_dispatch; _seq cycles through the states in order (predictable), _random_state picks the next state at random (mispredicts).")
P("")
P("== bounds-checked byte accessor loop vs unchecked, 10,240 bytes per pass ==")
P("%-18s %-10s %10s %10s %10s  %8s %8s" % ("loop", "variant", "cyc_min", "cyc_med", "ins_min", "cyc/B", "ins/B"))
for c in sel("bounds"):
    P("%-18s %-10s %10.1f %10.1f %10.1f  %8.3f %8.3f  worst %.1f" % (c["name"], c["variant"], c["cyc_min"], c["cyc_med"], c["ins_min"], c["cyc_min"] / c["size"], c["ins_min"] / c["size"], c["cyc_min_worst_pass"]))
P("hash = s*31+p[i] (latency-bound multiply chain hides the check); sum = s+p[i] (the unchecked sum is auto-vectorised at -O2, the checked one cannot be); loop bound is a run-time value so the check is not removed.")
P("")
P("== syscalls (wall ns per call, min and median; user-side cycles:u / instructions:u of the stub loop, which includes the untimed partner op where one is needed) ==")
ts = [c for c in sel("sys", "ts_overhead_empty")][0]
P("u_cyc/u_ins are net of the rdtsc-pair overhead (%.0f cycles, %.0f instructions per call, measured by ts_overhead_empty). * = the cell also runs an untimed partner syscall (write before read, drain after write), so its user counts include it." % (ts["cyc_min"], ts["ins_min"]))
P("%-20s %7s %-28s %9s %9s %9s %9s %8s" % ("syscall", "bytes", "variant", "ns_min", "ns_med", "u_cyc", "u_ins", "reps"))
for c in sel("sys"):
    if c["name"] == "ts_overhead_empty": continue
    star = "*" if c["name"] in ("sock_write", "sock_read", "accept4") else " "
    P("%-20s %7d %-28s %9.0f %9.0f %9.0f %9.1f %8d %s" % (c["name"], c["size"], c["variant"], c["ns_min"], c["ns_med"], c["cyc_min"] - ts["cyc_min"], c["ins_min"] - ts["ins_min"], c["reps"], star))
P("sock_write: includes the loopback TCP receive path (softirq runs inline); the reader is drained untimed. sock_read: data written untimed first, then the read timed.")
P("pwrite/pread files: ext4 on NVMe (the repo disk, page cache only, no fsync) and tmpfs. pwrite_extend = pwrite at the growing end; write_o_append = write(2) on an O_APPEND fd; file truncated untimed between repetitions.")
P("At 2.6 GHz nominal 1 us = 2,600 cycles; the machine runs in powersave so the real ratio varies.")
xc = os.path.join(HERE, "xcheck.json")
if os.path.exists(xc):
    P("")
    P("== cross-check against `perf stat -e cycles:u,instructions:u` of the whole process ==")
    P("per-op = (process total at 90 reps - total at 30 reps) / (60 x K), minimum total over 7 runs each (fixed K, no start-up spin)")
    P("%-32s %12s %12s %12s %12s" % ("cell", "perf_cyc", "inproc_cyc", "perf_ins", "inproc_ins"))
    for x in json.load(open(xc)):
        P("%-32s %12.1f %12.1f %12.1f %12.1f" % (x["cell"], x["perf_stat_cyc_per_op"], x["inproc_cyc_min"], x["perf_stat_ins_per_op"], x["inproc_ins_min"]))
open(os.path.join(HERE, "results.txt"), "w").write("\n".join(L) + "\n")
print("\n".join(L))
