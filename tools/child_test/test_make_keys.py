#!/usr/bin/env python3
"""Tests of tools/child_test/make_keys.py --check (lane 361, B-871): a fixture set of two programs (one predict program, one
Part B original with its mutant) built with a stub compiler. A fresh build checks clean, one changed byte of a .msg is a DRIFT
(exit 1), a rebuild checks clean again."""
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))

SLOW_STUB = """#!/usr/bin/env python3
import time
time.sleep(20)
"""

STUB = """#!/usr/bin/env python3
import sys
path = sys.argv[-1]
text = open(path).read()
if "BAD" in text:
    sys.stderr.write("error[E0001]: bad token at line 1\\n")
    sys.exit(1)
print("hello " + str(len(text)))
"""

SOURCE = """### p01
fn main() { 1 }
### f01 orig
fn main() { 2 }
### f01 mut
fn main() { BAD }
"""


class MakeKeysCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        os.makedirs(os.path.join(self.root, "fx"))
        with open(os.path.join(self.root, "fx", "L0.txt"), "w") as f:
            f.write(SOURCE)
        self.bin = os.path.join(self.root, "stub-compiler")
        with open(self.bin, "w") as f:
            f.write(STUB)
        os.chmod(self.bin, os.stat(self.bin).st_mode | stat.S_IXUSR)
        self.env = dict(os.environ, CHILD_TEST_BIN=self.bin, CHILD_TEST_ROOT=self.root)

    def tearDown(self):
        self.tmp.cleanup()

    def make(self, *args):
        return subprocess.run([sys.executable, os.path.join(HERE, "make_keys.py"), "--set", "fx", *args, "L0"], env=self.env, capture_output=True, text=True)

    def msg(self):
        return os.path.join(self.root, "key", "fx", "L0", "f01.msg")

    def test_fresh_build_checks_clean(self):
        self.assertEqual(self.make().returncode, 0)
        self.assertTrue(os.path.isfile(self.msg()))
        r = self.make("--check")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("0 differ", r.stdout)

    def test_a_changed_byte_is_drift_and_a_rebuild_clears_it(self):
        self.make()
        with open(self.msg(), "a") as f:
            f.write("x")
        r = self.make("--check")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("DRIFT key/fx/L0/f01.msg", r.stdout)
        self.assertIn("1 differ", r.stdout)
        with open(self.msg()) as f:  # --check changes nothing in the tree
            self.assertTrue(f.read().endswith("x"))
        self.assertEqual(self.make().returncode, 0)
        r = self.make("--check")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("0 differ", r.stdout)

    def test_a_missing_key_file_is_drift(self):
        self.make()
        os.remove(os.path.join(self.root, "key", "fx", "L0", "p01.out"))
        r = self.make("--check")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("DRIFT key/fx/L0/p01.out", r.stdout)

    def test_check_scratch_dir_is_git_ignored(self):
        # B-1322: --check makes .make_keys_check_* inside tools/child_test; git must ignore it so it never shows in git status
        repo = os.path.abspath(os.path.join(HERE, "..", ".."))
        probe = os.path.join("tools", "child_test", ".make_keys_check_probe")
        r = subprocess.run(["git", "-C", repo, "check-ignore", "-q", probe], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, f"{probe} is not git-ignored")

    def test_a_terminated_check_leaves_no_scratch_dir_behind(self):
        # lane 920 (B-2254): `timeout` sends SIGTERM, which skipped the finally of check() and left .make_keys_check_* (B-1322)
        with open(os.path.join(self.root, "fx", "L0.txt"), "w") as f:
            f.write("### p01\nfn main() { 1 }\n")
        with open(self.bin, "w") as f:
            f.write(SLOW_STUB)
        p = subprocess.Popen([sys.executable, os.path.join(HERE, "make_keys.py"), "--set", "fx", "--check", "L0"], env=self.env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.time() + 30
            while not self.scratch() and time.time() < deadline and p.poll() is None:
                time.sleep(0.05)
            self.assertEqual(len(self.scratch()), 1, "the check made no scratch directory to look for")
            time.sleep(0.3)  # the check is inside the compiler child now
            p.send_signal(signal.SIGTERM)
            rc = p.wait(timeout=30)
        finally:
            if p.poll() is None:
                p.kill()
            p.stdout.close()
            p.stderr.close()
        self.assertEqual(self.scratch(), [], f"the terminated check (rc {rc}) left its scratch directory")

    def scratch(self):
        return [n for n in os.listdir(self.root) if n.startswith(".make_keys_check_")]


if __name__ == "__main__":
    unittest.main()
