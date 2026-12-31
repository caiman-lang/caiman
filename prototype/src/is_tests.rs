//! Tests for lane 037: unqualified variant patterns (R-MAT-5) and `is` / `is not` (R-MAT-6, R-MAT-7).
//!
//! The positive programs also live in `tests/programs/is_*.cm`, which the differential harness runs in the interpreter
//! and in C under ASan and UBSan. Each rule's mutants are in `mutation_tests.rs`.

use crate::{front_end, run_source};

const HEAD: &str = "enum Shape { Circle(Int), Line, Dot }\nenum Msg { Data(Int), Ping }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n";

fn prog(body: &str) -> String {
    format!("{}{}\n", HEAD, body)
}

fn prints(body: &str) -> Vec<String> {
    let out = run_source(&prog(body)).expect("the front end accepts the program");
    assert_eq!(out.error, None, "{:?}", out.trace);
    out.trace.iter().filter_map(|l| l.split(" prints: ").nth(1).map(String::from)).collect()
}

fn rejects(body: &str, code: &str) -> Vec<String> {
    let e = front_end(&prog(body)).expect_err("the front end must reject the program");
    let want = format!("error[{}]:", code);
    assert!(e.iter().any(|m| m.starts_with(&want)), "wanted {}, got {:?}", code, e);
    e
}

#[test]
fn mat_5_ok_unqualified_equals_qualified() {
    let a = prints("fn q(s: Shape): Int { match s { Shape::Circle(r) => r, Shape::Line => 1, Shape::Dot => 2 } }\nfn u(s: Shape): Int { match s { Circle(r) => r, Line => 1, Dot => 2 } }\npub fn main() { print(q(Shape::Circle(9)), u(Shape::Circle(9)), q(Shape::Dot), u(Shape::Dot)); }");
    assert_eq!(a, vec!["9 9 2 2"]);
}

#[test]
fn mat_5_fail_unqualified_name_of_another_enum() {
    // `Ping` is a variant of Msg, not of the scrutinee's enum Shape.
    let e = rejects("pub fn main() { let s = Shape::Dot; print(match s { Ping => 0, _ => 1 }); }", "E1413");
    assert!(e.iter().any(|m| m.contains("no variant `Ping` in `Shape`")), "{:?}", e);
}

#[test]
fn mat_5_fail_unqualified_name_on_a_non_enum() {
    rejects("pub fn main() { let n = match 5 { Foo => 1 }; print(n); }", "E1412");
}

#[test]
fn mat_5_fail_qualified_pattern_of_another_enum_is_unchanged() {
    rejects("pub fn main() { let s = Shape::Dot; print(match s { Msg::Ping => 0, _ => 1 }); }", "E1406");
}

#[test]
fn mat_5_fail_unqualified_arity_is_checked() {
    rejects("pub fn main() { let m = Msg::Ping; print(match m { Data(a, b) => a, Ping => 0 }); }", "E1403");
}

#[test]
fn mat_5_fail_unqualified_variant_twice_is_unreachable() {
    rejects("pub fn main() { let m = Msg::Ping; print(match m { Ping => 1, Ping => 0, Data(_) => 2 }); }", "E1408");
}

#[test]
fn mat_5_fail_unqualified_match_still_needs_every_variant() {
    rejects("pub fn main() { let m = Msg::Ping; print(match m { Ping => 1 }); }", "E1407");
}

#[test]
fn mat_5_lowercase_lookalike_of_a_variant_is_an_error() {
    let errs = front_end(&prog("pub fn main() { let s = Shape::Dot; print(match s { Shape::Circle(r) => r, dot => 0 }); }")).err().expect("rejected");
    assert!(errs.iter().any(|n| n.contains("E1416") && n.contains("`Shape::Dot`") && n.contains("help:")), "{:?}", errs);
}

#[test]
fn mat_5_lint_other_lowercase_names_do_not_warn() {
    let (_, notes) = front_end(&prog("pub fn main() { let s = Shape::Dot; print(match s { Shape::Circle(r) => r, other => 0 }); }")).expect("accepted");
    assert!(!notes.iter().any(|n| n.contains("E1416")), "{:?}", notes);
}

#[test]
fn mat_6_ok_is_binds_like_a_match_arm() {
    let a = prints("fn f(m: Msg): Int { if m is Data(v) { v + 1 } else { 0 } }\npub fn main() { print(f(Msg::Data(4)), f(Msg::Ping)); }");
    assert_eq!(a, vec!["5 0"]);
}

#[test]
fn mat_6_ok_is_is_a_bool_anywhere() {
    let a = prints("fn f(m: Msg): Bool { m is Data(_) }\npub fn main() { let k = f(Msg::Ping); print(k, f(Msg::Data(1)), Msg::Ping is Ping, Msg::Ping is not Ping); }");
    assert_eq!(a, vec!["false true true false"]);
}

#[test]
fn mat_6_ok_qualified_pattern_after_is() {
    let a = prints("pub fn main() { let s = Shape::Circle(3); print(s is Shape::Circle(_), s is Shape::Dot); }");
    assert_eq!(a, vec!["true false"]);
}

#[test]
fn mat_6_ok_scrutinee_is_evaluated_once() {
    let a = prints("fn next(n: Int): Msg { print(n); Msg::Data(n) }\npub fn main() { if next(7) is Data(v) { print(v) } }");
    assert_eq!(a, vec!["7", "7"]);
}

#[test]
fn mat_6_ok_tag_only_on_a_unique_payload() {
    // The payload is a unique Bytes: `match` would be E0115, the tag test moves nothing.
    let a = prints("fn make(ok: Bool): Result[String, Bytes] { if ok { Ok(bytes_new(2)) } else { Err(\"bad\") } }\npub fn main() { let a = make(true); print(a is Ok(_)); let b = make(false); print(b is Ok(_), b is Err(_)); }");
    assert_eq!(a, vec!["true", "false true"]);
}

#[test]
fn mat_6_fail_binding_a_bare_unique_value_is_e0115() {
    // A `Result` that holds a unique payload is matched by moving it (lane 038); a bare unique value is not matched.
    let e = rejects("unique type P { x: Int }\npub fn main() { let q: unique P = P { x: 1 }; if q is z { print(1) } }", "E0115");
    assert!(e.iter().any(|m| m.contains("test the tag only")), "{:?}", e);
}

#[test]
fn mat_6_fail_is_does_not_chain() {
    let e = front_end(&prog("fn f(m: Msg): Bool { m is Data(_) == true }")).expect_err("parse error");
    assert!(e[0].contains("`is` does not chain"), "{:?}", e);
    let e = front_end(&prog("fn f(m: Msg): Bool { m == m is Ping }")).expect_err("parse error");
    assert!(e[0].contains("cannot be chained"), "{:?}", e);
    let e = front_end(&prog("fn f(m: Msg): Bool { m is Ping is Ping }")).expect_err("parse error");
    assert!(e[0].contains("`is` does not chain"), "{:?}", e);
}

#[test]
fn mat_6_fail_is_not_twice_is_a_parse_error() {
    assert!(front_end(&prog("fn f(m: Msg): Bool { m is not not Ping }")).is_err());
}

#[test]
fn mat_6_fail_is_pattern_is_checked_like_a_match_arm() {
    rejects("fn f(m: Msg): Bool { m is Gone }", "E1413");
    rejects("fn f(m: Msg): Bool { m is Shape::Dot }", "E1406");
    rejects("fn f(m: Msg): Bool { m is Data(a, b) }", "E1403");
}

#[test]
fn mat_7_ok_and_chain_binds_to_the_right_and_into_the_block() {
    let a = prints("fn f(m: Msg): Int { if m is Data(v) && v > 10 { v } else { 0 } }\nfn g(a: Msg, b: Msg): Int { if (a is Data(x)) && (b is Data(y)) { x + y } else { 0 - 1 } }\npub fn main() { print(f(Msg::Data(50)), f(Msg::Data(3)), f(Msg::Ping)); print(g(Msg::Data(1), Msg::Data(2)), g(Msg::Data(1), Msg::Ping)); }");
    assert_eq!(a, vec!["50 0 0", "3 -1"]);
}

#[test]
fn mat_7_ok_and_chain_as_a_value() {
    let a = prints("fn big(m: Msg): Bool { m is Data(n) && n > 5 }\npub fn main() { print(big(Msg::Data(9)), big(Msg::Data(2)), big(Msg::Ping)); }");
    assert_eq!(a, vec!["true false false"]);
}

#[test]
fn mat_7_ok_and_chain_else_runs_when_any_conjunct_fails() {
    let a = prints("fn f(a: Msg, b: Msg): Int { if a is Data(x) && b is Data(y) && x < y { 1 } else { 2 } }\npub fn main() { print(f(Msg::Data(1), Msg::Data(2)), f(Msg::Data(3), Msg::Data(2)), f(Msg::Ping, Msg::Data(2)), f(Msg::Data(1), Msg::Ping)); }");
    assert_eq!(a, vec!["1 2 2 2"]);
}

#[test]
fn mat_7_ok_is_not_narrows_after_a_diverging_block() {
    let a = prints("fn f(m: Msg): Int { if m is not Data(v) { return 0 - 1; } v + 1 }\npub fn main() { print(f(Msg::Data(4)), f(Msg::Ping)); }");
    assert_eq!(a, vec!["5 -1"]);
}

#[test]
fn mat_7_ok_is_not_narrows_with_break_and_continue() {
    let a = prints("fn f(a: Msg, b: Msg, c: Msg): Int {\n    var t = 0;\n    var i = 0;\n    while i < 3 {\n        let m = if i == 0 { a } else if i == 1 { b } else { c };\n        i = i + 1;\n        if m is not Data(d) { continue; }\n        t = t + d;\n    }\n    t\n}\nfn g(a: Msg, b: Msg): Int {\n    var t = 0;\n    var i = 0;\n    while i < 2 {\n        let m = if i == 0 { a } else { b };\n        i = i + 1;\n        if m is not Data(d) { break; }\n        t = t + d;\n    }\n    t\n}\npub fn main() { print(f(Msg::Data(1), Msg::Ping, Msg::Data(10))); print(g(Msg::Data(1), Msg::Data(5)), g(Msg::Ping, Msg::Data(5))); }");
    assert_eq!(a, vec!["11", "6 0"]);
}

#[test]
fn mat_7_ok_is_not_with_else_binds_in_the_else_block() {
    let a = prints("fn f(m: Msg): Int { if m is not Data(b) { 7 } else { b * 2 } }\npub fn main() { print(f(Msg::Data(4)), f(Msg::Ping)); }");
    assert_eq!(a, vec!["8 7"]);
}

#[test]
fn mat_7_ok_is_not_without_binders_needs_no_divergence() {
    let a = prints("fn f(m: Msg): Int { var n = 0; if m is not Data(_) { n = 5; } n }\npub fn main() { print(f(Msg::Ping), f(Msg::Data(1))); }");
    assert_eq!(a, vec!["5 0"]);
}

#[test]
fn mat_7_ok_while_is_binds_in_the_body() {
    let a = prints("enum Q { Go(Int), Stop }\nfn step(q: Q): Q { match q { Go(k) => if k >= 5 { Q::Stop } else { Q::Go(k + 1) }, Stop => Q::Stop } }\npub fn main() { var q = Q::Go(1); var acc = 0; while q is Go(k) { acc = acc + k; q = step(q); } print(acc); }");
    assert_eq!(a, vec!["15"]);
}

#[test]
fn mat_7_ok_a_narrowed_name_shadows_an_outer_one_only_after_the_if() {
    let a = prints("fn f(m: Msg): Int { let v = 100; if m is Data(v) { return v; } v }\npub fn main() { print(f(Msg::Data(3)), f(Msg::Ping)); }");
    assert_eq!(a, vec!["3 100"]);
}

#[test]
fn mat_7_fail_or_binds_nothing() {
    rejects("fn f(r: Result[String, Int]): Int { if r is Ok(v) || r is Err(v) { 1 } else { 0 } }", "E1414");
}

#[test]
fn mat_7_fail_not_binds_nothing() {
    rejects("fn f(m: Msg): Int { if !(m is Data(v)) { return 0; } v }", "E1414");
}

#[test]
fn mat_7_fail_is_not_that_may_fall_through() {
    let e = rejects("fn fix(): Int { 1 }\nfn f(m: Msg): Int { if m is not Data(v) { fix() } v }", "E1414");
    assert!(e.iter().any(|m| m.contains("may fall through")), "{:?}", e);
}

#[test]
fn mat_7_fail_is_not_with_else_does_not_bind_after_the_if() {
    rejects("fn f(m: Msg): Int { if m is not Data(v) { 1 } else { 2 }; v }", "E1414");
}

#[test]
fn mat_7_fail_binding_outside_its_scope() {
    rejects("fn f(m: Msg): Int { if m is Data(v) { 1 } else { v } }", "E1414");
    rejects("fn f(m: Msg): Int { if m is Data(v) { 1 } else { 2 }; v }", "E1414");
}

#[test]
fn mat_7_fail_binder_in_a_plain_value() {
    rejects("fn f(m: Msg): Bool { let ok = m is Data(v); ok }", "E1414");
}

#[test]
fn mat_7_fail_is_not_does_not_bind_in_the_then_block() {
    rejects("fn f(m: Msg): Int { if m is not Data(v) { v } else { 0 } }", "E1414");
}

#[test]
fn mat_7_fail_and_after_is_not_binds_nothing() {
    rejects("fn f(m: Msg): Int { if m is not Data(v) && true { return 0; } 1 }", "E1414");
}

#[test]
fn mat_7_fail_while_is_not_binds_nothing_after_the_loop() {
    rejects("fn f(m: Msg): Int { while m is not Data(v) { return 0; } v }", "E1414");
}

/// DevEx measurement (lane 037): how many single-edit misspellings of a variant name in an unqualified pattern still
/// compile. Before R-MAT-5 every one did (the name became a catch-all binding); now none may.
#[test]
fn mat_5_misspelled_variants_never_compile_silently() {
    let base = "enum Shape { Circle(Int), Line, Dot }\nfn f(s: Shape): Int { match s { Circle(r) => r, Line => 1, Dot => 2 } }\npub fn main() { print(f(Shape::Dot)); }\n";
    let (mut tried, mut accepted) = (0, 0);
    for name in ["Circle", "Line", "Dot"] {
        let chars: Vec<char> = name.chars().collect();
        let mut variants: Vec<String> = Vec::new();
        for i in 0..chars.len() {
            let mut d = chars.clone();
            d.remove(i);
            variants.push(d.into_iter().collect());
            let mut t = chars.clone();
            t.insert(i, 'x');
            variants.push(t.into_iter().collect());
            let mut r = chars.clone();
            r[i] = 'z';
            variants.push(r.into_iter().collect());
        }
        for v in variants {
            // Keep the spelling capitalised (a lowercase one is a legal binding, caught by the W1412 lint instead).
            if v.is_empty() || !v.chars().next().unwrap().is_uppercase() || v == name {
                continue;
            }
            let src = base.replacen(&format!("{} =>", name), &format!("{} =>", v), 1).replacen(&format!("{}(r)", name), &format!("{}(r)", v), 1);
            tried += 1;
            if front_end(&src).is_ok() {
                accepted += 1;
            }
        }
    }
    assert!(tried >= 20, "tried only {}", tried);
    assert_eq!(accepted, 0, "{} of {} misspellings compiled", accepted, tried);
}
