#!/usr/bin/env python3
"""Lane 035d (E1, E2): the arena-provenance forms matrix and its generated corpus.

The list of expression, statement and pattern kinds is read from the AST definition (prototype/src/parser.rs), not
written by hand: a kind that has neither a row below nor an entry in NO_CARRY makes this script fail (and the Rust test
`arena_forms::matrix_covers_every_ast_kind` fails on the committed MATRIX.tsv). For each row and each sink one program
with a tainted input (a buffer allocated in the arena `a`) and its untainted twin (a buffer allocated outside) is written
to prototype/tests/arena_forms/. The tainted program must be rejected with the stated code, the twin accepted.

Usage: tools/gen_arena_forms.py [--check]    (--check: fail if the committed corpus differs from what would be generated)
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PARSER = os.path.join(ROOT, "prototype", "src", "parser.rs")
OUT = os.path.join(ROOT, "prototype", "tests", "arena_forms")


def ast_kinds():
    """Variant names of `enum ExprKind`, `enum Stmt` and `enum Pat`, read from the parser source."""
    src = open(PARSER).read()
    out = {}
    for enum in ("ExprKind", "Stmt", "Pat"):
        m = re.search(r"pub enum %s \{\n(.*?)\n\}\n" % enum, src, re.S)
        body = m.group(1)
        names = []
        depth = 0
        for line in body.split("\n"):
            s = line.strip()
            if depth == 0 and s and not s.startswith("//"):
                mm = re.match(r"([A-Z][A-Za-z0-9]*)", s)
                if mm:
                    names.append(mm.group(1))
            depth += line.count("{") + line.count("(") - line.count("}") - line.count(")")
        out[enum] = names
    return out


# Common program text. `fill` makes a unique buffer that is written, so a freed buffer is observable; `fillv` writes a
# buffer through a `var` parameter, the only way to hand a buffer of an arena to a helper to fill (lane 111, DECISIONS 103.78).
COMMON = """fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }
fn fillv(b: var Bytes) { bytes_set(b, 0, 42); }
fn pass(b: unique Bytes): unique Bytes { b }
fn okb(b: unique Bytes): Result[String, Bytes] { Ok(b) }
impl Error for String { code: "E_STR", retryable: false, personal: false }
unique type Boom { b: Bytes }
impl Error for Boom { code: "E_BOOM", retryable: false, personal: false }
fn errb(b: unique Bytes): Result[Boom, Int] { Err(Boom{b: b}) }
unique type Hold { b: Bytes, n: Int }
sealed trait Pas { fn pas(borrow self, b: unique Bytes): unique Bytes; }
struct PasS { k: Int }
impl Pas for PasS { fn pas(borrow self, b: unique Bytes): unique Bytes { b } }
fn gen_pass[T: Pas](t: borrow T, b: unique Bytes): unique Bytes { t.pas(b) }
"""

# Lane 111: the tainted input is a `var` binding made in the arena and filled through a `var` parameter; the twin is the same
# binding made outside. The hole `{X}` is the binding's name; its declaration is put in front of the row's own statements.
TAINT_PRE = "var tn = bytes_new_in(a, 8); fillv(tn); "
TWIN_PRE = "var tn = bytes_new(8); fillv(tn); "
TAINT = TWIN = "tn"
USE = "widen(bytes_get({}, 0))"


class Row:
    """A form: `pre` statements then an `expr` of type `unique Bytes` built from the hole `{X}`."""

    def __init__(self, rid, kind, pre, expr, eff="", bad="E0202", reject=False, common="", note=""):
        self.rid, self.kind, self.pre, self.expr, self.eff = rid, kind, pre, expr, eff
        self.bad, self.reject, self.common, self.note = bad, reject, common, note


R = []


def row(*a, **k):
    R.append(Row(*a, **k))


OKR = "let r: Result[String, Bytes] = Ok({X}); "
# ---- expression kinds ----
row("var", "Var", "let v = {X}; ", "v")
row("method_chain", "Method", "let s = PasS{k: 1}; ", "s.pas(s.pas({X}))", reject=True, note="a chain of trait method calls; the inner call rejects the arena argument")
row("call_user", "Call", "", "pass({X})", reject=True, note="a unique buffer of an arena moved into a helper by value: only `borrow` and `var` take one (lane 111)")
row("call_builtin_ok", "Call", OKR, "match r { Ok(b) => b, Err(e) => bytes_new(1) }", note="builtin Ok wraps, a match binder unwraps")
row("call_trait_static", "Call", "let s = PasS{k: 1}; ", "gen_pass(s, {X})", reject=True, note="a generic wrapper passes its parameter to a bound call whose impl could send it (B-658 summary)")
row("method_trait_static", "Method", "let s = PasS{k: 1}; ", "s.pas({X})", note="a trait method call with an arena argument is E0202 (A3)", reject=True)
row("method_dyn", "Method", "let d: dyn Pas = PasS{k: 1}; ", "d.pas({X})", note="a dyn method call with an arena argument is E0202 (A3)", reject=True)
row("spawn_join", "Spawn", "let h = spawn pass({X}); ", "h.join()", eff="with Spawn, Suspend", note="a spawn captures its arguments", reject=True)
row("try_question_ok", "Try", "", "match try { let x = okb({X})?; Ok(x) } { Ok(b) => b, Err(e) => bytes_new(1) }", reject=True, note="the arena buffer is moved into a helper by value (lane 111)")
row("try_question_err", "Try", "", "match try { let v = errb({X})?; Ok(bytes_new(1)) } { Ok(b) => b, Err(e) => { let Boom { b } = e; b } }",
    reject=True, common="", note="the arena buffer is moved into a helper by value (lane 111)")
row("tryblock_tail", "TryBlock", "", "match try { Ok({X}) } { Ok(b) => b, Err(e) => bytes_new(1) }", note="a try block keeps the taint of its tail")
row("if_then", "If", "let k = 1; ", "if k > 0 { {X} } else { bytes_new(1) }")
row("if_else", "If", "let k = 1; ", "if k > 0 { bytes_new(1) } else { {X} }")
row("block_tail", "Block", "", "{ {X} }")
row("block_let", "Block", "", "{ let t = {X}; t }")
row("with_tail", "With", "", "match try { with rs = Rs{n: 1} { Ok({X}) } } { Ok(b) => b, Err(e) => bytes_new(1) }",
    common="resource type Rs closes String { n: Int, on_unwind(self) { discard self.close(); } }\n",
    note="a `with` block keeps the taint of its body's value; the `try` is the Result context its close error needs (R-OWN-12, lane 156)")
row("structlit_fields", "StructLit", "let h = Hold{b: {X}, n: 1}; let Hold { b, n } = h; ", "b", reject=True, note="a struct literal that holds an arena value is rejected where it is built")
row("match_ok", "Match", OKR, "match r { Ok(b) => b, Err(e) => bytes_new(1) }")
row("match_bind", "Match", OKR, "match r { w => match w { Ok(b) => b, Err(e) => bytes_new(1) } }", note="Pat::Bind binds the whole value")
row("match_wild_arm", "Match", OKR, "match r { Ok(b) => b, _ => bytes_new(1) }", note="Pat::Wild")
row("select_arm", "Select", "", "select { default => {X} }", note="a `select` expression keeps the taint of its arm bodies")
row("is_binder", "Is", OKR, "if r is Ok(b) { b } else { bytes_new(1) }", note="Pat::Variant in an `is` test")
row("arena_nested", "Arena", "", "arena b { let t = bytes_new_in(b, 1); pass({X}) }", reject=True, note="a value of the outer arena moved into a helper by value inside an inner block (lane 111)")
row("arena_nested_same_name", "Arena", "let x0 = {X}; ", "arena a { let t = bytes_new_in(a, 1); pass(x0) }", reject=True, note="E4: an inner arena named like the outer one is another arena; the outer value moved into a helper by value is rejected (lane 111)")
# ---- statement kinds ----
row("stmt_var", "Var", "var v = {X}; ", "v")
row("stmt_setvar", "SetVar", "var v = bytes_new(1); v = {X}; ", "v", reject=True)
row("stmt_assign", "Assign", "let h = Hold{b: bytes_new(1), n: 1}; h.b = {X}; let Hold { b, n } = h; ", "b", reject=True)
row("stmt_while", "While", "var v = bytes_new(1); var i = 0; while i < 1 { var w = {ALLOC}; fillv(w); v = w; i = i + 1; } ", "v", reject=True)
row("stmt_letpair", "LetPair", "let (tx, rx) = channel(2, Block); discard send(tx, {X}); let got = recv(rx); ", "got", eff="with Suspend", reject=True)

# Kinds that cannot carry an arena value to a sink, with the reason (E1: each is a decision, not an omission).
NO_CARRY = {
    ("ExprKind", "Int"): "a literal has no operand",
    ("ExprKind", "Float"): "a literal has no operand",
    ("ExprKind", "Str"): "a literal has no operand",
    ("ExprKind", "Bool"): "a literal has no operand",
    ("ExprKind", "Binary"): "scalar result: taint_rule Own, tested by scalar_binary",
    ("ExprKind", "Neg"): "scalar result: taint_rule Own, tested by scalar_neg",
    ("ExprKind", "Not"): "scalar result: taint_rule Own, tested by scalar_not",
    ("ExprKind", "BitNot"): "scalar result: taint_rule Own, tested by scalar_bitnot",
    ("ExprKind", "Field"): "a field read of a unique value is a borrow and cannot be moved out (E0110); the holder-field read is the special field_holder",
    ("ExprKind", "NewIn"): "the holder struct is an arena value by construction; specials newin_return and newin_block",
    ("ExprKind", "Decode"): "decode[T] takes a RawInput, never a buffer of an arena, and yields a new value",
    ("ExprKind", "StaticCall"): "T::m(args) is checked as a call of the bound trait method, like the receiver form: a buffer of an arena as its argument is E0202 (special static_call_arena_reader, lane 283), so none reaches a sink through it",
    ("ExprKind", "Variant"): "a user enum cannot hold a buffer (E0109); tested by variant_scalar",
    ("Pat", "Or"): "patlower.rs turns an or-pattern into flat arms before the checks; its bodies are the arms' own (lane 153)",
    ("Pat", "Nest"): "patlower.rs turns a nested pattern into nested flat matches before the checks, whose payload binders are the rows var and match (lane 153)",
    ("Stmt", "Let"): "same as Var in expression position: row var",
    ("Stmt", "Expr"): "the value is dropped",
    ("Stmt", "Return"): "the return sink itself (sink return_stmt)",
    ("Stmt", "Discard"): "the value is dropped",
    ("Stmt", "LetFields"): "row structlit_fields",
    ("Stmt", "Break"): "carries no value (a loop has no break value)",
    ("Stmt", "Continue"): "carries no value",
    ("Pat", "Wild"): "row match_wild_arm",
    ("Pat", "Bind"): "row match_bind",
    ("Pat", "Variant"): "rows match_ok and is_binder",
    ("Pat", "Lit"): "matches a scalar; tested by pat_lit_scalar",
}

# Scalar and special rows: tainted and twin are both accepted (the explicit untaint rules of taint_rule), each with its sink.
SCALAR = [
    ("scalar_binary", "Binary", "let x = {X}; let n = bytes_len(x); ", "n + 1"),
    ("scalar_neg", "Neg", "let x = {X}; let n = bytes_len(x); ", "-n"),
    ("scalar_not", "Not", "let x = {X}; let n = bytes_len(x); ", "if !(n > 1) { 1 } else { 2 }"),
    ("scalar_bitnot", "BitNot", "let x = {X}; let n = bytes_len(x); ", "~n"),
    ("pat_lit_scalar", "Pat::Lit", "let x = {X}; let n = bytes_len(x); ", "match n { 8 => 1, _ => 2 }"),
    ("variant_scalar", "Variant", "let x = {X}; let n = bytes_len(x); ", "match Msg::Data(n) { Msg::Data(v) => v, Msg::Ping => 0 }"),
    # lane 116 (CD1): the builtin Option. `Some(n)` of a counted value is a copy; the arena case is the special option_some.
    ("option_none", "Call", "let x = {X}; let n = bytes_len(x); let o: Option[Int] = None; ", "if o is Some(v) { v } else { n }"),
    ("option_pat_some", "Pat::Variant", "let x = {X}; let n = bytes_len(x); let o = Some(n); ", "match o { Some(v) => v, None => 0 }"),
    ("option_pat_none", "Pat::Variant", "let x = {X}; let n = bytes_len(x); let o: Option[Int] = None; ", "match o { None => n, Some(v) => v }"),
]


# (row, sink) pairs left out, each with the reason. The twin (untainted) program is rejected by an unrelated defect.
SKIP = {
    # the twin holds a `var` buffer moved into a spawn or a channel and read back in the same expression: E0119 (held across a suspension)
    ("spawn_join", "dyn_store"): "E0119 in the twin",
    ("stmt_letpair", "dyn_store"): "E0119 in the twin",
}


# ---- sinks: each a program around PRE/EXPR of type unique Bytes (or Int for the scalar rows) ----
def sink_return(pre, expr, eff, taint, ty):
    return f"""fn g(): {ty} {eff} {{ arena a {{ {pre}{expr} }} }}
pub fn main() {eff} {{ let r = g(); print({use(ty, 'r')}); }}
"""


def sink_return_stmt(pre, expr, eff, taint, ty):
    return f"""fn g(): {ty} {eff} {{ arena a {{ {pre}return {expr}; }} }}
pub fn main() {eff} {{ let r = g(); print({use(ty, 'r')}); }}
"""


def sink_dyn_arg(pre, expr, eff, taint, ty):
    return f"""sealed trait Sink {{ fn put(borrow self, b: {ty}): Int; }}
struct S {{ k: Int }}
impl Sink for S {{ fn put(borrow self, b: {ty}): Int {{ {use(ty, 'b')} + self.k }} }}
pub fn main() {eff} {{
    let sd: dyn Sink = S{{k: 1}};
    let n = arena a {{ {pre}sd.put({expr}) }};
    print(n);
}}
"""


def sink_registry_arg(pre, expr, eff, taint, ty):
    return f"""fn put(b: {ty}): Int {{ {use(ty, 'b')} }}
registry R: Registry[Int, fn({ty}): Int] {{ 1 => put }};
pub fn main() {eff} {{
    let n = arena a {{ {pre}match R.call(1, {expr}) {{ Some(k) => k, None => 0 }} }};
    print(n);
}}
"""


def sink_dyn_store(pre, expr, eff, taint, ty):
    # the buffer is stored in a value that becomes a `unique dyn` outside the arena
    return f"""sealed trait Peek {{ fn peek(borrow self): Int; }}
unique type Pkt {{ b: {ty}, n: Int }}
impl Peek for Pkt {{ fn peek(borrow self): Int {{ self.n }} }}
pub fn main() {eff} {{
    let d: unique dyn Peek = arena a {{ {pre}let p = Pkt{{b: {expr}, n: 2}}; let q: unique dyn Peek = p; q }};
    print(d.peek())
}}
"""


def sink_unique_param(pre, expr, eff, taint, ty):
    return f"""unique type Box {{ b: {ty} }}
fn st(u: unique Box): Int {eff} {{ arena a {{ {pre}u.b = {expr}; }}; 0 }}
pub fn main() {eff} {{
    let bx = Box{{b: {fresh(ty)}}};
    discard st(bx);
}}
"""


def sink_channel(pre, expr, eff, taint, ty):
    e = eff if "Suspend" in eff else "with Suspend" if not eff else eff.replace("with ", "with Suspend, ")
    return f"""pub fn main() {e} {{
    let ch = channel(2, Block);
    arena a {{ {pre}discard send(ch, {expr}); }};
    print({use(ty, 'recv(ch)')});
}}
"""


def sink_spawn(pre, expr, eff, taint, ty):
    e = "with Spawn, Suspend"
    return f"""fn work(b: {ty}): Int {{ {use(ty, 'b')} }}
pub fn main() {e} {{
    let h = arena a {{ {pre}let hh = spawn work({expr}); hh }};
    print(h.join());
}}
"""


def sink_question(pre, expr, eff, taint, ty):
    # `?` out of the function: the operand's Err payload leaves the arena
    return f"""unique type Boom2 {{ b: {ty} }}
impl Error for Boom2 {{ code: "E_BOOM2", retryable: false, personal: false }}
fn errb2(b: {ty}): Result[Boom2, Int] {{ Err(Boom2{{b: b}}) }}
fn g(): Result[Boom2, Int] {eff} {{ arena a {{ {pre}let v = errb2({expr})?; Ok(v) }} }}
pub fn main() {eff} {{
    let r = g();
    match r {{
        Ok(v) => print(v),
        Err(e) => {{ let Boom2 {{ b }} = e; print({use(ty, 'b')}) }},
    }}
}}
"""


def sink_outer_var(pre, expr, eff, taint, ty):
    return f"""pub fn main() {eff} {{
    var y = {fresh(ty)};
    arena a {{ {pre}y = {expr}; }};
    print({use(ty, 'y')});
}}
"""


def sink_arena_result(pre, expr, eff, taint, ty):
    return f"""pub fn main() {eff} {{
    let y = arena a {{ {pre}{expr} }};
    print({use(ty, 'y')});
}}
"""


def use(ty, v):
    return USE.format(v) if ty == "unique Bytes" else v


def fresh(ty):
    return "bytes_new(1)" if ty == "unique Bytes" else "0"


def sink_none(pre, expr, eff, taint, ty):
    # no sink: the value is computed and used inside its arena; only a form that itself rejects an arena value fails here
    return f"""pub fn main() {eff} {{ arena a {{ {pre}let z = {expr}; print({use(ty, 'z')}); }}; }}
"""


SINKS = [
    ("none", sink_none),
    ("return", sink_return),
    ("return_stmt", sink_return_stmt),
    ("dyn_arg", sink_dyn_arg),
    ("registry_arg", sink_registry_arg),
    ("dyn_store", sink_dyn_store),
    ("unique_param", sink_unique_param),
    ("channel_send", sink_channel),
    ("spawn", sink_spawn),
    ("question_exit", sink_question),
    ("outer_var", sink_outer_var),
    ("arena_result", sink_arena_result),
]


def program(rowobj, sink_fn, tainted, ty="unique Bytes", pre=None, expr=None, eff=None):
    x = TAINT if tainted else TWIN
    decl = TAINT_PRE if tainted else TWIN_PRE
    alloc = "bytes_new_in(a, 8)" if tainted else "bytes_new(8)"
    pre = decl + (rowobj.pre if pre is None else pre).replace("{X}", x).replace("{ALLOC}", alloc)
    expr = (rowobj.expr if expr is None else expr).replace("{X}", x).replace("{ALLOC}", alloc)
    eff = rowobj.eff if eff is None else eff
    extra = rowobj.common
    # A scalar row takes no arena input at the sink; its tainted operand is only measured.
    body = sink_fn(pre, expr, eff, tainted, ty)
    # `{{` and `}}` of the f-strings are already single braces here
    return extra, body


# Special rows: whole programs, (id, kind, bad program, twin program, code, rule). Their kinds hold no `unique Bytes` carrier.
SPECIALS = [
    ("newin_return", "NewIn",
     "struct Tree { x: Int }\nfn g(): Tree { arena a { Tree.new_in(a, x: 1) } }\npub fn main() { let t = g(); print(t.x); }\n",
     "struct Tree { x: Int }\nfn g(): Int { arena a { Tree.new_in(a, x: 1).x } }\npub fn main() { print(g()); }\n",
     "E0202", "reject"),
    ("newin_block", "NewIn",
     "struct Tree { x: Int }\npub fn main() { let t = arena a { Tree.new_in(a, x: 1) }; print(t.x); }\n",
     "struct Tree { x: Int }\npub fn main() { let t = arena a { Tree.new_in(a, x: 1).x }; print(t); }\n",
     "E0202", "reject"),
    # lane 035e (F1): a `borrow` parameter is no exception; the sinks reject an arena value whatever the parameter mode.
    ("dyn_borrow_arg", "Call",
     "sealed trait Sum { fn sum(borrow self, b: borrow Bytes): Int; }\nstruct S1 { k: Int }\nimpl Sum for S1 { fn sum(borrow self, b: borrow Bytes): Int { widen(bytes_get(b, 0)) + self.k } }\npub fn main() { let d: dyn Sum = S1{k: 1}; let n = arena a { let x = bytes_new_in(a, 8); d.sum(x) }; print(n); }\n",
     "sealed trait Sum { fn sum(borrow self, b: borrow Bytes): Int; }\nstruct S1 { k: Int }\nimpl Sum for S1 { fn sum(borrow self, b: borrow Bytes): Int { widen(bytes_get(b, 0)) + self.k } }\npub fn main() { let d: dyn Sum = S1{k: 1}; let n = arena a { let x = bytes_new(8); d.sum(x) }; print(n); }\n",
     "E0202", "reject"),
    ("trait_borrow_receiver", "Call",
     "trait Peek { fn peek(borrow self): Int; }\nunique type Pk { b: Bytes, n: Int }\nimpl Peek for Pk { fn peek(borrow self): Int { self.n + 1 } }\npub fn main() { let n = arena a { let p = Pk.new_in(a, b: bytes_new_in(a, 8), n: 1); p.peek() }; print(n); }\n",
     "trait Peek { fn peek(borrow self): Int; }\nunique type Pk { b: Bytes, n: Int }\nimpl Peek for Pk { fn peek(borrow self): Int { self.n + 1 } }\npub fn main() { let n = arena a { let p = Pk{b: bytes_new(8), n: 1}; p.peek() }; print(n); }\n",
     "E0202", "reject"),
    ("registry_borrow_arg", "Call",
     "fn put(b: borrow Bytes): Int { widen(bytes_get(b, 0)) }\nregistry R: Registry[Int, fn(borrow Bytes): Int] { 1 => put };\npub fn main() { let n = arena a { let x = bytes_new_in(a, 8); match R.call(1, x) { Some(k) => k, None => 0 } }; print(n); }\n",
     "fn put(b: borrow Bytes): Int { widen(bytes_get(b, 0)) }\nregistry R: Registry[Int, fn(borrow Bytes): Int] { 1 => put };\npub fn main() { let n = arena a { let x = bytes_new(8); match R.call(1, x) { Some(k) => k, None => 0 } }; print(n); }\n",
     "E0202", "reject"),
    # lane 283: `T::m(args)` in a generic function is checked as a call of the bound trait method, whose impl could send the argument
    # anywhere; a buffer of an arena borrowed into the wrapper that makes the static call is E0202 at the call of the wrapper (the B-658
    # summary), whatever the parameter mode. The twin borrows a buffer made outside.
    ("static_call_arena_reader", "StaticCall",
     "trait Rd { fn rd(r: borrow Bytes, at: Int): Self; }\nimpl Rd for Int { fn rd(r: borrow Bytes, at: Int): Self { widen(bytes_get(r, at)) } }\nfn get[T: Rd](r: borrow Bytes, at: Int): T { T::rd(r, at) }\npub fn main() { let n = arena a { let x = bytes_new_in(a, 8); let v: Int = get(x, 0); v }; print(n); }\n",
     "trait Rd { fn rd(r: borrow Bytes, at: Int): Self; }\nimpl Rd for Int { fn rd(r: borrow Bytes, at: Int): Self { widen(bytes_get(r, at)) } }\nfn get[T: Rd](r: borrow Bytes, at: Int): T { T::rd(r, at) }\npub fn main() { let n = arena a { let x = bytes_new(8); let v: Int = get(x, 0); v }; print(n); }\n",
     "E0202", "reject"),
    # lane 116 (O4): `Some(x)` where the type of `x` can hold arena memory is rejected until lane 112 types it; the twin is a counted copy.
    ("option_some", "Call",
     "pub fn main() { let n = arena a { let x = bytes_new_in(a, 8); match Some(x) { Some(b) => bytes_len(b), None => 0 } }; print(n); }\n",
     "pub fn main() { let n = arena a { let x = bytes_new(8); let k = bytes_len(x); match Some(k) { Some(b) => b, None => 0 } }; print(n); }\n",
     "E0202", "reject"),
    # lane 117 (CD2, V4): a field write through a `var` root is a sink of the forward tag; removed after lane 112 types it.
    ("var_root_field_store", "Assign",
     "struct Leaf { x: Int }\nstruct Node { next: Leaf, k: Int }\npub fn main() { arena a { arena b { var n = Node.new_in(a, next: Leaf.new_in(a, x: 1), k: 1); n.next = Leaf.new_in(b, x: 2); print(n.k); }; }; }\n",
     "struct Leaf { x: Int }\nstruct Node { next: Leaf, k: Int }\npub fn main() { arena a { arena b { var n = Node.new_in(b, next: Leaf.new_in(b, x: 1), k: 1); n.next = Leaf.new_in(b, x: 2); print(n.k); }; }; }\n",
     "E0202", "reject"),
    ("field_holder", "Field",
     "struct Tree { x: Int }\nstruct Node { v: Int, next: Tree@ }\nfn g(): Tree { arena a { let n = Node.new_in(a, v: 1, next: Tree.new_in(a, x: 2)); n.next } }\npub fn main() { let t = g(); print(t.x); }\n",
     "struct Tree { x: Int }\nstruct Node { v: Int, next: Tree@ }\nfn g(): Int { arena a { let n = Node.new_in(a, v: 1, next: Tree.new_in(a, x: 2)); n.next.x } }\npub fn main() { print(g()); }\n",
     "E0202", "propagate"),
]


# Lane 130-series Vec stage A (Vec[T]): a Vec element is plain (pointer-free), so no arena value reaches a Vec sink. The tainted
# program names a Bytes element, which is E0111 at the type; the twin holds a plain Int computed from the arena value. The twin
# is `ok`: the front end and the C backend (lane 121) accept it.
VEC_SPECIALS = [
    ("vec_literal", "VecLit",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new_in(a, 8);\n        var v = [x];\n        vec_len(v)\n    };\n    print(n);\n}\n",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new(8);\n        var v = [bytes_len(x)];\n        vec_len(v)\n    };\n    print(n);\n}\n",
     "E0111", "reject"),
    ("vec_index_read", "Index",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new_in(a, 8);\n        let v: Vec[Bytes] = [x];\n        bytes_len(v[0])\n    };\n    print(n);\n}\n",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new(8);\n        let v: Vec[Int] = [bytes_len(x)];\n        v[0]\n    };\n    print(n);\n}\n",
     "E0111", "reject"),
    ("vec_index_write", "IndexAssign",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new_in(a, 8);\n        var v: Vec[Bytes] = [];\n        v[0] = x;\n        0\n    };\n    print(n);\n}\n",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new(8);\n        var v: Vec[Int] = [0];\n        v[0] = bytes_len(x);\n        v[0]\n    };\n    print(n);\n}\n",
     "E0111", "reject"),
    ("vec_push", "Call",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new_in(a, 8);\n        var v: Vec[Bytes] = [];\n        vec_push(v, x);\n        vec_len(v)\n    };\n    print(n);\n}\n",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new(8);\n        var v: Vec[Int] = [];\n        vec_push(v, bytes_len(x));\n        vec_len(v)\n    };\n    print(n);\n}\n",
     "E0111", "reject"),
    ("vec_pop", "Call",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new_in(a, 8);\n        var v: Vec[Bytes] = [x];\n        match vec_pop(v) {\n            Some(b) => bytes_len(b),\n            None => 0,\n        }\n    };\n    print(n);\n}\n",
     "pub fn main() {\n    let n = arena a {\n        let x = bytes_new(8);\n        var v: Vec[Int] = [bytes_len(x)];\n        match vec_pop(v) {\n            Some(k) => k,\n            None => 0,\n        }\n    };\n    print(n);\n}\n",
     "E0111", "reject"),
]
SPECIALS.extend(VEC_SPECIALS)

DOC = os.path.join(ROOT, "docs", "generated", "ARENA_FORMS.md")

NOT_IN_LANGUAGE = [
    "closures and captures (no closure syntax; a function value is only a registry entry)",
    "tuples and lists other than `Vec` (parse errors: x01 to x06 of the third review; `[...]` is a Vec literal since lane 121)",
    "`defer` and `on_unwind` as statements (`on_unwind` is a resource method, not a statement)",
    "break values and default methods (a loop has no value; the parser has none)",
    "casts as syntax (conversions are builtin calls: `widen`, `narrow`, `own`, `convert` through `?`)",
]


def render_doc(matrix, n):
    out = ["# ARENA_FORMS (generated by tools/gen_arena_forms.py; do not edit)", "", "Status: current", "Area: core map",
           "Generated by: tools/gen_arena_forms.py", "",
           "The arena-provenance forms matrix (lane 035d, DECISIONS 105.5). One row per kind of `ExprKind`, `Stmt` and `Pat` in",
           "`prototype/src/parser.rs`. **propagate**: the arena of the operand reaches the value, so every sink after it rejects;",
           "**reject**: the form itself rejects an arena operand; **untaint (scalar)**: the value cannot hold a pointer, so the",
           "tainted operand is accepted at every sink; **no carrier**: the kind cannot carry a value to a sink, with the reason.",
           "", f"Corpus: {n} programs in `prototype/tests/arena_forms/` (tainted: rejected with the code in the tainted-input column; twin: accepted),",
           "run by `cargo test --test arena_forms`. Sinks: none, return, `return` statement, dyn argument, registry argument, dyn store,",
           "`unique` parameter field, channel send, spawn, `?` exit, outer `var`, arena block value.", "",
           "| AST enum | kind | row | rule | tainted input | note |", "|---|---|---|---|---|---|"]
    for e, k, r, rule, exp, note in sorted(matrix):
        out.append(f"| {e} | {k} | {r} | {rule} | {exp} | {note} |")
    out += ["", "Forms the language does not have (so no row; adding one starts with its row):", ""]
    out += [f"- {x}" for x in NOT_IN_LANGUAGE]
    return "\n".join(out) + "\n"


def uses_enum(rowobj):
    return "Msg::" in rowobj.expr


def build():
    kinds = ast_kinds()
    covered = set()
    for r in R:
        covered.add(("ExprKind" if r.kind not in STMT_KINDS else "Stmt", r.kind))
    for sid, k, *_ in VEC_SPECIALS:
        covered.add(("Stmt" if k == "IndexAssign" else "ExprKind", k))
    for _, k, *_ in SCALAR:
        covered.add(("Pat", "Lit") if k.startswith("Pat::") else ("ExprKind", k))
    for k in NO_CARRY:
        covered.add(k)
    # Row kinds named "Var", "Match", "If", ... are expression kinds, except the statement-only names below.
    missing = []
    for enum, names in kinds.items():
        for n in names:
            if (enum, n) not in covered and not (enum == "Stmt" and (("ExprKind", n) in covered and n not in ("Var",)) and False):
                missing.append((enum, n))
    return kinds, missing


STMT_KINDS = {"SetVar", "Assign", "While", "LetPair"}


def main():
    check = "--check" in sys.argv
    kinds, missing = build()
    # `Var` is both an ExprKind and a Stmt kind; `stmt_var` covers the statement.
    covered_stmt_var = any(r.rid == "stmt_var" for r in R)
    missing = [m for m in missing if not (m == ("Stmt", "Var") and covered_stmt_var)]
    if missing:
        print("forms matrix incomplete; add a row or a NO_CARRY entry for:", missing, file=sys.stderr)
        return 1
    files = {}
    matrix = []
    for r in R:
        enum = "Stmt" if r.kind in STMT_KINDS or r.rid == "stmt_var" else "ExprKind"
        matrix.append((enum, r.kind, r.rid, "reject" if r.reject else "propagate", r.bad, r.note))
        for sname, sfn in SINKS:
            for tainted in (True, False):
                extra, body = program(r, sfn, tainted)
                expect = r.bad if tainted and (sname != "none" or r.reject) else "ok"
                if (r.rid, sname) in SKIP:
                    continue
                head = f"// forms-matrix row={r.rid} sink={sname} input={'tainted' if tainted else 'twin'} expect={expect}\n"
                name = f"{r.rid}__{sname}__{'bad' if tainted else 'ok'}.cm"
                files[name] = head + COMMON + extra + body
    for rid, kind, pre, expr in SCALAR:
        enum = "Pat" if kind.startswith("Pat::") else "ExprKind"
        k = kind.split("::")[-1]
        matrix.append((enum, k, rid, "untaint (scalar)", "ok", "the tainted operand is consumed into a scalar"))
        ro = Row(rid, k, pre, expr)
        for sname, sfn in SINKS:
            for tainted in (True, False):
                extra, body = program(ro, sfn, tainted, ty="Int")
                head = f"// forms-matrix row={rid} sink={sname} input={'tainted' if tainted else 'twin'} expect=ok\n"
                name = f"{rid}__{sname}__{'bad' if tainted else 'ok'}.cm"
                msg = "enum Msg { Data(Int), Ping }\n" if "Msg::" in expr else ""
                files[name] = head + COMMON + msg + extra + body
    for sid, kind, bad, twin, code, rule in SPECIALS:
        enum = "Stmt" if kind in ("Assign", "IndexAssign") else "ExprKind"
        matrix.append((enum, kind, sid, rule, code, "special whole program"))
        twin_expect = "ok"
        files[f"{sid}__special__bad.cm"] = f"// forms-matrix row={sid} sink=special input=tainted expect={code}\n" + bad
        files[f"{sid}__special__ok.cm"] = f"// forms-matrix row={sid} sink=special input=twin expect={twin_expect}\n" + twin
    for (enum, k), why in sorted(NO_CARRY.items()):
        matrix.append((enum, k, "-", "no carrier", "-", why))
    tsv = "enum\tkind\trow\trule\texpect\tnote\n" + "\n".join("\t".join(m) for m in sorted(matrix)) + "\n"
    files["MATRIX.tsv"] = tsv
    doc = render_doc(matrix, len([f for f in files if f.endswith(".cm")]))
    if check:
        if not os.path.exists(DOC) or open(DOC).read() != doc:
            print("docs/generated/ARENA_FORMS.md is stale", file=sys.stderr)
            return 1
        bad = [n for n, t in files.items() if not os.path.exists(os.path.join(OUT, n)) or open(os.path.join(OUT, n)).read() != t]
        extra = [n for n in os.listdir(OUT) if n not in files] if os.path.isdir(OUT) else []
        if bad or extra:
            print("arena_forms corpus is stale:", bad[:5], extra[:5], file=sys.stderr)
            return 1
        return 0
    os.makedirs(OUT, exist_ok=True)
    with open(DOC, "w") as f:
        f.write(doc)
    for n in os.listdir(OUT):
        if n not in files:
            os.remove(os.path.join(OUT, n))
    for n, t in files.items():
        with open(os.path.join(OUT, n), "w") as f:
            f.write(t)
    print(f"wrote {len(files)} files to {OUT}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
