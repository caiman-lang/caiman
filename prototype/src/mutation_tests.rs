//! Mutation tests for the ownership, effect and resource rules (lane 004).
//!
//! Each `Case` is one rule: an `ok` base program the front end must accept, and at least three mutants (four for the lane 002 rules), each a
//! near-miss of the base that docs/spec/CORE_CALCULUS.md says must be rejected with the rule's code (docs/spec/ERROR_CODES.md).
//! A mutant is killed iff the front end rejects it with exactly that code. A mutant accepted by the checker
//! is a survivor (a soundness candidate) and must be listed in `KNOWN_SURVIVORS`. A mutant rejected with a
//! different code is also a miss (B-1876) and fails the suite.
//!
//! Run: `cd prototype && nice cargo test --release mutation -- --nocapture`

use crate::front_end;
use crate::pkg;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Case {
    rule: &'static str,
    code: &'static str,
    ok: &'static str,
    mutants: &'static [&'static str],
}

/// Lane 239 (A4, B-440): one should-reject mutant per escape route of a borrow or an arena value, each with its own code.
struct RouteCase {
    rule: &'static str,
    ok: &'static str,
    routes: &'static [(&'static str, &'static str, &'static str)], // (route, code, mutant)
}

// Lane 239: the routes of R-OWN-3 (stored, moved, returned, block value, sent) and R-REG-2 (arena exit); return and
// block value are R-OWN-4 and R-SLC-1 (E0104). Assignment stores a borrow into a field of a `var` parameter, which
// outlives the call, and move passes it to a `unique` parameter: R-OWN-6 rejects both (E0106, a borrow where an owned
// value is expected) before any escape check, so neither is E0103. The arena exit carries a Bytes buffer of the arena,
// since a pointer-free struct may be copied out through a call (DECISIONS 111.1). Probes and the Opus review, lane 239.
const ESCAPE_ROUTES: RouteCase = RouteCase {
    rule: "R-OWN-3-routes",
    ok: "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n",
    routes: &[
        ("assignment", "E0106", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = b; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n"),
        ("move", "E0106", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { take(b) }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n"),
        ("return", "E0104", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n"),
        ("block value", "E0104", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let y = bytes_new(3);\n    let s = {\n        let x = bytes_new(2);\n        first(x, y)\n    };\n    print(bytes_len(s));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n"),
        ("call argument", "E0103", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[P]) with Suspend { discard send(ch, b); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    print(arena a { bytes_len(bytes_new_in(a, 8)) });\n    print(take(q));\n}\n"),
        ("arena exit", "E0202", "unique type P { x: Int }\nstruct Q { x: Int }\nstruct H { q: Q }\nfn take(p: unique P): Int { p.x }\nfn look(b: borrow P): Int { b.x }\nfn keep(b: borrow Q, h: var H) { h.q = Q{x: b.x}; }\nfn first(a: borrow Bytes, b: borrow Bytes): borrow[a] Bytes { a }\nfn relay(b: borrow P, ch: Channel[Int]) with Suspend { discard send(ch, b.x); }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n    var h = H{q: Q{x: 0}};\n    keep(Q{x: 4}, h);\n    print(h.q.x);\n    let x = bytes_new(2);\n    let y = bytes_new(3);\n    print(bytes_len(first(x, y)));\n    let t = arena a { bytes_new_in(a, 8) };\n    print(bytes_len(t));\n    print(take(q));\n}\n"),
    ],
};

/// Survivors: (rule, mutant index). Filled from the first run; each one is also in
/// lanes/done/004-survivors.md.
const KNOWN_SURVIVORS: &[(&str, usize)] = &[];

/// The lane 038 programs share a head: an error enum, a `Result` that owns a Bytes, and one that owns a resource.
macro_rules! mv {
    ($body:expr) => {
        concat!(
            "impl Error for E1 { code: \"E_1\", retryable: false, personal: false }\nenum E1 { Bad, Worse(Int) }\nfn mk(n: Int): Result[E1, Bytes] { if n > 0 { Ok(bytes_new(n)) } else { Err(E1::Bad) } }\nresource type Link closes E1 { fd: Int, on_unwind(self) { discard self.close(); } }\nfn open(n: Int): Result[E1, Link] { if n > 0 { Ok(Link { fd: n }) } else { Err(E1::Bad) } }\n",
            $body
        )
    };
}

const CASES: &[Case] = &[
    // ----- R-OWN-1 (E0101): assignment through an immutable value -----
    Case {
        rule: "R-OWN-1",
        code: "E0101",
        ok: "unique type P { x: Int }\npub fn main() {\n    let q: unique P = P{x: 1};\n    q.x = 2;\n    print(q.x);\n}\n",
        mutants: &[
            "struct S { x: Int }\npub fn main() {\n    let s = S{x: 1};\n    s.x = 2;\n    print(s.x);\n}\n",
            "unique type P { x: Int }\nfn set(p: borrow P) {\n    p.x = 2;\n}\npub fn main() {}\n",
            "struct Inner { n: Int }\nunique type Outer { i: Inner }\npub fn main() {\n    let o: unique Outer = Outer{i: Inner{n: 1}};\n    o.i.n = 2;\n    print(o.i.n);\n}\n",
        ],
    },
    // ----- R-OWN-2 (E0102): use after move -----
    Case {
        rule: "R-OWN-2",
        code: "E0102",
        ok: "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(take(q));\n}\n",
        mutants: &[
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(take(q));\n    print(take(q));\n}\n",
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    let r: unique P = q;\n    print(take(r));\n    print(q.x);\n}\n",
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(take(q) + q.x);\n}\n",
        ],
    },
    // ----- R-OWN-3 (E0103): a borrow escapes (spawn, send, return) -----
    Case {
        rule: "R-OWN-3",
        code: "E0103",
        ok: "unique type P { x: Int }\nfn look(b: borrow P): Int { b.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n}\n",
        mutants: &[
            "unique type P { x: Int }\nfn look(b: borrow P): Int { b.x }\npub fn main() with Spawn {\n    let q: unique P = P{x: 1};\n    let h = spawn look(q);\n}\n",
            "unique type P { x: Int }\nfn look(b: borrow P): Int { b.x }\nfn push(b: borrow P, ch: Channel[P]) with Suspend {\n    discard send(ch, b);\n}\npub fn main() {}\n",
            "unique type P { x: Int }\nfn look(b: borrow P): Int { b.x }\nfn relay(b: borrow P) with Spawn {\n    let h = spawn look(b);\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-4 (E0104), B-179: a returned borrow names its source; a borrow of a temporary or a block-local is never returned -----
    Case {
        rule: "R-OWN-4",
        code: "E0104",
        ok: "fn first(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 1) }\npub fn main() {\n    var b = bytes_new(2);\n    print(bytes_len(first(b)));\n}\n",
        mutants: &[
            "fn first(b: borrow Bytes, n: Int): Slice { slice(b, 0, n) }\npub fn main() {}\n",
            "fn first(b: borrow Bytes): borrow[b] Slice {\n    let t = bytes_new(2);\n    slice(t, 0, 1)\n}\npub fn main() {}\n",
            "fn first(b: borrow Bytes, c: borrow Bytes): borrow[b] Slice { slice(c, 0, 1) }\npub fn main() {}\n",
            "fn first(b: borrow Bytes): borrow[b] Slice { slice(bytes_new(2), 0, 1) }\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-4x (E0104), lane 193, B-140: a `borrow[p]` call whose argument is a temporary, without a slice in the callee (011-FABLE-IMPL-REVIEW.md B2) -----
    Case {
        rule: "R-OWN-4",
        code: "E0104",
        ok: "fn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\npub fn main() {\n    var t = bytes_new(8);\n    let s = keep(t);\n    print(bytes_get_be(s, 0, 1));\n}\n",
        mutants: &[
            "fn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\npub fn main() {\n    let s = keep(bytes_new(8));\n    print(bytes_get_be(s, 0, 1));\n}\n",
            "fn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\npub fn main() {\n    print(bytes_len(slice(keep(bytes_new(8)), 0, 2)));\n}\n",
            "fn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = h(bytes_new(8));\n    print(bytes_len(s));\n}\n",
            "fn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn mk(): Bytes { bytes_new(8) }\npub fn main() {\n    let s = keep(mk());\n    print(bytes_len(s));\n}\n",
        ],
    },
    // ----- R-OWN-5 (E0105): borrow as a type argument -----
    Case {
        rule: "R-OWN-5",
        code: "E0105",
        ok: "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type P { x: Int }\nfn look(b: borrow P): Int { b.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    print(look(q));\n}\n",
        mutants: &[
            "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type P { x: Int }\nfn wrap(b: borrow P): Result[String, borrow P] {\n    Err(\"x\")\n}\npub fn main() {}\n",
            "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type P { x: Int }\nfn take(c: Channel[borrow P]) {\n}\npub fn main() {}\n",
            "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type P { x: Int }\nfn wrap(b: borrow P): Result[borrow P, String] {\n    Ok(b)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-6 (E0106): implicit ownership-mode conversion -----
    Case {
        rule: "R-OWN-6",
        code: "E0106",
        ok: "struct S { x: Int }\nfn take(s: S): Int {\n    s.x\n}\nfn look(b: borrow S): Int {\n    let v: S = own(b);\n    take(v)\n}\npub fn main() {}\n",
        mutants: &[
            "struct S { x: Int }\nfn take(s: S): Int {\n    s.x\n}\nfn look(b: borrow S): Int {\n    take(b)\n}\npub fn main() {}\n",
            "struct S { x: Int }\nfn take(s: S): Int {\n    s.x\n}\nfn look(b: borrow S): Int {\n    let v: S = b;\n    take(v)\n}\npub fn main() {}\n",
            "struct S { x: Int }\nfn take(s: unique S): Int {\n    s.x\n}\nfn look(b: borrow S): Int {\n    let v: S = own(b);\n    take(v)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-7 (E0107): a resource is dropped, used after close, or open on one path -----
    Case {
        rule: "R-OWN-7",
        code: "E0107",
        ok: "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    discard d.close();\n}\n",
        mutants: &[
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    print(d.fd);\n}\n",
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    discard d.close();\n    print(d.fd);\n}\n",
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    if d.fd == 1 {\n        discard d.close();\n    }\n}\n",
            // lane 035 review (batch A): a generic body that drops a `unique T` is checked at its instance (T a resource)
            "resource type Link closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\nstruct AppError { code: Int }\ntrait Show {\n    fn show(borrow self): Int;\n}\nimpl Show for Link {\n    fn show(borrow self): Int { self.fd }\n}\nfn forget[T: Show](x: unique T): Int { 0 }\npub fn main() {\n    let l = Link{fd: 3};\n    print(forget(l));\n}\n",
        ],
    },
    // ----- R-OWN-8 (E0108): a type reaches itself through a Cell (recursive types by value are lane 120's counted nodes, DECISIONS 107.3) -----
    Case {
        rule: "R-OWN-8",
        code: "E0108",
        ok: "struct A { n: Int, b: B }\nstruct B { n: Int }\npub fn main() {}\n",
        mutants: &[
            "struct A { b: Cell[A] }\npub fn main() {}\n",
            "struct A { b: B }\nstruct B { a: Cell[A] }\npub fn main() {}\n",
            "struct A { b: Cell[B] }\nstruct B { a: A }\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-9 (E0805): a resource without on_unwind, or a suspending one without a deadline -----
    Case {
        rule: "R-OWN-9",
        code: "E0805",
        ok: "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    discard d.close();\n}\n",
        mutants: &[
            "resource type Doc closes AppError { fd: Int }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    let d = Doc{fd: 1};\n    discard d.close();\n}\n",
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { yield(); discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() with Suspend {\n    let d = Doc{fd: 1};\n    discard d.close();\n}\n",
            "resource type Doc closes AppError { fd: Int }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\npub fn main() {\n    print(1);\n}\n",
        ],
    },
    // ----- R-OWN-10 (E0109): field mode not allowed by the type kind -----
    Case {
        rule: "R-OWN-10",
        code: "E0109",
        ok: "struct Buf { n: Int }\nunique type Batch { buf: unique Buf, n: Int }\nfn f(b: unique Batch): Int { b.n }\n",
        mutants: &[
            "struct Buf { n: Int }\nstruct Batch { buf: unique Buf, n: Int }\nfn f(b: Batch): Int { b.n }\n",
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\nstruct Batch { d: Doc, n: Int }\n",
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\nunique type Batch { d: Doc, n: Int }\n",
        ],
    },
    // ----- R-OWN-11 (E0110): a unique field read is a borrow -----
    Case {
        rule: "R-OWN-11",
        code: "E0110",
        ok: "unique type Buf { n: Int }\nunique type Link { buf: unique Buf }\nfn take(b: unique Buf): Int { b.n }\nfn run(c: unique Link): Int {\n    let Link{buf} = c;\n    take(buf)\n}\n",
        mutants: &[
            "unique type Buf { n: Int }\nunique type Link { buf: unique Buf }\nfn take(b: unique Buf): Int { b.n }\nfn run(c: unique Link): Int {\n    print(take(c.buf));\n    0\n}\n",
            "unique type Buf { n: Int }\nunique type Link { buf: unique Buf }\nfn take(b: unique Buf): Int { b.n }\nfn run(c: unique Link): Int {\n    let Link{buf} = c;\n    take(buf) + take(c.buf)\n}\n",
            "unique type Buf { n: Int }\nunique type Link { buf: unique Buf }\nfn take(b: unique Buf): Int { b.n }\nfn run(c: unique Link): Int {\n    discard take(c.buf);\n    0\n}\n",
        ],
    },
    // ----- R-SND-2 (E0402): a counted value sent where a unique element is expected -----
    Case {
        rule: "R-SND-2",
        code: "E0402",
        ok: "struct S { x: Int }\nfn send_s(ch: Channel[S], s: S) with Suspend {\n    discard send(ch, s);\n}\n",
        mutants: &[
            "struct S { x: Int }\nfn send_s(ch: Channel[unique S], s: S) with Suspend {\n    discard send(ch, s);\n}\n",
            "struct S { x: Int }\nfn send_s(ch: Channel[unique S]) with Suspend {\n    let s = S{x: 1};\n    discard send(ch, s);\n}\n",
            "struct S { x: Int }\nfn send_s(ch: Channel[unique S], s: S) with Suspend {\n    let t = s;\n    discard send(ch, t);\n}\n",
        ],
    },
    // ----- R-SND-3 (E0403), lane 035 review (batch A): a value sent on a channel is Send at its generic instance too -----
    Case {
        rule: "R-SND-3",
        // Lane 111: the generic-wrapper mutants (a Cell-holding arena struct sent through `put[T]`) are refused at the call (E0202,
        // an arena value is not an argument of a bound call) before the Send check; the direct send below keeps E0403.
        code: "E0403",
        ok: "struct Order { items: Int }\ntrait Show {\n    fn show(borrow self): Int;\n}\nimpl Show for Order {\n    fn show(borrow self): Int { 1 }\n}\nfn put[T: Show](ch: Channel[T], x: T) with Suspend {\n    discard send(ch, x);\n}\npub fn main() with Suspend {\n    let ch = channel(1, Block);\n    put(ch, Order{items: 2});\n    print(1);\n}\n",
        mutants: &[
            "struct Order { items: Cell[Item]@ }\nstruct Item { id: Int }\ntrait Show {\n    fn show(borrow self): Int;\n}\nimpl Show for Order {\n    fn show(borrow self): Int { 1 }\n}\nfn put(ch: Channel[Order], x: Order) with Suspend {\n    discard send(ch, x);\n}\npub fn main() with Suspend {\n    arena a {\n        let o = Order.new_in(a);\n        let ch = channel(1, Block);\n        put(ch, o);\n        print(1);\n    }\n}\n",
        ],
    },
    // ----- R-SND-5 (E0405): retry of a non-idempotent operation -----
    Case {
        rule: "R-SND-5",
        code: "E0405",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nidempotent fn put(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn run(): Result[ParseError, Int] {\n    retry(put)\n}\n",
        mutants: &[
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn put(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn run(): Result[ParseError, Int] {\n    retry(put)\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn put(): Result[ParseError, Int] with Net {\n    Ok(1)\n}\npub fn run(): Result[ParseError, Int] with Net {\n    retry(put)\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn put(): Result[ParseError, Int] with Suspend {\n    Ok(1)\n}\npub fn run(): Result[ParseError, Int] with Suspend {\n    retry(put)\n}\n",
        ],
    },
    // ----- R-SND-6 (E0406): a non-Loggable value logged -----
    Case {
        rule: "R-SND-6",
        code: "E0406",
        ok: "pub fn main() {\n    log(7);\n}\n",
        mutants: &[
            "struct Email { raw: Int }\npub fn show(c: Classified[Email]) {\n    log(c);\n}\n",
            "pub fn main() {\n    log(bytes_new(1));\n}\n",
            "struct Email { raw: Int }\nstruct Wrap { e: Classified[Email] }\npub fn show(w: Wrap) {\n    log(w);\n}\n",
        ],
    },
    // ----- Lane 342: R-SND-6 for the erased wrapper made by `classify`: a trace sink of a value that holds one (E0406) -----
    Case {
        rule: "R-SND-6-sinks",
        code: "E0406",
        ok: "struct Card { pan: Classified[Str], cents: Int }\nfn amount(c: Card): Int {\n    c.cents\n}\npub fn main() {\n    let c = Card { pan: classify(\"4111\"), cents: 5 };\n    print(amount(c));\n}\n",
        mutants: &[
            "pub fn show(c: Classified[Str]) {\n    print(c);\n}\n",
            "struct Card { pan: Classified[Str], cents: Int }\npub fn show(c: Card) {\n    print(c);\n}\n",
            "pub fn show(c: Classified[Int]) {\n    __unit(c);\n}\n",
            "pub fn show(o: Option[Classified[Int]]) {\n    log(o);\n}\n",
            "fn show() = print(secret());\nfn secret() = classify(\"4111\");\npub fn main() {\n    show();\n}\n",
            "sealed trait Tr {\n    fn k(borrow self): Int;\n}\nstruct Card { pan: Classified[Str], n: Int }\nimpl Tr for Card {\n    fn k(borrow self): Int {\n        self.n\n    }\n}\nfn show(d: dyn Tr) {\n    print(d);\n}\npub fn main() {}\n",
        ],
    },
    // ----- Lane 342: an operator that compares a value that holds a wrapper (E1401) -----
    Case {
        rule: "R-SND-6-compare",
        code: "E1401",
        ok: "fn same(a: Classified[Int], b: Classified[Int]): Int {\n    1\n}\npub fn main() {\n    print(same(classify(1), classify(2)));\n}\n",
        mutants: &[
            "pub fn same(a: Classified[Int], b: Classified[Int]): Bool {\n    a == b\n}\n",
            "pub fn same(a: Classified[Int], b: Classified[Int]): Bool {\n    a != b\n}\n",
            "pub fn same(a: Classified[Int], b: Classified[Int]): Bool {\n    a < b\n}\n",
            "struct Card { pan: Classified[Str] }\npub fn same(a: Card, b: Card): Bool {\n    a == b\n}\n",
        ],
    },
    // ----- Lane 342: the payload of a wrapper is `Int` or `Str` (E1401) -----
    Case {
        rule: "R-SND-6-payload",
        code: "E1401",
        ok: "fn keep(a: Classified[Int], b: Classified[Str]): Int {\n    1\n}\npub fn main() {\n    print(keep(classify(1), classify(\"x\")));\n}\n",
        mutants: &[
            "pub fn keep(a: Classified[Bool]): Int {\n    1\n}\n",
            "struct Email { raw: Int }\npub fn keep(a: Classified[Email]): Int {\n    1\n}\n",
            "pub fn keep(a: Classified[Bytes]): Int {\n    1\n}\n",
            "pub fn keep[T](a: Classified[T]): Int {\n    1\n}\n",
            "pub fn main() {\n    let c = classify(1.5);\n}\n",
        ],
    },
    // ----- R-SND-7 (E0407): a mutable global, or assignment to a static -----
    Case {
        rule: "R-SND-7",
        code: "E0407",
        ok: "static LIMIT: Int = 100;\npub fn main(): Int {\n    LIMIT\n}\n",
        mutants: &[
            "static mut COUNT: Int = 0;\npub fn main(): Int {\n    COUNT\n}\n",
            "static LIMIT: Int = 100;\npub fn main() {\n    LIMIT = 5;\n    print(LIMIT);\n}\n",
            "static LIMIT: Int = 100;\nfn bump() {\n    LIMIT = 0;\n}\npub fn main() {\n    bump();\n}\n",
        ],
    },
    // ----- R-SND-8 (E0408): an idempotent body uses Rand, Clock or a non-idempotent callee -----
    Case {
        rule: "R-SND-8",
        code: "E0408",
        ok: "idempotent fn charge(key: Int): Int with Net {\n    key\n}\n",
        mutants: &[
            "idempotent fn charge(key: Int): Int with Rand {\n    key\n}\n",
            "idempotent fn charge(key: Int): Int with Net {\n    discard net_call(\"x\");\n    key\n}\n",
            "idempotent fn charge(key: Int): Int with Clock {\n    key\n}\n",
            "fn bad(key: Int): Int with Net { discard net_call(\"x\"); key }\nidempotent fn charge(key: Int): Int with Spawn, Net, Suspend {\n    let h = spawn bad(key);\n    h.join()\n}\n",
            "struct InErr { n: Int }\nimpl Error for InErr { code: \"E_IN\", retryable: false, personal: false }\nstruct OutErr { n: Int }\nimpl Error for OutErr { code: \"E_OUT\", retryable: false, personal: false }\nimpl Convert[InErr, OutErr] for InErr {\n    fn convert(self): OutErr { OutErr { n: self.n } }\n}\nidempotent fn charge(): Result[OutErr, Int] {\n    let r: Result[InErr, Int] = Err(InErr { n: 1 });\n    let v = r?;\n    Ok(v)\n}\n",
            "struct InErr { n: Int }\nimpl Error for InErr { code: \"E_IN\", retryable: false, personal: false }\nstruct OutErr { n: Int }\nimpl Error for OutErr { code: \"E_OUT\", retryable: false, personal: false }\nimpl Convert[InErr, OutErr] for InErr {\n    fn convert(self): OutErr { OutErr { n: self.n } }\n}\nresource type Res closes InErr {\n    fd: Int,\n    on_unwind(self) { discard self.close(); }\n}\nidempotent fn mk_res(): Res { Res { fd: 1 } }\nidempotent fn charge(): Result[OutErr, Int] {\n    with r = mk_res() { Ok(r.fd) }\n}\n",
            "trait Act { fn act(): Int; }\nidempotent pub fn via_static[T: Act](): Int { T::act() }\npub fn main() {}\n",
        ],
    },
    // ----- R-RES-1 (E0501): a missing Error impl, missing required code, invalid field, or Classified holder without `personal: true` -----
    // DECISIONS 124.3: `impl Error` defaults `retryable: false, personal: false`, so an impl that omits `personal` on a plain
    // type is accepted (aeefce43f); omitting `code` or leaving `personal: false` on a `Classified[T]` holder is still E0501.
    Case {
        rule: "R-RES-1",
        code: "E0501",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn f(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn main() {\n    discard f();\n}\n",
        mutants: &[
            "struct Oops { n: Int }\nfn f(): Result[Oops, Int] {\n    Ok(1)\n}\npub fn main() {\n    discard f();\n}\n",
            "impl Error for ParseError { retryable: false, personal: false }\nfn f(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn main() {\n    discard f();\n}\n",
            "struct PinErr { pin: Classified[Int] }\nimpl Error for PinErr { code: \"E_PIN\", retryable: false, personal: false }\nfn f(): Result[PinErr, Int] {\n    Ok(1)\n}\npub fn main() {\n    discard f();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false, extra: 1 }\nfn f(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn main() {\n    discard f();\n}\n",
        ],
    },
    // ----- R-RES-2 (E0502): `?` outside a Result context -----
    Case {
        rule: "R-RES-2",
        code: "E0502",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] {\n    let a = child()?;\n    Ok(a)\n}\npub fn main() {\n    discard work();\n}\n",
        mutants: &[
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Int {\n    let a = child()?;\n    a\n}\npub fn main() {}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn main() {\n    let a = child()?;\n    print(a);\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work() {\n    discard child()?;\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-OWN-12 (E0502): a `with` stands only where `?` may, since its close error leaves as `?` does (lane 156) -----
    Case {
        rule: "R-OWN-12",
        code: "E0502",
        ok: "fn keep(p: Str): Result[IoError, Int] with Disk {\n    match file_open_read(p) {\n        Ok(f0) => { with f = f0 { print(1); } },\n        Err(e) => print(e),\n    }\n    Ok(1)\n}\npub fn main() with Disk {\n    discard keep(\"a\");\n}\n",
        mutants: &[
            "fn keep(p: Str): Int with Disk {\n    match file_open_read(p) {\n        Ok(f0) => { with f = f0 { print(1); } },\n        Err(e) => print(e),\n    }\n    1\n}\npub fn main() with Disk {\n    print(keep(\"a\"));\n}\n",
            "pub fn main() with Disk {\n    match file_open_read(\"a\") {\n        Ok(f0) => { with f = f0 { print(1); } },\n        Err(e) => print(e),\n    }\n}\n",
            "fn keep(p: Str) with Disk {\n    match file_open_read(p) {\n        Ok(f0) => { { with f = f0 { print(1); } } },\n        Err(e) => print(e),\n    }\n}\npub fn main() with Disk {\n    keep(\"a\");\n}\n",
        ],
    },
    // ----- R-RES-3 (E0503): `?` between error types with no Convert impl -----
    Case {
        rule: "R-RES-3",
        code: "E0503",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nimpl Error for Mapped { code: \"E_MAP\", retryable: false, personal: false }\nstruct Mapped { n: Int }\nimpl Convert[ParseError, Mapped] for ParseError {\n    fn convert(self): Mapped {\n        Mapped{n: 1}\n    }\n}\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\nfn work(): Result[Mapped, Int] {\n    let a = child()?;\n    Ok(a)\n}\npub fn main() {\n    discard work();\n}\n",
        mutants: &[
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nimpl Error for Mapped { code: \"E_MAP\", retryable: false, personal: false }\nstruct Mapped { n: Int }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\nfn work(): Result[Mapped, Int] {\n    let a = child()?;\n    Ok(a)\n}\npub fn main() {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nimpl Error for Other { code: \"E_OTHER\", retryable: false, personal: false }\nstruct Other { n: Int }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\nfn work(): Result[Other, Int] {\n    let a = child()?;\n    Ok(a)\n}\npub fn main() {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nimpl Error for Mapped { code: \"E_MAP\", retryable: false, personal: false }\nstruct Mapped { n: Int }\nimpl Error for Other { code: \"E_OTHER\", retryable: false, personal: false }\nstruct Other { n: Int }\nimpl Convert[Other, Mapped] for Other {\n    fn convert(self): Mapped {\n        Mapped{n: 1}\n    }\n}\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\nfn work(): Result[Mapped, Int] {\n    let a = child()?;\n    Ok(a)\n}\npub fn main() {\n    discard work();\n}\n",
        ],
    },
    // ----- R-RES-4 (E0504): an unused Result -----
    Case {
        rule: "R-RES-4",
        code: "E0504",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] {\n    discard child();\n    Ok(1)\n}\npub fn main() {\n    discard work();\n}\n",
        mutants: &[
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] {\n    child();\n    Ok(1)\n}\npub fn main() {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] {\n    let r = child();\n    Ok(1)\n}\npub fn main() {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] {\n    let _ = child();\n    Ok(1)\n}\npub fn main() {\n    discard work();\n}\n",
        ],
    },
    // ----- R-RES-5 (E0505): constant arithmetic out of range for the width -----
    Case {
        rule: "R-RES-5",
        code: "E0505",
        ok: "pub fn main() {\n    let x: Int8 = 127;\n    let y: Int8 = x - 1;\n    print(y);\n}\n",
        mutants: &[
            "pub fn main() {\n    let y: Int8 = 127 + 1;\n    print(y);\n}\n",
            "pub fn main() {\n    let x: UInt8 = 255 + 1;\n    print(x);\n}\n",
            "pub fn main() {\n    let m: Int8 = 0 - 129;\n    print(m);\n}\n",
        ],
    },
    // ----- R-VAR-1 (E0111): a var holds a resource, channel, unique or handle -----
    Case {
        rule: "R-VAR-1",
        code: "E0111",
        ok: "pub fn main() {\n    var x = 1;\n    x = x + 41;\n    print(x);\n}\n",
        mutants: &[
            "pub fn main() {\n    var c = channel(1, Block);\n    print(1);\n}\n",
            "unique type P { tx: Sender[Int] }\npub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    var p = P{tx: tx};\n    print(1);\n}\n",
            "fn w() { }\npub fn main() with Spawn {\n    var h = spawn w();\n    print(1);\n}\n",
            "resource type ResErr closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for ResErr { code: \"E_RES\", retryable: false, personal: false }\nfn take_err(var target: ResErr) {}\npub fn main() {}\n",
        ],
    },
    // ----- R-VAR-2 (E0112): assignment to a name that is not a var -----
    Case {
        rule: "R-VAR-2",
        code: "E0112",
        ok: "pub fn main() {\n    var x = 1;\n    x = 2;\n    print(x);\n}\n",
        mutants: &[
            "pub fn main() {\n    let x = 1;\n    x = 2;\n    print(x);\n}\n",
            "fn f(n: Int): Int {\n    n = n + 1;\n    n\n}\npub fn main() {\n    print(f(1));\n}\n",
            "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() {\n    let b = bytes_new(1);\n    fill(b);\n}\n",
            "pub fn main() {\n    let x = 1;\n    if true {\n        x = 2;\n    }\n    print(x);\n}\n",
        ],
    },
    // ----- R-LOP-1 (E1404): while condition not Bool, or body with a value -----
    Case {
        rule: "R-LOP-1",
        code: "E1404",
        ok: "pub fn main() {\n    var i = 0;\n    while i < 3 {\n        i = i + 1;\n    }\n    print(i);\n}\n",
        mutants: &[
            "pub fn main() {\n    while 1 {\n    }\n}\n",
            "pub fn main() {\n    var i = 0;\n    while i {\n        i = i + 1;\n    }\n    print(i);\n}\n",
            "pub fn main() {\n    var i = 0;\n    while i < 3 {\n        i + 1\n    }\n    print(i);\n}\n",
        ],
    },
    // ----- R-LOP-2 (E1405): break outside a while -----
    Case {
        rule: "R-LOP-2",
        code: "E1405",
        ok: "pub fn main() {\n    var i = 0;\n    while i < 3 {\n        i = i + 1;\n        if i == 2 {\n            break;\n        }\n    }\n    print(i);\n}\n",
        mutants: &[
            "pub fn main() {\n    var i = 0;\n    if i == 0 {\n        break;\n    }\n    print(i);\n}\n",
            "fn stop() {\n    break;\n}\npub fn main() {\n    stop();\n}\n",
            "pub fn main() {\n    var i = 0;\n    i = i + 1;\n    break;\n}\n",
        ],
    },
    // ----- R-LOP-3 (E0114): a binding from before a while moved in its body -----
    Case {
        rule: "R-LOP-3",
        code: "E0114",
        ok: "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    var n = 0;\n    while n < 1 {\n        n = n + 1;\n        print(take(P{x: 2}));\n    }\n    print(take(q));\n}\n",
        mutants: &[
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    var n = 0;\n    while n < 1 {\n        n = n + 1;\n        print(take(q));\n    }\n    print(0);\n}\n",
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    var n = 0;\n    while n < 1 {\n        n = n + 1;\n        discard take(q);\n    }\n    print(0);\n}\n",
            "unique type P { x: Int }\nfn take(p: unique P): Int { p.x }\npub fn main() {\n    let q: unique P = P{x: 1};\n    var n = 0;\n    while n < 1 {\n        n = n + 1;\n        let r: unique P = q;\n        print(take(r));\n    }\n    print(0);\n}\n",
        ],
    },
    // ----- R-LOP-4 (E1411): continue outside a loop -----
    Case {
        rule: "R-LOP-4",
        code: "E1411",
        ok: "pub fn main() {\n    for i in 0..3 {\n        if i == 1 {\n            continue;\n        }\n        print(i);\n    }\n}\n",
        mutants: &[
            "pub fn main() {\n    continue;\n}\n",
            "fn skip() {\n    continue;\n}\npub fn main() {\n    for i in 0..3 {\n        skip();\n    }\n}\n",
            "pub fn main() {\n    for i in 0..3 {\n        print(i);\n    }\n    continue;\n}\n",
        ],
    },
    // ----- R-MAT-1 (E1406): pattern of another type than the scrutinee -----
    Case {
        rule: "R-MAT-1",
        code: "E1406",
        ok: "enum Pick { Left(Int), Right }\npub fn main() {\n    match Pick::Left(7) {\n        Pick::Left(n) => { print(n); }\n        Pick::Right => { print(0); }\n    }\n}\n",
        mutants: &[
            "enum Pick { Left(Int), Right }\nenum Other { A }\npub fn main() {\n    match Pick::Left(7) {\n        Other::A => { print(1); }\n        Pick::Right => { print(0); }\n    }\n}\n",
            "enum Pick { Left(Int), Right }\npub fn main() {\n    match 3 {\n        Pick::Left(n) => { print(n); }\n        Pick::Right => { print(0); }\n    }\n}\n",
            "enum Pick { Left(Int), Right }\npub fn main() {\n    match true {\n        Pick::Left(n) => { print(n); }\n        Pick::Right => { print(0); }\n    }\n}\n",
        ],
    },
    // ----- R-MAT-2 (E1407): a variant has no arm and there is no `_` -----
    Case {
        rule: "R-MAT-2",
        code: "E1407",
        ok: "enum Light { Red, Amber }\npub fn main() {\n    match Light::Red {\n        Light::Red => print(1),\n        Light::Amber => print(2),\n    }\n}\n",
        mutants: &[
            "enum Light { Red, Amber }\npub fn main() {\n    match Light::Red {\n        Light::Red => print(1),\n    }\n}\n",
            "enum Light { Red, Amber, Green }\npub fn main() {\n    match Light::Red {\n        Light::Red => print(1),\n        Light::Amber => print(2),\n    }\n}\n",
            "enum Pick { Left(Int), Right }\npub fn main() {\n    match Pick::Left(7) {\n        Pick::Left(n) => print(n),\n    }\n}\n",
        ],
    },
    // ----- R-MAT-3 (E0115): match on a resource, unique, handle or channel -----
    Case {
        rule: "R-MAT-3",
        code: "E0115",
        ok: "pub fn main() {\n    match 3 {\n        _ => print(1),\n    }\n}\n",
        mutants: &[
            "unique type P { x: Int }\npub fn main() {\n    let q: unique P = P{x: 1};\n    match q {\n        _ => print(1),\n    }\n}\n",
            "pub fn main() with Suspend {\n    let ch = channel(1, Block);\n    match ch {\n        _ => print(1),\n    }\n}\n",
            "unique type P { x: Int }\nfn f(p: unique P) {\n    match p {\n        _ => print(1),\n    }\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-MAT-4 (E1408): a variant matched twice, or an arm after `_` -----
    Case {
        rule: "R-MAT-4",
        code: "E1408",
        ok: "enum Coin { Heads, Tails }\npub fn main() {\n    match Coin::Heads {\n        Coin::Heads => print(1),\n        Coin::Tails => print(2),\n    }\n}\n",
        mutants: &[
            "enum Coin { Heads, Tails }\npub fn main() {\n    match Coin::Heads {\n        Coin::Heads => print(1),\n        Coin::Heads => print(3),\n        Coin::Tails => print(2),\n    }\n}\n",
            "enum Coin { Heads, Tails }\npub fn main() {\n    match Coin::Heads {\n        Coin::Heads => print(1),\n        _ => print(3),\n        Coin::Tails => print(2),\n    }\n}\n",
            "enum Coin { Heads, Tails }\npub fn main() {\n    match Coin::Heads {\n        Coin::Heads => print(1),\n        _ => print(3),\n        _ => print(4),\n    }\n}\n",
        ],
    },
    // ----- R-MAT-5 (E1412): a bare uppercase pattern name whose scrutinee is no known enum -----
    Case {
        rule: "R-MAT-5",
        code: "E1412",
        ok: "enum Msg { Data(Int), Ping }\npub fn main() {\n    print(match Msg::Ping { Ping => 1, Data(_) => 2 });\n}\n",
        mutants: &[
            "pub fn main() {\n    print(match 5 { Ping => 1, _ => 2 });\n}\n",
            "pub fn main() {\n    print(match true { Ping => 1, _ => 2 });\n}\n",
            "pub fn main() {\n    print(match \"s\" { Data(n) => n, _ => 2 });\n}\n",
        ],
    },
    // ----- R-MAT-5 (E1413): an uppercase pattern name that is no variant of the scrutinee's enum -----
    Case {
        rule: "R-MAT-5b",
        code: "E1413",
        ok: "enum Msg { Data(Int), Ping }\npub fn main() {\n    print(match Msg::Ping { Ping => 1, Data(_) => 2 });\n}\n",
        mutants: &[
            "enum Msg { Data(Int), Ping }\npub fn main() {\n    print(match Msg::Ping { Pong => 1, Data(_) => 2 });\n}\n",
            "enum Msg { Data(Int), Ping }\npub fn main() {\n    print(match Msg::Ping { Ping => 1, Dat(_) => 2 });\n}\n",
            "enum Msg { Data(Int), Ping }\nenum Other { Stop }\npub fn main() {\n    print(match Msg::Ping { Stop => 1, _ => 2 });\n}\n",
            "enum Msg { Data(Int), Ping }\npub fn main() {\n    print(Msg::Ping is Gone);\n}\n",
        ],
    },
    // ----- R-MAT-6 (E0115): `is` binds a bare unique, handle or channel scrutinee (a Result holding a unique payload is moved, lane 038) -----
    Case {
        rule: "R-MAT-6",
        code: "E0115",
        ok: "unique type P { x: Int }\npub fn main() {\n    let q: unique P = P { x: 1 };\n    if q is _ { print(1) }\n}\n",
        mutants: &[
            "unique type P { x: Int }\npub fn main() {\n    let q: unique P = P { x: 1 };\n    if q is z { print(1) }\n}\n",
            "fn w(): Int { 1 }\npub fn main() with Spawn {\n    let h = spawn w();\n    if h is z { print(1) }\n}\n",
            "pub fn main() with Suspend {\n    let ch = channel(1, Block);\n    if ch is z { print(1) }\n}\n",
        ],
    },
    // ----- R-MAT-7 (E1414): an `is` binding used where it is not in scope -----
    Case {
        rule: "R-MAT-7",
        code: "E1414",
        ok: "enum Msg { Data(Int), Ping }\nfn f(m: Msg): Int {\n    if m is not Data(v) { return 0; }\n    v\n}\nfn g(m: Msg): Int { if m is Data(a) && a > 1 { a } else { 0 } }\npub fn main() { print(f(Msg::Ping), g(Msg::Ping)); }\n",
        mutants: &[
            "enum Msg { Data(Int), Ping }\nfn f(m: Msg): Int {\n    if m is Data(v) || m is Ping { return 0; }\n    v\n}\npub fn main() { print(f(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn f(m: Msg): Int {\n    if !(m is Data(v)) { return 0; }\n    v\n}\npub fn main() { print(f(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn fix(): Int { 1 }\nfn f(m: Msg): Int {\n    if m is not Data(v) { fix() }\n    v\n}\npub fn main() { print(f(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn f(m: Msg): Int {\n    if m is not Data(v) { 1 } else { 2 };\n    v\n}\npub fn main() { print(f(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn g(m: Msg): Int { if m is Data(a) { a } else { a } }\npub fn main() { print(g(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn g(m: Msg): Bool { let ok = m is Data(a); ok }\npub fn main() { print(g(Msg::Ping)); }\n",
            "enum Msg { Data(Int), Ping }\nfn g(m: Msg): Int { if m is not Data(a) && true { return 0; } 1 }\npub fn main() { print(g(Msg::Ping)); }\n",
        ],
    },
    // ----- R-EFF-1 (E0301): an undeclared effect -----
    Case {
        rule: "R-EFF-1",
        code: "E0301",
        ok: "fn f(): Int with Suspend {\n    yield();\n    1\n}\npub fn g(): Int with Suspend {\n    f()\n}\npub fn main() with Suspend {\n    print(g());\n}\n",
        mutants: &[
            "fn f(): Int with Suspend {\n    yield();\n    1\n}\npub fn g(): Int with Suspend {\n    f()\n}\npub fn main() {\n    print(g());\n}\n",
            "fn f(): Int with Suspend {\n    yield();\n    1\n}\nfn g(): Int {\n    f()\n}\npub fn main() {\n    print(g());\n}\n",
            "pub fn main() {\n    yield();\n}\n",
            // lane 035 review (batch A): a trait method named like a builtin (`get`, `join`) carries its effect
            "trait Fetch {\n    fn get(borrow self, k: Int): Int with Suspend;\n}\nstruct Db { n: Int }\nimpl Fetch for Db {\n    fn get(borrow self, k: Int): Int with Suspend { yield(); self.n + k }\n}\npub fn api(d: borrow Db): Int { d.get(2) }\npub fn main() with Suspend {}\n",
            "trait Waiter {\n    fn join(borrow self, k: Int): Int with Net;\n}\nstruct W { n: Int }\nimpl Waiter for W {\n    fn join(borrow self, k: Int): Int with Net { self.n + k }\n}\npub fn main() with Suspend {\n    let w = W{n: 1};\n    print(w.join(2));\n}\n",
        ],
    },
    // ----- R-EFF-2 (E0301), lane 356 (B-905): a public function writes its effects; the inferred set of a private one is never exported -----
    Case {
        rule: "R-EFF-2",
        code: "E0301",
        ok: r#"fn inner(): Int with Suspend {
    yield();
    1
}
fn mid(): Int {
    inner()
}
pub fn api(): Int with Suspend {
    mid()
}
pub fn main() with Suspend {
    print(api());
}
"#,
        mutants: &[
            // (a) the public function drops its `with`: the effect it inherits from the private callee is not exported
            r#"fn inner(): Int with Suspend {
    yield();
    1
}
fn mid(): Int {
    inner()
}
pub fn api(): Int {
    mid()
}
pub fn main() with Suspend {
    print(api());
}
"#,
            // (b) the public function writes a different effect than the one its body uses
            r#"fn inner(): Int with Suspend {
    yield();
    1
}
fn mid(): Int {
    inner()
}
pub fn api(): Int with Net {
    mid()
}
pub fn main() with Suspend {
    print(api());
}
"#,
            // (c) the public function performs the effect itself and writes none
            r#"fn inner(): Int with Suspend {
    yield();
    1
}
fn mid(): Int {
    inner()
}
pub fn api(): Int {
    yield();
    1
}
pub fn main() with Suspend {
    print(api());
}
"#,
        ],
    },
    // ----- R-DER-2 (E1002), lane 356 (B-905): a value written to disk is plain data; a resource, a channel or a channel end is not -----
    Case {
        rule: "R-DER-2",
        code: "E1002",
        ok: r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn save(f: unique Doc, s: Str, tx: Sender[Int], ch: Channel[Int]): Int with Disk {
    disk_write(s);
    discard f.close();
    0
}
pub fn main() {}
"#,
        mutants: &[
            // (a) a resource is written
            r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn save(f: unique Doc, s: Str, tx: Sender[Int], ch: Channel[Int]): Int with Disk {
    disk_write(f);
    discard f.close();
    0
}
pub fn main() {}
"#,
            // (b) a channel end is written
            r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn save(f: unique Doc, s: Str, tx: Sender[Int], ch: Channel[Int]): Int with Disk {
    disk_write(tx);
    discard f.close();
    0
}
pub fn main() {}
"#,
            // (c) a channel is written
            r#"impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn save(f: unique Doc, s: Str, tx: Sender[Int], ch: Channel[Int]): Int with Disk {
    disk_write(ch);
    discard f.close();
    0
}
pub fn main() {}
"#,
        ],
    },
    // ----- R-DER-7 (E1007), lane 356 (B-905): untyped Raw input is used only by `decode` -----
    Case {
        rule: "R-DER-7",
        code: "E1007",
        ok: r#"struct Order { id: Int, qty: Int }
fn parse(s: Str): Result[DecodeError, Order] {
    let raw = raw_input(s);
    decode[Order](raw)
}
pub fn main() {
    print(parse("id=7;qty=2"))
}
"#,
        mutants: &[
            // (a) the Raw value reaches a log sink before the decode
            r#"struct Order { id: Int, qty: Int }
fn parse(s: Str): Result[DecodeError, Order] {
    let raw = raw_input(s);
    log(raw);
    decode[Order](raw)
}
pub fn main() {
    print(parse("id=7;qty=2"))
}
"#,
            // (b) a second function sends the Raw value on a channel
            r#"struct Order { id: Int, qty: Int }
fn parse(s: Str): Result[DecodeError, Order] {
    let raw = raw_input(s);
    decode[Order](raw)
}
fn ship(ch: Channel[Raw[Bytes]]) with Suspend {
    let raw = raw_input("x=1");
    discard send(ch, raw);
}
pub fn main() {
    print(parse("id=7;qty=2"))
}
"#,
            // (c) a second function writes the Raw value to disk
            r#"struct Order { id: Int, qty: Int }
fn parse(s: Str): Result[DecodeError, Order] {
    let raw = raw_input(s);
    decode[Order](raw)
}
fn save() with Disk {
    let raw = raw_input("x=1");
    disk_write(raw);
}
pub fn main() {
    print(parse("id=7;qty=2"))
}
"#,
        ],
    },
    // ----- R-CAN-1 (E0801): cancellation as an error variant -----
    Case {
        rule: "R-CAN-1",
        code: "E0801",
        ok: "enum ActorError { Other(Int) }\npub fn main() {\n    print(1);\n}\n",
        mutants: &[
            "enum ActorError { Cancelled, Other(Int) }\npub fn main() {\n    print(1);\n}\n",
            "enum ActorError { Timeout, Cancelled }\npub fn main() {\n    print(1);\n}\n",
            "enum ActorError { Cancelled }\npub fn main() {\n    print(1);\n}\n",
        ],
    },
    // ----- R-REG-1 (E0201): an arena not in scope -----
    Case {
        rule: "R-REG-1",
        code: "E0201",
        ok: "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    arena a {\n        let t = Tree.new_in(a, x: 4);\n        print(sum(t));\n    }\n}\n",
        mutants: &[
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\nfn f(): Int {\n    let t = Tree.new_in(a, x: 4);\n    sum(t)\n}\npub fn main() {}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    arena a {\n        let t = Tree.new_in(b, x: 4);\n        print(sum(t));\n    }\n}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    arena a {\n        print(0);\n    }\n    let t = Tree.new_in(a, x: 4);\n    print(sum(t));\n}\n",
        ],
    },
    // ----- R-REG-2 (E0202): a region value escapes its arena -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    print(arena a { sum(Tree.new_in(a, x: 1)) });\n}\n",
        mutants: &[
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    let t = arena a { Tree.new_in(a, x: 1) };\n    print(sum(t));\n}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    let t = arena a {\n        let u = Tree.new_in(a, x: 1);\n        u\n    };\n    print(sum(t));\n}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\npub fn main() {\n    let t = arena a { Tree.new_in(a, x: 1) };\n    print(0);\n}\n",
            "struct P { c: Cell[Int], x: Int }\nfn sink(p: P): Int { p.x }\npub fn main() {\n    print(arena a budget 1024 { let p = P.new_in(a, c: 77, x: 1); sink(p) });\n}\n",
            "struct InnerErr { c: Cell[Int], x: Int }\nimpl Error for InnerErr { code: \"E_IN\", retryable: false, personal: false }\nstruct OuterErr { holder: Option[InnerErr] }\nimpl Error for OuterErr { code: \"E_OUT\", retryable: false, personal: false }\nimpl Convert[InnerErr, OuterErr] for InnerErr {\n    fn convert(self): OuterErr { OuterErr { holder: Some(self) } }\n}\nfn make_escaped(): Result[OuterErr, Int] {\n    arena a budget 1024 {\n        try {\n            let e = InnerErr.new_in(a, c: 77, x: 1);\n            let r: Result[InnerErr, Int] = Err(e);\n            let v = r?;\n            Ok(v)\n        }\n    }\n}\npub fn main() { discard make_escaped(); }\n",
        ],
    },
    // ----- R-REG-3 (E0203): a region missing from the signature -----
    Case {
        rule: "R-REG-3",
        code: "E0203",
        ok: "struct Tree { x: Int }\nfn sum(t: borrow Tree): Int { t.x }\npub fn main() {\n    arena a {\n        let t = Tree.new_in(a, x: 2);\n        print(sum(t));\n    }\n}\n",
        mutants: &[
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\nfn leak(n: Int): Tree@a {\n    Tree.new_in(a, x: n)\n}\npub fn main() {}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\nfn build(a: arena, n: Int): Tree {\n    Tree.new_in(a, x: n)\n}\npub fn main() {}\n",
            "struct Tree { x: Int }\nfn sum(t: Tree): Int { t.x }\nfn build(a: arena, n: Int): Tree@b {\n    Tree.new_in(a, x: n)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-BYT-1 (E0113): a mutating Bytes builtin on a buffer that is not a var or unique parameter -----
    Case {
        rule: "R-BYT-1",
        code: "E0113",
        ok: "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 1);\n}\n",
        mutants: &[
            "pub fn main() {\n    let b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 1);\n}\n",
            "fn f(b: borrow Bytes) {\n    bytes_set(b, 0, 1);\n}\npub fn main() {}\n",
            "fn f() {\n    bytes_put_be(bytes_new(4), 0, 2, 1);\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-SCP-1 (E1301): a join handle joined twice -----
    Case {
        rule: "R-SCP-1",
        code: "E1301",
        ok: "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] with Spawn, Suspend {\n    let h = spawn child();\n    let r = h.join()?;\n    Ok(r)\n}\npub fn main() with Spawn, Suspend {\n    discard work();\n}\n",
        mutants: &[
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] with Spawn, Suspend {\n    let h = spawn child();\n    let a = h.join()?;\n    let b = h.join()?;\n    Ok(a + b)\n}\npub fn main() with Spawn, Suspend {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] with Spawn, Suspend {\n    let h = spawn child();\n    let r = h.join()?;\n    let s = h.join();\n    Ok(r)\n}\npub fn main() with Spawn, Suspend {\n    discard work();\n}\n",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn child(): Result[ParseError, Int] {\n    Ok(1)\n}\npub fn work(): Result[ParseError, Int] with Spawn, Suspend {\n    let h = spawn child();\n    let r = h.join()?;\n    discard h.join()?;\n    Ok(r)\n}\npub fn main() with Spawn, Suspend {\n    discard work();\n}\n",
        ],
    },
    // ----- R-SCP-2 (E1302): race branches differ in type -----
    Case {
        rule: "R-SCP-2",
        code: "E1302",
        ok: "fn slow(): Int with Suspend {\n    yield();\n    1\n}\nfn fast(): Int {\n    2\n}\npub fn go(): Int with Spawn, Suspend {\n    race(slow, fast)\n}\npub fn main() with Spawn, Suspend {\n    print(go());\n}\n",
        mutants: &[
            "fn slow(): Int with Suspend {\n    yield();\n    1\n}\nfn fast(): Str {\n    \"a\"\n}\npub fn go(): Int with Spawn, Suspend {\n    race(slow, fast)\n}\npub fn main() with Spawn, Suspend {\n    print(go());\n}\n",
            "fn slow(): Int with Suspend {\n    yield();\n    1\n}\nfn fast(): Bool {\n    true\n}\npub fn go(): Int with Spawn, Suspend {\n    race(slow, fast)\n}\npub fn main() with Spawn, Suspend {\n    print(go());\n}\n",
            "fn slow(): Str with Suspend {\n    yield();\n    \"s\"\n}\nfn fast(): Int {\n    2\n}\npub fn go(): Int with Spawn, Suspend {\n    race(slow, fast)\n}\npub fn main() with Spawn, Suspend {\n    print(go());\n}\n",
        ],
    },
    // ----- R-CHN-3 (E1203): a receiver end cloned -----
    Case {
        rule: "R-CHN-3",
        code: "E1203",
        ok: "fn consume(rx: Receiver[Int]): Int with Suspend {\n    recv(rx)\n}\npub fn pass(rx: Receiver[Int], tx: Sender[Int]): Int with Suspend {\n    let tx2 = tx.clone();\n    consume(rx)\n}\n",
        mutants: &[
            "pub fn copy(rx: Receiver[Int]): Receiver[Int] {\n    rx.clone()\n}\n",
            "fn consume(rx: Receiver[Int]): Int with Suspend {\n    recv(rx)\n}\npub fn pass(rx: Receiver[Int]): Int with Suspend {\n    let rx2 = rx.clone();\n    consume(rx)\n}\n",
            "fn consume(rx: Receiver[Int]): Int with Suspend {\n    recv(rx)\n}\npub fn pass(rx: Receiver[Int]): Int with Suspend {\n    consume(rx.clone())\n}\n",
        ],
    },
    // ----- R-VAR-3 (E0113): a `var` argument that is not a bare var binding or var parameter -----
    Case {
        rule: "R-VAR-3",
        code: "E0113",
        ok: "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() {\n    var b = bytes_new(1);\n    fill(b);\n    print(bytes_get(b, 0));\n}\n",
        mutants: &[
            "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() {\n    fill(bytes_new(1));\n}\n",
            "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\nfn through(q: borrow Bytes) {\n    fill(q);\n}\npub fn main() {}\n",
            "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\nfn through(q: unique Bytes) {\n    fill(q);\n}\npub fn main() {}\n",
            "unique type H { b: Bytes }\nfn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() {\n    var h = H{b: bytes_new(1)};\n    fill(h.b);\n}\n",
            "struct CellErr { c: Cell[Int], x: Int }\nimpl Error for CellErr { code: \"E_CELL\", retryable: false, personal: false }\nfn set_err(var target: CellErr, next: CellErr) { target = next; }\npub fn main() {}\n",
        ],
    },
    // ----- R-VAR-3 (E0103): a var parameter stored, returned, sent, let-bound, passed as unique or spawned -----
    Case {
        rule: "R-VAR-3b",
        code: "E0103",
        ok: "fn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\nfn outer(p: var Bytes) {\n    fill(p);\n}\npub fn main() {\n    var b = bytes_new(1);\n    outer(b);\n}\n",
        mutants: &[
            "fn back(p: var Bytes): Bytes {\n    p\n}\npub fn main() {}\n",
            "fn keep(p: var Bytes, ch: Channel[Bytes]) with Suspend {\n    discard send(ch, p);\n}\npub fn main() {}\n",
            "fn eat(b: unique Bytes) {\n    print(bytes_len(b));\n}\nfn give(p: var Bytes) {\n    eat(p);\n}\npub fn main() {}\n",
            "fn child(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() with Spawn {\n    var x = bytes_new(1);\n    let h = spawn child(x);\n}\n",
            "fn alias(p: var Bytes) {\n    let q = p;\n    print(bytes_len(q));\n}\npub fn main() {}\n",
            // A `var` parameter of a plain struct type escapes the same way (DECISIONS 106.3 V3: R-VAR-3 covers struct roots,
            // tests var_param_20 to 23). The rule programs are prototype/tests/testing/compile/rules/var_param_2{0,1,2,3}_fail_struct_*.cm.
            "struct Task { prio: Int }\nfn k(t: var Task): Task {\n    t\n}\npub fn main() {\n    var x = Task { prio: 1 };\n    let y = k(x);\n}\n",
            "struct Task { prio: Int }\nfn k(t: var Task) {\n    let q = t;\n    t.prio = 2;\n}\npub fn main() {\n    var x = Task { prio: 1 };\n    k(x);\n}\n",
            "struct Task { prio: Int }\nstruct Pair { a: Task, b: Task }\nfn k(t: var Task): Int {\n    let p = Pair { a: t, b: t };\n    p.a.prio\n}\npub fn main() {\n    var x = Task { prio: 1 };\n    print(k(x));\n}\n",
            "struct Task { prio: Int }\nfn k(t: var Task, ch: Channel[Task]) with Suspend {\n    discard send(ch, t);\n}\npub fn main() {}\n",
            // A `var` parameter of a plain scalar type captured by an escaping closure (B-2564). R-VAR-3 refuses every `var`
            // parameter that escapes, with no exception for plain types (DECISIONS 106.3 V3); the body reads `n` and never
            // writes it, so R-VAR-2 (a mutated capture of an escaping closure) does not apply. The closure lives in a generic
            // function that is never instantiated: the check as written must refuse the capture on its own.
            "fn keep[A](n: var Int, x: A): fn(): Int {\n    () => n + 1\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-VAR-4 (E0118): the root of a mutating call or a move is named, borrowed or read other than as a pure scalar read in another argument -----
    Case {
        rule: "R-VAR-4",
        code: "E0118",
        ok: "fn fill(p: var Bytes, n: Int) {\n    bytes_set(p, 0, 1);\n    print(n);\n}\npub fn main() {\n    var b = bytes_new(4);\n    let n = bytes_len(b);\n    fill(b, n);\n}\n",
        mutants: &[
            "fn dup(b: borrow Bytes): Bytes {\n    bytes_new(1)\n}\nfn two(p: var Bytes, q: Bytes) { }\npub fn main() {\n    var b = bytes_new(4);\n    two(b, dup(b));\n}\n",
            "fn n(b: borrow Bytes): Int {\n    bytes_len(b)\n}\nfn fill(p: var Bytes, k: Int) { }\npub fn main() {\n    var b = bytes_new(4);\n    fill(b, n(b));\n}\n",
            "fn fill(p: var Bytes, k: Int) { }\npub fn main() {\n    var b = bytes_new(4);\n    fill(b, { bytes_set(b, 0, 1); 1 });\n}\n",
            "fn two(p: var Bytes, q: borrow Bytes) {\n    bytes_set(p, 0, bytes_get(q, 0));\n}\npub fn main() {\n    var b = bytes_new(4);\n    two(b, b);\n}\n",
            "fn eat2(a: unique Bytes, n: Int) {\n    print(bytes_len(a) + n);\n}\npub fn main() {\n    let b = bytes_new(4);\n    eat2(b, bytes_len(b));\n}\n",
            "pub fn main() {\n    var b = bytes_with_cap(4);\n    bytes_push_copy(b, b, 0, 0);\n}\n",
            "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\nfn two(p: var Bytes, q: borrow Bytes) { }\npub fn main() {\n    var b = bytes_new(4);\n    two(b, head(b));\n}\n",
        ],
    },
    // ----- R-VAR-4 (E0118): the root mutated or moved while an in-scope `let` borrows from it -----
    Case {
        rule: "R-VAR-4b",
        code: "E0118",
        ok: "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\npub fn main() {\n    var b = bytes_new(4);\n    if true {\n        let h = head(b);\n        print(bytes_get(h, 0));\n    }\n    bytes_set(b, 0, 1);\n}\n",
        mutants: &[
            "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\npub fn main() {\n    var b = bytes_new(4);\n    let h = head(b);\n    bytes_set(b, 0, 1);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\nfn eat(b: unique Bytes) {\n    print(bytes_len(b));\n}\npub fn main() {\n    let b = bytes_new(4);\n    let h = head(b);\n    eat(b);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\nfn fill(p: var Bytes) {\n    bytes_set(p, 0, 1);\n}\npub fn main() {\n    var b = bytes_new(4);\n    let h = head(b);\n    fill(b);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow Bytes): borrow[b] Bytes {\n    b\n}\npub fn main() {\n    var b = bytes_with_cap(4);\n    let h = head(b);\n    bytes_push_be(b, 1, 1);\n    print(bytes_get(h, 0));\n}\n",
        ],
    },
    // ----- R-VAR-4 (E0118), lane 010 BUG-2: the root assigned, field-assigned, sent, returned, spawned or destructured while a `let` borrows it -----
    Case {
        rule: "R-VAR-4c",
        code: "E0118",
        ok: "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var b = bytes_new(8);\n    if true {\n        let h = head(b);\n        print(bytes_get(h, 0));\n    }\n    b = bytes_new(8);\n    print(bytes_get(b, 0));\n}\n",
        mutants: &[
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var b = bytes_new(8);\n    let h = head(b);\n    b = bytes_new(8);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\nunique type R { buf: Bytes }\npub fn main() {\n    let r: unique R = R{buf: bytes_new(8)};\n    let h = head(r.buf);\n    r.buf = bytes_new(8);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\npub fn main() with Spawn, Suspend {\n    let ch = channel(1, Block);\n    var b = bytes_new(8);\n    let h = head(b);\n    discard send(ch, b);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\nfn g(): Bytes {\n    var b = bytes_new(8);\n    let h = head(b);\n    let r = b;\n    print(bytes_get(h, 0));\n    r\n}\npub fn main() {}\n",
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\nfn use_it(b: unique Bytes) with Suspend {\n    print(bytes_len(b));\n}\npub fn main() with Spawn {\n    var b = bytes_new(8);\n    let h = head(b);\n    let t = spawn use_it(b);\n    print(bytes_get(h, 0));\n}\n",
            "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\nunique type R { buf: Bytes }\npub fn main() {\n    let r: unique R = R{buf: bytes_new(8)};\n    let h = head(r.buf);\n    let R{buf} = r;\n    print(bytes_get(h, 0));\n}\n",
        ],
    },
    // ----- R-VAR-4d (E0118), lane 027: a `let` borrow blocks until its last use, on every path (loops, calls, branches) -----
    Case {
        rule: "R-VAR-4d",
        code: "E0118",
        ok: "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(f(s));\n    bytes_clear(b);\n    var i = 0;\n    while i < 2 {\n        let t = slice(b, 0, 1);\n        print(f(t));\n        b = bytes_new(8);\n        i = i + 1;\n    }\n    print(pass(slice(b, 0, 1), 2));\n}\n",
        mutants: &[
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while i < 2 { b = bytes_new(8);\n    i = i + 1;\n    if i > 1 { print(f(s));\n    } }\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    let t = { s };\n    bytes_clear(b);\n    print(f(t));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    let t = if true { s } else { s };\n    bytes_clear(b);\n    print(f(t));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    bytes_clear(b);\n    print(pass(s, 1));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(eat(b));\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(pass(s, two(slice(b, 0, 1), b)));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while true { print(f(s));\n    if i > 0 { break;\n    } bytes_clear(b);\n    i = i + 1;\n    }\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while i < 3 { i = i + 1;\n    bytes_clear(b);\n    if i == 1 { continue;\n    } print(f(s));\n    }\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    { let u = slice(b, 0, 2);\n    print(f(u));\n    } bytes_clear(b);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while i < 2 { print(f(s));\n    bytes_clear(b);\n    i = i + 1;\n    }\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(two(s, b));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(twom(s, b));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    print(pass(s, { bytes_clear(b);\n    1 }));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    if true { bytes_clear(b);\n    } print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    { bytes_clear(b);\n    } print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 6);\n    let t = slice(s, 0, 2);\n    print(f(s));\n    bytes_clear(b);\n    print(f(t));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while i < f(s) { bytes_clear(b);\n    i = i + 1;\n    }\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes): Int { bytes_len(b) }\nfn two(s: borrow Bytes, b: var Bytes): Int { bytes_clear(b); bytes_len(s) }\nfn twom(s: borrow Bytes, b: Bytes): Int { bytes_len(s) + bytes_len(b) }\nfn pass(s: borrow Bytes, n: Int): Int { bytes_len(s) + n }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    var i = 0;\n    while i < 2 { var j = 0;\n    print(f(s));\n    while j < 2 { b = bytes_new(8);\n    j = j + 1;\n    } i = i + 1;\n    }\n}\n",
        ],
    },
    // ----- R-OWN-6 (E0106), lane 010 step 2: `own` of a borrowed Bytes would share the owner's buffer -----
    Case {
        rule: "R-OWN-6c",
        code: "E0106",
        ok: "fn take(b: unique Bytes): Int {\n    let o = own(b);\n    bytes_len(o)\n}\npub fn main() {\n    print(take(bytes_new(4)));\n}\n",
        mutants: &[
            "fn take(b: borrow Bytes): Int {\n    let o = own(b);\n    bytes_len(o)\n}\npub fn main() {\n    print(take(bytes_new(4)));\n}\n",
            "fn eat(b: unique Bytes): Int { bytes_len(b) }\nfn take(b: borrow Bytes): Int {\n    eat(own(b))\n}\npub fn main() {\n    print(take(bytes_new(4)));\n}\n",
            "fn take(b: borrow Bytes): Bytes {\n    own(b)\n}\npub fn main() {\n    let x = take(bytes_new(4));\n    print(bytes_len(x));\n}\n",
            "fn take(b: borrow Bytes): Int {\n    var v: Bytes = bytes_new(1);\n    v = own(b);\n    bytes_len(v)\n}\npub fn main() {\n    print(take(bytes_new(4)));\n}\n",
        ],
    },
    // ----- R-MAT-3 (E0115), lane 010 step 3: a match never binds a Bytes payload -----
    Case {
        rule: "R-MAT-3b",
        code: "E0115",
        ok: "pub fn main() with Spawn, Suspend {\n    let ch = channel(1, Block);\n    match send(ch, 1) {\n        Ok(u) => print(1),\n        Err(e) => print(0),\n    }\n}\n",
        mutants: &[
            "fn pump(ch: Channel[Bytes]) with Suspend {\n    match recv(ch) {\n        Ok(b) => print(bytes_len(b)),\n        Err(e) => print(0),\n    }\n}\npub fn main() {}\n",
            "pub fn main() {\n    var b = bytes_new(2);\n    match b {\n        x => print(bytes_len(x)),\n    }\n}\n",
            "fn pump(ch: Channel[Bytes]) with Suspend {\n    match recv(ch) {\n        b => print(bytes_len(b)),\n    }\n}\npub fn main() {}\n",
            "pub fn main() {\n    let b = bytes_new(2);\n    match b {\n        _ => print(1),\n    }\n}\n",
        ],
    },
    // ----- R-OWN-10 (E0109), lane 010 step 3: no enum or struct carries a Bytes payload that a match could bind -----
    Case {
        rule: "R-OWN-10b",
        code: "E0109",
        ok: "enum Opt { Some(Int), None }\npub fn main() {\n    match Opt::Some(1) {\n        Opt::Some(v) => print(v),\n        Opt::None => print(0),\n    }\n}\n",
        mutants: &[
            "enum Opt { Some(Bytes), None }\npub fn main() {}\n",
            "enum Opt { Some(unique Bytes), None }\npub fn main() {}\n",
            "struct S { b: Bytes }\npub fn main() {}\n",
            "enum E { A(Int), B(Bytes, Int) }\npub fn main() {}\n",
        ],
    },
    // ----- R-LOP-3 (E0114): a var moved in a loop without an assignment on every path to the back-edge -----
    Case {
        rule: "R-LOP-3b",
        code: "E0114",
        ok: "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\npub fn main() {\n    var aux = bytes_new(8);\n    var i = 0;\n    while i < 3 {\n        keep(aux);\n        aux = bytes_new(8);\n        i = i + 1;\n    }\n    keep(aux);\n}\n",
        mutants: &[
            "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\npub fn main() {\n    var aux = bytes_new(8);\n    var i = 0;\n    while i < 3 {\n        keep(aux);\n        i = i + 1;\n    }\n}\n",
            "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\npub fn main() {\n    var aux = bytes_new(8);\n    var i = 0;\n    while i < 3 {\n        keep(aux);\n        if i > 0 {\n            aux = bytes_new(8);\n        }\n        i = i + 1;\n    }\n}\n",
            "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\npub fn main() {\n    var aux = bytes_new(8);\n    var i = 0;\n    while i < 3 {\n        keep(aux);\n        i = i + 1;\n        if i == 2 {\n            continue;\n        }\n        aux = bytes_new(8);\n    }\n}\n",
            "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\npub fn main() {\n    var aux = bytes_new(8);\n    var i = 0;\n    while i < 3 {\n        aux = bytes_new(8);\n        keep(aux);\n        i = i + 1;\n    }\n}\n",
            "fn keep(b: unique Bytes) {\n    bytes_set(b, 0, 7);\n}\nfn run(q: unique Bytes) {\n    var i = 0;\n    while i < 3 {\n        keep(q);\n        i = i + 1;\n    }\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-BYT-1 (E0113): the other mutating builtins on a buffer that is not a var, var parameter or unique parameter -----
    Case {
        rule: "R-BYT-1b",
        code: "E0113",
        ok: "fn fill(b: unique Bytes): unique Bytes {\n    bytes_set(b, 0, 7);\n    bytes_put_be(b, 1, 2, 258);\n    b\n}\npub fn main() {\n    print(bytes_len(fill(bytes_new(4))));\n}\n",
        mutants: &[
            "pub fn main() {\n    let b = bytes_new(4);\n    bytes_set(b, 0, 7);\n}\n",
            "fn f(b: borrow Bytes) {\n    bytes_put_be(b, 1, 2, 258);\n}\npub fn main() {}\n",
            "pub fn main() {\n    let b = bytes_new(4);\n    let c = bytes_new(4);\n    bytes_copy(b, 0, c, 0, 2);\n}\n",
            "unique type H { b: Bytes }\npub fn main() {\n    var h = H{b: bytes_new(4)};\n    bytes_set(h.b, 0, 1);\n}\n",
            "fn f(): Bytes {\n    bytes_set(bytes_new(4), 0, 1);\n    bytes_new(1)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-BYT-10 (E0113): the growing and clearing builtins on a buffer that is not changed in place -----
    Case {
        rule: "R-BYT-10",
        code: "E0113",
        ok: "fn grow(b: unique Bytes): unique Bytes {\n    bytes_push_be(b, 1, 7);\n    b\n}\npub fn main() {\n    var b = bytes_with_cap(2);\n    bytes_push_be(b, 2, 258);\n    bytes_clear(b);\n    print(bytes_cap(grow(b)));\n}\n",
        mutants: &[
            "pub fn main() {\n    let b = bytes_with_cap(4);\n    bytes_push_be(b, 1, 1);\n}\n",
            "pub fn main() {\n    let b = bytes_new(4);\n    bytes_clear(b);\n}\n",
            "fn f(b: borrow Bytes) {\n    bytes_push_be(b, 1, 1);\n}\npub fn main() {}\n",
            "fn f(b: borrow Bytes) {\n    bytes_clear(b);\n}\npub fn main() {}\n",
            "pub fn main() {\n    let b = bytes_with_cap(4);\n    var c = bytes_new(2);\n    bytes_push_copy(b, c, 0, 2);\n}\n",
            "fn f() {\n    bytes_push_be(bytes_with_cap(4), 1, 1);\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-SLC-1 (E0118), lane 011: every way to change, move or reassign the root while a slice of it is in scope -----
    Case {
        rule: "R-SLC-1a",
        code: "E0118",
        ok: "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_with_cap(8);\n    bytes_push_be(b, 4, 0);\n    if true {\n        let s = slice(b, 0, 4);\n        print(f(s));\n    }\n    bytes_push_be(b, 4, 0);\n    bytes_clear(b);\n    b = bytes_new(8);\n    eat(b);\n}\n",
        mutants: &[
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_with_cap(8);\n    bytes_push_be(b, 4, 0);\n    let s = slice(b, 0, 4);\n    bytes_push_be(b, 4, 0);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    bytes_clear(b);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    bytes_put_be(b, 0, 4, 7);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    eat(b);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() with Suspend {\n    let ch = channel(2, Block);\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    discard send(ch, b);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    b = bytes_new(8);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    fill(b);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    let r: unique R = R{buf: bytes_new(8)};\n    let s = slice(r.buf, 0, 4);\n    r.buf = bytes_new(8);\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    let r: unique R = R{buf: bytes_new(8)};\n    let s = slice(r.buf, 0, 4);\n    let R{buf} = r;\n    print(f(s));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\nfn g(): Bytes {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    let r = b;\n    print(f(s));\n    r\n}\npub fn main() {}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 6);\n    let t = slice(s, 1, 2);\n    b = bytes_new(8);\n    print(f(t));\n}\n",
            "fn f(s: borrow Bytes): Int { bytes_len(s) }\nfn eat(b: Bytes) {}\nfn fill(b: var Bytes) { bytes_clear(b); }\nunique type R { buf: Bytes }\npub fn main() {\n    var b = bytes_new(16);\n    bytes_copy(b, 0, slice(b, 8, 4), 0, 4);\n}\n",
        ],
    },
    // ----- R-SLC-1 (E0105, E0104): a slice is never stored and never returned without a named source -----
    Case {
        rule: "R-SLC-1b",
        code: "E0105",
        ok: "fn f(s: Slice): Int { bytes_len(s) }\npub fn main() {\n    var b = bytes_new(8);\n    print(f(slice(b, 0, 4)));\n}\n",
        mutants: &[
            "struct H { s: Slice }\npub fn main() {}\n",
            "unique type H { s: Slice }\npub fn main() {}\n",
            "fn f(x: Channel[Slice]) {}\npub fn main() {}\n",
        ],
    },
    Case {
        rule: "R-SLC-1c",
        code: "E0104",
        ok: "fn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\npub fn main() {\n    var b = bytes_new(8);\n    print(bytes_len(keep(b)));\n}\n",
        mutants: &[
            "fn keep(b: borrow Bytes): Slice { slice(b, 0, 4) }\npub fn main() {}\n",
            "pub fn main() {\n    let s = slice(bytes_new(8), 0, 4);\n    print(bytes_len(s));\n}\n",
            "fn keep(b: borrow Bytes): borrow[c] Slice { slice(b, 0, 4) }\npub fn main() {}\n",
        ],
    },
    // ----- B1 (E0104), Fable F3: a borrow of a block-local is never the block's value -----
    Case {
        rule: "R-SLC-1d",
        code: "E0104",
        ok: "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var o = bytes_new(8);\n    let s = { var b = bytes_new(8); print(bytes_len(b)); slice(o, 0, 4) };\n    let t = if true { var b = bytes_new(8); print(bytes_len(b)); h(o) } else { h(o) };\n    print(bytes_len(s), bytes_len(t));\n}\n",
        mutants: &[
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = { var b = bytes_new(8); slice(b, 0, 4) };\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var o = bytes_new(8);\n    let s = if true { var b = bytes_new(8); slice(b, 0, 4) } else { slice(o, 0, 4) };\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var o = bytes_new(8);\n    let k = Shape::Dot;\n    let s = match k { Shape::Dot => { var b = bytes_new(8); slice(b, 0, 4) }, Shape::Ring(_) => slice(o, 0, 4) };\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = arena a { var b = bytes_new_in(a, 8); keep(b) };\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = { var b = bytes_new(8); h(b) };\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var b = bytes_new(8);\n    let s = { var b = bytes_new(8); slice(b, 0, 4) };\n    print(bytes_len(s), bytes_len(b));\n}\n",
        ],
    },
    // ----- B2 (E0104), Fable F3: a `borrow[p]` call of a temporary -----
    Case {
        rule: "R-SLC-1e",
        code: "E0104",
        ok: "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var b = bytes_new(8);\n    let s = keep(b);\n    let t = slice(keep(b), 0, 2);\n    let u = h(h(b));\n    print(bytes_len(s), bytes_len(t), bytes_len(u));\n}\n",
        mutants: &[
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = keep(bytes_new(8));\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = slice(keep(bytes_new(8)), 0, 2);\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = h(bytes_new(8));\n    print(bytes_len(s));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    print(bytes_len(h(h(bytes_new(8)))));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    print(bytes_len(keep(bytes_with_cap(8))));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    let s = h(slice(bytes_new(8), 0, 2));\n    print(bytes_len(s));\n}\n",
        ],
    },
    // ----- Lane 012 step 0 (E0104): the temporary predicate is structural, a block or `if` value is a temporary -----
    Case {
        rule: "R-SLC-1f",
        code: "E0104",
        ok: "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    var b = bytes_new(8);\n    let t = h(b);\n    print(bytes_len(t));\n}\n",
        mutants: &[
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    print(bytes_len(h({ var b = bytes_new(8); b })));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    print(bytes_len(h(if true { bytes_new(8) } else { bytes_new(4) })));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\nunique type R { buf: Bytes, k: Int }\nfn mk(): R { R { buf: bytes_new(8), k: 1 } }\npub fn main() {\n    print(bytes_len(h(mk().buf)));\n}\n",
            "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\nunique type R { buf: Bytes, k: Int }\npub fn main() {\n    print(bytes_len(h(R { buf: bytes_new(8), k: 1 }.buf)));\n}\n",
        ],
    },
    // ----- R-SLC-2 (E0113): a slice is read-only -----
    Case {
        rule: "R-SLC-2a",
        code: "E0113",
        ok: "pub fn main() {\n    var b = bytes_new(8);\n    if true {\n        let s = slice(b, 0, 4);\n        print(bytes_get_be(s, 0, 1));\n    }\n    bytes_put_be(b, 0, 1, 1);\n}\n",
        mutants: &[
            "pub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    bytes_put_be(s, 0, 1, 1);\n}\n",
            "pub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 0, 4);\n    bytes_clear(s);\n}\n",
            "fn w(s: borrow Bytes) { bytes_set(s, 0, 1); }\npub fn main() {}\n",
        ],
    },
    // ----- B3 (E0113), Fable F3: `bytes_cap` takes an owned name, not a borrow or slice -----
    Case {
        rule: "R-SLC-2b",
        code: "E0113",
        ok: "enum Shape { Dot, Ring(Int) }\nfn keep(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 4) }\nfn h(b: borrow Bytes): borrow[b] Bytes { b }\nfn cv(v: var Bytes): Int { bytes_cap(v) }\npub fn main() {\n    var b = bytes_new(8);\n    print(bytes_cap(b), cv(b));\n}\n",
        mutants: &[
            "pub fn main() {\n    var b = bytes_new(8);\n    let s = slice(b, 3, 2);\n    print(bytes_cap(s));\n}\n",
            "pub fn main() {\n    var b = bytes_new(8);\n    print(bytes_cap(slice(b, 0, 4)));\n}\n",
            "fn c(s: borrow Bytes): Int { bytes_cap(s) }\npub fn main() {}\n",
        ],
    },
    // ----- Lane 044. R-FLT-1 (E1401): a Float and a whole number do not mix -----
    Case {
        rule: "R-FLT-1",
        code: "E1401",
        ok: "fn main() {\n    let n = 3;\n    let x: Float = 2.5;\n    print(float(n) + x, to_int(x) + n, x + 1);\n}\n",
        mutants: &[
            "fn main() {\n    let n = 3;\n    let x: Float = 2.5;\n    print(n + x);\n}\n",
            "fn main() {\n    let n = 3;\n    let x: Float = 2.5;\n    print(to_int(x) + x);\n}\n",
            "fn main() {\n    let n: Int = 2.5;\n    print(n);\n}\n",
            "fn f(n: Int): Int { n }\nfn main() {\n    let x: Float = 2.5;\n    print(f(x));\n}\n",
            "fn main() {\n    var t = 0;\n    t = t + 0.5;\n    print(t);\n}\n",
            "fn main() {\n    print(float(2.5));\n}\n",
        ],
    },
    // ----- R-FLT-2 (E1401): whole-number operators and number patterns do not apply to a Float -----
    Case {
        rule: "R-FLT-2",
        code: "E1401",
        ok: "fn main() {\n    let a = 7;\n    print(a % 2, a & 3, a << 1, ~a);\n}\n",
        mutants: &[
            "fn main() {\n    let a = 7.5;\n    print(a % 2.0);\n}\n",
            "fn main() {\n    let a = 7.5;\n    print(a & 3.0);\n}\n",
            "fn main() {\n    let a = 7.5;\n    print(a << 1);\n}\n",
            "fn main() {\n    let a = 7.5;\n    print(~a);\n}\n",
            "fn main() {\n    let a = 7.5;\n    print(match a { 7 => 1, _ => 0 });\n}\n",
        ],
    },
    // ----- R-TXT-1 (E1401): `+` joins two Strs; nothing else is defined on Str -----
    Case {
        rule: "R-TXT-1",
        code: "E1401",
        ok: "fn main() {\n    let s = \"a\" + \"b\";\n    print(s, len(s));\n}\n",
        mutants: &[
            "fn main() {\n    print(\"a\" + 1);\n}\n",
            "fn main() {\n    print(1 + \"a\");\n}\n",
            "fn main() {\n    print(\"a\" - \"b\");\n}\n",
            "fn main() {\n    print(\"a\" * 2);\n}\n",
            "fn main() {\n    print(len(5));\n}\n",
        ],
    },
    // ----- R-MAT-8 (E1407): numbers and text need a last `_`; a Bool needs both cases -----
    Case {
        rule: "R-MAT-8",
        code: "E1407",
        ok: "fn f(n: Int): Int {\n    match n {\n        0 => 1,\n        _ => 2,\n    }\n}\nfn g(b: Bool): Int {\n    match b {\n        true => 1,\n        false => 0,\n    }\n}\nfn main() {\n    print(f(0), g(true));\n}\n",
        mutants: &[
            "fn f(n: Int): Int {\n    match n {\n        0 => 1,\n        1 => 2,\n    }\n}\nfn main() {}\n",
            "fn f(s: Str): Int {\n    match s {\n        \"a\" => 1,\n    }\n}\nfn main() {}\n",
            "fn g(b: Bool): Int {\n    match b {\n        true => 1,\n    }\n}\nfn main() {}\n",
            "fn g(b: Bool): Int {\n    match b {\n        false => 1,\n    }\n}\nfn main() {}\n",
        ],
    },
    // ----- R-MAT-9 (E1408): a repeated literal, or an arm after a catch-all -----
    Case {
        rule: "R-MAT-9",
        code: "E1408",
        ok: "fn f(n: Int): Int {\n    match n {\n        0 => 1,\n        1 => 2,\n        _ => 3,\n    }\n}\nfn main() {\n    print(f(1));\n}\n",
        mutants: &[
            "fn f(n: Int): Int {\n    match n {\n        0 => 1,\n        0 => 2,\n        _ => 3,\n    }\n}\nfn main() {}\n",
            "fn f(n: Int): Int {\n    match n {\n        _ => 3,\n        0 => 1,\n    }\n}\nfn main() {}\n",
            "fn f(s: Str): Int {\n    match s {\n        \"a\" => 1,\n        \"a\" => 2,\n        _ => 3,\n    }\n}\nfn main() {}\n",
            "fn g(b: Bool): Int {\n    match b {\n        true => 1,\n        true => 2,\n        false => 0,\n    }\n}\nfn main() {}\n",
        ],
    },
    // ----- R-FNX-1 (E1415): the return type of `fn f(x) = e;` must be findable -----
    Case {
        rule: "R-FNX-1",
        code: "E1415",
        ok: "fn double(x: Int) = x * 2;\nfn fact(n: Int): Int = if n <= 1 { 1 } else { n * fact(n - 1) };\nfn main() {\n    print(double(4), fact(5));\n}\n",
        mutants: &[
            "fn f() = f();\nfn main() {}\n",
            "fn f(n: Int) = g(n);\nfn g(n: Int) = f(n);\nfn main() {}\n",
            "fn f(n: Int) = if n > 0 { f(n - 1) } else { f(n + 1) };\nfn main() {}\n",
        ],
    },
    // ----- R-MAT-3 (E0102), lane 038: a match (or an `is` binder, or `?`) consumes the name it takes apart -----
    Case {
        rule: "R-MAT-3c",
        code: "E0102",
        ok: mv!("pub fn main() {\n    let r = mk(1);\n    match r {\n        Ok(b) => print(bytes_len(b)),\n        Err(_) => print(0),\n    }\n}\n"),
        mutants: &[
            mv!("pub fn main() {\n    let r = mk(1);\n    match r {\n        Ok(b) => print(bytes_len(b)),\n        Err(_) => print(0),\n    }\n    match r {\n        Ok(_) => print(1),\n        Err(_) => print(2),\n    }\n}\n"),
            mv!("pub fn main() {\n    let r = mk(1);\n    let a = r;\n    match r {\n        Ok(b) => print(bytes_len(b)),\n        Err(_) => print(0),\n    }\n    discard a;\n}\n"),
            mv!("pub fn main() {\n    let r = mk(1);\n    if r is Ok(b) { print(bytes_len(b)) }\n    match r {\n        Ok(_) => print(1),\n        Err(_) => print(2),\n    }\n}\n"),
            mv!("fn run(): Result[E1, Int] {\n    let a = mk(3);\n    let x = a?;\n    let y = a?;\n    Ok(bytes_len(x) + bytes_len(y))\n}\npub fn main() { discard run(); }\n"),
            mv!("fn eat(r: Result[E1, Bytes]) { discard r; }\npub fn main() {\n    let r = mk(3);\n    eat(r);\n    eat(r);\n}\n"),
            mv!("pub fn main() {\n    match mk(2) {\n        Ok(b) => {\n            let c = b;\n            print(bytes_len(b));\n        },\n        Err(_) => print(0),\n    }\n}\n"),
        ],
    },
    // ----- R-MAT-3 (E0107), lane 038: a resource inside a Result is closed or moved, never dropped -----
    Case {
        rule: "R-MAT-3d",
        code: "E0107",
        ok: mv!("pub fn main() {\n    match open(1) {\n        Ok(l) => { discard l.close(); },\n        Err(_) => print(0),\n    }\n}\n"),
        mutants: &[
            mv!("pub fn main() {\n    match open(1) {\n        Err(_) => print(0),\n        _ => print(1),\n    }\n}\n"),
            mv!("pub fn main() {\n    match open(1) {\n        Ok(_) => print(1),\n        Err(_) => print(0),\n    }\n}\n"),
            mv!("pub fn main() {\n    match open(1) {\n        Ok(l) => print(1),\n        Err(_) => print(0),\n    }\n}\n"),
            mv!("pub fn main() {\n    match open(1) {\n        Ok(l) => { if l.fd > 3 { discard l.close(); } },\n        Err(_) => print(0),\n    }\n}\n"),
            mv!("pub fn main() {\n    if open(1) is Err(e) { print(0) } else { print(1) }\n}\n"),
            mv!("pub fn main() {\n    discard open(1);\n}\n"),
            mv!("pub fn main() {\n    let r = open(1);\n    print(1);\n}\n"),
            mv!("fn f(c: Bool): Int {\n    let a = open(1);\n    if c { return 1; }\n    match a {\n        Ok(l) => { discard l.close(); 2 },\n        Err(_) => 3,\n    }\n}\npub fn main() { print(f(true)); }\n"),
        ],
    },
    // ----- R-MAT-3 (E0114), lane 038: a name from before a loop is consumed once, not per iteration -----
    Case {
        rule: "R-MAT-3e",
        code: "E0114",
        ok: mv!("pub fn main() {\n    var i = 0;\n    while i < 2 {\n        match mk(i) {\n            Ok(b) => print(bytes_len(b)),\n            Err(_) => print(0),\n        }\n        i = i + 1;\n    }\n}\n"),
        mutants: &[
            mv!("pub fn main() {\n    let r = mk(1);\n    var i = 0;\n    while i < 2 {\n        match r {\n            Ok(b) => print(bytes_len(b)),\n            Err(_) => print(0),\n        }\n        i = i + 1;\n    }\n}\n"),
            mv!("pub fn main() {\n    let r = mk(1);\n    var i = 0;\n    while i < 2 {\n        if r is Ok(b) { print(bytes_len(b)); }\n        i = i + 1;\n    }\n}\n"),
            mv!("fn run(): Result[E1, Int] {\n    let a = mk(2);\n    var i = 0;\n    while i < 2 {\n        let x = a?;\n        i = i + 1;\n    }\n    Ok(1)\n}\npub fn main() { discard run(); }\n"),
        ],
    },
    // ----- R-MAT-3 (E0120), lane 038: a Result that holds a unique payload is not the argument of another Result -----
    Case {
        rule: "R-MAT-3f",
        code: "E0120",
        ok: mv!("fn f(): Result[E1, Bytes] { mk(1) }\npub fn main() { discard f(); }\n"),
        mutants: &[
            mv!("fn f(): Result[E1, Result[E1, Bytes]] { Err(E1::Bad) }\npub fn main() { discard f(); }\n"),
            mv!("fn f(r: Result[E1, Result[E1, Bytes]]) { discard r; }\npub fn main() {}\n"),
            mv!("fn f(): Result[E1, Int] {\n    let r: Result[E1, Result[E1, Bytes]] = Err(E1::Bad);\n    Ok(1)\n}\npub fn main() { discard f(); }\n"),
        ],
    },
    // ----- R-MAT-3 (E0119), lane 038: a Result that owns a Bytes is not held across a suspension in one expression -----
    Case {
        rule: "R-MAT-3g",
        code: "E0119",
        ok: mv!("fn take(r: Result[E1, Bytes], v: Int): Int { match r { Ok(b) => bytes_len(b) + v, Err(_) => v } }\npub fn main() with Spawn, Suspend {\n    let c = channel(1, Block);\n    let r = mk(3);\n    let v = recv(c);\n    print(take(r, v));\n}\n"),
        mutants: &[
            mv!("fn take(r: Result[E1, Bytes], v: Int): Int { match r { Ok(b) => bytes_len(b) + v, Err(_) => v } }\npub fn main() with Spawn, Suspend {\n    let c = channel(1, Block);\n    print(take(mk(3), recv(c)));\n}\n"),
            mv!("fn take(r: Result[E1, Bytes], v: Int): Int { match r { Ok(b) => bytes_len(b) + v, Err(_) => v } }\npub fn main() with Spawn, Suspend {\n    let c = channel(1, Block);\n    let r = mk(3);\n    print(take(r, recv(c)));\n}\n"),
            mv!("fn take(r: Result[E1, Bytes], v: Int): Int { match r { Ok(b) => bytes_len(b) + v, Err(_) => v } }\nfn later(c: Channel[Int]): Int with Suspend { recv(c) }\npub fn main() with Spawn, Suspend {\n    let c = channel(1, Block);\n    print(take(mk(1), later(c)));\n}\n"),
        ],
    },
    // ----- R-MAT-3 (E0115), lane 038: what is still not matched -----
    Case {
        rule: "R-MAT-3h",
        code: "E0115",
        ok: mv!("pub fn main() {\n    match mk(1) {\n        Ok(b) => print(bytes_len(b)),\n        Err(_) => print(0),\n    }\n}\n"),
        mutants: &[
            mv!("fn f(r: Result[E1, Cell[Int]]): Int { match r { Ok(c) => 1, Err(_) => 0 } }\npub fn main() {}\n"),
            mv!("fn w(): Int { 1 }\npub fn main() with Spawn {\n    let h = spawn w();\n    let r = if false { Err(E1::Bad) } else { Ok(h) };\n    match r { Ok(x) => print(1), Err(_) => print(0) }\n}\n"),
            mv!("fn f(r: borrow Result[E1, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(_) => 0 } }\npub fn main() { let r = mk(1); print(f(r)); discard r; }\n"),
            mv!("pub fn main() {\n    let b = bytes_new(2);\n    match b {\n        _ => print(1),\n    }\n}\n"),
            mv!("fn w(): Int { 1 }\npub fn main() with Spawn {\n    let h = spawn w();\n    match h {\n        _ => print(1),\n    }\n}\n"),
        ],
    },
    // ----- R-MAT-3 (E0104), lane 038: a borrow of a payload binder does not leave the arm that binds it -----
    Case {
        rule: "R-MAT-3i",
        code: "E0104",
        ok: mv!("fn len2(b: borrow Bytes): Int { bytes_len(b) }\nfn f(): Int {\n    match mk(3) {\n        Ok(b) => { let s = slice(b, 0, 2); len2(s) + len2(b) },\n        Err(_) => 0,\n    }\n}\npub fn main() { print(f()); }\n"),
        mutants: &[
            mv!("fn f(): Int {\n    let keep = bytes_new(2);\n    let s = match mk(3) { Ok(b) => slice(b, 0, 2), Err(_) => slice(keep, 0, 1) };\n    bytes_len(s)\n}\npub fn main() { print(f()); }\n"),
            mv!("fn f(): Int {\n    let keep = bytes_new(2);\n    let s = if mk(3) is Ok(b) { slice(b, 0, 2) } else { slice(keep, 0, 1) };\n    bytes_len(s)\n}\npub fn main() { print(f()); }\n"),
            mv!("fn first(b: borrow Bytes): borrow[b] Bytes { slice(b, 0, 1) }\nfn f(): Int {\n    let keep = bytes_new(2);\n    let s = match mk(3) { Ok(b) => first(b), Err(_) => first(keep) };\n    bytes_len(s)\n}\npub fn main() { print(f()); }\n"),
            mv!("fn f(): Int {\n    let keep = bytes_new(2);\n    let s = if mk(3) is not Ok(b) { slice(keep, 0, 1) } else { slice(b, 0, 2) };\n    bytes_len(s)\n}\npub fn main() { print(f()); }\n"),
        ],
    },
    // ----- R-TRT-1 (E0601), lane 035 S1: a trait method is called on a type with no impl of the trait -----
    Case {
        rule: "R-TRT-1",
        code: "E0601",
        ok: "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\npub fn main() {\n    let c = Circle{r: 2};\n    print(c.show());\n}\n",
        mutants: &[
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\npub fn main() {\n    let s = Square{side: 2};\n    print(s.show());\n}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\nfn g(s: borrow Square): Int { s.show() }\npub fn main() { print(1); }\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\nfn g(s: Square): Int { s.show() + 1 }\npub fn main() { print(g(Square{side: 1})); }\n",
            // lane 035 review (B5): two traits that both declare `run` and that `S` implements make the call ambiguous.
            "trait Zed {\n    fn run(borrow self): Int;\n}\ntrait Alpha {\n    fn run(borrow self): Int;\n}\nstruct S { n: Int }\nimpl Zed for S {\n    fn run(borrow self): Int { 1 }\n}\nimpl Alpha for S {\n    fn run(borrow self): Int { 2 }\n}\npub fn main() {\n    let s = S{n: 0};\n    print(s.run());\n}\n",
        ],
    },
    // ----- R-TRT-3 (E0603), lane 035 S1: two impls of one trait for one type overlap -----
    Case {
        rule: "R-TRT-3",
        code: "E0603",
        ok: "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\nimpl Show for Square {\n    fn show(borrow self): Int { self.side }\n}\npub fn main() {\n    let c = Circle{r: 2};\n    print(c.show());\n}\n",
        mutants: &[
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\npub fn main() {}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r * 2 }\n}\npub fn main() {\n    let c = Circle{r: 2};\n    print(c.show());\n}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Square { side: Int }\nimpl Show for Square {\n    fn show(borrow self): Int { self.side }\n}\nimpl Show for Square {\n    fn show(borrow self): Int { 0 }\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-8 (E0608), lane 035 S1: an impl matches its trait (same methods, modes and types) -----
    Case {
        rule: "R-TRT-8",
        code: "E0608",
        ok: "trait Show {\n    fn show(borrow self): Int;\n    fn name(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n    fn name(borrow self): Int { 1 }\n}\npub fn main() {\n    let c = Circle{r: 2};\n    print(c.show());\n}\n",
        mutants: &[
            "trait Show {\n    fn show(borrow self): Int;\n    fn name(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n}\npub fn main() {}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Int { self.r }\n    fn grow(borrow self): Int { self.r }\n}\npub fn main() {}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(borrow self): Str { \"c\" }\n}\npub fn main() {}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Show for Circle {\n    fn show(self): Int { self.r }\n}\npub fn main() {}\n",
            // lane 035 review (batch A): an impl that infers its return type is compared with the trait's
            "trait Area {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Area for Circle {\n    fn area(borrow self) = 2.5;\n}\npub fn main() {\n    print(1);\n}\n",
            // lane 035 review (batch A): the impl's borrow result must name the trait's parameter position
            "trait Pick {\n    fn pick(borrow self, b: borrow Bytes, c: borrow Bytes): borrow[b] Bytes;\n}\nstruct P { n: Int }\nimpl Pick for P {\n    fn pick(borrow self, b: borrow Bytes, c: borrow Bytes): borrow[c] Bytes { c }\n}\npub fn main() {\n    print(1);\n}\n",
        ],
    },
    // ----- R-TRT-6 (E0606), lane 035 S3: a `dyn` of a trait with a `Self` outside the receiver or a generic method -----
    Case {
        rule: "R-TRT-6",
        code: "E0606",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nfn size(s: dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    print(size(Circle{r: 2}));\n}\n",
        mutants: &[
            "sealed trait Eq2 {\n    fn eq(borrow self, other: Self): Bool;\n}\nstruct A { x: Int }\nimpl Eq2 for A {\n    fn eq(borrow self, other: Self): Bool { self.x == other.x }\n}\nfn same(a: dyn Eq2): Bool {\n    a.eq(a)\n}\npub fn main() {}\n",
            "sealed trait Shape {\n    fn area[T](borrow self): Int;\n}\nstruct Circle { r: Int }\nfn size(s: dyn Shape): Int {\n    0\n}\npub fn main() {}\n",
            "sealed trait Dup {\n    fn again(borrow self): Self;\n}\nstruct A { x: Int }\nimpl Dup for A {\n    fn again(borrow self): A { A{x: self.x} }\n}\nfn twice(d: dyn Dup): Int {\n    0\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-7 (E0601), B-2307: higher-kinded type parameters (`[F[_]]` and `F[T]`) are rejected -----
    Case {
        rule: "R-TRT-7",
        code: "E0601",
        ok: "fn id[T](x: T): T {\n    x\n}\npub fn main() {\n    print(id(7));\n}\n",
        mutants: &[
            "fn map[F[_]](x: Int): Int {\n    x\n}\npub fn main() {}\n",
            "fn map[F[T]](x: F[T]): Int {\n    0\n}\npub fn main() {}\n",
            "fn map[F](x: F[Int]): Int {\n    0\n}\npub fn main() {}\n",
            "fn map[F](x: Option[F[Int]]): Int {\n    0\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-10 (E0608), lane 035 S3: a sealed trait is implemented only by a nominal type -----
    Case {
        rule: "R-TRT-10",
        code: "E0608",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\npub fn main() {\n    let c = Circle{r: 2};\n    print(c.area());\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nimpl Shape for Int {\n    fn area(borrow self): Int { self }\n}\npub fn main() {}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nimpl Shape for Bool {\n    fn area(borrow self): Int { 1 }\n}\npub fn main() {}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nimpl Shape for Str {\n    fn area(borrow self): Int { 1 }\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-11 (E0612), lane 035 S6: a registry entry matches its function type; keys are distinct integers -----
    Case {
        rule: "R-TRT-11",
        code: "E0612",
        ok: "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nfn fetch(r: borrow Req): Resp { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce, 2 => fetch };\npub fn main() {\n    let r = Req{n: 4};\n    match R.call(2, r) {\n        Some(x) => print(x.v),\n        None => print(0),\n    }\n}\n",
        mutants: &[
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nfn fetch(r: borrow Req): Resp { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce, 1 => fetch };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { \"one\" => produce };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Int { r.n + 1 }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce };\npub fn main() {}\n",
            // lane 035 review (B4, B6): a registry name is used once; its key type and result mode are checked.
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce };\nregistry R: Registry[Int, fn(borrow Req): Resp] { 2 => produce };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry produce: Registry[Int, fn(borrow Req): Resp] { 1 => produce };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Str, fn(borrow Req): Resp] { 1 => produce };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): unique Resp] { 1 => produce };\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-11b (E0301), lane 035 S6: a registry entry's effects are a subset of its function type's effects -----
    Case {
        rule: "R-TRT-11b",
        code: "E0301",
        ok: "struct Req { n: Int }\nstruct Resp { v: Int }\nfn fetch(r: borrow Req): Resp with Net { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp with Net] { 1 => fetch };\npub fn main() with Net {\n    let r = Req{n: 4};\n    match R.call(1, r) {\n        Some(x) => print(x.v),\n        None => print(0),\n    }\n}\n",
        mutants: &[
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn fetch(r: borrow Req): Resp with Net { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => fetch };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn fetch(r: borrow Req): Resp with Net { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp with Disk] { 1 => fetch };\npub fn main() {}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn fetch(r: borrow Req): Resp with Net { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp with Net] { 1 => fetch };\npub fn main() {\n    let r = Req{n: 4};\n    match R.call(1, r) {\n        Some(x) => print(x.v),\n        None => print(0),\n    }\n}\n",
            "struct Req { n: Int }\nstruct Resp { v: Int }\nfn fetch(r: borrow Req): Resp with Net, Disk { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp with Net] { 1 => fetch };\npub fn main() with Net {}\n",
        ],
    },
    // ----- R-TRT-9 (E0601), lane 035 S3: a coercion to `dyn` keeps the mode and refuses a resource -----
    Case {
        rule: "R-TRT-9",
        code: "E0601",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\npub fn main() {\n    let u: unique dyn Shape = Sq{side: 3};\n    print(u.area());\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\npub fn main() {\n    let c = Circle{r: 1};\n    let d: unique dyn Shape = c;\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\npub fn main() {\n    let u = Sq{side: 3};\n    let d: dyn Shape = u;\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\npub fn main() {\n    arena a {\n        let c = Circle.new_in(a, r: 1);\n        let d: dyn Shape = c;\n        print(1);\n    }\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct AppError { code: Int }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\nresource type Link closes AppError { fd: Int, on_unwind(self) deadline 5 {\n    discard self.close();\n} }\nimpl Shape for Link {\n    fn area(borrow self): Int { self.fd }\n}\npub fn main() {\n    let l = Link{fd: 3};\n    let d: dyn Shape = l;\n}\n",
            // lane 035 review (batch A): a `dyn` to `dyn` keeps the mode in both directions
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\npub fn main() {\n    let u: unique dyn Shape = Sq{side: 3};\n    let d: dyn Shape = u;\n    print(d.area());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n    fn grow(unique self): Int { self.r + 1 }\n}\nfn take(u: unique dyn Shape): Int { u.grow() }\npub fn main() {\n    let d: dyn Shape = Circle{r: 1};\n    print(take(d));\n}\n",
        ],
    },
    // ----- R-MAT-2 (E1407), lane 035 S3: a `match` on a sealed `dyn` must list each implementor or end with `_` -----
    Case {
        rule: "R-MAT-2",
        code: "E1407",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nimpl Shape for Square {\n    fn area(borrow self): Int { self.side }\n}\nfn kind(d: dyn Shape): Int {\n    match d {\n        Circle(c) => c.r,\n        Square(s) => s.side,\n    }\n}\npub fn main() {\n    print(kind(Square{side: 4}));\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nimpl Shape for Square {\n    fn area(borrow self): Int { self.side }\n}\nfn kind(d: dyn Shape): Int {\n    match d {\n        Circle(c) => c.r,\n    }\n}\npub fn main() {}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Square { side: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nimpl Shape for Square {\n    fn area(borrow self): Int { self.side }\n}\nfn kind(d: dyn Shape): Int {\n    match d {\n        Square(s) => s.side,\n    }\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-5 (E0605), lane 035 S1 slice 2: a generic body uses only the operations its bounds promise -----
    Case {
        rule: "R-TRT-5",
        code: "E0605",
        ok: "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {\n    print(max(1, 2));\n    print(max(Name{n: 5}, Name{n: 3}).n);\n}\n",
        mutants: &[
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    a + b\n}\npub fn main() {}\n",
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    if a == b { b } else { a }\n}\npub fn main() {}\n",
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {}\n",
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): Int {\n    a.n\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-TRT-5 (E0601), lane 035 review (B3): a generic function or method is called directly; a bound is a user trait -----
    Case {
        rule: "R-TRT-5",
        code: "E0601",
        ok: "trait Show {\n    fn show(borrow self): Int;\n}\nstruct C { r: Int }\nimpl Show for C {\n    fn show(borrow self): Int { self.r }\n}\nfn one[T: Show](x: T): Int {\n    x.show()\n}\nidempotent fn two(): Int { 2 }\npub fn main() {\n    print(one(C{r: 3}));\n    print(retry(two));\n}\n",
        mutants: &[
            "trait Show {\n    fn show(borrow self): Int;\n}\ntrait Mix {\n    fn mix[U: Show](borrow self, u: U): Int;\n}\nstruct C { r: Int }\nimpl Show for C {\n    fn show(borrow self): Int { self.r }\n}\nimpl Mix for C {\n    fn mix[U: Show](borrow self, u: U): Int { self.r + u.show() }\n}\npub fn main() {\n    let c = C{r: 1};\n    print(c.mix(C{r: 2}));\n}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\ntrait Mix {\n    fn mix[U: Show](borrow self, u: U): Int;\n}\nstruct C { r: Int }\nimpl Show for C {\n    fn show(borrow self): Int { self.r }\n}\nimpl Mix for C {\n    fn mix[U: Show](borrow self, u: U): Int { self.r + u.show() }\n}\nfn g[T: Mix](x: T): Int {\n    x.mix(C{r: 2})\n}\npub fn main() {\n    print(g(C{r: 1}));\n}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\nstruct C { r: Int }\nimpl Show for C {\n    fn show(borrow self): Int { self.r }\n}\nfn one[T: Missing](x: T): Int {\n    1\n}\npub fn main() {\n    print(one(C{r: 3}));\n}\n",
        ],
    },
    // ----- R-TRT-1 (E0601), lane 035 S1 slice 2: a generic call needs an impl of every bound for the type argument -----
    Case {
        rule: "R-TRT-1",
        code: "E0601",
        ok: "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {\n    print(max(Name{n: 5}, Name{n: 3}).n);\n}\n",
        mutants: &[
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nstruct Name { n: Int }\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {\n    print(max(Name{n: 5}, Name{n: 3}).n);\n}\n",
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nstruct Plain { p: Int }\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {\n    print(max(Plain{p: 1}, Plain{p: 2}).p);\n}\n",
            "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\npub fn main() {\n    print(max(1, 2));\n    print(max(Name{n: 5}, Name{n: 3}).n);\n    print(max(\"a\", \"b\"));\n}\n",
        ],
    },
    // ----- lane 035b (Opus review fixes) -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "pub fn main() {\n    let k = 1;\n    let n = arena a { let b = if k == 1 { bytes_new_in(a, 8) } else { bytes_new_in(a, 8) }; bytes_len(b) };\n    print(n);\n}\n",
        mutants: &[
            "fn mkb(a: arena): Bytes@a { bytes_new_in(a, 8) }\npub fn main() {\n    let k = 1;\n    let b = arena a { if k == 1 { mkb(a) } else { mkb(a) } };\n    print(widen(bytes_get(b, 0)));\n}\n",
            "enum E { A, B }\nfn mkb(a: arena): Bytes@a { bytes_new_in(a, 8) }\npub fn main() {\n    let k = E::A;\n    let b = arena a { match k { E::A => mkb(a), E::B => mkb(a) } };\n    print(widen(bytes_get(b, 0)));\n}\n",
            "unique type Sq { side: Int, data: Bytes }\nfn put(s: unique Sq, a: arena): unique Sq { s.data = bytes_new_in(a, 8); s }\npub fn main() {}\n",
            "unique type Pkt { b: Bytes, n: Int }\nfn keep(p: unique Pkt): unique Pkt { p }\nfn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\npub fn main() {\n    let y = arena a { keep(Pkt{b: fill(bytes_new_in(a, 10)), n: 1}) };\n    let Pkt { b, n } = y;\n    print(bytes_get(b, 0));\n}\n",
        ],
    },
    // ----- lane 035b (Opus review fixes) -----
    Case {
        rule: "R-TRT-8",
        code: "E0608",
        ok: "sealed trait Shape {\n    fn area[T: Q](borrow self): Int;\n}\ntrait Q {\n    fn q(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area[T: Q](borrow self): Int { self.r }\n}\npub fn main() {}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\ntrait Q {\n    fn q(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area[T: Q](borrow self): Int { self.r }\n}\npub fn main() {}\n",
            "trait Q {\n    fn q(borrow self): Int;\n}\ntrait Shape {\n    fn area[T: Q](borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area[T](borrow self): Int { self.r }\n}\npub fn main() {}\n",
            "sealed trait Maker {\n    fn mk(borrow self, a: arena): Bytes;\n}\nstruct M { k: Int }\nimpl Maker for M {\n    fn mk(borrow self, a: arena): Bytes@a { bytes_new_in(a, 8) }\n}\npub fn main() {}\n",
        ],
    },
    // ----- lane 035b (Opus review fixes) -----
    Case {
        rule: "R-SND-8",
        code: "E0408",
        ok: "sealed trait Op {\n    idempotent fn run(borrow self): Int;\n}\nstruct A { k: Int }\nimpl Op for A {\n    idempotent fn run(borrow self): Int { self.k }\n}\nidempotent fn g(): Int {\n    let d: dyn Op = A{k: 7};\n    d.run()\n}\npub fn main() {\n    print(retry(g));\n}\n",
        mutants: &[
            "trait Op {\n    fn run(borrow self): Int with Net;\n}\nstruct A { k: Int }\nimpl Op for A {\n    fn run(borrow self): Int with Net { discard net_call(\"charge\"); self.k }\n}\nidempotent fn g(): Int with Net {\n    let a = A{k: 1};\n    a.run()\n}\npub fn main() with Net {\n    print(retry(g));\n}\n",
            "sealed trait Op {\n    fn run(borrow self): Int;\n}\nstruct A { k: Int }\nimpl Op for A {\n    idempotent fn run(borrow self): Int { self.k }\n}\nidempotent fn g(): Int {\n    let d: dyn Op = A{k: 1};\n    d.run()\n}\npub fn main() {\n    print(retry(g));\n}\n",
            "sealed trait Op {\n    idempotent fn run(borrow self): Int;\n}\nstruct A { k: Int }\nstruct B { k: Int }\nimpl Op for A {\n    idempotent fn run(borrow self): Int { self.k }\n}\nimpl Op for B {\n    fn run(borrow self): Int { self.k }\n}\nidempotent fn g(): Int {\n    let d: dyn Op = A{k: 1};\n    d.run()\n}\npub fn main() {\n    print(retry(g));\n}\n",
        ],
    },
    // ----- lane 035b (Opus review fixes) -----
    Case {
        rule: "R-SND-3",
        code: "E0403",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nfn worker(ch: Channel[Sq]): Int with Suspend {\n    let d = recv(ch);\n    d.area()\n}\npub fn main() with Spawn, Suspend {\n    let ch = channel(2, Block);\n    discard send(ch, Sq{side: 5});\n    let h = spawn worker(ch);\n    print(h.join());\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nfn worker(ch: Channel[dyn Shape]): Int with Suspend {\n    let d = recv(ch);\n    d.area()\n}\npub fn main() with Spawn, Suspend {\n    let ch = channel(2, Block);\n    let d: dyn Shape = Sq{side: 5};\n    discard send(ch, d);\n    let h = spawn worker(ch);\n    print(h.join());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nfn size(d: dyn Shape): Int with Suspend { d.area() }\npub fn main() with Spawn, Suspend {\n    let d: dyn Shape = Sq{side: 5};\n    let h = spawn size(d);\n    print(h.join());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nstruct Holder { d: dyn Shape }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nfn size(h: Holder): Int with Suspend { h.d.area() }\npub fn main() with Spawn, Suspend {\n    let h = Holder{d: Sq{side: 5}};\n    let j = spawn size(h);\n    print(j.join());\n}\n",
        ],
    },
    // ----- lane 035b (Opus review fixes) -----
    Case {
        rule: "R-OWN-6",
        code: "E0106",
        ok: "unique type Buf { data: Bytes, n: Int }\nfn size(b: unique Buf): Int { let Buf { data, n } = b; bytes_len(data) + n }\nfn look(d: unique Buf): Int { let c = own(d); size(c) }\npub fn main() {\n    let u = Buf{data: bytes_new(4), n: 1};\n    print(look(u));\n}\n",
        mutants: &[
            "unique type Buf { data: Bytes, n: Int }\nfn size(b: unique Buf): Int { let Buf { data, n } = b; bytes_len(data) + n }\nfn look(d: borrow Buf): Int { let c = own(d); size(c) }\npub fn main() {\n    let u = Buf{data: bytes_new(4), n: 1};\n    print(look(u));\n    print(look(u));\n}\n",
            "trait Eat {\n    fn eat(unique self): Int;\n}\nunique type Sq { side: Int, data: Bytes }\nimpl Eat for Sq {\n    fn eat(unique self): Int { let Sq { side, data } = self; side + bytes_len(data) }\n}\nfn f(x: borrow Sq): Int { let o = own(x); o.eat() }\npub fn main() {}\n",
            "unique type Buf { data: Bytes, n: Int }\nfn look(d: borrow Buf): Int { let c: unique Buf = own(d); c.n }\npub fn main() {}\n",
        ],
    },
    // ----- lane 035c: the arena taint is one fact (A1 to A4) -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "struct Hdr { len: Int, kind: Int }\nfn header(b: borrow Bytes): Hdr { Hdr{len: bytes_get_be(b, 0, 4), kind: bytes_get_be(b, 4, 2)} }\npub fn main() {\n    let h = arena a { let x = bytes_new_in(a, 8); header(x) };\n    print(h.len, h.kind);\n}\n",
        mutants: &[
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\nsealed trait Eat { fn eat(borrow self, r: Result[String, Bytes]): Int; }\nstruct E1 { k: Int }\nimpl Eat for E1 { fn eat(borrow self, r: Result[String, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(e) => 0 } } }\npub fn main() { let d: dyn Eat = E1{k: 1}; let n = arena a { let x = fill(bytes_new_in(a, 8)); d.eat(Ok(x)) }; print(n) }\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn eat(unique self): Int;\n}\nunique type Pkt { b: Bytes, n: Int }\nimpl Shape for Pkt {\n    fn area(borrow self): Int { self.n }\n    fn eat(unique self): Int { let Pkt { b, n } = self; widen(bytes_get(b, 0)) + n }\n}\nfn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn mkp(b: unique Bytes): unique Pkt { Pkt{b: b, n: 1} }\nfn wrap(p: unique Pkt): Result[String, Pkt] { Ok(p) }\npub fn main() {\n    let d: unique dyn Shape = arena a {\n        match wrap(mkp(fill(bytes_new_in(a, 10)))) {\n            Ok(p) => p,\n            Err(e) => Pkt{b: bytes_new(1), n: 0},\n        }\n    };\n    print(d.eat());\n}\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\npub fn main() with Suspend { let ch: Channel[Result[String, Bytes]] = channel(2, Block); arena a { let x = fill(bytes_new_in(a, 8)); discard send(ch, Ok(x)); }; match recv(ch) { Ok(b) => print(widen(bytes_get(b, 0))), Err(e) => print(0) } }\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\nunique type Pkt { b: Bytes, n: Int }\npub fn main() { let r = arena a { let p = Pkt.new_in(a, b: fill(bytes_new_in(a, 8)), n: 1); let Pkt { b, n } = p; let w: Result[String, Bytes] = Ok(b); w }; match r { Ok(b) => print(widen(bytes_get(b, 0))), Err(e) => print(0) } }\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn ship(b: unique Bytes, ch: Channel[Bytes]): Int with Suspend { discard send(ch, b); 1 }\nregistry R: Registry[Int, fn(unique Bytes, Channel[Bytes]): Int with Suspend] { 1 => ship };\npub fn main() with Suspend {\n    let ch = channel(2, Block);\n    let n = arena a { let x = fill(bytes_new_in(a, 8)); match R.call(1, x, ch) { Some(k) => k, None => 0 } };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\npub fn main() { let b = arena o { let x = fill(bytes_new_in(o, 8)); arena i { x } }; print(widen(bytes_get(b, 0))) }\n",
        ],
    },
    Case {
        rule: "R-OWN-6",
        code: "E0106",
        ok: "unique type Buf { data: Bytes, n: Int }
fn size(b: unique Buf): Int { let Buf { data, n } = b; bytes_len(data) + n }
fn look(d: unique Buf): Int { let c = own(d); size(c) }
pub fn main() {
    let u = Buf{data: bytes_new(4), n: 1};
    print(look(u));
}
",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn eat(unique self): Int;\n}\nunique type Buf { data: Bytes, n: Int }\nimpl Shape for Buf {\n    fn area(borrow self): Int { self.n }\n    fn eat(unique self): Int { let Buf { data, n } = self; bytes_len(data) + n }\n}\nfn take(r: borrow Result[String, unique dyn Shape]): Int {\n    let o = own(r);\n    match o {\n        Ok(d) => d.eat(),\n        Err(e) => 0,\n    }\n}\npub fn main() {\n    let d: unique dyn Shape = Buf{data: bytes_new(4), n: 1};\n    let r: Result[String, unique dyn Shape] = Ok(d);\n    print(take(r));\n    print(take(r));\n}\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n",
            "fn take(r: borrow Result[String, Bytes]): Int {\n    let o = own(r);\n    match o {\n        Ok(b) => bytes_len(b),\n        Err(e) => 0,\n    }\n}\npub fn main() {\n    let r: Result[String, Bytes] = Ok(bytes_new(4));\n    print(take(r));\n    print(take(r));\n    match r {\n        Ok(b) => print(bytes_len(b)),\n        Err(e) => print(0),\n    }\n}\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n",
            "sealed trait Maker {\n    fn mk(borrow self, a: arena): Bytes;\n}\nstruct M { k: Int }\nfn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Maker for M {\n    fn mk(borrow self, a: arena): Bytes { let x = fill(bytes_new_in(a, 8)); own(x) }\n}\npub fn main() {\n    let d: dyn Maker = M{k: 2};\n    let b = arena a { d.mk(a) };\n    print(widen(bytes_get(b, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\nfn work(b: unique Bytes): Int { widen(bytes_get(b, 0)) }\npub fn main() with Spawn, Suspend { let h = arena a { let x = fill(bytes_new_in(a, 8)); spawn work(own(x)) }; print(h.join()) }\n",
        ],
    },
    Case {
        rule: "R-SND-3",
        code: "E0403",
        ok: "sealed trait Shape {
    fn area(borrow self): Int;
}
struct Sq { side: Int }
impl Shape for Sq {
    fn area(borrow self): Int { self.side }
}
struct W { n: Int }
fn ship[T](ch: Channel[T], x: T): Int with Suspend { discard send(ch, x); 0 }
fn producer(ch: Channel[W]): Int with Suspend { ship(ch, W{n: 7}) }
pub fn main() with Spawn, Suspend {
    let ch = channel(2, Block);
    let h = spawn producer(ch);
    let w = recv(ch);
    print(w.n, h.join());
}
",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nstruct W { d: dyn Shape }\nfn ship[T](ch: Channel[T], x: T): Int with Suspend { discard send(ch, x); 0 }\nfn producer(ch: Channel[W]): Int with Suspend { let dd: dyn Shape = Sq{side: 7}; ship(ch, W{d: dd}) }\npub fn main() with Spawn, Suspend {\n    let ch = channel(2, Block);\n    let h = spawn producer(ch);\n    let w = recv(ch);\n    let d = w.d;\n    print(d.area(), h.join());\n}\n",
        ],
    },
    // ----- lane 035d: arena ids, try and ? carry and sink the taint (round 3 of the Opus review) -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "fn fill(b: var Bytes) { bytes_set(b, 0, 42); }\nfn mk(): Int {\n    var y = 7;\n    arena a { var t = bytes_new_in(a, 8); fill(t); y = widen(bytes_get(t, 0)); };\n    y\n}\npub fn main() { print(mk()); arena a { arena a { let u = bytes_new_in(a, 2); print(bytes_len(u)); }; }; }\n",
        mutants: &[
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\nsealed trait Maker {\n    fn mk(borrow self, a: arena): Result[String, Bytes];\n}\nstruct M { k: Int }\nimpl Maker for M {\n    fn mk(borrow self, a: arena): Result[String, Bytes] { try { let x = fill(bytes_new_in(a, 8)); Ok(x) } }\n}\npub fn main() {\n    let d: dyn Maker = M{k: 2};\n    let r = arena a { d.mk(a) };\n    match r {\n        Ok(b) => print(widen(bytes_get(b, 0))),\n        Err(e) => print(0),\n    }\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom{b: b}) }\nsealed trait Ship { fn ship(borrow self, ch: Channel[Bytes], r: Result[String, Bytes]): Int with Suspend; }\nstruct S { k: Int }\nimpl Ship for S { fn ship(borrow self, ch: Channel[Bytes], r: Result[String, Bytes]): Int with Suspend { match r { Ok(b) => { discard send(ch, b); 1 }, Err(e) => 0 } } }\npub fn main() with Suspend {\n    let ch = channel(4, Block);\n    let d: dyn Ship = S{k: 1};\n    let n = arena a { let t: Result[String, Bytes] = try { Ok(fill(bytes_new_in(a, 8))) }; d.ship(ch, t) };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nunique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom{b: b}) }\nsealed trait Maker {\n    fn mk(borrow self, a: arena): Result[Boom, Int];\n}\nstruct M { k: Int }\nimpl Maker for M {\n    fn mk(borrow self, a: arena): Result[Boom, Int] { let v = boom(fill(bytes_new_in(a, 8)))?; Ok(v + self.k) }\n}\npub fn main() {\n    let d: dyn Maker = M{k: 2};\n    let r = arena a { d.mk(a) };\n    match r {\n        Ok(v) => print(v),\n        Err(e) => { let Boom { b } = e; print(widen(bytes_get(b, 0))) },\n    }\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom{b: b}) }\nfn g(): Result[Boom, Int] { let v = arena a { boom(fill(bytes_new_in(a, 8)))? }; Ok(v) }\npub fn main() { match g() { Ok(v) => print(v), Err(e) => { let Boom { b } = e; print(widen(bytes_get(b, 0))) } } }\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\nunique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom{b: b}) }\npub fn main() {\n    let r = arena a { let r: Result[Boom, Int] = try { let v = boom(fill(bytes_new_in(a, 8)))?; Ok(v) }; r };\n    match r { Ok(v) => print(v), Err(e) => { let Boom { b } = e; print(widen(bytes_get(b, 0))) } }\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn mk(a: arena): Bytes@a {\n    var y = bytes_new_in(a, 1);\n    arena a { y = fill(bytes_new_in(a, 8)); };\n    y\n}\npub fn main() {\n    arena b {\n        let x = mk(b);\n        print(widen(bytes_get(x, 0)));\n    };\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\npub fn main() {\n    arena a {\n        var y = bytes_new_in(a, 1);\n        arena a { y = fill(bytes_new_in(a, 8)); };\n        print(widen(bytes_get(y, 0)));\n    };\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nsealed trait Maker { fn mk(borrow self, a: arena): Int; }\nstruct M { k: Int }\nimpl Maker for M {\n    fn mk(borrow self, a: arena): Int {\n        var y = bytes_new_in(a, 1);\n        arena a { y = fill(bytes_new_in(a, 8)); };\n        widen(bytes_get(y, 0)) + self.k\n    }\n}\npub fn main() { let d: dyn Maker = M{k: 2}; let n = arena a { d.mk(a) }; print(n); }\n",
        ],
    },
    // ----- lane 035d: B-658, a parameter that is sent, spawned, stored or passed on does not take an arena value -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "fn fill(b: var Bytes) { bytes_set(b, 0, 42); }\nfn peek(b: borrow Bytes): Int { widen(bytes_get(b, 0)) }\npub fn main() {\n    let n = arena a { var x = bytes_new_in(a, 8); fill(x); peek(x) };\n    print(n);\n}\n",
        mutants: &[
            "fn ship(ch: Channel[Bytes], b: unique Bytes): Int with Suspend { discard send(ch, b); 1 }\nfn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\npub fn main() with Suspend {\n    let ch = channel(4, Block);\n    let n = arena a { let x = fill(bytes_new_in(a, 8)); ship(ch, x) };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn outer(ch: Channel[Bytes], b: unique Bytes): Int with Suspend { inner(ch, b) }\nfn inner(ch: Channel[Bytes], b: unique Bytes): Int with Suspend { discard send(ch, b); 1 }\npub fn main() with Suspend {\n    let ch = channel(4, Block);\n    let n = arena a { let x = fill(bytes_new_in(a, 8)); outer(ch, x) };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nsealed trait Ship {\n    fn ship(borrow self, ch: Channel[Bytes], b: unique Bytes): Int with Suspend;\n}\nstruct S { k: Int }\nimpl Ship for S {\n    fn ship(borrow self, ch: Channel[Bytes], b: unique Bytes): Int with Suspend { discard send(ch, b); self.k }\n}\nfn fwd(d: dyn Ship, ch: Channel[Bytes], b: unique Bytes): Int with Suspend { d.ship(ch, b) }\npub fn main() with Suspend {\n    let ch = channel(4, Block);\n    let d: dyn Ship = S{k: 1};\n    let n = arena a { let x = fill(bytes_new_in(a, 8)); fwd(d, ch, x) };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\ntrait Ship {\n    fn ship(borrow self, ch: Channel[Bytes], b: unique Bytes): Int with Suspend;\n}\nstruct S { k: Int }\nimpl Ship for S {\n    fn ship(borrow self, ch: Channel[Bytes], b: unique Bytes): Int with Suspend { discard send(ch, b); self.k }\n}\nfn go[T: Ship](t: T, ch: Channel[Bytes], b: unique Bytes): Int with Suspend { t.ship(ch, b) }\npub fn main() with Suspend {\n    let ch = channel(4, Block);\n    let n = arena a { let x = fill(bytes_new_in(a, 8)); go(S{k: 1}, ch, x) };\n    let got = recv(ch);\n    print(n, widen(bytes_get(got, 0)));\n}\n",
        ],
    },
    // ----- lane 035d: round 4 (R4-B1, R4-B2) -----
    Case {
        rule: "R-REG-2",
        code: "E0202",
        ok: "fn fill(b: var Bytes) { bytes_set(b, 0, 42); }\nunique type Pkt { b: Bytes, n: Int }\npub fn main() {\n    arena o {\n        var b0 = bytes_new_in(o, 8);\n        fill(b0);\n        let p = Pkt.new_in(o, b: b0, n: 1);\n        let Pkt { b, n } = p;\n        var k = bytes_new_in(o, 8);\n        fill(k);\n        print(widen(bytes_get(b, 0)) + widen(bytes_get(k, 0)), n);\n    };\n}\n",
        mutants: &[
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn pick(a: arena, x: unique Bytes): Bytes@a { x }\npub fn main() {\n    arena o {\n        let k = arena i { pick(o, fill(bytes_new_in(i, 8))) };\n        print(widen(bytes_get(k, 0)));\n    };\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn pin(a: arena, x: unique Bytes, y: unique Bytes, k: Int): Bytes@a { if k == 0 { x } else { y } }\npub fn main() {\n    arena o {\n        let keep = arena i { pin(o, fill(bytes_new_in(i, 8)), bytes_new_in(i,8), 0) };\n        print(widen(bytes_get(keep, 0)));\n    };\n}\n",
            "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn pick[T](a: arena, x: unique Bytes, t: T): Bytes@a { x }\npub fn main() {\n    arena o {\n        let keep = arena i { pick(o, fill(bytes_new_in(i, 8)), 7) };\n        print(widen(bytes_get(keep, 0)));\n    };\n}\n",
        ],
    },
    // ----- lane 180 -----
    Case {
        rule: "R-TRT-8",
        code: "E0608",
        ok: "trait Take {\n    fn take(borrow self, b: borrow Bytes): Int;\n}\nstruct C { r: Int }\nimpl Take for C {\n    fn take(borrow self, b: borrow Bytes): Int { bytes_len(b) + self.r }\n}\npub fn main() {\n    let c = C{r: 2};\n    let b = bytes_new(3);\n    print(c.take(b));\n}\n",
        mutants: &[
            "trait Take {\n    fn take(borrow self, b: borrow Bytes): Int;\n}\nstruct C { r: Int }\nimpl Take for C {\n    fn take(borrow self, b: Bytes): Int { bytes_len(b) + self.r }\n}\npub fn main() {\n    let c = C{r: 2};\n    let b = bytes_new(3);\n    print(c.take(b));\n}\n",
            "trait Take {\n    fn take(borrow self, b: borrow Bytes): Int;\n}\nstruct C { r: Int }\nimpl Take for C {\n    fn take(borrow self, b: unique Bytes): Int { bytes_len(b) + self.r }\n}\npub fn main() {\n    let c = C{r: 2};\n    let b = bytes_new(3);\n    print(c.take(b));\n}\n",
            "trait Take {\n    fn take(borrow self, b: borrow Bytes): Int;\n}\nstruct C { r: Int }\nimpl Take for C {\n    fn take(borrow self, b: borrow Bytes): Int with Net { bytes_len(b) + self.r }\n}\npub fn main() {}\n",
            "trait Take {\n    fn take(borrow self, b: unique Bytes): Int;\n}\nstruct C { r: Int }\nimpl Take for C {\n    fn take(borrow self, b: borrow Bytes): Int { bytes_len(b) + self.r }\n}\npub fn main() {\n    let c = C{r: 2};\n    let b = bytes_new(3);\n    print(c.take(b));\n}\n",
        ],
    },
    // ----- lane 180 -----
    Case {
        rule: "R-TRT-9",
        code: "E0101",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\npub fn main() {\n    let d: unique dyn Shape = Sq{side: 1};\n    print(d.grow());\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn grow(unique self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn grow(unique self): Int { self.r }\n}\npub fn main() {\n    let d: dyn Shape = Circle{r: 1};\n    print(d.grow());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\nfn peek(d: borrow dyn Shape): Int { d.grow() }\npub fn main() {\n    let d: unique dyn Shape = Sq{side: 1};\n    print(peek(d));\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\nfn eat(d: dyn Shape): Int { d.grow() }\npub fn main() {\n    print(eat(Sq{side: 1}));\n}\n",
        ],
    },
    // ----- lane 180 -----
    Case {
        rule: "R-TRT-9",
        code: "E0102",
        ok: "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\npub fn main() {\n    let u = Sq{side: 3};\n    let d: unique dyn Shape = u;\n    print(d.area());\n}\n",
        mutants: &[
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\npub fn main() {\n    let u = Sq{side: 3};\n    let d: unique dyn Shape = u;\n    print(u.area());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\npub fn main() {\n    let d: unique dyn Shape = Sq{side: 1};\n    let e: unique dyn Shape = d;\n    print(d.area());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\nfn take(d: unique dyn Shape): Int { d.grow() }\npub fn main() {\n    let u = Sq{side: 1};\n    print(take(u));\n    print(u.area());\n}\n",
            "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn grow(unique self): Int;\n}\nunique type Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn grow(unique self): Int { self.side + 1 }\n}\npub fn main() {\n    let d: unique dyn Shape = Sq{side: 1};\n    print(d.grow());\n    print(d.area());\n}\n",
        ],
    },
    // ----- R-TYP-1 (E1401), R-TYP-2 (E1402), R-TYP-3 (E1403), R-TYP-4 (E1401), B-179: the first batch of the type rules -----
    Case {
        rule: "R-TYP-1",
        code: "E1401",
        ok: "pub fn main() {\n    let n: Int = 1 + 2;\n    print(n);\n}\n",
        mutants: &[
            "pub fn main() {\n    let n: Int = true;\n    print(n);\n}\n",
            "fn f(): Int { true }\npub fn main() {\n    print(f());\n}\n",
            "pub fn main() {\n    if 1 {\n        print(1);\n    }\n}\n",
            "fn f(n: Int): Int { n }\npub fn main() {\n    print(f(true));\n}\n",
        ],
    },
    Case {
        rule: "R-TYP-2",
        code: "E1402",
        ok: "pub fn main() {\n    let a = 1;\n    print(a + 1);\n}\n",
        mutants: &[
            "pub fn main() {\n    print(b + 1);\n}\n",
            "pub fn main() {\n    print(g(1));\n}\n",
            "fn f(): Int { 1 }\nfn f(): Int { 2 }\npub fn main() {}\n",
            "trait Show {\n    fn show(borrow self): Int;\n}\ntrait Show {\n    fn show(borrow self): Int;\n}\npub fn main() {}\n",
        ],
    },
    Case {
        rule: "R-TYP-3",
        code: "E1403",
        ok: "fn add(a: Int, b: Int): Int { a + b }\npub fn main() {\n    print(add(1, 2));\n}\n",
        mutants: &[
            "fn add(a: Int, b: Int): Int { a + b }\npub fn main() {\n    print(add(1));\n}\n",
            "fn add(a: Int, b: Int): Int { a + b }\npub fn main() {\n    print(add(1, 2, 3));\n}\n",
            "fn inc(a: Int): Int { a + 1 }\npub fn main() {\n    print(inc());\n}\n",
        ],
    },
    Case {
        rule: "R-TYP-4",
        code: "E1401",
        ok: "struct Span { lo: Int, hi: Int }\nfn bounds(n: Int): Span { Span { lo: n, hi: n } }\npub fn main() {\n    let Span { lo, hi } = bounds(1);\n    print(lo + hi);\n}\n",
        mutants: &[
            "struct Span { lo: Int, hi: Int }\npub fn main() {\n    let Span { lo, hi } = 1;\n    print(lo + hi);\n}\n",
            "struct Span { lo: Int, hi: Int }\nfn n(x: Int): Int { x }\npub fn main() {\n    let Span { lo, hi } = n(1);\n    print(lo + hi);\n}\n",
            "struct Span { lo: Int, hi: Int }\nstruct Pair { a: Int, b: Int }\nfn mk(n: Int): Pair { Pair { a: n, b: n } }\npub fn main() {\n    let Span { lo, hi } = mk(1);\n    print(lo + hi);\n}\n",
            "struct Span { lo: Int, hi: Int }\nfn bounds(n: Int): Span { Span { lo: n, hi: n } }\npub fn main() {\n    let (a, b) = bounds(1);\n    print(a);\n}\n",
        ],
    },
    // ----- R-BYT-2 (E1401), lane 562: a Bytes builtin called with an argument of the wrong type -----
    Case {
        rule: "R-BYT-2",
        code: "E1401",
        ok: "fn top(b: borrow Bytes): Int32 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(\"abcd\");\n    let c = bytes_new(4);\n    print(bytes_len(c));\n    print(top(b));\n    print(bytes_get(b, 1));\n}\n",
        mutants: &[
            "fn top(b: borrow Bytes): Int32 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(4);\n    let c = bytes_new(4);\n    print(bytes_len(c));\n    print(top(b));\n    print(bytes_get(b, 1));\n}\n",
            "fn top(b: borrow Bytes): Int32 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(\"abcd\");\n    let c = bytes_new(\"4\");\n    print(bytes_len(c));\n    print(top(b));\n    print(bytes_get(b, 1));\n}\n",
            "fn top(b: borrow Bytes): Int32 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(\"abcd\");\n    let c = bytes_new(4);\n    print(bytes_len(c));\n    print(top(b));\n    print(bytes_get(b, \"1\"));\n}\n",
            "fn top(b: borrow Bytes): Int16 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(\"abcd\");\n    let c = bytes_new(4);\n    print(bytes_len(c));\n    print(top(b));\n    print(bytes_get(b, 1));\n}\n",
            "fn top(b: borrow Bytes): Int32 {\n    bytes_get_i32(b, 0)\n}\npub fn main() {\n    let b = bytes_from_str(\"abcd\");\n    let c = bytes_new(4);\n    print(bytes_len(5));\n    print(top(b));\n    print(bytes_get(b, 1));\n}\n",
        ],
    },
    // ----- R-BYT-3 (E1409), lane 562: `bytes_copy` with the same binding as source and destination -----
    Case {
        rule: "R-BYT-3",
        code: "E1409",
        ok: "fn cp(d: unique Bytes, s: borrow Bytes): unique Bytes {\n    bytes_copy(d, 0, s, 0, bytes_len(s));\n    d\n}\nfn sh(d: var Bytes, s: borrow Bytes) {\n    bytes_copy(d, 0, s, 2, 2);\n}\npub fn main() {\n    var a = bytes_new(8);\n    let c = bytes_new(2);\n    bytes_copy(a, 0, c, 0, 2);\n    print(bytes_len(cp(bytes_new(4), c)));\n}\n",
        mutants: &[
            "fn cp(d: unique Bytes, s: borrow Bytes): unique Bytes {\n    bytes_copy(d, 0, d, 0, bytes_len(s));\n    d\n}\nfn sh(d: var Bytes, s: borrow Bytes) {\n    bytes_copy(d, 0, s, 2, 2);\n}\npub fn main() {\n    var a = bytes_new(8);\n    let c = bytes_new(2);\n    bytes_copy(a, 0, c, 0, 2);\n    print(bytes_len(cp(bytes_new(4), c)));\n}\n",
            "fn cp(d: unique Bytes, s: borrow Bytes): unique Bytes {\n    bytes_copy(d, 0, s, 0, bytes_len(s));\n    d\n}\nfn sh(d: var Bytes, s: borrow Bytes) {\n    bytes_copy(d, 0, d, 2, 2);\n}\npub fn main() {\n    var a = bytes_new(8);\n    let c = bytes_new(2);\n    bytes_copy(a, 0, c, 0, 2);\n    print(bytes_len(cp(bytes_new(4), c)));\n}\n",
            "fn cp(d: unique Bytes, s: borrow Bytes): unique Bytes {\n    bytes_copy(d, 0, s, 0, bytes_len(s));\n    d\n}\nfn sh(d: var Bytes, s: borrow Bytes) {\n    bytes_copy(d, 0, s, 2, 2);\n}\npub fn main() {\n    var a = bytes_new(8);\n    let c = bytes_new(2);\n    bytes_copy(a, 0, a, 4, 2);\n    print(bytes_len(cp(bytes_new(4), c)));\n}\n",
        ],
    },
    // ----- R-BYT-5 (E0406), lane 562: a Bytes value (or a value that holds one) reaches `log` -----
    Case {
        rule: "R-BYT-5",
        code: "E0406",
        ok: "unique type W { b: Bytes }\nfn show(b: borrow Bytes) {\n    log(bytes_len(b));\n}\npub fn main() {\n    let w = W{b: bytes_new(3)};\n    print(w.b);\n    log(bytes_len(w.b));\n    show(w.b);\n}\n",
        mutants: &[
            "unique type W { b: Bytes }\nfn show(b: borrow Bytes) {\n    log(bytes_len(b));\n}\npub fn main() {\n    let w = W{b: bytes_new(3)};\n    print(w.b);\n    log(w.b);\n    show(w.b);\n}\n",
            "unique type W { b: Bytes }\nfn show(b: borrow Bytes) {\n    log(bytes_len(b));\n}\npub fn main() {\n    let w = W{b: bytes_new(3)};\n    print(w.b);\n    log(w);\n    show(w.b);\n}\n",
            "unique type W { b: Bytes }\nfn show(b: borrow Bytes) {\n    log(b);\n}\npub fn main() {\n    let w = W{b: bytes_new(3)};\n    print(w.b);\n    log(bytes_len(w.b));\n    show(w.b);\n}\n",
            "unique type W { b: Bytes }\nfn show(b: borrow Bytes) {\n    log(bytes_len(b));\n}\npub fn main() {\n    let w = W{b: bytes_new(3)};\n    print(w.b);\n    log(bytes_from_str(\"a\"));\n    show(w.b);\n}\n",
        ],
    },
    // ----- R-BYT-6 (E0102), lane 562: a Bytes value used after it was sent over a channel -----
    Case {
        rule: "R-BYT-6",
        code: "E0102",
        ok: "fn ship(ch: Channel[Bytes], b: Bytes) with Suspend {\n    discard send(ch, b);\n}\npub fn main(ch: Channel[Bytes]) with Suspend {\n    let b = bytes_from_str(\"x\");\n    discard send(ch, b);\n    let c = bytes_from_str(\"y\");\n    ship(ch, c);\n}\n",
        mutants: &[
            "fn ship(ch: Channel[Bytes], b: Bytes) with Suspend {\n    discard send(ch, b);\n}\npub fn main(ch: Channel[Bytes]) with Suspend {\n    let b = bytes_from_str(\"x\");\n    discard send(ch, b);\n    print(bytes_len(b));\n    let c = bytes_from_str(\"y\");\n    ship(ch, c);\n}\n",
            "fn ship(ch: Channel[Bytes], b: Bytes) with Suspend {\n    discard send(ch, b);\n}\npub fn main(ch: Channel[Bytes]) with Suspend {\n    let b = bytes_from_str(\"x\");\n    discard send(ch, b);\n    let c = bytes_from_str(\"y\");\n    ship(ch, b);\n}\n",
            "fn ship(ch: Channel[Bytes], b: Bytes) with Suspend {\n    discard send(ch, b);\n}\npub fn main(ch: Channel[Bytes]) with Suspend {\n    let b = bytes_from_str(\"x\");\n    discard send(ch, b);\n    let d = b;\n    let c = bytes_from_str(\"y\");\n    ship(ch, c);\n}\n",
            "fn ship(ch: Channel[Bytes], b: Bytes) with Suspend {\n    discard send(ch, b);\n}\npub fn main(ch: Channel[Bytes]) with Suspend {\n    let b = bytes_from_str(\"x\");\n    discard send(ch, b);\n    discard send(ch, b);\n    let c = bytes_from_str(\"y\");\n    ship(ch, c);\n}\n",
        ],
    },
    // ----- R-BYT-7 (E1403), lane 562: `bytes_get_be` and `bytes_put_be` called with the wrong number of arguments -----
    Case {
        rule: "R-BYT-7",
        code: "E1403",
        ok: "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 258);\n    print(bytes_get_be(b, 0, 2));\n}\n",
        mutants: &[
            "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 258);\n    print(bytes_get_be(b, 0));\n}\n",
            "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 258);\n    print(bytes_get_be(b, 0, 2, 1));\n}\n",
            "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2);\n    print(bytes_get_be(b, 0, 2));\n}\n",
            "pub fn main() {\n    var b = bytes_new(4);\n    bytes_put_be(b, 0, 2, 258, 1);\n    print(bytes_get_be(b, 0, 2));\n}\n",
        ],
    },
    // ----- R-BYT-8 (E1401), lane 562: `widen` of a value that is not a fixed-width integer -----
    Case {
        rule: "R-BYT-8",
        code: "E1401",
        ok: "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(x));\n    print(widen(y));\n}\n",
        mutants: &[
            "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(5));\n    print(widen(y));\n}\n",
            "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(\"A\"));\n    print(widen(y));\n}\n",
            "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(x));\n    print(widen(true));\n}\n",
            "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(x));\n    print(widen(1.5));\n}\n",
            "pub fn main() {\n    let x = bytes_get(bytes_from_str(\"A\"), 0);\n    let y = bytes_get_i16(bytes_new(2), 0);\n    print(widen(bytes_len(bytes_new(1))));\n    print(widen(y));\n}\n",
        ],
    },
    // ----- R-BYT-9 (E1401), lane 562: `bytes_put_text_int` with an argument or a result of the wrong type -----
    Case {
        rule: "R-BYT-9",
        code: "E1401",
        ok: "pub fn main() {\n    var b = bytes_new(24);\n    let end: Int = bytes_put_text_int(b, 0, 12);\n    print(end);\n}\n",
        mutants: &[
            "pub fn main() {\n    var b = bytes_new(24);\n    let end: Int = bytes_put_text_int(b, \"0\", 12);\n    print(end);\n}\n",
            "pub fn main() {\n    var b = bytes_new(24);\n    let end: Int = bytes_put_text_int(b, 0, \"12\");\n    print(end);\n}\n",
            "pub fn main() {\n    var b = bytes_new(24);\n    let end: Int = bytes_put_text_int(b, 0, 1.5);\n    print(end);\n}\n",
            "pub fn main() {\n    var b = bytes_new(24);\n    let end: Str = bytes_put_text_int(b, 0, 12);\n    print(end);\n}\n",
            "pub fn main() {\n    var b = bytes_new(24);\n    let end: Int = bytes_put_text_int(b, 0, true);\n    print(end);\n}\n",
        ],
    },
    // ----- R-IO-1 (E0301), lane 562: a file call in a function that does not declare Disk -----
    Case {
        rule: "R-IO-1",
        code: "E0301",
        ok: "pub fn rd(p: Str): Result[IoError, File] with Disk {\n    file_open_read(p)\n}\nfn mk(p: Str): Result[IoError, File] with Disk {\n    file_create(p)\n}\nfn ap(p: Str): Result[IoError, File] with Disk {\n    file_open_append(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
        mutants: &[
            "pub fn rd(p: Str): Result[IoError, File] {\n    file_open_read(p)\n}\nfn mk(p: Str): Result[IoError, File] with Disk {\n    file_create(p)\n}\nfn ap(p: Str): Result[IoError, File] with Disk {\n    file_open_append(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "pub fn rd(p: Str): Result[IoError, File] with Disk {\n    file_open_read(p)\n}\nfn mk(p: Str): Result[IoError, File] with Net {\n    file_create(p)\n}\nfn ap(p: Str): Result[IoError, File] with Disk {\n    file_open_append(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "pub fn rd(p: Str): Result[IoError, File] with Disk {\n    file_open_read(p)\n}\nfn mk(p: Str): Result[IoError, File] with Disk {\n    file_create(p)\n}\nfn ap(p: Str): Result[IoError, File] with Clock {\n    file_open_append(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "pub fn rd(p: Str): Result[IoError, File] with Disk {\n    file_open_read(p)\n}\nfn mk(p: Str): Result[IoError, File] with Disk {\n    file_create(p)\n}\nfn ap(p: Str): Result[IoError, File] with Disk {\n    file_open_append(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Net {\n    file_size(h)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-2 (E0301), lane 562: a waiting socket call in a function that does not declare Net and Suspend -----
    Case {
        rule: "R-IO-2",
        code: "E0301",
        ok: "pub fn take(l: borrow Listener): Result[IoError, Conn] with Net, Suspend {\n    tcp_accept(l)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\npub fn push(c: borrow Conn, b: borrow Bytes): Result[IoError, Int] with Net, Suspend {\n    tcp_write(c, b, 0, 4)\n}\npub fn main() {}\n",
        mutants: &[
            "pub fn take(l: borrow Listener): Result[IoError, Conn] with Net {\n    tcp_accept(l)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\npub fn push(c: borrow Conn, b: borrow Bytes): Result[IoError, Int] with Net, Suspend {\n    tcp_write(c, b, 0, 4)\n}\npub fn main() {}\n",
            "pub fn take(l: borrow Listener): Result[IoError, Conn] with Net, Suspend {\n    tcp_accept(l)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\npub fn push(c: borrow Conn, b: borrow Bytes): Result[IoError, Int] with Net, Suspend {\n    tcp_write(c, b, 0, 4)\n}\npub fn main() {}\n",
            "pub fn take(l: borrow Listener): Result[IoError, Conn] with Net, Suspend {\n    tcp_accept(l)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\npub fn push(c: borrow Conn, b: borrow Bytes): Result[IoError, Int] with Net {\n    tcp_write(c, b, 0, 4)\n}\npub fn main() {}\n",
            "pub fn take(l: borrow Listener): Result[IoError, Conn] {\n    tcp_accept(l)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\npub fn push(c: borrow Conn, b: borrow Bytes): Result[IoError, Int] with Net, Suspend {\n    tcp_write(c, b, 0, 4)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-3 (E0116), lane 562: a program declares a struct, unique type or resource type named File, Conn or Listener (the enum form is the next case) -----
    Case {
        rule: "R-IO-3",
        code: "E0116",
        ok: "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum Slot { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
        mutants: &[
            "resource type File closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum Slot { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
            "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Conn { n: Int }\nunique type Hold { n: Int }\nenum Slot { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
            "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Listener { n: Int }\nenum Slot { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-3 (E0116), lane 562: the enum form of a host resource name. Lane 566 (B-1981) refuses the enum form as the struct form is,
    // so all three mutants are killed (they survived before, FINDING 1 of lane 562). A separate key, as for R-SND-6-compare, so the three killed mutants of R-IO-3 stay a row of their own. -----
    Case {
        rule: "R-IO-3-enum",
        code: "E0116",
        ok: "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum Slot { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
        mutants: &[
            "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum File { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
            "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum Conn { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
            "resource type Link closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Hub { n: Int }\nunique type Hold { n: Int }\nenum Listener { A, B }\nfn use_all(f: borrow File, c: borrow Conn, l: borrow Listener) {}\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-4 (E0116), lane 562: a program declares a type named IoError, in each of its forms -----
    Case {
        rule: "R-IO-4",
        code: "E0116",
        ok: "enum Fail { Gone }\nstruct Fail2 { n: Int }\nunique type Fail3 { n: Int }\nresource type Fail4 closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn ask(): Result[IoError, Int] { Ok(1) }\npub fn main() {}\n",
        mutants: &[
            "enum IoError { Gone }\nstruct Fail2 { n: Int }\nunique type Fail3 { n: Int }\nresource type Fail4 closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn ask(): Result[IoError, Int] { Ok(1) }\npub fn main() {}\n",
            "enum Fail { Gone }\nstruct IoError { n: Int }\nunique type Fail3 { n: Int }\nresource type Fail4 closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn ask(): Result[IoError, Int] { Ok(1) }\npub fn main() {}\n",
            "enum Fail { Gone }\nstruct Fail2 { n: Int }\nunique type IoError { n: Int }\nresource type Fail4 closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn ask(): Result[IoError, Int] { Ok(1) }\npub fn main() {}\n",
            "enum Fail { Gone }\nstruct Fail2 { n: Int }\nunique type Fail3 { n: Int }\nresource type IoError closes IoError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn ask(): Result[IoError, Int] { Ok(1) }\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-5 (E0113), lane 562: a buffer that file_read_at or tcp_read fills is not a var or unique parameter -----
    Case {
        rule: "R-IO-5",
        code: "E0113",
        ok: "fn fill(h: borrow File, b: unique Bytes): Result[IoError, Int] with Disk {\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\nfn fill2(h: borrow File): Result[IoError, Int] with Disk {\n    var b = bytes_new(1);\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn main() {}\n",
        mutants: &[
            "fn fill(h: borrow File, b: borrow Bytes): Result[IoError, Int] with Disk {\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\nfn fill2(h: borrow File): Result[IoError, Int] with Disk {\n    var b = bytes_new(1);\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn main() {}\n",
            "fn fill(h: borrow File, b: unique Bytes): Result[IoError, Int] with Disk {\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    let b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\nfn fill2(h: borrow File): Result[IoError, Int] with Disk {\n    var b = bytes_new(1);\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn main() {}\n",
            "fn fill(h: borrow File, b: unique Bytes): Result[IoError, Int] with Disk {\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, b, 0, 4)\n}\nfn fill2(h: borrow File): Result[IoError, Int] with Disk {\n    let b = bytes_new(1);\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn main() {}\n",
            "fn fill(h: borrow File, b: unique Bytes): Result[IoError, Int] with Disk {\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn pull(c: borrow Conn): Result[IoError, Int] with Net, Suspend {\n    var b = bytes_new(4);\n    tcp_read(c, bytes_new(4), 0, 4)\n}\nfn fill2(h: borrow File): Result[IoError, Int] with Disk {\n    var b = bytes_new(1);\n    file_read_at(h, 0, b, 0, 1)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-IO-6 (E1401), lane 562: `arg` and `exit` with an argument or a use of the wrong type -----
    Case {
        rule: "R-IO-6",
        code: "E1401",
        ok: "pub fn main() {\n    let s: Str = arg(0);\n    print(s);\n    exit(0);\n}\n",
        mutants: &[
            "pub fn main() {\n    let s: Str = arg(\"0\");\n    print(s);\n    exit(0);\n}\n",
            "pub fn main() {\n    let s: Str = arg(0);\n    print(s);\n    exit(\"0\");\n}\n",
            "pub fn main() {\n    let s: Int = arg(0);\n    print(s);\n    exit(0);\n}\n",
            "pub fn main() {\n    let s: Str = arg(0);\n    print(s);\n    exit(arg(1));\n}\n",
        ],
    },
    // ----- R-IO-7 (E0408), lane 562: an idempotent fn calls a host call other than `arg` -----
    Case {
        rule: "R-IO-7",
        code: "E0408",
        ok: "idempotent fn name(): Str {\n    arg(0)\n}\nidempotent fn other(): Str {\n    arg(1)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
        mutants: &[
            "idempotent fn name(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\nidempotent fn other(): Str {\n    arg(1)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "idempotent fn name(): Str {\n    arg(0)\n}\nidempotent fn other(p: Str): Result[IoError, File] with Disk {\n    file_create(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "idempotent fn name(): Str {\n    arg(0)\n}\nidempotent fn other(p: Int): Result[IoError, Listener] with Net {\n    tcp_listen(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
            "idempotent fn name(): Str {\n    arg(0)\n}\nidempotent fn other(p: Int): Result[IoError, Conn] with Net, Suspend {\n    tcp_connect(p)\n}\nfn sz(h: borrow File): Result[IoError, Int] with Disk {\n    file_size(h)\n}\npub fn main() {}\n",
        ],
    },
    // ----- R-RVR-1 (E1101), B-2301: a suspending fn cannot reach itself directly or mutually (including via retry/race) -----
    Case {
        rule: "R-RVR-1",
        code: "E1101",
        ok: "idempotent fn leaf(): Int { 1 }\nfn slow(): Int with Suspend { yield(); 2 }\npub fn go(): Int with Spawn, Suspend {\n    let a = retry(leaf);\n    let b = race(leaf, slow);\n    a + b\n}\npub fn main() with Spawn, Suspend { print(go()); }\n",
        mutants: &[
            "fn rec(n: Int): Int with Suspend {\n    yield();\n    if n > 0 { rec(n - 1) } else { 0 }\n}\npub fn main() with Suspend { print(rec(1)); }\n",
            "idempotent fn sleeper(): Int { 1 }\nidempotent fn loop_fn(): Int with Spawn, Suspend {\n    let h = spawn sleeper();\n    let v = h.join();\n    v + retry(loop_fn)\n}\npub fn main() with Spawn, Suspend { print(loop_fn()); }\n",
            "idempotent fn a(): Int with Suspend { yield(); retry(b) }\nidempotent fn b(): Int with Suspend { a() }\npub fn main() with Suspend { print(a()); }\n",
            "fn fast(): Int { 2 }\nfn spin(): Int with Spawn, Suspend { race(spin, fast) }\npub fn main() with Spawn, Suspend { print(spin()); }\n",
            "fn fast(): Int { 2 }\nfn a(): Int with Spawn, Suspend { race(b, fast) }\nfn b(): Int with Spawn, Suspend { a() }\npub fn main() with Spawn, Suspend { print(a()); }\n",
        ],
    },
    // ----- R-REG-4 (E0204), B1305-M3: an outer arena value refers to an inner one, or a Cell receives another arena's value -----
    Case {
        rule: "R-REG-4",
        code: "E0204",
        ok: "struct Leaf { n: Int }\nunique type Branch { kid: Leaf, cell: Cell[Bytes] }\npub fn main() {\n    arena outer {\n        let l = Leaf.new_in(outer, n: 1);\n        let b = Branch.new_in(outer, kid: l);\n        b.cell.set(bytes_new_in(outer, 4));\n        print(b.kid.n, bytes_len(b.cell.get()));\n    }\n}\n",
        mutants: &[
            "struct Leaf { n: Int }\nunique type Branch { kid: Leaf, cell: Cell[Bytes] }\npub fn main() {\n    arena outer {\n        arena inner {\n            let l = Leaf.new_in(inner, n: 1);\n            let b = Branch.new_in(outer, kid: l);\n            print(b.kid.n);\n        }\n    }\n}\n",
            "struct Leaf { n: Int }\nunique type Branch { kid: Leaf, cell: Cell[Bytes] }\npub fn main() {\n    arena outer {\n        let l = Leaf.new_in(outer, n: 1);\n        let b = Branch.new_in(outer, kid: l);\n        arena inner {\n            b.cell.set(bytes_new_in(inner, 8));\n        }\n        print(bytes_len(b.cell.get()));\n    }\n}\n",
            "struct Leaf { n: Int }\nunique type Branch { kid: Leaf, cell: Cell[Bytes] }\npub fn main() {\n    arena a {\n        arena b {\n            arena c {\n                let l = Leaf.new_in(c, n: 1);\n                let br = Branch.new_in(b, kid: l);\n                print(br.kid.n);\n            }\n        }\n    }\n}\n",
            "struct Leaf { n: Int }\nunique type Branch { kid: Leaf, cell: Cell[Bytes] }\npub fn main() {\n    arena outer {\n        let ob = bytes_new_in(outer, 8);\n        arena inner {\n            let l = Leaf.new_in(inner, n: 1);\n            let b = Branch.new_in(inner, kid: l);\n            b.cell.set(ob);\n            print(bytes_len(b.cell.get()));\n        }\n    }\n}\n",
        ],
    },
    // ----- R-REG-5 (E0205), B1305-M3: a resource or recursive type cannot be allocated in an arena -----
    Case {
        rule: "R-REG-5",
        code: "E0205",
        ok: "enum AppError { Closed }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\nresource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nstruct Pair { n: Int, next: Option[Pair] }\nstruct NodeA { n: Int, b: Option[NodeB] }\nstruct NodeB { a: Option[NodeA] }\nstruct Boxed { n: Int }\npub fn main() {\n    let d = Doc { fd: 1 };\n    discard d.close();\n    let p = Pair { n: 1, next: None };\n    let na = NodeA { n: 2, b: None };\n    arena a {\n        let b = Boxed.new_in(a, n: p.n + na.n);\n        print(b.n);\n    }\n}\n",
        mutants: &[
            "enum AppError { Closed }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\nresource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\npub fn main() {\n    arena a {\n        let d = Doc.new_in(a, fd: 1);\n        discard d.close();\n    }\n}\n",
            "struct Pair { n: Int, next: Option[Pair] }\npub fn main() {\n    arena a {\n        let p = Pair.new_in(a, n: 1, next: None);\n        print(p.n);\n    }\n}\n",
            "struct NodeA { n: Int, b: Option[NodeB] }\nstruct NodeB { a: Option[NodeA] }\npub fn main() {\n    arena a {\n        let na = NodeA.new_in(a, n: 2, b: None);\n        print(na.n);\n    }\n}\n",
        ],
    },
    // ----- R-REG-6 (E0206), B1305-M3: arena budget must be a non-negative constant Int -----
    Case {
        rule: "R-REG-6",
        code: "E0206",
        ok: "pub fn main() {\n    arena a budget 64 {\n        let b = bytes_new_in(a, 8);\n        print(bytes_len(b));\n    }\n}\n",
        mutants: &[
            "pub fn main() {\n    let cap = 64;\n    arena a budget cap {\n        let b = bytes_new_in(a, 8);\n        print(bytes_len(b));\n    }\n}\n",
            "pub fn main() {\n    arena a budget -1 {\n        let b = bytes_new_in(a, 8);\n        print(bytes_len(b));\n    }\n}\n",
            "pub fn main() {\n    arena a budget (4 - 8) {\n        let b = bytes_new_in(a, 8);\n        print(bytes_len(b));\n    }\n}\n",
            "fn cap(): Int { 64 }\npub fn main() {\n    arena a budget (cap()) {\n        let b = bytes_new_in(a, 8);\n        print(bytes_len(b));\n    }\n}\n",
        ],
    },
    // ----- R-REG-9 (E0202), B1305-M3: bytes_new_in(a, n) has type Bytes@a and cannot escape its arena -----
    Case {
        rule: "R-REG-9",
        code: "E0202",
        ok: "pub fn main() {\n    let n = arena a {\n        let b = bytes_new_in(a, 16);\n        bytes_len(b)\n    };\n    print(n);\n}\n",
        mutants: &[
            "pub fn main() {\n    let leaked = arena a {\n        bytes_new_in(a, 16)\n    };\n    print(bytes_len(leaked));\n}\n",
            "fn leak(): Bytes {\n    arena a {\n        return bytes_new_in(a, 16);\n    }\n    bytes_new(1)\n}\npub fn main() {\n    print(bytes_len(leak()));\n}\n",
            "pub fn main() with Suspend {\n    let ch: Channel[Bytes] = channel(2, Block);\n    arena a {\n        discard send(ch, bytes_new_in(a, 16));\n    }\n    print(bytes_len(recv(ch)));\n}\n",
        ],
    },
    // ----- R-CHN-1 (E1201), B1305-M3: channel requires a capacity -----
    Case {
        rule: "R-CHN-1",
        code: "E1201",
        ok: "pub fn main() with Suspend {\n    let c: Channel[Int] = channel(4, Block);\n    discard send(c, 1);\n    print(recv(c));\n}\n",
        mutants: &[
            "pub fn main() with Suspend {\n    let c: Channel[Int] = channel();\n    discard send(c, 1);\n    print(recv(c));\n}\n",
            "pub fn main() with Suspend {\n    let (tx, rx) = channel();\n    discard send(tx, 1);\n    print(recv(rx));\n}\n",
            "pub fn main() with Suspend {\n    let c = channel();\n    discard send(c, 1);\n    print(recv(c));\n}\n",
        ],
    },
    // ----- R-CHN-2 (E1202), B1305-M3: channels are FIFO; recv_where and select are rejected -----
    Case {
        rule: "R-CHN-2",
        code: "E1202",
        ok: "pub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    discard send(tx, 7);\n    print(recv(rx));\n}\n",
        mutants: &[
            "pub fn main() with Suspend {\n    let ch: Channel[Int] = channel(4, Block);\n    discard send(ch, 7);\n    print(ch.recv_where(1));\n}\n",
            "pub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    discard send(tx, 7);\n    print(rx.select());\n}\n",
            "pub fn main() with Suspend {\n    let ch: Channel[Str] = channel(4, Block);\n    discard send(ch, \"hi\");\n    print(ch.select(0));\n}\n",
        ],
    },
    // ----- R-CHN-4 (E1204), B1305-M3: channel requires an explicit valid overflow policy -----
    Case {
        rule: "R-CHN-4",
        code: "E1204",
        ok: "pub fn main() with Suspend {\n    let c: Channel[Int] = channel(4, DropNewest);\n    discard send(c, 1);\n    print(recv(c));\n}\n",
        mutants: &[
            "pub fn main() with Suspend {\n    let c: Channel[Int] = channel(8);\n    discard send(c, 1);\n    print(recv(c));\n}\n",
            "pub fn main() with Suspend {\n    let c: Channel[Int] = channel(8, Unbounded);\n    discard send(c, 1);\n    print(recv(c));\n}\n",
            "pub fn main() with Suspend {\n    let c: Channel[Int] = channel(8, 0);\n    discard send(c, 1);\n    print(recv(c));\n}\n",
        ],
    },
    // ----- R-CHN-5 (E1205), B1305-M3: channel closed state is not queryable via is_closed -----
    Case {
        rule: "R-CHN-5",
        code: "E1205",
        ok: "pub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    discard send(tx, 1);\n    print(recv(rx));\n}\n",
        mutants: &[
            "pub fn main() with Suspend {\n    let ch: Channel[Int] = channel(4, Block);\n    print(ch.is_closed());\n}\n",
            "pub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    print(tx.is_closed());\n}\n",
            "pub fn main() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    print(rx.is_closed());\n}\n",
        ],
    },
    // ----- R-CAN-2 (E0802), B1305-M3: nocancel cannot suppress cancellation checks -----
    Case {
        rule: "R-CAN-2",
        code: "E0802",
        ok: "fn work(n: Int): Int with Suspend {\n    yield();\n    n + 1\n}\npub fn main() with Suspend {\n    print(work(1));\n}\n",
        mutants: &[
            "nocancel fn work(n: Int): Int with Suspend {\n    yield();\n    n + 1\n}\npub fn main() with Suspend {\n    print(work(1));\n}\n",
            "pub nocancel fn work(n: Int): Int {\n    n + 1\n}\npub fn main() {\n    print(work(1));\n}\n",
            "nocancel idempotent fn work(n: Int): Int {\n    n + 1\n}\npub fn main() {\n    print(work(1));\n}\n",
        ],
    },
    // ----- R-CAN-4 (E0805), B1305-M3: a suspending on_unwind needs a deadline -----
    Case {
        rule: "R-CAN-4",
        code: "E0805",
        ok: "enum DocError { Closed }\nimpl Error for DocError { code: \"E_DOC\", retryable: false, personal: false }\nresource type Doc closes DocError {\n    fd: Int,\n    on_unwind(self) deadline 10 {\n        yield();\n        discard self.close();\n    }\n}\npub fn main() with Suspend {\n    let d = Doc { fd: 1 };\n    discard d.close();\n}\n",
        mutants: &[
            "enum DocError { Closed }\nimpl Error for DocError { code: \"E_DOC\", retryable: false, personal: false }\nresource type Doc closes DocError {\n    fd: Int,\n    on_unwind(self) {\n        yield();\n        discard self.close();\n    }\n}\npub fn main() with Suspend {\n    let d = Doc { fd: 1 };\n    discard d.close();\n}\n",
            "enum DocError { Closed }\nimpl Error for DocError { code: \"E_DOC\", retryable: false, personal: false }\nresource type Doc closes DocError {\n    fd: Int,\n    on_unwind(self) {\n        let ch: Channel[Int] = channel(1, Block);\n        discard recv(ch);\n        discard self.close();\n    }\n}\npub fn main() with Suspend {\n    let d = Doc { fd: 1 };\n    discard d.close();\n}\n",
            "enum DocError { Closed }\nimpl Error for DocError { code: \"E_DOC\", retryable: false, personal: false }\nfn pause(): Int { yield(); 1 }\nresource type Doc closes DocError {\n    fd: Int,\n    on_unwind(self) {\n        discard pause();\n        discard self.close();\n    }\n}\npub fn main() with Suspend {\n    let d = Doc { fd: 1 };\n    discard d.close();\n}\n",
        ],
    },
    // ----- R-OPS-1 (E1401), B1305-M4: arithmetic, remainder and comparisons require matching numeric types -----
    Case {
        rule: "R-OPS-1",
        code: "E1401",
        ok: "pub fn main() {\n    let a: Int32 = 17;\n    let b: Int32 = 5;\n    let r: Int32 = a % b;\n    if r < b { print(r); }\n}\n",
        mutants: &[
            "pub fn main() {\n    print(true % false);\n}\n",
            "pub fn main() {\n    let a: Int32 = 5;\n    let b: Int = 2;\n    print(a % b);\n}\n",
            "pub fn main() {\n    let a: Int16 = 3;\n    let b: UInt16 = 4;\n    if a < b { print(1); }\n}\n",
            "pub fn main() {\n    print(1.5 % 0.5);\n}\n",
        ],
    },
    // ----- R-OPS-2 (E1401), B1305-M4: logical operators require Bool operands -----
    Case {
        rule: "R-OPS-2",
        code: "E1401",
        ok: "pub fn main() {\n    let a = true;\n    let b = false;\n    if !b && (a || b) { print(1); }\n}\n",
        mutants: &[
            "pub fn main() {\n    let x = !1;\n    print(x);\n}\n",
            "pub fn main() {\n    if 1 && true { print(1); }\n}\n",
            "pub fn main() {\n    if false || \"no\" { print(1); }\n}\n",
            "pub fn main() {\n    if 1 || false { print(1); }\n}\n",
        ],
    },
    // ----- R-OPS-3 (E1401), B1305-M4: bitwise operators require matching integer types -----
    Case {
        rule: "R-OPS-3",
        code: "E1401",
        ok: "pub fn main() {\n    let a = 5;\n    let b = 3;\n    let c = (~a) & (b | 1) ^ 2;\n    print(c);\n}\n",
        mutants: &[
            "pub fn main() {\n    let x = ~true;\n    print(x);\n}\n",
            "pub fn main() {\n    let a: Int32 = 1;\n    let b: Int64 = 2;\n    print(a & b);\n}\n",
            "pub fn main() {\n    let x = 1.5 | 2.5;\n    print(x);\n}\n",
            "pub fn main() {\n    let x = true ^ false;\n    print(x);\n}\n",
        ],
    },
    // ----- R-OPS-4 (E1401), B1305-M4: shifts require integer operands and integer shift counts -----
    Case {
        rule: "R-OPS-4",
        code: "E1401",
        ok: "pub fn main() {\n    let b: UInt8 = 2;\n    let x = 1 << b;\n    let y = x >> 1;\n    print(y);\n}\n",
        mutants: &[
            "pub fn main() {\n    print(1 << true);\n}\n",
            "pub fn main() {\n    print(\"x\" >> 1);\n}\n",
            "pub fn main() {\n    print(1 >> 2.0);\n}\n",
            "pub fn main() {\n    print(true << 1);\n}\n",
        ],
    },
    // ----- R-OPS-5 (E1401), B1305-M4: operator precedence (&, <<, unary ! bind tighter than ==) -----
    Case {
        rule: "R-OPS-5",
        code: "E1401",
        ok: "pub fn main() {\n    let a = 1 & 2 == 0;\n    let b = !(1 == 0);\n    let c = 1 << 2 + 1;\n    if a && b { print(c); }\n}\n",
        mutants: &[
            "pub fn main() {\n    if true == 1 & 2 { print(1); }\n}\n",
            "pub fn main() {\n    if 1 << true == 2 { print(1); }\n}\n",
            "pub fn main() {\n    let x = !1 == 0;\n    print(x);\n}\n",
            "pub fn main() {\n    if true == 1 | 2 { print(1); }\n}\n",
        ],
    },
    // ----- R-CNV-1 (E0116), B1305-M4: ConvertError is built in and cannot be declared by user code -----
    Case {
        rule: "R-CNV-1",
        code: "E0116",
        ok: "enum ParseFail { Bad }\npub fn main() {\n    match parse_int(\"42\") {\n        Ok(n) => print(n),\n        Err(_) => print(0),\n    }\n}\n",
        mutants: &[
            "enum ConvertError { Bad }\npub fn main() {}\n",
            "struct ConvertError { code: Int }\npub fn main() {}\n",
            "unique type ConvertError { code: Int }\npub fn main() {}\n",
        ],
    },
    // ----- R-CNV-2 (E1401), B1305-M4: int_str takes Int and returns Str -----
    Case {
        rule: "R-CNV-2",
        code: "E1401",
        ok: "pub fn main() {\n    let s: Str = int_str(42);\n    print(s);\n}\n",
        mutants: &[
            "pub fn main() {\n    print(int_str(\"x\"));\n}\n",
            "pub fn main() {\n    print(int_str(true));\n}\n",
            "pub fn main() {\n    let n: Int = int_str(7);\n    print(n);\n}\n",
            "pub fn main() {\n    print(int_str(1.5));\n}\n",
        ],
    },
    // ----- R-OUT-1 (E1401), B1305-M4: raw_line takes a read Bytes buffer and returns Unit -----
    Case {
        rule: "R-OUT-1",
        code: "E1401",
        ok: "pub fn main() {\n    let b = bytes_from_str(\"READY\");\n    raw_line(b);\n}\n",
        mutants: &[
            "pub fn main() {\n    raw_line(\"not-bytes\");\n}\n",
            "pub fn main() {\n    raw_line(42);\n}\n",
            "pub fn main() {\n    let x: Int = raw_line(bytes_from_str(\"ok\"));\n    print(x);\n}\n",
            "pub fn main() {\n    raw_line(true);\n}\n",
        ],
    },
    // ----- R-TMP-3 (E0104), B1305-M4: borrow-returning call cannot borrow from a temporary or temporary field -----
    Case {
        rule: "R-TMP-3",
        code: "E0104",
        ok: "unique type Holder { buf: Bytes }\nfn make_holder(n: Int): Holder { Holder { buf: bytes_new(n) } }\nfn head_slice(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 1) }\npub fn main() {\n    let h = make_holder(4);\n    let s = head_slice(h.buf);\n    print(bytes_len(s));\n}\n",
        mutants: &[
            "fn head_slice(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 1) }\npub fn main() {\n    let s = head_slice(bytes_new(4));\n    print(bytes_len(s));\n}\n",
            "unique type Holder { buf: Bytes }\nfn make_holder(n: Int): Holder { Holder { buf: bytes_new(n) } }\nfn head_slice(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 1) }\npub fn main() {\n    let s = head_slice(make_holder(4).buf);\n    print(bytes_len(s));\n}\n",
            "unique type Holder { buf: Bytes }\nfn make_holder(n: Int): Holder { Holder { buf: bytes_new(n) } }\nfn head_slice(b: borrow Bytes): borrow[b] Slice { slice(b, 0, 1) }\npub fn main() {\n    let s = head_slice({ make_holder(4).buf });\n    print(bytes_len(s));\n}\n",
        ],
    },
    // ----- R-RVR-1 (E1101), B1305-M5: direct, mutual, and inferred-Suspend cyclic recursion -----
    Case {
        rule: "R-RVR-1",
        code: "E1101",
        ok: "fn count_down(n: Int): Int {\n    if n <= 0 { 0 } else { count_down(n - 1) }\n}\nfn step(n: Int): Int with Suspend {\n    yield();\n    n\n}\npub fn main() with Suspend {\n    print(step(count_down(3)));\n}\n",
        mutants: &[
            "fn pump(ch: Channel[Int]): Int with Suspend {\n    let x = recv(ch);\n    pump(ch) + x\n}\npub fn main() with Suspend {\n    let ch: Channel[Int] = channel(1, Block);\n    print(pump(ch));\n}\n",
            "fn ping(n: Int): Int with Suspend { pong(n) }\nfn pong(n: Int): Int with Suspend {\n    yield();\n    if n <= 0 { 0 } else { ping(n - 1) }\n}\npub fn main() with Suspend { print(ping(1)); }\n",
            "fn f(n: Int): Int with Suspend { g(n) }\nfn g(n: Int): Int with Suspend { h(n) }\nfn h(n: Int): Int {\n    yield();\n    if n <= 0 { 0 } else { f(n - 1) }\n}\npub fn main() with Suspend { print(f(1)); }\n",
        ],
    },
    // ----- R-SND-1 (E0401), B1305-M5: Cell is not Send across channels, spawn, join, or race -----
    Case {
        rule: "R-SND-1",
        code: "E0401",
        ok: "struct Plain { n: Int }\nfn take(p: Plain): Int { p.n }\npub fn main() with Spawn, Suspend {\n    let ch: Channel[Plain] = channel(2, Block);\n    discard send(ch, Plain { n: 1 });\n    let h = spawn take(recv(ch));\n    print(h.join());\n}\n",
        mutants: &[
            "pub fn send_cell(ch: Channel[Cell[Int]], c: Cell[Int]) with Suspend {\n    discard send(ch, c);\n}\npub fn main() {}\n",
            "fn child(c: Cell[Int]) { print(1); }\npub fn go(c: Cell[Int]) with Spawn {\n    spawn child(c);\n}\npub fn main() {}\n",
            "fn ret_cell(): Cell[Int] with Suspend {\n    let ch: Channel[Cell[Int]] = channel(1, Block);\n    recv(ch)\n}\npub fn main() with Spawn, Suspend {\n    let h = spawn ret_cell();\n    discard h.join();\n}\n",
        ],
    },
    // ----- R-META-1 (E0707), B1305-M5: unregistered attributes on fn, struct, and enum -----
    Case {
        rule: "R-META-1",
        code: "E0707",
        ok: "@repr(c)\nstruct Header { magic: Int32 }\npub fn main() {\n    let h = Header { magic: 1 };\n    print(h.magic);\n}\n",
        mutants: &[
            "@inline\nfn add(a: Int, b: Int): Int { a + b }\npub fn main() { print(add(1, 2)); }\n",
            "@derive_debug\nstruct Header { magic: Int32 }\npub fn main() {}\n",
            "@packed\nenum Kind { A, B }\npub fn main() {}\n",
        ],
    },
];

/// A package-tree case (lane 180, H7): `ok` and each mutant are whole trees (relative file name, text) written to disk
/// and loaded from `entry` the way a build loads them. A mutant is killed iff the analysis reports `code`.
struct PkgCase {
    rule: &'static str,
    code: &'static str,
    ok: &'static [(&'static str, &'static str)],
    entry: &'static str,
    mutants: &'static [&'static [(&'static str, &'static str)]],
}

/// R-TRT-10 (E0608): a sealed trait's implementors are types of the trait's own package, in its own directory.
/// The `ok` tree is the shapes package of the pkg_tests lane 180 cases; each mutant moves or duplicates one impl.
const PKG_CASES: &[PkgCase] = &[PkgCase {
    rule: "R-TRT-10",
    code: "E0608",
    ok: &[
        ("shapes/caiman.toml", "package = \"shapes\"\nlayer = 1\nexposes = [\"*\"]\n"),
        ("shapes/lib.cm", "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\n"),
        ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"shapes\"]\nexposes = [\"*\"]\n"),
        ("app/main.cm", "import shapes.lib;\nfn kind(d: dyn Shape): Int {\n    match d {\n        Sq(s) => s.side,\n        _ => 0,\n    }\n}\npub fn main() {\n    let d: dyn Shape = Sq{side: 3};\n    print(d.area());\n    print(kind(d));\n}\n"),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) the impl moves to app, for a struct defined in app
        &[
            ("shapes/caiman.toml", "package = \"shapes\"\nlayer = 1\nexposes = [\"*\"]\n"),
            ("shapes/lib.cm", "sealed trait Shape {\n    fn area(borrow self): Int;\n}\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"shapes\"]\nexposes = [\"*\"]\n"),
            ("app/main.cm", "import shapes.lib;\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nfn kind(d: dyn Shape): Int {\n    match d {\n        Sq(s) => s.side,\n        _ => 0,\n    }\n}\npub fn main() {\n    let d: dyn Shape = Sq{side: 3};\n    print(d.area());\n    print(kind(d));\n}\n"),
        ],
        // (b) removed (lane 158): a module cannot split an item, so an impl split across an include no longer exists.
        // (c) a dependency package `app2` implements Shape for its own type Sq2
        &[
            ("shapes/caiman.toml", "package = \"shapes\"\nlayer = 1\nexposes = [\"*\"]\n"),
            ("shapes/lib.cm", "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"shapes\", \"app2\"]\nexposes = [\"*\"]\n"),
            ("app/main.cm", "import shapes.lib;\nimport app2.impl;\nfn kind(d: dyn Shape): Int {\n    match d {\n        Sq(s) => s.side,\n        _ => 0,\n    }\n}\npub fn main() {\n    let d: dyn Shape = Sq{side: 3};\n    print(d.area());\n    print(kind(d));\n}\n"),
            ("app2/caiman.toml", "package = \"app2\"\nlayer = 2\ndepends = [\"shapes\"]\nexposes = [\"*\"]\n"),
            ("app2/impl.cm", "import shapes.lib;\nstruct Sq2 { side: Int }\nimpl Shape for Sq2 {\n    fn area(borrow self): Int { self.side }\n}\n"),
        ],
        // (d) the shapes package implements Shape for a type defined in a third package, lib
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"*\"]\n"),
            ("lib/types.cm", "struct Foo { k: Int }\n"),
            ("shapes/caiman.toml", "package = \"shapes\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"*\"]\n"),
            ("shapes/lib.cm", "import lib.types;\nsealed trait Shape {\n    fn area(borrow self): Int;\n}\nimpl Shape for Foo {\n    fn area(borrow self): Int { self.k }\n}\npub fn mk(): dyn Shape { Foo{k: 3} }\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"shapes\"]\nexposes = [\"*\"]\n"),
            ("app/main.cm", "import shapes.lib;\npub fn main() {\n    let d = mk();\n    print(d.area());\n}\n"),
        ],
    ],
}, PkgCase {
    // R-VIS-2 (E1505; E0702 merged into it by lane 158): an exposed item's signature names only exposed types of its own
    // package or types of a package in `shared`.
    rule: "R-VIS-2",
    code: "E1505",
    ok: &[
        ("acct/caiman.toml", "package = \"acct\"\nexposes = [\"Account\", \"open\"]\n"),
        ("acct/acct.cm", "struct Account { id: Int }\npub fn open(id: Int): Account { Account { id: id } }\n"),
        ("app/caiman.toml", "package = \"app\"\ndepends = [\"acct\"]\nexposes = [\"main\"]\n"),
        ("app/main.cm", "import acct.acct;\npub fn main() {\n    let a = open(7);\n    print(a.id);\n}\n"),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) the result type leaves `exposes`
        &[
            ("acct/caiman.toml", "package = \"acct\"\nexposes = [\"open\"]\n"),
            ("acct/acct.cm", "struct Account { id: Int }\npub fn open(id: Int): Account { Account { id: id } }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"acct\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import acct.acct;\npub fn main() {\n    let a = open(7);\n    print(a.id);\n}\n"),
        ],
        // (b) a second exposed function takes a parameter of a type the package does not expose
        &[
            ("acct/caiman.toml", "package = \"acct\"\nexposes = [\"Account\", \"open\", \"peek\"]\n"),
            ("acct/acct.cm", "struct Account { id: Int }\nstruct Secret { k: Int }\npub fn open(id: Int): Account { Account { id: id } }\npub fn peek(s: Secret): Int { s.k }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"acct\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import acct.acct;\npub fn main() {\n    let a = open(7);\n    print(a.id);\n}\n"),
        ],
        // (c) the exposed struct holds a field of a type the package does not expose
        &[
            ("acct/caiman.toml", "package = \"acct\"\nexposes = [\"Account\", \"open\"]\n"),
            ("acct/acct.cm", "struct Secret { k: Int }\nstruct Account { id: Int, s: Secret }\npub fn open(id: Int): Account { Account { id: id, s: Secret { k: 1 } } }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"acct\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import acct.acct;\npub fn main() {\n    let a = open(7);\n    print(a.id);\n}\n"),
        ],
    ],
}, PkgCase {
    // R-CTX-1 (E1501), lane 356 (B-905): an item that the manifest of its package does not expose is not used from another package.
    rule: "R-CTX-1",
    code: "E1501",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_M),
        ("lib/lib.cm", CTX_LIB),
        ("app/caiman.toml", CTX_APP_M),
        ("app/main.cm", CTX_APP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) a function of lib that is not in `exposes` is called
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    print(secret(1));\n}\n"),
        ],
        // (b) lib stops exposing the function that app calls
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"Cfg\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
        // (c) a struct of lib that is not in `exposes` is built
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    let h = Hidden { n: 1 };\n    print(h.n);\n}\n"),
        ],
        // (d) an unexposed sealed-trait implementor is downcast in a Pat::Or arm
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"Shape\", \"mk\"]\n"),
            ("lib/lib.cm", "sealed trait Shape { fn area(borrow self): Int; }\nstruct Hidden { secret: Int }\nimpl Shape for Hidden { fn area(borrow self): Int { self.secret } }\npub fn mk(): dyn Shape { Hidden { secret: 7 } }\n"),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    let d = mk();\n    let v = match d { Shape::Hidden(s) | Shape::Hidden(s) => s.secret, _ => 0 };\n    print(v);\n}\n"),
        ],
        // (e) an unexposed sealed-trait implementor is downcast inside a Pat::Nest (`is`) pattern
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"Shape\", \"mk\"]\n"),
            ("lib/lib.cm", "sealed trait Shape { fn area(borrow self): Int; }\nstruct Hidden { secret: Int }\nimpl Shape for Hidden { fn area(borrow self): Int { self.secret } }\npub fn mk(): dyn Shape { Hidden { secret: 7 } }\n"),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    let d = mk();\n    let v = if Some(d) is Some(Shape::Hidden(s)) { s.secret } else { 0 };\n    print(v);\n}\n"),
        ],
    ],
}, PkgCase {
    // R-CTX-2 (E1502): another package is used only when the manifest lists it in `depends`; a `@foreign(lib: X)` needs `[foreign.X]`.
    rule: "R-CTX-2",
    code: "E1502",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_FM),
        ("lib/lib.cm", CTX_LIB_F),
        ("app/caiman.toml", CTX_APP_M),
        ("app/main.cm", CTX_APP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) app has no `depends` key
        &[
            ("lib/caiman.toml", CTX_LIB_FM),
            ("lib/lib.cm", CTX_LIB_F),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\nexposes = [\"main\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
        // (b) app's `depends` is empty
        &[
            ("lib/caiman.toml", CTX_LIB_FM),
            ("lib/lib.cm", CTX_LIB_F),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = []\nexposes = [\"main\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
        // (c) the foreign library of lib's `@foreign` is not the one its manifest declares
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfg\"]\n[foreign.Zlibx]\nlink = \"z\"\nheader = \"zlib.h\"\n"),
            ("lib/lib.cm", CTX_LIB_F),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
    ],
}, PkgCase {
    // R-CTX-3 (E1503): the dependency graph between packages has no cycle (no layers here, so only the cycle rule can fire).
    rule: "R-CTX-3",
    code: "E1503",
    ok: &[
        ("util/caiman.toml", CTX_UTIL_M),
        ("util/util.cm", CTX_UTIL),
        ("lib/caiman.toml", CTX_MID_M),
        ("lib/lib.cm", CTX_MID),
        ("app/caiman.toml", CTX_TOP_M),
        ("app/main.cm", CTX_TOP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) util depends on lib, which depends on util
        &[
            ("util/caiman.toml", "package = \"util\"\ndepends = [\"lib\"]\nexposes = [\"u\"]\n"),
            ("util/util.cm", CTX_UTIL),
            ("lib/caiman.toml", CTX_MID_M),
            ("lib/lib.cm", CTX_MID),
            ("app/caiman.toml", CTX_TOP_M),
            ("app/main.cm", CTX_TOP),
        ],
        // (b) util depends on app, which depends on lib, which depends on util
        &[
            ("util/caiman.toml", "package = \"util\"\ndepends = [\"app\"]\nexposes = [\"u\"]\n"),
            ("util/util.cm", CTX_UTIL),
            ("lib/caiman.toml", CTX_MID_M),
            ("lib/lib.cm", CTX_MID),
            ("app/caiman.toml", CTX_TOP_M),
            ("app/main.cm", CTX_TOP),
        ],
        // (c) util depends on itself
        &[
            ("util/caiman.toml", "package = \"util\"\ndepends = [\"util\"]\nexposes = [\"u\"]\n"),
            ("util/util.cm", CTX_UTIL),
            ("lib/caiman.toml", CTX_MID_M),
            ("lib/lib.cm", CTX_MID),
            ("app/caiman.toml", CTX_TOP_M),
            ("app/main.cm", CTX_TOP),
        ],
    ],
}, PkgCase {
    // R-CTX-4 (E1504): a package depends only on a strictly lower layer.
    rule: "R-CTX-4",
    code: "E1504",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_M),
        ("lib/lib.cm", CTX_LIB),
        ("app/caiman.toml", CTX_APP_M),
        ("app/main.cm", CTX_APP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) lib is on the same layer as app
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 2\nexposes = [\"helper\", \"Cfg\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
        // (b) lib is on a higher layer than app
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 9\nexposes = [\"helper\", \"Cfg\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
        // (c) app drops below lib
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", "package = \"app\"\nlayer = 0\ndepends = [\"lib\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
    ],
}, PkgCase {
    // R-CTX-5 (E1505): the signature of an exposed item names no type of another package (anti-corruption rule).
    rule: "R-CTX-5",
    code: "E1505",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_M),
        ("lib/lib.cm", CTX_LIB),
        ("app/caiman.toml", CTX_WRAP_M),
        ("app/main.cm", CTX_WRAP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) an exposed function returns lib's Cfg
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_WRAP_M),
            ("app/main.cm", "import lib.lib;\nstruct Wrap { n: Int }\npub fn wrap(n: Int): Wrap {\n    Wrap { n: n }\n}\npub fn get(): Cfg {\n    Cfg { n: 1 }\n}\npub fn main() {\n    print(helper(wrap(1).n));\n}\n"),
        ],
        // (b) an exposed function takes lib's Cfg
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_WRAP_M),
            ("app/main.cm", "import lib.lib;\nstruct Wrap { n: Int }\npub fn wrap(n: Int): Wrap {\n    Wrap { n: n }\n}\npub fn put(c: Cfg): Int {\n    c.n\n}\npub fn main() {\n    print(helper(wrap(1).n));\n}\n"),
        ],
        // (c) an exposed function returns lib's Cfg inside an Option
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_WRAP_M),
            ("app/main.cm", "import lib.lib;\nstruct Wrap { n: Int }\npub fn wrap(n: Int): Wrap {\n    Wrap { n: n }\n}\npub fn opt(): Option[Cfg] {\n    None\n}\npub fn main() {\n    print(helper(wrap(1).n));\n}\n"),
        ],
    ],
}, PkgCase {
    // R-CTX-6 (E1506): the manifest exposes only items the package defines.
    rule: "R-CTX-6",
    code: "E1506",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_M),
        ("lib/lib.cm", CTX_LIB),
        ("app/caiman.toml", CTX_APP_M),
        ("app/main.cm", CTX_APP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) lib exposes a function it does not define
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfg\", \"nope\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
        // (b) lib exposes a misspelled type
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfq\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
        // (c) app exposes a function it does not define
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\", \"ghost\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
    ],
}, PkgCase {
    // R-CTX-7 (E1507): the manifest depends only on packages that exist.
    rule: "R-CTX-7",
    code: "E1507",
    ok: &[
        ("lib/caiman.toml", CTX_LIB_M),
        ("lib/lib.cm", CTX_LIB),
        ("app/caiman.toml", CTX_APP_M),
        ("app/main.cm", CTX_APP),
    ],
    entry: "app/main.cm",
    mutants: &[
        // (a) app lists a second dependency that does not exist
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\", \"ghost\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
        // (b) app's only dependency is misspelled
        &[
            ("lib/caiman.toml", CTX_LIB_M),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lb\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", CTX_APP),
        ],
        // (c) the leaf package lib depends on a package that does not exist
        &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\ndepends = [\"ghost\"]\nexposes = [\"helper\", \"Cfg\"]\n"),
            ("lib/lib.cm", CTX_LIB),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", CTX_APP),
        ],
    ],
},
    // ----- R-SIZE-1 (E1601), lane 562: a function one code line over max_fn_lines (level deny) -----
    PkgCase {
        rule: "R-SIZE-1",
        code: "E1601",
        ok: &[
            ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_fn_lines = 4\nmax_fn_lines_level = \"deny\"\n"),
            ("sz/main.cm", "fn f(x: Int): Int {\n    let a = x + 1;\n    a\n}\npub fn main() {}\n"),
        ],
        entry: "sz/main.cm",
        mutants: &[
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_fn_lines = 4\nmax_fn_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    let a = x + 1;\n    let b = a;\n    a\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_fn_lines = 4\nmax_fn_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int):\n    Int {\n    let a = x + 1;\n    a\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_fn_lines = 4\nmax_fn_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    let a = x\n        + 1;\n    a\n}\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-SIZE-2 (E1602), lane 562: a function nested one level over max_nesting (level deny) -----
    PkgCase {
        rule: "R-SIZE-2",
        code: "E1602",
        ok: &[
            ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_nesting = 1\nmax_nesting_level = \"deny\"\n"),
            ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
        ],
        entry: "sz/main.cm",
        mutants: &[
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_nesting = 1\nmax_nesting_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        if x > 5 { 1 } else { 3 }\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_nesting = 1\nmax_nesting_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        match x { 0 => 1, _ => 2 }\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_nesting = 1\nmax_nesting_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        while x > 9 { break; }\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_nesting = 1\nmax_nesting_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        for _ in 0..3 { break; }\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-SIZE-3 (E1603), lane 562: a function with one parameter over max_params (level deny) -----
    PkgCase {
        rule: "R-SIZE-3",
        code: "E1603",
        ok: &[
            ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_params = 2\nmax_params_level = \"deny\"\n"),
            ("sz/main.cm", "fn f(a: Int, b: Int): Int {\n    a + b\n}\npub fn main() {}\n"),
        ],
        entry: "sz/main.cm",
        mutants: &[
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_params = 2\nmax_params_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(a: Int, b: Int, c: Int): Int {\n    a + b\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_params = 2\nmax_params_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(a: Int, b: Int, c: borrow Bytes): Int {\n    a + b\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_params = 2\nmax_params_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(a: Int, b: Int, c: var Bytes): Int {\n    a + b\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_params = 2\nmax_params_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(a: Int, b: Int, c: Str): Int {\n    a + b\n}\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-SIZE-4 (E1604), lane 562: a function one point of cognitive complexity over max_cognitive (level deny) -----
    PkgCase {
        rule: "R-SIZE-4",
        code: "E1604",
        ok: &[
            ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_cognitive = 2\nmax_cognitive_level = \"deny\"\n"),
            ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
        ],
        entry: "sz/main.cm",
        mutants: &[
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_cognitive = 2\nmax_cognitive_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 && x < 9 {\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_cognitive = 2\nmax_cognitive_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        1\n    } else if x < -5 {\n        3\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_cognitive = 2\nmax_cognitive_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    if x > 0 {\n        f(x - 1)\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_cognitive = 2\nmax_cognitive_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(x: Int): Int {\n    while x > 99 { break; }\n    if x > 0 {\n        1\n    } else {\n        2\n    }\n}\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-SIZE-5 (E1605), lane 562: a file one code line over max_file_lines (level deny) -----
    PkgCase {
        rule: "R-SIZE-5",
        code: "E1605",
        ok: &[
            ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_file_lines = 4\nmax_file_lines_level = \"deny\"\n"),
            ("sz/main.cm", "fn f(): Int {\n    1\n}\npub fn main() {}\n"),
        ],
        entry: "sz/main.cm",
        mutants: &[
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_file_lines = 4\nmax_file_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(): Int {\n    1\n}\npub fn main() {}\nfn g(): Int { 2 }\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_file_lines = 4\nmax_file_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(): Int {\n    1\n}\npub fn main() {}\nstruct S { n: Int }\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_file_lines = 4\nmax_file_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(): Int {\n    let a = 1;\n    1\n}\npub fn main() {}\n"),
            ],
            &[
                ("sz/caiman.toml", "package = \"sz\"\nlayer = 1\nexposes = [\"*\"]\n[limits]\nmax_file_lines = 4\nmax_file_lines_level = \"deny\"\n"),
                ("sz/main.cm", "fn f(): Int {\n    1\n}\npub fn main() {}\nenum E { A, B }\n"),
            ],
        ],
    },
    // ----- R-RES-6 (E0506), B-2299: foreign Error enum matched without `_` (flat, Pat::Or, Pat::Nest) -----
    PkgCase {
        rule: "R-RES-6",
        code: "E0506",
        ok: &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"LibErr\", \"fail_lib\"]\n"),
            ("lib/lib.cm", "enum LibErr { A, B }\nimpl Error for LibErr { code: \"E_LIB\", retryable: false, personal: false }\npub fn fail_lib(): Result[LibErr, Int] { Err(LibErr::A) }\n"),
            ("app/caiman.toml", CTX_APP_M),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    let c = match fail_lib() { Err(LibErr::A) => 10, Err(_) => 20, Ok(v) => v };\n    print(c);\n}\n"),
        ],
        entry: "app/main.cm",
        mutants: &[
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"LibErr\", \"fail_lib\"]\n"),
                ("lib/lib.cm", "enum LibErr { A, B }\nimpl Error for LibErr { code: \"E_LIB\", retryable: false, personal: false }\npub fn fail_lib(): Result[LibErr, Int] { Err(LibErr::A) }\n"),
                ("app/caiman.toml", CTX_APP_M),
                ("app/main.cm", "import lib.lib;\nfn classify(e: LibErr): Int { match e { LibErr::A => 1, LibErr::B => 2 } }\npub fn main() { print(1); }\n"),
            ],
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"LibErr\", \"fail_lib\"]\n"),
                ("lib/lib.cm", "enum LibErr { A, B }\nimpl Error for LibErr { code: \"E_LIB\", retryable: false, personal: false }\npub fn fail_lib(): Result[LibErr, Int] { Err(LibErr::A) }\n"),
                ("app/caiman.toml", CTX_APP_M),
                ("app/main.cm", "import lib.lib;\nfn classify(e: LibErr): Int { match e { LibErr::A | LibErr::B => 1 } }\npub fn main() { print(1); }\n"),
            ],
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"LibErr\", \"fail_lib\"]\n"),
                ("lib/lib.cm", "enum LibErr { A, B }\nimpl Error for LibErr { code: \"E_LIB\", retryable: false, personal: false }\npub fn fail_lib(): Result[LibErr, Int] { Err(LibErr::A) }\n"),
                ("app/caiman.toml", CTX_APP_M),
                ("app/main.cm", "import lib.lib;\npub fn main() {\n    let c = match fail_lib() { Err(LibErr::A | LibErr::B) => 1, Ok(v) => v };\n    print(c);\n}\n"),
            ],
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"LibErr\", \"fail_lib\"]\n"),
                ("lib/lib.cm", "enum LibErr { A, B }\nimpl Error for LibErr { code: \"E_LIB\", retryable: false, personal: false }\npub fn fail_lib(): Result[LibErr, Int] { Err(LibErr::A) }\n"),
                ("app/caiman.toml", CTX_APP_M),
                ("app/main.cm", "import lib.lib;\npub fn main() {\n    let c = match fail_lib() { Err(LibErr::A) => 10, Err(LibErr::B) => 20, Ok(v) => v };\n    print(c);\n}\n"),
            ],
        ],
    },
    // ----- R-SIZE-6 (E1606), lane 562: a malformed `// allow:` directive in the default package (always an error) -----
    PkgCase {
        rule: "R-SIZE-6",
        code: "E1606",
        ok: &[
            ("main.cm", "// allow: too_long reason=\"one table\"\nfn big(): Int { 1 }\npub fn main() {}\n"),
        ],
        entry: "main.cm",
        mutants: &[
            &[
                ("main.cm", "// allow: too_long\nfn big(): Int { 1 }\npub fn main() {}\n"),
            ],
            &[
                ("main.cm", "// allow: too_long reason=\"\"\nfn big(): Int { 1 }\npub fn main() {}\n"),
            ],
            &[
                ("main.cm", "// allow: fn_too_long reason=\"one table\"\nfn big(): Int { 1 }\npub fn main() {}\n"),
            ],
            &[
                ("main.cm", "// allow: too_deep reason=\nfn big(): Int { 1 }\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-VIS-1 (E1501), B1305-M5: unexposed fn, struct, or trait cannot be used across package boundary -----
    PkgCase {
        rule: "R-VIS-1",
        code: "E1501",
        ok: &[
            ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Token\", \"Codec\"]\n"),
            ("lib/lib.cm", "pub fn helper(): Int { 7 }\nfn hidden(): Int { 1 }\nstruct Token { v: Int }\nstruct Secret { v: Int }\ntrait Codec { fn code(borrow self): Int; }\ntrait HiddenTrait { fn h(borrow self): Int; }\nimpl Codec for Token { fn code(borrow self): Int { self.v } }\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import lib.lib;\npub fn main() {\n    let t = Token { v: helper() };\n    print(t.code());\n}\n"),
        ],
        entry: "app/main.cm",
        mutants: &[
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Token\", \"Codec\"]\n"),
                ("lib/lib.cm", "pub fn helper(): Int { 7 }\nfn hidden(): Int { 1 }\nstruct Token { v: Int }\nstruct Secret { v: Int }\ntrait Codec { fn code(borrow self): Int; }\ntrait HiddenTrait { fn h(borrow self): Int; }\nimpl Codec for Token { fn code(borrow self): Int { self.v } }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import lib.lib;\npub fn main() { print(hidden()); }\n"),
            ],
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Token\", \"Codec\"]\n"),
                ("lib/lib.cm", "pub fn helper(): Int { 7 }\nfn hidden(): Int { 1 }\nstruct Token { v: Int }\nstruct Secret { v: Int }\ntrait Codec { fn code(borrow self): Int; }\ntrait HiddenTrait { fn h(borrow self): Int; }\nimpl Codec for Token { fn code(borrow self): Int { self.v } }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import lib.lib;\npub fn main() {\n    let s = Secret { v: 1 };\n    print(s.v);\n}\n"),
            ],
            &[
                ("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Token\", \"Codec\"]\n"),
                ("lib/lib.cm", "pub fn helper(): Int { 7 }\nfn hidden(): Int { 1 }\nstruct Token { v: Int }\nstruct Secret { v: Int }\ntrait Codec { fn code(borrow self): Int; }\ntrait HiddenTrait { fn h(borrow self): Int; }\nimpl Codec for Token { fn code(borrow self): Int { self.v } }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import lib.lib;\nstruct Local { v: Int }\nimpl HiddenTrait for Local { fn h(borrow self): Int { self.v } }\npub fn main() { print(Local { v: 1 }.h()); }\n"),
            ],
        ],
    },
    // ----- R-VIS-3 (E1502), B1305-M5: cross-package import or use requires manifest depends -----
    PkgCase {
        rule: "R-VIS-3",
        code: "E1502",
        ok: &[
            ("core/caiman.toml", "package = \"core\"\nlayer = 1\nexposes = [\"base\"]\n"),
            ("core/core.cm", "pub fn base(): Int { 1 }\n"),
            ("mid/caiman.toml", "package = \"mid\"\nlayer = 2\ndepends = [\"core\"]\nexposes = [\"wrap\"]\n"),
            ("mid/mid.cm", "import core.core;\npub fn wrap(): Int { base() + 1 }\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"mid\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import mid.mid;\npub fn main() { print(wrap()); }\n"),
        ],
        entry: "app/main.cm",
        mutants: &[
            &[
                ("core/caiman.toml", "package = \"core\"\nlayer = 1\nexposes = [\"base\"]\n"),
                ("core/core.cm", "pub fn base(): Int { 1 }\n"),
                ("mid/caiman.toml", "package = \"mid\"\nlayer = 2\ndepends = [\"core\"]\nexposes = [\"wrap\"]\n"),
                ("mid/mid.cm", "import core.core;\npub fn wrap(): Int { base() + 1 }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 3\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import mid.mid;\npub fn main() { print(wrap()); }\n"),
            ],
            &[
                ("core/caiman.toml", "package = \"core\"\nlayer = 1\nexposes = [\"base\"]\n"),
                ("core/core.cm", "pub fn base(): Int { 1 }\n"),
                ("mid/caiman.toml", "package = \"mid\"\nlayer = 2\ndepends = [\"core\"]\nexposes = [\"wrap\"]\n"),
                ("mid/mid.cm", "import core.core;\npub fn wrap(): Int { base() + 1 }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"mid\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import core.core;\nimport mid.mid;\npub fn main() { print(base() + wrap()); }\n"),
            ],
            &[
                ("core/caiman.toml", "package = \"core\"\nlayer = 1\nexposes = [\"base\"]\n"),
                ("core/core.cm", "pub fn base(): Int { 1 }\n"),
                ("mid/caiman.toml", "package = \"mid\"\nlayer = 2\ndepends = []\nexposes = [\"wrap\"]\n"),
                ("mid/mid.cm", "import core.core;\npub fn wrap(): Int { base() + 1 }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"mid\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import mid.mid;\npub fn main() { print(wrap()); }\n"),
            ],
        ],
    },
    // ----- R-VIS-4 (E1503), B1305-M5: package dependency graph must be acyclic -----
    PkgCase {
        rule: "R-VIS-4",
        code: "E1503",
        ok: &[
            ("a/caiman.toml", "package = \"a\"\nexposes = [\"fa\"]\n"),
            ("a/a.cm", "pub fn fa(): Int { 1 }\n"),
            ("b/caiman.toml", "package = \"b\"\ndepends = [\"a\"]\nexposes = [\"fb\"]\n"),
            ("b/b.cm", "import a.a;\npub fn fb(): Int { fa() + 1 }\n"),
            ("c/caiman.toml", "package = \"c\"\ndepends = [\"b\"]\nexposes = [\"main\"]\n"),
            ("c/main.cm", "import b.b;\npub fn main() { print(fb()); }\n"),
        ],
        entry: "c/main.cm",
        mutants: &[
            &[
                ("a/caiman.toml", "package = \"a\"\ndepends = [\"b\"]\nexposes = [\"fa\"]\n"),
                ("a/a.cm", "pub fn fa(): Int { 1 }\n"),
                ("b/caiman.toml", "package = \"b\"\ndepends = [\"a\"]\nexposes = [\"fb\"]\n"),
                ("b/b.cm", "import a.a;\npub fn fb(): Int { fa() + 1 }\n"),
                ("c/caiman.toml", "package = \"c\"\ndepends = [\"b\"]\nexposes = [\"main\"]\n"),
                ("c/main.cm", "import b.b;\npub fn main() { print(fb()); }\n"),
            ],
            &[
                ("a/caiman.toml", "package = \"a\"\ndepends = [\"c\"]\nexposes = [\"fa\"]\n"),
                ("a/a.cm", "pub fn fa(): Int { 1 }\n"),
                ("b/caiman.toml", "package = \"b\"\ndepends = [\"a\"]\nexposes = [\"fb\"]\n"),
                ("b/b.cm", "import a.a;\npub fn fb(): Int { fa() + 1 }\n"),
                ("c/caiman.toml", "package = \"c\"\ndepends = [\"b\"]\nexposes = [\"main\"]\n"),
                ("c/main.cm", "import b.b;\npub fn main() { print(fb()); }\n"),
            ],
            &[
                ("a/caiman.toml", "package = \"a\"\ndepends = [\"a\"]\nexposes = [\"fa\"]\n"),
                ("a/a.cm", "pub fn fa(): Int { 1 }\n"),
                ("b/caiman.toml", "package = \"b\"\ndepends = [\"a\"]\nexposes = [\"fb\"]\n"),
                ("b/b.cm", "import a.a;\npub fn fb(): Int { fa() + 1 }\n"),
                ("c/caiman.toml", "package = \"c\"\ndepends = [\"b\"]\nexposes = [\"main\"]\n"),
                ("c/main.cm", "import b.b;\npub fn main() { print(fb()); }\n"),
            ],
        ],
    },
    // ----- R-VIS-6 (E0706), B1305-M5: aggregate holds no other aggregate by value (direct, Option, wrapper, cross-pkg) -----
    PkgCase {
        rule: "R-VIS-6",
        code: "E0706",
        ok: &[
            ("bill/caiman.toml", "package = \"bill\"\nlayer = 1\nexposes = [\"Invoice\"]\naggregates = [\"Invoice\"]\n"),
            ("bill/bill.cm", "struct Invoice { id: Int }\n"),
            ("ord/caiman.toml", "package = \"ord\"\nlayer = 2\ndepends = [\"bill\"]\nexposes = [\"Order\", \"main\"]\naggregates = [\"Order\"]\n"),
            ("ord/ord.cm", "import bill.bill;\nstruct Order { inv_id: Int }\npub fn main() { let o = Order { inv_id: 1 }; print(o.inv_id); }\n"),
        ],
        entry: "ord/ord.cm",
        mutants: &[
            &[
                ("bill/caiman.toml", "package = \"bill\"\nlayer = 1\nexposes = [\"Invoice\"]\naggregates = [\"Invoice\"]\n"),
                ("bill/bill.cm", "struct Invoice { id: Int }\n"),
                ("ord/caiman.toml", "package = \"ord\"\nlayer = 2\ndepends = [\"bill\"]\nexposes = [\"*\"]\naggregates = [\"Tag\", \"Order\"]\n"),
                ("ord/ord.cm", "import bill.bill;\nstruct Tag { v: Int }\nstruct Order { t: Tag }\npub fn main() {}\n"),
            ],
            &[
                ("bill/caiman.toml", "package = \"bill\"\nlayer = 1\nexposes = [\"Invoice\"]\naggregates = [\"Invoice\"]\n"),
                ("bill/bill.cm", "struct Invoice { id: Int }\n"),
                ("ord/caiman.toml", "package = \"ord\"\nlayer = 2\ndepends = [\"bill\"]\nexposes = [\"*\"]\naggregates = [\"Tag\", \"Order\"]\n"),
                ("ord/ord.cm", "import bill.bill;\nstruct Tag { v: Int }\nstruct Order { t: Option[Tag] }\npub fn main() {}\n"),
            ],
            &[
                ("bill/caiman.toml", "package = \"bill\"\nlayer = 1\nexposes = [\"Invoice\"]\naggregates = [\"Invoice\"]\n"),
                ("bill/bill.cm", "struct Invoice { id: Int }\n"),
                ("ord/caiman.toml", "package = \"ord\"\nlayer = 2\ndepends = [\"bill\"]\nexposes = [\"*\"]\naggregates = [\"Tag\", \"Order\"]\n"),
                ("ord/ord.cm", "import bill.bill;\nstruct Tag { v: Int }\nstruct Wrap { t: Tag }\nstruct Order { w: Wrap }\npub fn main() {}\n"),
            ],
            &[
                ("bill/caiman.toml", "package = \"bill\"\nlayer = 1\nexposes = [\"Invoice\"]\naggregates = [\"Invoice\"]\n"),
                ("bill/bill.cm", "struct Invoice { id: Int }\n"),
                ("ord/caiman.toml", "package = \"ord\"\nlayer = 2\ndepends = [\"bill\"]\nexposes = [\"Order\", \"main\"]\naggregates = [\"Order\"]\n"),
                ("ord/ord.cm", "import bill.bill;\nstruct Order { inv: Invoice }\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-TRT-2 (E0602), B1305-M5: orphan rule for trait impls across packages and builtin Error -----
    PkgCase {
        rule: "R-TRT-2",
        code: "E0602",
        ok: &[
            ("tr/caiman.toml", "package = \"tr\"\nlayer = 1\nexposes = [\"Show\", \"Tag\"]\n"),
            ("tr/tr.cm", "trait Show { fn show(borrow self): Int; }\ntrait Tag { fn tag(borrow self): Int; }\n"),
            ("ty/caiman.toml", "package = \"ty\"\nlayer = 1\nexposes = [\"Boxed\", \"ForeignErr\"]\n"),
            ("ty/ty.cm", "struct Boxed { x: Int }\nenum ForeignErr { Bad }\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"tr\", \"ty\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import tr.tr;\nimport ty.ty;\nstruct Local { x: Int }\nimpl Show for Local { fn show(borrow self): Int { self.x } }\npub fn main() { let l = Local { x: 1 }; print(l.show()); }\n"),
        ],
        entry: "app/main.cm",
        mutants: &[
            &[
                ("tr/caiman.toml", "package = \"tr\"\nlayer = 1\nexposes = [\"Show\", \"Tag\"]\n"),
                ("tr/tr.cm", "trait Show { fn show(borrow self): Int; }\ntrait Tag { fn tag(borrow self): Int; }\n"),
                ("ty/caiman.toml", "package = \"ty\"\nlayer = 1\nexposes = [\"Boxed\", \"ForeignErr\"]\n"),
                ("ty/ty.cm", "struct Boxed { x: Int }\nenum ForeignErr { Bad }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"tr\", \"ty\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import tr.tr;\nimport ty.ty;\nimpl Show for Boxed { fn show(borrow self): Int { self.x } }\npub fn main() {}\n"),
            ],
            &[
                ("tr/caiman.toml", "package = \"tr\"\nlayer = 1\nexposes = [\"Show\", \"Tag\"]\n"),
                ("tr/tr.cm", "trait Show { fn show(borrow self): Int; }\ntrait Tag { fn tag(borrow self): Int; }\n"),
                ("ty/caiman.toml", "package = \"ty\"\nlayer = 1\nexposes = [\"Boxed\", \"ForeignErr\"]\n"),
                ("ty/ty.cm", "struct Boxed { x: Int }\nenum ForeignErr { Bad }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"tr\", \"ty\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import tr.tr;\nimport ty.ty;\nimpl Error for ForeignErr { code: \"E_FOR\", retryable: false, personal: false }\npub fn main() {}\n"),
            ],
            &[
                ("tr/caiman.toml", "package = \"tr\"\nlayer = 1\nexposes = [\"Show\", \"Tag\"]\n"),
                ("tr/tr.cm", "trait Show { fn show(borrow self): Int; }\ntrait Tag { fn tag(borrow self): Int; }\n"),
                ("ty/caiman.toml", "package = \"ty\"\nlayer = 1\nexposes = [\"Boxed\", \"ForeignErr\"]\n"),
                ("ty/ty.cm", "struct Boxed { x: Int }\nenum ForeignErr { Bad }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"tr\", \"ty\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import tr.tr;\nimport ty.ty;\nimpl Tag for Boxed { fn tag(borrow self): Int { self.x } }\npub fn main() {}\n"),
            ],
        ],
    },
    // ----- R-RES-6 (E0506), B1305-M5: 1-variant foreign error enum, qualified multi-variant, and inner match without `_` -----
    PkgCase {
        rule: "R-RES-6",
        code: "E0506",
        ok: &[
            ("auth/caiman.toml", "package = \"auth\"\nlayer = 1\nexposes = [\"AuthErr\", \"DiskErr\", \"check_auth\"]\n"),
            ("auth/auth.cm", "enum AuthErr { BadKey, Expired }\nimpl Error for AuthErr { code: \"E_AUTH\", retryable: false, personal: false }\nenum DiskErr { Full }\nimpl Error for DiskErr { code: \"E_DISK\", retryable: false, personal: false }\npub fn check_auth(): Result[AuthErr, Int] { Err(AuthErr::BadKey) }\n"),
            ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"auth\"]\nexposes = [\"main\"]\n"),
            ("app/main.cm", "import auth.auth;\nfn map_auth(e: AuthErr): Int { match e { AuthErr::BadKey => 1, _ => 2 } }\npub fn main() {\n    let v = match check_auth() { Ok(n) => n, Err(e) => map_auth(e) };\n    print(v);\n}\n"),
        ],
        entry: "app/main.cm",
        mutants: &[
            &[
                ("auth/caiman.toml", "package = \"auth\"\nlayer = 1\nexposes = [\"AuthErr\", \"DiskErr\", \"check_auth\"]\n"),
                ("auth/auth.cm", "enum AuthErr { BadKey, Expired }\nimpl Error for AuthErr { code: \"E_AUTH\", retryable: false, personal: false }\nenum DiskErr { Full }\nimpl Error for DiskErr { code: \"E_DISK\", retryable: false, personal: false }\npub fn check_auth(): Result[AuthErr, Int] { Err(AuthErr::BadKey) }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"auth\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import auth.auth;\nfn map_disk(d: DiskErr): Int { match d { DiskErr::Full => 1 } }\npub fn main() { print(1); }\n"),
            ],
            &[
                ("auth/caiman.toml", "package = \"auth\"\nlayer = 1\nexposes = [\"AuthErr\", \"DiskErr\", \"check_auth\"]\n"),
                ("auth/auth.cm", "enum AuthErr { BadKey, Expired }\nimpl Error for AuthErr { code: \"E_AUTH\", retryable: false, personal: false }\nenum DiskErr { Full }\nimpl Error for DiskErr { code: \"E_DISK\", retryable: false, personal: false }\npub fn check_auth(): Result[AuthErr, Int] { Err(AuthErr::BadKey) }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"auth\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import auth.auth;\nfn map_auth(e: AuthErr): Int { match e { AuthErr::BadKey => 1, AuthErr::Expired => 2 } }\npub fn main() { print(1); }\n"),
            ],
            &[
                ("auth/caiman.toml", "package = \"auth\"\nlayer = 1\nexposes = [\"AuthErr\", \"DiskErr\", \"check_auth\"]\n"),
                ("auth/auth.cm", "enum AuthErr { BadKey, Expired }\nimpl Error for AuthErr { code: \"E_AUTH\", retryable: false, personal: false }\nenum DiskErr { Full }\nimpl Error for DiskErr { code: \"E_DISK\", retryable: false, personal: false }\npub fn check_auth(): Result[AuthErr, Int] { Err(AuthErr::BadKey) }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"auth\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import auth.auth;\npub fn main() {\n    let v = match check_auth() {\n        Ok(n) => n,\n        Err(e) => match e { AuthErr::BadKey => 1, AuthErr::Expired => 2 },\n    };\n    print(v);\n}\n"),
            ],
        ],
    },
];

// Lane 356 (B-905): the trees of the R-CTX cases. lib (layer 1) exposes `helper` and `Cfg`; app (layer 2) depends on lib.
const CTX_LIB_M: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfg\"]\n";
const CTX_LIB: &str = "pub fn helper(x: Int): Int {\n    x\n}\nfn secret(x: Int): Int {\n    x\n}\nstruct Cfg { n: Int }\nstruct Hidden { n: Int }\n";
const CTX_LIB_FM: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfg\"]\n[foreign.Zlib]\nlink = \"z\"\nheader = \"zlib.h\"\n";
const CTX_LIB_F: &str = "pub fn helper(x: Int): Int {\n    x\n}\nfn secret(x: Int): Int {\n    x\n}\nstruct Cfg { n: Int }\nstruct Hidden { n: Int }\n@foreign(lib: Zlib, reason: \"r\")\nfn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];\n";
const CTX_APP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";
const CTX_APP: &str = "import lib.lib;\npub fn main() {\n    print(helper(1));\n}\n";
const CTX_WRAP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"*\"]\n";
const CTX_WRAP: &str = "import lib.lib;\nstruct Wrap { n: Int }\npub fn wrap(n: Int): Wrap {\n    Wrap { n: n }\n}\npub fn main() {\n    print(helper(wrap(1).n));\n}\n";
// the R-CTX-3 chain util <- lib <- app has no layers
const CTX_UTIL_M: &str = "package = \"util\"\nexposes = [\"u\"]\n";
const CTX_UTIL: &str = "pub fn u(x: Int): Int {\n    x\n}\n";
const CTX_MID_M: &str = "package = \"lib\"\ndepends = [\"util\"]\nexposes = [\"helper\"]\n";
const CTX_MID: &str = "import util.util;\npub fn helper(x: Int): Int {\n    u(x)\n}\n";
const CTX_TOP_M: &str = "package = \"app\"\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";
const CTX_TOP: &str = "import lib.lib;\npub fn main() {\n    print(helper(1));\n}\n";

/// The checker's verdict on one program.
enum Verdict {
    Accepted,
    Rejected(Vec<String>),
    Panicked,
}

/// Maps diagnostic messages to codes; an empty list is an accepted program.
fn verdict_of(msgs: Vec<String>) -> Verdict {
    if msgs.is_empty() {
        return Verdict::Accepted;
    }
    Verdict::Rejected(
        msgs.iter()
            .map(|m| match m.strip_prefix("error[") {
                Some(rest) => rest.split(']').next().unwrap_or("?").to_string(),
                None => "(no code)".to_string(),
            })
            .collect(),
    )
}

/// Runs the front end, collecting every diagnostic code. A panic is a verdict, not a test abort.
fn verdict(src: &str) -> Verdict {
    match std::panic::catch_unwind(|| front_end(src)) {
        Err(_) => Verdict::Panicked,
        Ok(Ok(_)) => Verdict::Accepted,
        Ok(Err(msgs)) => verdict_of(msgs),
    }
}

static TREE_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Writes the package tree under a fresh temp directory, loads it from `entry` and collects the analysis codes.
fn verdict_tree(files: &[(&str, &str)], entry: &str) -> Verdict {
    let dir = std::env::temp_dir().join(format!("caiman_mut_tree_{}_{}", std::process::id(), TREE_SEQ.fetch_add(1, Ordering::Relaxed)));
    for (rel, text) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).expect("tree directory");
        std::fs::write(&p, text).expect("tree file");
    }
    let entry_path = dir.join(entry).display().to_string();
    let run = std::panic::catch_unwind(|| match pkg::load(&entry_path) {
        Ok((w, lim)) => pkg::analyze(&w, &lim).errors,
        Err(e) => vec![e],
    });
    std::fs::remove_dir_all(&dir).ok();
    match run {
        Err(_) => Verdict::Panicked,
        Ok(msgs) => verdict_of(msgs),
    }
}

fn describe(v: &Verdict) -> String {
    match v {
        Verdict::Accepted => "accepted".to_string(),
        Verdict::Rejected(codes) => format!("rejected {:?}", codes),
        Verdict::Panicked => "panicked".to_string(),
    }
}

#[test]
fn mutation_suite() {
    let mut per_rule: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut ok_failures: Vec<String> = Vec::new();
    let mut survivors: Vec<(&str, usize, String)> = Vec::new();
    let mut wrong_code: Vec<String> = Vec::new();
    let (mut killed, mut total) = (0usize, 0usize);

    for case in CASES {
        if !matches!(verdict(case.ok), Verdict::Accepted) {
            let raw = front_end(case.ok).err().unwrap_or_default();
            ok_failures.push(format!("{}: ok base is {}: {:?}", case.rule, describe(&verdict(case.ok)), raw));
        }
        let row = per_rule.entry(case.rule).or_insert((0, 0));
        for (idx, mutant) in case.mutants.iter().enumerate() {
            total += 1;
            row.1 += 1;
            match verdict(mutant) {
                Verdict::Accepted => survivors.push((case.rule, idx, mutant.to_string())),
                Verdict::Rejected(codes) if codes.iter().any(|c| c == case.code) => {
                    killed += 1;
                    row.0 += 1;
                }
                other => wrong_code.push(format!(
                    "{} mutant {} wants {}, got {}",
                    case.rule,
                    idx,
                    case.code,
                    describe(&other)
                )),
            }
        }
    }

    for case in PKG_CASES {
        let ok = verdict_tree(case.ok, case.entry);
        if !matches!(ok, Verdict::Accepted) {
            ok_failures.push(format!("{}: ok tree is {}", case.rule, describe(&ok)));
        }
        let row = per_rule.entry(case.rule).or_insert((0, 0));
        for (idx, tree) in case.mutants.iter().enumerate() {
            total += 1;
            row.1 += 1;
            match verdict_tree(tree, case.entry) {
                Verdict::Accepted => survivors.push((case.rule, idx, format!("{:?}", tree))),
                Verdict::Rejected(codes) if codes.iter().any(|c| c == case.code) => {
                    killed += 1;
                    row.0 += 1;
                }
                other => wrong_code.push(format!(
                    "{} tree mutant {} wants {}, got {}",
                    case.rule,
                    idx,
                    case.code,
                    describe(&other)
                )),
            }
        }
    }

    // Lane 239 (A4, B-440): each escape route's mutant is killed with the code of its own route
    let rc = &ESCAPE_ROUTES;
    if !matches!(verdict(rc.ok), Verdict::Accepted) {
        let raw = front_end(rc.ok).err().unwrap_or_default();
        ok_failures.push(format!("{}: ok base is {}: {:?}", rc.rule, describe(&verdict(rc.ok)), raw));
    }
    let row = per_rule.entry(rc.rule).or_insert((0, 0));
    for (idx, (route, code, mutant)) in rc.routes.iter().enumerate() {
        total += 1;
        row.1 += 1;
        match verdict(mutant) {
            Verdict::Accepted => survivors.push((rc.rule, idx, mutant.to_string())),
            Verdict::Rejected(codes) if codes.iter().any(|c| c == *code) => {
                killed += 1;
                row.0 += 1;
            }
            other => wrong_code.push(format!(
                "{} mutant {} ({}) wants {}, got {}",
                rc.rule,
                idx,
                route,
                code,
                describe(&other)
            )),
        }
    }

    eprintln!("\nrule      killed/total");
    for (rule, (k, t)) in &per_rule {
        eprintln!("{:<9} {}/{}", rule, k, t);
    }
    let rate = if total == 0 { 0.0 } else { 100.0 * killed as f64 / total as f64 };
    eprintln!("kill rate: {}/{} = {:.1}%  ({} rules)", killed, total, rate, per_rule.len());

    // CAIMAN_WRITE_RULE_MUTATIONS=<path> writes {"R-X-1": [killed, total]} for tools/matrix_gen.py (lane 040)
    if let Ok(path) = std::env::var("CAIMAN_WRITE_RULE_MUTATIONS") {
        let body = per_rule.iter().map(|(r, (k, t))| format!("\"{}\": [{}, {}]", r, k, t)).collect::<Vec<_>>().join(",\n ");
        std::fs::write(&path, format!("{{\n {}\n}}\n", body)).expect("write rule mutations");
    }

    if !wrong_code.is_empty() {
        eprintln!("\nwrong code ({}):", wrong_code.len());
        for w in &wrong_code {
            eprintln!("  {}", w);
        }
    }
    if !survivors.is_empty() {
        eprintln!("\nsurvivors ({}):", survivors.len());
        for (rule, idx, src) in &survivors {
            eprintln!("  {} mutant {}: {:?}", rule, idx, src);
        }
    }

    let unknown: Vec<&(&str, usize, String)> = survivors
        .iter()
        .filter(|(r, i, _)| !KNOWN_SURVIVORS.iter().any(|(kr, ki)| kr == r && ki == i))
        .collect();
    assert!(ok_failures.is_empty(), "ok bases not accepted: {:#?}", ok_failures);
    assert!(
        wrong_code.is_empty(),
        "mutants rejected with a wrong code:\n  {}",
        wrong_code.join("\n  ")
    );
    assert!(
        unknown.is_empty(),
        "survivors not in KNOWN_SURVIVORS (soundness candidates, see lanes/done/004-survivors.md): {:?}",
        unknown.iter().map(|(r, i, _)| (*r, *i)).collect::<Vec<_>>()
    );
}

#[test]
fn r_reg_3_mutant_0_reports_e0203_first() {
    // Lane 193 (B-059): the lane 004 note (E0202 instead of E0203 for `fn leak(n: Int): Tree@a`) is stale. The mutant reports
    // E0203 as its first error, then E0201 and E0202, and mutation_suite counts it killed because E0203 is among the codes.
    let case = CASES.iter().find(|c| c.rule == "R-REG-3").expect("the R-REG-3 case exists");
    assert_eq!(case.code, "E0203");
    let src = case.mutants[0];
    assert!(src.contains("fn leak(n: Int): Tree@a"), "mutant 0 is the leak program: {src}");
    let raw = front_end(src).err().expect("mutant 0 is rejected");
    assert!(raw[0].starts_with("error[E0203]"), "first error line: {:?}", raw);
    match verdict(src) {
        Verdict::Rejected(codes) => {
            assert!(codes.iter().any(|c| c == "E0203"), "{:?}", codes);
            assert_eq!(codes[0], "E0203", "{:?}", codes);
        }
        other => panic!("{}", describe(&other)),
    }
}

#[test]
fn escape_routes_are_each_rejected_with_their_code() {
    // C3 of lane 239: every route is killed with its own code (a wrong code fails here, not only a survivor)
    let rc = &ESCAPE_ROUTES;
    assert!(matches!(verdict(rc.ok), Verdict::Accepted), "ok base is {}", describe(&verdict(rc.ok)));
    for (route, code, src) in rc.routes {
        match verdict(src) {
            Verdict::Rejected(c) if c.iter().any(|x| x == *code) => {}
            other => panic!("{} wants {}, got {}", route, code, describe(&other)),
        }
    }
}

// ----- Lane 126 (V3, B-256): the other-argument half of R-VAR-4 is the only guard against a buffer that moves while it is read -----

const ALIASED_PUSH: &str = "pub fn main() {\n    var b = bytes_with_cap(4);\n    bytes_push_be(b, 4, 305419896);\n    bytes_push_copy(b, b, 0, 4);\n    print(bytes_len(b));\n    print(bytes_get_be(b, 4, 4));\n}\n";

/// Emits `src` as C with the other-argument check bypassed, compiles it with ASan and UBSan, and returns its stdout and stderr.
fn run_aliased_c(src: &str) -> (String, String) {
    crate::types::BYPASS_R_VAR_4_ARGS.with(|b| b.set(true));
    let fe = front_end(src);
    crate::types::BYPASS_R_VAR_4_ARGS.with(|b| b.set(false));
    let (prog, _) = fe.expect("the front end accepts the program once the check is bypassed");
    let c = crate::cgen::emit(&prog).expect("C emitted");
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/r_var_4_mutant");
    std::fs::create_dir_all(&dir).unwrap();
    let (cfile, bin) = (dir.join("aliased.c"), dir.join("aliased"));
    std::fs::write(&cfile, c).unwrap();
    let cc = std::process::Command::new("gcc")
        .args(["-O0", "-g", "-w", "-fsanitize=undefined,address", "-o"])
        .arg(&bin)
        .arg(&cfile)
        .arg("-lm")
        .output()
        .unwrap();
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let r = std::process::Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "on").output().unwrap();
    (String::from_utf8_lossy(&r.stdout).to_string(), String::from_utf8_lossy(&r.stderr).to_string())
}

#[test]
fn r_var_4_mutant_bypassed_check_is_caught_by_a_sanitizer_or_the_differential() {
    // The unmutated checker rejects the program with E0118.
    assert!(matches!(verdict(ALIASED_PUSH), Verdict::Rejected(ref c) if c.iter().any(|x| x == "E0118")), "{}", describe(&verdict(ALIASED_PUSH)));
    // With the check bypassed the C run reports a sanitizer error.
    let (out, err) = run_aliased_c(ALIASED_PUSH);
    eprintln!("stdout: {:?}\nstderr: {}", out, err.lines().take(6).collect::<Vec<_>>().join("\n"));
    assert!(err.contains("AddressSanitizer") || err.contains("runtime error"), "no sanitizer report; stdout {:?}", out);
}
