//! Lane 924 (B-2247, with B-2282 and B-2266; checks C3 of the goal): the checker refusals that the C backend's frees depend on.
//!
//! The statement-end free of anchored call-result temporaries, `hand_on` in `field`, and the Var/Field arm of `fresh_value_in` (lanes
//! 901 to 903) are sound only while the checker keeps a field read a borrow and a block-tail `let y = x` a move. Each program of
//! `tests/programs/e_a2b2_01_*` to `e_a2b2_18_*` is one way to break that contract, and the checker refuses each with the code named
//! here. A test fails when the program runs or when its code is missing from stderr. The three cgen.rs sites name this file in a comment.
//! `sanitizer_setup_error` (lane 924, B-2245) has its own unit tests at the end.

#[allow(dead_code)]
mod common;

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const MUST_HOLD: &str = "cgen.rs frees depend on this refusal: before relaxing it re-run leak_901, leak_902, leak_903 and route the read through move_out or a retain (B-2247, B-2282, B-2266)";

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

/// The program is refused: a non-zero exit and each of `codes` in stderr (`error[EXXXX]`).
fn refused(name: &str, codes: &[&str]) {
    let out = Command::new(BIN).arg(program(name)).output().expect("run the interpreter");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!out.status.success(), "{name}: the program ran, it must be refused. {MUST_HOLD}");
    for code in codes {
        let tag = format!("error[{code}]");
        assert!(err.contains(&tag), "{name}: no {tag} in stderr. {MUST_HOLD}\n{}", err.chars().take(800).collect::<String>());
    }
}

#[test]
fn refused_e0104_01_borrow_fn_of_temp() {
    refused("e_a2b2_01_e0104_borrow_fn_of_temp", &["E0104"]);
}

#[test]
fn refused_e0110_02_own_arg_field_of_call() {
    refused("e_a2b2_02_e0110_own_arg_field_of_call", &["E0110"]);
}

#[test]
fn refused_e0110_03_own_arg_block_field() {
    refused("e_a2b2_03_e0110_own_arg_block_field", &["E0110"]);
}

#[test]
fn refused_e0110_04_record_literal() {
    refused("e_a2b2_04_e0110_record_literal", &["E0110"]);
}

#[test]
fn refused_e0110_05_record_literal_block() {
    refused("e_a2b2_05_e0110_record_literal_block", &["E0110"]);
}

#[test]
fn refused_e0110_06_own_arg_bytes_field() {
    refused("e_a2b2_06_e0110_own_arg_bytes_field", &["E0110"]);
}

#[test]
fn refused_e0106_07_let_then_own_arg() {
    refused("e_a2b2_07_e0106_let_then_own_arg", &["E0106"]);
}

#[test]
fn refused_e0111_08_var_field_of_call() {
    refused("e_a2b2_08_e0111_var_field_of_call", &["E0111"]);
}

#[test]
fn refused_e0111_09_var_block_field() {
    refused("e_a2b2_09_e0111_var_block_field", &["E0111"]);
}

#[test]
fn refused_e0110_e0111_10_assign_var() {
    refused("e_a2b2_10_e0111_assign_var", &["E0110", "E0111"]);
}

#[test]
fn refused_e0111_11_let_then_var_copy() {
    refused("e_a2b2_11_e0111_let_then_var_copy", &["E0111"]);
}

#[test]
fn refused_e0105_12_some_field() {
    refused("e_a2b2_12_e0105_some_field", &["E0105"]);
}

#[test]
fn refused_e0103_13_return_field() {
    refused("e_a2b2_13_e0103_return_field", &["E0103"]);
}

#[test]
fn refused_e0103_14_tail_field() {
    refused("e_a2b2_14_e0103_tail_field", &["E0103"]);
}

#[test]
fn refused_e0103_15_let_then_return() {
    refused("e_a2b2_15_e0103_let_then_return", &["E0103"]);
}

#[test]
fn refused_e0102_16_use_after_block_move() {
    refused("e_a2b2_16_e0102_use_after_block_move", &["E0102"]);
}

#[test]
fn refused_e0102_17_let_chain_block_then_use() {
    refused("e_a2b2_17_e0102_let_chain_block_then_use", &["E0102"]);
}

#[test]
fn refused_e0119_18_cancel_bound_twin() {
    refused("e_a2b2_18_e0119_cancel_bound_twin", &["E0119"]);
}

// ---- lane 924 (B-2245): the sanitizer setup check of the cargo harnesses ----

#[test]
fn setup_error_names_apple_clang_for_detect_leaks() {
    let line = "==4242==AddressSanitizer: detect_leaks is not supported on this platform.\n";
    let msg = common::sanitizer_setup_error(line).expect("the abort line is a setup error");
    assert!(msg.starts_with("wrong setup: cc/gcc is Apple clang"), "{msg}");
}

#[test]
fn setup_error_is_none_for_a_normal_run() {
    assert_eq!(common::sanitizer_setup_error("stats: live=6 freed=0\n"), None);
    assert_eq!(common::sanitizer_setup_error(""), None);
}
