#!/usr/bin/env python3
"""Tests of the pure parts of tools/std_mutate.py: file filter, untested skip, equivalence filter, merge, line check (lane 367, B-872)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import std_mutate as sm  # noqa: E402

TESTS = {
    "std1_data_01": {"file": "a.cm", "expect": "ok", "calls": {"f", "g"}},
    "std1_data_02": {"file": "b.cm", "expect": "compile", "calls": {"h"}},
    "std1_data_03": {"file": "c.cm", "expect": "run boom", "calls": {"k"}},
    "std1_data_04": {"file": "d.cm", "expect": "c-only ok", "calls": {"m"}},
}


class FileFilter(unittest.TestCase):
    def test_none_keeps_every_piece(self):
        self.assertTrue(sm.in_files({"file": "std/data.cm"}, None))

    def test_named_files_only(self):
        files = {"std/data.cm", "std/io.cm"}
        self.assertTrue(sm.in_files({"file": "std/io.cm"}, files))
        self.assertFalse(sm.in_files({"file": "std/text.cm"}, files))

    def test_parse_files_splits_and_strips(self):
        self.assertEqual(sm.parse_files("std/data.cm, std/io.cm"), {"std/data.cm", "std/io.cm"})
        self.assertIsNone(sm.parse_files(None))


class Untested(unittest.TestCase):
    def test_users_are_programs_that_call_the_function_with_a_runnable_expect(self):
        self.assertEqual([t["file"] for t in sm.users_of("f", TESTS)], ["a.cm"])
        self.assertEqual([t["file"] for t in sm.users_of("k", TESTS)], ["c.cm"])
        self.assertEqual([t["file"] for t in sm.users_of("m", TESTS)], ["d.cm"])

    def test_a_compile_only_caller_is_not_a_user(self):
        self.assertEqual(sm.users_of("h", TESTS), [])

    def test_no_caller_means_untested(self):
        self.assertEqual(sm.users_of("nobody", TESTS), [])


class Equivalence(unittest.TestCase):
    SURV = [(5, "while i <= n {", "<= -> <"), (9, "let x = a + 1;", "+ -> -")]
    EQUIV = {"std.data.f": [{"text": "while i <= n {", "label": "<= -> <", "why": "the body is a no-op at i == n."}]}

    def test_matching_survivor_moves_to_equivalent(self):
        surv, eq = sm.classify("std.data.f", self.SURV, self.EQUIV)
        self.assertEqual([s["line"] for s in surv], [9])
        self.assertEqual([e["line"] for e in eq], [5])
        self.assertEqual(eq[0]["text"], "while i <= n {")

    def test_other_piece_is_not_touched(self):
        surv, eq = sm.classify("std.data.g", self.SURV, self.EQUIV)
        self.assertEqual(len(surv), 2)
        self.assertEqual(eq, [])

    def test_text_and_label_must_both_match(self):
        equiv = {"std.data.f": [{"text": "while i <= n {", "label": "<= -> >", "why": "x"}]}
        surv, eq = sm.classify("std.data.f", self.SURV, equiv)
        self.assertEqual(len(surv), 2)
        equiv = {"std.data.f": [{"text": "while i < n {", "label": "<= -> <", "why": "x"}]}
        surv, eq = sm.classify("std.data.f", self.SURV, equiv)
        self.assertEqual(len(surv), 2)

    def test_line_shift_does_not_break_the_match(self):
        shifted = [(55, "while i <= n {", "<= -> <")]
        surv, eq = sm.classify("std.data.f", shifted, self.EQUIV)
        self.assertEqual((len(surv), len(eq)), (0, 1))

    def test_strings_match_the_old_format(self):
        self.assertEqual(sm.fmt([{"line": 5, "text": "t", "label": "<= -> <"}]), ["line 5: <= -> <"])


class Merge(unittest.TestCase):
    def test_entries_out_of_scope_are_kept_and_in_scope_replaced(self):
        old = {"std.data.a": {"killed": 1}, "std.io.b": {"killed": 2}, "std.data.gone": {"killed": 3}}
        new = {"std.data.a": {"killed": 9}}
        out = sm.merge_record(old, new, lambda i: i.startswith("std.data."))
        self.assertEqual(out, {"std.data.a": {"killed": 9}, "std.io.b": {"killed": 2}})

    def test_untested_piece_in_scope_loses_its_entry(self):
        out = sm.merge_record({"std.data.a": {"killed": 1}}, {}, lambda i: i == "std.data.a")
        self.assertEqual(out, {})


class LineCheck(unittest.TestCase):
    LINES = ["fn f(n: int) -> int {", "    let a = n + 1;", "    return a;", "}"]

    def rec(self, **kw):
        base = {"mutants": 1, "invalid": 0, "killed": 0, "tests_run": 1, "survived": [], "survived_at": [], "equivalent": [], "equivalent_at": []}
        base.update(kw)
        return base

    def run_check(self, record, equiv, mutants=None, tested=None):
        return sm.check_record(record, equiv, {"std.data.f"}, lambda i: self.LINES,
                               lambda i: mutants if mutants is not None else [(2, "let a = n + 1;", "+ -> -")], tested or {"std.data.f"})

    def test_current_citation_passes(self):
        r = {"std.data.f": self.rec(survived=["line 2: + -> -"], survived_at=[{"line": 2, "text": "let a = n + 1;", "label": "+ -> -"}])}
        self.assertEqual(self.run_check(r, {}), [])

    def test_moved_line_is_stale(self):
        r = {"std.data.f": self.rec(survived=["line 3: + -> -"], survived_at=[{"line": 3, "text": "let a = n + 1;", "label": "+ -> -"}])}
        self.assertTrue(any("stale citation" in p for p in self.run_check(r, {})))

    def test_line_beyond_the_file_is_stale(self):
        r = {"std.data.f": self.rec(survived=["line 99: + -> -"], survived_at=[{"line": 99, "text": "x", "label": "+ -> -"}])}
        self.assertTrue(any("stale citation" in p for p in self.run_check(r, {})))

    def test_old_format_survivor_without_survived_at_fails(self):
        r = {"std.data.f": self.rec(survived=["line 2: + -> -"], survived_at=[])}
        self.assertTrue(any("old format" in p for p in self.run_check(r, {})))

    def test_equivalent_entry_is_checked_like_a_survivor(self):
        r = {"std.data.f": self.rec(equivalent=["line 3: + -> -"], equivalent_at=[{"line": 3, "text": "let a = n + 1;", "label": "+ -> -"}])}
        self.assertTrue(any("stale citation" in p for p in self.run_check(r, {})))

    def test_sidecar_entry_without_a_mutant_is_a_stale_equivalent(self):
        eq = {"std.data.f": [{"text": "let a = n + 1;", "label": "+ -> -", "why": "w"}]}
        self.assertEqual(self.run_check({"std.data.f": self.rec()}, eq), [])
        eq = {"std.data.f": [{"text": "let a = n + 7;", "label": "+ -> -", "why": "w"}]}
        self.assertTrue(any("stale equivalent" in p for p in self.run_check({"std.data.f": self.rec()}, eq)))

    def test_sidecar_entry_for_a_piece_outside_the_files_is_ignored(self):
        eq = {"std.text.z": [{"text": "q", "label": "+ -> -", "why": "w"}]}
        self.assertEqual(self.run_check({"std.data.f": self.rec()}, eq), [])

    def test_tested_piece_without_an_entry_is_missing(self):
        self.assertTrue(any("missing entry" in p for p in self.run_check({}, {})))


if __name__ == "__main__":
    unittest.main()
