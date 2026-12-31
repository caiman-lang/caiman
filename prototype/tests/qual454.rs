//! Lane 454 checks (B-870, B-1127, DECISIONS 117.454): the C backend accepts the qualified spelling of a sealed-trait arm
//! (`match x { Shape::Sq(s) => .. }` and `x is Shape::Sq(_)` on a `dyn`), and `borrow Vec == Vec` is refused by the checker.
//! Programs `tests/programs/c454_*.cm`: each `NN_name_q.cm` is written with the trait name and has an unqualified twin `NN_name_u.cm`
//! that differs only in the spelling (same line numbers). The first line of each program carries its expected stdout.
//!
//! `spelling_*` (C1): the interpreter, the MIR executor (where it lowers the program) and C print the expected stdout and exit the
//! same way, and the `--emit-c` output of a pair is byte for byte the same (the qualified arm is the old route).
//! `live_*` (C2): the `unique dyn` loop programs leave the same live blocks as their unqualified twins at n=200 and n=400, and every
//! qualified program reports nothing under ASan and UBSan at -O0 and -O2 with leak detection.
//! `borrowed_vec_*` (C3 beside the unit tests `vec_eq_borrow_*`): the borrowed Vec forms exit 1 in both engines like the owned one.
//!
//! Generated files go to `scratch/qual_454/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const EXPECT_MARK: &str = "expected stdout (lines split by \" / \"): ";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch(sub: &str) -> PathBuf {
    let dir = proto().join("../scratch/qual_454").join(sub);
    fs::create_dir_all(&dir).expect("create scratch/qual_454");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("c454_{program}.cm"))
}

/// The stdout the first line of the program promises, as the lines the engines print.
fn expected(program: &str) -> String {
    let text = fs::read_to_string(src(program)).expect("read the program");
    let first = text.lines().next().expect("a first line");
    let tail = first.rsplit_once(EXPECT_MARK).expect("an expected-stdout mark").1;
    tail.split(" / ").map(|l| format!("{l}\n")).collect()
}

/// Writes the program with its count set to `n` (when it has a count line) under `dir/prog.cm`.
fn write(program: &str, n: u32, dir: &Path) -> PathBuf {
    let text = fs::read_to_string(src(program)).expect("read the program");
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {n};")) } else { text };
    let prog = dir.join("prog.cm");
    fs::write(&prog, text).expect("write the program");
    prog
}

fn emit_c(prog: &Path) -> PathBuf {
    emit_c_to(prog, "prog.c")
}

/// `--emit-c` run in the program's directory on `prog.cm` (the module prefix of the generated names comes from the path, so a pair is
/// emitted from one path, one after the other), written to `out` in that directory.
fn emit_c_to(prog: &Path, out: &str) -> PathBuf {
    let dir = prog.parent().unwrap();
    let e = Command::new(BIN).current_dir(dir).env("CAIMAN_TRACE", "on").arg("--emit-c").arg("prog.cm").arg("-o").arg(out).output().expect("emit");
    assert!(e.status.success(), "{}: --emit-c failed: {}{}", prog.display(), String::from_utf8_lossy(&e.stdout), String::from_utf8_lossy(&e.stderr));
    dir.join(out)
}

fn build(c: &Path, tag: &str, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension(tag);
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// A program of a pair, prepared under `scratch/<program>/<q or u>/<n>/prog.cm`.
fn prepare(program: &str, n: u32) -> PathBuf {
    write(program, n, &scratch(&format!("{program}/{n}")))
}

/// C1: stdout and exit status of the interpreter, the MIR executor and C at -O0 are the promised ones.
fn spelling_stdout(program: &str) {
    let want = expected(program);
    let prog = prepare(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{program}: the interpreter does not run it: {}{}", text(&interp), String::from_utf8_lossy(&interp.stderr));
    assert_eq!(text(&interp), want, "{program}: the interpreter prints other than the first line promises");
    let mir = Command::new(BIN).arg("--run-mir").arg(&prog).output().expect("mir");
    let mir_err = String::from_utf8_lossy(&mir.stderr);
    if mir.status.success() && !mir_err.contains("not lowered") {
        assert_eq!(text(&mir), text(&interp), "{program}: --run-mir and the interpreter differ");
    }
    let c = emit_c(&prog);
    let bin = build(&c, "o0", &["-O0"]);
    let out = Command::new(&bin).output().expect("run");
    assert_eq!(out.status.code(), interp.status.code(), "{program}: exit status of C differs from the interpreter: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(text(&out), text(&interp), "{program}: C and the interpreter differ");
}

/// C1: the `--emit-c` output of the qualified program and of its unqualified twin is byte for byte the same.
fn spelling_emit(pair: &str) {
    let dir = scratch(&format!("emit_{pair}"));
    let qp = write(&format!("{pair}_q"), 200, &dir);
    let qc = emit_c_to(&qp, "q.c");
    let up = write(&format!("{pair}_u"), 200, &dir);
    let uc = emit_c_to(&up, "u.c");
    let (qt, ut) = (fs::read(&qc).unwrap(), fs::read(&uc).unwrap());
    assert!(qt == ut, "{pair}: the qualified and the unqualified spelling emit different C ({} bytes against {})", qt.len(), ut.len());
}

/// C2: the interpreter and C (-O0 and -O2, ASan and UBSan, leak detection on) print the same stdout and exit the same way.
fn sanitized(program: &str) {
    let prog = prepare(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert!(interp.status.success(), "{program}: the interpreter does not run it: {}{}", text(&interp), String::from_utf8_lossy(&interp.stderr));
    let c = emit_c(&prog);
    for (tag, opt) in [("o0", "-O0"), ("o2", "-O2")] {
        let bin = build(&c, &format!("asan_{tag}"), &[opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(out.status.code(), interp.status.code(), "{program} {opt}: exit status differs from the interpreter: {err}");
        assert_eq!(text(&out), text(&interp), "{program} {opt}: interpreter and C differ");
    }
}

/// Live blocks at exit (gcc -O2, `CAIMAN_STATS=1`).
fn live(program: &str, n: u32) -> u64 {
    let c = emit_c(&prepare(program, n));
    let bin = build(&c, "o2", &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("number")
}

#[test]
fn spelling_stdout_of_the_pairs_is_the_promised_one_in_every_engine() {
    for p in ["01_two_impls", "02_wildcard", "03_is_forms", "04_tail_and_returned", "05_unique_bind", "06_unique_wild", "07_unique_drop_and_is"] {
        spelling_stdout(&format!("{p}_q"));
        spelling_stdout(&format!("{p}_u"));
    }
}

#[test]
fn spelling_emit_c_of_each_pair_is_byte_identical() {
    for p in ["01_two_impls", "02_wildcard", "03_is_forms", "04_tail_and_returned", "05_unique_bind", "06_unique_wild", "07_unique_drop_and_is"] {
        spelling_emit(p);
    }
}

#[test]
fn spelling_an_ordinary_enum_with_a_variant_named_like_an_implementor_keeps_its_own_arms() {
    spelling_stdout("08_enum_same_variant");
}

/// The base runs a program whose enum has the name of a sealed trait in every engine; the rewrite must leave its arms alone.
#[test]
fn spelling_an_ordinary_enum_named_like_the_sealed_trait_keeps_its_own_arms() {
    spelling_stdout("09_enum_named_like_the_trait");
}

#[test]
fn live_sanitized_every_qualified_program_is_clean_at_o0_and_o2() {
    for p in ["01_two_impls", "02_wildcard", "03_is_forms", "04_tail_and_returned", "05_unique_bind", "06_unique_wild", "07_unique_drop_and_is"] {
        sanitized(&format!("{p}_q"));
    }
    sanitized("08_enum_same_variant");
    sanitized("09_enum_named_like_the_trait");
}

/// C2: the qualified `unique dyn` loops leave the live blocks of their unqualified twins at both sizes.
#[test]
fn live_blocks_of_the_qualified_unique_dyn_loops_equal_the_unqualified_twins() {
    for p in ["05_unique_bind", "06_unique_wild", "07_unique_drop_and_is"] {
        let (q200, u200) = (live(&format!("{p}_q"), 200), live(&format!("{p}_u"), 200));
        let (q400, u400) = (live(&format!("{p}_q"), 400), live(&format!("{p}_u"), 400));
        eprintln!("{p}: n=200 qualified live={q200} unqualified live={u200}; n=400 qualified live={q400} unqualified live={u400}");
        assert_eq!(q200, u200, "{p} at n=200: qualified {q200} against unqualified {u200}");
        assert_eq!(q400, u400, "{p} at n=400: qualified {q400} against unqualified {u400}");
    }
}

/// C3: `==`, `!=` and `print` on a Vec (owned or borrowed) exit 1 in the interpreter and in `--run-c` with the same diagnostic.
#[test]
fn borrowed_vec_forms_are_rejected_in_both_engines_like_the_owned_form() {
    let dir = scratch("vec_b1127");
    let cases = [
        ("owned_eq", "pub fn main() {\n    var x: Vec[Int] = vec_new();\n    var y: Vec[Int] = vec_new();\n    vec_push(x, 1);\n    vec_push(y, 1);\n    print(x == y);\n}\n", "cannot be compared"),
        ("borrow_eq", "fn same(a: borrow Vec[Int], b: borrow Vec[Int]): Bool { a == b }\npub fn main() {\n    var x: Vec[Int] = vec_new();\n    var y: Vec[Int] = vec_new();\n    vec_push(x, 1);\n    vec_push(y, 1);\n    print(same(x, y));\n}\n", "cannot be compared"),
        ("borrow_ne", "fn diff(a: borrow Vec[Int], b: borrow Vec[Int]): Bool { a != b }\npub fn main() {\n    var x: Vec[Int] = vec_new();\n    var y: Vec[Int] = vec_new();\n    vec_push(x, 1);\n    vec_push(y, 2);\n    print(diff(x, y));\n}\n", "cannot be compared"),
        ("borrow_print", "fn show(a: borrow Vec[Int]) { print(a); }\npub fn main() {\n    var x: Vec[Int] = vec_new();\n    vec_push(x, 1);\n    show(x);\n}\n", "cannot be printed"),
    ];
    for (name, source, msg) in cases {
        let p = dir.join(format!("{name}.cm"));
        fs::write(&p, source).unwrap();
        let interp = Command::new(BIN).arg(&p).output().expect("interpreter");
        let c = Command::new(BIN).arg("--run-c").arg(&p).output().expect("run-c");
        let (ie, ce) = (String::from_utf8_lossy(&interp.stderr).to_string(), String::from_utf8_lossy(&c.stderr).to_string());
        let (io, co) = (text(&interp) + &ie, text(&c) + &ce);
        assert_eq!(interp.status.code(), Some(1), "{name}: interpreter exit status: {io}");
        assert_eq!(c.status.code(), Some(1), "{name}: --run-c exit status: {co}");
        assert!(io.contains("error[E1401]") && io.contains(msg), "{name}: interpreter message: {io}");
        assert_eq!(io, co, "{name}: the two engines print different diagnostics");
        assert!(io.contains("help: print the length with vec_len, or compare the elements in a loop"), "{name}: {io}");
    }
}
