#!/usr/bin/env python3
"""Run programs on the three engines and compare them (lane 165, check C4; working directory and skipped MIR leg: lane 553).

  python3 tools/engines_agree.py BIN FILE.cm...

Each file runs in the AST interpreter (`BIN FILE`), the MIR executor (`BIN --run-mir FILE`) and C (`BIN --run-c FILE`,
built with CAIMAN_CFLAGS, default `-O2 -g -fsanitize=address,undefined -fno-sanitize-recover=all`, and run with
ASAN_OPTIONS=detect_leaks=1). The three must print the same stdout and exit with the same status, and the C run must
write no sanitizer report. One line per file; exit status 1 if any file disagrees.

Working directory: the tool makes one empty temporary directory (tempfile.mkdtemp, honouring TMPDIR), runs every engine
of every file in it, empties it after each run and removes it at the end, so a program that writes files leaves nothing
in the caller's directory and no engine sees another's files. All three engines see the same absolute directory. BIN and
FILE are made absolute against the caller's directory first (the printed names stay as typed), and so is a relative
value of CAIMAN_STD_ROOT, CAIMAN_STATE_DIR, CAIMAN_SCRATCH or CAIMAN_KEEP_C.

Skipped MIR leg: when `--run-mir` exits 2 and says "is not lowered to MIR yet" (a pre-existing MIR limit, which the judge
of prototype/tests/mir_diff.rs also skips), the interpreter and C are compared and the line ends with
"(MIR leg skipped: not lowered to MIR yet)"; the summary then ends with "; M with the MIR leg skipped". Any other MIR
failure is DIFFER.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

SAN = "-O2 -g -fsanitize=address,undefined -fno-sanitize-recover=all"
REPORTS = ("ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer")
ON_UNWIND_DEADLINE_RE = re.compile(r"\bon_unwind\s*\([^)]*\)\s*deadline\b")


def is_tsan(cflags):
    for tok in cflags.split():
        if tok == "-fsanitize=thread":
            return True
        if tok.startswith("-fsanitize=") and "thread" in tok[len("-fsanitize="):].split(","):
            return True
    return False


def strip_comments_and_strings(text):
    return re.sub(r'//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"', " ", text, flags=re.DOTALL)


def has_on_unwind_deadline(path):
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        cleaned = strip_comments_and_strings(fh.read())
    return bool(ON_UNWIND_DEADLINE_RE.search(cleaned))


# What a call with fewer than two arguments prints: the text of the base tool, unchanged (lane 553 check C2); the module
# docstring above holds the working-directory and skipped-MIR-leg notes.
USAGE = """Run programs on the three engines and compare them (lane 165, check C4).

  python3 tools/engines_agree.py BIN FILE.cm...

Each file runs in the AST interpreter (`BIN FILE`), the MIR executor (`BIN --run-mir FILE`) and C (`BIN --run-c FILE`,
built with CAIMAN_CFLAGS, default `-O2 -g -fsanitize=address,undefined -fno-sanitize-recover=all`, and run with
ASAN_OPTIONS=detect_leaks=1). The three must print the same stdout and exit with the same status, and the C run must
write no sanitizer report. One line per file; exit status 1 if any file disagrees.
"""

PATH_ENV = ("CAIMAN_STD_ROOT", "CAIMAN_STATE_DIR", "CAIMAN_SCRATCH", "CAIMAN_KEEP_C")
NOT_LOWERED = "is not lowered to MIR yet"


def run(cmd, env=None, cwd=None):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=300, env=env, cwd=cwd)
    return r.stdout, r.returncode, r.stderr


def empty(d):
    """Remove what is inside d, by the names listed there (a link is removed, never followed); d itself stays."""
    for name in os.listdir(d):
        p = os.path.join(d, name)
        if os.path.islink(p) or not os.path.isdir(p):
            os.unlink(p)
        else:
            shutil.rmtree(p)


def main():
    if len(sys.argv) < 3:
        print(USAGE.strip())
        return 2
    binary = os.path.abspath(sys.argv[1])
    names = sys.argv[2:]
    files = [os.path.abspath(f) for f in names]
    base_env = dict(os.environ)
    for k in PATH_ENV:
        if base_env.get(k):
            base_env[k] = os.path.abspath(base_env[k])
    env = dict(base_env)
    env.setdefault("CAIMAN_CFLAGS", SAN)
    env["ASAN_OPTIONS"] = "detect_leaks=1"
    tsan = is_tsan(env["CAIMAN_CFLAGS"])
    bad = 0
    skipped = 0
    tsan_skipped = 0
    work = tempfile.mkdtemp(prefix="engines_agree_")
    try:
        for name, f in zip(names, files):
            if tsan and has_on_unwind_deadline(f):
                tsan_skipped += 1
                print(
                    f"SKIP {name}: skipped under TSan "
                    "(on_unwind deadline uses longjmp; ThreadSanitizer cannot find longjmp buf, B-1708)"
                )
                continue
            interp = run([binary, f], base_env, work)
            empty(work)
            mir = run([binary, "--run-mir", f], base_env, work)
            empty(work)
            c = run([binary, "--run-c", f], env, work)
            empty(work)
            san = [m for m in REPORTS if m in c[2]]
            skip = mir[1] == 2 and NOT_LOWERED in mir[2]
            same = interp[:2] == c[:2] if skip else interp[:2] == mir[:2] == c[:2]
            ok = same and not san
            lines = interp[0].count("\n")
            note = ", sanitizer: " + str(san) if san else ""
            if skip:
                skipped += 1
                note += " (MIR leg skipped: not lowered to MIR yet)"
            print(f"{'AGREE' if ok else 'DIFFER'} {name}: exit {interp[1]}/{mir[1]}/{c[1]} (interp/mir/c), {lines} stdout lines" + note)
            if not ok:
                bad += 1
                for engine, r in (("interp", interp), ("mir", mir), ("c", c)):
                    print(f"  {engine}: exit {r[1]} stdout {r[0]!r} stderr {r[2][-400:]!r}")
    finally:
        shutil.rmtree(work)
    compared = len(names) - tsan_skipped
    print(
        f"flags: C via gcc {env['CAIMAN_CFLAGS']}; {compared - bad} of {compared} agree"
        + (f"; {skipped} with the MIR leg skipped" if skipped else "")
        + (f"; {tsan_skipped} skipped under TSan (on_unwind deadline)" if tsan_skipped else "")
    )
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
