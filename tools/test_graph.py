#!/usr/bin/env python3
"""Tests for tools/graph.py (lane 023). Standard library only: `python3 tools/test_graph.py`.

Fixture tests build a tiny tree in a temp directory (a rename, a synthetic +20 percent change in a piece and in a site,
a disagreeing provenance pair, a rejected input); the repo tests run against the committed inputs (C1, C2, C4)."""
import contextlib, io, json, os, shutil, subprocess, sys, tempfile, time, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE)
import graph  # noqa: E402

PROV = {"compiler_commit": "aaa1111", "date": "2026-10-12", "host": "testhost", "flags": "gcc -O2", "binary_sha256": "abc"}


def w(root, rel, text):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(text if isinstance(text, str) else json.dumps(text, indent=1))


def piece(pid, layer, fn, alloc="no", hot="none", tests=None, baseline=None):
    area = pid.split(".")[1]
    return {"id": pid, "layer": layer, "area": area, "fn": fn, "file": "%s/%s.x" % (layer, area), "line": 1, "alloc": alloc, "cost": "O1", "syscalls": 0,
            "hot": hot, "tests": tests or [], "tune": "none", "baseline": baseline or {"none": "no kernel"}, "test_kinds": []}


def profile(label, rows, edges, requests=2000, source=None, prov=True):
    p = dict(PROV, label=label, program="prog", workload="cg-w", source_commit=source or "src" + label, requests=requests)
    if not prov:
        p = {"label": label, "workload": "cg-w"}
    return {"schema": "caiman-callgrind/1", "provenance": p, "per": "request", "rows": rows, "edges": edges}


def sites(label, count_extra=0):
    fns = [{"name": "main", "file": "prog/p.cm", "line": 1, "package": "prog", "frame": True, "calls": ["work"]},
           {"name": "work", "file": "prog/p.cm", "line": 10, "package": "prog", "frame": False, "calls": []}]
    ss = [{"id": "00000000000000aa", "kind": "bytes_new", "effects": ["alloc"], "counter": "", "file": "prog/p.cm", "line": 11, "ordinal": 0, "function": "work",
           "package": "prog", "loop_depth": 0, "called_in_loop": False, "riverflow": False, "hot": True, "size": None, "callee": None, "levers": [], "note": ""}]
    return {"schema": "caiman-sites/1", "provenance": {"label": label, "program": "prog", "source_commit": "src" + label, "compiler_commit": "aaa1111", "date": "2026-10-12"},
            "allocs": {"schema": "caiman-allocs/1", "program": "prog/p.cm", "counts": {}, "sites": ss, "functions": fns}}


def report(label, count, requests=1000, bytes_=100):
    s = {"kind": "bytes_new", "file": "prog/p.cm", "line": 11, "function": "work", "package": "prog", "count": count, "bytes": bytes_ * count, "zeroed_bytes": 0,
         "copied_bytes": 0, "frees": count, "live": 0}
    return {"schema": "caiman-alloc-report/1", "provenance": dict(PROV, label=label, program="prog.cm", workload="w", requests=requests, source_commit="src" + label),
            "sites": {"00000000000000aa": s}}


def fixture(root, pct=0.20, renames="", prof_b_prov=True, b_source=None):
    pieces = [piece("std.data.vi_push", "std", "vi_push", tests=["std_data_01"]), piece("runtime.rt_x.rt_alloc_thing", "runtime", "rt_alloc_thing", alloc="yes", hot="cg-w"),
              piece("runtime.rt_x.rt_plain", "runtime", "rt_plain"), piece("runtime.rt_x.rt_new_name", "runtime", "rt_new_name")]
    w(root, "CORE_MAP.json", {"spec": "x", "missing": [], "pieces": pieces})
    w(root, "tools/graph_builds.tsv", "# c\nA\tsrcA\tprog=prog/p.cm\tfirst\nB\tsrcB\tprog=prog/p.cm\tsecond\n")
    w(root, "tools/graph_renames.tsv", "# old\tnew\tcommit\n" + renames)
    base_rows = {"rt_alloc_thing": 1000.0, "rt_plain": 500.0, "work": 300.0, "main_step": 100.0, "memset": 2000.0}
    edges = [["main", "work", 2.0, 400.0], ["work", "rt_alloc_thing", 1.0, 1000.0]]
    w(root, "bench/profiles/A/cg-w.callgrind.json", profile("A", base_rows, edges))
    rows_b = dict(base_rows)
    rows_b["rt_alloc_thing"] = base_rows["rt_alloc_thing"] * (1 + pct)
    rows_b["rt_old_name"] = 50.0
    w(root, "bench/profiles/B/cg-w.callgrind.json", profile("B", rows_b, edges, source=b_source, prov=prof_b_prov))
    w(root, "bench/sites/A/prog.sites.json", sites("A"))
    w(root, "bench/sites/B/prog.sites.json", sites("B"))
    w(root, "bench/alloc/A/prog_w.json", report("A", 1000))
    w(root, "bench/alloc/B/prog_w.json", report("B", int(1000 * (1 + pct))))
    w(root, "DECISIONS.md", "# D\n**1.1 first.** Uses std.data.vi_push and rt_alloc_thing a lot, rule R-BYT-10.\n**1.2 second.** Nothing here.\n")
    w(root, "lanes/queue/001-x.md", "# Lane 001: x\nTouches runtime.rt_x.rt_plain.\n")
    w(root, "bench/primitives/predictions.json", {"items": [{"id": "P1", "text": "rt_alloc_thing falls by 10 percent", "outcome": "miss"}]})
    w(root, "docs/spec/CORE_CALCULUS.md", "rule R-BYT-10 is here\n")
    w(root, "prototype/tests/std/std_data_01_push.cm", "// expect: ok\nfn main() { vi_push(1); }\n")
    w(root, "prototype/tests/std/std_data_02_other.cm", "// expect: ok\nfn main() { vi_push(2); }\n")


def run(root, *args):
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        try:
            graph.main(["--root", root] + list(args))
        except SystemExit as e:
            if e.code not in (0, None):
                return "EXIT:" + str(e.code) + "\n" + buf.getvalue()
    return buf.getvalue()


class Fixture(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="graphtest")
        fixture(self.root)

    def tearDown(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def q(self, *args):
        return json.loads(run(self.root, "q", *args, "--json"))

    def test_build_is_deterministic(self):
        a = graph.build_graph(self.root)
        b = graph.build_graph(self.root)
        self.assertEqual(json.dumps(a, sort_keys=True), json.dumps(b, sort_keys=True))
        self.assertEqual(a["errors"], [])

    def test_tune_ranks_by_measured_self_instructions(self):
        r = self.q("tune", "--workload", "cg-w", "--build", "A")
        ids = [x["id"] for x in r["rows"]]
        self.assertEqual(ids[:3], ["runtime.rt_x.rt_alloc_thing", "runtime.rt_x.rt_plain", "prog.work"])
        self.assertEqual(r["unattributed"]["top"], ["memset"])
        self.assertEqual(r["unattributed"]["instr"], 2000.0)

    def test_tune_alloc_and_no_baseline_filters(self):
        r = self.q("tune", "--workload", "cg-w", "--build", "A", "--alloc")
        ids = [x["id"] for x in r["rows"]]
        self.assertIn("runtime.rt_x.rt_alloc_thing", ids)     # claim alloc=yes
        self.assertIn("prog.work", ids)                        # has a static site
        self.assertNotIn("runtime.rt_x.rt_plain", ids)
        row = [x for x in r["rows"] if x["id"] == "prog.work"][0]
        self.assertEqual(row["sites"], 1)
        self.assertEqual(row["allocs_per_req"], 1.0)           # 1000 allocations over 1000 requests
        self.assertFalse(row["baseline"])
        # a real baseline removes the piece from --no-baseline
        cm = json.load(open(os.path.join(self.root, "CORE_MAP.json")))
        for p in cm["pieces"]:
            if p["id"] == "runtime.rt_x.rt_alloc_thing":
                p["baseline"] = {"instr": 5, "commit": "abc", "per": "call"}
        w(self.root, "CORE_MAP.json", cm)
        r = self.q("tune", "--workload", "cg-w", "--build", "A", "--alloc", "--no-baseline")
        self.assertNotIn("runtime.rt_x.rt_alloc_thing", [x["id"] for x in r["rows"]])

    def test_tune_defaults_to_the_latest_build(self):
        self.assertEqual(self.q("tune", "--workload", "cg-w")["build"], "B")

    def test_diff_flags_a_synthetic_20_percent_piece_change(self):
        r = self.q("diff", "--from", "A", "--to", "B", "--kind", "piece")
        self.assertIn("runtime.rt_x.rt_alloc_thing", r["flagged"])
        row = [x for x in r["rows"] if x["id"] == "runtime.rt_x.rt_alloc_thing"][0]
        self.assertAlmostEqual(row["pct"], 0.20, places=6)
        self.assertEqual(row["from"], 1000.0)
        self.assertEqual(row["to"], 1200.0)
        # unchanged pieces are not reported; a new name shows as new
        ids = {x["id"]: x for x in r["rows"]}
        self.assertNotIn("runtime.rt_x.rt_plain", ids)
        self.assertEqual(ids["ext:rt_old_name"]["status"], "new")   # no rename entry: an unknown name stays external
        self.assertIn("compiler_commit", r["provenance"]["cg-w"]["from"])
        self.assertIn("compiler_commit", r["provenance"]["cg-w"]["to"])

    def test_diff_does_not_flag_a_5_percent_change(self):
        fixture(self.root, pct=0.05)
        r = self.q("diff", "--from", "A", "--to", "B", "--kind", "piece")
        self.assertNotIn("runtime.rt_x.rt_alloc_thing", r["flagged"])

    def test_diff_flags_a_synthetic_20_percent_site_change(self):
        r = self.q("diff", "--from", "A", "--to", "B", "--kind", "site")
        self.assertEqual(r["flagged"], ["site:prog/00000000000000aa"])
        row = r["rows"][0]
        self.assertAlmostEqual(row["from"], 1.0)
        self.assertAlmostEqual(row["to"], 1.2)
        self.assertAlmostEqual(row["bytes_to"], 120.0)
        self.assertEqual(row["function"], "work")

    def test_piece_edges_carry_provenance_tags(self):
        r = self.q("piece", "prog.work")
        kinds = {k: {e["prov"] for e in v} for k, v in r["edges"].items()}
        self.assertEqual(kinds["in:calls"], {"compiler"})
        self.assertEqual(kinds["out:allocates_at"], {"compiler"})
        self.assertEqual(kinds["in:reaches"], {"measured"})
        self.assertEqual(kinds["out:in_package"], {"compiler"})
        r = self.q("piece", "std.data.vi_push")
        self.assertEqual({e["prov"] for e in r["edges"]["out:tested_by"]}, {"name"})
        self.assertEqual({e["prov"] for e in r["edges"]["in:mentions"]}, {"name"})

    def test_piece_resolves_a_rename(self):
        w(self.root, "tools/graph_renames.tsv", "# c\nruntime.rt_x.rt_old_name\truntime.rt_x.rt_new_name\tabc1234\n")
        r = self.q("piece", "runtime.rt_x.rt_old_name")
        self.assertEqual(r["id"], "runtime.rt_x.rt_new_name")
        self.assertIn("renamed", r["resolved"])
        # the older build's row under the old function name joins to the new piece
        d = self.q("diff", "--from", "A", "--to", "B", "--kind", "piece")
        row = [x for x in d["rows"] if x["id"] == "runtime.rt_x.rt_new_name"][0]
        self.assertEqual(row["status"], "new")      # B has rt_old_name (alias of the new piece); A has no row at all
        self.assertEqual(row["to"], 50.0)

    def test_rename_chain_and_unknown_id(self):
        m = graph.load_renames(os.path.join(self.root, "tools/graph_renames.tsv"))
        self.assertEqual(m, {})
        w(self.root, "tools/graph_renames.tsv", "a.b.c\ta.b.d\tx\na.b.d\ta.b.e\ty\n")
        self.assertEqual(graph.load_renames(os.path.join(self.root, "tools/graph_renames.tsv"))["a.b.c"], "a.b.e")
        self.assertIn("EXIT", run(self.root, "q", "piece", "no.such.piece"))

    def test_blast_radius(self):
        r = self.q("blast", "prog.work")
        self.assertEqual([c["id"] for c in r["callers"]], ["prog.main"])
        self.assertEqual(r["callees"], [])
        self.assertIn("cg-w", r["workloads"])
        self.assertEqual(r["packages"], ["prog"])
        self.assertEqual(r["sites"], ["site:prog/00000000000000aa"])

    def test_tests_query_marks_listed_and_scanned(self):
        r = self.q("tests", "std.data.vi_push")
        by = {t["test"]: t for t in r["tests"]}
        self.assertEqual(by["std_data_01"]["source"], "listed+scanned")
        self.assertEqual(by["std_data_02"]["source"], "scanned only")
        self.assertEqual(by["std_data_01"]["prov"], "name")
        self.assertIn("unit", by["std_data_01"]["kinds"])

    def test_decisions_query_finds_decisions_lanes_and_predictions(self):
        r = self.q("decisions", "runtime.rt_x.rt_alloc_thing")
        ids = [m["id"] for m in r["mentions"]]
        self.assertEqual(ids, ["decision:1.1", "pred:P1"])
        r = self.q("decisions", "runtime.rt_x.rt_plain")
        self.assertEqual([m["id"] for m in r["mentions"]], ["lane:001"])

    def test_derive_reports_hand_against_graph(self):
        out = json.loads(run(self.root, "derive", "--json"))
        # rt_alloc_thing: hand cg-w = reached by cg-w; rt_plain is reached but its hand field says none (a disagreement the tool names)
        self.assertEqual(out["hot"]["disagree"], [{"id": "runtime.rt_x.rt_plain", "hand": [], "derived": ["cg-w"]}])
        self.assertEqual(out["tests"]["std_pieces"], 1)
        self.assertEqual([d["found_not_listed"] for d in out["tests"]["disagree"]], [["std_data_02"]])

    def test_input_without_provenance_is_rejected(self):
        fixture(self.root, prof_b_prov=False)
        g = graph.build_graph(self.root)
        self.assertTrue(any("provenance missing" in e for e in g["errors"]), g["errors"])
        self.assertEqual(graph.main(["--root", self.root, "build"]), 2)

    def test_alloc_report_without_label_is_rejected(self):
        r = report("A", 1000)
        del r["provenance"]["label"]
        w(self.root, "bench/alloc/A/prog_w.json", r)
        g = graph.build_graph(self.root)
        self.assertTrue(any("bench/alloc/A/prog_w.json" in e and "no `label`" in e for e in g["errors"]), g["errors"])

    def test_sites_older_than_the_row_commit_fail_loudly_naming_the_input(self):
        git = lambda *a: subprocess.run(["git", "-C", self.root, "-c", "user.name=t", "-c", "user.email=t@t"] + list(a), check=True, capture_output=True, text=True).stdout.strip()
        git("init", "-q")
        w(self.root, "f.txt", "1")
        git("add", "f.txt")
        git("commit", "-q", "-m", "one")
        old = git("rev-parse", "--short", "HEAD")
        w(self.root, "f.txt", "2")
        git("commit", "-q", "-a", "-m", "two")
        new = git("rev-parse", "--short", "HEAD")
        w(self.root, "tools/graph_builds.tsv", "# c\nA\t%s\tprog=prog/p.cm\tfirst\n" % new)
        s = sites("A")
        s["provenance"]["source_commit"] = old
        w(self.root, "bench/sites/A/prog.sites.json", s)
        self.assertEqual(graph.main(["--root", self.root, "build"]), 2)
        g = graph.build_graph(self.root)
        self.assertTrue(any("bench/sites/A/prog.sites.json" in e and "stale" in e for e in g["errors"]), g["errors"])
        s["provenance"]["source_commit"] = new
        w(self.root, "bench/sites/A/prog.sites.json", s)
        self.assertFalse(any("stale" in e for e in graph.build_graph(self.root)["errors"]))

    def test_disagreeing_source_commits_refuse_to_answer(self):
        fixture(self.root, b_source="other")
        out = run(self.root, "q", "tune", "--workload", "cg-w", "--build", "B")
        self.assertIn("REFUSED", out)
        self.assertIn("disagree", out)
        forced = run(self.root, "q", "tune", "--workload", "cg-w", "--build", "B", "--force")
        self.assertNotIn("REFUSED", forced)

    def test_graph_json_is_rebuilt_when_an_input_changes(self):
        run(self.root, "build")
        d1 = json.load(open(os.path.join(self.root, "graph.json")))["digest"]
        w(self.root, "DECISIONS.md", "**9.9 new.** nothing\n")
        run(self.root, "q", "decisions", "std.data.vi_push", "--json")
        d2 = json.load(open(os.path.join(self.root, "graph.json")))["digest"]
        self.assertNotEqual(d1, d2)


@unittest.skipUnless(os.path.isfile(os.path.join(REPO, "bench/profiles/B5a/cg-produce.callgrind.json")), "committed profiles missing")
class Repo(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.out = tempfile.mkdtemp(prefix="graphrepo")

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.out, ignore_errors=True)

    def test_c1_build_is_deterministic_and_fast(self):
        a, b = os.path.join(self.out, "a.json"), os.path.join(self.out, "b.json")
        t0 = time.time()
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(graph.main(["--root", REPO, "build", "--out", a]), 0)
        dt = time.time() - t0
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(graph.main(["--root", REPO, "build", "--out", b]), 0)
        self.assertEqual(open(a, "rb").read(), open(b, "rb").read())
        self.assertLess(dt, 10.0)

    def test_c2_tune_top_ten_agrees_with_the_profile(self):
        for label in ("B5a", "B5b"):
            prof = json.load(open(os.path.join(REPO, "bench/profiles/%s/cg-produce.callgrind.json" % label)))
            r = json.loads(run(REPO, "q", "tune", "--workload", "cg-produce", "--build", label, "--json"))
            # the raw callgrind rows without a piece id are libc; `<fn>_step` and `<fn>_new` rows (lane 051 names; once `fN_step`) of one function are one piece
            merged = {}
            for n, v in prof["rows"].items():
                n = graph.C_SUFFIX.sub("", n)
                if n.startswith(("__", "_int_", "free", "calloc", "malloc", "memset")):
                    continue
                key = n[:-5] if n.endswith("_step") else n[:-4] if n.endswith("_new") and not n.startswith("rt_") else n
                merged[key] = merged.get(key, 0) + v
            raw = [round(v, 1) for v in sorted(merged.values(), reverse=True)[:10]]
            top = [round(x["self"], 1) for x in r["rows"]]
            self.assertEqual(len(top), 10)
            self.assertEqual(top, raw, "q tune top ten equals the raw profile top ten after dropping libc rows and merging _step/_new")
            # PROFILE_B5a section 2, after column: CRC 3,279 (exact); the join attributes the same instructions
            crc = [x for x in r["rows"] if x["id"] == "runtime.rt_crc.rt_crc_hw"][0]
            self.assertEqual(crc["self"], 3279.0)
            self.assertEqual(r["unattributed"]["instr"] + r["total_self_with_piece_id"], prof["total_self"])

    def test_c4_piece_returns_tagged_edges_for_the_two_named_pieces(self):
        for pid in ("std.data.vi_push", "runtime.rt_bytes.rt_bytes_push_be"):
            r = json.loads(run(REPO, "q", "piece", pid, "--json"))
            self.assertEqual(r["id"], pid)
            for edges in r["edges"].values():
                for e in edges:
                    self.assertIn(e["prov"], ("compiler", "measured", "name"))
            self.assertIn("out:in_package", r["edges"])
            self.assertIn("out:tested_by", r["edges"])
        r = json.loads(run(REPO, "q", "piece", "runtime.rt_bytes.rt_bytes_push_be", "--json"))
        self.assertIn("in:reaches", r["edges"])

    def test_committed_inputs_are_not_stale(self):
        g = graph.build_graph(REPO)
        self.assertEqual(g["errors"], [])
        self.assertEqual(graph.main(["--root", REPO, "build", "--out", os.path.join(self.out, "stale_check.json")]), 0)

    def test_every_query_runs_on_the_committed_inputs(self):
        for args in (["tune", "--workload", "cg-fetch"], ["diff", "--from", "B5a", "--to", "B5b"], ["diff", "--from", "B5a", "--to", "B5b", "--kind", "site"],
                     ["blast", "broker.write_all"], ["tests", "std.data.vi_push"], ["decisions", "runtime.rt_bytes.rt_bytes_new"]):
            out = run(REPO, "q", *args)
            self.assertNotIn("EXIT", out, out)
            self.assertTrue(out.strip())


if __name__ == "__main__":
    unittest.main()
