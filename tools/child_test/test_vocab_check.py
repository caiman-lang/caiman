#!/usr/bin/env python3
"""Tests of tools/child_test/vocab_check.py (lane 046, B-2253 in lane 920): a run prints the offending rows and writes nothing;
`--write` writes bench/child_test/vocab.tsv. Each test builds a scratch tree with the script copied in, a stub compiler that
prints one banned-word error line, and one program per layer, so the tracked files of the repository are never touched."""
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "vocab_check.py")

STUB = """#!/bin/sh
echo "error[E1401]: type mismatch: the moved value at line 3" >&2
exit 1
"""
COMMITTED = "layer\tprogram\toffence\tmessage\nL0\tp01\told row\tkept as committed\n"


class VocabCheck(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = self.tmp.name
        self.tool = os.path.join(root, "tools", "child_test")
        os.makedirs(self.tool)
        shutil.copy(SCRIPT, self.tool)
        for layer in ("L0", "L1", "L2", "L3"):
            os.makedirs(os.path.join(self.tool, "gen", "programs", layer))
            with open(os.path.join(self.tool, "gen", "programs", layer, "p01.cm"), "w") as f:
                f.write("fn main() { 1 }\n")
        bin_dir = os.path.join(root, "prototype", "target", "release")
        os.makedirs(bin_dir)
        self.bin = os.path.join(bin_dir, "caiman-proto")
        with open(self.bin, "w") as f:
            f.write(STUB)
        os.chmod(self.bin, os.stat(self.bin).st_mode | stat.S_IXUSR)
        os.makedirs(os.path.join(root, "bench", "child_test"))
        self.tsv = os.path.join(root, "bench", "child_test", "vocab.tsv")
        with open(self.tsv, "w") as f:
            f.write(COMMITTED)

    def tearDown(self):
        self.tmp.cleanup()

    def run_check(self, *args):
        return subprocess.run([sys.executable, os.path.join(self.tool, "vocab_check.py"), *args],
                              capture_output=True, text=True, timeout=120)

    def read_tsv(self):
        with open(self.tsv, encoding="utf-8") as f:
            return f.read()

    def test_a_run_writes_nothing(self):
        r = self.run_check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("4 offending rows", r.stdout)  # the rows are still counted and printed
        self.assertEqual(self.read_tsv(), COMMITTED, "a plain run rewrote the tracked file")

    def test_write_flag_writes_the_rows(self):
        r = self.run_check("--write")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        text = self.read_tsv()
        self.assertTrue(text.startswith("layer\tprogram\toffence\tmessage\n"))
        self.assertEqual(text.count("\n"), 1 + 4)
        self.assertIn("L3\tp01\tbanned-word\t", text)

    def test_a_banned_word_row_is_counted_per_layer(self):
        r = self.run_check("--set", "programs")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("4 offending rows", r.stdout)
        self.assertIn("('L0', 'banned-word') 1", r.stdout)


if __name__ == "__main__":
    unittest.main()
