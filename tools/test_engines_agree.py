#!/usr/bin/env python3
"""Tests for tools/engines_agree.py (lane 553). No compiler and no build: a small python stub stands for the binary.

  python3 tools/test_engines_agree.py            # tests tools/engines_agree.py
  ENGINES_AGREE_TOOL=/path/to/old_copy.py python3 tools/test_engines_agree.py   # tests another copy of the tool

ENGINES_AGREE_TOOL names the tool under test (default: tools/engines_agree.py next to this file); the lane uses it to
run the tests against a copy of the base tool. The stub reads its first argument for the engine (`--run-mir`,
`--run-c` or none) and the environment variable STUB_CASE for what to do (see STUB). Each test runs the tool in a
fresh caller directory with its own TMPDIR, so a leftover shows up as a name in one of the two.
"""
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOOL = os.path.abspath(os.environ.get("ENGINES_AGREE_TOOL", os.path.join(HERE, "engines_agree.py")))

STUB = r'''#!%(py)s
import os, sys
args = sys.argv[1:]
mode = "mir" if args[:1] == ["--run-mir"] else "c" if args[:1] == ["--run-c"] else "interp"
case = os.environ.get("STUB_CASE", "plain")
cwd = os.getcwd()
if case == "write":
    os.makedirs("stream_recover_demo/crash1")
    open("stream_recover_demo/crash1/x", "w").write("x")
    open("std367_io_01.dat", "w").write("d")
    print("ok")
elif case == "empty_start":
    if os.listdir("."):
        sys.exit(9)
    os.makedirs("left/over")
    open("left/over/f", "w").write("f")
    open("left.dat", "w").write("f")
    print("ok")
elif case == "pwd":
    print(os.path.realpath(cwd))
elif case == "env_abs":
    bad = 0
    for k in ("CAIMAN_STD_ROOT", "CAIMAN_STATE_DIR", "CAIMAN_SCRATCH", "CAIMAN_KEEP_C"):
        v = os.environ.get(k)
        if v is not None and not os.path.isabs(v):
            bad = 1
    if not os.path.isabs(args[-1]) or not os.path.exists(args[-1]):
        bad = 1
    want = os.environ["STUB_WANT_STD"]
    if os.path.realpath(os.environ["CAIMAN_STD_ROOT"]) != os.path.realpath(want):
        bad = 1
    print("ok")
    sys.exit(7 if bad else 0)
elif case == "symlink":
    os.symlink(os.environ["STUB_LINK_TARGET"], "link")
    print("ok")
elif case == "mir_skip":
    if mode == "mir":
        sys.stderr.write("error: mir: unsupported: a Vec form (line 1) is not lowered to MIR yet\n")
        sys.exit(2)
    print("1")
elif case == "mir_skip_but_c_differs":
    if mode == "mir":
        sys.stderr.write("error: mir: unsupported: a Vec form (line 1) is not lowered to MIR yet\n")
        sys.exit(2)
    print("1" if mode == "interp" else "2")
elif case == "mir_other_message":
    if mode == "mir":
        sys.stderr.write("error: mir: something else broke\n")
        sys.exit(2)
    print("1")
elif case == "mir_message_exit1":
    if mode == "mir":
        sys.stderr.write("error: mir: unsupported: a Vec form (line 1) is not lowered to MIR yet\n")
        sys.exit(1)
    print("1")
elif case == "mir_exit1":
    if mode == "mir":
        sys.exit(1)
    print("1")
elif case == "mir_stdout":
    print("2" if mode == "mir" else "1")
elif case == "c_report":
    if mode == "c":
        sys.stderr.write("==1==ERROR: AddressSanitizer: heap-use-after-free\n")
    print("1")
elif case == "c_exit":
    if mode == "c":
        sys.exit(3)
    print("1")
elif case == "by_name":
    # AGREE for a file whose name holds "good", DIFFER (different stdout in the MIR leg) for any other
    print("2" if mode == "mir" and "good" not in args[-1] else "1")
else:
    print("1")
'''


class Case(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="test_engines_agree_")
        self.addCleanup(self._td.cleanup)
        root = os.path.realpath(self._td.name)
        self.stubdir = os.path.join(root, "stub")
        self.caller = os.path.join(root, "caller")
        self.tmp = os.path.join(root, "tmp")
        self.src = os.path.join(root, "src")
        for d in (self.stubdir, self.caller, self.tmp, self.src):
            os.mkdir(d)
        self.bin = os.path.join(self.stubdir, "stubbin")
        with open(self.bin, "w") as f:
            f.write(STUB % {"py": sys.executable})
        os.chmod(self.bin, 0o755)

    def prog(self, name="p.cm", where=None):
        p = os.path.join(where or self.src, name)
        with open(p, "w") as f:
            f.write("// stub program\n")
        return p

    def run_tool(self, case, *files, bin=None, cwd=None, extra_env=None, args=None):
        env = dict(os.environ)
        env["TMPDIR"] = self.tmp
        env["STUB_CASE"] = case
        env.pop("CAIMAN_STD_ROOT", None)
        env.update(extra_env or {})
        argv = [sys.executable, TOOL] + (args if args is not None else [bin or self.bin] + list(files))
        r = subprocess.run(argv, capture_output=True, text=True, timeout=120, cwd=cwd or self.caller, env=env)
        return r

    def assertClean(self):
        self.assertEqual(os.listdir(self.caller), [], "the caller's directory has leftovers")
        self.assertEqual(os.listdir(self.tmp), [], "TMPDIR has leftovers")


class Tests(Case):
    # --- the working directory (D1, D2) ---
    def test_leaves_nothing_in_the_caller_directory(self):
        r = self.run_tool("write", self.prog())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("AGREE "), r.stdout)
        self.assertClean()

    def test_each_engine_starts_in_an_empty_directory(self):
        r = self.run_tool("empty_start", self.prog("a.cm"), self.prog("b.cm"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual([l.split()[0] for l in r.stdout.splitlines()[:2]], ["AGREE", "AGREE"], r.stdout)
        self.assertIn("exit 0/0/0", r.stdout)
        self.assertClean()

    def test_engines_share_one_working_directory(self):
        r = self.run_tool("pwd", self.prog())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("AGREE "), r.stdout)

    def test_the_temporary_directory_is_removed(self):
        ok = self.run_tool("plain", self.prog())
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertClean()
        bad = self.run_tool("mir_stdout", self.prog())
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertTrue(bad.stdout.startswith("DIFFER "), bad.stdout)
        self.assertClean()
        # when `run` raises (a timeout, say): load the module and replace `run`
        spec = importlib.util.spec_from_file_location("engines_agree_under_test", TOOL)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        def boom(*a, **k):
            raise RuntimeError("boom")

        mod.run = boom
        old_argv, old_tmp, old_env = sys.argv, tempfile.tempdir, os.environ.get("TMPDIR")
        os.environ["TMPDIR"] = self.tmp
        tempfile.tempdir = None
        sys.argv = ["engines_agree.py", self.bin, self.prog()]
        try:
            with self.assertRaises(RuntimeError):
                mod.main()
        finally:
            sys.argv, tempfile.tempdir = old_argv, old_tmp
            if old_env is None:
                os.environ.pop("TMPDIR", None)
            else:
                os.environ["TMPDIR"] = old_env
        self.assertEqual(os.listdir(self.tmp), [], "TMPDIR has leftovers after `run` raised")

    def test_relative_names_still_work(self):
        self.prog("prog.cm", where=self.caller)
        os.mkdir(os.path.join(self.caller, "stdroot"))
        want = os.path.join(self.caller, "stdroot")
        rel = {"CAIMAN_STD_ROOT": "stdroot", "CAIMAN_STATE_DIR": "st", "CAIMAN_SCRATCH": "sc", "CAIMAN_KEEP_C": "kc",
               "STUB_WANT_STD": want}
        r = subprocess.run([sys.executable, TOOL, os.path.relpath(self.bin, self.caller), "prog.cm"], capture_output=True,
                           text=True, timeout=120, cwd=self.caller, env={**os.environ, "TMPDIR": self.tmp, "STUB_CASE": "env_abs", **rel})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("AGREE prog.cm: exit 0/0/0"), r.stdout)  # the name as typed
        self.assertEqual(sorted(os.listdir(self.caller)), ["prog.cm", "stdroot"])
        self.assertEqual(os.listdir(self.tmp), [])

    def test_a_symlink_the_program_makes_is_removed_not_followed(self):
        precious = os.path.join(self.src, "precious")
        os.mkdir(precious)
        with open(os.path.join(precious, "keep"), "w") as f:
            f.write("k")
        r = self.run_tool("symlink", self.prog(), extra_env={"STUB_LINK_TARGET": precious})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(os.listdir(precious), ["keep"])
        self.assertClean()

    # --- the skipped MIR leg (D3) ---
    def test_not_lowered_mir_is_skipped(self):
        r = self.run_tool("mir_skip", self.prog("v.cm"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        lines = r.stdout.splitlines()
        self.assertEqual(lines[0], f"AGREE {os.path.join(self.src, 'v.cm')}: exit 0/2/0 (interp/mir/c), 1 stdout lines "
                                   "(MIR leg skipped: not lowered to MIR yet)", r.stdout)
        self.assertTrue(lines[-1].endswith("1 of 1 agree; 1 with the MIR leg skipped"), r.stdout)
        self.assertEqual(len(lines), 2, r.stdout)

    def test_a_skipped_mir_leg_still_compares_interp_and_c(self):
        r = self.run_tool("mir_skip_but_c_differs", self.prog("v.cm"))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        first = r.stdout.splitlines()[0]
        self.assertTrue(first.startswith("DIFFER "), r.stdout)
        self.assertTrue(first.endswith("(MIR leg skipped: not lowered to MIR yet)"), r.stdout)
        self.assertIn("0 of 1 agree; 1 with the MIR leg skipped", r.stdout)

    def test_other_mir_failures_still_differ(self):
        for case in ("mir_other_message", "mir_message_exit1", "mir_exit1", "mir_stdout"):
            with self.subTest(case=case):
                r = self.run_tool(case, self.prog())
                self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
                self.assertTrue(r.stdout.startswith("DIFFER "), r.stdout)
                self.assertNotIn("MIR leg skipped", r.stdout)

    # --- what did not change ---
    def test_sanitizer_report_and_exit_status_unchanged(self):
        r = self.run_tool("c_report", self.prog())
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("DIFFER "), r.stdout)
        self.assertIn("sanitizer: ['ERROR: AddressSanitizer']", r.stdout.splitlines()[0])
        r = self.run_tool("c_exit", self.prog())
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertTrue(r.stdout.startswith("DIFFER "), r.stdout)
        self.assertIn("exit 0/0/3", r.stdout.splitlines()[0])
        r = self.run_tool("plain", self.prog())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = self.run_tool("plain", args=[])  # no argument
        self.assertEqual(r.returncode, 2)
        self.assertIn("python3 tools/engines_agree.py BIN FILE.cm...", r.stdout)
        r = self.run_tool("plain", args=[self.bin])  # one argument
        self.assertEqual(r.returncode, 2)
        self.assertIn("python3 tools/engines_agree.py BIN FILE.cm...", r.stdout)

    def test_two_files_print_two_lines_and_one_summary(self):
        r = self.run_tool("by_name", self.prog("good.cm"), self.prog("bad.cm"))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        heads = [l for l in r.stdout.splitlines() if not l.startswith("  ")]
        self.assertEqual(len(heads), 3, r.stdout)
        self.assertTrue(heads[0].startswith("AGREE ") and heads[1].startswith("DIFFER "), r.stdout)
        self.assertTrue(heads[2].startswith("flags: C via gcc ") and heads[2].endswith("; 1 of 2 agree"), r.stdout)
        self.assertEqual(len([l for l in heads if l.startswith("flags:")]), 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
