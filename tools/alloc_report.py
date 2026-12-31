#!/usr/bin/env python3
"""Allocation report tool (lane 019, docs/spec/ALLOC_REPORT_SPEC.md, DECISIONS 103.6).

Reads the static site list (`caiman-proto --emit-allocs --json`, schema caiman-alloc-sites/1) and the dynamic
report (schema caiman-alloc-report/1, written by lane 020's runtime). Commands:

  static SITES.json [--profile REPORT]... counts per kind, hot paths, levers, static findings; with a profile (repeatable) a
                                          site is hot when it ran at least 0.1 times per request in one of them (lane 237, B-235)
  summary REPORT [--static SITES.json]    totals, per kind, per package, per arena
  top REPORT [--static S] [-n N] [--by bytes|count|zeroed|copied|peak|live]
  diff OLD NEW [--static S] [--min-pct P] [--fail-over P]
  suspicious REPORT_OR_SITES [--static S]
  core-map FILE.cm... --static SITES.json [--report REPORT.json] [--ignore-frames]
  leaks REPORT [--static S]               live blocks at exit grouped by site (lane 020 runtime)
  growth REPORT [--static S]              live bytes per site over the run; sites that only rise (leak or unbounded growth)
  loopcheck SMALL LARGE [--static S]      two runs of one program at different loop counts: any site whose live blocks
                                          grow with the count fails (the gate rule on the leak corpus)

Add --md for markdown (paste into a PR). Exit status: 0; 1 for `diff --fail-over` exceeded, a core-map failure, a
growing site in `growth` or `loopcheck`;
2 for bad input. Standard library only.
"""
import argparse
import json
import re
import sys

# Thresholds of the suspicious rules (docs/spec/ALLOC_REPORT_SPEC.md section 5). Printed with every finding set.
T_PER_REQUEST = 1.0     # alloc-per-request: allocations per request at one hot site
T_FRAMES_PER_REQ = 2.0  # frame-per-call: frames per request in the whole program
T_OVERWRITE = 0.9       # zero-then-overwrite and copy-then-drop: share of bytes
T_SHORT = 0.9           # copy-then-drop: share of frees that were short lived
T_GROW_PER_REQ = 1.0    # grow-realloc
T_NOFREE_SHARE = 0.9    # no-free: share of allocations still live
T_NOFREE_MIN = 100      # no-free: minimum count
T_HOT_PER_REQ = 0.1     # measured hot set: allocations at the site per request in a profile (lane 237, DECISIONS 114.149 K3)
G_MIN_SAMPLES = 4       # growth: samples needed before a site can be called growing
G_MIN_RISES = 3         # growth: how many sample steps must raise the live bytes (and none may lower them)

ALLOC_KINDS = {"bytes_new", "bytes_with_cap", "bytes_from_str", "arena_bytes", "int_str", "box", "chan", "task", "arena"}
ALLOCISH_EFFECTS = {"alloc", "zero", "grow"}
RUNTIME_ID = "0" * 16
SITE_COUNTS = ("count", "bytes", "zeroed_bytes", "copied_bytes", "frees", "live", "live_bytes", "peak_live", "peak_live_bytes", "short_lived")
SITE_STRINGS = ("kind", "file", "function", "package")


class BadInput(Exception):
    pass


def load(path):
    try:
        with open(path) as f:
            doc = json.load(f)
    except (OSError, ValueError) as e:
        raise BadInput(f"{path}: {e}")
    if not isinstance(doc, dict) or "schema" not in doc:
        raise BadInput(f"{path}: not an alloc document (no schema)")
    if is_dynamic(doc):
        validate_dynamic(doc, path)
    return doc


def is_count(v, least):
    return isinstance(v, int) and not isinstance(v, bool) and v >= least


def validate_dynamic(doc, path):
    """Lane 394 (B-943) + B-1409: count and non-count site fields of the wrong type are a BadInput line, not a traceback later.
    A missing provenance.requests is left to the commands that need it (they say so)."""
    prov = doc.get("provenance")
    if prov is not None and not isinstance(prov, dict):
        raise BadInput(f"{path}: provenance must be an object")
    if isinstance(prov, dict) and "requests" in prov and not is_count(prov["requests"], 1):
        raise BadInput(f"{path}: provenance.requests must be an integer of 1 or more, got {prov['requests']!r}")
    sites = doc.get("sites", {})
    if not isinstance(sites, dict):
        raise BadInput(f"{path}: sites must be an object keyed by site id")
    for sid, d in sites.items():
        if not isinstance(d, dict):
            raise BadInput(f"{path}: site {sid} must be an object")
        for field in SITE_COUNTS:
            if field in d and not is_count(d[field], 0):
                raise BadInput(f"{path}: site {sid}: {field} must be an integer of 0 or more, got {d[field]!r}")
        for field in SITE_STRINGS:
            if field in d and not isinstance(d[field], str):
                raise BadInput(f"{path}: site {sid}: {field} must be a string, got {d[field]!r}")
        if "line" in d and not is_count(d["line"], 0):
            raise BadInput(f"{path}: site {sid}: line must be an integer of 0 or more, got {d['line']!r}")
        if "size_hist" in d:
            sh = d["size_hist"]
            if not isinstance(sh, list) or not all(is_count(x, 0) for x in sh):
                raise BadInput(f"{path}: site {sid}: size_hist must be a list of integers of 0 or more, got {sh!r}")
        if "arena" in d and d["arena"] is not None and not isinstance(d["arena"], str):
            raise BadInput(f"{path}: site {sid}: arena must be a string or null, got {d['arena']!r}")


def is_static(doc):
    return doc.get("schema", "").startswith("caiman-alloc-sites/")


def is_dynamic(doc):
    return doc.get("schema", "").startswith("caiman-alloc-report/")


def static_index(static):
    return {s["id"]: s for s in static["sites"]} if static else {}


def merged_sites(report, static):
    """Dynamic sites with the static facts merged in (kind, file, line, function, package, hot, levers). Fields
    embedded in the report win."""
    idx = static_index(static)
    out = {}
    for sid, d in report.get("sites", {}).items():
        s = dict(idx.get(sid, {}))
        s.update({k: v for k, v in d.items() if k in ("kind", "file", "line", "function", "package")})
        m = {"id": sid, "kind": s.get("kind", "runtime" if sid == RUNTIME_ID else "?"),
             "file": s.get("file", "?"), "line": s.get("line", 0), "function": s.get("function", "?"),
             "package": s.get("package", "?"), "hot": s.get("hot"), "levers": s.get("levers", [])}
        for f in ("count", "bytes", "zeroed_bytes", "copied_bytes", "frees", "live", "live_bytes", "peak_live",
                  "peak_live_bytes", "short_lived"):
            m[f] = d.get(f, 0)
        m["size_hist"] = d.get("size_hist", [])
        out[sid] = m
    return out


def where(s):
    return f"{s['file']}:{s['line']} {s['function']}"


def fmt(n):
    if isinstance(n, float):
        return f"{n:,.2f}"
    return f"{n:,}"


def table(headers, rows, md):
    if md:
        out = ["| " + " | ".join(headers) + " |", "|" + "|".join("---" for _ in headers) + "|"]
        out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows]
        return "\n".join(out)
    w = [max(len(str(x)) for x in col) for col in zip(headers, *rows)] if rows else [len(h) for h in headers]
    line = lambda r: "  ".join(str(c).ljust(w[i]) for i, c in enumerate(r)).rstrip()
    return "\n".join([line(headers)] + [line(r) for r in rows])


def heading(text, md, level=2):
    return ("#" * level + " " + text) if md else f"== {text} =="


# ----- static -----

def measured_hot(static, reports):
    """Ids of the static sites that allocated at least T_HOT_PER_REQ times per request in one of the profiles.
    The static `hot` flag (loop depth, called in a loop, riverflow) marks most of a server's sites; this is the measured set."""
    ids = {s["id"] for s in static["sites"]}
    hot = set()
    for rep in reports:
        n = rep.get("provenance", {}).get("requests")
        if not n:
            raise BadInput("a profile without provenance.requests cannot give a per-request count")
        hot |= {sid for sid, d in rep.get("sites", {}).items() if sid in ids and d.get("count", 0) / n >= T_HOT_PER_REQ}
    return hot


def static_findings(static, hot=None):
    """Suspicious findings from the static list alone (rules hoistable, with-cap-candidate,
    frame-per-call in a loop). `hot` is the measured hot set (measured_hot) or None for the static flag."""
    out = []
    for s in static["sites"]:
        s = dict(s, hot=s["id"] in hot) if hot is not None else s
        loc = f"{s['file']}:{s['line']} {s['function']}"
        if "hoist_reuse" in s["levers"]:
            out.append(("hoistable", s["id"], loc, f"{s['kind']} in a loop with a loop-invariant size: allocate once, bytes_clear per iteration"))
        if s["hot"] and ("with_cap" in s["levers"] or "slice" in s["levers"]):
            lv = "slice" if "slice" in s["levers"] else "bytes_with_cap"
            out.append(("with-cap-candidate", s["id"], loc, f"{s['kind']} on a hot path; candidate lever: {lv}"))
        if s["kind"] == "frame" and s["loop_depth"] > 0 and "pooled_frame" in s["levers"]:
            out.append(("frame-per-call", s["id"], loc, f"frame for the call of {s.get('callee')} inside a loop: one frame per iteration"))
    return out


def cmd_static(args):
    st = load(args.file)
    if not is_static(st):
        raise BadInput(f"{args.file}: not a static site list")
    md = args.md
    reports = [load(p) for p in args.profile]
    for p, r in zip(args.profile, reports):
        if not is_dynamic(r):
            raise BadInput(f"{p}: not a dynamic report")
    hot = measured_hot(st, reports) if reports else None
    static_ids = {s["id"] for s in st["sites"]}
    for p, r in zip(args.profile, reports):
        if not static_ids & set(r.get("sites", {})):
            print(f"warning: {p} matches 0 of {len(st['sites'])} static sites (a profile measured under another source path?)", file=sys.stderr)
    kinds = {}
    for s in st["sites"]:
        k = kinds.setdefault(s["kind"], [0, 0, 0])
        k[0] += 1
        k[1] += 1 if (s["id"] in hot if hot is not None else s["hot"]) else 0
        k[2] += 1 if s["levers"] else 0
    print(heading(f"static sites: {st['program']} ({len(st['sites'])} sites)", md))
    if hot is None:
        print("hot: static (loop depth, called in a loop or riverflow; no profile given)")
    else:
        names = ", ".join(f"{r['provenance'].get('workload', '?')} x{r['provenance']['requests']} at {r['provenance'].get('compiler_commit', '?')}" for r in reports)
        print(f"hot: measured, at least {T_HOT_PER_REQ} allocations per request in a profile ({names}): "
              f"{len(hot)} of {len(st['sites'])} sites; the static flag marks {sum(1 for s in st['sites'] if s['hot'])}")
    print(table(["kind", "sites", "hot", "with lever"], [[k, *map(fmt, v)] for k, v in sorted(kinds.items())], md))
    pk = {}
    for s in st["sites"]:
        pk[s["package"]] = pk.get(s["package"], 0) + 1
    print()
    print(table(["package", "sites"], [[k, fmt(v)] for k, v in sorted(pk.items())], md))
    fs = static_findings(st, hot)
    print()
    print(heading(f"static findings ({len(fs)})", md))
    for rule, sid, loc, msg in fs:
        print(f"- {rule} {sid} {loc}: {msg}")


# ----- summary and top -----

def cmd_summary(args):
    rep = load(args.report)
    if not is_dynamic(rep):
        raise BadInput(f"{args.report}: not a dynamic report")
    static = load(args.static) if args.static else None
    ms = merged_sites(rep, static)
    md = args.md
    prov = rep.get("provenance", {})
    print(heading("allocation report" + (f": {prov['program']}" if "program" in prov else ""), md))
    for k in ("compiler_commit", "build", "workload", "requests", "flags", "host", "date"):
        if k in prov:
            print(f"- {k}: {prov[k]}")
    t = rep.get("totals", {})
    n = prov.get("requests")
    rows = [[k, fmt(v), fmt(v / n) if n else ""] for k, v in t.items()]
    print()
    print(table(["total", "value", "per request"], rows, md))
    for title, key in (("per kind", "kind"), ("per package", "package")):
        agg = {}
        for s in ms.values():
            a = agg.setdefault(s[key], [0, 0, 0, 0])
            a[0] += s["count"]; a[1] += s["bytes"]; a[2] += s["zeroed_bytes"]; a[3] += s["live_bytes"]
        print()
        print(heading(title, md, 3))
        print(table([key, "count", "bytes", "zeroed", "live bytes"],
                    [[k, *map(fmt, v)] for k, v in sorted(agg.items(), key=lambda kv: -kv[1][1])], md))
    arenas = rep.get("arenas", {})
    if arenas:
        print()
        print(heading("per arena", md, 3))
        print(table(["arena site", "count", "budget", "peak used", "bytes"],
                    [[a, *(fmt(d.get(f, 0)) for f in ("count", "budget", "peak_used", "bytes"))] for a, d in sorted(arenas.items())], md))


TOP_KEYS = {"bytes": "bytes", "count": "count", "zeroed": "zeroed_bytes", "copied": "copied_bytes",
            "peak": "peak_live_bytes", "live": "live_bytes"}


def top_sites(rep, static, by="bytes", n=10):
    ms = merged_sites(rep, static)
    key = TOP_KEYS[by]
    return sorted(ms.values(), key=lambda s: (-s[key], s["id"]))[:n]


def cmd_top(args):
    rep = load(args.report)
    if not is_dynamic(rep):
        raise BadInput(f"{args.report}: not a dynamic report")
    static = load(args.static) if args.static else None
    reqs = rep.get("provenance", {}).get("requests")
    rows = []
    for s in top_sites(rep, static, args.by, args.n):
        rows.append([s["id"], where(s), s["kind"], fmt(s["count"]), fmt(s["bytes"]), fmt(s["zeroed_bytes"]),
                     fmt(s["peak_live_bytes"]), fmt(s["count"] / reqs) if reqs else ""])
    print(heading(f"top {args.n} sites by {args.by}", args.md))
    print(table(["id", "where", "kind", "count", "bytes", "zeroed", "peak live bytes", "per req"], rows, args.md))


# ----- leaks and growth (lane 020) -----

def cmd_leaks(args):
    rep = load(args.report)
    if not is_dynamic(rep):
        raise BadInput(f"{args.report}: not a dynamic report")
    static = load(args.static) if args.static else None
    ms = merged_sites(rep, static)
    rows = []
    for lk in sorted(rep.get("leaks", []), key=lambda x: (-x["live_bytes"], x["site"])):
        s = ms.get(lk["site"]) or {"id": lk["site"], "kind": "?", "file": "?", "line": 0, "function": "?"}
        rows.append([lk["site"], where(s), s["kind"], fmt(lk["live"]), fmt(lk["live_bytes"]), fmt(s.get("count", 0))])
    print(heading(f"live blocks at exit by site ({len(rows)} sites)", args.md))
    print(table(["id", "where", "kind", "live", "live bytes", "allocated"], rows, args.md))
    print("note: arena objects, Cell boxes, int_str texts, channels and task records are not freed before exit by design.")


def growing_sites(rep):
    """Sites whose live bytes only rise across the growth samples: (id, first, last, rises). A series qualifies with
    at least G_MIN_SAMPLES samples, no step down, and G_MIN_RISES steps up."""
    g = rep.get("growth") or {}
    out = []
    for sid, ser in (g.get("sites") or {}).items():
        if len(ser) < G_MIN_SAMPLES:
            continue
        rises = sum(1 for a, b in zip(ser, ser[1:]) if b > a)
        falls = sum(1 for a, b in zip(ser, ser[1:]) if b < a)
        if falls == 0 and rises >= G_MIN_RISES:
            out.append((sid, ser[0], ser[-1], rises))
    return sorted(out, key=lambda t: (-(t[2] - t[1]), t[0]))


def cmd_growth(args):
    rep = load(args.report)
    if not is_dynamic(rep):
        raise BadInput(f"{args.report}: not a dynamic report")
    static = load(args.static) if args.static else None
    ms = merged_sites(rep, static)
    g = rep.get("growth") or {}
    at = g.get("at", [])
    print(heading(f"growth: {len(at)} samples, one every {g.get('every_dispatches', '?')} dispatches", args.md))
    rows = []
    for sid, first, last, rises in growing_sites(rep):
        s = ms.get(sid) or {"id": sid, "kind": "?", "file": "?", "line": 0, "function": "?"}
        rows.append([sid, where(s), s["kind"], fmt(first), fmt(last), fmt(last - first), rises])
    if rows:
        print(table(["id", "where", "kind", "first", "last", "growth", "rises"], rows, args.md))
        return 1
    print(f"no site only rises (needs {G_MIN_SAMPLES}+ samples, no fall, {G_MIN_RISES}+ rises)")
    return 0


def loopcheck(small, large):
    """Sites whose live blocks at exit are larger in the run with the larger loop count: (id, small, large)."""
    ls, ll = {x["site"]: x for x in small.get("leaks", [])}, {x["site"]: x for x in large.get("leaks", [])}
    out = []
    for sid, x in ll.items():
        a = ls.get(sid, {"live": 0, "live_bytes": 0})
        if x["live"] > a["live"]:
            out.append((sid, a["live"], x["live"], a["live_bytes"], x["live_bytes"]))
    return sorted(out, key=lambda t: (-(t[4] - t[3]), t[0]))


def cmd_loopcheck(args):
    small, large = load(args.small), load(args.large)
    for p, d in ((args.small, small), (args.large, large)):
        if not is_dynamic(d):
            raise BadInput(f"{p}: not a dynamic report")
    static = load(args.static) if args.static else None
    ms = merged_sites(large, static)
    bad = loopcheck(small, large)
    print(heading(f"loop check: {len(bad)} sites grow with the loop count", args.md))
    rows = []
    for sid, a, b, ab, bb in bad:
        s = ms.get(sid) or {"id": sid, "kind": "?", "file": "?", "line": 0, "function": "?"}
        rows.append([sid, where(s), s["kind"], f"{a} -> {b}", f"{fmt(ab)} -> {fmt(bb)}"])
    if rows:
        print(table(["id", "where", "kind", "live blocks", "live bytes"], rows, args.md))
    return 1 if bad else 0


# ----- diff -----

def pct(old, new):
    if old == 0:
        return float("inf") if new > 0 else 0.0
    return (new - old) * 100.0 / old


def diff_reports(old, new, static=None, min_pct=10.0):
    """Per site and total comparison. Counts and bytes are per request when both reports give `requests`.
    Returns (rows, totals_rows). A row is (verdict, id, where, kind, field, old, new, pct)."""
    ro, rn = old.get("provenance", {}).get("requests"), new.get("provenance", {}).get("requests")
    norm = bool(ro) and bool(rn)
    so, sn = merged_sites(old, static), merged_sites(new, static)
    rows = []
    for sid in sorted(set(so) | set(sn)):
        a, b = so.get(sid), sn.get(sid)
        ref = b or a
        for field in ("count", "bytes", "zeroed_bytes", "copied_bytes", "peak_live_bytes", "live_bytes"):
            va = (a[field] / ro if norm else a[field]) if a else 0
            vb = (b[field] / rn if norm else b[field]) if b else 0
            if va == 0 and vb == 0:
                continue
            p = pct(va, vb)
            if abs(p) < min_pct:
                continue
            verdict = "new" if a is None else "gone" if b is None else "regression" if vb > va else "improvement"
            rows.append((verdict, sid, where(ref), ref["kind"], field, va, vb, p))
    trows = []
    for field in sorted(set(old.get("totals", {})) | set(new.get("totals", {}))):
        va, vb = old.get("totals", {}).get(field, 0), new.get("totals", {}).get(field, 0)
        if norm:
            va, vb = va / ro, vb / rn
        trows.append((field, va, vb, pct(va, vb)))
    return rows, trows, norm


def cmd_diff(args):
    old, new = load(args.old), load(args.new)
    for p, d in ((args.old, old), (args.new, new)):
        if not is_dynamic(d):
            raise BadInput(f"{p}: not a dynamic report")
    static = load(args.static) if args.static else None
    rows, trows, norm = diff_reports(old, new, static, args.min_pct)
    md = args.md
    unit = " (per request)" if norm else ""
    po, pn = old.get("provenance", {}), new.get("provenance", {})
    print(heading(f"allocation diff{unit}: {po.get('build', args.old)} -> {pn.get('build', args.new)}", md))
    print(table(["total", "old", "new", "change"], [[f, fmt(a), fmt(b), "new" if p == float("inf") else f"{p:+.1f}%"] for f, a, b, p in trows], md))
    order = {"regression": 0, "new": 1, "improvement": 2, "gone": 3}
    rows.sort(key=lambda r: (order[r[0]], -abs(r[5] - r[6])))
    print()
    print(table(["verdict", "id", "where", "kind", "field", "old", "new", "change"],
                [[v, i, w, k, f, fmt(a), fmt(b), "new" if p == float("inf") else f"{p:+.1f}%"] for v, i, w, k, f, a, b, p in rows], md))
    if args.fail_over is not None:
        bad = [r for r in rows if r[0] in ("regression", "new") and r[4] in ("count", "bytes") and r[7] > args.fail_over]
        if bad:
            print(f"\nFAIL: {len(bad)} site fields grew more than {args.fail_over}%", file=sys.stderr)
            return 1
    return 0


# ----- suspicious -----

def dynamic_findings(rep, static=None):
    """Findings of the dynamic rules. Per-request rules need provenance.requests and are skipped without it."""
    ms = merged_sites(rep, static)
    n = rep.get("provenance", {}).get("requests")
    out = []
    frames = []
    for s in sorted(ms.values(), key=lambda s: s["id"]):
        if s["id"] == RUNTIME_ID:
            continue
        kind, cnt = s["kind"], s["count"]
        hist = s["size_hist"]
        if n and kind in ALLOC_KINDS and cnt / n >= T_PER_REQUEST and s["hot"] is not False \
                and sum(1 for h in hist if h) == 1 and s["frees"] >= T_NOFREE_SHARE * cnt:
            out.append(("alloc-per-request", s["id"], where(s),
                        f"{cnt / n:.2f} allocations per request, one size class, all freed: reuse one buffer (hoist, pool or slice)"))
        if kind == "frame":
            frames.append(s)
        if kind in ("bytes_new", "bytes_from_str", "arena_bytes") and s["bytes"] > 0 \
                and s["zeroed_bytes"] >= T_OVERWRITE * s["bytes"] and s["copied_bytes"] >= T_OVERWRITE * s["bytes"]:
            out.append(("zero-then-overwrite", s["id"], where(s),
                        f"{fmt(s['zeroed_bytes'])} bytes zeroed and {fmt(s['copied_bytes'])} copied over them: bytes_with_cap and push avoids the zeroing"))
        if kind in ALLOC_KINDS and s["bytes"] > 0 and s["copied_bytes"] >= T_OVERWRITE * s["bytes"] \
                and s["frees"] > 0 and s["short_lived"] >= T_SHORT * s["frees"]:
            out.append(("copy-then-drop", s["id"], where(s),
                        f"{fmt(s['copied_bytes'])} bytes copied into blocks mostly freed in the same dispatch: a slice would avoid the copy"))
        if n and kind == "bytes_grow" and cnt / n >= T_GROW_PER_REQ:
            out.append(("grow-realloc", s["id"], where(s), f"grows {cnt / n:.2f} times per request: size the buffer with bytes_with_cap"))
        if kind in ALLOC_KINDS and cnt >= T_NOFREE_MIN and s["live"] >= T_NOFREE_SHARE * cnt:
            out.append(("no-free", s["id"], where(s), f"{fmt(s['live'])} of {fmt(cnt)} blocks still live at exit: leak or unbounded growth"))
    if n and frames:
        per = sum(f["count"] for f in frames) / n
        if per >= T_FRAMES_PER_REQ:
            z = sum(f["zeroed_bytes"] for f in frames) / n
            top = ", ".join(where(f) for f in sorted(frames, key=lambda f: -f["count"])[:4])
            out.append(("frame-per-call", "-", "program", f"{per:.2f} frames per request, {fmt(z)} bytes zeroed per request ({top})"))
    return out


def cmd_suspicious(args):
    doc = load(args.file)
    static = load(args.static) if args.static else None
    if is_static(doc):
        fs = static_findings(doc)
    elif is_dynamic(doc):
        fs = dynamic_findings(doc, static)
        if static:
            fs += static_findings(static)
    else:
        raise BadInput(f"{args.file}: unknown schema")
    print(heading(f"suspicious allocation patterns ({len(fs)})", args.md))
    print(f"thresholds: per-request >= {T_PER_REQUEST}, frames/request >= {T_FRAMES_PER_REQ}, overwrite/copy share >= {T_OVERWRITE}, "
          f"short-lived share >= {T_SHORT}, grow/request >= {T_GROW_PER_REQ}, no-free >= {T_NOFREE_SHARE} of >= {T_NOFREE_MIN}")
    for rule, sid, loc, msg in fs:
        print(f"- {rule} {sid} {loc}: {msg}")


# ----- core map -----

CORE_RE = re.compile(r"^\s*//\s*core:\s*(.*)$")
FN_RE = re.compile(r"^\s*(?:pub\s+)?(?:idempotent\s+)?(?:nocancel\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)")


def parse_core_map(paths):
    """Core pieces: the `// core:` comment (lane 015 provisional format) attached to the next `fn`."""
    pieces = []
    for p in paths:
        try:
            with open(p) as fh:
                lines = fh.read().splitlines()
        except OSError as e:
            raise BadInput(f"{p}: {e}")
        pending = None
        for i, line in enumerate(lines, 1):
            m = CORE_RE.match(line)
            if m:
                kv = dict(re.findall(r"(\w+)=(\S+)", m.group(1)))
                pending = (kv, i)
                continue
            f = FN_RE.match(line)
            if f and pending:
                pieces.append({"file": p, "line": pending[1], "fn": f.group(1), "meta": pending[0]})
                pending = None
            elif line.strip() and not line.strip().startswith("//"):
                pending = None
    return pieces


def reachable(static, fn):
    calls = {f["name"]: f["calls"] for f in static["functions"]}
    seen, stack = set(), [fn]
    while stack:
        f = stack.pop()
        if f in seen or f not in calls:
            continue
        seen.add(f)
        stack.extend(calls[f])
    return seen


def on_cycle(static, fn):
    calls = {f["name"]: f["calls"] for f in static["functions"]}
    seen, stack = set(), list(calls.get(fn, []))
    while stack:
        f = stack.pop()
        if f == fn:
            return True
        if f in seen:
            continue
        seen.add(f)
        stack.extend(calls.get(f, []))
    return False


def check_core_map(pieces, static, report=None, ignore_frames=False):
    """Returns a list of (level, id, message), level in {fail, note}."""
    sites_by_fn = {}
    for s in static["sites"]:
        sites_by_fn.setdefault(s["function"], []).append(s)
    ms = merged_sites(report, static) if report else {}
    out = []
    for p in pieces:
        meta, cid = p["meta"], p["meta"].get("id", p["fn"])
        claim = meta.get("alloc")
        if claim is None:
            out.append(("note", cid, f"{p['file']}:{p['line']}: core comment without alloc="))
            continue
        fns = reachable(static, p["fn"])
        if not fns:
            out.append(("fail", cid, f"{p['file']}:{p['line']}: function `{p['fn']}` not in the static report"))
            continue
        allocating = [s for f in fns for s in sites_by_fn.get(f, [])
                      if set(s["effects"]) & ALLOCISH_EFFECTS and not (ignore_frames and s["kind"] == "frame")]
        # What the run saw at the sites reachable from the piece (lane 020): the evidence line for every piece.
        ran = [ms[s["id"]] for f in fns for s in sites_by_fn.get(f, [])
               if s["id"] in ms and ms[s["id"]]["count"] > 0 and not (ignore_frames and s["kind"] == "frame")] if report else []
        if report:
            out.append(("info", cid, "run: %s allocation(s), %s byte(s) at %d site(s) reachable from `%s`" % (
                fmt(sum(m["count"] for m in ran)), fmt(sum(m["bytes"] for m in ran)), len(ran), p["fn"])))
        if claim == "no":
            if allocating:
                w = ", ".join(f"{s['kind']}@{s['file']}:{s['line']}" for s in allocating[:3])
                out.append(("fail", cid, f"alloc=no but {len(allocating)} allocating site(s) reachable from `{p['fn']}`: {w}"))
            elif ran:
                out.append(("fail", cid, f"alloc=no but {len(ran)} site(s) allocated at run time"))
        elif claim == "bounded":
            in_loop = [s for s in allocating if s["loop_depth"] > 0 or any(on_cycle(static, f) for f in [s["function"]])]
            if in_loop:
                w = ", ".join(f"{s['kind']}@{s['file']}:{s['line']}" for s in in_loop[:3])
                out.append(("fail", cid, f"alloc=bounded but allocation in a loop or recursion: {w}"))
        elif claim == "yes":
            if not allocating:
                out.append(("note", cid, f"alloc=yes but no allocating site found from `{p['fn']}` (stale claim?)"))
            elif report and not ran:
                out.append(("note", cid, f"alloc=yes but nothing allocated at run time under `{p['fn']}` (path not exercised, or a stale claim)"))
        else:
            out.append(("note", cid, f"alloc={claim}: unknown value"))
    return out


def cmd_core_map(args):
    static = load(args.static)
    if not is_static(static):
        raise BadInput(f"{args.static}: not a static site list")
    report = load(args.report) if args.report else None
    res = check_core_map(parse_core_map(args.files), static, report, args.ignore_frames)
    print(heading(f"core map alloc check ({sum(1 for r in res if r[0] != 'info')} findings{', run evidence from ' + args.report if report else ''})", args.md))
    for level, cid, msg in res:
        print(f"- {level.upper()} {cid}: {msg}")
    return 1 if any(r[0] == "fail" for r in res) else 0


def main(argv=None):
    ap = argparse.ArgumentParser(prog="alloc_report.py", description=__doc__.split("\n")[0])
    ap.add_argument("--md", action="store_true", help="markdown output")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("static"); p.add_argument("file"); p.add_argument("--profile", action="append", default=[])
    p = sub.add_parser("summary"); p.add_argument("report"); p.add_argument("--static")
    p = sub.add_parser("top"); p.add_argument("report"); p.add_argument("--static"); p.add_argument("-n", type=int, default=10)
    p.add_argument("--by", choices=sorted(TOP_KEYS), default="bytes")
    p = sub.add_parser("diff"); p.add_argument("old"); p.add_argument("new"); p.add_argument("--static")
    p.add_argument("--min-pct", type=float, default=10.0); p.add_argument("--fail-over", type=float)
    p = sub.add_parser("suspicious"); p.add_argument("file"); p.add_argument("--static")
    p = sub.add_parser("leaks"); p.add_argument("report"); p.add_argument("--static")
    p = sub.add_parser("growth"); p.add_argument("report"); p.add_argument("--static")
    p = sub.add_parser("loopcheck"); p.add_argument("small"); p.add_argument("large"); p.add_argument("--static")
    p = sub.add_parser("core-map"); p.add_argument("files", nargs="+"); p.add_argument("--static", required=True)
    p.add_argument("--report"); p.add_argument("--ignore-frames", action="store_true")
    for sp in sub.choices.values():
        sp.add_argument("--md", action="store_true", default=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    try:
        r = {"static": cmd_static, "summary": cmd_summary, "top": cmd_top, "diff": cmd_diff,
             "suspicious": cmd_suspicious, "core-map": cmd_core_map, "leaks": cmd_leaks,
             "growth": cmd_growth, "loopcheck": cmd_loopcheck}[args.cmd](args)
    except BadInput as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    return r or 0


if __name__ == "__main__":
    sys.exit(main())
