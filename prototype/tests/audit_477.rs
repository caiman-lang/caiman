//! Lane 477 (B-1236 and B-1238; checks C1 and C2): the text form of `caiman-proto --audit` writes every field on one line, and
//! `--check-peers` says on stderr that C code behind `@foreign` is not covered. Every test runs the real binary over the
//! fixtures in `tests/audit_477/`; the `.expected` files there were written by hand from DECISIONS (D1 and D2 of the goal),
//! not produced by the tool.

mod common;

use common::{output_within, scaled};
use std::path::Path;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// Runs the binary with the crate directory (`prototype/`) as the working directory, so every path in a row is relative.
fn run(args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(Path::new(env!("CARGO_MANIFEST_DIR")));
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn fixture(name: &str) -> String {
    format!("tests/audit_477/{name}")
}

fn expected(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture(name));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The run must exit with `code`; returns (stdout, stderr).
fn run_expecting(args: &[&str], code: i32) -> (String, String) {
    let out = run(args);
    assert_eq!(out.status.code(), Some(code), "{}", report(&out));
    (text(&out.stdout), text(&out.stderr))
}

/// D2 of the goal, character for character.
fn note(n: usize) -> String {
    format!("audit: note: --check-peers does not cover {n} @foreign item(s): a connection made in C code is not a peer row (docs/spec/LANG_AUDIT.md section 3)\n")
}

/// The invariants a reader or a script relies on: every line is a row, one summary line, and the counts equal the rows.
fn assert_listing_is_line_per_row(out: &str) {
    for l in out.lines() {
        assert!(l.starts_with("audit: "), "a line that is not a row: {l:?} in:\n{out}");
    }
    let summaries: Vec<&str> = out.lines().filter(|l| l.starts_with("audit: summary")).collect();
    assert_eq!(summaries.len(), 1, "exactly one summary line:\n{out}");
    let count = |key: &str| -> usize {
        let field = summaries[0].split(' ').find_map(|kv| kv.strip_prefix(&format!("{key}="))).unwrap_or_else(|| panic!("no {key}= in the summary"));
        field.parse().unwrap()
    };
    assert_eq!(out.lines().filter(|l| l.starts_with("audit: peer")).count(), count("peers"), "peer rows differ from peers=:\n{out}");
    assert_eq!(out.lines().filter(|l| l.starts_with("audit: foreign: ")).count(), count("foreign"), "foreign rows differ from foreign=:\n{out}");
    assert!(!out.contains('\r'), "a carriage return in the listing");
}

// ---------- C1: B-1236, rows cannot be forged ----------

#[test]
fn c1_host_text_is_escaped_as_in_d1_and_equals_the_hand_written_file() {
    let (out, err) = run_expecting(&["--audit", &fixture("host.cm")], 0);
    assert_eq!(out, expected("host.expected"));
    assert_eq!(err, "");
    assert_listing_is_line_per_row(&out);
}

#[test]
fn c1_a_forged_host_stays_a_failing_row_with_a_peers_file_and_exit_1() {
    let (out, err) = run_expecting(&["--audit", "--check-peers", &fixture("peers_ok.txt"), &fixture("host.cm")], 1);
    assert_eq!(out, expected("host_peers.expected"));
    assert_eq!(err, "");
    assert_listing_is_line_per_row(&out);
    let real = out.lines().find(|l| l.starts_with("audit: peer main h_lf ")).expect("the row of the forged host");
    assert!(real.ends_with(" peer-check=FAIL"), "the real row of a forged host must fail: {real}");
    assert_eq!(out.lines().filter(|l| l.ends_with(" peer-check=ok")).count(), 1, "only the plain host passes:\n{out}");
}

#[test]
fn c1_the_reason_of_a_foreign_row_is_escaped_and_foreign_audit_agrees() {
    let (out, _) = run_expecting(&["--audit", &fixture("foreign/fx.cm")], 0);
    assert_eq!(out, expected("foreign.expected"));
    assert_listing_is_line_per_row(&out);
    // `--foreign-audit` prints the same rows without the `audit: ` prefix, and its last line is the count.
    let (old, _) = run_expecting(&["--foreign-audit", &fixture("foreign/fx.cm")], 0);
    let rows: Vec<&str> = old.lines().collect();
    assert_eq!(rows.len(), 3, "two rows and the count line:\n{old}");
    for l in &rows {
        assert!(l.starts_with("foreign: "), "a line that is not a foreign row: {l:?}");
    }
    assert_eq!(rows[2], "foreign: 2 declarations, 2 without stand-in");
    let audit_rows: Vec<&str> = out.lines().filter(|l| l.starts_with("audit: foreign: ")).map(|l| &l["audit: ".len()..]).collect();
    assert_eq!(&rows[..2], &audit_rows[..]);
}

#[test]
fn c1_the_package_and_the_header_of_a_foreign_row_are_escaped_too() {
    // The manifest next to the file names a package with a carriage return and a header with a control character (FS).
    let (out, err) = run_expecting(&["--audit", &fixture("foreign_pkg/fx.cm")], 0);
    assert_eq!(out, expected("foreign_pkg.expected"));
    assert_eq!(err, "");
    assert_listing_is_line_per_row(&out);
    let (old, _) = run_expecting(&["--foreign-audit", &fixture("foreign_pkg/fx.cm")], 0);
    assert_eq!(
        old,
        "foreign: fx\\raudit: summary fake=1 sin lib=Libm symbol=sin header=math.h\\x1caudit: stand-in=no reason=\"pure\"\nforeign: 1 declarations, 1 without stand-in\n"
    );
}

/// Parses `json` with python3 and prints the host of every peer row with `repr`, then the schema.
fn python_hosts(json: &str) -> String {
    let script = "import json,sys\nd=json.load(sys.stdin)\nprint('schema='+d['schema'])\nfor r in d['rows']:\n    if r['kind']=='peer': print(r['function']+'='+repr(r['host']))\n    if r['kind']=='foreign': print(r['function']+' text holds LF='+str('\\n' in r['text'])+' CR='+str('\\r' in r['text']))\n";
    let mut child = Command::new("python3").args(["-I", "-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("python3");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python3 json.load failed:\n{}\n{json}", text(&out.stderr));
    text(&out.stdout)
}

#[test]
fn c1_the_json_form_still_carries_the_raw_host_text() {
    let (json, _) = run_expecting(&["--audit", "--json", &fixture("host.cm")], 0);
    let view = python_hosts(&json);
    let want = "schema=caiman-audit/1\n\
h_bs='db.example\\\\tail'\n\
h_cr='db.example\\raudit: summary fake=2'\n\
h_ctl='db.example\\x01tail\\x7fend'\n\
h_lf='db.example\\naudit: peer main fake line=1 kind=connect host=other.example port=9092 peer-check=ok\\naudit: summary peers=0 fake=1'\n\
h_ok='db.example'\n\
h_tab='db.example\\ttail'\n\
h_utf='señor.example ü'\n";
    assert_eq!(view, want);
}

// ---------- C2: B-1238, the note on stderr ----------

#[test]
fn c1_the_json_text_of_a_foreign_row_keeps_the_raw_reason() {
    let (json, _) = run_expecting(&["--audit", "--json", &fixture("foreign/fx.cm")], 0);
    let view = python_hosts(&json);
    assert_eq!(view, "schema=caiman-audit/1\ncos text holds LF=False CR=True\nsin text holds LF=True CR=False\nto_db='db.example'\n");
}

#[test]
fn c2_check_peers_on_a_program_with_foreign_rows_writes_one_stderr_line() {
    for (peers, code, stdout_file) in [("foreign/peers_ok.txt", 0, "foreign_peers_ok.expected"), ("foreign/peers_bad.txt", 1, "foreign_peers_bad.expected")] {
        let (out, err) = run_expecting(&["--audit", "--check-peers", &fixture(peers), &fixture("foreign/fx.cm")], code);
        assert_eq!(err, note(2), "stderr with {peers}");
        assert_eq!(out, expected(stdout_file), "the note is not on stdout");
        assert_eq!(err.lines().count(), 1);
    }
}

#[test]
fn c2_json_mode_writes_the_same_single_line_and_a_json_stdout() {
    let (out, err) = run_expecting(&["--audit", "--json", "--check-peers", &fixture("foreign/peers_ok.txt"), &fixture("foreign/fx.cm")], 0);
    assert_eq!(err, note(2));
    assert!(!out.contains("note:"), "the note is not in the JSON:\n{out}");
    assert!(python_hosts(&out).starts_with("schema=caiman-audit/1\n"));
}

#[test]
fn c2_the_note_counts_foreign_items_of_the_summary() {
    // The real FFI example holds 3 foreign items (2 functions with stand-ins, 1 without).
    let ffi = "tests/ffi/ffi.cm";
    let (out, err) = run_expecting(&["--audit", "--check-peers", &fixture("foreign/peers_ok.txt"), ffi], 0);
    assert!(out.lines().any(|l| l.starts_with("audit: summary ") && l.contains(" foreign=3 ")), "{out}");
    assert_eq!(err, note(3));
}

#[test]
fn c2_no_note_without_the_flag_or_without_foreign_items() {
    // (d) foreign items, no --check-peers.
    let (_, err) = run_expecting(&["--audit", &fixture("foreign/fx.cm")], 0);
    assert_eq!(err, "");
    let (_, err) = run_expecting(&["--audit", "--json", &fixture("foreign/fx.cm")], 0);
    assert_eq!(err, "");
    // (e) --check-peers, no foreign items.
    let (_, err) = run_expecting(&["--audit", "--check-peers", &fixture("peers_ok.txt"), &fixture("plain.cm")], 0);
    assert_eq!(err, "");
    let (_, err) = run_expecting(&["--audit", "--json", "--check-peers", &fixture("peers_ok.txt"), &fixture("plain.cm")], 0);
    assert_eq!(err, "");
}
