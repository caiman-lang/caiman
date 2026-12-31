#!/usr/bin/env python3
"""Tests of tools/printed_sweep.py (lane 570, B-1709). Python 3 standard library only; each test runs in about 1 s.

The tool runs each program in a scratch directory of its own, so a relative binary path used to fail to start in both
runs and the sweep printed `same 0` and exited 0. These tests use fake executables (shell scripts) in a directory under
the git-ignored scratch/ that setUp creates and tearDown removes by its exact path. The program is one tracked channel
program taken from `--list`. This file runs as the step printed_sweep_tests of tools/cheap_steps.sh (lane 910) and of tools/gate.sh (lane 929).
"""
import os
import shutil
import subprocess
import sys
import unittest

TOOLS = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(TOOLS)
SWEEP = os.path.join(TOOLS, "printed_sweep.py")
REFUSED = "printed_sweep: refused: no program ran the same in both binaries (same 0); the binaries probably did not start"


def sweep(args, cwd):
    p = subprocess.run([sys.executable, SWEEP] + args, cwd=cwd, capture_output=True, text=True, timeout=120)
    return p.returncode, p.stdout, p.stderr


class PrintedSweepTest(unittest.TestCase):
    program = None
    programs = ()

    @classmethod
    def setUpClass(cls):
        code, out, err = sweep(["--list", "x", "y"], ROOT)
        names = [ln for ln in out.splitlines() if ln]
        if code != 0 or not names:
            raise RuntimeError("no tracked channel program: exit %d, stderr %r" % (code, err))
        cls.programs = tuple(names)
        cls.program = names[0]

    def setUp(self):
        self.dir = os.path.join(ROOT, "scratch", "test_printed_sweep_%d_%s" % (os.getpid(), self._testMethodName))
        os.makedirs(self.dir)

    def tearDown(self):
        shutil.rmtree(self.dir, ignore_errors=True)

    def fake(self, name, body):
        path = os.path.join(self.dir, name)
        with open(path, "w") as fh:
            fh.write("#!/bin/sh\n" + body + "\n")
        os.chmod(path, 0o755)
        return path

    def run_sweep(self, base, head, *extra, cwd=None):
        return sweep([base, head, "--only", self.program, "--jobs", "1"] + list(extra), cwd or self.dir)

    def test_relative_paths_from_another_directory_run(self):
        self.fake("a", "echo hello")
        self.fake("b", "echo hello")
        code, out, err = self.run_sweep("./a", "./b")
        self.assertEqual(code, 0, (out, err))
        self.assertIn("same 1\n", out)
        self.assertIn("different 0\n", out)

    def test_nonexistent_path_is_refused_before_any_run(self):
        self.fake("b", "echo hello")
        code, out, err = self.run_sweep("./nonexistent-bin", "./b")
        self.assertEqual(code, 2, (out, err))
        self.assertIn("is not an executable file", err)
        self.assertIn("nonexistent-bin", err)
        self.assertNotIn("same", out)
        self.assertEqual(out, "")

    def test_directory_as_binary_is_refused_before_any_run(self):
        self.fake("b", "echo hello")
        os.mkdir(os.path.join(self.dir, "adir"))
        code, out, err = self.run_sweep("./b", "./adir")
        self.assertEqual(code, 2, (out, err))
        self.assertIn("is not an executable file", err)
        self.assertEqual(out, "")

    def test_a_file_without_the_execute_bit_is_refused(self):
        self.fake("b", "echo hello")
        plain = os.path.join(self.dir, "plain")
        with open(plain, "w") as fh:
            fh.write("#!/bin/sh\necho hello\n")
        os.chmod(plain, 0o644)
        code, out, err = self.run_sweep("./b", "./plain")
        self.assertEqual(code, 2, (out, err))
        self.assertIn("is not an executable file", err)

    def test_both_binaries_failing_to_run_is_refused_with_the_counts_printed(self):
        self.fake("a", "exit 127")
        self.fake("b", "exit 127")
        code, out, err = self.run_sweep("./a", "./b")
        self.assertEqual(code, 2, (out, err))
        self.assertIn(REFUSED, err)
        self.assertIn("same 0\n", out)  # the counts block is printed first in every case
        self.assertIn("refused or failing in both 1\n", out)
        self.assertIn("different 0\n", out)

    def test_different_output_exits_1_and_names_the_program(self):
        self.fake("a", "echo one")
        self.fake("b", "echo two")
        code, out, err = self.run_sweep("./a", "./b")
        self.assertEqual(code, 1, (out, err))
        self.assertIn("different 1\n", out)
        self.assertIn(self.program, out)
        self.assertNotIn(REFUSED, err)

    def test_empty_selection_exits_2(self):
        self.fake("a", "echo hello")
        self.fake("b", "echo hello")
        code, out, err = sweep(["./a", "./b", "--only", "no-such-program-path-570", "--jobs", "1"], self.dir)
        self.assertEqual(code, 2, (out, err))
        self.assertIn("printed_sweep: no program selected", err)

    def test_a_bare_name_found_on_path_still_runs(self):
        self.fake("fakebin570", "echo hello")
        env = dict(os.environ, PATH=self.dir + os.pathsep + os.environ.get("PATH", ""))
        p = subprocess.run(
            [sys.executable, SWEEP, "fakebin570", "fakebin570", "--only", self.program, "--jobs", "1"],
            cwd=ROOT, env=env, capture_output=True, text=True, timeout=120)
        self.assertEqual(p.returncode, 0, (p.stdout, p.stderr))
        self.assertIn("same 1\n", p.stdout)

    def test_a_timeout_only_run_is_not_called_refused(self):
        self.fake("a", "exec sleep 5")
        self.fake("b", "exec sleep 5")
        code, out, err = self.run_sweep("./a", "./b", "--timeout", "1")
        self.assertEqual(code, 1, (out, err))
        self.assertIn("timeouts 1\n", out)
        self.assertNotIn(REFUSED, err)

    def test_list_works_without_positional_binaries_and_missing_head_exits_2(self):
        code, out, err = sweep(["--list"], ROOT)
        self.assertEqual(code, 0, (out, err))
        self.assertIn(self.program, out.splitlines())
        self.fake("a", "echo hello")
        code2, out2, err2 = sweep(["./a"], self.dir)
        self.assertEqual(code2, 2, (out2, err2))

    def test_engine_c_passes_run_c_and_cflags(self):
        self.fake("a", 'echo "args=$* cflags=$CAIMAN_CFLAGS"')
        self.fake("b", 'echo "args=$* cflags=$CAIMAN_CFLAGS"')
        code, out, err = self.run_sweep("./a", "./b", "--engine", "c")
        self.assertEqual(code, 0, (out, err))
        self.assertIn("same 1\n", out)
        # Verify --run-c and CAIMAN_CFLAGS=-O2 were actually passed by checking a mismatch
        self.fake("c", "echo wrong")
        code2, out2, err2 = self.run_sweep("./a", "./c", "--engine", "c")
        self.assertEqual(code2, 1, (out2, err2))
        self.assertIn("--run-c", out2)
        self.assertIn("cflags=-O2", out2)

    def test_noisy_base_is_reported_and_not_counted_as_diff(self):
        dirs = {}
        for p in self.programs:
            d = os.path.dirname(p)
            if d:
                dirs.setdefault(d + "/", []).append(p)
        candidates = []
        for prefix in dirs:
            matches = [p for p in self.programs if prefix in p]
            if len(matches) >= 2:
                base = os.path.basename(matches[0])
                if sum(1 for m in matches if os.path.basename(m) == base) == 1:
                    candidates.append((len(matches), prefix, matches))
        if not candidates:
            self.fail("need at least 2 tracked channel programs in one directory: %r" % (self.programs,))
        _, prefix, matches = min(candidates, key=lambda item: item[0])
        target = os.path.basename(matches[0])
        n = len(matches)
        marker = os.path.join(self.dir, "seen")
        self.fake("a", 'case "$1" in */%s) if [ -f "%s" ]; then echo two; else touch "%s"; echo one; fi ;; *) echo fixed ;; esac' % (target, marker, marker))
        self.fake("b", "echo fixed")
        code, out, err = sweep(["./a", "./b", "--only", prefix, "--jobs", "1"], self.dir)
        self.assertEqual(code, 0, (out, err))
        self.assertIn("same %d\n" % (n - 1), out)
        self.assertIn("noisy 1\n", out)
        self.assertIn("different 0\n", out)

    def test_multiline_diff_reports_first_differing_line(self):
        self.fake("a", 'printf "a\\nb\\nc\\n"')
        self.fake("b", 'printf "a\\nx\\nc\\n"')
        code, out, err = self.run_sweep("./a", "./b")
        self.assertEqual(code, 1, (out, err))
        self.assertIn("first differing stdout line 2: base 'b' head 'x'", out)


if __name__ == "__main__":
    unittest.main(verbosity=2)
