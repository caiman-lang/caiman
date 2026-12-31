# Caiman v1 surface syntax (proposal for the syntax round, DECISIONS.md 30.2)

Status: unclear
Area: spec
Covers: GRAMMAR.ebnf, prototype/src/parser.rs, prototype/src/lexer.rs

**Status:** designer's proposal for architect review, 2026-10-11. Nothing is built or run. `GRAMMAR.ebnf` is the formal spec; this file gives the rationale. DECISIONS.md wins any conflict. Facts I could not check are marked (unverified).
**Fixed inputs, not reopened:** braces (PRD D1), semicolons required, module = file, package = directory with `caiman.toml`, `import pkg.module`, `///` docs, a foreign function with `Foreign[Lib]` (`extern fn` became `@foreign fn`, 116.183), formatter from the AST with trivia, recursive descent plus Pratt (41.6, COMPILER_ARCH 5).

## 1. Principles

1. Keep what the broker, the kernels and the calculus already write; change a spelling only when a finding or an ambiguity forces it.
2. No angle brackets and no indexing operator, so `[` after a name is always type arguments.
3. Case is syntax: types, traits, variants, effects start upper case; values, functions, modules, fields lower case.
4. Every guarantee-relevant act (effects, `unsafe`, `unbudgeted`, `discard`) is a written word.
5. Smaller than Rust: no closures, macros or `if let` in v1. (Superseded by DECISIONS 71.1 (closures are in v1, phase P6b); kept as written on 2026-10-11.)

## 2. Decisions

**S1 Return type: `fn f(x: Int): Int`.** All existing code, the calculus and `fn(A): B` types already use `:`. Rejected: `->` (a token and a full migration; the parser gains nothing).

**S2 Generics: `Vec[T]`, `f[T](x)`, `fn max[T: Ord](a: T, b: T): T`.** `Result[E, T]` and `Channel[T]` exist; `ident [` is type application only when its matching `]` is followed by `(` (a lookahead over the brackets; lane 459, B-1044, DECISIONS 117.459), and every other `ident [` is the index `v[i]` (Vec stage A), so a call names its type arguments, `build[Rec](3)`, checked against the function's type parameters and bounds. Rejected: `<T>` (`a < b > (c)` needs a turbofish, and `>>` splits).

**S3 Effects: after the return type, before the body: `fn f(): T with Net, Suspend { }`.** The existing form; the same clause ends a function type. Rejected: effects in the generic list or a `!Net` suffix (mixes capabilities with types).

**S4 Function types: `fn(A): B with E`.** An effect variable is an ordinary generic parameter used in `with`: `fn map[A, B, E](xs: List[A], f: fn(A): B with E): List[B] with E`. The `with` binds to the nearest `fn`; parenthesise otherwise. Rejected: `effect E` declarations (a second parameter namespace).

**S5 Traits and impls.**
```
trait Convert[A, B] { fn convert(self): B; }
impl Convert[IoError, BErr] for IoError { fn convert(self): BErr { BErr::Bad } }
impl[T: Ord] Show for List[T] { }
unsafe impl Send for Buf reason "single owner, raw pointer";
impl Error for BErr { const code: Str = "E_BROKER"; const retryable: Bool = false; const personal: Bool = false; }
```
`self` is `own` unless written `unique self` or `borrow self` (14.1). Inherent `impl Type { }` is allowed (question 4). The prototype's key-value `impl Error` body is a second grammar inside `impl`; rejected: keeping it.

**Parameter `var T` (R-VAR-3).** `fn fill(out: var Bytes)` is a call-scoped mutable borrow of a Bytes buffer; the call names a bare `var` binding or `var` parameter. It is written only in a parameter list (GRAMMAR.ebnf `Param`). Rejected: `var` as a type constructor (a var is a binding, not a type), and a new keyword for the mutable borrow.

**S6 Declarations.** `struct P { x: Int }`; `unique struct Req { ... }`; `resource struct Tx closes DbError { conn: unique Conn, on_unwind(self) deadline 1s { ... } }`; `enum BErr { Bad, Fetch(Int, Int) }`; `wire struct` (S26); `type Alias = T;`. The prototype mixes `struct`, `unique type`, `resource type`; the calculus writes `type P = { }`. Modifiers now precede `struct`/`enum` and `type` means alias only (33.1 makes `Int` an alias). Rejected: `unique type X { }` (two keywords for one concept).

**S7 Match and patterns.**
```
match r { Ok(Msg::Stop) | Err(_) => break, Ok(m) => run(m), }
let Reply { err, base, .. } = r;
```
Patterns: `_`, lowercase binding, literals (`-1`, `"fsync"`, `b'x'`), variant `E::V(p, ..)` with prelude `Ok/Err/Some/None`, struct `T { a, b: p, .. }`, tuple, or-pattern `p | q`. Arms are `pat => expr`, comma optional after a block. No guards or ranges in v1 (write `if` in the arm). Rejected: guards (they complicate exhaustiveness, E1407/E1408, for little).

**S8 Loops.** `while c { }`, `loop { }`, `for i in a..b { }` (half-open, bounds evaluated once, `_` allowed), `break;`, `continue;`. `a..b` is legal only in a `for` header. No labels, no `break value`, no `for x in c` (33.7). Rejected: labelled breaks (no corpus program needs them).

**S9 `return`, `break`, `continue` are expressions of type `Never`.** `Err(_) => return,` works; `exit` gets `Never` (broker F11). This removes `=> { break; }` and `exit(2); 0` (26.5). Rejected: keeping statements.

**S10 Scope-bound cleanup: `defer { ... }`.**
```
let f = file_open_read(path)?;
defer { discard f.close(); }
let n = file_size(f)?;               // f is only borrowed from here on
```
The block runs when the scope ends by fall-through, `return`, `?`, `break` or cancellation, last in first out. Once a `defer` names `f`, the rest of the scope may only borrow it (a move or `close` is E0102). The block cannot `return`, `?` or `break`, and suspends only inside `shield(deadline: d) { }`. The author handles the close result (`discard` or log), so close errors stay visible (46.2); code that must observe it closes explicitly instead. Fixes broker F13 and kernel finding 5. Cost: one checker rule (about 60 words; the calculus is at 8,995 of 9,000). Rejected: implicit close on drop (hides close failures) and `using f = open() { }` (one nesting level per resource).

**S11 Arena, budget, `unbudgeted`.**
```
arena a budget N * 8 + 1MiB { ... }
arena a unbudgeted reason "streams until the peer closes" { ... }
fn serve(c: Conn): Int with Net, Suspend unbudgeted reason "bounded by one peer" { ... }
```
The budget is any expression, read in header context so `{` ends it (drops the parenthesis rule of 50.2). v1 checks it is constant (E0206); a run-time `budget n` later changes only the checker (67.4). `unbudgeted` needs a reason, like `unsafe`. Bare `arena a { }` stays legal as a lint (question 11). `a: arena`, `Tree@a` and `Node.new_in(a, x: 1)` are unchanged. Rejected: a `@budget(...)` attribute on the function (the cap would not be visible at the block it limits).

**S12 Closures: not in v1.** (Superseded by DECISIONS 71.1 (closures are in v1, phase P6b); kept as written on 2026-10-11.) Named functions are values (`retry(put)`, `s.race([a, b])`); `spawn f(x)` passes captures as explicit arguments, so moves are visible. The block forms (`arena`, `scope`, `blocking`, `shield`, `timeout`, `try`, `defer`) are keywords with a block, not closures. Smallest iteration story: `for i in a..b` plus `vec_len`/`vec_at`/`key_at`; at S3 add `for x in c` over any type implementing a `Seq` trait (`len`, `at`), desugared to the index loop. The calculus has no capture rule. Rejected: `|x| e` lambdas now.

**S13 Integer literals.** `1234`, `1_000_000`, `0xFF`, `0b1010_0001`, up to 2^64-1 (the range check is the context type's, E0505). No type suffixes: type comes from context or `let x: UInt8 = 255;` (14.13). Two suffix families: durations `5ms 2s 1min` (the calculus writes them) and sizes `64KiB 256MiB` (the broker writes 67108864); a size is a plain `Int`. Rejected: `255u8` (a second name for every width).

**S14 Byte literals.** `b"events"` is a fresh `Bytes` (ASCII; `\n \r \t \0 \\ \" \xHH`); `b'A'` is a `UInt8`. Rejected: only `bytes_from_str("...")` (the allocation hides in a call).

**S15 Strings.** `"..."` is `Str`; escapes `\n \r \t \0 \\ \" \' \xHH` (at most 0x7F) and `\u{...}`; an unknown escape is a lexical error with its position; newlines are allowed inside. The lexer implements all of these escapes (lane 425): `\0` is one NUL byte and never starts an octal escape, `\xHH` takes two hex digits of either case and refuses a value above 0x7F because a `Str` stays valid UTF-8, and `\u{...}` takes one to six hex digits that form a Unicode scalar value (at most 10FFFF, not D800 to DFFF) and writes it in UTF-8. It does not implement the byte string literals `b"..."` and `b'x'`, which are a different token. No raw strings or interpolation in v1 (text building is `StrBuf`, 33 S1).

**S16 Comments.** `//` line, `///` doc (next item, field, variant or trait member), `//!` module doc; `////` is plain. No block comments. Rejected: nested `/* */`.

**S17 Attributes.** `@name` or `@name(arg, key: value)` before an item or field, checked against `attribute` declarations (R-META-1, E0707): `@repr(c)`, `@format(fixed, be)`, `@schema(2)`, `@rename("id")`, `@link("z")`. `derive` is an item: `derive Eq, Hash for Order;`, `derive Convert[Wire] for Domain;`. Rejected: `@derive(...)` (it cannot name a trait argument and a separate target). `@` is also the region mark (`Tree@a`); position separates them.

**S18 Visibility.** Private by default; `pub`; a manifest `opaque` or `aggregates` list makes a type a name only outside its package (R-VIS-6, lane 539); `pub import a.b.{X};` re-exports. Fields have no own `pub`. Rejected: module-level privacy (13.3).

**S19 Imports.** `import broker.wire;` binds `wire`; `import broker.wire as w;`; `import std.sync.{channel, Sender};`. Names qualify with `.`: `wire.Header`. The first segment is the package name (unverified: how nested directories map; question 12). Rejected: `use a::b` paths (COMPILER_ARCH 5 chose `import`).

**S20 Bounds.** `[T: Ord + Hash]`; no `where` in v1. Rejected: `where` (a second place for the same fact).

**S21 Conversion: ordinary generic functions.** `convert[Int](x)` (cannot fail), `try_convert[UInt16](raw)?` (`Result[ConvertError, T]`), `parse_int(s)?`; `get_be[UInt32](b, p)` and `decode[T](raw)` have the same shape. No cast operator. Rejected: `x as UInt8` (silent truncation; cannot express the fallible case).

**S22 Errors.** Unchanged: postfix `e?`, `try { ... }` (its `?` leaves the block, 14.14), `discard e;`. No `catch`, `if let` or `let ... else`. `Result[E, T]` keeps the error first (question 2).

**S23 Operators (67.1).** Low to high: `||`, `&&`, comparisons (one level, non-associative), `|`, `^`, `&`, `<< >>`, `+ -`, `* / %`, unary `- ! ~`, postfix `? . ()`. Assignment and `+= -= *= /= %= &= |= ^= <<= >>=` are statements. Bit operators bind tighter than comparisons, as in Rust, so `(x >> k) & 1 == 1` means what it says. The prototype follows this order from round 70 (DECISIONS.md 70.5; docs/spec/CORE_CALCULUS.md R-OPS-5). `-` before a literal is folded, so `-128: Int8` is valid. Rejected: C order.

**S24 Fields, methods, paths.** `x.f`, `x.m(a)`, `x.m[T](a)`, `Type.assoc(a)`, `Enum::Variant`, `mod.name`. The parser builds one Field/MethodCall chain; the resolver decides whether a prefix is a module. `x.m(a)` finds `m` through traits and inherent impls only. Rejected: `Enum.Variant` (clashes with field access).

**S25 Constants: `const N: Int = 10_000_000;`; `static` retires.** One keyword for compile-time values, trait associated consts and array lengths. `static` and `mut` stay reserved so E0407 and "use `const`" are reported, not a parse error. Rejected: keeping both.

**S26 Wire types.**
```
@format(fixed, be) @schema(2)
wire struct BatchHead { base: Int64, length: Int32, epoch: Int32, magic: UInt8, crc: UInt32, attrs: Int16 }
```
Field attributes (`@le`), `[UInt8; 16]` arrays and `decode_at[BatchHead](b, p)` complete DATA_MODEL section 4. Rejected: a second `repr` mode (conflates memory layout with a format).

**S27 `@foreign` functions (DECISIONS 116.183; docs/design/FFI_DESIGN.md; built in lane 221, stage F1).**
```
# caiman.toml of the package
[foreign.Zlib]
link = "z"                 # -lz after the generated C file; a list, link = ["ssl", "crypto"], gives -lssl -lcrypto in that order
header = "zlib.h"          # required: included, so cc checks the generated prototype
```
```
@foreign(lib: Zlib, reason: "reads buf for its length only; keeps nothing")
pub fn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];
```
`@foreign` on an ordinary `fn` with `;` in place of the body declares a C function of the library that the package manifest names in `[foreign.X]` (`link`: one library name or a list of names, one `-l` each in written order; `header`; optional `c_sources` compiled in the same `cc` command); `symbol: "..."` names the C symbol when it differs from the function name. A Caiman body in place of `;` is the stand-in the interpreter runs; without one the interpreter stops with "foreign function `f` has no stand-in body; run it with --run-c". Only `Int`, `Int8`..`UInt64`, `Float`, `Bool`, a `Unit` result, `borrow Str` and `borrow`/`var Bytes` cross (a buffer as a pointer and a `size_t` length); anything else is E1505, an arena E0203. `reason:` is required (E0707); the declaration and its callers carry `Foreign[X]` (E0301); only a package whose manifest declares `[foreign.X]` may write `lib: X` (E1502). There is no `unsafe` word, no unsafe block, no raw pointer and no `extern "C" { }` block; the `unsafe blocking extern fn ... reason` form of DECISIONS 41.6 is superseded (116.183).

**S28 Statements.** Semicolons end every statement except block-like ones (`if`, `match`, loops, `try` and the block forms, bare blocks), which end at `}` and are not continued by `.` or `?`. A block's last expression without `;` is its value. Trailing commas are allowed everywhere. Struct literals `Head { a, b: 2 }` (shorthand allowed) need an upper-case head outside header contexts; a lower-case head before `{` reports "missing `;`". Rejected: the prototype's `ident :` lookahead (forbids shorthand and `T {}`).

**S29 Concurrency forms.** `spawn f(x);`, `spawn(in: s, on: shard) f(x);`, `scope s { }`, `blocking(deadline: d) { }`, `shield(deadline: d) { }`, `timeout(d) { }`, `channel[T](capacity: 64, on_full: Block)`. Named arguments are `name: expr`, after positional ones. Rejected: `s.spawn { work() }` (a closure in disguise).

## 3. Three programs

**A. Produce handler** (broker `produce_body`, 38 lines against 73).
```
/// Produce v3. acks = 0 gets no response.
fn produce_body(body: borrow Bytes, corr: Int, ch: Channel[Req], rep: Channel[Reply])
    : Result[BErr, Bytes] with Suspend {
    let n = bytes_len(body);
    if n < 10 { return Err(BErr::Bad); }
    let tl = bytes_get_be(body, 0, 2);
    var p = if tl != 0xFFFF { 2 + tl } else { 2 };
    if p + 10 > n { return Err(BErr::Bad); }
    let acks = bytes_get_be(body, p, 2);
    let nt = bytes_get_be(body, p + 6, 4);
    p += 10;
    var resp = be(nt, 4);
    for _ in 0..nt {
        if p + 6 > n { return Err(BErr::Bad); }
        let nl = bytes_get_be(body, p, 2);
        if p + 6 + nl > n { return Err(BErr::Bad); }
        let name = sub(body, p + 2, nl);
        let np = bytes_get_be(body, p + 2 + nl, 4);
        p += 6 + nl;
        var parts = bytes_new(0);
        for _ in 0..np {
            if p + 8 > n { return Err(BErr::Bad); }
            let index = bytes_get_be(body, p, 4);
            var rl = bytes_get_be(body, p + 4, 4);
            if rl > 0x7FFF_FFFF { rl = 0; }
            if p + 8 + rl > n { return Err(BErr::Bad); }
            let recs = sub(body, p + 8, rl);
            p += 8 + rl;
            var err = 3;
            var base = -1;
            if index == 0 && is_events(name, 0, nl) {
                let Reply { err: e, base: b, .. } = call(ch, rep, 1, 0, 0, recs);
                err = e;
                base = b;
            }
            parts = cat(parts, cat(cat(be(index, 4), be(err, 2)), cat(be(base, 8), be(-1, 8))));
        }
        resp = cat(resp, cat(cat(be(nl, 2), name), cat(be(np, 4), parts)));
    }
    if acks == 0 { return Ok(bytes_new(0)); }
    Ok(frame(corr, cat(resp, be(0, 4))))
}
```

**B. K1 loop over a Bytes column** (90 lines to 24; `int_str` from 67.1 replaces the hand-written formatter).
```
const N: Int = 10_000_000;
const MIN: Int = 1_000_000;

fn value_at(i: Int): Int { (i * 40503 + 7) % 2_000_000 }

pub fn main() {
    arena a budget N * 8 + (N + 7) / 8 + 4KiB {
        var col = bytes_new_in(a, N * 8);
        var bm = bytes_new_in(a, (N + 7) / 8);
        for row in 0..N {
            let v = value_at(row);
            bytes_put_be(col, row * 8, 8, v);
            if v & 1 == 1 {
                let j = row / 8;
                bytes_put_be(bm, j, 1, widen(bytes_get(bm, j)) | (1 << (row % 8)));
            }
        }
        var sum = 0;
        var count = 0;
        for row in 0..N {
            let valid = (widen(bytes_get(bm, row / 8)) >> (row % 8)) & 1 == 1;
            let v = bytes_get_be(col, row * 8, 8);
            if valid && v > MIN { sum += v; count += 1; }
        }
        raw_line(bytes_from_str(int_str(sum)));
    }
}
```

**C. Replicated-log actors** (calculus channel API `Sender`/`Receiver`; the prototype has `Channel[T]`. A closed channel is `Err`, so dropping the senders stops the actors.)
```
import std.sync.{channel, Sender, Receiver};

struct Entry { index: Int, body: Str }            // counted: a send shares it, no copy
struct Ack { node: Int, index: Int }
struct Msg { entry: Entry, ack: Sender[Ack] }
struct Cmd { body: Str, reply: Sender[Int] }

fn follower(id: Int, inbox: Receiver[Msg]) with Suspend {
    var log: Vec[Entry] = Vec.new();
    loop {
        match inbox.recv() {
            Ok(Msg { entry, ack }) => {
                let index = entry.index;
                vec_push(log, entry);
                discard ack.send(Ack { node: id, index });
            }
            Err(_) => break,
        }
    }
}

fn leader(cmds: Receiver[Cmd], f1: Sender[Msg], f2: Sender[Msg]) with Suspend {
    let (ack_tx, ack_rx) = channel[Ack](capacity: 4, on_full: Block);
    var next = 0;
    loop {
        match cmds.recv() {
            Ok(Cmd { body, reply }) => {
                let e = Entry { index: next, body };
                next += 1;
                discard f1.send(Msg { entry: e, ack: ack_tx.clone() });
                discard f2.send(Msg { entry: e, ack: ack_tx.clone() });
                var acked = false;               // one follower ack is a majority of three
                while !acked {
                    match ack_rx.recv() {
                        Ok(a) => if a.index == e.index { acked = true; },
                        Err(_) => return,
                    }
                }
                discard reply.send(e.index);
            }
            Err(_) => break,
        }
    }
}

pub fn main() with Spawn, Suspend {
    scope s {
        let (cmd_tx, cmd_rx) = channel[Cmd](capacity: 16, on_full: Block);
        let (f1_tx, f1_rx) = channel[Msg](capacity: 16, on_full: Block);
        let (f2_tx, f2_rx) = channel[Msg](capacity: 16, on_full: Block);
        spawn follower(1, f1_rx);
        spawn follower(2, f2_rx);
        spawn leader(cmd_rx, f1_tx, f2_tx);
        let (rep_tx, rep_rx) = channel[Int](capacity: 1, on_full: Block);
        for _ in 0..3 {
            discard cmd_tx.send(Cmd { body: "entry", reply: rep_tx.clone() });
            match rep_rx.recv() { Ok(ix) => print("committed", ix), Err(_) => return }
        }
    }
}
```

## 4. Migration: prototype form to v1

| Prototype | v1 | Notes |
|---|---|---|
| `unique type X { }`, `resource type X closes E { }` | `unique struct X { }`, `resource struct X closes E { }` | mechanical |
| `static N: Int = 5;` | `const N: Int = 5;` | `static mut` still reports E0407 |
| `impl Error for X { code: "E", retryable: false, personal: false }` | three `const` items | |
| `on_unwind(self) deadline 100 { }` | `deadline 1s` | old integer is logical steps; mapping unverified |
| `while true { }` | `loop { }` | |
| `=> { break; }`, `=> { exit(2); }` | `=> break,`, `=> exit(2),` | needs `Never` |
| nested `if`, `ge(a, b)` | `a && b`, `a >= b` | operators exist since 67.1 |
| `arena a budget (32 * 2) { }` | `arena a budget 32 * 2 { }` | parentheses optional |
| `widen(x)` | `convert[Int](x)` | after 33 S1 |
| `bytes_from_str("events")` | `b"events"` | |
| `channel(64, Block)` | `channel[T](capacity: 64, on_full: Block)` | API change, not syntax |

`new_in` and `decode[T]` keep their text but become ordinary calls. Calculus examples (`use json`, `type P = { }`, `s.spawn { }`) need a docs pass.

## 5. Parser changes by size

**Small:** `const`/`static`; `unique struct`; new tokens (`+=` family, `0x`, `0b`, `_`, suffix literals, `b"`, `b'`, `///`, `//!`); `loop`; jumps as expressions; literal-folded minus; named arguments; general budget expression; struct shorthand; delete the `new_in` and `decode` special cases; `defer`; `for` with a pattern.

**Medium:** generics (with bounds) on `fn`, `struct`, `enum`, `trait`, `impl`, `type`; type application in expressions; function, tuple, array and region types; full patterns in `match`, `let`, `for`; the header-context flag; traits, impls, associated consts; `import`, `pub import`; attributes, `attribute`, `derive`, `capability`; `extern fn`; `scope`, `blocking`, `shield`, `timeout`, `spawn(...)`; `unbudgeted reason`; doc comments as trivia.

**Large:** byte spans, trivia and node ids in place of line numbers; a structured type AST in place of `Type { name, args }` strings; Pratt expressions with error nodes and recovery at `;`, `}` and item keywords (A6); the grammar-conformance test and parser fuzzer; the formatter.

## 6. Where the grammar is LL(k)

Almost everything is LL(1). Exceptions:

- **LL(2):** `import a.b` versus `import a.{X}`; call argument `name: e` versus `e`; patterns `m.Kind::A`; a parameter after a comma versus a continuing effect list in a function type (`f: fn(A): B with E, n: Int`).
- **LL(3):** `borrow[p] T` versus `borrow [T; N]` (look for `[ Ident ]`).
- **Not LL(k), one flag each:** (1) struct literal versus block: header-context flag plus upper-case head; (2) block-like statements end without `;` (statement-position flag); (3) assignment is parsed as an expression and checked as a place; (4) bare `T@` versus `T@a` depends on the next token not being a keyword.
- **Unambiguous by design:** `[` after a name is type arguments; `|` is bit-or in expressions and or-pattern in patterns; `..` is not an operator; `@` is an attribute at item or field start and a region after a type.
- **Not covered:** floats (`0..1` must still lex as `0`, `..`, `1`), handler installation, const generic arguments.

## 7. Open questions for the architect

1. **`defer` and the close result.** Recommend `defer { discard f.close(); }` with the author handling the result; durable closes are explicit. Trade-off: a forgotten durable close error is invisible; forcing `?` inside `defer` double-faults on paths that already failed.
2. **`Result[E, T]` error first.** Recommend keep (decided; whole corpus). Trade-off: surprises Rust and Kotlin readers; this is the last cheap moment to flip.
3. **No `v[i]` operator, ever.** Recommend yes; accessors only. Trade-off: heavier column code; it keeps `[` for generics.
4. **Inherent `impl Type { }`.** Recommend allow (the calculus has trait impls only). Trade-off: a second way to write methods; without it user types have no dot-call.
5. **Rust operator precedence, non-associative comparisons.** Adopted in round 70 (DECISIONS.md 70.5). Trade-off: prototype tests mixing `&` or `|` with `==` changed meaning; they were rewritten (`ops_1_ok_precedence`).
6. **`const` replaces `static`.** Recommend yes. Trade-off: `static` stays reserved only for diagnostics.
7. **Closures out of v1; `for x in c` via a `Seq` trait at S3.** Recommend. Trade-off: no `map`/`filter`; every spawn target is a named function. (Superseded by DECISIONS 71.1 (closures are in v1, phase P6b); kept as written on 2026-10-11.)
8. **Capability handler syntax** (`handle`, `with_handler`, `resume`) is unspecified. Recommend deciding it with the simulator milestone. Trade-off: tests cannot swap `Db` or `Clock` in source until then.
9. **`b"..."` allocates a fresh `Bytes`.** Recommend yes now, plus a counted immutable literal once `Array[UInt8]` exists. Trade-off: constant tables in hot paths allocate.
10. **Duration and size suffixes in the lexer.** Recommend yes. Trade-off: reserved suffix words; a size is a bare `Int`, not a unit type (PRD D12 open).
11. **Bare `arena a { }`: lint or error.** Recommend lint in v1, error inside request handlers once those are defined (53.3a). Trade-off: until then the default does not make the guarantee hard to skip.
12. **Module paths and extension.** Recommend `import <package>.<dirs>.<file>`, `.cai`, `caiman.toml`. Trade-off: nested-directory mapping, test-only files and the `.cai` collision are unverified.
