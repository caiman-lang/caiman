#!/usr/bin/env python3
"""Unit tests for tools/r38_check.py (B-878, R38 acceptance rule)."""
import json
import os
import subprocess
import sys
import tempfile
import unittest

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_DIR = os.path.dirname(TOOLS_DIR)
SCRIPT = os.path.join(TOOLS_DIR, "r38_check.py")


def _write_stats(path, **overrides):
    rec = {
        "schema": "caiman-stats/1",
        "shard": 0,
        "allocs": 10,
        "frees": 10,
        "live": 0,
        "sys_open": 4,
        "steps": 100,
    }
    rec.update(overrides)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(json.dumps(rec) + "\n")
    return path


def _run(*args):
    return subprocess.run(
        [sys.executable, SCRIPT, *args],
        capture_output=True,
        text=True,
        cwd=REPO_DIR,
    )


class R38StepTests(unittest.TestCase):
    def test_moved_down_passes(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), sys_open=5)
            b = _write_stats(os.path.join(d, "b.json"), sys_open=2)
            r = _run("step", "--counter", "sys_open", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_moved_up_passes_with_min_change(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), frames_pooled=1)
            b = _write_stats(os.path.join(d, "b.json"), frames_pooled=6)
            r = _run(
                "step", "--counter", "frames_pooled", "--expect", "up",
                "--before", a, "--after", b, "--min-change", "5",
            )
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_flat_counter_fails(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=10)
            r = _run("step", "--counter", "allocs", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("REJECT: R38, the predicted counter did not move", r.stdout + r.stderr)

    def test_wrong_direction_fails(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=12)
            r = _run("step", "--counter", "allocs", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("REJECT: R38, the predicted counter did not move", r.stdout + r.stderr)

    def test_below_min_change_fails(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=8)
            r = _run(
                "step", "--counter", "allocs", "--expect", "down",
                "--before", a, "--after", b, "--min-change", "3",
            )
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("REJECT: R38, the predicted counter did not move", r.stdout + r.stderr)

    def test_flat_counter_with_falling_instr_reports_model_wrong(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), dispatches=4)
            b = _write_stats(os.path.join(d, "b.json"), dispatches=4)
            r = _run(
                "step", "--counter", "dispatches", "--expect", "down",
                "--before", a, "--after", b,
                "--instr-before", "1000", "--instr-after", "850",
            )
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = r.stdout + r.stderr
            self.assertIn("REJECT: R38, the predicted counter did not move", out)
            self.assertIn("MODEL WRONG", out)

    def test_missing_counter_exits_2(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"))
            b = _write_stats(os.path.join(d, "b.json"))
            r = _run("step", "--counter", "no_such_counter", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
            self.assertIn("missing counter 'no_such_counter'", r.stderr)

    def test_missing_counter_in_after_only_exits_2(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), custom=5)
            b = _write_stats(os.path.join(d, "b.json"))
            r = _run("step", "--counter", "custom", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
            self.assertIn("missing counter 'custom'", r.stderr)

    def test_boolean_counter_exits_2(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), flag=True)
            b = _write_stats(os.path.join(d, "b.json"), flag=False)
            r = _run("step", "--counter", "flag", "--expect", "down", "--before", a, "--after", b)
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
            self.assertIn("not an integer", r.stderr)

    def test_missing_file_and_bad_schema_exit_2(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"))
            bad = _write_stats(os.path.join(d, "bad.json"), schema="wrong/1")
            r1 = _run("step", "--counter", "allocs", "--expect", "down", "--before", a, "--after", os.path.join(d, "nope.json"))
            self.assertEqual(r1.returncode, 2)
            self.assertIn("cannot read stats record", r1.stderr)
            r2 = _run("step", "--counter", "allocs", "--expect", "down", "--before", a, "--after", bad)
            self.assertEqual(r2.returncode, 2)
            self.assertIn("expected 'caiman-stats/1'", r2.stderr)


class R38ItemsTests(unittest.TestCase):
    def test_items_without_steps_prints_zero_tuning_steps(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "preds.json")
            with open(p, "w", encoding="utf-8") as fh:
                json.dump({"items": [{"id": "X-1", "outcome": "hit"}]}, fh)
            r = _run("items", "--predictions", p)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("0 tuning steps", r.stdout)

    def test_items_with_accepted_flat_step_fails(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=10)
            p = os.path.join(d, "preds.json")
            with open(p, "w", encoding="utf-8") as fh:
                json.dump({
                    "items": [{
                        "id": "S-1",
                        "step": {
                            "counter": "allocs",
                            "expect": "down",
                            "before": a,
                            "after": b,
                            "accepted": True,
                        },
                    }]
                }, fh)
            r = _run("items", "--predictions", p)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("REJECT", r.stdout + r.stderr)

    def test_items_with_accepted_moved_step_passes(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=5)
            p = os.path.join(d, "preds.json")
            with open(p, "w", encoding="utf-8") as fh:
                json.dump({
                    "items": [{
                        "id": "S-2",
                        "step": {
                            "counter": "allocs",
                            "expect": "down",
                            "before": a,
                            "after": b,
                            "accepted": True,
                        },
                    }]
                }, fh)
            r = _run("items", "--predictions", p)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_items_with_rejected_flat_step_passes(self):
        with tempfile.TemporaryDirectory() as d:
            a = _write_stats(os.path.join(d, "a.json"), allocs=10)
            b = _write_stats(os.path.join(d, "b.json"), allocs=10)
            p = os.path.join(d, "preds.json")
            with open(p, "w", encoding="utf-8") as fh:
                json.dump({
                    "items": [{
                        "id": "S-3",
                        "step": {
                            "counter": "allocs",
                            "expect": "down",
                            "before": a,
                            "after": b,
                            "accepted": False,
                        },
                    }]
                }, fh)
            r = _run("items", "--predictions", p)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_repo_predictions_file(self):
        r = _run("items")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("0 tuning steps", r.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=1)
