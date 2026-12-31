//! Lane 342 (B-984; DECISIONS 117.342): the erased `Classified[T]` wrapper, the confined raw unwrap and the decode check.
//!
//! C2 (memory): a C program that wraps and reveals N `Int` values in a loop is built from `--emit-c` and run under
//! `gcc -O0 -fsanitize=address,undefined` with leak detection on, once with N = 1,000 and once with N = 100,000, with
//! `CAIMAN_STATS_JSON` set: the checksum is right in both runs, `peak_live_bytes` differs by at most 4,096, and the sanitizers
//! report nothing. A second program wraps, copies, stores, sends and reveals `Str` values. The emitted C and `--emit-mir` hold no
//! call, helper or allocation named for `classify` or `__cls_unwrap`.
//! C3 (confined reveal): `__cls_unwrap` is E1501 from the default package, a named package, a `test` block and a std file other
//! than classified.cm, and as the name of a program's own function, under the interpreter and under `--run-c`; `cls_reveal_*`
//! compiles from the same places.
//! C4 (decode check): see the second half of this file.
//!
//! Generated files go to `scratch/classified_342/` (git-ignored).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const MSG: &str = "__cls_unwrap is only available inside package std; use cls_reveal_str or cls_reveal_int";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo() -> PathBuf {
    proto().parent().expect("the repository root").to_path_buf()
}

fn tree(rel: &str) -> PathBuf {
    proto().join("tests/classified_342_pkg").join(rel)
}

fn scratch() -> PathBuf {
    let d = repo().join("scratch/classified_342");
    std::fs::create_dir_all(&d).expect("scratch/classified_342");
    d
}

fn scratch_file(name: &str, body: &str) -> PathBuf {
    let path = scratch().join(name);
    std::fs::write(&path, body).expect("write the scratch program");
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// `caiman-proto [args] file`, run from the prototype directory.
fn proto_run(args: &[&str], file: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(file).current_dir(proto());
    output_within(&mut cmd, scaled(240), &format!("caiman-proto {:?} {}", args, file.display())).unwrap_or_else(|e| panic!("{e}"))
}

/// Both engines: the interpreter and `--run-c`.
fn on_both(file: &Path) -> [(&'static str, Output); 2] {
    [("interpreter", proto_run(&[], file)), ("--run-c", proto_run(&["--run-c"], file))]
}

fn assert_e1501(file: &Path) {
    for (engine, out) in on_both(file) {
        assert_ne!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(all.contains("error[E1501]") && all.contains(MSG), "{engine}: {}", report(&out));
    }
}

fn assert_runs(file: &Path, want: &str) {
    for (engine, out) in on_both(file) {
        assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert!(text(&out.stdout).lines().any(|l| l == want), "{engine}: wanted a line `{want}`: {}", report(&out));
    }
}

// ----- C3: the raw unwrap is confined to std/classified.cm (D4) -----

const DEFAULT_BAD: &str = "pub fn main() {\n    let c = classify(\"4111\");\n    print(__cls_unwrap(c));\n}\n";

const OWN_FN: &str = "fn __cls_unwrap(n: Int): Int {\n    n\n}\npub fn main() {\n    print(__cls_unwrap(1));\n}\n";

const NAME_AS_VALUE: &str = "fn run(f: Int) {\n    print(f);\n}\npub fn main() {\n    let g = __cls_unwrap;\n    run(1);\n}\n";

const DEFAULT_OK: &str = "import std.classified;\n\
pub fn main() with Suspend {\n    let audit = channel(2, Block);\n    let c = classify(\"4111\");\n    match cls_reveal_str(c, audit, 1, 2, 3, 4) {\n        Ok(s) => { print(s); },\n        Err(e) => { print(\"refused\"); },\n    }\n}\n";

#[test]
fn raw_unwrap_from_the_default_package_is_e1501() {
    assert_e1501(&scratch_file("default_bad.cm", DEFAULT_BAD));
}

#[test]
fn raw_unwrap_from_a_named_package_is_e1501() {
    assert_e1501(&tree("named_bad/app/main.cm"));
}

/// Lane 351 (DECISIONS 117.351 D1) keeps this row true: the tree's own `std/` claims `package = "std"` outside the toolchain's std
/// root, so the loader refuses its manifest with E1501 before the file can name the raw unwrap. The rule for a std file other than
/// classified.cm is kept by the in-memory rows `cls_351_restricted_intrinsics_in_another_std_file_are_e1501` (pkg_tests.rs).
#[test]
fn claiming_package_std_outside_toolchain_is_e1501() {
    // Lane 351: the tree is written at run time (no tracked tree claims the name std), with the files lane 342 tracked.
    let root = scratch().join("std_other");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("app")).expect("app/");
    std::fs::create_dir_all(root.join("std")).expect("std/");
    std::fs::write(root.join("app/caiman.toml"), "package = \"app\"\nlayer = 3\ndepends = [\"std\"]\nexposes = [\"main\"]\nshared = [\"std\"]\n").expect("write");
    std::fs::write(root.join("app/main.cm"), "import std.other;\n\npub fn main() {\n    print(1);\n}\n").expect("write");
    std::fs::write(root.join("std/caiman.toml"), "package = \"std\"\nlayer = 1\nexposes = [\"*\"]\n").expect("write");
    std::fs::write(root.join("std/other.cm"), "fn other_peek(c: borrow Classified[Int]): Int {\n    __cls_unwrap(c)\n}\n").expect("write");
    let f = root.join("app/main.cm");
    let out = proto_run(&[], &f);
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(all.contains("error[E1501]") && all.contains("package std is the toolchain's") && all.contains("std_other/std/caiman.toml"), "{}", report(&out));
}

#[test]
fn a_programs_own_function_named_cls_unwrap_is_e1501() {
    assert_e1501(&scratch_file("own_fn.cm", OWN_FN));
}

#[test]
fn the_name_as_a_value_is_e1501() {
    assert_e1501(&scratch_file("name_value.cm", NAME_AS_VALUE));
}

#[test]
fn raw_unwrap_inside_a_test_block_is_e1501() {
    let f = scratch_file("test_block_bad.cm", "test \"peek\" {\n    let c = classify(5);\n    check __cls_unwrap(c) == 5;\n}\n");
    let out = proto_run(&["test"], &f);
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(all.contains("E1501") && all.contains(MSG), "{}", report(&out));
}

#[test]
fn the_audited_reveal_compiles_and_runs_from_the_default_package() {
    assert_runs(&scratch_file("default_ok.cm", DEFAULT_OK), "4111");
}

#[test]
fn the_audited_reveal_compiles_and_runs_from_a_named_package() {
    assert_runs(&tree("named_ok/app/main.cm"), "4111");
}

#[test]
fn the_audited_reveal_compiles_and_runs_from_a_test_block() {
    let body = "import std.classified;\ntest \"reveal\" {\n    let audit = channel(2, Block);\n    let c = classify(5);\n    match cls_reveal_int(c, audit, 1, 2, 3, 4) {\n        Ok(n) => { check n == 5; },\n        Err(e) => { check false; },\n    }\n}\n";
    let f = scratch_file("test_block_ok.cm", body);
    let out = proto_run(&["test"], &f);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(text(&out.stdout).contains("test result: ok"), "{}", report(&out));
}

/// The names of `__cls_unwrap` in std/classified.cm sit in the bodies of the five `cls_` functions that may hold the payload.
#[test]
fn the_unwrap_appears_only_in_the_bodies_of_the_reveal_mask_and_compare_functions() {
    let src = std::fs::read_to_string(repo().join("std/classified.cm")).expect("std/classified.cm");
    let mut current = String::new();
    let mut hits: Vec<(String, usize)> = Vec::new();
    for (i, line) in src.lines().enumerate() {
        if let Some(rest) = line.strip_prefix("fn ") {
            current = rest.split('(').next().unwrap_or("").to_string();
        }
        let code = line.split("//").next().unwrap_or("");
        if code.contains("__cls_unwrap") {
            hits.push((current.clone(), i + 1));
        }
    }
    let allowed = ["cls_mask_last", "cls_same_str", "cls_same_int", "cls_reveal_str", "cls_reveal_int"];
    assert!(!hits.is_empty());
    for (f, line) in &hits {
        assert!(allowed.contains(&f.as_str()), "__cls_unwrap on line {line} in `{f}`, which may not hold a payload");
    }
    for f in allowed {
        assert!(hits.iter().any(|(g, _)| g == f), "`{f}` does not use __cls_unwrap");
    }
}

// ----- C2: no call, helper or allocation for the erased wrapper; sanitizers and counters -----

/// An Int loop: N wrapped values, each revealed once through the audit channel; the checksum is the sum of 0 to N - 1.
const INT_LOOP: &str = "import std.classified;\n\
pub fn main() with Suspend {\n    let audit = channel(4, Block);\n    let n = 1000;\n    var sum = 0;\n    var i = 0;\n    while i < n {\n        let c = classify(i);\n        match cls_reveal_int(c, audit, 1, 2, i, 3) {\n            Ok(v) => { sum = sum + v; },\n            Err(e) => { sum = -1; },\n        }\n        discard try_recv(audit);\n        i = i + 1;\n    }\n    print(sum);\n}\n";

/// A Str program: wrap literals, copy the wrapper, store it in a struct, send it, receive it, reveal it.
const STR_PROGRAM: &str = "import std.classified;\n\
struct Card { pan: Classified[Str], cents: Int }\n\
fn pass(c: Classified[Str]): Classified[Str] {\n    c\n}\n\
fn make(s: Str, n: Int): Card {\n    Card { pan: classify(s), cents: n }\n}\n\
pub fn main() with Suspend {\n    let audit = channel(8, Block);\n    let wire = channel(8, Block);\n    let s = \"4111111111111111\";\n    let w = classify(s);\n    let copy = pass(w);\n    let card = make(\"5500005555555559\", 250);\n    let held = card.pan;\n    discard send(wire, copy);\n    discard send(wire, held);\n    let a = recv(wire);\n    let b = recv(wire);\n    match cls_reveal_str(a, audit, 1, 1, 1, 1) {\n        Ok(x) => { print(x); },\n        Err(e) => { print(\"refused\"); },\n    }\n    match cls_reveal_str(b, audit, 1, 1, 2, 1) {\n        Ok(x) => { print(x); },\n        Err(e) => { print(\"refused\"); },\n    }\n    print(cls_mask_last(w, 4));\n    print(cls_mask_full(w));\n    print(cls_same_str(a, w));\n    print(s);\n    print(card.cents);\n}\n";

struct CRun {
    stdout: String,
    peak: u64,
    c_text: String,
}

fn emit_c(prog: &Path, name: &str) -> (PathBuf, String) {
    let c = scratch().join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(prog).arg("-o").arg(&c).current_dir(proto()).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", report(&emit));
    let body = std::fs::read_to_string(&c).expect("read the emitted C");
    (c, body)
}

/// Emits C, builds it with gcc -O0 and ASan plus UBSan, runs it with leak detection and `CAIMAN_STATS_JSON`.
fn sanitized_run(prog: &Path, name: &str) -> CRun {
    let (c, c_text) = emit_c(prog, name);
    let bin = scratch().join(name);
    let cc = Command::new("gcc")
        .args(["-O0", "-g", "-w", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let json = scratch().join(format!("{name}.stats.json"));
    let _ = std::fs::remove_file(&json);
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS_JSON", &json)
        .output()
        .expect("run the program");
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "the program failed: {}", report(&out));
    assert!(!stderr.contains("Sanitizer") && !stderr.contains("runtime error"), "a sanitizer reported: {stderr}");
    let record = std::fs::read_to_string(&json).expect("the stats record");
    let peak = record
        .split("\"peak_live_bytes\":")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|d| d.parse().ok())
        .unwrap_or_else(|| panic!("no peak_live_bytes in {record}"));
    CRun { stdout: text(&out.stdout), peak, c_text }
}

/// The number of lines of `haystack` that name `classify` or `__cls_unwrap`.
fn named_lines(haystack: &str) -> usize {
    haystack.lines().filter(|l| l.contains("classify") || l.contains("__cls_unwrap")).count()
}

#[test]
fn int_loop_checksum_peak_and_sanitizers() {
    let small = scratch_file("int_loop_1000.cm", INT_LOOP);
    let big = scratch_file("int_loop_100000.cm", &INT_LOOP.replace("let n = 1000;", "let n = 100000;"));
    let a = sanitized_run(&small, "int_loop_1000");
    let b = sanitized_run(&big, "int_loop_100000");
    assert_eq!(a.stdout.lines().last(), Some("499500"), "{}", a.stdout);
    assert_eq!(b.stdout.lines().last(), Some("4999950000"), "{}", b.stdout);
    eprintln!("int loop: N=1000 peak_live_bytes={} ; N=100000 peak_live_bytes={}", a.peak, b.peak);
    assert!(a.peak.abs_diff(b.peak) <= 4096, "peak_live_bytes grew with N: {} vs {}", a.peak, b.peak);
    assert_eq!(named_lines(&a.c_text), 0, "the emitted C names classify or __cls_unwrap");
}

#[test]
fn str_program_runs_clean_under_the_sanitizers_and_matches_the_interpreter() {
    let prog = scratch_file("str_program.cm", STR_PROGRAM);
    let c = sanitized_run(&prog, "str_program");
    let interp = proto_run(&[], &prog);
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), c.stdout, "interpreter and C disagree");
    let lines: Vec<&str> = c.stdout.lines().collect();
    assert_eq!(lines, ["4111111111111111", "5500005555555559", "****1111", "****", "true", "4111111111111111", "250"], "{}", c.stdout);
    assert_eq!(named_lines(&c.c_text), 0, "the emitted C names classify or __cls_unwrap");
}

#[test]
fn the_mir_has_no_call_or_builtin_for_the_wrapper() {
    for (name, body) in [("int_loop_mir", INT_LOOP), ("str_program_mir", STR_PROGRAM)] {
        let prog = scratch_file(&format!("{name}.cm"), body);
        let out = proto_run(&["--emit-mir"], &prog);
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        let mir = text(&out.stdout);
        assert!(mir.lines().count() > 10, "no MIR printed: {mir}");
        assert_eq!(named_lines(&mir), 0, "the MIR names classify or __cls_unwrap:\n{mir}");
        let run = proto_run(&["--run-mir"], &prog);
        assert_eq!(run.status.code(), Some(0), "{}", report(&run));
    }
}

// ----- C4: the decode check (D7) -----

fn all_text(out: &Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

#[test]
fn a_listed_field_with_a_plain_type_is_e1401_naming_the_key() {
    let out = proto_run(&[], &tree("registry_fail/app/main.cm"));
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    let all = all_text(&out);
    assert!(all.contains("error[E1401]") && all.contains("classified_fields") && all.contains("`pan`") && all.contains("caiman.toml"), "{}", report(&out));
    // the same under --run-c
    let c = proto_run(&["--run-c"], &tree("registry_fail/app/main.cm"));
    assert_ne!(c.status.code(), Some(0), "{}", report(&c));
    assert!(all_text(&c).contains("error[E1401]"), "{}", report(&c));
}

#[test]
fn a_listed_field_with_a_classified_type_compiles() {
    assert_runs(&tree("registry_ok/app/main.cm"), "1");
}

#[test]
fn a_package_without_the_key_compiles_the_plain_struct_as_before() {
    assert_runs(&tree("registry_none/app/main.cm"), "1");
}

#[test]
fn a_manifest_key_that_is_not_known_is_still_an_error() {
    let out = proto_run(&[], &tree("unknown_key/app/main.cm"));
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    assert!(all_text(&out).contains("manifest key `peers` has a bad value"), "{}", report(&out));
}

/// `decode` of a struct with a `Classified[Str]` field and an `Int` field: both engines print the masked text and the amount, and
/// the number itself is in no output.
#[test]
fn decode_fills_a_classified_str_field_and_the_number_is_never_printed() {
    let f = tree("decode/app/main.cm");
    for (engine, out) in on_both(&f) {
        assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert!(text(&out.stdout).lines().any(|l| l == "ann ****1111 5"), "{engine}: {}", report(&out));
        assert!(!all_text(&out).contains("4111111111111111"), "{engine}: the number reached the output: {}", report(&out));
    }
}

#[test]
fn decode_fills_a_classified_int_field() {
    let body = "import std.classified;\nstruct Wire { name: Str, balance: Classified[Int], amount: Int }\n\
pub fn main() {\n    let raw = raw_input(\"name=ann;balance=12345;amount=5\");\n    match decode[Wire](raw) {\n        Ok(w) => {\n            let b = w.balance;\n            let want = classify(12345);\n            print(cls_same_int(b, want), w.amount);\n        },\n        Err(e) => { print(\"decode failed\"); },\n    }\n}\n";
    assert_runs(&scratch_file("decode_int.cm", body), "true 5");
}

#[test]
fn decode_of_a_missing_classified_field_is_a_decode_error_on_both_engines() {
    let body = "import std.classified;\nstruct Wire { name: Str, pan: Classified[Str] }\n\
pub fn main() {\n    let raw = raw_input(\"name=ann\");\n    match decode[Wire](raw) {\n        Ok(w) => { print(\"decoded\"); },\n        Err(e) => { print(\"decode failed\"); },\n    }\n}\n";
    assert_runs(&scratch_file("decode_missing.cm", body), "decode failed");
}

/// A `Classified[Int]` field with a text that is not a number is a decode error on all three engines (Opus validation, B3: the
/// MIR once decoded it as text).
#[test]
fn decode_of_a_malformed_classified_int_is_the_same_on_the_interpreter_c_and_mir() {
    let body = "import std.classified;\nstruct Wire { pin: Classified[Int], amount: Int }\n\
pub fn main() {\n    let raw = raw_input(\"pin=abc;amount=5\");\n    match decode[Wire](raw) {\n        Ok(w) => { print(\"accepted a non-number pin\", w.amount); },\n        Err(e) => { print(\"malformed\"); },\n    }\n}\n";
    let f = scratch_file("decode_malformed_int.cm", body);
    for (engine, args) in [("interpreter", vec![]), ("--run-c", vec!["--run-c"]), ("--run-mir", vec!["--run-mir"])] {
        let out = proto_run(&args, &f);
        assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert!(text(&out.stdout).lines().any(|l| l == "malformed"), "{engine}: {}", report(&out));
    }
}

fn assert_code_on_both(name: &str, body: &str, code: &str) {
    let f = scratch_file(name, body);
    for (engine, out) in on_both(&f) {
        assert_ne!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert!(all_text(&out).contains(&format!("error[{code}]")), "{engine} expected {code}: {}", report(&out));
    }
}

/// B-1247 (probes p67 to p71): dedicated refusal rows for log/print/classify gaps on Classified[T].
#[test]
fn b1247_classified_sinks_and_invalid_classify_payloads_are_refused() {
    // p67: log of an enum variant containing Classified[T]
    assert_code_on_both(
        "p67_log_enum.cm",
        "enum Slot { Hidden(Classified[Int]), Empty }\npub fn f(s: Slot) { log(s) }\npub fn main() {}\n",
        "E0406",
    );
    // p68: log of an Option containing Classified[T]
    assert_code_on_both(
        "p68_log_option.cm",
        "pub fn f(o: Option[Classified[Int]]) { log(o) }\npub fn main() {}\n",
        "E0406",
    );
    // p69: print of a Result containing Classified[T]
    assert_code_on_both(
        "p69_print_result.cm",
        "enum Refused { Never }\nimpl Error for Refused { code: \"E_REFUSED\", retryable: false, personal: false }\npub fn f(r: Result[Refused, Classified[Str]]) { print(r) }\npub fn main() {}\n",
        "E0406",
    );
    // p70: Handle payload at classify
    assert_code_on_both(
        "p70_classify_handle.cm",
        "fn helper(n: Int): Int { n }\npub fn main() with Spawn {\n    let h = spawn helper(2);\n    let c = classify(h);\n}\n",
        "E1401",
    );
    // p71: arena payload at classify
    assert_code_on_both(
        "p71_classify_arena.cm",
        "pub fn main() {\n    arena a {\n        let x = bytes_new_in(a, 8);\n        let c = classify(x);\n    }\n}\n",
        "E1401",
    );
}

#[test]
fn b1255_misspelled_classified_field_is_e1506_on_both_engines() {
    let dir = scratch().join("b1255_typo");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("caiman.toml"), "package = \"app\"\nlayer = 3\nexposes = [\"main\"]\nclassified_fields = [\"pan\", \"pna\"]\n").unwrap();
    std::fs::write(
        dir.join("main.cm"),
        "struct Wire { pan: Classified[Str], amount: Int }\npub fn main() { print(1); }\n",
    )
    .unwrap();
    let entry = dir.join("main.cm");
    for (engine, out) in on_both(&entry) {
        assert_ne!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        let all = all_text(&out);
        assert!(
            all.contains("error[E1506]") && all.contains("`pna`") && all.contains("classified_fields"),
            "{engine}: {}",
            report(&out)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
