#!/usr/bin/env python3
"""Tests for tools/merge_predictions.py (B-262): a throwaway git repository under scratch/ gets a conflicting
bench/primitives/predictions.json on two branches, the script resolves the merge, and the result is checked.
Run: python3 tools/test_merge_predictions.py   (stdlib and git only; nothing outside scratch/ is touched)."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(REPO, "tools", "merge_predictions.py")
P = "bench/primitives/predictions.json"
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "t",
           "GIT_COMMITTER_EMAIL": "t@example.invalid", "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}


def item(iid, outcome="pending", pred=1.0):
    return {"id": iid, "claim": "claim " + iid, "prediction": pred, "outcome": outcome}


def doc(*items):
    return {"description": "d", "items": list(items)}


class MergePredictions(unittest.TestCase):
    def setUp(self):
        scratch = os.path.join(REPO, "scratch")
        os.makedirs(scratch, exist_ok=True)
        self.dir = tempfile.mkdtemp(prefix="merge_pred_", dir=scratch)

    def tearDown(self):
        shutil.rmtree(self.dir, ignore_errors=True)

    def git(self, *args, check=True):
        env = dict(os.environ, **GIT_ENV)
        return subprocess.run(["git", *args], cwd=self.dir, env=env, capture_output=True, text=True, check=check)

    def write(self, d):
        path = os.path.join(self.dir, P)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            json.dump(d, f, indent=1)
            f.write("\n")

    def commit(self, msg):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", msg)

    def conflicted_merge(self, base, ours, theirs):
        self.git("init", "-q", "-b", "main")
        self.write(base)
        self.commit("base")
        self.git("checkout", "-q", "-b", "other")
        self.write(theirs)
        self.commit("theirs")
        self.git("checkout", "-q", "main")
        self.write(ours)
        self.commit("ours")
        merged = self.git("merge", "other", check=False)
        self.assertNotEqual(merged.returncode, 0, "the fixture must produce a conflict: " + merged.stdout)
        unmerged = self.git("ls-files", "-u").stdout
        self.assertIn(P, unmerged)

    def run_script(self):
        r = subprocess.run([sys.executable, SCRIPT], cwd=self.dir, env=dict(os.environ, **GIT_ENV),
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(self.dir, P)) as f:
            return json.load(f), r.stdout

    def test_one_item_changed_on_each_side_and_one_on_both_with_one_side_decided(self):
        base = doc(item("a"), item("b"), item("c"), item("d"))
        ours = doc(item("a", pred=2.0), item("b"), item("c", outcome="pending", pred=3.0), item("d"))
        theirs = doc(item("a"), item("b", pred=5.0), item("c", outcome="hit", pred=4.0), item("d"))
        self.conflicted_merge(base, ours, theirs)
        out, said = self.run_script()
        by = {i["id"]: i for i in out["items"]}
        self.assertEqual(by["a"]["prediction"], 2.0)       # changed on ours only: ours
        self.assertEqual(by["b"]["prediction"], 5.0)       # changed on theirs only: theirs
        self.assertEqual(by["c"]["outcome"], "hit")        # changed on both, theirs decided: theirs
        self.assertEqual(by["c"]["prediction"], 4.0)
        self.assertEqual(by["d"], item("d"))               # untouched
        self.assertEqual([i["id"] for i in out["items"]], ["a", "b", "c", "d"])
        self.assertIn("merged 4 items", said)
        self.assertIn("['c']", said)                       # only c is reported as changed on both sides

    def test_both_sides_changed_ours_decided_keeps_ours(self):
        base = doc(item("c"))
        ours = doc(item("c", outcome="miss", pred=3.0))
        theirs = doc(item("c", outcome="pending", pred=4.0))
        self.conflicted_merge(base, ours, theirs)
        out, said = self.run_script()
        self.assertEqual(out["items"], [item("c", outcome="miss", pred=3.0)])
        self.assertIn("['c']", said)

    def test_items_added_on_each_side_are_both_kept_in_order(self):
        base = doc(item("a"))
        ours = doc(item("a"), item("n_ours"))
        theirs = doc(item("a"), item("n_theirs"))
        self.conflicted_merge(base, ours, theirs)
        out, said = self.run_script()
        self.assertEqual([i["id"] for i in out["items"]], ["a", "n_ours", "n_theirs"])
        self.assertIn("changed on both sides: []", said)


if __name__ == "__main__":
    unittest.main()
