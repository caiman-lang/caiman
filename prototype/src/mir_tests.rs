//! Unit tests of the MIR layer (lane 017): facts, lowering shapes, the verifier on corrupted programs, and the executor
//! on small programs against the AST interpreter.

use crate::mir::*;
use crate::mir_hir::RangeFact;

fn lower_src(src: &str) -> (crate::parser::Program, MirProgram) {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    (prog, m)
}

fn func<'a>(m: &'a MirProgram, name: &str) -> &'a MirFn {
    m.fns.iter().find(|f| f.name == name).expect("function exists")
}

const OWNED: &str = "fn take(b: unique Bytes) { discard bytes_len(b); }\npub fn main() { let b = bytes_new(4); let c = bytes_new(2); take(b); print(bytes_len(c)) }";

#[test]
fn lowered_programs_verify_and_owned_locals_get_drops() {
    let (_p, m) = lower_src(OWNED);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let main = func(&m, "main");
    let c = main.locals.iter().position(|l| l.name == "c").expect("local c");
    assert_eq!(main.locals[c].class, Class::Unique);
    assert!(main.blocks.iter().any(|b| b.stmts.iter().any(|s| s.kind == StmtKind::Drop(c))), "c is dropped at scope exit");
}

#[test]
fn the_verifier_reports_a_missing_drop() {
    let (_p, mut m) = lower_src(OWNED);
    let main = m.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let c = main.locals.iter().position(|l| l.name == "c").expect("local c");
    for b in &mut main.blocks {
        b.stmts.retain(|s| s.kind != StmtKind::Drop(c));
    }
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("neither moved nor dropped") && e.contains("(c)")), "{:?}", errs);
}

#[test]
fn the_verifier_reports_a_use_after_move() {
    let (_p, mut m) = lower_src(OWNED);
    let main = m.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let b = main.locals.iter().position(|l| l.name == "b").expect("local b");
    // `take(move b)` ends a block with a call: read `b` again at the start of its target.
    let target = main
        .blocks
        .iter()
        .find_map(|bl| match &bl.term {
            Terminator::Call { callee, args, target, .. } if callee == "take" && args.contains(&Operand::Move(b)) => Some(*target),
            _ => None,
        })
        .expect("the call that moves b");
    let tmp = main.locals.len();
    main.locals.push(Local { name: String::new(), ty: None, class: Class::Unknown, user: false });
    main.blocks[target].stmts.insert(0, Stmt { kind: StmtKind::Assign(tmp, Rvalue::Use(Operand::Copy(b))), line: 1, ticks: 0 });
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("use of moved local") && e.contains("(b)")), "{:?}", errs);
}

#[test]
fn the_verifier_reports_malformed_graphs() {
    let (_p, mut m) = lower_src("pub fn main() { print(1) }");
    m.fns[0].blocks[0].term = Terminator::Goto(99);
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("bb99 does not exist")), "{:?}", errs);
    let (_p, mut m) = lower_src("fn f(x: Int): Int { x }\npub fn main() { print(f(1)) }");
    for b in &mut m.fns[1].blocks {
        if let Terminator::Call { args, .. } = &mut b.term {
            args.clear();
        }
    }
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("takes 1 argument")), "{:?}", errs);
}

#[test]
fn suspend_points_are_explicit_edges_and_calls_are_terminators() {
    let (_p, m) = lower_src(
        "fn work(ch: Channel[Int]) with Suspend { discard send(ch, 1); yield() }\npub fn main() with Spawn, Suspend { let ch = channel(1, Block); let h = spawn work(ch); let v = recv(ch); print(v); print(h.join()); work(ch) }",
    );
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let kinds = |f: &MirFn| -> Vec<SuspendKind> {
        f.blocks
            .iter()
            .filter_map(|b| match &b.term {
                Terminator::Suspend { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    };
    assert_eq!(kinds(func(&m, "work")), vec![SuspendKind::Send, SuspendKind::Yield]);
    assert_eq!(kinds(func(&m, "main")), vec![SuspendKind::Recv, SuspendKind::Join]);
    let user_calls = func(&m, "main").blocks.iter().filter(|b| matches!(&b.term, Terminator::Call { callee, .. } if callee == "work")).count();
    assert_eq!(user_calls, 1);
    assert!(func(&m, "work").facts.may_suspend);
}

#[test]
fn facts_record_effects_callees_and_range_facts() {
    let (_p, m) = lower_src(
        "fn sum(b: Bytes): Int { var i = 0; var t = 0; while i < bytes_len(b) { t = t + bytes_get(b, i); i = i + 1; } t }\npub fn main() { print(sum(bytes_new(3))) }",
    );
    let f = func(&m, "sum");
    assert!(f.facts.effects_inferred);
    assert!(f.facts.ranges.iter().any(|r| matches!(r, RangeFact::LoopBound { var, bound, .. } if var == "i" && bound == "bytes_len(b)")), "{:?}", f.facts.ranges);
    assert!(f.facts.ranges.iter().any(|r| matches!(r, RangeFact::ByteIndex { buf, index, .. } if buf == "b" && index == "i")), "{:?}", f.facts.ranges);
    assert!(f.facts.ranges.iter().any(|r| matches!(r, RangeFact::IntOp { rhs: Some(1), .. })));
    assert_eq!(func(&m, "main").facts.callees, vec![0]);
    assert!(f.facts.typed > f.facts.untyped, "{} typed, {} untyped", f.facts.typed, f.facts.untyped);
}

#[test]
fn a_resource_local_is_classed_and_closed_before_its_drop() {
    let src = "resource type Link closes AppError { fd: Int, on_unwind(self) deadline 5 { discard self.close(); } }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\npub fn main() { let c = Link{fd: 3}; discard c.close(); }";
    let (_p, m) = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let main = func(&m, "main");
    let c = main.locals.iter().position(|l| l.name == "c").expect("c");
    assert_eq!(main.locals[c].class, Class::Resource);
}

fn same_run(src: &str) {
    let (prog, m) = lower_src(src);
    let a = crate::interp::run(&prog);
    let b = crate::interp::run_mir(&prog, &m, None, Vec::new());
    assert_eq!(a.trace, b.trace);
    assert_eq!(a.error, b.error);
    assert_eq!(a.ops, b.ops, "operations executed");
}

#[test]
fn executor_agrees_on_small_programs() {
    same_run("pub fn main() { var i = 0; while i < 5 { if i == 3 { break; } print(i); i = i + 1; } print(i) }");
    same_run("enum Shape { Circle(Int), Square(Int), Dot }\nfn area(s: Shape): Int { match s { Shape::Circle(r) => r * r * 3, Shape::Square(w) => w * w, Shape::Dot => 0 } }\npub fn main() { print(area(Shape::Circle(2)), area(Shape::Square(3)), area(Shape::Dot)) }");
    same_run("fn f(x: Int): Result[AppError, Int] { if x > 1 { Ok(x) } else { Err(AppError{code: x}) } }\nstruct AppError { code: Int }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\nfn g(x: Int): Result[AppError, Int] { let v = f(x)?; Ok(v + 1) }\npub fn main() { print(g(0)); print(g(5)) }");
    same_run("pub fn main() { print(1 / 0) }");
}

// ----- Lane 026: placeholder shapes, use before init, owned temporaries -----

/// Lowers a program the checker may reject: the four placeholder shapes (017-MIR.md section 3, item 8) are exactly the ones
/// the checker excludes, so they are only reachable this way.
fn lower_unchecked(src: &str) -> MirProgram {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    crate::mir_lower::lower(&prog, &rep.inferred).0
}

#[test]
fn the_four_placeholder_shapes_are_verifier_errors() {
    let shapes = [
        ("retry of a non-name", "idempotent fn f(): Int { 1 }\npub fn main() { print(retry(1)) }", "retry of something other than a function name"),
        ("in-place builtin on a non-variable buffer", "pub fn main() { bytes_set(bytes_new(4), 0, 1) }", "on a buffer that is not a variable"),
        ("Cell.set on a non-path receiver", "fn make(): Int { 3 }\npub fn main() { make().set(1) }", "`Cell.set` on a receiver that is not a field path"),
        ("an unknown method", "pub fn main() { let x = 3; x.frob() }", "method `frob` is not lowered"),
    ];
    for (what, src, msg) in shapes {
        let m = lower_unchecked(src);
        let errs = crate::mir_verify::verify(&m);
        assert!(errs.iter().any(|e| e.contains("invalid rvalue") && e.contains(msg)), "{}: {:?}", what, errs);
    }
}

#[test]
fn a_clone_method_is_still_lowered() {
    let m = lower_unchecked("struct P { a: Int }\npub fn main() { let p = P { a: 1 }; let q = p.clone(); print(q.a) }");
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
}

#[test]
fn the_executor_stops_on_an_invalid_rvalue() {
    let prog = crate::parser::parse("pub fn main() { let x = 3; x.frob(); print(1) }").expect("parses");
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let out = crate::interp::run_mir(&prog, &m, None, Vec::new());
    assert!(out.error.as_deref().is_some_and(|e| e.contains("invalid MIR")), "{:?}", out.error);
    assert!(!out.trace.iter().any(|l| l.contains("prints")), "{:?}", out.trace);
}

#[test]
fn the_verifier_reports_a_read_before_initialisation() {
    let (_p, mut m) = lower_src(OWNED);
    let main = m.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let c = main.locals.iter().position(|l| l.name == "c").expect("local c");
    let tmp = main.locals.len();
    main.locals.push(Local { name: String::new(), ty: None, class: Class::Unknown, user: false });
    main.blocks[0].stmts.insert(0, Stmt { kind: StmtKind::Assign(tmp, Rvalue::Use(Operand::Copy(c))), line: 1, ticks: 0 });
    let errs = crate::mir_verify::verify(&m);
    assert!(errs.iter().any(|e| e.contains("before it is initialised") && e.contains("(c)")), "{:?}", errs);
}

#[test]
fn an_owned_temporary_is_followed_by_the_ownership_check() {
    // `take(bytes_new(4))`: the buffer lives in a temporary that the call moves. Reading it instead of moving it leaves
    // it owned at the return, and a second use after the move is reported.
    let (_p, m) = lower_src("fn take(b: unique Bytes): Int { bytes_len(b) }\npub fn main() { discard take(bytes_new(4)); }");
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    let mut copied = m.clone();
    let main = copied.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let mut changed = false;
    for b in &mut main.blocks {
        if let Terminator::Call { callee, args, .. } = &mut b.term {
            if callee == "take" {
                if let Operand::Move(l) = args[0].clone() {
                    assert!(!main.locals[l].user, "the argument is a temporary");
                    assert!(main.locals[l].class.owned(), "and it is classed as owned: {:?}", main.locals[l].class);
                    args[0] = Operand::Copy(l);
                    changed = true;
                }
            }
        }
    }
    assert!(changed);
    let errs = crate::mir_verify::verify(&copied);
    assert!(errs.iter().any(|e| e.contains("neither moved nor dropped")), "{:?}", errs);
}

/// The front end as `main.rs` runs it, down to the monomorphized program (lane 035 S3: dispatch matches are generated).
fn lower_mono(src: &str) -> MirProgram {
    let mut prog = crate::parser::parse(src).expect("parses");
    crate::mono::insert_coercions(&mut prog);
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (errs, _lint, _rets) = crate::types::check_infer(&prog, &rep.inferred);
    assert!(errs.is_empty(), "{:?}", errs);
    crate::mono::monomorphize(&mut prog);
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    crate::mir_lower::lower(&prog, &rep.inferred).0
}

#[test]
fn a_dispatch_that_lends_a_unique_dyn_borrows_it() {
    // `area` borrows the unique value: two calls verify (the dispatch match does not move `u`, its payload is a borrow).
    let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nunique type Tri { base: Int, h: Int }\nimpl Shape for Tri {\n    fn area(borrow self): Int { self.base * self.h / 2 }\n}\npub fn main() { let u: unique dyn Shape = Tri{base: 4, h: 3}; print(u.area()); print(u.area()); }\n";
    let m = lower_mono(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
}

// ---- the arena guard (ARENA_SOUNDNESS_DESIGN.md section 4): a use after the block of an arena ended ----

/// Both engines on one program: the interpreter's error and the MIR executor's. `accepted` says `crate::front_end` (the CLI
/// front end) must accept the program; when `false`, `front_end` must reject it and the raw program runs to exercise the
/// runtime guard backstop. A riverflow other than main that fails does not stop the run (DECISIONS 117.284): its error is then
/// the first of `failures`.
fn guard_errors(src: &str, accepted: bool) -> (Option<String>, Option<String>) {
    let prog = match crate::front_end(src) {
        Ok((p, _)) => {
            assert!(accepted, "front_end unexpectedly accepted backstop program");
            p
        }
        Err(errs) => {
            assert!(!accepted, "front_end rejected: {:?}", errs);
            crate::parser::parse(src).expect("parses")
        }
    };
    let rep = crate::checker::check(&prog);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let a = crate::interp::run(&prog);
    let b = crate::interp::run_mir(&prog, &m, None, Vec::new());
    (a.error.or(a.failures.first().cloned()), b.error.or(b.failures.first().cloned()))
}

/// The text of the `print` lines of a trace (the trace also logs the riverflows' steps).
fn printed(trace: &[String]) -> Vec<String> {
    trace.iter().filter_map(|l| l.split_once("prints: ").map(|(_, s)| s.to_string())).collect()
}

fn assert_guard_fires(src: &str, accepted: bool) {
    let (a, b) = guard_errors(src, accepted);
    for (engine, e) in [("interpreter", a), ("MIR executor", b)] {
        let e = e.unwrap_or_else(|| panic!("{}: the run should fail", engine));
        assert!(e.ends_with(crate::interp::ARENA_CLOSED_MSG), "{}: {}", engine, e);
    }
}

const BOOM_PRELUDE: &str = "unique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom { b: b }) }\nfn f(a: arena, r: Result[Boom, Int]): Result[Boom, Int]@a { let n = r?; Ok(n) }\n";

#[test]
fn guard_normal_end_closes_the_block_for_a_buffer() {
    // R-REG-1..R-REG-3 statically reject `pick` (E0203/E0202); `accepted = false` exercises the runtime backstop on both engines.
    assert_guard_fires(
        "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn pick(x: arena, y: arena, c: Bool): Bytes@y { if c { fill(bytes_new_in(x, 8)) } else { fill(bytes_new_in(y, 8)) } }\npub fn main() {\n    arena o {\n        let b = arena i { pick(i, o, true) };\n        print(widen(bytes_get(b, 0)));\n    };\n}\n",
        false,
    );
}

#[test]
fn guard_normal_end_closes_the_block_for_a_handle() {
    assert_guard_fires("pub fn main() {\n    arena o {\n        var h = o;\n        arena i { h = i; }\n        print(bytes_len(bytes_new_in(h, 4)));\n    };\n}\n", false);
}

#[test]
fn guard_return_from_inside_the_block_closes_it() {
    // R-REG-1..R-REG-3 reject `f(o, ...)` (E0203/E0202); `accepted = false` exercises the runtime backstop.
    let src = format!(
        "{}fn g(o: arena): Result[Boom, Int]@o {{\n    arena i {{ return f(o, boom(bytes_new_in(i, 8))); }}\n}}\npub fn main() {{\n    arena o {{\n        let r = g(o);\n        match r {{ Ok(v) => print(v), Err(e) => {{ let Boom {{ b }} = e; print(widen(bytes_get(b, 0))) }} }};\n    }};\n}}\n",
        BOOM_PRELUDE
    );
    assert_guard_fires(&src, false);
}

#[test]
fn guard_question_mark_leaving_the_block_closes_it() {
    // R-REG-1..R-REG-3 reject `f(o, ...)` (E0203/E0202); `accepted = false` exercises the runtime backstop.
    let src = format!(
        "{}fn g(o: arena): Result[Boom, Int]@o {{\n    arena i {{ let n = f(o, boom(bytes_new_in(i, 8)))?; Ok(n) }}\n}}\npub fn main() {{\n    arena o {{\n        let r = g(o);\n        match r {{ Ok(v) => print(v), Err(e) => {{ let Boom {{ b }} = e; print(widen(bytes_get(b, 0))) }} }};\n    }};\n}}\n",
        BOOM_PRELUDE
    );
    assert_guard_fires(&src, false);
}

#[test]
fn guard_question_mark_in_a_try_block_closes_the_arena_inside_it() {
    // `?` leaves the try block, not the function: the arena opened inside the try closes there (the try's mark).
    let src = format!(
        "{}fn g(o: arena): Int {{\n    let r = try {{ arena i {{ let n = f(o, boom(bytes_new_in(i, 8)))?; Ok(n) }} }};\n    match r {{ Ok(v) => v, Err(e) => {{ let Boom {{ b }} = e; widen(bytes_get(b, 0)) }} }}\n}}\npub fn main() {{\n    arena o {{ print(g(o)); }};\n}}\n",
        BOOM_PRELUDE
    );
    assert_guard_fires(&src, false);
}

#[test]
fn guard_break_leaving_the_block_closes_it() {
    assert_guard_fires(
        "pub fn main() {\n    arena o {\n        var h = o;\n        var k = 0;\n        while k < 2 {\n            k = k + 1;\n            arena i { h = i; break; }\n        }\n        print(bytes_len(bytes_new_in(h, 4)));\n    };\n}\n",
        false,
    );
}

#[test]
fn guard_continue_leaving_the_block_closes_it() {
    assert_guard_fires(
        "pub fn main() {\n    arena o {\n        var h = o;\n        var k = 0;\n        while k < 2 {\n            k = k + 1;\n            arena i { h = i; continue; }\n        }\n        print(bytes_len(bytes_new_in(h, 4)));\n    };\n}\n",
        false,
    );
}

#[test]
fn guard_a_closed_handle_is_refused_by_new_in() {
    assert_guard_fires(
        "struct Node { x: Int }\npub fn main() {\n    arena o {\n        var h = o;\n        arena i { h = i; }\n        let n = Node.new_in(h, x: 1);\n        print(n.x);\n    };\n}\n",
        false,
    );
}

#[test]
fn guard_cancellation_closes_the_arena_before_on_unwind_runs() {
    // The cancelled riverflow drops its frames (R-OWN-9); the arena it was in is closed, so the on_unwind of the
    // resource that holds an arena buffer fails on the read.
    assert_guard_fires(
        "resource type Link closes AppError { buf: Bytes, on_unwind(self) deadline 50 { print(widen(bytes_get(self.buf, 0))); discard self.close(); } }\nimpl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\nfn holder(): Int with Suspend {\n    arena i {\n        let c = Link{buf: bytes_new_in(i, 8)};\n        yield();\n        print(\"holder continues\");\n        discard c.close();\n    }\n    0\n}\npub fn main() with Spawn, Suspend {\n    let h = spawn holder();\n    yield();\n    cancel(h);\n    yield();\n    print(\"main done\");\n}\n",
        false,
    );
}

#[test]
fn guard_well_formed_arena_programs_run_unchanged() {
    // A Pointer-free value returned from inside an arena block: no arena value leaves, so nothing is closed early.
    same_run("fn size(n: Int): Int {\n    arena i { let b = bytes_new_in(i, n); return bytes_len(b); }\n}\npub fn main() { print(size(16)); }\n");
    let (prog, _) = lower_src("fn size(n: Int): Int {\n    arena i { let b = bytes_new_in(i, n); return bytes_len(b); }\n}\npub fn main() { print(size(16)); }\n");
    assert_eq!(printed(&crate::interp::run(&prog).trace), vec!["16".to_string()]);
    // A break inside a loop inside the block leaves only the loop: the buffer of the block is still live after it.
    let src = "pub fn main() {\n    arena o {\n        arena i {\n            let b = bytes_new_in(i, 4);\n            var k = 0;\n            while k < 3 {\n                k = k + 1;\n                break;\n            }\n            print(bytes_get(b, 0));\n            print(bytes_len(bytes_new_in(o, 2)));\n        };\n    };\n}\n";
    same_run(src);
    let (prog, _) = lower_src(src);
    assert_eq!(printed(&crate::interp::run(&prog).trace), vec!["0".to_string(), "2".to_string()]);
    // The arena kernel of bench/kernels/k4 (its output is the same as before the guard, given a valid path arg).
    let kernel = include_str!("../../bench/kernels/k4/kernel_a.cm");
    same_run(kernel);
    let (prog, m) = lower_src(kernel);
    let args = vec!["k4_test.bin".to_string()];
    let out = crate::interp::run_args(&prog, args.clone());
    let mir_out = crate::interp::run_mir(&prog, &m, None, args);
    assert_eq!(out.trace, mir_out.trace);
    assert_eq!(out.error, mir_out.error);
    assert_eq!(out.ops, mir_out.ops, "operations executed");
    assert_eq!(out.error, None);
    assert!(out.trace.iter().any(|l| l == "chk 1 00000000000000000000"), "the output of the kernel is unchanged: {:?}", out.trace);
}

// ---- lane 113 review: mutators and ==/!= on a buffer of a closed arena (statically rejected by R-REG-1..R-REG-3; runtime backstop) ----

#[test]
fn guard_escape_m01_mutate_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_m01_mutate.cm"), false);
}

#[test]
fn guard_escape_m02_fill_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_m02_fill.cm"), false);
}

#[test]
fn guard_escape_m03_copy_src_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_m03_copy_src.cm"), false);
}

#[test]
fn guard_escape_m04_var_mutate_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_m04_var_mutate.cm"), false);
}

#[test]
fn guard_escape_n04_mutate_put_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_n04_mutate_put.cm"), false);
}

#[test]
fn guard_escape_t01_eq_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_t01_eq.cm"), false);
}

#[test]
fn guard_escape_n03_neq_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_n03_neq.cm"), false);
}

#[test]
fn guard_escape_n02_rec_eq_fires_in_both_engines() {
    assert_guard_fires(include_str!("../tests/arena_guard/escape_n02_rec_eq.cm"), false);
}

// ----- Lane 328 (B-704): `print`, `log` and `__unit` look inside a value for a Bytes of a closed arena -----

const DEEP_PRELUDE: &str = "fn fill(b: unique Bytes): unique Bytes { bytes_set(b, 0, 42); b }\nfn fill_mut(b: var Bytes) { bytes_set(b, 0, 42); }\nunique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn boom(b: unique Bytes): Result[Boom, Int] { Err(Boom { b: b }) }\nunique enum Box1 { Full(Bytes), Empty }\nunique type Pair { b: Bytes, n: Int }\nunique type ArenaPair { b: Bytes@, n: Int }\n";
const DEEP_ESC_FN: &str = "fn f(a: arena, r: Result[Boom, Int]): Result[Boom, Int]@a { let n = r?; Ok(n) }\n";

#[test]
fn guard_print_of_a_result_holding_a_closed_buffer_fires_in_both_engines() {
    // R-REG-1..R-REG-3 reject `f(o, ...)` and arena-valued Result escapes (E0203/E0202); `accepted = false` exercises the runtime backstop.
    let src = format!("{}{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ f(o, boom(fill(bytes_new_in(i, 8)))) }};\n        print(r);\n    }};\n}}\n", DEEP_PRELUDE, DEEP_ESC_FN);
    assert_guard_fires(&src, false);
}

#[test]
fn guard_print_of_a_record_holding_a_closed_buffer_fires_in_both_engines() {
    // `Pair` is `unique type` (no E0109); R-REG-2 rejects the closed-arena escape (E0202), so `accepted = false` exercises the runtime backstop.
    let src = format!("{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ Pair {{ b: fill(bytes_new_in(i, 8)), n: 1 }} }};\n        print(r);\n    }};\n}}\n", DEEP_PRELUDE);
    assert_guard_fires(&src, false);
}

#[test]
fn guard_print_of_a_variant_holding_a_closed_buffer_fires_in_both_engines() {
    // `Box1` is `unique enum` (no E0109); R-REG-2 rejects the closed-arena escape (E0202), so `accepted = false` exercises the runtime backstop.
    let src = format!("{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ Box1::Full(fill(bytes_new_in(i, 8))) }};\n        print(r);\n    }};\n}}\n", DEEP_PRELUDE);
    assert_guard_fires(&src, false);
}

#[test]
fn vec_of_bytes_is_e0111_so_no_vec_holds_a_buffer() {
    // B-1151. There is no Vec case of the print guard to test: a Vec element is plain (R-VAR-1), so the front end that both
    // engines share (`front_end`, as `caiman-proto FILE` and `--run-c` run it) answers E0111 for a Vec of a buffer, of a
    // record or variant that holds one (E0109 as well) and of an Option of one, and no program can put a closed arena
    // buffer into a Vec and print it. This test was an interpreter-only run of `Vec[Bytes]` that skipped the type check
    // (lane 328 FINDING) and said nothing about C; it now pins the rejection in its place.
    let holders = [
        "let v: Vec[Bytes] = [fill(bytes_new_in(i, 8))]; v",
        "let v: Vec[Pair] = [Pair { b: fill(bytes_new_in(i, 8)), n: 1 }]; v",
        "let v: Vec[Box1] = [Box1::Full(fill(bytes_new_in(i, 8)))]; v",
        "let v: Vec[Boom] = [Boom { b: fill(bytes_new_in(i, 8)) }]; v",
        "let v: Vec[Option[Bytes]] = [Some(fill(bytes_new_in(i, 8)))]; v",
    ];
    for body in holders {
        let src = format!("{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ {} }};\n        print(r);\n    }};\n}}\n", DEEP_PRELUDE, body);
        let errs = crate::front_end(&src).err().unwrap_or_else(|| panic!("the front end accepted: {}", body));
        assert!(errs.iter().any(|e| e.contains("E0111")), "no E0111 for `{}`: {:?}", body, errs);
    }
}

#[test]
fn guard_log_of_a_record_holding_a_closed_buffer_fires_in_both_engines() {
    let src = format!("{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ Pair {{ b: fill(bytes_new_in(i, 8)), n: 1 }} }};\n        log(r);\n    }};\n}}\n", DEEP_PRELUDE);
    assert_guard_fires(&src, false);
}

#[test]
fn guard_print_of_values_with_only_live_buffers_prints_as_before() {
    let src = format!(
        "{}pub fn main() {{\n    arena o {{\n        var ab = bytes_new_in(o, 2);\n        fill_mut(ab);\n        let ap = ArenaPair.new_in(o, b: ab, n: 1);\n        let p = Pair {{ b: fill(bytes_new(2)), n: 1 }};\n        let w = Box1::Full(fill(bytes_new(2)));\n        let e = boom(fill(bytes_new(2)));\n        print(ap);\n        print(p);\n        print(w);\n        print(e);\n    }};\n}}\n",
        DEEP_PRELUDE
    );
    let (a, b) = guard_errors(&src, true);
    assert_eq!((a, b), (None, None));
}

// ----- Lane 431 (B-1150): `disk_write` looks inside a value; `__bench`, `net_call` and `decode` stay shallow -----

/// `main` of a Disk program: builds `body` (a value) in an inner arena, reads it in the outer block and hands it to `disk_write`.
fn disk_write_src(body: &str) -> String {
    format!("{}pub fn main() with Disk {{\n    arena o {{\n        let r = arena i {{ {} }};\n        disk_write(r);\n    }};\n}}\n", DEEP_PRELUDE, body)
}

#[test]
fn guard_disk_write_of_a_record_holding_a_closed_buffer_fires_in_both_engines() {
    assert_guard_fires(&disk_write_src("Pair { b: fill(bytes_new_in(i, 8)), n: 1 }"), false);
}

#[test]
fn guard_disk_write_of_a_variant_holding_a_closed_buffer_fires_in_both_engines() {
    assert_guard_fires(&disk_write_src("Box1::Full(fill(bytes_new_in(i, 8)))"), false);
}

#[test]
fn guard_disk_write_of_a_result_holding_a_closed_buffer_fires_in_both_engines() {
    // R-REG-1..R-REG-3 reject `f(o, ...)` and arena-valued Result escapes (E0203/E0202); `accepted = false` exercises the runtime backstop.
    let src = format!(
        "{}{}pub fn main() with Disk {{\n    arena o {{\n        let r = arena i {{ f(o, boom(fill(bytes_new_in(i, 8)))) }};\n        disk_write(r);\n    }};\n}}\n",
        DEEP_PRELUDE, DEEP_ESC_FN
    );
    assert_guard_fires(&src, false);
}

#[test]
fn guard_disk_write_of_values_with_only_live_buffers_writes_as_before() {
    let src = format!(
        "{}pub fn main() with Disk {{\n    arena o {{\n        var ab = bytes_new_in(o, 2);\n        fill_mut(ab);\n        let ap = ArenaPair.new_in(o, b: ab, n: 1);\n        let p = Pair {{ b: fill(bytes_new(2)), n: 1 }};\n        let w = Box1::Full(fill(bytes_new(2)));\n        let e = boom(fill(bytes_new(2)));\n        disk_write(ap);\n        disk_write(p);\n        disk_write(w);\n        disk_write(e);\n        disk_sync();\n    }};\n}}\n",
        DEEP_PRELUDE
    );
    let (a, b) = guard_errors(&src, true);
    assert_eq!((a, b), (None, None));
}

#[test]
fn guard_shallow_bench_does_not_read_its_arguments() {
    // `__bench(2, x)` is the opaque sink: the interpreter returns unit without reading `x`, and C only stores it into a local whose
    // address the barrier takes. Both nested values and a bare closed-arena `Bytes` skip the arena guard (B-1621).
    let src = format!(
        "{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ Pair {{ b: fill(bytes_new_in(i, 8)), n: 1 }} }};\n        __bench(2, r);\n    }};\n}}\n",
        DEEP_PRELUDE
    );
    assert_eq!(guard_errors(&src, false), (None, None));
}

#[test]
fn b1621_bench_of_bare_closed_arena_bytes_skips_guard() {
    // B-1621: `__bench(2, r)` on a bare closed-arena `Bytes` (direct, in a loop, or as a later argument) skips the arena guard
    // in both interpreter and `--run-mir`, matching C (`RT_BENCH_KEEP` only copies the handle and takes its address).
    let bench_bare = format!(
        "{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ fill(bytes_new_in(i, 8)) }};\n        __bench(2, r);\n        __bench(2, 7, r);\n        var k = 0;\n        while k < 3 {{\n            __bench(2, r);\n            k = k + 1;\n        }}\n    }};\n}}\n",
        DEEP_PRELUDE
    );
    assert_eq!(guard_errors(&bench_bare, false), (None, None));
    // Control: `print(r)` on the exact same bare closed-arena `Bytes` still fires the guard in both engines.
    let print_bare = format!(
        "{}pub fn main() {{\n    arena o {{\n        let r = arena i {{ fill(bytes_new_in(i, 8)) }};\n        print(r);\n    }};\n}}\n",
        DEEP_PRELUDE
    );
    assert_guard_fires(&print_bare, false);
}

#[test]
fn guard_shallow_net_call_takes_only_a_str() {
    // `net_call` unifies its argument with Str, so a record (or any value that could hold a buffer) is E1401 and never reaches the
    // guard; the stub reads only a Str.
    let src = format!("{}pub fn main() with Net {{\n    let r = Pair {{ b: bytes_new(2), n: 1 }};\n    let _x = net_call(r);\n}}\n", DEEP_PRELUDE);
    let errs = crate::front_end(&src).err().expect("the front end rejects net_call of a record");
    assert!(errs.iter().any(|e| e.contains("E1401")), "no E1401: {:?}", errs);
}

#[test]
fn guard_shallow_decode_is_not_a_builtin_call() {
    // `decode[T](x)` is `ExprKind::Decode`, run by `Op::Decode` / `Rvalue::Decode` on raw text; it never reaches `Sched::builtin`,
    // so the list of deep builtins has nothing to say about it.
    let src = "struct Rec { n: Int }\npub fn main() {\n    match decode[Rec](raw_input(\"n=3\")) {\n        Ok(r) => { print(r.n); },\n        Err(_) => { print(0 - 1); },\n    }\n}\n";
    let prog = crate::parser::parse(src).expect("parses");
    assert!(format!("{:?}", prog).contains("Decode { target"), "the parser should make an ExprKind::Decode");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let a = crate::interp::run(&prog);
    let b = crate::interp::run_mir(&prog, &m, None, Vec::new());
    assert_eq!((a.error.clone(), b.error.clone()), (None, None));
    assert_eq!(printed(&a.trace), vec!["3".to_string()]);
    assert_eq!(printed(&a.trace), printed(&b.trace));
}

// ----- Lane 328 (B-800): the timeout error names the function that was running -----

const SPIN_SRC: &str = "fn spin(): Int { var i = 0; while i >= 0 { i = i + 1; } i }\npub fn main() { print(spin()); }\n";

#[test]
fn timed_out_names_the_running_function() {
    let prog = crate::parser::parse(SPIN_SRC).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
    let soon = || Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
    let a = crate::interp::run_unit_until(&prog, None, Vec::new(), soon());
    let b = crate::interp::run_mir_until(&prog, &m, None, Vec::new(), soon());
    for (engine, out, tail) in [("interpreter", a, "the unit ran past --timeout-ms"), ("MIR executor", b, "the run passed --timeout-ms")] {
        assert!(out.timed_out, "{}: should time out", engine);
        let e = out.error.unwrap_or_else(|| panic!("{}: no error", engine));
        assert_eq!(e, format!("runtime error in `spin`: timed out ({})", tail), "{}", engine);
    }
}

// ----- Lane 165: the view pass of the verifier (B-461), the backstop of E0118 and E0119 -----

const PEEK: &str = "fn peek(s: borrow Bytes): Int { bytes_len(s) }\n";

/// The verifier's errors on a program lowered without the checker's verdict.
fn verify_unchecked(src: &str) -> Vec<String> {
    crate::mir_verify::verify(&lower_unchecked(src))
}

/// Whether an error names the root (by source name or field path), the verb and the view (by source name).
fn has_view_error(errs: &[String], root: &str, view: &str, verb: &str) -> bool {
    errs.iter().any(|e| e.contains(&format!("({}) is {}", root, verb)) && e.contains(&format!("({}) of it is live", view)))
}

#[test]
fn view_used_after_the_join_of_a_branch_that_clears_its_root_is_a_verifier_error() {
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); let c = bytes_len(b) > 2; if c {{ bytes_clear(b); }} else {{ print(peek(s)); }} print(peek(s)); }}",
        PEEK
    ));
    assert!(has_view_error(&errs, "b", "s", "changed by `bytes_clear`"), "{:?}", errs);
}

#[test]
fn view_used_only_in_the_sibling_branch_of_the_clear_verifies() {
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); let c = bytes_len(b) > 2; if c {{ bytes_clear(b); }} else {{ print(peek(s)); }} print(bytes_len(b)); }}",
        PEEK
    ));
    assert_eq!(errs, Vec::<String>::new());
}

const R: &str = "unique type R { buf: Bytes }\n";

#[test]
fn field_path_root_assigned_while_its_view_is_live_is_a_verifier_error() {
    let errs = verify_unchecked(&format!(
        "{}{}pub fn main() {{ let r = R {{ buf: bytes_new(4) }}; let s = slice(r.buf, 0, 2); r.buf = bytes_new(8); print(peek(s)); }}",
        PEEK, R
    ));
    assert!(has_view_error(&errs, "r.buf", "s", "assigned"), "{:?}", errs);
}

#[test]
fn field_path_root_assigned_after_the_last_use_of_its_view_verifies() {
    let errs = verify_unchecked(&format!(
        "{}{}pub fn main() {{ let r = R {{ buf: bytes_new(4) }}; let s = slice(r.buf, 0, 2); print(peek(s)); r.buf = bytes_new(8); }}",
        PEEK, R
    ));
    assert_eq!(errs, Vec::<String>::new());
}

#[test]
fn field_path_root_with_a_disjoint_field_assigned_has_no_view_error() {
    let errs = verify_unchecked(&format!(
        "{}unique type R2 {{ buf: Bytes, n: Int }}\npub fn main() {{ let r = R2 {{ buf: bytes_new(4), n: 1 }}; let s = slice(r.buf, 0, 2); r.n = 2; print(peek(s)); }}",
        PEEK
    ));
    assert!(!errs.iter().any(|e| e.contains("of it is live")), "{:?}", errs);
}

const BOTH: &str = "fn both(s: borrow Bytes, b: var Bytes): Int { let n = bytes_len(s); bytes_clear(b); n }\n";

#[test]
fn view_temporary_passed_next_to_its_root_as_var_is_a_verifier_error() {
    let errs = verify_unchecked(&format!("{}pub fn main() {{ var b = bytes_new(4); print(both(slice(b, 0, 2), b)); }}", BOTH));
    assert!(has_view_error(&errs, "b", "temporary", "passed as `var`"), "{:?}", errs);
}

#[test]
fn view_temporary_of_another_buffer_next_to_a_var_root_verifies() {
    let errs = verify_unchecked(&format!("{}pub fn main() {{ var b = bytes_new(4); var c = bytes_new(4); print(both(slice(c, 0, 2), b)); }}", BOTH));
    assert_eq!(errs, Vec::<String>::new());
}

#[test]
fn view_temporary_passed_next_to_its_moved_root_is_a_verifier_error() {
    let errs = verify_unchecked(&format!("{}fn eat(s: borrow Bytes, b: Bytes): Int {{ bytes_len(s) + bytes_len(b) }}\npub fn main() {{ let b = bytes_new(4); print(eat(slice(b, 0, 2), b)); }}", PEEK));
    assert!(has_view_error(&errs, "b", "temporary", "moved"), "{:?}", errs);
}

const TWO: &str = "fn two(a: Bytes, n: Int): Int { bytes_len(a) + n }\n";

#[test]
fn owned_temporary_live_across_a_suspension_is_a_verifier_error() {
    let errs = verify_unchecked(&format!(
        "{}pub fn main() with Spawn, Suspend {{ let (tx, rx) = channel(4, Block); discard send(tx, 5); print(two(bytes_new(3), recv(rx))); }}",
        TWO
    ));
    assert!(errs.iter().any(|e| e.contains("owned temporary") && e.contains("is live across the suspension `recv`")), "{:?}", errs);
}

#[test]
fn owned_temporary_made_after_the_suspension_verifies() {
    let errs = verify_unchecked(&format!(
        "{}pub fn main() with Spawn, Suspend {{ let (tx, rx) = channel(4, Block); discard send(tx, 5); let n = recv(rx); print(two(bytes_new(3), n)); }}",
        TWO
    ));
    assert_eq!(errs, Vec::<String>::new());
}

#[test]
fn owned_operand_of_the_suspension_itself_verifies() {
    let errs = verify_unchecked("pub fn main() with Spawn, Suspend { let (tx, rx) = channel(4, Block); discard send(tx, bytes_new(3)); }");
    assert!(!errs.iter().any(|e| e.contains("owned temporary")), "{:?}", errs);
}

#[test]
fn slice_of_a_slice_and_a_borrow_result_keep_the_original_root() {
    let head = "fn head(b: borrow[b] Bytes): borrow[b] Bytes { b }\n";
    let errs = verify_unchecked(&format!("{}{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let t = slice(s, 1, 2); bytes_clear(b); print(peek(t)); }}", PEEK, head));
    assert!(has_view_error(&errs, "b", "t", "changed by `bytes_clear`"), "{:?}", errs);
    let errs = verify_unchecked(&format!("{}{}pub fn main() {{ var b = bytes_new(8); let s = slice(b, 0, 4); let h = head(s); bytes_clear(b); print(peek(h)); }}", PEEK, head));
    assert!(has_view_error(&errs, "b", "h", "changed by `bytes_clear`"), "{:?}", errs);
}

#[test]
fn view_live_around_a_loop_back_edge_is_a_verifier_error_and_a_view_made_in_the_body_is_not() {
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); var i = 0; while i < 2 {{ print(peek(s)); bytes_set(b, 0, 1); i = i + 1; }} }}",
        PEEK
    ));
    assert!(has_view_error(&errs, "b", "s", "changed by `bytes_set`"), "{:?}", errs);
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ var b = bytes_new(4); var i = 0; while i < 2 {{ let s = slice(b, 0, 2); print(peek(s)); bytes_set(b, 0, 1); i = i + 1; }} }}",
        PEEK
    ));
    assert_eq!(errs, Vec::<String>::new());
}

#[test]
fn view_liveness_is_callable_from_outside_the_verifier() {
    let m = lower_unchecked(&format!("{}pub fn main() {{ var b = bytes_new(4); let s = slice(b, 0, 2); print(peek(s)); print(peek(s)); bytes_clear(b); }}", PEEK));
    let main = func(&m, "main");
    let v = crate::mir_verify::views(main, &crate::mir_verify::borrow_sources(&m));
    let s = main.locals.iter().position(|l| l.name == "s").expect("local s");
    let i = v.views.iter().position(|&l| l == s).expect("s is a view");
    let b = main.locals.iter().position(|l| l.name == "b").expect("local b");
    assert_eq!(v.roots[i], vec![(b, Vec::<String>::new())]);
    // `s` crosses the first call of `peek` and is dead in the block that clears `b`.
    assert!(v.live_in.iter().any(|set| crate::mir_verify::Views::live(set, i)));
    let clear = main
        .blocks
        .iter()
        .position(|bl| bl.stmts.iter().any(|st| matches!(&st.kind, StmtKind::Mutate { name, .. } if name == "bytes_clear")))
        .expect("the block that clears b");
    assert!(!crate::mir_verify::Views::live(&v.live_in[clear], i) && !crate::mir_verify::Views::live(&v.live_out[clear], i));
}

#[test]
fn the_checker_and_the_view_pass_agree_on_the_accepted_branch_programs() {
    // V2's independent cross-check: every program the new sibling-arm rule accepts verifies with no error.
    let programs = [
        include_str!("../tests/programs/branch165_1_ok_if_else_clear_or_peek.cm"),
        include_str!("../tests/programs/branch165_2_ok_else_if_chain.cm"),
        include_str!("../tests/programs/branch165_3_ok_match_arms.cm"),
        include_str!("../tests/programs/branch165_4_ok_nested_if.cm"),
        include_str!("../tests/programs/branch165_5_ok_move_or_assign_in_one_arm.cm"),
    ];
    for src in programs {
        let (_p, m) = lower_src(src);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{}", src);
        same_run(src);
    }
}

#[test]
fn the_lane_165_gap_table_repros_keep_their_verdicts() {
    // Each row: the file, the checker's code (None: accepted), the part of the verifier's error before the lane (the
    // layers lane 165 did not change) and the part of its new error (the view pass or the suspend backstop).
    let rows: [(&str, &str, Option<&str>, Option<&str>, Option<&str>); 9] = [
        ("b214_1", include_str!("../tests/repros_165/b214_1_retry_of_a_non_name.cm"), Some("E1402"), Some("retry of something other than a function name"), None),
        ("b214_2", include_str!("../tests/repros_165/b214_2_in_place_builtin_on_a_non_variable.cm"), Some("E0113"), Some("on a buffer that is not a variable"), None),
        ("b214_3", include_str!("../tests/repros_165/b214_3_cell_set_on_a_non_path.cm"), Some("E1401"), Some("`Cell.set` on a receiver that is not a field path"), None),
        ("b214_4", include_str!("../tests/repros_165/b214_4_unknown_method.cm"), Some("E1402"), Some("method `frob` is not lowered"), None),
        ("b461_a1", include_str!("../tests/repros_165/b461_a1_branch_order_sibling_arm.cm"), None, None, None),
        ("b461_a2", include_str!("../tests/repros_165/b461_a2_branch_order_read_after_the_join.cm"), Some("E0118"), None, Some("(b) is changed by `bytes_clear` while the view _1 (s) of it is live")),
        ("b461_b", include_str!("../tests/repros_165/b461_b_field_path_root.cm"), Some("E1401"), None, Some("(r.buf) is assigned while the view _3 (s) of it is live")),
        ("b461_c", include_str!("../tests/repros_165/b461_c_view_temporary_next_to_its_var_root.cm"), Some("E0118"), None, Some("(b) is passed as `var` while the view")),
        ("b461_d", include_str!("../tests/repros_165/b461_d_owned_temporary_across_a_suspension.cm"), Some("E0119"), None, Some("is live across the suspension `recv`")),
    ];
    let new_kind = |e: &String| e.contains("of it is live (R-VAR-4)") || e.contains("is live across the suspension");
    for (name, src, code, before, after) in rows {
        let checked = crate::front_end(src);
        match code {
            Some(c) => assert!(checked.as_ref().is_err_and(|e| e.iter().any(|m| m.starts_with(&format!("error[{}]", c)))), "{}: {:?}", name, checked.err()),
            None => assert!(checked.is_ok(), "{}: {:?}", name, checked.err()),
        }
        let errs = verify_unchecked(src);
        let (new, old): (Vec<String>, Vec<String>) = errs.into_iter().partition(|e| new_kind(e));
        match before {
            Some(m) => assert!(old.iter().any(|e| e.contains(m)), "{}: {:?}", name, old),
            None => assert!(old.is_empty(), "{}: {:?}", name, old),
        }
        match after {
            Some(m) => assert!(new.iter().any(|e| e.contains(m)), "{}: {:?}", name, new),
            None => assert!(new.is_empty(), "{}: {:?}", name, new),
        }
    }
}

#[test]
fn cell_set_while_a_cell_get_borrow_is_live_is_a_verifier_error() {
    // B-807 (lane 165 Opus re-review): the checker misses this R-VAR-4 case; the view pass is the backstop. The close
    // variant reads the borrow before the second `set`.
    let slot = "unique type Slot { b: Cell[Bytes]@ }\nfn len(b: borrow Bytes): Int { bytes_len(b) }\n";
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ arena a {{ let s = Slot.new_in(a); s.b.set(bytes_new(8)); let z: borrow Bytes = s.b.get(); s.b.set(bytes_new(2)); print(len(z)) }} }}",
        slot
    ));
    assert!(has_view_error(&errs, "s.b", "z", "assigned"), "{:?}", errs);
    let errs = verify_unchecked(&format!(
        "{}pub fn main() {{ arena a {{ let s = Slot.new_in(a); s.b.set(bytes_new(8)); let z: borrow Bytes = s.b.get(); print(len(z)); s.b.set(bytes_new(2)) }} }}",
        slot
    ));
    assert_eq!(errs, Vec::<String>::new());
}

// ----- Lane 292 (B-813): the suspend backstop tests E0119's set (DECISIONS 117.292 A2) -----

/// The verifier's errors on the program `--emit-mir` lowers (the rewrites of `front_end`: parameter modes, registries,
/// `dyn` coercions, trait method calls and generic instances, `is`), with the checker's verdict ignored, so a program the
/// checker rejects gets the backstop's verdict too. `lower_unchecked` skips the rewrites, so p11's trait method call
/// `R { .. }.apply(recv(rx))` never reaches the verifier there.
fn verify_rewritten_unchecked(src: &str) -> Vec<String> {
    let mut prog = crate::parser::parse(src).expect("parses");
    crate::types::normalise_modes(&mut prog).expect("parameter modes");
    crate::mono::lower_registries(&mut prog).expect("registries");
    crate::mono::insert_coercions(&mut prog);
    let rep = crate::checker::check(&prog);
    let (_, _, rets) = crate::types::check_infer(&prog, &rep.inferred);
    for (name, ty) in rets {
        if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
            f.ret = Some(ty);
        }
    }
    crate::mono::monomorphize(&mut prog);
    crate::lower::lower_is(&mut prog);
    let inferred = crate::checker::check(&prog).inferred;
    crate::mir_verify::verify(&crate::mir_lower::lower(&prog, &inferred).0)
}

#[test]
fn the_suspend_backstop_reports_only_what_e0119_reports() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/repros_292");
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("tests/repros_292 is readable")
        .map(|e| e.expect("readable directory entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "cm"))
        .collect();
    paths.sort();
    // The lane 292 programs: 15 F3 programs and their twins, the f5 pair and 27 type forms (59 files); lane 441 adds 31 (p12 to p27 and two t_ forms); lane 442 adds p28 and p29 with their twins and three t_keep_ forms (and renames five t_leave_ forms to t_held_).
    assert!(paths.len() >= 90, "{} programs in {}", paths.len(), dir.display());
    let mut failures = Vec::new();
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let src = std::fs::read_to_string(path).expect("readable program");
        let e0119 = matches!(crate::front_end(&src), Err(errs) if errs.iter().any(|m| m.starts_with("error[E0119]")));
        let backstop = verify_rewritten_unchecked(&src).iter().any(|m| m.contains("is live across the suspension"));
        println!("{}\tE0119={}\tbackstop={}", name, e0119, backstop);
        if backstop && !e0119 {
            failures.push(format!("{}: the backstop reports a value that E0119 does not", name));
        }
        // p6 and p7 are left out of the equality (lane 292 design). So are the lane 441 shapes the MIR has no suspend terminator
        // for: p12 to p15 (the field read or index of a temporary is done before the suspension, so no MIR temporary is live
        // across it) and p27 (a named Result moved into a call is not a MIR temporary) and p18 to p20 (a call of a user function or trait method that suspends is a plain MIR `Call`; only the
        // builtin primitives are `Suspend` terminators). The checker is the only line for them; the one-way check above still holds.
        let checker_only = matches!(stem.as_str(), "p6" | "p7" | "p12" | "p13" | "p14" | "p15" | "p18" | "p19" | "p20" | "p27");
        // B-1609 (post-lane-442): `p29` (`unique enum UE`) binds a local `e: UE` in its `Err(e)` arm whose MIR class is owned, so
        // `owned_names` sees `UE` and the backstop catches `p29` (`backstop == e0119 == true`); `p29` is compared directly here.
        // Only the three `t_held` forms with no local of `BigErr` (`*_channel`, `*_receiver`, `*_sender`) remain omitted by the
        // backstop (`backstop=false`, `E0119=true`): `mir_verify::owned_names` infers user-type ownership solely from MIR locals
        // whose bare type is that name (`MirProgram` carries no ADT declarations), and these three construct `Ok(...)` with no
        // `BigErr` local (contrast their `*_with_local` twins, which match `backstop=true`). The one-way check still holds.
        let checker_only_442 = matches!(
            stem.as_str(),
            "t_held_result_unique_error_channel" | "t_held_result_unique_error_receiver" | "t_held_result_unique_error_sender"
        );
        let compared = !checker_only_442 && (stem.starts_with("t_") || (!stem.ends_with("_ok") && !checker_only));
        if compared && backstop != e0119 {
            failures.push(format!("{}: backstop={} but E0119={}", name, backstop, e0119));
        }
    }
    // B-1540 (merged into B-1609): `Result[BigE, Cell[Int]]` with `unique enum BigE { Big(Bytes), Small }` and `Err(BigE::Small)`:
    // checker E0119 rejects it (`e0119=true`) and the MIR backstop now catches it too (`backstop=true`), matching `p29`.
    let b1540_src = "unique enum BigE { Big(Bytes), Small }\nimpl Error for BigE { code: \"E_BIG\", retryable: false, personal: false }\nfn make(): Result[BigE, Cell[Int]] { Err(BigE::Small) }\nfn eat(r: Result[BigE, Cell[Int]], k: Int): Int { k }\npub fn main() with Spawn, Suspend {\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    print(eat(make(), recv(rx)));\n}\n";
    let b1540_e0119 = matches!(crate::front_end(b1540_src), Err(errs) if errs.iter().any(|m| m.starts_with("error[E0119]")));
    let b1540_backstop = verify_rewritten_unchecked(b1540_src).iter().any(|m| m.contains("is live across the suspension"));
    assert!(b1540_e0119 && b1540_backstop, "B-1540: e0119={b1540_e0119} backstop={b1540_backstop}");
    assert!(failures.is_empty(), "{} disagreements:\n{}", failures.len(), failures.join("\n"));
}

// ----- B-951 / B-692: Vec mutators lower to MIR and run identically to the AST interpreter, and Bytes mutators still run -----

fn unsupported_of(src: &str) -> Vec<String> {
    let prog = crate::parser::parse(src).expect("parses");
    let rep = crate::checker::check(&prog);
    assert!(rep.errors.is_empty(), "{:?}", rep.errors);
    crate::mir_lower::lower(&prog, &rep.inferred).1.unsupported
}

#[test]
fn a_vec_mutator_is_refused_by_the_lowering_not_run() {
    // B-692: Vec mutators now lower to MIR, verify, and agree with the AST interpreter.
    let forms = [
        "pub fn main() { var v: Vec[Int] = vec_new(); vec_push(v, 4); print(vec_len(v)); }",
        "pub fn main() { var v: Vec[Int] = vec_fill(2, 5); discard vec_pop(v); print(vec_len(v)); }",
        "pub fn main() { var v: Vec[Int] = vec_fill(2, 5); vec_swap(v, 0, 1); print(vec_len(v)); }",
        "pub fn main() { var v: Vec[Int] = vec_fill(2, 5); vec_clear(v); print(vec_len(v)); }",
        "pub fn main() { var v: Vec[Int] = vec_new(); if true { vec_push(v, 4); } print(vec_len(v)); }",
    ];
    for src in forms {
        assert_eq!(unsupported_of(src), Vec::<String>::new(), "{}", src);
        same_run(src);
    }
}

#[test]
fn a_bytes_mutator_is_still_lowered_and_runs() {
    let src = "pub fn main() { var b = bytes_new(4); bytes_set(b, 0, 7); bytes_clear(b); print(bytes_len(b)); }";
    assert_eq!(unsupported_of(src), Vec::<String>::new());
    same_run(src);
    // The Vec reads and constructors that the executor does run are not refused.
    assert_eq!(unsupported_of("pub fn main() { let v: Vec[Int] = vec_fill(2, 5); print(vec_len(v)); }"), Vec::<String>::new());
}

// ----- Lane 446 (B-909): a bare name lent to a `borrow` parameter, next to a later argument that can run code, is a view for the verifier -----

const L446_FG: &str = "fn f(a: borrow Bytes, n: Int): Int { bytes_len(a) * 1000 + widen(bytes_get(a, 0)) + n }\nfn g(b: var Bytes): Int { bytes_clear(b); 1 }\nfn eat(b: Bytes): Int { bytes_len(b) }\n";

/// The verifier's errors on a program lowered without the checker's verdict and optimised as the CLI does under `CAIMAN_MIR_OPT=1`.
fn verify_unchecked_opt(src: &str) -> Vec<String> {
    let mut m = lower_unchecked(src);
    crate::mir_opt::optimize(&mut m);
    crate::mir_verify::verify(&m)
}

fn l446_main(call: &str) -> String {
    format!("{}pub fn main() {{ var b = bytes_new(4); var c = bytes_new(4); print({}); print(bytes_len(c)); }}", L446_FG, call)
}

#[test]
fn lend446_b909_lent_name_next_to_a_var_call_of_its_root_is_a_verifier_error() {
    let src = l446_main("f(b, g(b))");
    assert!(has_view_error(&verify_unchecked(&src), "b", "temporary", "passed as `var`"), "{:?}", verify_unchecked(&src));
}

#[test]
fn lend446_b909_lent_name_next_to_a_move_of_its_root_is_a_verifier_error() {
    let src = l446_main("f(b, eat(b))");
    assert!(has_view_error(&verify_unchecked(&src), "b", "temporary", "moved"), "{:?}", verify_unchecked(&src));
}

#[test]
fn lend446_b909_lent_name_next_to_a_block_that_changes_its_root_is_a_verifier_error() {
    let src = l446_main("f(b, { bytes_clear(b); 1 })");
    let errs = verify_unchecked(&src);
    assert!(has_view_error(&errs, "b", "temporary", "changed by `bytes_clear`"), "{:?}", errs);
}

#[test]
fn lend446_b909_the_same_errors_after_the_optimiser() {
    for (call, verb) in [("f(b, g(b))", "passed as `var`"), ("f(b, eat(b))", "moved"), ("f(b, { bytes_clear(b); 1 })", "changed by `bytes_clear`")] {
        let errs = verify_unchecked_opt(&l446_main(call));
        assert!(has_view_error(&errs, "b", "temporary", verb), "{}: {:?}", call, errs);
    }
}

#[test]
fn lend446_b909_the_error_stands_inside_a_loop() {
    let src = format!("{}pub fn main() {{ var b = bytes_new(4); var i = 0; while i < 2 {{ print(f(b, g(b))); i = i + 1; }} }}", L446_FG);
    assert!(has_view_error(&verify_unchecked(&src), "b", "temporary", "passed as `var`"), "{:?}", verify_unchecked(&src));
    assert!(has_view_error(&verify_unchecked_opt(&src), "b", "temporary", "passed as `var`"));
}

#[test]
fn lend446_b909_controls_verify_with_no_view_error() {
    for call in ["f(b, 1)", "f(b, bytes_len(c))", "f(g(b), b)", "f(b, bytes_len(b))", "f(b, g(c))", "f(c, g(b))"] {
        let src = l446_main(call);
        for errs in [verify_unchecked(&src), verify_unchecked_opt(&src)] {
            assert!(!errs.iter().any(|e| e.contains("of it is live")), "{}: {:?}", call, errs);
        }
    }
}

#[test]
fn lend446_b909_the_lent_temporary_is_cleared_after_the_call() {
    // A Borrow-class local is never dropped: a temp left holding the buffer would share it, and the next in-place write would copy all of it.
    let m = lower_unchecked(&l446_main("f(b, g(c))"));
    let main = m.fns.iter().find(|f| f.name == "main").expect("main");
    let cleared = main
        .blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| matches!(&s.kind, StmtKind::Assign(l, Rvalue::Use(Operand::Const(Const::Unit))) if main.locals[*l].class == Class::Borrow && !main.locals[*l].user))
        .count();
    assert_eq!(cleared, 1, "{}", crate::mir_dump::dump(&m));
}

// ----- Lane 534 (B-1581, B-1582): the verifier sees the lend of a `var` parameter root, of a bytes or host builtin's read or handle
// argument and of a root that a later in-place builtin changes -----

const L534_HEAD: &str = "fn f(a: borrow Bytes, n: Int): Int { bytes_len(a) * 1000 + widen(bytes_get(a, 0)) + n }\nfn g(b: var Bytes): Int { bytes_clear(b); 1 }\nfn p(k: Int): Int { k + 1 }\nunique type U { buf: Bytes, k: Int }\nfn fu(u: borrow U, n: Int): Int { bytes_len(u.buf) * 100 + u.k * 10 + n }\nfn gu(u: var U): Int { u.k = 9; 1 }\nfn shut(h: File): Int { discard h.close(); 1 }\n";

fn l534_src(rest: &str) -> String {
    format!("{}{}", L534_HEAD, rest)
}

/// `rest` (functions and a `main`) gives a view error for `root` and the verb, on the unoptimised and the optimised MIR.
fn l534_refused(rest: &str, root: &str, verb: &str) {
    let src = l534_src(rest);
    for (level, errs) in [("unoptimised", verify_unchecked(&src)), ("optimised", verify_unchecked_opt(&src))] {
        assert!(has_view_error(&errs, root, "temporary", verb), "{}: {:?}", level, errs);
    }
}

/// The Borrow-class temporaries (not user locals) that the lowering made in the function `name`.
fn l534_lent(src: &str, name: &str) -> usize {
    let m = lower_unchecked(src);
    let f = m.fns.iter().find(|f| f.name == name).expect("function");
    f.locals.iter().filter(|l| l.class == Class::Borrow && !l.user).count()
}

/// The Borrow-class temporaries of `name` that are set to Unit after a call.
fn l534_cleared(src: &str, name: &str) -> usize {
    let m = lower_unchecked(src);
    let f = m.fns.iter().find(|f| f.name == name).expect("function");
    f.blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter(|s| matches!(&s.kind, StmtKind::Assign(l, Rvalue::Use(Operand::Const(Const::Unit))) if f.locals[*l].class == Class::Borrow && !f.locals[*l].user))
        .count()
}

const L534_MAIN_B: &str = "pub fn main() { var b = bytes_new(4); var c = bytes_new(4); var d = bytes_new(4); print(h(b, c, d)); }\n";

#[test]
fn lend534_refused_s1_var_parameter_lent_next_to_a_var_call_of_it() {
    l534_refused(&format!("fn h(b: var Bytes, c: var Bytes, d: var Bytes): Int {{ f(b, g(b)) }}\n{}", L534_MAIN_B), "b", "passed as `var`");
}

#[test]
fn lend534_refused_s1_var_parameter_lent_next_to_a_block_that_clears_it() {
    l534_refused(&format!("fn h(b: var Bytes, c: var Bytes, d: var Bytes): Int {{ f(b, {{ bytes_clear(b); 1 }}) }}\n{}", L534_MAIN_B), "b", "changed by `bytes_clear`");
}

#[test]
fn lend534_refused_s1_var_parameter_of_a_unique_record() {
    l534_refused("fn h(u: var U): Int { fu(u, gu(u)) }\npub fn main() { var u = U { buf: bytes_new(4), k: 1 }; print(h(u)); }\n", "u", "passed as `var`");
}

#[test]
fn lend534_refused_s1_var_parameter_inside_a_loop() {
    l534_refused(
        &format!("fn h(b: var Bytes, c: var Bytes, d: var Bytes): Int {{ var s = 0; var i = 0; while i < 2 {{ s = s + f(b, g(b)); i = i + 1; }} s }}\n{}", L534_MAIN_B),
        "b",
        "passed as `var`",
    );
}

#[test]
fn lend534_refused_s2_local_lent_next_to_an_in_place_builtin_on_it() {
    l534_refused("pub fn main() { var b = bytes_new(4); print(f(b, bytes_put_text_int(b, 0, 1))); }\n", "b", "changed by `bytes_put_text_int`");
}

#[test]
fn lend534_refused_s2_var_parameter_next_to_an_in_place_builtin_on_it() {
    l534_refused(&format!("fn h(b: var Bytes, c: var Bytes, d: var Bytes): Int {{ f(b, bytes_put_text_int(b, 0, 1)) }}\n{}", L534_MAIN_B), "b", "changed by `bytes_put_text_int`");
}

#[test]
fn lend534_refused_s3_bytes_get_with_a_later_var_call_of_the_buffer() {
    l534_refused("pub fn main() { var b = bytes_new(4); print(widen(bytes_get(b, g(b)))); }\n", "b", "passed as `var`");
}

#[test]
fn lend534_refused_s3_the_second_read_position_of_bytes_eq() {
    l534_refused("pub fn main() { var b = bytes_new(4); var c = bytes_new(4); print(bytes_eq(c, 0, b, 0, g(b))); }\n", "b", "passed as `var`");
}

#[test]
fn lend534_refused_s3_crc32c_slice_and_bytes_get_be() {
    l534_refused("pub fn main() { var b = bytes_new(4); print(crc32c(b, 0, g(b))); }\n", "b", "passed as `var`");
    l534_refused("pub fn main() { var b = bytes_new(4); print(bytes_len(slice(b, 0, g(b)))); }\n", "b", "passed as `var`");
    l534_refused("pub fn main() { var b = bytes_new(4); print(bytes_get_be(b, 0, { bytes_clear(b); 1 })); }\n", "b", "changed by `bytes_clear`");
}

#[test]
fn lend534_refused_s3_the_buffer_read_by_an_in_place_builtin() {
    l534_refused("pub fn main() { var b = bytes_new(4); var d = bytes_new(4); bytes_copy(d, 0, b, 0, g(b)); }\n", "b", "passed as `var`");
    l534_refused("pub fn main() { var b = bytes_new(4); var d = bytes_new(4); bytes_push_copy(d, b, 0, g(b)); }\n", "b", "passed as `var`");
}

#[test]
fn lend534_refused_s3_a_host_builtin_reads_its_buffer_argument() {
    l534_refused(
        "fn t(p: Str): Result[IoError, Int] with Disk { let h = file_open_append(p)?; var b = bytes_new(4); let w = file_append(h, b, 0, g(b)); discard h.close(); w }\npub fn main() with Disk { print(t(\"lend534_x.txt\")); }\n",
        "b",
        "passed as `var`",
    );
}

#[test]
fn lend534_refused_s3_a_host_builtin_reads_its_handle_argument() {
    l534_refused(
        "fn t(p: Str): Result[IoError, Int] with Disk { let h = file_open_append(p)?; let s = bytes_from_str(\"\"); file_append(h, s, 0, shut(h)) }\npub fn main() with Disk { print(t(\"lend534_x.txt\")); }\n",
        "h",
        "moved",
    );
}

#[test]
fn lend534_refused_s1_with_s3_on_a_var_parameter() {
    l534_refused("fn h(b: var Bytes): Int { widen(bytes_get(b, g(b))) }\npub fn main() { var b = bytes_new(4); print(h(b)); }\n", "b", "passed as `var`");
}

#[test]
fn lend534_refused_s3_a_var_parameter_read_by_a_builtin_next_to_a_var_call_of_it() {
    l534_refused("fn h(b: var Bytes, c: var Bytes): Int { if bytes_eq(c, 0, b, 0, g(b)) { 1 } else { 0 } }\npub fn main() { var b = bytes_new(4); var c = bytes_new(4); print(h(b, c)); }\n", "b", "passed as `var`");
}

// ----- the pins: shapes that already verify, and shapes that must not get a view -----

fn l534_pin(src: &str) {
    same_run(src);
    for errs in [verify_unchecked(src), verify_unchecked_opt(src)] {
        assert!(!errs.iter().any(|e| e.contains("of it is live")), "{:?}", errs);
    }
}

#[test]
fn lend534_ok_f7_p1_var_parameters_with_a_later_call_on_another() {
    l534_pin(include_str!("../tests/mir_lend_534/p1_var_params_later_clear_of_another.cm"));
}

#[test]
fn lend534_ok_f7_p2_reads_beside_a_call_on_another_buffer() {
    l534_pin(include_str!("../tests/mir_lend_534/p2_reads_beside_a_call_on_another_buffer.cm"));
}

#[test]
fn lend534_ok_f7_p3_in_place_builtins_on_another_buffer() {
    l534_pin(include_str!("../tests/mir_lend_534/p3_in_place_builtins_on_another_buffer.cm"));
}

#[test]
fn lend534_ok_f7_p4_later_arguments_that_read_the_root() {
    l534_pin(include_str!("../tests/mir_lend_534/p4_later_arguments_that_read_the_root.cm"));
}

#[test]
fn lend534_ok_f7_p5_unique_record_var_parameters() {
    l534_pin(include_str!("../tests/mir_lend_534/p5_unique_record_var_params.cm"));
}

#[test]
fn lend534_ok_a_later_argument_that_suspends_holds_its_temporary_across_the_join() {
    let worker = "fn worker(): Int with Suspend { yield(); 2 }\n";
    let local = format!("{}{}pub fn main() with Spawn, Suspend {{ var b = bytes_new(4); bytes_set(b, 2, 7); let h = spawn worker(); print(widen(bytes_get(b, h.join()))); print(bytes_len(b)); }}\n", L534_HEAD, worker);
    l534_pin(&local);
    assert_eq!(l534_lent(&local, "main"), 1);
    let worker = "fn worker(): Int with Suspend { yield(); 42 }\n";
    let var = format!("{}{}fn hh(b: var Bytes): Int with Spawn, Suspend {{ let h = spawn worker(); f(b, h.join()) }}\npub fn main() with Spawn, Suspend {{ var b = bytes_new(4); print(hh(b)); print(bytes_len(b)); }}\n", L534_HEAD, worker);
    l534_pin(&var);
    assert_eq!(l534_lent(&var, "hh"), 1);
}

#[test]
fn lend534_ok_a_handle_lent_beside_a_later_argument_that_only_reads_it() {
    // Not `same_run`: it writes a file.
    let src = l534_src("fn t(p: Str): Result[IoError, Int] with Disk { let h = file_open_append(p)?; let s = bytes_from_str(\"\"); let w = file_append(h, s, 0, { discard file_size(h); 0 }); discard h.close(); w }\npub fn main() with Disk { print(t(\"lend534_x.txt\")); }\n");
    for errs in [verify_unchecked(&src), verify_unchecked_opt(&src)] {
        assert!(!errs.iter().any(|e| e.contains("of it is live")), "{:?}", errs);
    }
    assert_eq!(l534_lent(&src, "t"), 2, "one temporary for each lent argument");
}

#[test]
fn lend534_ok_print_does_not_lend_on_this_base() {
    // B-912: the checker accepts `print(b, g(b))`, so the verifier gets no view there (lane 535 owns it).
    for (rest, name) in [
        ("pub fn main() { var b = bytes_new(4); print(b, g(b)); eprint(b, g(b)); }\n", "main"),
        ("fn h(b: var Bytes): Int { print(b, g(b), bytes_len(b)); eprint(b, g(b)); 0 }\npub fn main() { var b = bytes_new(4); print(h(b)); }\n", "h"),
    ] {
        let src = l534_src(rest);
        for errs in [verify_unchecked(&src), verify_unchecked_opt(&src)] {
            assert!(!errs.iter().any(|e| e.contains("of it is live")), "{:?}", errs);
        }
        assert_eq!(l534_lent(&src, name), 0);
    }
}

#[test]
fn lend534_ok_a_forwarded_borrow_parameter_and_the_in_place_buffer_get_no_temporary() {
    let src = l534_src("fn hb(b: borrow Bytes, c: var Bytes): Int { f(b, g(c)) }\nfn ip(b: var Bytes): Int { bytes_set(b, p(0), 1); 0 }\npub fn main() { var b = bytes_new(4); var c = bytes_new(4); print(hb(b, c)); print(ip(b)); }\n");
    l534_pin(&src);
    assert_eq!(l534_lent(&src, "hb"), 0);
    assert_eq!(l534_lent(&src, "ip"), 0);
}

#[test]
fn lend534_ok_a_var_parameter_of_scalars_keeps_lane_512s_class() {
    let src = "struct P { x: Int, y: Int }\nfn fp(a: borrow P, n: Int): Int { a.x * 10 + a.y + n }\nfn gp(a: var P): Int { a.x = 5; 1 }\nfn h(a: var P, c: var P): Int { fp(a, gp(c)) }\npub fn main() { var a = P { x: 1, y: 2 }; var c = P { x: 3, y: 4 }; print(h(a, c)); }\n";
    l534_pin(src);
    assert_eq!(l534_lent(src, "h"), 0);
}

#[test]
fn lend534_ok_each_temporary_is_cleared_after_its_call_in_the_s1_s2_and_s3_twins() {
    for call in ["f(b, g(c))", "f(b, bytes_put_text_int(c, 0, 1))", "widen(bytes_get(b, g(c)))"] {
        let src = l534_src(&format!("fn h(b: var Bytes, c: var Bytes): Int {{ {} }}\npub fn main() {{ var b = bytes_new(4); var c = bytes_new(4); print(h(b, c)); }}\n", call));
        l534_pin(&src);
        assert_eq!(l534_lent(&src, "h"), 1, "{}", call);
        assert_eq!(l534_cleared(&src, "h"), 1, "{}", call);
    }
}

#[test]
fn lend534_ok_mutator_buffer_temporary_is_cleared_after_mutate() {
    // B-1970: pin the post-Mutate Unit clear on the `mutator_buffer` lowering path (`bytes_copy(d, 0, b, 0, p(1))`),
    // so omitting that clear (mutant M3) fails here.
    let src = l534_src(
        "fn h(b: var Bytes, d: var Bytes): Int { bytes_copy(d, 0, b, 0, p(1)); 0 }\npub fn main() { var b = bytes_new(4); var d = bytes_new(4); print(h(b, d)); }\n",
    );
    l534_pin(&src);
    assert_eq!(l534_lent(&src, "h"), 1);
    assert_eq!(l534_cleared(&src, "h"), 1);
    let m = lower_unchecked(&src);
    let h = func(&m, "h");
    let has_post_mutate_clear = h.blocks.iter().any(|blk| {
        let mut saw_mutate = false;
        blk.stmts.iter().any(|st| {
            if matches!(&st.kind, StmtKind::Mutate { name, .. } if name == "bytes_copy") {
                saw_mutate = true;
                false
            } else {
                saw_mutate
                    && matches!(&st.kind, StmtKind::Assign(l, Rvalue::Use(Operand::Const(Const::Unit))) if h.locals[*l].class == Class::Borrow && !h.locals[*l].user)
            }
        })
    });
    assert!(has_post_mutate_clear, "expected Borrow temporary cleared after Mutate:\n{}", crate::mir_dump::dump(&m));
}

// ----- Lane 544: a by-value read of a counted local is a `copy`, so a view of it stays valid (R-OWN-10, R-VAR-4) -----

const C544_HEAD: &str = "fn sh(a: borrow Str): borrow[a] Str { a }\nfn sf(a: borrow Str, n: Int): Int { print(a); n }\nfn sv(a: Str): Int { len(a) }\n";

fn c544_main(body: &str) -> String {
    format!("{}pub fn main() {{ var s = \"ab\" + \"cd\"; {} }}", C544_HEAD, body)
}

/// The operands of the function `f` of `m` that read the user local `root` as `verb` (`move` or `copy`), counted from its dump.
fn c544_reads(m: &MirProgram, f: &str, root: &str, verb: &str) -> usize {
    let func = func(m, f);
    let idx = func.locals.iter().position(|l| l.user && l.name == root).expect("the root local");
    let want = format!("_{}", idx);
    let mut one = MirProgram { fns: vec![func.clone()], ..m.clone() };
    one.fns[0].name = func.name.clone();
    let text = crate::mir_dump::dump(&one);
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim_start().starts_with("let _")) {
        let toks: Vec<&str> = line.split(|c: char| c == '(' || c == ')' || c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()).collect();
        n += toks.windows(2).filter(|w| w[0] == verb && w[1] == want).count();
    }
    n
}

/// The lane's rule for one program: the checker accepts it, the verifier finds no error before and after `mir_opt::optimize`, the
/// interpreter and the executor agree (lines, error, operation count), and the root `root` of `f` is read as `copy`, never as `move`.
fn c544_view(src: &str, f: &str, root: &str) {
    let (_p, m) = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "level 0");
    let mut o = m.clone();
    crate::mir_opt::optimize(&mut o);
    assert_eq!(crate::mir_verify::verify(&o), Vec::<String>::new(), "level 1");
    same_run(src);
    assert_eq!(c544_reads(&m, f, root, "move"), 0, "a `move` of the counted root {} stays in {}:\n{}", root, f, crate::mir_dump::dump(&m));
    assert!(c544_reads(&m, f, root, "copy") >= 1, "no `copy` of {} in {}:\n{}", root, f, crate::mir_dump::dump(&m));
}

#[test]
fn counted544_view_x01_len_next_to_a_view() {
    c544_view(&c544_main("print(sf(sh(s), len(s)));"), "main", "s");
}

#[test]
fn counted544_view_x02_user_function_by_value() {
    c544_view(&c544_main("print(sf(sh(s), sv(s)));"), "main", "s");
}

#[test]
fn counted544_view_x03_let_in_a_block_argument() {
    c544_view(&c544_main("print(sf(sh(s), { let t = s; len(t) }));"), "main", "s");
}

#[test]
fn counted544_view_x04_let_view_then_read() {
    c544_view(&c544_main("let v = sh(s); print(len(s)); print(v);"), "main", "s");
}

#[test]
fn counted544_view_x05_by_value_parameter() {
    let src = format!("{}fn g(s: Str): Int {{ let v = sh(s); let t = s; print(v); len(t) }}\npub fn main() {{ print(g(\"ab\" + \"cd\")); }}", C544_HEAD);
    c544_view(&src, "g", "s");
}

#[test]
fn counted544_view_x06_record_of_scalars() {
    let src = "struct S { x: Int, y: Int }\nfn hs(a: borrow S): borrow[a] S { a }\nfn fs(a: borrow S, n: Int): Int { a.x * 1000 + a.y + n }\nfn rs(a: S): Int { a.x }\npub fn main() { var s = S { x: 1, y: 2 }; print(fs(hs(s), rs(s))); let t = s; print(t.x); }";
    c544_view(src, "main", "s");
}

#[test]
fn counted544_view_x07_struct_literal_field() {
    let src = format!("{}struct W {{ a: Str, n: Int }}\npub fn main() {{ var s = \"ab\" + \"cd\"; let v = sh(s); let w = W {{ a: s, n: 1 }}; print(v); print(w.a); }}", C544_HEAD);
    c544_view(&src, "main", "s");
}

#[test]
fn counted544_view_x08_variant_argument() {
    let src = "fn sh(a: borrow Str): borrow[a] Str { a }\nfn sf(a: borrow Str, n: Int): Int { n }\nfn rd(a: Option[Str]): Int { 1 }\npub fn main() { var s = \"ab\" + \"cd\"; let v = sh(s); let x = Some(s); print(sf(v, rd(x))); }";
    c544_view(src, "main", "s");
}

#[test]
fn counted544_view_x09_enum_root() {
    let src = "enum E { A(Str), B }\nfn eh(a: borrow E): borrow[a] E { a }\nfn ef(a: borrow E, n: Int): Int { n }\nfn er(a: E): Int { 1 }\npub fn main() { var e = E::A(\"ab\" + \"cd\"); print(ef(eh(e), er(e))); }";
    c544_view(src, "main", "e");
}

#[test]
fn counted544_view_x10_loop() {
    c544_view(&c544_main("var i = 0; var t = 0; while i < 3 { let v = sh(s); t = t + len(s); print(v); i = i + 1; } print(t);"), "main", "s");
}

#[test]
fn counted544_view_x11_own() {
    c544_view(&c544_main("let v = sh(s); print(own(s)); print(v);"), "main", "s");
}

#[test]
fn counted544_view_l1_loop_form() {
    let body = "let n = 6; var i = 0; var t = 0; while i < n { t = t + sf(sh(s), len(s)); i = i + 1; } print(t); print(s);";
    c544_view(&c544_main(body), "main", "s");
}

#[test]
fn counted544_view_l2_loop_form() {
    let body = "let n = 6; var i = 0; var t = 0; while i < n { let v = sh(s); let k = sv(s); let u = s; t = t + k + len(v) + len(u); i = i + 1; } print(t); print(s);";
    c544_view(&c544_main(body), "main", "s");
}

#[test]
fn counted544_copy_no_view_call_reads_a_copy() {
    let (_p, m) = lower_src(&c544_main("print(sv(s)); print(s);"));
    assert_eq!(c544_reads(&m, "main", "s", "move"), 0, "{}", crate::mir_dump::dump(&m));
    assert!(crate::mir_dump::dump(&m).contains("call sv(copy _"), "{}", crate::mir_dump::dump(&m));
}

// Pins: these pass on the base and on the head.

/// A program that verifies at both levels and runs the same in the interpreter and the executor.
fn c544_pin(src: &str) {
    let (_p, m) = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "level 0");
    let mut o = m.clone();
    crate::mir_opt::optimize(&mut o);
    assert_eq!(crate::mir_verify::verify(&o), Vec::<String>::new(), "level 1");
    same_run(src);
}

#[test]
fn counted544_pin_concat_after_a_live_view() {
    c544_pin(&c544_main("let v = sh(s); let u = s + \"!\"; print(u); print(v);"));
}

#[test]
fn counted544_pin_compare_after_a_live_view() {
    c544_pin(&c544_main("let v = sh(s); let u = s == \"abcd\"; print(u); print(v);"));
}

#[test]
fn counted544_pin_print_after_a_live_view() {
    c544_pin(&c544_main("let v = sh(s); print(s); print(v);"));
}

#[test]
fn counted544_pin_block_value_after_a_live_view() {
    c544_pin(&c544_main("let v = sh(s); let u = { s }; print(u); print(v);"));
}

#[test]
fn counted544_pin_view_of_a_view_after_a_live_view() {
    c544_pin(&c544_main("let v = sh(s); let u = sh(s); print(u); print(v);"));
}

#[test]
fn counted544_pin_control_with_a_bare_number() {
    c544_pin(&c544_main("print(sf(sh(s), 4));"));
}

#[test]
fn counted544_pin_no_view_by_value_call() {
    c544_pin(&c544_main("print(sv(s)); print(s);"));
}

#[test]
fn counted544_pin_plain_record_by_value_without_a_view() {
    let src = "struct S { x: Int, y: Int }\nfn rd(a: S): Int { a.x }\npub fn main() { let s = S { x: 3, y: 2 }; print(rd(s)); let t = s; print(t.x); print(s.y); }";
    c544_pin(src);
}

#[test]
fn counted544_pin_bytes_twin_move_is_still_a_view_error() {
    let src = "fn hb(a: borrow Bytes): borrow[a] Bytes { a }\nfn eb(a: Bytes): Int { bytes_len(a) }\nfn bf(a: borrow Bytes, n: Int): Int { bytes_len(a) + n }\npub fn main() { var b = bytes_new(4); print(bf(hb(b), eb(b))); }";
    assert!(has_view_error(&verify_unchecked(src), "b", "temporary", "moved"), "{:?}", verify_unchecked(src));
    assert!(has_view_error(&verify_unchecked_opt(src), "b", "temporary", "moved"), "{:?}", verify_unchecked_opt(src));
    let m = lower_unchecked(src);
    assert!(c544_reads(&m, "main", "b", "move") >= 1, "{}", crate::mir_dump::dump(&m));
}

#[test]
fn counted544_pin_unique_local_by_value_is_a_move() {
    let src = "fn eb(a: Bytes): Int { bytes_len(a) }\npub fn main() { let b = bytes_new(4); print(eb(b)); }";
    let (_p, m) = lower_src(src);
    assert!(c544_reads(&m, "main", "b", "move") >= 1, "{}", crate::mir_dump::dump(&m));
    assert_eq!(c544_reads(&m, "main", "b", "copy"), 0, "{}", crate::mir_dump::dump(&m));
}

#[test]
fn counted544_pin_counted_root_assigned_while_a_view_is_live() {
    let src = c544_main("print(sf(sh(s), { s = \"zz\" + \"yy\"; 0 }));");
    assert!(has_view_error(&verify_unchecked(&src), "s", "temporary", "assigned"), "{:?}", verify_unchecked(&src));
    assert!(has_view_error(&verify_unchecked_opt(&src), "s", "temporary", "assigned"), "{:?}", verify_unchecked_opt(&src));
}

#[test]
fn counted544_pin_counted_root_passed_as_var_while_a_view_is_live() {
    let src = format!("{}fn gv(a: var Str): Int {{ 1 }}\npub fn main() {{ var s = \"ab\" + \"cd\"; print(sf(sh(s), gv(s))); }}", C544_HEAD);
    assert!(has_view_error(&verify_unchecked(&src), "s", "temporary", "passed as `var`"), "{:?}", verify_unchecked(&src));
}

#[test]
fn counted544_pin_resource_local_by_value_is_a_move() {
    let src = "resource type Link closes AppError { fd: Int, on_unwind(self) deadline 5 { discard self.close(); } }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\nfn shut(c: Link) { discard c.close(); }\npub fn main() { let c = Link{fd: 3}; shut(c); }";
    let (_p, m) = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    assert!(c544_reads(&m, "main", "c", "move") >= 1, "{}", crate::mir_dump::dump(&m));
    assert_eq!(c544_reads(&m, "main", "c", "copy"), 0, "{}", crate::mir_dump::dump(&m));
}

#[test]
fn counted544_pin_untyped_local_by_value_is_a_move() {
    // `mystery` is unknown, so the checker refuses the program and the local `x` has no type: class Unknown (lane 519 follows it).
    let m = lower_unchecked("fn id2(a: Int): Int { a }\npub fn main() { let x = mystery(1); print(id2(x)); }");
    let main = func(&m, "main");
    let x = main.locals.iter().position(|l| l.user && l.name == "x").expect("x");
    assert_eq!(main.locals[x].class, Class::Unknown, "{}", crate::mir_dump::dump(&m));
    assert!(c544_reads(&m, "main", "x", "move") >= 1, "{}", crate::mir_dump::dump(&m));
}

// ----- Lane 543 (D1): the whole binder of a `match` on a `borrow` value is a retained copy of the value under the borrow (the
// type `Tree`, class Counted, dropped at the arm's end), so a join of it with a payload verifies at both levels. The programs are
// lowered without the checker's verdict (lane 507's Shape R refuses them on the base), as lane 507x saw them. -----

const B543_HEAD: &str = "enum Tree { Leaf(Int), Node(Tree, Tree) }\nfn sum(t: borrow Tree): Int { match t { Tree::Leaf(n) => n, Tree::Node(a, b) => sum(a) + sum(b) } }\n";

fn b543_check(src: &str, f: &str, whole: &str) {
    let m = lower_unchecked(src);
    let dump = crate::mir_dump::dump(&m);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "level 0 (CAIMAN_MIR_OPT=0)\n{dump}");
    assert_eq!(verify_unchecked_opt(src), Vec::<String>::new(), "level 1 (CAIMAN_MIR_OPT=1)\n{dump}");
    // The whole binder is a Counted local of the type under the borrow, not a Borrow-class copy of the scrutinee.
    let func = func(&m, f);
    let l = func.locals.iter().find(|l| l.user && l.name == whole).expect("the whole binder");
    assert_eq!(l.class, Class::Counted, "the whole binder `{whole}` is a retained copy\n{dump}");
    assert_eq!(crate::mir_hir::show(&l.ty), "Tree", "the whole binder `{whole}` has the type under the borrow\n{dump}");
}

#[test]
fn b543_lowering_f1_01_join_of_a_payload_and_the_whole_binder_verifies_at_both_levels() {
    let src = format!("{B543_HEAD}fn g(t: borrow Tree): Tree {{ match t {{ Tree::Node(_, b) => b, other => other }} }}\npub fn main() {{ let t = Tree::Node(Tree::Leaf(1), Tree::Leaf(2)); print(sum(g(t))); }}\n");
    b543_check(&src, "g", "other");
}

#[test]
fn b543_lowering_f1_03_nested_match_on_the_whole_binder_verifies_at_both_levels() {
    let src = format!("{B543_HEAD}fn g(t: borrow Tree): Tree {{ match t {{ other => match other {{ Tree::Node(a, _) => a, o => o }} }} }}\npub fn main() {{ let t = Tree::Node(Tree::Leaf(1), Tree::Leaf(2)); print(sum(g(t))); }}\n");
    b543_check(&src, "g", "other");
}

#[test]
fn b543_lowering_f3_nested_match_does_not_consume_the_retained_copy() {
    // c543_10: `other` is matched and then read again; the nested `match other` reads it (copy), never moves it.
    let src = format!("{B543_HEAD}fn f(t: borrow Tree): Int {{ match t {{ other => {{ let k = match other {{ Tree::Node(a, _) => sum(a), o => sum(o) }}; k + sum(other) }} }} }}\npub fn main() {{ let t = Tree::Node(Tree::Leaf(1), Tree::Leaf(2)); print(f(t)); }}\n");
    let m = lower_unchecked(&src);
    let dump = crate::mir_dump::dump(&m);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "{dump}");
    assert_eq!(c544_reads(&m, "f", "other", "move"), 0, "the nested match consumed the whole binder\n{dump}");
    assert!(c544_reads(&m, "f", "other", "copy") >= 1, "{dump}");
}

// ----- B-2309 (RT1-06): tcp_read / stdin_read lower to Terminator::Suspend(Io) and trigger mir_verify backstop -----

#[test]
fn b2309_tcp_read_and_stdin_read_lower_to_suspend_io_and_trigger_verify_backstop() {
    let rt1_06b = include_str!("../tests/testing/redteam_tw9/rt1_06b_mir_tcp_stdin_mutate.cm");
    let (_p, mut m) = lower_src(rt1_06b);
    let dump = crate::mir_dump::dump(&m);
    assert!(dump.contains("suspend[Io] stdin_read("), "expected suspend[Io] stdin_read:\n{dump}");
    assert!(dump.contains("suspend[Io] tcp_read("), "expected suspend[Io] tcp_read:\n{dump}");
    assert!(!dump.contains("mutate stdin_read"), "unexpected mutate stdin_read:\n{dump}");
    assert!(!dump.contains("mutate tcp_read"), "unexpected mutate tcp_read:\n{dump}");
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());

    crate::mir_opt::optimize(&mut m);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());

    // Defense-in-depth mir_verify backstop: a live owned temporary across tcp_read / stdin_read (both Suspend and Mutate).
    let held_src = "\
fn take(b: Bytes, r: Result[IoError, Int]): Int { bytes_len(b) }
pub fn main() with Disk, Net, Suspend {
    var s = bytes_new(8);
    print(take(bytes_new(4), stdin_read(s, 0, 4)));
}
";
    let mut bad_m = lower_unchecked(held_src);
    let suspend_errs = crate::mir_verify::verify(&bad_m);
    assert!(
        suspend_errs.iter().any(|e| e.contains("is live across the suspension")),
        "expected mir_verify backstop on Suspend(Io) stdin_read, got {:?}",
        suspend_errs
    );

    // Also test hand-crafted StmtKind::Mutate with suspending name (`stdin_read`) triggers defense-in-depth backstop.
    let main_fn = bad_m.fns.iter_mut().find(|f| f.name == "main").expect("main");
    let buf_local = main_fn.locals.iter().position(|l| l.user && l.name == "s").expect("s");
    for blk in &mut main_fn.blocks {
        if let Terminator::Suspend { dest, callee, args, target, .. } = &blk.term {
            if callee == "stdin_read" {
                let d = *dest;
                let t = *target;
                let rest: Vec<Operand> = args.iter().skip(1).cloned().collect();
                blk.stmts.push(Stmt {
                    kind: StmtKind::Mutate { dest: d, local: buf_local, path: Vec::new(), name: "stdin_read".into(), args: rest, checked: true },
                    line: 1,
                    ticks: 1,
                });
                blk.term = Terminator::Goto(t);
                break;
            }
        }
    }
    let mutate_errs = crate::mir_verify::verify(&bad_m);
    assert!(
        mutate_errs.iter().any(|e| e.contains("is live across the suspension")),
        "expected mir_verify defense-in-depth backstop on Mutate stdin_read, got {:?}",
        mutate_errs
    );
}

// ----- B-992: Vec field path lowering, mir_verify R-VAR-4, and mir_exec parity -----

#[test]
fn b992_vec_field_path_lowers_verifies_and_executes_identically() {
    let src = "\
struct Item { x: Int, y: Int }
unique type Inner { slots: Vec[Int], items: Vec[Item] }
unique type State { slots: Vec[Int], inner: Inner }
fn step(var s: State): Int {
    s.slots[0] = 4;
    vec_push(s.slots, 9);
    vec_swap(s.slots, 0, 2);
    s.inner.items[0].x = 7;
    match vec_pop(s.slots) {
        Some(v) => v + s.inner.items[0].x + vec_len(s.slots),
        None => -1,
    }
}
pub fn main() {
    var s = State { slots: [1, 2], inner: Inner { slots: [5], items: [Item { x: 1, y: 2 }] } };
    print(step(s));
    print(s.slots[0], s.slots[1], s.inner.items[0].x);
}
";
    let (_p, mut m) = lower_src(src);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    crate::mir_opt::optimize(&mut m);
    assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    same_run(src);

    // mir_verify R-VAR-4 backstop: live view across s.slots mutation.
    let bad = "\
unique type State { slots: Vec[Int] }
pub fn main() {
    var s = State { slots: [1, 2] };
    let b = slice(s.slots, 0, 1);
    vec_push(s.slots, 3);
    print(vec_len(b));
}
";
    let errs = verify_unchecked(bad);
    assert!(
        errs.iter().any(|e| e.contains("changed by `vec_push`") && e.contains("of it is live")),
        "expected R-VAR-4 view liveness error on s.slots, got {:?}",
        errs
    );
}
