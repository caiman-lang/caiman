//! Lane 386 (B-1072): the one error prefix in every CLI module. A message that already starts `error[CODE]:` is printed as it
//! is (`loader::fatal_line`, lane 302); any other gets `error: `. Every plain `eprintln!("error: {}", e)` of `prototype/src`
//! was checked by probe and by reading (lanes/done/386-HANDOFF.md): none can carry an `error[` text, because the text is
//! written in the module or comes from `load_world` and the run-time stops, which never start `error[`. The first test pins
//! that list, so a new plain print is noticed; the others pin the observable lines of the reachable sites.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// The files that hold a plain `eprintln!("error: ...")` (including `{e}`, multiline rustfmt splits, and longer
/// formats) and how many each holds. Each bare `"error: {}"` / `"error: {e}"` site carries `// authored text`, and every
/// other site starts with a fixed non-`error[` word (never forwarding raw `error[CODE]:` text).
const RAW: &[(&str, usize)] = &[
    ("audit.rs", 1),
    ("benchrun.rs", 2),
    ("cbind.rs", 14),
    ("doc.rs", 1),
    ("lint_cli.rs", 2),
    ("main.rs", 20),
    ("mir_cli.rs", 8),
    ("rewrite_imports.rs", 2),
    ("testrun.rs", 5),
    ("unqualify.rs", 2),
];

const MARK: &str = "authored text";

/// Finds `(line_0based, format_literal)` for every `eprintln!("error: ...")` in `text`, including multiline rustfmt splits.
fn find_plain_error_prints(text: &str) -> Vec<(usize, String)> {
    let bytes = text.as_bytes();
    let mut hits = Vec::new();
    let mut i = 0usize;
    let needle = b"eprintln!";
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] != needle {
            i += 1;
            continue;
        }
        let mut j = i + needle.len();
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'(' {
            i += needle.len();
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if !text[j..].starts_with("\"error:") {
            i += needle.len();
            continue;
        }
        let start = j + 1;
        let mut k = start;
        let mut esc = false;
        while k < bytes.len() {
            if esc {
                esc = false;
            } else if bytes[k] == b'\\' {
                esc = true;
            } else if bytes[k] == b'"' {
                break;
            }
            k += 1;
        }
        let line0 = bytes[..i].iter().filter(|&&b| b == b'\n').count();
        hits.push((line0, text[start..k].to_string()));
        i = k + 1;
    }
    hits
}

#[test]
fn a_new_plain_error_print_is_noticed() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&src).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().map_or(false, |x| x == "rs")).collect();
    files.sort();
    for f in files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&f).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let sites = find_plain_error_prints(&text);
        let want = RAW.iter().find(|(n, _)| *n == name).map_or(0, |(_, c)| *c);
        assert_eq!(
            sites.len(),
            want,
            "{}: {} plain `eprintln!(\"error: ...\")` prints, the table of tests/one_prefix_cli.rs lists {}; \
             route a print whose text can start `error[` through `loader::fatal_line`, or add the file to RAW \
             with the reason its text never does (B-1072 / B-1519)",
            name,
            sites.len(),
            want
        );
        for (line0, fmt) in sites {
            let tail = fmt.strip_prefix("error: ").unwrap_or_else(|| panic!("{}:{}: unexpected format `{}`", name, line0 + 1, fmt));
            assert!(!tail.starts_with("error["), "{}:{}: format `{}` doubles prefix", name, line0 + 1, fmt);
            let bare_dynamic = tail == "{}" || tail == "{e}" || tail.starts_with("{}\\n");
            if bare_dynamic && !(name == "audit.rs" && fmt == "error: {}\\n{}") {
                let here = lines[line0].contains(MARK) || (line0 > 0 && lines[line0 - 1].contains(MARK));
                assert!(here, "{}:{}: a bare plain error print `{}` needs the comment `// {}: never starts with error[ (B-1072)` on or above it", name, line0 + 1, fmt, MARK);
            }
        }
    }
    for (name, _) in RAW {
        assert!(src.join(name).is_file(), "RAW lists {}, which is not in src/", name);
    }
}

#[test]
fn scanner_catches_e_braces_multiline_splits_and_longer_formats() {
    let sample = concat!(
        "eprintln!(\"error: {e}\");\n",
        "eprintln!(\n    \"error: cannot write {}: {}\",\n    p,\n    e\n);\n",
        "eprintln!(\"error: {}\", msg);\n",
    );
    let hits = find_plain_error_prints(sample);
    assert_eq!(hits.len(), 3, "{:?}", hits);
    assert_eq!(hits[0], (0, "error: {e}".to_string()));
    assert_eq!(hits[1], (1, "error: cannot write {}: {}".to_string()));
    assert_eq!(hits[2], (6, "error: {}".to_string()));
}

fn fixture(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/one_prefix_cli").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app")).unwrap();
    dir
}

fn run(args: &[&str]) -> (Output, String) {
    let o = Command::new(BIN).args(args).env_remove("CAIMAN_TRACE").output().expect("run caiman-proto");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    (o, err)
}

/// stderr has no `error: error[`, and its first line starts with `prefix` and holds `error` once in its prefix position.
fn one_prefix(args: &[&str], prefix: &str) -> String {
    let (o, err) = run(args);
    let first = err.lines().next().unwrap_or("").to_string();
    assert!(!err.contains("error: error["), "{:?}: {}", args, err);
    assert!(first.starts_with(prefix), "{:?}: first line `{}` does not start with `{}`", args, first, prefix);
    assert!(!first[prefix.len()..].starts_with("error"), "{:?}: {}", args, first);
    assert_ne!(o.status.code(), Some(0), "{:?}: {}", args, err);
    err
}

/// The modes that load through `load_program` print the E1606 package gate once, with the gate's own prefix.
#[test]
fn the_load_modes_print_a_package_error_once() {
    let dir = fixture("e1606");
    std::fs::write(dir.join("app/caiman.toml"), "package = \"app\"\nlayer = 1\nexposes = [\"main\"]\n").unwrap();
    let p = dir.join("app/main.cm");
    std::fs::write(&p, "// allow: fn-too-long\nfn main() { print(1); }\n").unwrap();
    let p = p.to_string_lossy().to_string();
    for args in [vec![p.as_str()], vec!["--run-c", &p], vec!["--run-mir", &p], vec!["--emit-mir", &p], vec!["doc", &p], vec!["bench", "--check-only", &p]] {
        let err = one_prefix(&args, "error[E1606]:");
        assert_eq!(err.matches("error").count(), 1, "{:?}: {}", args, err);
    }
}

/// The sites that print plain: a load message of `load_world` (a manifest key, a missing file), a path message of a
/// rewrite mode, and an option message each get `error: ` once.
#[test]
fn the_plain_sites_print_error_once() {
    let dir = fixture("badman");
    std::fs::write(dir.join("app/caiman.toml"), "package = \"app\"\nlayer = 1\nbogus_key = 3\n").unwrap();
    std::fs::write(dir.join("app/main.cm"), "fn main() { print(1); }\n").unwrap();
    let main = dir.join("app/main.cm").to_string_lossy().to_string();
    let missing = dir.join("missing.cm").to_string_lossy().to_string();
    let missing_dir = dir.join("missing").to_string_lossy().to_string();
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["--lint-report", &main], "error: "),
        (vec!["--lint-report", &missing], "error: cannot read "),
        (vec!["--lint-baseline", "init", &missing], "error: cannot read "),
        (vec!["--lint-baseline", "bogus", &main], "error: "),
        (vec!["doc", &missing], "error: cannot read "),
        (vec!["--emit-contexts", &main], "error: "),
        (vec!["--unqualify", &missing_dir], "error: cannot read "),
        (vec!["--rewrite-imports", &missing_dir], "error: cannot read "),
        (vec!["test", "--bogus"], "error: unknown option"),
        (vec!["bench", "--bogus"], "error: unknown flag"),
        (vec!["--audit", "--bogus"], "error: unknown option"),
        (vec!["--run-mir", "--bogus"], "error: "),
        (vec!["--emit-c", &main, &main], "error: more than one file given"),
        (vec!["--emit-c", &main, "-o"], "error: -o needs a path"),
        (vec!["--emit-c", "--debug-heap", "--profile", &main], "error: --debug-heap and --profile cannot be combined"),
        (vec!["--run-c", "--stats-json"], "error: --stats-json needs a path"),
    ];
    for (args, prefix) in cases {
        one_prefix(&args, prefix);
    }
}

/// A run-time stop is `error: runtime error in ..`: its text is the interpreter's, with its own head, on both interpreters.
#[test]
fn a_run_time_stop_prints_error_once() {
    let dir = fixture("runtime");
    let p = dir.join("app/main.cm");
    std::fs::write(&p, "fn main() { let x = 1 / (1 - 1); print(x); }\n").unwrap();
    let p = p.to_string_lossy().to_string();
    for args in [vec![p.as_str()], vec!["--run-mir", &p]] {
        let err = one_prefix(&args, "error: runtime error in ");
        assert_eq!(err.matches("error").count(), 2, "{:?}: {}", args, err);
    }
}
