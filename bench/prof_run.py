#!/usr/bin/env python3
"""Lane 024: builds a Caiman program with the profile build and runs it with the sampler on (python3 standard library only).

Build: `caiman-proto --emit-c --profile FILE.cm`, then gcc with the default flags of tools/cflags.py plus `-g
-fno-omit-frame-pointer` (frame pointers, so the sampler can walk the native stack). Run: the binary with CAIMAN_PROF set
(`cpu`, `wall`, or both), CAIMAN_PROF_HZ and CAIMAN_PROF_OUT. Binaries and profiles go under scratch/prof/ (git-ignored).
Prints the path of the profile on stdout. The profile is the runtime's raw file (format v1, with `pc` fields); `prof.py
resolve` turns it into a self-contained one.

  prof_run.py FILE.cm [--modes cpu,wall] [--hz 100] [--out PATH] [--name NAME] [-- program arguments...]
  prof_run.py --build-only FILE.cm                  (prints the binary path)

Library use: build(cm) -> binary path; run(binary, modes, hz, out, args) -> profile path (or raises on a failed run)."""
import argparse, os, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import cflags  # noqa: E402  (tools/cflags.py: the one definition of the default C flags)

SCRATCH = os.path.join(REPO, "scratch", "prof")


def compiler():
    env = os.environ.get("CAIMAN_PROTO")
    if env:
        return env
    for rel in ("prototype/target/release/caiman-proto", "prototype/target/debug/caiman-proto"):
        p = os.path.join(REPO, rel)
        if os.path.exists(p):
            return p
    raise SystemExit("caiman-proto not built: run cargo build --release in prototype/")


def build(cm, name=None, out_dir=SCRATCH):
    """Emits cm with --profile and compiles it. Returns the binary path."""
    os.makedirs(out_dir, exist_ok=True)
    base = name or os.path.splitext(os.path.basename(cm))[0]
    c_path = os.path.join(out_dir, base + ".c")
    bin_path = os.path.join(out_dir, base)
    emit = subprocess.run([compiler(), "--emit-c", "--profile", cm, "-o", c_path], capture_output=True, text=True)
    if emit.returncode != 0:
        raise RuntimeError("--emit-c --profile failed: " + emit.stderr.strip())
    flags = cflags.split() + ["-g", "-fno-omit-frame-pointer"]
    cc = subprocess.run(["gcc", *flags, "-Wno-unused-function", "-Wno-unused-variable", "-o", bin_path, c_path, "-lm"],
                        capture_output=True, text=True)
    if cc.returncode != 0:
        raise RuntimeError("gcc failed: " + cc.stderr.strip())
    return bin_path


def run(binary, modes="cpu", hz=100, out=None, args=(), timeout=600):
    """Runs the program with the sampler on. Returns the profile path. Output of the program goes to stderr of this
    process only when it fails; a run that exits nonzero is an error."""
    out = out or os.path.join(os.path.dirname(binary), os.path.basename(binary) + ".prof.json")
    if os.path.exists(out):
        os.remove(out)
    env = dict(os.environ)
    env["CAIMAN_PROF"] = modes
    env["CAIMAN_PROF_HZ"] = str(hz)
    env["CAIMAN_PROF_OUT"] = out
    r = subprocess.run([binary, *args], env=env, capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError("program exited %d: %s" % (r.returncode, r.stderr.strip()[-2000:]))
    if not os.path.exists(out):
        raise RuntimeError("the program wrote no profile to " + out)
    return out


def main(argv):
    ap = argparse.ArgumentParser(description="Build a Caiman program with the profile build and run it with the sampler.")
    ap.add_argument("cm")
    ap.add_argument("--modes", default="cpu", help="cpu, wall, or cpu,wall (or all)")
    ap.add_argument("--hz", type=int, default=100)
    ap.add_argument("--out", default=None)
    ap.add_argument("--name", default=None)
    ap.add_argument("--build-only", action="store_true")
    ap.add_argument("args", nargs=argparse.REMAINDER)
    a = ap.parse_args(argv)
    binary = build(os.path.abspath(a.cm), name=a.name)
    if a.build_only:
        print(binary)
        return 0
    extra = a.args[1:] if a.args[:1] == ["--"] else a.args
    print(run(binary, a.modes, a.hz, a.out, extra))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
