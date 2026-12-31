//! Tests for lane 038: `match` and `is` move the payloads of a `Result` that holds unique values (R-MAT-3, R-MAT-6,
//! DECISIONS 26.2 and 33.8). The positive programs also live in `tests/programs/mv38_*.cm`, which the differential
//! harness runs in the interpreter and in C under ASan and UBSan; `tests/move_cancel.rs` checks the cancel paths for
//! growth. Each rule's mutants are in `mutation_tests.rs`.

use crate::{front_end, run_source};

const HEAD: &str = "impl Error for E1 { code: \"E_1\", retryable: false, personal: false }\nenum E1 { Bad, Worse(Int) }\nfn mk(n: Int): Result[E1, Bytes] { if n > 0 { Ok(bytes_new(n)) } else { Err(E1::Bad) } }\nunique type P { buf: Bytes, n: Int }\nfn mkp(n: Int): Result[E1, unique P] { if n > 0 { Ok(P { buf: bytes_new(n), n: n }) } else { Err(E1::Bad) } }\nresource type Link closes E1 { fd: Int, on_unwind(self) { discard self.close(); } }\nfn open(n: Int): Result[E1, Link] { if n > 0 { Ok(Link { fd: n }) } else { Err(E1::Bad) } }\n";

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

fn accepts(body: &str) {
    if let Err(e) = front_end(&prog(body)) {
        panic!("rejected:\n{}\n{:?}", prog(body), e);
    }
}

// ----- what became expressible -----

#[test]
fn mat_3_ok_match_binds_a_bytes_payload() {
    let a = prints("pub fn main() { match mk(3) { Ok(b) => print(bytes_len(b)), Err(_) => print(0 - 1) } match mk(0) { Ok(b) => print(bytes_len(b)), Err(_) => print(0 - 1) } }");
    assert_eq!(a, vec!["3", "-1"]);
}

#[test]
fn mat_3_ok_match_binds_a_unique_record_payload() {
    let a = prints("pub fn main() { match mkp(2) { Ok(p) => { let P { buf, n } = p; print(bytes_len(buf) + n) }, Err(_) => print(0) } }");
    assert_eq!(a, vec!["4"]);
}

#[test]
fn mat_3_ok_match_binds_a_resource_and_closes_it() {
    let a = prints("pub fn main() { match open(4) { Ok(l) => { print(l.fd); discard l.close(); }, Err(_) => print(0) } match open(0) { Ok(l) => { discard l.close(); }, Err(_) => print(\"none\") } }");
    assert_eq!(a, vec!["4", "none"]);
}

#[test]
fn mat_3_ok_the_payload_leaves_the_arm_as_a_value() {
    let a = prints("fn pick(n: Int): Bytes { match mk(n) { Ok(b) => b, Err(_) => bytes_new(1) } }\npub fn main() { print(bytes_len(pick(5)), bytes_len(pick(0))); }");
    assert_eq!(a, vec!["5 1"]);
}

#[test]
fn mat_3_ok_a_named_result_is_consumed_by_the_match() {
    accepts("pub fn main() { let r = mk(3); match r { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } }");
}

#[test]
fn mat_3_ok_a_result_parameter_is_matched_and_a_tag_test_keeps_it() {
    let a = prints("fn f(r: Result[E1, Bytes]): Int { let t = r is Ok(_); match r { Ok(b) => bytes_len(b) + if t { 100 } else { 0 }, Err(_) => 0 - 1 } }\npub fn main() { print(f(mk(2)), f(mk(0))); }");
    assert_eq!(a, vec!["102 -1"]);
}

#[test]
fn mat_6_ok_is_with_a_binder_moves_the_payload() {
    let a = prints("fn big(n: Int): Bool { mk(n) is Ok(b) && bytes_len(b) > 4 }\nfn len(n: Int): Int { if mk(n) is not Ok(b) { return 0 - 1; } bytes_len(b) }\npub fn main() { print(big(2), big(9), len(3), len(0)); }");
    assert_eq!(a, vec!["false true 3 -1"]);
}

// ----- the move rule: single use afterwards -----

#[test]
fn mat_3_fail_a_matched_name_is_dead_afterwards() {
    rejects("pub fn main() { let r = mk(1); match r { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } match r { Ok(_) => print(1), Err(_) => print(2) } }", "E0102");
}

#[test]
fn mat_3_fail_a_moved_result_cannot_be_matched() {
    rejects("pub fn main() { let r = mk(1); let a = r; match r { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } discard a; }", "E0102");
}

#[test]
fn mat_3_fail_a_result_passed_twice() {
    rejects("fn use2(r: Result[E1, Bytes]): Result[E1, Int] { let b = r?; Ok(bytes_len(b)) }\npub fn main() { let r = mk(3); discard use2(r); discard use2(r); }", "E0102");
}

#[test]
fn mat_3_fail_a_result_copied_twice() {
    rejects("pub fn main() { let r = mk(3); let a = r; let b = r; discard a; discard b; }", "E0102");
}

#[test]
fn mat_3_fail_an_arm_payload_moved_twice() {
    rejects("pub fn main() { match mk(2) { Ok(b) => { let c = b; print(bytes_len(b)); }, Err(_) => print(0) } }", "E0102");
}

#[test]
fn mat_3_fail_an_is_binder_consumes_the_name() {
    rejects("pub fn main() { let r = mk(1); if r is Ok(b) { print(bytes_len(b)) } match r { Ok(_) => print(1), Err(_) => print(2) } }", "E0102");
}

#[test]
fn mat_3_fail_a_match_in_a_loop_on_a_name_from_before_it() {
    rejects("pub fn main() { let r = mk(1); var i = 0; while i < 2 { match r { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } i = i + 1; } }", "E0114");
}

#[test]
fn mat_3_ok_a_match_in_a_loop_on_a_fresh_call() {
    accepts("pub fn main() { var i = 0; while i < 3 { match mk(i) { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } i = i + 1; } }");
}

// ----- resources: nothing is dropped unclosed (R-OWN-7) -----

#[test]
fn mat_3_fail_a_catch_all_arm_drops_a_resource() {
    rejects("pub fn main() { match open(1) { Err(_) => print(0), _ => print(1) } }", "E0107");
}

#[test]
fn mat_3_fail_an_underscore_binder_drops_a_resource() {
    rejects("pub fn main() { match open(1) { Ok(_) => print(1), Err(_) => print(0) } }", "E0107");
}

#[test]
fn mat_3_fail_a_bound_resource_left_open_at_the_arm_end() {
    rejects("pub fn main() { match open(1) { Ok(l) => print(1), Err(_) => print(0) } }", "E0107");
}

#[test]
fn mat_3_fail_a_bound_resource_left_open_at_a_return() {
    rejects("fn f(): Int { match open(1) { Ok(l) => { return 1; }, Err(_) => 0 } }\npub fn main() { print(f()); }", "E0107");
}

#[test]
fn mat_3_fail_a_resource_closed_in_one_arm_only() {
    rejects("pub fn main() { match open(1) { Ok(l) => { if l.fd > 3 { discard l.close(); } }, Err(_) => print(0) } }", "E0107");
}

#[test]
fn mat_6_fail_an_is_that_fails_drops_the_other_resource() {
    rejects("pub fn main() { if open(1) is Err(e) { print(0) } else { print(1) } }", "E0107");
}

#[test]
fn mat_6_fail_an_is_binder_left_open() {
    rejects("pub fn main() { if open(1) is Ok(l) { print(l.fd) } }", "E0107");
}

#[test]
fn mat_6_ok_tag_only_is_on_a_resource_result_is_a_peek_of_a_temporary() {
    // No binder: nothing moves, and the temporary Result holds the resource (the harness frees it); a name is rejected below.
    accepts("pub fn main() { print(open(1) is Err(_)); }");
}

#[test]
fn mat_3_fail_discarding_a_result_that_holds_a_resource() {
    rejects("pub fn main() { discard open(1); }", "E0107");
}



// ----- a Result that holds a resource is linear: stored, then consumed exactly once -----

#[test]
fn linear_a_stored_result_is_consumed_by_match_or_question_mark() {
    accepts("pub fn main() { let a = open(1); match a { Ok(l) => { discard l.close(); }, Err(_) => print(0) } }");
    accepts("fn run(): Result[E1, Int] { let a = open(1); let l = a?; discard l.close(); Ok(1) }\npub fn main() { discard run(); }");
}

#[test]
fn linear_fail_a_stored_result_never_consumed() {
    rejects("pub fn main() { let r = open(1); print(1); }", "E0107");
}

#[test]
fn linear_fail_a_parameter_never_consumed() {
    rejects("fn f(r: Result[E1, Link]): Int { 1 }\npub fn main() { print(1); }", "E0107");
}

#[test]
fn linear_fail_a_catch_all_binding_never_consumed() {
    rejects("pub fn main() { match open(1) { r => print(1) } }", "E0107");
}

#[test]
fn linear_fail_a_stored_result_used_twice() {
    rejects("fn run(): Result[E1, Int] { let a = open(1); let l = a?; let m = a?; discard l.close(); discard m.close(); Ok(1) }\npub fn main() { discard run(); }", "E0107");
}

#[test]
fn linear_fail_a_stored_result_left_at_an_early_return() {
    rejects("fn f(c: Bool): Int { let a = open(1); if c { return 1; } match a { Ok(l) => { discard l.close(); 2 }, Err(_) => 3 } }\npub fn main() { print(f(true)); }", "E0107");
}

#[test]
fn question_mark_consumes_a_named_bytes_result() {
    rejects("fn run(): Result[E1, Int] { let a = mk(3); let x = a?; let y = a?; Ok(bytes_len(x) + bytes_len(y)) }\npub fn main() { discard run(); }", "E0102");
}

// ----- what is still not matched (E0115, E0110, E0119) -----

#[test]
fn e0115_a_bare_unique_a_handle_a_channel_a_borrow() {
    rejects("pub fn main() { let b = bytes_new(2); match b { _ => print(1) } }", "E0115");
    rejects("fn w(): Int { 1 }\npub fn main() with Spawn { let h = spawn w(); match h { _ => print(1) } }", "E0115");
    rejects("pub fn main() with Suspend { let ch = channel(1, Block); match ch { _ => print(1) } }", "E0115");
    rejects("fn f(r: borrow Result[E1, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(_) => 0 } }\npub fn main() { let r = mk(1); print(f(r)); discard r; }", "E0115");
}

#[test]
fn e0115_a_result_with_a_cell_in_it() {
    rejects("fn f(r: Result[E1, Cell[Int]]): Int { match r { Ok(c) => 1, Err(_) => 0 } }\npub fn main() { print(1); }", "E0115");
}

#[test]
fn e0119_a_result_temporary_across_a_suspension() {
    rejects(
        "fn take(r: Result[E1, Bytes], v: Int): Int { match r { Ok(b) => bytes_len(b) + v, Err(_) => v } }\npub fn main() with Spawn, Suspend { let c = channel(1, Block); print(take(mk(3), recv(c))); }",
        "E0119",
    );
}

#[test]
fn e0109_a_counted_enum_still_cannot_hold_a_unique_payload() {
    rejects("enum Opt { Some(Bytes), None }\npub fn main() { print(1); }", "E0109");
}

#[test]
fn e0120_a_result_that_owns_a_payload_is_not_the_argument_of_a_result() {
    rejects("fn f(): Result[E1, Result[E1, Bytes]] { Err(E1::Bad) }\npub fn main() { discard f(); }", "E0120");
    rejects("fn f(r: Result[E1, Result[E1, Link]]) { discard r; }\npub fn main() { print(1); }", "E0120");
}

// ----- the payload binder is the root of any borrow made from it (R-OWN-3): the borrow cannot leave the arm -----

#[test]
fn e0104_a_slice_of_an_arm_binder_is_not_the_value_of_the_arm() {
    rejects("fn f(): Int { let keep = bytes_new(2); let s = match mk(3) { Ok(b) => slice(b, 0, 2), Err(_) => slice(keep, 0, 1) }; bytes_len(s) }\npub fn main() { print(f()); }", "E0104");
}

#[test]
fn e0104_a_slice_of_an_is_binder_is_not_the_value_of_the_block() {
    rejects("fn f(): Int { let keep = bytes_new(2); let s = if mk(3) is Ok(b) { slice(b, 0, 2) } else { slice(keep, 0, 1) }; bytes_len(s) }\npub fn main() { print(f()); }", "E0104");
}

#[test]
fn e0104_a_borrow_returning_call_on_an_arm_binder() {
    rejects("fn first(b: borrow Bytes): borrow[b] Bytes { slice(b, 0, 1) }\nfn f(): Int { let keep = bytes_new(2); let s = match mk(3) { Ok(b) => first(b), Err(_) => first(keep) }; bytes_len(s) }\npub fn main() { print(f()); }", "E0104");
}

#[test]
fn mat_3_ok_a_slice_of_an_arm_binder_used_inside_the_arm() {
    let a = prints("fn len2(b: borrow Bytes): Int { bytes_len(b) }\nfn f(): Int { match mk(3) { Ok(b) => { let s = slice(b, 0, 2); len2(s) + len2(b) }, Err(_) => 0 } }\npub fn main() { print(f()); }");
    assert_eq!(a, vec!["5"]);
}

#[test]
fn e0115_a_result_that_holds_a_handle_is_not_matched() {
    rejects("fn w(): Int { 1 }\npub fn main() with Spawn {\n    let h = spawn w();\n    let r = if false { Err(E1::Bad) } else { Ok(h) };\n    match r { Ok(x) => print(1), Err(_) => print(0) }\n}\n", "E0115");
}

// ----- lane 248 (L2): a Result or Option that holds a channel end is matched by moving the end -----

#[test]
fn ch248_ok_result_and_option_with_a_channel_end_are_matched() {
    accepts("fn f(r: Result[E1, Receiver[Int]]): Int { match r { Ok(rx) => 1, Err(_) => 0 } }\npub fn main() { print(1); }");
    accepts("fn f(r: Result[E1, unique Receiver[Int]]): Int { match r { Ok(rx) => 1, Err(_) => 0 } }\npub fn main() { print(1); }");
    accepts("fn f(r: Result[E1, Sender[Int]]): Int { match r { Ok(tx) => 1, Err(_) => 0 } }\npub fn main() { print(1); }");
    accepts("fn f(r: Result[E1, Channel[Int]]): Int { match r { Ok(c) => 1, Err(_) => 0 } }\npub fn main() { print(1); }");
    accepts("fn f(o: Option[Channel[Int]]): Int { match o { Some(c) => 1, None => 0 } }\npub fn main() { print(1); }");
}

#[test]
fn ch248_fail_a_catch_all_arm_that_drops_the_channel_end_is_e0107() {
    rejects("fn f(r: Result[E1, Receiver[Int]]): Int { match r { Err(_) => 0, _ => 1 } }\npub fn main() { print(1); }", "E0107");
}

#[test]
fn ch248_fail_the_matched_name_is_dead_after_the_match_e0102() {
    rejects("fn f(r: Result[E1, Receiver[Int]]): Int { let a = match r { Ok(rx) => 1, Err(_) => 0 }; match r { Ok(rx) => a, Err(_) => 0 } }\npub fn main() { print(1); }", "E0102");
}

#[test]
fn ch248_fail_a_result_that_holds_a_channel_end_inside_another_is_e0120() {
    rejects("fn f(r: Result[E1, Result[E1, Receiver[Int]]]): Int { 1 }\npub fn main() { print(1); }", "E0120");
    rejects("fn f(r: Option[Result[E1, Sender[Int]]]): Int { 1 }\npub fn main() { print(1); }", "E0120");
}

#[test]
fn ch248_ok_a_channel_end_result_held_across_a_suspension_is_not_e0119() {
    accepts("fn open_rx(): Result[E1, Receiver[Int]] { let (tx, rx) = channel(1, Block); Ok(rx) }\nfn take(r: Result[E1, Receiver[Int]], v: Int): Int { match r { Ok(rx) => v, Err(_) => v } }\npub fn main() with Spawn, Suspend { let c = channel(1, Block); print(take(open_rx(), recv(c))); }");
}

#[test]
fn e0104_a_slice_of_an_is_not_binder_is_not_the_value_of_the_else_block() {
    rejects("fn f(): Int { let keep = bytes_new(2); let s = if mk(3) is not Ok(b) { slice(keep, 0, 1) } else { slice(b, 0, 2) }; bytes_len(s) }\npub fn main() { print(f()); }", "E0104");
}

// ----- lane 038 Fable review fixes: F1 (a wrapped scrutinee consumes its name), F2 (a binder left of `&&`), F3 (arm shadowing) -----

#[test]
fn review_f1_a_block_wrapped_scrutinee_consumes_the_name() {
    // review c01: `match { r }` moves `r`, so the second match on `r` is a use after the move.
    rejects("pub fn main() { let r = open(3); match { r } { Ok(f) => { print(f.fd); discard f.close(); }, Err(_) => print(0) } match r { Ok(f) => { print(f.fd); discard f.close(); }, Err(_) => print(0) } }", "E0107");
}

#[test]
fn review_f1_two_block_wrapped_matches_on_a_resource_are_rejected() {
    // review c03
    rejects("pub fn main() { let r = open(3); match { r } { Ok(f) => { discard f.close(); }, Err(_) => print(0) } match { r } { Ok(f) => { discard f.close(); }, Err(_) => print(0) } }", "E0107");
}

#[test]
fn review_f1_an_if_wrapped_scrutinee_consumes_the_name() {
    // review c05
    rejects("pub fn main() { let r = open(3); match if true { r } else { open(1) } { Ok(f) => { discard f.close(); }, Err(_) => print(0) } match r { Ok(f) => { discard f.close(); }, Err(_) => print(0) } }", "E0107");
}

#[test]
fn review_f1_an_is_on_a_block_consumes_the_name() {
    // review c02
    rejects("pub fn main() { let r = open(3); if { r } is Ok(f) { discard f.close(); } if r is Ok(g) { discard g.close(); } }", "E0107");
}

#[test]
fn review_f1_a_block_wrapped_try_consumes_the_name() {
    // review c04: `{ a }?` takes the payload, so the second `?` reads a moved name.
    rejects("fn g(a: Result[E1, Link]): Result[E1, Int] { let x = { a }?; discard x.close(); let y = { a }?; discard y.close(); Ok(1) }\npub fn main() { print(0); }", "E0107");
}

#[test]
fn review_f1_a_loop_over_a_block_wrapped_scrutinee_is_rejected() {
    // review c23: the scrutinee is moved on the first iteration.
    rejects("pub fn main() { let a = open(3); var i = 0; while i < 2 { i = i + 1; match { a } { Ok(f) => { discard f.close(); }, Err(_) => {} } } close_all(a); }\nfn close_all(r: Result[E1, Link]) { match r { Ok(f) => { discard f.close(); }, Err(_) => {} } }", "E0114");
}

#[test]
fn review_f1_a_block_wrapped_bytes_result_is_consumed() {
    rejects("pub fn main() { let r = mk(3); match { r } { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } match r { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } }", "E0102");
}

#[test]
fn review_f1_ok_a_block_wrapped_temporary_is_matched() {
    let a = prints("pub fn main() { match { mk(3) } { Ok(b) => print(bytes_len(b)), Err(_) => print(0) } }");
    assert_eq!(a, vec!["3"]);
}

#[test]
fn review_f2_a_resource_bound_left_of_and_in_an_if_is_rejected() {
    // review c07: the binder is in scope only when `f.fd > 5` holds; on the false path `f` is never closed.
    rejects("pub fn main() { if open(3) is Ok(f) && f.fd > 5 { discard f.close(); } else { print(\"no\"); } }", "E0107");
}

#[test]
fn review_f2_a_resource_bound_left_of_and_without_else_is_rejected() {
    // review c19
    rejects("pub fn main() { if open(3) is Ok(f) && f.fd > 5 { discard f.close(); } }", "E0107");
}

#[test]
fn review_f2_ok_a_binder_left_of_and_with_a_constant_true_right_side() {
    accepts("pub fn main() { if open(3) is Ok(f) && true { discard f.close(); } }");
}

#[test]
fn review_f3_an_arm_binder_named_like_the_scrutinee_prints_the_payload() {
    // review a29, a30 (the interpreter used to empty the new binding)
    let a = prints("pub fn main() { let r = open(7); match r { Ok(r) => { print(r.fd); discard r.close(); }, Err(_) => print(0) } }");
    assert_eq!(a, vec!["7"]);
    let b = prints("pub fn main() { let r = open(7); if r is Ok(r) { print(r.fd); discard r.close(); } else { print(0); } }");
    assert_eq!(b, vec!["7"]);
}

#[test]
fn review_f3_a_catch_all_named_like_the_scrutinee_passes_the_resource() {
    // review b32
    let a = prints("fn close_it(r: Result[E1, Link]) { match r { Ok(f) => { print(f.fd); discard f.close(); }, Err(_) => {} } }\npub fn main() { let r = open(5); match r { r => close_it(r) } print(\"done\"); }");
    assert_eq!(a, vec!["5", "done"]);
}

// ----- lane 127, B-611: a Bytes binder left of a non-constant `&&` stays accepted (probes: scratch/p611, handoff 127) -----

#[test]
fn b611_ok_a_bytes_binder_left_of_and_is_accepted() {
    accepts("fn eat(b: unique Bytes): Bool { bytes_len(b) > 5 }\nfn f(n: Int): Int { if mk(n) is Ok(b) && bytes_len(b) > 5 { 1 } else { 0 } }\nfn g(n: Int): Int { if mk(n) is Ok(b) && eat(b) { 1 } else { 0 } }\npub fn main() { print(f(7) + g(7)); }");
}

#[test]
fn b611_ok_the_same_with_a_constant_true_and_a_single_is_are_accepted() {
    accepts("fn f(n: Int): Int { if mk(n) is Ok(b) && true { bytes_len(b) } else { 0 } }\nfn g(n: Int): Int { if mk(n) is Ok(b) { bytes_len(b) } else { 0 } }\npub fn main() { print(f(3) + g(3)); }");
}

#[test]
fn b611_a_bytes_binder_moved_by_the_right_side_is_not_usable_in_the_then_block() {
    rejects("fn eat(b: unique Bytes): Bool { bytes_len(b) > 5 }\nfn f(n: Int): Int { if mk(n) is Ok(b) && eat(b) { bytes_len(b) } else { 0 } }\npub fn main() { print(f(7)); }", "E0102");
}

#[test]
fn ch248_fail_a_channel_end_result_moved_in_a_loop_is_e0114() {
    rejects("fn open_rx(): Result[E1, Receiver[Int]] { let (tx, rx) = channel(1, Block); Ok(rx) }\npub fn main() with Suspend { let r = open_rx(); var i = 0; while i < 2 { match r { Ok(x) => print(recv(x)), Err(_) => print(0) } i = i + 1; } }", "E0114");
}

// ----- B-1472: `check f(..) is Err(..)` on a `Result[_, Vec[_]]` temporary -----

fn check_lowered(body: &str) -> Result<(crate::parser::Program, Vec<String>), Vec<String>> {
    let src = format!("{}{}\n", HEAD, body);
    let prog = crate::parser::parse(&src).map_err(|e| vec![e])?;
    let specs: Vec<crate::testlower::UnitSpec> = prog
        .tests
        .iter()
        .enumerate()
        .map(|(id, t)| crate::testlower::UnitSpec { id, src: crate::testlower::Source::Test(t) })
        .chain(
            prog.examples
                .iter()
                .flat_map(|d| d.rows.iter().map(move |r| (d, r)))
                .enumerate()
                .map(|(id, (d, r))| crate::testlower::UnitSpec { id: prog.tests.len() + id, src: crate::testlower::Source::Row(d, r) }),
        )
        .collect();
    let built = crate::testlower::build(&prog, &specs).map_err(|e| vec![e])?;
    crate::front_end_prog(built)
}

#[test]
fn b1472_ok_check_is_err_on_result_vec_and_bytes_temps() {
    let src = "fn mkv(n: Int): Result[E1, Vec[Int]] { if n > 0 { Ok([n]) } else if n == 0 { Err(E1::Bad) } else { Err(E1::Worse(n)) } }\nexamples mkv { 0 => is Err(Bad); (0 - 1) => is Err(Worse(-1)); 1 => is Ok(_); }\ntest \"temps\" { check mkv(0) is Err(E1::Bad); check mkv(0 - 2) is Err(E1::Worse(-2)); check mkv(0) is Err(_); check mkv(1) is Ok(_); check mk(0) is Err(E1::Bad); let r = mkv(0); check r is Err(E1::Bad); }\n";
    if let Err(e) = check_lowered(src) {
        panic!("expected check_lowered to accept:\n{:?}", e);
    }
}

#[test]
fn b1472_fail_real_use_after_move_in_same_shape_is_e0102() {
    // 1. Plain function: nested `is Err(Bad)` moves `r`; second `r is Err(_)` is E0102.
    rejects(
        "fn mkv(n: Int): Result[E1, Vec[Int]] { if n > 0 { Ok([n]) } else { Err(E1::Bad) } }\npub fn main() { let r = mkv(0); let ok = r is Err(E1::Bad); print(ok); print(r is Err(_)); }",
        "E0102",
    );
    // 2. Test block: two checks on the same `r` where the first moves `r`.
    let e = check_lowered(
        "fn mkv(n: Int): Result[E1, Vec[Int]] { if n > 0 { Ok([n]) } else { Err(E1::Bad) } }\ntest \"uam\" { let r = mkv(0); check r is Err(E1::Bad); check r is Err(_); }",
    )
    .expect_err("second check on moved r must be E0102");
    assert!(e.iter().any(|m| m.starts_with("error[E0102]:")), "{:?}", e);
    // 3. Test block: `check r is Err(E1::Bad)` followed by `match r`.
    let e2 = check_lowered(
        "fn mkv(n: Int): Result[E1, Vec[Int]] { if n > 0 { Ok([n]) } else { Err(E1::Bad) } }\ntest \"uam2\" { let r = mkv(0); check r is Err(E1::Bad); match r { Ok(v) => { check vec_len(v) == 1; }, Err(_) => { check true; } } }",
    )
    .expect_err("match after moving check must be E0102");
    assert!(e2.iter().any(|m| m.starts_with("error[E0102]:")), "{:?}", e2);
    // 4. Test block: `&&` chain using moved `r` on the right side.
    let e3 = check_lowered(
        "fn mkv(n: Int): Result[E1, Vec[Int]] { if n > 0 { Ok([n]) } else { Err(E1::Bad) } }\ntest \"uam3\" { let r = mkv(0); check r is Err(E1::Bad) && r is Err(_); }",
    )
    .expect_err("rhs after moving lhs must be E0102");
    assert!(e3.iter().any(|m| m.starts_with("error[E0102]:")), "{:?}", e3);
}
