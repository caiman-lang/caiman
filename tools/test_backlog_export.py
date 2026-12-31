#!/usr/bin/env python3
"""Tests for tools/backlog_export.py. Stdlib only.

Covers SPEC.md §4.8 and docs/plans/ENGINEERING_SYSTEM.md §2.3:
  1. Dry run on current BACKLOG.md plans open/scheduled P0+P1 + export: rows (19 today) with 0 processes.
  2. Idempotency: second dry run against recorded first-run state plans 0 writes.
  3. export:gfi adds 'good first issue'; plain export: exports without it; unmarked P2/P3 do not export.
  4. Title truncation ([B-###] + first 100 chars of item) and <!-- backlog:B-### --> body marker.
  5. Label mapping across categories/severities/states, every label verified against .github/labels.yml.
  6. Privacy abort on home paths, email, non-loopback IPv4, and PUBLISH_AUDIT_TERMS (exit 1, 0 writes).
  7. Lifecycle for done, rejected, and parked rows (with and without existing issues).
  8. Write cap <= 100 per run and --max-writes > 100 rejected with exit 2.
  9. --apply invokes gh CLI commands accurately and respects write cap.

Usage: python3 tools/test_backlog_export.py
"""
import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import backlog_check as bc  # noqa: E402
import backlog_export as be  # noqa: E402
import labels_check  # noqa: E402

HEADER = bc.HEADER + "\n|---|---|---|---|---|---|---|---|---|\n"


def make_backlog(rows):
    lines = ["# BACKLOG fixture", "", HEADER.rstrip("\n")]
    for r in rows:
        lines.append("| " + " | ".join(r) + " |")
    return "\n".join(lines) + "\n"


def run_cli(argv, env_extra=None):
    out = io.StringIO()
    err = io.StringIO()
    code = 0
    with contextlib.ExitStack() as stack:
        stack.enter_context(contextlib.redirect_stdout(out))
        stack.enter_context(contextlib.redirect_stderr(err))
        if env_extra is not None:
            stack.enter_context(mock.patch.dict(os.environ, env_extra))
        try:
            code = be.main(argv)
        except SystemExit as exc:
            code = exc.code
    return code, out.getvalue(), err.getvalue()


@contextlib.contextmanager
def no_processes():
    calls = []

    def starter(name):
        def fail(*args, **kwargs):
            calls.append(name)
            raise AssertionError("unexpected process launch: " + name)
        return fail

    targets = []
    for name in ("run", "Popen", "call", "check_call", "check_output", "getoutput", "getstatusoutput"):
        if hasattr(subprocess, name):
            targets.append((subprocess, name))
    os_names = ["system", "popen", "fork", "forkpty", "posix_spawn", "posix_spawnp"]
    os_names += [n for n in dir(os) if n.startswith("exec") or n.startswith("spawn")]
    for name in os_names:
        if hasattr(os, name):
            targets.append((os, name))
    with contextlib.ExitStack() as stack:
        for mod, name in targets:
            stack.enter_context(mock.patch.object(mod, name, side_effect=starter(name)))
        yield calls


class FixtureBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="backlog_export_test_")
        self.root = os.path.join(self.tmp, "repo")
        os.makedirs(self.root)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def write_backlog(self, rows):
        path = os.path.join(self.root, "BACKLOG.md")
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(make_backlog(rows))
        return path

    def write_allow(self, content):
        tools_dir = os.path.join(self.root, "tools")
        os.makedirs(tools_dir, exist_ok=True)
        with open(os.path.join(tools_dir, "publish_audit.allow"), "w", encoding="utf-8") as fh:
            fh.write(content)


class TestBacklogExport(FixtureBase):
    def test_1_real_backlog_dry_run_count_and_no_subprocesses(self):
        real_text = bc.read(os.path.join(ROOT, "BACKLOG.md"))
        expected_ids = [
            r[0] for r in bc.parse(real_text)
            if bc.state_word(r[4]) in ("open", "scheduled")
            and (r[7] in ("P0", "P1") or "export:" in r[8])
        ]
        self.assertGreater(len(expected_ids), 0)
        self.assertEqual(len(expected_ids), 19)

        with no_processes() as calls:
            code, out, err = run_cli(["--root", ROOT, "--json"])
        self.assertEqual(code, 0, err)
        self.assertEqual(calls, [])
        data = json.loads(out)
        self.assertTrue(data["dry_run"])
        self.assertEqual(data["writes"], len(expected_ids))
        self.assertEqual(data["counts"]["create"], len(expected_ids))
        self.assertEqual([op["id"] for op in data["ops"]], expected_ids)

        # Default invocation without --dry-run is also dry-run.
        with no_processes() as calls:
            code2, out2, err2 = run_cli(["--root", ROOT])
        self.assertEqual(code2, 0, err2)
        self.assertEqual(calls, [])
        self.assertIn(f"{len(expected_ids)} writes", out2)

    def test_2_idempotent_second_dry_run_plans_zero_writes(self):
        state_file = os.path.join(self.tmp, "state.json")
        with no_processes() as calls:
            code1, out1, err1 = run_cli(["--root", ROOT, "--dry-run", "--emit-state", state_file, "--json"])
        self.assertEqual(code1, 0, err1)
        self.assertEqual(calls, [])
        d1 = json.loads(out1)
        self.assertEqual(d1["writes"], 19)
        self.assertTrue(os.path.isfile(state_file))

        with no_processes() as calls:
            code2, out2, err2 = run_cli(["--root", ROOT, "--dry-run", "--existing", state_file, "--json"])
        self.assertEqual(code2, 0, err2)
        self.assertEqual(calls, [])
        d2 = json.loads(out2)
        self.assertEqual(d2["writes"], 0)
        self.assertEqual(d2["ops"], [])

        # Existing issue with reversed label order still counts as matching (set equality).
        with open(state_file, encoding="utf-8") as fh:
            issues = json.load(fh)
        issues[0]["labels"] = list(reversed(issues[0]["labels"]))
        reordered = os.path.join(self.tmp, "reordered.json")
        with open(reordered, "w", encoding="utf-8") as fh:
            json.dump(issues, fh)
        with no_processes():
            code3, out3, _ = run_cli(["--root", ROOT, "--dry-run", "--existing", reordered, "--json"])
        self.assertEqual(code3, 0)
        self.assertEqual(json.loads(out3)["writes"], 0)

    def test_3_export_tokens_gfi_and_unmarked_p2_p3(self):
        self.write_backlog([
            ("B-001", "p2 gfi item", "docs/README.md", "low", "open", "F", "testing", "P2", "export:gfi small test"),
            ("B-002", "p3 marked item", "docs/README.md", "low", "open", "O", "docs-process", "P3", "export: external"),
            ("B-003", "p2 unmarked item", "docs/README.md", "medium", "open", "F", "runtime", "P2", "internal only"),
            ("B-004", "p3 unmarked item", "docs/README.md", "low", "open", "S", "codegen", "P3", ""),
            ("B-005", "p3 non-export substring", "docs/README.md", "low", "open", "S", "codegen", "P3", "see non-export: foo"),
        ])
        with no_processes():
            code, out, err = run_cli(["--root", self.root, "--json"])
        self.assertEqual(code, 0, err)
        data = json.loads(out)
        self.assertEqual([op["id"] for op in data["ops"]], ["B-001", "B-002"])
        self.assertIn("good first issue", data["ops"][0]["labels"])
        self.assertNotIn("good first issue", data["ops"][1]["labels"])

    def test_4_title_100_char_cap_and_marker(self):
        long_item = "A" * 150
        self.write_backlog([
            ("B-042", long_item, "docs/README.md", "medium", "open", "F", "language-core", "P1", "check cap"),
        ])
        with no_processes():
            code, out, err = run_cli(["--root", self.root, "--json"])
        self.assertEqual(code, 0, err)
        op = json.loads(out)["ops"][0]
        self.assertEqual(op["title"], "[B-042] " + ("A" * 100))
        self.assertEqual(len(op["title"]), len("[B-042] ") + 100)
        self.assertIn(long_item, op["body"])
        self.assertIn("docs/README.md", op["body"])
        self.assertIn("check cap", op["body"])
        self.assertTrue(op["body"].endswith("<!-- backlog:B-042 -->"))

    def test_5_label_mapping_matches_labels_yml(self):
        entries, errors = labels_check.parse(labels_check.read_text(labels_check.DEFAULT_PATH))
        self.assertEqual(errors, [])
        valid_labels = {e["name"] for e in entries}

        rows = [
            ("B-001", "soundness bug", "s", "high", "open", "F", "checker-soundness", "P0", ""),
            ("B-002", "runtime crash", "s", "high", "open", "F", "runtime", "P1", ""),
            ("B-003", "doc update", "s", "low", "open", "S", "docs-process", "P2", "export:"),
            ("B-004", "test harness", "s", "medium", "open", "F", "testing", "P2", "export:gfi"),
            ("B-005", "bench suite", "s", "medium", "open", "O", "benchmarks", "P2", "export:"),
            ("B-006", "profiler", "s", "low", "open", "O", "profiling", "P3", "export:"),
            ("B-007", "method", "s", "medium", "open", "O", "measurement-method", "P2", "export:"),
            ("B-008", "ci script", "s", "medium", "scheduled in lane 001", "S", "tooling-devex", "P1", ""),
            ("B-009", "owner call", "s", "medium", "open", "F", "owner-decision", "P1", ""),
            ("B-010", "lang feat", "s", "medium", "open", "F", "language-core", "P1", ""),
            ("B-011", "parked item", "s", "medium", "parked", "F", "codegen", "P1", "reopen: later"),
        ]
        self.write_backlog(rows)
        existing_file = os.path.join(self.tmp, "existing_parked.json")
        with open(existing_file, "w", encoding="utf-8") as fh:
            json.dump([{
                "number": 99,
                "title": "[B-011] parked item",
                "body": "<!-- backlog:B-011 -->",
                "state": "OPEN",
                "labels": ["backlog", "area:codegen", "P1", "type:feature", "status:ready"],
            }], fh)

        with no_processes():
            code, out, err = run_cli(["--root", self.root, "--existing", existing_file, "--json"])
        self.assertEqual(code, 0, err)
        ops = {op["id"]: set(op["labels"]) for op in json.loads(out)["ops"]}

        self.assertEqual(ops["B-001"], {"backlog", "area:checker-soundness", "P0", "type:soundness", "status:ready"})
        self.assertEqual(ops["B-002"], {"backlog", "area:runtime", "P1", "type:bug", "status:ready"})
        self.assertEqual(ops["B-003"], {"backlog", "area:docs-process", "P2", "type:docs", "status:ready"})
        self.assertEqual(
            ops["B-004"],
            {"backlog", "area:testing", "P2", "type:test", "status:ready", "good first issue"},
        )
        self.assertIn("type:perf", ops["B-005"])
        self.assertIn("type:perf", ops["B-006"])
        self.assertIn("type:perf", ops["B-007"])
        self.assertEqual(
            ops["B-008"],
            {"backlog", "area:tooling-devex", "P1", "type:chore", "status:in-lane"},
        )
        self.assertEqual(
            ops["B-009"],
            {"backlog", "area:owner-decision", "P1", "type:feature", "status:needs-owner-decision"},
        )
        self.assertEqual(
            ops["B-010"],
            {"backlog", "area:language-core", "P1", "type:feature", "status:ready"},
        )
        self.assertEqual(
            ops["B-011"],
            {"backlog", "area:codegen", "P1", "type:feature", "status:parked"},
        )

        for bid, lbs in ops.items():
            for lb in lbs:
                self.assertIn(lb, valid_labels, msg=f"{bid} emitted unknown label {lb!r}")

    def test_6_privacy_abort_on_home_path_and_patterns(self):
        # Assemble sensitive strings at runtime so this test file itself passes publish_audit.sh.
        home_mac = "/" + "Users" + "/alice/notes.cm"
        home_lin = "/" + "home" + "/dev/repo"
        email_s = "alice" + "@" + "example.org"
        ip_s = "10.20" + ".30.40"
        emit_file = os.path.join(self.tmp, "should_not_exist.json")

        for label, bad_text in (
            ("mac_home", f"repro at {home_mac}"),
            ("linux_home", f"repro at {home_lin}"),
            ("email", f"contact {email_s}"),
            ("ipv4", f"connect to {ip_s}"),
        ):
            with self.subTest(kind=label):
                self.write_backlog([
                    ("B-001", "clean p1 item", "docs/README.md", "medium", "open", "F", "runtime", "P1", ""),
                    ("B-002", bad_text, "docs/README.md", "medium", "open", "F", "runtime", "P1", ""),
                ])
                with no_processes() as calls:
                    code, out, err = run_cli(["--root", self.root, "--emit-state", emit_file])
                self.assertEqual(code, 1)
                self.assertEqual(calls, [])
                self.assertEqual(out, "")
                self.assertIn("privacy abort", err)
                self.assertFalse(os.path.exists(emit_file))

        # Loopback IPv4 is allowed, and PUBLISH_AUDIT_TERMS triggers abort without leaking term.
        terms_file = os.path.join(self.tmp, "terms.txt")
        secret_term = "zorb" + "latt"
        with open(terms_file, "w", encoding="utf-8") as fh:
            fh.write(secret_term + "\n")
        self.write_backlog([
            ("B-001", "bind to 127.0.0.1 and 0.0.0.0", "docs/README.md", "low", "open", "F", "runtime", "P1", ""),
        ])
        with no_processes():
            code_ok, _, _ = run_cli(["--root", self.root], env_extra={"PUBLISH_AUDIT_TERMS": terms_file})
        self.assertEqual(code_ok, 0)

        self.write_backlog([
            ("B-001", f"about {secret_term} internal", "docs/README.md", "low", "open", "F", "runtime", "P1", ""),
        ])
        with no_processes():
            code_bad, out_bad, err_bad = run_cli(
                ["--root", self.root], env_extra={"PUBLISH_AUDIT_TERMS": terms_file}
            )
        self.assertEqual(code_bad, 1)
        self.assertEqual(out_bad, "")
        self.assertIn("TERMS hit in B-001", err_bad)
        self.assertNotIn(secret_term, err_bad)

    def test_7_done_rejected_parked_lifecycle(self):
        self.write_backlog([
            ("B-001", "done with issue", "s", "medium", "done", "F", "runtime", "P1", "landed"),
            ("B-002", "done no issue", "s", "medium", "done", "F", "runtime", "P1", ""),
            ("B-003", "rejected with issue", "s", "low", "rejected", "F", "codegen", "P1", "wontfix"),
            ("B-004", "rejected no issue", "s", "low", "rejected", "F", "codegen", "P1", ""),
            ("B-005", "parked with issue", "s", "medium", "parked", "F", "testing", "P1", "reopen: later"),
            ("B-006", "parked no issue", "s", "medium", "parked", "F", "testing", "P1", "reopen: later"),
        ])
        existing_file = os.path.join(self.tmp, "existing.json")
        state_out = os.path.join(self.tmp, "after.json")
        with open(existing_file, "w", encoding="utf-8") as fh:
            json.dump([
                {
                    "number": 10,
                    "title": "[B-001] done with issue",
                    "body": "old\n<!-- backlog:B-001 -->",
                    "state": "OPEN",
                    "labels": ["backlog", "area:runtime", "P1", "type:feature", "status:ready"],
                },
                {
                    "number": 20,
                    "title": "[B-003] rejected with issue",
                    "body": "old\n<!-- backlog:B-003 -->",
                    "state": "OPEN",
                    "labels": ["backlog", "area:codegen", "P1", "type:feature", "status:ready"],
                },
                {
                    "number": 30,
                    "title": "[B-005] parked with issue",
                    "body": "old\n<!-- backlog:B-005 -->",
                    "state": "OPEN",
                    "labels": ["backlog", "area:testing", "P1", "type:test", "status:ready"],
                },
            ], fh)

        with no_processes():
            code, out, err = run_cli([
                "--root", self.root, "--existing", existing_file,
                "--emit-state", state_out, "--train", "T70", "--json",
            ])
        self.assertEqual(code, 0, err)
        data = json.loads(out)
        self.assertEqual(data["writes"], 3)
        by_id = {op["id"]: op for op in data["ops"]}
        self.assertEqual(set(by_id.keys()), {"B-001", "B-003", "B-005"})
        self.assertEqual(by_id["B-001"]["action"], "close")
        self.assertIn("T70", by_id["B-001"]["comment"])
        self.assertEqual(by_id["B-003"]["action"], "close_not_planned")
        self.assertEqual(by_id["B-005"]["action"], "update")
        self.assertIn("status:parked", by_id["B-005"]["labels"])
        self.assertNotIn("status:ready", by_id["B-005"]["labels"])

        with open(state_out, encoding="utf-8") as fh:
            after = {iss["number"]: iss for iss in json.load(fh)}
        self.assertEqual(after[10]["state"], "closed")
        self.assertEqual(after[20]["state"], "closed")
        self.assertEqual(after[30]["state"], "open")
        self.assertIn("status:parked", after[30]["labels"])

        # Second dry-run on updated state plans 0 writes.
        with no_processes():
            code2, out2, _ = run_cli(["--root", self.root, "--existing", state_out, "--json"])
        self.assertEqual(code2, 0)
        self.assertEqual(json.loads(out2)["writes"], 0)

    def test_8_write_cap_100_and_max_writes_validation(self):
        rows = [
            (f"B-{i:03d}", f"item {i}", "docs/README.md", "medium", "open", "F", "runtime", "P1", "")
            for i in range(1, 121)
        ]
        self.write_backlog(rows)
        state_file = os.path.join(self.tmp, "batch1.json")

        with no_processes():
            code, out, err = run_cli(["--root", self.root, "--emit-state", state_file, "--json"])
        self.assertEqual(code, 0)
        data = json.loads(out)
        self.assertEqual(data["writes"], 100)
        self.assertEqual(len(data["ops"]), 100)
        self.assertEqual(data["capped_from"], 120)
        self.assertIn("capped at 100 writes", err)

        # Next run picks up only the remaining 20.
        with no_processes():
            code2, out2, err2 = run_cli(["--root", self.root, "--existing", state_file, "--json"])
        self.assertEqual(code2, 0, err2)
        data2 = json.loads(out2)
        self.assertEqual(data2["writes"], 20)
        self.assertIsNone(data2["capped_from"])

        # Reject --max-writes > 100 and < 0 with exit code 2.
        for bad in ("101", "-1"):
            with no_processes():
                bad_code, _, _ = run_cli(["--root", self.root, "--max-writes", bad])
            self.assertEqual(bad_code, 2)

    def test_9_apply_executes_gh_commands(self):
        self.write_backlog([
            ("B-001", "new open item", "s", "medium", "open", "F", "runtime", "P1", ""),
            ("B-002", "done item", "s", "medium", "done", "F", "runtime", "P1", ""),
            ("B-003", "rejected item", "s", "low", "rejected", "F", "codegen", "P1", ""),
        ])
        existing_payload = json.dumps([
            {"number": 5, "title": "[B-002] done item", "body": "<!-- backlog:B-002 -->", "state": "OPEN", "labels": []},
            {"number": 6, "title": "[B-003] rejected item", "body": "<!-- backlog:B-003 -->", "state": "OPEN", "labels": []},
        ])
        seen_cmds = []

        def fake_run(cmd, **kwargs):
            seen_cmds.append(cmd)
            if cmd[:3] == ["gh", "issue", "list"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=existing_payload, stderr="")
            if cmd[:3] == ["gh", "issue", "create"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="https://github.com/caiman-lang/caiman/issues/7\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        with mock.patch.object(subprocess, "run", side_effect=fake_run):
            code, out, err = run_cli([
                "--root", self.root, "--apply", "--repo", "caiman-lang/caiman", "--train", "T71",
            ])
        self.assertEqual(code, 0, err)
        self.assertEqual(len(seen_cmds), 4)
        self.assertEqual(seen_cmds[0][:3], ["gh", "issue", "list"])
        self.assertEqual(seen_cmds[1][:3], ["gh", "issue", "create"])
        self.assertIn("--repo", seen_cmds[1])
        self.assertEqual(seen_cmds[2][:4], ["gh", "issue", "close", "5"])
        self.assertIn("--comment", seen_cmds[2])
        self.assertEqual(seen_cmds[3][:4], ["gh", "issue", "close", "6"])
        self.assertIn("--reason", seen_cmds[3])
        self.assertIn("backlog_export (apply): 3 candidate rows, 3 writes", out)


if __name__ == "__main__":
    unittest.main(verbosity=1)
