#!/usr/bin/env python3
"""Tests of tools/alloc_report.py: each suspicious rule has a positive and a negative case (lane 019 C2)."""
import contextlib
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import alloc_report as ar  # noqa: E402

HIST = [0] * 9


def dump(obj, path):
    with open(path, "w") as f:
        json.dump(obj, f)


def hist(i, n):
    h = list(HIST)
    h[i] = n
    return h


def site(sid, kind, **kw):
    d = {"count": 0, "bytes": 0, "zeroed_bytes": 0, "copied_bytes": 0, "frees": 0, "live": 0, "live_bytes": 0,
         "peak_live": 0, "peak_live_bytes": 0, "size_hist": list(HIST), "short_lived": 0,
         "kind": kind, "file": "t.cm", "line": int(sid[-2:], 16), "function": "f", "package": "main"}
    d.update(kw)
    return sid, d


def report(sites, requests=100, totals=None, build="b"):
    return {"schema": "caiman-alloc-report/1", "provenance": {"requests": requests, "build": build, "program": "t.cm"},
            "totals": totals or {"allocs": 0}, "sites": dict(sites)}


def static_site(sid, kind, **kw):
    d = {"id": sid, "kind": kind, "effects": ["alloc"], "counter": "", "file": "t.cm", "line": 1, "ordinal": 0,
         "function": "f", "package": "main", "loop_depth": 0, "called_in_loop": False, "riverflow": False,
         "hot": False, "size": None, "callee": None, "levers": [], "note": ""}
    d.update(kw)
    return d


def static_doc(sites, functions=()):
    return {"schema": "caiman-alloc-sites/1", "program": "t.cm", "counts": {}, "sites": list(sites), "functions": list(functions)}


def rules(findings):
    return {f[0] for f in findings}


A, B, C = "00000000000000a1", "00000000000000a2", "00000000000000a3"


class DynamicRules(unittest.TestCase):
    def test_alloc_per_request_positive(self):
        r = report([site(A, "bytes_new", count=100, frees=100, bytes=6400, size_hist=hist(1, 100))])
        self.assertIn("alloc-per-request", rules(ar.dynamic_findings(r)))

    def test_alloc_per_request_negative_two_size_classes(self):
        h = hist(1, 50)
        h[4] = 50
        r = report([site(A, "bytes_new", count=100, frees=100, bytes=6400, size_hist=h)])
        self.assertNotIn("alloc-per-request", rules(ar.dynamic_findings(r)))

    def test_alloc_per_request_negative_rare(self):
        r = report([site(A, "bytes_new", count=5, frees=5, bytes=320, size_hist=hist(1, 5))])
        self.assertNotIn("alloc-per-request", rules(ar.dynamic_findings(r)))

    def test_alloc_per_request_negative_not_freed(self):
        r = report([site(A, "bytes_new", count=100, frees=0, live=100, bytes=6400, size_hist=hist(1, 100))])
        self.assertNotIn("alloc-per-request", rules(ar.dynamic_findings(r)))

    def test_frame_per_call_positive(self):
        r = report([site(A, "frame", count=200, zeroed_bytes=270000), site(B, "frame", count=200, zeroed_bytes=270000)])
        f = ar.dynamic_findings(r)
        self.assertIn("frame-per-call", rules(f))
        self.assertTrue(any("4.00 frames per request" in x[3] for x in f))

    def test_frame_per_call_negative(self):
        r = report([site(A, "frame", count=100)])
        self.assertNotIn("frame-per-call", rules(ar.dynamic_findings(r)))

    def test_zero_then_overwrite_positive(self):
        r = report([site(A, "bytes_new", count=3, bytes=1000, zeroed_bytes=1000, copied_bytes=1000)])
        self.assertIn("zero-then-overwrite", rules(ar.dynamic_findings(r)))

    def test_zero_then_overwrite_negative_partial_copy(self):
        r = report([site(A, "bytes_new", count=3, bytes=1000, zeroed_bytes=1000, copied_bytes=100)])
        self.assertNotIn("zero-then-overwrite", rules(ar.dynamic_findings(r)))

    def test_zero_then_overwrite_negative_not_zeroed(self):
        r = report([site(A, "bytes_with_cap", count=3, bytes=1000, zeroed_bytes=0, copied_bytes=1000)])
        self.assertNotIn("zero-then-overwrite", rules(ar.dynamic_findings(r)))

    def test_copy_then_drop_positive(self):
        r = report([site(A, "bytes_with_cap", count=10, bytes=1000, copied_bytes=1000, frees=10, short_lived=10)])
        self.assertIn("copy-then-drop", rules(ar.dynamic_findings(r)))

    def test_copy_then_drop_negative_long_lived(self):
        r = report([site(A, "bytes_with_cap", count=10, bytes=1000, copied_bytes=1000, frees=10, short_lived=1)])
        self.assertNotIn("copy-then-drop", rules(ar.dynamic_findings(r)))

    def test_copy_then_drop_negative_no_copy(self):
        r = report([site(A, "bytes_with_cap", count=10, bytes=1000, copied_bytes=0, frees=10, short_lived=10)])
        self.assertNotIn("copy-then-drop", rules(ar.dynamic_findings(r)))

    def test_grow_realloc_positive(self):
        r = report([site(A, "bytes_grow", count=150)])
        self.assertIn("grow-realloc", rules(ar.dynamic_findings(r)))

    def test_grow_realloc_negative(self):
        r = report([site(A, "bytes_grow", count=3)])
        self.assertNotIn("grow-realloc", rules(ar.dynamic_findings(r)))

    def test_no_free_positive(self):
        r = report([site(A, "bytes_new", count=1000, frees=10, live=990, bytes=64000)])
        self.assertIn("no-free", rules(ar.dynamic_findings(r)))

    def test_no_free_negative_freed(self):
        r = report([site(A, "bytes_new", count=1000, frees=1000, live=0, bytes=64000)])
        self.assertNotIn("no-free", rules(ar.dynamic_findings(r)))

    def test_no_free_negative_small(self):
        r = report([site(A, "bytes_new", count=10, frees=0, live=10, bytes=640)])
        self.assertNotIn("no-free", rules(ar.dynamic_findings(r)))

    def test_per_request_rules_skipped_without_requests(self):
        r = report([site(A, "bytes_grow", count=150)], requests=None)
        del r["provenance"]["requests"]
        self.assertEqual(ar.dynamic_findings(r), [])

    def test_runtime_bucket_ignored(self):
        r = report([site(ar.RUNTIME_ID, "runtime", count=1000, frees=0, live=1000)])
        self.assertEqual(ar.dynamic_findings(r), [])


class StaticRules(unittest.TestCase):
    def doc(self, *sites):
        return static_doc(sites)

    def test_hoistable(self):
        self.assertIn("hoistable", rules(ar.static_findings(self.doc(static_site(A, "bytes_new", levers=["hoist_reuse"])))))
        self.assertNotIn("hoistable", rules(ar.static_findings(self.doc(static_site(A, "bytes_new")))))

    def test_with_cap_candidate(self):
        pos = static_site(A, "bytes_new", levers=["with_cap"], hot=True)
        self.assertIn("with-cap-candidate", rules(ar.static_findings(self.doc(pos))))
        cold = static_site(A, "bytes_new", levers=["with_cap"], hot=False)
        self.assertNotIn("with-cap-candidate", rules(ar.static_findings(self.doc(cold))))
        nolever = static_site(A, "bytes_new", hot=True)
        self.assertNotIn("with-cap-candidate", rules(ar.static_findings(self.doc(nolever))))

    def test_frame_in_loop(self):
        pos = static_site(A, "frame", loop_depth=1, levers=["pooled_frame"], callee="g")
        self.assertIn("frame-per-call", rules(ar.static_findings(self.doc(pos))))
        neg = static_site(A, "frame", loop_depth=0, levers=["pooled_frame"], callee="g")
        self.assertNotIn("frame-per-call", rules(ar.static_findings(self.doc(neg))))


class Diff(unittest.TestCase):
    def test_regression_improvement_new_gone(self):
        old = report([site(A, "bytes_new", count=100, bytes=6400), site(B, "bytes_new", count=100, bytes=6400),
                      site(C, "frame", count=100, bytes=100)], build="old")
        new = report([site(A, "bytes_new", count=200, bytes=12800), site(B, "bytes_new", count=50, bytes=3200),
                      site("00000000000000a4", "box", count=10, bytes=80)], build="new")
        rows, trows, norm = ar.diff_reports(old, new)
        self.assertTrue(norm)
        verdicts = {(r[0], r[1], r[4]) for r in rows}
        self.assertIn(("regression", A, "count"), verdicts)
        self.assertIn(("improvement", B, "count"), verdicts)
        self.assertIn(("gone", C, "count"), verdicts)
        self.assertIn(("new", "00000000000000a4", "count"), verdicts)

    def test_unchanged_site_is_silent(self):
        old = report([site(A, "bytes_new", count=100, bytes=6400)])
        new = report([site(A, "bytes_new", count=105, bytes=6720)])
        rows, _, _ = ar.diff_reports(old, new, min_pct=10)
        self.assertEqual(rows, [])

    def test_per_request_normalisation(self):
        old = report([site(A, "bytes_new", count=100, bytes=6400)], requests=100)
        new = report([site(A, "bytes_new", count=1000, bytes=64000)], requests=1000)
        rows, _, norm = ar.diff_reports(old, new)
        self.assertTrue(norm)
        self.assertEqual(rows, [])

    def test_fail_over_exit_code(self):
        with tempfile.TemporaryDirectory() as d:
            o, n = os.path.join(d, "o.json"), os.path.join(d, "n.json")
            dump(report([site(A, "bytes_new", count=100, bytes=6400)]), o)
            dump(report([site(A, "bytes_new", count=300, bytes=19200)]), n)
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(ar.main(["diff", o, n, "--fail-over", "50"]), 1)
                self.assertEqual(ar.main(["diff", o, n, "--fail-over", "500"]), 0)
                self.assertEqual(ar.main(["diff", n, o, "--fail-over", "50"]), 0)


class Views(unittest.TestCase):
    def test_top_orders_by_bytes(self):
        r = report([site(A, "bytes_new", bytes=10), site(B, "bytes_new", bytes=500), site(C, "frame", bytes=70)])
        self.assertEqual([s["id"] for s in ar.top_sites(r, None, "bytes", 2)], [B, C])

    def test_summary_and_markdown_run(self):
        r = report([site(A, "bytes_new", count=3, bytes=30)], totals={"allocs": 3})
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "r.json")
            dump(r, p)
            for cmd in (["summary", p], ["top", p], ["suspicious", p], ["--md", "summary", p], ["summary", p, "--md"]):
                buf = io.StringIO()
                with contextlib.redirect_stdout(buf):
                    self.assertEqual(ar.main(cmd), 0, cmd)
                self.assertTrue(buf.getvalue())

    def test_bad_input_exit_2(self):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(ar.main(["summary", "/nonexistent.json"]), 2)


def with_growth(rep, series, leaks=()):
    rep = dict(rep)
    rep["growth"] = {"every_dispatches": 100, "at": list(range(len(next(iter(series.values()))))), "sites": series}
    rep["leaks"] = [{"site": sid, "live": n, "live_bytes": b} for sid, n, b in leaks]
    return rep


class LeaksAndGrowth(unittest.TestCase):
    def run_cmd(self, *argv):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = ar.main(list(argv))
        return rc, buf.getvalue()

    def files(self, tmp, **docs):
        out = {}
        for name, doc in docs.items():
            out[name] = os.path.join(tmp, name + ".json")
            dump(doc, out[name])
        return out

    def test_growth_flags_a_site_that_only_rises(self):
        rep = with_growth(report([site(A, "int_str", live=10, live_bytes=80)]),
                          {A: [8, 16, 24, 32, 40], B: [100, 100, 100, 100, 100]})
        self.assertEqual([g[0] for g in ar.growing_sites(rep)], [A])
        with tempfile.TemporaryDirectory() as tmp:
            f = self.files(tmp, r=rep)
            rc, out = self.run_cmd("growth", f["r"])
        self.assertEqual(rc, 1)
        self.assertIn(A, out)
        self.assertNotIn(B, out)

    def test_growth_ignores_a_site_that_goes_back_down_or_is_flat(self):
        rep = with_growth(report([site(A, "bytes_new")]), {A: [8, 16, 8, 16, 24], B: [5, 5, 5, 5, 5], C: [1, 2]})
        self.assertEqual(ar.growing_sites(rep), [])
        with tempfile.TemporaryDirectory() as tmp:
            f = self.files(tmp, r=rep)
            rc, out = self.run_cmd("growth", f["r"])
        self.assertEqual(rc, 0)
        self.assertIn("no site only rises", out)

    def test_leaks_lists_live_blocks_by_site_biggest_first(self):
        rep = with_growth(report([site(A, "int_str", count=10, live=10, live_bytes=80), site(B, "box", count=2, live=2, live_bytes=400)]),
                          {A: [1, 2, 3, 4]}, leaks=[(A, 10, 80), (B, 2, 400)])
        with tempfile.TemporaryDirectory() as tmp:
            f = self.files(tmp, r=rep)
            rc, out = self.run_cmd("leaks", f["r"])
        self.assertEqual(rc, 0)
        self.assertLess(out.index(B), out.index(A))
        self.assertIn("t.cm:%d f" % int(B[-2:], 16), out)

    def test_loopcheck_fails_on_a_site_that_grows_with_the_count_and_passes_otherwise(self):
        small = with_growth(report([]), {A: [1, 1]}, leaks=[(A, 50, 400), (B, 1, 352)])
        large = with_growth(report([site(A, "int_str")]), {A: [1, 1]}, leaks=[(A, 200, 1600), (B, 1, 352)])
        same = with_growth(report([]), {A: [1, 1]}, leaks=[(A, 50, 400), (B, 1, 352)])
        with tempfile.TemporaryDirectory() as tmp:
            f = self.files(tmp, small=small, large=large, same=same)
            rc, out = self.run_cmd("loopcheck", f["small"], f["large"])
            self.assertEqual(rc, 1)
            self.assertIn(A, out)
            self.assertIn("50 -> 200", out)
            self.assertNotIn(B, out)
            rc, out = self.run_cmd("loopcheck", f["small"], f["same"])
            self.assertEqual(rc, 0)
            self.assertIn("0 sites grow", out)


class CoreMap(unittest.TestCase):
    FNS = [
        {"name": "leaf", "file": "t.cm", "line": 1, "package": "main", "frame": False, "calls": []},
        {"name": "alloc_leaf", "file": "t.cm", "line": 5, "package": "main", "frame": False, "calls": []},
        {"name": "caller", "file": "t.cm", "line": 9, "package": "main", "frame": False, "calls": ["alloc_leaf"]},
        {"name": "looper", "file": "t.cm", "line": 12, "package": "main", "frame": False, "calls": []},
    ]

    def static(self):
        return static_doc([
            static_site(A, "bytes_new", function="alloc_leaf", effects=["alloc", "zero"]),
            static_site(B, "bytes_new", function="looper", effects=["alloc", "zero"], loop_depth=1),
            static_site(C, "bytes_copy", function="leaf", effects=["copy"]),
        ], self.FNS)

    def pieces(self, text):
        with tempfile.NamedTemporaryFile("w", suffix=".cm", delete=False) as f:
            f.write(text)
        try:
            return ar.parse_core_map([f.name])
        finally:
            os.unlink(f.name)

    def check(self, text, **kw):
        return ar.check_core_map(self.pieces(text), self.static(), **kw)

    def test_alloc_no_ok(self):
        self.assertEqual(self.check("// core: id=a.leaf cost=O1 alloc=no\nfn leaf() {}\n"), [])

    def test_alloc_no_violated_by_callee(self):
        r = self.check("// core: id=a.caller cost=O1 alloc=no\nfn caller() {}\n")
        self.assertEqual([x[0] for x in r], ["fail"])

    def test_alloc_bounded_ok_outside_loop(self):
        self.assertEqual(self.check("// core: id=a.caller alloc=bounded\nfn caller() {}\n"), [])

    def test_alloc_bounded_violated_in_loop(self):
        r = self.check("// core: id=a.looper alloc=bounded\nfn looper() {}\n")
        self.assertEqual([x[0] for x in r], ["fail"])

    def test_alloc_yes_stale_is_note(self):
        r = self.check("// core: id=a.leaf alloc=yes\nfn leaf() {}\n")
        self.assertEqual([x[0] for x in r], ["note"])

    def test_alloc_yes_with_site_is_clean(self):
        self.assertEqual(self.check("// core: id=a.caller alloc=yes\nfn caller() {}\n"), [])

    def test_dynamic_check_catches_what_static_missed(self):
        rep = report([site(C, "bytes_copy", function="leaf", count=4)])
        r = self.check("// core: id=a.leaf alloc=no\nfn leaf() {}\n", report=rep)
        self.assertEqual([x[0] for x in r], ["info", "fail"])
        self.assertIn("allocated at run time", r[1][2])

    def test_run_evidence_line_for_every_piece(self):
        rep = report([site(A, "bytes_new", function="alloc_leaf", count=7, bytes=700)])
        r = self.check("// core: id=a.caller alloc=yes\nfn caller() {}\n", report=rep)
        self.assertEqual([x[0] for x in r], ["info"])
        self.assertIn("7 allocation(s), 700 byte(s) at 1 site(s)", r[0][2])

    def test_alloc_yes_not_exercised_in_the_run_is_a_note(self):
        rep = report([site(A, "bytes_new", function="alloc_leaf", count=0)])
        r = self.check("// core: id=a.caller alloc=yes\nfn caller() {}\n", report=rep)
        self.assertEqual([x[0] for x in r], ["info", "note"])
        self.assertIn("nothing allocated at run time", r[1][2])

    def test_alloc_no_with_a_quiet_run_passes(self):
        rep = report([site(C, "bytes_copy", function="leaf", count=0)])
        r = self.check("// core: id=a.leaf alloc=no\nfn leaf() {}\n", report=rep)
        self.assertEqual([x[0] for x in r], ["info"])

    def test_missing_function_fails(self):
        r = self.check("// core: id=a.gone alloc=no\nfn gone() {}\n")
        self.assertEqual([x[0] for x in r], ["fail"])

    def test_comment_binds_to_next_fn_only(self):
        r = self.pieces("// core: id=a.x alloc=no\nlet y = 1;\nfn leaf() {}\n")
        self.assertEqual(r, [])

    def test_frames_count_unless_ignored(self):
        st = static_doc([static_site(A, "frame", function="leaf", effects=["alloc", "zero"], callee="g")], self.FNS)
        p = self.pieces("// core: id=a.leaf alloc=no\nfn leaf() {}\n")
        self.assertEqual([x[0] for x in ar.check_core_map(p, st)], ["fail"])
        self.assertEqual(ar.check_core_map(p, st, ignore_frames=True), [])


class MeasuredHotSet(unittest.TestCase):
    """Lane 237 (B-235, DECISIONS 114.149 K3): a profile replaces the static hot flag by a count per request."""

    def static(self):
        return static_doc([static_site(A, "bytes_new", hot=True, levers=["with_cap"]), static_site(B, "bytes_new", hot=True, levers=["with_cap"]),
                           static_site(C, "bytes_new", hot=False, levers=["with_cap"])])

    def test_threshold_is_per_request_in_either_profile(self):
        produce = report([site(A, "bytes_new", count=10), site(B, "bytes_new", count=9)], requests=100)      # 0.10 and 0.09
        fetch = report([site(B, "bytes_new", count=50), site(C, "bytes_new", count=0)], requests=100)
        self.assertEqual(ar.measured_hot(self.static(), [produce]), {A})
        self.assertEqual(ar.measured_hot(self.static(), [produce, fetch]), {A, B})

    def test_a_site_unknown_to_the_static_list_is_ignored(self):
        self.assertEqual(ar.measured_hot(self.static(), [report([site("00000000000000a9", "bytes_new", count=99)])]), set())

    def test_profile_without_requests_is_bad_input(self):
        rep = report([site(A, "bytes_new", count=5)])
        del rep["provenance"]["requests"]
        with self.assertRaises(ar.BadInput):
            ar.measured_hot(self.static(), [rep])

    def test_findings_follow_the_measured_set(self):
        rules_static = ar.static_findings(self.static())
        self.assertEqual([f[1] for f in rules_static if f[0] == "with-cap-candidate"], [A, B])
        self.assertEqual([f[1] for f in ar.static_findings(self.static(), {B}) if f[0] == "with-cap-candidate"], [B])

    def test_static_command_labels_the_hot_set(self):
        with tempfile.TemporaryDirectory() as d:
            sp, rp = os.path.join(d, "s.json"), os.path.join(d, "r.json")
            dump(self.static(), sp)
            dump(report([site(A, "bytes_new", count=10)], requests=100), rp)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(ar.main(["static", sp]), 0)
                plain = out.getvalue()
                out.truncate(0); out.seek(0)
                self.assertEqual(ar.main(["static", sp, "--profile", rp]), 0)
            self.assertIn("hot: static", plain)
            self.assertIn("hot: measured", out.getvalue())
            self.assertIn("1 of 3 sites; the static flag marks 2", out.getvalue())


class ProfileValidation(unittest.TestCase):
    """Lane 394 (B-943, D3): a profile with a bad count field is a BadInput line, not a traceback; a profile that matches no static site warns."""

    def static(self):
        return static_doc([static_site(A, "bytes_new", hot=True, levers=["with_cap"]), static_site(B, "bytes_new", hot=True, levers=["with_cap"])])

    def run_static(self, rep):
        with tempfile.TemporaryDirectory() as d:
            sp, rp = os.path.join(d, "s.json"), os.path.join(d, "r.json")
            dump(self.static(), sp)
            dump(rep, rp)
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = ar.main(["static", sp, "--profile", rp])
            return rc, out.getvalue(), err.getvalue(), rp

    def assert_error(self, rep, *words):
        rc, _, err, _ = self.run_static(rep)
        self.assertEqual(rc, 2)
        self.assertEqual(len(err.strip().split("\n")), 1)
        self.assertTrue(err.startswith("error: "))
        for w in words:
            self.assertIn(w, err)

    def test_requests_as_a_string_is_bad_input(self):
        self.assert_error(report([site(A, "bytes_new", count=5)], requests="100"), "provenance.requests")

    def test_requests_as_a_boolean_is_bad_input(self):
        self.assert_error(report([site(A, "bytes_new", count=5)], requests=True), "provenance.requests")

    def test_provenance_that_is_not_an_object_is_bad_input(self):
        rep = report([site(A, "bytes_new", count=5)])
        rep["provenance"] = []
        self.assert_error(rep, "provenance")

    def test_negative_requests_is_bad_input(self):
        self.assert_error(report([site(A, "bytes_new", count=5)], requests=-5), "provenance.requests")

    def test_null_site_count_is_bad_input_naming_the_site(self):
        self.assert_error(report([site(A, "bytes_new", count=None)]), "count", A)

    def test_negative_site_field_is_bad_input_naming_the_field(self):
        self.assert_error(report([site(A, "bytes_new", live_bytes=-1)]), "live_bytes", A)

    def test_a_valid_profile_still_loads(self):
        rc, _, err, _ = self.run_static(report([site(A, "bytes_new", count=5)]))
        self.assertEqual((rc, err), (0, ""))

    def test_profile_matching_no_static_site_warns_and_goes_on(self):
        rc, out, err, rp = self.run_static(report([site("00000000000000a9", "bytes_new", count=99)]))
        self.assertEqual(rc, 0)
        self.assertIn("hot: measured", out)
        self.assertEqual(err.strip(), "warning: %s matches 0 of 2 static sites (a profile measured under another source path?)" % rp)

    def test_profile_matching_one_of_two_sites_does_not_warn(self):
        rc, _, err, _ = self.run_static(report([site(A, "bytes_new", count=5), site("00000000000000a9", "bytes_new", count=1)]))
        self.assertEqual((rc, err), (0, ""))

    def test_malformed_size_hist_and_non_count_site_fields_are_rejected(self):
        bad_cases = [
            ({"size_hist": "0,0,0"}, "size_hist"),
            ({"size_hist": [0, "x"]}, "size_hist"),
            ({"size_hist": [0, -1]}, "size_hist"),
            ({"size_hist": [True]}, "size_hist"),
            ({"kind": 123}, "kind"),
            ({"file": ["t.cm"]}, "file"),
            ({"line": "10"}, "line"),
            ({"line": -1}, "line"),
            ({"line": True}, "line"),
            ({"function": 99}, "function"),
            ({"package": {"name": "main"}}, "package"),
            ({"arena": 123}, "arena"),
        ]
        for overrides, field in bad_cases:
            with self.subTest(overrides=overrides):
                sid, s = site(A, "bytes_new")
                s.update(overrides)
                self.assert_error(report([(sid, s)]), field, A)

    def test_valid_non_count_fields_and_committed_fixtures_pass(self):
        rc, _, err, _ = self.run_static(report([site(A, "bytes_new", arena=None, size_hist=[1, 0, 2])]))
        self.assertEqual((rc, err), (0, ""))
        rc, _, err, _ = self.run_static(report([site(A, "bytes_new", arena=B)]))
        self.assertEqual((rc, err), (0, ""))
        bench_dir = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "bench", "alloc")
        if os.path.isdir(bench_dir):
            checked = 0
            for dirpath, _, filenames in os.walk(bench_dir):
                for fn in sorted(filenames):
                    if fn.endswith(".json"):
                        p = os.path.join(dirpath, fn)
                        with open(p) as fh:
                            raw = json.load(fh)
                        if isinstance(raw, dict) and str(raw.get("schema", "")).startswith("caiman-alloc-report/"):
                            doc = ar.load(p)
                            self.assertTrue(ar.is_dynamic(doc), fn)
                            checked += 1
            self.assertGreater(checked, 0)


if __name__ == "__main__":
    unittest.main()
