#!/usr/bin/env python3
"""Differential oracle for arena soundness (lane 110, H2).

    python3 tools/arena_fuzz/oracle.py FILE.cm [FILE.cm ...]

Per program: `--emit-c` (a rejection is fine; the code is recorded), then, for an accepted program, the interpreter
and the emitted C built with gcc -O0 -g -DRT_FRAME_POISON -DRT_NO_ARENA_GUARD -fsanitize=address,undefined -fno-sanitize-recover=undefined.
Classes:
  REJECT     the front end rejects the program (detail: the first error code, or `none`)
  OK         accepted; C and interpreter agree; no sanitizer report
  BUG_ASAN   accepted and the sanitized C build reports a memory error (heap-use-after-free, use-after-scope,
             double free, any ASan/UBSan report except a leak)
  BUG_DIFF   accepted, no sanitizer report, but interpreter and C disagree (stdout or exit status)
  SKIP       not classifiable (timeout, gcc failure, cgen unsupported); detail says why; never a bug by itself
"""
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BIN = os.environ.get("CAIMAN_BIN", os.path.join(ROOT, "prototype", "target", "release", "caiman-proto"))
CC = os.environ.get("CC", "gcc")
CFLAGS = ["-O0", "-g", "-DRT_FRAME_POISON", "-DRT_NO_ARENA_GUARD", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-w"]
T_RUN, T_CC = 10, 90
# Work files go under scratch/ (git-ignored, on disk), not /tmp: /tmp is a small tmpfs that other sessions can fill, and a
# full /tmp would turn into gcc failures (SKIP). ARENA_FUZZ_TMP overrides.
WORK_ROOT = os.environ.get("ARENA_FUZZ_TMP", os.path.join(ROOT, "scratch", "arena_fuzz"))
ASAN_ENV = {"ASAN_OPTIONS": "detect_leaks=0:abort_on_error=0", "UBSAN_OPTIONS": "print_stacktrace=0"}
SAN_RE = re.compile(r"AddressSanitizer|UndefinedBehaviorSanitizer|\.c:\d+:\d+: runtime error:")
KIND_RE = re.compile(r"AddressSanitizer: ([a-zA-Z-]+)")


def work_dir(prefix="afz_"):
    os.makedirs(WORK_ROOT, exist_ok=True)
    return tempfile.mkdtemp(prefix=prefix, dir=WORK_ROOT)


def sh(cmd, timeout, env=None):
    env = dict(os.environ if env is None else env, TMPDIR=WORK_ROOT)
    try:
        p = subprocess.run(cmd, capture_output=True, timeout=timeout, env=env)
        return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return "timeout", "", ""


def rejected(rc, err):
    return rc in (1, 2) and re.search(r"^error(\[E\d+\])?:", err, re.M) and "runtime error in" not in err


def classify(path, workdir=None, bin_=None):
    """Returns (class, detail)."""
    bin_ = bin_ or BIN
    own = workdir is None
    wd = work_dir() if own else workdir
    try:
        csrc = os.path.join(wd, "p.c")
        rc, out, err = sh([bin_, "--emit-c", path, "-o", csrc], T_RUN)
        if rc == "timeout":
            return "SKIP", "emit-c timeout"
        if rejected(rc, err):
            m = re.search(r"error\[(E\d+)\]", err)
            return "REJECT", m.group(1) if m else "none"
        if rc != 0 or not os.path.exists(csrc):
            return "SKIP", "emit-c rc=%s %s" % (rc, err.strip()[:80])
        exe = os.path.join(wd, "p")
        grc, _, gerr = sh([CC, *CFLAGS, "-o", exe, csrc, "-lm"], T_CC)
        if grc != 0:
            return "SKIP", "gcc rc=%s" % grc
        env = dict(os.environ, **ASAN_ENV)
        crc, cout, cerr = sh([exe], T_RUN, env=env)
        if crc == "timeout":
            return "SKIP", "c run timeout"
        if SAN_RE.search(cerr):
            m = KIND_RE.search(cerr)
            return "BUG_ASAN", m.group(1) if m else "ubsan"
        irc, iout, ierr = sh([bin_, path], T_RUN)
        if irc == "timeout":
            return "SKIP", "interp timeout"
        if (irc, iout) != (crc, cout):
            return "BUG_DIFF", "interp rc=%s out=%r / c rc=%s out=%r" % (irc, iout[:40], crc, cout[:40])
        return "OK", ""
    finally:
        if own:
            import shutil
            shutil.rmtree(wd, ignore_errors=True)


def main():
    for p in sys.argv[1:]:
        c, d = classify(p)
        print("%s\t%s\t%s" % (c, d, p))


if __name__ == "__main__":
    main()
