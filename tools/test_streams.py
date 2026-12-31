#!/usr/bin/env python3
"""Tests for tools/streams.py (stdlib unittest; run: python3 tools/test_streams.py)."""
import contextlib
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import streams  # noqa: E402

HEAD = "| ID | Item | Source | Severity | State | Stream | Category | Pri | Note |\n|---|---|---|---|---|---|---|---|---|\n"


def row(i, state="open", pri="P2", sev="low"):
    return f"| {i} | item {i} | src | {sev} | {state} | F | codegen | {pri} | |\n"


def lane(key, ids, pri="P2", files=None):
    return {"key": key, "title": "t " + key, "ids": ids, "files": files or [], "size": "S", "pri": pri, "depends": ["none"], "checks": ["c"]}


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        os.makedirs(os.path.join(self.d, "lanes/streams"))
        self.claims = os.path.join(self.d, "claims.json")

    def write(self, rows, data):
        with open(os.path.join(self.d, "BACKLOG.md"), "w") as f:
            f.write(HEAD + "".join(rows))
        with open(os.path.join(self.d, "lanes/streams/streams.json"), "w") as f:
            json.dump(data, f)

    def run_cmd(self, *args):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = streams.main(["--repo", self.d, "--claims", self.claims] + list(args))
        return rc, buf.getvalue()

    def base(self):
        return {"gates": {"after-P3": {"met": False, "how": "x"}},
                "streams": [
                    {"key": "A1", "name": "low", "area": "a", "files": ["prototype/src/a.rs"], "gate": "now",
                     "blocks": [{"n": 1, "theme": "x", "lanes": [lane("A1.1.1", ["B-1"], "P3"), lane("A1.1.2", ["B-2"], "P3")]}]},
                    {"key": "B1", "name": "high", "area": "b", "files": ["runtime/rt_*.c"], "gate": "now",
                     "blocks": [{"n": 1, "theme": "y", "lanes": [lane("B1.1.1", ["B-3"], "P1")]}]},
                    {"key": "C1", "name": "gated", "area": "c", "files": ["runtime/os/**"], "gate": "after-P3",
                     "blocks": [{"n": 1, "theme": "z", "lanes": [lane("C1.1.1", ["B-4"], "P1")]}]}],
                "excluded": [{"id": "B-5", "why": "park", "note": "n"}]}

    def test_lane_done_from_backlog(self):
        self.write([row("B-1", "done"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], self.base())
        rows = streams.load_backlog(self.d)
        self.assertEqual(streams.lane_status(lane("x", ["B-1"]), rows), "done")
        self.assertEqual(streams.lane_status(lane("x", ["B-1", "B-2"]), rows), "open")
        rows["B-2"]["state"] = "scheduled in lane 901"
        self.assertEqual(streams.lane_status(lane("x", ["B-2"]), rows), "in lane 901")

    def test_next_prefers_priority_and_skips_gate(self):
        self.write([row("B-1", pri="P3"), row("B-2", pri="P3"), row("B-3", pri="P1"), row("B-4", pri="P1"), row("B-5")], self.base())
        rc, out = self.run_cmd("next", "--session", "s1")
        self.assertEqual(rc, 0)
        self.assertIn("Chosen: B1", out)
        self.assertNotIn("C1", out.split("\n\n")[0])

    def test_claim_excludes_for_other_session_and_continues_own(self):
        self.write([row("B-1"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], self.base())
        self.run_cmd("next", "--session", "s1", "--claim")
        rc, out = self.run_cmd("next", "--session", "s2")
        self.assertIn("Chosen: A1", out)
        rc, out = self.run_cmd("next", "--session", "s1")
        self.assertIn("already holds B1", out)

    def test_gate_met_offers_stream(self):
        self.write([row("B-1"), row("B-2"), row("B-3", "done"), row("B-4"), row("B-5")], self.base())
        self.run_cmd("gate", "after-P3", "met")
        rc, out = self.run_cmd("next", "--session", "s1")
        self.assertIn("Chosen: C1", out)

    def test_overlap_with_claimed_files_is_skipped(self):
        data = self.base()
        data["gates"]["after-P3"]["met"] = True
        data["streams"][1]["blocks"][0]["lanes"][0]["files"] = ["runtime/rt_chan.h"]
        data["streams"][2]["blocks"][0]["lanes"][0]["files"] = ["runtime/rt_chan.h", "docs/x.md"]
        self.write([row("B-1"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], data)
        self.run_cmd("claim", "B1", "--session", "s1")
        rc, out = self.run_cmd("next", "--session", "s2")
        self.assertIn("Chosen: A1", out)
        self.assertIn("Skipped", out)
        self.assertIn("C1", out.split("Chosen")[0])

    def test_tests_and_docs_do_not_block(self):
        self.assertEqual(streams.hot_files([{"files": ["prototype/tests/a.rs", "docs/x.md", "prototype/src/cgen.rs"]}]), ["prototype/src/cgen.rs"])

    def test_handout_branch_and_claim_expires_with_block(self):
        self.write([row("B-1"), row("B-2"), row("B-3", pri="P1"), row("B-4"), row("B-5")], self.base())
        rc, out = self.run_cmd("next", "--claim")
        self.assertIn("BRANCH: stream/b1-b1-y", out)
        self.assertIn("PROMPT (paste", out)
        self.assertIn("/goal Backlog stream B1", out)
        self.assertIn("B1.1.1 = lane 883", out)
        self.assertIn("gh pr create", out)
        self.assertIn("Workflow", out)
        rc, out = self.run_cmd("next")
        self.assertIn("Chosen: A1", out)
        self.write([row("B-1"), row("B-2"), row("B-3", "done", pri="P1"), row("B-4"), row("B-5")], self.base())
        rc, out = self.run_cmd("status")
        self.assertNotIn("claim=stream/b1", out)

    def test_lane_numbers_never_reused(self):
        self.write([row("B-1"), row("B-2"), row("B-3", pri="P1"), row("B-4"), row("B-5")], self.base())
        os.makedirs(os.path.join(self.d, "lanes/queue"))
        open(os.path.join(self.d, "lanes/queue/883-x.md"), "w").close()
        rc, out = self.run_cmd("next", "--claim")
        self.assertIn("B1.1.1 = lane 884", out)
        rc, out = self.run_cmd("next", "--claim")
        self.assertIn("A1.1.1 = lane 885", out)
        self.assertIn("A1.1.2 = lane 886", out)

    def with_world(self, branches=(), merged=(), prs=None):
        def fake(repo):
            streams.WORLD.update(source="working tree", branches=set(branches), merged=set(merged), prs=prs or {}, gh=True)
        orig = streams.load_world
        streams.load_world = fake
        self.addCleanup(setattr, streams, "load_world", orig)

    def test_existing_branch_or_pr_is_never_handed_out_again(self):
        self.write([row("B-1"), row("B-2"), row("B-3", pri="P1"), row("B-4"), row("B-5")], self.base())
        self.with_world(branches={"stream/b1-b1-y"})
        rc, out = self.run_cmd("next")
        self.assertIn("In progress elsewhere: B1", out)
        self.assertIn("Chosen: A1", out)
        self.with_world(prs={"stream/a1-b1-x": {"number": 7, "headRefName": "stream/a1-b1-x", "mergeable": "MERGEABLE"}},
                        branches={"stream/a1-b1-x", "stream/b1-b1-y"})
        rc, out = self.run_cmd("status")
        self.assertIn("IN REVIEW", out)
        self.assertIn("PR #7 MERGEABLE", out)
        self.assertIn("branch stream/b1-b1-y", out)
        rc, out = self.run_cmd("next")
        self.assertEqual(rc, 1)

    def test_merged_branch_with_rows_left_gets_a_rerun_name(self):
        self.write([row("B-1"), row("B-2"), row("B-3", pri="P1"), row("B-4"), row("B-5")], self.base())
        self.with_world(branches={"stream/b1-b1-y"}, merged={"stream/b1-b1-y"})
        rc, out = self.run_cmd("next")
        self.assertIn("BRANCH: stream/b1-b1-y-r2", out)

    def test_validate_catches_duplicates_and_excluded(self):
        data = self.base()
        data["streams"][0]["blocks"][0]["lanes"][1]["ids"] = ["B-3"]
        data["excluded"].append({"id": "B-1", "why": "park", "note": ""})
        self.write([row("B-1"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], data)
        rc, out = self.run_cmd("validate")
        self.assertEqual(rc, 1)
        self.assertIn("B-3 in A1.1.2 and B1.1.1", out)
        self.assertIn("B-1 excluded and in lane A1.1.1", out)

    def test_render_check(self):
        self.write([row("B-1"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], self.base())
        rc, _ = self.run_cmd("render", "--check")
        self.assertEqual(rc, 1)
        self.run_cmd("render")
        rc, out = self.run_cmd("render", "--check")
        self.assertEqual(rc, 0, out)
        self.write([row("B-1", "done"), row("B-2"), row("B-3"), row("B-4"), row("B-5")], self.base())
        rc, _ = self.run_cmd("render", "--check")
        self.assertEqual(rc, 1)

    def test_all_done_means_no_stream(self):
        data = self.base()
        self.write([row("B-1", "done"), row("B-2", "rejected"), row("B-3", "parked"), row("B-4"), row("B-5")], data)
        rc, out = self.run_cmd("next", "--session", "s1")
        self.assertEqual(rc, 1)


if __name__ == "__main__":
    unittest.main()
