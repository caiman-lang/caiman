#!/usr/bin/env python3
"""Rules R1 to R9 of the ownership-shape grid (design study 5.3) as pure functions: no I/O, no clock, no process.

A side (head or base) of one cell is normalised to
  chk   None when the checker accepts, else the first error code
  ref   {"a": (exit, stdout sha), "b": (exit, stdout sha)}: the reference interpreter at the counts a and b
  eng   {group: E} for the engine leg groups mir, astc and mirc; E = dict(
          refuse  None, or the refusal form (the engine does not take the program)
          err     None, or the worst of MEM > OUT > CC > WERR over the group's runs
          live    None, or (live at a, live at b) from build F
          infra   True when a run has no verdict (the wall backstop, R8))
`side_from_record` builds that from one raw record of the runner; `from_t60` does it for a record of the T60 review.
"""
import sys
sys.dont_write_bytecode = True
import re

RANK = {None: 0, "WERR": 1, "CC": 2, "OUT": 3, "MEM": 4}
BLOCKING = ["HEAD-ONLY", "HEAD-WORSE", "NEW-REFUSAL", "REF-CHANGED", "ENG-NEW-REFUSAL"]
ORDER = ["HEAD-ONLY", "HEAD-WORSE", "NEW-REFUSAL", "REF-CHANGED", "ENG-NEW-REFUSAL", "INFRA", "BASE-KEPT", "HEAD-FIX(part)", "HEAD-FIX(refuses)",
         "HEAD-FIX(emits)", "HEAD-FIX", "NEW-ACCEPT", "ENG-REFUSED", "OK", "REFUSED"]
GROUPS = ("mir", "astc", "mirc")
BIG = 2 ** 62     # a live counter that went below zero reads as a huge unsigned number


def worst(errs):
    errs = [e for e in errs if e]
    return max(errs, key=lambda e: RANK[e]) if errs else None


def flat(live):
    return live is None or live[0] == live[1]


def leak_cmp(h, b):
    """R7. h, b = (live a, live b) of a side without an error. -> HEAD-ONLY | BASE-KEPT | HEAD-FIX | OK, growth first, the count at b second."""
    gh, gb = h[1] - h[0], b[1] - b[0]
    if gh != gb:
        if gh > gb:
            return "HEAD-ONLY"
        return "HEAD-FIX" if gh == 0 else "BASE-KEPT"
    if h[1] != b[1]:
        if h[1] > b[1]:
            return "HEAD-ONLY"
        return "HEAD-FIX" if gh == 0 else "BASE-KEPT"
    return "OK" if gh == 0 else "BASE-KEPT"


def engine_class(h, b):
    """One engine leg group of one cell when both sides pass the checker (R5 to R8). -> (class, reason)"""
    if h.get("infra") or b.get("infra"):
        return "INFRA", "no verdict on %s" % ("head" if h.get("infra") else "base")
    if h["refuse"] and b["refuse"]:
        return "ENG-REFUSED", (h["refuse"] if h["refuse"] == b["refuse"] else "%s (base: %s)" % (h["refuse"], b["refuse"]))
    if h["refuse"]:   # the base ran it
        if b["err"] is None and flat(b["live"]):
            return "ENG-NEW-REFUSAL", h["refuse"]
        return "HEAD-FIX(refuses)", h["refuse"]
    if b["refuse"]:   # the head newly emits: judged alone
        if h["err"] is not None:
            return "HEAD-ONLY", "newly emitted and %s" % h["err"]
        if not flat(h["live"]):
            return "HEAD-ONLY", "newly emitted and live %d/%d" % tuple(h["live"])
        return "HEAD-FIX(emits)", b["refuse"]
    he, be = h["err"], b["err"]
    if he and not be:
        return "HEAD-ONLY", he
    if he and be:
        if he == "MEM" and be != "MEM":
            return "HEAD-WORSE", "%s on the base, MEM on the head" % be
        return "BASE-KEPT", "%s / %s" % (he, be)
    if be:            # the head has no error
        if not flat(h["live"]):
            return "HEAD-FIX(part)", "base %s, head live %d/%d" % ((be,) + tuple(h["live"]))
        return "HEAD-FIX", be
    if h["live"] is None or b["live"] is None:
        return "OK", ""
    c = leak_cmp(h["live"], b["live"])
    return c, ("live %d/%d against %d/%d" % (tuple(h["live"]) + tuple(b["live"]))) if c != "OK" else ""


def accepted_class(e):
    """R3: one head group of a cell the base refuses, judged alone. -> (class, reason)"""
    if e.get("infra"):
        return "INFRA", "no verdict on head"
    if e["refuse"]:
        return "ENG-REFUSED", e["refuse"]
    if e["err"]:
        return "HEAD-ONLY", "newly accepted and %s" % e["err"]
    if not flat(e["live"]):
        return "HEAD-ONLY", "newly accepted and live %d/%d" % tuple(e["live"])
    return "NEW-ACCEPT", ""


def first(classes):
    return min(classes, key=ORDER.index) if classes else "OK"


def cell_class(h, b):
    """R1 to R4 and R9. -> (class, {group: (class, reason)}). A refused pair is REFUSED whatever the codes (the reason says when they differ)."""
    if h["chk"] and b["chk"]:
        return "REFUSED", {"checker": ("REFUSED", h["chk"] if h["chk"] == b["chk"] else "%s (base: %s)" % (h["chk"], b["chk"]))}
    if h["chk"]:
        return "NEW-REFUSAL", {"checker": ("NEW-REFUSAL", h["chk"])}
    if b["chk"]:
        per = {g: accepted_class(e) for g, e in h["eng"].items()}
        return first([c for c, _ in per.values()]), per
    if refs_differ(h["ref"], b["ref"]):
        return "REF-CHANGED", {"interp": ("REF-CHANGED", "the reference output or exit differs between head and base")}
    per = {g: engine_class(h["eng"][g], b["eng"][g]) for g in GROUPS if g in h["eng"] and g in b["eng"]}
    return first([c for c, _ in per.values()]), per


def refs_differ(h, b):
    """R4: the reference at a count both sides have."""
    return any(h[k] != b[k] for k in h if k in b)


def right(side, groups=("astc",)):
    """Absolute verdict of one side for the round metric: accepted, no refusal, no engine error, flat live count.
    None = not applicable (the checker refuses, or a group is missing, refused or has no verdict)."""
    if side["chk"]:
        return None
    ok = True
    for g in groups:
        e = side["eng"].get(g)
        if e is None or e.get("refuse") or e.get("infra"):
            return None
        ok = ok and e["err"] is None and flat(e["live"])
    return ok


# ------------------------------------------------------------------ the runner's raw records
# A run (rr) is {"rc": int | "CPU" | "WALL" | "NOSTART", "osha": sha of stdout, "kind": report kind or "", "live": int | None, "code": refusal form}.
def _ref_of(rr):
    return (rr["rc"], rr["osha"])


def _run_err(rr, want):
    """The error one run of a program shows against the reference `want` = (exit, stdout sha) at the same count. -> None | OUT | MEM"""
    rc = rr["rc"]
    if rc == "CPU":
        return "OUT"
    if rr.get("kind") or (isinstance(rc, int) and rc < 0):
        return "MEM"
    if rc != want[0] or rr["osha"] != want[1]:
        return "OUT"
    return None


def _wall(rr):
    return rr is not None and rr["rc"] in ("WALL", "NOSTART")


def c_group(g, ref):
    """The AST C group (or the MIR C group) from {"refuse": form | None, "werr": bool, "cc": bool, "runs": {"G": {"a": rr, "b": rr}, "F": {..}}}."""
    if g is None:
        return None
    if g.get("refuse"):
        return dict(refuse=g["refuse"], err=None, live=None, infra=False)
    errs, infra, lv = [], False, {}
    if g.get("werr"):
        errs.append("WERR")
    if g.get("cc"):
        errs.append("CC")
    for build in ("G", "F"):
        for n in ("a", "b"):
            rr = (g.get("runs", {}).get(build) or {}).get(n)
            if rr is None:
                continue
            if _wall(rr):
                infra = True
                continue
            want = ref.get(n)
            errs.append(_run_err(rr, want) if want else ("MEM" if rr.get("kind") else None))
            if build == "F":
                lv[n] = rr.get("live")
    live = None
    if "a" in lv and "b" in lv and all(isinstance(v, int) for v in lv.values()):
        if any(v >= BIG for v in lv.values()):
            errs.append("MEM")      # the counter went below zero
        else:
            live = (lv["a"], lv["b"])
            if lv["b"] < lv["a"]:
                errs.append("OUT")  # a live count that falls from a to b
    return dict(refuse=None, err=worst(errs), live=live, infra=infra)


def mir_group(m, ref):
    """The MIR executor group from {"a": rr (CAIMAN_MIR_OPT=0 at a), "b": rr (OPT=1 at b)}. Exit 2 `not lowered to MIR yet` and exit 3 are refusals."""
    errs, refuse, infra = [], None, False
    for n in ("a", "b"):
        rr = m.get(n)
        if rr is None:
            continue
        if _wall(rr):
            infra = True
        elif rr["rc"] == 2 and "not lowered" in rr.get("code", ""):
            refuse = refuse or "not lowered"
        elif rr["rc"] == 3:
            refuse = refuse or ("verifier: " + rr.get("code", "")[:40])
        else:
            want = ref.get(n)
            errs.append(_run_err(rr, want) if want else None)
    return dict(refuse=refuse, err=None if refuse else worst(errs), live=None, infra=infra)


def side_from_record(rec):
    """One side of one cell or seed from the runner's raw record -> the dict `cell_class` takes."""
    ref = {n: _ref_of(rr) for n, rr in (rec.get("ref") or {}).items() if rr is not None}
    side = dict(chk=rec.get("chk"), ref=ref, eng={})
    if side["chk"]:
        return side
    if any(_wall(rr) for rr in (rec.get("ref") or {}).values() if rr is not None):
        for g in ("mir", "astc"):
            side["eng"][g] = dict(refuse=None, err=None, live=None, infra=True)
        return side
    if rec.get("mir") is not None:
        side["eng"]["mir"] = mir_group(rec["mir"], ref)
    if rec.get("astc") is not None:
        side["eng"]["astc"] = c_group(rec["astc"], ref)
    if rec.get("mirc") is not None:
        side["eng"]["mirc"] = c_group(rec["mirc"], ref)
    return side


def group_summary(g):
    """-> (first report kind, live counts of build F) of one raw C group, for the reports."""
    g = g or {}
    kind = ""
    for build in ("G", "F"):
        for n in ("a", "b"):
            rr = (g.get("runs", {}).get(build) or {}).get(n)
            if rr and rr.get("kind") and not kind:
                kind = rr["kind"]
    f = g.get("runs", {}).get("F") or {}
    live = None
    if f.get("a") and f.get("b") and isinstance(f["a"].get("live"), int) and isinstance(f["b"].get("live"), int):
        live = (f["a"]["live"], f["b"]["live"])
    return kind, live


# ------------------------------------------------------------------ adapter for the T60 review's records
def from_t60(r):
    """One record of the T60 review's all.jsonl (probe.py) -> a side. The reference is the head's interpreter at n = 5."""
    irc, ref = r["interp"]["rc"], r["interp"]["out"]
    code = None
    if irc != 0 and r["emit"]["rc"] != 0:
        m = re.search(r"error\[(E\d+)\]", r["interp"]["err"])
        code = m.group(1) if m else "refused"
    side = dict(chk=code, ref={"a": (irc, ref)}, eng={})
    if code:
        return side
    errs = []
    for lvl in ("mir0", "mir1"):
        m = r[lvl]
        if m["rc"] != irc or m["out"] != ref:
            errs.append("OUT")
    side["eng"]["mir"] = dict(refuse=None, err=worst(errs), live=None)
    if r["emit"]["rc"] != 0:
        side["eng"]["astc"] = dict(refuse=r["emit"]["err"][:60], err=None, live=None)
        return side
    errs = []
    for k in ("cO0", "cO2"):
        x = r.get(k)
        if x is None:
            continue
        if x["rc"] == "CC_FAIL":
            errs.append("CC")
        elif x.get("kind") or x["rc"] != 0:
            errs.append("MEM" if (x.get("kind") or not isinstance(x["rc"], int) or x["rc"] < 0) else "OUT")
        elif x["out"] != ref:
            errs.append("OUT")
    w = r.get("werr")
    if w and w["rc"] != 0:
        errs.append("WERR")
    d = r.get("dh")
    if d:
        if d["rc"] == "CC_FAIL":
            errs.append("CC")
        elif d["notlive"] or d["rc"] != 0:
            errs.append("MEM")
        elif d.get("out") != ref:
            errs.append("OUT")
    l2, l4 = r.get("live200"), r.get("live400")
    live = (l2, l4) if isinstance(l2, int) and isinstance(l4, int) and l2 < BIG else None
    if live is None and l2 is not None:
        errs.append("MEM")   # the live build crashed or its counter went below zero
    side["eng"]["astc"] = dict(refuse=None, err=worst(errs), live=live)
    return side
