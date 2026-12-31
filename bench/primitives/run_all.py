#!/usr/bin/env python3
"""Driver: builds prim.c, runs it pinned to one core (default CPU 10), 10 passes of 40 repetitions per cell on the
repo filesystem (ext4) and 10 passes of the file cells on tmpfs, merges (min of mins, median of medians), writes
results.json. results.txt is written by report.py from results.json."""
import json, os, subprocess, sys, platform
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
CPU = os.environ.get("PRIM_CPU", "10")
REPS = int(os.environ.get("PRIM_REPS", "40"))
PASSES = int(os.environ.get("PRIM_PASSES", "10"))
FILE_CELLS = "sys:pread,sys:pwrite,sys:write_o_append,sys:fcntl,sys:lseek"

def run(args):
    out = subprocess.run(["taskset", "-c", CPU, os.path.join(HERE, "prim")] + args, capture_output=True, text=True, check=True).stdout
    return [json.loads(l) for l in out.splitlines() if l.startswith("{")]

def merge(passes):
    cells = {}
    for rows in passes:
        for r in rows:
            k = (r["group"], r["name"], r["size"], r["variant"])
            cells.setdefault(k, []).append(r)
    res = []
    for k, rs in cells.items():
        def med(f): v = sorted(x[f] for x in rs if x[f] is not None); return v[len(v)//2] if v else None
        def mn(f): v = [x[f] for x in rs if x[f] is not None]; return min(v) if v else None
        res.append({"group": k[0], "name": k[1], "size": k[2], "variant": k[3], "reps": sum(x["reps"] for x in rs), "K": rs[0]["K"],
                    "cyc_min": mn("cyc_min"), "cyc_min_worst_pass": max(x["cyc_min"] for x in rs), "ins_min_worst_pass": max(x["ins_min"] for x in rs), "passes": len(rs), "cyc_med": med("cyc_med"), "cyc_p90": med("cyc_p90"),
                    "ins_min": mn("ins_min"), "ins_med": med("ins_med"),
                    "ns_min": mn("ns_min"), "ns_med": med("ns_med")})
    return res

def main():
    subprocess.run(["gcc", "-O2", "-o", os.path.join(HERE, "prim"), os.path.join(HERE, "prim.c")], check=True)
    scratch = os.path.join(ROOT, "scratch", "prim"); os.makedirs(scratch, exist_ok=True)
    main_rows = merge([run(["--reps", str(REPS), "--dir", scratch]) for _ in range(PASSES)])
    for r in main_rows:
        if r["name"] in ("pread", "pwrite", "write_o_append", "pwrite_extend", "fcntl_getfl", "fcntl_setfl", "lseek_end"):
            r["variant"] += "@ext4"
    tmp_rows = merge([run(["--reps", str(REPS), "--dir", "/dev/shm", "--only", FILE_CELLS]) for _ in range(PASSES)])
    for r in tmp_rows:
        r["variant"] += "@tmpfs"
    cpu = [l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo") if l.startswith("model name")][0]
    gov = open("/sys/devices/system/cpu/cpu%s/cpufreq/scaling_governor" % CPU).read().strip()
    meta = {"cpu_model": cpu, "governor": gov, "pinned_cpu": CPU, "kernel": platform.release(), "load": open("/proc/loadavg").read().split()[:3],
            "reps_per_pass": REPS, "passes": PASSES, "counters": "cycles:u,instructions:u via perf_event_open (same events as perf stat)",
            "cur_freq_khz": open("/sys/devices/system/cpu/cpu%s/cpufreq/scaling_cur_freq" % CPU).read().strip()}
    json.dump({"meta": meta, "cells": main_rows + tmp_rows}, open(os.path.join(HERE, "results.json"), "w"), indent=1)
    print("cells:", len(main_rows) + len(tmp_rows))

if __name__ == "__main__":
    main()
