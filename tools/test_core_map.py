#!/usr/bin/env python3
"""Tests of tools/core_map.py cost classes and test-id parsing (docs/spec/CORE_MAP_SPEC.md)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import core_map as cm  # noqa: E402


class CostClasses(unittest.TestCase):
    def test_olog_is_allowed(self):
        self.assertIn("Olog", cm.COSTS)

    def test_unknown_class_is_not_allowed(self):
        for bad in ("Ologn", "On2", "O(1)", "log"):
            self.assertNotIn(bad, cm.COSTS)

    def test_existing_classes_kept(self):
        self.assertTrue({"O1", "On", "syscall", "alloc"} <= cm.COSTS)


class TestIds(unittest.TestCase):
    def test_std16_ids_are_recognised(self):
        ids = cm.std_tests(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
        self.assertIn("std16_data_12", ids)
        self.assertIn("std_data_01", ids)


class BaselineGate(unittest.TestCase):
    """The gate on bench/core_baselines.json checks generated facts only (lane 149, K1)."""

    def tree(self, baselines):
        import json, shutil, tempfile
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "runtime")); os.makedirs(os.path.join(d, "bench"))
        open(os.path.join(d, "runtime", "rt_x.h"), "w").write(
            "// core: id=runtime.rt_x.rt_f cost=O1 alloc=no syscalls=0 hot=none\nstatic inline int rt_f(int a) {\n return a;\n}\n")
        json.dump(baselines, open(os.path.join(d, "bench", "core_baselines.json"), "w"))
        return d

    def problems(self, baselines):
        return cm.scan(self.tree(baselines))["problems"]

    def real(self, instr):
        b = {"instr": instr, "per": "x", "commit": "abc", "metric_source": "counters", "host": "h"}
        b["seal"] = cm.seal("runtime.rt_x.rt_f", b)
        return b

    def test_sealed_real_baseline_and_coded_none_pass(self):
        self.assertEqual(self.problems({"runtime.rt_x.rt_f": self.real(100)}), [])
        self.assertEqual(self.problems({"runtime.rt_x.rt_f": {"none": "no-bench"}}), [])

    def test_hand_edited_number_fails(self):
        b = self.real(100); b["instr"] = 90
        self.assertTrue(any("not written by" in p for p in self.problems({"runtime.rt_x.rt_f": b})))

    def test_missing_entry_fails(self):
        self.assertTrue(any("no baseline for runtime.rt_x.rt_f" in p for p in self.problems({})))

    def test_none_without_a_code_fails(self):
        self.assertTrue(any("without a reason code" in p for p in self.problems({"runtime.rt_x.rt_f": {"none": "later"}})))

    def test_runtime_tests_directory_is_not_scanned(self):
        d = self.tree({"runtime.rt_x.rt_f": {"none": "no-bench"}})
        os.makedirs(os.path.join(d, "runtime", "tests"))
        open(os.path.join(d, "runtime", "tests", "harness.h"), "w").write("static long t_now_us(void) {\n return 0;\n}\n")
        r = cm.scan(d, True)
        self.assertEqual(r["problems"], [])
        self.assertEqual([m for m in r["missing"] if "tests" in m["file"]], [])


class FlaggedSealed(unittest.TestCase):
    """B-780: a flagged row whose id already has a sealed instr baseline must not pass silently."""

    ID = "runtime.rt_x.rt_f"

    def setUp(self):
        import json, shutil, tempfile
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)
        os.makedirs(os.path.join(self.d, "runtime")); os.makedirs(os.path.join(self.d, "bench"))
        open(os.path.join(self.d, "runtime", "rt_x.h"), "w").write(
            "// core: id=%s cost=O1 alloc=no syscalls=0 hot=none\nstatic inline int rt_f(int a) {\n return a;\n}\n" % self.ID)
        b = {"instr": 43529, "per": "x", "commit": "abc", "metric_source": "counters", "host": "h", "gcc": "13.2.0"}
        b["seal"] = cm.seal(self.ID, b)
        self.base = {self.ID: b}
        self.bpath = os.path.join(self.d, "bench", "core_baselines.json")
        json.dump(self.base, open(self.bpath, "w"))
        self.res = os.path.join(self.d, "res.json")
        json.dump({"schema": "caiman-bench/1", "rows": [{
            "row": 0, "verdict": "pass", "unit": "rt_f", "name": "rt_f", "n": 8192,
            "provenance": {"build_profile": "release", "gcc": "13.2.0", "date": "2026-10-23", "compiler_commit": "abc", "host": "h"},
            "metric_source": "counters", "reached": ["rt_f"], "per_call": {"instr": 48028}, "flags": ["non-linear"]}]},
            open(self.res, "w"))

    def run_main(self, argv):
        import contextlib, io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = cm.baselines_main(self.d, ["--from", self.res] + argv)
        return rc, buf.getvalue()

    def test_flagged_row_with_sealed_baseline_exits_1(self):
        import json
        before = open(self.bpath).read()
        rc, out = self.run_main([])
        self.assertEqual(rc, 1)
        self.assertIn(self.ID, out)
        self.assertIn("43529", out)
        self.assertIn("48028", out)
        self.assertEqual(open(self.bpath).read(), before)
        self.assertEqual(json.load(open(self.bpath)), self.base)

    def decisions(self, text):
        open(os.path.join(self.d, "DECISIONS.md"), "w").write("## Round 1\n\n%s\n" % text)

    def test_decisions_line_accepts_flagged_row(self):
        import json
        # B-780b: a DECISIONS line that names the id and says 'flagged' passes with no command-line option
        self.decisions("%s flagged accepted" % self.ID)
        rc, out = self.run_main([])
        self.assertEqual(rc, 0, out)
        # the accepted row is never rewritten from the flagged number
        self.assertEqual(json.load(open(self.bpath)), self.base)
        # no line for the row: exit 1, with or without the (no-op) option
        self.decisions("no line for it")
        self.assertEqual(self.run_main([])[0], 1)
        self.assertEqual(self.run_main(["--accept-flagged"])[0], 1)
        # a line that names the id without the word 'flagged' does not accept it
        self.decisions("%s accepted" % self.ID)
        self.assertEqual(self.run_main([])[0], 1)
        # a line that says 'flagged' about a different id does not accept this row (planted-defect guard)
        self.decisions("runtime.rt_y.rt_g flagged accepted")
        self.assertEqual(self.run_main([])[0], 1)
        # the option is a harmless no-op: it adds nothing to a valid line
        self.decisions("%s flagged accepted" % self.ID)
        self.assertEqual(self.run_main(["--accept-flagged"])[0], 0)

    def test_flagged_row_without_baseline_still_exits_0(self):
        import json
        json.dump({self.ID: {"none": "no-bench"}}, open(self.bpath, "w"))
        rc, out = self.run_main([])
        self.assertEqual(rc, 0)
        self.assertIn("skipped", out)


class NestedStdPackages(unittest.TestCase):
    """Lane 340 (D7, B-979): `std/<dir>/*.cm` of a nested package with a caiman.toml are core pieces with ids std.<stem>.<fn>."""

    ENTRY = "// core: id=%s cost=O1 alloc=no syscalls=0 hot=none\nfn %s(a: Int): Int {\n    a\n}\n"

    def tree(self, nested_entry=True, with_manifest=True):
        import json, shutil, tempfile
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "std", "h2")); os.makedirs(os.path.join(d, "bench")); os.makedirs(os.path.join(d, "std", "plain"))
        open(os.path.join(d, "std", "flat.cm"), "w").write(self.ENTRY % ("std.flat.flat_one", "flat_one"))
        if with_manifest:
            open(os.path.join(d, "std", "h2", "caiman.toml"), "w").write('package = "h2"\nlayer = 3\n')
        open(os.path.join(d, "std", "h2", "h2.cm"), "w").write(
            self.ENTRY % ("std.h2.h2_one", "h2_one") if nested_entry else "fn h2_one(a: Int): Int {\n    a\n}\n")
        open(os.path.join(d, "std", "plain", "p.cm"), "w").write("fn plain_one(a: Int): Int {\n    a\n}\n")  # no manifest: not a package
        json.dump({"std.flat.flat_one": {"none": "no-bench"}}, open(os.path.join(d, "bench", "core_baselines.json"), "w"))
        return d

    def test_a_nested_package_file_is_listed_with_the_flat_id_scheme(self):
        rels = {rel: layer for _, rel, _, layer in cm.layer_files(self.tree())}
        self.assertEqual(rels.get("std/h2/h2.cm"), "std")
        self.assertEqual(rels.get("std/flat.cm"), "std")

    def test_a_directory_without_a_manifest_is_ignored(self):
        self.assertNotIn("std/plain/p.cm", [rel for _, rel, _, _ in cm.layer_files(self.tree())])

    def test_the_flat_files_are_unchanged(self):
        d = self.tree()
        flat = [rel for _, rel, _, _ in cm.layer_files(d) if rel.count("/") == 1]
        self.assertEqual(flat, ["std/flat.cm"])

    def test_the_nested_piece_has_the_id_and_needs_a_baseline(self):
        res = cm.scan(self.tree())
        ids = {p["id"] for p in res["pieces"]}
        self.assertEqual(ids, {"std.flat.flat_one", "std.h2.h2_one"})
        self.assertEqual(res["problems"], ["std/h2/h2.cm:1: no baseline for std.h2.h2_one in bench/core_baselines.json"])

    def test_a_function_without_an_entry_in_a_package_that_has_entries_is_a_problem(self):
        d = self.tree()
        with open(os.path.join(d, "std", "h2", "h2.cm"), "a") as f:
            f.write("pub fn h2_two(a: Int): Int {\n    a\n}\n")
        res = cm.scan(d)
        self.assertTrue(any("std/h2/h2.cm" in p and "h2_two" in p and "no core entry" in p for p in res["problems"]), res["problems"])

    def test_a_nested_package_marks_its_public_functions_with_pub_and_a_private_fn_needs_no_entry(self):
        # Train T32 (std/tls is the first nested package with entries): `pub fn` is public there, a bare `fn` is private.
        d = self.tree()
        with open(os.path.join(d, "std", "h2", "h2.cm"), "a") as f:
            f.write("fn h2_private(a: Int): Int {\n    a\n}\n")
        res = cm.scan(d)
        self.assertFalse(any("h2_private" in p for p in res["problems"]), res["problems"])
        entry = "// core: id=std.h2.h2_pub cost=O1 alloc=no syscalls=0 hot=none\npub fn h2_pub(a: Int): Int {\n    a\n}\n"
        with open(os.path.join(d, "std", "h2", "h2.cm"), "a") as f:
            f.write(entry)
        res = cm.scan(d)
        self.assertIn("std.h2.h2_pub", {p["id"] for p in res["pieces"]})

    def test_a_package_with_no_entry_at_all_is_a_note_not_a_problem(self):
        res = cm.scan(self.tree(nested_entry=False))
        self.assertEqual({p["id"] for p in res["pieces"]}, {"std.flat.flat_one"})
        self.assertEqual(res["problems"], [])
        self.assertTrue(any(n.startswith("std/h2:") and "no `// core:` entry yet" in n for n in res["notes"]), res["notes"])


class NotHotAlias(unittest.TestCase):
    """Lane 908 (B-1205, C1): `not-hot` is an alias of `no-bench`; the baselines writer stores the normalised code."""

    def tree(self):
        import json, shutil, tempfile
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "runtime")); os.makedirs(os.path.join(d, "bench"))
        open(os.path.join(d, "runtime", "rt_x.h"), "w").write(
            "// core: id=runtime.rt_x.rt_f cost=O1 alloc=no syscalls=0 hot=none\nstatic inline int rt_f(int a) {\n return a;\n}\n")
        json.dump({}, open(os.path.join(d, "bench", "core_baselines.json"), "w"))
        return d

    def test_not_hot_is_stored_as_no_bench(self):
        import json
        d = self.tree()
        rc = cm.baselines_main(d, ["--reason", "runtime.rt_x.rt_f=not-hot", "--write"])
        self.assertEqual(rc, 0)
        self.assertEqual(json.load(open(os.path.join(d, "bench", "core_baselines.json"))), {"runtime.rt_x.rt_f": {"none": "no-bench"}})
        self.assertEqual(cm.scan(d)["problems"], [])

    def test_other_words_are_still_refused(self):
        d = self.tree()
        self.assertEqual(cm.baselines_main(d, ["--reason", "runtime.rt_x.rt_f=not-hotter", "--write"]), 2)


class SpawnEdge(unittest.TestCase):
    """A test body that holds `spawn f(...)` reaches runtime.rt_sched.rt_spawn: testlower::reached_of_test records the name of
    the spawned function and never the builtin, so core_map adds that edge (cgen lowers `spawn` to a call of rt_spawn)."""

    REL = "prototype/tests/t_spawn_01.cm"
    SRC = "fn worker(a: Int): Int {\n    a\n}\n// expect: ok, allocs<=8\ntest \"spawns\" {\n%s\n}\n"

    def tree(self, body):
        import json, shutil, tempfile
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "runtime")); os.makedirs(os.path.join(d, "bench"))
        os.makedirs(os.path.join(d, "prototype", "tests"))
        open(os.path.join(d, "runtime", "rt_sched.h"), "w").write(
            "// core: id=runtime.rt_sched.rt_spawn cost=alloc alloc=yes syscalls=0 hot=none tune=x\n"
            "static inline int64_t rt_spawn(const char* name, rt_fhdr* fr) {\n return 0;\n}\n")
        json.dump({"runtime.rt_sched.rt_spawn": {"none": "no-bench"}}, open(os.path.join(d, "bench", "core_baselines.json"), "w"))
        src = self.SRC % body
        open(os.path.join(d, self.REL), "w").write(src)
        line = src.split("\n").index('test "spawns" {') + 1
        with open(os.path.join(d, "prototype", "tests", "test_index.jsonl"), "w") as f:
            for engine in ("c", "interp"):
                f.write(json.dumps({"unit": "%s:%d" % (self.REL, line), "file": self.REL, "line": line, "name": "spawns",
                                    "kind": "test", "engine": engine, "verdict": "pass", "agree": True,
                                    "reached": ["worker"], "codes": []}) + "\n")
        return d

    def piece(self, body):
        res = cm.scan(self.tree(body))
        return [p for p in res["pieces"] if p["id"] == "runtime.rt_sched.rt_spawn"][0]

    def test_a_spawning_unit_reaches_rt_spawn_on_both_engines(self):
        p = self.piece("    let h = spawn worker(1);\n    check h == 1;")
        self.assertEqual(p["tests"], ["t_spawn_01"])
        self.assertIn("diff", p["test_kinds"])

    def test_a_unit_that_only_calls_does_not_reach_it(self):
        p = self.piece("    let h = worker(1);\n    check h == 1;")
        self.assertEqual(p["tests"], [])
        self.assertNotIn("diff", p["test_kinds"])

    def test_the_word_in_a_string_or_a_comment_is_not_an_edge(self):
        p = self.piece('    let s = "spawn worker(1)";\n    // spawn worker(2)\n    check s == "x";')
        self.assertEqual(p["tests"], [])


class RecordedLines(unittest.TestCase):
    """Lane 908 (B-1414, C3): `--check` reports a recorded line number of CORE_MAP.json that no longer matches the source."""

    ENTRY = "// core: id=std.flat.flat_one cost=O1 alloc=no syscalls=0 hot=none\nfn flat_one(a: Int): Int {\n    a\n}\n"

    def setUp(self):
        import json, shutil, tempfile
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)
        os.makedirs(os.path.join(self.d, "std")); os.makedirs(os.path.join(self.d, "bench")); os.makedirs(os.path.join(self.d, "docs", "generated"))
        self.src = os.path.join(self.d, "std", "flat.cm")
        open(self.src, "w").write(self.ENTRY)
        json.dump({"std.flat.flat_one": {"none": "no-bench"}}, open(os.path.join(self.d, "bench", "core_baselines.json"), "w"))
        self.assertEqual(self.main(["--root", self.d]), 0)  # writes CORE_MAP.json with the line recorded now

    def main(self, argv):
        import contextlib, io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = cm.main(argv)
        self.out = buf.getvalue()
        return rc

    def test_unchanged_source_passes_check(self):
        self.assertEqual(self.main(["--root", self.d, "--check"]), 0, self.out)
        self.assertNotIn("moved", self.out)

    def test_a_moved_function_is_reported(self):
        open(self.src, "w").write("// one line added above the entry\n" + self.ENTRY)
        self.assertEqual(self.main(["--root", self.d, "--check"]), 1, self.out)
        self.assertIn("std.flat.flat_one", self.out)
        self.assertIn("recorded at std/flat.cm:2", self.out)
        self.assertIn("now std/flat.cm:3", self.out)

    def test_check_does_not_write_the_recorded_file(self):
        before = open(os.path.join(self.d, "CORE_MAP.json")).read()
        open(self.src, "w").write("// moved\n" + self.ENTRY)
        self.main(["--root", self.d, "--check"])
        self.assertEqual(open(os.path.join(self.d, "CORE_MAP.json")).read(), before)


if __name__ == "__main__":
    unittest.main()
