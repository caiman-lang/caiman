#!/usr/bin/env python3
"""Tests for tools/labels_check.py and tools/labels_sync.py on .github/labels.yml. Stdlib only.

Lane 872 (E3), docs/plans/ENGINEERING_SYSTEM.md sections 1.3 and 7. labels_sync is only ever called with
--dry-run here, and every way to start a process is patched to fail the test if it is used.

Usage: python3 tools/test_labels.py
"""
import contextlib
import io
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import backlog_check  # noqa: E402
import labels_check  # noqa: E402
import labels_sync  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PLAN = os.path.join(ROOT, "docs", "plans", "ENGINEERING_SYSTEM.md")

CI_FULL_OLD = labels_check.entry_text("ci:full", "1d76db", "Adds the train-gate jobs to this PR.")


def real():
    return labels_check.read_text(labels_check.DEFAULT_PATH)


def run_main(fn, argv):
    out = io.StringIO()
    err = io.StringIO()
    code = 0
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = fn(argv)
        except SystemExit as exc:
            code = exc.code
    return code, out.getvalue()


@contextlib.contextmanager
def no_processes():
    calls = []

    def starter(name):
        def fail(*args, **kwargs):
            calls.append(name)
            raise AssertionError("a process was started: " + name)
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
        for module, name in targets:
            stack.enter_context(mock.patch.object(module, name, side_effect=starter(name)))
        yield calls


class RealFile(unittest.TestCase):
    def test_real_file_passes(self):
        self.assertEqual(labels_check.check(real()), [])
        code, out = run_main(labels_check.main, [])
        self.assertEqual(code, 0)
        self.assertEqual(out.splitlines()[-1], "LABELS: PASS 52 labels")

    def test_count_is_52_and_group_sum(self):
        entries, errors = labels_check.parse(real())
        self.assertEqual(errors, [])
        self.assertEqual(len(entries), 52)
        self.assertEqual(52, labels_check.TOTAL)
        self.assertEqual(sum(g[1] for g in labels_check.GROUPS), 52)
        self.assertEqual(tuple(g[1] for g in labels_check.GROUPS), (8, 15, 4, 4, 3, 7, 2, 4, 2, 3))
        for gname, size, _kind, _arg in labels_check.GROUPS:
            members = [e for e in entries if labels_check.group_of(e["name"]) == [gname]]
            self.assertEqual(len(members), size, msg=gname)
        for e in entries:
            self.assertEqual(len(labels_check.group_of(e["name"])), 1, msg=e["name"])

    def test_areas_equal_categories(self):
        entries, _ = labels_check.parse(real())
        areas = [e["name"][len("area:"):] for e in entries if e["name"].startswith("area:")]
        missing = [c for c in backlog_check.CATEGORIES if c not in areas]
        extra = [a for a in areas if a not in backlog_check.CATEGORIES]
        self.assertEqual(missing, [])
        self.assertEqual(extra, [])
        self.assertEqual(len(areas), 15)
        self.assertEqual(tuple(areas), tuple(backlog_check.CATEGORIES))

    def test_group_sizes_match_the_plan(self):
        if not os.path.exists(PLAN):
            self.skipTest("the plan file is absent")
        with open(PLAN, encoding="utf-8") as fh:
            lines = [ln for ln in fh.read().split("\n") if ln.startswith("Count: ")]
        self.assertEqual(len(lines), 1)
        nums = [int(x) for x in re.findall(r"\d+", lines[0])]
        self.assertEqual(nums[:-1], [g[1] for g in labels_check.GROUPS])
        self.assertEqual(nums[-1], 52)

    def test_descriptions_and_colors(self):
        entries, _ = labels_check.parse(real())
        for e in entries:
            self.assertTrue(1 <= len(e["description"]) <= 100, msg=e["name"])
            self.assertIsNotNone(re.fullmatch(r"[0-9a-f]{6}", e["color"]), msg=e["name"])
            if e["name"].startswith("area:"):
                self.assertEqual(e["color"], "5319e7", msg=e["name"])

    def test_labels_match_the_plan_table(self):
        if not os.path.exists(PLAN):
            self.skipTest("the plan file is absent")
        with open(PLAN, encoding="utf-8") as fh:
            text = fh.read()
        s11 = text.split("### 1.1 The set")[1].split("### 1.2 Rules")[0]
        plan_rows = []
        for ln in s11.splitlines():
            if ln.startswith("| `"):
                parts = [p.strip() for p in ln.strip("|").split("|")]
                if len(parts) == 3:
                    plan_rows.append((parts[0].strip("`"), parts[1].strip("`"), parts[2]))
                elif len(parts) == 2:
                    plan_rows.append((parts[0].strip("`"), "5319e7", parts[1]))
        entries, _ = labels_check.parse(real())
        yml_rows = [(e["name"], e["color"], e["description"]) for e in entries]
        self.assertEqual(yml_rows, plan_rows)


class SeededBadFiles(unittest.TestCase):
    def expect(self, case):
        seeds = {c: (bad, exp) for c, bad, exp in labels_check.seeded(real())}
        bad, exp = seeds[case]
        problems = labels_check.check(bad)
        self.assertTrue(problems, msg=problems)
        self.assertTrue(any(exp in p for p in problems), msg=problems)

    def test_duplicate_name(self):
        self.expect("duplicate-name")

    def test_bad_color(self):
        self.expect("bad-color")

    def test_description_101(self):
        self.expect("description-101")
        text = real()
        old = '"Documentation only."'
        self.assertIn(old, text)
        ok = text.replace(old, '"' + "x" * 100 + '"')
        self.assertEqual(labels_check.check(ok), [])

    def test_missing_area(self):
        self.expect("missing-area")

    def test_skip_label(self):
        self.expect("skip-label")

    def test_extra_area(self):
        self.expect("extra-area")

    def test_six_cases_exist(self):
        self.assertEqual([c for c, _, _ in labels_check.seeded(real())],
                         ["duplicate-name", "bad-color", "description-101", "missing-area", "skip-label",
                          "extra-area"])

    def test_self_test_exits_0(self):
        code, out = run_main(labels_check.main, ["--self-test"])
        self.assertEqual(code, 0)
        lines = out.splitlines()
        selftest = [ln for ln in lines if ln.startswith("self-test ")]
        self.assertEqual(len(selftest), 7)
        for ln in selftest:
            self.assertIn(": PASS", ln)
        self.assertEqual(lines[-1], "LABELS SELF-TEST: PASS 7 cases")


class OtherRules(unittest.TestCase):
    def assertProblem(self, text, sub):
        problems = labels_check.check(text)
        self.assertTrue(any(sub in p for p in problems), msg=problems)

    def test_no_ci_and_override_refused(self):
        self.assertProblem(real() + labels_check.entry_text("ci:no-ci", "1d76db", "x"),
                           "forbidden word 'no-ci'")
        self.assertProblem(real() + labels_check.entry_text("ci:Override-gate", "1d76db", "x"),
                           "forbidden word 'override'")
        self.assertProblem(real() + labels_check.entry_text("ci:SKIP", "1d76db", "x"),
                           "forbidden word 'skip'")

    def test_uppercase_color_and_hash_refused(self):
        text = real()
        self.assertIn('"d73a4a"', text)
        self.assertProblem(text.replace('"d73a4a"', '"D73A4A"'), "bad color")
        self.assertProblem(text.replace('"d73a4a"', '"#d73a4"'), "bad color")

    def test_empty_description_refused(self):
        text = real()
        self.assertIn('"Documentation only."', text)
        self.assertProblem(text.replace('"Documentation only."', '""'), "empty description")

    def test_label_outside_every_group(self):
        self.assertProblem(real() + labels_check.entry_text("misc", "ededed", "x"), "belongs to 0 groups")

    def test_was_collides_with_current_name(self):
        text = real()
        self.assertIn(CI_FULL_OLD, text)
        bad = text.replace(CI_FULL_OLD, labels_check.entry_text(
            "ci:full", "1d76db", "Adds the train-gate jobs to this PR.", was="ci:windows"))
        self.assertProblem(bad, "'was' name 'ci:windows' is a current label name")
        ok = text.replace(CI_FULL_OLD, labels_check.entry_text(
            "ci:full", "1d76db", "Adds the train-gate jobs to this PR.", was="ci:all"))
        self.assertEqual(labels_check.check(ok), [])
        entries, _ = labels_check.parse(ok)
        full = [e for e in entries if e["name"] == "ci:full"][0]
        self.assertEqual(full["was"], "ci:all")

    def test_duplicate_name_differs_only_in_case(self):
        self.assertProblem(real() + labels_check.entry_text("Type:Bug", "d73a4a", "x"), "belongs to 0 groups")
        text = real() + labels_check.entry_text("BACKLOG", "bfdadc", "x")
        self.assertProblem(text, "belongs to 0 groups")
        self.assertProblem(text, "duplicate name")

    def test_name_leading_dash_and_whitespace_refused(self):
        self.assertProblem(real() + labels_check.entry_text("-bad", "ededed", "x"), "starts with '-'")
        self.assertProblem(real() + labels_check.entry_text(" P0", "b60205", "x"), "space at one end")

    def test_was_edge_cases(self):
        text = real()
        self.assertIn(CI_FULL_OLD, text)
        self.assertProblem(
            text.replace(CI_FULL_OLD, labels_check.entry_text("ci:full", "1d76db", "d", was="")),
            "bad 'was' name")
        self.assertProblem(
            text.replace(CI_FULL_OLD, labels_check.entry_text("ci:full", "1d76db", "d", was="ci:full")),
            "'was' is the label's own name")
        ci_win_old = labels_check.entry_text("ci:windows", "1d76db", "Adds the Windows jobs to this PR.")
        self.assertIn(ci_win_old, text)
        dup_was = text.replace(CI_FULL_OLD, labels_check.entry_text("ci:full", "1d76db", "d", was="ci:old"))
        dup_was = dup_was.replace(ci_win_old, labels_check.entry_text("ci:windows", "1d76db", "d", was="CI:OLD"))
        self.assertProblem(dup_was, "already used at line")


class Parser(unittest.TestCase):
    def test_off_subset_lines_refused(self):
        bad_lines = [
            '- name: type:unquoted',
            "- name: 'single'",
            '  color: d73a4a',
            '  colour: "d73a4a"',
            '    description: "deeper indent"',
            '- name: "a" # inline comment',
            '- {name: "a", color: "ededed"}',
            '---',
            '  description: "bad \\n escape"',
            '- name: "trailing space" ',
            '\t- name: "tab"',
        ]
        for bad in bad_lines:
            with self.subTest(line=bad):
                text = real() + bad + "\n"
                entries, errors = labels_check.parse(text)
                self.assertGreaterEqual(len(errors), 1)
                self.assertTrue(errors[0].startswith("line %d: " % (real().count("\n") + 1)), msg=errors)
                self.assertEqual(labels_check.check(text), errors)

    def test_escapes_round_trip(self):
        t = labels_check.entry_text('a "q" \\ b', "ededed", "d")
        entries, errors = labels_check.parse(t)
        self.assertEqual(errors, [])
        self.assertEqual(entries[0]["name"], 'a "q" \\ b')

    def test_entry_shape_errors(self):
        _, errors = labels_check.parse('- name: "x"\n  color: "ededed"\n')
        self.assertTrue(any("has no 'description'" in e for e in errors), msg=errors)
        _, errors = labels_check.parse('  color: "ededed"\n')
        self.assertTrue(any("before the first" in e for e in errors), msg=errors)
        _, errors = labels_check.parse('- name: "x"\n  color: "ededed"\n  color: "ededed"\n')
        self.assertTrue(any("given twice" in e for e in errors), msg=errors)
        _, errors = labels_check.parse('- name: "x"\n  description: "d"\n  color: "ededed"\n')
        self.assertTrue(any("out of order" in e for e in errors), msg=errors)

    def test_crlf_refused(self):
        self.assertTrue(labels_check.parse(real().replace("\n", "\r\n"))[1])

    def test_cli_exit_codes(self):
        code, _ = run_main(labels_check.main, ["--file", os.path.join(tempfile.gettempdir(),
                                                                      "no_such_labels_file.yml")])
        self.assertEqual(code, 2)
        code, _ = run_main(labels_check.main, ["--bogus"])
        self.assertEqual(code, 2)
        bad = labels_check.seeded(real())[1][1]
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "bad.yml")
            with open(path, "w", encoding="utf-8", newline="") as fh:
                fh.write(bad)
            code, out = run_main(labels_check.main, ["--file", path])
        self.assertEqual(code, 1)
        lines = out.splitlines()
        self.assertTrue(any(ln.startswith("labels_check: ") for ln in lines))
        self.assertRegex(lines[-1], r"^LABELS: FAIL \d+ problems$")


class Sync(unittest.TestCase):
    def test_dry_run_one_create_per_label_and_no_process(self):
        with no_processes() as calls:
            code, out = run_main(labels_sync.main, ["--dry-run"])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        creates = [ln for ln in lines if ln.startswith("gh label create ")]
        self.assertEqual(len(creates), 52)
        entries, _ = labels_check.parse(real())
        self.assertEqual([shlex.split(ln)[3] for ln in creates], [e["name"] for e in entries])
        for ln in creates:
            self.assertTrue(ln.endswith(" --force"), msg=ln)
        self.assertFalse(any(ln.startswith("gh label delete ") or ln.startswith("gh label edit ")
                             for ln in lines))
        self.assertEqual(sum(1 for ln in lines if ln.startswith("#")), 1)
        self.assertEqual(shlex.split(creates[0]), ["gh", "label", "create", "type:bug", "--color", "d73a4a",
                                                   "--description", "A wrong result, a crash, a leak or a build failure.",
                                                   "--force"])

    def test_dry_run_with_existing_renames_and_deletes(self):
        text = real()
        self.assertIn(CI_FULL_OLD, text)
        renamed_text = text.replace(CI_FULL_OLD, labels_check.entry_text(
            "ci:full", "1d76db", "Adds the train-gate jobs to this PR.", was="ci:all"))
        existing = [{"name": "bug"}, {"name": "ci:all"}, {"name": "Backlog"}, {"name": "wontfix"},
                    {"name": "type:bug"}]
        with tempfile.TemporaryDirectory() as tmp:
            f = os.path.join(tmp, "labels.yml")
            ex = os.path.join(tmp, "existing.json")
            with open(f, "w", encoding="utf-8", newline="") as fh:
                fh.write(renamed_text)
            with open(ex, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(existing))
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, ["--dry-run", "--file", f, "--existing", ex])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        self.assertEqual(lines[0], "gh label edit ci:all --name ci:full")
        self.assertTrue(all(ln.startswith("gh label create ") for ln in lines[1:53]))
        self.assertEqual(lines[-2:], ["gh label delete bug --yes", "gh label delete wontfix --yes"])
        self.assertEqual(len(lines), 55)
        self.assertFalse(any(ln.startswith("#") for ln in lines))

    def test_existing_accepts_a_plain_list_of_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            ex = os.path.join(tmp, "existing.json")
            with open(ex, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(["bug", "help wanted"]))
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, ["--dry-run", "--existing", ex])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        self.assertEqual(len(lines), 53)
        self.assertEqual(sum(1 for ln in lines if ln.startswith("gh label create ")), 52)
        self.assertEqual(lines[-1], "gh label delete bug --yes")

    def test_rename_skipped_when_old_is_absent_or_new_exists(self):
        entries = [{"name": "ci:full", "color": "1d76db", "description": "d", "was": "ci:all"}]
        create = ["gh", "label", "create", "ci:full", "--color", "1d76db", "--description", "d", "--force"]
        self.assertEqual(labels_sync.plan(entries, []), [create])
        self.assertEqual(labels_sync.plan(entries, ["ci:all", "ci:full"]),
                         [create, ["gh", "label", "delete", "ci:all", "--yes"]])
        self.assertEqual(labels_sync.plan(entries, None), [create])

    def test_refuses_a_bad_labels_file(self):
        bad = labels_check.seeded(real())[4][1]
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "bad.yml")
            with open(path, "w", encoding="utf-8", newline="") as fh:
                fh.write(bad)
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, ["--dry-run", "--file", path])
        self.assertEqual(code, 1)
        self.assertFalse(any(ln.startswith("gh ") for ln in out.splitlines()))
        self.assertIn("refused", out)
        self.assertEqual(calls, [])

    def test_existing_without_dry_run_is_a_usage_error(self):
        with no_processes() as calls:
            code, _ = run_main(labels_sync.main, ["--existing", "x.json"])
        self.assertEqual(code, 2)
        self.assertEqual(calls, [])

    def test_bad_existing_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            not_list = os.path.join(tmp, "obj.json")
            with open(not_list, "w", encoding="utf-8") as fh:
                fh.write(json.dumps({"name": "x"}))
            code, _ = run_main(labels_sync.main, ["--dry-run", "--existing", not_list])
            self.assertEqual(code, 2)
            empty_str = os.path.join(tmp, "empty_str.json")
            with open(empty_str, "w", encoding="utf-8") as fh:
                fh.write(json.dumps([""]))
            code, _ = run_main(labels_sync.main, ["--dry-run", "--existing", empty_str])
            self.assertEqual(code, 2)
            empty_obj = os.path.join(tmp, "empty_obj.json")
            with open(empty_obj, "w", encoding="utf-8") as fh:
                fh.write(json.dumps([{"name": "   "}]))
            code, _ = run_main(labels_sync.main, ["--dry-run", "--existing", empty_obj])
            self.assertEqual(code, 2)
            bad_json = os.path.join(tmp, "bad.json")
            with open(bad_json, "w", encoding="utf-8") as fh:
                fh.write("{not json")
            code, _ = run_main(labels_sync.main, ["--dry-run", "--existing", bad_json])
            self.assertEqual(code, 2)
            code, _ = run_main(labels_sync.main, ["--dry-run", "--existing",
                                                  os.path.join(tmp, "missing.json")])
            self.assertEqual(code, 2)

    def test_dry_run_default_github_labels_cut_prep_snapshot(self):
        default_github_labels = [
            {"name": "bug"},
            {"name": "documentation"},
            {"name": "duplicate"},
            {"name": "enhancement"},
            {"name": "good first issue"},
            {"name": "help wanted"},
            {"name": "invalid"},
            {"name": "question"},
            {"name": "wontfix"},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            ex = os.path.join(tmp, "default_labels.json")
            with open(ex, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(default_github_labels))
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, ["--dry-run", "--existing", ex])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        edits = [ln for ln in lines if ln.startswith("gh label edit ")]
        creates = [ln for ln in lines if ln.startswith("gh label create ")]
        deletes = [ln for ln in lines if ln.startswith("gh label delete ")]
        self.assertEqual(edits, [])
        self.assertEqual(len(creates), 52)
        self.assertEqual(deletes, [
            "gh label delete bug --yes",
            "gh label delete documentation --yes",
            "gh label delete duplicate --yes",
            "gh label delete enhancement --yes",
            "gh label delete invalid --yes",
            "gh label delete question --yes",
            "gh label delete wontfix --yes",
        ])
        self.assertFalse(any("good first issue" in ln for ln in deletes))
        self.assertFalse(any("help wanted" in ln for ln in deletes))
        self.assertEqual(len(lines), 59)

    def test_dry_run_idempotent_existing_snapshot(self):
        entries, _ = labels_check.parse(real())
        existing = [{"name": e["name"]} for e in entries]
        with tempfile.TemporaryDirectory() as tmp:
            ex = os.path.join(tmp, "synced.json")
            with open(ex, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(existing))
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, ["--dry-run", "--existing", ex])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        self.assertEqual(len(lines), 52)
        self.assertTrue(all(ln.startswith("gh label create ") for ln in lines))

    def test_dry_run_with_repo_flag(self):
        text = real()
        renamed_text = text.replace(CI_FULL_OLD, labels_check.entry_text(
            "ci:full", "1d76db", "Adds the train-gate jobs to this PR.", was="ci:all"))
        with tempfile.TemporaryDirectory() as tmp:
            f = os.path.join(tmp, "labels.yml")
            ex = os.path.join(tmp, "existing.json")
            with open(f, "w", encoding="utf-8", newline="") as fh:
                fh.write(renamed_text)
            with open(ex, "w", encoding="utf-8") as fh:
                fh.write(json.dumps(["Good First Issue", "CI:ALL", "BUG"]))
            with no_processes() as calls:
                code, out = run_main(labels_sync.main, [
                    "--dry-run", "--file", f, "--existing", ex, "--repo", "caiman-lang/caiman"])
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        lines = out.splitlines()
        self.assertEqual(lines[0], "gh label edit CI:ALL --name ci:full --repo caiman-lang/caiman")
        self.assertTrue(all(ln.startswith("gh label create ") and ln.endswith(" --repo caiman-lang/caiman")
                            for ln in lines[1:53]))
        self.assertEqual(lines[-1], "gh label delete BUG --yes --repo caiman-lang/caiman")
        self.assertEqual(len(lines), 54)

    def test_bad_repo_flag_is_usage_error(self):
        for bad in ("", "noslash", "-bad/repo", "owner/repo with space"):
            with self.subTest(repo=bad):
                with no_processes() as calls:
                    code, _ = run_main(labels_sync.main, ["--dry-run", "--repo", bad])
                self.assertEqual(code, 2)
                self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
