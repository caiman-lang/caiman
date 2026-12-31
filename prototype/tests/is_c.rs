//! Lane 037 (C3): the C emitted for `x is p` is a tag compare, with no retain for a tag-only test.
//! The interpreter / C agreement on the `is_*` programs is checked by the differential corpus (`diff_c.rs`).

use std::fs;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn emit(src: &str, name: &str) -> String {
    let dir = std::env::temp_dir().join("caiman_is_c");
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(format!("{}.cm", name));
    fs::write(&path, src).expect("write program");
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&path).output().expect("run --emit-c");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// The body of C function `name`, from its definition line to the closing brace at column 0.
fn function<'a>(c: &'a str, signature: &str) -> &'a str {
    let start = c.find(&format!("{} {{", signature)).unwrap_or_else(|| panic!("no definition of {}", signature));
    let end = c[start..].find("\n}\n").expect("end of function") + start;
    &c[start..end]
}

#[test]
fn tag_only_is_is_one_tag_compare_and_no_retain() {
    let c = emit(
        "enum Msg { Data(Int), Ping }\nfn flag(m: Msg): Bool { m is Data(_) }\npub fn main() { print(flag(Msg::Ping)); }\n",
        "tag_only",
    );
    let f = function(&c, "bool tag_only__flag(S_Msg v1)");
    assert_eq!(f.matches(".tag != 0").count(), 1, "{}", f);
    assert!(!f.contains("rt_retain"), "{}", f);
    // DECISIONS 118.1: lane 350's runtime/rt_hdr.h is in every program, so the text `rt_retain(` is there once, as the definition
    // (`static inline void rt_retain(void* p)`). The whole-program check counts retain calls: every occurrence must be that definition.
    let calls = c.matches("rt_retain(").count() - c.matches("void rt_retain(").count();
    assert_eq!(calls, 0, "no retain call anywhere in a program with only a tag test");
}

#[test]
fn is_with_a_scalar_binder_is_one_compare_and_one_load() {
    let c = emit(
        "enum Msg { Data(Int), Ping }\nfn val(m: Msg): Int { if m is Data(v) { v } else { 0 } }\npub fn main() { print(val(Msg::Data(3))); }\n",
        "scalar_binder",
    );
    let f = function(&c, "int64_t scalar_binder__val(S_Msg v1)");
    assert_eq!(f.matches(".tag != 0").count(), 1, "{}", f);
    assert_eq!(f.matches(".u.v0.a0").count(), 1, "{}", f);
    assert!(!f.contains("rt_retain"), "{}", f);
}

/// The corpus program `tests/programs/<name>.cm` as C.
fn emit_corpus(name: &str) -> String {
    let src = fs::read_to_string(format!("{}/tests/programs/{}.cm", env!("CARGO_MANIFEST_DIR"), name)).expect("corpus program");
    emit(&src, name)
}

// Lane 153 (B-499, P5; fix round): the else body of an `is` chain is emitted once when the then-value is a primitive
// computed from the chain's own binders, and is copied for every shape the join does not carry (a borrow, a slice, a
// moved owner). The C4 counts of the lane stay 1 and 1.
#[test]
fn join_point_emits_the_else_body_once_for_a_binder_or_arithmetic_value() {
    assert_eq!(emit_corpus("join499_01_four_failure_points").matches("else branch body marker").count(), 1);
    assert_eq!(emit_corpus("join499_02_two_failure_points").matches("two point else marker").count(), 1);
}

#[test]
fn join_point_is_not_used_for_a_borrow_a_slice_or_a_moved_owner() {
    let c = emit_corpus("join499_09_borrowed_then");
    assert!(c.matches("else of pick").count() >= 2, "a borrowed then-value keeps the copying form");
    assert!(c.matches("else of head").count() >= 2, "a slice then-value keeps the copying form");
    assert!(emit_corpus("join499_10_unique_moved_then").matches("else of keep").count() >= 2, "a moved owner keeps the copying form");
}

#[test]
fn a_then_block_that_returns_on_every_path_makes_the_chain_a_statement() {
    let c = emit_corpus("join499_11_then_returns_in_if");
    assert_eq!(c.matches("else of f").count(), 1);
    assert_eq!(c.matches("else of g").count(), 1);
}
