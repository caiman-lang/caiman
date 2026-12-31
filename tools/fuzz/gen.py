#!/usr/bin/env python3
"""Grammar-based Caiman program generator (lane 026). Python stdlib only; deterministic from a seed.

    python3 tools/fuzz/gen.py SEED [-o DIR] [--pkg]     writes DIR/main.cm (and lib/ for a package program)

A program is typed, terminating (loops have constant bounds, calls only go to earlier functions, recursion
decreases a literal-bounded counter) and deterministic (no clock, no host, no randomness besides the seed).
Run-time failures (overflow, division by zero, out-of-range buffer access) are allowed: all engines must
agree on them. The first line of a program is `// features: a,b,c`, the feature set used by the coverage table.

Statement shapes are one per line, blocks open and close on their own lines, so the reducer can work on lines.
"""
import random
import sys
import os

WIDTHS = {
    "Int": (64, True), "Int8": (8, True), "Int16": (16, True), "Int32": (32, True), "Int64": (64, True),
    "UInt8": (8, False), "UInt16": (16, False), "UInt32": (32, False), "UInt64": (64, False),
}
INT_TYPES = list(WIDTHS)
ARITH = ["+", "-", "*", "/", "%", "&", "|", "^"]
CMP = ["<", "<=", ">", ">=", "==", "!="]


def lo_hi(t):
    bits, signed = WIDTHS[t]
    if t in ("UInt64",):
        return 0, (1 << 63) - 1  # literals are read as i64
    if signed:
        return -(1 << (bits - 1)), (1 << (bits - 1)) - 1
    return 0, (1 << bits) - 1


# Chance that a program has a request/reply scenario (lane 029c); CAIMAN_FUZZ_REQREP raises it for a channel-heavy run.
REQREP_P = float(os.environ.get("CAIMAN_FUZZ_REQREP", "0.10"))

# Opt-in generator modes (B-506). Without a mode the generator is byte-identical to the default (the gate's
# fuzz_short seeds): a mode draws from self.r only when explicitly selected.
#   long    main has 31..80 top-level statements (default 6..30)
#   sim     channels and fanin always, plus pipeline/race/cancel/reqrep at chance 0.3: for seeded C simulation (rt_sim.h)
#   sched   1..3 fanin instances and 2..10 statements: output depends on scheduler seed interleavings
#   fileio  one host file I/O scenario (1..3 files in cwd temp dir, every result printed); effect Disk
MODES = ("long", "sim", "sched", "fileio")


class Var:
    def __init__(self, name, ty, mutable, size=None):
        self.name, self.ty, self.mutable, self.size = name, ty, mutable, size
        self.alive = True
        self.arena = None  # the arena name, for a buffer allocated in one (it cannot be moved out: E0202)


class Fn:
    def __init__(self, name, params, ret, kind="plain"):
        self.name, self.params, self.ret, self.kind = name, params, ret, kind  # params: list of (mode, type)


REF_MODES = ("var", "unique", "borrow")


def is_bytes_ref(f):
    """A Bytes helper: its Bytes parameter is passed by var, unique or borrow (s_bytes_fn_call)."""
    return any(m in REF_MODES and t == "Bytes" for m, t in f.params)


def is_other_ref(f):
    """A helper with a by-reference parameter that is not Bytes: a var Int, struct or enum (varp_*), or the unique struct
    sink (reassign_unique). Only its own statement form calls it, so the plain and the Bytes call paths skip it."""
    return any(m in REF_MODES and t != "Bytes" for m, t in f.params)


class Gen:
    def __init__(self, seed, pkg=False, mutation=None, mode=None):
        if mode is not None and mode not in MODES:
            raise ValueError("unknown mode %r (modes: %s)" % (mode, ", ".join(MODES)))
        self.mode = mode
        self.mutation = mutation
        self.r = random.Random(seed)
        self.seed = seed
        self.feat = set()
        self.lines = []  # main body lines (already indented)
        self.indent = 1
        self.scopes = [[]]
        self.n = 0
        self.fns = []  # earlier helper functions
        self.top = []  # top-level declarations (lines)
        self.structs = []  # (name, [(field, type)])
        self.enums = []  # (name, [(variant, [types])])
        self.recs = []  # decode records
        self.uses_std = False
        self.effects = set()
        self.has_err_impl = False
        self.has_err_impl_app = False
        self.res_name = None
        self.pkg = pkg
        self.loop_depth = 0
        self.avoid = set()
        self.call_depth = 0
        self.prelude = []
        self.safe = True
        self.lib_files = {}
        self.uniq = None  # (type name, sink name) of the unique struct, made on first use
        self.main_stmts = None

    # ---------- helpers ----------
    def fresh(self, p="v"):
        self.n += 1
        return "%s%d" % (p, self.n)

    def emit(self, s):
        self.lines.append("    " * self.indent + s)

    def vars_of(self, pred):
        return [v for sc in self.scopes for v in sc if v.alive and pred(v)]

    def declare(self, name, ty, mutable, size=None):
        v = Var(name, ty, mutable, size)
        self.scopes[-1].append(v)
        return v

    def push(self):
        self.scopes.append([])

    def pop(self):
        self.scopes.pop()

    def chance(self, p):
        return self.r.random() < p

    def use(self, *fs):
        for f in fs:
            self.feat.add(f)

    # ---------- literals and expressions ----------
    # An expression is (code, is_const, mag): mag is an upper bound of its absolute value (the type's MIN counts as
    # max + 1). In safe mode the generator keeps every intermediate result inside its type, so a program runs to the
    # end; in wild mode it does not, and overflow, division by zero and bad indexes are expected outcomes.
    def limit(self, t):
        bits, signed = WIDTHS[t]
        if t == "UInt64":
            return (1 << 63) - 1
        return (1 << (bits - 1)) - 1 if signed else (1 << bits) - 1

    def lit_val(self, t):
        lo, hi = lo_hi(t)
        x = self.r.random()
        if x < 0.55:
            v = self.r.randint(0 if lo >= 0 else -4, 9)
        elif x < 0.75:
            v = self.r.randint(max(lo, -300), min(hi, 300))
        elif x < 0.9 and not self.safe:
            v = self.r.choice([lo, lo + 1, hi, hi - 1, hi // 2, 0, 1, -1 if lo < 0 else 2, hi // 3, 1 << (WIDTHS[t][0] // 2) if (1 << (WIDTHS[t][0] // 2)) <= hi else 3])
        elif x < 0.9:
            v = self.r.choice([lo, hi, 0, 1, 7]) if self.chance(0.3) else self.r.randint(max(lo, -100), min(hi, 100))
        else:
            v = self.r.randint(lo, hi) if (hi - lo) < (1 << 40) else self.r.randint(-(1 << 40), 1 << 40)
            v = max(lo, min(hi, v))
        return v

    def fmt(self, t, v):
        if v == -(1 << 63):
            return "(-9223372036854775807 - 1)"
        if v < 0:
            return "(%d)" % v
        return str(v)

    def lit(self, t):
        return self.fmt(t, self.lit_val(t))

    def var_leaf(self, t):
        vs = self.vars_of(lambda v: v.ty == t)
        if vs:
            return self.r.choice(vs).name
        # hoisted to the start of the function (mutable, so that the checker does not fold it)
        name = self.fresh("g")
        self.prelude.append("var %s: %s = %s;" % (name, t, self.lit(t)))
        self.scopes[0].append(Var(name, t, True))
        return name

    def nonconst(self, t, code, c, mag):
        if c:
            name = self.var_leaf(t)
            return name, self.limit(t)
        return code, mag

    def fit(self, t, code, mag, target):
        """Reduce an operand so that its magnitude is at most target (safe mode)."""
        if self.safe and mag > target:
            return "(%s %% %d)" % (code, min(target + 1, self.limit(t))), min(target, self.limit(t) - 1)
        return code, mag

    def int_expr(self, t, d=0):
        c, k, m = self.int_x(t, d)
        return c, k

    def int_x(self, t, d=0):
        """Returns (code, is_const, mag)."""
        self.use("int:" + t)
        L = self.limit(t)
        signed = WIDTHS[t][1]
        if d >= 3 or self.chance(0.22 + 0.2 * d):
            return self.int_leaf(t)
        k = self.r.random()
        if k < 0.55:
            op = self.r.choice(ARITH + ["+", "-", "+"])
            if t in ("Int8", "UInt8", "Int16", "UInt16") and op == "*" and self.chance(0.5):
                op = "+"
            if self.safe and not signed and op == "-":
                op = "&"
            a, ca, ma = self.int_x(t, d + 1)
            if op in ("/", "%"):
                if self.safe:
                    a, ma = self.fit(t, a, ma, L - 1) if ma >= L else (a, ma)
                b = self.divisor(t, d)
                cb = False
                if ca:
                    a, ma = self.nonconst(t, a, ca, ma)
                mag = ma
            else:
                b, cb, mb = self.int_x(t, d + 1)
                if self.safe:
                    if op in ("+", "-"):
                        tgt = L // 2
                        a, ma = self.fit(t, a, ma, tgt)
                        b, mb = self.fit(t, b, mb, tgt)
                        mag = ma + mb
                    elif op == "*":
                        tgt = int(L ** 0.5)
                        a, ma = self.fit(t, a, ma, tgt)
                        b, mb = self.fit(t, b, mb, tgt)
                        mag = ma * mb
                    else:
                        mag = L
                else:
                    mag = L
                if ca and cb:
                    a, ma = self.nonconst(t, a, ca, ma)
                    ca = False
            return "(%s %s %s)" % (a, op, b), False, min(mag, L + 1)
        if k < 0.65:
            bits = WIDTHS[t][0]
            op = self.r.choice(["<<", ">>"])
            a, ca, ma = self.int_x(t, d + 1)
            if ca:
                a, ma = self.nonconst(t, a, ca, ma)
            c = str(self.r.randint(0, bits - 1)) if self.chance(0.8) else "(%s & %d)" % (self.int_expr("Int", d + 1)[0], bits - 1)
            self.use("shift")
            return "(%s %s %s)" % (a, op, c), False, (L if op == "<<" else ma)
        if k < 0.72 and signed:
            a, ca, ma = self.int_x(t, d + 1)
            if ca:
                a, ma = self.nonconst(t, a, ca, ma)
            a, ma = self.fit(t, a, ma, L)
            return "(-%s)" % a, False, ma
        if k < 0.77:
            a, ca, ma = self.int_x(t, d + 1)
            if ca:
                a, ma = self.nonconst(t, a, ca, ma)
            self.use("bitnot")
            return "(~%s)" % a, False, (ma + 1 if signed else L)
        if k < 0.85:
            c = self.bool_expr(d + 1)
            a, ca, ma = self.int_x(t, d + 1)
            b, cb, mb = self.int_x(t, d + 1)
            self.use("if_expr")
            # literal-only branches have no fixed width of their own (widen of them is E1401): report it as a constant
            return "(if %s { %s } else { %s })" % (c, a, b), ca and cb, max(ma, mb)
        if t == "Int":
            w = self.r.choice([x for x in INT_TYPES if x != "Int"])
            a, ca, ma = self.int_x(w, d + 1)
            if ca:
                a, ma = self.nonconst(w, a, ca, ma)
            self.use("widen")
            return "widen(%s)" % a, False, ma
        return self.int_leaf(t)

    def divisor(self, t, d):
        x = self.r.random()
        lo, hi = lo_hi(t)
        if x < 0.5 or (self.safe and x < 0.6):
            return str(self.r.randint(2, max(2, min(hi, 9))))
        if x < 0.85 or self.safe:
            a, ca, ma = self.int_x(t, d + 1)
            return "(%s | 1)" % a
        a, _, _ = self.int_x(t, d + 1)
        return a  # may be zero: a run-time error all engines must agree on

    def int_leaf(self, t):
        L = self.limit(t)
        opts = []
        vs = self.vars_of(lambda v: v.ty == t)
        if vs:
            opts += [("var", 5)]
        opts += [("lit", 2)]
        fns = [f for f in self.fns if f.ret == t and all(m == "val" for m, _ in f.params)]
        if fns and self.call_depth < 2:
            opts += [("call", 3)]
        fields = [(s, f) for s in self.vars_of(lambda v: v.ty.startswith("S:")) for f in self.struct_fields(s.ty) if f[1] == t]
        if fields:
            opts += [("field", 3)]
        bufs = self.vars_of(lambda v: v.ty == "Bytes" and v.size and v.name not in self.avoid)
        if bufs and t in ("UInt8", "Int8", "Int16", "UInt16", "Int32", "UInt32", "Int64", "UInt64", "Int"):
            opts += [("bytes", 3)]
        names = [n for n, _ in opts]
        weights = [w for _, w in opts]
        k = self.r.choices(names, weights)[0]
        if k == "var":
            return self.r.choice(vs).name, False, L + 1
        if k == "lit":
            v = self.lit_val(t)
            return self.fmt(t, v), True, abs(v)
        if k == "call":
            return self.call_expr(self.r.choice(fns)), False, L + 1
        if k == "field":
            s, f = self.r.choice(fields)
            return "%s.%s" % (s.name, f[0]), False, L + 1
        b = self.r.choice(bufs)
        return self.bytes_read(b, t), False, L + 1

    def struct_fields(self, ty):
        n = ty[2:]
        for name, fs in self.structs:
            if name == n:
                return fs
        return []

    def bytes_index(self, b, width):
        """An in-range byte index for a read or write of `width` bytes (mostly), as source text."""
        n = b.size
        hi = n - width
        if hi < 0:
            return "0"
        if not self.safe and self.chance(0.03):
            self.use("oob")
            return str(n + self.r.randint(0, 3))  # an out-of-range access: all engines must agree on the error
        if self.chance(0.65):
            return str(self.r.randint(0, hi))
        a, _ = self.int_expr("Int", 2)
        # (x & mask) % (hi+1) with mask nonnegative
        return "((%s & 255) %% %d)" % (a, hi + 1)

    def bytes_read(self, b, t):
        self.use("bytes")
        if t == "UInt8":
            return "bytes_get(%s, %s)" % (b.name, self.bytes_index(b, 1))
        if t == "Int8":
            return "bytes_get_i8(%s, %s)" % (b.name, self.bytes_index(b, 1))
        if t == "Int16":
            return "bytes_get_i16(%s, %s)" % (b.name, self.bytes_index(b, 2))
        if t == "UInt16":
            return "bytes_get_u16(%s, %s)" % (b.name, self.bytes_index(b, 2))
        if t == "Int32":
            return "bytes_get_i32(%s, %s)" % (b.name, self.bytes_index(b, 4))
        if t == "Int64":
            return "bytes_get_i64(%s, %s)" % (b.name, self.bytes_index(b, 8))
        if t == "UInt64":
            return "bytes_get_u64(%s, %s)" % (b.name, self.bytes_index(b, 8))
        if t == "UInt32":
            if self.chance(0.5):
                return "bytes_get_u32(%s, %s)" % (b.name, self.bytes_index(b, 4))
            self.use("crc32c")
            n = b.size
            ln = self.r.randint(0, n)
            off = self.r.randint(0, n - ln)
            return "crc32c(%s, %d, %d)" % (b.name, off, ln)
        w = self.r.randint(1, 8)
        self.use("be")
        return "bytes_get_be(%s, %s, %d)" % (b.name, self.bytes_index(b, w), w)

    def call_expr(self, f):
        self.call_depth += 1
        try:
            return self.call_expr_inner(f)
        finally:
            self.call_depth -= 1

    def call_expr_inner(self, f):
        args = []
        for i, (mode, t) in enumerate(f.params):
            if f.kind == "rec":
                args.append(str(self.r.randint(0, 8)) if i == 0 else self.int_expr("Int", 2)[0])
                continue
            if t == "Bool":
                args.append(self.bool_expr(2))
            elif t in WIDTHS:
                args.append(self.int_expr(t, 2)[0])
            elif t.startswith("S:"):
                args.append(self.struct_value(t))
            else:
                args.append("0")
        self.use("call")
        return "%s(%s)" % (f.name, ", ".join(args))

    def struct_value(self, ty):
        n = ty[2:]
        fs = self.struct_fields(ty)
        vals = []
        for fn, ft in fs:
            vals.append("%s: %s" % (fn, self.bool_expr(2) if ft == "Bool" else self.int_expr(ft, 2)[0]))
        return "%s { %s }" % (n, ", ".join(vals))

    def bool_expr(self, d=0):
        if d >= 3 or self.chance(0.15):
            bs = self.vars_of(lambda v: v.ty == "Bool")
            if bs and self.chance(0.6):
                return self.r.choice(bs).name
            return self.r.choice(["true", "false"]) if self.chance(0.2) else self.cmp_expr(d)
        k = self.r.random()
        if k < 0.6:
            return self.cmp_expr(d)
        if k < 0.75:
            return "(%s && %s)" % (self.bool_expr(d + 1), self.bool_expr(d + 1))
        if k < 0.9:
            return "(%s || %s)" % (self.bool_expr(d + 1), self.bool_expr(d + 1))
        return "(!%s)" % self.bool_expr(d + 1)

    def cmp_expr(self, d):
        t = self.r.choice(INT_TYPES)
        a, ca = self.int_expr(t, d + 1)
        b, cb = self.int_expr(t, d + 1)
        if ca and cb:
            a = self.var_leaf(t)
        return "(%s %s %s)" % (a, self.r.choice(CMP), b)

    # ---------- statements ----------
    def stmt(self, depth):
        weights = [
            ("decl", 8), ("assign", 7), ("print", 6), ("if", 4 if depth < 3 else 0), ("for", 3 if depth < 3 else 0),
            ("while", 2 if depth < 3 else 0), ("struct", 2), ("enum", 2), ("bytes", 6), ("call", 3), ("decode", 1.5),
            ("slice", 2), ("grow", 1.5), ("vec", 2), ("map", 2), ("cmp_bytes", 1), ("arena", 1 if depth < 3 else 0), ("try", 1),
            ("ctl", 2 if self.loop_depth > 0 else 0), ("varp", 2), ("reassign", 2),
        ]
        kinds = [k for k, w in weights if w > 0]
        ws = [w for k, w in weights if w > 0]
        k = self.r.choices(kinds, ws)[0]
        self.avoid = set()
        getattr(self, "s_" + k)(depth)
        self.avoid = set()

    def block(self, depth, lo=1, hi=4):
        self.push()
        self.indent += 1
        for _ in range(self.r.randint(lo, hi)):
            self.stmt(depth + 1)
        self.indent -= 1
        self.pop()

    def s_decl(self, depth):
        if self.chance(0.12):
            name = self.fresh("b")
            self.emit("var %s = %s;" % (name, self.bool_expr(1)))
            self.declare(name, "Bool", True)
            return
        t = self.r.choice(INT_TYPES)
        e, c = self.int_expr(t, 0)
        name = self.fresh("x")
        if c or self.chance(0.65):
            self.emit("var %s: %s = %s;" % (name, t, e))
            self.declare(name, t, True)
        else:
            self.emit("let %s: %s = %s;" % (name, t, e))
            self.declare(name, t, False)

    def s_assign(self, depth):
        vs = self.vars_of(lambda v: v.mutable and (v.ty in WIDTHS or v.ty == "Bool"))
        if not vs:
            return self.s_decl(depth)
        v = self.r.choice(vs)
        if v.ty == "Bool":
            self.emit("%s = %s;" % (v.name, self.bool_expr(1)))
        else:
            self.emit("%s = %s;" % (v.name, self.int_expr(v.ty, 0)[0]))

    def s_print(self, depth):
        items = []
        for _ in range(self.r.randint(1, 4)):
            if self.chance(0.2):
                items.append(self.bool_expr(1))
            else:
                t = self.r.choice(INT_TYPES)
                e = self.int_expr(t, 1)[0]
                items.append(e)
        self.emit("print(%s);" % ", ".join(items))

    def s_if(self, depth):
        self.emit("if %s {" % self.bool_expr(0))
        self.block(depth)
        if self.chance(0.5):
            self.emit("} else {")
            self.block(depth)
        self.emit("}")
        self.use("if")

    def s_for(self, depth):
        i = self.fresh("i")
        lo = self.r.randint(0, 2)
        hi = lo + self.r.randint(0, 5)
        self.emit("for %s in %d..%d {" % (i, lo, hi))
        self.push()
        self.declare(i, "Int", False)
        self.loop_depth += 1
        self.indent += 1
        for _ in range(self.r.randint(1, 4)):
            self.stmt(depth + 1)
        self.indent -= 1
        self.loop_depth -= 1
        self.pop()
        self.emit("}")
        self.use("for")

    def s_while(self, depth):
        w = self.fresh("w")
        self.emit("var %s = 0;" % w)
        self.declare(w, "Int", False)  # not assignable by the body
        self.emit("while %s < %d {" % (w, self.r.randint(1, 5)))
        self.indent += 1
        self.emit("%s = %s + 1;" % (w, w))
        self.indent -= 1
        self.push()
        self.loop_depth += 1
        self.indent += 1
        for _ in range(self.r.randint(1, 3)):
            self.stmt(depth + 1)
        self.indent -= 1
        self.loop_depth -= 1
        self.pop()
        self.emit("}")
        self.use("while")

    def s_ctl(self, depth):
        kw = self.r.choice(["break", "continue"])
        self.emit("if %s {" % self.bool_expr(1))
        self.emit("    %s;" % kw)
        self.emit("}")
        self.use(kw)

    def s_call(self, depth):
        fns = [f for f in self.fns if not is_other_ref(f)]
        if not fns:
            return self.s_print(depth)
        f = self.r.choice(fns)
        if is_bytes_ref(f):
            return self.s_bytes_fn_call(depth)
        t = self.r.choice(INT_TYPES)
        x = self.fresh("r")
        if f.ret in WIDTHS:
            self.emit("let %s = %s;" % (x, self.call_expr(f)))
            self.declare(x, f.ret, False)
        else:
            self.emit("discard %s;" % self.call_expr(f))

    def s_struct(self, depth):
        if not self.structs:
            return self.s_decl(depth)
        name, fs = self.r.choice(self.structs)
        v = self.fresh("s")
        self.emit("let %s = %s;" % (v, self.struct_value("S:" + name)))
        self.declare(v, "S:" + name, False)
        self.use("struct")
        fl = self.r.choice(fs)
        if fl[1] == "Bool":
            self.emit("print(%s.%s);" % (v, fl[0]))
        else:
            self.emit("print(%s.%s);" % (v, fl[0]))

    def s_enum(self, depth):
        if not self.enums:
            return self.s_decl(depth)
        name, vs = self.r.choice(self.enums)
        v = self.fresh("e")
        vn, tys = self.r.choice(vs)
        args = ", ".join(self.int_expr(t, 1)[0] for t in tys)
        self.emit("let %s = %s::%s%s;" % (v, name, vn, "(%s)" % args if tys else ""))
        self.use("enum", "match")
        self.emit("match %s {" % v)
        self.indent += 1
        for vn2, tys2 in vs:
            binds = [self.fresh("p") for _ in tys2]
            pat = "%s::%s%s" % (name, vn2, "(%s)" % ", ".join(binds) if tys2 else "")
            self.emit("%s => {" % pat)
            self.push()
            self.indent += 1
            for b, t in zip(binds, tys2):
                self.declare(b, t, False)
            for _ in range(self.r.randint(0, 2)):
                self.stmt(4)
            if binds:
                self.emit("print(%s);" % ", ".join(binds))
            else:
                self.emit("print(%d);" % self.r.randint(0, 9))
            self.indent -= 1
            self.pop()
            self.emit("},")
        self.indent -= 1
        self.emit("}")

    def new_buf(self):
        name = self.fresh("buf")
        n = self.r.choice([8, 16, 16, 24, 32, 64])
        self.emit("var %s = bytes_new(%d);" % (name, n))
        self.declare(name, "Bytes", True, n)
        self.use("bytes")
        return self.vars_of(lambda v: v.name == name)[0]

    def s_bytes(self, depth):
        bufs = self.vars_of(lambda v: v.ty == "Bytes" and v.size)
        if not bufs or self.chance(0.12):
            b = self.new_buf()
            if self.chance(0.4):
                self.emit("print(bytes_len(%s));" % b.name)
            return
        b = self.r.choice(bufs)
        self.avoid = {b.name}
        k = self.r.random()
        if k < 0.25:
            self.emit("bytes_set(%s, %s, %s);" % (b.name, self.bytes_index(b, 1), self.int_expr("UInt8", 1)[0]))
        elif k < 0.45:
            t = self.r.choice(["Int16", "Int32", "Int64"])
            w = {"Int16": 2, "Int32": 4, "Int64": 8}[t]
            self.emit("bytes_put_%s(%s, %s, %s);" % ({"Int16": "i16", "Int32": "i32", "Int64": "i64"}[t], b.name, self.bytes_index(b, w), self.int_expr(t, 1)[0]))
        elif k < 0.58:
            w = self.r.randint(1, 8)
            self.use("be")
            self.emit("bytes_put_be(%s, %s, %d, %s);" % (b.name, self.bytes_index(b, w), w, self.int_expr("Int", 1)[0]))
        elif k < 0.7:
            t = self.r.choice(["UInt8", "Int8", "Int16", "UInt16", "Int32", "UInt32", "Int64", "UInt64", "Int"])
            self.emit("print(%s);" % self.bytes_read(b, t))
        elif k < 0.8:
            self.use("put_text_int")
            ln = self.fresh("n")
            self.emit("let %s = bytes_put_text_int(%s, %s, %s);" % (ln, b.name, self.bytes_index(b, 12), ("(%s %% 1000000)" % self.var_leaf("Int")) if self.safe else self.int_expr("Int", 1)[0]))
            self.declare(ln, "Int", False)
            self.emit("print(%s);" % ln)
        elif k < 0.9 and len(bufs) > 1:
            other = self.r.choice([x for x in bufs if x is not b])
            n = self.r.randint(0, min(b.size, other.size))
            self.use("bytes_copy")
            self.emit("bytes_copy(%s, %d, %s, %d, %d);" % (b.name, self.r.randint(0, b.size - n), other.name, self.r.randint(0, other.size - n), n))
        elif k < 0.95:
            self.emit("bytes_clear(%s);" % b.name)
            self.emit("print(bytes_len(%s));" % b.name)
            self.use("bytes_clear")
            b.alive = False
        else:
            self.emit("print(bytes_len(%s), %s);" % (b.name, self.bytes_read(b, "UInt32")))

    def s_cmp_bytes(self, depth):
        bufs = self.vars_of(lambda v: v.ty == "Bytes" and v.size)
        if len(bufs) < 2:
            return self.s_bytes(depth)
        a, b = self.r.sample(bufs, 2)
        n = self.r.randint(0, min(a.size, b.size))
        self.use("bytes_eq")
        self.emit("print(bytes_eq(%s, %d, %s, %d, %d));" % (a.name, self.r.randint(0, a.size - n), b.name, self.r.randint(0, b.size - n), n))

    def s_slice(self, depth):
        bufs = self.vars_of(lambda v: v.ty == "Bytes" and v.size)
        if not bufs:
            return self.s_bytes(depth)
        b = self.r.choice(bufs)
        lo = self.r.randint(0, b.size - 1)
        ln = self.r.randint(0, b.size - lo)
        s = self.fresh("sl")
        self.use("slice")
        self.emit("{")
        self.emit("    let %s = slice(%s, %d, %d);" % (s, b.name, lo, ln))
        fns = [f for f in self.fns if f.params and f.params[0][0] == "borrow" and len(f.params) == 1]
        if fns and self.chance(0.4):
            self.emit("    print(%s(%s));" % (self.r.choice(fns).name, s))
            self.use("borrow_param")
        self.emit("    print(bytes_len(%s)%s);" % (s, (", bytes_get(%s, %d), crc32c(%s, 0, %d)" % (s, self.r.randint(0, ln - 1), s, ln)) if ln > 0 else ""))
        if ln > 1 and self.chance(0.5):
            ln2 = self.r.randint(0, ln)
            self.emit("    let %s2 = slice(%s, 0, %d);" % (s, s, ln2))
            self.emit("    print(bytes_len(%s2));" % s)
            self.use("slice_of_slice")
        self.emit("}")

    def s_grow(self, depth):
        """A self-contained growable buffer (R-BYT-10): length is tracked here, so every access is in range."""
        self.use("bytes", "growable")
        g = self.fresh("gb")
        cap = self.r.randint(1, 8)
        self.emit("{")
        self.emit("    var %s = bytes_with_cap(%d);" % (g, cap))
        n = 0
        for _ in range(self.r.randint(1, 5)):
            w = self.r.randint(1, 8)
            self.emit("    bytes_push_be(%s, %d, %s);" % (g, w, self.int_expr("Int", 2)[0]))
            n += w
        srcs = self.vars_of(lambda v: v.ty == "Bytes" and v.size and v.name not in self.avoid)
        if srcs and self.chance(0.5):
            sv = self.r.choice(srcs)
            k = self.r.randint(0, sv.size)
            off = self.r.randint(0, sv.size - k)
            self.emit("    bytes_push_copy(%s, %s, %d, %d);" % (g, sv.name, off, k))
            n += k
            self.use("push_copy")
        self.emit("    print(bytes_len(%s), bytes_cap(%s) >= bytes_len(%s));" % (g, g, g))
        if n > 0:
            w = self.r.randint(1, min(8, n))
            self.emit("    print(bytes_get_be(%s, %d, %d), crc32c(%s, 0, %d));" % (g, self.r.randint(0, n - w), w, g, n))
        if self.chance(0.3):
            self.emit("    bytes_clear(%s);" % g)
            self.emit("    bytes_push_be(%s, 2, %s);" % (g, self.int_expr("Int", 1)[0]))
            self.emit("    print(bytes_len(%s), bytes_get_be(%s, 0, 2));" % (g, g))
        self.emit("}")

    def s_bytes_fn_call(self, depth):
        bufs = self.vars_of(lambda v: v.ty == "Bytes" and v.size)
        cands = [f for f in self.fns if is_bytes_ref(f)]
        f = self.r.choice(cands)
        mode = f.params[0][0]
        heap = (lambda v: v.arena is None) if mode == "unique" else (lambda v: True)  # a move out of an arena is E0202
        bufs = [v for v in bufs if heap(v)]
        if not bufs:
            self.new_buf()
            bufs = [v for v in self.vars_of(lambda v: v.ty == "Bytes" and v.size) if heap(v)]
        b = self.r.choice(bufs)
        self.avoid = {b.name}
        rest = []
        for m, t in f.params[1:]:
            rest.append(self.int_expr(t, 2)[0] if t in WIDTHS else "0")
        args = ", ".join([b.name] + rest)
        if mode == "var":
            self.use("var_param")
            self.emit("%s(%s);" % (f.name, args))
        elif mode == "borrow":
            self.use("borrow_param")
            x = self.fresh("r")
            self.emit("let %s = %s(%s);" % (x, f.name, args))
            self.declare(x, f.ret, False)
            self.emit("print(%s);" % x)
        elif self.loop_depth > 0:
            return self.s_print(depth)
        else:
            self.use("unique_param")
            if f.ret == "Bytes":
                # moves the buffer in and takes a buffer back
                self.emit("%s = %s(%s);" % (b.name, f.name, args))
            else:
                x = self.fresh("r")
                self.emit("let %s = %s(%s);" % (x, f.name, args))
                self.declare(x, f.ret, False)
                self.emit("print(%s);" % x)
                b.alive = False  # consumed: not used again

    def s_decode(self, depth):
        if not self.recs:
            return self.s_print(depth)
        name, fs = self.r.choice(self.recs)
        parts = []
        for fn, ft in fs:
            if ft == "Bool":
                parts.append("%s=%s;" % (fn, self.r.choice(["true", "false"])))
            else:
                lo, hi = lo_hi(ft)
                x = self.r.random()
                if x < 0.7:
                    v = self.r.randint(max(lo, -200), min(hi, 200))
                elif x < 0.85:
                    v = self.r.choice([lo, hi])
                else:
                    v = self.r.choice([lo - 1, hi + 1]) if hi < (1 << 62) else hi
                parts.append("%s=%d;" % (fn, v))
        self.use("decode")
        v = self.fresh("d")
        self.emit("match decode[%s](raw_input(\"%s\")) {" % (name, "".join(parts)))
        self.emit("    Ok(%s) => {" % v)
        self.emit("        print(%s);" % ", ".join("%s.%s" % (v, fn) for fn, _ in fs))
        self.emit("    },")
        self.emit("    Err(_) => {")
        self.emit("        print(\"decode-error\");")
        self.emit("    },")
        self.emit("}")

    def s_vec(self, depth):
        self.uses_std = True
        self.use("vec")
        vs = self.vars_of(lambda v: v.ty == "Vec")
        if not vs or self.chance(0.15):
            name = self.fresh("vec")
            cap = self.r.randint(2, 12)
            self.emit("var %s = vi_new(%d);" % (name, cap))
            self.declare(name, "Vec", True, cap)
            return
        v = self.r.choice(vs)
        k = self.r.random()
        n = v.name
        if k < 0.35:
            self.emit("print(vi_push(%s, %s));" % (n, self.int_expr("Int", 1)[0]))
        elif k < 0.45:
            self.use("option")
            self.emit("print(opt_or(vi_pop(%s), %d));" % (n, self.r.randint(-5, 5)))
        elif k < 0.55:
            self.emit("if vi_len(%s) > 0 {" % n)
            self.emit("    print(vi_get(%s, (%s & 1023) %% vi_len(%s)));" % (n, self.int_expr("Int", 2)[0], n))
            self.emit("}")
        elif k < 0.65:
            self.emit("print(vi_len(%s), vi_sum(%s), vi_contains(%s, %s));" % (n, n, n, self.int_expr("Int", 2)[0]))
        elif k < 0.72:
            self.emit("vi_sort(%s);" % n)
            self.emit("print(vi_is_sorted(%s), vi_len(%s));" % (n, n))
            self.use("vi_sort")
        elif k < 0.78:
            self.emit("vi_reverse(%s);" % n)
        elif k < 0.85:
            self.use("option")
            self.emit("match vi_min(%s) {" % n)
            self.emit("    Some(m) => {")
            self.emit("        print(m);")
            self.emit("    },")
            self.emit("    None => {")
            self.emit("        print(\"empty\");")
            self.emit("    },")
            self.emit("}")
            self.use("match")
        elif k < 0.92:
            self.emit("print(vi_binary_search(%s, %s) == None);" % (n, self.int_expr("Int", 2)[0]) if False else "print(opt_is_some(vi_index_of(%s, %s)));" % (n, self.int_expr("Int", 2)[0]))
            self.use("option")
        else:
            self.emit("vi_clear(%s);" % n)

    def s_map(self, depth):
        self.uses_std = True
        self.use("map")
        ms = self.vars_of(lambda v: v.ty == "Map")
        if not ms or self.chance(0.15):
            name = self.fresh("map")
            cap = self.r.randint(2, 10)
            self.emit("var %s = mi_new(%d);" % (name, cap))
            self.declare(name, "Map", True, cap)
            return
        m = self.r.choice(ms).name
        k = self.r.random()
        key = "(%s & 7)" % self.int_expr("Int", 2)[0] if self.chance(0.7) else self.int_expr("Int", 2)[0]
        if k < 0.35:
            self.emit("print(mi_put(%s, %s, %s));" % (m, key, self.int_expr("Int", 2)[0]))
        elif k < 0.5:
            self.emit("print(mi_add(%s, %s, %s));" % (m, key, self.int_expr("Int", 2)[0]))
        elif k < 0.65:
            self.emit("print(mi_get_or(%s, %s, %d), mi_has(%s, %s));" % (m, key, self.r.randint(-3, 3), m, key))
        elif k < 0.75:
            self.use("option")
            self.emit("match mi_get(%s, %s) {" % (m, key))
            self.emit("    Some(q) => {")
            self.emit("        print(q);")
            self.emit("    },")
            self.emit("    None => {")
            self.emit("        print(\"absent\");")
            self.emit("    },")
            self.emit("}")
            self.use("match")
        elif k < 0.85:
            self.emit("print(mi_remove(%s, %s), mi_len(%s));" % (m, key, m))
        elif k < 0.95:
            self.emit("print(mi_len(%s), mi_sum_values(%s));" % (m, m))
        else:
            self.emit("mi_clear(%s);" % m)

    def s_arena(self, depth):
        a = self.fresh("ar")
        budget = self.r.choice([64, 100, 200, 500])
        self.use("arena")
        self.emit("arena %s budget %d {" % (a, budget))
        self.indent += 1
        self.push()
        b = self.fresh("ab")
        n = self.r.randint(1, 40)
        self.emit("var %s = bytes_new_in(%s, %d);" % (b, a, n))
        bv = self.declare(b, "Bytes", True, n)
        bv.arena = a
        for _ in range(self.r.randint(1, 3)):
            self.stmt(depth + 1)
        if bv.alive:
            self.emit("print(bytes_len(%s));" % b)
        self.pop()
        self.indent -= 1
        self.emit("}")

    def s_try(self, depth):
        fs = [f for f in self.fns if f.kind == "result"]
        if not fs:
            return self.s_print(depth)
        f = self.r.choice(fs)
        self.use("result", "match")
        self.emit("match %s {" % self.call_expr(f))
        self.emit("    Ok(q) => {")
        self.emit("        print(q);")
        self.emit("    },")
        self.emit("    Err(e) => {")
        self.emit("        print(e);")
        self.emit("    },")
        self.emit("}")

    # ---------- var parameters and reassign after move (lane 241, M2) ----------
    def new_struct(self):
        name = "S%d" % len(self.structs)
        fs = [("f%d" % i, self.r.choice(INT_TYPES + ["Bool"])) for i in range(self.r.randint(1, 4))]
        self.structs.append((name, fs))
        self.top.append("struct %s { %s }" % (name, ", ".join("%s: %s" % f for f in fs)))
        return name, fs

    def new_enum(self):
        name = "E%d" % len(self.enums)
        vs = []
        for i in range(self.r.randint(2, 4)):
            vs.append(("V%d" % i, [self.r.choice(INT_TYPES) for _ in range(self.r.randint(0, 2))]))
        self.enums.append((name, vs))
        parts = []
        for vn, tys in vs:
            parts.append("%s(%s)" % (vn, ", ".join(tys)) if tys else vn)
        self.top.append("enum %s { %s }" % (name, ", ".join(parts)))
        return name, vs

    def struct_type(self):
        return self.r.choice(self.structs) if self.structs else self.new_struct()

    def enum_type(self):
        return self.r.choice(self.enums) if self.enums else self.new_enum()

    def extra_params(self):
        """0-2 value parameters (integers of any width) after the var parameter."""
        return [("q%d" % i, self.r.choice(INT_TYPES), False, None) for i in range(self.r.randint(0, 2))]

    def varp_helper(self, name, sig_type, params, body_fn, ty):
        """`fn NAME(x: var SIG_TYPE, params)`. The body does not see x (x is not declared in its scope), so it reads only
        the value parameters and literals, and assigns x or a field of x, which lane 117 allows. E0103 (returning,
        let-binding, struct-literal, send or spawn of x) is never emitted."""
        out = self.with_function_scope(params, body_fn)
        sig = "".join(", %s: %s" % (n, t) for n, t, _, _ in params)
        self.top.append("fn %s(x: var %s%s) {" % (name, sig_type, sig))
        self.top += out
        self.top.append("}")
        self.fns.append(Fn(name, [("var", ty)] + [("val", t) for _, t, _, _ in params], "Unit", "varp"))

    def s_varp(self, depth):
        """A var parameter of an integer (any width), a struct or an enum, changed by a helper and then printed by the
        caller. Lane 117: the argument is a var local, never passed twice, never passed with one of its fields."""
        k = self.r.choices(["int", "struct", "enum"], [3, 2, 2])[0]
        getattr(self, "varp_" + k)()

    def varp_int(self):
        t = self.r.choice(INT_TYPES)
        extra = self.extra_params()
        name = self.fresh("vp")

        def body():
            if self.chance(0.5):
                self.emit("if %s {" % self.bool_expr(1))
                self.emit("    x = %s;" % self.int_expr(t, 1)[0])
                self.emit("} else {")
                self.emit("    x = %s;" % self.int_expr(t, 1)[0])
                self.emit("}")
            else:
                self.emit("x = %s;" % self.int_expr(t, 0)[0])

        self.varp_helper(name, t, extra, body, t)
        args = [self.int_expr(et, 2)[0] for _, et, _, _ in extra]
        x = self.fresh("x")
        self.emit("var %s: %s = %s;" % (x, t, self.int_expr(t, 1)[0]))
        self.emit("%s(%s);" % (name, ", ".join([x] + args)))
        self.emit("print(%s);" % x)
        self.declare(x, t, True)
        self.use("var_param", "var_param_int")

    def varp_struct(self):
        sname, fs = self.struct_type()
        ty = "S:" + sname
        extra = self.extra_params()
        name = self.fresh("vp")

        def body():
            if self.chance(0.5):
                self.emit("x = %s;" % self.struct_value(ty))
            for _ in range(self.r.randint(1, 2)):
                fname, ft = self.r.choice(fs)
                self.emit("x.%s = %s;" % (fname, self.bool_expr(1) if ft == "Bool" else self.int_expr(ft, 1)[0]))

        self.varp_helper(name, sname, extra, body, ty)
        args = [self.int_expr(et, 2)[0] for _, et, _, _ in extra]
        sv = self.fresh("s")
        self.emit("var %s = %s;" % (sv, self.struct_value(ty)))
        self.emit("%s(%s);" % (name, ", ".join([sv] + args)))
        self.emit("print(%s);" % ", ".join("%s.%s" % (sv, fname) for fname, _ in fs))
        self.declare(sv, ty, True)
        self.use("var_param", "var_param_struct")

    def varp_enum(self):
        ename, vs = self.enum_type()
        ty = "E:" + ename
        extra = self.extra_params()
        name = self.fresh("vp")

        def value():
            vn, tys = self.r.choice(vs)
            args = ", ".join(self.int_expr(t, 1)[0] for t in tys)
            return "%s::%s%s" % (ename, vn, "(%s)" % args if tys else "")

        def body():
            if len(vs) > 1 and self.chance(0.5):
                self.emit("if %s {" % self.bool_expr(1))
                self.emit("    x = %s;" % value())
                self.emit("} else {")
                self.emit("    x = %s;" % value())
                self.emit("}")
            else:
                self.emit("x = %s;" % value())

        self.varp_helper(name, ename, extra, body, ty)
        args = [self.int_expr(et, 2)[0] for _, et, _, _ in extra]
        ev = self.fresh("e")
        self.emit("var %s = %s;" % (ev, value()))
        self.emit("%s(%s);" % (name, ", ".join([ev] + args)))
        self.emit("match %s {" % ev)
        self.indent += 1
        for idx, (vn, tys) in enumerate(vs):
            binds = [self.fresh("p") for _ in tys]
            pat = "%s::%s%s" % (ename, vn, "(%s)" % ", ".join(binds) if tys else "")
            self.emit("%s => {" % pat)
            self.emit("    print(%s);" % ", ".join([str(idx)] + binds))
            self.emit("},")
        self.indent -= 1
        self.emit("}")
        self.use("var_param", "var_param_enum", "enum", "match")

    def s_reassign(self, depth):
        """Reassign after move: a buffer or a unique struct is moved into a sink, then the name is given a fresh value and used."""
        if self.r.choices(["bytes", "unique"], [2, 1])[0] == "bytes":
            self.reassign_bytes()
        else:
            self.reassign_unique()

    def bytes_sink(self):
        """A helper that takes a Bytes by move and returns an Int (the bytes_unique kind); made when there is none."""
        cands = [f for f in self.fns if f.params[:1] == [("unique", "Bytes")] and f.ret == "Int"]
        if cands:
            return self.r.choice(cands)
        self.helper_bytes(self.fresh("sk"), "bytes_unique")
        return self.fns[-1]

    def reassign_bytes(self):
        sink = self.bytes_sink()
        bn, r = self.fresh("rb"), self.fresh("r")
        # the fresh value is declared with a size of at least 8: bytes_index has no in-range index for a wider read otherwise
        n0, n1 = self.r.choice([1, 2, 4, 8]), self.r.choice([8, 16, 32])
        args = [self.int_expr(t, 2)[0] for _, t in sink.params[1:]]
        self.emit("var %s = bytes_new(%d);" % (bn, n0))
        self.emit("let %s = %s(%s);" % (r, sink.name, ", ".join([bn] + args)))
        self.emit("print(%s);" % r)
        self.emit("%s = bytes_new(%d);" % (bn, n1))
        self.emit("bytes_set(%s, 0, %d);" % (bn, self.r.randint(0, 255)))
        self.emit("print(bytes_len(%s), bytes_get(%s, 0));" % (bn, bn))
        self.declare(bn, "Bytes", True, n1)
        self.use("reassign_move_bytes", "unique_param", "bytes")

    def unique_struct(self):
        """The unique struct U0 and a sink that takes it by move; declared on first use."""
        if self.uniq is None:
            name, sink = "U0", self.fresh("us")
            self.top.append("unique type %s { n: Int, data: Bytes }" % name)
            self.top.append("fn %s(u: unique %s): Int {" % (sink, name))
            self.top.append("    let %s { n, data } = u;" % name)
            self.top.append("    (n & 1023) + bytes_len(data)")
            self.top.append("}")
            self.fns.append(Fn(sink, [("unique", name)], "Int", "usink"))
            self.uniq = (name, sink)
        return self.uniq

    def reassign_unique(self):
        tname, sink = self.unique_struct()
        u, r = self.fresh("u"), self.fresh("r")
        self.emit("let %s = %s { n: %s, data: bytes_new(%d) };" % (u, tname, self.int_expr("Int", 1)[0], self.r.choice([1, 2, 4, 8])))
        self.emit("let %s = %s(%s);" % (r, sink, u))
        self.emit("print(%s);" % r)
        # a var may not hold a unique struct (E0111), so the moved name is bound again with let, not assigned
        self.emit("let %s = %s { n: %s, data: bytes_new(%d) };" % (u, tname, self.int_expr("Int", 1)[0], self.r.choice([1, 2, 4, 8])))
        self.emit("{")
        self.emit("    let %s { n, data } = %s;" % (tname, u))
        self.emit("    print(n, bytes_len(data));")
        self.emit("}")
        self.use("reassign_move_unique", "unique_param")

    # ---------- top-level declarations ----------
    def gen_types(self):
        for _ in range(self.r.randint(0, 2)):
            self.new_struct()
        for _ in range(self.r.randint(0, 2)):
            self.new_enum()
        for _ in range(self.r.randint(0, 2)):
            name = "R%d" % len(self.recs)
            fs = [("g%d" % i, self.r.choice(INT_TYPES + ["Bool"])) for i in range(self.r.randint(1, 4))]
            self.recs.append((name, fs))
            self.top.append("struct %s { %s }" % (name, ", ".join("%s: %s" % f for f in fs)))

    def gen_helpers(self):
        for i in range(self.r.randint(0, 4)):
            kind = self.r.choices(["plain", "rec", "bytes_var", "bytes_borrow", "bytes_unique", "bytes_ret", "result", "structp"],
                                  [4, 1, 2, 2, 2, 1, 1, 1])[0]
            name = "h%d" % i
            if kind == "plain":
                self.helper_plain(name)
            elif kind == "rec":
                self.helper_rec(name)
            elif kind == "result":
                self.helper_result(name)
            elif kind == "structp" and self.structs:
                self.helper_structp(name)
            elif kind.startswith("bytes"):
                self.helper_bytes(name, kind)
            else:
                self.helper_plain(name)

    def with_function_scope(self, params, body_fn):
        saved = (self.lines, self.indent, self.scopes, self.loop_depth, self.prelude)
        self.lines, self.indent, self.scopes, self.loop_depth, self.prelude = [], 1, [[]], 0, []
        for pn, pt, mutable, size in params:
            self.declare(pn, pt, mutable, size)
        body_fn()
        out = ["    " + l for l in self.prelude] + self.lines
        self.lines, self.indent, self.scopes, self.loop_depth, self.prelude = saved
        return out

    def helper_plain(self, name):
        ret = self.r.choice(INT_TYPES)
        params = [(self.r.choice(INT_TYPES)) for _ in range(self.r.randint(0, 3))]
        pn = [("p%d" % i, t, False, None) for i, t in enumerate(params)]
        sig = ", ".join("%s: %s" % (n, t) for n, t, _, _ in pn)

        def body():
            for _ in range(self.r.randint(0, 4)):
                self.stmt(2)
            if self.chance(0.3):
                self.emit("if %s {" % self.bool_expr(1))
                self.emit("    return %s;" % self.int_expr(ret, 1)[0])
                self.emit("}")
            self.emit(self.int_expr(ret, 0)[0])
        saved_fns = self.fns
        out = self.with_function_scope(pn, body)
        self.top.append("fn %s(%s): %s {" % (name, sig, ret))
        self.top += out
        self.top.append("}")
        self.fns.append(Fn(name, [("val", t) for t in params], ret))

    def helper_rec(self, name):
        self.use("recursion")
        self.top.append("fn %s(n: Int, a: Int): Int {" % name)
        self.top.append("    if n <= 0 { a } else { %s(n - 1, a + n) }" % name if False else "    if n <= 0 {")
        self.top.append("        a")
        self.top.append("    } else {")
        self.top.append("        %s(n - 1, a %s n)" % (name, self.r.choice(["+", "-", "^"])))
        self.top.append("    }")
        self.top.append("}")
        f = Fn(name, [("val", "Int"), ("val", "Int")], "Int", "rec")
        self.fns.append(f)
        f.rec = True

    def helper_result(self, name):
        if not self.has_err_impl:
            self.top.append('impl Error for String { code: "E_STR", retryable: false, personal: false }')
            self.has_err_impl = True
        self.use("result")
        lim = self.r.randint(0, 6)
        self.top.append("fn %s_chk(x: Int): Result[String, Int] {" % name)
        self.top.append("    if x > %d {" % lim)
        self.top.append("        Err(\"over\")")
        self.top.append("    } else {")
        self.top.append("        Ok(x * 2)")
        self.top.append("    }")
        self.top.append("}")
        self.top.append("fn %s(x: Int): Result[String, Int] {" % name)
        self.top.append("    let v = %s_chk(x)?;" % name)
        self.top.append("    Ok(v + 1)")
        self.top.append("}")
        self.use("question")
        self.fns.append(Fn(name, [("val", "Int")], "Result", "result"))

    def helper_structp(self, name):
        sname, fs = self.r.choice(self.structs)
        ret = self.r.choice(INT_TYPES)
        pn = [("s", "S:" + sname, False, None)]

        def body():
            self.emit(self.int_expr(ret, 0)[0])
        out = self.with_function_scope(pn, body)
        self.top.append("fn %s(s: %s): %s {" % (name, sname, ret))
        self.top += out
        self.top.append("}")
        self.fns.append(Fn(name, [("val", "S:" + sname)], ret))
        self.use("struct_param")

    def helper_bytes(self, name, kind):
        extra = [self.r.choice(INT_TYPES) for _ in range(self.r.randint(0, 2))]
        pn_extra = [("q%d" % i, t, False, None) for i, t in enumerate(extra)]
        esig = "".join(", %s: %s" % (n, t) for n, t, _, _ in pn_extra)
        size = 8
        if kind == "bytes_var":
            def body():
                # the buffer size is unknown to the callee: access through a length-guarded index
                for _ in range(self.r.randint(1, 3)):
                    self.emit("if bytes_len(buf) > 8 {")
                    k = self.r.random()
                    if k < 0.5:
                        self.emit("    bytes_set(buf, %d, %s);" % (self.r.randint(0, 7), self.int_expr("UInt8", 1)[0]))
                    else:
                        self.emit("    bytes_put_i32(buf, %d, %s);" % (self.r.randint(0, 4), self.int_expr("Int32", 1)[0]))
                    self.emit("}")
            out = self.with_function_scope([("buf", "BytesU", False, None)] + pn_extra, body)
            self.top.append("fn %s(buf: var Bytes%s) {" % (name, esig))
            self.top += out
            self.top.append("}")
            self.fns.append(Fn(name, [("var", "Bytes")] + [("val", t) for t in extra], "Unit"))
        elif kind == "bytes_borrow":
            ret = self.r.choice(["Int", "UInt8", "Int8", "UInt16", "Int32", "UInt32", "UInt64"])

            def body():
                self.emit("if bytes_len(buf) > 8 {")
                self.emit("    return %s;" % self.bytes_read(Var("buf", "Bytes", False, 8), ret))
                self.emit("}")
                self.emit(self.int_expr(ret, 1)[0])
            out = self.with_function_scope([("buf", "BytesU", False, None)] + pn_extra, body)
            self.top.append("fn %s(buf: borrow Bytes%s): %s {" % (name, esig, ret))
            self.top += out
            self.top.append("}")
            self.fns.append(Fn(name, [("borrow", "Bytes")] + [("val", t) for t in extra], ret))
        elif kind == "bytes_unique":
            self.top.append("fn %s(buf: unique Bytes%s): Int {" % (name, esig))
            self.top.append("    bytes_len(buf)")
            self.top.append("}")
            self.fns.append(Fn(name, [("unique", "Bytes")] + [("val", t) for t in extra], "Int"))
        else:
            self.top.append("fn %s(buf: unique Bytes%s): unique Bytes {" % (name, esig))
            self.top.append("    if bytes_len(buf) > 0 {")
            self.top.append("        bytes_set(buf, 0, %d);" % self.r.randint(0, 255))
            self.top.append("    }")
            self.top.append("    buf")
            self.top.append("}")
            self.fns.append(Fn(name, [("unique", "Bytes")] + [("val", t) for t in extra], "Bytes"))

    # ---------- concurrency scenarios ----------
    def scenario_channels(self):
        self.use("channel", "spawn", "join", "recv", "send")
        self.effects.update(["Spawn", "Suspend"])
        cap = self.r.randint(1, 4)
        nw = self.r.randint(1, 3)
        per = [self.r.randint(0, 5) for _ in range(nw)]
        wname = self.fresh("worker")
        mul = self.r.randint(1, 5)
        self.top.append("fn %s(out: Channel[Int], base: Int, n: Int) with Suspend {" % wname)
        self.top.append("    for i in 0..n {")
        self.top.append("        discard send(out, base + i * %d);" % mul)
        if self.chance(0.4):
            self.top.append("        yield();")
            self.use("yield")
        self.top.append("    }")
        self.top.append("}")
        c = self.fresh("ch")
        self.emit("let %s = channel(%d, Block);" % (c, cap))
        hs = []
        for i, n in enumerate(per):
            h = self.fresh("h")
            self.emit("let %s = spawn %s(%s, %d, %d);" % (h, wname, c, 100 * (i + 1), n))
            hs.append(h)
        acc = self.fresh("acc")
        self.emit("var %s = 0;" % acc)
        self.declare(acc, "Int", False)
        total = sum(per)
        self.emit("for k in 0..%d {" % total)
        self.emit("    let m = recv(%s);" % c)
        self.emit("    %s = %s + m;" % (acc, acc))
        if self.chance(0.5):
            self.emit("    print(m);")
        self.emit("}")
        self.emit("print(%s);" % acc)
        for h in hs:
            self.emit("discard %s.join();" % h)
        self.emit("print(\"workers-done\");")

    def scenario_reqrep(self):
        """Request/reply (lane 029c, F7): riverflows other than main create their own reply channel, send it in a record and
        receive once (served), return before the reply arrives (late: the server answers a freed channel under any policy),
        or are cancelled while waiting. The reply channels are received on by their creator only, so the C runtime frees
        them when the creator ends; every engine must agree on what the late sends do."""
        self.use("channel", "spawn", "join", "recv", "send", "reqrep")
        self.effects.update(["Spawn", "Suspend"])
        kind = self.r.choice(["served", "served", "late", "late", "cancelled"])
        rq, srv, cli = self.fresh("Rq"), self.fresh("server"), self.fresh("client")
        mul, add = self.r.randint(1, 5), self.r.randint(0, 9)
        k = self.r.randint(1, 4) if kind == "served" else 1
        self.top.append("unique type %s { n: Int, reply: Channel[Int] }" % rq)
        if kind == "late":
            pol = self.r.choice(["Block", "Fail", "DropNewest", "DropOldest"])
            cap = self.r.randint(1, 3)
            sends = self.r.randint(1, 5)
        else:
            pol, cap, sends = "Block", self.r.randint(1, 2), 1
        self.top.append("fn %s(ch: Channel[%s], k: Int) with Suspend {" % (srv, rq))
        self.top.append("    for i in 0..k {")
        self.top.append("        let r = recv(ch);")
        for _ in range(self.r.randint(0, 3) if kind == "served" else self.r.randint(2, 4)):
            self.top.append("        yield();")
        self.use("yield")
        if kind == "late":
            self.top.append("        for j in 0..%d {" % sends)
            if pol == "Fail":
                self.top.append("            print(send(r.reply, r.n * %d + j));" % mul)
            else:
                self.top.append("            discard send(r.reply, r.n * %d + j);" % mul)
                self.top.append("            print(\"sent\", j);")
            self.top.append("        }")
        else:
            self.top.append("        discard send(r.reply, r.n * %d + %d);" % (mul, add))
        self.top.append("    }")
        self.top.append("}")
        self.top.append("fn %s(ch: Channel[%s], n: Int): Int with Suspend {" % (cli, rq))
        self.top.append("    let rep = channel(%d, %s);" % (cap, pol))
        self.top.append("    discard send(ch, %s { n: n, reply: rep.clone() });" % rq)
        if kind == "late":
            self.top.append("    yield();")
            self.top.append("    n")
        else:
            self.top.append("    recv(rep)")
        self.top.append("}")
        ch = self.fresh("rqch")
        self.emit("let %s = channel(%d, Block);" % (ch, self.r.randint(1, 4)))
        self.emit("spawn %s(%s.clone(), %d);" % (srv, ch, k))
        if kind == "cancelled":
            h = self.fresh("h")
            self.emit("let %s = spawn %s(%s.clone(), %d);" % (h, cli, ch, self.r.randint(0, 9)))
            self.emit("yield();")
            self.emit("cancel(%s);" % h)
            self.use("cancel")
        else:
            acc = self.fresh("acc")
            self.emit("var %s = 0;" % acc)
            self.declare(acc, "Int", False)
            for i in range(k):
                h = self.fresh("h")
                self.emit("let %s = spawn %s(%s.clone(), %d);" % (h, cli, ch, self.r.randint(0, 9)))
                self.emit("%s = %s + %s.join();" % (acc, acc, h))
            self.emit("print(%s);" % acc)
        # the detached server may still be answering (late sends, a blocked send): let it run
        self.emit("for w in 0..10 {")
        self.emit("    yield();")
        self.emit("}")
        self.emit("print(\"reqrep-done\");")

    def scenario_pipeline(self):
        self.use("channel", "spawn", "join", "recv", "send", "pipeline")
        self.effects.update(["Spawn", "Suspend"])
        st = self.fresh("stage")
        self.top.append("fn %s(inp: Channel[Int], out: Channel[Int], n: Int) with Suspend {" % st)
        self.top.append("    for i in 0..n {")
        self.top.append("        let v = recv(inp);")
        self.top.append("        discard send(out, v %s %d);" % (self.r.choice(["+", "*", "-"]), self.r.randint(1, 9)))
        self.top.append("    }")
        self.top.append("}")
        src = self.fresh("src")
        self.top.append("fn %s(out: Channel[Int], n: Int) with Suspend {" % src)
        self.top.append("    for i in 0..n {")
        self.top.append("        discard send(out, i);")
        self.top.append("    }")
        self.top.append("}")
        n = self.r.randint(1, 6)
        a, b = self.fresh("ca"), self.fresh("cb")
        self.emit("let %s = channel(%d, Block);" % (a, self.r.randint(1, 3)))
        self.emit("let %s = channel(%d, Block);" % (b, self.r.randint(1, 3)))
        h1, h2 = self.fresh("h"), self.fresh("h")
        self.emit("let %s = spawn %s(%s, %d);" % (h1, src, a, n))
        self.emit("let %s = spawn %s(%s, %s, %d);" % (h2, st, a, b, n))
        self.emit("for k in 0..%d {" % n)
        self.emit("    print(recv(%s));" % b)
        self.emit("}")
        self.emit("discard %s.join();" % h1)
        self.emit("discard %s.join();" % h2)

    def scenario_race(self):
        self.use("race", "spawn", "yield")
        self.effects.update(["Spawn", "Suspend"])
        sl, fa = self.fresh("slow"), self.fresh("fast")
        ys = self.r.randint(1, 3)
        self.top.append("fn %s(): Int with Suspend {" % sl)
        for _ in range(ys):
            self.top.append("    yield();")
        self.top.append("    %d" % self.r.randint(1, 9))
        self.top.append("}")
        self.top.append("fn %s(): Int with Suspend {" % fa)
        if self.chance(0.5):
            self.top.append("    yield();")
        self.top.append("    %d" % self.r.randint(10, 19))
        self.top.append("}")
        if self.chance(0.5):
            self.emit("print(race(%s, %s));" % (sl, fa))
        else:
            self.emit("print(race(%s, %s));" % (fa, sl))

    def scenario_cancel(self):
        self.use("cancel", "spawn", "yield", "join")
        self.effects.update(["Spawn", "Suspend"])
        v = self.fresh("victim")
        self.top.append("fn %s(): Int with Suspend {" % v)
        self.top.append("    yield();")
        self.top.append("    print(\"victim-after-yield\");")
        self.top.append("    9")
        self.top.append("}")
        h = self.fresh("h")
        self.emit("let %s = spawn %s();" % (h, v))
        cancelled = self.chance(0.6)
        if cancelled:
            self.emit("cancel(%s);" % h)
        self.emit("yield();")
        if not cancelled:
            self.emit("discard %s.join();" % h)
        self.emit("print(\"cancel-done\");")

    def scenario_fanin(self):
        """Fan-in (mode sched/sim): 2..4 producer riverflows send tagged values (tag * 1000 + i) into one shared channel,
        with a yield between sends at random. main prints each value as it arrives, so output order depends on the
        scheduler interleaving; the exact total is received, then every producer is joined."""
        self.use("fanin", "channel", "spawn", "join", "recv", "send", "yield")
        self.effects.update(["Spawn", "Suspend"])
        wname = self.fresh("producer")
        self.top.append("fn %s(out: Channel[Int], tag: Int, k: Int) with Suspend {" % wname)
        self.top.append("    for i in 0..k {")
        self.top.append("        discard send(out, tag * 1000 + i);")
        if self.chance(0.7):
            self.top.append("        yield();")
        self.top.append("    }")
        self.top.append("}")
        ks = [self.r.randint(1, 5) for _ in range(self.r.randint(2, 4))]
        c = self.fresh("fan")
        self.emit("let %s = channel(%d, Block);" % (c, self.r.randint(1, 3)))
        hs = []
        for i, k in enumerate(ks):
            h = self.fresh("h")
            self.emit("let %s = spawn %s(%s, %d, %d);" % (h, wname, c, i + 1, k))
            hs.append(h)
        j = self.fresh("j")
        self.emit("for %s in 0..%d {" % (j, sum(ks)))
        m = self.fresh("m")
        self.emit("    let %s = recv(%s);" % (m, c))
        self.emit("    print(%s);" % m)
        self.emit("}")
        for h in hs:
            self.emit("discard %s.join();" % h)
        self.emit("print(\"fanin-done\");")

    # ---------- host file I/O (mode fileio) ----------
    def scenario_fileio(self):
        """One host I/O scenario: 1..3 files `fz<seed>_<k>.dat` in the program's directory (run.py gives the C build its own
        temp directory; the interpreter keeps files in memory). Exercises file_create, file_open, file_open_read,
        file_open_append, file_append, file_read_at, file_size, file_truncate, file_sync."""
        self.effects.add("Disk")
        self.use("fileio")
        self.top.append("fn io_cause_fz(e: IoError): Str {")
        self.top.append("    match e {")
        for vn in ("NotFound", "Denied", "Closed", "Failed", "TimedOut"):
            self.top.append('        IoError::%s => "%s",' % (vn, vn))
        self.top.append("    }")
        self.top.append("}")
        for k in range(self.r.randint(1, 3)):
            self.fileio_file(k)

    def fileio_file(self, k):
        name = "fz%d_%d.dat" % (self.seed, k)
        bf, rb = self.fresh("fb"), self.fresh("fr")
        n_fill, n_read = 32, 16
        mul, add = self.r.randint(1, 60), self.r.randint(0, 200)
        self.emit("{")
        self.indent += 1
        self.emit("var %s = bytes_new(%d);" % (bf, n_fill))
        self.emit("for i in 0..%d {" % n_fill)
        self.emit("    bytes_put_be(%s, i, 1, (i * %d + %d) & 255);" % (bf, mul, add))
        self.emit("}")
        self.emit("var %s = bytes_new(%d);" % (rb, n_read))
        total = self.r.randint(4, 14)
        ops = 0
        size = 0
        first = True
        while ops < total:
            if first:
                opener = "file_create"
            else:
                opener = self.r.choices(["file_open_append", "file_open_read", "file_open"], [5, 4, 1])[0]
            first = False
            writable = opener != "file_open_read"
            self.use(opener)
            h = self.fresh("fh")
            self.emit("match %s(\"%s\") {" % (opener, name))
            self.emit("    Ok(%s) => {" % h)
            self.indent += 2
            ops += 1
            if not writable:
                n = self.r.randint(1, 4) if self.safe else self.r.randint(0, 4)
                self.use("file_append", "file_append_ro")
                self.emit("match file_append(%s, %s, 0, %d) {" % (h, bf, n))
                self.fileio_result("Ok(k) => print(\"app-ro\", k),", "Err(e) => print(\"app-ro\", io_cause_fz(e)),")
                ops += 1
            session_ops = self.r.randint(0, 3)
            for _ in range(session_ops):
                if ops >= total:
                    break
                ops += 1
                size = self.fileio_op(h, bf, rb, size, n_fill, n_read, writable)
            self.emit("discard %s.close();" % h)
            self.indent -= 2
            self.emit("    },")
            self.emit("    Err(e) => {")
            self.emit("        print(\"open\", io_cause_fz(e));")
            self.emit("    },")
            self.emit("}")
        m = self.fresh("fm")
        self.emit("match file_open_read(\"fz%d_%d.none\") {" % (self.seed, k))
        self.emit("    Ok(%s) => {" % m)
        self.emit("        discard %s.close();" % m)
        self.emit("    },")
        self.emit("    Err(e) => {")
        self.emit("        print(\"missing\", io_cause_fz(e));")
        self.emit("    },")
        self.emit("}")
        self.indent -= 1
        self.emit("}")
        self.use("bytes")

    def fileio_result(self, ok_arm, err_arm):
        self.emit("    " + ok_arm.lstrip())
        self.emit("    " + err_arm.lstrip())
        self.emit("}")

    def fileio_op(self, h, bf, rb, size, n_fill, n_read, writable):
        choices = ["append", "read", "size", "trunc", "sync"] if writable else ["read", "size"]
        weights = [3, 2, 2, 2, 1] if writable else [2, 2]
        op = self.r.choices(choices, weights)[0]
        if op == "read" and size == 0:
            op = "size"
        if op == "append":
            if self.safe:
                n = self.r.randint(1, 8)
                off = self.r.randint(0, n_fill - n)
            else:
                n, off = self.r.randint(0, n_fill + 4), self.r.randint(0, n_fill + 4)
            self.use("bytes")
            self.use("file_append")
            self.emit("match file_append(%s, %s, %d, %d) {" % (h, bf, off, n))
            self.fileio_result("Ok(k) => { print(\"app\", k); },", "Err(e) => { print(\"app\", io_cause_fz(e)); },")
            return size + n
        if op == "read":
            if self.safe:
                n = self.r.randint(1, min(size, n_read))
                foff = self.r.randint(0, size - n)
                boff = self.r.randint(0, n_read - n)
            else:
                foff, n, boff = self.r.randint(0, size + 6), self.r.randint(0, n_read + 4), self.r.randint(0, n_read + 4)
            self.use("file_read_at")
            self.emit("match file_read_at(%s, %d, %s, %d, %d) {" % (h, foff, rb, boff, n))
            self.fileio_result("Ok(k) => { print(\"read\", k, bytes_get_be(%s, 0, 4)); }," % rb,
                               "Err(e) => { print(\"read\", io_cause_fz(e)); },")
            return size
        if op == "size":
            self.use("file_size")
            self.emit("match file_size(%s) {" % h)
            self.fileio_result("Ok(k) => { print(\"size\", k); },", "Err(e) => { print(\"size\", io_cause_fz(e)); },")
            return size
        if op == "trunc":
            n = self.r.randint(0, size + 8)
            self.use("file_truncate")
            self.emit("match file_truncate(%s, %d) {" % (h, n))
            self.fileio_result("Ok(_) => { print(\"trunc\", %d); }," % n, "Err(e) => { print(\"trunc\", io_cause_fz(e)); },")
            return n
        self.use("file_sync")
        self.emit("match file_sync(%s) {" % h)
        self.fileio_result("Ok(_) => { print(\"sync\"); },", "Err(e) => { print(\"sync\", io_cause_fz(e)); },")
        return size

    def scenario_retry(self):
        self.use("retry")
        r = self.fresh("flaky")
        self.top.append("idempotent fn %s(): Int {" % r)
        self.top.append("    %d" % self.r.randint(1, 9))
        self.top.append("}")
        self.effects.update(["Spawn", "Suspend"])
        self.emit("print(retry(%s));" % r)

    def resource_decl(self):
        if getattr(self, "res_name", None):
            return self.res_name
        self.res_name = "Doc%d" % self.r.randint(0, 99)
        if not self.has_err_impl_app:
            self.top.append('impl Error for AppError { code: "E_IO", retryable: false, personal: false }')
            self.has_err_impl_app = True
        self.top.append("resource type %s closes AppError { fd: Int, on_unwind(self) { print(\"unwind\", self.fd); discard self.close(); } }" % self.res_name)
        return self.res_name

    def scenario_resource(self):
        """Resources (R-OWN-7): closed on every path, unwound when the holder is cancelled, moved through a channel."""
        self.use("resource")
        rn = self.resource_decl()
        kind = self.r.choice(["loop", "cancel", "send", "close_result"])
        if kind == "loop":
            n = self.r.randint(2, 4)
            self.emit("var rc = 0;")
            self.emit("while true {")
            self.emit("    let rf = %s{fd: rc};" % rn)
            self.emit("    rc = rc + 1;")
            self.emit("    if rc == %d {" % n)
            self.emit("        discard rf.close();")
            self.emit("        break;")
            self.emit("    }")
            self.emit("    discard rf.close();")
            self.emit("}")
            self.emit("print(rc);")
        elif kind == "close_result":
            self.emit("let rr = %s{fd: %d};" % (rn, self.r.randint(0, 9)))
            self.emit("match rr.close() {")
            self.emit("    Ok(u) => {")
            self.emit("        print(\"closed\");")
            self.emit("    },")
            self.emit("    Err(e) => {")
            self.emit("        print(\"close-error\");")
            self.emit("    },")
            self.emit("}")
            self.use("match")
        elif kind == "cancel":
            self.effects.update(["Spawn", "Suspend"])
            hn = self.fresh("holder")
            nres = self.r.randint(1, 3)
            self.top.append("fn %s(n: Int) with Suspend {" % hn)
            for i in range(nres):
                self.top.append("    let r%d = %s{fd: n + %d};" % (i, rn, i))
            for _ in range(self.r.randint(1, 3)):
                self.top.append("    yield();")
            self.top.append("    print(\"holder-continues\");")
            for i in reversed(range(nres)):
                self.top.append("    discard r%d.close();" % i)
            self.top.append("}")
            h = self.fresh("h")
            self.emit("let %s = spawn %s(%d);" % (h, hn, self.r.randint(0, 50)))
            for _ in range(self.r.randint(1, 2)):
                self.emit("yield();")
            self.emit("cancel(%s);" % h)
            self.emit("yield();")
            self.emit("print(\"main-after-cancel\");")
        else:
            self.effects.update(["Spawn", "Suspend"])
            sn = self.fresh("rsend")
            self.top.append("fn %s(ch: Channel[unique %s]) with Suspend {" % (sn, rn))
            self.top.append("    let c = %s{fd: %d};" % (rn, self.r.randint(0, 9)))
            self.top.append("    discard send(ch, c);")
            self.top.append("    yield();")
            self.top.append("    print(\"sender-continues\");")
            self.top.append("}")
            ch, h = self.fresh("ch"), self.fresh("h")
            self.emit("let %s = channel(1, Block);" % ch)
            self.emit("let %s = spawn %s(%s);" % (h, sn, ch))
            if self.chance(0.5):
                self.emit("let got = recv(%s);" % ch)
                self.emit("discard got.close();")
            else:
                self.emit("yield();")
                self.emit("cancel(%s);" % h)
                self.emit("yield();")
            self.emit("print(\"send-done\");")

    def scenario_cell(self):
        self.use("cell", "arena")
        sn = self.fresh("Slot")
        self.top.append("struct %s { v: Cell[Int], tag: Int }" % sn)
        a = self.fresh("ar")
        s = self.fresh("sl")
        self.emit("arena %s {" % a)
        self.emit("    let %s = %s.new_in(%s, tag: %d);" % (s, sn, a, self.r.randint(0, 9)))
        if self.chance(0.8):
            self.emit("    %s.v.set(%s);" % (s, self.int_expr("Int", 2)[0]))
        self.emit("    print(%s.tag);" % s)
        self.emit("}")

    # ---------- package ----------
    def gen_package(self):
        """Two packages: `lib` (layer 1, exposes a few functions) and `app` (layer 2, depends on lib, calls them and exposes
        wrappers). The entry file is the default package, which is unchecked, and calls the wrappers."""
        self.use("package")
        exposed = []
        lib = []
        fns = []
        for i in range(self.r.randint(1, 3)):
            nm = "lib_f%d" % i
            t = self.r.choice(INT_TYPES)
            lib.append("pub fn %s(x: %s, y: %s): %s {" % (nm, t, t, t))
            op = self.r.choice(["+", "-", "*", "^", "|", "&"]) if not self.safe else self.r.choice(["^", "|", "&"])
            lib.append("    (x %s y) %s %s" % (op, self.r.choice(["+", "^"]) if not self.safe else "^", "x" if self.chance(0.5) else "y"))
            lib.append("}")
            exposed.append(nm)
            fns.append((nm, t))
        lib.append("fn lib_hidden(x: Int): Int {")
        lib.append("    x + 1")
        lib.append("}")
        app = ['import lib.lib;']
        wrappers = []
        for i, (nm, t) in enumerate(fns):
            w = "app_w%d" % i
            app.append("pub fn %s(x: %s): %s {" % (w, t, t))
            app.append("    %s(x, %s)" % (nm, self.lit(t) if t == "Int" else "x"))
            app.append("}")
            wrappers.append((w, t))
            self.fns.append(Fn(w, [("val", t)], t))
        m = self.mutation
        if m == "pkg_hidden":
            app.append("pub fn app_bad(x: Int): Int {")
            app.append("    lib_hidden(x)")
            app.append("}")
            wrappers.append(("app_bad", "Int"))
        lib_toml = 'package = "lib"\nlayer = 1\nexposes = [%s]\n' % ", ".join('"%s"' % e for e in exposed)
        deps = "" if m == "pkg_no_depends" else 'depends = ["lib"]\n'
        layer = 1 if m == "pkg_layer" else 2
        app_toml = 'package = "app"\nlayer = %d\n%sexposes = [%s]\n' % (layer, deps, ", ".join('"%s"' % w for w, _ in wrappers))
        self.lib_files = {"lib/caiman.toml": lib_toml, "lib/lib.cm": "\n".join(lib) + "\n", "app/caiman.toml": app_toml, "app/app.cm": "\n".join(app) + "\n"}

    # ---------- mutants: programs that the checker must reject ----------
    MUTANTS = ["use_after_move", "assign_let", "mutate_borrow", "alias_var", "missing_effect", "pkg_hidden", "pkg_no_depends", "pkg_layer", "move_in_loop",
               "slice_then_mutate", "mix_widths", "const_overflow", "unknown_name", "wrong_arity", "use_after_send", "bad_return_type",
               "resource_unclosed", "resource_use_after_close", "move_borrow_param", "send_cell", "escape_slice", "scope_exit_use",
               "nonexhaustive_match", "arena_escape", "var_arg_not_var", "moved_in_branch", "lent_then_change_arg"]

    def mutate(self, kind):
        e = self.emit
        self.top.append("fn mut_take(b: unique Bytes): Int {")
        self.top.append("    bytes_len(b)")
        self.top.append("}")
        if kind == "use_after_move":
            e("let mb = bytes_new(4);")
            e("discard mut_take(mb);")
            e("print(bytes_len(mb));")
        elif kind == "assign_let":
            e("let ml = 1;")
            e("ml = 2;")
            e("print(ml);")
        elif kind == "mutate_borrow":
            self.top.append("fn mut_b(b: borrow Bytes) {")
            self.top.append("    bytes_set(b, 0, 1);")
            self.top.append("}")
            e("var mb = bytes_new(4);")
            e("mut_b(mb);")
        elif kind == "alias_var":
            e("var mb = bytes_new(8);")
            e("bytes_copy(mb, 0, mb, 1, 2);")
        elif kind == "missing_effect":
            self.top.append("fn mut_w(): Int with Suspend {")
            self.top.append("    yield();")
            self.top.append("    1")
            self.top.append("}")
            e("let mh = spawn mut_w();")
            e("discard mh.join();")
            self.effects.discard("Spawn")
            self.effects.discard("Suspend")
        elif kind == "pkg_hidden":
            e("print(app_bad(1));")
        elif kind in ("pkg_no_depends", "pkg_layer"):
            e("print(app_w0(%s));" % self.lit(self.fns[-1].ret if self.fns and self.fns[-1].name.startswith("app_w") else "Int") if False else "print(1);")
        elif kind == "move_in_loop":
            e("let mb = bytes_new(2);")
            e("var mw = 0;")
            e("while mw < 2 {")
            e("    mw = mw + 1;")
            e("    discard mut_take(mb);")
            e("}")
        elif kind == "slice_then_mutate":
            e("var mb = bytes_new(8);")
            e("let msl = slice(mb, 0, 4);")
            e("bytes_set(mb, 0, 1);")
            e("print(bytes_len(msl));")
        elif kind == "mix_widths":
            e("var ma: Int8 = 1;")
            e("var mc: Int16 = 2;")
            e("print(ma + mc);")
        elif kind == "const_overflow":
            e("let mo: Int8 = 200;")
            e("print(mo);")
        elif kind == "unknown_name":
            e("print(mu_undefined);")
        elif kind == "wrong_arity":
            e("discard mut_take();")
        elif kind == "use_after_send":
            self.effects.update(["Spawn", "Suspend"])
            self.top.append("fn mut_sink(c: Channel[Bytes]) with Suspend {")
            self.top.append("    discard recv(c);")
            self.top.append("}")
            e("let mc = channel(1, Block);")
            e("let mh = spawn mut_sink(mc);")
            e("let mb = bytes_new(2);")
            e("discard send(mc, mb);")
            e("print(bytes_len(mb));")
        elif kind in ("resource_unclosed", "resource_use_after_close"):
            rn = self.resource_decl()
            e("let mr = %s{fd: 1};" % rn)
            if kind == "resource_use_after_close":
                e("discard mr.close();")
                e("discard mr.close();")
        elif kind == "move_borrow_param":
            self.top.append("fn mut_mb(b: borrow Bytes): Int {")
            self.top.append("    mut_take(b)")
            self.top.append("}")
            e("let mb = bytes_new(2);")
            e("print(mut_mb(mb));")
        elif kind == "send_cell":
            self.effects.update(["Spawn", "Suspend"])
            self.top.append("struct MutBox { v: Cell[Int] }")
            self.top.append("fn mut_sink(c: Channel[MutBox]) with Suspend {")
            self.top.append("    discard recv(c);")
            self.top.append("}")
            e("arena ma {")
            e("    let mbx = MutBox.new_in(ma);")
            e("    let mc = channel(1, Block);")
            e("    let mh = spawn mut_sink(mc);")
            e("    discard send(mc, mbx);")
            e("}")
        elif kind == "escape_slice":
            self.top.append("fn mut_es(): Int {")
            self.top.append("    let mb = bytes_new(4);")
            self.top.append("    let ms = slice(mb, 0, 2);")
            self.top.append("    bytes_len(ms)")
            self.top.append("}")
            self.top.append("fn mut_es2(b: borrow Bytes) {")
            self.top.append("    bytes_set(b, 0, 1);")
            self.top.append("}")
            e("let mb = bytes_new(4);")
            e("let msl = slice(mb, 0, 2);")
            e("mut_es2(msl);")
        elif kind == "scope_exit_use":
            e("{")
            e("    let mi = 3;")
            e("}")
            e("print(mi);")
        elif kind == "nonexhaustive_match":
            self.top.append("enum MutE { A, B, C }")
            e("let me = MutE::A;")
            e("match me {")
            e("    MutE::A => {")
            e("        print(1);")
            e("    },")
            e("    MutE::B => {")
            e("        print(2);")
            e("    },")
            e("}")
        elif kind == "arena_escape":
            e("var mouter = bytes_new(2);")
            e("arena ma budget 100 {")
            e("    let mab = bytes_new_in(ma, 2);")
            e("    mouter = mab;")
            e("}")
        elif kind == "var_arg_not_var":
            self.top.append("fn mut_v(b: var Bytes) {")
            self.top.append("    bytes_set(b, 0, 1);")
            self.top.append("}")
            e("let mb = bytes_new(2);")
            e("mut_v(mb);")
        elif kind == "moved_in_branch":
            e("let mb = bytes_new(2);")
            e("if %s {" % self.bool_expr(1))
            e("    discard mut_take(mb);")
            e("}")
            e("print(bytes_len(mb));")
        elif kind == "bad_return_type":
            self.top.append("fn mut_r(): Int {")
            self.top.append("    true")
            self.top.append("}")
            e("print(mut_r());")
        elif kind == "lent_then_change_arg":
            self.top.append("fn mut_lend_pair(b: borrow Bytes, n: Int): Int {")
            self.top.append("    bytes_len(b) + n")
            self.top.append("}")
            self.top.append("fn mut_lend_chg(b: var Bytes): Int {")
            self.top.append("    bytes_set(b, 0, 1);")
            self.top.append("    1")
            self.top.append("}")
            e("var mb = bytes_new(4);")
            if self.chance(0.5):
                e("print(mut_lend_pair(mb, mut_lend_chg(mb)));")
            else:
                e("print(mut_lend_pair(mb, mut_take(mb)));")

    # ---------- driver ----------
    def scenario_draws(self):
        """The concurrency scenarios of main (their order and positions are drawn by program)."""
        if self.mode == "sim":
            extras = [self.scenario_channels, self.scenario_fanin]
            for sc in (self.scenario_pipeline, self.scenario_race, self.scenario_cancel, self.scenario_reqrep):
                if self.chance(0.3):
                    extras.append(sc)
            return extras
        extras = []
        if self.chance(0.22):
            extras.append(self.scenario_channels)
        if self.chance(REQREP_P):
            extras.append(self.scenario_reqrep)
        if self.chance(0.08):
            extras.append(self.scenario_pipeline)
        if self.chance(0.08):
            extras.append(self.scenario_race)
        if self.chance(0.06):
            extras.append(self.scenario_cancel)
        if self.chance(0.03):
            extras.append(self.scenario_retry)
        if self.chance(0.06):
            extras.append(self.scenario_cell)
        if self.chance(0.10):
            extras.append(self.scenario_resource)
        return extras

    def program(self):
        if self.mode:
            self.use("mode_" + self.mode)
        self.gen_types()
        if self.pkg:
            self.gen_package()
        self.gen_helpers()
        if self.mode == "sched":
            extras = [self.scenario_fanin for _ in range(self.r.randint(1, 3))]
            nstmts = self.r.randint(2, 10)
        elif self.mode == "fileio":
            extras = [self.scenario_fileio]
            nstmts = self.r.randint(6, 30)
        else:
            extras = self.scenario_draws()
            nstmts = self.r.randint(31, 80) if self.mode == "long" else self.r.randint(6, 30)
        self.main_stmts = nstmts
        positions = sorted(self.r.randrange(nstmts + 1) for _ in extras)
        pi = 0
        for i in range(nstmts + 1):
            while pi < len(extras) and positions[pi] == i:
                extras[pi]()
                pi += 1
            if i < nstmts:
                self.stmt(0)
        if self.mutation:
            self.mutate(self.mutation)
        # final prints so that state differences surface
        for v in self.vars_of(lambda v: v.ty in WIDTHS or v.ty == "Bool")[:8]:
            self.emit("print(%s);" % (("widen(%s)" % v.name) if v.ty in WIDTHS and v.ty != "Int" else v.name))
        out = ["// features: " + ",".join(sorted(self.feat))]
        if self.mutation:
            out.append("// mutant: " + self.mutation)
        if self.uses_std:
            out.append('import std.data;')
        if self.pkg:
            out.append('import app.app;')
        out += self.top
        eff = sorted(self.effects)
        out.append("pub fn main()%s {" % ((" with " + ", ".join(eff)) if eff else ""))
        out += ["    " + l for l in self.prelude]
        out += self.lines
        out.append("}")
        return "\n".join(out) + "\n"


def generate(seed, pkg=None, mutation=None, mode=None):
    if pkg is None:
        pkg = random.Random(seed ^ 0x5A5A).random() < 0.07
    if mutation and mutation.startswith("pkg_"):
        pkg = True
    g = Gen(seed, pkg, mutation, mode)
    g.safe = random.Random(seed ^ 0xA5A5).random() < 0.8
    src = g.program()
    return src, g.lib_files


def mutation_for(seed):
    return Gen.MUTANTS[seed % len(Gen.MUTANTS)]


def write(seed, outdir, mutant=False, mode=None):
    src, files = generate(seed, mutation=mutation_for(seed) if mutant else None, mode=mode)
    os.makedirs(outdir, exist_ok=True)
    with open(os.path.join(outdir, "main.cm"), "w") as f:
        f.write(src)
    for rel, text in files.items():
        path = os.path.join(outdir, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
    return src


if __name__ == "__main__":
    args = sys.argv[1:]
    seed = int(args[0])
    out = None
    mode = None
    if "-o" in args:
        out = args[args.index("-o") + 1]
    if "--mode" in args:
        mode = args[args.index("--mode") + 1]
    if out:
        write(seed, out, "--mutant" in args, mode)
    else:
        sys.stdout.write(generate(seed, mutation=mutation_for(seed) if "--mutant" in args else None, mode=mode)[0])
