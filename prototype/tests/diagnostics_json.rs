//! Lane 045: `--diagnostics=json` (docs/spec/DIAGNOSTICS_JSON.md, schema 1). At least twenty different diagnostics, each one carrying
//! its code, span, rule, reason and a suggested fix, and the human text of the same programs holding no rule id.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// (name, source, code, rule, line of the span). Every case also needs a non-empty `fix`.
const CASES: &[(&str, &str, &str, &str, usize)] = &[
    ("mismatch", "fn main() {\n    let x: Int = true;\n    print(x);\n}\n", "E1401", "R-TYP-1", 2),
    ("unknown_name", "fn main() {\n    print(y);\n}\n", "E1402", "R-TYP-2", 2),
    ("arity", "fn add(a: Int, b: Int): Int = a + b;\nfn main() {\n    print(add(1));\n}\n", "E1403", "", 3),
    ("while_cond", "fn main() {\n    var n = 1;\n    while n {\n        n = 0;\n    }\n}\n", "E1404", "R-LOP-1", 3),
    ("break_outside", "fn main() {\n    break;\n}\n", "E1405", "R-LOP-2", 2),
    ("continue_outside", "fn main() {\n    continue;\n}\n", "E1411", "R-LOP-4", 2),
    ("pattern_kind", "fn f(n: Int): Int = match n { \"a\" => 1, _ => 2 };\nfn main() {\n    print(f(1));\n}\n", "E1401", "R-MAT-8", 1),
    ("non_exhaustive_enum", "enum C { Red, Blue }\nfn f(c: C): Int = match c { Red => 1 };\nfn main() {\n    print(f(C::Red));\n}\n", "E1407", "R-MAT-2", 2),
    ("non_exhaustive_number", "fn f(n: Int): Int = match n { 1 => 1 };\nfn main() {\n    print(f(1));\n}\n", "E1407", "R-MAT-2", 1),
    ("arm_after_catch_all", "fn f(n: Int): Int = match n { _ => 1, 2 => 2 };\nfn main() {\n    print(f(1));\n}\n", "E1408", "R-MAT-4", 1),
    ("repeated_arm", "fn f(n: Int): Int = match n { 1 => 1, 1 => 2, _ => 3 };\nfn main() {\n    print(f(1));\n}\n", "E1408", "R-MAT-4", 1),
    ("no_variant", "enum C { Red, Blue }\nfn f(c: C): Int = match c { Red => 1, Green => 2, _ => 3 };\nfn main() {\n    print(f(C::Red));\n}\n", "E1413", "R-MAT-5", 2),
    ("lookalike", "enum C { Red, Blue }\nfn f(c: C): Int = match c { red => 1, _ => 2 };\nfn main() {\n    print(f(C::Red));\n}\n", "E1416", "", 2),
    ("assign_to_let", "fn main() {\n    let x = 1;\n    x = 2;\n    print(x);\n}\n", "E0112", "R-VAR-2", 3),
    ("overflow_literal", "fn main() {\n    let x: UInt8 = 255 + 1;\n    print(x);\n}\n", "E0505", "R-RES-5", 2),
    ("missing_field", "struct P { x: Int, y: Int }\nfn main() {\n    let p = P { x: 1 };\n    print(p.x);\n}\n", "E1403", "", 3),
    ("duplicate_field", "struct P { x: Int }\nfn main() {\n    let p = P { x: 1, x: 2 };\n    print(p.x);\n}\n", "E1403", "", 3),
    ("float_mix", "fn main() {\n    let a = 2.5;\n    print(a + float(1) + 1);\n    let n = 3;\n    print(a + n);\n}\n", "E1401", "R-TYP-1", 5),
    ("unused_result_drop", "fn f(n: Int): Int = n;\nfn main() {\n    let s: Str = f(1);\n    print(s);\n}\n", "E1401", "R-TYP-1", 3),
    ("string_plus_int", "fn main() {\n    print(\"a\" + 1);\n}\n", "E1401", "R-TYP-1", 2),
    ("parse_semicolon", "fn main() {\n    print(1)\n    print(2);\n}\n", "", "", 3),
    ("parse_paren", "fn main() {\n    print(1;\n}\n", "", "", 2),
    ("parse_brace", "fn main() {\n    print(1);\n", "", "", 3),
];

fn field(json: &str, key: &str) -> Option<String> {
    let k = format!("\"{}\": ", key);
    let i = json.find(&k)? + k.len();
    let rest = &json[i..];
    if rest.starts_with("null") {
        return None;
    }
    if let Some(r) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut it = r.chars();
        while let Some(c) = it.next() {
            match c {
                '"' => return Some(out),
                '\\' => out.push(it.next().unwrap_or('?')),
                c => out.push(c),
            }
        }
        None
    } else {
        Some(rest.chars().take_while(|c| c.is_ascii_digit()).collect())
    }
}

fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/diagnostics_json");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}.cm", name));
    std::fs::write(&p, src).unwrap();
    p
}

#[test]
fn twenty_diagnostics_carry_code_span_rule_reason_and_fix() {
    assert!(CASES.len() >= 20);
    let mut seen = std::collections::BTreeSet::new();
    for (name, src, code, rule, line) in CASES {
        let p = scratch(name, src);
        let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(1), "{}: {}", name, err);
        assert!(err.starts_with("{\"schema\": 1, \"diagnostics\": ["), "{}: {}", name, err);
        let first = err.split("}, {\"code\"").next().unwrap().to_string();
        assert_eq!(field(&first, "code").unwrap_or_default(), *code, "{}: {}", name, err);
        if !rule.is_empty() {
            assert_eq!(field(&first, "rule").as_deref(), Some(*rule), "{}: {}", name, err);
        }
        assert_eq!(field(&first, "line").as_deref(), Some(line.to_string().as_str()), "{}: {}", name, err);
        assert!(!field(&first, "reason").unwrap_or_default().is_empty(), "{}: {}", name, err);
        assert!(!field(&first, "fix").unwrap_or_default().is_empty(), "{} has no fix: {}", name, err);
        assert!(field(&first, "file").unwrap_or_default().ends_with(&format!("{}.cm", name)), "{}: {}", name, err);
        assert!(!field(&first, "reason").unwrap().contains("(R-"), "{}: rule id left in the reason", name);
        seen.insert(format!("{}|{}", code, field(&first, "reason").unwrap().split('`').next().unwrap().to_string()));
        // The human text of the same program: the code stays, the rule id is gone, the help line is the fix.
        let h = Command::new(BIN).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let htext = String::from_utf8_lossy(&h.stderr).to_string();
        assert!(!htext.contains("(R-"), "{}: {}", name, htext);
        assert!(!htext.contains("riverflow"), "{}: {}", name, htext);
        if !code.is_empty() {
            assert!(htext.starts_with(&format!("error[{}]:", code)), "{}: {}", name, htext);
        }
    }
    assert!(seen.len() >= 20, "{} distinct diagnostics: {:?}", seen.len(), seen);
}

#[test]
fn a_run_time_stop_is_a_diagnostic_of_phase_run_and_stdout_is_untouched() {
    let p = scratch("runtime", "fn main() {\n    let x = 1000;\n    print(\"start\");\n    print(x * x * x * x * x * x * x);\n}\n");
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "start\n");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(err.contains("\"phase\": \"run\"") && err.contains("integer overflow") && !err.contains("riverflow"), "{}", err);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn several_errors_are_several_entries() {
    let p = scratch("many", "fn main() {\n    print(a);\n    print(b);\n}\n");
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(err.matches("\"code\": \"E1402\"").count(), 2, "{}", err);
    assert_eq!(err.lines().count(), 1, "one JSON document per run: {}", err);
}

/// B-827: the help line of a parse error is the `fix` field, not part of the `reason`; the human text shows the same line
/// as `help: ...` at the start of its own line.
#[test]
fn the_help_of_a_parse_error_is_the_fix_field() {
    let cases = [
        ("chain_compare", "fn main() {\n    let a = 1;\n    print(a < 2 < 3);\n}\n", "comparison operators cannot be chained", "add parentheses, as in `(a < b) && (b < c)`"),
        ("chain_is", "enum C { Red, Blue }\nfn main() {\n    let c = C::Red;\n    print(c is Red is Blue);\n}\n", "`is` does not chain with another comparison or `is`", "add parentheses, as in `(a is P) && (b < c)`"),
    ];
    for (name, src, reason, fix) in cases {
        let p = scratch(name, src);
        let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(field(&err, "fix").as_deref(), Some(fix), "{}: {}", name, err);
        let r = field(&err, "reason").unwrap();
        assert_eq!(r, format!("parse error: {}", reason), "{}: {}", name, err);
        assert!(!r.contains("help:"), "{}: {}", name, err);
        let h = Command::new(BIN).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let htext = String::from_utf8_lossy(&h.stderr).to_string();
        assert!(htext.ends_with(&format!("\nhelp: {}\n", fix)), "{}: {}", name, htext);
    }
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(name)
}

/// B-541: W1610 is a diagnostic of severity "warning" in the one document of stderr; stdout and the exit status are the
/// program's own.
#[test]
fn a_warning_is_in_the_json_with_severity_warning() {
    let out = Command::new(BIN).arg("--diagnostics=json").arg(program("tce_9_ok_owned_arg_stays_a_call.cm")).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "4\n");
    assert_eq!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(err.lines().count(), 1, "one JSON document: {}", err);
    assert!(err.starts_with("{\"schema\": 1, \"diagnostics\": [{") && err.trim_end().ends_with("}]}"), "{}", err);
    assert_eq!(field(&err, "code").as_deref(), Some("W1610"), "{}", err);
    assert_eq!(field(&err, "severity").as_deref(), Some("warning"), "{}", err);
    assert_eq!(field(&err, "line").as_deref(), Some("3"), "{}", err);
    assert!(!field(&err, "reason").unwrap().contains(" at line "), "{}", err);
    // Text mode is as before: the same warning, one line.
    let t = Command::new(BIN).arg(program("tce_9_ok_owned_arg_stays_a_call.cm")).env_remove("CAIMAN_TRACE").output().unwrap();
    assert!(String::from_utf8_lossy(&t.stderr).starts_with("warning[W1610]: `drain` calls itself as its last step"), "{}", String::from_utf8_lossy(&t.stderr));
}

/// B-541: a program with no warning prints nothing on stderr in JSON mode.
#[test]
fn a_program_without_a_warning_prints_nothing_in_json_mode() {
    let out = Command::new(BIN).arg("--diagnostics=json").arg(program("tce_1_ok_sum_acc.cm")).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

/// B-541, B-1075 and B-1077: the warnings of the front end are their own document, printed before the program runs; a
/// run-time stop is a second document of phase run.
#[test]
fn a_warning_and_a_run_time_stop_are_two_documents() {
    let p = scratch("warn_then_stop", "fn drain(b: Bytes, n: Int): Int {\n    if n == 0 { bytes_len(b) } else { drain(b, n - 1) }\n}\nfn main() {\n    print(drain(bytes_new(4), 3));\n    let x = 1000;\n    print(x * x * x * x * x * x * x);\n}\n");
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(1), "{}", err);
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 2, "{}", err);
    assert!(lines[0].starts_with("{\"schema\": 1, \"diagnostics\": [{") && lines[0].ends_with("}]}"), "{}", err);
    assert_eq!(lines[0].matches("\"code\"").count(), 1, "{}", err);
    assert_eq!(field(lines[0], "severity").as_deref(), Some("warning"), "{}", err);
    assert_eq!(field(lines[0], "phase").as_deref(), Some("compile"), "{}", err);
    assert_eq!(lines[1].matches("\"code\"").count(), 1, "{}", err);
    assert_eq!(field(lines[1], "severity").as_deref(), Some("error"), "{}", err);
    assert_eq!(field(lines[1], "phase").as_deref(), Some("run"), "{}", err);
}

/// B-1077: the warning is on stderr while the program is still running, not at its end.
#[test]
fn the_warning_is_printed_before_a_long_running_program_ends() {
    let p = scratch(
        "warn_then_loop",
        "fn drain(b: Bytes, n: Int): Int {\n    if n == 0 { bytes_len(b) } else { drain(b, n - 1) }\n}\nfn main() {\n    print(drain(bytes_new(4), 3));\n    var n = 0;\n    while n == 0 {\n        n = 0;\n    }\n}\n",
    );
    let mut child = Command::new(BIN)
        .arg("--diagnostics=json")
        .arg(&p)
        .env_remove("CAIMAN_TRACE")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stderr).read_line(&mut line);
        let _ = tx.send(line);
    });
    let got = rx.recv_timeout(Duration::from_secs(10));
    // The child is killed whatever the result, and its pipe closes, which ends the reader.
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let line = got.expect("the warning document did not arrive while the program was running");
    assert!(line.starts_with("{\"schema\": 1, \"diagnostics\": [{") && line.trim_end().ends_with("}]}"), "{}", line);
    assert_eq!(field(&line, "code").as_deref(), Some("W1610"), "{}", line);
    assert_eq!(field(&line, "phase").as_deref(), Some("compile"), "{}", line);
}

/// B-1070: a `Fatal` load error (an unreadable file, E1606, E1502) is one document of phase compile and exit status 2; the
/// text mode keeps its line.
fn fatal_case(name: &str, p: &PathBuf, code: Option<&str>, text_start: &str) {
    let out = Command::new(BIN).arg("--diagnostics=json").arg(p).env_remove("CAIMAN_TRACE").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "{}: {}", name, err);
    assert_eq!(err.lines().count(), 1, "{}: {}", name, err);
    assert!(err.starts_with("{\"schema\": 1, \"diagnostics\": [{") && err.trim_end().ends_with("}]}"), "{}: {}", name, err);
    assert_eq!(field(&err, "severity").as_deref(), Some("error"), "{}: {}", name, err);
    assert_eq!(field(&err, "phase").as_deref(), Some("compile"), "{}: {}", name, err);
    assert_eq!(field(&err, "code").as_deref(), code, "{}: {}", name, err);
    assert!(field(&err, "file").unwrap_or_default().ends_with(".cm"), "{}: {}", name, err);
    let t = Command::new(BIN).arg(p).env_remove("CAIMAN_TRACE").output().unwrap();
    let text = String::from_utf8_lossy(&t.stderr).to_string();
    assert_eq!(t.status.code(), Some(2), "{}: {}", name, text);
    assert!(text.starts_with(text_start), "{}: {}", name, text);
    assert_eq!(text.lines().count(), 1, "{}: {}", name, text);
    assert!(!text.starts_with("error: error"), "one error prefix: {}: {}", name, text);
}

#[test]
fn an_unreadable_file_is_a_json_document_of_phase_compile() {
    let p = scratch("anchor", "").with_file_name("no_such_file.cm");
    let _ = std::fs::remove_file(&p);
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(field(&err, "file").as_deref(), Some(p.to_str().unwrap()), "{}", err);
    assert_eq!(field(&err, "line"), None, "{}", err);
    assert!(field(&err, "reason").unwrap_or_default().starts_with("cannot read "), "{}", err);
    fatal_case("unreadable", &p, None, &format!("error: cannot read {}: ", p.display()));
}

#[test]
fn an_e1606_package_error_is_a_json_document_of_phase_compile() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/diagnostics_json/e1606");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("caiman.toml"), "package = \"app\"\nlayer = 1\nexposes = [\"main\"]\n").unwrap();
    let p = dir.join("main.cm");
    std::fs::write(&p, "// allow: fn-too-long\nfn main() { print(1); }\n").unwrap();
    fatal_case("e1606", &p, Some("E1606"), "error[E1606]:");
}

#[test]
fn an_e1502_package_error_is_a_json_document_of_phase_compile() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/diagnostics_json/e1502");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::write(dir.join("lib/caiman.toml"), "package = \"lib\"\nexposes = [\"helper\"]\n").unwrap();
    std::fs::write(dir.join("lib/lib.cm"), "pub fn helper(x: Int): Int { x }\n").unwrap();
    std::fs::write(dir.join("app/caiman.toml"), "package = \"app\"\n").unwrap();
    std::fs::write(dir.join("app/main.cm"), "import lib.lib;\npub fn main() {}\n").unwrap();
    fatal_case("e1502", &dir.join("app/main.cm"), Some("E1502"), "error[E1502]: package `app` imports `lib.lib` from package `lib`, which is not in its `depends`");
}

/// B-1077's neighbour (F3): `--run-mir` and `--emit-mir` print the held warning as their own document.
#[test]
fn the_mir_modes_print_the_warning_document() {
    for mode in ["--run-mir", "--emit-mir", "--mir-stats"] {
        let out = Command::new(BIN).arg("--diagnostics=json").arg(mode).arg(program("tce_9_ok_owned_arg_stays_a_call.cm")).env_remove("CAIMAN_TRACE").output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(0), "{}: {}", mode, err);
        assert_eq!(err.lines().count(), 1, "{}: {}", mode, err);
        assert_eq!(field(&err, "code").as_deref(), Some("W1610"), "{}: {}", mode, err);
        assert_eq!(field(&err, "phase").as_deref(), Some("compile"), "{}: {}", mode, err);
    }
}

/// B-1071: the cc-failed line says how to keep the file it names; with `CAIMAN_KEEP_C=1` the file stays and there is no hint.
#[test]
fn the_cc_failed_line_names_the_switch_that_keeps_the_file() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/diagnostics_json/cc_failed");
    std::fs::create_dir_all(&dir).unwrap();
    let p = scratch("cc_failed", "fn main() {\n    print(1);\n}\n");
    let run = |keep: bool| {
        let mut c = Command::new(BIN);
        c.arg("--run-c").arg(&p).env_remove("CAIMAN_TRACE").env("CAIMAN_CFLAGS", "--no-such-flag").env("CAIMAN_SCRATCH", &dir);
        if keep {
            c.env("CAIMAN_KEEP_C", "1");
        } else {
            c.env_remove("CAIMAN_KEEP_C");
        }
        let out = c.output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let c_file = dir.join("cc_failed.c");
    let (code, err) = run(false);
    let line = err.lines().find(|l| l.starts_with("error: cc failed on ")).unwrap_or_else(|| panic!("{}", err));
    assert_eq!(code, Some(1), "{}", err);
    assert_eq!(line, format!("error: cc failed on {} (CAIMAN_KEEP_C=1 keeps it)", c_file.display()), "{}", err);
    assert!(!c_file.exists());
    let (code, err) = run(true);
    let line = err.lines().find(|l| l.starts_with("error: cc failed on ")).unwrap_or_else(|| panic!("{}", err));
    assert_eq!(code, Some(1), "{}", err);
    assert_eq!(line, format!("error: cc failed on {}", c_file.display()), "{}", err);
    assert!(c_file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// B-2063: a mutual tail call that passes a temporary emits one settled canonical W1611 reason text
/// (`something may need to be released after the call`, matching temporary hoisting / release semantics).
#[test]
fn w1611_mutual_tail_call_passing_temporary_has_canonical_reason() {
    let src = "unique type Box { buf: Bytes }\n\
fn mk(n: Int): Box { Box { buf: bytes_new(n) } }\n\
fn ping(k: Int, n: Int, b: borrow Bytes): Int {\n\
    if n <= 0 { k } else { pong(k, n - 1, mk(n).buf) }\n\
}\n\
fn pong(k: Int, n: Int, b: borrow Bytes): Int {\n\
    if n <= 0 { k } else { ping(k + 1, n - 1, b) }\n\
}\n\
pub fn main() {\n\
    let b = bytes_new(1);\n\
    print(ping(0, 4, b));\n\
}\n";
    let p = scratch("w1611_mutual_temp", src);
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let ping_line = err.lines().next().unwrap_or("");
    assert_eq!(field(ping_line, "code").as_deref(), Some("W1611"), "{err}");
    let reason = field(ping_line, "reason").unwrap_or_default();
    assert!(
        reason.contains("`ping` calls `pong` in tail position")
            && reason.contains("because something may need to be released after the call"),
        "unexpected W1611 reason for mutual tail call passing a temporary: {reason}"
    );
    for mode in ["--run-mir", "--run-c"] {
        let r = Command::new(BIN).arg(mode).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        assert_eq!(r.status.code(), Some(0), "{mode}: {}", String::from_utf8_lossy(&r.stderr));
        let rerr = String::from_utf8_lossy(&r.stderr);
        assert!(
            rerr.contains("warning[W1611]")
                && rerr.contains("`ping` calls `pong` in tail position")
                && rerr.contains("because something may need to be released after the call"),
            "{mode}: {rerr}"
        );
    }
}

/// B-1450: `E0102` offers the `clone` hint only where `.clone()` is accepted (Channel/Sender), never for
/// unique structs, `Some(bytes)`, or receivers.
#[test]
fn b1450_e0102_offers_clone_only_when_cloneable() {
    let unique_struct = "unique type Box { buf: Bytes }\n\
pub fn main() {\n\
    let a = Box { buf: bytes_new(2) };\n\
    let b = a;\n\
    print(bytes_len(a.buf));\n\
    print(bytes_len(b.buf));\n\
}\n";
    let some_bytes = "pub fn main() {\n\
    let o = Some(bytes_new(2));\n\
    let p = o;\n\
    let n = match o { Some(b) => bytes_len(b), None => 0 };\n\
    let m = match p { Some(b) => bytes_len(b), None => 0 };\n\
    print(n + m);\n\
}\n";
    for (name, src) in [("b1450_unique_struct", unique_struct), ("b1450_some_bytes", some_bytes)] {
        let p = scratch(name, src);
        let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{name}");
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(field(&err, "code").as_deref(), Some("E0102"), "{name}: {err}");
        let fix = field(&err, "fix").unwrap_or_default();
        assert!(!fix.contains("clone"), "{name} E0102 must not suggest clone: {fix}");
        assert!(fix.contains("move `") && fix.contains("last"), "{name} unexpected fix: {fix}");

        let human = Command::new(BIN).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
        let htext = String::from_utf8_lossy(&human.stderr).to_string();
        assert!(htext.contains("error[E0102]:"), "{name}: {htext}");
        assert!(!htext.contains("clone"), "{name} human text must not suggest clone: {htext}");
    }

    // Receiver ends ARE linear/moved (triggering E0102), and are NOT cloneable (E1203), so E0102 must not offer `clone`.
    let receiver_src = "pub fn main() with Suspend {\n\
    let ch: Channel[Int] = channel(1, Block);\n\
    let rx: Receiver[Int] = ch;\n\
    let rx2 = rx;\n\
    print(recv(rx) + recv(rx2));\n\
}\n";
    let p = scratch("b1450_receiver", receiver_src);
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(field(&err, "code").as_deref(), Some("E0102"), "{err}");
    let fix = field(&err, "fix").unwrap_or_default();
    assert!(
        !fix.contains("clone `") && fix.contains("move `rx` last") && fix.contains("a receiver end cannot be cloned"),
        "E0102 for Receiver had unexpected fix: {fix}"
    );
}

/// B-1875 (536x probe b01): a private `idempotent fn` that spawns a `Clock` riverflow infers `Clock`
/// via the `spawn` edge, so `E0408` names `spawn of ...` instead of falsely claiming it "declares `Clock`".
#[test]
fn b1875_e0408_inferred_spawn_edge_names_spawn_not_declares() {
    let src = "fn worker(): Int with Clock {\n\
    let t = now();\n\
    t\n\
}\n\
idempotent fn go(): Int {\n\
    let h = spawn worker();\n\
    h.join()\n\
}\n\
pub fn main() with Spawn, Suspend, Clock {\n\
    print(go());\n\
}\n";
    let p = scratch("b1875_probe_b01", src);
    let out = Command::new(BIN).arg("--diagnostics=json").arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(err.contains("\"code\": \"E0408\""), "{err}");
    assert!(err.contains("uses `Clock` via spawn of `worker`"), "expected spawn edge in JSON E0408: {err}");
    assert!(!err.contains("declares `Clock`"), "must not claim inferred Clock was declared: {err}");

    let human = Command::new(BIN).arg(&p).env_remove("CAIMAN_TRACE").output().unwrap();
    let htext = String::from_utf8_lossy(&human.stderr).to_string();
    assert!(htext.contains("error[E0408]: idempotent fn `go` uses `Clock` via spawn of `worker` at line 6"), "{htext}");
    assert!(!htext.contains("declares `Clock`"), "{htext}");
}
