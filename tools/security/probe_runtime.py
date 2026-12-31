#!/usr/bin/env python3
"""Surface 3 and 2 (lane 068): adversarial programs through the C backend under sanitizers.

    python3 tools/security/probe_runtime.py [--dirs DIR...] [--out DIR] [--jobs N]

Every .cm file in tools/security/probes (and any --dirs, e.g. the lane 035 / 065 reproducer folders) is emitted as C and
built twice: -O0 with ASan+UBSan (-DRT_FRAME_POISON, as tests/diff_c.rs does), and with the default C flags plus nothing
else. Each binary runs with a time limit and, for the default build, a 4 GB address-space limit. Allowed outcomes: exit 0,
or exit 1 with a runtime error message (a clean stop). Findings: a signal, a sanitizer report, a timeout, or any other exit
status. A probe the front end rejects is reported as `rejected` (the probe itself is wrong, not a finding).
Stdlib only.
"""
import re, argparse, concurrent.futures as cf, os, resource, subprocess, sys, shutil, json

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
BIN = os.environ.get("CAIMAN_BIN", os.path.join(ROOT, "prototype", "target", "release", "caiman-proto"))
DEFAULT_FLAGS = open(os.path.join(ROOT, "tools", "default_cflags.txt")).read().split()
RUN_LIMIT = 120


def lim_as():
    resource.setrlimit(resource.RLIMIT_AS, (4 << 30, 4 << 30))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def run(cmd, env=None, pre=None, timeout=RUN_LIMIT):
    try:
        p = subprocess.run(cmd, capture_output=True, timeout=timeout, env=env, preexec_fn=pre)
        return p.returncode, p.stdout, p.stderr, False
    except subprocess.TimeoutExpired as e:
        return None, e.stdout or b"", e.stderr or b"", True


def one(path, out):
    name = os.path.basename(path)[:-3]
    c = os.path.join(out, name + ".c")
    rc, so, se, _ = run([BIN, "--emit-c", path, "-o", c], timeout=120)
    if rc != 0:
        return name, [("rejected", "front end: " + se.decode("utf-8", "replace").strip().split("\n")[0][:100])]
    res = []
    for label, flags, pre in (("asan-O0", ["-O0", "-g", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined"], None),
                              ("default", DEFAULT_FLAGS, lim_as)):
        exe = os.path.join(out, name + "." + label)
        rc, _, se, _ = run(["cc", *flags, "-w", "-o", exe, c, "-lm", "-lpthread"], timeout=600)
        if rc != 0:
            res.append((label, "build-failed: " + se.decode("utf-8", "replace")[:100])); continue
        env = dict(os.environ, ASAN_OPTIONS="detect_leaks=1:allocator_may_return_null=1:max_allocation_size_mb=3000", UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1", CAIMAN_TRACE="off")
        rc, so, se, to = run([exe], env=env, pre=pre)
        text = (so + se).decode("utf-8", "replace")
        first = next((l for l in text.splitlines() if "rror" in l or "Sanitizer" in l or "stack" in l), text.strip().split("\n")[-1] if text.strip() else "")[:110]
        if to: res.append((label, "TIMEOUT"))
        elif rc is not None and rc < 0: res.append((label, "SIGNAL %d: %s" % (-rc, first)))
        elif "ERROR: AddressSanitizer" in text or "ERROR: LeakSanitizer" in text or "SUMMARY: " in text or re.search(r"\.(c|h):\d+:\d+: runtime error:", text):
            res.append((label, "SANITIZER: " + first))
        elif rc in (0, 1): res.append((label, "clean exit %d: %s" % (rc, first)))
        else: res.append((label, "EXIT %s: %s" % (rc, first)))
        try: os.unlink(exe)
        except OSError: pass
    return name, res


def bad(r):
    return r.startswith(("TIMEOUT", "SIGNAL", "SANITIZER", "EXIT", "build-failed"))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dirs", nargs="*", default=[])
    ap.add_argument("--out", default=os.path.join(ROOT, "scratch", "l068", "probes"))
    ap.add_argument("--jobs", type=int, default=3)
    a = ap.parse_args()
    shutil.rmtree(a.out, ignore_errors=True); os.makedirs(a.out)
    files = []
    for d in [os.path.join(ROOT, "tools", "security", "probes")] + [os.path.abspath(x) for x in a.dirs]:
        for dp, _, fs in os.walk(d):
            files += [os.path.join(dp, f) for f in sorted(fs) if f.endswith(".cm")]
    nbad = 0; summary = {}
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        for name, res in ex.map(lambda p: one(p, a.out), files):
            for label, r in res:
                flag = "FINDING" if bad(r) else ("note" if label == "rejected" else "ok")
                nbad += flag == "FINDING"
                print("%-8s %-40s %-8s %s" % (flag, name[:40], label, r), flush=True)
                summary.setdefault(flag, 0); summary[flag] += 1
    print(json.dumps({"programs": len(files), "summary": summary}))
    return 1 if nbad else 0


if __name__ == "__main__":
    sys.exit(main())
