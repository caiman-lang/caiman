#!/usr/bin/env python3
"""Unit tests of tools/arena_fuzz (lane 110, C1). No compiler needed except where noted.

    python3 tools/arena_fuzz/test_arena_fuzz.py
"""
import os
import re
import subprocess
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import escapes  # noqa: E402
import forms  # noqa: E402
import gen  # noqa: E402
import oracle  # noqa: E402
import reduce as reducer  # noqa: E402
import run as runner  # noqa: E402

HAVE_BIN = os.path.exists(oracle.BIN)


class Generator(unittest.TestCase):
    def test_deterministic_per_seed(self):
        for s in (0, 1, 7, 99, 1234):
            self.assertEqual(gen.generate(s), gen.generate(s))

    def test_seeds_differ(self):
        self.assertGreater(len({gen.generate(s)[0] for s in range(60)}), 40)

    def test_small_programs_with_a_header(self):
        for s in range(300):
            src, meta = gen.generate(s)
            body = src.splitlines()
            self.assertLess(len(body), 40, "seed %d" % s)
            self.assertTrue(body[0].startswith("// arena_fuzz seed=%d skel=%s" % (s, meta["skel"])))
            self.assertIn("pub fn main()", src)

    def test_every_skeleton_is_reachable(self):
        got = {gen.generate(s)[1]["skel"] for s in range(300)}
        self.assertEqual(got, {n for n, _, _ in gen.SKELETONS if n != "dyn" or gen.traits_supported()})

    def test_traits_probe_has_an_implementor(self):
        # B-765: a sealed trait with no implementor is E0601 on main, so the probe read as "no traits" and the dyn row never ran.
        self.assertIn("impl T for S", gen.TRAITS_PROBE)

    def test_traits_probe_compiles_and_runs(self):
        if not HAVE_BIN:
            self.skipTest("no compiler binary at %s" % oracle.BIN)
        d = oracle.work_dir("afz_probe_")
        path = os.path.join(d, "probe.cm")
        with open(path, "w") as f:
            f.write(gen.TRAITS_PROBE)
        r = subprocess.run([oracle.BIN, path], capture_output=True, text=True)
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "1"), r.stderr)

    def test_known_escapes_have_a_reproducer_file(self):
        # lane 111: the generator writes lexical forms only, so the tag sets of the 13 escapes (arena parameters, handle values,
        # `@a` signatures) are no longer producible; each escape keeps its reproducer under corpus/escapes (REJECT now).
        for name, (req, example) in escapes.KNOWN.items():
            self.assertTrue(os.path.exists(os.path.join(HERE, "corpus", "escapes", example)), example)

    def test_generated_programs_have_no_arena_parameter_and_no_handle_value(self):
        for s in range(300):
            src = gen.generate(s)[0]
            self.assertNotRegex(src, r"\w+: *(borrow |var )?arena\b", "seed %d" % s)
            self.assertNotRegex(src, r"@[a-z]", "seed %d" % s)


class Forms(unittest.TestCase):
    def test_every_ast_kind_has_a_rule(self):
        self.assertEqual(forms.missing_rules(), [], "a new AST kind needs a generator rule (forms.RULES) or a reason")

    def test_no_stale_rule(self):
        self.assertEqual(forms.stale_rules(), [])

    def test_na_rules_state_a_reason(self):
        for k, (how, arg) in forms.RULES.items():
            if how == "na":
                self.assertGreater(len(arg), 15, k)

    def test_detects_a_new_kind_gap(self):
        # a kind that is missing from the table is reported (the completeness test would fail on it)
        saved = forms.RULES.pop("ExprKind::Try")
        try:
            self.assertEqual(forms.missing_rules(), ["ExprKind::Try"])
        finally:
            forms.RULES["ExprKind::Try"] = saved

    def test_seed_set_covers_every_ruled_form(self):
        used = set()
        for s in runner.SEEDS["fast"]:
            src, meta = gen.generate(s)
            used |= forms.forms_used(src, meta["tags"])
        gap = [k for k, (how, _) in forms.RULES.items() if how != "na" and k not in used]
        self.assertEqual(gap, [], "forms the fast seed set never produces")

    def test_goal_forms_not_on_main_match_the_parser(self):
        src = open(forms.PARSER).read()
        self.assertNotIn("Closure", src)
        self.assertNotIn("Lambda", src)
        self.assertNotIn("Defer", src.split("pub enum ExprKind")[1].split("const KEYWORDS")[0])


class Ledger(unittest.TestCase):
    def test_ledger_rows_are_well_formed(self):
        rows = runner.read_ledger()  # empty since lane 111 (the generator writes lexical forms; none is BUG)
        for r in rows:
            self.assertEqual(len(r), 4, r)
            self.assertIn(r[0], ("seed", "corpus"))
            self.assertRegex(r[3], r"^B-\d+$")

    def test_corpus_counts(self):
        esc = runner.corpus_files("escapes/")
        probes = runner.corpus_files("probes/")
        self.assertGreaterEqual(len(esc), 13)
        self.assertEqual(len(probes), 216)


class GateRules(unittest.TestCase):
    """The rules (a), (b), (c) of the gate step on fake results, so they run without a compiler."""

    def run_gate(self, classes, ledger, forms_used=None):
        import contextlib
        import io

        def fake_seeds(seeds, jobs):
            return [{"seed": s, "cls": classes.get(s, "OK"), "detail": "", "meta": {"skel": "k", "tags": ["t"]},
                     "forms": sorted(forms_used if forms_used is not None else [k for k, (h, _) in forms.RULES.items() if h != "na"])}
                    for s in seeds]

        saved = (runner.run_seeds, runner.run_corpus, runner.read_ledger, runner.corpus_files, runner.SEEDS["fast"])
        runner.run_seeds, runner.run_corpus = fake_seeds, lambda files, jobs: []
        runner.read_ledger = lambda: [["seed", str(s), "k:t", "B-681"] for s in ledger]
        runner.corpus_files = lambda part=None: []
        runner.SEEDS["fast"] = range(0, 5)
        out = io.StringIO()
        try:
            with contextlib.redirect_stdout(out):
                rc = runner.gate("fast", 2)
        finally:
            runner.run_seeds, runner.run_corpus, runner.read_ledger, runner.corpus_files, runner.SEEDS["fast"] = saved
        return rc, out.getvalue()

    def test_green(self):
        rc, out = self.run_gate({1: "BUG_ASAN"}, [1])
        self.assertEqual(rc, 0, out)

    def test_a_new_bug_outside_the_ledger_fails(self):
        rc, out = self.run_gate({1: "BUG_ASAN", 2: "BUG_ASAN"}, [1])
        self.assertEqual(rc, 1)
        self.assertIn("FAIL (a) seed 2", out)

    def test_b_ledger_row_that_stopped_being_bug_fails(self):
        rc, out = self.run_gate({1: "REJECT"}, [1])
        self.assertEqual(rc, 1)
        self.assertIn("FAIL (b) seed 1", out)

    def test_c_missing_form_fails(self):
        rc, out = self.run_gate({}, [], forms_used=["ExprKind::Int"])
        self.assertEqual(rc, 1)
        self.assertIn("FAIL (c)", out)


@unittest.skipUnless(HAVE_BIN, "release compiler not built")
class OracleAndReducer(unittest.TestCase):
    def test_oracle_classes(self):
        d = oracle.work_dir('afz_test_')
        cases = {
            "OK": 'pub fn main() { arena a { let b = bytes_new_in(a, 8); print(bytes_len(b)); }; }\n',
            "REJECT": "pub fn main() { let x: Int = true; print(x); }\n",
        }
        if oracle.classify(os.path.join(HERE, "corpus", "escapes", "r10_b1_fn_question_fill.cm"))[0] == "BUG_ASAN":
            cases["BUG_ASAN"] = open(os.path.join(HERE, "corpus", "escapes", "r10_b1_fn_question_fill.cm")).read()
        for want, src in cases.items():
            p = os.path.join(d, want + ".cm")
            open(p, "w").write(src)
            self.assertEqual(oracle.classify(p)[0], want, want)

    def test_reducer_shrinks_and_keeps_the_class(self):
        src = gen.generate(19)[0]  # seed 2 became REJECT with lane 035e; 19 (R10-B1 family) is BUG_ASAN on main
        # add ballast that the reducer must delete
        src = src.replace("pub fn main() {", "fn ballast(x: Int): Int { x + 1 }\npub fn main() {\n    print(ballast(2));")
        d = oracle.work_dir('afz_test_')
        p = os.path.join(d, "b.cm")
        open(p, "w").write(src)
        cls = oracle.classify(p)
        if cls[0] != "BUG_ASAN":
            self.skipTest("seed 19 is %s on this compiler" % (cls,))
        out = reducer.reduce_text(src)
        self.assertLess(len(out.splitlines()), len(src.splitlines()))
        self.assertNotIn("ballast", out)
        open(p, "w").write(out)
        self.assertEqual(oracle.classify(p), cls)


@unittest.skipUnless(HAVE_BIN, "release compiler not built")
class RuntimeGuard(unittest.TestCase):
    """The arena guard (ARENA_SOUNDNESS_DESIGN.md section 4): the interpreter fails loudly on a read of an escaped arena
    buffer, by default and with no flag. The C side is on under -DRT_FRAME_POISON and absent without it."""

    # was r4_b2_at_launders_param.cm until lane 035e made it E0202; R10-B1 (a ? launders an inner-arena payload) is
    # still accepted on main, and this variant writes 42 so a silent stale read is visible
    REPRO = os.path.join(HERE, "corpus", "escapes", "r10_b1_fn_question_fill.cm")
    MSG = "arena used after its block ended"

    def setUp(self):
        # lane 111 made this reproducer E0203/E0202; no program the checker still accepts is known to free early, so the
        # guard tests run only on a compiler that accepts it (a pre-lane-111 build, via CAIMAN_BIN). Lane 113 owns the next step.
        if oracle.classify(self.REPRO)[0] != "BUG_ASAN":
            self.skipTest("the reproducer is rejected by this compiler (lane 111); see lanes/done/111-HANDOFF.md")

    def run_cmd(self, cmd):
        env = dict(os.environ)
        env["TMPDIR"] = oracle.WORK_ROOT
        return subprocess.run(cmd, capture_output=True, text=True, env=env)

    def test_interpreter_guards_by_default(self):
        """The default binary is the guarded one: no flag, no feature; the escaped buffer read fails with the C text."""
        on = self.run_cmd([oracle.BIN, self.REPRO])
        self.assertEqual(on.returncode, 1)
        self.assertIn(self.MSG, on.stderr)

    def test_c_without_sanitizer(self):
        """Plain gcc -O0: silent without the macro; with -DRT_FRAME_POISON the guard fails loudly; the emitted C is the same."""
        d = oracle.work_dir("afz_guard_")
        c = os.path.join(d, "g.c")
        self.assertEqual(self.run_cmd([oracle.BIN, "--emit-c", self.REPRO, "-o", c]).returncode, 0)
        outs = {}
        for guard in (False, True):
            exe = os.path.join(d, "g%d" % guard)
            subprocess.run(["gcc", "-O0", "-w"] + (["-DRT_FRAME_POISON"] if guard else []) + ["-o", exe, c, "-lm"], check=True)
            outs[guard] = subprocess.run([exe], capture_output=True, text=True)
        self.assertEqual(outs[False].stdout.strip(), "42")  # the silent use-after-free the guard exists to catch
        self.assertEqual(outs[True].returncode, 1)
        self.assertIn(self.MSG, outs[True].stderr)


if __name__ == "__main__":
    unittest.main(verbosity=1)
