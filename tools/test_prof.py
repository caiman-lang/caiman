#!/usr/bin/env python3
"""Tests for tools/prof.py (lane 024). Stdlib only; runs prof.py as a subprocess with python -I.

Run: python3 tools/test_prof.py
ELF resolve tests compile tools/prof_fixtures/demo.c with gcc and read symbols with nm; they are skipped
when gcc or nm is missing. The broker-profile tests (lane 401) read bench/profiles/L401/broker.prof.json: the viewer's
script runs under node against a DOM shim (not in a browser) and `go tool pprof -top` is compared with `prof.py top`;
they are skipped with a message when node or go is missing.
"""
import gzip
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))
TOOL = os.path.join(HERE, "prof.py")
FIX = os.path.join(HERE, "prof_fixtures")
BASIC = os.path.join(FIX, "basic.json")
OTHER = os.path.join(FIX, "other.json")
BLOCK = os.path.join(FIX, "block.json")   # a real run of prototype/tests/profile/block_chan.cm, CAIMAN_PROF=block (lane 398)
TIMELINE = os.path.join(FIX, "timeline.json")   # a real run of block_chan.cm, CAIMAN_PROF=timeline,block (lane 402)
UNRESOLVED = os.path.join(FIX, "unresolved.template.json")
DEMO_C = os.path.join(FIX, "demo.c")


def run(*args):
    p = subprocess.run([sys.executable, "-I", TOOL] + [str(a) for a in args],
                       capture_output=True, text=True, timeout=300)
    return p.returncode, p.stdout, p.stderr


def write_json(path, obj):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(obj, f)


def load_json(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def base_profile():
    return load_json(BASIC)


def rows_by_name(text):
    """Map the function name (last column of top output) to (flat, cum) ints."""
    out = {}
    for line in text.splitlines():
        m = re.match(r"^\s*([\d,]+)\s+[\d.]+%\s+([\d,]+)\s+[\d.]+%\s{2}(.*?)\s{2,}", line)
        if m:
            out[m.group(3).strip()] = (int(m.group(1).replace(",", "")), int(m.group(2).replace(",", "")))
    return out


# ---------------------------------------------------------------- minimal protobuf decoder (test only)

def _varint(b, i):
    shift = n = 0
    while True:
        c = b[i]
        i += 1
        n |= (c & 0x7F) << shift
        shift += 7
        if not c & 0x80:
            return n, i


def pb_decode(b):
    fields, i = {}, 0
    while i < len(b):
        key, i = _varint(b, i)
        field, wire = key >> 3, key & 7
        if wire == 0:
            val, i = _varint(b, i)
        elif wire == 2:
            ln, i = _varint(b, i)
            val = b[i:i + ln]
            i += ln
        else:
            raise ValueError("unexpected wire type %d" % wire)
        fields.setdefault(field, []).append(val)
    return fields


def pb_packed(b):
    out, i = [], 0
    while i < len(b):
        v, i = _varint(b, i)
        out.append(v)
    return out


def decode_pprof(gz_path):
    with open(gz_path, "rb") as f:
        body = gzip.decompress(f.read())
    top = pb_decode(body)
    strings = [s.decode("utf-8") for s in top.get(6, [])]
    types = []
    for vt in top.get(1, []):
        d = pb_decode(vt)
        types.append((strings[d[1][0]], strings[d[2][0]]))
    funcs = {}
    for fb in top.get(5, []):
        d = pb_decode(fb)
        funcs[d[1][0]] = (strings[d[2][0]], strings[d[4][0]], d[5][0])
    locs = {}
    for lb in top.get(4, []):
        d = pb_decode(lb)
        line = pb_decode(d[4][0])
        locs[d[1][0]] = line[1][0]  # location id -> function id
    samples = []
    for sb in top.get(2, []):
        d = pb_decode(sb)
        stack = [funcs[locs[i]][0] for i in pb_packed(d[1][0])]  # leaf first
        samples.append((stack, pb_packed(d[2][0])))
    return {"strings": strings, "types": types, "samples": samples,
            "period": top.get(12, [0])[0], "period_type": top.get(11)}


# ---------------------------------------------------------------- broker profile helpers (lane 401)

BROKER = os.path.normpath(os.path.join(HERE, os.pardir, "bench", "profiles", "L401", "broker.prof.json"))
# the six types of the viewer: (key of the embedded data, prof.py type flags)
SIX_TYPES = [("cpu:samples", ["--cpu"]), ("wall:samples", ["--wall"]), ("heap:alloc_objects", ["--alloc_objects"]),
             ("heap:alloc_space", ["--alloc_space"]), ("heap:inuse_objects", ["--inuse_objects"]),
             ("heap:inuse_space", ["--inuse_space"])]
TOP_ROW = re.compile(r"^\s*([\d,]+)\s+[\d.]+%\s+([\d,]+)\s+[\d.]+%\s{2}(.*?)\s{2,}")


def top_table(*args):
    """Runs `prof.py top ARGS -n 100000` and returns (total, [(name, flat, cum)] in printed order), as printed."""
    rc, out, err = run("top", *args, "-n", 100000)
    assert rc == 0, err
    total = int(re.search(r"\btotal ([\d,]+) ", out).group(1).replace(",", ""))
    rows = []
    for line in out.splitlines():
        m = TOP_ROW.match(line)
        if m:
            rows.append((m.group(3).strip(), int(m.group(1).replace(",", "")), int(m.group(2).replace(",", ""))))
    return total, rows


def tree_nodes(node):
    return 1 + sum(tree_nodes(c) for c in node["c"])


# The DOM shim: just enough of a document for the viewer's script (elements with innerHTML, textContent, value, style,
# classList, dataset, appendChild, onclick, oninput, querySelectorAll, getElementById, createElement), read from the page
# itself. querySelectorAll knows the two selectors the script uses. No jsdom, no download. It is a test aid and not a
# DOM implementation: the page was checked headless under node with this shim, not in a browser.
NODE_DRIVER = r"""'use strict';
const fs = require('fs'), vm = require('vm');
const html = fs.readFileSync(process.argv[2], 'utf8');
const byId = {}, errors = [];
class El {
  constructor(tag) {
    this.tag = tag; this.id = ''; this.children = []; this.style = {}; this.dataset = {}; this.value = '';
    this.textContent = ''; this.innerHTML = ''; this.handlers = {}; this.classes = new Set(); this.attrs = {};
    this.classList = {
      toggle: (c, on) => { if (on === undefined) on = !this.classes.has(c); if (on) this.classes.add(c); else this.classes.delete(c); return on; },
      add: c => this.classes.add(c), remove: c => this.classes.delete(c), contains: c => this.classes.has(c) };
  }
  appendChild(c) {
    this.children.push(c); if (c.id) byId[c.id] = c;
    if (this.tag === 'select' && this.children.length === 1) this.value = c.value;
    return c;
  }
  addEventListener(t, f) { (this.handlers[t] = this.handlers[t] || []).push(f); }
  fire(t) { (this.handlers[t] || []).forEach(f => f({ target: this })); }
  setAttribute(k, v) { this.attrs[k] = v; }
  getAttribute(k) { return this.attrs[k]; }
  querySelectorAll(sel) {  // 'g[data-i]' (flame frames) and 'th' (sortable headers), read from innerHTML
    const th = sel === 'th', re = th ? /<th [^>]*data-c="(\d+)"/g : /<g data-i="(\d+)"/g;
    const els = [...this.innerHTML.matchAll(re)].map(m => { const e = new El(th ? 'th' : 'g'); e.setAttribute(th ? 'data-c' : 'data-i', m[1]); return e; });
    if (th) this.ths = els;
    return els;
  }
}
const document = { getElementById: id => byId[id] || null, createElement: t => new El(t) };
for (const m of html.matchAll(/<(\w+)\b[^>]*\bid="([^"]+)"/g)) { const e = new El(m[1]); e.id = m[2]; byId[m[2]] = e; }
byId['prof-data'].textContent = /id="prof-data">([\s\S]*?)<\/script>/.exec(html)[1];
const code = /<script>([\s\S]*)<\/script>/.exec(html)[1];
function step(label, f) { try { f(); } catch (e) { errors.push(label + ': ' + e.stack); } }
const count = (s, re) => (s.match(re) || []).length;
const shape = el => ({ svg: count(el.innerHTML, /<svg /g), svg_end: count(el.innerHTML, /<\/svg>/g), g: count(el.innerHTML, /<g data-i="/g) });
const rows = el => { const i = el.innerHTML.indexOf('<tbody>'); return i < 0 ? -1 : count(el.innerHTML.slice(i), /<tr>/g); };
const out = { node: process.version, errors, flame: {}, top: {}, heap: {}, tabs: [], diff: [] };
step('initial render', () => vm.runInNewContext(code, { document }));
out.initial = shape(byId.flame);
for (const id of ['sel-flame', 'sel-top', 'sel-heap', 'sel-diff']) {
  const sel = byId[id];
  if (!sel) continue;
  for (const o of sel.children) step(id + ' = ' + o.value, () => {
    sel.value = o.value; sel.fire('change');
    if (id === 'sel-flame') out.flame[o.value] = shape(byId.flame);
    else if (id === 'sel-top') out.top[o.value] = rows(byId.top);
    else if (id === 'sel-heap') out.heap[o.value] = { flame: shape(byId.heapflame), rows: rows(byId.heaptop) };
    else out.diff.push(rows(byId.diff));
  });
}
for (const b of byId.tabs.children) step('tab ' + b.id, () => { b.onclick(); out.tabs.push([b.id, byId['v-' + b.id.slice(4)].classes.has('on')]); });
out.rf = rows(byId.rf);
step('interaction', () => {  // sort a column twice, hover, zoom into a frame, search, reset the zoom
  for (const id of ['sel-flame', 'sel-top']) { byId[id].value = 'cpu:samples'; byId[id].fire('change'); }
  const target = { closest: () => ({ getAttribute: () => '1' }) };
  byId.top.ths[2].onclick(); byId.top.ths[2].onclick(); out.sorted = rows(byId.top);
  byId.flame.onmousemove({ target, clientX: 1, clientY: 1 }); out.tip = byId.tip.textContent;
  byId.flame.onclick({ target }); out.zoom = shape(byId.flame);
  byId.q.value = 'broker'; byId.q.oninput(); out.search = byId.qstat.textContent;
  byId.reset.onclick(); out.reset = shape(byId.flame);
});
console.log(JSON.stringify(out));
"""


# ---------------------------------------------------------------- tests

class TopTests(unittest.TestCase):
    def test_cpu_flat_and_cumulative(self):
        rc, out, _ = run("top", BASIC)
        self.assertEqual(rc, 0)
        rows = rows_by_name(out)
        self.assertEqual(rows["broker.handle_new"], (40, 50))
        self.assertEqual(rows["demo.fact"], (25, 30))  # 25 at depth 42, 5 more through rt_alloc
        self.assertEqual(rows["demo.main"], (0, 80))
        self.assertIn("broker/broker.cm:12", out)

    def test_wall_includes_blocked_riverflow_leaf(self):
        rc, out, _ = run("top", "--wall", BASIC)
        self.assertEqual(rc, 0)
        self.assertEqual(rows_by_name(out)["(blocked: fd read)"], (30, 30))
        self.assertIn("(idle: waiting for descriptors)", out)

    def test_heap_default_and_value_flag(self):
        rc, out, _ = run("top", "--heap", "--alloc_space", BASIC)
        self.assertEqual(rc, 0)
        self.assertIn("alloc_space", out.splitlines()[0])
        self.assertEqual(rows_by_name(out)["rt_alloc"], (49152, 49152))
        rc, out, _ = run("top", "--heap", BASIC)
        self.assertIn("inuse_space", out.splitlines()[0])
        self.assertEqual(rows_by_name(out)["rt_alloc"], (12288, 12288))

    def test_by_package_arena_riverflow(self):
        rc, out, _ = run("top", "--cpu", "--by", "package", BASIC)
        self.assertEqual(rc, 0)
        self.assertIn("broker", rows_by_name(out))
        rc, out, _ = run("top", "--heap", "--by", "arena", BASIC)
        self.assertEqual(rows_by_name(out)["broker.arena"], (28672, 28672))
        rc, out, _ = run("top", "--wall", "--riverflows", BASIC)
        self.assertEqual(rc, 0)
        self.assertIn("#3 reader", out)
        self.assertIn("riverflows (from the profile run table)", out)
        self.assertIn("reader", out)

    def test_type_flags_conflict_is_usage_error(self):
        rc, _, err = run("top", "--cpu", "--wall", BASIC)
        self.assertEqual(rc, 1)
        rc, _, _ = run("top", "--alloc_space", BASIC)  # a heap value implies --heap, so this is valid
        self.assertEqual(rc, 0)
        rc, _, _ = run("top", "--cpu", "--alloc_space", BASIC)
        self.assertEqual(rc, 1)


class TreeAndFlameTests(unittest.TestCase):
    def test_recursion_depth_40_collapses_to_one_line(self):
        prof = base_profile()
        prof["cpu"] = [{"s": [0, 1] + [2] * 40, "n": 3, "t": 2}]
        path = os.path.join(self.tmp, "deep.json")
        write_json(path, prof)
        rc, out, _ = run("tree", path)
        self.assertEqual(rc, 0)
        self.assertIn("demo.fact x40 [depth 3-42]", out)
        self.assertEqual(out.count("demo.fact"), 1)
        self.assertEqual(base_profile()["functions"][2]["maxdepth_run"], 40)

    def test_tree_shows_blocked_leaf_and_counts(self):
        rc, out, _ = run("tree", "--wall", BASIC)
        self.assertEqual(rc, 0)
        self.assertIn("(blocked: fd read) [depth 4]", out)
        self.assertIn("broker.handle_new [depth 3]", out)

    def test_flame_text_bars(self):
        rc, out, _ = run("flame", BASIC)
        self.assertEqual(rc, 0)
        self.assertIn("100.00% |" + "#" * 40 + "|", out)
        self.assertIn("demo.main", out)

    def test_flame_svg_is_well_formed(self):
        out_svg = os.path.join(self.tmp, "f.svg")
        rc, out, _ = run("flame", "--svg", out_svg, BASIC)
        self.assertEqual(rc, 0)
        root = ET.parse(out_svg).getroot()
        titles = [t.text for t in root.iter("{http://www.w3.org/2000/svg}title")]
        self.assertTrue(any(t and t.startswith("demo.fact") for t in titles))

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-tree-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)


class DiffTests(unittest.TestCase):
    def test_diff_deltas_in_percentage_points(self):
        rc, out, _ = run("diff", BASIC, OTHER, "-n", "20")
        self.assertEqual(rc, 0)
        flush = [l for l in out.splitlines() if l.endswith("broker.flush")][0]
        self.assertIn("+15.38", flush)  # 10 of 65 samples in B, none in A
        fact = [l for l in out.splitlines() if l.endswith("demo.fact")][0]
        self.assertIn("-23.56", fact)  # 25 of 80 in A, 5 of 65 in B

    def test_diff_sample_type_flags(self):
        rc, out, _ = run("diff", "--wall", BASIC, OTHER)
        self.assertEqual(rc, 0)
        self.assertIn("wall:samples", out)

    def _entry_prof(self, tmp, fname, entry_name, entry_self, work_self):
        p = {
            "format": "caiman-prof",
            "version": 1,
            "program": "spin",
            "functions": [
                {"id": 0, "name": entry_name, "cname": entry_name, "file": "spin.cm", "line": 1, "pkg": "spin", "kind": "caiman"},
                {"id": 1, "name": "spin.work", "cname": "spin__work", "file": "spin.cm", "line": 5, "pkg": "spin", "kind": "caiman"},
                {"id": 2, "name": "spin__main_loop", "cname": "spin__main_loop", "file": "spin.cm", "line": 9, "pkg": "spin", "kind": "caiman"},
            ],
            "cpu": [
                {"s": [0], "n": entry_self, "t": 1},
                {"s": [0, 1], "n": work_self, "t": 1},
                {"s": [0, 2], "n": 10, "t": 1},
            ],
            "wall": [],
            "heap": {"rate": 4096, "samples": []},
        }
        path = os.path.join(tmp, fname)
        write_json(path, p)
        return path

    def test_diff_normalizes_entry_export_path_positive(self):
        tmp = tempfile.mkdtemp(prefix="prof-diff-entry-")
        try:
            a = self._entry_prof(tmp, "a.json", "m3375455790_tree_bench_spin__main__ia1b2c", 20, 70)
            b = self._entry_prof(tmp, "b.json", "prototype_tests_bench_spin__main__i9f8e7", 20, 70)
            rc, out, err = run("diff", a, b, "-n", "20")
            self.assertEqual(rc, 0, err)
            self.assertNotIn("m3375455790", out)
            self.assertNotIn("prototype_tests", out)
            main_rows = [l for l in out.splitlines() if l.rstrip().endswith("main")]
            self.assertEqual(len(main_rows), 1, out)
            self.assertIn("+0.00", main_rows[0])
            self.assertIn("spin__main_loop", out)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_diff_reports_real_entry_sample_share_delta_negative(self):
        tmp = tempfile.mkdtemp(prefix="prof-diff-entry-neg-")
        try:
            a = self._entry_prof(tmp, "a.json", "m3375455790_tree_bench_spin__main__ia1b2c_step", 60, 30)
            b = self._entry_prof(tmp, "b.json", "prototype_tests_bench_spin__main_step", 20, 70)
            rc, out, err = run("diff", a, b, "-n", "20")
            self.assertEqual(rc, 0, err)
            self.assertNotIn("m3375455790", out)
            self.assertNotIn("prototype_tests", out)
            main_rows = [l for l in out.splitlines() if l.rstrip().endswith("main_step")]
            self.assertEqual(len(main_rows), 1, out)
            self.assertIn("-40.00", main_rows[0])
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class HtmlTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-html-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _html(self, extra=()):
        out = os.path.join(self.tmp, "v.html")
        rc, _, err = run("html", BASIC, *extra, "-o", out)
        self.assertEqual(rc, 0, err)
        with open(out, encoding="utf-8") as f:
            return f.read()

    def test_offline_self_contained(self):
        html = self._html(["--diff", OTHER])
        self.assertNotIn("http://", html)
        self.assertNotIn("https://", html)
        self.assertIsNone(re.search(r"(src|href)\s*=", html, re.I))
        self.assertNotIn("import", html)
        self.assertNotIn("<link", html.lower())

    def test_embedded_data_and_diff_tab(self):
        html = self._html(["--diff", OTHER])
        m = re.search(r'<script type="application/json" id="prof-data">(.*?)</script>', html, re.S)
        self.assertIsNotNone(m)
        data = json.loads(m.group(1))
        self.assertEqual([t["key"] for t in data["types"]][:2], ["cpu:samples", "wall:samples"])
        self.assertEqual(len(data["riverflows"]), 3)
        self.assertEqual(data["diff"]["label"], "other.json")
        self.assertIn("cpu:samples", data["diff"]["types"])
        tree = data["types"][0]["tree"]
        self.assertEqual(tree["v"], 80)
        self.assertIn("'Diff'", html)  # the diff tab is registered in the script

    def test_no_diff_when_not_given(self):
        html = self._html()
        m = re.search(r'id="prof-data">(.*?)</script>', html, re.S)
        self.assertIsNone(json.loads(m.group(1))["diff"])

    def test_script_parses_when_node_present(self):
        node = shutil.which("node")
        if node is None:
            self.skipTest("node not installed")
        html = self._html(["--diff", OTHER])
        m = re.search(r"<script>(.*)</script>", html, re.S)
        js = os.path.join(self.tmp, "app.js")
        with open(js, "w", encoding="utf-8") as f:
            f.write(m.group(1))
        p = subprocess.run([node, "--check", js], capture_output=True, text=True, timeout=60)
        self.assertEqual(p.returncode, 0, p.stderr)


class ResolveTests(unittest.TestCase):
    """Native pc fields resolved through a real ELF built from demo.c."""

    @classmethod
    def setUpClass(cls):
        if shutil.which("gcc") is None or shutil.which("nm") is None:
            raise unittest.SkipTest("gcc or nm missing")
        cls.tmp = tempfile.mkdtemp(prefix="prof-elf-")
        cls.bin = os.path.join(cls.tmp, "demo")
        p = subprocess.run(["gcc", "-O0", "-g", "-o", cls.bin, DEMO_C], capture_output=True, text=True, timeout=300)
        if p.returncode != 0:
            raise unittest.SkipTest("gcc failed: %s" % p.stderr[:200])
        nm = subprocess.run(["nm", cls.bin], capture_output=True, text=True, timeout=60).stdout
        cls.addr = {}
        for line in nm.splitlines():
            m = re.match(r"^([0-9a-fA-F]+) [A-Za-z] (\S+)$", line)
            if m:
                cls.addr[m.group(2)] = int(m.group(1), 16)
        cls.base = 0x555500000000  # arbitrary PIE load address, checked through binary.anchor
        cls.anchor = "0x%x" % (cls.base + cls.addr["rt_prof_anchor"])

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def _unresolved(self, name, recorded=None):
        with open(UNRESOLVED, encoding="utf-8") as f:
            text = f.read()
        text = text.replace("@BIN@", recorded or self.bin).replace("@ANCHOR@", self.anchor)

        def pc(m):
            return "0x%x" % (self.base + self.addr[m.group(1)] + int(m.group(2)))
        text = re.sub(r"@([A-Za-z_]+)\+(\d+)@", pc, text)
        path = os.path.join(self.tmp, name)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        return path

    def test_constructor_symbol_keeps_its_caiman_file_and_line(self):
        # a pc inside demo_plain_new (a Caiman frame constructor) is named demo.plain:new with demo.plain's file and line
        with open(UNRESOLVED, encoding="utf-8") as f:
            prof = json.load(f)
        prof["binary"] = {"path": self.bin, "anchor": self.anchor}
        pc = "0x%x" % (self.base + self.addr["demo_plain_new"] + 4)
        prof["cpu"] = [{"s": [2], "pc": [pc], "n": 5, "t": 1}]
        prof["heap"]["samples"] = []
        src = os.path.join(self.tmp, "ctor.json")
        with open(src, "w", encoding="utf-8") as f:
            json.dump(prof, f)
        out = os.path.join(self.tmp, "ctor.resolved.json")
        rc, _, err = run("resolve", src, "--binary", self.bin, "-o", out)
        self.assertEqual(rc, 0, err)
        res = load_json(out)
        names = {f["id"]: f for f in res["functions"]}
        leaf = names[res["cpu"][0]["s"][-1]]
        self.assertEqual(leaf["name"], "demo.plain:new")
        self.assertEqual((leaf["file"], leaf["line"], leaf["kind"]), ("demo.cm", 9, "caiman"))

    def test_resolve_builds_logical_plus_native_frames(self):
        src = self._unresolved("raw.json")
        out = os.path.join(self.tmp, "resolved.json")
        rc, _, err = run("resolve", src, "--binary", self.bin, "-o", out)
        self.assertEqual(rc, 0, err)
        prof = load_json(out)
        names = {f["id"]: f["name"] for f in prof["functions"]}
        self.assertNotIn("demo_run_step", names.values())  # the step symbol is dropped
        cpu = prof["cpu"][0]
        self.assertNotIn("pc", cpu)
        self.assertEqual([names[i] for i in cpu["s"]], ["demo.main", "demo.run", "demo.plain", "leafhelper"])
        self.assertEqual(cpu["n"], 7)
        heap = prof["heap"]["samples"][0]
        self.assertNotIn("pc", heap)
        self.assertEqual([names[i] for i in heap["s"]], ["demo.main", "demo.run", "leafhelper"])
        kinds = {f["name"]: f["kind"] for f in prof["functions"]}
        self.assertEqual(kinds["leafhelper"], "runtime")
        self.assertEqual(kinds["demo.plain"], "caiman")

    def test_top_auto_resolves_with_binary(self):
        src = self._unresolved("raw2.json")
        rc, out, err = run("top", "--cpu", src, "--binary", self.bin)
        self.assertEqual(rc, 0, err)
        self.assertIn("leafhelper", out)
        self.assertNotIn("note:", err)

    def test_top_without_binary_notes_and_exits_zero(self):
        src = self._unresolved("raw3.json", recorded=os.path.join(self.tmp, "moved-away"))
        rc, out, err = run("top", src)
        self.assertEqual(rc, 0)
        self.assertIn("no binary", err)
        self.assertIn("demo.run", out)

    def test_resolve_without_binary_is_usage_error(self):
        src = self._unresolved("raw4.json", recorded=os.path.join(self.tmp, "moved-away"))
        rc, _, err = run("resolve", src, "-o", os.path.join(self.tmp, "x.json"))
        self.assertEqual(rc, 1)

    def test_lines_option_is_optional(self):
        src = self._unresolved("raw5.json")
        out = os.path.join(self.tmp, "lines.json")
        rc, _, err = run("resolve", src, "--binary", self.bin, "--lines", "-o", out)
        self.assertEqual(rc, 0, err)
        self.assertIn("lines", load_json(out))  # empty map when addr2line is missing or fails


def build_synthetic_elf(path, symbols):
    """Write a minimal ELF64 little-endian file with .strtab and .symtab for resolve_raw tests."""
    strtab = bytearray(b"\x00")
    symtab = bytearray(24)  # STN_UNDEF
    for name, addr, size, st_type in symbols:
        name_off = len(strtab)
        strtab.extend(name.encode("utf-8") + b"\x00")
        symtab.extend(struct.pack("<IBBHQQ", name_off, (1 << 4) | st_type, 0, 1, addr, size))
    shoff = 64
    strtab_off = shoff + 3 * 64
    symtab_off = strtab_off + len(strtab)
    ehdr = bytearray(64)
    ehdr[0:16] = b"\x7fELF\x02\x01\x01" + b"\x00" * 9
    struct.pack_into("<HHIQQQIHHHHHH", ehdr, 16, 3, 0x3E, 1, 0, 0, shoff, 0, 64, 0, 0, 64, 3, 0)
    shdrs = bytearray()
    shdrs.extend(struct.pack("<IIQQQQIIQQ", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0))
    shdrs.extend(struct.pack("<IIQQQQIIQQ", 0, 3, 0, 0, strtab_off, len(strtab), 0, 0, 1, 0))
    shdrs.extend(struct.pack("<IIQQQQIIQQ", 0, 2, 0, 0, symtab_off, len(symtab), 1, 1, 8, 24))
    with open(path, "wb") as f:
        f.write(ehdr)
        f.write(shdrs)
        f.write(strtab)
        f.write(symtab)


class ResolveEntryFrameTests(unittest.TestCase):
    """B-1558: resolve_raw trims ENTRY_FRAMES (and anything below them) when no <fn>_step cut symbol is present."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-entry-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_resolve_raw_trims_entry_frames_below_caiman_frame(self):
        mod = load_prof_module()
        elf_path = os.path.join(self.tmp, "synth.elf")
        build_synthetic_elf(elf_path, [
            ("rt_prof_anchor", 0x1000, 16, 1),
            ("rt_work", 0x2000, 0x40, 2),
            ("__start_context", 0x2100, 0x40, 2),
            ("_start", 0x2200, 0x40, 2),
            ("__libc_start_main", 0x2300, 0x40, 2),
            ("__libc_start_call_main", 0x2400, 0x40, 2),
        ])
        base = 0x555500000000
        raw = {
            "format": "caiman-prof",
            "version": 1,
            "program": "synth",
            "binary": {"path": elf_path, "anchor": hex(base + 0x1000)},
            "functions": [
                {"id": 0, "name": "demo.main", "cname": "demo_main", "file": "demo.cm", "line": 1, "pkg": "demo", "kind": "caiman", "maxdepth_run": 1, "maxdepth_seen": 1},
                {"id": 1, "name": "broker.send_segs", "cname": "broker_send_segs", "file": "broker.cm", "line": 10, "pkg": "broker", "kind": "caiman", "maxdepth_run": 1, "maxdepth_seen": 1},
            ],
            "cpu": [
                {"s": [0, 1], "pc": [hex(base + 0x2010), hex(base + 0x2110), hex(base + 0x2210)], "n": 4, "t": 1},
            ],
            "wall": [
                {"s": [0, 1], "pc": [hex(base + 0x2010), hex(base + 0x2310), hex(base + 0x2410)], "n": 2, "t": 1},
            ],
            "heap": {
                "rate": 4096,
                "samples": [
                    {"s": [0, 1], "pc": [hex(base + 0x2210)], "site": 1, "arena": "", "t": 1, "alloc_objects": 1, "alloc_space": 64, "inuse_objects": 1, "inuse_space": 64},
                ],
            },
        }
        resolved = mod.resolve_raw(raw, elf_path)
        names = {f["id"]: f["name"] for f in resolved["functions"]}
        self.assertEqual([names[i] for i in resolved["cpu"][0]["s"]], ["demo.main", "broker.send_segs", "rt_work"])
        self.assertEqual([names[i] for i in resolved["wall"][0]["s"]], ["demo.main", "broker.send_segs", "rt_work"])
        self.assertEqual([names[i] for i in resolved["heap"]["samples"][0]["s"]], ["demo.main", "broker.send_segs"])
        for entry in mod.ENTRY_FRAMES:
            self.assertNotIn(entry, names.values())


class BrokerProfileTests(unittest.TestCase):
    """B-902 (lane 401): the committed broker profile is real, small and clean, and the viewer reads it. Two layers
    (D2): the embedded data against `prof.py top` for the six types, and the page's script run headless under node
    against a DOM shim (checked headless under node with a DOM shim, not in a browser)."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="prof-broker-")
        cls.page = os.path.join(cls.tmp, "broker.html")
        rc, _, err = run("html", BROKER, "-o", cls.page)
        assert rc == 0, err
        with open(cls.page, encoding="utf-8") as f:
            cls.html = f.read()
        m = re.search(r'<script type="application/json" id="prof-data">(.*?)</script>', cls.html, re.S)
        cls.data = json.loads(m.group(1))
        cls.raw = load_json(BROKER)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_fixture_is_real_small_and_clean(self):
        raw = self.raw
        self.assertLessEqual(os.path.getsize(BROKER), 900 * 1024)
        self.assertEqual(raw["run"]["modes"], ["cpu", "wall", "heap"])
        self.assertGreaterEqual(raw["run"]["cpu_samples"], 1500)
        heap = raw["heap"]["samples"]
        self.assertGreaterEqual(len(heap), 50)
        self.assertLessEqual(raw["run"]["dropped"], 0.05 * len(heap))
        self.assertGreaterEqual(sum(1 for f in raw["functions"] if f["kind"] == "caiman"), 20)
        self.assertGreaterEqual(len(raw["riverflows"]), 10)
        for key in ("cpu", "wall"):
            self.assertFalse(any("pc" in smp for smp in raw[key]))
        self.assertFalse(any("pc" in smp for smp in heap))
        self.assertTrue({"compiler_commit", "flags", "host", "date"} <= set(raw["provenance"]))
        with open(BROKER, encoding="utf-8") as f:
            self.assertNotIn("/home", f.read())
        self.assertFalse(os.path.isabs(raw["binary"]["path"]))

    def test_no_process_entry_frame_below_a_caiman_frame(self):
        """D4: the real profile showed `_start`, `__libc_start_main` and `__start_context` (the base of the coroutine
        stack, which the frame-pointer walk reaches when the cut symbol `<fn>_step` is absent) as callees of
        `broker.send_segs`. They are process entry frames: nothing from the logical stack may sit above them."""
        entry = {"_start", "__libc_start_main", "__libc_start_call_main", "__start_context"}
        funcs = {f["id"]: f for f in self.raw["functions"]}
        samples = self.raw["cpu"] + self.raw["wall"] + self.raw["heap"]["samples"]
        bad = set()
        for smp in samples:
            names = [funcs[i]["name"] for i in smp["s"]]
            for i, n in enumerate(names):
                if n in entry and any(funcs[j]["kind"] == "caiman" for j in smp["s"][:i]):
                    bad.add(" > ".join(names[max(0, i - 1):i + 1]))
        self.assertEqual(sorted(bad), [])

    def test_viewer_data_equals_top_for_the_six_types(self):
        self.assertEqual([t["key"] for t in self.data["types"]], [k for k, _ in SIX_TYPES])
        self.assertEqual(len(self.data["riverflows"]), len(self.raw["riverflows"]))
        for (key, flags), t in zip(SIX_TYPES, self.data["types"]):
            with self.subTest(key):
                total, rows = top_table(*flags, BROKER)
                self.assertGreater(total, 0)
                self.assertAlmostEqual(t["total"], total, delta=0.5)
                self.assertAlmostEqual(t["tree"]["v"], total, delta=0.5)
                self.assertEqual(len(t["top"]), len(rows))
                for (lab, _, flat, cum), (name, tflat, tcum) in zip(t["top"], rows):
                    self.assertTrue(lab == name or (name.endswith("...") and lab.startswith(name[:-3])), (lab, name))
                    self.assertEqual((format(flat, ".0f"), format(cum, ".0f")), (str(tflat), str(tcum)), name)

    def test_viewer_script_runs_under_node_on_the_broker_profile(self):
        node = shutil.which("node")
        if node is None:
            self.skipTest("node not installed")
        self.assertLessEqual(os.path.getsize(self.page), 3 * 1024 * 1024)
        drv = os.path.join(self.tmp, "driver.js")
        with open(drv, "w", encoding="utf-8") as f:
            f.write(NODE_DRIVER)
        p = subprocess.run([node, drv, self.page], capture_output=True, text=True, timeout=300)
        self.assertEqual(p.returncode, 0, p.stderr)
        res = json.loads(p.stdout)
        print("\nviewer script: checked headless under node %s with a DOM shim, not in a browser (page %d bytes)" %
              (res["node"], os.path.getsize(self.page)), file=sys.stderr)
        self.assertEqual(res["errors"], [])
        self.assertEqual([t[0] for t in res["tabs"]], ["tab-flame", "tab-top", "tab-rf", "tab-heap"])
        self.assertTrue(all(t[1] for t in res["tabs"]))
        self.assertEqual(res["rf"], len(self.raw["riverflows"]))
        heap_keys = [k for k, _ in SIX_TYPES if k.startswith("heap:")]
        self.assertEqual(sorted(res["flame"]), sorted(k for k, _ in SIX_TYPES))
        self.assertEqual(sorted(res["top"]), sorted(k for k, _ in SIX_TYPES))
        self.assertEqual(sorted(res["heap"]), sorted(heap_keys))
        for t in self.data["types"]:
            with self.subTest(t["key"]):
                nodes = tree_nodes(t["tree"])
                for shape in [res["flame"][t["key"]]] + ([res["heap"][t["key"]]["flame"]] if t["key"] in heap_keys else []):
                    self.assertEqual((shape["svg"], shape["svg_end"]), (1, 1))
                    self.assertTrue(1 <= shape["g"] <= nodes, (shape, nodes))
                self.assertEqual(res["top"][t["key"]], len(t["top"]))
                if t["key"] in heap_keys:
                    self.assertEqual(res["heap"][t["key"]]["rows"], len(t["top"]))
        cpu = self.data["types"][0]
        self.assertEqual(res["sorted"], len(cpu["top"]))  # two clicks on a header re-sort and keep every row
        self.assertIn("cum", res["tip"])  # hovering a frame fills the tooltip
        self.assertGreaterEqual(res["zoom"]["g"], 1)  # zooming into a frame keeps an svg with frames
        self.assertRegex(res["search"], r"^\d+ frames match$")
        self.assertEqual(res["reset"], res["initial"])  # reset zoom is the initial render


class StampExportTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-exp-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_stamp_adds_provenance(self):
        path = os.path.join(self.tmp, "s.json")
        write_json(path, base_profile())
        rc, _, err = run("stamp", path, "--commit", "abc123", "--flags", "-O2 -g", "--host", "laptop",
                         "--note", "test")
        self.assertEqual(rc, 0, err)
        p = load_json(path)["provenance"]
        self.assertEqual(p["compiler_commit"], "abc123")
        self.assertEqual(p["label"], "C via gcc -O2")
        self.assertTrue(p["date"].endswith("Z"))
        self.assertEqual(run("top", path)[0], 0)

    def test_folded_export(self):
        out = os.path.join(self.tmp, "f.txt")
        rc, _, err = run("export", "--folded", "--cpu", BASIC, "-o", out)
        self.assertEqual(rc, 0, err)
        with open(out, encoding="utf-8") as f:
            lines = f.read().splitlines()
        self.assertIn("demo.main;demo.run;broker.handle_new 40", lines)
        self.assertEqual(sum(int(l.rsplit(" ", 1)[1]) for l in lines), 80)

    def test_pprof_round_trip(self):
        out = os.path.join(self.tmp, "c.pb.gz")
        rc, _, err = run("export", "--pprof", "--cpu", BASIC, "-o", out)
        self.assertEqual(rc, 0, err)
        d = decode_pprof(out)
        self.assertEqual(d["strings"][0], "")
        self.assertEqual(d["types"], [("samples", "count"), ("cpu", "nanoseconds")])
        self.assertEqual(d["period"], 10000000)
        total = sum(v[0] for _, v in d["samples"])
        self.assertEqual(total, 80)
        self.assertEqual(sum(v[1] for _, v in d["samples"]), 80 * 10000000)
        leaf_first = {tuple(s): v[0] for s, v in d["samples"]}
        self.assertEqual(leaf_first[("broker.handle_new", "demo.run", "demo.main")], 40)
        self.assertEqual(leaf_first[("rt_sched", "broker.handle_new", "demo.run", "demo.main")], 10)

    def test_pprof_heap_has_four_types(self):
        out = os.path.join(self.tmp, "h.pb.gz")
        rc, _, err = run("export", "--pprof", "--heap", BASIC, "-o", out)
        self.assertEqual(rc, 0, err)
        d = decode_pprof(out)
        self.assertEqual([t[0] for t in d["types"]], ["alloc_objects", "alloc_space", "inuse_objects", "inuse_space"])
        self.assertEqual(sum(v[3] for _, v in d["samples"]), 36864)
        self.assertEqual(sum(v[1] for _, v in d["samples"]), 49152 + 16384 + 8192)


GO_ROW = re.compile(r"^\s*(\d+)(?:ns|B)?\s+[\d.]+%\s+[\d.]+%\s+(\d+)(?:ns|B)?\s+[\d.]+%\s+(.+?)\s*$")
GO_WARNING = re.compile(r"mapping|unsymbolized|invalid", re.I)


def go_top(path, index, unit, nodecount):
    """`go tool pprof -top -nodecount=N -nodefraction=0 -edgefraction=0 -sample_index=INDEX -unit=UNIT FILE`.
    Returns [(name, flat, cum)] in printed order; the call must exit 0 and print no warning line."""
    cmd = ["go", "tool", "pprof", "-top", "-nodecount=%d" % nodecount, "-nodefraction=0", "-edgefraction=0",
           "-sample_index=" + index, "-unit=" + unit, path]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
    assert p.returncode == 0, "%s: rc %d: %s" % (" ".join(cmd), p.returncode, p.stderr)
    for line in (p.stdout + p.stderr).splitlines():
        assert not GO_WARNING.search(line), "pprof warning: " + line
    rows, seen = [], False
    for line in p.stdout.splitlines():
        seen = seen or "flat%" in line
        m = GO_ROW.match(line) if seen else None
        if m:
            rows.append((m.group(3), int(m.group(1)), int(m.group(2))))
    return rows


class BrokerPprofTests(unittest.TestCase):
    """B-903 (lane 401, D3): `go tool pprof -top` reads the pprof export of the broker profile like `prof.py top`.
    Per export: every function (nodecount 100000) agrees in name, flat and cum within the tolerance, and the ten rows of
    `-nodecount=10` agree with `prof.py top -n 10`. Tolerance: cpu and wall one sample (pprof's nanoseconds divided by the
    period of the export, 2 ms at the fixture's 500 Hz); heap 1 percent of the larger value (the export rounds each
    stack to an integer and pprof sums them). Ties: pprof orders equal flat values by name and prof.py by cum, so the
    ten rows may differ in which of the functions that tie at the cut they list."""

    @classmethod
    def setUpClass(cls):
        cls.go = shutil.which("go")
        cls.tmp = tempfile.mkdtemp(prefix="prof-pprof-")
        cls.period = int(round(1e9 / load_json(BROKER)["run"]["hz"]))
        if cls.go:
            v = subprocess.run([cls.go, "version"], capture_output=True, text=True).stdout.strip()
            print("\npprof tests: %s" % v, file=sys.stderr)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def _check(self, label, export_flag, top_flag, index, unit, scale, tol):
        if self.go is None:
            self.skipTest("go not on the PATH: `go tool pprof` was not run")
        out = os.path.join(self.tmp, label + ".pb.gz")
        rc, _, err = run("export", "--pprof", export_flag, BROKER, "-o", out)
        self.assertEqual(rc, 0, err)
        all_go = go_top(out, index, unit, 100000)
        all_prof = top_table(top_flag, BROKER)[1]
        go = {n: (f / scale, c / scale) for n, f, c in all_go}
        prof = {n: (f, c) for n, f, c in all_prof}
        self.assertEqual((len(go), len(prof)), (len(all_go), len(all_prof)), "function names are not unique")
        self.assertEqual(sorted(set(go) - set(prof)), [], "pprof lists a function that prof.py does not")
        # pprof drops a sample whose value for the index is 0, so a function seen only in such samples is absent there
        self.assertEqual([n for n in set(prof) - set(go) if prof[n] != (0, 0)], [], "pprof misses a function with a value")
        prof = {n: v for n, v in prof.items() if n in go}
        all_prof = [r for r in all_prof if r[0] in go]
        worst = {"flat": 0.0, "cum": 0.0}
        for name, (pf, pc) in prof.items():
            for what, g, v in (("flat", go[name][0], pf), ("cum", go[name][1], pc)):
                self.assertLessEqual(abs(g - v), tol(g, v), "%s %s: pprof %s, prof.py %s" % (name, what, g, v))
                worst[what] = max(worst[what], abs(g - v) / (1 if scale > 1 else max(g, v, 1)))
        ten_go = [(n, f / scale, c / scale) for n, f, c in go_top(out, index, unit, 10)]
        ten_prof = all_prof[:10]
        self.assertEqual((len(ten_go), len(ten_prof)), (10, 10))
        for i, ((gn, gf, _), (pn, pf, _)) in enumerate(zip(ten_go, ten_prof)):
            self.assertLessEqual(abs(gf - pf), tol(gf, pf), "row %d: %s (%s) against %s (%s)" % (i, gn, gf, pn, pf))
        cut = ten_prof[-1][1]
        for name in set(n for n, _, _ in ten_go) ^ set(n for n, _, _ in ten_prof):
            self.assertLessEqual(abs(prof[name][0] - cut), tol(prof[name][0], cut), "%s is not tied at the cut" % name)
        swapped = len(set(n for n, _, _ in ten_go) ^ set(n for n, _, _ in ten_prof)) // 2
        print("\npprof %s: %d functions agree; largest flat difference %s, cum %s (%s); ten rows: %d names differ inside the tie "
              "at the cut\n  command: go tool pprof -top -nodecount=10 -nodefraction=0 -edgefraction=0 -sample_index=%s -unit=%s FILE" %
              (label, len(prof), "%.4g" % worst["flat"], "%.4g" % worst["cum"],
               "samples" if scale > 1 else "fraction of the larger value", swapped, index, unit), file=sys.stderr)

    def test_cpu_export(self):
        self._check("cpu", "--cpu", "--cpu", "cpu", "ns", self.period, lambda a, b: 1.0)

    def test_wall_export(self):
        self._check("wall", "--wall", "--wall", "wall", "ns", self.period, lambda a, b: 1.0)

    def test_heap_alloc_space_export(self):
        self._check("alloc_space", "--heap", "--alloc_space", "alloc_space", "B", 1, lambda a, b: 0.01 * max(a, b))

    def test_heap_inuse_space_export(self):
        self._check("inuse_space", "--heap", "--inuse_space", "inuse_space", "B", 1, lambda a, b: 0.01 * max(a, b))


class BlockTests(unittest.TestCase):
    """The block profile (lane 398, docs/spec/PROFILING.md section 13): top, tree, flame and the two exports read the top-level
    key `block`; validate refuses a bad record; html and diff do not read it."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-block-")
        self.block = load_json(BLOCK)["block"]
        self.total_ns = sum(b["ns"] for b in self.block)
        self.total_n = sum(b["n"] for b in self.block)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_fixture_is_a_real_run_with_three_kinds_of_wait(self):
        self.assertEqual(sorted({b["kind"] for b in self.block}), ["join", "recv", "send"])
        self.assertEqual(load_json(BLOCK)["run"]["modes"], ["block"])
        self.assertEqual(self.total_n, load_json(BLOCK)["run"]["block_events"])
        self.assertEqual(run("top", "--block", BLOCK)[0], 0)

    def test_top_block_rows_are_the_delay_by_function(self):
        rc, out, err = run("top", "--block", BLOCK)
        self.assertEqual(rc, 0, err)
        self.assertIn("block:ns  total %s ns" % format(self.total_ns, ","), out)
        rows = rows_by_name(out)
        recv = [b for b in self.block if b["kind"] == "recv"][0]
        join = [b for b in self.block if b["kind"] == "join"][0]
        self.assertEqual(rows["(blocked: recv chan 1)"], (recv["ns"], recv["ns"]))   # the leaf: flat equals cum
        self.assertEqual(rows["(blocked: join)"], (join["ns"], join["ns"]))
        self.assertEqual(rows["block_chan.take_one"], (0, recv["ns"]))               # a frame above the leaf: cum only
        self.assertEqual(rows["block_chan.consume"], (0, recv["ns"]))
        self.assertEqual(rows["block_chan.main"], (0, join["ns"]))

    def test_top_block_by_channel_groups_by_kind_and_channel(self):
        rc, out, err = run("top", "--block", "--by", "channel", BLOCK)
        self.assertEqual(rc, 0, err)
        rows = rows_by_name(out)
        self.assertEqual(sorted(rows), ["(blocked: join)", "(blocked: recv chan 1)", "(blocked: send chan 1)"])
        for b in self.block:
            label = "(blocked: join)" if b["kind"] == "join" else "(blocked: %s chan %d)" % (b["kind"], b["chan"])
            self.assertEqual(rows[label], (b["ns"], b["ns"]))
        self.assertEqual(sum(f for f, _ in rows.values()), self.total_ns)

    def test_by_channel_needs_block(self):
        rc, _, err = run("top", "--by", "channel", BASIC)
        self.assertEqual(rc, 1)
        self.assertIn("--by channel needs --block", err)

    def test_top_block_count_prints_n(self):
        rc, out, err = run("top", "--block-count", BLOCK)
        self.assertEqual(rc, 0, err)
        self.assertIn("block:count  total %d waits" % self.total_n, out)
        rows = rows_by_name(out)
        recv = [b for b in self.block if b["kind"] == "recv"][0]
        self.assertEqual(rows["(blocked: recv chan 1)"], (recv["n"], recv["n"]))
        self.assertEqual(sum(f for f, _ in rows.values()), self.total_n)

    def test_sample_types_do_not_mix(self):
        rc, _, err = run("top", "--block", "--wall", BLOCK)
        self.assertEqual(rc, 1)
        self.assertIn("choose one of", err)
        rc, _, err = run("top", "--block", "--inuse_space", BLOCK)
        self.assertEqual(rc, 1)

    def test_a_profile_without_block_says_so(self):
        rc, out, err = run("top", "--block", BASIC)
        self.assertEqual(rc, 0, err)
        self.assertIn("no block samples in this profile", out)

    def test_tree_and_flame_show_the_synthetic_leaf(self):
        for cmd in ("tree", "flame"):
            rc, out, err = run(cmd, "--block", BLOCK)
            self.assertEqual(rc, 0, err)
            self.assertIn("(blocked: recv chan 1) [depth 3]", out)
            self.assertIn("(blocked: join) [depth 2]", out)
            self.assertIn("block_chan.take_one [depth 2]", out)

    def test_riverflow_table_has_the_block_totals(self):
        rc, out, err = run("top", "--block", "--by", "riverflow", BLOCK)
        self.assertEqual(rc, 0, err)
        self.assertIn("blocked_ns_total", out)
        rows = rows_by_name(out)
        recv = [b for b in self.block if b["kind"] == "recv"][0]
        self.assertEqual(rows["#%d consume" % recv["t"]], (recv["ns"], recv["ns"]))

    def test_pprof_has_contentions_and_delay(self):
        out = os.path.join(self.tmp, "b.pb.gz")
        rc, _, err = run("export", "--pprof", "--block", BLOCK, "-o", out)
        self.assertEqual(rc, 0, err)
        d = decode_pprof(out)
        self.assertEqual(d["types"], [("contentions", "count"), ("delay", "nanoseconds")])
        self.assertEqual(sum(v[0] for _, v in d["samples"]), self.total_n)
        self.assertEqual(sum(v[1] for _, v in d["samples"]), self.total_ns)
        leaf_first = {tuple(s): v for s, v in d["samples"]}
        recv = [b for b in self.block if b["kind"] == "recv"][0]
        self.assertEqual(leaf_first[("(blocked: recv chan 1)", "block_chan.take_one", "block_chan.consume")], [recv["n"], recv["ns"]])

    def test_folded_sums_to_the_total_delay_and_to_the_count(self):
        out = os.path.join(self.tmp, "b.txt")
        rc, _, err = run("export", "--folded", "--block", BLOCK, "-o", out)
        self.assertEqual(rc, 0, err)
        with open(out, encoding="utf-8") as f:
            lines = f.read().splitlines()
        self.assertEqual(sum(int(l.rsplit(" ", 1)[1]) for l in lines), self.total_ns)
        self.assertTrue(any(l.startswith("block_chan.consume;block_chan.take_one;(blocked: recv chan 1) ") for l in lines), lines)
        rc, _, err = run("export", "--folded", "--block-count", BLOCK, "-o", out)
        self.assertEqual(rc, 0, err)
        with open(out, encoding="utf-8") as f:
            self.assertEqual(sum(int(l.rsplit(" ", 1)[1]) for l in f.read().splitlines()), self.total_n)

    def test_html_and_diff_ignore_the_block_key(self):
        out = os.path.join(self.tmp, "x.html")
        rc, _, err = run("html", BLOCK, "-o", out)
        self.assertEqual(rc, 0, err)
        with open(out, encoding="utf-8") as f:
            self.assertNotIn("(blocked: recv", f.read())
        rc, _, err = run("diff", BLOCK, BLOCK)
        self.assertEqual(rc, 0, err)
        rc, _, err = run("diff", "--block", BLOCK, BLOCK)   # diff has no block type
        self.assertEqual(rc, 1)

    def _bad(self, mutate, expect):
        prof = load_json(BLOCK)
        mutate(prof)
        path = os.path.join(self.tmp, "bad.json")
        write_json(path, prof)
        for cmd in (("top", "--block", path), ("html", path, "-o", os.path.join(self.tmp, "x.html"))):
            rc, _, err = run(*cmd)
            self.assertEqual(rc, 2, "%s: %s" % (cmd[0], err))
            self.assertIn(expect, err)

    def test_unknown_kind_is_rejected(self):
        self._bad(lambda p: p["block"][0].update(kind="mutex"), "block[0].kind is 'mutex'")

    def test_negative_delay_is_rejected(self):
        self._bad(lambda p: p["block"][1].update(ns=-5), "block[1].ns must be an integer >= 0")

    def test_missing_function_id_is_rejected(self):
        self._bad(lambda p: p["block"][0]["s"].append(99), "refers to function 99, which does not exist")

    def test_channel_must_be_an_integer(self):
        self._bad(lambda p: p["block"][0].update(chan="7"), "block[0].chan must be an integer")

    def test_block_must_be_a_list(self):
        self._bad(lambda p: p.update(block={}), "block must be a list")


# The hand-written timeline: three riverflows, fourteen events, six events overwritten (docs/spec/PROFILING.md section 14).
# main (0) waits for a channel and runs again; worker (1) has lost its first events; late (2) starts after the window begins and
# ends before it ends. Riverflow 2 has no row in the riverflow table, so its label is #2.
TL_EVENTS = [
    [100, 0, 2, -1], [110, 0, 0, -1], [140, 0, 4, 3], [140, 1, 0, -1], [170, 2, 1, -1], [180, 1, 5, 3], [180, 2, 0, -1],
    [220, 2, 3, -1], [230, 0, 2, -1], [230, 1, 2, -1], [240, 0, 0, -1], [260, 0, 1, -1], [260, 1, 0, -1], [300, 1, 6, -1],
]
TL_LEGEND = "legend: # running  . queued  r recv  s send  j join  f descriptor  ? earlier events overwritten  (blank: not started or finished)"


def timeline_profile(dropped=6):
    return {
        "format": "caiman-prof", "version": 1, "program": "demo", "functions": [],
        "run": {"modes": ["timeline"], "timing": True},
        "riverflows": [{"id": 0, "name": "main"}, {"id": 1, "name": "worker"}],
        "timeline": {"capacity": 65536, "total": 14 + dropped, "kept": 14, "dropped": dropped,
                     "events": [list(e) for e in TL_EVENTS]},
    }


class TimelineTests(unittest.TestCase):
    """The timeline view (lane 402, docs/spec/PROFILING.md section 14): the drawings below are worked out by hand from TL_EVENTS."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-timeline-")
        self.path = os.path.join(self.tmp, "tl.json")
        write_json(self.path, timeline_profile())

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def draw(self, *args, path=None):
        rc, out, err = run("timeline", path or self.path, *args)
        self.assertEqual(rc, 0, err)
        return out

    def test_default_window_width_20_is_ten_ns_a_column(self):
        self.assertEqual(self.draw("--width", "20"), "\n".join([
            "timeline demo: window 100..300 ns, 14 events kept, 6 overwritten, 10.0 ns per column",
            "main   |.###rrrrrrrrr.##....|",
            "worker |????####sssss...####|",
            "#2     |       .####        |",
            TL_LEGEND,
            "riverflows: 3 shown, 0 left out",
            ""]))

    def test_width_10_gives_ties_that_go_to_the_later_state(self):
        # A 20 ns column: main has 10 ns queued then 10 ns running in the first (running wins), 10 ns blocked then 10 ns queued
        # in the seventh (queued wins); late has 10 ns not started then 10 ns queued in the fourth (queued wins).
        self.assertEqual(self.draw("--width", "10"), "\n".join([
            "timeline demo: window 100..300 ns, 14 events kept, 6 overwritten, 20.0 ns per column",
            "main   |##rrrr.#..|",
            "worker |??##ss..##|",
            "#2     |   .##    |",
            TL_LEGEND,
            "riverflows: 3 shown, 0 left out",
            ""]))

    def test_a_window_starts_from_the_state_the_events_before_it_left(self):
        self.assertEqual(self.draw("--from", "150", "--to", "250", "--width", "10"), "\n".join([
            "timeline demo: window 150..250 ns, 14 events kept, 6 overwritten, 10.0 ns per column",
            "main   |rrrrrrrr.#|",
            "worker |###sssss..|",
            "#2     |  .####   |",
            TL_LEGEND,
            "riverflows: 3 shown, 0 left out",
            ""]))

    def test_columns_that_do_not_fall_on_events(self):
        self.assertEqual(self.draw("--from", "105", "--to", "255", "--width", "10"), "\n".join([
            "timeline demo: window 105..255 ns, 14 events kept, 6 overwritten, 15.0 ns per column",
            "main   |##rrrrrr.#|",
            "worker |??###sss..|",
            "#2     |    .###  |",
            TL_LEGEND,
            "riverflows: 3 shown, 0 left out",
            ""]))

    def test_no_question_marks_when_nothing_was_overwritten(self):
        write_json(self.path, timeline_profile(dropped=0))
        out = self.draw("--width", "20")
        self.assertIn("worker |    ####sssss...####|", out)
        self.assertNotIn("?", out.split("legend:")[0])
        self.assertIn("14 events kept, 0 overwritten", out)

    def test_task_selects_rows_and_the_footer_counts_the_rest(self):
        out = self.draw("--width", "20", "--task", "1", "2")
        self.assertEqual(out.splitlines()[1:3], ["worker |????####sssss...####|", "#2     |       .####        |"])
        self.assertTrue(out.endswith("riverflows: 2 shown, 1 left out\n"))
        out = self.draw("--width", "20", "--task", "9")
        self.assertTrue(out.endswith("riverflows: 0 shown, 3 left out\n"))

    def test_rows_keeps_the_first_riverflows_by_first_event(self):
        out = self.draw("--width", "20", "--rows", "2")
        lines = out.splitlines()
        self.assertEqual([l.split("|")[0].strip() for l in lines[1:3]], ["main", "worker"])
        self.assertTrue(out.endswith("riverflows: 2 shown, 1 left out\n"))

    def test_the_real_fixture_draws_rows_of_exactly_the_width(self):
        tl = load_json(TIMELINE)["timeline"]
        self.assertGreaterEqual(tl["kept"], 20)
        for width in (80, 37, 200):
            out = self.draw("--width", str(width), path=TIMELINE)
            lines = out.splitlines()
            rows = [l for l in lines if re.match(r"^.* \|[^|]*\|$", l)]
            self.assertEqual(len(rows), 4, out)   # main, scratch_chan, produce, consume
            for l in rows:
                self.assertEqual(len(l.rsplit("|", 2)[1]), width, l)
            self.assertIn(TL_LEGEND, lines)
            self.assertTrue(lines[0].startswith("timeline "), lines[0])
            self.assertEqual(lines[-1], "riverflows: 4 shown, 0 left out")
            body = "".join(l.rsplit("|", 2)[1] for l in rows)
            self.assertTrue(set(body) <= set("#.rsjf? "), set(body))
            self.assertIn("#", body)
            self.assertIn("r", body)

    def test_a_profile_without_a_timeline_says_so(self):
        rc, _, err = run("timeline", BASIC)
        self.assertEqual(rc, 1)
        self.assertIn("no timeline in this profile", err)

    def test_bad_options_are_usage_errors(self):
        for args in (("--width", "0"), ("--rows", "0"), ("--from", "200", "--to", "100"), ("--width", "x")):
            rc, _, _ = run("timeline", self.path, *args)
            self.assertEqual(rc, 1, args)

    def _bad(self, mutate, expect):
        prof = timeline_profile()
        mutate(prof["timeline"])
        write_json(self.path, prof)
        for cmd in (("timeline", self.path), ("top", self.path), ("html", self.path, "-o", os.path.join(self.tmp, "x.html"))):
            rc, _, err = run(*cmd)
            self.assertEqual(rc, 2, "%s: %s" % (cmd[0], err))
            self.assertIn(expect, err)

    def test_a_decreasing_time_is_rejected(self):
        self._bad(lambda t: t["events"][5].__setitem__(0, 10), "timeline.events[5] goes back in time")

    def test_a_code_outside_0_to_8_is_rejected(self):
        self._bad(lambda t: t["events"][2].__setitem__(2, 9), "timeline.events[2] has code 9")

    def test_kept_must_equal_the_length_of_events(self):
        self._bad(lambda t: t.update(kept=13, total=19, dropped=6), "timeline.kept is 13 but events has 14 entries")

    def test_total_must_not_be_less_than_kept(self):
        self._bad(lambda t: t.update(total=10, dropped=0), "timeline.total 10 is less than kept 14")

    def test_a_time_must_be_an_integer(self):
        self._bad(lambda t: t["events"][1].__setitem__(0, 110.5), "timeline.events[1] holds a non-integer")

    def test_dropped_must_be_total_minus_kept(self):
        self._bad(lambda t: t.update(dropped=1), "timeline.dropped is 1, expected total - kept = 6")

    def test_html_diff_and_top_ignore_a_timeline_key(self):
        out = os.path.join(self.tmp, "x.html")
        for cmd in (("html", TIMELINE, "-o", out), ("diff", TIMELINE, TIMELINE), ("top", TIMELINE), ("top", "--block", TIMELINE)):
            rc, _, err = run(*cmd)
            self.assertEqual(rc, 0, "%s: %s" % (cmd[0], err))
        with open(out, encoding="utf-8") as f:
            self.assertNotIn('"timeline"', f.read())


LIVE_KEYS = os.path.join(FIX, "live_keys.json")   # hand-written (lane 403): samples with t -2, -1 and 3 in the three tables, and the live run keys

# A stand-in for a profile build: it catches SIGUSR1 and, with a second argument, writes the fixture as snapshot number 1, 2, ... to
# that path (a temporary name, then a rename, as runtime/rt_sample.h does). Without it the signal is caught and nothing is written.
STUB = r"""
import json, os, signal, sys, time
fixture, out, n = (sys.argv + [None, None])[1:3] + [0]
def on_usr1(*a):
    global n
    if out is None:
        return
    n += 1
    d = json.load(open(fixture))
    d["run"]["snapshots"] = n
    with open(out + ".tmp", "w") as f:
        json.dump(d, f)
    os.replace(out + ".tmp", out)
signal.signal(signal.SIGUSR1, on_usr1)
print("ready", flush=True)
time.sleep(120)
"""


def load_prof_module():
    import importlib.util
    spec = importlib.util.spec_from_file_location("prof_under_test", TOOL)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class NoRiverflowKeyTests(unittest.TestCase):
    """B-1153 (lane 403): -2 is a sample with no running riverflow, -1 a riverflow numbered 8192 or more."""

    def test_riverflow_grouping_names_both_keys_in_every_table(self):
        for opt in ("--cpu", "--wall", "--heap"):
            rc, out, err = run("top", LIVE_KEYS, opt, "--riverflows")
            self.assertEqual(rc, 0, err)
            self.assertIn("(no riverflow)", out, opt)
            self.assertIn("(riverflows past 8191)", out, opt)
            self.assertIn("#3 worker", out, opt)
            self.assertNotIn("#-2", out, opt)
            self.assertNotIn("#-1", out.split("riverflows (from the profile run table)")[0], opt)

    def test_the_two_keys_have_their_own_rows(self):
        rc, out, _ = run("top", LIVE_KEYS, "--wall", "--by", "riverflow")
        rows = {}
        for line in out.splitlines():
            m = re.match(r"^\s*(\d+)\s+[\d.]+%\s+\d+\s+[\d.]+%\s{2}(.*?)\s{2,}", line)
            if m:
                rows[m.group(2)] = int(m.group(1))
        self.assertEqual(rows.get("(no riverflow)"), 4)
        self.assertEqual(rows.get("(riverflows past 8191)"), 1)

    def test_a_profile_from_before_the_change_still_loads(self):
        # Before lane 403 a sample with no running riverflow also had t -1: the two cannot be told apart and both show as past the table.
        prof = base_profile()
        prof["cpu"][0]["t"] = -1
        tmp = tempfile.mkdtemp(prefix="prof-old-")
        try:
            path = os.path.join(tmp, "old.json")
            write_json(path, prof)
            rc, out, err = run("top", path, "--riverflows")
            self.assertEqual(rc, 0, err)
            self.assertIn("(riverflows past 8191)", out)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_the_other_commands_read_the_fixture(self):
        tmp = tempfile.mkdtemp(prefix="prof-keys-")
        try:
            for cmd in (("tree",), ("flame",), ("export", "--folded", "-o", os.path.join(tmp, "x.folded"))):
                rc, _, err = run(cmd[0], LIVE_KEYS, *cmd[1:])
                self.assertEqual(rc, 0, "%s: %s" % (cmd[0], err))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class LiveRunKeyTests(unittest.TestCase):
    """validate checks run.snapshots, run.final and run.atomic when present (lane 403)."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-livekeys-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _run_with(self, **kw):
        prof = load_json(LIVE_KEYS)
        prof["run"].update(kw)
        path = os.path.join(self.tmp, "p.json")
        write_json(path, prof)
        return run("top", path)

    def test_the_fixture_is_valid(self):
        rc, _, err = run("top", LIVE_KEYS)
        self.assertEqual(rc, 0, err)

    def test_a_profile_without_the_keys_is_valid(self):
        rc, _, err = run("top", BASIC)
        self.assertEqual(rc, 0, err)

    def test_bad_values_are_rejected(self):
        for kw, expect in (({"snapshots": -1}, "run.snapshots"), ({"snapshots": True}, "run.snapshots"), ({"snapshots": 1.5}, "run.snapshots"),
                           ({"final": "yes"}, "run.final"), ({"final": 1}, "run.final"), ({"atomic": 0}, "run.atomic")):
            rc, _, err = self._run_with(**kw)
            self.assertEqual(rc, 2, "%s: %s" % (kw, err))
            self.assertIn(expect, err)
        rc, _, err = self._run_with(snapshots=0, final=True, atomic=False)
        self.assertEqual(rc, 0, err)


class LiveTests(unittest.TestCase):
    """`prof.py live PID` (B-901, lane 403), against stand-in processes: a real profile build is in prototype/tests/profile_live.rs."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-live-")
        self.procs = []

    def tearDown(self):
        for p in self.procs:
            p.kill()
            p.wait()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def stub(self, out=None, env=None, cwd=None):
        args = [sys.executable, "-I", "-c", STUB]
        if out is not None:
            args += [LIVE_KEYS, out]
        e = dict(os.environ)
        e.pop("CAIMAN_PROF_OUT", None)
        e.setdefault("CAIMAN_PROF", "cpu")
        e.update(env or {})
        p = subprocess.Popen(args, stdout=subprocess.PIPE, text=True, env=e, cwd=cwd)
        self.procs.append(p)
        self.assertEqual(p.stdout.readline().strip(), "ready")   # a blocking read: the handler is installed after this line
        return p

    def snapshots(self, path):
        return load_json(path)["run"]["snapshots"]

    def test_live_signals_waits_and_prints_the_table(self):
        out = os.path.join(self.tmp, "p.json")
        p = self.stub(out)
        rc, so, se = run("live", p.pid, "--file", out, "--timeout", "10")
        self.assertEqual(rc, 0, se)
        self.assertIn("live_keys", so.splitlines()[0])
        self.assertIn("cpu:samples", so.splitlines()[0])
        self.assertEqual(self.snapshots(out), 1)
        rc, so, se = run("live", p.pid, "--file", out, "--timeout", "10")
        self.assertEqual(rc, 0, se)
        self.assertEqual(self.snapshots(out), 2)
        rc, so, se = run("live", p.pid, "--file", out, "--wall", "-n", "1")
        self.assertEqual(rc, 0, se)
        self.assertIn("wall:samples", so.splitlines()[0])
        self.assertEqual(self.snapshots(out), 3)
        rc, so, se = run("live", p.pid, "--file", out, "--heap", "--by", "riverflow")
        self.assertEqual(rc, 0, se)
        self.assertIn("heap:inuse_space", so.splitlines()[0])
        self.assertIn("riverflow", so)
        self.assertIsNone(p.poll())

    def test_live_takes_the_path_from_the_environment_of_the_program(self):
        out = os.path.join(self.tmp, "env.json")
        p = self.stub(out, env={"CAIMAN_PROF_OUT": out})
        rc, so, se = run("live", p.pid, "--timeout", "10")
        self.assertEqual(rc, 0, se)
        self.assertEqual(self.snapshots(out), 1)

    def test_live_takes_the_default_path_from_the_cwd_of_the_program(self):
        out = os.path.join(self.tmp, "caiman.prof.json")
        p = self.stub(out, cwd=self.tmp)
        rc, so, se = run("live", p.pid, "--timeout", "10")
        self.assertEqual(rc, 0, se)
        self.assertEqual(self.snapshots(out), 1)

    def test_live_is_not_fooled_by_a_file_of_an_older_run(self):
        out = os.path.join(self.tmp, "p.json")
        old = load_json(LIVE_KEYS)
        old["run"]["snapshots"] = 9
        write_json(out, old)
        p = self.stub(out)
        rc, so, se = run("live", p.pid, "--file", out, "--timeout", "10")
        self.assertEqual(rc, 0, se)
        self.assertEqual(self.snapshots(out), 1)

    def test_live_times_out_when_no_snapshot_comes(self):
        out = os.path.join(self.tmp, "p.json")
        p = self.stub()   # catches SIGUSR1 and writes nothing
        t0 = time.monotonic()
        rc, so, se = run("live", p.pid, "--file", out, "--timeout", "1")
        dt = time.monotonic() - t0
        self.assertEqual(rc, 1, se)
        self.assertGreaterEqual(dt, 1.0)
        self.assertLess(dt, 8.0)
        self.assertIn("no new snapshot", se)
        self.assertIn("non-yielding", se)
        self.assertEqual(so, "")
        self.assertIsNone(p.poll())

    def test_wait_for_snapshot_with_a_stub_file_and_no_process(self):
        mod = load_prof_module()
        path = os.path.join(self.tmp, "p.json")
        self.assertEqual(mod.snapshot_state(path), (0, None))   # absent: 0 snapshots, no identity
        t0 = time.monotonic()
        self.assertIsNone(mod.wait_for_snapshot(path, (0, None), 0.3, 0.02))
        self.assertGreaterEqual(time.monotonic() - t0, 0.3)
        write_json(path, load_json(LIVE_KEYS))
        before = mod.snapshot_state(path)
        self.assertEqual(before[0], 2)
        self.assertIsNone(mod.wait_for_snapshot(path, before, 0.2, 0.02))
        newer = load_json(LIVE_KEYS)
        newer["run"]["snapshots"] = 3
        write_json(path, newer)
        self.assertEqual(mod.wait_for_snapshot(path, before, 0.2, 0.02), 3)
        # a half-written file is not a snapshot
        with open(path, "w") as f:
            f.write('{"format": "caiman')
        self.assertIsNone(mod.wait_for_snapshot(path, before, 0.2, 0.02))

    def test_live_never_signals_a_process_that_does_not_catch_sigusr1(self):
        sleeper = subprocess.Popen(["sleep", "30"])
        self.procs.append(sleeper)
        rc, so, se = run("live", sleeper.pid, "--timeout", "2")
        self.assertEqual(rc, 1)
        self.assertIn("does not catch SIGUSR1", se)
        self.assertIn("not a profile build", se)
        self.assertIsNone(sleeper.poll())   # SIGUSR1 would have ended it

    def test_live_refuses_pid_one_and_below_and_a_pid_that_does_not_exist(self):
        for pid in ("1", "0", "-7"):
            rc, so, se = run("live", pid)
            self.assertEqual(rc, 1, pid)
            self.assertIn("refus", se, pid)
        gone = subprocess.Popen(["true"])
        gone.wait()
        rc, so, se = run("live", gone.pid)
        self.assertEqual(rc, 1)
        self.assertIn("no process", se)

    def test_live_refuses_sigusr1_handler_without_caiman_prof(self):
        e = dict(os.environ)
        e.pop("CAIMAN_PROF", None)
        e.pop("CAIMAN_PROF_OUT", None)
        p = subprocess.Popen([sys.executable, "-I", "-c", STUB], stdout=subprocess.PIPE, text=True, env=e)
        self.procs.append(p)
        self.assertEqual(p.stdout.readline().strip(), "ready")
        rc, so, se = run("live", p.pid, "--timeout", "2")
        self.assertEqual(rc, 1)
        self.assertEqual(len(se.strip().splitlines()), 1, se)
        self.assertIn("CAIMAN_PROF", se)
        self.assertIsNone(p.poll())


class LiveProcessGuardTests(unittest.TestCase):
    """B-1649: prof.py live requires CAIMAN_PROF in /proc/<pid>/environ or a profile marker before sending SIGUSR1."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-guard-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _stub_proc(self, pid, sigcgt_hex="0000000000000200", env_items=(), exe_symbols=None, omit_environ=False):
        pdir = os.path.join(self.tmp, "proc", str(pid))
        os.makedirs(pdir, exist_ok=True)
        with open(os.path.join(pdir, "status"), "w", encoding="utf-8") as f:
            f.write("Name:\tstub\nSigCgt:\t%s\n" % sigcgt_hex)
        if not omit_environ:
            with open(os.path.join(pdir, "environ"), "wb") as f:
                f.write(b"\0".join(x.encode("utf-8") for x in env_items) + (b"\0" if env_items else b""))
        if exe_symbols is not None:
            build_synthetic_elf(os.path.join(pdir, "exe"), exe_symbols)
        return os.path.join(self.tmp, "proc")

    def _run_cmd_live(self, mod, pid, proc_root, out_path, kills=None):
        import types
        if kills is None:
            kills = []
        orig_kill = os.kill
        orig_platform = mod.sys.platform
        os.kill = lambda target_pid, sig: kills.append((target_pid, sig))
        mod.sys.platform = "linux"
        args = types.SimpleNamespace(
            pid=pid, file=out_path, timeout=0.05, cpu=False, wall=False, block=False,
            block_count=False, heap=False, alloc_objects=False, alloc_space=False,
            inuse_objects=False, inuse_space=False, by="function", riverflows=False, n=20, binary=None,
            proc_root=proc_root,
        )
        try:
            mod.cmd_live(args)
        finally:
            os.kill = orig_kill
            mod.sys.platform = orig_platform
        return kills

    def test_refuses_sigusr1_handler_without_caiman_prof_or_marker_in_one_line_no_signal(self):
        mod = load_prof_module()
        proc_root = self._stub_proc(4242, env_items=["PATH=/usr/bin", "HOME=/tmp"])
        out_path = os.path.join(self.tmp, "prof.json")
        kills = []
        with self.assertRaises(mod.UsageError) as ctx:
            self._run_cmd_live(mod, 4242, proc_root, out_path, kills=kills)
        msg = str(ctx.exception)
        self.assertEqual(len(msg.splitlines()), 1, msg)
        self.assertIn("CAIMAN_PROF", msg)
        self.assertEqual(kills, [])

    def test_refuses_empty_caiman_prof_and_non_marker_elf(self):
        mod = load_prof_module()
        proc_root = self._stub_proc(4243, env_items=["CAIMAN_PROF="], exe_symbols=[("main", 0x1000, 16, 2)])
        out_path = os.path.join(self.tmp, "prof.json")
        kills = []
        with self.assertRaises(mod.UsageError) as ctx:
            self._run_cmd_live(mod, 4243, proc_root, out_path, kills=kills)
        self.assertEqual(len(str(ctx.exception).splitlines()), 1)
        self.assertIn("CAIMAN_PROF", str(ctx.exception))
        self.assertEqual(kills, [])

    def test_refuses_unreadable_environ_without_marker(self):
        mod = load_prof_module()
        proc_root = self._stub_proc(4244, omit_environ=True)
        out_path = os.path.join(self.tmp, "prof.json")
        kills = []
        with self.assertRaises(mod.UsageError) as ctx:
            self._run_cmd_live(mod, 4244, proc_root, out_path, kills=kills)
        self.assertEqual(len(str(ctx.exception).splitlines()), 1)
        self.assertIn("CAIMAN_PROF", str(ctx.exception))
        self.assertEqual(kills, [])

    def test_accepts_caiman_prof_in_environ_and_signals(self):
        import signal
        mod = load_prof_module()
        proc_root = self._stub_proc(4245, env_items=["CAIMAN_PROF=cpu"])
        out_path = os.path.join(self.tmp, "prof.json")
        kills = []
        with self.assertRaises(mod.UsageError) as ctx:
            self._run_cmd_live(mod, 4245, proc_root, out_path, kills=kills)
        self.assertIn("no new snapshot", str(ctx.exception))
        self.assertEqual(kills, [(4245, signal.SIGUSR1)])

    def test_accepts_rt_prof_anchor_marker_without_environ_and_signals(self):
        import signal
        mod = load_prof_module()
        proc_root = self._stub_proc(4246, env_items=["PATH=/usr/bin"], exe_symbols=[("rt_prof_anchor", 0x1000, 16, 1)])
        out_path = os.path.join(self.tmp, "prof.json")
        kills = []
        with self.assertRaises(mod.UsageError) as ctx:
            self._run_cmd_live(mod, 4246, proc_root, out_path, kills=kills)
        self.assertIn("no new snapshot", str(ctx.exception))
        self.assertEqual(kills, [(4246, signal.SIGUSR1)])


class LiveTimeoutTests(unittest.TestCase):
    """B-1651: prof.py live snapshot timeout via --timeout or CAIMAN_PROF_LIVE_TIMEOUT, keeping LIVE_WAIT_S = 10.0."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-timeout-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_default_and_custom_timeout_resolution(self):
        mod = load_prof_module()
        self.assertEqual(mod.LIVE_WAIT_S, 10.0)
        self.assertEqual(mod.resolve_live_timeout(None, {}), 10.0)
        self.assertEqual(mod.resolve_live_timeout(None, {mod.LIVE_TIMEOUT_ENV: ""}), 10.0)
        self.assertEqual(mod.resolve_live_timeout(None, {mod.LIVE_TIMEOUT_ENV: "25.5"}), 25.5)
        self.assertEqual(mod.resolve_live_timeout(3.0, {mod.LIVE_TIMEOUT_ENV: "25.5"}), 3.0)
        args = mod.build_parser().parse_args(["live", "42"])
        self.assertIsNone(args.timeout)
        args_custom = mod.build_parser().parse_args(["live", "42", "--timeout", "18.5"])
        self.assertEqual(args_custom.timeout, 18.5)

    def test_invalid_timeouts_rejected_by_resolver_and_cli_before_signalling(self):
        import types
        mod = load_prof_module()
        for bad in (0, 0.0, -1, -0.5, float("nan"), float("inf")):
            with self.assertRaises(mod.UsageError):
                mod.resolve_live_timeout(bad, {})
        for bad_env in ("0", "-3", "abc", "nan", "inf"):
            with self.assertRaises(mod.UsageError):
                mod.resolve_live_timeout(None, {mod.LIVE_TIMEOUT_ENV: bad_env})

        # Verify cmd_live refuses invalid timeout before touching os.kill even on a valid stub /proc profile process.
        pdir = os.path.join(self.tmp, "proc", "4250")
        os.makedirs(pdir, exist_ok=True)
        with open(os.path.join(pdir, "status"), "w", encoding="utf-8") as f:
            f.write("Name:\tstub\nSigCgt:\t0000000000000200\n")
        with open(os.path.join(pdir, "environ"), "wb") as f:
            f.write(b"CAIMAN_PROF=cpu\0")
        kills = []
        orig_kill = os.kill
        orig_platform = mod.sys.platform
        os.kill = lambda p, s: kills.append((p, s))
        mod.sys.platform = "linux"
        try:
            args = types.SimpleNamespace(
                pid=4250, file=os.path.join(self.tmp, "p.json"), timeout=0.0, cpu=False, wall=False,
                block=False, block_count=False, heap=False, alloc_objects=False, alloc_space=False,
                inuse_objects=False, inuse_space=False, by="function", riverflows=False, n=20,
                binary=None, proc_root=os.path.join(self.tmp, "proc"),
            )
            with self.assertRaises(mod.UsageError):
                mod.cmd_live(args)
        finally:
            os.kill = orig_kill
            mod.sys.platform = orig_platform
        self.assertEqual(kills, [])

        # CLI invocation exits 1 cleanly on non-positive or invalid --timeout or env var.
        for cli_args in (["live", "4250", "--timeout", "0"], ["live", "4250", "--timeout", "-2"],
                         ["live", "4250", "--timeout", "abc"], ["live", "4250", "--timeout", "nan"]):
            rc, _, se = run(*cli_args)
            self.assertEqual(rc, 1, cli_args)
            self.assertNotIn("Traceback", se)
        for bad_env in ("0", "-2", "abc"):
            env = dict(os.environ)
            env[mod.LIVE_TIMEOUT_ENV] = bad_env
            p = subprocess.run([sys.executable, "-I", TOOL, "live", "4250"],
                               capture_output=True, text=True, env=env, timeout=60)
            self.assertEqual(p.returncode, 1, bad_env)
            self.assertIn(mod.LIVE_TIMEOUT_ENV, p.stderr)
            self.assertNotIn("Traceback", p.stderr)


class MalformedTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prof-bad-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _bad(self, mutate, expect="invalid profile"):
        prof = base_profile()
        mutate(prof)
        path = os.path.join(self.tmp, "bad.json")
        write_json(path, prof)
        for cmd in (("top", path), ("html", path, "-o", os.path.join(self.tmp, "x.html"))):
            rc, _, err = run(*cmd)
            self.assertEqual(rc, 2, "%s: %s" % (cmd[0], err))
            self.assertIn(expect, err)

    def test_timing_must_be_boolean(self):
        self._bad(lambda p: p["run"].update(timing="no"), expect="run.timing must be a boolean")

    def test_timing_false_hides_unmeasured_columns(self):
        prof = base_profile()
        prof["run"]["timing"] = False
        path = os.path.join(self.tmp, "untimed.json")
        write_json(path, prof)
        rc, out, err = run("top", "--wall", "--riverflows", path)
        self.assertEqual(rc, 0, err)
        self.assertIn("run_ns and queue_wait were not measured", out)
        self.assertNotIn("run_ns_max", out)
        self.assertNotIn("queue_wait_ns_max", out)

    def test_wrong_format(self):
        self._bad(lambda p: p.update(format="pprof"))

    def test_wrong_version(self):
        self._bad(lambda p: p.update(version=2))

    def test_sample_refers_to_missing_function(self):
        self._bad(lambda p: p["cpu"][0]["s"].append(99))

    def test_negative_count(self):
        self._bad(lambda p: p["cpu"][0].update(n=-1))

    def test_heap_value_missing(self):
        self._bad(lambda p: p["heap"]["samples"][0].pop("inuse_space"))

    def test_duplicate_function_id(self):
        self._bad(lambda p: p["functions"].append(dict(p["functions"][0])))

    def test_not_json(self):
        path = os.path.join(self.tmp, "junk.json")
        with open(path, "w", encoding="utf-8") as f:
            f.write("{not json")
        rc, _, err = run("top", path)
        self.assertEqual(rc, 2)
        self.assertIn("not JSON", err)

    def test_bad_pc_is_rejected(self):
        self._bad(lambda p: p["cpu"][0].update(pc=["zz"]))

    def test_missing_file_and_usage_exit_one(self):
        rc, _, err = run("top", os.path.join(self.tmp, "absent.json"))
        self.assertEqual(rc, 1)
        rc, _, _ = run("top")
        self.assertEqual(rc, 1)
        rc, _, _ = run("nosuchcommand")
        self.assertEqual(rc, 1)


if __name__ == "__main__":
    unittest.main(verbosity=1)
