#!/usr/bin/env python3
"""Grammar-based generator of arena programs (lane 110, H1).

    python3 tools/arena_fuzz/gen.py SEED            # one program on stdout
    python3 tools/arena_fuzz/gen.py SEED -o FILE
    python3 tools/arena_fuzz/gen.py --meta SEED     # the metadata line only

Deterministic from the seed (a private random.Random). A program is a SKELETON (how an arena value is meant to leave
its block: a block result, an assignment to an outer variable, a function with arena parameters, `?` to an outer try,
a channel, a spawn, a Cell, an `is not` binder, ...) filled with randomly chosen SHAPES (Bytes, a holder-less struct
Pkt, Result[Boom, Int], an enum that wraps the arena handle, the handle itself) and a chain of 0 to 3 CARRIERS
(identity function, block, let alias, if, match, a `T@a` function, `own` of a borrow, a handle wrapper), with random
arena names (shadowing included), argument spellings and argument orders. Every program is under 40 lines and prints
a checksum that reads the arena value after its arena closed whenever the checker lets it.

The first line of a program is a comment `// arena_fuzz seed=N skel=S tags=a,b,c` (tags name the routes used, see
escapes.py, which maps the known escapes of the Opus rounds 4 to 10 onto tag sets).
"""
import argparse
import os
import random
import subprocess
import sys
import tempfile

FILL = "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }"
FILLV = "fn fillv(b: var Bytes) { bytes_set(b, 0, 42); }"
PKT = "unique type Pkt { b: Bytes, n: Int }"
STRERR = 'impl Error for String { code: "E_STR", retryable: false, personal: false }'
BOOM = ["unique type Boom { b: Bytes }",
        'impl Error for Boom { code: "E_BOOM", retryable: false, personal: false }']
CELLS = ["struct Order { items: Cell[OrderItem]@ }", "struct OrderItem { id: Int, order: Order@ }"]

NAMES = ["a", "b", "o", "i", "z", "x"]

# shape -> (type, prelude lines, reader statements (v is the variable))
SHAPES = {
    "bytes": ("Bytes", [], ["print(widen(bytes_get({v}, 0)));"]),
    "pkt": ("Pkt", [PKT], ["let Pkt { b, n } = {v};", "print(widen(bytes_get(b, 0)), n);"]),
    "res": ("Result[String, Bytes]", [STRERR],
            ["match {v} { Ok(b) => print(widen(bytes_get(b, 0))), Err(e) => print(0) };"]),
}


class P:
    """A program under construction."""

    def __init__(self, rng):
        self.r = rng
        self.items = []  # top-level lines, in order, without duplicates
        self.tags = set()
        self.suspend = False
        self.spawn = False

    def add(self, *lines):
        for ln in lines:
            if ln not in self.items:
                self.items.append(ln)

    def tag(self, *t):
        self.tags.update(t)

    def coin(self, p):
        return self.r.random() < p

    def pick(self, xs):
        return xs[self.r.randrange(len(xs))]

    def shape(self, sh):
        ty, pre, _ = SHAPES[sh]
        self.add(*pre)
        return ty

    def read(self, sh, v):
        return [s.replace("{v}", v) for s in SHAPES[sh][2]]


def base(p, sh, alloc, holder=None):
    """An expression of shape `sh` whose buffer lives in arena `alloc` (lane 111: the handle is only the first argument of
    `new_in` and `bytes_new_in`, so every allocation is written in the block that owns the arena)."""
    p.shape(sh)
    p.tag("shape_" + sh)
    buf = "bytes_new_in(%s, 8)" % alloc
    if sh == "bytes":
        return buf
    if sh == "pkt":
        if holder is not None and p.coin(0.6):
            p.tag("new_in")
            if holder != alloc:
                p.tag("new_in_cross")
            return "Pkt.new_in(%s, b: %s, n: 1)" % (holder, buf)
        if p.coin(0.3):
            p.tag("struct_lit")
            return "Pkt { b: %s, n: 1 }" % buf
        p.tag("new_in")
        return "Pkt.new_in(%s, b: %s, n: 1)" % (alloc, buf)
    if sh == "res":
        return "{ let w: Result[String, Bytes] = Ok(%s); w }" % buf
    raise ValueError(sh)


# ---- carriers: (expr, shape, ctx) -> (expr, shape). ctx: out (the outer arena name or None), k (an Int var), pre (stmts)
def c_idn(p, e, sh, ctx):
    ty = p.shape(sh)
    p.add("fn idn_%s(v: %s): %s { v }" % (sh, ty, ty))
    p.tag("idn_fn")
    return "idn_%s(%s)" % (sh, e), sh


def c_block(p, e, sh, ctx):
    p.tag("block")
    return "{ %s }" % e, sh


def c_alias(p, e, sh, ctx):
    p.tag("let_alias")
    return "{ let t = %s; t }" % e, sh


def c_if(p, e, sh, ctx):
    p.tag("if")
    ctx["need_k"] = True
    other = base(p, sh, ctx["out"] or ctx["inner"])
    cond = p.pick(["k == 0", "k == 0", "!(k == 1)"])
    return "if %s { %s } else { %s }" % (cond, e, other), sh


def c_match(p, e, sh, ctx):
    p.tag("match")
    ctx["need_k"] = True
    other = base(p, sh, ctx["out"] or ctx["inner"])
    return "match k { 0 => %s, %s => %s }" % (e, p.pick(["_", "_", "m"]), other), sh


CARRIERS = [c_idn, c_block, c_alias, c_if, c_match]


def chain(p, e, sh, ctx):
    for _ in range(p.pick([0, 1, 1, 2, 2, 3])):
        e, sh = p.pick(CARRIERS)(p, e, sh, ctx)
    return e, sh


def arena_names(p):
    outer = p.pick(NAMES)
    inner = outer if p.coin(0.12) else p.pick([n for n in NAMES if n != outer])
    if inner == outer:
        p.tag("shadow")
    return outer, inner


def wrap_main(p, body, with_k=False):
    sig = "pub fn main()"
    if p.suspend or p.spawn:
        sig += " with " + ", ".join(x for x, f in (("Spawn", p.spawn), ("Suspend", True)) if f)
    return sig + " {\n" + "\n".join("    " + b if b else b for b in body) + "\n}"


# ---- skeletons: each returns the main body lines
def sk_block_result(p):
    """arena OUT { let r = arena IN { E }; READ r }: the value leaves the inner block as its result."""
    sh = p.pick(list(SHAPES))
    outer, inner = arena_names(p)
    has_out = p.coin(0.8)
    ctx = {"out": outer if has_out and outer != inner else None, "inner": inner, "pre": [], "need_k": False}
    alloc_in = p.coin(0.8) or ctx["out"] is None
    holder = ctx["out"] if (ctx["out"] and p.coin(0.5)) else None
    e = base(p, sh, inner if alloc_in else ctx["out"], holder)
    e, sh2 = chain(p, e, sh, ctx)
    p.tag("block_result")
    body = []
    if ctx["need_k"]:
        body.append("let k = 0;")
    inner_stmts = ["let r = arena %s { %s };" % (inner, e)] + p.read(sh2, "r")
    if has_out:
        body.append("arena %s {" % outer)
        body += ["    " + s for s in ctx["pre"] + inner_stmts]
        body.append("};")
    else:
        body += ctx["pre"] + inner_stmts
    return body


def sk_outer_var(p):
    """arena OUT { var s = V; arena IN { [while] s = E; }; READ s }: assignment to an outer variable."""
    sh = p.pick(["bytes", "pkt", "res"])
    outer, inner = arena_names(p)
    if outer == inner:
        inner = "q"
    ctx = {"out": outer, "inner": inner, "pre": [], "need_k": False}
    init = base(p, sh, outer, outer)
    e = base(p, sh, inner, outer)
    e, sh2 = chain(p, e, sh, ctx)
    if sh2 != sh:
        init = base(p, sh2, outer, outer)
    p.tag("outer_var")
    store = "s = %s;" % e
    if p.coin(0.3):
        p.tag("loop")
        jump = p.pick(["", "break;", "continue;"])
        store = "var j = 0; while j < 1 { j = j + 1; s = %s; %s }" % (e, jump)
        if jump:
            p.tag(jump[:-1])
    pre = (["let k = 0;"] if ctx["need_k"] else [])
    return pre + ["arena %s {" % outer] + ["    " + s for s in ctx["pre"]] + [
        "    var s = %s;" % init, "    arena %s { %s };" % (inner, store)] + ["    " + s for s in p.read(sh2, "s")] + ["};"]


def sk_field_store(p):
    """A buffer of the inner arena stored into a field of an outer variable (assignment, new_in, Cell.set)."""
    outer, inner = arena_names(p)
    if outer == inner:
        inner = "q"
    kind = p.pick(["assign", "cell", "newin"])
    if kind == "cell":
        p.add(*CELLS)
        p.tag("cell_set")
        return ["arena %s {" % outer, "    let o = Order.new_in(%s);" % outer,
                "    arena %s {" % inner,
                "        let i = OrderItem.new_in(%s, id: 7, order: o);" % inner,
                "        o.items.set(i);", "    };", "    print(o.items.get().id)", "};"]
    p.shape("pkt")
    buf = "bytes_new_in(%s, 8)" % inner
    if kind == "assign":
        p.tag("field_assign")
        return ["arena %s {" % outer, "    var p = Pkt { b: bytes_new(8), n: 1 };",
                "    arena %s { p.b = %s; };" % (inner, buf), "    print(widen(bytes_get(p.b, 0)), p.n);", "};"]
    p.tag("new_in", "new_in_cross")
    return ["arena %s {" % outer, "    let p = arena %s { Pkt.new_in(%s, b: %s, n: 1) };" % (inner, outer, buf),
            "    let Pkt { b, n } = p;", "    print(widen(bytes_get(b, 0)), n);", "};"]


def sk_question_try(p):
    """`?` inside an arena block whose error value leaves through an outer try block or the function (lane 111: the Err
    payload is built in the block that owns the arena)."""
    outer, inner = arena_names(p)
    if outer == inner:
        inner = "q"
    p.add(*BOOM)
    p.add(STRERR)
    if p.coin(0.5):
        p.shape("res")
        p.tag("question_in_arena", "try_block", "shape_res")
        ctx = {"out": outer, "inner": inner, "pre": [], "need_k": False}
        e = base(p, "res", inner)
        e, _ = chain(p, e, "res", ctx)
        return (["let k = 0;"] if ctx["need_k"] else []) + [
            "let t: Result[String, Int] = try { let n = arena %s { let r = %s; let x = r?; bytes_len(x) }; Ok(n) };" % (inner, e),
            "match t { Ok(n) => print(n), Err(e) => print(0) };"]
    # function-level ?: the Err payload of an inner arena leaves the function
    p.tag("fn_question", "shape_res")
    p.add("fn f(): Result[Boom, Int] { arena %s { let r: Result[Boom, Int] = Err(Boom.new_in(%s, b: bytes_new_in(%s, 8))); let n = r?; Ok(n) } }" % (inner, inner, inner))
    return ["match f() { Ok(n) => print(n), Err(e) => { let Boom { b } = e; print(widen(bytes_get(b, 0))) } };"]


def sk_send(p):
    """A value sent out of its arena over a channel."""
    sh = p.pick(["bytes", "bytes", "pkt", "res"])
    ty = p.shape(sh)
    p.suspend = True
    p.tag("send")
    ch = "Channel[%s]" % ty
    inner = p.pick(["i", "a"])
    val = base(p, sh, inner)
    if p.coin(0.5):
        p.tag("let_pair")
        return (["let (tx, rx) = channel(2, Block);", "arena %s { discard send(tx, %s); };" % (inner, val),
                 "let g = recv(rx);"] + p.read(sh, "g"))
    out = ["let ch: %s = channel(2, Block);" % ch, "arena %s { discard send(ch, %s); };" % (inner, val)]
    return out + ["let g = recv(ch);"] + p.read(sh, "g")


def sk_spawn(p):
    """A spawned riverflow that receives an arena buffer and outlives the arena block."""
    p.spawn = p.suspend = True
    p.add("fn worker(b: Bytes): Int with Suspend { widen(bytes_get(b, 0)) }")
    p.tag("spawn")
    return ["let h = arena i { let t = spawn worker(bytes_new_in(i, 8)); t };", "print(h.join());"]


def sk_isnot(p):
    """An `is not` (or `is`) binder: the same binder name bound twice, then used after the arena closed."""
    p.add(STRERR)
    p.tag("is_binder")
    x = p.pick(["x", "v"])
    y = x if p.coin(0.7) else "y"
    if x == y:
        p.tag("is_shadow")
    ty = "Result[String, Bytes]"
    second = ""
    if p.coin(0.8):
        second = "let q: %s = Err(\"e\"); if q is Ok(%s) { print(1); }; " % (ty, y)
    if p.coin(0.7):
        p.tag("is_not")
        inner = "if w is not Ok(%s) { %sreturn 1; }; %s" % (x, second, x)
    else:
        inner = "%sif w is Ok(%s) { %s } else { bytes_new_in(a, 8) }" % (second, x, x)
    p.add("fn run(): Int { let r = arena a { let w: %s = Ok(bytes_new_in(a, 8)); %s }; widen(bytes_get(r, 0)) }" % (ty, inner))
    return ["print(run());"]




# B-765: a sealed trait with no implementor is E0601 on main, so the probe must carry one (struct S + impl T for S).
TRAITS_PROBE = ("struct S { n: Int }\n"
                "sealed trait T { fn f(borrow self): Int; }\n"
                "impl T for S { fn f(borrow self): Int { 1 } }\n"
                "pub fn main() { print(1); }\n")

_TRAITS = None


def traits_supported():
    """True when the compiler parses `sealed trait` (lane 035 on main). ARENA_FUZZ_TRAITS=0|1 overrides the probe."""
    global _TRAITS
    if _TRAITS is None:
        env = os.environ.get("ARENA_FUZZ_TRAITS")
        if env in ("0", "1"):
            _TRAITS = env == "1"
        else:
            here = os.path.dirname(os.path.abspath(__file__))
            exe = os.environ.get("CAIMAN_BIN", os.path.join(here, "..", "..", "prototype", "target", "release", "caiman-proto"))
            wr = os.environ.get("ARENA_FUZZ_TMP", os.path.join(here, "..", "..", "scratch", "arena_fuzz"))
            os.makedirs(wr, exist_ok=True)
            fd, path = tempfile.mkstemp(suffix=".cm", dir=wr)
            os.write(fd, TRAITS_PROBE.encode())
            os.close(fd)
            try:
                r = subprocess.run([exe, path], capture_output=True, timeout=30)
                _TRAITS = r.returncode == 0
            except (OSError, subprocess.TimeoutExpired):
                _TRAITS = False
            finally:
                os.unlink(path)
    return _TRAITS


def sk_dyn(p):
    """A `unique dyn` built from an arena value (only when the compiler has traits)."""
    p.tag("dyn", "unique_dyn")
    p.add("sealed trait Shape {\n    fn eat(unique self): Int;\n}", PKT,
          "impl Shape for Pkt {\n    fn eat(unique self): Int { let Pkt { b, n } = self; widen(bytes_get(b, 0)) + n }\n}")
    return ["let d: unique dyn Shape = arena a { Pkt.new_in(a, b: bytes_new_in(a, 8), n: 1) };", "print(d.eat());"]


def sk_borrow(p):
    """Borrows of an arena buffer that stay inside the block (the program is sound; a rejection here is a false alarm, a
    sanitizer error a hole in the borrow rules that the lexical cut assumes sound) or leave it (a slice, a `borrow[b]`)."""
    p.add(FILLV, "fn rd(b: borrow Bytes): Int { widen(bytes_get(b, 0)) }",
          "fn same(b: borrow Bytes): borrow[b] Bytes { b }")
    p.tag("borrow_arena")
    kind = p.pick(["fill_read", "slice_out", "same_out", "same_in", "var_into_struct"])
    if kind == "fill_read":
        p.tag("var_fill")
        return ["let n = arena a { var b = bytes_new_in(a, 8); fillv(b); rd(b) };", "print(n);"]
    if kind == "slice_out":
        p.tag("slice_out")
        return ["let s = arena a { let b = bytes_new_in(a, 8); slice(b, 0, 4) };", "print(bytes_len(s));"]
    if kind == "same_out":
        p.tag("borrow_out")
        return ["let s = arena a { let b = bytes_new_in(a, 8); same(b) };", "print(widen(bytes_get(s, 0)));"]
    if kind == "same_in":
        p.tag("borrow_in")
        return ["let n = arena a { let b = bytes_new_in(a, 8); let s = same(b); widen(bytes_get(s, 0)) };", "print(n);"]
    p.add(PKT)
    p.tag("var_fill", "new_in")
    return ["let n = arena a { var b = bytes_new_in(a, 8); fillv(b); let p = Pkt.new_in(a, b: b, n: 1); let Pkt { b, n } = p; widen(bytes_get(b, 0)) + n };",
            "print(n);"]


SKELETONS = [
    ("block_result", sk_block_result, 10),
    ("outer_var", sk_outer_var, 4),
    ("field_store", sk_field_store, 3),
    ("question", sk_question_try, 3),
    ("send", sk_send, 3),
    ("spawn", sk_spawn, 1),
    ("isnot", sk_isnot, 2),
    ("borrow", sk_borrow, 3),
    ("dyn", sk_dyn, 1),
]


def generate(seed):
    """Returns (source text, meta dict)."""
    rng = random.Random(seed)
    p = P(rng)
    total = sum(w for _, _, w in SKELETONS)
    x = rng.randrange(total)
    for name, fn, w in SKELETONS:
        if x < w:
            break
        x -= w
    if name == "dyn" and not traits_supported():
        name, fn = SKELETONS[0][0], SKELETONS[0][1]  # same seed, main's compiler has no traits: a block-result program
    body = fn(p)
    main = wrap_main(p, body)
    src = "\n".join(p.items + [main]) + "\n"
    meta = {"seed": seed, "skel": name, "tags": sorted(p.tags)}
    head = "// arena_fuzz seed=%d skel=%s tags=%s\n" % (seed, name, ",".join(meta["tags"]))
    return head + src, meta


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("seed", type=int)
    ap.add_argument("-o")
    ap.add_argument("--meta", action="store_true")
    a = ap.parse_args()
    src, meta = generate(a.seed)
    if a.meta:
        print(src.splitlines()[0])
    elif a.o:
        open(a.o, "w").write(src)
    else:
        sys.stdout.write(src)


if __name__ == "__main__":
    main()
