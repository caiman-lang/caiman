//! Lane 112 (C1): the reproducers of the 13 blocking arena escapes of the lane 035 reviews (rounds 4 to 10,
//! `tools/arena_fuzz/corpus/escapes`, DECISIONS 103.78) are each rejected by the front end, and the 216 trait-free review
//! probes (`tools/arena_fuzz/corpus/probes`) are rejected or accepted as `corpus_classes.tsv` records; an accepted one is
//! run under ASan by the `arena_fuzz` gate step. `tests/arena_typed` holds lexical probes of the typed-region rules (lane 112, C4): each
//! names its verdict in line 1, and `non_lexical_typed_region_mutants_m1_m3_are_pinned` pins the non-lexical typed-region shapes
//! (where lane 111's lexical rules and `seeds 0..899` do not reject first) so mutants M1-M3 are killed with `first_code`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn corpus(sub: &str) -> Vec<PathBuf> {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("tools").join("arena_fuzz").join("corpus").join(sub);
    let mut v: Vec<PathBuf> = fs::read_dir(&d).expect("corpus dir").map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
    v.sort();
    v
}

fn accepted(p: &PathBuf) -> bool {
    Command::new(BIN).arg("--emit-c").arg(p).output().expect("run --emit-c").status.success()
}

#[test]
fn every_blocking_escape_reproducer_is_rejected() {
    let files = corpus("escapes");
    assert!(files.len() >= 15, "only {} escape reproducers", files.len());
    let open: Vec<String> = files.iter().filter(|p| accepted(p)).map(|p| p.display().to_string()).collect();
    assert!(open.is_empty(), "escape reproducers accepted again: {:?}", open);
}

#[test]
fn every_review_probe_keeps_its_recorded_class() {
    let tsv = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("tools").join("arena_fuzz").join("corpus_classes.tsv")).expect("corpus_classes.tsv");
    let files = corpus("probes");
    assert_eq!(files.len(), 216, "the trait-free review probes");
    let mut changed = Vec::new();
    for p in &files {
        let key = format!("probes/{}", p.file_name().unwrap().to_string_lossy());
        let class = tsv.lines().find(|l| l.starts_with(&format!("{}\t", key))).and_then(|l| l.split('\t').nth(1)).unwrap_or("").to_string();
        let now = if accepted(p) { "OK" } else { "REJECT" };
        if class != now {
            changed.push(format!("{}: recorded {}, now {}", key, class, now));
        }
    }
    assert!(changed.is_empty(), "{:?}", changed);
}

#[test]
fn every_typed_region_probe_has_its_verdict() {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("arena_typed");
    let mut files: Vec<PathBuf> = fs::read_dir(&d).expect("probe dir").map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
    files.sort();
    assert!(files.len() >= 15, "only {} typed-region probes", files.len());
    let mut bad = Vec::new();
    for p in &files {
        let first = fs::read_to_string(p).expect("read").lines().next().unwrap_or("").to_string();
        let expect = first.split("expect=").nth(1).unwrap_or("").trim().to_string();
        let out = Command::new(BIN).arg("--emit-c").arg(p).output().expect("run --emit-c");
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        match (expect.as_str(), out.status.success()) {
            ("ok", true) => {}
            ("ok", false) => bad.push(format!("{}: rejected: {}", name, err.lines().next().unwrap_or(""))),
            (_, true) => bad.push(format!("{}: ACCEPTED, expected {}", name, expect)),
            (code, false) if !err.contains(&format!("error[{}]", code)) => bad.push(format!("{}: expected {}, got {}", name, code, err.lines().next().unwrap_or(""))),
            _ => {}
        }
    }
    assert!(bad.is_empty(), "{:?}", bad);
}

/// B-755: non-lexical typed-region checks of lane 112 (mutants M1-M3) where lane 111's lexical rules (`E0201`, `E0203`,
/// by-value `R-REG-3`, direct `arena_block` escape) and `tools/arena_fuzz` seeds `0..899` do not reject first. Each reject
/// asserts its exact `first_code` (so an unrelated ownership/var diagnostic cannot mask it); positive controls run on all
/// three engines (interpreter, `--run-mir`, `--run-c`) and C under ASan+UBSan with `-DRT_FRAME_POISON`.
#[test]
fn non_lexical_typed_region_mutants_m1_m3_are_pinned() {
    let s = common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/b755_m1_m3"), "run");
    let first_code = |err: &str| {
        err.lines()
            .find_map(|l| l.strip_prefix("error[").and_then(|r| r.split(']').next()))
            .unwrap_or("none")
            .to_string()
    };

    let rejects_first = |name: &str, src: &str, want: &str| {
        let cm = s.join(format!("{name}.cm"));
        fs::write(&cm, src).expect("write cm");
        let emit = Command::new(BIN).arg("--emit-c").arg(&cm).output().expect("run --emit-c");
        let err = String::from_utf8_lossy(&emit.stderr);
        assert!(!emit.status.success(), "{name}: ACCEPTED by --emit-c, expected first code {want}");
        assert_eq!(first_code(&err), want, "{name}: wrong first code in --emit-c:\n{err}");
        let interp = Command::new(BIN).arg(&cm).output().expect("run interpreter");
        let ierr = String::from_utf8_lossy(&interp.stderr);
        assert!(!interp.status.success(), "{name}: ACCEPTED by interpreter, expected first code {want}");
        assert_eq!(first_code(&ierr), want, "{name}: wrong first code in interpreter:\n{ierr}");
    };

    let accepts_3_engines_asan = |name: &str, src: &str, want: &str| {
        let cm = s.join(format!("{name}.cm"));
        fs::write(&cm, src).expect("write cm");

        let interp = Command::new(BIN).arg(&cm).output().expect("run interpreter");
        assert!(interp.status.success(), "{name}: interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
        assert_eq!(String::from_utf8_lossy(&interp.stdout).trim(), want, "{name}: interpreter stdout");

        let mir = Command::new(BIN).arg("--run-mir").arg(&cm).output().expect("run --run-mir");
        assert!(mir.status.success(), "{name}: --run-mir failed: {}", String::from_utf8_lossy(&mir.stderr));
        assert_eq!(String::from_utf8_lossy(&mir.stdout).trim(), want, "{name}: --run-mir stdout");

        let run_c_dir = s.join(format!("{name}_rc"));
        fs::create_dir_all(&run_c_dir).expect("mkdir run_c");
        let run_c = Command::new(BIN).arg("--run-c").arg(&cm).current_dir(&run_c_dir).output().expect("run --run-c");
        assert!(run_c.status.success(), "{name}: --run-c failed: {}", String::from_utf8_lossy(&run_c.stderr));
        assert_eq!(String::from_utf8_lossy(&run_c.stdout).trim(), want, "{name}: --run-c stdout");

        let c = s.join(format!("{name}.c"));
        let emit = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("run --emit-c -o");
        assert!(emit.status.success(), "{name}: --emit-c -o failed: {}", String::from_utf8_lossy(&emit.stderr));
        let bin = s.join(format!("{name}.asan"));
        let g = Command::new("gcc")
            .args(["-O0", "-g", "-w", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"])
            .arg("-o")
            .arg(&bin)
            .arg(&c)
            .args(["-lpthread", "-lm"])
            .output()
            .expect("run gcc");
        assert!(g.status.success(), "{name}: gcc asan failed: {}", String::from_utf8_lossy(&g.stderr));
        let r = Command::new(&bin).output().expect("run asan binary");
        let rerr = String::from_utf8_lossy(&r.stderr);
        if let Some(msg) = common::sanitizer_setup_error(&rerr) {
            panic!("{name}: {msg}");
        }
        assert!(r.status.success(), "{name}: asan binary failed: {rerr}");
        assert!(rerr.is_empty(), "{name}: unexpected asan stderr: {rerr}");
        assert_eq!(String::from_utf8_lossy(&r.stdout).trim(), want, "{name}: asan stdout");
    };

    // M1: `unify` compares `Ty::At` regions (`(Ty::At(x, r), Ty::At(y, s)) if r == s` and `(Ty::At(_, r), _) | (_, Ty::At(_, r))`).
    // `join_regions` leaves `Ty::Cell` unwidened, and values never leave their arena block, so only `unify` rejects these.
    rejects_first(
        "m1_unify_two_regions_cell_join",
        "struct Leaf { x: Int }\nstruct Node { c: Cell[Leaf]@ }\npub fn main() {\n    arena o {\n        let no = Node.new_in(o);\n        arena i {\n            let ni = Node.new_in(i);\n            let c = if true { no.c } else { ni.c };\n            print(c.get().x);\n        };\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m1_unify_region_vs_plain_cell_join",
        "struct Leaf { x: Int }\nstruct Node { c: Cell[Leaf]@ }\nstruct Plain { c: Cell[Leaf] }\npub fn main() {\n    arena a {\n        let p = Plain.new_in(a);\n        let n = Node.new_in(a);\n        let c = if true { p.c } else { n.c };\n        print(c.get().x);\n    };\n}\n",
        "E0202",
    );

    // M2: `bind` checks `var_scope` level and `unify` narrows `common_scope` on `Var-Var` in both branch orders.
    rejects_first(
        "m2_bind_level_check_option_inside_arena",
        "struct Node { x: Int }\npub fn main() {\n    let o = None;\n    arena a {\n        let n = Node.new_in(a, x: 1);\n        let p = if true { o } else { Some(n) };\n        print(1);\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m2_bind_level_check_result_bytes_escape",
        "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\npub fn main() {\n    let o = Err(\"none\");\n    arena a {\n        var b = bytes_new_in(a, 8);\n        bytes_set(b, 0, 42);\n        discard if true { o } else { Ok(b) };\n    };\n    match o {\n        Ok(z) => print(widen(bytes_get(z, 0))),\n        Err(e) => print(0),\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m2_common_scope_var_var_order1",
        "struct Node { x: Int }\npub fn main() {\n    let o = None;\n    arena a {\n        let i = None;\n        let n = Node.new_in(a, x: 1);\n        let p = if true { i } else { o };\n        let q = if true { i } else { Some(n) };\n        print(1);\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m2_common_scope_var_var_order2",
        "struct Node { x: Int }\npub fn main() {\n    let o = None;\n    arena a {\n        let i = None;\n        let n = Node.new_in(a, x: 1);\n        let p = if true { o } else { i };\n        let q = if true { Some(n) } else { i };\n        print(1);\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m2_common_scope_var_var_result_bytes_order1",
        "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\npub fn main() {\n    let o = Err(\"none\");\n    arena a {\n        let i = Err(\"none\");\n        var b = bytes_new_in(a, 8);\n        bytes_set(b, 0, 42);\n        discard if true { i } else { o };\n        discard if true { i } else { Ok(b) };\n    };\n    match o {\n        Ok(z) => print(widen(bytes_get(z, 0))),\n        Err(e) => print(0),\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m2_common_scope_var_var_result_bytes_order2",
        "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\npub fn main() {\n    let o = Err(\"none\");\n    arena a {\n        let i = Err(\"none\");\n        var b = bytes_new_in(a, 8);\n        bytes_set(b, 0, 42);\n        discard if true { o } else { i };\n        discard if true { Ok(b) } else { i };\n    };\n    match o {\n        Ok(z) => print(widen(bytes_get(z, 0))),\n        Err(e) => print(0),\n    };\n}\n",
        "E0202",
    );

    // M3: non-lexical typed-region rules absent from seeds `0..899` (`check_insts`, `?` into `try`, `?` via `convert`,
    // `?` on unresolved plain error without `E0111` masking, `borrow[b]` multi-arena `arg_region`, outer-into-inner `Cell`,
    // `put_region`/`lift` on destructured fields, and `dyn` match/convert).
    rejects_first(
        "m3_generic_borrow_type_arg_check_insts",
        "fn len_of[T](x: borrow T): Int { 0 }\nfn fill(b: var Bytes) { bytes_set(b, 0, 7); }\npub fn main() {\n    arena a { var b = bytes_new_in(a, 8); fill(b); print(len_of(b)); };\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_question_arena_err_into_outer_try",
        "unique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nfn fill(b: var Bytes) { bytes_set(b, 0, 42); }\npub fn main() {\n    let t: Result[Boom, Int] = try {\n        let n = arena a {\n            var x = bytes_new_in(a, 8); fill(x);\n            let r: Result[Boom, Int] = Err(Boom.new_in(a, b: x));\n            r?\n        };\n        Ok(n)\n    };\n    match t { Ok(v) => print(v), Err(e) => { let Boom { b } = e; print(widen(bytes_get(b, 0))) } }\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_question_convert_arena_err",
        "unique type Boom { b: Bytes }\nimpl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\nstruct OutErr { code: Int }\nimpl Error for OutErr { code: \"E_OUT\", retryable: false, personal: false }\nimpl Convert[Boom, OutErr] for Boom { fn convert(own self): OutErr { let Boom { b } = self; OutErr { code: bytes_len(b) } } }\nfn fill(b: var Bytes) { bytes_set(b, 0, 42); }\nfn g(): Result[OutErr, Int] {\n    arena a {\n        var x = bytes_new_in(a, 8); fill(x);\n        let r: Result[Boom, Int] = Err(Boom.new_in(a, b: x));\n        let k = r?;\n        Ok(k)\n    }\n}\npub fn main() {\n    match g() { Ok(v) => print(v), Err(e) => print(e.code) }\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_question_unresolved_plain_err_no_e0111",
        "struct Tag { n: Int }\nimpl Error for Tag { code: \"E_TAG\", retryable: false, personal: false }\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\nfn g(): Result[Tag, Int] {\n    arena a {\n        var r = Err(\"none\");\n        var i = 0;\n        var acc = 0;\n        while i < 2 {\n            let k = match r { Ok(q) => q?, Err(s) => 0 };\n            acc = acc + k;\n            if i == 0 { r = Ok(Err(Tag.new_in(a, n: 42))); }\n            i = i + 1;\n        }\n        Ok(acc)\n    }\n}\npub fn main() {\n    match g() { Ok(v) => print(v), Err(e) => print(e.n) }\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_borrow_call_result_arg_region",
        "fn fill(b: var Bytes) { bytes_set(b, 0, 7); }\nfn first(b: borrow Bytes, c: borrow Bytes): borrow[b] Bytes { b }\npub fn main() {\n    arena o {\n        var x = bytes_new_in(o, 8); fill(x);\n        let k = arena i {\n            var y = bytes_new_in(i, 8); fill(y);\n            first(x, y)\n        };\n        print(widen(bytes_get(k, 0)));\n    };\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_cell_invariance_outer_into_inner",
        "struct Leaf { x: Int }\nstruct Node { c: Cell[Leaf]@ }\npub fn main() {\n    arena o {\n        let l = Leaf.new_in(o, x: 5);\n        arena i {\n            let n = Node.new_in(i);\n            n.c.set(l);\n            print(n.c.get().x);\n        };\n    };\n}\n",
        "E0204",
    );
    rejects_first(
        "m3_destructured_field_of_new_in_heap_bytes",
        "unique type U { b: Bytes, n: Int }\npub fn main() {\n    let b2 = arena a {\n        let v = U.new_in(a, b: bytes_new(8), n: 1);\n        let U { b, n } = v;\n        b\n    };\n    print(bytes_len(b2));\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_dyn_holder_match_binder_leaves_block",
        "sealed trait Shape { fn area(borrow self): Int; }\nunique type Sq { side: Int, data: Bytes }\nimpl Shape for Sq { fn area(borrow self): Int { self.side } }\nunique type H { d: unique dyn Shape }\nfn mk(): unique dyn Shape { Sq { side: 3, data: bytes_new(8) } }\npub fn main() {\n    let s = arena a { let h = H.new_in(a, d: mk()); let H { d } = h; match d { Sq(q) => q } };\n    let Sq { side, data } = s;\n    print(side + bytes_len(data));\n}\n",
        "E0202",
    );
    rejects_first(
        "m3_dyn_holder_converted_leaves_block",
        "sealed trait Shape { fn area(borrow self): Int; }\nstruct P { x: Int }\nimpl Shape for P { fn area(borrow self): Int { self.x } }\nstruct H { d: dyn Shape }\npub fn main() {\n    let d2 = arena a { let s: dyn Shape = P { x: 5 }; let h = H.new_in(a, d: s); let e: dyn Shape = h.d; e };\n    print(d2.area());\n}\n",
        "E0202",
    );

    // Positive controls for M1-M3: same-arena Cell join, outer+inner Bytes join used inside inner, and outer Option with plain literal.
    accepts_3_engines_asan(
        "pos_cell_same_arena_join",
        "struct Leaf { x: Int }\nstruct Node { c: Cell[Leaf]@ }\npub fn main() {\n    arena a {\n        let n1 = Node.new_in(a);\n        let n2 = Node.new_in(a);\n        n1.c.set(Leaf.new_in(a, x: 42));\n        let c = if true { n1.c } else { n2.c };\n        print(c.get().x);\n    };\n}\n",
        "42",
    );
    accepts_3_engines_asan(
        "pos_join_outer_inner_bytes_used_inside",
        "fn fill(b: var Bytes) { bytes_set(b, 0, 7); }\npub fn main() {\n    arena o {\n        var x = bytes_new_in(o, 8); fill(x);\n        arena i {\n            var y = bytes_new_in(i, 8); fill(y);\n            let k = 1;\n            let z = if k > 0 { x } else { y };\n            print(widen(bytes_get(z, 0)));\n        };\n    };\n}\n",
        "7",
    );
    accepts_3_engines_asan(
        "pos_outer_option_with_plain_literal",
        "struct Leaf { x: Int }\npub fn main() {\n    let o = None;\n    let p = arena a {\n        if false { o } else { Some(Leaf { x: 42 }) }\n    };\n    match p { Some(l) => print(l.x), None => print(0) };\n}\n",
        "42",
    );
}
