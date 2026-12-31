#!/usr/bin/env python3
"""Tests of tools/matrix_universe.py and tools/matrix_gen.py (lane 040 C1 and C3): universe extraction, deterministic output,
the seeded gate cases (a new untested rule fails; deleting a test raises the ratchet; filling a cell lowers it)."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import matrix_gen as mg  # noqa: E402
import matrix_universe as mu  # noqa: E402

CAL = """# calculus
**R-MAT-1** a match takes patterns.
**R-MAT-2** exhaustive.
**R-FLT-1 to R-FLT-3, R-TXT-1** lane 044 rules.
Mentioned in prose only: R-ZZZ-9.
"""
ERR = """# codes
| Code | Rule | Meaning |
| E1402 | R-MAT-1 | unknown variant |
| E1407 | R-MAT-2 | not exhaustive |
| E9999 | R-FLT-2, R-FLT-3 | float thing |
"""


def rec(unit, kind="compile_fail", verdict="pass", codes=(), engine="front-end", reached=()):
    f = unit.split(":")[0]
    return {"unit": unit, "file": f, "line": 1, "name": os.path.basename(f)[:-3], "kind": kind, "engine": engine,
            "verdict": verdict, "reached": list(reached), "codes": list(codes)}


class Universe(unittest.TestCase):
    def test_ranges_expand_and_prose_mentions_do_not_count(self):
        r = mu.parse_rules(CAL)
        self.assertEqual(r, {"R-MAT-1", "R-MAT-2", "R-FLT-1", "R-FLT-2", "R-FLT-3", "R-TXT-1"})

    def test_codes_map_to_rules(self):
        c = mu.parse_codes(ERR)
        self.assertEqual(c["E9999"], ["R-FLT-2", "R-FLT-3"])
        self.assertEqual(len(c), 3)

    def test_real_repository_counts(self):
        u = mu.load()
        self.assertGreaterEqual(len(u["rules"]), 138)
        self.assertGreaterEqual(len(u["codes"]), 95)  # 99 after lane 239 merged E0302 and E0804 and removed E0604
        for code, rules in u["codes"].items():
            for r in rules:
                self.assertIn(r, u["rules"], "%s names %s which the calculus does not define" % (code, r))

    def test_real_repository_emits_the_lint_size_codes(self):
        # lane 239: lint_size.rs writes its codes as digit strings, so E1601 to E1605 come from its `=> "16dd"` arms
        emitted = mg.emitted_codes(mu.root_default())
        for code in ("E1601", "E1602", "E1603", "E1604", "E1605"):
            self.assertIn(code, emitted)


class Gate(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        for d in ("docs/spec", "prototype/tests", "prototype/src", "tools"):
            os.makedirs(os.path.join(self.root, d))
        self.write("docs/spec/CORE_CALCULUS.md", CAL)
        self.write("docs/spec/ERROR_CODES.md", ERR)
        self.write("prototype/src/rule_tests.rs", "")
        self.index([rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
                    rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"])])

    def tearDown(self):
        shutil.rmtree(self.root)

    def write(self, rel, text):
        with open(os.path.join(self.root, rel), "w") as f:
            f.write(text)

    def index(self, recs):
        self.write(mg.INDEX, "".join(json.dumps(r, sort_keys=True) + "\n" for r in recs))

    def baseline(self):
        mg.update_baseline(self.root, mg.evaluate(self.root))

    def test_codes_of_passing_compile_fail_units_fill_unit_and_compile_fail(self):
        ev = mg.evaluate(self.root)
        self.assertTrue({"unit", "compile_fail"} <= ev["rules"]["R-MAT-1"])
        self.assertTrue(ev["codes"]["E1402"])
        self.assertFalse(ev["codes"]["E9999"])
        self.assertEqual(ev["rules"]["R-FLT-1"], set())

    def test_a_failing_unit_fills_nothing(self):
        self.index([rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"], verdict="fail")])
        ev = mg.evaluate(self.root)
        self.assertEqual(ev["rules"]["R-MAT-1"], set())
        self.assertFalse(ev["codes"]["E1402"])

    def test_engines_that_disagree_fill_nothing(self):
        a = rec("prototype/tests/testing/rules/mat_3_ok_z.cm:5", kind="test", engine="interp")
        b = dict(a, engine="c")
        self.index([a, b])
        self.write(mg.INDEX, "".join(json.dumps(dict(r, agree=False), sort_keys=True) + "\n" for r in (a, b)))
        self.assertEqual(mg.passing_units(mg.load_index(self.root)), {})
        self.write(mg.INDEX, "".join(json.dumps(dict(r, agree=True), sort_keys=True) + "\n" for r in (a, b)))
        self.assertEqual(len(mg.passing_units(mg.load_index(self.root))), 1)

    def test_matrix_is_deterministic(self):
        a = mg.render(self.root, mg.evaluate(self.root))
        b = mg.render(self.root, mg.evaluate(self.root))
        self.assertEqual(a, b)

    def test_new_untested_rule_is_blocking(self):
        self.baseline()
        self.assertEqual(mg.gate(self.root)[0], [])
        self.write("docs/spec/CORE_CALCULUS.md", CAL + "**R-MAT-3** a brand new rule.\n")
        blocking, _ = mg.gate(self.root)
        self.assertTrue(any("new rule id R-MAT-3 has no unit test" in b for b in blocking), blocking)

    def test_new_rule_with_a_unit_test_passes_the_delta_rule(self):
        self.baseline()
        self.write("docs/spec/CORE_CALCULUS.md", CAL + "**R-MAT-3** a brand new rule.\n")
        self.index([rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
                    rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"]),
                    rec("prototype/tests/testing/rules/mat_3_ok_z.cm:5", kind="test", engine="interp")])
        blocking, _ = mg.gate(self.root)
        self.assertEqual(blocking, [])

    def test_new_error_code_without_an_assertion_is_blocking(self):
        self.baseline()
        self.write("docs/spec/ERROR_CODES.md", ERR + "| E1408 | R-MAT-2 | another |\n")
        blocking, _ = mg.gate(self.root)
        self.assertTrue(any("new error code E1408" in b for b in blocking), blocking)

    def test_deleting_a_test_raises_the_ratchet(self):
        self.baseline()
        self.index([rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"])])
        blocking, _ = mg.gate(self.root)
        self.assertTrue(any(b.startswith("ratchet: rule|R-MAT-2|unit") for b in blocking), blocking)
        self.assertTrue(any(b.startswith("ratchet: code|E1407|asserted") for b in blocking), blocking)

    def test_filling_a_cell_lowers_the_count_and_passes(self):
        self.baseline()
        before = len(mg.empties(mg.evaluate(self.root)))
        self.index([rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
                    rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"]),
                    rec("prototype/tests/testing/compile/rules/flt_2_fail_z.cm:1", codes=["E9999"])])
        self.assertEqual(mg.gate(self.root)[0], [])
        self.assertLess(len(mg.empties(mg.evaluate(self.root))), before)

    def test_update_refuses_to_raise_the_count(self):
        self.baseline()
        self.index([])
        with self.assertRaises(SystemExit):
            mg.update_baseline(self.root, mg.evaluate(self.root))

    def test_a_rebase_brings_new_ids_under_the_ratchet(self):
        # lane 361 (B-889): ids added after the baseline are outside the ratchet; --update-baseline re-bases them without
        # the raise override, and from then on deleting their test is a ratchet hit
        self.baseline()
        data = "// core: id=std.data.tx_parse_int cost=O1 alloc=no syscalls=0 hot=none\nfn tx_parse_int(x: Int): Int {\n    return x;\n}\n"
        os.makedirs(os.path.join(self.root, "std"))
        self.write("std/data.cm", data)
        reach = rec("prototype/tests/testing/rules/mat_1_ok_a.cm:4", kind="test", engine="interp", reached=["tx_parse_int"])
        mat = [rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
               rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"])]
        self.index(mat + [reach])
        before = json.load(open(os.path.join(self.root, mg.BASELINE)))
        self.assertNotIn("std.data.tx_parse_int", before["universe"]["core"])
        self.assertEqual(mg.gate(self.root)[0], [])  # outside the universe: only the delta rule applies
        mg.update_baseline(self.root, mg.evaluate(self.root))  # no force: new ids only
        after = json.load(open(os.path.join(self.root, mg.BASELINE)))
        self.assertNotIn("raised_because", after)
        self.assertIn("std.data.tx_parse_int", after["universe"]["core"])
        self.assertNotIn("core|std.data.tx_parse_int|unit", after["empty"])
        self.assertEqual(mg.gate(self.root)[0], [])
        self.index(mat)  # the unit test of the piece the re-base added is deleted
        blocking, _ = mg.gate(self.root)
        self.assertTrue(any(b.startswith("ratchet: core|std.data.tx_parse_int|unit") for b in blocking), blocking)
        out = subprocess.run([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "matrix_gen.py"),
                              "--check", "--root", self.root], capture_output=True, text=True)
        self.assertEqual(out.returncode, 1, out.stdout + out.stderr)
        self.assertIn("BLOCKING: ratchet: core|std.data.tx_parse_int|unit", out.stdout)

    def test_removing_a_rule_from_the_calculus_is_not_a_regression(self):
        self.baseline()
        self.write("docs/spec/CORE_CALCULUS.md", CAL.replace("**R-MAT-2** exhaustive.\n", ""))
        self.write("docs/spec/ERROR_CODES.md", ERR.replace("| E1407 | R-MAT-2 | not exhaustive |\n", ""))
        self.assertEqual(mg.gate(self.root)[0], [])


class Selectors(unittest.TestCase):
    """The runner selectors (lane 144 R1): `--select KIND VALUE` and `--changed-units` on a fixture repository."""
    DATA = "fn helper_a(): Int {\n    return 1;\n}\n// core: id=std.data.tx_parse_int cost=O1 alloc=no syscalls=0 hot=none\nfn tx_parse_int(x: Int): Int {\n    return x;\n}\n"
    UNITS = {
        "rule_ok": "prototype/tests/testing/rules/mat_1_ok_a.cm:4",
        "rule_fail": "prototype/tests/testing/rules/mat_1_ok_a.cm:9",
        "mat2": "prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1",
        "tagged": "prototype/tests/testing/misc/tagged.cm:3",
        "plain": "prototype/tests/testing/misc/plain_x.cm:1",
    }

    def setUp(self):
        self.root = tempfile.mkdtemp()
        for d in ("docs/spec", "prototype/tests", "std", "tools", "prototype/tests/testing/misc"):
            os.makedirs(os.path.join(self.root, d))
        self.write("docs/spec/CORE_CALCULUS.md", CAL)
        self.write("docs/spec/ERROR_CODES.md", ERR)
        self.write("std/data.cm", self.DATA)
        self.write("prototype/tests/testing/misc/tagged.cm", "// rule: R-MAT-2\n\n\n")
        u = self.UNITS
        self.write(mg.INDEX, "".join(json.dumps(r, sort_keys=True) + "\n" for r in [
            rec(u["rule_ok"], kind="test", engine="interp", reached=["tx_parse_int"]),
            rec(u["rule_ok"], kind="test", engine="c", reached=["tx_parse_int"]),
            rec(u["rule_fail"], kind="test", engine="interp", verdict="fail", reached=["tx_parse_int"]),
            rec(u["mat2"], codes=["E1407"]),
            rec(u["tagged"], kind="test", engine="interp"),
            rec(u["plain"], codes=["E1402"]),
        ]))

    def tearDown(self):
        shutil.rmtree(self.root)

    def write(self, rel, text):
        with open(os.path.join(self.root, rel), "w") as f:
            f.write(text)

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"] + list(args),
                       cwd=self.root, check=True, capture_output=True)

    def init_repo(self):
        self.git("init", "-q")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "base")

    def test_piece_by_id_or_function_name_selects_every_verdict_that_reaches_it(self):
        want = sorted([self.UNITS["rule_ok"], self.UNITS["rule_fail"]])
        self.assertEqual(mg.select_units(self.root, "piece", "std.data.tx_parse_int"), want)
        self.assertEqual(mg.select_units(self.root, "piece", "tx_parse_int"), want)

    def test_rule_selects_by_file_stem_and_header_tag(self):
        self.assertEqual(mg.select_units(self.root, "rule", "R-MAT-1"), sorted([self.UNITS["rule_ok"], self.UNITS["rule_fail"]]))
        self.assertEqual(mg.select_units(self.root, "rule", "R-MAT-2"), sorted([self.UNITS["mat2"], self.UNITS["tagged"]]))

    def test_code_selects_compile_fail_units_that_carry_it(self):
        self.assertEqual(mg.select_units(self.root, "code", "E1402"), [self.UNITS["plain"]])
        self.assertEqual(mg.select_units(self.root, "code", "E1407"), [self.UNITS["mat2"]])

    def test_unknown_values_are_errors_with_the_valid_list(self):
        with self.assertRaises(ValueError) as c:
            mg.select_units(self.root, "rule", "R-NOPE-1")
        self.assertIn("unknown rule `R-NOPE-1`; valid values: R-FLT-1", str(c.exception))
        with self.assertRaises(ValueError) as c:
            mg.select_units(self.root, "piece", "parse_nope")
        self.assertIn("unknown piece `parse_nope`", str(c.exception))
        with self.assertRaises(ValueError):
            mg.select_units(self.root, "code", "E7777")

    def test_command_line_exit_codes_and_values(self):
        helper = os.path.join(os.path.dirname(os.path.abspath(mg.__file__)), "matrix_gen.py")
        run = lambda *a: subprocess.run([sys.executable, "-I", helper, "--root", self.root] + list(a), capture_output=True, text=True)
        bad = run("--select", "rule", "R-NOPE-1")
        self.assertEqual(bad.returncode, 2)
        self.assertIn("unknown rule `R-NOPE-1`", bad.stderr)
        ok = run("--select", "code", "E1407")
        self.assertEqual((ok.returncode, ok.stdout.split()), (0, [self.UNITS["mat2"]]))
        self.assertIn("E1402", run("--values", "code").stdout.split())
        self.assertIn("std.data.tx_parse_int", run("--values", "piece").stdout.split())

    def test_changed_units_map_a_hunk_to_its_piece_and_rule_and_other_changes_to_files(self):
        self.init_repo()
        self.write("std/data.cm", self.DATA.replace("return x;", "return x + 0;"))  # inside tx_parse_int
        self.write("docs/spec/CORE_CALCULUS.md", CAL.replace("exhaustive.", "exhaustive and total."))
        self.write("docs/notes.md", "notes\n")  # a tracked change in a file with no piece
        self.git("add", "docs/notes.md")
        self.git("commit", "-q", "-m", "notes")
        self.write("docs/notes.md", "notes two\n")
        out = mg.changed_units(self.root, "HEAD")
        self.assertIn("unit " + self.UNITS["rule_ok"], out)
        self.assertIn("unit " + self.UNITS["rule_fail"], out)
        self.assertIn("unit " + self.UNITS["mat2"], out)  # the rule R-MAT-2 line of the calculus
        self.assertIn("unit " + self.UNITS["tagged"], out)
        self.assertIn("file docs/notes.md", out)
        self.assertNotIn("file docs/spec/CORE_CALCULUS.md", out)
        self.assertNotIn("file std/data.cm", out)

    def test_a_change_outside_every_piece_keeps_whole_file_reach(self):
        self.init_repo()
        self.write("std/data.cm", self.DATA.replace("return 1;", "return 2;"))  # helper_a: no core entry
        out = mg.changed_units(self.root, "HEAD")
        self.assertEqual(out, ["file std/data.cm"])

    def test_a_new_file_without_pieces_is_whole_file_and_bad_since_is_refused(self):
        self.init_repo()
        self.write("prototype/tests/testing/misc/new_one.cm", "fn main() {}\n")
        self.assertEqual(mg.changed_units(self.root, "HEAD"), ["file prototype/tests/testing/misc/new_one.cm"])
        with self.assertRaises(RuntimeError):
            mg.changed_units(self.root, "-x")


class Hollow(unittest.TestCase):
    """Lane 147 H1 (B-429): a test whose checks are all constant (or absent) and that has no resource assertion fills no cell."""
    RULE = "prototype/tests/testing/rules/mat_1_ok_hollow.cm"
    KEY = RULE + ":1"

    def setUp(self):
        self.root = tempfile.mkdtemp()
        for d in ("docs/spec", "prototype/src", "prototype/tests/testing/rules", "tools"):
            os.makedirs(os.path.join(self.root, d))
        self.write("docs/spec/CORE_CALCULUS.md", CAL)
        self.write("docs/spec/ERROR_CODES.md", ERR)
        self.write("prototype/src/rule_tests.rs", "")

    def tearDown(self):
        shutil.rmtree(self.root)

    def write(self, rel, text):
        with open(os.path.join(self.root, rel), "w") as f:
            f.write(text)

    def index(self, recs):
        self.write(mg.INDEX, "".join(json.dumps(r, sort_keys=True) + "\n" for r in recs))

    def unit(self, key, kind="test"):
        """the two engine records of a passing unit that both engines agree on"""
        a = dict(rec(key, kind=kind, engine="interp"), agree=True)
        return [a, dict(a, engine="c")]

    def hollow_of(self, text, line=1, rel=RULE, kind="test"):
        """writes the runner file, indexes its unit at `line` and returns the hollow keys"""
        self.write(rel, text)
        self.index(self.unit("%s:%d" % (rel, line), kind))
        return mg.hollow_units(self.root, mg.passing_units(mg.load_index(self.root)))

    def test_check_true_is_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    check true;\n}\n'), [self.KEY])

    def test_check_of_constants_is_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    check 1 == 1;\n}\n'), [self.KEY])

    def test_discards_only_is_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    discard f(1);\n    discard f(2);\n}\n'), [self.KEY])

    def test_an_empty_body_is_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n}\n'), [self.KEY])

    def test_one_real_check_is_not_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    check f(2) == 3;\n}\n'), [])

    def test_a_real_check_among_trivial_ones_is_not_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    discard f(1);\n    check true;\n    check f(2) == 3;\n}\n'), [])

    def test_discards_and_a_trivial_check_are_hollow(self):
        self.assertEqual(self.hollow_of('test "t" {\n    discard f(1);\n    check true;\n}\n'), [self.KEY])

    def test_a_false_check_in_a_match_arm_is_not_hollow(self):
        text = 'test "t" {\n    match x {\n        Some(_) => check false;\n        None => discard f(1);\n    }\n}\n'
        self.assertEqual(self.hollow_of(text), [])

    def test_a_resource_assertion_directly_above_makes_the_unit_not_hollow(self):
        self.assertEqual(self.hollow_of('// expect: allocs<=0\ntest "t" {\n    discard f(1);\n}\n', line=2), [])

    def test_a_resource_assertion_separated_by_a_blank_line_does_not_count(self):
        self.assertEqual(self.hollow_of('// expect: live==0\n\ntest "t" {\n    discard f(1);\n}\n', line=3), [self.RULE + ":3"])

    def test_resource_assertion_words(self):
        # the words and the header rules of prototype/src/testrun.rs (item_header, parse_limit)
        for header, want in (("// expect: live==0", True), ("// expect: allocs<=3 peak<=28", True), ("// expect: bytes<=10", True),
                             ("//expect: bytes<=10", True), ("/// expect: peak<=2", True), ("// expect: allocs<=3,bytes<=9", True),
                             ("// expect: allocs<=+3", True), ("// expect: allocs<=18446744073709551615", True),
                             ("// expect: allocs <= 3", False), ("// expect: live == 0", False),
                             ("// expect: allocs<=18446744073709551616", False), ("// note: expect: allocs<=3", False),
                             ("// expect: compile E1413", False), ("// expect: leaks", False), ("// expect: nallocs<=3", False),
                             ("// expect: peak<=3x", False)):
            self.assertEqual(mg.resource_assertion([header, "test"], 2), want, header)
        self.assertTrue(mg.resource_assertion(["// expect: allocs<=3", "// note", "test"], 3))  # contiguous comment lines count

    def test_examples_and_compile_fail_units_are_never_hollow(self):
        text = 'test "t" {\n    check true;\n}\n'
        self.assertEqual(self.hollow_of(text, kind="examples"), [])
        self.assertEqual(self.hollow_of(text, kind="compile_fail"), [])

    def test_a_test_whose_file_is_missing_is_not_hollow(self):
        self.index(self.unit("prototype/tests/testing/rules/mat_9_ok_gone.cm:1"))
        self.assertEqual(mg.hollow_units(self.root, mg.passing_units(mg.load_index(self.root))), [])

    def test_a_hollow_unit_fills_no_cell_and_is_reported(self):
        self.write(self.RULE, 'test "t" {\n    check true;\n}\n')
        self.index(self.unit(self.KEY))
        ev = mg.evaluate(self.root)
        self.assertEqual(ev["hollow"], [self.KEY])
        self.assertFalse({"unit", "diff"} & ev["rules"]["R-MAT-1"])
        text = mg.render(self.root, ev)
        self.assertIn("hollow units: 1", text)
        self.assertIn("`%s`" % self.KEY, text)

    def test_the_same_unit_with_a_real_check_fills_unit_and_diff(self):
        self.write(self.RULE, 'test "t" {\n    check f(2) == 3;\n}\n')
        self.index(self.unit(self.KEY))
        ev = mg.evaluate(self.root)
        self.assertEqual(ev["hollow"], [])
        self.assertTrue({"unit", "diff"} <= ev["rules"]["R-MAT-1"])
        self.assertIn("hollow units: 0", mg.render(self.root, ev))

    def test_a_real_check_that_turns_trivial_trips_the_ratchet(self):
        self.write(self.RULE, 'test "t" {\n    check f(2) == 3;\n}\n')
        self.index(self.unit(self.KEY))
        mg.update_baseline(self.root, mg.evaluate(self.root))
        self.write(self.RULE, 'test "t" {\n    check true;\n}\n')
        blocking, _ = mg.gate(self.root)
        self.assertTrue(any(b.startswith("ratchet: rule|R-MAT-1|unit") for b in blocking), blocking)
        self.assertTrue(all(b.startswith("ratchet: ") for b in blocking), blocking)

    def test_a_hollow_unit_adds_no_blocking_item(self):
        mg.update_baseline(self.root, mg.evaluate(self.root))
        self.write(self.RULE, 'test "t" {\n    check true;\n}\n')
        self.index(self.unit(self.KEY))
        self.assertEqual(mg.gate(self.root)[0], [])

    def test_constant_expressions_are_trivial_and_others_are_not(self):
        for src in ("true", "!false", "1 == 1", '"a" == "a"', "(2 + 3) * 4 == 20"):
            self.assertTrue(mg.trivial_check(mg.cm_tokens(src)), src)
        for src in ("false", "1 == 2", "x == 1", "f(1)", "1 / 0 == 0", "1 == 1 == 1"):
            self.assertFalse(mg.trivial_check(mg.cm_tokens(src)), src)
        self.assertEqual(mg.const_value(mg.cm_tokens("(2 + 3) * 4 == 20")), (True, True))
        self.assertEqual(mg.const_value(mg.cm_tokens("7 / 2")), (True, 3))
        self.assertEqual(mg.const_value(mg.cm_tokens("x == 1")), (False, None))

    def test_integer_division_truncates_toward_zero_and_stays_exact(self):
        # Caiman's / and % truncate toward zero (the interpreter uses Rust a / b and a % b): -7 / 2 is -3 and -7 % 2 is -1
        for src in ("-7 / 2 == -3", "-7 % 2 == -1", "7 / -2 == -3", "7 % -2 == 1", "-7 / -2 == 3",
                    "999999999999999999999999999999 / 1000000000000000 == 999999999999999",
                    "999999999999999999999999999999 % 1000000000000000 == 999999999999999"):
            self.assertTrue(mg.trivial_check(mg.cm_tokens(src)), src)
        for src in ("-7 / 2 == -4", "-7 % 2 == 1", "7.0 % 2 == 1", "7 % 2.0 == 1", "1 % 0 == 0", "1 / 0 == 0"):
            self.assertFalse(mg.trivial_check(mg.cm_tokens(src)), src)
        self.assertEqual(mg.const_value(mg.cm_tokens("7.0 / 2")), (True, 3.5))

    def test_tokens_follow_the_lexer(self):
        toks = mg.cm_tokens('x = 1..5 // c\n"a\\n" 1.5e3 1.')
        self.assertEqual(toks, [("id", "x", 1), ("op", "=", 1), ("num", 1, 1), ("op", "..", 1), ("num", 5, 1),
                                ("str", "a\n", 2), ("num", 1500.0, 2), ("num", 1, 2), ("op", ".", 2)])
        self.assertEqual(mg.cm_tokens('a "abc'), [("id", "a", 1)])

    def test_test_body_needs_a_balanced_item_on_that_line(self):
        self.assertIsNone(mg.test_body(mg.cm_tokens('test "t" {\n  check true;\n'), 1))
        self.assertIsNone(mg.test_body(mg.cm_tokens('test "t" {\n}\n'), 2))
        body = mg.test_body(mg.cm_tokens('test "t" {\n  check true;\n}\n'), 1)
        self.assertEqual([t[:2] for t in body], [("id", "check"), ("id", "true"), ("op", ";")])

    # --- PV-3B (B-2290): syntactic tautology classes ---
    def test_reflexive_comparisons_are_hollow_and_nan_neq_is_not(self):
        for expr in ("f(1) == f(1)", "(x + 1) == x + 1", "((x)) == x", "f(1) <= f(1)", "f(1) >= f(1)"):
            self.assertEqual(self.hollow_of('test "t" {\n    check %s;\n}\n' % expr), [self.KEY], expr)
        # Float NaN inequality (`!=`) and distinct expressions are NOT reflexive tautologies
        for expr in ("x != x", "0.0 / 0.0 != 0.0 / 0.0", "f(1) == f(2)", "x < x", "x > x", "x == x && f(1) == 2"):
            self.assertEqual(self.hollow_of('test "t" {\n    check %s;\n}\n' % expr), [], expr)

    def test_short_circuit_constant_truth_is_hollow(self):
        for expr in ("true || f(1) == 2", "f(1) == 2 || true", "(1 == 1) || f(1) == 2", "f(1) == 2 || (1 == 1)"):
            self.assertEqual(self.hollow_of('test "t" {\n    check %s;\n}\n' % expr), [self.KEY], expr)
        for expr in ("false || f(1) == 2", "f(1) == 2 || false", "true && f(1) == 2", "f(1) == 2 && true"):
            self.assertEqual(self.hollow_of('test "t" {\n    check %s;\n}\n' % expr), [], expr)

    def test_dead_literal_branch_makes_unit_hollow_and_else_remains_reachable(self):
        self.assertEqual(self.hollow_of('test "t" {\n    if false {\n        check f(1) == 2;\n    }\n}\n'), [self.KEY])
        self.assertEqual(self.hollow_of('test "t" {\n    if false {\n        check f(1) == 2;\n    }\n    check f(3) == 4;\n}\n'), [])
        self.assertEqual(self.hollow_of('test "t" {\n    if false {\n        check true;\n    } else {\n        check f(1) == 2;\n    }\n}\n'), [])
        self.assertEqual(self.hollow_of('test "t" {\n    if true {\n        check true;\n    } else {\n        check f(1) == 2;\n    }\n}\n'), [self.KEY])

    def test_single_assignment_alias_tautology_is_hollow_unless_shadowed_or_var(self):
        for body in (
            'let x = 1;\n    check x == 1;',
            'let r = f(1);\n    check r == f(1);',
            'let r: Int = f(1);\n    check f(1) == r;',
            'let r = (a + b);\n    check r <= a + b;',
        ):
            self.assertEqual(self.hollow_of('test "t" {\n    %s\n}\n' % body), [self.KEY], body)
        for body in (
            'let x = f(1);\n    let x = g(2);\n    check x == f(1);',
            'var x = 1;\n    x = f(2);\n    check x == 1;',
            'var x = 1;\n    let y = x;\n    x = 2;\n    check y == x;',
            'let r = f(1);\n    check r == f(2);',
            'let r = f(1);\n    check r != r;',
        ):
            self.assertEqual(self.hollow_of('test "t" {\n    %s\n}\n' % body), [], body)

    def test_arena_and_with_blocks_keep_real_checks_and_catch_tautologies(self):
        self.assertEqual(self.hollow_of('test "t" {\n    arena a {\n        let u = f(a);\n        check g(u) == 3;\n    }\n}\n'), [])
        self.assertEqual(self.hollow_of('test "t" {\n    with f = open() {\n        check read(f) == 1;\n    }\n}\n'), [])
        self.assertEqual(self.hollow_of('test "t" {\n    arena a {\n        let u = f(a);\n        check u == f(a);\n    }\n}\n'), [self.KEY])


class CorpusTags(unittest.TestCase):
    """Lane 147 H3: the differential corpus is attributed by a `// rule:` tag first and by the program file name second."""
    PROG = "prototype/tests/programs"

    def setUp(self):
        self.root = tempfile.mkdtemp()
        for d in ("docs/spec", "prototype/src", "prototype/tests/programs", "tools"):
            os.makedirs(os.path.join(self.root, d))
        self.write("docs/spec/CORE_CALCULUS.md", CAL)
        self.write("docs/spec/ERROR_CODES.md", ERR)
        self.write("prototype/src/rule_tests.rs", "")

    def tearDown(self):
        shutil.rmtree(self.root)

    def write(self, rel, text):
        with open(os.path.join(self.root, rel), "w") as f:
            f.write(text)

    def program(self, name, text="fn main() {}\n"):
        self.write("%s/%s" % (self.PROG, name), text)

    def universe(self):
        return set(mu.load(self.root)["rules"])

    def test_a_tagged_program_fills_its_rule_by_tag(self):
        self.program("zz_prog.cm", "fn main() {}\n// rule: R-MAT-2\n")
        ev = mg.evaluate(self.root)
        self.assertTrue({"diff", "asan", "leak"} <= ev["rules"]["R-MAT-2"])
        self.assertEqual(mg.program_diffs(self.root, self.universe()), {"R-MAT-2": "tag"})

    def test_an_untagged_program_fills_by_file_name_and_the_report_says_so(self):
        self.program("mat_1_ok_x.cm")
        ev = mg.evaluate(self.root)
        self.assertEqual(mg.program_diffs(self.root, self.universe()), {"R-MAT-1": "name"})
        self.assertTrue({"diff", "asan", "leak"} <= ev["rules"]["R-MAT-1"])
        self.assertIn("1 by file name only (3 cells attributed by name only", mg.render(self.root, ev))

    def test_a_tag_wins_over_the_file_name(self):
        self.program("mat_1_ok_y.cm", "// rule: R-MAT-2\n")
        self.assertEqual(mg.program_attributions(self.root, self.universe()), {self.PROG + "/mat_1_ok_y.cm": ({"R-MAT-2"}, "tag")})
        self.assertEqual(mg.program_diffs(self.root, self.universe()), {"R-MAT-2": "tag"})

    def test_a_tag_that_names_no_rule_falls_back_to_the_file_name(self):
        self.program("mat_1_ok_z.cm", "// rule: R-ZZZ-9\n")
        self.assertEqual(mg.program_attributions(self.root, self.universe()), {self.PROG + "/mat_1_ok_z.cm": ({"R-MAT-1"}, "name")})


class MutationFold(unittest.TestCase):
    """B-179: a letter-suffixed mutation case (R-SLC-1a..f) counts toward its base rule, and the base rule is what the matrix reads."""

    def setUp(self):
        self.root = tempfile.mkdtemp()
        os.makedirs(os.path.join(self.root, "prototype/tests"))
        os.makedirs(os.path.join(self.root, "prototype/src"))

    def tearDown(self):
        shutil.rmtree(self.root)

    def test_json_suffixed_keys_sum_into_the_base_rule(self):
        with open(os.path.join(self.root, mg.RULE_MUTATIONS), "w") as f:
            json.dump({"R-SLC-1a": [1, 1], "R-SLC-1b": [2, 2], "R-SLC-2a": [0, 3], "R-ZZZ-1a": [1, 1]}, f)
        out = mg.rule_mutation_kills(self.root, {"R-SLC-1", "R-SLC-2"})
        self.assertEqual(out, {"R-SLC-1": (3, 3), "R-SLC-2": (0, 3)})

    def test_fallback_regex_folds_suffixed_ids_too(self):
        with open(os.path.join(self.root, "prototype/src/mutation_tests.rs"), "w") as f:
            f.write('rule: "R-SLC-1a",\nrule: "R-SLC-1b",\nrule: "R-TYP-1",\n')
        out = mg.rule_mutation_kills(self.root, {"R-SLC-1", "R-TYP-1"})
        self.assertEqual(out, {"R-SLC-1": (2, 2), "R-TYP-1": (1, 1)})

    def test_kill_rates_does_not_subtract_invalid_twice(self):
        os.makedirs(os.path.join(self.root, "docs/spec"), exist_ok=True)
        with open(os.path.join(self.root, "docs/spec/CORE_CALCULUS.md"), "w") as f:
            f.write(CAL)
        with open(os.path.join(self.root, "docs/spec/ERROR_CODES.md"), "w") as f:
            f.write(ERR)
        with open(os.path.join(self.root, mg.STD_MUTATIONS), "w") as f:
            json.dump({"std.data.bd_cat": {"mutants": 4, "invalid": 2, "killed": 4},
                       "std.data.bd_find": {"mutants": 4, "invalid": 2, "killed": 3}}, f)
        _, _, sk, st = mg.kill_rates(self.root)
        self.assertEqual((sk, st), (7, 8))
        self.assertLessEqual(100.0 * sk / st, 100.0)
        # Also verify the real repository's std_mutations.json has killed <= valid mutants (rate <= 100%)
        _, _, rsk, rst = mg.kill_rates(mu.root_default())
        self.assertGreater(rst, 0)
        self.assertLessEqual(rsk, rst)


STUB = """#!/usr/bin/env python3
import json, os, sys
cfg = json.load(open(os.environ["STUB_CFG"]))
a = sys.argv[1:]
shard = a[a.index("--shard") + 1] if "--shard" in a else "all"
with open(cfg["log"], "a") as f:
    f.write(json.dumps({"argv": a, "cwd": os.getcwd()}) + "\\n")
if "--list" in a:
    for l in cfg["list"][shard]:
        print(l)
    sys.exit(0)
if "--json" in a and shard in cfg.get("json", {}):
    with open(a[a.index("--out") + 1], "w") as f:
        f.write(cfg["json"][shard])
print("stub summary for shard " + shard)
sys.exit(cfg.get("rc", {}).get(shard, 0))
"""
MATRIX_GEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), "matrix_gen.py")


def raw(unit, engine="interp", verdict="pass"):
    r = rec(unit, kind="test", verdict=verdict, engine=engine)
    r["agree"] = True
    r["ms"] = 12  # a field reduce_record drops
    return r


def jsonl(recs):
    return "".join(json.dumps(r) + "\n" for r in recs)


class ShardedRunner(unittest.TestCase):
    """Lane 462 (B-1310): the runner steps of the gate are N shards of one unit set. These tests drive matrix_gen.py as the
    gate does, with a stub runner (a script that prints canned `--list` lines, writes canned `--json --out` files and exits
    with a canned code), so they need no cargo."""

    def setUp(self):
        self.root = tempfile.mkdtemp()
        os.makedirs(os.path.join(self.root, "prototype/tests"))
        os.makedirs(os.path.join(self.root, "scratch/gate"))
        os.makedirs(os.path.join(self.root, "units"))
        for n in ("b.cm", "a.cm", "c.txt"):
            open(os.path.join(self.root, "units", n), "w").close()
        self.stub = os.path.join(self.root, "stub_runner.py")
        with open(self.stub, "w") as f:
            f.write(STUB)
        os.chmod(self.stub, 0o755)
        self.log = os.path.join(self.root, "stub.log")
        self.cfg = os.path.join(self.root, "stub.json")
        os.environ["STUB_CFG"] = self.cfg

    def tearDown(self):
        os.environ.pop("STUB_CFG", None)
        shutil.rmtree(self.root)

    def stub_cfg(self, **kw):
        kw["log"] = self.log
        with open(self.cfg, "w") as f:
            json.dump(kw, f)

    def calls(self):
        return [json.loads(l) for l in open(self.log)] if os.path.exists(self.log) else []

    def mg(self, *args):
        p = subprocess.run([sys.executable, MATRIX_GEN, "--root", self.root, "--bin", self.stub, "--paths", "units/*.cm"] + list(args),
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def raw_path(self, k, n):
        return os.path.join(self.root, "scratch/gate", "test_index.raw.%dof%d.jsonl" % (k, n))

    def put_raw(self, k, n, text):
        with open(self.raw_path(k, n), "w") as f:
            f.write(text)

    def index_text(self):
        p = os.path.join(self.root, mg.INDEX)
        return open(p).read() if os.path.exists(p) else None

    # --- the constant ---
    def test_runner_shards_prints_the_constant(self):
        rc, out = self.mg("--runner-shards")
        self.assertEqual((rc, out.strip()), (0, str(mg.RUNNER_SHARDS)))
        self.assertEqual(mg.RUNNER_SHARDS, 4)

    def test_gate_script_holds_no_path_list(self):
        gate = open(os.path.join(os.path.dirname(MATRIX_GEN), "gate.sh")).read()
        self.assertNotIn("prototype/tests/testing", gate)

    # --- --merge-index ---
    def test_merge_index_is_the_single_process_write_of_the_union(self):
        shards = [[raw("t/b.cm:9"), raw("t/a.cm:3", "c"), raw("t/a.cm:3", "interp")], [raw("t/z.cm:1")], [raw("t/b.cm:2", "c"), raw("t/b.cm:2", "interp", "fail")]]
        for k, recs in enumerate(shards, 1):
            self.put_raw(k, 3, jsonl(recs))
        rc, out = self.mg("--merge-index", "3")
        self.assertEqual(rc, 0, out)
        union = sorted((mg.reduce_record(r) for recs in shards for r in recs), key=lambda r: (r["unit"], r["engine"]))
        want = "".join(json.dumps(r, sort_keys=True) + "\n" for r in union)
        self.assertEqual(self.index_text(), want)
        self.assertIn("6 records", out)

    def test_merge_index_fails_on_a_missing_shard_file(self):
        self.put_raw(1, 3, jsonl([raw("t/a.cm:1")]))
        self.put_raw(3, 3, jsonl([raw("t/c.cm:1")]))
        rc, out = self.mg("--merge-index", "3")
        self.assertEqual(rc, 1)
        self.assertIn("missing shard file", out)
        self.assertIn("2of3", out)
        self.assertIsNone(self.index_text())

    def test_merge_index_fails_on_a_pair_in_two_files(self):
        self.put_raw(1, 2, jsonl([raw("t/a.cm:1"), raw("t/a.cm:2")]))
        self.put_raw(2, 2, jsonl([raw("t/b.cm:1"), raw("t/a.cm:2")]))
        rc, out = self.mg("--merge-index", "2")
        self.assertEqual(rc, 1)
        self.assertIn("in two shard files", out)
        self.assertIn("t/a.cm:2", out)
        self.assertIsNone(self.index_text())

    def test_merge_index_fails_on_an_empty_union(self):
        self.put_raw(1, 2, "")
        self.put_raw(2, 2, "\n")
        rc, out = self.mg("--merge-index", "2")
        self.assertEqual(rc, 1)
        self.assertIn("empty", out)
        self.assertIsNone(self.index_text())

    # --- --refresh-index-shard ---
    def test_refresh_index_shard_removes_a_stale_raw_file_when_the_runner_crashes(self):
        self.put_raw(2, 4, jsonl([raw("t/old.cm:1")]))
        self.stub_cfg(rc={"2/4": 2}, json={"2/4": jsonl([raw("t/new.cm:1")])})
        rc, out = self.mg("--refresh-index-shard", "2/4")
        self.assertEqual(rc, 1)
        self.assertIn("runner exit 2", out)
        self.assertFalse(os.path.exists(self.raw_path(2, 4)))
        self.assertFalse(os.path.exists(self.raw_path(2, 4) + ".tmp"))

    def test_refresh_index_shard_keeps_the_records_of_a_failing_unit(self):
        self.put_raw(1, 4, jsonl([raw("t/old.cm:1")]))
        self.stub_cfg(rc={"1/4": 1}, json={"1/4": jsonl([raw("t/a.cm:1"), raw("t/a.cm:1", "c", "fail")])})
        rc, out = self.mg("--refresh-index-shard", "1/4")
        self.assertEqual(rc, 0, out)
        self.assertIn("2 records", out)
        self.assertNotIn("t/old.cm", open(self.raw_path(1, 4)).read())
        args = self.calls()[0]["argv"]
        self.assertEqual(args, ["test", "units/a.cm", "units/b.cm", "--shard", "1/4", "--json", "--out", "scratch/gate/test_index.raw.1of4.jsonl.tmp", "--timeout-ms", "3600000"])

    def test_refresh_index_shard_fails_on_an_empty_or_unparsable_file(self):
        for text, why in (("", "empty"), ("not json\n", "not JSON")):
            self.stub_cfg(json={"3/4": text})
            rc, out = self.mg("--refresh-index-shard", "3/4")
            self.assertEqual(rc, 1, out)
            self.assertIn(why, out)
            self.assertFalse(os.path.exists(self.raw_path(3, 4)))

    # --- --check-shards ---
    def listing(self, keys):
        out = []
        for k in keys:
            out += ["test  %s  name_%s" % (k, k), "      expect cycles: not measured"]
        return out

    def test_check_shards_passes_on_a_clean_split(self):
        keys = ["a.cm:1", "a.cm:5", "b.cm:2", "b.cm:2:1", "c.cm:7"]
        self.stub_cfg(list={"all": self.listing(keys), "1/2": self.listing(keys[:2]), "2/2": self.listing(keys[2:])})
        rc, out = self.mg("--check-shards", "2")
        self.assertEqual(rc, 0, out)
        self.assertIn("shards cover: 5 units, 2 shards, 0 missing, 0 duplicated", out)

    def test_check_shards_fails_on_a_unit_dropped_from_a_shard(self):
        keys = ["a.cm:1", "a.cm:5", "b.cm:2", "c.cm:7"]
        self.stub_cfg(list={"all": self.listing(keys), "1/2": self.listing(keys[:2]), "2/2": self.listing(keys[2:3])})
        rc, out = self.mg("--check-shards", "2")
        self.assertEqual(rc, 1)
        self.assertIn("1 missing", out)
        self.assertIn("c.cm:7", out)

    def test_check_shards_fails_on_a_unit_in_two_shards(self):
        keys = ["a.cm:1", "a.cm:5", "b.cm:2", "c.cm:7"]
        self.stub_cfg(list={"all": self.listing(keys), "1/2": self.listing(keys[:3]), "2/2": self.listing(keys[2:])})
        rc, out = self.mg("--check-shards", "2")
        self.assertEqual(rc, 1)
        self.assertIn("1 duplicated", out)
        self.assertIn("b.cm:2", out)

    # --- --run-units ---
    def test_run_units_returns_the_exit_code_of_the_runner(self):
        for code in (0, 1, 3):
            self.stub_cfg(rc={"2/4": code})
            rc, out = self.mg("--run-units", "2/4")
            self.assertEqual(rc, code, out)
            self.assertIn("stub summary for shard 2/4", out)
        c = self.calls()[-1]
        self.assertEqual(c["argv"], ["test", "units/a.cm", "units/b.cm", "--shard", "2/4", "--timeout-ms", "3600000"])
        self.assertEqual(os.path.realpath(c["cwd"]), os.path.realpath(self.root))


class SubsetRefresh(unittest.TestCase):
    """B-1439: `--refresh-index` with `--paths` or file args updates only matching rows in `test_index.jsonl`."""

    def setUp(self):
        self.root = tempfile.mkdtemp()
        os.makedirs(os.path.join(self.root, "prototype/tests/testing/std"))
        os.makedirs(os.path.join(self.root, "prototype/tests/testing/rules"))
        os.makedirs(os.path.join(self.root, "scratch"))
        for rel in ("prototype/tests/testing/std/a.cm", "prototype/tests/testing/std/b.cm",
                    "prototype/tests/testing/rules/r.cm"):
            open(os.path.join(self.root, rel), "w").close()
        self.stub = os.path.join(self.root, "stub_runner.py")
        with open(self.stub, "w") as f:
            f.write(STUB)
        os.chmod(self.stub, 0o755)
        self.log = os.path.join(self.root, "stub.log")
        self.cfg = os.path.join(self.root, "stub.json")
        os.environ["STUB_CFG"] = self.cfg

    def tearDown(self):
        os.environ.pop("STUB_CFG", None)
        shutil.rmtree(self.root)

    def stub_cfg(self, **kw):
        kw["log"] = self.log
        with open(self.cfg, "w") as f:
            json.dump(kw, f)

    def calls(self):
        return [json.loads(l) for l in open(self.log)] if os.path.exists(self.log) else []

    def put_index(self, recs):
        mg.write_index(self.root, recs)

    def index_recs(self):
        return mg.load_index(self.root)

    def mg(self, *args):
        p = subprocess.run([sys.executable, MATRIX_GEN, "--root", self.root, "--bin", self.stub] + list(args),
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def test_subset_refresh_with_paths_updates_only_target_rows(self):
        a = "prototype/tests/testing/std/a.cm"
        b = "prototype/tests/testing/std/b.cm"
        r = "prototype/tests/testing/rules/r.cm"
        self.put_index([
            raw(a + ":1", "interp", "fail"),
            raw(a + ":9", "interp", "pass"),
            raw(b + ":3", "interp", "pass"),
            raw(r + ":5", "c", "pass"),
        ])
        self.stub_cfg(json={"all": jsonl([raw(a + ":1", "interp", "pass"), raw(a + ":20", "c", "pass")])})
        rc, out = self.mg("--refresh-index", "--paths", a)
        self.assertEqual(rc, 0, out)
        argv = self.calls()[0]["argv"]
        self.assertEqual(argv[:2], ["test", a])
        self.assertNotIn(b, argv)
        self.assertNotIn(r, argv)
        recs = {(x["unit"], x["engine"]): x["verdict"] for x in self.index_recs()}
        self.assertEqual(recs, {
            (a + ":1", "interp"): "pass",
            (a + ":20", "c"): "pass",
            (b + ":3", "interp"): "pass",
            (r + ":5", "c"): "pass",
        })

    def test_subset_refresh_accepts_positional_file_args_and_directories(self):
        a = "prototype/tests/testing/std/a.cm"
        b = "prototype/tests/testing/std/b.cm"
        r = "prototype/tests/testing/rules/r.cm"
        self.put_index([raw(a + ":1"), raw(b + ":3"), raw(r + ":5")])
        self.stub_cfg(json={"all": jsonl([raw(a + ":2"), raw(b + ":4")])})
        rc, out = self.mg("--refresh-index", "prototype/tests/testing/std")
        self.assertEqual(rc, 0, out)
        argv = self.calls()[0]["argv"]
        self.assertEqual(argv[:2], ["test", "prototype/tests/testing/std"])
        units = {x["unit"] for x in self.index_recs()}
        self.assertEqual(units, {a + ":2", b + ":4", r + ":5"})

    def test_subset_refresh_runner_crash_preserves_existing_index(self):
        a = "prototype/tests/testing/std/a.cm"
        r = "prototype/tests/testing/rules/r.cm"
        self.put_index([raw(a + ":1"), raw(r + ":5")])
        self.stub_cfg(rc={"all": 2}, json={"all": ""})
        rc, out = self.mg("--refresh-index", a)
        self.assertNotEqual(rc, 0)
        units = {x["unit"] for x in self.index_recs()}
        self.assertEqual(units, {a + ":1", r + ":5"})


class BaselineStaleness(unittest.TestCase):
    """B-1324: detect stale matrix_baseline.json without whole-tree runner re-runs."""

    def setUp(self):
        self.root = tempfile.mkdtemp()
        for d in ("docs/spec", "prototype/tests", "prototype/src", "std", "tools"):
            os.makedirs(os.path.join(self.root, d))
        self.write("docs/spec/CORE_CALCULUS.md", CAL)
        self.write("docs/spec/ERROR_CODES.md", ERR)
        self.write("prototype/src/rule_tests.rs", "")
        self.write(mg.INDEX, "".join(json.dumps(r, sort_keys=True) + "\n" for r in [
            rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
            rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"]),
        ]))
        mg.update_baseline(self.root, mg.evaluate(self.root))

    def tearDown(self):
        shutil.rmtree(self.root)

    def write(self, rel, text):
        with open(os.path.join(self.root, rel), "w") as f:
            f.write(text)

    def run_cli(self, *args):
        p = subprocess.run([sys.executable, MATRIX_GEN, "--root", self.root] + list(args), capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def test_current_baseline_passes_check_baseline(self):
        st = mg.baseline_status(self.root)
        self.assertFalse(st["stale"])
        rc, out = self.run_cli("--check-baseline")
        self.assertEqual(rc, 0, out)
        self.assertIn("baseline: current", out)

    def test_new_core_piece_makes_baseline_stale_and_update_clears_it(self):
        self.write("std/data.cm", "// core: id=std.data.new_fn cost=O1 alloc=no syscalls=0 hot=none\nfn new_fn(x: Int): Int { x }\n")
        st = mg.baseline_status(self.root)
        self.assertTrue(st["stale"])
        self.assertIn("std.data.new_fn", st["new_ids"]["core"])
        rc, out = self.run_cli("--check-baseline")
        self.assertEqual(rc, 1, out)
        self.assertIn("--update-baseline", out)
        rc2, out2 = self.run_cli("--update-baseline")
        self.assertEqual(rc2, 0, out2)
        rc3, out3 = self.run_cli("--check-baseline")
        self.assertEqual(rc3, 0, out3)

    def test_newly_filled_cell_marks_baseline_stale_for_ratchet_tightening(self):
        self.write(mg.INDEX, "".join(json.dumps(r, sort_keys=True) + "\n" for r in [
            rec("prototype/tests/testing/compile/rules/mat_1_fail_x.cm:1", codes=["E1402"]),
            rec("prototype/tests/testing/compile/rules/mat_2_fail_y.cm:1", codes=["E1407"]),
            rec("prototype/tests/testing/compile/rules/flt_2_fail_z.cm:1", codes=["E9999"]),
        ]))
        st = mg.baseline_status(self.root)
        self.assertTrue(st["stale"])
        self.assertIn("code|E9999|asserted", st["newly_filled"])
        rc, out = self.run_cli("--check-baseline")
        self.assertEqual(rc, 1, out)

    def test_closeout_procedure_documents_key_result_and_baseline_refresh(self):
        doc = mg.__doc__ or ""
        self.assertIn("Key result:", doc)
        self.assertIn("--update-baseline", doc)


if __name__ == "__main__":
    unittest.main()
