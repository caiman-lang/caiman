//! Lane 139 tests: `Check(Bounds)` and `Check(Overflow)` as statements of their own (B-434), the verifier on a malformed
//! one, the exact failure semantics per operation and width, and the range pass of `mir_opt::eliminate_checks` (B-220):
//! what it removes and, as negative tests, what it must keep. Spec: docs/spec/CHECK_PRIMITIVES.md.

use crate::mir::*;
use crate::mir_opt::{count_checks, optimize};

struct Runs {
    base: MirProgram,
    opt: MirProgram,
    ast: crate::interp::RunOutput,
    mir0: crate::interp::RunOutput,
    mir1: crate::interp::RunOutput,
}

fn runs(src: &str) -> Runs {
    // The front end the binary runs: it also resolves the integer type of every operation.
    let (prog, _notes) = crate::front_end(src).unwrap_or_else(|d| panic!("front end rejects the program {}: {:?}", src, d));
    let rep = crate::checker::check(&prog);
    let (base, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let mut opt = base.clone();
    optimize(&mut opt);
    assert_eq!(crate::mir_verify::verify(&base), Vec::<String>::new());
    assert_eq!(crate::mir_verify::verify(&opt), Vec::<String>::new());
    let ast = crate::interp::run(&prog);
    let mir0 = crate::interp::run_mir(&prog, &base, None, Vec::new());
    let mir1 = crate::interp::run_mir(&prog, &opt, None, Vec::new());
    Runs { base, opt, ast, mir0, mir1 }
}

impl Runs {
    /// The three executions agree on the trace, the error text and the operations spent.
    fn agree(&self) -> &Self {
        for (name, m) in [("MIR", &self.mir0), ("MIR optimised", &self.mir1)] {
            assert_eq!(self.ast.trace, m.trace, "{} trace", name);
            assert_eq!(self.ast.error, m.error, "{} error", name);
            assert_eq!(self.ast.ops, m.ops, "{} operations", name);
        }
        self
    }

    fn error(&self) -> Option<String> {
        self.ast.error.as_deref().map(|e| e.split_once("`): ").or_else(|| e.split_once("`: ")).map_or(e, |x| x.1).to_string())
    }

    /// (bounds, overflow) checks before and after the pass.
    fn counts(&self) -> ((usize, usize), (usize, usize)) {
        (count_checks(&self.base), count_checks(&self.opt))
    }
}

fn has_check(m: &MirProgram, f: impl Fn(&Check) -> bool) -> bool {
    m.fns.iter().any(|func| func.blocks.iter().any(|b| b.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Check(c) if f(c)))))
}

#[test]
fn lowering_splits_the_checks_from_the_operations() {
    let r = runs("pub fn main() { var b = bytes_new(4); bytes_set(b, 1, 2); let s = slice(b, 0, 2); print(bytes_get(b, 1) + 1, bytes_len(s)); print(0 - bytes_len(b) * 2) }");
    r.agree();
    for want in [BoundsOp::Get, BoundsOp::Set, BoundsOp::Slice] {
        assert!(has_check(&r.base, |c| matches!(c, Check::Bounds { op, .. } if *op == want)), "{:?}", want);
    }
    assert!(has_check(&r.base, |c| matches!(c, Check::Overflow { r: Some(_), .. })));
    // No operation checks on its own once split.
    for f in &r.base.fns {
        for b in &f.blocks {
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Assign(_, Rvalue::Bin { op, checked: true, .. }) => {
                        use crate::parser::BinOp::*;
                        assert!(!matches!(op, Add | Sub | Mul | Div | Rem), "{:?} still checks itself", op);
                    }
                    StmtKind::Assign(_, Rvalue::Builtin { name, checked: true, .. }) => assert!(!matches!(name.as_str(), "bytes_get" | "slice")),
                    StmtKind::Mutate { name, checked: true, .. } => assert_ne!(name, "bytes_set"),
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn the_verifier_rejects_a_malformed_check() {
    let r = runs("pub fn main() { var b = bytes_new(4); print(bytes_get(b, 1) + 1) }");
    let ok = |m: &MirProgram| crate::mir_verify::verify(m);
    assert_eq!(ok(&r.base), Vec::<String>::new());
    // A string operand, a Bool operand, a constant buffer and a Slice without its length.
    let bad: [Box<dyn Fn(&mut Check)>; 4] = [
        Box::new(|c| {
            if let Check::Overflow { l, .. } = c {
                *l = Operand::Const(Const::Str("x".into()));
            }
        }),
        Box::new(|c| {
            if let Check::Overflow { r, .. } = c {
                *r = Some(Operand::Const(Const::Bool(true)));
            }
        }),
        Box::new(|c| {
            if let Check::Bounds { buf, .. } = c {
                *buf = Operand::Const(Const::Int(0));
            }
        }),
        Box::new(|c| {
            if let Check::Bounds { op, .. } = c {
                *op = BoundsOp::Slice;
            }
        }),
    ];
    for (i, mutate) in bad.iter().enumerate() {
        let mut m = r.base.clone();
        let mut hit = false;
        'outer: for f in &mut m.fns {
            for b in &mut f.blocks {
                for s in &mut b.stmts {
                    if let StmtKind::Check(c) = &mut s.kind {
                        let is_target = if i == 0 || i == 1 { matches!(c, Check::Overflow { r: Some(_), .. }) } else { matches!(c, Check::Bounds { .. }) };
                        if is_target {
                            mutate(c);
                            hit = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
        assert!(hit, "case {} found no check to corrupt", i);
        let errs = ok(&m);
        assert!(!errs.is_empty(), "case {} was accepted", i);
    }
    // A check on an operand the facts typed as a string is rejected too.
    let s = runs("pub fn main() { let a = \"x\"; let b = bytes_new(2); print(bytes_get(b, 0) + 1); print(a) }");
    let mut m = s.base.clone();
    let main = m.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let a = main.locals.iter().position(|l| l.name == "a").expect("local a");
    for b in &mut main.blocks {
        for st in &mut b.stmts {
            if let StmtKind::Check(Check::Overflow { l, .. }) = &mut st.kind {
                *l = Operand::Copy(a);
            }
        }
    }
    assert!(crate::mir_verify::verify(&m).iter().any(|e| e.contains("not an integer")));
}

/// `ty`, its minimum and maximum as source expressions.
const WIDTHS: [(&str, &str, &str); 8] = [
    ("Int8", "-128", "127"),
    ("Int16", "-32768", "32767"),
    ("Int32", "-2147483648", "2147483647"),
    ("Int64", "-9223372036854775807 - 1", "9223372036854775807"),
    ("UInt8", "0", "255"),
    ("UInt16", "0", "65535"),
    ("UInt32", "0", "4294967295"),
    ("UInt64", "0", "9223372036854775807 * 2 + 1"),
];

fn binop(ty: &str, op: &str, a: &str, b: &str) -> Runs {
    runs(&format!("fn f(a: {ty}, b: {ty}): {ty} {{ a {op} b }}\npub fn main() {{ print(f({a}, {b})) }}", ty = ty, op = op, a = a, b = b))
}

#[test]
fn checked_add_sub_mul_div_rem_fail_exactly_as_before_per_width() {
    const OVF: Option<&str> = Some("integer overflow");
    const DIV: Option<&str> = Some("division by zero or overflow");
    for (ty, min, max) in WIDTHS {
        let signed = !ty.starts_with('U');
        let mut cases: Vec<(&str, String, String, Option<&str>)> = vec![
            ("+", max.into(), "1".into(), OVF),
            ("+", "0".into(), "1".into(), None),
            ("-", if signed { min.into() } else { "0".into() }, "1".into(), OVF),
            ("-", "1".into(), "1".into(), None),
            ("*", max.into(), "2".into(), OVF),
            ("*", "1".into(), "1".into(), None),
            ("/", "1".into(), "0".into(), DIV),
            ("/", "6".into(), "3".into(), None),
            ("%", "1".into(), "0".into(), DIV),
            ("%", "7".into(), "3".into(), None),
        ];
        if signed {
            cases.push(("/", min.into(), "-1".into(), DIV));
            cases.push(("%", min.into(), "-1".into(), DIV));
            cases.push(("*", min.into(), "-1".into(), OVF));
        }
        for (op, a, b, want) in cases {
            let r = binop(ty, op, &a, &b);
            r.agree();
            assert_eq!(r.error().as_deref(), want, "{} {} {} {}", ty, a, op, b);
            assert!(has_check(&r.base, |c| matches!(c, Check::Overflow { r: Some(_), .. })), "{} {}: no Check(Overflow)", ty, op);
        }
        let neg = |arg: &str| runs(&format!("fn n(a: {ty}): {ty} {{ -a }}\npub fn main() {{ print(n({arg})) }}", ty = ty, arg = arg));
        let (bad, good) = if signed { (min, "1") } else { ("1", "0") };
        let (b, g) = (neg(bad), neg(good));
        b.agree();
        g.agree();
        assert_eq!(b.error().as_deref(), OVF, "{} -{}", ty, bad);
        assert_eq!(g.error(), None, "{} -{}", ty, good);
        assert!(has_check(&b.base, |c| matches!(c, Check::Overflow { r: None, .. })), "{}: no Check(Overflow) for Neg", ty);
    }
}

#[test]
fn bytes_get_set_and_slice_fail_exactly_as_before() {
    const OOB: Option<&str> = Some("bytes index out of range");
    // (statement, expected error) on a buffer of length 2 and capacity 2, and one of length 0 and capacity 4.
    let cases: [(&str, Option<&str>); 14] = [
        ("print(bytes_get(b, 1))", None),
        ("print(bytes_get(b, 2))", OOB),
        ("print(bytes_get(b, 0 - 1))", OOB),
        ("bytes_set(b, 1, 7)", None),
        ("bytes_set(b, 2, 7)", OOB),
        ("bytes_set(b, 3, 7)", OOB),
        ("bytes_set(b, 0 - 1, 7)", OOB),
        ("print(bytes_len(slice(b, 1, 1)))", None),
        ("print(bytes_len(slice(b, 2, 0)))", None),
        ("print(bytes_len(slice(b, 1, 2)))", OOB),
        ("print(bytes_len(slice(b, 3, 0)))", OOB),
        ("print(bytes_len(slice(b, 0, 0 - 1)))", OOB),
        ("print(bytes_len(slice(b, 0 - 1, 1)))", OOB),
        ("print(bytes_get(b, 0))", None),
    ];
    for (stmt, want) in cases {
        let r = runs(&format!("pub fn main() {{ var b = bytes_new(2); {}; }}", stmt));
        r.agree();
        assert_eq!(r.error().as_deref(), want, "{}", stmt);
    }
    // A write at the filled length extends the buffer (capacity permitting); one past it does not.
    let ext = runs("pub fn main() { var b = bytes_with_cap(4); bytes_set(b, 0, 5); bytes_set(b, 1, 6); print(bytes_len(b), bytes_get(b, 1)) }");
    ext.agree();
    assert_eq!(ext.error(), None);
    let gap = runs("pub fn main() { var b = bytes_with_cap(4); bytes_set(b, 1, 5) }");
    gap.agree();
    assert_eq!(gap.error().as_deref(), OOB);
}

#[test]
fn a_for_loop_over_the_length_loses_its_bounds_and_increment_checks() {
    let r = runs("pub fn main() {\n var buf = bytes_new(8);\n var s = 0;\n for i in 0..bytes_len(buf) {\n bytes_set(buf, i, 7);\n s = s + widen(bytes_get(buf, i));\n }\n print(s)\n}\n");
    r.agree();
    let ((b0, o0), (b1, o1)) = r.counts();
    assert_eq!((b0, b1), (2, 0), "bounds checks before and after");
    assert!(o0 > o1, "the for#idx + 1 overflow check goes: {} -> {}", o0, o1);
    assert_eq!(r.error(), None);
    // The same loop written as a `while`.
    let w = runs("pub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n");
    w.agree();
    let ((wb0, wo0), (wb1, wo1)) = w.counts();
    assert_eq!((wb0, wb1), (1, 0));
    assert!(wo0 > wo1);
    // A bound tied to a parameter buffer through a copy of its length.
    let p = runs("fn sum(buf: borrow Bytes): Int {\n let n = bytes_len(buf);\n var s = 0;\n for i in 0..n { s = s + widen(bytes_get(buf, i)); }\n s\n}\npub fn main() { print(sum(bytes_new(3))) }\n");
    p.agree();
    assert_eq!(p.counts().1 .0, 0);
}

/// The bounds checks stay (count unchanged at CAIMAN_MIR_OPT=1) and the run still gives the same answer.
fn keeps_bounds(src: &str, expect_error: Option<&str>) {
    let r = runs(src);
    r.agree();
    let ((b0, _), (b1, _)) = r.counts();
    assert!(b0 >= 1, "the program has a bounds check: {}", src);
    assert_eq!(b0, b1, "a bounds check was removed from:\n{}", src);
    assert_eq!(r.error().as_deref(), expect_error, "{}", src);
}

#[test]
fn negative_buffer_reassigned_in_the_loop_keeps_the_check() {
    keeps_bounds("pub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in 0..bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n buf = bytes_new(2);\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn negative_buffer_shrunk_in_the_loop_keeps_the_check() {
    keeps_bounds("pub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in 0..bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n bytes_clear(buf);\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn negative_buffer_passed_as_var_keeps_the_check() {
    keeps_bounds("fn shrink(b: var Bytes) { bytes_clear(b); }\npub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in 0..bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n shrink(buf);\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn negative_lower_bound_negative_or_unknown_keeps_the_check() {
    keeps_bounds("pub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in (0 - 1)..bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n }\n print(s)\n}\n", Some("bytes index out of range"));
    keeps_bounds("fn sum(buf: borrow Bytes, lo: Int): Int {\n var s = 0;\n for i in lo..bytes_len(buf) { s = s + widen(bytes_get(buf, i)); }\n s\n}\npub fn main() { print(sum(bytes_new(3), 1)) }\n", None);
}

#[test]
fn negative_bound_not_tied_to_the_length_of_the_buffer_keeps_the_check() {
    // A plain bound.
    keeps_bounds("pub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in 0..4 { s = s + widen(bytes_get(buf, i)); }\n print(s)\n}\n", None);
    // The length of another buffer.
    keeps_bounds("pub fn main() {\n var buf = bytes_new(2);\n var other = bytes_new(4);\n var s = 0;\n for i in 0..bytes_len(other) { s = s + widen(bytes_get(buf, i)); }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn negative_index_computed_as_i_plus_one_keeps_the_check() {
    keeps_bounds("pub fn main() {\n var buf = bytes_new(4);\n var s = 0;\n for i in 0..bytes_len(buf) { s = s + widen(bytes_get(buf, i + 1)); }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn negative_a_set_that_is_not_guarded_keeps_its_check_and_a_guarded_increment_is_the_only_overflow_removed() {
    // The sum can overflow; only the loop's own increment goes.
    let r = runs("pub fn main() {\n var i = 0;\n var s = 9223372036854775800;\n while i < 100 { s = s + i; i = i + 1; }\n print(s)\n}\n");
    r.agree();
    assert_eq!(r.error().as_deref(), Some("integer overflow"));
    let ((_, o0), (_, o1)) = r.counts();
    assert_eq!(o0 - o1, 1, "only `i = i + 1` is proved");
}

#[test]
fn an_increment_after_the_loop_variable_was_rewritten_keeps_its_check() {
    // `i < n` held, then `i` is rewritten: the add is no longer covered.
    let r = runs("pub fn main() {\n var i = 0;\n var n = 3;\n while i < n { i = 9223372036854775807; i = i + 1; }\n print(i)\n}\n");
    r.agree();
    assert_eq!(r.error().as_deref(), Some("integer overflow"));
}

#[test]
fn the_ticks_of_a_removed_check_move_to_the_next_instruction() {
    let r = runs("pub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n");
    r.agree();
    let total = |m: &MirProgram| -> u64 { m.fns.iter().flat_map(|f| f.blocks.iter()).map(|b| b.ticks as u64 + b.stmts.iter().map(|s| s.ticks as u64).sum::<u64>()).sum() };
    assert_eq!(total(&r.base), total(&r.opt), "deadline ticks are conserved by the pass");
}

// Lane 527 (B-1838; 498x FINDING 2, 498o q10): a `take_var` of a local is a definition of it. The facts of the local do not cross it, and its
// definition list holds one more entry of kind other, so `nonneg`, `len_of` and the one-definition test do not read it as `0` and `i + 1`.

/// The program stops with `err` in the interpreter and in the MIR executor at both levels (an unchecked operation never fails).
fn stops_527(src: &str, err: &str) {
    let r = runs(src);
    r.agree();
    assert_eq!(r.error().as_deref(), Some(err), "{}", src);
}

const BIG_527: &str = "fn big(n: var Int) { n = 9223372036854775807; }\n";

#[test]
fn take_var_527_big_breaks_the_loop_guard_fact() {
    stops_527(&format!("{BIG_527}pub fn main() {{\n var i = 0;\n var k = 0;\n while i < 10 {{\n if i == 3 {{ big(i); }}\n i = i + 1;\n k = k + 1;\n if k > 5 {{ break; }}\n }}\n print(i, k)\n}}\n"), "integer overflow");
}

#[test]
fn take_var_527_big_through_a_forwarding_function() {
    stops_527(&format!("{BIG_527}fn mid(n: var Int) {{ big(n); }}\npub fn main() {{\n var i = 0;\n var k = 0;\n while i < 10 {{\n if i == 3 {{ mid(i); }}\n i = i + 1;\n k = k + 1;\n if k > 5 {{ break; }}\n }}\n print(i, k)\n}}\n"), "integer overflow");
}

#[test]
fn take_var_527_big_in_a_nested_loop() {
    stops_527(&format!("{BIG_527}pub fn main() {{\n var i = 0;\n var k = 0;\n while i < 10 {{\n var j = 0;\n while j < 2 {{\n if i == 3 {{ big(i); }}\n j = j + 1;\n }}\n i = i + 1;\n k = k + 1;\n if k > 5 {{ break; }}\n }}\n print(i, k)\n}}\n"), "integer overflow");
}

#[test]
fn take_var_527_negative_index_keeps_the_bounds_check() {
    keeps_bounds("fn neg(n: var Int) { n = 0 - 5; }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n neg(i);\n var s = 0;\n while i < bytes_len(buf) {\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_527_grown_bound_keeps_the_bounds_check() {
    keeps_bounds("fn grow(n: var Int) { n = n + 100; }\npub fn main() {\n var buf = bytes_new(8);\n var h = bytes_len(buf);\n grow(h);\n var i = 0;\n var s = 0;\n while i < h {\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s, h)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_527_index_lowered_in_the_loop_keeps_the_bounds_check() {
    keeps_bounds("fn back(n: var Int) { n = n - 20; }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n if i == 3 { back(i); }\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_527_bound_grown_inside_the_loop_keeps_the_bounds_check() {
    keeps_bounds("fn grow(n: var Int) { n = n + 100; }\npub fn main() {\n var buf = bytes_new(8);\n var h = bytes_len(buf);\n var s = 0;\n var i = 0;\n while i < h {\n grow(h);\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s, h)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_527_pin_an_unrelated_local_keeps_both_removals() {
    // o07: `bump(k)` touches only `k`; the loop test and the index keep the removals the base makes.
    let r = runs("fn bump(n: var Int) { n = n + 1; }\npub fn main() {\n let n = 200;\n var buf = bytes_new(n);\n var i = 0;\n var k = 0;\n var s = 0;\n while i < bytes_len(buf) {\n bump(k);\n s = s + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s, k, i)\n}\n");
    r.agree();
    let ((b0, o0), (b1, o1)) = r.counts();
    assert_eq!((b0 - b1, o0 - o1), (1, 1), "removed bounds and overflow checks");
    assert_eq!(r.error(), None);
}

#[test]
fn take_var_527_pin_the_counter_parameter_keeps_its_check() {
    // o06: the counter is a `var` parameter that `big` rewrites; no overflow check goes.
    let r = runs(&format!("{BIG_527}fn step(n: var Int): Int {{\n var k = 0;\n while n < 10 {{\n big(n);\n n = n + 1;\n k = k + 1;\n if k > 2 {{ break; }}\n }}\n k\n}}\npub fn main() {{\n var i = 0;\n print(step(i), i)\n}}\n"));
    r.agree();
    let ((_, o0), (_, o1)) = r.counts();
    assert_eq!(o0 - o1, 0, "removed overflow checks");
    assert_eq!(r.error().as_deref(), Some("integer overflow"));
}

// B-1897: flow-sensitive `take_var` definitions and read-only `var` callees (o10, o11, o12 of lane 527).

#[test]
fn take_var_1897_o10_copy_index_eliminates_bounds_and_overflow() {
    let r = runs(&format!("{BIG_527}pub fn main() {{\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {{\n let d = i;\n big(i);\n s = s + widen(bytes_get(buf, d));\n i = d + 1;\n }}\n print(s, i)\n}}\n"));
    r.agree();
    assert_eq!(r.error(), None);
    let ((b0, o0), (b1, o1)) = r.counts();
    assert_eq!((b0, b1), (1, 0), "o10 bounds check must be eliminated");
    assert_eq!(o0 - o1, 1, "o10 `d + 1` overflow check must be eliminated");
}

#[test]
fn take_var_1897_o11_for_bound_eliminates_bounds_and_overflow() {
    let r = runs("fn grow(n: var Int) { n = n + 100; }\npub fn main() {\n var buf = bytes_new(8);\n var h = bytes_len(buf);\n var s = 0;\n for i in 0..h {\n grow(h);\n s = s + widen(bytes_get(buf, i));\n }\n print(s, h)\n}\n");
    r.agree();
    assert_eq!(r.error(), None);
    let ((b0, o0), (b1, o1)) = r.counts();
    assert_eq!((b0, b1), (1, 0), "o11 bounds check must be eliminated");
    assert_eq!(o0 - o1, 1, "o11 loop increment overflow check must be eliminated");
}

#[test]
fn take_var_1897_o12_readonly_var_callee_eliminates_bounds_and_overflow() {
    let r = runs("fn rd(n: var Int): Int { n + 0 }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + rd(i) + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n");
    r.agree();
    assert_eq!(r.error(), None);
    let ((b0, o0), (b1, o1)) = r.counts();
    assert_eq!((b0, b1), (1, 0), "o12 bounds check must be eliminated");
    assert_eq!(o0 - o1, 1, "o12 `i + 1` overflow check must be eliminated");
}

#[test]
fn take_var_1897_copy_after_mutating_take_var_keeps_bounds() {
    keeps_bounds("fn neg(n: var Int) { n = 0 - 5; }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n neg(i);\n var d = i;\n var s = 0;\n while d < bytes_len(buf) {\n s = s + widen(bytes_get(buf, d));\n d = d + 1;\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_1897_for_bound_grown_before_loop_keeps_bounds() {
    keeps_bounds("fn grow(n: var Int) { n = n + 100; }\npub fn main() {\n var buf = bytes_new(8);\n var h = bytes_len(buf);\n grow(h);\n var s = 0;\n for i in 0..h {\n s = s + widen(bytes_get(buf, i));\n }\n print(s, h)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_1897_readonly_and_mutating_forwarding_callees() {
    let ro = runs("fn rd2(n: var Int): Int { n + 0 }\nfn rd1(n: var Int): Int { rd2(n) }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + rd1(i) + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n");
    ro.agree();
    assert_eq!(ro.error(), None);
    let ((b0, o0), (b1, o1)) = ro.counts();
    assert_eq!((b0, b1), (1, 0), "forwarded read-only var callee must preserve bounds removal");
    assert_eq!(o0 - o1, 1, "forwarded read-only var callee must preserve overflow removal");

    keeps_bounds("fn mut2(n: var Int) { n = 0 - 5; }\nfn mut1(n: var Int): Int { mut2(n); 1 }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + mut1(i) + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

#[test]
fn take_var_1897_readonly_bytes_var_callee_keeps_removals_and_mutating_keeps_bounds() {
    let ro = runs("fn rdb(b: var Bytes): Int { bytes_len(b) }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + rdb(buf) + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n");
    ro.agree();
    assert_eq!(ro.error(), None);
    let ((b0, o0), (b1, o1)) = ro.counts();
    assert_eq!((b0, b1), (1, 0), "read-only var Bytes callee must keep buf stable");
    assert_eq!(o0 - o1, 1);

    keeps_bounds("fn mutb(b: var Bytes): Int { bytes_clear(b); 0 }\npub fn main() {\n var buf = bytes_new(8);\n var i = 0;\n var s = 0;\n while i < bytes_len(buf) {\n s = s + mutb(buf) + widen(bytes_get(buf, i));\n i = i + 1;\n }\n print(s)\n}\n", Some("bytes index out of range"));
}

// B-2288 (PV-1): multi-byte accessors (bytes_get_i8/u16/u32/u64 and constant-width bytes_get_be/bytes_put_be),
// window guard (pos + K <= bytes_len(b)) and bytes_new(n) bounds-check elimination, negative soundness pins,
// and off-by-one boundary checks.

#[test]
fn b2288_wide_accessors_and_const_be_lower_to_bounds_checks_and_unchecked() {
    let r = runs(
        "pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   bytes_put_be(b, 0, 1, 254);\n\
         \x20   bytes_put_be(b, 1, 2, 513);\n\
         \x20   bytes_put_be(b, 3, 4, 305419896);\n\
         \x20   bytes_put_be(b, 7, 8, 72623859790382856);\n\
         \x20   let a = bytes_get_i8(b, 0);\n\
         \x20   let c = bytes_get_u16(b, 1);\n\
         \x20   let d = bytes_get_u32(b, 3);\n\
         \x20   let e = bytes_get_u64(b, 7);\n\
         \x20   let f = bytes_get_be(b, 3, 4);\n\
         \x20   print(widen(a), widen(c), widen(d), e == 72623859790382856, f);\n\
         }\n",
    );
    r.agree();
    assert_eq!(r.error(), None);
    for (op, w) in [
        (BoundsOp::Set, 1i64),
        (BoundsOp::Set, 2),
        (BoundsOp::Set, 4),
        (BoundsOp::Set, 8),
        (BoundsOp::Get, 1),
        (BoundsOp::Get, 2),
        (BoundsOp::Get, 4),
        (BoundsOp::Get, 8),
    ] {
        assert!(
            has_check(&r.base, |c| matches!(c, Check::Bounds { op: cop, n: Some(Operand::Const(Const::Int(nw))), .. } if *cop == op && *nw == w)),
            "missing Check::Bounds({:?}, n=Some({}))",
            op,
            w
        );
    }
    let get_be_checks = r
        .base
        .fns
        .iter()
        .flat_map(|f| f.blocks.iter())
        .flat_map(|b| b.stmts.iter())
        .filter(|s| matches!(s.kind, StmtKind::Check(Check::Bounds { op: BoundsOp::Get, n: Some(Operand::Const(Const::Int(4))), .. })))
        .count();
    assert!(get_be_checks >= 2, "expected Check::Bounds(Get, n=4) for both bytes_get_u32 and bytes_get_be(_, _, 4)");
    for f in &r.base.fns {
        for b in &f.blocks {
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Assign(_, Rvalue::Builtin { name, checked: true, .. }) => {
                        assert!(
                            !matches!(name.as_str(), "bytes_get_i8" | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" | "bytes_get_be"),
                            "{} still checks itself in MIR after lowering",
                            name
                        );
                    }
                    StmtKind::Mutate { name, checked: true, .. } => {
                        assert_ne!(name, "bytes_put_be", "constant-width bytes_put_be still checks itself in MIR after lowering");
                    }
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn b2288_wide_accessor_and_be_failure_edges_match_exactly() {
    const OOB: Option<&str> = Some("bytes index out of range");
    const BAD_W: Option<&str> = Some("bytes width out of range");
    let cases: [(&str, Option<&str>); 26] = [
        ("var b = bytes_new(1); print(widen(bytes_get_i8(b, 0)))", None),
        ("var b = bytes_new(1); print(widen(bytes_get_i8(b, 1)))", OOB),
        ("var b = bytes_new(1); print(widen(bytes_get_i8(b, 0 - 1)))", OOB),
        ("var b = bytes_new(2); print(widen(bytes_get_u16(b, 0)))", None),
        ("var b = bytes_new(2); print(widen(bytes_get_u16(b, 1)))", OOB),
        ("var b = bytes_new(2); print(widen(bytes_get_u16(b, 0 - 1)))", OOB),
        ("var b = bytes_new(4); print(widen(bytes_get_u32(b, 0)))", None),
        ("var b = bytes_new(4); print(widen(bytes_get_u32(b, 1)))", OOB),
        ("var b = bytes_new(4); print(widen(bytes_get_u32(b, 0 - 1)))", OOB),
        ("var b = bytes_new(8); print(bytes_get_u64(b, 0) == 0)", None),
        ("var b = bytes_new(8); print(bytes_get_u64(b, 1) == 0)", OOB),
        ("var b = bytes_new(8); print(bytes_get_u64(b, 0 - 1) == 0)", OOB),
        ("var b = bytes_new(4); print(bytes_get_be(b, 0, 4))", None),
        ("var b = bytes_new(4); print(bytes_get_be(b, 1, 4))", OOB),
        ("var b = bytes_new(4); print(bytes_get_be(b, 0 - 1, 4))", OOB),
        ("var b = bytes_new(4); bytes_put_be(b, 0, 4, 9); print(bytes_get_be(b, 0, 4))", None),
        ("var b = bytes_new(4); bytes_put_be(b, 1, 4, 9)", OOB),
        ("var b = bytes_new(4); bytes_put_be(b, 0 - 1, 4, 9)", OOB),
        ("var b = bytes_with_cap(4); bytes_put_be(b, 0, 4, 9); print(bytes_len(b))", None),
        ("var b = bytes_with_cap(4); bytes_put_be(b, 1, 4, 9)", OOB),
        ("var b = bytes_new(4); print(bytes_get_be(b, 0 - 1, 0))", BAD_W),
        ("var b = bytes_new(4); print(bytes_get_be(b, 0 - 1, 0 - 1))", BAD_W),
        ("var b = bytes_new(4); print(bytes_get_be(b, 0 - 1, 9))", BAD_W),
        ("var b = bytes_new(4); bytes_put_be(b, 0 - 1, 0, 1)", BAD_W),
        ("var b = bytes_new(4); bytes_put_be(b, 0 - 1, 0 - 1, 1)", BAD_W),
        ("var b = bytes_new(4); bytes_put_be(b, 0 - 1, 9, 1)", BAD_W),
    ];
    for (body, want) in cases {
        let r = runs(&format!("pub fn main() {{ {}; }}", body));
        r.agree();
        assert_eq!(r.error().as_deref(), want, "{}", body);
    }
    // Non-constant width must preserve width check before bounds check and keep checked: true.
    for (w, pos, want) in [(0, -1, BAD_W), (9, -1, BAD_W), (4, 1, OOB), (4, 0, None)] {
        let r = runs(&format!(
            "fn rd(b: borrow Bytes, pos: Int, w: Int): Int {{ bytes_get_be(b, pos, w) }}\n\
             fn wr(b: var Bytes, pos: Int, w: Int, v: Int) {{ bytes_put_be(b, pos, w, v); }}\n\
             pub fn main() {{ var b = bytes_new(4); wr(b, {pos}, {w}, 7); print(rd(b, {pos}, {w})); }}\n"
        ));
        r.agree();
        assert_eq!(r.error().as_deref(), want, "non-const w={} pos={}", w, pos);
    }
}

#[test]
fn b2288_window_guard_eliminates_four_wide_reads_and_writes() {
    // 1. Window loop with four bytes_get_u32 accesses at pos, pos+4, pos+8, pos+12.
    let u32_loop = runs(
        "fn sum4(b: borrow Bytes): Int {\n\
         \x20   var pos = 0;\n\
         \x20   var s = 0;\n\
         \x20   while pos + 16 <= bytes_len(b) {\n\
         \x20       s = s + widen(bytes_get_u32(b, pos)) + widen(bytes_get_u32(b, pos + 4))\n\
         \x20           + widen(bytes_get_u32(b, pos + 8)) + widen(bytes_get_u32(b, pos + 12));\n\
         \x20       pos = pos + 16;\n\
         \x20   }\n\
         \x20   s\n\
         }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(32);\n\
         \x20   bytes_put_be(b, 0, 4, 10);\n\
         \x20   bytes_put_be(b, 4, 4, 20);\n\
         \x20   bytes_put_be(b, 8, 4, 30);\n\
         \x20   bytes_put_be(b, 12, 4, 40);\n\
         \x20   print(sum4(b));\n\
         }\n",
    );
    u32_loop.agree();
    assert_eq!(u32_loop.error(), None);
    let sum4_b0 = count_checks(&MirProgram { fns: vec![u32_loop.base.fns.iter().find(|f| f.name == "sum4").unwrap().clone()] }).0;
    let sum4_b1 = count_checks(&MirProgram { fns: vec![u32_loop.opt.fns.iter().find(|f| f.name == "sum4").unwrap().clone()] }).0;
    assert_eq!((sum4_b0, sum4_b1), (4, 0), "all 4 Check(Bounds) in sum4 must be eliminated");

    // 2. If-guard `if pos + 16 <= bytes_len(b)` with constant-width bytes_get_be(_, _, 4) at pos, pos+4, pos+8, pos+12.
    let be_read = runs(
        "fn read4(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos + 16 <= bytes_len(b) {\n\
         \x20           return bytes_get_be(b, pos, 4) + bytes_get_be(b, pos + 4, 4)\n\
         \x20               + bytes_get_be(b, pos + 8, 4) + bytes_get_be(b, pos + 12, 4);\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0\n\
         }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(20);\n\
         \x20   bytes_put_be(b, 4, 4, 1);\n\
         \x20   bytes_put_be(b, 8, 4, 2);\n\
         \x20   bytes_put_be(b, 12, 4, 3);\n\
         \x20   bytes_put_be(b, 16, 4, 4);\n\
         \x20   print(read4(b, 4));\n\
         }\n",
    );
    be_read.agree();
    assert_eq!(be_read.error(), None);
    let r4_b0 = count_checks(&MirProgram { fns: vec![be_read.base.fns.iter().find(|f| f.name == "read4").unwrap().clone()] }).0;
    let r4_b1 = count_checks(&MirProgram { fns: vec![be_read.opt.fns.iter().find(|f| f.name == "read4").unwrap().clone()] }).0;
    assert_eq!((r4_b0, r4_b1), (4, 0), "all 4 Check(Bounds) in read4 must be eliminated");

    // 3. Constant-width bytes_put_be(_, _, 4, _) at pos, pos+4, pos+8, pos+12 under window guard.
    let be_write = runs(
        "fn fill4(b: var Bytes) {\n\
         \x20   var pos = 0;\n\
         \x20   while pos + 16 <= bytes_len(b) {\n\
         \x20       bytes_put_be(b, pos, 4, 11);\n\
         \x20       bytes_put_be(b, pos + 4, 4, 22);\n\
         \x20       bytes_put_be(b, pos + 8, 4, 33);\n\
         \x20       bytes_put_be(b, pos + 12, 4, 44);\n\
         \x20       pos = pos + 16;\n\
         \x20   }\n\
         }\n\
         pub fn main() { var b = bytes_new(32); fill4(b); print(bytes_get_be(b, 28, 4)); }\n",
    );
    be_write.agree();
    assert_eq!(be_write.error(), None);
    let f4_b0 = count_checks(&MirProgram { fns: vec![be_write.base.fns.iter().find(|f| f.name == "fill4").unwrap().clone()] }).0;
    let f4_b1 = count_checks(&MirProgram { fns: vec![be_write.opt.fns.iter().find(|f| f.name == "fill4").unwrap().clone()] }).0;
    assert_eq!((f4_b0, f4_b1), (4, 0), "all 4 Check(Bounds) in fill4 must be eliminated");

    // 4. Mixed wide accessors (i8 at +0, u16 at +1, u32 at +4, u64 at +8) inside a 16-byte window.
    let mixed = runs(
        "fn mix(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos + 16 <= bytes_len(b) {\n\
         \x20           let a = widen(bytes_get_i8(b, pos));\n\
         \x20           let c = widen(bytes_get_u16(b, pos + 1));\n\
         \x20           let d = widen(bytes_get_u32(b, pos + 4));\n\
         \x20           let e = if bytes_get_u64(b, pos + 8) == 0 { 1 } else { 2 };\n\
         \x20           return a + c + d + e;\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0\n\
         }\n\
         pub fn main() { var b = bytes_new(16); print(mix(b, 0)); }\n",
    );
    mixed.agree();
    assert_eq!(mixed.error(), None);
    let mix_b0 = count_checks(&MirProgram { fns: vec![mixed.base.fns.iter().find(|f| f.name == "mix").unwrap().clone()] }).0;
    let mix_b1 = count_checks(&MirProgram { fns: vec![mixed.opt.fns.iter().find(|f| f.name == "mix").unwrap().clone()] }).0;
    assert_eq!((mix_b0, mix_b1), (4, 0), "all 4 mixed wide Check(Bounds) in mix must be eliminated");
}

#[test]
fn b2288_bytes_new_bound_eliminates_k1_bitmap_check() {
    // Standalone K1 bitmap loop: `var bm = bytes_new(nbytes); while j < nbytes { bytes_get(bm, j) }`.
    let bm_only = runs(
        "pub fn main() {\n\
         \x20   let n = 100;\n\
         \x20   let nbytes = (n + 7) / 8;\n\
         \x20   var bm = bytes_new(nbytes);\n\
         \x20   var j = 0;\n\
         \x20   var sum = 0;\n\
         \x20   while j < nbytes {\n\
         \x20       sum = sum + widen(bytes_get(bm, j));\n\
         \x20       j = j + 1;\n\
         \x20   }\n\
         \x20   print(sum);\n\
         }\n",
    );
    bm_only.agree();
    assert_eq!(bm_only.error(), None);
    assert_eq!((bm_only.counts().0 .0, bm_only.counts().1 .0), (1, 0), "K1 bitmap loop check must go 1 -> 0");

    // Full K1 kernel MIR check: verify, optimize, confirm K1 bitmap Check(Bounds) is removed.
    let k1_src = include_str!("../../bench/kernels/k1/kernel.cm");
    let (k1_prog, _) = crate::front_end(k1_src).expect("k1 front end");
    let k1_rep = crate::checker::check(&k1_prog);
    let (k1_base, _) = crate::mir_lower::lower(&k1_prog, &k1_rep.inferred);
    let mut k1_opt = k1_base.clone();
    let st = optimize(&mut k1_opt);
    assert_eq!(crate::mir_verify::verify(&k1_base), Vec::<String>::new());
    assert_eq!(crate::mir_verify::verify(&k1_opt), Vec::<String>::new());
    assert!(st.bounds_removed >= 1, "K1 must eliminate at least the bitmap Check(Bounds), removed={}", st.bounds_removed);
    let main_opt = k1_opt.fns.iter().find(|f| f.name == "main").expect("k1 main");
    let bm_local = main_opt.locals.iter().position(|l| l.name == "bm").expect("bm local in k1 main");
    let bm_checks_left = main_opt
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| matches!(&s.kind, StmtKind::Check(Check::Bounds { buf: Operand::Copy(l) | Operand::Move(l), .. }) if *l == bm_local))
        .count();
    assert_eq!(bm_checks_left, 0, "K1 bitmap `bm` must have 0 Check(Bounds) remaining after optimize");

    // Small-N K1 execution agreement across AST, MIR0, MIR1 (Rule T-1).
    let k1_small = k1_src.replace("static N: Int = 10000000;", "static N: Int = 64;");
    let r = runs(&k1_small);
    r.agree();
    assert_eq!(r.error(), None);
}

#[test]
fn b2288_negative_take_var_breaks_window_and_bytes_new_bounds() {
    // 1. TakeVar on buffer inside window guard.
    keeps_bounds(
        "fn clobber(b: var Bytes) { bytes_clear(b); }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 16 <= bytes_len(b) {\n\
         \x20       clobber(b);\n\
         \x20       print(widen(bytes_get_u32(b, pos + 12)));\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    // 2. TakeVar on index `pos` after window guard.
    keeps_bounds(
        "fn back(p: var Int) { p = 0 - 4; }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 16 <= bytes_len(b) {\n\
         \x20       back(pos);\n\
         \x20       print(widen(bytes_get_u32(b, pos)));\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    // 3. TakeVar on `bytes_new` size variable `n` before loop.
    keeps_bounds(
        "fn grow(n: var Int) { n = n + 10; }\n\
         pub fn main() {\n\
         \x20   var n = 8;\n\
         \x20   var bm = bytes_new(n);\n\
         \x20   grow(n);\n\
         \x20   var j = 0;\n\
         \x20   var s = 0;\n\
         \x20   while j < n {\n\
         \x20       s = s + widen(bytes_get(bm, j));\n\
         \x20       j = j + 1;\n\
         \x20   }\n\
         \x20   print(s);\n\
         }\n",
        Some("bytes index out of range"),
    );
    // 4. TakeVar on `len` variable `h` used in window guard.
    keeps_bounds(
        "fn grow(n: var Int) { n = n + 32; }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(8);\n\
         \x20   var h = bytes_len(b);\n\
         \x20   grow(h);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 16 <= h {\n\
         \x20       print(widen(bytes_get_u32(b, pos + 12)));\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
}

#[test]
fn b2288_negative_bytes_clear_keeps_window_and_bytes_new_checks() {
    keeps_bounds(
        "pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   var pos = 0;\n\
         \x20   while pos + 16 <= bytes_len(b) {\n\
         \x20       bytes_clear(b);\n\
         \x20       print(widen(bytes_get_u32(b, pos)));\n\
         \x20       pos = pos + 16;\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    keeps_bounds(
        "pub fn main() {\n\
         \x20   let n = 8;\n\
         \x20   var bm = bytes_new(n);\n\
         \x20   var j = 0;\n\
         \x20   while j < n {\n\
         \x20       bytes_clear(bm);\n\
         \x20       print(widen(bytes_get(bm, j)));\n\
         \x20       j = j + 1;\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
}

#[test]
fn b2288_negative_width_exceeds_guard_slack_keeps_check() {
    // Guard `pos + 12 <= len`, access width 4 at `pos + 10` (10 + 4 = 14 > 12).
    keeps_bounds(
        "pub fn main() {\n\
         \x20   var b = bytes_new(12);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 12 <= bytes_len(b) {\n\
         \x20       print(widen(bytes_get_u32(b, pos + 10)));\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    // Guard `pos + 16 <= len`, access `bytes_get_u64` at `pos + 12` (12 + 8 = 20 > 16).
    keeps_bounds(
        "pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 16 <= bytes_len(b) {\n\
         \x20       print(bytes_get_u64(b, pos + 12) == 0);\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    // Guard `pos + 16 <= len`, write `bytes_put_be(..., pos + 14, 4, 1)` (14 + 4 = 18 > 16).
    keeps_bounds(
        "pub fn main() {\n\
         \x20   var b = bytes_new(16);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 16 <= bytes_len(b) {\n\
         \x20       bytes_put_be(b, pos + 14, 4, 1);\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );
    // Guard `pos + 16 <= len` without `nonneg(pos)`: negative `pos = -16` passes `pos + 16 <= 16`.
    keeps_bounds(
        "fn rd(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos + 16 <= bytes_len(b) { return widen(bytes_get_u32(b, pos)); }\n\
         \x20   0\n\
         }\n\
         pub fn main() { var b = bytes_new(16); print(rd(b, 0 - 16)); }\n",
        Some("bytes index out of range"),
    );
}

#[test]
fn b2288_negative_int_max_overflow_guard_keeps_check() {
    // 1. `pos + 16` near Int::MAX must retain its Check(Overflow) and trap before entering the window.
    let ovf = runs(
        "fn rd(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos + 16 <= bytes_len(b) {\n\
         \x20           return widen(bytes_get_u32(b, pos + 12));\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0\n\
         }\n\
         pub fn main() { var b = bytes_new(16); print(rd(b, 9223372036854775800)); }\n",
    );
    ovf.agree();
    assert_eq!(ovf.error().as_deref(), Some("integer overflow"));

    // 2. `pos < bytes_len(b)` does not guard `bytes_get_u32(b, pos + 1)`.
    keeps_bounds(
        "fn rd(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos < bytes_len(b) {\n\
         \x20           return widen(bytes_get_u32(b, pos + 1));\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0\n\
         }\n\
         pub fn main() { var b = bytes_new(1); print(rd(b, 0)); }\n",
        Some("bytes index out of range"),
    );
}

#[test]
fn b2288_off_by_one_window_boundary_soundness() {
    // Exact boundary `off + w == K`: eliminated (`b0 == 1`, `b1 == 0`).
    for (name, call) in [
        ("bytes_get_be", "bytes_get_be(b, pos + 8, 4)"),
        ("bytes_get_u32", "widen(bytes_get_u32(b, pos + 8))"),
        ("bytes_put_be", "{ bytes_put_be(b, pos + 8, 4, 1); 1 }"),
    ] {
        let ok = runs(&format!(
            "pub fn main() {{\n\
             \x20   var b = bytes_new(12);\n\
             \x20   var pos = 0;\n\
             \x20   if pos + 12 <= bytes_len(b) {{\n\
             \x20       print({call});\n\
             \x20   }}\n\
             }}\n"
        ));
        ok.agree();
        assert_eq!(ok.error(), None, "exact boundary {}", name);
        let ((b0, _), (b1, _)) = ok.counts();
        assert_eq!((b0, b1), (1, 0), "exact boundary {} must eliminate Check(Bounds)", name);
    }

    // Off-by-one `off + w == K + 1`: MUST be retained and fail at runtime (kills `<` vs `<=` or off-by-one slack mutants).
    for (name, call) in [
        ("get_be_off_9_w4", "print(bytes_get_be(b, pos + 9, 4))"),
        ("get_be_off_8_w5", "print(bytes_get_be(b, pos + 8, 5))"),
        ("get_u32_off_9", "print(widen(bytes_get_u32(b, pos + 9)))"),
        ("put_be_off_9_w4", "bytes_put_be(b, pos + 9, 4, 1)"),
    ] {
        keeps_bounds(
            &format!(
                "pub fn main() {{\n\
                 \x20   var b = bytes_new(12);\n\
                 \x20   var pos = 0;\n\
                 \x20   if pos + 12 <= bytes_len(b) {{\n\
                 \x20       {call};\n\
                 \x20   }}\n\
                 }}\n"
            ),
            Some("bytes index out of range"),
        );
        let _ = name;
    }

    // Off-by-one guard `pos + 15 <= len` with `pos + 12` width 4 (`12 + 4 = 16 > 15`).
    keeps_bounds(
        "pub fn main() {\n\
         \x20   var b = bytes_new(15);\n\
         \x20   var pos = 0;\n\
         \x20   if pos + 15 <= bytes_len(b) {\n\
         \x20       print(widen(bytes_get_u32(b, pos + 12)));\n\
         \x20   }\n\
         }\n",
        Some("bytes index out of range"),
    );

    // Off-by-one loop `while j <= nbytes` on `bytes_new(nbytes)`.
    keeps_bounds(
        "pub fn main() {\n\
         \x20   let n = 8;\n\
         \x20   var bm = bytes_new(n);\n\
         \x20   var j = 0;\n\
         \x20   var s = 0;\n\
         \x20   while j <= n {\n\
         \x20       s = s + widen(bytes_get(bm, j));\n\
         \x20       j = j + 1;\n\
         \x20   }\n\
         \x20   print(s);\n\
         }\n",
        Some("bytes index out of range"),
    );
}
