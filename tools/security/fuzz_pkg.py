#!/usr/bin/env python3
"""Surface 1b (lane 068): hostile package manifests, lint files and `import` lines.

    python3 tools/security/fuzz_pkg.py [--count N] [--seed S]

Mutates caiman.toml and caiman-lint.toml (stray UTF-8, unterminated lists, huge numbers, repeated keys, dependency cycles,
names with path separators) around a small two-package tree, and runs the package-aware entry points
(`--emit-contexts`, `--lint-report`, `--emit-c`). A Rust panic, a signal or a hang is a finding. Stdlib only.
"""
import argparse, os, random, re, resource, shutil, subprocess, sys, tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
BIN = os.environ.get("CAIMAN_BIN", os.path.join(ROOT, "prototype", "target", "release", "caiman-proto"))
APP = 'package = "app"\nlayer = 3\ndepends = ["lib"]\nexposes = ["main"]\nshared = ["std"]\n\n[limits]\nmax_lines = 60\n'
LIB = 'package = "lib"\nlayer = 2\ndepends = []\nexposes = ["helper"]\n'
LINT = "max_exposed = 200\nmax_nesting = 4\n"
BITS = ["\xe2\x80\xae", "é", "日本", "\x00", "[", "]", "=", "#", '"', "\\", "9" * 40, "-1", "../x", "/etc", "a" * 5000, "\n" * 50, "[limits]", "[[x]]", "depends = [", "layer = ", "true"]


def limits():
    resource.setrlimit(resource.RLIMIT_AS, (4 << 30, 4 << 30)); resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def mut(rng, s):
    s = list(s)
    for _ in range(rng.choice([1, 2, 3, 6])):
        i = rng.randrange(len(s) + 1)
        k = rng.randrange(4)
        if k == 0: s.insert(i, rng.choice(BITS))
        elif k == 1 and s: del s[min(i, len(s) - 1):min(i, len(s) - 1) + rng.choice([1, 3, 10])]
        elif k == 2 and s: s[min(i, len(s) - 1)] = rng.choice(BITS)
        else: s[i:i] = s[:rng.randrange(len(s) + 1)][-30:]
    return "".join(s)


def main():
    ap = argparse.ArgumentParser(); ap.add_argument("--count", type=int, default=1500); ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args(); rng = random.Random(a.seed)
    tmp = tempfile.mkdtemp(prefix="fzp", dir=os.path.join(ROOT, "scratch")); found = {}
    for n in range(a.count):
        shutil.rmtree(tmp, ignore_errors=True)
        for d in ("app", "lib"): os.makedirs(os.path.join(tmp, d))
        files = {"app/caiman.toml": APP, "lib/caiman.toml": LIB, "caiman-lint.toml": LINT}
        for _ in range(rng.choice([1, 1, 2])):
            k = rng.choice(list(files)); files[k] = mut(rng, files[k])
        for k, v in files.items(): open(os.path.join(tmp, k), "w", errors="surrogateescape").write(v)
        inc = rng.choice(['import lib.lib;', 'import ' + mut(rng, "lib.lib") + ';', 'import lib.lib;\nimport lib.lib;'])
        open(os.path.join(tmp, "app", "main.cm"), "w", errors="surrogateescape").write(inc + "\npub fn main() { print(helper(1)); }\n")
        open(os.path.join(tmp, "lib", "lib.cm"), "w").write("pub fn helper(x: Int): Int { x }\n")
        for flag in (["--emit-contexts"], ["--lint-report"], ["--emit-c"]):
            cmd = [BIN] + flag + [os.path.join(tmp, "app", "main.cm")] + (["-o", os.path.join(tmp, "o.c")] if flag == ["--emit-c"] else [])
            try:
                p = subprocess.run(cmd, capture_output=True, timeout=20, preexec_fn=limits)
                err = p.stderr.decode("utf-8", "replace")
                cls = "panic" if ("panicked at" in err or p.returncode == 101) else ("signal" if p.returncode < 0 else None)
            except subprocess.TimeoutExpired:
                cls, err = "hang", ""
            if cls:
                sig = cls + ":" + flag[0] + ":" + re.sub(r"\d+", "N", (re.search(r"panicked at ([^\n]*)", err) or [None, err[:50]])[1] if cls == "panic" else "")
                if sig not in found:
                    found[sig] = n
                    keep = os.path.join(ROOT, "scratch", "l068", "pkg_findings", "%d" % n)
                    shutil.rmtree(keep, ignore_errors=True); os.makedirs(os.path.dirname(keep), exist_ok=True); shutil.copytree(tmp, keep)
                    print("FINDING", sig, "->", keep, flush=True)
    shutil.rmtree(tmp, ignore_errors=True)
    print("fuzz_pkg: %d trees, %d distinct findings" % (a.count, len(found)))
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
