#!/usr/bin/env python3
"""Project graph v1 (docs/design/GRAPH_DESIGN.md section 4, DECISIONS 103.9): a join layer over the producers that already exist.
Standard library only; no database; `graph.json` is rebuilt from committed inputs and is not tracked.

  graph.py build [--out graph.json]       join the inputs into graph.json (deterministic: same inputs, same bytes)
  graph.py q tune --workload cg-produce [--build B] [--alloc] [--no-baseline] [--top N]
  graph.py q diff --from A --to B [--kind piece|site|bench] [--workload W] [--threshold PCT]   (bench: A and B are bench/results/*.json names)
  graph.py q piece ID                      every edge of a piece, each with its provenance tag
  graph.py q blast ID                      callers (static), workloads, tests, package and sites that a change touches
  graph.py q tests ID                      tests by kind; edges labelled name or measured, listed or only scanned
  graph.py q decisions ID                  decisions, lanes, predictions whose text names the piece
  graph.py derive                          hot= and tests= as the graph derives them, against the hand fields
  graph.py refresh --label L [--tree DIR]  write bench/sites/L and bench/contexts/L from the compiler (needs a built caiman-proto)
Every query takes --json, --root DIR (a tree with the same layout; the tests use fixtures) and --force (answer even
when the inputs of a build disagree on its source commit).

Inputs (all committed, all with provenance per DECISIONS 73.1; a file without it is rejected):
  CORE_MAP.json                          pieces and their hand fields (tools/core_map.py)
  bench/profiles/<build>/<workload>.callgrind.json   self cost and call records (bench/callgrind_run.py)
  bench/sites/<build>/<program>.sites.json           `--emit-allocs --json` (graph.py refresh)
  bench/contexts/<build>/<program>.contexts.json     `--emit-contexts --json` (graph.py refresh)
  bench/alloc/**.json                    caiman-alloc-report/1 (bench/alloc_run.py, bench/alloc_kernels.py)
  tools/graph_builds.tsv, tools/graph_renames.tsv    the build list and the rename list (hand written, short)
  DECISIONS.md, lanes/, bench/primitives/predictions.json, prototype/tests/std (test scan)
Edge provenance: compiler (calls, allocates_at, in_package, depends), measured (reaches, measured_call, site_count,
baseline), name (tested_by, mentions: matched on identifiers, never gating)."""
import argparse, glob, hashlib, json, os, re, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
sys.path.insert(0, HERE)
SCHEMA = "caiman-graph/1"
PROV_REQUIRED = ["compiler_commit", "date"]
PROV_MEASURED = ["flags", "host"]
C_SUFFIX = re.compile(r"(\.(constprop|isra|part|lto_priv)\.\d+|\.cold)+$")
TOKEN = re.compile(r"[A-Za-z_][A-Za-z0-9_.\-]*")
RULE = re.compile(r"R-[A-Z]+-\d+")


# ------------------------------------------------------------------ inputs

def jload(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        h.update(f.read())
    return h.hexdigest()[:16]


def input_files(root):
    pats = ["CORE_MAP.json", "bench/core_baselines.json", "bench/results/*.json", "bench/profiles/*/*.callgrind.json", "bench/sites/*/*.sites.json",
            "bench/contexts/*/*.contexts.json", "bench/alloc/*.json", "bench/alloc/*/*.json", "tools/graph_builds.tsv",
            "tools/graph_renames.tsv", "DECISIONS.md", "bench/primitives/predictions.json", "lanes/queue/*.md",
            "lanes/done/*.md", "docs/spec/CORE_CALCULUS.md"]
    out = []
    for p in pats:
        out += glob.glob(os.path.join(root, p))
    return sorted(set(out))


def digest(root):
    h = hashlib.sha256()
    h.update(sha(os.path.abspath(__file__)).encode())   # a new version of this tool rebuilds the cached graph
    for f in input_files(root):
        h.update(os.path.relpath(f, root).encode() + b"\0" + sha(f).encode() + b"\0")
    return h.hexdigest()[:16]


def read_tsv(path):
    rows = []
    for line in read(path).splitlines():
        if line.strip() and not line.startswith("#"):
            rows.append(line.split("\t"))
    return rows


def load_renames(path):
    """old id -> new id, chains followed (a cycle stops at the first repeat)."""
    raw = {r[0]: r[1] for r in read_tsv(path) if len(r) >= 2}
    out = {}
    for old in raw:
        seen, cur = {old}, raw[old]
        while cur in raw and raw[cur] not in seen:
            seen.add(cur)
            cur = raw[cur]
        out[old] = cur
    return out


# ------------------------------------------------------------------ build

class G:
    def __init__(self):
        self.nodes = {}
        self.edges = {}      # key -> edge
        self.errors = []
        self.notes = []

    def node(self, nid, typ, **kw):
        n = self.nodes.setdefault(nid, {"type": typ})
        n.update({k: v for k, v in kw.items() if v is not None})
        return n

    def edge(self, typ, a, b, prov, **kw):
        """One edge per (type, from, to, key attrs); `builds` lists merge."""
        keyattrs = {k: kw.pop(k) for k in ("workload", "build") if k in kw}
        key = (typ, a, b, tuple(sorted(keyattrs.items())))
        e = self.edges.get(key)
        if e is None:
            e = {"type": typ, "from": a, "to": b, "prov": prov}
            e.update(keyattrs)
            self.edges[key] = e
        for k, v in kw.items():
            if k == "builds":
                e["builds"] = sorted(set(e.get("builds", [])) | set(v))
            else:
                e[k] = v
        return e


def check_prov(g, path, prov, measured):
    need = PROV_REQUIRED + (PROV_MEASURED if measured else [])
    miss = [k for k in need if not prov.get(k)]
    if measured and not any(prov.get(k) for k in ("broker_sha256", "binary_sha256", "c_sha256")):
        miss.append("broker_sha256|binary_sha256|c_sha256")
    if miss:
        g.errors.append("%s: provenance missing %s (DECISIONS 73.1)" % (path, ", ".join(miss)))
        return False
    return True


def stale_commit(root, have, row):
    """True when commit `have` is a strict ancestor of commit `row` in the repository at root; False when they are equal or git cannot tell."""
    if have.startswith(row) or row.startswith(have):
        return False
    try:
        r = subprocess.run(["git", "-C", root, "merge-base", "--is-ancestor", have, row], capture_output=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return False
    return r.returncode == 0


def build_graph(root, renames_path=None):
    g = G()
    renames = load_renames(renames_path or os.path.join(root, "tools/graph_renames.tsv"))
    ren = lambda i: renames.get(i, i)

    # builds (hand list) ---------------------------------------------------
    order = []
    for r in read_tsv(os.path.join(root, "tools/graph_builds.tsv")):
        label = r[0]
        order.append(label)
        g.node("build:" + label, "build", label=label, source_commit=r[1] if len(r) > 1 else "", programs=r[2] if len(r) > 2 else "",
               note=r[3] if len(r) > 3 else "", order=len(order) - 1, sources=[], compilers=[])
    srcs = {}

    def see_build(label, prov, path):
        nid = "build:" + label
        if nid not in g.nodes:
            order.append(label)
            g.node(nid, "build", label=label, source_commit="", programs="", note="not in tools/graph_builds.tsv", order=len(order) - 1, sources=[], compilers=[])
        s = prov.get("source_commit") or prov.get("compiler_commit")
        srcs.setdefault(label, {}).setdefault(s, []).append(os.path.relpath(path, root))
        c = g.nodes[nid]["compilers"]
        if prov.get("compiler_commit") and prov["compiler_commit"] not in c:
            c.append(prov["compiler_commit"])

    def check_fresh(rel, label, prov):
        """B-518: an input older than the source commit of its row in graph_builds.tsv is stale."""
        row, have = g.nodes.get("build:" + label, {}).get("source_commit"), prov.get("source_commit")
        if row and have and stale_commit(root, have, row):
            g.errors.append("%s: stale, built from source commit %s which is older than %s of build %s in tools/graph_builds.tsv (run graph.py refresh --label %s)"
                            % (rel, have, row, label, label))

    # pieces (CORE_MAP.json) ----------------------------------------------
    core = jload(os.path.join(root, "CORE_MAP.json")) if os.path.isfile(os.path.join(root, "CORE_MAP.json")) else {"pieces": []}
    fn_index = {}
    for p in core["pieces"]:
        pid = p["id"]
        g.node(pid, "piece", layer=p["layer"], area=p["area"], fn=p["fn"], file=p["file"], line=p["line"], alloc=p["alloc"], cost=p["cost"],
               syscalls=p["syscalls"], tune=p["tune"], hand_hot=p["hot"], hand_tests=p["tests"], baseline=p["baseline"], core=True)
        fn_index.setdefault(p["fn"], []).append(pid)
        pk = "pkg:" + p["layer"]
        g.node(pk, "package")
        g.edge("in_package", pid, pk, "name")
        b = p.get("baseline") or {}
        if "instr" in b and b.get("bench"):
            # lane 049: a baseline written by `core_map.py baselines` names its bench row (a `bench` node, id file:line)
            bid = "bench:" + b["bench"]
            g.node(bid, "bench", unit=b["bench"], per=b.get("per"), instr=b["instr"], commit=b.get("commit"), metric_source=b.get("metric_source"))
            g.edge("baseline", pid, bid, "measured", instr=b["instr"], per=b.get("per"), date=b.get("date"))
        elif "instr" in b:
            g.edge("baseline", pid, "build:" + str(b.get("commit")), "measured", instr=b["instr"], per=b.get("per"), date=b.get("date"))
    # bench results (lane 049, caiman-bench/1): one `benchrun` node per results file, one `bench` node per row (id file:line)
    for path in sorted(glob.glob(os.path.join(root, "bench/results/*.json"))):
        res = jload(path)
        if res.get("schema") != "caiman-bench/1":
            continue
        prov = res.get("provenance") or {}
        if not check_prov(g, path, prov, False):
            continue
        label = os.path.splitext(os.path.basename(path))[0]
        rid = "benchrun:" + label
        g.node(rid, "benchrun", label=label, compiler_commit=prov.get("compiler_commit"), date=prov.get("date"), host=prov.get("host"), gcc=prov.get("gcc"),
               flags=prov.get("flags"), build_profile=prov.get("build_profile"))
        for r in res.get("rows", []):
            pc = r.get("per_call") or {}
            if r.get("verdict") != "pass" or pc.get("instr") is None:
                continue
            bid = "bench:" + r["unit"]
            g.node(bid, "bench", unit=r["unit"], per=r.get("name"), function=(r.get("reached") or [None])[0])
            g.edge("bench_result", rid, bid, "measured", instr=pc["instr"], n=r.get("n"), metric_source=r.get("metric_source"), flags=r.get("flags"))
    for fn, ids in list(fn_index.items()):
        if len(ids) > 1:
            g.notes.append("function name %s is shared by %d core pieces (%s); rows by name resolve to the runtime one" % (fn, len(ids), ", ".join(sorted(ids))))
    # renames: old function name -> new id (for older profiles)
    alias = {}
    for old, new in renames.items():
        alias[old.split(".")[-1]] = new

    def core_by_fn(name):
        ids = fn_index.get(name)
        if ids:
            rt = [i for i in ids if g.nodes[i]["layer"] == "runtime"]
            return sorted(rt or ids)[0]
        return alias.get(name)

    # sites JSON: program functions, calls, allocates_at ------------------
    prog_fns = {}    # (label, program) -> {fn name: piece id}
    prog_names = {}  # program -> {fn name}
    for path in sorted(glob.glob(os.path.join(root, "bench/sites/*/*.sites.json"))):
        d = jload(path)
        prov = d.get("provenance", {})
        if not check_prov(g, os.path.relpath(path, root), prov, False):
            continue
        label, program = prov.get("label") or os.path.basename(os.path.dirname(path)), prov.get("program") or os.path.basename(path).split(".")[0]
        check_fresh(os.path.relpath(path, root), label, prov)
        see_build(label, prov, path)
        al = d["allocs"]
        names = {}
        for f in al["functions"]:
            if f["file"].startswith("std/"):
                stem = os.path.splitext(os.path.basename(f["file"]))[0]
                pid = core_by_fn(f["name"]) if core_by_fn(f["name"]) and g.nodes[core_by_fn(f["name"])].get("layer") == "std" else "std.%s.%s" % (stem, f["name"])
                if pid not in g.nodes:
                    g.node(pid, "piece", layer="std", area=stem, fn=f["name"], file=f["file"], line=f["line"], core=False)
            else:
                pid = ren("%s.%s" % (program, f["name"]))
                g.node(pid, "piece", layer="program", program=program, area=program, fn=f["name"], file=f["file"], line=f["line"], frame=f["frame"], core=False)
                pk = "pkg:" + f["package"]
                g.node(pk, "package")
                g.edge("in_package", pid, pk, "compiler", builds=[label])
            names[f["name"]] = pid
        prog_fns[(label, program)] = names
        prog_names.setdefault(program, {}).update(names)
        for f in al["functions"]:
            for c in f["calls"]:
                if c in names:
                    g.edge("calls", names[f["name"]], names[c], "compiler", builds=[label])
        for s in al["sites"]:
            sid = "site:%s/%s" % (program, s["id"])
            fid = names.get(s["function"])
            g.node(sid, "site", program=program, site_id=s["id"], kind=s["kind"], file=s["file"], line=s["line"], ordinal=s["ordinal"], function=fid,
                   effects=s["effects"], hot=s["hot"], static=True)
            if fid:
                g.edge("allocates_at", fid, sid, "compiler", builds=[label], kind=s["kind"], effects=s["effects"], hot=s["hot"])

    # contexts JSON: packages -----------------------------------------------
    for path in sorted(glob.glob(os.path.join(root, "bench/contexts/*/*.contexts.json"))):
        d = jload(path)
        prov = d.get("provenance", {})
        if not check_prov(g, os.path.relpath(path, root), prov, False):
            continue
        label = prov.get("label") or os.path.basename(os.path.dirname(path))
        check_fresh(os.path.relpath(path, root), label, prov)
        see_build(label, prov, path)
        c = d["contexts"]
        for p in c["packages"]:
            g.node("pkg:" + p["name"], "package", layer=p["layer"], items=p["items"], exposed=p["exposed"], declared=p["declared"], fan_in=p["fan_in"])
            for dep in p["depends"]:
                g.node("pkg:" + dep, "package")
                g.edge("depends", "pkg:" + p["name"], "pkg:" + dep, "compiler", builds=[label], declared=True)
        for u in c["uses"]:
            g.edge("depends", "pkg:" + u["from"], "pkg:" + u["to"], "compiler", builds=[label], used=len(u["names"]), declared=u["declared"])

    # profiles: reaches, measured_call -------------------------------------
    def resolve_row(name, label, program):
        name = C_SUFFIX.sub("", name)
        names = prog_fns.get((label, program), {})
        if name in names:
            return names[name], ""
        for suf in ("_step", "_new"):
            if name.endswith(suf) and name[: -len(suf)] in names and name not in fn_index:
                return names[name[: -len(suf)]], suf[1:]
        c = core_by_fn(name)
        if c:
            return c, ""
        nid = "ext:" + name
        g.node(nid, "external", name=name)
        return nid, ""

    for path in sorted(glob.glob(os.path.join(root, "bench/profiles/*/*.callgrind.json"))):
        d = jload(path)
        prov = d.get("provenance", {})
        rel = os.path.relpath(path, root)
        if not check_prov(g, rel, prov, True):
            continue
        label, wl, program = prov.get("label") or prov.get("build"), prov["workload"], prov.get("program", "broker")
        see_build(label, prov, path)
        g.node("wl:" + wl, "workload", workload=wl)
        g.edge("measured_in", "wl:" + wl, "build:" + label, "measured", build=label, requests=prov.get("requests"), compiler_commit=prov["compiler_commit"],
               date=prov["date"], host=prov["host"], flags=prov["flags"], tool=prov.get("tool"), file=rel)
        selfc, incl, calls = {}, {}, {}
        for name, v in d["rows"].items():
            pid, var = resolve_row(name, label, program)
            selfc[pid] = selfc.get(pid, 0) + v
        for caller, callee, n, inc in d["edges"]:
            a, _ = resolve_row(caller, label, program)
            b, _ = resolve_row(callee, label, program)
            e = g.edge("measured_call", a, b, "measured", workload=wl, build=label)
            e["calls"] = round(e.get("calls", 0) + n, 3)
            e["inclusive"] = round(e.get("inclusive", 0) + inc, 1)
            if a != b:
                incl[b] = incl.get(b, 0) + inc
                calls[b] = calls.get(b, 0) + n
        for pid, v in selfc.items():
            g.edge("reaches", "wl:" + wl, pid, "measured", workload=wl, build=label, self_instr=round(v, 1), inclusive_instr=round(incl.get(pid, v), 1),
                   calls_count=round(calls.get(pid, 0), 2))

    # alloc reports: site_count ---------------------------------------------
    def report_program(prov):
        w = str(prov.get("workload", "")).split()[0]
        if re.match(r"k\d", w):
            return w
        return os.path.splitext(prov.get("program", "program"))[0]

    for path in sorted(set(glob.glob(os.path.join(root, "bench/alloc/*.json")) + glob.glob(os.path.join(root, "bench/alloc/*/*.json")))):
        d = jload(path)
        if d.get("schema") != "caiman-alloc-report/1":
            continue
        prov = d.get("provenance", {})
        rel = os.path.relpath(path, root)
        if not check_prov(g, rel, prov, True) or not prov.get("label"):
            if prov.get("label") is None:
                g.errors.append("%s: provenance has no `label` (build label of tools/graph_builds.tsv)" % rel)
            continue
        label, program = prov["label"], report_program(prov)
        see_build(label, prov, path)
        wl = "alloc-" + str(prov["workload"]).split()[0]
        g.node("wl:" + wl, "workload", workload=wl)
        req = max(1, int(prov.get("requests") or 1))
        g.edge("measured_in", "wl:" + wl, "build:" + label, "measured", build=label, requests=req, compiler_commit=prov["compiler_commit"],
               date=prov["date"], host=prov["host"], flags=prov["flags"], file=rel)
        names = prog_fns.get((label, program), {})
        for sid, s in d["sites"].items():
            nid = "site:%s/%s" % (program, sid)
            if nid not in g.nodes:
                fid = names.get(s["function"]) if s["kind"] != "runtime" else None
                g.node(nid, "site", program=program, site_id=sid, kind=s["kind"], file=s["file"], line=s["line"], function=fid, static=False)
            g.edge("site_count", "build:" + label, nid, "measured", workload=wl, count=s["count"], bytes=s["bytes"], zeroed=s["zeroed_bytes"],
                   copied=s["copied_bytes"], live=s["live"], requests=req)

    # tests and rules --------------------------------------------------------
    try:
        import core_map
        tests = core_map.std_tests(root)
    except Exception as ex:
        core_map, tests = None, {}
        g.notes.append("tests not scanned: core_map could not run (%s)" % ex)
    for tid, t in tests.items():
        g.node("test:" + tid, "test", file=t["file"], expect=t["expect"], kinds=sorted(core_map.kinds_of(t["expect"])))
    scanned = {}
    for tid, t in tests.items():
        for c in t["calls"]:
            for pid in fn_index.get(c, []):
                if g.nodes[pid]["layer"] == "std":
                    scanned.setdefault(pid, set()).add(tid)
    for p in core["pieces"]:
        pid = p["id"]
        hand = set(p["tests"])
        for tid in sorted(hand | scanned.get(pid, set())):
            if "test:" + tid not in g.nodes:
                g.node("test:" + tid, "test", kinds=[])
            g.edge("tested_by", pid, "test:" + tid, "name", kinds=g.nodes["test:" + tid].get("kinds", []), listed=tid in hand, scanned=tid in scanned.get(pid, set()))
    rules = {}
    if core_map is not None:
        try:
            rules = core_map.rule_rows(root)
        except Exception as ex:
            rules = {}
            g.notes.append("rules not read: %s" % ex)
    for r in re.findall(RULE, read(os.path.join(root, "docs/spec/CORE_CALCULUS.md"))):
        rules.setdefault(r, set())
    for r, kinds in rules.items():
        g.node("rule:" + r, "rule", kinds=sorted(kinds))

    # decisions, lanes, predictions: mentions --------------------------------
    ids = {i for i, n in g.nodes.items() if n["type"] == "piece"}
    uniq_fn = {fn: v[0] for fn, v in fn_index.items() if len(v) == 1 and "_" in fn and len(fn) >= 6}
    rule_ids = {n[5:] for n in g.nodes if n.startswith("rule:")}

    def mentions(text):
        toks = {t.rstrip(".-") for t in TOKEN.findall(text)}
        hit = {ren(t) for t in toks if t in ids or t in renames}
        hit |= {uniq_fn[t] for t in toks if t in uniq_fn}
        hit = {h for h in hit if h in ids}
        rl = {r for r in RULE.findall(text) if r in rule_ids}
        return sorted(hit), sorted(rl)

    def add_mentions(nid, text):
        ps, rl = mentions(text)
        for p in ps:
            g.edge("mentions", nid, p, "name")
        for r in rl:
            g.edge("mentions", nid, "rule:" + r, "name")

    for line in read(os.path.join(root, "DECISIONS.md")).splitlines():
        m = re.match(r"\*\*(\d+\.\d+)\b\s*(.*)", line)
        if m:
            nid = "decision:" + m.group(1)
            g.node(nid, "decision", title=re.sub(r"[*`]", "", m.group(2))[:140])
            add_mentions(nid, line)
    lane_text = {}
    for d in ("queue", "done"):
        for f in sorted(glob.glob(os.path.join(root, "lanes", d, "*.md"))):
            m = re.match(r"(\d{3})-", os.path.basename(f))
            if m:
                lane_text.setdefault(m.group(1), []).append((os.path.relpath(f, root), read(f)))
    for lid, parts in sorted(lane_text.items()):
        nid = "lane:" + lid
        title = ""
        for rel, t in parts:
            if rel.startswith("lanes/queue/"):
                title = t.splitlines()[0].lstrip("# ")[:140] if t else ""
        g.node(nid, "lane", title=title, files=[r for r, _ in parts])
        add_mentions(nid, "\n".join(t for _, t in parts))
    pp = os.path.join(root, "bench/primitives/predictions.json")
    if os.path.isfile(pp):
        for it in jload(pp)["items"]:
            nid = "pred:" + it["id"]
            g.node(nid, "prediction", text=it.get("text", "")[:140], outcome=it.get("outcome"))
            add_mentions(nid, " ".join(str(it.get(k, "")) for k in ("text", "claimed", "measured", "reason", "source")))

    # build consistency --------------------------------------------------------
    for label, by in srcs.items():
        n = g.nodes["build:" + label]
        n["input_sources"] = {k: sorted(v) for k, v in sorted(by.items(), key=lambda kv: str(kv[0]))}
        if len(by) > 1:
            n["conflict"] = "inputs of build %s disagree on the source commit: %s" % (label, "; ".join("%s: %s" % (k, ", ".join(sorted(v))) for k, v in sorted(by.items(), key=lambda kv: str(kv[0]))))
    for n in g.nodes.values():
        if n["type"] == "build":
            n["compilers"] = sorted(n.get("compilers", []))

    # derived fields ------------------------------------------------------------
    reach, tested = {}, {}
    for e in g.edges.values():
        if e["type"] == "reaches":
            reach.setdefault(e["to"], set()).add(e["workload"])
        elif e["type"] == "tested_by":
            tested.setdefault(e["from"], set()).add(e["to"][5:])
    for pid in ids:
        n = g.nodes[pid]
        n["hot"] = sorted(w for w in reach.get(pid, ()) if not w.startswith("alloc-"))
        if n.get("layer") == "std":
            n["tests"] = sorted(t for t in tested.get(pid, ()))

    edges = sorted(g.edges.values(), key=lambda e: (e["type"], e["from"], e["to"], json.dumps(e, sort_keys=True)))
    return {"schema": SCHEMA, "digest": digest(root), "builds": order, "renames": renames, "errors": sorted(g.errors), "notes": sorted(g.notes),
            "nodes": {k: g.nodes[k] for k in sorted(g.nodes)}, "edges": edges}


def write_graph(graph, out):
    with open(out, "w", encoding="utf-8") as f:
        json.dump(graph, f, sort_keys=True, indent=1)
        f.write("\n")


def cmd_build(a):
    t0 = time.time()
    graph = build_graph(a.root, a.renames)
    out = a.out or os.path.join(a.root, "graph.json")
    if graph["errors"]:
        for e in graph["errors"]:
            print("error:", e, file=sys.stderr)
        print("graph not written: %d input(s) rejected" % len(graph["errors"]), file=sys.stderr)
        return 2
    write_graph(graph, out)
    types = {}
    for n in graph["nodes"].values():
        types[n["type"]] = types.get(n["type"], 0) + 1
    et = {}
    for e in graph["edges"]:
        et[e["type"]] = et.get(e["type"], 0) + 1
    print("graph %s: %d nodes (%s), %d edges (%s), %.2f s" % (out, len(graph["nodes"]), ", ".join("%s %d" % kv for kv in sorted(types.items())), len(graph["edges"]),
                                                                  ", ".join("%s %d" % kv for kv in sorted(et.items())), time.time() - t0))
    for n in graph["notes"]:
        print("note:", n)
    return 0


# ------------------------------------------------------------------ queries

class Q:
    def __init__(self, graph):
        self.g = graph
        self.nodes = graph["nodes"]
        self.out, self.inn = {}, {}
        for e in graph["edges"]:
            self.out.setdefault(e["from"], []).append(e)
            self.inn.setdefault(e["to"], []).append(e)

    def resolve(self, pid):
        """Apply the rename list; return (id, note)."""
        new = self.g["renames"].get(pid)
        if new and new in self.nodes:
            return new, "%s was renamed to %s (tools/graph_renames.tsv)" % (pid, new)
        if pid in self.nodes:
            return pid, ""
        cands = sorted(i for i, n in self.nodes.items() if n["type"] == "piece" and n.get("fn") == pid)
        if len(cands) == 1:
            return cands[0], "resolved bare name %s to %s" % (pid, cands[0])
        return None, ("no piece %s" % pid) + ((" (candidates: %s)" % ", ".join(cands[:8])) if cands else "")

    def latest(self, labels):
        order = self.g["builds"]
        have = [b for b in order if b in labels]
        return have[-1] if have else None

    def build_ok(self, label, force):
        c = self.nodes.get("build:" + label, {}).get("conflict")
        if c and not force:
            raise SystemExit("REFUSED: " + c + "\n(the join does not answer when inputs of one build disagree; fix the inputs or pass --force)")
        return c

    def meas(self, label, wl):
        for e in self.out.get("wl:" + wl, []):
            if e["type"] == "measured_in" and e["build"] == label:
                return e
        return None

    def reaches(self, wl, label):
        return {e["to"]: e for e in self.out.get("wl:" + wl, []) if e["type"] == "reaches" and e["build"] == label}

    def sites_of(self, pid, typ="allocates_at"):
        return [e for e in self.out.get(pid, []) if e["type"] == typ]


def fmt_table(rows, head):
    cols = list(zip(*([head] + rows)))
    w = [max(len(str(c)) for c in col) for col in cols]

    def numeric(col):
        try:
            [float(str(c).rstrip("%")) for c in col[1:] if str(c) not in ("-", "")]
            return True
        except ValueError:
            return False
    num = [numeric(col) for col in cols]
    return "\n".join("  ".join(str(c).rjust(w[i]) if num[i] else str(c).ljust(w[i]) for i, c in enumerate(r)).rstrip() for r in [head] + rows)


def prov_line(e):
    return "%s @%s %s, %s, %s" % (e["build"], e["compiler_commit"], e["date"], e["host"], e["flags"])


def q_tune(q, a):
    wls = sorted(n["workload"] for n in q.nodes.values() if n["type"] == "workload")
    if a.workload not in wls:
        raise SystemExit("unknown workload %s (have: %s)" % (a.workload, ", ".join(wls)))
    builds = {e["build"] for e in q.out.get("wl:" + a.workload, []) if e["type"] == "measured_in"}
    label = a.build or q.latest(builds)
    if label not in builds:
        raise SystemExit("workload %s has no measurement for build %s (have: %s)" % (a.workload, label, ", ".join(sorted(builds))))
    q.build_ok(label, a.force)
    mi = q.meas(label, a.workload)
    reach = q.reaches(a.workload, label)
    aw = "alloc-" + a.workload[3:] if a.workload.startswith("cg-") else None
    areq = q.meas(label, aw) if aw else None
    rows, ext, total, ext_total = [], [], 0.0, 0.0
    for pid, e in reach.items():
        n = q.nodes[pid]
        if n["type"] != "piece":
            ext.append((e["self_instr"], n["name"]))
            ext_total += e["self_instr"]
            continue
        total += e["self_instr"]
        sites = [s for s in q.sites_of(pid) if label in s.get("builds", [])]
        measured = 0.0
        if areq:
            for s in sites:
                for sc in q.out.get("build:" + label, []):
                    if sc["type"] == "site_count" and sc["to"] == s["to"] and sc["workload"] == aw:
                        measured += sc["count"] / sc["requests"]
        claim = n.get("alloc")
        allocating = bool(sites) or claim in ("yes", "bounded") or measured > 0
        base = n.get("baseline") or {}
        has_base = "instr" in base
        tuned = (n.get("tune") or "none") != "none"
        rows.append({"id": pid, "self": e["self_instr"], "calls": e["calls_count"], "incl": e["inclusive_instr"], "alloc": claim or "-", "sites": len(sites),
                     "allocs_per_req": round(measured, 2) if areq else None, "baseline": has_base, "tune": tuned, "allocating": allocating, "hot": n.get("hot", [])})
    rows.sort(key=lambda r: (-r["self"], r["id"]))
    sel = [r for r in rows if (not a.alloc or r["allocating"]) and (not a.no_baseline or not r["baseline"])]
    sel = sel[: a.top]
    res = {"workload": a.workload, "build": label, "measurement": {k: mi[k] for k in ("compiler_commit", "date", "host", "flags", "file", "requests")},
           "filters": {"alloc": a.alloc, "no_baseline": a.no_baseline}, "rows": sel, "total_self_with_piece_id": round(total, 1),
           "unattributed": {"instr": round(ext_total, 1), "top": [n for _, n in sorted(ext, reverse=True)[:6]]}, "conflict": q.build_ok(label, True)}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    print("tune %s on %s (self instructions per request; %s)" % (a.workload, label, prov_line({**mi, "build": label})))
    print(fmt_table([[i + 1, r["id"], "%.1f" % r["self"], "%.1f" % r["calls"], r["alloc"], r["sites"], "-" if r["allocs_per_req"] is None else r["allocs_per_req"],
                      "yes" if r["baseline"] else "no", "yes" if r["tune"] else "no"] for i, r in enumerate(sel)],
                     ["#", "piece", "self/req", "calls/req", "alloc=", "sites", "allocs/req", "baseline", "tune note"]))
    print("pieces with ids: %.1f of %.1f instr/req; unattributed (libc, no piece id): %.1f (%s)" %
          (total, total + ext_total, ext_total, ", ".join(res["unattributed"]["top"])))


def q_diff_bench(q, a):
    """`q diff --kind bench`: two bench results files (labels = file names under bench/results/ without .json), per row `instr`."""
    def rows_of(label):
        rid = "benchrun:" + label
        if rid not in q.nodes:
            have = sorted(n["label"] for n in q.nodes.values() if n["type"] == "benchrun")
            raise SystemExit("unknown bench run %s (have: %s)" % (label, ", ".join(have) or "none"))
        return {e["to"][len("bench:"):]: e for e in q.out.get(rid, []) if e["type"] == "bench_result"}
    ra, rb = rows_of(a.from_), rows_of(a.to)
    thr = a.threshold / 100.0
    rows = []
    for unit in sorted(set(ra) | set(rb)):
        x, y = (ra[unit]["instr"] if unit in ra else None), (rb[unit]["instr"] if unit in rb else None)
        r = diff_row("bench", unit, x, y, thr, 1.0)
        r["from_source"], r["to_source"] = (ra.get(unit) or {}).get("metric_source"), (rb.get(unit) or {}).get("metric_source")
        r["per"] = (q.nodes.get("bench:" + unit) or {}).get("per")
        if r["from_source"] and r["to_source"] and r["from_source"] != r["to_source"]:
            r["flag"] = False
            r["status"] = "rebase"  # different metric sources are not comparable (BENCH_DESIGN 2.4)
        rows.append(r)
    rows.sort(key=lambda r: (-abs(r["delta"] or 0), r["id"]))
    shown = [r for r in rows if r["status"] != "same"]
    res = {"kind": "bench", "from": a.from_, "to": a.to, "threshold_pct": a.threshold, "rows": shown[: a.top], "flagged": [r["id"] for r in shown if r["flag"]]}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    print("diff bench %s -> %s (instructions:u per call; flag = change of %.0f%% or more)" % (a.from_, a.to, a.threshold))
    body = [[r["id"], str(r.get("per"))[:30], fnum(r["from"]), fnum(r["to"]), fnum(r["delta"]), "-" if r["pct"] is None else "%+.1f%%" % (100 * r["pct"]), r["status"], "FLAG" if r["flag"] else ""] for r in shown[: a.top]]
    print(fmt_table(body, ["row", "per", "from", "to", "delta", "pct", "status", "flag"]))
    print("%d rows changed, %d flagged, %d unchanged" % (len(shown), len(res["flagged"]), len(rows) - len(shown)))


def q_diff(q, a):
    if a.kind == "bench":
        return q_diff_bench(q, a)
    for b in (a.from_, a.to):
        if "build:" + b not in q.nodes:
            raise SystemExit("unknown build %s (have: %s)" % (b, ", ".join(q.g["builds"])))
        q.build_ok(b, a.force)
    thr = a.threshold / 100.0
    rows = []
    provs = {}
    if a.kind == "piece":
        wls = sorted(n["workload"] for n in q.nodes.values() if n["type"] == "workload" and not n["workload"].startswith("alloc-"))
        for wl in wls:
            if a.workload and wl != a.workload:
                continue
            ma, mb = q.meas(a.from_, wl), q.meas(a.to, wl)
            if not ma or not mb:
                continue
            provs[wl] = (ma, mb)
            ra, rb = q.reaches(wl, a.from_), q.reaches(wl, a.to)
            for pid in sorted(set(ra) | set(rb)):
                x, y = ra[pid]["self_instr"] if pid in ra else None, rb[pid]["self_instr"] if pid in rb else None
                rows.append(diff_row(wl, pid, x, y, thr, 1.0))
    else:
        for wl in sorted(n["workload"] for n in q.nodes.values() if n["type"] == "workload" and n["workload"].startswith("alloc-")):
            if a.workload and wl != a.workload:
                continue
            ma, mb = q.meas(a.from_, wl), q.meas(a.to, wl)
            if not ma or not mb:
                continue
            provs[wl] = (ma, mb)
            ca, cb = site_counts(q, a.from_, wl), site_counts(q, a.to, wl)
            for sid in sorted(set(ca) | set(cb)):
                x = ca[sid]["count"] / ca[sid]["requests"] if sid in ca else None
                y = cb[sid]["count"] / cb[sid]["requests"] if sid in cb else None
                r = diff_row(wl, sid, x, y, thr, 0.01)
                bx = ca[sid]["bytes"] / ca[sid]["requests"] if sid in ca else None
                by = cb[sid]["bytes"] / cb[sid]["requests"] if sid in cb else None
                r["bytes_from"], r["bytes_to"] = bx, by
                n = q.nodes[sid]
                r["where"] = "%s %s:%s" % (n.get("kind"), n.get("file"), n.get("line"))
                r["function"] = (q.nodes.get(n.get("function") or "", {}).get("fn")) or "-"
                rows.append(r)
    if not provs:
        raise SystemExit("no workload has measurements in both %s and %s" % (a.from_, a.to))
    rows.sort(key=lambda r: (-abs(r["delta"] or 0), r["id"]))
    shown = [r for r in rows if r["status"] != "same"]
    res = {"kind": a.kind, "from": a.from_, "to": a.to, "threshold_pct": a.threshold,
           "provenance": {wl: {"from": {k: m[k] for k in ("compiler_commit", "date", "host", "flags", "file")}, "to": {k: n[k] for k in ("compiler_commit", "date", "host", "flags", "file")}} for wl, (m, n) in provs.items()},
           "rows": shown[: a.top], "flagged": [r["id"] for r in shown if r["flag"]]}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    unit = "self instr/request" if a.kind == "piece" else "allocations/request"
    print("diff %s %s -> %s (%s; flag = change of %.0f%% or more)" % (a.kind, a.from_, a.to, unit, a.threshold))
    for wl, (m, n) in sorted(provs.items()):
        print("  %s: from %s | to %s" % (wl, prov_line({**m, "build": a.from_}), prov_line({**n, "build": a.to})))
    head = ["workload", "piece" if a.kind == "piece" else "site", "from", "to", "delta", "pct", "status", "flag"]
    body = []
    for r in shown[: a.top]:
        idc = r["id"] if a.kind == "piece" else "%s %s (%s)" % (r["id"].split("/")[-1][:8], r["where"], r["function"])
        body.append([r["workload"], idc, fnum(r["from"]), fnum(r["to"]), fnum(r["delta"]), "-" if r["pct"] is None else "%+.1f%%" % (100 * r["pct"]), r["status"], "FLAG" if r["flag"] else ""])
    print(fmt_table(body, head))
    print("%d rows changed, %d flagged, %d unchanged" % (len(shown), len(res["flagged"]), len(rows) - len(shown)))


def fnum(x):
    return "-" if x is None else "%.2f" % x if abs(x) < 100 else "%.1f" % x


def diff_row(wl, key, x, y, thr, floor):
    if x is None:
        st, delta, pct = "new", y, None
    elif y is None:
        st, delta, pct = "gone", -x, None
    else:
        delta = y - x
        pct = (delta / x) if x else (None if delta == 0 else float("inf"))
        st = "same" if abs(delta) < floor else ("up" if delta > 0 else "down")
    flag = (st in ("new", "gone") and abs(delta) >= floor * 10) or (pct is not None and abs(pct) >= thr and abs(delta) >= floor)
    if pct == float("inf"):
        pct = None
    return {"workload": wl, "id": key, "from": x, "to": y, "delta": delta, "pct": pct, "status": st, "flag": bool(flag)}


def site_counts(q, label, wl):
    out = {}
    for e in q.out.get("build:" + label, []):
        if e["type"] == "site_count" and e["workload"] == wl:
            out[e["to"]] = e
    return out


def q_piece(q, a):
    pid, note = q.resolve(a.id)
    if not pid:
        raise SystemExit(note)
    n = q.nodes[pid]
    groups = {}
    for e in q.out.get(pid, []):
        groups.setdefault(("out", e["type"]), []).append(e)
    for e in q.inn.get(pid, []):
        groups.setdefault(("in", e["type"]), []).append(e)
    res = {"id": pid, "resolved": note, "node": n, "edges": {"%s:%s" % k: v for k, v in sorted(groups.items())}}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    if note:
        print("note:", note)
    print("piece %s  [%s%s]" % (pid, n.get("layer"), "" if n.get("core") else ", not a core piece"))
    for k in ("file", "line", "cost", "alloc", "syscalls", "tune"):
        if n.get(k) is not None:
            print("  %s: %s" % (k, n[k]))
    print("  hot (derived from reaches): %s   hand: %s" % (",".join(n.get("hot", [])) or "none", n.get("hand_hot", "-")))
    if n.get("layer") == "std":
        print("  tests (derived from the scan + listed): %s   hand: %s" % (",".join(n.get("tests", [])) or "none", ",".join(n.get("hand_tests", [])) or "none"))
    for (d, t), es in sorted(groups.items()):
        print("  %s %s (%d):" % ("->" if d == "out" else "<-", t, len(es)))
        for e in es[:12]:
            other = e["to"] if d == "out" else e["from"]
            extra = {k: v for k, v in e.items() if k not in ("type", "from", "to", "prov")}
            print("      [%s] %s %s" % (e["prov"], other, json.dumps(extra, sort_keys=True)[:150] if extra else ""))
        if len(es) > 12:
            print("      ... %d more" % (len(es) - 12))


def q_tests(q, a):
    pid, note = q.resolve(a.id)
    if not pid:
        raise SystemExit(note)
    rows = []
    for e in q.out.get(pid, []):
        if e["type"] == "tested_by":
            src = "listed+scanned" if e["listed"] and e["scanned"] else "scanned only" if e["scanned"] else "listed only"
            rows.append({"test": e["to"][5:], "kinds": e["kinds"], "prov": e["prov"], "source": src})
    res = {"id": pid, "resolved": note, "tests": rows}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    if note:
        print("note:", note)
    print("tests of %s (edges are name-matched; `measured` appears when coverage lands, 48.3)" % pid)
    print(fmt_table([[r["test"], ",".join(r["kinds"]) or "-", r["prov"], r["source"]] for r in rows], ["test", "kinds", "edge", "source"]) if rows else "  none")


def q_decisions(q, a):
    pid, note = q.resolve(a.id)
    if not pid:
        raise SystemExit(note)
    rows = []
    for e in q.inn.get(pid, []):
        if e["type"] == "mentions":
            n = q.nodes[e["from"]]
            rows.append({"id": e["from"], "type": n["type"], "text": n.get("title") or n.get("text") or "", "outcome": n.get("outcome")})
    order = {"decision": 0, "lane": 1, "prediction": 2}
    rows.sort(key=lambda r: (order.get(r["type"], 9), [int(x) if x.isdigit() else x for x in re.split(r"[.:/]", r["id"].split(":", 1)[1])]))
    res = {"id": pid, "resolved": note, "mentions": rows}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    if note:
        print("note:", note)
    print("decisions, lanes and predictions that name %s (name-matched)" % pid)
    for r in rows:
        print("  %-16s %s%s" % (r["id"], r["text"][:110], " [%s]" % r["outcome"] if r["outcome"] else ""))
    if not rows:
        print("  none")


def q_blast(q, a):
    pid, note = q.resolve(a.id)
    if not pid:
        raise SystemExit(note)
    seen, frontier, depth = {pid: 0}, [pid], 0
    while frontier and depth < a.depth:
        depth += 1
        nxt = []
        for x in frontier:
            for e in q.inn.get(x, []):
                if e["type"] == "calls" and e["from"] not in seen:
                    seen[e["from"]] = depth
                    nxt.append(e["from"])
        frontier = nxt
    callers = sorted((d, i) for i, d in seen.items() if i != pid)
    wl = {}
    for i in seen:
        for e in q.inn.get(i, []):
            if e["type"] == "reaches":
                w = wl.setdefault(e["workload"], {})
                b = w.setdefault(e["build"], 0.0)
                w[e["build"]] = b + (e["self_instr"] if i == pid else 0)
    tests = sorted({e["to"][5:] for i in seen for e in q.out.get(i, []) if e["type"] == "tested_by"})
    pkgs = sorted({e["to"][4:] for i in seen for e in q.out.get(i, []) if e["type"] == "in_package"})
    sites = sorted({e["to"] for e in q.out.get(pid, []) if e["type"] == "allocates_at"})
    direct = sorted({e["to"] for e in q.out.get(pid, []) if e["type"] == "calls"})
    res = {"id": pid, "resolved": note, "callers": [{"depth": d, "id": i} for d, i in callers], "callees": direct, "workloads": wl, "tests": tests,
           "packages": pkgs, "sites": sites, "note": "callers come from the compiler's static call graph (allocs.rs) and cover program functions; core pieces called from C are not in it"}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return
    if note:
        print("note:", note)
    print("blast radius of %s (static calls up to depth %d, from the compiler; workloads from measured reaches)" % (pid, a.depth))
    print("  callers (%d): %s" % (len(callers), ", ".join("%s(d%d)" % (i, d) for d, i in callers[:20]) or "none"))
    print("  callees: %s" % (", ".join(direct) or "none"))
    print("  workloads reaching it or its callers: %s" % (", ".join("%s[%s]" % (w, ",".join(sorted(b))) for w, b in sorted(wl.items())) or "none"))
    print("  tests of it and its callers (%d): %s" % (len(tests), ", ".join(tests[:20]) or "none"))
    print("  packages: %s" % (", ".join(pkgs) or "none"))
    print("  allocation sites inside it (%d): %s" % (len(sites), ", ".join(s.split("/")[-1][:8] for s in sites) or "none"))


def cmd_derive(a):
    graph = ensure_graph(a)
    q = Q(graph)
    dis_hot, dis_tests, n_hot, n_tests = [], [], 0, 0
    for pid, n in sorted(q.nodes.items()):
        if n["type"] != "piece" or not n.get("core"):
            continue
        hand = set() if n["hand_hot"] in ("none", "", None) else set(n["hand_hot"].split(","))
        der = set(n.get("hot", []))
        if hand or der:
            n_hot += 1
            if hand != der:
                dis_hot.append((pid, sorted(hand), sorted(der)))
        if n["layer"] == "std":
            h, d = set(n["hand_tests"]), set(n.get("tests", []))
            n_tests += 1
            if h != d:
                dis_tests.append((pid, sorted(h - d), sorted(d - h)))
    res = {"hot": {"pieces_with_hand_or_derived": n_hot, "disagree": [{"id": i, "hand": h, "derived": d} for i, h, d in dis_hot]},
           "tests": {"std_pieces": n_tests, "disagree": [{"id": i, "listed_not_found": h, "found_not_listed": d} for i, h, d in dis_tests]}}
    if a.json:
        print(json.dumps(res, indent=1, sort_keys=True))
        return 0
    print("hot=: %d pieces have a hand or a derived value; %d disagree" % (n_hot, len(dis_hot)))
    for i, h, d in dis_hot[:30]:
        print("  %s hand=%s derived=%s" % (i, ",".join(h) or "none", ",".join(d) or "none"))
    print("tests=: %d std pieces; %d differ between the hand list and the scan" % (n_tests, len(dis_tests)))
    for i, h, d in dis_tests[:30]:
        print("  %s listed-not-found=%s found-not-listed=%s" % (i, ",".join(h) or "-", ",".join(d) or "-"))
    print("(notes only: the gate still reads the hand fields; docs/design/GRAPH_DESIGN.md section 4, extension 1)")
    return 0


# ------------------------------------------------------------------ refresh

def cmd_refresh(a):
    rows = [r for r in read_tsv(os.path.join(a.root, "tools/graph_builds.tsv")) if r[0] == a.label]
    if not rows:
        raise SystemExit("label %s is not in tools/graph_builds.tsv" % a.label)
    label, source, programs = rows[0][0], rows[0][1], rows[0][2]
    tree = a.tree or a.root
    comp = a.compiler or os.path.join(a.root, "prototype/target/release/caiman-proto")
    ccommit = a.compiler_commit or subprocess.run(["git", "-C", a.root, "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    date = time.strftime("%Y-%m-%d")
    for item in programs.split(","):
        name, path = item.split("=", 1)
        for flag, sub, key, ext in (("--emit-allocs", "sites", "allocs", "sites"), ("--emit-contexts", "contexts", "contexts", "contexts")):
            r = subprocess.run([comp, flag, "--json", path], cwd=tree, capture_output=True, text=True)
            if r.returncode != 0:
                print("skip %s %s: %s" % (flag, name, r.stderr.strip()[:120]), file=sys.stderr)
                continue
            doc = {"schema": "caiman-%s/1" % ext, "provenance": {"label": label, "program": name, "source_commit": source, "source_path": path,
                                                                 "compiler_commit": ccommit, "date": date, "tool": "caiman-proto " + flag + " --json"},
                   key: json.loads(r.stdout)}
            d = os.path.join(a.root, "bench", sub, label)
            os.makedirs(d, exist_ok=True)
            with open(os.path.join(d, "%s.%s.json" % (name, ext)), "w", encoding="utf-8") as f:
                json.dump(doc, f, sort_keys=True, indent=1)
                f.write("\n")
            print("wrote bench/%s/%s/%s.%s.json" % (sub, label, name, ext))
    return 0


# ------------------------------------------------------------------ main

def ensure_graph(a):
    path = os.path.join(a.root, "graph.json")
    if os.path.isfile(path):
        try:
            g = jload(path)
            if g.get("digest") == digest(a.root) and g.get("schema") == SCHEMA:
                return g
        except Exception:
            pass
    graph = build_graph(a.root, a.renames)
    if graph["errors"]:
        for e in graph["errors"]:
            print("error:", e, file=sys.stderr)
        raise SystemExit("graph not built: %d input(s) rejected" % len(graph["errors"]))
    write_graph(graph, path)
    return graph


def main(argv=None):
    ap = argparse.ArgumentParser(prog="graph.py", description=__doc__.split("\n")[0])
    ap.add_argument("--root", default=REPO)
    ap.add_argument("--renames", default=None)
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--out", default=None)
    d = sub.add_parser("derive")
    d.add_argument("--json", action="store_true")
    r = sub.add_parser("refresh")
    r.add_argument("--label", required=True)
    r.add_argument("--tree", default=None)
    r.add_argument("--compiler", default=None)
    r.add_argument("--compiler-commit", default=None)
    q = sub.add_parser("q")
    qs = q.add_subparsers(dest="query", required=True)

    def common(p):
        p.add_argument("--json", action="store_true")
        p.add_argument("--force", action="store_true")
        return p
    t = common(qs.add_parser("tune"))
    t.add_argument("--workload", required=True)
    t.add_argument("--build", default=None)
    t.add_argument("--alloc", action="store_true")
    t.add_argument("--no-baseline", action="store_true")
    t.add_argument("--top", type=int, default=10)
    df = common(qs.add_parser("diff"))
    df.add_argument("--from", dest="from_", required=True)
    df.add_argument("--to", required=True)
    df.add_argument("--kind", choices=["piece", "site", "bench"], default="piece")
    df.add_argument("--workload", default=None)
    df.add_argument("--threshold", type=float, default=10.0)
    df.add_argument("--top", type=int, default=25)
    for name in ("piece", "tests", "decisions", "blast"):
        p = common(qs.add_parser(name))
        p.add_argument("id")
        if name == "blast":
            p.add_argument("--depth", type=int, default=4)
    a = ap.parse_args(argv)
    a.root = os.path.abspath(a.root)
    if a.cmd == "build":
        return cmd_build(a)
    if a.cmd == "refresh":
        return cmd_refresh(a)
    if a.cmd == "derive":
        return cmd_derive(a)
    graph = ensure_graph(a)
    q = Q(graph)
    {"tune": q_tune, "diff": q_diff, "piece": q_piece, "tests": q_tests, "decisions": q_decisions, "blast": q_blast}[a.query](q, a)
    return 0


if __name__ == "__main__":
    sys.exit(main())
