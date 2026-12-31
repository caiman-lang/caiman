//! Lane 027 rule tests: E0119 (an owned Bytes value held across a suspension in one expression) and the
//! last-use rule of E0118 on paths the corpus files do not cover.

use crate::front_end;

const H: &str = "fn take(b: unique Bytes, v: Int): Int { bytes_len(b) + v }\nfn mk(): Bytes { bytes_new(4) }\nfn later(c: Channel[Int]): Int with Suspend { recv(c) }\nfn quick(c: Int): Int { c }\nunique type W { b: Bytes, v: Int }\n";

fn accepts(body: &str) {
    let src = format!("{}pub fn main() with Spawn, Suspend {{\n    let c = channel(1, Block);\n    {}\n}}\n", H, body);
    if let Err(e) = front_end(&src) {
        panic!("rejected:\n{}\n{:?}", src, e);
    }
}

fn rejects(body: &str, code: &str) {
    let src = format!("{}pub fn main() with Spawn, Suspend {{\n    let c = channel(1, Block);\n    {}\n}}\n", H, body);
    let e = front_end(&src).expect_err("must be rejected");
    let want = format!("error[{}]:", code);
    assert!(e.iter().any(|m| m.starts_with(&want)), "wanted {} for\n{}\ngot {:?}", code, src, e);
}

#[test]
fn e0119_a_temporary_before_a_suspending_builtin() {
    rejects("print(take(bytes_new(8), recv(c)));", "E0119");
}

#[test]
fn e0119_a_call_result_before_a_suspending_builtin() {
    rejects("print(take(mk(), recv(c)));", "E0119");
}

#[test]
fn e0119_a_moved_name_before_a_suspending_builtin() {
    rejects("var b = bytes_new(8);\n    print(take(b, recv(c)));", "E0119");
}

#[test]
fn e0119_a_suspending_user_function() {
    rejects("print(take(bytes_new(8), later(c)));", "E0119");
}

#[test]
fn e0119_a_suspension_inside_a_block_operand() {
    rejects("print(take(bytes_new(8), { yield(); 1 }));", "E0119");
}

#[test]
fn e0119_a_nested_call_keeps_the_outer_temporary_alive() {
    rejects("print(take(bytes_new(8), quick(recv(c))));", "E0119");
}

#[test]
fn e0119_a_struct_literal_field() {
    rejects("let w = W { b: bytes_new(8), v: recv(c) };\n    print(w.v);", "E0119");
}

#[test]
fn e0119_ok_the_buffer_is_bound_first() {
    accepts("let v = recv(c);\n    print(take(bytes_new(8), v));");
    accepts("var b = bytes_new(8);\n    let v = recv(c);\n    print(take(b, v));");
}

#[test]
fn e0119_ok_the_suspension_comes_first() {
    accepts("print(take(bytes_new(8), 1) + recv(c));");
}

#[test]
fn e0119_ok_no_suspension_in_the_expression() {
    accepts("print(take(bytes_new(8), quick(3)));\n    print(take(mk(), 2));");
}

#[test]
fn e0119_ok_send_moves_the_buffer_into_the_channel() {
    accepts("let d: Channel[Bytes] = channel(1, Block);\n    discard send(d, bytes_new(8));");
}

#[test]
fn e0119_a_join_suspends() {
    rejects("let h = spawn later(c);\n    print(take(bytes_new(8), h.join()));", "E0119");
}

const B: &str = "fn f(s: borrow Bytes): Int { bytes_len(s) }\n";

fn e0118_lines(src: &str) -> Vec<String> {
    match front_end(src) {
        Ok(_) => Vec::new(),
        Err(e) => e.into_iter().filter(|m| m.starts_with("error[E0118]")).collect(),
    }
}

#[test]
fn e0118_pass_two_does_not_carry_ticks_between_functions() {
    // `early` is valid (the borrow is dead at the clear); `late` has a loop and one real violation, so pass 2 runs.
    let src = format!(
        "{}fn early() {{ var b = bytes_new(8); let s = slice(b, 0, 4); print(f(s)); bytes_clear(b); }}\n\
         fn late() {{ var b = bytes_new(8); let s = slice(b, 0, 4); var i = 0; while i < 2 {{ print(f(s)); bytes_clear(b); i = i + 1; }} }}\n\
         pub fn main() {{}}\n",
        B
    );
    let errs = e0118_lines(&src);
    assert_eq!(errs.len(), 1, "{:?}", errs);
    assert!(errs[0].contains("`bytes_clear`"));
}

#[test]
fn e0118_a_borrow_read_first_in_a_loop_is_read_again_by_the_next_iteration() {
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); var i = 0; while true {{ let t = s; bytes_clear(b); i = i + 1; if i > 1 {{ break; }} }} }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 1);
}

#[test]
fn e0118_a_plain_read_after_a_name_move_is_a_later_use() {
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(8); var c = bytes_new(8); let s = slice(b, 0, 4); b = c; let t = s; }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 1);
}

#[test]
fn e0118_a_plain_read_before_the_change_is_not_a_later_use() {
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(8); var c = bytes_new(8); let s = slice(b, 0, 4); let t = s; b = c; print(bytes_len(b)); }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 0);
}

// ----- Lane 132 (B-452): every binding form that takes an integer-kinded type commits it to a whole number -----
// `commit_whole` marks the binding; without the mark `n / 2` below turns into a Float division because of the
// `Float` expected elsewhere. One test per form; a form that forgets the mark makes its test fail (E1401).

fn whole_rejected(src: &str) {
    let e = front_end(src).expect_err("a Float cannot receive an Int division");
    assert!(e.iter().any(|m| m.starts_with("error[E1401]:")), "wanted E1401 for\n{}\ngot {:?}", src, e);
}

#[test]
fn whole_number_let_stays_int_division() {
    whole_rejected("fn main() { let n = 3; let x: Float = n / 2; print(x); }\n");
}

#[test]
fn whole_number_var_stays_int_division() {
    whole_rejected("fn main() { var n = 3; let x: Float = n / 2; print(x); }\n");
}

#[test]
fn whole_number_match_binder_stays_int_division() {
    whole_rejected("fn main() { let x: Float = match 3 { k => k / 2 }; print(x); }\n");
}

#[test]
fn whole_number_is_binder_stays_int_division() {
    whole_rejected("fn main() { if 3 is k { let x: Float = k / 2; print(x); } }\n");
}

#[test]
fn whole_number_parameter_stays_int_division() {
    whole_rejected("fn f(k: Int): Float { k / 2 }\nfn main() { print(f(3)); }\n");
}

#[test]
fn whole_number_enum_payload_stays_int_division() {
    whole_rejected("enum E { A(Int), B }\nfn f(e: E): Float { match e { E::A(k) => k / 2, E::B => 0.0 } }\nfn main() { print(f(E::A(3))); }\n");
}

#[test]
fn whole_number_binders_still_divide_as_floats_when_typed_float() {
    // The marks do not break a binding that is a Float from the start.
    assert!(front_end("fn main() { let n: Float = 3; let x: Float = n / 2; print(x); }\n").is_ok());
    assert!(front_end("fn main() { let x: Float = match 3.0 { k => k / 2 }; print(x); }\n").is_ok());
}

// ----- Lane 132 (B-462): pass 2 of the liveness check evaluates ticks in the order of pass 1 -----
// `last_use` is keyed by binding id and tick; if pass 2 counted ticks in another order, a borrow would look dead or
// alive at the wrong site. These tests compare the two tick sequences, function by function, and check the verdict.

/// The tick sequences of pass 1 and pass 2 of a source text (None when it does not parse).
fn tick_pair(src: &str) -> Option<(crate::types::TickTrace, crate::types::TickTrace)> {
    tick_pair_prog(crate::parser::parse(src).ok()?)
}

/// `tick_pair` of a parsed program (the corpus test takes the joined program of each loaded file, lane 158).
fn tick_pair_prog(mut prog: crate::parser::Program) -> Option<(crate::types::TickTrace, crate::types::TickTrace)> {
    crate::patlower::run(&mut prog).ok()?;
    crate::mono::lower_registries(&mut prog).ok()?;
    crate::mono::insert_coercions(&mut prog);
    let report = crate::checker::check(&prog);
    Some(crate::types::tick_traces(&prog, &report.inferred))
}

fn same_ticks(src: &str) -> usize {
    let (a, b) = tick_pair(src).expect("the program parses");
    assert_eq!(a, b, "pass 2 ticks differ from pass 1 for\n{}", src);
    a.len()
}

#[test]
fn liveness_ticks_cross_function_pass_two_matches_pass_one() {
    let src = format!(
        "{}fn early() {{ var b = bytes_new(8); let s = slice(b, 0, 4); print(f(s)); bytes_clear(b); }}\n\
         fn late() {{ var b = bytes_new(8); let s = slice(b, 0, 4); var i = 0; while i < 2 {{ print(f(s)); bytes_clear(b); i = i + 1; }} }}\n\
         pub fn main() {{ early(); late(); }}\n",
        B
    );
    assert!(same_ticks(&src) > 0);
    assert_eq!(e0118_lines(&src).len(), 1);
}

#[test]
fn liveness_ticks_loop_pass_two_matches_pass_one() {
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); var i = 0; while true {{ let t = s; bytes_clear(b); i = i + 1; if i > 1 {{ break; }} }} }}\n",
        B
    );
    assert!(same_ticks(&src) > 0);
    assert_eq!(e0118_lines(&src).len(), 1);
}

#[test]
fn liveness_ticks_early_return_in_an_expr_arm_pass_two_matches_pass_one() {
    // The `return` sits in a match arm that is an expression; the borrow is read after it and changed once.
    let src = format!(
        "{}fn g(n: Int): Int {{ var b = bytes_new(8); let s = slice(b, 0, 4); let v = match n {{ 0 => {{ return f(s); }} _ => n }}; bytes_clear(b); v + f(s) }}\n\
         pub fn main() {{ print(g(1)); }}\n",
        B
    );
    assert!(same_ticks(&src) > 0);
    assert_eq!(e0118_lines(&src).len(), 1, "{:?}", e0118_lines(&src));
}

#[test]
fn liveness_ticks_early_return_in_an_expr_arm_with_a_dead_borrow_is_accepted() {
    // After the arm the borrow is never read again, so the change is valid in pass 2.
    let src = format!(
        "{}fn g(n: Int): Int {{ var b = bytes_new(8); let s = slice(b, 0, 4); let v = match n {{ 0 => {{ return f(s); }} _ => f(s) }}; bytes_clear(b); v }}\n\
         pub fn main() {{ print(g(1)); }}\n",
        B
    );
    assert!(same_ticks(&src) > 0);
    assert_eq!(e0118_lines(&src).len(), 0, "{:?}", e0118_lines(&src));
}

/// The corpus: every `.cm` file of the test programs, the examples and the broker. Files with a parse error are skipped.
fn corpus_files() -> Vec<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut out = Vec::new();
    for d in ["prototype/tests/programs", "prototype/tests/std", "prototype/tests/repros_035", "prototype/tests/arena_forms", "prototype/tests/testing/compile/rules", "examples", "examples/guide", "broker"] {
        if let Ok(rd) = std::fs::read_dir(root.join(d)) {
            let mut v: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
            v.sort();
            out.extend(v);
        }
    }
    out
}

#[test]
fn liveness_ticks_pass_two_matches_pass_one_on_the_corpus() {
    let files = corpus_files();
    let (mut compared, mut ticks, mut bad) = (0usize, 0usize, Vec::new());
    for f in &files {
        let Ok(loaded) = crate::loader::load_program(&f.to_string_lossy()) else { continue };
        let Some((a, b)) = tick_pair_prog(loaded.prog) else { continue };
        compared += 1;
        ticks += a.len();
        if a != b {
            bad.push(f.display().to_string());
        }
    }
    eprintln!("liveness ticks: {} files compared of {}, {} ticks", compared, files.len(), ticks);
    assert!(compared > 500, "only {} files compared", compared);
    assert!(bad.is_empty(), "tick order differs in: {:?}", bad);
}

// ----- Lane 132 (B-453): a private `main` has inferred effects, checked at the boundary like any private function -----

const DISK_F: &str = "fn f() { disk_write(1); }\n";

#[test]
fn private_main_effects_are_inferred_and_accepted() {
    // guide limit 11 (deleted): nothing calls `main`, so its inferred `Disk` meets no boundary.
    let src = format!("{}fn main() {{ f(); }}\n", DISK_F);
    let (_, notes) = front_end(&src).expect("a private main may use an effect it infers");
    assert!(notes.iter().any(|n| n.contains("inferred effects of private `main`: [\"Disk\"]")), "{:?}", notes);
}

#[test]
fn private_main_effects_are_checked_at_a_public_boundary() {
    let src = format!("{}fn main() {{ f(); }}\npub fn run() {{ main(); }}\n", DISK_F);
    let e = front_end(&src).expect_err("`run` is public and does not declare Disk");
    assert!(e.iter().any(|m| m.starts_with("error[E0301]:") && m.contains("function `run`") && m.contains("via call to `main`")), "{:?}", e);
    let ok = format!("{}fn main() {{ f(); }}\npub fn run() with Disk {{ main(); }}\n", DISK_F);
    assert!(front_end(&ok).is_ok());
}

#[test]
fn public_main_keeps_its_declared_effects_check() {
    let e = front_end(&format!("{}pub fn main() {{ f(); }}\n", DISK_F)).expect_err("pub main declares no Disk");
    assert!(e.iter().any(|m| m.starts_with("error[E0301]:") && m.contains("function `main`")), "{:?}", e);
    assert!(front_end(&format!("{}pub fn main() with Disk {{ f(); }}\n", DISK_F)).is_ok());
}

// ----- Lane 165 (B-461, V2): a change of the root in one arm of an `if` or `match` and a read of its borrow in a
// sibling arm, with no read after the join; everything else the text-order rule rejected stays rejected -----

fn e0118_count(body: &str) -> usize {
    e0118_lines(&format!("{}enum Op {{ A, B, C }}\npub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let k = bytes_len(b); {} }}\n", B, body)).len()
}

#[test]
fn e0118_a_change_in_one_arm_and_a_read_in_the_sibling_arm_are_accepted() {
    let ok = [
        "if k > 2 { bytes_clear(b); } else { print(f(s)); }",
        "if k > 2 { print(f(s)); } else { bytes_clear(b); } print(bytes_len(b));",
        "if k == 0 { bytes_clear(b); } else if k == 1 { print(f(s)); } else { bytes_set(b, 0, 1); }",
        "let o = if k > 2 { Op::A } else { Op::B }; match o { Op::A => { bytes_clear(b); } Op::B => { print(f(s)); } Op::C => { b = bytes_new(2); } }",
        "if k > 1 { if k > 2 { bytes_clear(b); } else { print(f(s)); } } else { print(f(s)); }",
        "let t = slice(s, 0, 2); if k > 2 { bytes_clear(b); } else { print(f(t)); }",
    ];
    for body in ok {
        assert_eq!(e0118_count(body), 0, "{}", body);
    }
}

#[test]
fn e0118_near_misses_of_the_sibling_arm_rule_stay_rejected() {
    let fail = [
        // read after the join
        "if k > 2 { bytes_clear(b); } else { print(f(s)); } print(f(s));",
        // read in the same arm after the change
        "if k > 2 { bytes_clear(b); print(f(s)); } else { print(f(s)); }",
        // an `if` without `else`: the read after it is reached from the arm
        "if k > 2 { bytes_clear(b); } print(f(s));",
        // a loop runs the sibling arm again after the change
        "var i = 0; while i < 2 { if i == 0 { bytes_clear(b); } else { print(f(s)); } i = i + 1; }",
        // match: read after the match
        "let o = if k > 2 { Op::A } else { Op::B }; match o { Op::A => { bytes_clear(b); } Op::B => { print(f(s)); } Op::C => {} } print(f(s));",
        // a later `if` is not a sibling of the first one
        "if k > 2 { bytes_clear(b); } else { print(0); } if k > 3 { print(f(s)); } else { print(1); }",
        // the root is moved in one arm and the borrow read after the join
        "if k > 2 { let c = b; print(bytes_len(c)); } else { print(f(s)); } print(f(s));",
    ];
    for body in fail {
        assert_eq!(e0118_count(body), 1, "{}", body);
    }
}

#[test]
fn e0118_a_read_inside_an_argument_arm_counts_at_the_end_of_the_call() {
    // The read of `s` in the call's first argument is live while the second argument's arm changes the root.
    let body = "fn g(a: Int, c: Int): Int { a + c }\n";
    let src = format!("{}{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let k = bytes_len(b); print(g(f(s), if k > 2 {{ bytes_clear(b); 0 }} else {{ 1 }})); }}\n", B, body);
    assert_eq!(e0118_lines(&src).len(), 1);
    // A read in one arm of an argument and a change in its sibling arm are never both run.
    let src = format!("{}{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let k = bytes_len(b); print(g(1, if k > 2 {{ bytes_clear(b); 0 }} else {{ f(s) }})); }}\n", B, body);
    assert_eq!(e0118_lines(&src).len(), 0);
}

#[test]
fn e0118_sibling_arm_rule_keeps_the_tick_traces_of_both_passes_equal() {
    let src = format!("{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let k = bytes_len(b); if k > 2 {{ bytes_clear(b); }} else {{ print(f(s)); }} if k > 3 {{ bytes_clear(b); }} print(f(s)); }}\n", B);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (one, two) = crate::types::tick_traces(&prog, &rep.inferred);
    assert_eq!(one, two);
}

#[test]
fn slice_of_a_field_path_names_the_path_and_says_to_bind_the_field_first() {
    let src = format!("{}unique type R {{ buf: Bytes }}\npub fn main() {{ let r = R {{ buf: bytes_new(4) }}; let s = slice(r.buf, 0, 2); print(f(s)); }}\n", B);
    let e = front_end(&src).expect_err("a slice of a field path is rejected");
    assert!(e.iter().any(|m| m.starts_with("error[E1401]: `slice` of the field path `r.buf`") && m.contains("bind the field first, as `let R { buf } = r;`")), "{:?}", e);
    assert!(!e.iter().any(|m| m.contains("type mismatch")), "{:?}", e);
    // Binding the field first is accepted.
    let ok = format!("{}unique type R {{ buf: Bytes }}\npub fn main() {{ let r = R {{ buf: bytes_new(4) }}; let R {{ buf }} = r; let s = slice(buf, 0, 2); print(f(s)); }}\n", B);
    assert!(front_end(&ok).is_ok());
}

#[test]
fn e0118_a_loop_inside_a_call_argument_reads_its_held_borrow_again_next_iteration() {
    // Lane 165 review (Opus): inside a call's arguments the loop's reads are held until the call ends; without the read at
    // the loop's end the sibling-arm rule accepted these, and the C build read a freed buffer.
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); var i = 0; print({{ while i < 2 {{ if i == 0 {{ b = bytes_new(1); }} else {{ print(f(s)); }} i = i + 1; }} 0 }}); print(bytes_len(b)); }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 1, "{}", src);
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); var i = 0; let n = bytes_len({{ while i < 2 {{ if i == 0 {{ b = bytes_new(1); }} else {{ print(f(s)); }} i = i + 1; }} b }}); print(n); }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 1, "{}", src);
    // A borrow made inside the loop body is made again after the change: still accepted.
    let src = format!(
        "{}pub fn main() {{ var b = bytes_new(4); var i = 0; print({{ while i < 2 {{ let s = slice(b, 0, 2); if i == 0 {{ b = bytes_new(3); }} else {{ print(f(s)); }} i = i + 1; }} 0 }}); }}\n",
        B
    );
    assert_eq!(e0118_lines(&src).len(), 0, "{}", src);
}

// ----- Lane 292 (B-813): E0119 covers every owned value a match can move (DECISIONS 117.292 A1) -----

/// A whole program (a file of `tests/repros_292`) is rejected with `code`.
fn file_rejects(src: &str, code: &str) {
    let e = front_end(src).expect_err("must be rejected");
    let want = format!("error[{}]:", code);
    assert!(e.iter().any(|m| m.starts_with(&want)), "wanted {} for\n{}\ngot {:?}", code, src, e);
}

/// A whole program is accepted.
fn file_accepts(src: &str) {
    if let Err(e) = front_end(src) {
        panic!("rejected:\n{}\n{:?}", src, e);
    }
}

/// One repro of `tests/repros_292`: `$bad` asserts E0119 on `<id>.cm`, `$ok` asserts acceptance of its twin `<id>_ok.cm`.
macro_rules! e0119_292_pair {
    ($bad:ident, $ok:ident, $id:literal) => {
        #[test]
        fn $bad() {
            file_rejects(include_str!(concat!("../tests/repros_292/", $id, ".cm")), "E0119");
        }

        #[test]
        fn $ok() {
            file_accepts(include_str!(concat!("../tests/repros_292/", $id, "_ok.cm")));
        }
    };
}

e0119_292_pair!(
    e0119_292_s3_a_unique_record_literal_with_bytes,
    e0119_292_s3_ok_the_suspending_operand_is_bound_first,
    "s3"
);
e0119_292_pair!(
    e0119_292_s6_a_call_result_held_across_a_suspension,
    e0119_292_s6_ok_the_suspending_operand_is_bound_first,
    "s6"
);
e0119_292_pair!(
    e0119_292_s7_a_record_without_bytes,
    e0119_292_s7_ok_the_suspending_operand_is_bound_first,
    "s7"
);
e0119_292_pair!(
    e0119_292_p1_nested_records,
    e0119_292_p1_ok_the_suspending_operand_is_bound_first,
    "p1"
);
e0119_292_pair!(
    e0119_292_p2_a_block_value,
    e0119_292_p2_ok_the_suspending_operand_is_bound_first,
    "p2"
);
e0119_292_pair!(
    e0119_292_p3_an_if_value,
    e0119_292_p3_ok_the_suspending_operand_is_bound_first,
    "p3"
);
e0119_292_pair!(
    e0119_292_p4_a_join,
    e0119_292_p4_ok_the_suspending_operand_is_bound_first,
    "p4"
);
e0119_292_pair!(
    e0119_292_p5_a_nested_suspension,
    e0119_292_p5_ok_the_suspending_operand_is_bound_first,
    "p5"
);
e0119_292_pair!(
    e0119_292_p6_a_suspending_user_function,
    e0119_292_p6_ok_the_suspending_operand_is_bound_first,
    "p6"
);
e0119_292_pair!(
    e0119_292_p7_a_moved_name,
    e0119_292_p7_ok_the_suspending_operand_is_bound_first,
    "p7"
);
e0119_292_pair!(
    e0119_292_p8_a_record_with_a_str,
    e0119_292_p8_ok_the_suspending_operand_is_bound_first,
    "p8"
);
e0119_292_pair!(
    e0119_292_p9_an_arena_value,
    e0119_292_p9_ok_the_suspending_operand_is_bound_first,
    "p9"
);
e0119_292_pair!(
    e0119_292_p10_inside_a_spawn,
    e0119_292_p10_ok_the_suspending_operand_is_bound_first,
    "p10"
);
e0119_292_pair!(
    e0119_292_p11_a_method_receiver,
    e0119_292_p11_ok_the_suspending_operand_is_bound_first,
    "p11"
);
e0119_292_pair!(
    e0119_292_r1_a_resource_literal,
    e0119_292_r1_ok_the_suspending_operand_is_bound_first,
    "r1"
);
e0119_292_pair!(
    e0119_292_f5_a_cancel_loop_with_a_record_temporary,
    e0119_292_f5_ok_the_record_is_bound_before_the_suspension,
    "f5"
);

// ----- Lane 442 (B-954, DECISIONS 117.442 D3): a Result with an owned part and a channel end is in E0119's set -----

e0119_292_pair!(
    e0119_442_p28_a_unique_record_error_next_to_a_receiver,
    e0119_442_p28_ok_the_result_is_bound_first,
    "p28"
);
e0119_292_pair!(
    e0119_442_p29_a_unique_enum_error_next_to_a_receiver,
    e0119_442_p29_ok_the_result_is_bound_first,
    "p29"
);

#[test]
fn e0119_442_a_result_or_option_whose_only_owned_parts_are_channel_ends_stays_out() {
    file_accepts(include_str!("../tests/repros_292/t_keep_result_int_receiver.cm"));
    file_accepts(include_str!("../tests/repros_292/t_keep_option_receiver.cm"));
    file_accepts(include_str!("../tests/repros_292/t_keep_result_sender.cm"));
}

#[test]
fn e0119_442_the_unique_error_next_to_a_channel_end_is_held_owned_in_every_form() {
    // The held-owned forms of lane 292 that lane 441 left out as channel ends (the files were `t_leave_*`).
    for src in [
        include_str!("../tests/repros_292/t_held_result_unique_error_channel.cm"),
        include_str!("../tests/repros_292/t_held_result_unique_error_receiver.cm"),
        include_str!("../tests/repros_292/t_held_result_unique_error_receiver_with_local.cm"),
        include_str!("../tests/repros_292/t_held_result_unique_error_sender.cm"),
        include_str!("../tests/repros_292/t_held_result_unique_error_sender_with_local.cm"),
    ] {
        file_rejects(src, "E0119");
    }
}

#[test]
fn e0119_b1540_unique_enum_error_with_cell_is_rejected_without_a_local() {
    // B-1540 (merged into B-1609): `Result[BigE, Cell[Int]]` with `unique enum BigE` next to `recv(rx)` is rejected by E0119
    // even when no local of type `BigE` exists (`mir_verify::owned_names` omits it, so the checker is the line here); binding
    // the suspending operand first is accepted.
    let head = "unique enum BigE { Big(Bytes), Small }\nimpl Error for BigE { code: \"E_BIG\", retryable: false, personal: false }\nfn make(): Result[BigE, Cell[Int]] { Err(BigE::Small) }\nfn eat(r: Result[BigE, Cell[Int]], k: Int): Int { k }\n";
    let bad = format!("{head}pub fn main() with Spawn, Suspend {{\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    print(eat(make(), recv(rx)));\n}}\n");
    file_rejects(&bad, "E0119");
    let ok = format!("{head}pub fn main() with Spawn, Suspend {{\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    let k = recv(rx);\n    print(eat(make(), k));\n}}\n");
    file_accepts(&ok);
}

// ----- Lane 441 (DECISIONS 117.441): the E0119 holes that lane 292 left open (B-857, B-860, B-861, B-862) -----

e0119_292_pair!(
    e0119_441_p12_a_field_read_of_a_temporary_before_a_suspending_operand,
    e0119_441_p12_ok_the_record_is_bound_first,
    "p12"
);
e0119_292_pair!(
    e0119_441_p13_an_index_of_a_temporary_vec_with_a_suspending_index,
    e0119_441_p13_ok_the_vec_is_bound_first,
    "p13"
);
e0119_292_pair!(
    e0119_441_p14_an_if_condition_reads_a_field_of_a_temporary_and_the_body_suspends,
    e0119_441_p14_ok_the_record_is_bound_first,
    "p14"
);
e0119_292_pair!(
    e0119_441_p15_a_while_condition_reads_a_field_of_a_temporary_and_the_body_suspends,
    e0119_441_p15_ok_the_record_is_bound_first,
    "p15"
);
e0119_292_pair!(
    e0119_441_p16_a_result_with_an_owned_part_next_to_a_cell,
    e0119_441_p16_ok_the_suspending_operand_is_bound_first,
    "p16"
);
e0119_292_pair!(
    e0119_441_p17_an_option_of_a_result_with_an_owned_part_next_to_a_cell,
    e0119_441_p17_ok_the_suspending_operand_is_bound_first,
    "p17"
);
e0119_292_pair!(
    e0119_441_p18_a_suspending_trait_method_on_a_struct_receiver,
    e0119_441_p18_ok_the_suspending_call_is_bound_first,
    "p18"
);
e0119_292_pair!(
    e0119_441_p19_a_suspending_trait_method_on_a_dyn_receiver,
    e0119_441_p19_ok_the_suspending_call_is_bound_first,
    "p19"
);
e0119_292_pair!(
    e0119_441_p20_a_resource_temporary_before_a_suspending_trait_method,
    e0119_441_p20_ok_the_suspending_call_is_bound_first,
    "p20"
);
/// B-862 stays open (DECISIONS 117.441, D1's reversal trigger): a temporary lent to a `borrow` parameter of a call that itself
/// suspends is accepted, as on the base, because std/httpnet.cm and the kafka broker tests pass such a temporary. The programs
/// p21 and p22 pin the acceptance; the day the row is closed they move back to `e0119_292_pair!`.
#[test]
fn e0119_441_p21_pin_a_bytes_temporary_lent_to_a_suspending_call_is_accepted_b862_open() {
    file_accepts(include_str!("../tests/repros_292/p21.cm"));
    file_accepts(include_str!("../tests/repros_292/p21_ok.cm"));
}

#[test]
fn e0119_441_p22_pin_a_record_temporary_lent_to_a_suspending_call_is_accepted_b862_open() {
    file_accepts(include_str!("../tests/repros_292/p22.cm"));
    file_accepts(include_str!("../tests/repros_292/p22_ok.cm"));
}

e0119_292_pair!(
    e0119_441_p24_pin_the_inline_err_form_was_already_rejected,
    e0119_441_p24_ok_the_suspending_operand_is_bound_first,
    "p24"
);

e0119_292_pair!(
    e0119_441_p27_a_named_result_with_an_owned_part_next_to_a_cell_moved_into_a_call,
    e0119_441_p27_ok_the_suspending_operand_is_bound_first,
    "p27"
);

/// B-858 one level deeper: accepted by the checker (and clean for the backstop, which `the_suspend_backstop_reports_only_what_e0119_reports`
/// compares). The channel-end forms with an error local that this test also accepted are E0119 since lane 442 (B-954, D3:
/// `e0119_442_the_unique_error_next_to_a_channel_end_is_held_owned_in_every_form`).
#[test]
fn e0119_441_p26_a_lent_field_of_a_field_of_a_bound_record_is_accepted() {
    file_accepts(include_str!("../tests/repros_292/p26.cm"));
}

/// B-858: a field of a unique temporary lent to a call whose later operand suspends stays E0119 (the MIR backstop reports it too).
#[test]
fn e0119_441_p25_a_lent_field_of_a_temporary_is_still_rejected() {
    file_rejects(include_str!("../tests/repros_292/p25.cm"), "E0119");
}

/// B-858: a field of a bound unique record lent to a call whose later operand suspends is accepted by the checker, and the
/// program is clean for the MIR suspend backstop.
#[test]
fn e0119_441_p23_a_lent_field_of_a_bound_record_is_accepted() {
    file_accepts(include_str!("../tests/repros_292/p23.cm"));
}

#[test]
fn e0119_292_the_message_names_the_kind() {
    let record = front_end(include_str!("../tests/repros_292/s3.cm")).expect_err("s3 must be rejected");
    assert!(
        record.iter().any(|m| m.contains(
            "an owned unique record (or resource) is held across a suspension in the same expression"
        ) && m.contains("help: bind the suspending operand with `let` first")),
        "{:?}",
        record
    );
    let src = format!(
        "{}pub fn main() with Spawn, Suspend {{\n    let c = channel(1, Block);\n    print(take(bytes_new(8), recv(c)));\n}}\n",
        H
    );
    let bytes = front_end(&src).expect_err("must be rejected");
    assert!(
        bytes.iter().any(|m| m.contains(
            "an owned Bytes (or a Result that holds one) is held across a suspension in the same expression, so a cancel could not free it"
        ) && m.contains("help: bind the buffer or the Result with `let` or `var` first")),
        "{:?}",
        bytes
    );
}
