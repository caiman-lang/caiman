//! Lane 888 (B-1880, B-1881, B-1883, B-1986): the MIR types a lent `field copy` through an `arena` or block tail as a view, and the
//! verifier refuses or verifies the shapes of the rows. The probes are in `tests/mir_views_888/`. A shape the checker refuses never
//! reaches the MIR: those are pinned as refused at the front end (exit 1 with the code and its text, at both levels).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn probe(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mir_views_888").join(format!("{}.cm", name))
}

fn run(args: &[&str], file: &PathBuf, level: &str) -> Output {
    Command::new(BIN).args(args).arg(file).env("CAIMAN_MIR_OPT", level).output().expect("run caiman-proto")
}

/// The number after `verify_errors=` in `--mir-stats`.
fn stats_errors(file: &PathBuf, level: &str) -> u32 {
    let o = run(&["--mir-stats"], file, level);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let tail = out.split("verify_errors=").nth(1).unwrap_or_else(|| panic!("no verify_errors in: {}", out));
    tail.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().expect("number")
}

/// The checker refuses the program (E0104 or E0118, before any MIR): every command at both levels exits 1 with `error[code]:` and `text`.
fn refused_at_the_checker(name: &str, code: &str, text: &str) {
    let file = probe(name);
    for level in ["0", "1"] {
        for cmd in [&["--run-mir"][..], &["--emit-mir"][..], &["--mir-stats"][..]] {
            let o = run(cmd, &file, level);
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            assert_eq!(o.status.code(), Some(1), "{} {:?} at CAIMAN_MIR_OPT={}: {}", name, cmd, level, err);
            assert!(err.contains(&format!("error[{}]:", code)) && err.contains(text), "{} {:?} at {}: {}", name, cmd, level, err);
            assert!(o.stdout.is_empty(), "{} {:?} at {}: wrote to stdout", name, cmd, level);
        }
    }
}

/// The checker accepts the program: it runs at both levels and prints `line` (the interpreter's line), the verifier reports nothing.
fn accepted_and_verified(name: &str, line: &str) {
    let file = probe(name);
    for level in ["0", "1"] {
        let o = run(&["--run-mir"], &file, level);
        assert_eq!(o.status.code(), Some(0), "{} at CAIMAN_MIR_OPT={}: {}", name, level, String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), line, "{} at CAIMAN_MIR_OPT={}", name, level);
        assert_eq!(stats_errors(&file, level), 0, "{} --mir-stats at CAIMAN_MIR_OPT={}: verify_errors", name, level);
    }
}

/// B-1880 `f`: the literal shape moves `q` while the lent view `a` of it is live, so the checker refuses it (E0118) before the MIR.
#[test]
fn b1880_f_shape_with_a_move_of_the_owner_is_refused_at_the_checker() {
    refused_at_the_checker("f_refused", "E0118", "`q` is moved while the borrow `a` of it is in scope");
}

/// B-1880 `x` and `pk04`: a lent field of a block-local owner through an `arena` tail is the block's value; the checker refuses it (E0104).
#[test]
fn b1880_x_and_pk04_shapes_are_refused_at_the_checker() {
    refused_at_the_checker("x_refused", "E0104", "a borrow of `n`, declared in this block, is the block's value");
    refused_at_the_checker("pk04_refused", "E0104", "a borrow of `n`, declared in this block, is the block's value");
}

/// B-1880 `f` without the move: the lent read through an arena tail is accepted and verifies with no drop of the view (C1, see
/// `lane888_c1_*` in prototype/src/mir_own_tests.rs for the MIR).
#[test]
fn b1880_f_view_without_the_move_runs_and_verifies() {
    accepted_and_verified("f_view", "5");
}

/// B-1881 (probe s03c): a join passed to a `borrow` parameter runs and verifies at both levels. Since lane 895 the join is lent to the
/// call and dropped once with the receiving `let` (C2, `lane888_c2_*`; the fail-first pins are in prototype/tests/mir_lent_895.rs).
#[test]
fn b1881_s03c_join_passed_to_a_borrow_parameter_runs_and_verifies() {
    accepted_and_verified("s03c_join", "5");
}

/// B-1986: a view yielded by an `if` in a `borrow`-parameter body that a later `set` of the cell invalidates is refused by the checker
/// (E0118), so no program reaches the MIR verifier with it (C4 is met by the refusal).
#[test]
fn b1986_if_yielded_view_then_a_cell_set_is_refused_at_the_checker() {
    refused_at_the_checker("b1986_if_view", "E0118", "is set through its cell `b` while the borrow `z` of it is in scope");
}

/// 888v-2 (probe p1): a `match` join passed to a `borrow` parameter in a `let` runs and verifies at both levels.
#[test]
fn b1881_p1_match_join_passed_to_a_borrow_parameter_runs_and_verifies() {
    accepted_and_verified("b1881_p1_join_match_in_let", "5");
}

/// 888v-2 (probe p2): a join in a `while` body with a `break` runs and verifies at both levels; the join is dropped once per iteration.
#[test]
fn b1881_p2_join_in_a_loop_with_break_runs_and_verifies() {
    accepted_and_verified("b1881_p2_join_in_loop_break", "6");
}

/// 888v-1 (probe q2): a `return` before the join is assigned (the join is built inside the returning branch) runs and verifies.
/// Before the fix the join was registered in the enclosing scope, so the fall-through exit dropped it unassigned (B-212).
#[test]
fn b1881_q2_join_built_in_a_branch_that_returns_runs_and_verifies() {
    accepted_and_verified("b1881_q2_return_before_join", "9");
}

/// 888v-1 (probe p3): a join in a nested block, then a `return` of a join inside an `if`; the exits before and after the join verify.
#[test]
fn b1881_p3_return_after_a_nested_join_runs_and_verifies() {
    accepted_and_verified("b1881_p3_return_after_nested_join", "8\n9\n3");
}

/// 888v2-1 (probes v2, v4, v7, v9): a join lent to a `borrow` parameter of a view-returning callee (the view comes from another
/// parameter), in a branch not taken, in an `if` value, in a tail call, and in a loop with `break`, runs and verifies. Lane 895 lends a
/// join to a `borrow` parameter whose result borrows it, but a tail call and a view that leaves an `if` or `match` arm keep the base move.
#[test]
fn b1881_v2_join_to_a_view_returning_callee_in_a_branch_not_taken_runs_and_verifies() {
    accepted_and_verified("b1881_v2_branch", "3\n3\n1");
}

#[test]
fn b1881_v4_join_to_a_view_returning_callee_in_an_if_value_runs_and_verifies() {
    accepted_and_verified("b1881_v4_ifother", "3\n5");
}

#[test]
fn b1881_v7_join_in_a_tail_call_with_early_returns_runs_and_verifies() {
    accepted_and_verified("b1881_v7_tailview", "1\n3\n2");
}

#[test]
fn b1881_v9_join_to_a_view_returning_callee_in_a_loop_with_break_runs_and_verifies() {
    accepted_and_verified("b1881_v9_loop_break_view", "12");
}
