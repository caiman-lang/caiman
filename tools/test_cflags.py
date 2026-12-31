#!/usr/bin/env python3
"""Lane 142 C3: the default C flags are the lane 034 outcome (DECISIONS 103.64, 103.71: -fpeel-loops adopted, -funroll-loops not),
and the provenance label of tools/cflags.py says the same. Run: python3 tools/test_cflags.py"""
import os, sys, unittest
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
sys.dont_write_bytecode = True
import cflags


class Cflags(unittest.TestCase):
    def setUp(self):
        self.env = os.environ.pop("CAIMAN_CFLAGS", None)

    def tearDown(self):
        if self.env is not None:
            os.environ["CAIMAN_CFLAGS"] = self.env

    def test_default_is_the_lane_070_outcome(self):
        self.assertEqual(open(os.path.join(HERE, "default_cflags.txt")).read().strip(), "-O2")
        self.assertEqual(cflags.default_cflags(), "-O2")
        self.assertNotIn("-funroll-loops", cflags.split())

    def test_label_matches_the_default(self):
        self.assertEqual(cflags.label(), "C via gcc -O2")

    def test_env_override_changes_the_label(self):
        os.environ["CAIMAN_CFLAGS"] = "-O2"
        try:
            self.assertEqual(cflags.label(), "C via gcc -O2")
        finally:
            del os.environ["CAIMAN_CFLAGS"]

    def test_hardening_flags_are_a_separate_definition(self):
        """Lane 388 (B-708): the hardening flags are their own file; the default (the bench flags) never holds them."""
        line = open(os.path.join(HERE, "hardening_cflags.txt")).read().strip()
        self.assertEqual(cflags.hardening_cflags(), line)
        for f in ("-fPIE", "-pie", "-fstack-protector-strong", "-D_FORTIFY_SOURCE=2", "-Wl,-z,relro,-z,now"):
            self.assertIn(f, cflags.hardening_cflags().split())
            self.assertNotIn(f, cflags.default_cflags().split())
        self.assertEqual(cflags.default_cflags(), "-O2")
        self.assertEqual(cflags.label(), "C via gcc -O2")


    def test_fp_flags_are_a_separate_definition(self):
        """Lane 501 (B-1012): the fp pin is its own file, appended by the cc step of `--run-c`; the default and the label stay `-O2`."""
        line = open(os.path.join(HERE, "fp_cflags.txt")).read().strip()
        self.assertEqual(line, "-ffp-contract=off")
        self.assertEqual(cflags.fp_cflags(), line)
        self.assertNotIn(line, cflags.default_cflags().split())
        self.assertEqual(cflags.default_cflags(), "-O2")

    def test_fp_flags_do_not_change_the_label(self):
        self.assertEqual(cflags.label(), "C via gcc -O2")
        self.assertNotIn("ffp-contract", cflags.label())
        os.environ["CAIMAN_CFLAGS"] = "-O2 -march=native"
        try:
            self.assertEqual(cflags.default_cflags(), "-O2 -march=native")
            self.assertNotIn("ffp-contract", cflags.label())
        finally:
            del os.environ["CAIMAN_CFLAGS"]


if __name__ == "__main__":
    unittest.main()
