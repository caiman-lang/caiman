//! Lane 194 (B-212, DECISIONS 117.194 M1 and M2) tests: the ownership check of the MIR verifier covers every owned local
//! kind (a unique record, `Bytes`, `Vec`, a resource, a receiver end; a join handle in its own test), seeded-bad functions are rejected, correct ones
//! that drop after a move on one path pass, and the MIR executor refuses a second `Drop` of a local (M1).

use crate::mir::*;

fn lower_src(src: &str) -> MirProgram {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    crate::mir_lower::lower(&prog, &rep.inferred).0
}

const PRELUDE: &str = "impl Error for AppError { code: \"E\", retryable: false, personal: false }\n\
resource type Link closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
unique type Boom { b: Bytes }\n\
unique enum Msg { Data(Bytes), Stop }\n";

/// One owned kind: the parameter type and a body that consumes nothing, so the parameter ends in its scope's `Drop`.
const KINDS: [(&str, &str); 6] = [
    ("unique record", "unique Boom"),
    ("Bytes", "unique Bytes"),
    ("Vec", "unique Vec[Int]"),
    ("resource", "unique Link"),
    ("receiver end", "unique Receiver[Int]"),
    ("unique enum", "unique Msg"),
];

fn probe(ty: &str) -> MirProgram {
    // A resource must be closed, so it is moved into `close`; the others just fall out of scope.
    let body = if ty.ends_with("Link") { "discard p.close();" } else { "" };
    lower_src(&format!("{}fn probe(p: {}) {{ {} }}\npub fn main() {{ }}", PRELUDE, ty, body))
}

fn temp(f: &mut MirFn) -> LocalId {
    f.locals.push(Local { name: String::new(), ty: None, class: Class::Unknown, user: false });
    f.locals.len() - 1
}

fn stmt(kind: StmtKind) -> Stmt {
    Stmt { kind, line: 1, ticks: 0 }
}

fn probe_fn(m: &mut MirProgram) -> &mut MirFn {
    m.fns.iter_mut().find(|f| f.name == "probe").expect("probe")
}

/// The three seeds: a use after a move, a move after a move, and a `Return` reached with the parameter set again.
fn seed(m: &mut MirProgram, which: usize) {
    let f = probe_fn(m);
    let (a, b) = (temp(f), temp(f));
    match which {
        0 => {
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(b, Rvalue::Use(Operand::Copy(0)))));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(a, Rvalue::Use(Operand::Move(0)))));
        }
        1 => {
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(b, Rvalue::Use(Operand::Move(0)))));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(a, Rvalue::Use(Operand::Move(0)))));
        }
        _ => {
            let ret = f.blocks.iter().position(|bl| matches!(bl.term, Terminator::Return(_))).expect("a return block");
            f.blocks[ret].stmts.push(stmt(StmtKind::Assign(0, Rvalue::Use(Operand::Const(Const::Unit)))));
        }
    }
}

#[test]
fn every_owned_kind_is_classed_owned_and_the_probe_verifies() {
    for (kind, ty) in KINDS {
        let m = probe(ty);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", kind);
        let f = m.fns.iter().find(|f| f.name == "probe").expect("probe");
        assert!(f.locals[0].class.owned(), "{}: parameter class {:?}", kind, f.locals[0].class);
    }
}

#[test]
fn seeded_bad_functions_are_rejected_for_every_owned_kind() {
    let wants = ["use of moved local", "use of moved local", "neither moved nor dropped"];
    let mut rejected = 0;
    for (kind, ty) in KINDS {
        for (which, want) in wants.iter().enumerate() {
            let mut m = probe(ty);
            seed(&mut m, which);
            let errs = crate::mir_verify::verify(&m);
            assert!(errs.iter().any(|e| e.contains(want) && e.contains("fn probe")), "{} seed {}: {:?}", kind, which, errs);
            rejected += 1;
        }
    }
    assert!(rejected >= 8, "{} seeded functions", rejected);
    assert_eq!(rejected, 18, "six kinds, three seeds each");
}

const SPAWNED: &str = "fn v(): Int with Suspend { yield(); 1 }\npub fn main() with Spawn, Suspend { let h = spawn v(); print(h.join()) }";

/// The handle `h` of `spawn v()` in `main`, and where its defining statement is.
fn handle_site(m: &MirProgram) -> (LocalId, usize, usize) {
    let main = m.fns.iter().find(|f| f.name == "main").expect("main");
    let h = main.locals.iter().position(|l| l.name == "h").expect("h");
    for (bi, b) in main.blocks.iter().enumerate() {
        if let Some(si) = b.stmts.iter().position(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Spawn { .. }) if *d == h)) {
            return (h, bi, si);
        }
    }
    panic!("the spawn of h");
}

#[test]
fn a_join_handle_is_owned_and_join_consumes_it() {
    let m = lower_src(SPAWNED);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let (h, _, _) = handle_site(&m);
    let main = m.fns.iter().find(|f| f.name == "main").expect("main");
    assert_eq!(main.locals[h].class, Class::Unique);
    let joins: Vec<&Operand> = main
        .blocks
        .iter()
        .filter_map(|b| match &b.term {
            Terminator::Suspend { kind: SuspendKind::Join, args, .. } => args.first(),
            _ => None,
        })
        .collect();
    assert_eq!(joins, vec![&Operand::Move(h)], "join moves the handle");
    // The same function with a join on one path only is accepted: the handle is dropped on the other path.
    let one_path = lower_src("fn v(): Int with Suspend { yield(); 1 }\npub fn main() with Spawn, Suspend { let h = spawn v(); let c = true; if c { print(h.join()) } }");
    assert_eq!(crate::mir_verify::verify(&one_path), Vec::<String>::new());
}

#[test]
fn seeded_bad_join_handle_functions_are_rejected() {
    let wants = ["use of moved local", "use of moved local", "neither moved nor dropped"];
    for (which, want) in wants.iter().enumerate() {
        let mut m = lower_src(SPAWNED);
        let (h, bi, si) = handle_site(&m);
        let f = m.fns.iter_mut().find(|f| f.name == "main").expect("main");
        let (a, b) = (temp(f), temp(f));
        match which {
            0 | 1 => {
                let second = if which == 0 { Operand::Copy(h) } else { Operand::Move(h) };
                f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Assign(b, Rvalue::Use(second))));
                f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Assign(a, Rvalue::Use(Operand::Move(h)))));
            }
            _ => {
                let ret = f.blocks.iter().position(|bl| matches!(bl.term, Terminator::Return(_))).expect("a return block");
                f.blocks[ret].stmts.push(stmt(StmtKind::Assign(h, Rvalue::Use(Operand::Const(Const::Unit)))));
            }
        }
        let errs = crate::mir_verify::verify(&m);
        assert!(errs.iter().any(|e| e.contains(want) && e.contains("fn main")), "seed {}: {:?}", which, errs);
    }
}

/// Lowering regressions found by the lane 194 review: the verifier accepts them and the engines agree.
fn agrees(src: &str) {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let (ast, mir) = (crate::interp::run(&prog), crate::interp::run_mir(&prog, &m, None, Vec::new()));
    assert_eq!((&ast.trace, &ast.error, ast.ops), (&mir.trace, &mir.error, mir.ops));
}

const APP: &str = "enum AppError { Bad, Worse }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }\n";

#[test]
fn an_owned_user_local_as_the_tail_of_a_with_block_is_dropped_when_the_close_fails() {
    agrees(&format!("{}fn c(): Result[AppError, Int] {{ let z = {{ with d = mk(3)? {{ let q = bytes_new(4); q }} }}; Ok(bytes_len(z)) }}\n\
        fn a(): Result[AppError, unique Bytes] {{ with d = mk(1)? {{ with e = mk(2)? {{ let r = bytes_new(d.fd + e.fd); return Ok(r); }} }} }}\n\
        pub fn main() {{ print(c()); match a() {{ Ok(q) => print(bytes_len(q)), Err(e) => print(e) }} }}", APP));
}

#[test]
fn a_branch_that_leaves_early_does_not_type_the_value_as_unit() {
    let src = "fn mk(n: Int): Option[unique Bytes] { if n > 0 { Some(bytes_new(n)) } else { None } }\n\
        fn f(n: Int): Int { let z = match mk(n) { None => { return 0; } Some(b) => b }; let y = if n > 5 { return 1; } else { bytes_new(2) }; bytes_len(z) + bytes_len(y) }\n\
        pub fn main() { print(f(3)); print(f(0)); print(f(7)) }";
    agrees(src);
    let m = lower_src(src);
    assert_eq!(class_of_local(&m, "f", "z"), Class::Unique);
    assert_eq!(class_of_local(&m, "f", "y"), Class::Unique);
}

#[test]
fn a_try_block_with_question_marks_is_not_given_a_partial_type() {
    let src = "unique type BigErr { b: Bytes }\nimpl Error for BigErr { code: \"E_BIG\", retryable: false, personal: false }\n\
        fn f(n: Int): Result[BigErr, Int] { if n > 0 { Err(BigErr { b: bytes_new(n) }) } else { Ok(0) } }\n\
        fn g(n: Int): Int { let r = try { let k = f(n)?; Ok(k + 1) }; match r { Ok(k) => k, Err(e) => { let BigErr { b } = e; bytes_len(b) } } }\n\
        pub fn main() { print(g(3)); print(g(0)) }";
    agrees(src);
    let m = lower_src(src);
    assert_eq!(class_of_local(&m, "g", "r"), Class::Unknown, "the Err slot may hold an owned value");
}

#[test]
fn a_drop_after_a_move_on_one_path_is_accepted() {
    let progs = [
        "fn take(b: unique Bytes) { discard bytes_len(b); }\nfn probe(c: Bool, p: unique Bytes) { if c { take(p); } }",
        "fn take(b: unique Boom) { discard bytes_len(b.b); }\nfn probe(c: Bool, p: unique Boom) { if c { take(p); } }",
        "fn take(v: unique Vec[Int]) { discard vec_len(v); }\nfn probe(c: Bool, p: unique Vec[Int]) { if c { take(p); } }",
        "fn probe(c: Bool, p: unique Link) { if c { discard p.close(); } else { discard p.close(); } }",
    ];
    for src in progs {
        let m = lower_src(&format!("{}{}\npub fn main() {{ }}", PRELUDE, src));
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", src);
        // The parameter is dropped after the move on the path that took it: the drop is the run-time flag (M1).
        let f = m.fns.iter().find(|f| f.name == "probe").expect("probe");
        assert!(f.blocks.iter().any(|b| b.stmts.iter().any(|s| s.kind == StmtKind::Drop(1))), "{}", src);
    }
}

#[test]
fn a_second_drop_is_an_internal_error_in_the_executor_and_one_drop_is_silent() {
    let src = "pub fn main() { let b = bytes_new(2); discard bytes_len(b); print(1) }";
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let ok = crate::interp::run_mir(&prog, &m, None, Vec::new());
    assert_eq!(ok.error, None);
    let mut twice = m.clone();
    let main = twice.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let b = main.locals.iter().position(|l| l.name == "b").expect("b");
    let (bb, at) = main
        .blocks
        .iter()
        .enumerate()
        .find_map(|(i, bl)| bl.stmts.iter().position(|s| s.kind == StmtKind::Drop(b)).map(|j| (i, j)))
        .expect("the drop of b");
    main.blocks[bb].stmts.insert(at, stmt(StmtKind::Drop(b)));
    // The verifier allows it (a drop after a drop is the flag), the executor does not.
    assert_eq!(crate::mir_verify::verify(&twice), Vec::<String>::new());
    let bad = crate::interp::run_mir(&prog, &twice, None, Vec::new());
    let e = bad.error.expect("the second drop fails");
    assert!(e.contains("internal:") && e.contains("dropped twice"), "{}", e);
}

#[test]
fn a_drop_of_a_local_assigned_again_is_not_a_second_drop() {
    // `x = y` in a loop drops the old value and assigns a new one: the loop's drops are not double drops.
    let src = "pub fn main() { var b = bytes_new(2); var i = 0; while i < 3 { b = bytes_new(i + 1); i = i + 1; } print(bytes_len(b)) }";
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let out = crate::interp::run_mir(&prog, &m, None, Vec::new());
    assert_eq!(out.error, None);
    assert_eq!(out.trace, crate::interp::run(&prog).trace);
}

fn class_of_local(m: &MirProgram, f: &str, name: &str) -> Class {
    let f = m.fns.iter().find(|x| x.name == f).expect("function");
    f.locals.iter().find(|l| l.name == name).unwrap_or_else(|| panic!("local {}", name)).class
}

#[test]
fn constructors_and_option_payloads_carry_the_class_of_what_they_hold() {
    let m = lower_src(
        "pub fn main() { let o = Some(bytes_new(1)); let n = Some(3); let r = Ok(bytes_new(2)); let v = vec_new(); \
         match o { Some(b) => print(bytes_len(b)), None => print(0) } print(match n { Some(x) => x, None => 0 }); discard vec_len(v); \
         match r { Ok(b) => print(bytes_len(b)), Err(e) => print(0) } }",
    );
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "main", "o"), Class::Unique);
    assert_eq!(class_of_local(&m, "main", "n"), Class::Counted);
    assert_eq!(class_of_local(&m, "main", "r"), Class::Unique);
    assert_eq!(class_of_local(&m, "main", "v"), Class::Unique);
    assert_eq!(class_of_local(&m, "main", "b"), Class::Unique, "the payload binder of an Option of Bytes");
}

#[test]
fn a_value_held_across_a_with_close_is_dropped_when_the_close_fails() {
    // The block value is owned; if closing the resource fails the value is abandoned, so the error path drops it.
    let src = "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\
               resource type Rs closes String { n: Int, on_unwind(self) { discard self.close(); } }\n\
               pub fn main() { var tn = bytes_new(8); let z = match try { with rs = Rs{n: 1} { Ok(tn) } } { Ok(b) => b, Err(e) => bytes_new(1) }; print(bytes_len(z)); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
}

#[test]
fn a_join_keeps_the_owned_form_and_a_never_branch_next_to_an_untyped_one_says_nothing() {
    // `unique Bytes` against `Bytes`: the value stays owned, so the close-error path drops it.
    agrees(&format!("{}fn e(c: Bool, x: Bytes): Result[AppError, Int] {{ let p = {{ with d = mk(1)? {{ let q = bytes_new(2); if c {{ x }} else {{ q }} }} }}; Ok(bytes_len(p)) }}\n\
        pub fn main() {{ print(e(true, bytes_new(1))); print(e(false, bytes_new(1))) }}", APP));
    let src = "fn g(c: Bool, d: Bool, x: Bytes): Int { let z = if c { return 0; } else { if d { x } else { bytes_new(2) } }; let y = z; bytes_len(y) }\n\
        pub fn main() { print(g(true, true, bytes_new(1))); print(g(false, true, bytes_new(3))) }";
    agrees(src);
    let m = lower_src(src);
    assert_eq!(class_of_local(&m, "g", "z"), Class::Unique);
    assert_eq!(class_of_local(&m, "g", "y"), Class::Unique);
    // A leaving branch next to a try block (untyped, its `Err` may hold an owned value) leaves the value untyped.
    let src = "unique type BigErr { b: Bytes }\nimpl Error for BigErr { code: \"E_BIG\", retryable: false, personal: false }\n\
        fn f(n: Int): Result[BigErr, Int] { if n > 0 { Err(BigErr { b: bytes_new(n) }) } else { Ok(0) } }\n\
        fn take(r: Result[BigErr, Int]): Int { match r { Ok(k) => k, Err(e) => { let BigErr { b } = e; bytes_len(b) } } }\n\
        fn g(n: Int): Int { let r = if n > 10 { return 0; } else { try { let k = f(n)?; Ok(k + 1) } }; take(r) }\n\
        pub fn main() { print(g(3)); print(g(0)); print(g(11)) }";
    agrees(src);
    let m = lower_src(src);
    assert_eq!(class_of_local(&m, "g", "r"), Class::Unknown);
}

// ---- Lane 352 (B-952, DECISIONS 117.352 D5): the three owned-value shapes the verifier accepted ----

fn owned_temp(f: &mut MirFn, name: &str, user: bool) -> LocalId {
    f.locals.push(Local { name: name.to_string(), ty: Some(std::rc::Rc::new(crate::parser::Type { name: "Bytes".to_string(), args: vec![], source: None, region: None })), class: Class::Unique, user });
    f.locals.len() - 1
}

/// `which`: 0 an owned local assigned over while set, 1 a unique field copied out of a live unique record, 2 a payload moved
/// out of an owned scrutinee and the scrutinee moved whole, 3 the same payload moved out twice.
fn seed_b952(m: &mut MirProgram, which: usize) {
    let f = probe_fn(m);
    match which {
        0 => f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(0, Rvalue::Use(Operand::Const(Const::Unit))))),
        1 => {
            let (a, c) = (owned_temp(f, "a", true), 0);
            // `a` is defined twice, so it is not a place read (a borrow) but an owner of the field.
            let _ = c;
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(a)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(a, Rvalue::Field(Operand::Copy(0), "b".to_string()))));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(a)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(a, Rvalue::Field(Operand::Copy(0), "b".to_string()))));
        }
        2 => {
            let (b, c) = (owned_temp(f, "", false), owned_temp(f, "", false));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(c)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(b)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(c, Rvalue::Use(Operand::Move(0)))));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(b, Rvalue::Payload { of: 0, idx: 0 })));
        }
        _ => {
            let (b, c) = (owned_temp(f, "", false), owned_temp(f, "", false));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(c)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Drop(b)));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(c, Rvalue::Payload { of: 0, idx: 0 })));
            f.blocks[0].stmts.insert(0, stmt(StmtKind::Assign(b, Rvalue::Payload { of: 0, idx: 0 })));
        }
    }
}

#[test]
fn the_three_b952_shapes_are_rejected_each_with_a_seeded_bad_function() {
    let wants = [
        "is assigned while it still holds a value",
        "is copied into owned local",
        "is moved whole after a payload was moved out of it",
        "is moved out twice",
    ];
    let mut missed = Vec::new();
    for (which, want) in wants.iter().enumerate() {
        let mut m = probe("unique Boom");
        seed_b952(&mut m, which);
        let errs = crate::mir_verify::verify(&m);
        println!("B-952 seed {}: {:?}", which, errs);
        if !errs.iter().any(|e| e.contains(want) && e.contains("fn probe")) {
            missed.push(which);
        }
    }
    assert!(missed.is_empty(), "seeds the verifier accepts: {:?}", missed);
}

#[test]
fn the_payload_binder_of_a_match_and_its_scrutinee_drop_stay_accepted() {
    // The lowering's own form (`_3 = payload _1.0 ... drop _3 ... drop _1`): the binder owns the payload, and the drop of the
    // scrutinee frees what the binder did not take. The verifier accepts it; the emitter clears the moved-out part (D5).
    let src = format!(
        "{}fn count(r: Result[AppError, unique Bytes]): Int {{ match r {{ Ok(b) => bytes_len(b), Err(e) => 0 }} }}\n\
         fn pair(o: Option[unique Bytes], p: Option[unique Bytes]): Int {{ match o {{ Some(a) => match p {{ Some(b) => bytes_len(a) + bytes_len(b), None => bytes_len(a) }}, None => 0 }} }}\n\
         pub fn main() {{ print(count(Ok(bytes_new(2)))); print(pair(Some(bytes_new(1)), Some(bytes_new(2)))) }}",
        APP
    );
    let m = lower_src(&src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let f = m.fns.iter().find(|f| f.name == "count").expect("count");
    let has_payload = f.blocks.iter().flat_map(|b| b.stmts.iter()).any(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Payload { .. }) if f.locals[*d].class.owned()));
    assert!(has_payload, "the binder is an owned payload read");
}

// ---- Lane 443 (B-833, DECISIONS 117.443 D2): a let-bound field read of a place is a borrow in the MIR ----

fn drops_of(m: &MirProgram, f: &str, name: &str) -> usize {
    let f = m.fns.iter().find(|x| x.name == f).expect("function");
    let l = f.locals.iter().position(|l| l.name == name).unwrap_or_else(|| panic!("local {}", name));
    f.blocks.iter().flat_map(|b| b.stmts.iter()).filter(|s| s.kind == StmtKind::Drop(l)).count()
}

const FIELD_LET: &str = "unique type R { buf: Bytes, k: Int }\n\
    pub fn main() { let r = R { buf: bytes_new(4), k: 1 }; let t = r.buf; print(bytes_len(t)); print(bytes_len(r.buf)); }";

#[test]
fn a_let_bound_field_read_of_a_place_is_a_borrow_with_no_drop() {
    let m = lower_src(FIELD_LET);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "main", "t"), Class::Borrow);
    assert_eq!(class_of_local(&m, "main", "r"), Class::Unique);
    assert_eq!(drops_of(&m, "main", "t"), 0, "the borrow has no drop");
    assert_eq!(drops_of(&m, "main", "r"), 1, "the owner is dropped once");
    agrees(FIELD_LET);
}

#[test]
fn a_let_bound_field_read_of_a_field_a_parameter_and_a_node_is_a_borrow() {
    let src = "unique type R { buf: Bytes, k: Int }\nunique type O { inner: R, n: Int }\nunique type N { buf: Bytes, next: Option[N] }\n\
        fn p(x: R, y: borrow R): Int { let a = x.buf; let b = y.buf; bytes_len(a) + bytes_len(b) }\n\
        pub fn main() { let o = O { inner: R { buf: bytes_new(2), k: 1 }, n: 2 }; let t = o.inner.buf; let u = o.inner; \
        let nd = N { buf: bytes_new(3), next: None }; let w = nd.buf; \
        print(bytes_len(t) + bytes_len(u.buf) + bytes_len(w)); print(p(R { buf: bytes_new(5), k: 0 }, u)); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    for (f, n) in [("p", "a"), ("p", "b"), ("main", "t"), ("main", "w")] {
        assert_eq!(class_of_local(&m, f, n), Class::Borrow, "{}.{}", f, n);
        assert_eq!(drops_of(&m, f, n), 0, "{}.{}", f, n);
    }
    // `u = o.inner` is a unique record read through a place: a borrow too.
    assert_eq!(class_of_local(&m, "main", "u"), Class::Borrow);
    agrees(src);
}

#[test]
fn a_let_bound_field_of_a_call_result_stays_owned_and_a_plain_field_stays_plain() {
    let src = "unique type R { buf: Bytes, k: Int }\nfn mk(): R { R { buf: bytes_new(4), k: 7 } }\n\
        pub fn main() { let t = mk().buf; let r = mk(); let k = r.k; print(bytes_len(t) + k); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "main", "t"), Class::Unique, "a field of a call result has no other owner");
    assert_eq!(drops_of(&m, "main", "t"), 1);
    assert_eq!(class_of_local(&m, "main", "k"), Class::Plain);
    agrees(src);
}

#[test]
fn two_drops_of_one_local_are_still_refused_with_a_borrow_binding_present() {
    // The verifier is not weakened and the executor still refuses a second drop of one local.
    let prog = crate::parser::parse(FIELD_LET).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let mut twice = m.clone();
    let main = twice.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let r = main.locals.iter().position(|l| l.name == "r").expect("r");
    let (bb, at) = main
        .blocks
        .iter()
        .enumerate()
        .find_map(|(i, bl)| bl.stmts.iter().position(|s| s.kind == StmtKind::Drop(r)).map(|j| (i, j)))
        .expect("the drop of r");
    main.blocks[bb].stmts.insert(at, stmt(StmtKind::Drop(r)));
    let bad = crate::interp::run_mir(&prog, &twice, None, Vec::new());
    let e = bad.error.expect("the second drop fails");
    assert!(e.contains("dropped twice"), "{}", e);
    // A use of the owner after its drop is still a verifier error, with the borrow binding in the function.
    let mut after = m.clone();
    let main = after.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let extra = temp(main);
    let (bb, at) = main
        .blocks
        .iter()
        .enumerate()
        .find_map(|(i, bl)| bl.stmts.iter().position(|s| s.kind == StmtKind::Drop(r)).map(|j| (i, j)))
        .expect("the drop of r");
    main.blocks[bb].stmts.insert(at + 1, stmt(StmtKind::Assign(extra, Rvalue::Use(Operand::Move(r)))));
    let errs = crate::mir_verify::verify(&after);
    assert!(errs.iter().any(|e| e.contains("fn main")), "{:?}", errs);
}

#[test]
fn a_let_bound_result_field_of_a_node_keeps_the_owned_type_of_the_take_out() {
    // The checker reads `let t = c.more;` as a take-out of a node (117.293 A1), not as a borrow: the local stays owned.
    let src = "unique type Chunk { buf: Bytes, more: Result[ConvertError, Bytes], next: Option[Chunk] }\n\
        fn take(r: Result[ConvertError, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(e) => 0 } }\n\
        pub fn main() { let c = Chunk { buf: bytes_new(5), more: Ok(bytes_new(3)), next: None }; let t = c.more; print(take(t)); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "main", "t"), Class::Unique);
    agrees(src);
}

const UMSG: &str = "unique enum Msg { Data(Bytes), Stop }\n";

#[test]
fn an_unannotated_unique_enum_value_is_unique_and_a_plain_enum_is_counted() {
    let m = lower_src(&format!(
        "{}enum PMsg {{ Num(Int), Quit }}\nfn mk(): Msg {{ Msg::Data(bytes_new(1)) }}\nfn take(m: unique Msg): Int {{ match m {{ Data(b) => bytes_len(b), Stop => 0 }} }}\n\
         pub fn main() {{ let m = Msg::Data(bytes_new(2)); let p = PMsg::Num(3); let q = mk(); \
         let w = Msg::Data(bytes_new(4)); let o = Some(w); let x = Msg::Data(bytes_new(5)); let r = Ok(x); \
         match m {{ Data(b) => print(bytes_len(b)), Stop => print(0) }} match p {{ Num(n) => print(n), Quit => print(0) }} \
         match q {{ Data(b) => print(bytes_len(b)), Stop => print(0) }} \
         match o {{ Some(y) => print(take(y)), None => print(0) }} \
         match r {{ Ok(z) => print(take(z)), Err(e) => print(0) }} }}",
        UMSG
    ));
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "main", "m"), Class::Unique, "a built unique enum");
    assert_eq!(class_of_local(&m, "main", "p"), Class::Counted, "a plain enum is unchanged");
    assert_eq!(class_of_local(&m, "main", "q"), Class::Unique, "the result of a call that returns one");
    assert_eq!(class_of_local(&m, "main", "o"), Class::Unique, "an Option that holds one");
    assert_eq!(class_of_local(&m, "main", "r"), Class::Unique, "a Result that holds one");
}

#[test]
fn seeded_bad_unannotated_unique_enum_locals_are_rejected() {
    // B-1615 (lane 429a probe): `KINDS` uses an annotated `unique Msg` parameter, which passed even when
    // `mir_hir::class_of_type` classed unannotated `Msg` as `Counted`. Seeding the three ownership defects across
    // unannotated `unique enum` locals (unannotated parameter, built variant local, call-result local; 3 x 3 = 9)
    // fails 0/9 if `Msg` is not `Class::Unique` and passes 9/9 here.
    let shapes: [(&str, &str, &str); 3] = [
        ("unannotated param", "probe", "fn probe(m: Msg) { }\npub fn main() { }"),
        ("built local", "main", "pub fn main() { let m = Msg::Data(bytes_new(2)); }"),
        ("call result local", "main", "fn mk(): Msg { Msg::Data(bytes_new(1)) }\npub fn main() { let m = mk(); }"),
    ];
    let wants = ["use of moved local", "use of moved local", "neither moved nor dropped"];
    let mut rejected = 0;
    for (label, fn_name, body) in shapes {
        let base_src = format!("{}{}", UMSG, body);
        assert_eq!(crate::mir_verify::verify(&lower_src(&base_src)), Vec::<String>::new(), "clean {}", label);
        for (which, want) in wants.iter().enumerate() {
            let mut m = lower_src(&base_src);
            let f = m.fns.iter_mut().find(|f| f.name == fn_name).expect(fn_name);
            let local_m = f.locals.iter().position(|l| l.name == "m").expect("local m");
            assert_eq!(f.locals[local_m].class, Class::Unique, "{} local m must be Unique", label);
            let (a, b) = (temp(f), temp(f));
            match which {
                0 | 1 => {
                    let second = if which == 0 { Operand::Copy(local_m) } else { Operand::Move(local_m) };
                    let (bi, insert_at) = f
                        .blocks
                        .iter()
                        .enumerate()
                        .find_map(|(bi, bl)| {
                            bl.stmts
                                .iter()
                                .position(|s| matches!(&s.kind, StmtKind::Assign(d, _) if *d == local_m))
                                .map(|si| (bi, si + 1))
                        })
                        .or_else(|| {
                            f.blocks.iter().find_map(|bl| match bl.term {
                                Terminator::Call { dest, target, .. } if dest == local_m => Some((target, 0)),
                                _ => None,
                            })
                        })
                        .unwrap_or((0, 0));
                    f.blocks[bi].stmts.insert(insert_at, stmt(StmtKind::Assign(b, Rvalue::Use(second))));
                    f.blocks[bi].stmts.insert(insert_at, stmt(StmtKind::Assign(a, Rvalue::Use(Operand::Move(local_m)))));
                }
                _ => {
                    let ret = f.blocks.iter().position(|bl| matches!(bl.term, Terminator::Return(_))).expect("return block");
                    f.blocks[ret].stmts.push(stmt(StmtKind::Assign(local_m, Rvalue::Use(Operand::Const(Const::Unit)))));
                }
            }
            let errs = crate::mir_verify::verify(&m);
            assert!(
                errs.iter().any(|e| e.contains(want) && e.contains(&format!("fn {}", fn_name))),
                "{} seed {}: {:?}",
                label,
                which,
                errs
            );
            rejected += 1;
        }
    }
    assert_eq!(rejected, 9, "3 unannotated unique-enum shapes, 3 seeds each");
}

#[test]
fn unique_enum_values_agree_on_the_ast_interpreter_and_the_mir_executor() {
    let take = "fn take(m: unique Msg): Int { match m { Data(b) => bytes_len(b), Stop => 0 } }\n";
    // built and matched with a payload binder
    agrees(&format!("{}pub fn main() {{ let m = Msg::Data(bytes_new(2)); match m {{ Data(b) => print(bytes_len(b)), Stop => print(0) }} }}", UMSG));
    // built and passed to a function that takes `unique Msg`
    agrees(&format!("{}{}pub fn main() {{ let m = Msg::Data(bytes_new(3)); print(take(m)); }}", UMSG, take));
    // built and moved in one `if` branch, left to drop in the other
    agrees(&format!(
        "{}{}pub fn main() {{ let m = Msg::Data(bytes_new(4)); let n = bytes_len(bytes_new(1)); if n > 5 {{ print(take(m)); }} else {{ print(0); }} }}",
        UMSG, take
    ));
    agrees(&format!(
        "{}{}pub fn main() {{ let m = Msg::Data(bytes_new(4)); let n = bytes_len(bytes_new(1)); if n < 5 {{ print(take(m)); }} else {{ print(0); }} }}",
        UMSG, take
    ));
    // built and never consumed: dropped at the end of its scope
    agrees(&format!("{}pub fn main() {{ let m = Msg::Data(bytes_new(5)); print(1); }}", UMSG));
}

// ---- Lane 490 (lane 471 FINDING 3, ruling 118.20; DECISIONS 117.490): a copy of a `let` bound to a field of a call result ----

/// The common head of lane 471's programs (c471_01): the copies are read through `borrow Bytes` parameters.
const CF_HEAD: &str = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }\n\
unique type R { buf: Bytes }\n\
unique type N { buf: Bytes, next: Option[N] }\n\
fn mkn(i: Int): N { N { buf: bytes_new(4 + i), next: None } }\n\
fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n";

/// The text of function `f` in the MIR dump.
fn fn_text(dump: &str, f: &str) -> String {
    let head = format!("fn {}(", f);
    let start = dump.find(&head).unwrap_or_else(|| panic!("no fn {} in\n{}", f, dump));
    let rest = &dump[start..];
    rest[..rest[1..].find("\nfn ").map_or(rest.len(), |e| e + 1)].to_string()
}

/// How many times `pat` (`drop _3`, `move _3`) occurs in `text` as a whole operand (`_3` is not a prefix of `_31`).
fn count_operand(text: &str, pat: &str) -> usize {
    text.match_indices(pat).filter(|(i, _)| !text[i + pat.len()..].starts_with(|c: char| c.is_ascii_digit())).count()
}

/// Lowers `CF_HEAD + src` and checks lane 490's D1 in `f`: the verifier accepts the program (the dump is printed when it does not),
/// every user local named in `owners` (each binding of the name, shadowing included) is never moved and has a `drop`, exactly one in
/// a function with one exit (`one_exit`); every local named in `copies` is a `borrow` local with no drop; and the interpreter and the
/// MIR executor print the same lines and `out` (the executor refuses a second `Drop`, M1, so a double drop is a difference).
fn callfield_copies(src: &str, f: &str, owners: &[&str], copies: &[&str], one_exit: bool, out: &[&str]) {
    let full = format!("{}{}", CF_HEAD, src);
    let prog = crate::parser::parse(&full).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let dump = crate::mir_dump::dump(&m);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "MIR:\n{}", fn_text(&dump, f));
    let text = fn_text(&dump, f);
    let fun = m.fns.iter().find(|x| x.name == f).expect("fn");
    let ids = |n: &str| fun.locals.iter().enumerate().filter(|(_, l)| l.user && l.name == n).map(|(i, _)| i).collect::<Vec<_>>();
    for o in owners {
        assert!(!ids(o).is_empty(), "no local {}", o);
        for id in ids(o) {
            assert!(fun.locals[id].class.owned(), "owner {} (_{}) keeps its owned class:\n{}", o, id, text);
            assert_eq!(count_operand(&text, &format!("move _{}", id)), 0, "owner {} (_{}) is never moved:\n{}", o, id, text);
            let drops = count_operand(&text, &format!("drop _{}", id));
            assert!(if one_exit { drops == 1 } else { drops >= 1 }, "owner {} (_{}) drops {}:\n{}", o, id, drops, text);
        }
    }
    for c in copies {
        assert!(!ids(c).is_empty(), "no local {}", c);
        for id in ids(c) {
            assert_eq!(fun.locals[id].class, Class::Borrow, "copy {} (_{}) is a borrow:\n{}", c, id, text);
            assert_eq!(count_operand(&text, &format!("drop _{}", id)), 0, "copy {} (_{}) has no drop:\n{}", c, id, text);
        }
    }
    let (ast, mir) = (crate::interp::run(&prog), crate::interp::run_mir(&prog, &m, None, Vec::new()));
    assert_eq!((&ast.trace, &ast.error, ast.ops), (&mir.trace, &mir.error, mir.ops));
    let printed: Vec<&str> = ast.trace.iter().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p)).collect();
    assert_eq!(printed, out, "{:?}", ast.trace);
}

#[test]
fn callfield_copy_of_a_node_field_binding() {
    callfield_copies("pub fn main() { let t = mkn(1).buf; let b = t; print(ln(b), ln(t)); }", "main", &["t"], &["b"], true, &["5 5"]);
}

#[test]
fn callfield_copy_of_a_plain_record_field_binding() {
    callfield_copies("pub fn main() { let t = mkr(1).buf; let b = t; print(ln(b), ln(t)); }", "main", &["t"], &["b"], true, &["5 5"]);
}

#[test]
fn callfield_copy_chain_of_copies() {
    callfield_copies("pub fn main() { let t = mkn(2).buf; let b = t; let c = b; print(ln(c), ln(b), peek(t)); }", "main", &["t"], &["b", "c"], true, &["6 6 6"]);
}

#[test]
fn callfield_copy_in_a_loop_with_break_and_continue() {
    callfield_copies(
        "pub fn main() { var i = 0; var s = 0; while i < 8 { let t = mkn(i).buf; i = i + 1; if i == 2 { continue; } let b = t; \
         s = s + ln(b) + ln(t); if i == 6 { break; } } print(i, s); }",
        "main", &["t"], &["b"], false, &["6 68"],
    );
}

#[test]
fn callfield_copy_inside_an_inner_block_and_a_match_arm() {
    callfield_copies(
        "pub fn main() { let t = mkn(3).buf; let k = Some(1); { let b = t; print(ln(b)); } \
         match k { None => print(0), Some(j) => { let c = t; print(ln(c), peek(t) + j) } } print(ln(t)); }",
        "main", &["t"], &["b", "c"], false, &["7", "7 8", "7"],
    );
}

#[test]
fn callfield_copy_passed_to_a_borrow_function_before_and_after() {
    callfield_copies("pub fn main() { let t = mkn(1).buf; print(peek(t)); let b = t; print(peek(b), ln(t)); print(peek(t), ln(b)); }", "main", &["t"], &["b"], true, &["5", "5 5", "5 5"]);
}

#[test]
fn callfield_copy_with_an_early_return_in_another_function() {
    callfield_copies(
        "fn early(k: Int): Int { let t = mkn(k).buf; let b = t; if k > 2 { return ln(b); } ln(t) + ln(b) }\n\
         pub fn main() { print(early(1), early(4)); }",
        "early", &["t"], &["b"], false, &["10 8"],
    );
}

#[test]
fn callfield_copy_after_a_shadowing_let() {
    callfield_copies(
        "pub fn main() { let t = mkn(1).buf; let b = t; print(ln(t)); let t = mkn(3).buf; let c = t; print(ln(b), ln(c), ln(t)); }",
        "main", &["t"], &["b", "c"], true, &["5", "5 7 7"],
    );
}

#[test]
fn callfield_copy_of_a_block_form_binding() {
    callfield_copies("pub fn main() { let w = { mkn(1).buf }; let v = w; print(ln(v), ln(w)); }", "main", &["w"], &["v"], true, &["5 5"]);
}

/// Pin (passes on the base, D3): an owned local that is not a call-result field binding keeps its move: `b` takes `a`, the dump reads
/// `move _a` and the executor drops the buffer once (a copy here would be a second `Drop`, which the executor refuses).
#[test]
fn callfield_copy_pin_an_owned_local_is_still_moved() {
    let src = format!("{}pub fn main() {{ let a = bytes_new(4); let b = a; print(ln(b)); }}", CF_HEAD);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let text = fn_text(&crate::mir_dump::dump(&m), "main");
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", text);
    assert_eq!(class_of_local(&m, "main", "a"), Class::Unique);
    assert_eq!(class_of_local(&m, "main", "b"), Class::Unique);
    let f = m.fns.iter().find(|x| x.name == "main").expect("main");
    let a = f.locals.iter().position(|l| l.user && l.name == "a").expect("a");
    assert_eq!(count_operand(&text, &format!("move _{}", a)), 1, "{}", text);
    agrees(&src);
    // The seeded twin: the same function with `a` read after the move is refused by the verifier (the checker refuses its source).
    let mut m2 = m.clone();
    let f2 = m2.fns.iter_mut().find(|x| x.name == "main").expect("main");
    let t = temp(f2);
    let last = f2.blocks.iter().position(|bl| matches!(bl.term, Terminator::Return(_))).expect("a return block");
    f2.blocks[last].stmts.insert(0, stmt(StmtKind::Assign(t, Rvalue::Use(Operand::Copy(a)))));
    assert!(crate::mir_verify::verify(&m2).iter().any(|e| e.contains("use of moved local")), "{}", text);
}

/// Pin (passes on the base, D3): an owned node moved into a function that takes it is still a `move`.
#[test]
fn callfield_copy_pin_an_owned_node_moved_into_a_function() {
    let src = format!("{}fn take(n: N): Int {{ ln(n.buf) }}\npub fn main() {{ let n = mkn(2); print(take(n)); }}", CF_HEAD);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let text = fn_text(&crate::mir_dump::dump(&m), "main");
    let f = m.fns.iter().find(|x| x.name == "main").expect("main");
    let n = f.locals.iter().position(|l| l.user && l.name == "n").expect("n");
    assert_eq!(count_operand(&text, &format!("move _{}", n)), 1, "{}", text);
    agrees(&src);
}

/// Pin (passes on the base, lane 443): a `let` of a field of a place is a `borrow` local and its copy is one too.
#[test]
fn callfield_copy_pin_a_place_field_let_copied() {
    let src = format!("{}pub fn main() {{ let nd = N {{ buf: bytes_new(4), next: None }}; let t = nd.buf; let b = t; print(ln(b), ln(t)); }}", CF_HEAD);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    assert_eq!(class_of_local(&m, "main", "t"), Class::Borrow);
    assert_eq!(class_of_local(&m, "main", "b"), Class::Borrow);
    agrees(&src);
}

/// B-2165 (updating lane 490's mixed-tail pin): a binding whose tails are each a field of a call result OR a field of a place
/// (mixed owned/lent field arms, e.g. `c884_12` / `c884_14`) now keeps `w` owned and lends `let v = w` as a copy; a mixed `if`
/// with a non-field owned buffer (`bytes_new`) still moves `w` and is refused, and a mixed `if` of a call-result field binding
/// and a call-result field still moves `t` into `u`.
#[test]
fn callfield_copy_pin_a_mixed_tail_keeps_todays_answer() {
    let src = format!("{}pub fn main() {{ let r = mkr(2); let c = 1; let w = if c > 0 {{ mkn(1).buf }} else {{ r.buf }}; let v = w; print(ln(v), ln(w)) }}", CF_HEAD);
    agrees(&src);
    let src = format!("{}pub fn main() {{ let r = mkr(2); let c = 1; let w = if c > 0 {{ mkn(1).buf }} else {{ bytes_new(4) }}; let v = w; print(ln(v), ln(w)) }}", CF_HEAD);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(w)")), "{:?}", errs);
    let src = format!("{}pub fn main() {{ let t = mkn(3).buf; let c = 1; let u = if c > 0 {{ t }} else {{ mkn(1).buf }}; print(ln(u)) }}", CF_HEAD);
    let prog = crate::parser::parse(&src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let text = fn_text(&crate::mir_dump::dump(&m), "main");
    let f = m.fns.iter().find(|x| x.name == "main").expect("main");
    let t = f.locals.iter().position(|l| l.user && l.name == "t").expect("t");
    assert_eq!(count_operand(&text, &format!("move _{}", t)), 1, "{}", text);
    agrees(&src);
}

/// Lane 490 (validator 490s BLOCKING 1): a copy whose source is not read again keeps today's move, so a copy that leaves the block that
/// binds its source (a block tail, an `if` or `match` arm, a loop body, a call argument) carries the owner out: these pass on the base and
/// failed on the first fix (`root _N (t) is dropped while the view _M of it is live`).
#[test]
fn callfield_copy_leaving_the_owners_block_carries_the_owner() {
    for (src, out) in [
        ("pub fn main() { let r = { let t = mkn(1).buf; let c = t; c }; print(ln(r)); }", vec!["5"]),
        ("pub fn main() { let k = 1; let r = if k > 0 { let t = mkn(1).buf; let c = t; c } else { mkn(2).buf }; print(ln(r)); }", vec!["5"]),
        ("pub fn main() { let k = Some(1); let r = match k { Some(j) => { let t = mkn(j).buf; let c = t; c }, None => mkn(2).buf }; print(ln(r)); }", vec!["5"]),
        ("pub fn main() { var i = 0; var s = 0; while i < 3 { let r = { let t = mkn(i).buf; let c = t; let d = c; d }; s = s + ln(r); i = i + 1; } print(s); }", vec!["15"]),
        ("pub fn main() { print(ln({ let t = mkn(1).buf; let c = t; c })); }", vec!["5"]),
        ("pub fn main() { let x = { let t = mkn(1).buf; let r = { let c = t; c }; r }; print(ln(x)); }", vec!["5"]),
        // Opus validator 490o BLOCKING 2: a `match` arm whose binder is named `t` reads its binder, not the outer `t`.
        ("pub fn main() { let k = Some(1); let r = { let t = mkn(1).buf; let c = t; let z = match k { Some(t) => t, None => 0 }; print(z); c }; print(ln(r)); }", vec!["1", "5"]),
    ] {
        let full = format!("{}{}", CF_HEAD, src);
        let prog = crate::parser::parse(&full).expect("parses");
        let rep = crate::checker::check(&prog);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}\n{}", src, fn_text(&crate::mir_dump::dump(&m), "main"));
        let (ast, mir) = (crate::interp::run(&prog), crate::interp::run_mir(&prog, &m, None, Vec::new()));
        assert_eq!((&ast.trace, &ast.error, ast.ops), (&mir.trace, &mir.error, mir.ops), "{}", src);
        let printed: Vec<&str> = ast.trace.iter().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p)).collect();
        assert_eq!(printed, out, "{}", src);
    }
}

/// Lane 490 (validator 490s NOTE 1): a copy through the arms of an `if` or `match` or a block tail (`let v = if k > 0 { t } else { t };`)
/// is lent like `let b = t;`; the base and the first fix refused it (`use of moved local`).
#[test]
fn callfield_copy_through_if_match_and_block_tails() {
    callfield_copies("pub fn main() { let t = mkn(1).buf; let k = 1; let v = if k > 0 { t } else { t }; print(ln(v), ln(t)); }", "main", &["t"], &["v"], true, &["5 5"]);
    callfield_copies(
        "pub fn main() { let t = mkn(2).buf; let k = Some(1); let v = match k { Some(j) => t, None => t }; let w = { t }; print(ln(v), ln(w), ln(t)); }",
        "main", &["t"], &["v", "w"], false, &["6 6 6"],
    );
    callfield_copies("pub fn main() { let t = mkn(1).buf; let k = 1; let v = if k > 0 { t } else { exit(7) }; print(ln(v), peek(t)); }", "main", &["t"], &["v"], false, &["5 5"]);
}

/// Lane 490 (validator 490s; fails on the base and on the first fix): a copy whose source is not read again is today's move, and the new binding owns the field and may itself be
/// copied: `let b = t; let d = b; print(ln(d), ln(b));`.
#[test]
fn callfield_copy_a_last_copy_moves_and_the_new_owner_copies() {
    callfield_copies("pub fn main() { let t = mkn(1).buf; let b = t; let d = b; print(ln(d), ln(b)); }", "main", &["b"], &["d"], true, &["5 5"]);
}

/// Lane 490 (Opus validator 490o BLOCKING 1): a tail name bound inside the `let` value (a block's `let`, a `match` binder) is not the outer
/// call-result field binding of the same name, so the binding owns what the tail moves (an owned local with its drop), not a `borrow`
/// that never drops it (a leak the verifier and the executor do not see). The first fix round typed `b` a borrow here.
#[test]
fn callfield_copy_a_name_bound_inside_the_value_is_not_the_outer_binding() {
    let um = "unique enum Msg { Data(Bytes), Stop }\nfn mkmsg(i: Int): Msg { if i > 100 { Msg::Stop } else { Msg::Data(bytes_new(i)) } }\n";
    for (src, f, out) in [
        ("pub fn main() { let t = mkr(1).buf; let b = { let t = bytes_new(3); t }; print(ln(b), ln(t)); }".to_string(), "main", vec!["3 5"]),
        (format!("{}fn f(i: Int): Int {{ let t = mkr(1).buf; let b = match mkmsg(i) {{ Msg::Data(t) => t, Msg::Stop => {{ return 0; }} }}; ln(b) * 10 + ln(t) }}\npub fn main() {{ print(f(3), f(200)); }}", um), "f", vec!["35 0"]),
    ] {
        let full = format!("{}{}", CF_HEAD, src);
        let prog = crate::parser::parse(&full).expect("parses");
        let rep = crate::checker::check(&prog);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        let text = fn_text(&crate::mir_dump::dump(&m), f);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", text);
        let fun = m.fns.iter().find(|x| x.name == f).expect("fn");
        let b = fun.locals.iter().position(|l| l.user && l.name == "b").expect("b");
        assert!(fun.locals[b].class.owned(), "b owns the moved value: {:?}\n{}", fun.locals[b].class, text);
        assert!(count_operand(&text, &format!("drop _{}", b)) >= 1, "b is dropped:\n{}", text);
        let (ast, mir) = (crate::interp::run(&prog), crate::interp::run_mir(&prog, &m, None, Vec::new()));
        assert_eq!((&ast.trace, &ast.error, ast.ops), (&mir.trace, &mir.error, mir.ops));
        let printed: Vec<&str> = ast.trace.iter().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p)).collect();
        assert_eq!(printed, out);
    }
}

// ---- Lane 502 (486v FINDING 1; DECISIONS 117.502): a copy of a `let` bound to an arena or `with` block tail, to a field of a block,
// `if` or `match` over a call result, or to a block whose tail names an inner call-result field binding ----

/// The declarations lane 486's programs add to `CF_HEAD`: a node holding an `inner` record, and the resource of the `with` forms.
const AF_HEAD: &str = "unique type NI { inner: R, next: Option[NI] }\n\
fn mkni(i: Int): NI { NI { inner: R { buf: bytes_new(4 + i) }, next: None } }\n\
enum AppError { Bad, Worse }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }\n";

/// `callfield_copies` over `AF_HEAD + src`.
fn af_copies(src: &str, f: &str, owners: &[&str], copies: &[&str], one_exit: bool, out: &[&str]) {
    callfield_copies(&format!("{}{}", AF_HEAD, src), f, owners, copies, one_exit, out);
}

/// Lowers `CF_HEAD + AF_HEAD + src` (the checker accepts it) and returns the program, its MIR and the text of `f`.
fn af_lower(src: &str, f: &str) -> (crate::parser::Program, MirProgram, String) {
    let full = format!("{}{}{}", CF_HEAD, AF_HEAD, src);
    let prog = crate::parser::parse(&full).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let text = fn_text(&crate::mir_dump::dump(&m), f);
    (prog, m, text)
}

/// D3 pin helper: in `f`, the verifier accepts the program, every binding named `name` is owned and moved exactly once (`move _N`), the
/// binding named `to` is owned, and the engines agree.
fn af_moved_once(src: &str, f: &str, name: &str, to: &str) {
    let (_, m, text) = af_lower(src, f);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", text);
    let fun = m.fns.iter().find(|x| x.name == f).expect("fn");
    let ids = |n: &str| fun.locals.iter().enumerate().filter(|(_, l)| l.user && l.name == n).map(|(i, _)| i).collect::<Vec<_>>();
    assert!(!ids(name).is_empty() && !ids(to).is_empty(), "{}", text);
    for id in ids(name) {
        assert!(fun.locals[id].class.owned(), "{} (_{}) is owned:\n{}", name, id, text);
        assert_eq!(count_operand(&text, &format!("move _{}", id)), 1, "{} (_{}) is moved once:\n{}", name, id, text);
    }
    for id in ids(to) {
        assert!(fun.locals[id].class.owned(), "{} (_{}) owns the moved value:\n{}", to, id, text);
    }
    agrees(&format!("{}{}{}", CF_HEAD, AF_HEAD, src));
}

/// G1 (c486_05, c486_13): an arena, `with` or plain block, or an `if`, whose every tail is a field of a place lends it, as lane 443's
/// `let t = nd.buf;` does: the binding and its copy are `borrow` locals with no drop, and the place drops the buffer once. Fails on the base.
#[test]
fn arenafield_copy_of_a_place_field_through_an_arena_and_a_block() {
    af_copies(
        "pub fn main() { let nd = N { buf: bytes_new(4), next: None }; let a = arena ar budget 1000 { nd.buf }; let v = a; print(peek(v), peek(a)); print(peek(nd.buf)); }",
        "main", &["nd"], &["a", "v"], true, &["4 4", "4"],
    );
    af_copies(
        "pub fn main() { let nd = N { buf: bytes_new(4), next: None }; let a = { nd.buf }; let c = 1; let b = if c > 0 { nd.buf } else { nd.buf }; \
         let v = a; let u = b; print(ln(v), ln(a), ln(u), ln(b), ln(nd.buf)); }",
        "main", &["nd"], &["a", "b", "v", "u"], true, &["4 4 4 4 4"],
    );
}

/// G1 (c486_08): an arena block whose tail is a field of a call result is a call-result field binding; a copy of its copy is lent too.
/// Fails on the base.
#[test]
fn arenafield_copy_of_a_call_result_field() {
    af_copies(
        "pub fn main() { let w = arena ar budget 1000 { mkn(1).buf }; let v = w; let u = v; print(ln(u), ln(v), ln(w), peek(w)); \
         print(peek(arena ar budget 1000 { mkn(2).buf })); }",
        "main", &["w"], &["v", "u"], true, &["5 5 5 5", "6"],
    );
}

/// G1 and G3 (c486_13, c486_16): a `with` block of each kind, and a `with` arm whose body diverges beside a call-result field arm.
/// Fails on the base.
#[test]
fn arenafield_copy_of_a_with_block_of_each_kind() {
    af_copies(
        "fn run(): Result[AppError, Int] { let nd = N { buf: bytes_new(4), next: None }; let c = 1; let a = { with x = mk(1)? { nd.buf } }; let v = a; \
         let w = { with y = mk(2)? { mkn(1).buf } }; let u = w; let z = if c > 0 { mkn(3).buf } else { { with q = mk(3)? { exit(7) } } }; let z2 = z; \
         print(peek(v), peek(a), ln(u), ln(w), ln(z2), ln(z)); Ok(0) }\n\
         pub fn main() { match run() { Ok(v) => print(v), Err(e) => print(\"err\") } }",
        "run", &["nd", "w", "z"], &["a", "v", "u", "z2"], false, &["4 4 5 5 7 7", "0"],
    );
}

/// G3 (c486_29): an `if` whose other arm is an arena block with a diverging body; the argument form is in the same program. Fails on
/// the base.
#[test]
fn arenafield_copy_beside_a_diverging_arena_arm() {
    af_copies(
        "pub fn main() { let c = 1; let w = if c > 0 { mkn(1).buf } else { arena ar budget 10 { exit(7) } }; let v = w; print(ln(v), ln(w), peek(w)); \
         print(peek(if c > 0 { mkn(2).buf } else { arena ar budget 10 { exit(7) } })); }",
        "main", &["w"], &["v"], false, &["5 5 5", "6"],
    );
}

/// G1 and G4 through an arena: an arena block whose tail names an inner call-result field binding, copied. Fails on the base.
#[test]
fn arenafield_copy_of_an_inner_let_through_an_arena() {
    af_copies(
        "pub fn main() { let w = arena ar budget 1000 { let t = mkn(1).buf; t }; let v = w; let u = v; print(ln(u), ln(v), ln(w)); }",
        "main", &["w"], &["v", "u"], true, &["5 5 5"],
    );
}

/// Soundness pin (passes on the base and the head; Sonnet validator 502s, probe d5): a copy made through an arena or `with` block
/// (`let v = arena .. { w }`) is not lent: it keeps its move, so a later read of the source, and a copy that would leave its owner's
/// block as a view the wrapper's temporary hides, are refused by the verifier.
#[test]
fn arenafield_copy_pin_a_copy_through_an_arena_or_with_keeps_its_move() {
    for src in [
        "pub fn main() { let w = mkn(1).buf; let v = arena ar budget 10 { w }; print(ln(v), ln(w)); }",
        "pub fn main() { let x = { let w = mkn(1).buf; let v = arena ar budget 10 { w }; print(ln(w)); v }; print(ln(x)); }",
        "fn run(): Result[AppError, Int] { let x = { let w = mkn(1).buf; let v = { with q = mk(1)? { w } }; print(ln(w)); v }; print(ln(x)); Ok(0) }\n\
         pub fn main() { match run() { Ok(v) => print(v), Err(e) => print(\"err\") } }",
    ] {
        let f = if src.starts_with("fn run") { "run" } else { "main" };
        let (_, m, text) = af_lower(src, f);
        let errs = crate::mir_verify::verify(&m);
        assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(w)")), "{:?}\n{}", errs, text);
    }
}

/// G1 in a loop with `continue` and `break` (leak486_04): the owner drops on every exit of the body. Fails on the base.
#[test]
fn arenafield_copy_in_a_loop_with_break_and_continue() {
    af_copies(
        "pub fn main() { var i = 0; var s = 0; while i < 8 { let w = arena ar budget 1000 { mkn(i).buf }; i = i + 1; if i == 2 { continue; } let v = w; \
         let nd = N { buf: bytes_new(i), next: None }; let a = arena ar budget 10 { nd.buf }; let b = a; s = s + ln(v) + ln(w) + ln(b) + ln(a); \
         if i == 6 { break; } } print(i, s); }",
        "main", &["w", "nd"], &["v", "a", "b"], false, &["6 106"],
    );
}

/// Pin (passes on the base and the head, D3): a buffer an arena or `with` block makes (not a lent field) keeps its move: the first
/// binding is moved once and the copy owns it.
#[test]
fn arenafield_copy_pin_an_arena_or_with_made_buffer_is_still_moved() {
    af_moved_once("pub fn main() { let a = bytes_new(4); let b = a; print(ln(b)); }", "main", "a", "b");
    af_moved_once("pub fn main() { let a = arena ar budget 1000 { bytes_new(4) }; let b = a; print(ln(b)); }", "main", "a", "b");
    af_moved_once("pub fn main() { let a = arena ar budget 1000 { let t = bytes_new(3); t }; let b = a; print(ln(b)); }", "main", "a", "b");
    af_moved_once(
        "fn run(): Result[AppError, Int] { let a = { with x = mk(1)? { bytes_new(3) } }; let b = a; print(ln(b)); Ok(0) }\n\
         pub fn main() { match run() { Ok(v) => print(v), Err(e) => print(\"err\") } }",
        "run", "a", "b",
    );
}

/// G2 (c486_17, c486_18, c486_19): a field of a block, an `if` and a `match` whose every tail is a call of a user function. Fails on the
/// base.
#[test]
fn blockfield_copy_of_a_block_an_if_and_a_match() {
    af_copies(
        "pub fn main() { let c = 1; let k = Some(2); let w = { mkn(1) }.buf; let v = w; let x = (if c > 0 { mkn(1) } else { mkn(2) }).buf; let y = x; \
         let z = (match k { Some(j) => mkn(j), None => mkn(0) }).buf; let q = z; print(ln(v), ln(w), peek(w), ln(y), ln(x), ln(q), ln(z)); }",
        "main", &["w", "x", "z"], &["v", "y", "q"], true, &["5 5 5 5 5 6 6"],
    );
}

/// G2 (c486_20, c486_21): a block with a statement before the call, a plain-record block, and the chains `{ mkni(2) }.inner.buf` and
/// `{ mkni(3).inner }.buf`. Fails on the base.
#[test]
fn blockfield_copy_of_a_statement_block_a_plain_record_and_a_chain() {
    af_copies(
        "pub fn main() { let w = { let k = 2; mkn(k) }.buf; let v = w; let r = { mkr(1) }.buf; let s = r; let x = { mkni(2) }.inner.buf; let y = x; \
         let z = { mkni(3).inner }.buf; let u = z; print(ln(v), ln(w), ln(s), ln(r), ln(y), ln(x), ln(u), ln(z)); }",
        "main", &["w", "r", "x", "z"], &["v", "s", "y", "u"], true, &["6 6 5 5 6 6 7 7"],
    );
}

/// G2 with a diverging tail in the base (`exit(..)` is neutral, as for the tails of the `let` value). Fails on the base.
#[test]
fn blockfield_copy_with_a_diverging_tail_in_the_base() {
    af_copies(
        "pub fn main() { let c = 1; let k = Some(1); let w = { if c > 0 { mkn(1) } else { exit(7) } }.buf; let v = w; \
         let x = (match k { Some(j) => { mkn(j) }, None => { exit(4) } }).buf; let y = x; print(ln(v), ln(w), ln(y), ln(x)); }",
        "main", &["w", "x"], &["v", "y"], false, &["5 5 5 5"],
    );
}

/// G2 in a loop with `continue` and `break` (leak486_06, leak486_07). Fails on the base.
#[test]
fn blockfield_copy_in_a_loop_with_break_and_continue() {
    af_copies(
        "pub fn main() { var i = 0; var s = 0; while i < 8 { let w = { mkn(i) }.buf; i = i + 1; if i == 2 { continue; } let v = w; \
         let x = (if i > 3 { mkn(i) } else { mkn(1) }).buf; let y = x; s = s + ln(v) + ln(w) + ln(y) + ln(x); if i == 6 { break; } } print(i, s); }",
        "main", &["w", "x"], &["v", "y"], false, &["6 142"],
    );
}

/// B-2165 (updating lane 502's mixed-tail pin): a field of a call-result block beside a field of a place, plain or inside an
/// arena, now verifies and lends `let v = w`; mixing with a non-field owned buffer (`bytes_new`) still moves `w` and is refused.
#[test]
fn blockfield_copy_pin_a_mixed_tail_keeps_todays_answer() {
    for src in [
        "pub fn main() { let r = mkr(2); let c = 1; let w = if c > 0 { { mkn(1) }.buf } else { r.buf }; let v = w; print(ln(v), ln(w)) }",
        "pub fn main() { let nd = N { buf: bytes_new(4), next: None }; let c = 1; let w = arena ar budget 1000 { if c > 0 { nd.buf } else { mkn(1).buf } }; \
         let v = w; print(ln(v), ln(w)); }",
    ] {
        agrees(&format!("{}{}{}", CF_HEAD, AF_HEAD, src));
    }
    let (_, m, text) = af_lower("pub fn main() { let c = 1; let w = arena ar budget 1000 { if c > 0 { bytes_new(4) } else { mkn(1).buf } }; let v = w; print(ln(v), ln(w)); }", "main");
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(w)")), "{:?}\n{}", errs, text);
}

/// Soundness pin (passes on the base and the head): the copy of a call-result field binding made a real `move` (a seeded bad function:
/// `let v = w` moving the owner that is read after) is refused by the verifier.
#[test]
fn blockfield_copy_pin_a_seeded_move_of_the_owner_is_refused() {
    let (_, mut m, text) = af_lower("pub fn main() { let w = { mkn(1) }.buf; let v = w; print(ln(v), ln(w)); }", "main");
    let f = m.fns.iter_mut().find(|x| x.name == "main").expect("main");
    let w = f.locals.iter().position(|l| l.user && l.name == "w").expect("w");
    let v = f.locals.iter().position(|l| l.user && l.name == "v").expect("v");
    let mut seeded = 0;
    for b in f.blocks.iter_mut() {
        for s in b.stmts.iter_mut() {
            if let StmtKind::Assign(t, Rvalue::Use(op)) = &mut s.kind {
                if *t == v && matches!(op, Operand::Copy(x) | Operand::Move(x) if *x == w) {
                    *op = Operand::Move(w);
                    seeded += 1;
                }
            }
        }
    }
    assert_eq!(seeded, 1, "{}", text);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(w)")), "{:?}\n{}", errs, text);
}

/// G4 (leak486_11): a block whose tail names a block-local call-result field binding (directly, after a copy of it, or as the copy
/// that took it over) passes the ownership to the outer `let`. Fails on the base.
#[test]
fn innerlet_copy_of_an_inner_call_result_binding() {
    af_copies(
        "pub fn main() { let w = { let t = mkn(1).buf; t }; let v = w; let x = { let t = mkn(2).buf; let u = t; t }; let y = x; \
         let z = { let t = mkn(3).buf; let u = t; u }; let q = z; print(ln(v), ln(w), ln(y), ln(x), ln(q), ln(z)); }",
        "main", &["w", "x", "z"], &["v", "y", "q"], true, &["5 5 6 6 7 7"],
    );
}

/// G4 in a loop with `continue` and `break`, and again after a shadowing `let` of the same name. Fails on the base.
#[test]
fn innerlet_copy_in_a_loop_and_after_a_shadowing_let() {
    af_copies(
        "pub fn main() { var i = 0; var s = 0; while i < 8 { let w = { let t = mkn(i).buf; t }; i = i + 1; if i == 2 { continue; } let v = w; \
         s = s + ln(w) + ln(v); if i == 6 { break; } } let w = { let t = mkn(1).buf; t }; let v = w; print(ln(w)); let w = { let t = mkn(3).buf; t }; \
         let c = w; print(i, s, ln(v), ln(c), ln(w)); }",
        "main", &["w"], &["v", "c"], false, &["5", "6 68 5 7 7"],
    );
}

/// Pin (passes on the base and the head): an inner binding shadowed by an owned one, or a `match` arm's own binding of the same name,
/// is not a call-result field binding: the outer `let` owns what the tail moves, and its copy is a move.
#[test]
fn innerlet_copy_pin_a_shadowed_inner_binding_keeps_its_move() {
    af_moved_once("pub fn main() { let w = { let t = mkn(1).buf; let t = bytes_new(2); t }; let v = w; print(ln(v)); }", "main", "w", "v");
    af_moved_once(
        "pub fn main() { let k = Some(1); let w = { let t = mkn(1).buf; let z = match k { Some(t) => { let t = bytes_new(2 + t); t }, None => bytes_new(3) }; z }; let v = w; print(ln(v)); }",
        "main", "w", "v",
    );
    af_moved_once("pub fn main() { let w = { let t = bytes_new(4); t }; let v = w; print(ln(v)); }", "main", "w", "v");
}

/// Soundness pin (fix round 2, Opus validator 502o probes a2 and n4): a field of a block whose tail names a copy of a call-result field
/// binding is not a field of a call result (the copy may be lent, so `.buf` reads the owner's buffer): the binding is not an owner, so a
/// copy of it is a move and the later read is refused (the first fix made it an owner, lent the copy and verified). The second drop of
/// `n0`'s buffer through `b` itself is lane 490's field move out of a lent copy, which the base verifies too (handoff FINDING 8).
#[test]
fn blockfield_copy_pin_a_field_of_a_block_naming_a_copy_is_not_an_owner() {
    let rn = "unique type RN { n: N, k: Int }\nfn mkrn(i: Int): RN { RN { n: mkn(i), k: i } }\n";
    let src = format!("{}pub fn main() {{ let n0 = {{ mkrn(1) }}.n; let b = {{ let m = n0; m }}.buf; let c = b; print(ln(c), ln(b), ln(n0.buf)); }}", rn);
    let (_, m, text) = af_lower(&src, "main");
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", text);
    assert_eq!(class_of_local(&m, "main", "b"), Class::Borrow, "{}", text);
    assert_eq!(text.matches("drop _").count(), 1, "only n0 is dropped:\n{}", text);
}

// ---- Lane 497 (B-1699, DECISIONS 117.497): a destructure takes the owning fields out of the record ----

/// The program text of `tests/programs/c497_NN_*.cm` (one source for the unit tests and the corpus).
fn c497(n: &str) -> &'static str {
    match n {
        "01" => include_str!("../tests/programs/c497_01_one_owning_field.cm"),
        "02" => include_str!("../tests/programs/c497_02_two_owning_fields.cm"),
        "03" => include_str!("../tests/programs/c497_03_rest_leaves_an_owning_field.cm"),
        "04" => include_str!("../tests/programs/c497_04_nested_record.cm"),
        "05" => include_str!("../tests/programs/c497_05_loop_break_continue.cm"),
        "06" => include_str!("../tests/programs/c497_06_match_arm.cm"),
        "07" => include_str!("../tests/programs/c497_07_param_and_try.cm"),
        "08" => include_str!("../tests/programs/c497_08_early_return.cm"),
        "09" => include_str!("../tests/programs/c497_09_plain_fields_pin.cm"),
        "10" => include_str!("../tests/programs/c497_10_binder_moved_rest_dropped.cm"),
        "11" => include_str!("../tests/programs/c497_11_no_owning_binder.cm"),
        _ => panic!("no c497 program {}", n),
    }
}

/// The record local a take of binder `id` comes from (`_id = payload _r.i`), read off the dump text.
fn take_source(text: &str, id: usize) -> Option<usize> {
    let head = format!("_{} = payload _", id);
    let at = text.find(&head)? + head.len();
    text[at..].split('.').next()?.parse().ok()
}

/// Lowers `src` and checks lane 497's D1 in every function named in `fns`: at MIR-O0 and MIR-O1 the verifier accepts the program; at
/// MIR-O0 each binder named in `takes` (each binding of the name) is a take (`payload`) of the record and never a `field copy`, each
/// binder named in `copies` is a `field copy`, and each record a take comes from is dropped exactly once; the interpreter and the MIR
/// executor print `out` at both levels; `--emit-c --from-mir` never refuses the program as `ownership:take-out` or `stmt:Drop:class`,
/// and when `emits` it accepts the program at both levels.
fn destructure_takes(src: &str, fns: &[&str], takes: &[&str], copies: &[&str], out: &[&str], emits: bool) {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let ast = crate::interp::run(&prog);
    let printed: Vec<&str> = ast.trace.iter().filter_map(|l| l.split_once(" prints: ").map(|(_, p)| p)).collect();
    assert_eq!(printed, out, "{:?}", ast.trace);
    for opt in [false, true] {
        let (mut m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        if opt {
            crate::mir_opt::optimize(&mut m);
        }
        let dump = crate::mir_dump::dump(&m);
        let texts: Vec<String> = fns.iter().map(|f| fn_text(&dump, f)).collect();
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "MIR-O{}:\n{}", opt as u8, texts.join("\n"));
        if !opt {
            let mut seen_take = 0;
            for (f, text) in fns.iter().zip(&texts) {
                let fun = m.fns.iter().find(|x| x.name == *f).expect("fn");
                let ids = |n: &str| fun.locals.iter().enumerate().filter(|(_, l)| l.user && l.name == n).map(|(i, _)| i).collect::<Vec<_>>();
                for t in takes {
                    for id in ids(t) {
                        assert_eq!(text.matches(&format!("_{} = field copy", id)).count(), 0, "owning binder {} (_{}) is copied out of the record:\n{}", t, id, text);
                        let r = take_source(text, id).unwrap_or_else(|| panic!("owning binder {} (_{}) is not taken out of the record:\n{}", t, id, text));
                        assert_eq!(count_operand(text, &format!("drop _{}", r)), 1, "the record _{} is dropped once:\n{}", r, text);
                        seen_take += 1;
                    }
                }
                for c in copies {
                    for id in ids(c) {
                        assert_eq!(text.matches(&format!("_{} = field copy", id)).count(), 1, "plain binder {} (_{}) is a field copy:\n{}", c, id, text);
                    }
                }
            }
            assert!(takes.is_empty() || seen_take > 0, "no binder of {:?} found in {:?}", takes, fns);
        }
        let mir = crate::interp::run_mir(&prog, &m, None, Vec::new());
        assert_eq!((&ast.trace, &ast.error), (&mir.trace, &mir.error), "MIR-O{}", opt as u8);
        if !opt {
            assert_eq!(ast.ops, mir.ops, "MIR-O0 operation count");
        }
        match crate::cgen::cgen_mir::emit(&prog, &m) {
            Ok(_) => {}
            Err(e) => {
                assert!(!e.contains("ownership:take-out") && !e.contains("stmt:Drop:class"), "MIR-O{}: the emitter still refuses the destructure:\n{}", opt as u8, e);
                assert!(!emits, "MIR-O{}: the emitter refuses:\n{}", opt as u8, e);
            }
        }
    }
}

#[test]
fn destructure_one_owning_field() {
    destructure_takes(c497("01"), &["use_it"], &["buf"], &["k"], &["6"], true);
}

#[test]
fn destructure_two_owning_fields() {
    destructure_takes(c497("02"), &["both", "one"], &["a", "b"], &["k"], &["7", "4"], true);
}

#[test]
fn destructure_rest_leaves_an_owning_field_in_the_record() {
    destructure_takes(c497("03"), &["first", "second"], &["a", "b"], &[], &["3", "7"], true);
}

#[test]
fn destructure_of_a_nested_record() {
    destructure_takes(c497("04"), &["deep", "shallow"], &["inner", "buf"], &["n", "k"], &["8", "7"], true);
}

#[test]
fn destructure_in_a_loop_with_break_and_continue() {
    destructure_takes(c497("05"), &["main"], &["buf"], &["k"], &["4 24"], true);
}

#[test]
fn destructure_inside_a_match_arm() {
    destructure_takes(c497("06"), &["sum", "pick"], &["buf"], &["k"], &["6", "0", "5"], false);
}

#[test]
fn destructure_of_a_parameter_and_of_a_try_result() {
    destructure_takes(c497("07"), &["param", "tried"], &["buf"], &["k"], &["6", "11", "-1"], false);
}

#[test]
fn destructure_with_an_early_return_before_the_last_use() {
    destructure_takes(c497("08"), &["f"], &["buf"], &["k"], &["100", "9"], true);
}

#[test]
fn destructure_binder_moved_out_and_the_rest_dropped() {
    destructure_takes(c497("10"), &["keep"], &["a"], &["k"], &["4", "4"], true);
}

/// No binder owns (`let P { k, .. } = p`): the binders are copies and the record's `drop` frees every owning field (Sonnet pass NOTE 1;
/// the base left the record temporary untyped, so the emitter refused its drop as `stmt:Drop:class`).
#[test]
fn destructure_with_no_owning_binder_drops_the_whole_record() {
    destructure_takes(c497("11"), &["rest", "nested", "partial"], &["inner"], &["k", "n"], &["3", "7", "2"], true);
}

/// Pin (F6): a unique record with no owning field keeps today's lowering (copies, one drop of the record) and stays emitted.
#[test]
fn destructure_pin_a_record_with_plain_fields_keeps_its_copies() {
    destructure_takes(c497("09"), &["add"], &[], &["a", "b"], &["7"], true);
    let m = lower_src(c497("09"));
    let text = fn_text(&crate::mir_dump::dump(&m), "add");
    assert!(!text.contains("payload"), "no take for a plain field:\n{}", text);
}

/// Pin: the payload binder of a `match` keeps its own lowering (one `payload` of the scrutinee), and the destructure of the binder
/// is a take of its own.
#[test]
fn destructure_pin_a_match_payload_binder_keeps_its_lowering() {
    let m = lower_src(c497("06"));
    let text = fn_text(&crate::mir_dump::dump(&m), "sum");
    let fun = m.fns.iter().find(|x| x.name == "sum").expect("sum");
    let r = fun.locals.iter().position(|l| l.user && l.name == "r").expect("binder r");
    assert_eq!(text.matches(&format!("_{} = payload _", r)).count(), 1, "the binder is one payload read:\n{}", text);
    let scrut = take_source(&text, r).expect("the binder's scrutinee");
    assert_eq!(fun.locals[scrut].name, "#match", "the binder is the payload of the match scrutinee:\n{}", text);
    assert_eq!(count_operand(&text, &format!("drop _{}", scrut)), 1, "the scrutinee is dropped once:\n{}", text);
}

/// The take of `buf` in c497_01's `use_it` and the record local it comes from: (statement block, index, record, binder).
fn the_take(m: &MirProgram) -> (usize, usize, LocalId, LocalId) {
    let f = m.fns.iter().find(|f| f.name == "use_it").expect("use_it");
    for (bi, b) in f.blocks.iter().enumerate() {
        for (si, s) in b.stmts.iter().enumerate() {
            if let StmtKind::Assign(d, Rvalue::Payload { of, .. }) = &s.kind {
                return (bi, si, *of, *d);
            }
        }
    }
    panic!("no take in use_it:\n{}", fn_text(&crate::mir_dump::dump(m), "use_it"));
}

fn use_it_fn(m: &mut MirProgram) -> &mut MirFn {
    m.fns.iter_mut().find(|f| f.name == "use_it").expect("use_it")
}

/// Negative twin: the owning field read out of the record after it was taken (two owners of one buffer) is an error.
#[test]
fn destructure_twin_a_field_read_after_it_was_taken_is_rejected() {
    let mut m = lower_src(c497("01"));
    let (bi, si, rec, _) = the_take(&m);
    let f = use_it_fn(&mut m);
    let x = owned_temp(f, "", false);
    f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Drop(x)));
    f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Assign(x, Rvalue::Field(Operand::Copy(rec), "buf".to_string()))));
    let errs = crate::mir_verify::verify(&m);
    println!("read after take: {:?}", errs);
    assert!(errs.iter().any(|e| e.contains("is read after a field was taken out of it") && e.contains("fn use_it")), "{:?}", errs);
}

/// Negative twin: the same field taken out of the record twice is an error.
#[test]
fn destructure_twin_a_field_taken_twice_is_rejected() {
    let mut m = lower_src(c497("01"));
    let (bi, si, rec, _) = the_take(&m);
    let f = use_it_fn(&mut m);
    let x = owned_temp(f, "", false);
    let idx = match &f.blocks[bi].stmts[si].kind {
        StmtKind::Assign(_, Rvalue::Payload { idx, .. }) => *idx,
        _ => unreachable!(),
    };
    f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Drop(x)));
    f.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Assign(x, Rvalue::Payload { of: rec, idx })));
    let errs = crate::mir_verify::verify(&m);
    println!("taken twice: {:?}", errs);
    assert!(errs.iter().any(|e| e.contains("is moved out twice") && e.contains("fn use_it")), "{:?}", errs);
}

/// Negative twin: the record read after the destructure consumed it (its `drop`) is an error.
#[test]
fn destructure_twin_the_record_read_after_the_destructure_is_rejected() {
    let mut m = lower_src(c497("01"));
    let (bi, _, rec, _) = the_take(&m);
    let f = use_it_fn(&mut m);
    let at = f.blocks[bi].stmts.iter().position(|s| s.kind == StmtKind::Drop(rec)).expect("the record's drop") + 1;
    let x = temp(f);
    f.blocks[bi].stmts.insert(at, stmt(StmtKind::Assign(x, Rvalue::Field(Operand::Copy(rec), "k".to_string()))));
    let errs = crate::mir_verify::verify(&m);
    println!("read after destructure: {:?}", errs);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("fn use_it")), "{:?}", errs);
}

// ---- Lane 517 (lane 502v FINDINGS 502v-1 and 502v-2): the verifier gives the same verdict on the lowered MIR (what
// `CAIMAN_MIR_OPT=0` runs) and on the MIR after `mir_opt::optimize` (what `CAIMAN_MIR_OPT=1` runs). ----

const H517: &str = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
unique type R { buf: Bytes }\n\
fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
fn eatr(n: R): Int { bytes_len(n.buf) }\n";

const HN517: &str = "unique type N { buf: Bytes, next: Option[N] }\n\
fn mkn(i: Int): N { N { buf: bytes_new(4 + i), next: None } }\n\
fn eatn(n: N): Int { bytes_len(n.buf) }\n";

/// The program as the command line sees it (the front end's lowering, which turns a literal pattern into `if`) and its MIR.
fn lower_fe_517(src: &str) -> (crate::parser::Program, MirProgram) {
    let (prog, _notes) = crate::front_end(src).expect("front end accepts");
    let inferred = crate::checker::check(&prog).inferred;
    let m = crate::mir_lower::lower(&prog, &inferred).0;
    (prog, m)
}

/// Lane 578 (B-1910, D1): `lower_fe_517` without the type check's verdict. It runs the steps of `front_end_typed` in `main.rs` (the
/// pattern and mode lowering, the checker, the type check whose errors are dropped but which still fills the integer-width sites, the
/// instances and `lower_is`), for a program that the front end now refuses and whose MIR the verifier still judges.
fn lower_unchecked_517(src: &str) -> (crate::parser::Program, MirProgram) {
    let mut prog = crate::parser::parse(src).expect("parses");
    crate::patlower::run(&mut prog).expect("patterns lower");
    crate::types::resolve_param_variants(&mut prog);
    crate::types::normalise_modes(&mut prog).expect("modes normalise");
    crate::mono::lower_registries(&mut prog).expect("registries lower");
    crate::mono::insert_coercions(&mut prog);
    let report = crate::checker::check(&prog);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let (_dropped, _lint, rets, _facts) = crate::types::check_infer_facts(&prog, &report.inferred);
    crate::patlower::unmark(&mut prog);
    for (name, ty) in rets {
        if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
            f.ret = Some(ty);
        }
    }
    crate::mono::monomorphize(&mut prog);
    crate::lower::lower_is(&mut prog);
    let inferred = crate::checker::check(&prog).inferred;
    let m = crate::mir_lower::lower(&prog, &inferred).0;
    (prog, m)
}

/// The verifier's errors on the lowered MIR and on a clone optimised with `mir_opt::optimize`.
fn both_levels_517(src: &str) -> (Vec<String>, Vec<String>) {
    let (_, m0) = lower_fe_517(src);
    let mut m1 = m0.clone();
    crate::mir_opt::optimize(&mut m1);
    (crate::mir_verify::verify(&m0), crate::mir_verify::verify(&m1))
}

/// `(root, verb)` of an R-VAR-4 line: `fn f: bbN: root _2 (w) is dropped while the view _11 (x) of it is live (R-VAR-4)`.
fn root_verb_517(e: &str) -> (String, String) {
    let rest = e.split("root ").nth(1).unwrap_or_else(|| panic!("not a view error: {}", e));
    let (root, rest) = rest.split_once(" is ").expect("is");
    let verb = rest.split(" while the view ").next().expect("verb");
    (root.to_string(), verb.to_string())
}

/// Both levels refuse `src` with the same set of `(root, verb)`, and the verb is `verb`. The view named differs by
/// level: level 1 folds the copy chain, so it names the user's `x` where the lowered MIR names the temporary that still
/// holds the view at the instruction (`_10 (temporary)`); the root and the verb are what the rule is about.
fn refused_the_same_517(src: &str, verb: &str) {
    let (e0, e1) = both_levels_517(src);
    println!("lowered MIR: {:#?}\noptimised MIR: {:#?}", e0, e1);
    assert!(!e0.is_empty(), "the verifier accepts the lowered MIR (CAIMAN_MIR_OPT=0)");
    assert!(!e1.is_empty(), "the verifier accepts the optimised MIR (CAIMAN_MIR_OPT=1)");
    for e in e0.iter().chain(e1.iter()) {
        assert!(e.contains("(R-VAR-4)") && root_verb_517(e).1 == verb, "expected `{}`: {}", verb, e);
    }
    let set = |v: &[String]| v.iter().map(|e| root_verb_517(e)).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(set(&e0), set(&e1), "the two levels name different roots or verbs");
}

// Lane 578 (B-1910, D1): the front end now refuses these programs (`code`, `text`); the verifier keeps its verdict on their MIR.
fn refused_the_same_unchecked_517(src: &str, verb: &str, code: &str, text: &str) {
    let errs = crate::front_end(src).err().expect("the front end refuses the program (lane 578)");
    assert!(errs.iter().any(|e| e.starts_with(&format!("error[{}]:", code)) && e.contains(text)), "expected `{}` with `{}`: {:?}", code, text, errs);
    let (_, m0) = lower_unchecked_517(src);
    let mut m1 = m0.clone();
    crate::mir_opt::optimize(&mut m1);
    let (e0, e1) = (crate::mir_verify::verify(&m0), crate::mir_verify::verify(&m1));
    println!("lowered MIR: {:#?}\noptimised MIR: {:#?}", e0, e1);
    assert!(!e0.is_empty(), "the verifier accepts the lowered MIR (CAIMAN_MIR_OPT=0)");
    assert!(!e1.is_empty(), "the verifier accepts the optimised MIR (CAIMAN_MIR_OPT=1)");
    for e in e0.iter().chain(e1.iter()) {
        assert!(e.contains("(R-VAR-4)") && root_verb_517(e).1 == verb, "expected `{}`: {}", verb, e);
    }
    let set = |v: &[String]| v.iter().map(|e| root_verb_517(e)).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(set(&e0), set(&e1), "the two levels name different roots or verbs");
}

fn a_src_517(body: &str) -> String {
    format!("{}{}", H517, body)
}

fn an_src_517(body: &str) -> String {
    format!("{}{}{}", H517, HN517, body)
}

#[test]
fn verdict_517_a01_a_view_of_a_dropped_owner_through_an_if_copy() {
    refused_the_same_517(&a_src_517("pub fn main() { let c = 1; let x = { let w = { mkr(1) }.buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; print(ln(x)); }"), "dropped");
}

#[test]
fn verdict_517_a02_the_call_result_field_without_braces() {
    refused_the_same_517(&a_src_517("pub fn main() { let c = 1; let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; print(ln(x)); }"), "dropped");
}

#[test]
fn verdict_517_a03_an_arena_block_owner() {
    refused_the_same_517(
        &a_src_517("pub fn main() { let c = 1; let x = { let w = arena ar budget 10 { mkr(1).buf }; let v = if c > 0 { w } else { w }; print(ln(w)); v }; let y = x; print(ln(x), ln(y)); }"),
        "dropped",
    );
}

#[test]
fn verdict_517_a04_a_loop_and_a_match() {
    refused_the_same_517(
        &an_src_517("pub fn main() { let c = 1; var i = 0; while i < 3 { let x = { let w = { mkn(i) }.buf; let v = match c { 1 => w, _ => w }; print(ln(w)); v }; print(ln(x)); i = i + 1; } }"),
        "dropped",
    );
}

#[test]
fn verdict_517_a05_in_a_function() {
    refused_the_same_517(
        &a_src_517("fn g(c: Int): Int { let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; ln(x) }\npub fn main() { print(g(1)); }"),
        "dropped",
    );
}

#[test]
fn verdict_517_a06_a_match_of_three_arms() {
    refused_the_same_517(&a_src_517("pub fn main() { let c = 2; let x = { let w = mkr(1).buf; let v = match c { 1 => w, 2 => w, _ => w }; print(ln(w)); v }; print(ln(x)); }"), "dropped");
}

#[test]
fn verdict_517_b01_a_view_of_a_moved_parameter_field() {
    refused_the_same_unchecked_517(&a_src_517("fn f(n: R): Int { let a = arena ar budget 10 { n.buf }; let s = eatr(n); s + ln(a) }\npub fn main() { print(f(R { buf: bytes_new(5) })); }"), "moved", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn verdict_517_b02_a_view_of_a_moved_local_node() {
    refused_the_same_unchecked_517(&an_src_517("pub fn main() { let nd = N { buf: bytes_new(4), next: None }; let a = arena ar budget 10 { nd.buf }; print(eatn(nd)); print(ln(a)); }"), "moved", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn verdict_517_b03_a_view_of_a_moved_node_parameter() {
    refused_the_same_unchecked_517(&an_src_517("fn f(n: N): Int { let a = arena ar budget 10 { n.buf }; let s = eatn(n); s + ln(a) }\npub fn main() { print(f(mkn(1))); }"), "moved", "E0118", "is moved while the borrow `a` of it is in scope");
}

const HQ517: &str = "unique type Q { r: R, k: Int }\nfn mkq(i: Int): Q { Q { r: R { buf: bytes_new(4 + i) }, k: i } }\nfn eatq(n: Q): Int { bytes_len(n.r.buf) }\n";

// The join of lane 517 D1 (a) through an owned temporary: an `arena` tail whose arms read the same field (Sonnet validation of lane 517).
#[test]
fn verdict_517_b04_an_if_join_in_an_arena_tail_over_a_moved_parameter() {
    refused_the_same_unchecked_517(&a_src_517("fn f(n: R, c: Int): Int { let a = arena ar budget 10 { if c > 0 { n.buf } else { n.buf } }; let s = eatr(n); s + ln(a) }\npub fn main() { print(f(mkr(1), 1)); }"), "moved", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn verdict_517_b05_a_three_arm_match_in_an_arena_tail_over_a_field_of_a_field() {
    let src = format!("{}{}{}", H517, HQ517, "fn f(q: Q, c: Int): Int { let a = arena ar budget 10 { match c { 1 => q.r.buf, 2 => q.r.buf, _ => q.r.buf } }; let s = eatq(q); s + ln(a) }\npub fn main() { print(f(mkq(1), 1)); }");
    refused_the_same_unchecked_517(&src, "moved", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn verdict_517_a07_an_arena_join_view_leaves_the_block_that_owns_its_record() {
    let src = format!("{}{}{}", H517, HQ517, "pub fn main() { let c = 1; let x = { let q = mkq(1); let a = arena ar budget 10 { if c > 0 { q.r.buf } else { q.r.buf } }; a }; print(ln(x)); }");
    refused_the_same_unchecked_517(&src, "dropped", "E0104", "a borrow of `q`, declared in this block, is the block's value");
}

/// A pin: the verifier accepts `src` at both levels and the MIR executor prints the interpreter's lines at both.
fn accepted_and_equal_517(src: &str) {
    let (e0, e1) = both_levels_517(src);
    assert_eq!(e0, Vec::<String>::new(), "lowered MIR");
    assert_eq!(e1, Vec::<String>::new(), "optimised MIR");
    let (prog, m0) = lower_fe_517(src);
    let want = crate::interp::run(&prog);
    assert!(want.error.is_none(), "{:?}", want.error);
    let mut m1 = m0.clone();
    crate::mir_opt::optimize(&mut m1);
    for (level, m) in [(0, &m0), (1, &m1)] {
        let got = crate::interp::run_mir(&prog, m, None, Vec::new());
        assert_eq!(got.error, None, "level {}", level);
        assert_eq!(got.trace, want.trace, "level {}", level);
    }
}

#[test]
fn verdict_517_ok1_the_view_is_used_inside_its_block() {
    accepted_and_equal_517(&a_src_517("pub fn main() { let c = 1; let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; ln(v) + ln(w) }; print(x); }"));
}

#[test]
fn verdict_517_ok2_the_owner_outlives_the_view() {
    accepted_and_equal_517(&a_src_517("pub fn main() { let c = 1; let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(v)); print(ln(w)); }"));
}

#[test]
fn verdict_517_ok3_a_match_copy_read_after_the_owner() {
    accepted_and_equal_517(&a_src_517("pub fn main() { let c = 1; let w = mkr(1).buf; let v = match c { 1 => w, _ => w }; print(ln(w)); print(ln(v)); }"));
}

#[test]
fn verdict_517_ok4_a_tracked_program_of_lane_502() {
    accepted_and_equal_517(include_str!("../tests/programs/c502_05_inner_let_copies_loop.cm"));
}

// ---- Lane 519 (B-212, lane 502 FINDING 9; DECISIONS 117.519): the ownership layer of the verifier refuses a drop or a read of
// an owned local on a path that never assigned it (D1), follows an untyped local that an owned value reaches through `move`
// definitions (D2), and refuses a drop of an untyped local that holds an owned value on one path and a lent value on another
// (D3). Hand-built functions seed D1 and D2; the programs of the family are strings, verified as lowered and as optimised. ----

/// A local like the parameter of `probe`: the same type and class, a temporary.
fn owned_like_519(f: &mut MirFn) -> LocalId {
    let (ty, class) = (f.locals[0].ty.clone(), f.locals[0].class);
    f.locals.push(Local { name: String::new(), ty, class, user: false });
    f.locals.len() - 1
}

fn block_519(stmts: Vec<StmtKind>, term: Terminator) -> Block {
    Block { stmts: stmts.into_iter().map(stmt).collect(), term, line: 1, ticks: 0 }
}

fn mv_519(d: LocalId, s: LocalId) -> StmtKind {
    StmtKind::Assign(d, Rvalue::Use(Operand::Move(s)))
}

fn cp_519(d: LocalId, s: LocalId) -> StmtKind {
    StmtKind::Assign(d, Rvalue::Use(Operand::Copy(s)))
}

/// Replaces the body of `probe` by a diamond: bb0 `head` and a branch, bb1 `arm1`, bb2 `arm2` (both go to bb3), bb3 `tail` and a return.
fn diamond_519(m: &mut MirProgram, head: Vec<StmtKind>, arm1: Vec<StmtKind>, arm2: Vec<StmtKind>, tail: Vec<StmtKind>) {
    probe_fn(m).blocks = vec![
        block_519(head, Terminator::Branch { cond: Operand::Const(Const::Bool(true)), then: 1, els: 2 }),
        block_519(arm1, Terminator::Goto(3)),
        block_519(arm2, Terminator::Goto(3)),
        block_519(tail, Terminator::Return(Operand::Const(Const::Unit))),
    ];
}

/// The verifier's errors on `m` and on a clone optimised with `mir_opt::optimize`.
fn both_519(m: &MirProgram) -> (Vec<String>, Vec<String>) {
    let mut m1 = m.clone();
    crate::mir_opt::optimize(&mut m1);
    (crate::mir_verify::verify(m), crate::mir_verify::verify(&m1))
}

/// The three D1 shapes for a kind: 0 an owned temporary dropped with no assignment, 1 assigned on one arm and dropped after the
/// join, 2 assigned on one arm and read (moved on) after the join. Each is accepted by the base verifier.
fn seed_unset_519(ty: &str, which: usize) -> MirProgram {
    let mut m = probe(ty);
    let t = owned_like_519(probe_fn(&mut m));
    match which {
        0 => diamond_519(&mut m, vec![StmtKind::Drop(t)], vec![], vec![], vec![StmtKind::Drop(0)]),
        1 => diamond_519(&mut m, vec![], vec![mv_519(t, 0)], vec![], vec![StmtKind::Drop(t), StmtKind::Drop(0)]),
        _ => {
            let a = temp(probe_fn(&mut m));
            diamond_519(&mut m, vec![], vec![], vec![mv_519(t, 0)], vec![mv_519(a, t), StmtKind::Drop(0)]);
        }
    }
    m
}

#[test]
fn seeds_519_unset_a_drop_or_a_read_on_a_path_that_never_assigned_the_local_is_refused() {
    let mut refused = 0;
    for (kind, ty) in KINDS {
        for which in 0..3 {
            let m = seed_unset_519(ty, which);
            let errs = crate::mir_verify::verify(&m);
            assert!(errs.iter().any(|e| e.contains("on a path that never assigned it") && e.contains("fn probe")), "{} shape {}: {:?}", kind, which, errs);
            refused += 1;
        }
    }
    assert_eq!(refused, 18, "six kinds, three shapes each");
}

#[test]
fn seeds_519_unset_name_the_local_and_the_block() {
    let m = seed_unset_519("unique Boom", 0);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("bb0: owned local _") && e.contains("is dropped on a path that never assigned it (B-212)")), "{:?}", errs);
    let m = seed_unset_519("unique Boom", 2);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("bb3: ") && e.contains("on a path that never assigned it")), "{:?}", errs);
}

/// The two M1 pins (the drop flag for moves stays, 117.194 M1): a temporary assigned before the branch, moved on one arm or on both,
/// dropped after the join. Accepted by the base and the head, lowered and optimised.
fn pin_m1_519(ty: &str, both_arms: bool) -> MirProgram {
    let mut m = probe(ty);
    let t = owned_like_519(probe_fn(&mut m));
    let (u, v) = (temp(probe_fn(&mut m)), temp(probe_fn(&mut m)));
    let arm2 = if both_arms { vec![mv_519(v, t)] } else { vec![] };
    diamond_519(&mut m, vec![mv_519(t, 0)], vec![mv_519(u, t)], arm2, vec![StmtKind::Drop(t)]);
    m
}

#[test]
fn pin_519_ok_a_drop_of_a_local_moved_on_one_arm_or_on_both_stays_the_drop_flag_of_m1() {
    for (kind, ty) in KINDS {
        for both in [false, true] {
            let (e0, e1) = both_519(&pin_m1_519(ty, both));
            assert_eq!(e0, Vec::<String>::new(), "{} both={} lowered", kind, both);
            assert_eq!(e1, Vec::<String>::new(), "{} both={} optimised", kind, both);
        }
    }
}

/// D2 seeds: an Unknown temporary `a` given `move` of an owned local (the parameter, after its last use), moved into `b`, then read.
fn seed_owned_fed_519(ty: &str) -> (MirProgram, LocalId) {
    let mut m = probe(ty);
    let f = probe_fn(&mut m);
    let (a, b, c) = (temp(f), temp(f), temp(f));
    f.blocks = vec![block_519(vec![mv_519(a, 0), mv_519(b, a), cp_519(c, a)], Terminator::Return(Operand::Const(Const::Unit)))];
    (m, a)
}

#[test]
fn seeds_519_owned_fed_a_read_of_an_untyped_local_after_its_move_is_refused_for_every_kind() {
    let mut refused = 0;
    for (kind, ty) in KINDS {
        let (m, a) = seed_owned_fed_519(ty);
        let errs = crate::mir_verify::verify(&m);
        assert!(errs.iter().any(|e| e.contains(&format!("use of moved local _{} (", a)) && e.contains("fn probe")), "{}: {:?}", kind, errs);
        refused += 1;
    }
    assert_eq!(refused, 6);
}

#[test]
fn pin_519_ok_an_untyped_local_fed_by_a_counted_local_is_moved_and_read_again() {
    let mut m = probe("unique Boom");
    let f = probe_fn(&mut m);
    f.locals.push(Local { name: "k".to_string(), ty: None, class: Class::Counted, user: true });
    let k = f.locals.len() - 1;
    let (a, b, c) = (temp(f), temp(f), temp(f));
    let one = StmtKind::Assign(k, Rvalue::Use(Operand::Const(Const::Str("x".to_string()))));
    f.blocks = vec![block_519(vec![one, mv_519(a, k), mv_519(b, a), cp_519(c, a), StmtKind::Drop(0)], Terminator::Return(Operand::Const(Const::Unit)))];
    let (e0, e1) = both_519(&m);
    assert_eq!((e0, e1), (Vec::<String>::new(), Vec::<String>::new()));
}

#[test]
fn pin_519_ok_a_payload_fed_untyped_binder_is_moved_and_read_again() {
    let mut m = probe("unique Msg");
    let f = probe_fn(&mut m);
    let (a, b, c) = (temp(f), temp(f), temp(f));
    let payload = StmtKind::Assign(a, Rvalue::Payload { of: 0, idx: 0 });
    f.blocks = vec![block_519(vec![payload, mv_519(b, a), cp_519(c, a), StmtKind::Drop(0)], Terminator::Return(Operand::Const(Const::Unit)))];
    let (e0, e1) = both_519(&m);
    assert_eq!((e0, e1), (Vec::<String>::new(), Vec::<String>::new()));
}

/// The programs of the family F1 (lane 519 goal): a buffer owned on one path and lent on the other of a join, and the head of each.
fn fam_519(body: &str) -> String {
    a_src_517(body)
}

fn fam_n_519(body: &str) -> String {
    an_src_517(body)
}

const M01_519: &str = "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; print(ln(w), ln(t0)); }";
const M02_519: &str = "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; let x = w; print(ln(w), ln(t0), ln(x)); }";
const M03_519: &str = "pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = match c { 1 => { let u = t0; u }, _ => mkr(3).buf }; print(ln(w), ln(t0)); }";
const M05_519: &str = "pub fn main() { var i = 0; let t0 = mkr(1).buf; while i < 3 { let w = if i % 2 == 0 { let u = t0; u } else { mkr(i).buf }; print(ln(w)); i = i + 1; } print(ln(t0)); }";
const M06_519: &str = "pub fn main() { let c = 0; let t0 = mkr(1).buf; let w = if c > 0 { let u = t0; u } else { mkr(3).buf }; let x = w; print(ln(w), ln(t0), ln(x)); }";
const L7_519: &str = "pub fn main() { let c = 1; let t0 = mkn(1).buf; let w = if c > 0 { let u = t0; u } else { mkn(3).buf }; let x = w; print(ln(w), ln(t0), ln(x)); }";

/// Both levels report an error with `phrase` that names every local in `names` (as `(w)`).
fn refused_519(src: &str, phrase: &str, names: &[&str]) {
    let (e0, e1) = both_levels_517(src);
    for (level, errs) in [("lowered", &e0), ("optimised", &e1)] {
        for n in names {
            assert!(errs.iter().any(|e| e.contains(phrase) && e.contains(&format!("({})", n))), "{}: no `{}` naming `{}`: {:?}", level, phrase, n, errs);
        }
    }
}

#[test]
fn m02_519_owned_fed_the_read_of_w_after_its_move_is_refused() {
    refused_519(&fam_519(M02_519), "use of moved local", &["w"]);
}

#[test]
fn m06_519_owned_fed_the_read_of_w_after_its_move_is_refused() {
    refused_519(&fam_519(M06_519), "use of moved local", &["w"]);
}

#[test]
fn l7_519_owned_fed_the_read_of_w_after_its_move_is_refused() {
    refused_519(&fam_n_519(L7_519), "use of moved local", &["w"]);
}

const MIXED_519: &str = "holds an owned value on one path and a lent value on another";

#[test]
fn m01_519_mixed_the_drop_of_w_is_refused() {
    refused_519(&fam_519(M01_519), MIXED_519, &["w"]);
}

#[test]
fn m02_519_mixed_the_drops_of_w_and_x_are_refused() {
    refused_519(&fam_519(M02_519), MIXED_519, &["w", "x"]);
}

#[test]
fn m03_519_mixed_a_match_join_is_refused() {
    refused_519(&fam_519(M03_519), MIXED_519, &["w"]);
}

#[test]
fn m05_519_mixed_a_join_in_a_loop_is_refused() {
    refused_519(&fam_519(M05_519), MIXED_519, &["w"]);
}

#[test]
fn m06_519_mixed_the_owned_arm_taken_is_refused_too() {
    refused_519(&fam_519(M06_519), MIXED_519, &["w", "x"]);
}

#[test]
fn l7_519_mixed_a_node_owner_is_refused() {
    refused_519(&fam_n_519(L7_519), MIXED_519, &["w", "x"]);
}

/// A pin: `src` verifies at both levels.
fn accepted_519(src: &str) {
    let (e0, e1) = both_levels_517(src);
    assert_eq!(e0, Vec::<String>::new(), "lowered MIR");
    assert_eq!(e1, Vec::<String>::new(), "optimised MIR");
}

#[test]
fn pin_519_ok_a_question_mark_over_a_result_that_holds_bytes() {
    accepted_519(&format!(
        "{}fn mk(n: Int): Result[AppError, Bytes] {{ if n > 0 {{ Ok(bytes_new(n)) }} else {{ Err(AppError::Bad) }} }}\n\
         fn g(n: Int): Result[AppError, Int] {{ let b = mk(n)?; Ok(bytes_len(b)) }}\n\
         pub fn main() {{ match g(3) {{ Ok(k) => print(k), Err(e) => print(0) }} }}",
        "enum AppError { Bad }\nimpl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n"
    ));
}

#[test]
fn pin_519_ok_lend466_shadow_an_untyped_temporary_owned_on_one_arm_and_lent_on_the_other_is_never_dropped() {
    accepted_519(include_str!("../tests/programs/lend466_pick_a_lent_buffer_by_a_run_time_test.cm"));
}

#[test]
fn pin_519_ok_c298_b11_a_mixed_tag_is_moved_into_a_typed_match() {
    accepted_519(include_str!("../tests/programs/c298_b11.cm"));
}

#[test]
fn pin_519_ok_str350_a_counted_var_option_is_read_after_its_move_in_a_loop() {
    accepted_519(include_str!("../tests/programs/str350_late_type_option.cm"));
}

#[test]
fn pin_519_ok_a_join_of_two_owned_arms_and_of_two_lent_arms() {
    accepted_519(&fam_519("pub fn main() { let c = 1; let t0 = mkr(1).buf; let w = if c > 0 { mkr(2).buf } else { mkr(3).buf }; let v = if c > 0 { t0 } else { t0 }; print(ln(w), ln(v), ln(t0)); }"));
}

// ---- Lane 888 (B-1883, DECISIONS 117.888): the `ok` rule of `views` reads the copy flag for `Use` as well as for field reads ----

/// `j` is an owned join temporary fed by a plain copy of the owner `p`, `v` a borrow of `j`, and `p` is dropped while `v` is still
/// read. A lent copy is a view of `p`, so the drop is an R-VAR-4 error; before lane 888 the join was its own root and nothing was reported.
#[test]
fn lane888_c3_a_plain_copy_of_an_owner_feeding_an_owned_join_is_a_view_of_the_owner() {
    let mut m = probe("unique Bytes");
    let f = probe_fn(&mut m);
    let j = owned_temp(f, "", false);
    let v = temp(f);
    let w = temp(f);
    f.locals[v].class = Class::Borrow;
    f.locals[w].class = Class::Borrow;
    f.blocks[0].stmts = vec![
        stmt(StmtKind::Assign(j, Rvalue::Use(Operand::Copy(0)))),
        stmt(StmtKind::Assign(v, Rvalue::Use(Operand::Copy(j)))),
        stmt(StmtKind::Drop(0)),
        stmt(StmtKind::Assign(w, Rvalue::Use(Operand::Copy(v)))),
        stmt(StmtKind::Drop(j)),
    ];
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("R-VAR-4") && e.contains("fn probe")), "the copy of `p` is a view of `p`, so its drop while `v` is live is refused: {:?}", errs);
}

/// Lane 888 (B-1880, B-1986): the probe programs of `tests/mir_views_888/` and the in-source shapes they pin.
const F_VIEW_888: &str = "unique type R { buf: Bytes }\nunique type Q { r: R }\nfn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
    fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
    fn f(q: Q, c: Int): Int { let a = arena ar budget 10 { let v = if c > 0 { q.r } else { q.r }; v.buf }; ln(a) }\n\
    pub fn main() { print(f(Q { r: mkr(1) }, 1)); }";

/// B-1880 (lane 888 C1): a lent `field copy` through a block-local lent binding and an `arena` tail is a `borrow` local with no drop: the
/// owner `q` keeps the buffer. Before lane 888 the tail's `let a` was an owned `Bytes` that is dropped, a double free for a freeing backend.
#[test]
fn lane888_c1_a_lent_field_copy_through_an_arena_tail_is_a_borrow_with_no_drop() {
    let m = lower_src(F_VIEW_888);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert_eq!(class_of_local(&m, "f", "v"), Class::Borrow, "the inner binding of the lent read");
    assert_eq!(class_of_local(&m, "f", "a"), Class::Borrow, "the arena tail is a lent read of `q.r.buf`, not an owned buffer");
    assert_eq!(drops_of(&m, "f", "a"), 0, "the borrow has no drop");
    agrees(F_VIEW_888);
}

/// B-1881 (lane 888 C2, probe s03c): the join of two arms passed to a `borrow` parameter is passed as a lent copy (the callee does not own
/// it) and dropped exactly once; the call does not move it, so no drop of a moved local is left behind.
#[test]
fn lane888_c2_a_join_passed_to_a_borrow_parameter_is_dropped_exactly_once() {
    let src = "unique type R { buf: Bytes }\nfn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\nfn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
        fn idb(b: borrow Bytes): borrow[b] Bytes { b }\n\
        pub fn main() { let c = 1; let x = { let w = mkr(1).buf; idb(if c > 0 { w } else { w }) }; print(ln(x)); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let f = m.fns.iter().find(|f| f.name == "main").expect("main");
    let args: Vec<Operand> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.term {
            Terminator::Call { callee, args, .. } if callee == "idb" => args.first().cloned(),
            _ => None,
        })
        .collect();
    assert_eq!(args.len(), 1, "one call of idb");
    let Operand::Copy(join) = args[0] else { panic!("the join is moved into the borrow parameter: {:?}", args[0]) };
    assert_eq!(drops_of_id(&m, "main", join), 1, "the join is dropped exactly once");
    agrees(src);
}

fn drops_of_id(m: &MirProgram, f: &str, l: LocalId) -> usize {
    let f = m.fns.iter().find(|x| x.name == f).expect("function");
    f.blocks.iter().flat_map(|b| b.stmts.iter()).filter(|s| s.kind == StmtKind::Drop(l)).count()
}

/// The arguments (first operand) of every call of `callee` in `f`.
fn call_first_args(m: &MirProgram, f: &str, callee: &str) -> Vec<Operand> {
    let f = m.fns.iter().find(|x| x.name == f).expect("function");
    f.blocks
        .iter()
        .filter_map(|b| match &b.term {
            Terminator::Call { callee: c, args, .. } if c.as_str() == callee => args.first().cloned(),
            _ => None,
        })
        .collect()
}

/// Lane 895 (B-1881, DECISIONS 117.895): the sources are the programs of prototype/tests/mir_lent_895/ (the header H and the pin's
/// functions). The pins use variant patterns only (`Some(k)`, `None`), since these tests lower without the AST-to-HIR step.
const LENT_A01: &str = include_str!("../tests/mir_lent_895/a01.cm");
const LENT_A02: &str = include_str!("../tests/mir_lent_895/a02.cm");
const LENT_A05: &str = include_str!("../tests/mir_lent_895/a05.cm");
const LENT_A07: &str = include_str!("../tests/mir_lent_895/a07.cm");
const LENT_A08: &str = include_str!("../tests/mir_lent_895/a08.cm");
const LENT_A09: &str = include_str!("../tests/mir_lent_895/a09.cm");
const LENT_A10: &str = include_str!("../tests/mir_lent_895/a10.cm");
const LENT_A11: &str = include_str!("../tests/mir_lent_895/a11.cm");
const LENT_B02: &str = include_str!("../tests/mir_lent_895/b02.cm");

/// (b) a01: a join of a named owner passed to the view-returning callee is passed as a copy and dropped once.
#[test]
fn lane895_a_join_of_a_named_owner_is_lent_and_dropped_once() {
    let m = lower_src(LENT_A01);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "main", "keepR");
    assert_eq!(args.len(), 1, "one call of keepR");
    let Operand::Copy(j) = args[0] else { panic!("the join is moved into the borrow parameter: {:?}", args[0]) };
    assert_eq!(drops_of_id(&m, "main", j), 1, "the lent join is dropped exactly once");
    agrees(LENT_A01);
}

/// (c) a02 and b02: a view of the join in a returning branch is lent, verifies, and runs as the interpreter says.
#[test]
fn lane895_a_view_of_the_join_in_a_returning_branch_verifies_and_agrees() {
    let m = lower_src(LENT_A02);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "f", "keepR");
    assert!(args.iter().all(|a| matches!(a, Operand::Copy(_))), "the join of f is passed as a copy: {args:?}");
    agrees(LENT_A02);
    let m = lower_src(LENT_B02);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "f", "idb");
    assert!(args.iter().all(|a| matches!(a, Operand::Copy(_))), "the join of f is passed as a copy: {args:?}");
    agrees(LENT_B02);
}

/// (d) a05: the lazy operands of `&&` and `||` close their lent temporary on both paths (the skipped operand included).
#[test]
fn lane895_a_lazy_operand_closes_its_lent_temporary() {
    let m = lower_src(LENT_A05);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    for f in ["t", "u"] {
        let args = call_first_args(&m, f, "keepR");
        assert_eq!(args.len(), 1, "one call of keepR in {f}");
        let Operand::Copy(j) = args[0] else { panic!("{f}: the lazy operand is moved: {:?}", args[0]) };
        assert_eq!(drops_of_id(&m, f, j), 1, "{f}: the lazy operand's temporary is dropped exactly once");
    }
    agrees(LENT_A05);
}

/// (e) a07: a Plain value of a variant arm drops its lent temporary inside the arm; a10: a view arm keeps the base move, no drop.
#[test]
fn lane895_a_variant_arm_drops_its_lent_temporary_and_a_view_arm_keeps_the_base_move() {
    let m = lower_src(LENT_A07);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "m", "keepR");
    assert_eq!(args.len(), 1, "one call of keepR in m");
    let Operand::Copy(j) = args[0] else { panic!("the arm's temporary is moved: {:?}", args[0]) };
    assert_eq!(drops_of_id(&m, "m", j), 1, "the arm's temporary is dropped once");
    let m = lower_src(LENT_A10);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "m", "keepR");
    assert_eq!(args.len(), 2, "two calls of keepR in m");
    for a in &args {
        let Operand::Move(j) = a else { panic!("a view arm passes a copy: {a:?}") };
        assert_eq!(drops_of_id(&m, "m", *j), 0, "a view arm's temporary has no drop");
    }
    agrees(LENT_A07);
    agrees(LENT_A10);
}

/// (f) a09: a view leaving an `if` arm keeps the base move of its argument and has no drop.
#[test]
fn lane895_a_view_leaving_an_if_arm_keeps_the_base_move() {
    let m = lower_src(LENT_A09);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "main", "keepR");
    assert_eq!(args.len(), 2, "two calls of keepR in main");
    for a in &args {
        let Operand::Move(j) = a else { panic!("an if arm's view passes a copy: {a:?}") };
        assert_eq!(drops_of_id(&m, "main", *j), 0, "the moved temporary has no drop");
    }
    agrees(LENT_A09);
}

/// (g) a08: an exit in a later argument drops the lent temporary on the exit path too; the verifier accepts it and the engines agree.
#[test]
fn lane895_an_exit_in_a_later_argument_drops_the_lent_temporary() {
    let m = lower_src(LENT_A08);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    agrees(LENT_A08);
}

/// (h) a11: a field of a view bound by `let` keeps the lent temporary to the block end: its drop is in the block that returns.
#[test]
fn lane895_a_field_of_a_view_bound_by_let_keeps_the_temporary_to_the_block_end() {
    let m = lower_src(LENT_A11);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let args = call_first_args(&m, "main", "keepR");
    assert_eq!(args.len(), 1, "one call of keepR");
    let Operand::Copy(j) = args[0] else { panic!("the temporary is moved: {:?}", args[0]) };
    let f = m.fns.iter().find(|x| x.name == "main").expect("main");
    let drop_blocks: Vec<usize> = f
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.stmts.iter().any(|s| s.kind == StmtKind::Drop(j)))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(drop_blocks.len(), 1, "the lent temporary is dropped in one block");
    assert!(matches!(f.blocks[drop_blocks[0]].term, Terminator::Return(_)), "the drop is in the block that returns");
    agrees(LENT_A11);
}

// ---- B-1701: owned argument and field temporaries dropped on early-exit paths (?, return, break, continue, with) ----

/// Checks `src` at both `CAIMAN_MIR_OPT=0` and `CAIMAN_MIR_OPT=1`, both directly through `mir_lower` and through the full
/// front end (`templower` included), verifying `verify_errors=0` and identical trace/error/ops against the AST interpreter.
fn b1701_ok(src: &str) {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let want = crate::interp::run(&prog);
    assert!(want.error.is_none(), "{:?}", want.error);
    let (m0, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let mut m1 = m0.clone();
    crate::mir_opt::optimize(&mut m1);
    for (level, m) in [(0, &m0), (1, &m1)] {
        assert_eq!(crate::mir_verify::verify(m), Vec::<String>::new(), "direct MIR-O{level}:\n{}", crate::mir_dump::dump(m));
        let got = crate::interp::run_mir(&prog, m, None, Vec::new());
        assert_eq!((&got.trace, &got.error), (&want.trace, &want.error), "direct MIR-O{level}");
        if level == 0 {
            assert_eq!(got.ops, want.ops, "direct MIR-O0 ops");
        }
    }
    let (fe_prog, fe_m0) = lower_fe_517(src);
    let mut fe_m1 = fe_m0.clone();
    crate::mir_opt::optimize(&mut fe_m1);
    let fe_want = crate::interp::run(&fe_prog);
    assert_eq!(fe_want.error, None, "{:?}", fe_want.error);
    for (level, m) in [(0, &fe_m0), (1, &fe_m1)] {
        assert_eq!(crate::mir_verify::verify(m), Vec::<String>::new(), "front_end MIR-O{level}:\n{}", crate::mir_dump::dump(m));
        let got = crate::interp::run_mir(&fe_prog, m, None, Vec::new());
        assert_eq!((&got.trace, &got.error), (&fe_want.trace, &fe_want.error), "front_end MIR-O{level}");
        if level == 0 {
            assert_eq!(got.ops, fe_want.ops, "front_end MIR-O0 ops");
        }
    }
}

const B1701_HEAD: &str = "enum ErrB { Bad }\n\
impl Error for ErrB { code: \"E_B\", retryable: false, personal: false }\n\
resource type DocB closes ErrB { fd: Int, on_unwind(self) { discard self.close(); } }\n\
unique type R { buf: Bytes }\n\
unique type Q { buf: Bytes, other: Bytes }\n\
unique type D { a: Bytes, b: Bytes }\n\
unique enum U { Pair(Bytes, Bytes), Empty }\n\
fn mkb(n: Int): Bytes { bytes_new(if n > 0 { n } else { 1 }) }\n\
fn mkr(n: Int): R { R { buf: mkb(n) } }\n\
fn mkq(n: Int): Result[ErrB, Q] { if n % 3 == 0 { Err(ErrB::Bad) } else { Ok(Q { buf: mkb(n), other: mkb(n + 1) }) } }\n\
fn mv(n: Int): Result[ErrB, Bytes] { if n % 2 == 0 { Err(ErrB::Bad) } else { Ok(mkb(n)) } }\n\
fn mi(n: Int): Result[ErrB, Int] { if n % 2 == 0 { Err(ErrB::Bad) } else { Ok(n) } }\n\
fn gi(n: Int): Result[ErrB, Int] { if n % 3 == 0 { Err(ErrB::Bad) } else { Ok(n) } }\n\
fn mkd(n: Int): Result[ErrB, DocB] { if n % 2 == 0 { Err(ErrB::Bad) } else { Ok(DocB { fd: n }) } }\n\
fn two(a: unique Bytes, b: Int): Int { bytes_len(a) + b }\n\
fn tw(b: borrow Bytes, k: Int): Int { bytes_len(b) + k }\n";

#[test]
fn b1701_call_drops_earlier_owned_arg_and_field_temporaries_on_question_mark() {
    b1701_ok(&format!(
        "{}fn c_owned(n: Int): Result[ErrB, Int] {{ Ok(two(mkb(n), mi(n)?)) }}\n\
         fn c_field(i: Int): Result[ErrB, Int] {{ Ok(tw(mkr(i).buf, gi(i)?)) }}\n\
         fn c_local_field(i: Int): Result[ErrB, Int] {{ let t = mkr(i); Ok(tw(t.buf, gi(i)?)) }}\n\
         fn c_nested(n: Int): Result[ErrB, Int] {{ Ok(two(mkb(n), two(mkb(n + 1), mi(n)?))) }}\n\
         pub fn main() {{ var s = 0; var i = 0; while i < 8 {{ \
             match c_owned(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match c_field(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match c_local_field(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match c_nested(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             i = i + 1; \
         }} print(s); }}",
        B1701_HEAD
    ));
}

#[test]
fn b1701_aggregates_and_binary_drop_earlier_owned_temporaries_on_question_mark() {
    b1701_ok(&format!(
        "{}fn agg_struct(n: Int): Result[ErrB, Int] {{ let d = D {{ a: mv(n)?, b: mv(n + 1)? }}; Ok(bytes_len(d.a) + bytes_len(d.b)) }}\n\
         fn agg_variant(n: Int): Result[ErrB, Int] {{ let u = U::Pair(mv(n)?, mv(n + 1)?); match u {{ U::Pair(x, y) => Ok(bytes_len(x) + bytes_len(y)), U::Empty => Ok(0) }} }}\n\
         fn bin_eq(n: Int): Result[ErrB, Bool] {{ Ok(mkb(n) == mv(n + 1)?) }}\n\
         pub fn main() {{ var s = 0; var i = 0; while i < 6 {{ \
             match agg_struct(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match agg_variant(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match bin_eq(i) {{ Ok(b) => {{ if b {{ s = s + 2; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 3; }} }} \
             i = i + 1; \
         }} print(s); }}",
        B1701_HEAD
    ));
}

#[test]
fn b1701_try_block_and_with_in_later_operands_verify_at_both_opt_levels() {
    b1701_ok(&format!(
        "{}fn in_try(i: Int): Int {{ match try {{ Ok(tw(mkq(i + 1)?.buf, gi(i + 2)?)) }} {{ Ok(v) => v, Err(_) => 1 }} }}\n\
         fn with_in_arg(n: Int): Result[ErrB, Int] {{ Ok(two(mkb(n), {{ with d = mkd(n)? {{ d.fd + mi(n + 1)? }} }})) }}\n\
         fn with_close_in_arg(n: Int): Result[ErrB, Int] {{ Ok(two(mkb(n), {{ with d = mkd(n)? {{ d.fd }} }})) }}\n\
         fn with_return_in_arg(n: Int): Result[ErrB, Int] {{ Ok(two(mkb(n), {{ with d = mkd(n)? {{ if n == 3 {{ return Ok(99); }} d.fd }} }})) }}\n\
         fn try_catches_without_dropping_outer(n: Int): Int {{ \
             two(mkb(n), match try {{ Ok(gi(n)?) }} {{ Ok(v) => v, Err(_) => 5 }}) \
         }}\n\
         fn loop_break_in_arg(): Int {{ \
             var i = 0; var s = 0; \
             while i < 5 {{ \
                 s = s + two(mkb(i + 1), {{ if i == 3 {{ break; }} i }}); \
                 i = i + 1; \
             }} \
             s \
         }}\n\
         pub fn main() {{ var s = 0; var i = 0; while i < 8 {{ \
             s = s + in_try(i); \
             match with_in_arg(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match with_close_in_arg(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match with_return_in_arg(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             s = s + try_catches_without_dropping_outer(i); \
             i = i + 1; \
         }} print(s + loop_break_in_arg()); }}",
        B1701_HEAD
    ));
}

// ---- B-2165: `let b = a;` copy of a binding from `r?.field` (moved Result `?`), and mixed `r?.field` / place-field arms ----

fn b2165_fe_ok(src: &str) {
    let (fe_prog, fe_m0) = lower_fe_517(src);
    let mut fe_m1 = fe_m0.clone();
    crate::mir_opt::optimize(&mut fe_m1);
    let fe_want = crate::interp::run(&fe_prog);
    assert_eq!(fe_want.error, None, "{:?}", fe_want.error);
    for (level, m) in [(0, &fe_m0), (1, &fe_m1)] {
        assert_eq!(crate::mir_verify::verify(m), Vec::<String>::new(), "front_end MIR-O{level}:\n{}", crate::mir_dump::dump(m));
        let got = crate::interp::run_mir(&fe_prog, m, None, Vec::new());
        assert_eq!((&got.trace, &got.error), (&fe_want.trace, &fe_want.error), "front_end MIR-O{level}");
        if level == 0 {
            assert_eq!(got.ops, fe_want.ops, "front_end MIR-O0 ops");
        }
    }
}

#[test]
fn b2165_try_name_field_copy_in_block_arena_if_match_and_chained_field() {
    b2165_fe_ok(include_str!("../tests/programs/c884_03_n_match_copy.cm"));
    b2165_fe_ok(include_str!("../tests/programs/c884_05_n_arena_copy.cm"));
    b2165_fe_ok(include_str!("../tests/programs/c884_07_r_blk_copy.cm"));
    b2165_fe_ok(include_str!("../tests/programs/c884_08_s_if_copy.cm"));
    b2165_fe_ok(include_str!("../../lanes/done/a2b2-merge-review-probes/q04_c884_shapes_with_cell.cm"));
}

#[test]
fn b2165_mixed_try_name_and_lent_arm_copy() {
    b2165_fe_ok(include_str!("../tests/programs/c884_12_n_if_arm_lent_copy.cm"));
    b2165_fe_ok(include_str!("../tests/programs/c884_14_n_match_arm_lent.cm"));
}

#[test]
fn b2165_unsound_double_move_and_mixed_non_field_stay_rejected() {
    // A real move of a block-bound `r?.buf` (when `v` is not read after `let b = v;`, seeded with a read of `v`) is rejected.
    let src = format!(
        "{}fn ln(b: borrow Bytes): Int {{ bytes_len(b) }}\n\
         fn f(n: Int): Result[ErrB, Int] {{ let v = {{ let r = mkq(n); let t = r?.buf; t }}; let b = v; Ok(ln(b)) }}\n\
         pub fn main() {{ print(f(3)); }}",
        B1701_HEAD
    );
    let (_, mut m) = lower_fe_517(&src);
    let fun = m.fns.iter_mut().find(|f| f.name == "f").expect("f");
    let v_id = fun.locals.iter().position(|l| l.user && l.name == "v").expect("v");
    let b_id = fun.locals.iter().position(|l| l.user && l.name == "b").expect("b");
    let extra = temp(fun);
    let (bi, si) = fun
        .blocks
        .iter()
        .enumerate()
        .find_map(|(bi, bl)| {
            bl.stmts
                .iter()
                .position(|s| matches!(&s.kind, StmtKind::Assign(d, Rvalue::Use(Operand::Move(x))) if *d == b_id && *x == v_id))
                .map(|si| (bi, si))
        })
        .expect("move of v into b");
    fun.blocks[bi].stmts.insert(si + 1, stmt(StmtKind::Assign(extra, Rvalue::Use(Operand::Copy(v_id)))));
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(v)")), "{:?}", errs);

    // A mixed `if` where one arm is a non-field owned buffer (`bytes_new`) is NOT a view/call-field binding, so `let v = w;` moves `w`.
    let mixed_owned = format!(
        "{}fn ln(b: borrow Bytes): Int {{ bytes_len(b) }}\n\
         fn f(c: Int): Int {{ let w = if c > 0 {{ mkr(1).buf }} else {{ bytes_new(2) }}; let v = w; ln(v) + ln(w) }}\n\
         pub fn main() {{ print(f(1)); }}",
        B1701_HEAD
    );
    let m2 = lower_src(&mixed_owned);
    let errs2 = crate::mir_verify::verify(&m2);
    assert!(errs2.iter().any(|e| e.contains("use of moved local") && e.contains("(w)")), "{:?}", errs2);
}

// ---- B-1693: lent match/if/block arguments next to `?` or early exits in later arguments ----

#[test]
fn b1693_lent_match_and_join_args_drop_on_later_early_exits() {
    b2165_fe_ok(&format!(
        "{}fn f1693(a: borrow Bytes, n: Int): Int {{ bytes_len(a) * 1000 + widen(bytes_get(a, 0)) + n }}\n\
         fn gr1693(b: var Bytes, fail: Bool): Result[ErrB, Int] {{ \
             if fail {{ return Err(ErrB::Bad); }} \
             var i = 0; while i < 8 {{ bytes_push_be(b, 1, 7); i = i + 1; }} Ok(1) \
         }}\n\
         fn q03_match_var(b: var Bytes, c: var Bytes, k: Int, fail: Bool): Result[ErrB, Int] {{ \
             Ok(f1693(match k {{ 0 => c, _ => c }}, gr1693(b, fail)?)) \
         }}\n\
         pub fn main() {{ \
             var b = bytes_with_cap(1); bytes_push_be(b, 1, 5); \
             var c = bytes_with_cap(1); bytes_push_be(c, 1, 5); \
             var s = 0; \
             match q03_match_var(b, c, 0, false) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             match q03_match_var(b, c, 1, true) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             print(s); \
         }}",
        B1701_HEAD
    ));
    b1701_ok(&format!(
        "{}enum K1693 {{ A, B }}\n\
         fn keep_r2(r: borrow R, k: Int): borrow[r] R {{ r }}\n\
         fn keep_r3(r1: borrow R, r2: borrow R, k: Int): borrow[r1] R {{ r1 }}\n\
         fn at_r(r: borrow R): Int {{ bytes_len(r.buf) }}\n\
         fn ln_b(b: borrow Bytes): Int {{ bytes_len(b) }}\n\
         fn q_match_lent_borrow(c: Int, k: K1693): Result[ErrB, Int] {{ \
             let r = mkr(3); \
             Ok(at_r(keep_r2(match k {{ K1693::A => r, K1693::B => r }}, gi(c)?))) \
         }}\n\
         fn q_match_lent_let_field(c: Int, k: K1693): Result[ErrB, Int] {{ \
             let r1 = mkr(3); let r2 = mkr(4); \
             let b = keep_r2(match k {{ K1693::A => r1, K1693::B => r2 }}, gi(c)?).buf; \
             Ok(ln_b(b)) \
         }}\n\
         fn q_if_lent_borrow(c: Int): Result[ErrB, Int] {{ \
             let r = mkr(3); \
             Ok(at_r(keep_r2(if c > 0 {{ r }} else {{ r }}, gi(c)?))) \
         }}\n\
         fn q_block_lent_borrow(c: Int): Result[ErrB, Int] {{ \
             Ok(at_r(keep_r2({{ let x = mkr(3); x }}, gi(c)?))) \
         }}\n\
         fn q_two_lent_matches(c: Int, k: K1693): Result[ErrB, Int] {{ \
             let r1 = mkr(2); let r2 = mkr(3); let r3 = mkr(4); let r4 = mkr(5); \
             Ok(at_r(keep_r3(match k {{ K1693::A => r1, K1693::B => r2 }}, match k {{ K1693::A => r3, K1693::B => r4 }}, gi(c)?))) \
         }}\n\
         fn q_try_block_lent(c: Int, k: K1693): Int {{ \
             let r1 = mkr(2); let r2 = mkr(3); \
             match try {{ Ok(at_r(keep_r2(match k {{ K1693::A => r1, K1693::B => r2 }}, {{ discard gi(c)?; 2 }}))) }} {{ \
                 Ok(v) => v, Err(_) => 0 \
             }} \
         }}\n\
         fn q_with_in_later_lent(c: Int, k: K1693): Result[ErrB, Int] {{ \
             let r1 = mkr(2); let r2 = mkr(3); \
             Ok(at_r(keep_r2(match k {{ K1693::A => r1, K1693::B => r2 }}, {{ with d = mkd(c)? {{ d.fd }} }}))) \
         }}\n\
         fn q_while_break_setvar(k: K1693): Result[ErrB, Int] {{ \
             var i = 0; var s = Ok(0); \
             while i < 4 {{ \
                 let r1 = mkr(2); let r2 = mkr(3); \
                 let x = keep_r2(match k {{ K1693::A => r1, K1693::B => r2 }}, {{ if i == 2 {{ break; }} 2 }}); \
                 s = Ok(at_r(x)); i = i + 1; \
             }} s \
         }}\n\
         fn q_pre_call_unlend_keeps_earlier_exit_drop(c: Int, k: K1693): Result[ErrB, Int] {{ \
             let r1 = mkr(2); let r2 = mkr(3); var v = mkr(1); \
             Ok(at_r(keep_r2(match k {{ K1693::A => r1, K1693::B => r2 }}, {{ \
                 if c == 1 {{ discard gi(0)?; }} \
                 v = mkr(4); \
                 if c == 2 {{ discard gi(0)?; }} \
                 2 \
             }}))) \
         }}\n\
         pub fn main() {{ \
             var s = 0; \
             var i = 0; while i < 7 {{ \
                 let k = if i % 2 == 0 {{ K1693::A }} else {{ K1693::B }}; \
                 match q_match_lent_borrow(i, k) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 match q_match_lent_let_field(i, k) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 match q_if_lent_borrow(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 match q_block_lent_borrow(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 match q_two_lent_matches(i, k) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 s = s + q_try_block_lent(i, k); \
                 match q_with_in_later_lent(i, k) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 match q_pre_call_unlend_keeps_earlier_exit_drop(i, k) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
                 i = i + 1; \
             }} \
             match q_while_break_setvar(K1693::A) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 1; }} }} \
             print(s); \
         }}",
        B1701_HEAD
    ));
}

// ---- B-2093: comparison left-operand temporary dropped on right-hand `?` / early-exit paths ----

#[test]
fn b2093_comparison_left_operand_dropped_on_rhs_question_mark() {
    b1701_ok(&format!(
        "{}unique type N2093 {{ buf: Bytes, o: Option[Bytes], r: Result[ConvertError, Bytes], next: Option[N2093] }}\n\
         fn mkn2093(i: Int): N2093 {{ N2093 {{ buf: mkb(i), o: if i % 3 == 0 {{ None }} else {{ Some(mkb(i + 1)) }}, r: if i % 3 == 0 {{ Err(ConvertError::Short) }} else {{ Ok(mkb(i + 2)) }}, next: None }} }}\n\
         fn cmp_blk_eq(i: Int): Result[ErrB, Bool] {{ Ok({{ mkn2093(i).o }} == Some(mv(i)?)) }}\n\
         fn cmp_blk_ne(i: Int): Result[ErrB, Bool] {{ Ok({{ mkn2093(i).o }} != Some(mv(i)?)) }}\n\
         fn cmp_fld_eq(i: Int): Result[ErrB, Bool] {{ Ok(mkn2093(i).o == Some(mv(i)?)) }}\n\
         fn cmp_let_blk_eq(i: Int): Result[ErrB, Bool] {{ Ok({{ let nd = mkn2093(i); nd.o }} == Some(mv(i)?)) }}\n\
         fn cmp_res_eq(i: Int): Result[ConvertError, Bool] {{ Ok({{ mkn2093(i).r }} == Ok(if i % 2 == 0 {{ return Err(ConvertError::Short); }} else {{ mkb(i) }})) }}\n\
         fn cmp_if_eq(i: Int): Result[ErrB, Bool] {{ Ok((if i % 2 == 0 {{ mkn2093(i).o }} else {{ None }}) == Some(mv(i)?)) }}\n\
         fn cmp_blk_return(i: Int): Result[ErrB, Bool] {{ Ok({{ mkn2093(i).o }} == {{ if i % 2 == 0 {{ return Err(ErrB::Bad); }} Some(mkb(i)) }}) }}\n\
         fn cmp_in_try(i: Int): Int {{ match try {{ Ok({{ mkn2093(i).o }} == Some(mv(i)?)) }} {{ Ok(b) => if b {{ 10 }} else {{ 1 }}, Err(_) => 2 }} }}\n\
         fn cmp_with_rhs(i: Int): Result[ErrB, Bool] {{ Ok({{ mkn2093(i).o }} == {{ with d = mkd(i)? {{ Some(mv(i + d.fd)?) }} }}) }}\n\
         fn cmp_with_lhs(i: Int): Result[ErrB, Bool] {{ Ok({{ with d = mkd(i)? {{ mkn2093(i + d.fd).o }} }} == Some(mv(i)?)) }}\n\
         fn keep_b2093(b: borrow Bytes): borrow[b] Bytes {{ b }}\n\
         fn cmp_lent_lhs(i: Int): Result[ErrB, Bool] {{ let x = mkb(i); Ok(keep_b2093(x) == mv(i)?) }}\n\
         fn cmp_in_if_cond(i: Int): Result[ErrB, Int] {{ if {{ mkn2093(i).o }} == Some(mv(i)?) {{ Ok(10) }} else {{ Ok(1) }} }}\n\
         fn cmp_in_and(i: Int): Result[ErrB, Bool] {{ Ok(true && ({{ mkn2093(i).o }} == Some(mv(i)?))) }}\n\
         fn cmp_nested_eq(i: Int): Result[ErrB, Bool] {{ Ok(({{ mkn2093(i).o }} == Some(mkb(i))) == (mkb(i) == mv(i)?)) }}\n\
         fn cmp_while_break(): Int {{ \
             var i = 0; var s = 0; \
             while i < 6 {{ \
                 if {{ mkn2093(i).o }} == {{ if i == 3 {{ break; }} Some(mkb(i + 1)) }} {{ s = s + 10; }} else {{ s = s + 1; }} \
                 i = i + 1; \
             }} \
             s \
         }}\n\
         fn cmp_while_cond(): Result[ErrB, Int] {{ \
             var i = 0; var s = 0; \
             while i < 4 && ({{ mkn2093(i).o }} == Some(mv(i)?)) {{ s = s + 1; i = i + 1; }} \
             Ok(s) \
         }}\n\
         pub fn main() {{ \
             var s = 0; var i = 0; while i < 8 {{ \
                 match cmp_blk_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_blk_ne(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_fld_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_let_blk_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_res_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_if_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_blk_return(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 s = s + cmp_in_try(i); \
                 match cmp_with_rhs(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_with_lhs(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_lent_lhs(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_in_if_cond(i) {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_in_and(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 match cmp_nested_eq(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 i = i + 1; \
             }} \
             s = s + cmp_while_break(); \
             match cmp_while_cond() {{ Ok(v) => {{ s = s + v; }}, Err(_) => {{ s = s + 2; }} }} \
             print(s); \
         }}",
        B1701_HEAD
    ));
}

#[test]
fn b2093_v10_mir_drops_left_operand_on_rhs_question_mark_exit() {
    let src = format!(
        "{}unique type N2093 {{ buf: Bytes, o: Option[Bytes], r: Result[ConvertError, Bytes], next: Option[N2093] }}\n\
         fn mkn(i: Int): N2093 {{ N2093 {{ buf: mkb(i), o: if i % 3 == 0 {{ None }} else {{ Some(mkb(i + 1)) }}, r: Ok(mkb(i + 2)), next: None }} }}\n\
         fn mkb_res(i: Int): Result[ErrB, Bytes] {{ if i % 2 == 0 {{ Err(ErrB::Bad) }} else {{ Ok(mkb(i)) }} }}\n\
         fn probe(i: Int): Result[ErrB, Bool] {{ Ok({{ mkn(i).o }} == Some(mkb_res(i)?)) }}\n\
         pub fn main() {{ \
             var i = 0; var s = 0; \
             while i < 10 {{ \
                 match probe(i) {{ Ok(b) => {{ if b {{ s = s + 10; }} else {{ s = s + 1; }} }}, Err(_) => {{ s = s + 2; }} }} \
                 i = i + 1; \
             }} \
             print(s); \
         }}",
        B1701_HEAD
    );
    b1701_ok(&src);
    let (_, m0) = lower_fe_517(&src);
    let mut m1 = m0.clone();
    crate::mir_opt::optimize(&mut m1);
    for (level, m) in [(0, &m0), (1, &m1)] {
        assert_eq!(crate::mir_verify::verify(m), Vec::<String>::new(), "OPT {level}");
        let f = m.fns.iter().find(|f| f.name == "probe").expect("probe");
        let lhs_local = f
            .blocks
            .iter()
            .flat_map(|b| b.stmts.iter())
            .find_map(|s| match &s.kind {
                StmtKind::Assign(_, Rvalue::Bin { op: crate::parser::BinOp::Eq, l: Operand::Move(l), .. }) => Some(*l),
                _ => None,
            })
            .expect("Eq moving lhs temporary");
        let err_returns: Vec<_> = f
            .blocks
            .iter()
            .filter(|b| {
                matches!(b.term, Terminator::Return(_))
                    && b.stmts
                        .iter()
                        .any(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Builtin { name, .. }) if name == "Err"))
            })
            .collect();
        assert_eq!(err_returns.len(), 1, "OPT {level}: one ? Err return block");
        assert!(
            err_returns[0].stmts.iter().any(|s| s.kind == StmtKind::Drop(lhs_local)),
            "OPT {level}: ? Err return must drop left operand _{lhs_local}:\n{}",
            crate::mir_dump::dump(m)
        );
    }
}

// ---- B-1963: ownership must evaluate !init only after dataflow fixpoint convergence ----

#[test]
fn b1963_multipath_init_reports_once_without_spurious_before_init() {
    // Diamond where arm1 (bb1) assigns `t` and arm2 (bb2) does not, and tail (bb3) reads `t` twice.
    // Because the worklist pops bb2 before bb1, bb3 is first visited with a partial state where `init(t)` is false.
    // After convergence, `init(t)` is true (arm1 assigned it) and `unset(t)` is true (arm2 did not), so only the
    // post-fixpoint D1 diagnostic ("on a path that never assigned it (B-212)") should be emitted, once.
    let mut m = probe("unique Boom");
    let f = probe_fn(&mut m);
    let t = owned_like_519(f);
    let a = temp(f);
    let b = temp(f);
    diamond_519(&mut m, vec![], vec![mv_519(t, 0)], vec![], vec![cp_519(a, t), mv_519(b, t), StmtKind::Drop(0)]);
    let errs = crate::mir_verify::verify(&m);
    assert!(
        !errs.iter().any(|e| e.contains("before it is initialised")),
        "spurious partial-state !init diagnostic: {:?}",
        errs
    );
    assert_eq!(
        errs.iter().filter(|e| e.contains("bb3:") && e.contains("on a path that never assigned it (B-212)")).count(),
        1,
        "expected exactly one post-fixpoint D1 diagnostic on bb3: {:?}",
        errs
    );
}

#[test]
fn b1963_loop_backedge_init_reports_once_without_spurious_before_init() {
    // Loop where bb0 enters bb1 without assigning `t`, bb1 moves `t` into `a`, and bb2 (back-edge) assigns `t` and jumps to bb1.
    // On visit 1 of bb1, `init(t)` is false; after the back-edge converges, `init(t)` is true and `unset(t)` is true.
    let mut m = probe("unique Bytes");
    let f = probe_fn(&mut m);
    let t = owned_like_519(f);
    let a = owned_like_519(f);
    let mk_bytes = StmtKind::Assign(
        t,
        Rvalue::Builtin { name: "bytes_new".to_string(), args: vec![Operand::Const(Const::Int(1))], checked: false },
    );
    f.blocks = vec![
        block_519(vec![], Terminator::Goto(1)),
        block_519(
            vec![mv_519(a, t), StmtKind::Drop(a)],
            Terminator::Branch { cond: Operand::Const(Const::Bool(false)), then: 2, els: 3 },
        ),
        block_519(vec![mk_bytes], Terminator::Goto(1)),
        block_519(vec![StmtKind::Drop(0)], Terminator::Return(Operand::Const(Const::Unit))),
    ];
    let errs = crate::mir_verify::verify(&m);
    assert_eq!(errs.len(), 1, "expected a single post-fixpoint diagnostic: {:?}", errs);
    assert!(
        errs[0].contains("bb1:") && errs[0].contains("on a path that never assigned it (B-212)"),
        "expected post-fixpoint D1 diagnostic on bb1: {:?}",
        errs
    );
}

#[test]
fn b1963_genuinely_uninitialized_local_still_refused_once() {
    // When NO path initializes `t`, `!init` still fires once after convergence (even with multiple reads in bb3).
    let mut m = probe("unique Boom");
    let f = probe_fn(&mut m);
    let t = owned_like_519(f);
    let a = temp(f);
    let b = temp(f);
    diamond_519(&mut m, vec![], vec![], vec![], vec![cp_519(a, t), mv_519(b, t), StmtKind::Drop(0)]);
    let errs = crate::mir_verify::verify(&m);
    let bb3_errs: Vec<&String> = errs.iter().filter(|e| e.contains("fn probe") && e.contains("bb3:")).collect();
    assert_eq!(
        bb3_errs.iter().filter(|e| e.contains("before it is initialised")).count(),
        1,
        "expected exactly one !init diagnostic on bb3: {:?}",
        errs
    );
    assert!(
        !bb3_errs.iter().any(|e| e.contains("on a path that never assigned it")),
        "unexpected D1 diagnostic when no path initialized local: {:?}",
        errs
    );
}

// ---- B-1800: lent copy read after source's last copy (j01/j02), source read in later operand/arg (l01/l02),
// and block-field tails naming an inner call-result binding (x01), while keeping real moved-source reads rejected ----

fn b1800_both_ok(src: &str) {
    b1701_ok(src);
}

#[test]
fn b1800_j01_j02_lent_copy_read_after_source_last_copy() {
    // j01 / j02: `v` is a lent copy of `w` and is still read after `let z = w;`.
    for src in [
        "pub fn main() { let w = mkn(1).buf; let v = w; let z = w; print(ln(v)); }",
        "pub fn main() { let w = { mkn(1) }.buf; let v = w; let z = w; print(ln(v)); }",
        "pub fn main() { let w = { mkn(1) }.buf; let v = w; let z = w; print(ln(v), ln(z)); }",
        "pub fn main() { let w = arena ar budget 1000 { mkn(1).buf }; let v = w; let z = w; print(ln(v)); }",
        "pub fn main() { let c = 1; let w = if c > 0 { mkn(1).buf } else { mkn(2).buf }; let v = w; let z = w; print(ln(v), ln(z)); }",
        "pub fn main() { let w = { mkn(1) }.buf; let v = w; let v2 = v; let z = w; print(ln(v2)); }",
        "pub fn main() { let w = { mkn(1) }.buf; let v = { let u = w; u }; let z = w; print(ln(v), ln(z)); }",
    ] {
        b1800_both_ok(&format!("{CF_HEAD}{src}"));
    }
}

#[test]
fn b1800_l01_l02_source_read_in_later_call_argument_or_operand() {
    // l01 / l02: copy inside an earlier call argument or sibling operand, with the source read in a later one.
    let pair = "fn pair(a: borrow Bytes, b: borrow Bytes): Int { ln(a) * 10 + ln(b) }\n";
    let two = "unique type Two { a: Int, b: Int }\n";
    for src in [
        "pub fn main() { let w = mkn(1).buf; print(ln({ let v = w; v }), ln(w)); }",
        "pub fn main() { let w = { mkn(1) }.buf; print(ln({ let v = w; v }), ln(w)); }",
        "pub fn main() { let w = mkn(1).buf; print(pair({ let v = w; v }, w)); }",
        "pub fn main() { let w = { mkn(1) }.buf; print(pair({ let v = w; v }, w)); }",
        "pub fn main() { let w = arena ar budget 1000 { mkn(1).buf }; print(ln({ let v = w; v }), ln(w)); }",
        "pub fn main() { let c = 1; let w = if c > 0 { mkn(1).buf } else { mkn(2).buf }; print(ln({ let v = w; v }), ln(w)); }",
        "pub fn main() { let w = { mkn(1) }.buf; print(ln({ let v = w; v }) + ln(w)); }",
        "pub fn main() { let w = { mkn(1) }.buf; let t = Two { a: ln({ let v = w; v }), b: ln(w) }; print(t.a + t.b); }",
        "pub fn main() { let w = { mkn(1) }.buf; if ln({ let v = w; v }) > 0 { print(ln(w)); } else { print(0); } }",
        "pub fn main() { let w = { mkn(1) }.buf; print(match Some(ln({ let v = w; v })) { Some(n) => n + ln(w), None => 0 }); }",
        "pub fn main() { let w = { mkn(1) }.buf; var i = 0; while i < 1 && ln({ let v = w; v }) > 0 { print(ln(w)); i = i + 1; } }",
        "fn tail_pair(): Int { let w = { mkn(1) }.buf; pair({ let v = w; v }, w) }\npub fn main() { print(tail_pair()); }",
        // Combination: an earlier lent copy `v` read in a later arg while an inner block copies `w`.
        "pub fn main() { let w = { mkn(1) }.buf; let v = w; print(ln({ let z = w; z }), ln(v)); }",
    ] {
        b1800_both_ok(&format!("{CF_HEAD}{pair}{two}{src}"));
    }
}

#[test]
fn b1800_x01_block_field_tails_naming_inner_call_result_binding() {
    // x01: block-field tails naming an inner call-result binding, and mixed binding + call-field when binding is not read later.
    let rn = "unique type RN { r: R, k: Int }\nfn mkrn(i: Int): RN { RN { r: R { buf: bytes_new(4 + i) }, k: i } }\n";
    for src in [
        "pub fn main() { let f = { let t = mkn(1); t }.buf; let v = f; print(ln(v), ln(f)); }",
        "pub fn main() { let f = { let t = mkn(1); let g = t; g }.buf; let v = f; print(ln(v), ln(f)); }",
        "pub fn main() { let c = 1; let f = (if c > 0 { let t = mkn(1); t } else { mkn(2) }).buf; let v = f; print(ln(v), ln(f)); }",
        "pub fn main() { let f = { let t = mkrn(1).r; t }.buf; let v = f; print(ln(v), ln(f)); }",
        "pub fn main() { let f = { let t = mkrn(1).r; t.buf }; let v = f; print(ln(v), ln(f)); }",
        "pub fn main() { let f = { let t = mkn(1); t }.buf; let v = f; let z = f; print(ln(v)); }",
        "pub fn main() { let f = { let t = mkn(1); t }.buf; print(ln({ let v = f; v }), ln(f)); }",
        "pub fn main() { let t = mkn(3).buf; let c = 1; let u = if c > 0 { t } else { mkn(1).buf }; let v = u; print(ln(v), ln(u)); }",
    ] {
        b1800_both_ok(&format!("{CF_HEAD}{rn}{src}"));
    }
}

#[test]
fn b1800_pins_unsound_and_real_moved_source_reads_stay_rejected() {
    // 1. Copy whose source is read later AND leaves the owner's block (a11/a24): R-VAR-4 must still refuse it.
    let escape = format!("{CF_HEAD}pub fn main() {{ let r = {{ let t = mkn(1).buf; let c = t; print(ln(t)); c }}; print(ln(r)); }}");
    let (_, m_esc) = lower_fe_517(&escape);
    let errs_esc = crate::mir_verify::verify(&m_esc);
    assert!(errs_esc.iter().any(|e| e.contains("(R-VAR-4)")), "expected R-VAR-4: {:?}", errs_esc);

    // 2. Mixed tail of a call-result field binding + a call-result field with the binding read later (a18): must stay refused.
    let mixed_read = format!("{CF_HEAD}pub fn main() {{ let f = mkn(1).buf; let c = 1; let w = if c > 0 {{ f }} else {{ mkn(3).buf }}; print(ln(w), ln(f)); }}");
    let (_, m_mix) = lower_fe_517(&mixed_read);
    let errs_mix = crate::mir_verify::verify(&m_mix);
    assert!(errs_mix.iter().any(|e| e.contains("use of moved local") && e.contains("(f)")), "expected moved f: {:?}", errs_mix);

    // 3. A block naming an inner owned non-field binding without `.buf` still moves its copy.
    let owned_blk = format!("{CF_HEAD}pub fn main() {{ let t = {{ let f = mkn(1); f }}; let u = t; print(ln(u.buf)); }}");
    let m_own = lower_src(&owned_blk);
    assert_eq!(crate::mir_verify::verify(&m_own), Vec::<String>::new());
    let text = fn_text(&crate::mir_dump::dump(&m_own), "main");
    let main_fn = m_own.fns.iter().find(|x| x.name == "main").expect("main");
    let t_id = main_fn.locals.iter().position(|l| l.user && l.name == "t").expect("t");
    assert_eq!(count_operand(&text, &format!("move _{t_id}")), 1, "{text}");

    // 4. Inner shadowing of an earlier view does not suppress moving when the outer source is dead.
    b1800_both_ok(&format!("{CF_HEAD}pub fn main() {{ let w = {{ mkn(1) }}.buf; let v = w; let v = mkn(2).buf; let z = w; let d = z; print(ln(v), ln(d), ln(z)); }}"));

    // 5. A field of an inner lent copy of a block-local call-result field binding must NOT be promoted to CallField (still R-VAR-4 when escaping).
    let rn = "unique type RN { r: R, k: Int }\nfn mkrn(i: Int): RN { RN { r: R { buf: bytes_new(4 + i) }, k: i } }\n";
    let inner_lent = format!("{CF_HEAD}{rn}pub fn main() {{ let w = {{ let f = mkrn(1).r; let g = f; print(ln(f.buf)); g.buf }}; print(ln(w)); }}");
    let (_, m_il) = lower_fe_517(&inner_lent);
    let errs_il = crate::mir_verify::verify(&m_il);
    assert!(errs_il.iter().any(|e| e.contains("(R-VAR-4)")), "expected R-VAR-4: {:?}", errs_il);
}

// ---- B-2224: block-local call-result field owner passed to a `borrow`-returning call, and mixed borrow/kept counted node joins (q04) ----

#[test]
fn b2224_c911_39_borrow_ret_call_of_block_call_owned() {
    let head = format!(
        "{B1701_HEAD}\
         unique type W {{ b: Bytes, c: Int }}\n\
         unique type Hd {{ a: Bytes, w: W }}\n\
         fn mkh(i: Int): Hd {{ var b = bytes_new(3); bytes_set(b, 1, 9); var wb = bytes_new(7); bytes_set(wb, 1, 5); Hd {{ a: b, w: W {{ b: wb, c: 1 }} }} }}\n\
         fn idb(b: borrow[b] Bytes): borrow[b] Bytes {{ b }}\n\
         fn idw(w: borrow[w] W): borrow[w] W {{ w }}\n\
         fn peek(b: borrow Bytes): Int {{ bytes_len(b) + widen(bytes_get(b, 1)) }}\n\
         fn pw(w: borrow W): Int {{ bytes_len(w.b) + widen(bytes_get(w.b, 1)) }}\n"
    );
    // Exact c911_39 shape (without unused Vec helpers) and siblings (nested block, alias move, chained borrow call, record field, while cond, with, arena).
    for src in [
        "fn f(i: Int): Result[ErrB, Int] { let h = { let b = mkr(i + 2).buf; idb(b) }; Ok(peek(h)) }\n\
         pub fn main() { var i = 0; var t = 0; while i < 5 { t = t + match f(i) { Ok(v) => v, Err(_) => 100 }; i = i + 1; } print(t); }",
        "fn f(i: Int): Result[ErrB, Int] { let h = { let b = mkr(i + 2).buf; { let c = idb(b); c } }; let k = mi(i)?; Ok(k + peek(h)) }\n\
         pub fn main() { var i = 0; var t = 0; while i < 5 { t = t + match f(i) { Ok(v) => v, Err(_) => 100 }; i = i + 1; } print(t); }",
        "pub fn main() { let h = { let b = mkr(3).buf; let c = b; idb(c) }; print(peek(h)); }",
        "pub fn main() { let h = { let b = mkr(3).buf; idb(idb(b)) }; print(peek(h)); }",
        "pub fn main() { let h = { let w = mkh(1).w; idw(w) }; print(pw(h)); }",
        "pub fn main() { let h = { let w = mkh(1).w; idw(w).b }; print(peek(h)); }",
        "pub fn main() { print(peek({ let b = mkr(3).buf; idb(b) })); }",
        "pub fn main() { var i = 0; var s = 0; while peek({ let b = mkr(i + 2).buf; idb(b) }) > 0 && i < 4 { s = s + 1; i = i + 1; } print(s); }",
        "fn f(i: Int): Result[ErrB, Int] { let h = { with d = mkd(i)? { let q = mkq(i + 1); let t = q?.buf; idb(t) } }; Ok(peek(h)) }\n\
         pub fn main() { var i = 0; var t = 0; while i < 6 { t = t + match f(i) { Ok(v) => v, Err(_) => 100 }; i = i + 1; } print(t); }",
        "pub fn main() { let h = arena a budget 1000 { let b = mkr(3).buf; idb(b) }; print(peek(h)); }",
    ] {
        b1701_ok(&format!("{head}{src}"));
    }
}

#[test]
fn b2224_q04_mixed_borrow_and_kept_counted_node_join() {
    let head = "unique type Nd { r: Result[ConvertError, Bytes], next: Option[Nd] }\n\
                unique type Hn { n: Nd, a: Bytes, o: Option[Bytes] }\n\
                fn mkhn(i: Int): Hn { Hn { n: Nd { r: Ok(bytes_new(3)), next: None }, a: bytes_new(2), o: Some(bytes_new(4)) } }\n\
                fn mknd(i: Int): Nd { Nd { r: Ok(bytes_new(3)), next: None } }\n";
    // Exact q04 shape from 923y-REVIEW.md: PlaceField borrow `y` mixed with kept `z` in `if`, copied to `u2`, tag test after another call.
    b2165_fe_ok(&format!(
        "{head}pub fn main() {{ var i = 0; var t = 0; while i < 6 {{ let h = mkhn(i); let y = h.n; let z = {{ let x = mkhn(i).n; x }}; let u = if i % 2 == 0 {{ y }} else {{ z }}; let u2 = u; let _ = mknd(i); if u2.r is Ok(_) {{ t = t + 1; }} i = i + 1; }} print(t); }}"
    ));
    // Reversed arms (`z` first), `match` join, and direct call-result field (`mkhn(i).n`) on the owned arm.
    let khead = "unique type Nd { r: Result[ConvertError, Bytes], k: Int, next: Option[Nd] }\n\
                 unique type Hn { n: Nd, a: Bytes, o: Option[Bytes] }\n\
                 fn mkhn(i: Int): Hn { Hn { n: Nd { r: Ok(bytes_new(3)), k: i, next: None }, a: bytes_new(2), o: Some(bytes_new(4)) } }\n\
                 fn peek_k(n: borrow Nd): Int { n.k }\n";
    for src in [
        "pub fn main() { var i = 0; var t = 0; while i < 6 { let h = mkhn(i); let y = h.n; let z = { let x = mkhn(i).n; x }; let u = if i % 2 == 0 { z } else { y }; let u2 = u; t = t + peek_k(u2); i = i + 1; } print(t); }",
        "pub fn main() { var i = 0; var t = 0; while i < 6 { let h = mkhn(i); let y = h.n; let z = { let x = mkhn(i).n; x }; let u = match i % 2 { 0 => y, _ => z }; let u2 = u; t = t + peek_k(u2); i = i + 1; } print(t); }",
        "pub fn main() { var i = 0; var t = 0; while i < 6 { let h = mkhn(i); let y = h.n; let u = if i % 2 == 0 { y } else { mkhn(i).n }; t = t + peek_k(u); i = i + 1; } print(t); }",
    ] {
        b2165_fe_ok(&format!("{khead}{src}"));
    }
    // Real Counted node (non-unique) mixing a borrow arm (`borrow Nd`) and an owned arm (`Nd`), including `match` and `z`/`y0` read later.
    let counted_head = "struct Nd { k: Int, next: Option[Nd] }\n\
                        unique type Hn { n: Nd, a: Bytes }\n\
                        fn mkhn(i: Int): Hn { Hn { n: Nd { k: i, next: None }, a: bytes_new(2) } }\n";
    b2165_fe_ok(&format!(
        "{counted_head}pub fn main() {{ var i = 0; var t = 0; while i < 6 {{ let h = mkhn(i); let y = h.n; let z = {{ let x = mkhn(i).n; x }}; let u = if i % 2 == 0 {{ y }} else {{ z }}; if u.k >= 0 && z.k >= 0 {{ t = t + 1; }} i = i + 1; }} print(t); }}"
    ));
    b2165_fe_ok(&format!(
        "{counted_head}pub fn main() {{ var i = 0; var t = 0; while i < 6 {{ let h = mkhn(i); let y = h.n; let z = {{ let x = mkhn(i).n; x }}; let u = match i % 2 {{ 0 => z, _ => y }}; if u.k >= 0 && z.k >= 0 {{ t = t + 1; }} i = i + 1; }} print(t); }}"
    ));
    b2165_fe_ok(&format!(
        "{counted_head}pub fn main() {{ var i = 0; var t = 0; while i < 6 {{ let y0 = mkhn(i).n; let y = y0; let z = {{ let x = mkhn(i).n; x }}; let u = if i % 2 == 0 {{ y }} else {{ z }}; if u.k >= 0 && y0.k >= 0 {{ t = t + 1; }} i = i + 1; }} print(t); }}"
    ));
    b1701_ok(&format!(
        "{khead}pub fn main() {{ var i = 0; var t = 0; while i < 6 {{ let h = mkhn(i); let y = h.n; let z = {{ let x = mkhn(i).n; x }}; let u = if i % 2 == 0 {{ y }} else {{ z }}; let u2 = u; t = t + peek_k(u2); i = i + 1; }} print(t); }}"
    ));
}

// ---- B-2205: residual shapes of lane 895 (s03 across suspension, xret/vret owned return) ----

#[test]
fn b2205_s03_view_across_suspension_is_lent_and_dropped() {
    let head = "unique type R { buf: Bytes }\n\
                fn mkr(i: Int): R { var b = bytes_new(4 + i); bytes_set(b, 1, 7); R { buf: b } }\n\
                fn at(b: borrow Bytes): Int { widen(bytes_get(b, 1)) + bytes_len(b) }\n\
                fn keepR(r: borrow R): borrow[r] R { r }\n";
    let src_join = format!(
        "{head}\
         fn worker(rx: Receiver[Int], c: Int): Int with Suspend {{\n\
             let r = mkr(c);\n\
             let x = keepR(if c > 0 {{ r }} else {{ r }});\n\
             let v = recv(rx);\n\
             at(x.buf) + v\n\
         }}\n\
         pub fn main() with Spawn, Suspend {{\n\
             let (tx, rx) = channel(1, Block);\n\
             let h = spawn worker(rx, 1);\n\
             yield();\n\
             cancel(h);\n\
             yield();\n\
             discard tx;\n\
             print(0);\n\
         }}"
    );
    let src_blk = format!(
        "{head}\
         fn worker(rx: Receiver[Int], c: Int): Int with Suspend {{\n\
             let x = keepR({{ let r = mkr(c); r }});\n\
             let v = recv(rx);\n\
             at(x.buf) + v\n\
         }}\n\
         pub fn main() with Spawn, Suspend {{\n\
             let (tx, rx) = channel(1, Block);\n\
             let h = spawn worker(rx, 1);\n\
             discard send(tx, 5);\n\
             print(h.join());\n\
         }}"
    );
    for src in [&src_join, &src_blk] {
        let m = lower_src(src);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
        let args = call_first_args(&m, "worker", "keepR");
        assert_eq!(args.len(), 1, "one call of keepR in worker");
        let Operand::Copy(j) = args[0] else {
            panic!("s03: expected lent copy for keepR across suspension, got {:?}", args[0]);
        };
        assert_eq!(drops_of_id(&m, "worker", j), 1, "s03: lent temporary must be dropped once");
        agrees(src);
    }
}

#[test]
fn b2205_xret_and_vret_owned_return_lends_and_drops_on_all_paths() {
    let head = "unique type R { buf: Bytes }\n\
                fn mkr(i: Int): R { var b = bytes_new(4 + i); bytes_set(b, 1, 7); R { buf: b } }\n\
                fn at(b: borrow Bytes): Int { widen(bytes_get(b, 1)) + bytes_len(b) }\n\
                fn keepR(r: borrow R): borrow[r] R { r }\n\
                fn keepR2(r: borrow R, k: Int): borrow[r] R { r }\n\
                unique enum AppError { Bad }\n\
                impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n";
    let cases = [
        (
            "xret_own",
            "keepR2",
            format!("{head}fn f(c: Int): Bytes {{ var t = 0; t = t + at(keepR2({{ let r = mkr(c); r }}, if c > 7 {{ return bytes_new(0); }} else {{ 2 }}).buf); bytes_new(t) }}\n\
                     pub fn main() {{ print(bytes_len(f(1))); print(bytes_len(f(9))); }}"),
        ),
        (
            "xret_res",
            "keepR2",
            format!("{head}fn f(c: Int): Result[AppError, Int] {{ var t = 0; t = t + at(keepR2({{ let r = mkr(c); r }}, if c > 7 {{ return Ok(0); }} else {{ 2 }}).buf); Ok(t) }}\n\
                     pub fn main() {{ match f(1) {{ Ok(v) => print(v), Err(_) => print(0 - 1) }} match f(9) {{ Ok(v) => print(v), Err(_) => print(0 - 1) }} }}"),
        ),
        (
            "vret_own",
            "keepR",
            format!("{head}fn f(c: Int): Bytes {{ var t = 0; let x = keepR({{ let r = mkr(c); r }}); if c > 7 {{ return bytes_new(t); }} t = t + at(x.buf); bytes_new(t) }}\n\
                     pub fn main() {{ print(bytes_len(f(1))); print(bytes_len(f(9))); }}"),
        ),
        (
            "vret_res",
            "keepR",
            format!("{head}fn f(c: Int): Result[AppError, Int] {{ var t = 0; let x = keepR({{ let r = mkr(c); r }}); if c > 7 {{ return Ok(t); }} t = t + at(x.buf); Ok(t) }}\n\
                     pub fn main() {{ match f(1) {{ Ok(v) => print(v), Err(_) => print(0 - 1) }} match f(9) {{ Ok(v) => print(v), Err(_) => print(0 - 1) }} }}"),
        ),
    ];
    for (label, callee, src) in &cases {
        let m = lower_src(src);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{label}");
        let args = call_first_args(&m, "f", callee);
        assert_eq!(args.len(), 1, "{label}: one call of {callee}");
        let Operand::Copy(j) = args[0] else {
            panic!("{label}: expected lent copy for {callee}, got {:?}", args[0]);
        };
        assert!(drops_of_id(&m, "f", j) >= 2, "{label}: expected >= 2 drops (return + normal path), got {}", drops_of_id(&m, "f", j));
        b1701_ok(src);
    }
}

#[test]
fn b2205_inflight_call_across_suspend_still_fails_verify() {
    let src = "unique type R { buf: Bytes }\n\
               fn mkr(i: Int): R { var b = bytes_new(4 + i); bytes_set(b, 1, 7); R { buf: b } }\n\
               fn at(b: borrow Bytes): Int { widen(bytes_get(b, 1)) + bytes_len(b) }\n\
               fn keepR2(r: borrow R, k: Int): borrow[r] R { r }\n\
               fn worker(rx: Receiver[Int], c: Int): Int with Suspend {\n\
                   let r = mkr(c);\n\
                   at(keepR2(if c > 0 { r } else { r }, recv(rx)).buf)\n\
               }\n\
               pub fn main() with Spawn, Suspend { print(0); }";
    let fe = crate::front_end(src);
    assert!(matches!(&fe, Err(errs) if errs.iter().any(|e| e.contains("E0119"))), "{:?}", fe);
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("is live across the suspension")), "expected E0119 backstop error, got {errs:?}");
}

#[test]
fn b2143_call_pin_temps_dropped_on_early_exit_and_tail_call() {
    let head = "enum ErrP { Bad }\nimpl Error for ErrP { code: \"E_P\", retryable: false, personal: false }\n";
    // 1. Early-exit `?` in a later argument after a Counted pin temp for `s`.
    let try_src = format!(
        "{head}fn eat(a: Str, b: Int): Result[ErrP, Int] {{ Ok(len(a) + b) }}\n\
         fn step(s: var Str, fail: Bool): Result[ErrP, Int] {{ s = \"mutated\"; if fail {{ Err(ErrP::Bad) }} else {{ Ok(1) }} }}\n\
         fn f(fail: Bool): Result[ErrP, Int] {{ var s = \"hello\"; eat(s, step(s, fail)?) }}\n\
         pub fn main() {{ match f(true) {{ Ok(v) => print(v), Err(_) => print(0 - 1) }} match f(false) {{ Ok(v) => print(v), Err(_) => print(0 - 2) }} }}"
    );
    let m_try = lower_src(&try_src);
    assert_eq!(crate::mir_verify::verify(&m_try), Vec::<String>::new());
    let f_try = m_try.fns.iter().find(|f| f.name == "f").expect("f");
    let eat_pin = match call_first_args(&m_try, "f", "eat")[0] {
        Operand::Copy(l) => l,
        ref o => panic!("expected pin copy for eat arg 0, got {:?}", o),
    };
    assert!(!f_try.locals[eat_pin].user && f_try.locals[eat_pin].class == Class::Counted, "pin temp must be Counted");
    let try_drops: usize = f_try.blocks.iter().map(|b| b.stmts.iter().filter(|s| s.kind == StmtKind::Drop(eat_pin)).count()).sum();
    assert!(try_drops >= 2, "expected pin temp _{} dropped on both ? early-exit and normal path, got {} drops:\n{}", eat_pin, try_drops, crate::mir_dump::dump(&m_try));
    b1701_ok(&try_src);

    // 2. Early-exit `return` in a later argument after a Counted pin temp for `s`.
    let ret_src = "fn eat(a: Str, b: Int): Int { len(a) + b }\n\
         fn f(flag: Bool): Int { var s = \"hello\"; eat(s, { if flag { s = \"mut\"; return 9; } s = \"other\"; 2 }) }\n\
         pub fn main() { print(f(true)); print(f(false)); }";
    let m_ret = lower_src(ret_src);
    assert_eq!(crate::mir_verify::verify(&m_ret), Vec::<String>::new());
    let f_ret = m_ret.fns.iter().find(|f| f.name == "f").expect("f");
    let ret_pin = match call_first_args(&m_ret, "f", "eat")[0] {
        Operand::Copy(l) => l,
        ref o => panic!("expected pin copy for eat arg 0, got {:?}", o),
    };
    let ret_drops: usize = f_ret.blocks.iter().map(|b| b.stmts.iter().filter(|s| s.kind == StmtKind::Drop(ret_pin)).count()).sum();
    assert!(ret_drops >= 2, "expected pin temp _{} dropped on both return early-exit and normal path, got {} drops:\n{}", ret_pin, ret_drops, crate::mir_dump::dump(&m_ret));
    b1701_ok(ret_src);

    // 3. Tail call (`tail: true`) whose first argument is a Counted pin temp for `s`
    // (lowered via `lower_unchecked` since `tailcall` admits `rec_pin(s, ...)` without `var` decls).
    let tail_src = "fn rec_pin(s: Str, n: Int): Int {\n\
         if n <= 0 { len(s) } else { rec_pin(s, { s = \"mutated\"; n - 1 }) }\n\
     }\n\
     pub fn main() { print(rec_pin(\"hello\", 2)); }";
    let tail_prog = crate::parser::parse(tail_src).expect("parses");
    let tail_rep = crate::checker::check(&tail_prog);
    let (m_tail, _) = crate::mir_lower::lower(&tail_prog, &tail_rep.inferred);
    assert_eq!(crate::mir_verify::verify(&m_tail), Vec::<String>::new());
    let f_tail = m_tail.fns.iter().find(|f| f.name == "rec_pin").expect("rec_pin");
    let (tail_pin, target_bb) = f_tail
        .blocks
        .iter()
        .find_map(|b| match &b.term {
            Terminator::Call { callee, args, target, tail: true, .. } if callee == "rec_pin" => match args[0] {
                Operand::Copy(l) => Some((l, *target)),
                _ => None,
            },
            _ => None,
        })
        .expect("tail call to rec_pin with pinned arg 0");
    assert!(
        f_tail.blocks[target_bb].stmts.iter().any(|s| s.kind == StmtKind::Drop(tail_pin)),
        "expected Drop(_{}) in tail-call post block bb{}:\n{}",
        tail_pin,
        target_bb,
        crate::mir_dump::dump(&m_tail)
    );
}

#[test]
fn b2167_borrow_returning_call_non_first_arg_is_alias_with_no_drop() {
    let src = "unique type R { buf: Bytes }\n\
         fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
         fn pick(k: Int, r: borrow R): borrow[r] R { r }\n\
         fn pick3(a: Int, b: Int, r: borrow R): borrow[r] R { r }\n\
         fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
         fn via_second(): Int {\n\
             let x = mkr(1);\n\
             let v = { let w = pick(7, x); w.buf };\n\
             ln(v)\n\
         }\n\
         fn via_third_chained(): Int {\n\
             let x = mkr(2);\n\
             let v = { let w = pick3(1, 2, x); let z = pick(3, w); z.buf };\n\
             ln(v)\n\
         }\n\
         fn via_mixed_alias(c: Bool): Int {\n\
             let x = mkr(3);\n\
             let v = { let w = pick(7, x); if c { mkr(4).buf } else { w.buf } };\n\
             ln(v)\n\
         }\n\
         fn via_place_borrow_chain(c: Bool): Int {\n\
             let x = mkr(3);\n\
             let b = { let w = pick(7, x); w.buf };\n\
             let u = if c { mkr(4).buf } else { b };\n\
             ln(u)\n\
         }\n\
         pub fn main() { print(via_second()); print(via_third_chained()); print(via_mixed_alias(true)); print(via_mixed_alias(false)); print(via_place_borrow_chain(true)); print(via_place_borrow_chain(false)); }";
    let m = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    for fname in ["via_second", "via_third_chained"] {
        assert_eq!(class_of_local(&m, fname, "v"), Class::Borrow, "{fname}: v must be Class::Borrow");
        let f = m.fns.iter().find(|f| f.name == fname).expect(fname);
        let v_id = f.locals.iter().position(|l| l.user && l.name == "v").expect("v");
        let v_drops: usize = f.blocks.iter().map(|b| b.stmts.iter().filter(|s| s.kind == StmtKind::Drop(v_id)).count()).sum();
        assert_eq!(v_drops, 0, "{fname}: borrow alias v must have 0 drops in MIR:\n{}", crate::mir_dump::dump(&m));
    }
    assert_eq!(class_of_local(&m, "via_mixed_alias", "v"), Class::Unique, "via_mixed_alias: Bind::Alias makes MixedField match so v is Unique and dropped:\n{}", crate::mir_dump::dump(&m));
    assert_eq!(class_of_local(&m, "via_place_borrow_chain", "u"), Class::Unique, "via_place_borrow_chain: b in place_borrows makes MixedField match so u is Unique and dropped:\n{}", crate::mir_dump::dump(&m));
    b1701_ok(src);
}





