#!/usr/bin/env python3
"""Runs the lane 014 plan in order, each step with --resume, on host W. Standard library only.
Order: cpu core, disk core, cpu open loop, cpu openeq, cpu sweep, cpu fetch, disk sweep. Output dirs: <root>/{cpu,disk}/<plan>.
Usage: python chain.py ROOT   (detached on W; log lines go to stdout)"""
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
STEPS = [("cpu", "core", 9), ("disk", "core", 9), ("cpu", "open", 9), ("cpu", "openeq", 9), ("cpu", "sweep", 5), ("cpu", "fetch", 5), ("disk", "sweep", 5)]


def main():
    root = Path(sys.argv[1])
    for series, plan, rounds in STEPS:
        out = root / series / plan
        out.mkdir(parents=True, exist_ok=True)
        print("CHAIN step", series, plan, flush=True)
        cmd = [sys.executable, "-I", str(HERE / "run.py"), "--engine", "wslc", "--out-dir", str(out), "--series", series,
               "--plan", plan, "--rounds", str(rounds), "--resume"]
        if plan in ("open", "openeq"):
            cmd += ["--core-dir", str(root / series / "core")]
        rc = subprocess.run(cmd).returncode
        print("CHAIN step", series, plan, "rc", rc, flush=True)
        if rc != 0 and plan in ("core",):
            print("CHAIN stopping: a core step failed", flush=True)
            sys.exit(rc)
    print("CHAIN done", flush=True)


main()
