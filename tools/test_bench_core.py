#!/usr/bin/env python3
"""Tests for the bench core's Python side (lane 049, check C3): `core_map.py baselines` is the only writer, the five reason
codes are enforced, the ratchet (3 percent or 50 instructions) rejects a regression and shrinks the baseline on an improvement,
and `graph.py q diff --kind bench` compares two results files. Standard library only: `python3 tools/test_bench_core.py`."""
import contextlib, io, json, os, shutil, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import core_map  # noqa: E402
import graph  # noqa: E402

STD = """// core: id=std.k.f cost=On alloc=no syscalls=0 hot=none tune=none
fn f(x: Int): Int {
    x
}

// core: id=std.k.g cost=O1 alloc=no syscalls=0 hot=none tune=none
fn g(x: Int): Int {
    x
}
"""
PROV = {"compiler_commit": "c0ffee01", "date": "2026-10-19", "host": "testhost", "gcc": "cc (GCC) 16.2.1 20260810", "flags": "-O2", "build_profile": "release"}


def results(instr, source="counters", flags=None, row=0, fn="f", profile="release", gcc=None, verdict="pass", mode=None, program_c_hash=None, runtime_c_hash=None):
    prov = dict(PROV, build_profile=profile)
    if gcc:
        prov["gcc"] = gcc
    r = {"schema": "caiman-bench/1", "unit": "bench/k_bench.cm:3", "name": "1000", "verdict": verdict, "reached": [fn], "row": row, "n": 1024,
         "metric_source": source, "per_call": {"instr": instr}, "flags": flags or [], "provenance": prov}
    if mode is not None:
        r["mode"] = mode
    if program_c_hash is not None:
        r["program_c_hash"] = program_c_hash
    if runtime_c_hash is not None:
        r["runtime_c_hash"] = runtime_c_hash
    return {"schema": "caiman-bench/1", "provenance": prov, "rows": [r]}


class Core(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="b049")
        os.makedirs(os.path.join(self.root, "std"))
        os.makedirs(os.path.join(self.root, "bench/results"))
        os.makedirs(os.path.join(self.root, "docs/generated"))
        open(os.path.join(self.root, "std/k.cm"), "w").write(STD)
        self.base({"std.k.f": {"none": "no-bench"}, "std.k.g": {"none": "not-benchable: process setup"}})

    def tearDown(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def base(self, d):
        json.dump(d, open(os.path.join(self.root, "bench/core_baselines.json"), "w"), indent=1)

    def res(self, name, doc):
        p = os.path.join(self.root, "bench/results/%s.json" % name)
        json.dump(doc, open(p, "w"))
        return p

    def baselines(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = core_map.main(["baselines", "--root", self.root] + list(args))
        return rc, out.getvalue()

    def current(self):
        return json.load(open(os.path.join(self.root, "bench/core_baselines.json")))

    def check(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = core_map.main(["--check", "--root", self.root])
        return rc, out.getvalue()

    def test_writer_fills_a_none_and_check_stays_green(self):
        p = self.res("a", results(1000))
        rc, out = self.baselines("--from", p, "--write")
        self.assertEqual(rc, 0, out)
        b = self.current()["std.k.f"]
        self.assertEqual((b["instr"], b["commit"], b["metric_source"]), (1000, "c0ffee01", "counters"))
        self.assertEqual(self.check()[0], 0, self.check()[1])

    def test_a_hand_edited_number_fails_the_check(self):
        self.baselines("--from", self.res("a", results(1000)), "--write")
        d = self.current()
        d["std.k.f"]["instr"] = 10
        self.base(d)
        rc, out = self.check()
        self.assertEqual(rc, 1)
        self.assertIn("not written by `core_map.py baselines`", out)

    def test_none_needs_one_of_the_five_reason_codes(self):
        for good in ("no-bench", "syscall-bound", "profile-only", "covered-by:std.k.g", "not-benchable: signal handler"):
            self.base({"std.k.f": {"none": good}, "std.k.g": {"none": "no-bench"}})
            self.assertEqual(self.check()[0], 0, good)
        for bad in ("no callgrind kernel yet", "", "covered-by:std.k.nothing", "not-benchable"):
            self.base({"std.k.f": {"none": bad or " "}, "std.k.g": {"none": "no-bench"}})
            self.assertEqual(self.check()[0], 1, bad)

    def test_regression_fails_and_writes_nothing(self):
        self.baselines("--from", self.res("a", results(1000)), "--write")
        before = self.current()
        for instr, fails in ((1049, False), (1051, True), (1500, True)):
            rc, out = self.baselines("--from", self.res("b", results(instr)), "--write")
            self.assertEqual(rc == 1, fails, (instr, out))
            if fails:
                self.assertIn("REGRESSION", out)
            self.assertEqual(self.current(), before)

    def test_absolute_slack_protects_tiny_rows(self):
        self.baselines("--from", self.res("a", results(10)), "--write")
        rc, out = self.baselines("--from", self.res("b", results(55)), "--write")  # +450 percent but only +45 instructions
        self.assertEqual(rc, 0, out)
        rc, out = self.baselines("--from", self.res("b", results(70)), "--write")
        self.assertEqual(rc, 1, out)

    def test_improvement_shrinks_the_baseline(self):
        self.baselines("--from", self.res("a", results(1000)), "--write")
        rc, out = self.baselines("--from", self.res("b", results(900)), "--write")
        self.assertEqual(rc, 0, out)
        self.assertIn("improved", out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 900)
        # within the slack nothing moves
        self.baselines("--from", self.res("c", results(890)), "--write")
        self.assertEqual(self.current()["std.k.f"]["instr"], 900)

    def test_other_gcc_major_or_source_is_rebase_needed(self):
        self.baselines("--from", self.res("a", results(1000)), "--write")
        rc, out = self.baselines("--from", self.res("b", results(5000, gcc="cc (GCC) 17.1.0 20270101")), "--write")
        self.assertEqual(rc, 0, out)
        self.assertIn("rebase-needed", out)
        rc, out = self.baselines("--from", self.res("c", results(5000, source="callgrind")), "--write")
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)

    def test_the_lane_209_records_of_a_real_bench_run(self):
        # lane 209 S4 (B-484): `caiman-proto bench bench/core/data_bench.cm:36` with --source counters and with --source wall
        data = os.path.join(HERE, "..", "docs", "measurements", "data", "stats_l209")
        piece = "// core: id=std.data.vi_sum cost=On alloc=no syscalls=0 hot=none tune=none\nfn vi_sum(x: Int): Int {\n    x\n}\n"
        open(os.path.join(self.root, "std/data.cm"), "w").write(piece)
        self.base({"std.k.f": {"none": "no-bench"}, "std.k.g": {"none": "no-bench"}, "std.data.vi_sum": {"none": "no-bench"}})
        wall = json.load(open(os.path.join(data, "s4_wall.json")))
        r = [x for x in wall["rows"] if x["row"] == 0][0]
        self.assertEqual((r["metric_source"], r["per_call"]["instr"], r["per_call"]["ipc"]), ("wall", None, None))
        self.assertIn("wall-only", r["flags"])
        rc, out = self.baselines("--from", self.res("wall", wall), "--write")
        self.assertEqual(rc, 0, out)
        self.assertIn("skipped: vi_sum (bench/core/data_bench.cm:36): metric_source wall never updates a baseline", out)
        self.assertEqual(self.current()["std.data.vi_sum"], {"none": "no-bench"})
        counters = json.load(open(os.path.join(data, "s4_counters.json")))
        pc = [x for x in counters["rows"] if x["row"] == 0][0]["per_call"]
        self.assertTrue(all(pc[k] is not None and pc[k] > 0 for k in ("instr", "cycles", "ipc")), pc)
        rc, out = self.baselines("--from", self.res("counters", counters), "--write")
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.current()["std.data.vi_sum"]["metric_source"], "counters")

    def test_rows_that_must_not_become_baselines_are_skipped(self):
        for kw in ({"source": "wall"}, {"flags": ["non-linear"]}, {"flags": ["setup-dominated"]}, {"profile": "profile"}, {"row": 1}, {"verdict": "fail"}):
            rc, out = self.baselines("--from", self.res("a", results(1000, **kw)), "--write")
            self.assertEqual(rc, 0, out)
            self.assertEqual(self.current()["std.k.f"], {"none": "no-bench"}, kw)

    def test_rate_and_procs_records_never_become_baselines(self):
        for mode in ("rate", "procs"):
            rc, out = self.baselines("--from", self.res("a", results(1000, mode=mode)), "--write")
            self.assertEqual(rc, 0, out)
            self.assertEqual(self.current()["std.k.f"], {"none": "no-bench"}, mode)
            self.assertIn("never updates a baseline", out)
        rc, out = self.baselines("--from", self.res("b", results(1000, mode="closed")), "--write")  # control: a closed row writes
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)

    def test_reason_codes_are_written_by_the_writer(self):
        rc, out = self.baselines("--reason", "std.k.f=covered-by:std.k.g", "--write")
        self.assertEqual(rc, 0, out)
        self.assertIn("reason: std.k.f none covered-by:std.k.g", out)
        self.assertEqual(self.current()["std.k.f"], {"none": "covered-by:std.k.g"})
        rc, out = self.check()
        self.assertEqual(rc, 0, out)
        rc, out = self.baselines("--reason", "std.k.g=not-benchable: some sentence", "--write")
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.current()["std.k.g"], {"none": "not-benchable: some sentence"})
        rc, out = self.baselines("--reason", "std.k.g=not-benchable: a=b", "--write")  # split on the first `=` only
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.current()["std.k.g"], {"none": "not-benchable: a=b"})
        self.assertEqual(self.check()[0], 0)

    def test_a_reason_never_replaces_a_number(self):
        rc, out = self.baselines("--from", self.res("a", results(1000)), "--write")
        self.assertEqual(rc, 0, out)
        before = self.current()
        rc, out = self.baselines("--reason", "std.k.f=no-bench", "--write")
        self.assertEqual(rc, 2, out)
        self.assertIn("refused", out)
        self.assertEqual(self.current(), before)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)

    def test_reason_needs_a_code_and_a_piece(self):
        before = self.current()
        for arg in ("std.k.f=because", "std.nope.x=no-bench", "std.k.f=covered-by:std.nope.x", "std.k.f=covered-by:std.k.f", "std.k.f"):
            rc, out = self.baselines("--reason", arg, "--write")
            self.assertEqual(rc, 2, (arg, out))
            self.assertIn("refused", out)
            self.assertEqual(self.current(), before, arg)

    def test_graph_diff_kind_bench(self):
        self.baselines("--from", self.res("a", results(1000)), "--write")
        self.res("b", results(1300))
        self.res("c", results(1000))
        core_map.main(["--root", self.root])  # writes CORE_MAP.json
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = graph.main(["--root", self.root, "build", "--out", os.path.join(self.root, "graph.json")])
        self.assertEqual(rc, 0, out.getvalue())
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = graph.main(["--root", self.root, "q", "diff", "--kind", "bench", "--from", "a", "--to", "b", "--json"])
        doc = json.loads(out.getvalue())
        self.assertEqual(doc["flagged"], ["bench/k_bench.cm:3"])
        self.assertEqual(doc["rows"][0]["status"], "up")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            graph.main(["--root", self.root, "q", "diff", "--kind", "bench", "--from", "a", "--to", "c", "--json"])
        self.assertEqual(json.loads(out.getvalue())["rows"], [])
        # the baseline edge of the piece points at its bench node
        g = json.load(open(os.path.join(self.root, "graph.json")))
        self.assertIn("bench:bench/k_bench.cm:3", g["nodes"])
        self.assertTrue(any(e["type"] == "baseline" and e["to"] == "bench:bench/k_bench.cm:3" for e in g["edges"]))

    def test_byte_identical_program_c_with_runtime_growth_not_flagged(self):
        rc, out = self.baselines("--from", self.res("a", results(1000, program_c_hash="prog_a", runtime_c_hash="rt_1")), "--write")
        self.assertEqual(rc, 0, out)
        before = self.current()
        rc, out = self.baselines("--from", self.res("b", results(1060, program_c_hash="prog_a", runtime_c_hash="rt_2")), "--write")
        self.assertEqual(rc, 0, out)
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)
        self.assertEqual(self.current(), before)
        rc, out = self.baselines("--from", self.res("c", results(900, program_c_hash="prog_a", runtime_c_hash="rt_2")), "--write")
        self.assertEqual(rc, 0, out)
        self.assertNotIn("REGRESSION", out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)
        self.assertEqual(self.current(), before)

    def test_changed_program_c_still_compared_for_regression(self):
        rc, out = self.baselines("--from", self.res("a", results(1000, program_c_hash="prog_a", runtime_c_hash="rt_1")), "--write")
        self.assertEqual(rc, 0, out)
        before = self.current()
        rc, out = self.baselines("--from", self.res("b", results(1060, program_c_hash="prog_b", runtime_c_hash="rt_2")), "--write")
        self.assertEqual(rc, 1, out)
        self.assertIn("REGRESSION", out)
        self.assertEqual(self.current()["std.k.f"]["instr"], 1000)
        self.assertEqual(self.current(), before)


if __name__ == "__main__":
    unittest.main()
