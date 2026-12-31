#!/usr/bin/env python3
"""The program writer of the ownership-shape grid, grammar G1 (lane 575).

  gen.py --check                    regenerate every cell and compare with manifests/G1.tsv byte for byte
  gen.py --compare OGDIR            compare every S-F program with the prototype's output dir (manifest.json)
  gen.py --out DIR                  write one program per cell and DIR/manifest.json
  gen.py --batch IDS.txt --cells-per-program 50 --out DIR    write batch programs and DIR/batches.json
  gen.py --count                    the axis sizes, the full product, the tiers

A cell is (owner, delivery, payload, bind, wrapper, consumer, context). Its program is the declarations its atoms need, one
helper function when the context is not the plain loop, and the main loop `let n = 5;` (the harness rewrites the count).
Tiers S to F are the prototype's cells, ids and texts (study 5.1); tier T (D6) is the checker grid of the temporary study.
"""
import sys
sys.dont_write_bytecode = True
import hashlib, itertools, json, os

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import grammar as G
from grammar import (ALL_WRAPS, BINDS, CONS, CTXS, DECLS, DELIVS, HB_WRAPS, OWNERS, PATH, PTYPE, SEED_IDS, TIERS_ORDER, WRAPS)

MANIFEST = os.path.join(HERE, "manifests", "G1.tsv")
VERSIONS = ("G1",)


def par(e, ctl):
    return "(%s)" % e if ctl else e


def blk(stmts, e):
    return "{ " + " ".join(list(stmts) + [e]) + " }"


class St:
    def __init__(self):
        self.outer, self.frames, self.e, self.ctl, self.needs, self.need_try = [], [[]], "", False, set(), False

    def all(self):
        out = [s for f in self.frames for s in f]
        self.frames = [[]]
        return out


def leaf(owner, deliv, pay, bind, arg, sfx):
    """-> St for the producer: the owner delivered by `deliv`, its field of class `pay`, bound by `bind`."""
    s = St()
    mk = "mk" + owner
    s.needs.add(mk)
    if deliv == "call":
        o = "%s(%s)" % (mk, arg)
    elif deliv in ("tryE", "try"):
        f = mk + ("E" if deliv == "tryE" else "Z")
        s.needs.add(f)
        s.need_try = True
        o = "%s(%s)?" % (f, arg)
    elif deliv == "blk":
        o = "{ %s(%s) }" % (mk, arg)
    elif deliv == "if":
        o = "(if %s %% 2 == 0 { %s(%s) } else { %s(%s + 1) })" % (arg, mk, arg, mk, arg)
    elif deliv == "match":
        o = "(match %s %% 2 { 0 => %s(%s), _ => %s(%s + 1) })" % (arg, mk, arg, mk, arg)
    elif deliv == "name":
        s.frames[-1].append("let x%s = %s(%s);" % (sfx, mk, arg))
        o = "x" + sfx
    elif deliv in ("tryname", "trynameE"):
        f = mk + ("E" if deliv == "trynameE" else "Z")
        s.needs.add(f)
        s.need_try = True
        s.frames[-1].append("let r%s = %s(%s);" % (sfx, f, arg))
        o = "r%s?" % sfx
    else:
        raise KeyError(deliv)
    f = PATH[owner][pay]
    e = "%s.%s" % (o, f) if f else o
    if bind == "d":
        s.e = e
    elif bind == "let1":
        s.frames[-1].append("let t%s = %s;" % (sfx, e))
        s.e = "t" + sfx
    elif bind == "let2":
        s.frames[-1].append("let t%s = %s;" % (sfx, e))
        s.frames[-1].append("let c%s = t%s;" % (sfx, sfx))
        s.e = "c" + sfx
    return s


def build_value(lf, ops, arg="i", sfx=""):
    """lf = (owner, deliv, pay, bind). Applies the wrapper ops to the leaf. -> St"""
    owner, deliv, pay, bind = lf
    s = leaf(owner, deliv, pay, bind, arg, sfx)
    n = 0
    for idx, op in enumerate(ops):
        if op == "F":
            s.frames.append([])
        elif op == "B":
            st = s.frames.pop() if len(s.frames) > 1 else s.all()
            s.e, s.ctl = blk(st, s.e), False
        elif op == "BA":
            s.e, s.ctl = blk(s.all(), s.e), False
        elif op == "L":
            n += 1
            nm = "z%d%s" % (n, sfx)
            s.frames[-1].append("let %s = %s;" % (nm, s.e))
            s.e, s.ctl = nm, False
        elif op in ("I:same", "M:same"):
            s2 = build_value(lf, ops[:idx], "%s + 1" % arg, sfx)
            a, b = blk(s.all(), s.e), blk(s2.all(), s2.e)
            s.outer += s2.outer
            s.e = ("if %s %% 2 == 0 %s else %s" % (arg, a, b)) if op[0] == "I" else ("match %s %% 2 { 0 => %s, _ => %s }" % (arg, a, b))
            s.ctl = True
        elif op in ("I:two", "M:two"):
            s2 = build_value(lf, ops[:idx], "%s + 1" % arg, sfx + "b")
            s.frames[-1] += s2.all()
            s.outer += s2.outer
            a, b = s.e, s2.e
            s.e = ("if %s %% 2 == 0 { %s } else { %s }" % (arg, a, b)) if op[0] == "I" else ("match %s %% 2 { 0 => %s, _ => %s }" % (arg, a, b))
            s.ctl = True
        elif op in ("I:outer", "I:owned"):
            if op == "I:outer":   # an outer field binding of the same delivery, made before the statement
                s0 = leaf(owner, deliv if deliv in ("tryname", "trynameE", "name") else "call", pay, "let1", "3", "0")
                s.outer += s0.all()
                s.needs |= s0.needs
                s.need_try = s.need_try or s0.need_try
                e0 = s0.e
            else:                 # a field of an owned local made before the statement
                s.outer.append("let x0 = mk%s(3);" % owner)
                f = PATH[owner][pay]
                e0 = "x0.%s" % f if f else "x0"
            s.e, s.ctl = "if %s %% 2 == 0 { %s } else { %s }" % (arg, s.e, e0), True
        elif op == "A":
            s.e, s.ctl = "arena ar %s" % blk(s.all(), s.e), True
        elif op == "W":
            s.needs.add("Doc")
            s.need_try = True
            s.e, s.ctl = "{ with x = mk(%s)? %s }" % (arg, blk(s.all(), s.e)), False
        elif op == "H":
            # a call argument: an `if`, `match` or `arena` value needs no parentheses there (lane 571's twins p2 to p4);
            # in tiers S to F `hb` is applied to a leaf or a block, so their texts do not change.
            s.needs.add("hb")
            s.e, s.ctl = "hb(%s)" % s.e, False
        else:
            raise KeyError(op)
    return s


def consume(cons, s, ptype):
    """-> (statements, needs_try). The value is s.e; statements use `t` and `i`."""
    e, p = s.e, par(s.e, s.ctl)
    ok = "Ok(_)" if ptype.startswith("Result") else "Some(_)"
    T = {
        "discard": ["discard %s;" % p, "s = s + 1;"],
        "stmt": ["%s;" % e, "s = s + 1;"],
        "print": ["print(%s);" % e, "s = s + 1;"],
        "eq_ne": ["if %s == bytes_new(9) { s = s + 10; } else { s = s + 1; }" % p],
        "eq_eq": ["if %s == bytes_new(3) { s = s + 10; } else { s = s + 1; }" % p],
        "ne_let": ["let q = %s != bytes_new(9);" % p, "if q { s = s + 1; }"],
        "while_ne": ["var j = 0;", "while j < 2 && %s != bytes_new(9) { j = j + 1; s = s + 1; }" % p],
        "sz": ["s = s + sz(%s);" % e], "peek": ["s = s + peek(%s);" % e],
        "let_sz": ["let v = %s;" % e, "s = s + sz(v);"], "let_peek": ["let v = %s;" % e, "s = s + peek(v);"],
        "let_copy2": ["let v = %s;" % e, "let v2 = v;", "s = s + peek(v) + peek(v2);"],
        "sz_ret": ["s = s + sz(%s) + { if i %% 3 == 0 { return RET; } 1 };" % e],
        "sz_brk": ["s = s + sz(%s) + { if i == 3 { break; } 1 };" % e],
        "sz_cont": ["s = s + sz(%s) + { if i == 3 { i = i + 1; continue; } 1 };" % e],
        "sz_try": ["s = s + sz(%s) + chk(i)?;" % e],
        "fld_c": ["s = s + %s.c;" % p], "fld_b_sz": ["s = s + sz(%s.b);" % p], "let_fld_b": ["let v = %s.b;" % p, "s = s + sz(v);"],
        "wsz": ["s = s + wsz(%s);" % e], "if_fld_c": ["if %s.c == 1 { s = s + 1; }" % p],
        "let_w": ["let v = %s;" % e, "s = s + sz(v.b) + v.c;"],
        "let_n": ["let v = %s;" % e, "s = s + sz(v.buf) + v.k;"],
        "tag": ["if %s is %s { s = s + 1; }" % (p, "None" if ptype == "NodeOpt" else ok)],
        "eq_none": ["if %s == None { s = s + 10; } else { s = s + 1; }" % p],
        "let_tag": ["let v = %s;" % e, "if v is %s { s = s + 1; }" % ok],
        "vlen": ["s = s + vec_len(%s);" % e], "let_vlen": ["let v = %s;" % e, "s = s + vec_len(v);"],
        "add": ["s = s + %s;" % p],
        "mv_param": ["s = s + eat(%s);" % e], "mv_paramw": ["s = s + eatw(%s);" % e],
        "mv_struct": ["let v = W { b: %s, c: 2 };" % e, "s = s + sz(v.b);"],
        "mv_some": ["let v = Some(%s);" % e, "if v is Some(_) { s = s + 1; }"],
        "mv_var": ["var v = bytes_new(1);", "v = %s;" % e, "s = s + sz(v);"],
        "mv_match": ["s = s + match %s { %s => sz(b), _ => 0 };" % (e, "Ok(b)" if ptype.startswith("Result") else "Some(b)")],
        "mv_destr": ["let W { b, c } = %s;" % e, "s = s + sz(b) + c;"],
    }
    if cons == "mv_ret":
        return None, None
    return T[cons], cons == "sz_try"


def program(cell):
    """cell = (owner, deliv, pay, bind, wrap, cons, ctx) -> source text, or None when the combination has no program."""
    owner, deliv, pay, bind, wrap, cons, ctx = cell
    if pay not in PATH[owner]:
        return None
    ptype = PTYPE[pay]
    takes = CONS[cons][0]
    if takes != "*" and ptype not in takes.split("|"):
        return None
    if wrap in HB_WRAPS and ptype != "Bytes":
        return None
    s = build_value((owner, deliv, pay, bind), ALL_WRAPS[wrap])
    needs = set(s.needs) | set(CONS[cons][1])
    if cons == "mv_ret":   # the value is returned by a helper: fn g(i: Int): T { <pre> V }
        if ctx != "loop" or s.outer:
            return None
        rt = "Bytes" if ptype == "Bytes" else "W"
        if s.need_try:
            helper = "fn g(i: Int): Result[AppError, %s] { %s }" % (rt, " ".join(s.all() + ["Ok(%s)" % s.e]))
            body = ["match g(i) { Ok(x) => { s = s + %s; }, Err(_) => { s = s + 100; } }" % ("sz(x)" if rt == "Bytes" else "sz(x.b)")]
        else:
            helper = "fn g(i: Int): %s { %s }" % (rt, " ".join(s.all() + [s.e]))
            body = ["let x = g(i);", "s = s + %s;" % ("sz(x)" if rt == "Bytes" else "sz(x.b)")]
        return render(needs, helper, body, "")
    stmts, ctry = consume(cons, s, ptype)
    need_try = s.need_try or ctry
    stmts = s.outer + s.all() + stmts
    if cons in ("sz_brk", "sz_cont") and ctx != "loop":
        return None
    if cons == "sz_ret" and ctx == "loop":
        return None
    if need_try and ctx != "tryfn":
        return None
    if ctx == "loop":
        return render(needs, "", stmts, "")
    ret = {"fn": "s", "tryfn": "Ok(s)", "flow": "s"}[ctx]
    body = " ".join(stmts).replace("RET", ret)
    if ctx == "fn":
        helper = "fn f(i: Int): Int { var s = 0; %s s }" % body
        call = ["s = s + f(i);"]
        eff = ""
    elif ctx == "tryfn":
        needs.add("AppError")
        helper = "fn f(i: Int): Result[AppError, Int] { var s = 0; %s Ok(s) }" % body
        call = ["s = s + match f(i) { Ok(v) => v, Err(_) => 100 };"]
        eff = ""
    else:
        helper = "fn worker(i: Int): Int with Suspend { var s = 0; yield(); %s yield(); s }" % body
        call = ["let h = spawn worker(i);", "s = s + h.join();"]
        eff = " with Spawn, Suspend"
    return render(needs, helper, call, eff)


def closure(needs):
    out, seen = [], set()

    def visit(n):
        if n in seen:
            return
        seen.add(n)
        for d in DECLS[n][1]:
            visit(d)
        out.append(n)
    for n in sorted(needs):
        visit(n)
    return out


def render(needs, helper, body, eff):
    pre = "\n".join(DECLS[n][0] for n in closure(needs))
    return "%s\n%s\npub fn main()%s {\n    let n = 5;\n    var i = 0;\n    var s = 0;\n    while i < n {\n%s\n        i = i + 1;\n    }\n    print(s);\n}\n" % (
        pre, helper, eff, "\n".join("        " + l for l in body))


def cid(cell):
    return "%s.%s.%s.%s-%s-%s-%s" % tuple(cell)


def parse_id(i):
    lf, wrap, cons, ctx = i.split("-")
    owner, deliv, pay, bind = lf.split(".")
    return (owner, deliv, pay, bind, wrap, cons, ctx)


def natural_ctx(cell7):
    """The plain loop when the cell needs no `?`, else the Result-returning function."""
    for ctx in ("loop", "tryfn"):
        c = tuple(cell7[:6]) + (ctx,)
        if program(c) is not None:
            return c
    return None


# ------------------------------------------------------------------ the axes and the class key
def axes(cell7):
    owner, deliv, pay, bind, wrap, cons, ctx = cell7
    return dict(owner=owner, deliv=deliv, pay=pay, bind=bind, wrap=wrap, cons=cons, ckind=CONS[cons][2], ctx=ctx)


def class_key(cell7):
    """Rule A3 (study 5.5): owner | delivery family | wrapper family | consumer kind."""
    owner, deliv, pay, bind, wrap, cons, ctx = cell7
    return "|".join((owner, G.DELIV_FAMILY[deliv], G.WRAP_FAMILY[wrap], CONS[cons][2]))


# ------------------------------------------------------------------ the tiers
def _cons_for(spec, pay):
    if spec == "NONMOVE":
        return [c for c, (takes, _, kind) in CONS.items() if kind not in ("move", "exit") and (takes == "*" or PTYPE[pay] in takes.split("|"))]
    if spec == "MOVE":
        return [c for c, (takes, _, kind) in CONS.items() if kind == "move" and PTYPE[pay] in takes.split("|")]
    if isinstance(spec, dict):
        return list(spec[pay])
    return list(spec)


def tiers_sf():
    """-> {tier: [cell]} for S to F (cells may repeat across tiers; grid() removes repeats)."""
    T = {k: [] for k in G.TIERS_SF}
    for i in list(G.T60.values()) + list(G.F7.values()):   # S: a seed is never dropped by a later tier rule
        T["S"].append(parse_id(i))
    for tier in "ABCDEF":
        for b in G.TIER_BLOCKS[tier]:
            for o, dl, pay, bd, w, cx in itertools.product(b["owners"], b["delivs"], b["pays"], b["binds"], b["wraps"], b["ctxs"]):
                for c in _cons_for(b["cons"], pay):
                    T[tier].append((o, dl, pay, bd, w, c, cx))
    return T


def tier_t_cells():
    """Tier T (D6): every tuple the composition rules allow over the D6 axes (the grid() call drops what S to F hold)."""
    out = []
    for o, dl, (bd, pay), w in itertools.product(G.T_OWNERS, G.T_DELIVS, G.T_BINDPAY, G.T_WRAPS):
        for reader, c in G.T_CONS.get(PTYPE[pay], ()):
            out.append((o, dl, pay, bd, w, c, None))
    return out


def reader_of(cons):
    for rows in G.T_CONS.values():
        for reader, c in rows:
            if c == cons:
                return reader
    return None


def _resolve(c):
    return natural_ctx(c) if c[6] is None else (tuple(c) if program(c) is not None else None)


_GRID = {}


def grid(version="G1"):
    """-> (rows, by_tier). rows = [(id, tier, cell7, src)] in manifest order (tiers S, A, B, C, D, E, F, T), first tier wins."""
    if version not in VERSIONS:
        raise ValueError("unknown grammar version %r" % (version,))
    if version in _GRID:
        rows, bt = _GRID[version]
        return list(rows), dict(bt)
    tiers = tiers_sf()
    tiers["T"] = tier_t_cells()
    out, seen, by_tier = [], {}, {}
    for tier in TIERS_ORDER:
        for c in tiers[tier]:
            c7 = _resolve(c)
            if c7 is None:
                continue
            src = program(c7)
            h = hashlib.sha256(src.encode()).hexdigest()
            if h in seen:   # two cells with the same text (a wrapper that changes nothing for this leaf)
                continue
            seen[h] = cid(c7)
            out.append((cid(c7), tier, c7, src))
            by_tier[tier] = by_tier.get(tier, 0) + 1
    _GRID[version] = (tuple(out), dict(by_tier))
    return out, by_tier


def sha(src):
    return hashlib.sha256(src.encode()).hexdigest()


def manifest_text(rows=None):
    rows = grid()[0] if rows is None else rows
    return "".join("%s\t%s\t%s\n" % (i, t, sha(src)) for i, t, _, src in rows)


# ------------------------------------------------------------------ batches: K cells in one program, the cell and the loop count chosen by arg(0) and arg(1)
def cell_fns(cell, k):
    """-> (needs, [function texts], effects) for cell number k of a batch; the entry is fn c<k>(n: Int): Int."""
    owner, deliv, pay, bind, wrap, cons, ctx = cell
    ptype = PTYPE[pay]
    s = build_value((owner, deliv, pay, bind), ALL_WRAPS[wrap])
    needs = set(s.needs) | set(CONS[cons][1])
    loop = "fn c%d(n: Int): Int%s { var i = 0; var s = 0; while i < n { %s i = i + 1; } s }"
    if cons == "mv_ret":
        rt = "Bytes" if ptype == "Bytes" else "W"
        rd = "sz(x)" if rt == "Bytes" else "sz(x.b)"
        if s.need_try:
            needs.add("AppError")
            g = "fn g%d(i: Int): Result[AppError, %s] { %s }" % (k, rt, " ".join(s.all() + ["Ok(%s)" % s.e]))
            body = "match g%d(i) { Ok(x) => { s = s + %s; }, Err(_) => { s = s + 100; } }" % (k, rd)
        else:
            g = "fn g%d(i: Int): %s { %s }" % (k, rt, " ".join(s.all() + [s.e]))
            body = "let x = g%d(i); s = s + %s;" % (k, rd)
        return needs, [g, loop % (k, "", body)], ""
    stmts, ctry = consume(cons, s, ptype)
    stmts = s.outer + s.all() + stmts
    if ctx == "loop":
        return needs, [loop % (k, "", " ".join(stmts))], ""
    ret = {"fn": "s", "tryfn": "Ok(s)", "flow": "s"}[ctx]
    body = " ".join(stmts).replace("RET", ret)
    if ctx == "fn":
        return needs, ["fn f%d(i: Int): Int { var s = 0; %s s }" % (k, body), loop % (k, "", "s = s + f%d(i);" % k)], ""
    if ctx == "tryfn":
        needs.add("AppError")
        return needs, ["fn f%d(i: Int): Result[AppError, Int] { var s = 0; %s Ok(s) }" % (k, body),
                       loop % (k, "", "s = s + match f%d(i) { Ok(v) => v, Err(_) => 100 };" % k)], ""
    return needs, ["fn w%d(i: Int): Int with Suspend { var s = 0; yield(); %s yield(); s }" % (k, body),
                   loop % (k, " with Spawn, Suspend", "let h = spawn w%d(i); s = s + h.join();" % k)], " with Spawn, Suspend"


def _batch_parts(cells):
    """-> (text, lines) where lines[i] is the cell index of line i of the text, or None for a shared line."""
    needs, fns, eff, owner = set(), [], "", []
    for k, c in enumerate(cells):
        nd, fs, e = cell_fns(c, k)
        needs |= nd
        fns += fs
        owner += [k] * len(fs)
        eff = eff or e
    pre = "\n".join(DECLS[n][0] for n in closure(needs))
    sel = ['    if arg(0) == "c%d" { print(c%d(n)); }' % (k, k) for k in range(len(cells))]
    text = '%s\n%s\npub fn main()%s {\n    let n = if arg(1) == "b" { 400 } else { if arg(1) == "a" { 200 } else { 5 } };\n%s\n}\n' % (
        pre, "\n".join(fns), eff, "\n".join(sel))
    lines = [None] * (pre.count("\n") + 1)
    for f, k in zip(fns, owner):
        lines += [k] * (f.count("\n") + 1)
    if not fns:
        lines.append(None)
    lines += [None, None]                 # `pub fn main() {` and `let n = ...;`
    lines += list(range(len(cells))) if cells else [None]
    lines.append(None)                    # the closing brace
    assert len(lines) == len(text.splitlines()), (len(lines), len(text.splitlines()))
    return text, lines


def batch_program(cells):
    return _batch_parts(cells)[0]


def batch_lines(cells):
    """Element i (0-based line index of the batch text) is the index k of the cell whose function or main selector is on that line, or None."""
    return _batch_parts(cells)[1]


def batches(ids, k):
    """Cells sorted by (suspending or not, owner, the rest); K per program. -> [(name, [ids], text)]"""
    cells = sorted((parse_id(i) for i in ids), key=lambda c: (c[6] == "flow", c[0], c))
    out, cur, key = [], [], None
    for c in cells:
        kk = (c[6] == "flow", c[0])
        if cur and (kk != key or len(cur) == k):
            out.append(cur)
            cur = []
        key = kk
        cur.append(c)
    if cur:
        out.append(cur)
    return [("b%03d" % n, [cid(c) for c in b], batch_program(b)) for n, b in enumerate(out)]


# ------------------------------------------------------------------ the CLI
def _fmt(n):
    return "{:,}".format(n)


def t_axis_counts(rows):
    """The counts of tier-T cells per value of each D6 axis -> list of (axis, value, count)."""
    tc = [r for r in rows if r[1] == "T"]
    spec = [("owner", G.T_OWNERS, lambda c: c[0]), ("deliv", G.T_DELIVS, lambda c: c[1]),
            ("bind+pay", ["%s+%s" % bp for bp in G.T_BINDPAY], lambda c: "%s+%s" % (c[3], c[2])),
            ("wrap", G.T_WRAPS, lambda c: c[4]), ("reader", G.T_READERS, lambda c: reader_of(c[5])),
            ("ctx", G.T_CTXS, lambda c: c[6])]
    out = []
    for name, values, f in spec:
        for v in values:
            out.append((name, v, sum(1 for r in tc if f(r[2]) == v)))
    return out


def cmd_check():
    rows, bt = grid()
    ok = True
    line = ", ".join("%s %s" % (t, _fmt(bt.get(t, 0))) for t in TIERS_ORDER)
    print("grammar %s, oracle %s: cells per tier: %s; total %s" % (G.GRAMMAR, G.ORACLE, line, _fmt(len(rows))))
    for t, n in G.EXPECT_SF.items():
        if bt.get(t, 0) != n:
            ok = False
            print("FAIL tier %s has %s cells, expected %s" % (t, bt.get(t, 0), n))
    if bt.get("T", 0) < 1:
        ok = False
        print("FAIL tier T is empty")
    ids = {r[0] for r in rows}
    tier_of = {r[0]: r[1] for r in rows}
    present = [n for n, i in SEED_IDS.items() if i in ids]
    print("seed ids present: %d of %d (T60 %d, F7 %d)" % (len(present), len(SEED_IDS), len(G.T60), len(G.F7)))
    for n, i in SEED_IDS.items():
        if i not in ids or tier_of[i] != "S":
            ok = False
            print("FAIL seed %s -> %s is not a tier S cell" % (n, i))
    if len(SEED_IDS) != 31:
        ok = False
        print("FAIL %d seed ids, expected 31" % len(SEED_IDS))
    if len(ids) != len(rows):
        ok = False
        print("FAIL duplicate ids")
    print("tier T axes (cells of tier T per value):")
    for name, v, n in t_axis_counts(rows):
        print("  %-9s %-14s %s" % (name, v, _fmt(n)))
        if n < 1:
            ok = False
            print("FAIL no tier-T cell with %s=%s" % (name, v))
    try:
        want = open(MANIFEST).read()
    except OSError:
        want = None
    got = manifest_text(rows)
    if want is None:
        ok = False
        print("FAIL no manifest at %s" % MANIFEST)
    elif want != got:
        ok = False
        wl, gl = want.splitlines(), got.splitlines()
        bad = [i for i in range(max(len(wl), len(gl))) if i >= len(wl) or i >= len(gl) or wl[i] != gl[i]]
        print("FAIL manifest differs from the regenerated grid at %d lines, first at line %d" % (len(bad), bad[0] + 1))
    else:
        print("manifest %s: %s rows, byte-equal to the regenerated grid" % (os.path.relpath(MANIFEST, os.getcwd()), _fmt(len(rows))))
    for r in rows:
        if len(sha(r[3])) != 64:
            ok = False
    print("check: %s" % ("ok" if ok else "FAILED"))
    return 0 if ok else 1


def cmd_compare(ogdir):
    man = json.load(open(os.path.join(ogdir, "manifest.json")))
    if isinstance(man, dict):
        files = dict(man)
    else:
        files = {m["id"]: m["file"] for m in man}
    rows, _ = grid()
    sf = [r for r in rows if r[1] != "T"]
    diff = []
    for i, t, c, src in sf:
        f = files.get(i)
        if f is None or not os.path.exists(os.path.join(ogdir, f)) or open(os.path.join(ogdir, f)).read() != src:
            diff.append(i)
    extra = sorted(set(files) - {r[0] for r in sf})
    if diff or extra:
        for i in diff:
            print("DIFFERS", i)
        for i in extra:
            print("ONLY-IN-OGDIR", i)
        print("%d differences of %s" % (len(diff) + len(extra), _fmt(len(sf))))
        return 1
    print("0 differences of %s" % _fmt(len(sf)))
    return 0


def cmd_out(out):
    os.makedirs(out, exist_ok=True)
    rows, bt = grid()
    man = []
    for name, tier, cell, src in rows:
        fn = hashlib.sha256(name.encode()).hexdigest()[:10]
        open(os.path.join(out, "c%s.cm" % fn), "w").write(src)
        man.append(dict(id=name, file="c%s.cm" % fn, tier=tier, owner=cell[0], deliv=cell[1], pay=cell[2], bind=cell[3], wrap=cell[4], cons=cell[5],
                        ctx=cell[6], ckind=CONS[cell[5]][2], sha=sha(src)[:16], sha256=sha(src)))
    json.dump(man, open(os.path.join(out, "manifest.json"), "w"), indent=0)
    print(len(man), bt)
    return 0


def cmd_batch(idsfile, k, out):
    ids = [l.strip() for l in open(idsfile) if l.strip()]
    os.makedirs(out, exist_ok=True)
    bs = batches(ids, k)
    for name, bi, text in bs:
        open(os.path.join(out, name + ".cm"), "w").write(text)
    json.dump({name: bi for name, bi, _ in bs}, open(os.path.join(out, "batches.json"), "w"))
    print(len(bs), "batches for", len(ids), "cells")
    return 0


def cmd_count():
    sizes = dict(owners=len(OWNERS), deliveries=len(DELIVS), payloads=len(PTYPE), binds=len(BINDS), wrappers=len(WRAPS), consumers=len(CONS), contexts=len(CTXS))
    full = 1
    for v in sizes.values():
        full *= v
    valid = sum(1 for c in itertools.product(OWNERS, DELIVS, PTYPE, BINDS, WRAPS, CONS, CTXS) if program(c) is not None)
    rows, bt = grid()
    print(json.dumps(dict(axes=sizes, full_product=full, well_typed=valid, grid=sum(n for t, n in bt.items() if t != "T"),
                          by_tier={t: n for t, n in bt.items() if t != "T"})))
    print("tier T: %d cells (grid with tier T: %d)" % (bt.get("T", 0), len(rows)))
    return 0


def main(argv=None):
    import argparse
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--compare", metavar="OGDIR")
    ap.add_argument("--out", metavar="DIR")
    ap.add_argument("--batch", metavar="IDS.txt")
    ap.add_argument("--cells-per-program", type=int, default=50)
    ap.add_argument("--count", action="store_true")
    a = ap.parse_args(argv)
    if a.check:
        return cmd_check()
    if a.compare:
        return cmd_compare(a.compare)
    if a.batch:
        if not a.out:
            ap.error("--batch needs --out DIR")
        return cmd_batch(a.batch, a.cells_per_program, a.out)
    if a.out:
        return cmd_out(a.out)
    if a.count:
        return cmd_count()
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
