#!/usr/bin/env python3
"""Tests of tools/own_grid (lane 575): the rules R1 to R9 as pure functions, and the runner driven by the stub compiler
(stub.py), so no build is needed. Run: python3 tools/own_grid/test_own_grid.py (about two minutes)."""
import sys
sys.dont_write_bytecode = True
import collections, importlib, json, os, re, shutil, subprocess, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
RUN = os.path.join(HERE, "run.py")
T60 = os.path.join(REPO, "lanes", "queue", "575-data", "grid", "t60-all.jsonl.txt")

import stub  # noqa: E402
import gen   # noqa: E402

ROWS = gen.grid()[0]
S_LOOP_N = [r for r in ROWS if r[1] == "S" and r[2][0] == "N" and r[2][6] == "loop"]
IDS = [r[0] for r in S_LOOP_N[:12]]   # a dozen tier-S cells of owner N in a loop: one batch of the runner
SRC = {r[0]: r[3] for r in ROWS}
CELL7 = {r[0]: r[2] for r in ROWS}


def cl():
    return importlib.import_module("classify")


def sd(chk=None, ref=None, **eng):
    """A side as classify.py takes it: eng values are dicts with refuse, err, live (infra optional)."""
    e = {}
    for g, v in eng.items():
        e[g] = dict(refuse=None, err=None, live=None, infra=False)
        e[g].update(v)
    return dict(chk=chk, ref=ref if ref is not None else {"a": (0, "x"), "b": (0, "y")}, eng=e)


class Rules(unittest.TestCase):
    """One test per rule: R1 to R9 of the design study (5.3)."""

    def cls(self, h, b):
        return cl().cell_class(h, b)[0]

    def eng(self, h, b, g="astc"):
        return cl().engine_class(h, b)[0]

    def test_r1_both_refused(self):
        self.assertEqual(self.cls(sd("E0104"), sd("E0104")), "REFUSED")
        self.assertEqual(self.cls(sd("E0104"), sd("E0110")), "REFUSED")

    def test_r2_new_refusal(self):
        self.assertEqual(self.cls(sd("E0104"), sd(None, astc={})), "NEW-REFUSAL")

    def test_r3_new_accept(self):
        self.assertEqual(self.cls(sd(None, astc={"err": "MEM"}), sd("E0104")), "HEAD-ONLY")
        self.assertEqual(self.cls(sd(None, astc={"live": (206, 406)}), sd("E0104")), "HEAD-ONLY")
        self.assertEqual(self.cls(sd(None, astc={"live": (6, 6)}), sd("E0104")), "NEW-ACCEPT")
        self.assertEqual(self.cls(sd(None, astc={"refuse": "cgen: unsupported"}), sd("E0104")), "ENG-REFUSED")

    def test_r4_ref_changed(self):
        h = sd(None, ref={"a": (0, "x"), "b": (0, "z")}, astc={})
        self.assertEqual(self.cls(h, sd(None, astc={})), "REF-CHANGED")

    def test_r5_engine_refusals(self):
        f = cl().engine_class
        self.assertEqual(f(dict(refuse="x", err=None, live=None), dict(refuse="x", err=None, live=None))[0], "ENG-REFUSED")
        self.assertEqual(f(dict(refuse="x", err=None, live=None), dict(refuse=None, err=None, live=(6, 6)))[0], "ENG-NEW-REFUSAL")
        self.assertEqual(f(dict(refuse="x", err=None, live=None), dict(refuse=None, err="MEM", live=None))[0], "HEAD-FIX(refuses)")
        self.assertEqual(f(dict(refuse="x", err=None, live=None), dict(refuse=None, err=None, live=(6, 206)))[0], "HEAD-FIX(refuses)")
        self.assertEqual(f(dict(refuse=None, err="MEM", live=None), dict(refuse="x", err=None, live=None))[0], "HEAD-ONLY")
        self.assertEqual(f(dict(refuse=None, err=None, live=(6, 6)), dict(refuse="x", err=None, live=None))[0], "HEAD-FIX(emits)")

    def test_r6_errors(self):
        f = cl().engine_class
        n = dict(refuse=None, err=None, live=None)
        e = lambda x: dict(refuse=None, err=x, live=None)
        self.assertEqual(f(e("OUT"), n)[0], "HEAD-ONLY")
        self.assertEqual(f(e("MEM"), e("OUT"))[0], "HEAD-WORSE")
        self.assertEqual(f(e("MEM"), e("MEM"))[0], "BASE-KEPT")
        self.assertEqual(f(e("OUT"), e("MEM"))[0], "BASE-KEPT")
        self.assertEqual(f(n, e("MEM"))[0], "HEAD-FIX")
        self.assertEqual(f(dict(refuse=None, err=None, live=(6, 206)), e("MEM"))[0], "HEAD-FIX(part)")

    def test_r7_growth(self):
        f = lambda h, b: cl().engine_class(dict(refuse=None, err=None, live=h), dict(refuse=None, err=None, live=b))[0]
        self.assertEqual(f((6, 206), (6, 6)), "HEAD-ONLY")
        self.assertEqual(f((6, 6), (6, 206)), "HEAD-FIX")
        self.assertEqual(f((6, 106), (6, 206)), "BASE-KEPT")
        self.assertEqual(f((106, 206), (6, 206)), "BASE-KEPT")         # growth 100 against 200
        self.assertEqual(f((16, 216), (6, 206)), "HEAD-ONLY")          # equal growth 200, live(b) 216 > 206
        self.assertEqual(f((6, 206), (16, 216)), "BASE-KEPT")          # equal growth 200, lower count, growth not 0
        self.assertEqual(f((6, 6), (16, 16)), "HEAD-FIX")              # equal growth 0, lower count
        self.assertEqual(f((6, 6), (6, 6)), "OK")
        self.assertEqual(f((6, 206), (6, 206)), "BASE-KEPT")

    def test_r8_infra(self):
        f = cl().engine_class
        self.assertEqual(f(dict(refuse=None, err=None, live=None, infra=True), dict(refuse=None, err=None, live=None))[0], "INFRA")
        self.assertEqual(self.cls(sd(None, astc={"infra": True}), sd(None, astc={})), "INFRA")

    def test_r9_first_of_the_groups(self):
        c = self.cls(sd(None, mir={"err": "OUT"}, astc={"err": "MEM"}), sd(None, mir={}, astc={}))
        self.assertEqual(c, "HEAD-ONLY")
        c = self.cls(sd(None, mir={"refuse": "not lowered"}, astc={"err": "MEM"}), sd(None, mir={}, astc={"err": "OUT"}))
        self.assertEqual(c, "HEAD-WORSE")
        c = self.cls(sd(None, mir={"refuse": "x"}, astc={}), sd(None, mir={}, astc={}))
        self.assertEqual(c, "ENG-NEW-REFUSAL")
        self.assertEqual(self.cls(sd(None, mir={}, astc={}), sd(None, mir={}, astc={})), "OK")
        order = cl().ORDER
        self.assertEqual(order[:5], ["HEAD-ONLY", "HEAD-WORSE", "NEW-REFUSAL", "REF-CHANGED", "ENG-NEW-REFUSAL"])
        self.assertEqual(order[-2:], ["OK", "REFUSED"])
        self.assertEqual(cl().BLOCKING, order[:5])

    def test_right_for_the_round_metric(self):
        r = cl().right
        self.assertTrue(r(sd(None, astc={"live": (6, 6)})))
        self.assertFalse(r(sd(None, astc={"live": (6, 206)})))
        self.assertFalse(r(sd(None, astc={"err": "MEM"})))
        self.assertIsNone(r(sd(None, astc={"refuse": "x"})))
        self.assertIsNone(r(sd("E0104", astc={})))


class T60Records(unittest.TestCase):
    def test_189_records_give_the_review_counts(self):
        c = cl()
        recs = [json.loads(l) for l in open(T60) if l.strip()]
        self.assertEqual(len(recs), 189)
        head, base = {}, {}
        for r in recs:
            (head if r["bin"] == "head" else base).setdefault(r["prog"], r)   # t06 has two head records: the first
        self.assertEqual(len(head), 94)
        n = collections.Counter(c.cell_class(c.from_t60(head[p]), c.from_t60(base[p]))[0] for p in head)
        self.assertEqual(dict(n), {"HEAD-ONLY": 25, "HEAD-FIX": 37, "BASE-KEPT": 10, "OK": 6, "HEAD-FIX(part)": 2, "REFUSED": 14})


# ----------------------------------------------------------------------------------------------------------------- runner
class Tool:
    """One run of run.py against the stub compiler."""

    def __init__(self, tc, spec, args, jobs=4, env=None, sub=None, name="out"):
        self.d = tempfile.mkdtemp(prefix="og_test_", dir=os.environ.get("OWN_GRID_TEST_TMP"))
        tc.addCleanup(shutil.rmtree, self.d, True)
        self.bins = stub.make_bins(os.path.join(self.d, "bin"))
        self.out = os.path.join(self.d, name)
        self.log = os.path.join(self.d, "stub.log")
        sp = os.path.join(self.d, "spec.json")
        json.dump(spec, open(sp, "w"))
        e = dict(os.environ, OWN_GRID_STUB=sp, OWN_GRID_STUB_LOG=self.log)
        e.pop("PYTHONPATH", None)
        e.update(env or {})
        cmd = [sys.executable, RUN] + ([sub] if sub else []) + ["--base-bin", self.bins["base_bin"], "--head-bin", self.bins["head_bin"],
                                                             "--base-std", self.bins["base_std"], "--head-std", self.bins["head_std"]]
        if sub != "probe":
            cmd += ["--cc", self.bins["cc"], "--out", self.out, "--jobs", str(jobs)]
        else:
            cmd += ["--cc", self.bins["cc"]]
        self.cmd = cmd + [a.replace("@D", self.d) if isinstance(a, str) else a for a in args]
        p = subprocess.run(self.cmd, capture_output=True, text=True, env=e, timeout=900)
        self.rc, self.stdout, self.stderr = p.returncode, p.stdout, p.stderr

    def file(self, n):
        return open(os.path.join(self.out, n)).read()

    def classes(self):
        rows = [l.split("\t") for l in self.file("classes.tsv").splitlines()]
        return {r[0]: dict(zip(rows[0], r)) for r in rows[1:]}

    def summary(self):
        return self.file("summary.txt")

    def logs(self):
        return [json.loads(l) for l in open(self.log)] if os.path.exists(self.log) else []

    def msg(self):
        return "rc=%s\nstdout:\n%s\nstderr:\n%s" % (self.rc, self.stdout[-3000:], self.stderr[-3000:])


def slice_of(ids):
    return "id~^(%s)$" % "|".join(re.escape(i) for i in ids)


CHANGED = {"c_tag": "changed"}
SPEC_MAIN = {
    "all": {"head": CHANGED},   # every cell's emitted C differs between the sides: all are affected
    "cells": {
        IDS[0]: {"head": dict(CHANGED, c={"leak": 1})},                                   # R7: one block a turn
        IDS[1]: {"head": dict(CHANGED, c={"report": "heap-use-after-free"})},             # R6: a sanitizer report
        IDS[2]: {"head": dict(CHANGED, emit="refuse")},                                   # head-only engine refusal
        IDS[3]: {"head": dict(CHANGED, c={"report": "heap-use-after-free"}), "base": {"c": {"report": "heap-use-after-free"}}},
        IDS[4]: {"head": dict(CHANGED, c={"report": "heap-use-after-free"}), "base": {"c": {"wrong": True}}},
        IDS[5]: {"head": dict(CHANGED, c={"werr": True})},                                # -Werror on one source line
        IDS[6]: {}, IDS[7]: {}, IDS[8]: {},                                                # clean cells (scripted, so the stub sees them)
        IDS[9]: {"head": dict(CHANGED, c={"leak": 1}), "base": {"chk": "E0104"}},         # R3, leaks: HEAD-ONLY
        IDS[10]: {"head": dict(CHANGED), "base": {"chk": "E0104"}},                       # R3, right: NEW-ACCEPT
    },
}


class Runner(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tc = unittest.TestCase()
        cls.keep = []
        cls.main = Tool(cls.tc, SPEC_MAIN, ["--slice", slice_of(IDS[:11]), "--profile", "fast", "--no-seeds"])
        cls.classes = cls.main.classes() if cls.main.rc in (1, 3) else {}

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.main.d, True)

    def test_main_run_exit_and_summary(self):
        m = self.main
        self.assertEqual(m.rc, 1, m.msg())
        s = m.summary()
        for key in ("GRAMMAR G1", "ORACLE O1", "BASE ", "HEAD ", "PROFILE fast", "CELLS 11", "AFFECTED 11", "RUN 11", "BLOCKING ", "CPU-S ", "LOAD ", "JOBS 4"):
            self.assertIn(key, s)
        self.assertNotIn("BATCH-DISAGREES", m.stdout)
        self.assertTrue(os.path.exists(os.path.join(m.out, "results.jsonl")))
        self.assertEqual(sorted(open(os.path.join(m.out, "run_ids.txt")).read().split()), sorted(IDS[:11]))

    def test_leak_of_one_block_a_turn_is_head_only_by_r7(self):
        r = self.classes[IDS[0]]
        self.assertEqual(r["class"], "HEAD-ONLY")
        self.assertEqual(r["head_live"], "206/406")
        self.assertEqual(r["base_live"], "6/6")
        self.assertEqual(r["head_kind"], "-")

    def test_sanitizer_report_on_the_head_is_head_only_by_r6(self):
        r = self.classes[IDS[1]]
        self.assertEqual(r["class"], "HEAD-ONLY")
        self.assertIn("asan:heap-use-after-free", r["head_kind"])
        self.assertEqual(r["base_kind"], "-")

    def test_head_only_engine_refusal(self):
        self.assertEqual(self.classes[IDS[2]]["class"], "ENG-NEW-REFUSAL")

    def test_both_sides_wrong_is_base_kept(self):
        r = self.classes[IDS[3]]
        self.assertEqual(r["class"], "BASE-KEPT")
        self.assertIn(IDS[3], self.main.file("rows.md"))
        self.assertIn(IDS[3], self.main.file("table.md"))

    def test_wrong_answer_that_becomes_a_report_is_head_worse(self):
        self.assertEqual(self.classes[IDS[4]]["class"], "HEAD-WORSE")

    def test_refused_cell_in_a_batch_is_taken_out_and_the_others_keep_their_verdicts(self):
        batches = [x for x in self.main.logs() if x["op"] == "emit" and x["mode"] == "batch" and not x["from_mir"]]
        by_side = {x["side"]: x["ncells"] for x in batches}
        self.assertEqual(by_side["base"], 9)    # 11 cells, 2 of them refused by the base's checker (R3): 9 accepted
        self.assertEqual(by_side["head"], 10)   # the head accepts all 11 and its emitter refuses one of them
        self.assertEqual(self.classes[IDS[0]]["class"], "HEAD-ONLY")
        self.assertEqual(self.classes[IDS[6]]["class"], "OK")

    def test_werror_failure_on_one_source_line_marks_that_cell_only(self):
        c = self.classes
        self.assertIn("head", c[IDS[5]]["werr"])
        self.assertEqual(c[IDS[5]]["class"], "HEAD-ONLY")
        others = [i for i in IDS[:11] if i != IDS[5] and c[i]["werr"] != "-"]
        self.assertEqual(others, [])
        gccs = [x for x in self.main.logs() if x["op"] == "gcc"]
        self.assertTrue(any("-Werror" in x["args"] for x in gccs))
        self.assertTrue(any("-DRT_FRAME_POISON" in x["args"] and "-O0" in x["args"] for x in gccs))
        self.assertTrue(any("-O2" in x["args"] and "-DRT_FRAME_POISON" not in x["args"] for x in gccs))
        for x in gccs:
            self.assertNotIn("-g", x["args"])

    def test_head_acceptance_of_a_cell_the_base_refuses(self):
        self.assertEqual(self.classes[IDS[9]]["class"], "HEAD-ONLY")
        self.assertEqual(self.classes[IDS[10]]["class"], "NEW-ACCEPT")
        self.assertEqual(self.classes[IDS[9]]["base_chk"], "E0104")
        for x in self.main.logs():
            if x["op"] == "emit" and x["side"] == "base":
                self.assertFalse(set(x["cells"]) & {IDS[9], IDS[10]})

    def test_clean_cells_are_ok(self):
        for i in (IDS[6], IDS[7], IDS[8]):
            self.assertEqual(self.classes[i]["class"], "OK")

    def test_blocking_count(self):
        m = re.search(r"(?m)^BLOCKING (\d+)", self.main.summary())
        want = sum(1 for c in self.classes.values() if c["class"] in cl().BLOCKING)
        self.assertEqual(int(m.group(1)), want)
        self.assertEqual(want, 6)   # HEAD-ONLY x4 (leak, report, -Werror, R3 leak), HEAD-WORSE, ENG-NEW-REFUSAL

    def test_jobs_one_and_four_give_the_same_classes(self):
        one = Tool(self, SPEC_MAIN, ["--slice", slice_of(IDS[:11]), "--profile", "fast", "--no-seeds"], jobs=1, name="out1")
        self.assertEqual(one.rc, 1, one.msg())
        self.assertEqual(one.file("classes.tsv"), self.main.file("classes.tsv"))
        shutil.rmtree(one.d, True)


class Ending(unittest.TestCase):
    def test_a_child_that_never_ends_is_infra_and_exit_3(self):
        spec = {"all": {"head": CHANGED}, "cells": {IDS[0]: {"head": dict(CHANGED, c={"hang": True})}, IDS[1]: {}}}
        t = Tool(self, spec, ["--slice", slice_of(IDS[:2]), "--profile", "fast", "--no-seeds"], env={"OWN_GRID_WALL_S": "1.5"})
        self.assertEqual(t.rc, 3, t.msg())
        self.assertEqual(t.classes()[IDS[0]]["class"], "INFRA")
        self.assertEqual(t.classes()[IDS[1]]["class"], "OK")

    def test_batch_that_disagrees_with_its_standalone_run(self):
        spec = {"all": {"head": CHANGED}, "cells": {IDS[0]: {"head": dict(CHANGED, c={"leak": 1, "only_batch": True})}, IDS[1]: {}, IDS[2]: {}}}
        t = Tool(self, spec, ["--slice", slice_of(IDS[:3]), "--profile", "fast", "--no-seeds"])
        self.assertEqual(t.rc, 3, t.msg())
        self.assertIn("BATCH-DISAGREES " + IDS[0], t.stdout)
        self.assertEqual(t.classes()[IDS[0]]["class"], "OK")   # the standalone verdict is the reported one

    def test_usage_errors_exit_2(self):
        t = Tool(self, {}, ["--slice", slice_of(IDS[:1]), "--jobs", "7"], jobs=7)
        self.assertEqual(t.rc, 2, t.msg())
        p = subprocess.run([sys.executable, RUN, "--base-bin", "/nonexistent/bin", "--head-bin", "/nonexistent/bin2", "--out", tempfile.mkdtemp()],
                           capture_output=True, text=True)
        self.assertEqual(p.returncode, 2)


class Budget(unittest.TestCase):
    def test_cells_budget_class_slice_and_order(self):
        ids = IDS[:6]
        spec = {"all": {"head": CHANGED}, "cells": {i: {} for i in ids}}
        t = Tool(self, spec, ["--slice", slice_of(ids), "--profile", "fast", "--cells", "3", "--no-seeds", "--class-slice", slice_of([sorted(ids)[5]])])
        self.assertEqual(t.rc, 0, t.msg())
        run = open(os.path.join(t.out, "run_ids.txt")).read().split()
        s = sorted(ids)
        self.assertEqual(sorted(run), sorted(s[:3] + [s[5]]))
        self.assertIn("NOT-RUN 2", t.summary())
        self.assertIn("RUN 4", t.summary())

    def test_unaffected_cells_are_not_run(self):
        t = Tool(self, {}, ["--slice", slice_of(IDS[:4]), "--profile", "fast", "--no-seeds"])
        self.assertEqual(t.rc, 0, t.msg())
        self.assertIn("AFFECTED 0", t.summary())
        self.assertIn("BLOCKING 0", t.summary())
        self.assertEqual([x for x in t.logs() if x["op"] == "gcc"], [])


class Changed(unittest.TestCase):
    def test_changed_trims_the_artifacts_compared(self):
        spec = {"cells": {IDS[0]: {"head": {"mirc": "differs"}}, IDS[1]: {}}}      # only the MIR C text differs
        t = Tool(self, spec, ["--slice", slice_of(IDS[:2]), "--no-seeds", "--changed", "prototype/src/cgen.rs", "runtime/rt_pool.h"])
        self.assertEqual(t.rc, 0, t.msg())
        self.assertIn("AFFECTED 0", t.summary())
        t = Tool(self, spec, ["--slice", slice_of(IDS[:2]), "--no-seeds", "--changed", "prototype/src/cgen_mir.rs"])
        self.assertIn("AFFECTED 1", t.summary())
        self.assertIn("mirc=1", t.summary())
        t = Tool(self, spec, ["--slice", slice_of(IDS[:2]), "--no-seeds"])
        self.assertIn("AFFECTED 1", t.summary())      # no --changed: everything is compared


class CheckProfile(unittest.TestCase):
    SPEC = {"cells": {
        IDS[0]: {"head": {"chk": "E0104"}},                                     # R2
        IDS[1]: {"base": {"chk": "E0104"}, "head": {"c_tag": "x"}},            # R3, right
        IDS[2]: {"base": {"chk": "E0104"}, "head": {"c_tag": "x", "c": {"leak": 1}}},   # R3, leaks
        IDS[3]: {"base": {"chk": "E0104"}, "head": {"chk": "E0104"}},          # R1
    }}

    def test_head_refusal_of_a_cell_the_base_accepts_is_new_refusal(self):
        t = Tool(self, self.SPEC, ["--slice", slice_of(IDS[:6]), "--profile", "check"])
        self.assertEqual(t.rc, 1, t.msg())
        c = t.classes()
        self.assertEqual(c[IDS[0]]["class"], "NEW-REFUSAL")
        self.assertEqual(c[IDS[0]]["head_chk"], "E0104")
        self.assertEqual(c[IDS[1]]["class"], "NEW-ACCEPT")
        self.assertEqual(c[IDS[2]]["class"], "HEAD-ONLY")
        self.assertIn("PROFILE check", t.summary())
        for x in t.logs():
            if x["op"] == "emit":
                self.assertEqual(x["side"], "head")      # the check profile emits nothing on the base side, and only for R3 cells
                self.assertTrue(set(x["cells"]) <= {IDS[1], IDS[2]} or x["cells"] == [])

    def test_expect_excuses_a_blocking_slice(self):
        spec = {"cells": {IDS[0]: {"head": {"chk": "E0104"}}}}
        t = Tool(self, spec, ["--slice", slice_of(IDS[:3]), "--profile", "check", "--expect", "NEW-REFUSAL:" + slice_of(IDS[:1])])
        self.assertEqual(t.rc, 0, t.msg())
        self.assertIn("BLOCKING 0", t.summary())
        self.assertIn("EXPECTED 1", t.summary())
        self.assertEqual(t.classes()[IDS[0]]["status"], "EXPECTED")
        self.assertIn("EXPECTED", t.stdout)
        t2 = Tool(self, spec, ["--slice", slice_of(IDS[:3]), "--profile", "check", "--expect", "NEW-REFUSAL:" + slice_of(IDS[1:2])])
        self.assertEqual(t2.rc, 1, t2.msg())


class Seeds(unittest.TestCase):
    def test_seeds_run_through_the_standalone_pipeline_and_follow_the_slice(self):
        spec = {"all": {"head": CHANGED}, "cells": {IDS[0]: {"head": dict(CHANGED, c={"leak": 1})}}}
        d = tempfile.mkdtemp(prefix="og_seeds_")
        self.addCleanup(shutil.rmtree, d, True)
        for n, i in (("s_twin", IDS[0]), ("s_other", IDS[1])):
            open(os.path.join(d, n + ".cm.txt"), "w").write(SRC[i])
        open(os.path.join(d, "seeds.tsv"), "w").write("file\tsource review\ttwin cell id\ns_twin.cm.txt\ttest\t%s\ns_other.cm.txt\ttest\tnone\n" % IDS[0])
        t = Tool(self, spec, ["--slice", slice_of(IDS[:1]), "--profile", "full", "--seeds-tsv", os.path.join(d, "seeds.tsv")])
        self.assertEqual(t.rc, 1, t.msg())
        c = t.classes()
        self.assertEqual(c["seed:s_twin.cm.txt"]["class"], "HEAD-ONLY")
        self.assertNotIn("seed:s_other.cm.txt", c)
        self.assertEqual(c[IDS[0]]["class"], "HEAD-ONLY")
        t2 = Tool(self, spec, ["--slice", slice_of(IDS[:1]), "--profile", "full", "--no-seeds"])
        self.assertNotIn("seed:s_twin.cm.txt", t2.classes())


class Probe(unittest.TestCase):
    def test_probe_on_a_cells_own_text_and_on_a_program_no_cell_writes(self):
        i = IDS[0]
        d = tempfile.mkdtemp(prefix="og_probe_")
        self.addCleanup(shutil.rmtree, d, True)
        own = os.path.join(d, "own.cm")
        open(own, "w").write(SRC[i].replace("let n = 5;", "let n = 77;"))
        esc = os.path.join(d, "esc.cm")
        open(esc, "w").write(SRC[i].replace("discard { mkN(i).buf };", "discard { mkN(i).buf }; discard { mkN(i + 1).buf };"))
        self.assertNotEqual(SRC[i], open(esc).read())
        ren = os.path.join(d, "ren.cm")
        open(ren, "w").write(SRC[i].replace("var s = 0;", "var t = 0;").replace("s = s + 1;", "t = t + 1;").replace("print(s);", "print(t);").replace("mkN", "mkn"))
        spec = {"all": {"head": CHANGED}, "cells": {i: {"head": dict(CHANGED, c={"leak": 1})}}}
        t = Tool(self, spec, [own, esc, ren], sub="probe")
        self.assertEqual(t.rc, 0, t.msg())
        out = t.stdout
        self.assertIn("class: " + gen.class_key(CELL7[i]), out)
        self.assertIn("HEAD-ONLY", out)
        self.assertIn("class: ESCAPE", out)
        self.assertEqual(out.count("class: " + gen.class_key(CELL7[i])), 2)   # the cell's own text, and the same with other names
        self.assertEqual(out.count("class: "), 3)

    def test_probe_writes_an_escape_record_to_the_round_log(self):
        i = IDS[0]
        d = tempfile.mkdtemp(prefix="og_probe_")
        self.addCleanup(shutil.rmtree, d, True)
        esc = os.path.join(d, "esc.cm")
        open(esc, "w").write(SRC[i].replace("discard { mkN(i).buf };", "discard { mkN(i).buf }; discard { mkN(i + 1).buf };"))
        log = os.path.join(d, "log.jsonl")
        # a program no cell writes, blocking on the head: an escape record of the round
        spec = {"unmatched": {"head": {"c_tag": "x", "c": {"leak": 1}}}}
        t = Tool(self, spec, ["--round-log", log, "--round", "1", esc], sub="probe")
        self.assertEqual(t.rc, 0, t.msg())
        recs = [json.loads(l) for l in open(log)]
        self.assertEqual([(r["kind"], r["round"]) for r in recs], [("escape", 1)])
        # a program no cell writes that is clean: no record
        log2 = os.path.join(d, "log2.jsonl")
        t = Tool(self, {}, ["--round-log", log2, "--round", "1", esc], sub="probe")
        self.assertFalse(os.path.exists(log2))


def record(round, block, right, notright, blocking=None, **kw):
    r = dict(kind="round", round=round, head="h%d" % round, base="b", grammar="G1", oracle="O1", block=block, head_only=block, head_worse=0,
             eng_new_refusal=0, right=len(right), wrong=len(notright), refused=0, rho=len(right) / max(1, len(right) + len(notright)),
             blocking=blocking or {}, right_ids=sorted(right), notright_ids=sorted(notright))
    r.update(kw)
    return r


class Rounds(unittest.TestCase):
    def table(self, recs):
        d = tempfile.mkdtemp(prefix="og_rounds_")
        self.addCleanup(shutil.rmtree, d, True)
        f = os.path.join(d, "log.jsonl")
        open(f, "w").write("".join(json.dumps(r) + "\n" for r in recs))
        p = subprocess.run([sys.executable, RUN, "rounds", f], capture_output=True, text=True)
        return p

    def test_flip_and_stop_replan(self):
        r0 = record(0, 4, {"a", "b", "c"}, {"d", "e"}, {"x": "HEAD-ONLY"})
        r2 = record(2, 3, {"a", "b", "d"}, {"c", "e"}, {"x": "HEAD-ONLY", "y": "HEAD-WORSE"})
        p = self.table([r0, r2])
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("STOP: re-plan", p.stdout)
        line = next(l for l in p.stdout.splitlines() if l.split()[:1] == ["2"])
        cols = line.split()
        self.assertEqual(cols[:6], ["2", "3", "3", "2", "0", "0.600"])
        self.assertEqual(cols[6:9], ["1", "1", "0"])      # NEW 1 (y), FLIP 1 (c), ESC 0

    def test_no_progress_t2_and_converging_series(self):
        recs = [record(0, 4, {"a"}, {"b", "c"}), record(1, 4, {"a", "b"}, {"c"})]
        self.assertNotIn("STOP", self.table(recs).stdout)
        self.assertIn("one more round allowed", self.table(recs).stdout)
        recs.append(record(2, 4, {"a", "b", "c"}, set()))
        p = self.table(recs)
        self.assertIn("STOP: re-plan", p.stdout)      # BLOCK_2 >= BLOCK_1 > 0
        good = [record(0, 4, {"a"}, {"b", "c"}), record(1, 2, {"a", "b"}, {"c"}), record(2, 0, {"a", "b", "c"}, set())]
        p = self.table(good)
        self.assertNotIn("STOP", p.stdout)
        self.assertIn("done", p.stdout)

    def test_escapes_t3(self):
        recs = [record(1, 2, {"a"}, {"b"}), dict(kind="escape", round=1, file="p1.cm", cls="HEAD-ONLY"), dict(kind="escape", round=2, file="p2.cm", cls="HEAD-ONLY"),
                record(2, 1, {"a", "b"}, set())]
        p = self.table(recs)
        self.assertIn("STOP: re-plan", p.stdout)


class Grammar(unittest.TestCase):
    def test_gen_check_and_forms_check(self):
        p = subprocess.run([sys.executable, os.path.join(HERE, "gen.py"), "--check"], capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stdout[-800:] + p.stderr[-800:])
        if not os.path.exists(os.path.join(HERE, "forms.py")):
            self.skipTest("forms.py not written yet")
        p = subprocess.run([sys.executable, os.path.join(HERE, "forms.py"), "--check"], capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stdout[-800:] + p.stderr[-800:])

    def test_class_key_and_axes_contract(self):
        c = CELL7[IDS[0]]
        self.assertEqual(gen.class_key(c).count("|"), 3)
        self.assertEqual(sorted(gen.axes(c)), ["bind", "ckind", "cons", "ctx", "deliv", "owner", "pay", "wrap"])
        text = gen.batch_program([CELL7[i] for i in IDS[:3]])
        self.assertEqual(len(gen.batch_lines([CELL7[i] for i in IDS[:3]])), len(text.splitlines()))

    def test_wrap_with_has_bound_counted_value_and_d5_selects_it(self):
        rows, _ = gen.grid()
        bound_counted_with = [
            r for r in rows
            if r[2][0] == "N" and r[2][2] == "node" and r[2][4] == "with" and gen.axes(r[2])["ckind"] == "own"
        ]
        self.assertGreater(len(bound_counted_with), 0, "Grammar G1 lacks a bound counted `with` value cell")
        # D5 replay on --slice wrap=with must select > 0 affected cells when counted `with` values change
        spec = {"cells": {r[0]: {"head": CHANGED} for r in bound_counted_with}}
        t = Tool(self, spec, ["--slice", "wrap=with", "--profile", "full", "--no-seeds"])
        self.assertEqual(t.rc, 0, t.msg())
        m = re.search(r"(?m)^AFFECTED (\d+)", t.summary())
        self.assertIsNotNone(m, t.summary())
        self.assertGreater(int(m.group(1)), 0, t.summary())


if __name__ == "__main__":
    unittest.main()
