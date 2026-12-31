//! Lane 336 (DECISIONS 117.336, B-968 first part; docs/spec/STD_SQLITE.md; docs/design/SQL_CLIENT_DESIGN.md): the package
//! `std/sqlite/` (SQLite from the system libsqlite3 through the F2 handle API and the shim `cm_sqlite.c`), run through the binary.
//! There is no interpreter stand-in, so every program runs under `--run-c`.
//!
//! C1 `lifetime_*`: a connection opened and closed 10,000 times, unfinished statements and an unfinished transaction, a cancelled
//!   riverflow, stale statement ids, the 64-slot table, failed opens, and a program that does not import std.sqlite has the same
//!   emitted C with and without the package present. Plain build and `-O0` AddressSanitizer + UBSan build with leak detection.
//! C2 `model_*`: 5,000 seeded operations against Python's `sqlite3` module (oracle.py), hand-written cells, parameter counts and
//!   column names. If `python3` is absent the oracle checks print SKIP and the process exits 77.
//! C3 `errors_*`: statuses, extended codes, busy, read-only, one statement per prepare, size limits, hardening, the shim's symbols.
//! C4 `inert_*`: the 40 payloads of `sqlite_ffi/payloads.txt` as bound parameters, and spliced into SQL text as the control.
//! C5 `scope_*`: the foreign audit, the library functions the shim calls, the manifest, the spec's quoted application.
//! Generated files go to `scratch/sqlite_ffi/` (git-ignored); each test owns a directory.

mod common;

use common::{output_within, scaled, spawn_locked};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// `scratch/sqlite_ffi/<name>`, emptied first.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("sqlite_ffi").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(out));
    }
}

/// Which build of the C a program runs under.
#[derive(Clone, Copy, PartialEq)]
enum Build {
    Plain,
    Sanitized,
}

impl Build {
    fn name(self) -> &'static str {
        if self == Build::Plain { "plain" } else { "sanitized" }
    }
}

/// Runs `tests/sqlite_ffi/<fixture>/main.cm` with `--run-c`, the extra program arguments after it. The sanitized build is `gcc -O0`
/// with ASan and UBSan; its leak detection is on. The lifetime fixture measures the process high-water mark, so it also sets
/// `quarantine_size_mb=0` and `thread_local_quarantine_size_kb=0` (a freed block is reused at once; the default quarantine holds up
/// to 256 MiB of them), `malloc_context_size=2` (ASan keeps one stack trace per distinct allocation site, and that table grows slowly; 0 would turn LeakSanitizer off, 2 keeps it working)
/// and `detect_stack_use_after_return=0` (ASan's fake stack for that check grows by about 3.3 MiB while the program warms up, and
/// is the whole of the difference from the plain build; leak detection and overflow checks stay on, and a driver that leaks a connection is still reported; use-after-free reports are weaker with the quarantine at 0, so `lifetime_sanitized_with_the_goals_options` runs the same program with `detect_leaks=1` alone and asserts no report).
fn run_fixture(fixture: &str, build: Build, args: &[&str]) -> Output {
    let main = format!("tests/sqlite_ffi/{fixture}/main.cm");
    let mut all: Vec<&str> = vec!["--run-c", &main];
    all.extend_from_slice(args);
    // macOS: 4 frames, so the dyld thread-local allocation reaches its `_tlv_get_addr` frame and the macos adapter's anchored
    // suppression (runtime/os/macos/sys.h) matches it; 2 frames end in libsystem_malloc and the system allocation reads as a leak.
    let lifetime = if cfg!(target_os = "macos") {
        "detect_leaks=1:quarantine_size_mb=0:thread_local_quarantine_size_kb=0:malloc_context_size=4:detect_stack_use_after_return=0"
    } else {
        "detect_leaks=1:quarantine_size_mb=0:thread_local_quarantine_size_kb=0:malloc_context_size=2:detect_stack_use_after_return=0"
    };
    let asan = if fixture == "lifetime" { lifetime } else { "detect_leaks=1" };
    let env: Vec<(&str, &str)> = match build {
        Build::Plain => vec![],
        Build::Sanitized => vec![("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", asan)],
    };
    let out = run(&all, &env, scaled(600));
    assert_eq!(out.status.code(), Some(0), "{fixture} ({}) \n{}", build.name(), report(&out));
    if build == Build::Sanitized {
        no_findings(&out);
    }
    out
}

fn lines_of(out: &Output) -> Vec<String> {
    text(&out.stdout).lines().map(|l| l.to_string()).collect()
}

fn no_fail_lines(lines: &[String]) {
    let bad: Vec<&String> = lines.iter().filter(|l| l.starts_with("FAIL") || l.contains(" FAIL ")).collect();
    assert!(bad.is_empty(), "lines that report a broken expectation: {bad:?}");
}

fn has(lines: &[String], want: &str) {
    assert!(lines.iter().any(|l| l == want), "missing line `{want}` in:\n{}", lines.join("\n"));
}

fn number_after(lines: &[String], prefix: &str) -> i64 {
    let l = lines.iter().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no line starts with `{prefix}` in:\n{}", lines.join("\n")));
    l[prefix.len()..].trim().split(' ').next().and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("no number in `{l}`"))
}

// ---- C1 ----

fn lifetime_checks(build: Build) {
    let dir = fresh_dir(&format!("lifetime_{}", build.name()));
    let out = run_fixture("lifetime", build, &[dir.to_str().expect("UTF-8 path")]);
    let lines = lines_of(&out);
    println!("{}", lines.join("\n"));
    no_fail_lines(&lines);
    // 10,000 cycles: every connection closed, none left open, the high-water mark flat
    has(&lines, "closed total 20000");
    for prefix in ["cycles 500 problems 0 live 0 hwm_kb ", "cycles 4000 problems 0 live 0 hwm_kb ", "cycles 10000 problems 0 live 0 hwm_kb ", "cycles 20000 problems 0 live 0 hwm_kb "] {
        assert!(lines.iter().any(|l| l.starts_with(prefix)), "missing `{prefix}`");
    }
    let growth = number_after(&lines, "hwm growth_kb ");
    let steady = number_after(&lines, "hwm steady_kb ");
    println!("VmHWM growth from 500 to 10000 cycles: {growth} KiB; from 10000 to 20000 cycles: {steady} KiB ({})", build.name());
    // C1 as written: within 2 MiB of the value after 500 cycles, on both builds; and flat from 10,000 to 20,000 cycles
    assert!(growth <= 2048, "VmHWM grew by {growth} KiB over 9,500 cycles ({})", build.name());
    assert!(steady <= 128, "VmHWM grew by {steady} KiB between 10000 and 20000 cycles ({})", build.name());
    // unfinished statements and an unfinished write transaction
    has(&lines, "rows seen by the writer 3");
    has(&lines, "live before close 1");
    has(&lines, "live after close 0");
    has(&lines, "rows after rollback 0");
    // closed once
    has(&lines, "closes by the unwind of a cancelled riverflow 1 live 0");
    has(&lines, "closes by close() then a cancel 1 live 0");
    // statement ids
    has(&lines, "cycles finished with problems 0");
    has(&lines, "old ids refused by finalize 100 of 100");
    has(&lines, "old ids refused by step 100 of 100");
    for what in [
        "the old ids do not name the new statement",
        "the new statement still runs",
        "a negative id is Misuse",
        "an id above the table is Misuse",
        "a free slot id is Misuse",
        "the 65th live statement is Err(Limit)",
        "a path in a missing directory is Err(Io)",
        "a read-only open of a missing file is Err(Io)",
    ] {
        has(&lines, &format!("ok {what}"));
    }
    has(&lines, "live statements 64");
    has(&lines, "table works again after one finalize true");
    has(&lines, "live end 0");
}

/// C1: plain build.
#[test]
fn lifetime_plain_build() {
    lifetime_checks(Build::Plain);
}

/// C1: the same program with exactly the goal's `ASAN_OPTIONS=detect_leaks=1` (default quarantine and fake stack): 0 sanitizer reports
/// and the same counters. The memory bound is asserted by the test above, with the options that keep ASan's bookkeeping out of it.
#[test]
fn lifetime_sanitized_with_the_goals_options() {
    let dir = fresh_dir("lifetime_goal_options");
    let main = "tests/sqlite_ffi/lifetime/main.cm";
    let out = run(&["--run-c", main, dir.to_str().expect("UTF-8 path")], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(600));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let lines = lines_of(&out);
    no_fail_lines(&lines);
    has(&lines, "closed total 20000");
    has(&lines, "live end 0");
}

/// C1: `gcc -O0 -fsanitize=address,undefined` with leak detection: 0 reports.
#[test]
fn lifetime_sanitized_build() {
    lifetime_checks(Build::Sanitized);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("{}: {e}", to.display()));
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let entry = entry.expect("directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap_or_else(|e| panic!("{}: {e}", target.display()));
        }
    }
}

/// C1: a program that does not import std.sqlite has the same emitted C with the package present and with it removed (the C carries
/// the path of each source in its names, so both runs use the same directory), and the C names no SQLite.
#[test]
fn lifetime_program_without_the_import_has_identical_emitted_c() {
    let tree = fresh_dir("emitted_c");
    copy_tree(&repo().join("std"), &tree.join("std"));
    for prog in ["examples/line_count.cm", "examples/csv_etl.cm"] {
        let file = Path::new(prog).file_name().expect("file name");
        std::fs::copy(repo().join(prog), tree.join(file)).unwrap_or_else(|e| panic!("{prog}: {e}"));
    }
    let emit = |name: &str| -> Vec<u8> {
        let mut cmd = Command::new(BIN);
        // Lane 351 (DECISIONS 117.351 D1): the copy is the toolchain's std of this run; a std import resolves only under that root.
        cmd.args(["--emit-c", name]).current_dir(&tree).env("CAIMAN_STD_ROOT", tree.join("std"));
        let out = output_within(&mut cmd, scaled(120), &format!("--emit-c {name}")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        out.stdout
    };
    assert!(tree.join("std/sqlite/cm_sqlite.c").exists(), "the copy of std must hold the package");
    let with: Vec<(String, Vec<u8>)> = ["line_count.cm", "csv_etl.cm"].iter().map(|n| (n.to_string(), emit(n))).collect();
    std::fs::remove_dir_all(tree.join("std/sqlite")).expect("remove the package from the copy");
    for (name, before) in with {
        let after = emit(&name);
        println!("{name}: {} bytes of C with the package present, {} bytes without; cmp: {}", before.len(), after.len(), if before == after { "identical" } else { "DIFFERENT" });
        assert!(before == after, "the emitted C of {name} changes with std/sqlite present");
        let c = text(&before).to_lowercase();
        assert!(!c.contains("sqlite3") && !c.contains("cm_sqlite"), "the C of {name} names the library or the shim");
    }
}

// ---- C2 ----

/// The oracle: `python3 -I oracle.py <args>`. Absent `python3` prints SKIP and exits 77 (the oracle checks are not a pass).
fn oracle(args: &[&str]) -> Vec<String> {
    let script = repo().join("prototype/tests/sqlite_ffi/oracle.py");
    let mut cmd = Command::new("python3");
    cmd.arg("-I").arg(&script).args(args);
    if cfg!(target_os = "macos") {
        // macOS: python3 must load the SQLite library the C shim links (the one whose header was found), not the system or Homebrew copy.
        if let Some(lib) = header_path(&[]).and_then(|h| h.parent().map(|d| d.join("../lib"))) {
            cmd.env("DYLD_LIBRARY_PATH", lib);
        }
    }
    let out = match output_within(&mut cmd, scaled(120), "python3 oracle.py") {
        Ok(o) => o,
        Err(e) if e.contains("cannot start") => {
            eprintln!("SKIP: python3 is absent ({e}); the oracle checks did not run");
            std::process::exit(77);
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    text(&out.stdout).lines().map(|l| l.to_string()).collect()
}

/// Lane 503 (D3): the `#define SQLITE_VERSION` string of the file at `path`; empty when the file cannot be read or has no such line.
fn header_version_at(path: &Path) -> String {
    let h = std::fs::read_to_string(path).unwrap_or_default();
    h.lines().find_map(|l| l.strip_prefix("#define SQLITE_VERSION ").map(|v| v.trim().trim_matches('"').to_string())).unwrap_or_default()
}

/// The path of the first `sqlite3.h` named by a line marker (`# <n> "<path>" ...`) of the preprocessor output `text`.
fn header_from_markers(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let rest = l.strip_prefix("# ")?;
        let (num, rest) = rest.split_once(' ')?;
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let path = rest.strip_prefix('"')?.split('"').next()?;
        path.ends_with("/sqlite3.h").then(|| path.to_string())
    })
}

/// The header the C build includes. `over` is the value of `CAIMAN_SQLITE_HEADER` (an override: a path that cannot be read panics
/// naming the variable; empty is no override); else the compiler is asked, as the build asks it (`cc -E`, no extra flags, so
/// `CPATH` and the like are honoured), with the words of `cc_env` added to the probe command only; else the fixed system path.
fn header_path_with(over: Option<String>, cc_env: &[(&str, &str)]) -> Option<PathBuf> {
    if let Some(p) = over.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(&p);
        assert!(path.is_file(), "CAIMAN_SQLITE_HEADER={p} cannot be read");
        return Some(path);
    }
    let mut cmd = Command::new("cc");
    cmd.args(["-E", "-x", "c", "-"]).envs(cc_env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let probed = (|| {
        let mut child = spawn_locked(&mut cmd).ok()?;
        child.stdin.take()?.write_all(b"#include <sqlite3.h>\n").ok()?;
        let out = child.wait_with_output().ok()?;
        header_from_markers(&String::from_utf8_lossy(&out.stdout))
    })();
    probed.map(PathBuf::from).or_else(|| Some(PathBuf::from("/usr/include/sqlite3.h")))
}

fn header_path(cc_env: &[(&str, &str)]) -> Option<PathBuf> {
    header_path_with(std::env::var("CAIMAN_SQLITE_HEADER").ok(), cc_env)
}

/// The library version named by the header the shim is compiled against.
fn header_version() -> String {
    header_path(&[]).map(|p| header_version_at(&p)).unwrap_or_default()
}

// ---- Lane 503 (D3, F5): the header the C build uses ----

/// `header_from_markers` takes the first line marker of the preprocessor output that names a `sqlite3.h`.
#[test]
fn header_from_markers_takes_the_first_sqlite3_h_marker() {
    let text = "# 0 \"<stdin>\"\n# 0 \"<built-in>\"\n# 1 \"<stdin>\"\n# 1 \"/opt/env/include/sqlite3.h\" 1\n#define X 1\n# 1 \"/usr/include/sqlite3.h\" 1 3\n";
    assert_eq!(header_from_markers(text), Some("/opt/env/include/sqlite3.h".to_string()));
    assert_eq!(header_from_markers("# 1 \"<stdin>\"\n# 1 \"/usr/include/stdio.h\" 1 3\nint x;\n"), None);
    assert_eq!(header_from_markers(""), None);
}

/// `header_version_at` reads the `#define SQLITE_VERSION` line; a file without it, or a missing file, gives the empty string.
#[test]
fn header_version_at_reads_the_define_line() {
    let dir = fresh_dir("header_version_at");
    let h = dir.join("sqlite3.h");
    std::fs::write(&h, "#define SQLITE_VERSION_NUMBER 9009009\n#define SQLITE_VERSION        \"9.9.9\"\n").expect("write the header");
    assert_eq!(header_version_at(&h), "9.9.9");
    let none = dir.join("no_version.h");
    std::fs::write(&none, "#define SQLITE_VERSION_NUMBER 1\n").expect("write the header");
    assert_eq!(header_version_at(&none), "");
    assert_eq!(header_version_at(&dir.join("missing.h")), "");
}

/// `header_path` runs the compiler as the build does: a `sqlite3.h` found through `CPATH` wins over the system copy. The variable is
/// added to the probe command only; the process environment is not touched (tests run on threads).
#[test]
fn header_path_follows_the_compilers_include_path() {
    let dir = fresh_dir("header_cpath");
    std::fs::write(dir.join("sqlite3.h"), "#define SQLITE_VERSION \"9.9.9\"\n").expect("write the header");
    let cpath = dir.to_str().expect("UTF-8 path");
    let path = header_path_with(None, &[("CPATH", cpath)]).expect("the compiler finds the header in CPATH");
    assert_eq!(path, dir.join("sqlite3.h"));
    assert_eq!(header_version_at(&path), "9.9.9");
}

/// An override that cannot be read panics with the name of the variable, never an empty version.
#[test]
fn header_override_that_is_missing_panics_naming_the_variable() {
    let dir = fresh_dir("header_override");
    let missing = dir.join("nowhere.h").to_str().expect("UTF-8 path").to_string();
    let err = std::panic::catch_unwind(|| header_path_with(Some(missing.clone()), &[])).expect_err("a missing override must panic");
    let msg = err.downcast_ref::<String>().cloned().or_else(|| err.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
    assert!(msg.contains("CAIMAN_SQLITE_HEADER") && msg.contains(&missing), "{msg}");
    let h = dir.join("sqlite3.h");
    std::fs::write(&h, "#define SQLITE_VERSION \"9.9.9\"\n").expect("write the header");
    assert_eq!(header_path_with(Some(h.to_str().expect("UTF-8 path").to_string()), &[]), Some(h));
    // an empty override is no override
    assert_eq!(header_path_with(Some(String::new()), &[("CPATH", dir.to_str().expect("UTF-8 path"))]), Some(dir.join("sqlite3.h")));
}

/// Run with `CAIMAN_SQLITE_HEADER` set on the command line of the run (the process environment is read, never written): the version
/// `header_version()` returns is the one in that file. Without the variable the test has nothing to say and prints the version.
#[test]
fn header_version_follows_the_override_variable_when_it_is_set() {
    let version = header_version();
    println!("header_version() = {version:?}");
    if let Some(p) = std::env::var("CAIMAN_SQLITE_HEADER").ok().filter(|v| !v.is_empty()) {
        assert_eq!(version, header_version_at(Path::new(&p)));
        assert!(!version.is_empty(), "{p} has no SQLITE_VERSION line");
    }
}

// The 27 public functions of std/sqlite have no direct unit: the interpreter cannot call a foreign function, so a unit that reaches one
// is C-only and the matrix cannot count it. C programs call all of them and these tests compare what they print with Python's sqlite3
// module on the same library (model_seeded_operations_match_python_plain and _sanitized), with hand-written cell, count and name tables
// (model_hand_written_cells_counts_and_names, scope_application_prints_expected_and_the_spec_quotes_it) and with the expected status,
// code and message lines (errors_statuses_codes_and_hardening_plain and _sanitized, inert_payloads_are_data_plain and _sanitized, the
// lifetime_* tests): tools/core_map.py reads the next line and fills the diff and unit cells with this file (docs/spec/CORE_MAP_SPEC.md,
// DECISIONS 117.145), as it does for lane 345's kn_* functions and lane 333's hn_read_request.
// diff-model: sql_retryable sqlite_open sqlite_prepare sqlite_finalize sqlite_exec sqlite_bind_int sqlite_bind_float sqlite_bind_null sqlite_bind_text sqlite_bind_blob sqlite_step sqlite_reset sqlite_columns sqlite_col_name sqlite_param_count sqlite_unbound sqlite_col_type sqlite_col_int sqlite_col_float sqlite_col_blob sqlite_col_text sqlite_changes sqlite_last_rowid sqlite_errcode sqlite_errmsg sqlite_live sqlite_closed
fn model_checks(build: Build) {
    let c = lines_of(&run_fixture("model", build, &[]));
    let py = oracle(&["model"]);
    let mut mismatches = 0usize;
    let mut first = String::new();
    for i in 0..c.len().max(py.len()) {
        if c.get(i) != py.get(i) {
            mismatches += 1;
            if first.is_empty() {
                first = format!("line {}: binding `{:?}`, oracle `{:?}`", i + 1, c.get(i), py.get(i));
            }
        }
    }
    let summary = c.iter().find(|l| l.starts_with("operations ")).cloned().unwrap_or_default();
    println!("{} build: {summary}; lines {} against {}; {mismatches} mismatches", build.name(), c.len(), py.len());
    no_fail_lines(&c);
    assert_eq!(mismatches, 0, "the binding and the oracle differ: {first}");
    assert!(summary.starts_with("operations 5000 rows "), "{summary}");
    assert!(number_after(&c, "operations 5000 rows ") > 10000, "the list must read many rows");
    // the Python module and the shim use one library: the version is the header's
    let version = oracle(&["version"]);
    let header = header_version();
    println!("Python sqlite3 library {}, header {header}", version[0]);
    assert!(!header.is_empty() && version[0] == header, "oracle library {} against header {header}", version[0]);
}

/// C2: the seeded list, plain build.
#[test]
fn model_seeded_operations_match_python_plain() {
    model_checks(Build::Plain);
}

/// C2: the seeded list under the sanitizers.
#[test]
fn model_seeded_operations_match_python_sanitized() {
    model_checks(Build::Sanitized);
}

/// C2: hand-written cells (extreme integers, special floats, NaN, empty and embedded-NUL text, 1 MiB text and blobs, a cell that is
/// not UTF-8), bind index limits, parameter counts after prepare, bind and reset, and the column names. `main.expected` was written
/// from the SQLite documentation; the special float and integer cases were also checked against Python's module.
#[test]
fn model_hand_written_cells_counts_and_names() {
    for build in [Build::Plain, Build::Sanitized] {
        let out = run_fixture("values", build, &[]);
        let expected = read("prototype/tests/sqlite_ffi/values/main.expected");
        assert_eq!(text(&out.stdout), expected, "{}", build.name());
        let lines = lines_of(&out);
        no_fail_lines(&lines);
        if build == Build::Plain {
            let names: Vec<String> = lines.iter().filter(|l| l.starts_with("names ")).cloned().collect();
            assert_eq!(names, oracle(&["names"]), "column names against cursor.description");
        }
    }
}

// ---- C3 ----

/// A line without the library's message (the wording of a message can change between versions; the status and the code cannot).
fn without_message(line: &str) -> String {
    match line.find(" message ") {
        Some(i) => line[..i].to_string(),
        None => line.to_string(),
    }
}

fn errors_checks(build: Build) {
    let dir = fresh_dir(&format!("errors_{}", build.name()));
    // a real file and a symbolic link to it: the open refuses the link (SQLITE_OPEN_NOFOLLOW)
    std::fs::write(dir.join("real.db"), b"").expect("real.db");
    std::os::unix::fs::symlink(dir.join("real.db"), dir.join("link.db")).expect("link.db");
    let out = run_fixture("errors", build, &[dir.to_str().expect("UTF-8 path")]);
    let got = lines_of(&out);
    println!("{}", got.join("\n"));
    no_fail_lines(&got);
    let want: Vec<String> = read("prototype/tests/sqlite_ffi/errors/main.expected").lines().map(|l| l.to_string()).collect();
    let got_bare: Vec<String> = got.iter().map(|l| without_message(l)).collect();
    let want_bare: Vec<String> = want.iter().map(|l| without_message(l)).collect();
    assert_eq!(got_bare, want_bare, "statuses and extended codes");
    // every failure line carries a non-empty message
    for l in got.iter().filter(|l| l.contains(" message ")) {
        let m = l.split(" message ").nth(1).unwrap_or("");
        assert!(!m.trim().is_empty(), "empty message: {l}");
    }
    let syntax = got.iter().find(|l| l.starts_with("syntax error ")).expect("syntax error line");
    assert!(syntax.contains("Err(Syntax)") && syntax.contains("extended 1 message "), "{syntax}");
    // a path that starts with `file:` is a file with that literal name
    let mut names: Vec<String> = std::fs::read_dir(&dir).expect("scratch dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    println!("scratch directory: {names:?}");
    assert!(names.contains(&"file:lit.db".to_string()) && !names.contains(&"lit.db".to_string()), "{names:?}");
    // database files are deleted after the test
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// C3: the statuses, extended codes, messages, busy answer, read-only refusal, one statement per prepare, size limits, hardening.
#[test]
fn errors_statuses_codes_and_hardening_plain() {
    errors_checks(Build::Plain);
}

/// C3: the same under the sanitizers.
#[test]
fn errors_statuses_codes_and_hardening_sanitized() {
    errors_checks(Build::Sanitized);
}

/// C3: the shim never asks for extension loading or URI names.
#[test]
fn errors_shim_has_no_extension_loading_or_uri_flag() {
    let src = read("std/sqlite/cm_sqlite.c").to_lowercase();
    for word in ["sqlite3_load_extension", "sqlite3_enable_load_extension", "sqlite_open_uri"] {
        assert!(!src.contains(word), "cm_sqlite.c contains `{word}`");
    }
}

// ---- lane 480: the authorizer ----

fn pragma_checks(build: Build) {
    let dir = fresh_dir(&format!("pragma_{}", build.name()));
    let out = run_fixture("pragma", build, &[dir.to_str().expect("UTF-8 path")]);
    let got = lines_of(&out);
    println!("{}", got.join("\n"));
    no_fail_lines(&got);
    let want: Vec<String> = read("prototype/tests/sqlite_ffi/pragma/main.expected").lines().map(|l| l.to_string()).collect();
    assert_eq!(got, want, "statuses and effects of the denied, allowed and control cases");
    // the test is not skipped: 42 of the 44 `denied` lines answer Misuse (lane 480 had 33 of 35; lane 489 removed the plain VACUUM row, which
    // works again, and added 10 fts3_tokenizer rows, all Misuse: plain, upper case, two arguments, CTE, scalar subquery, bound name, bound name
    // and bound blob, bound name cast to text, a TEMP view and a TEMP trigger). The other two are texts with nothing to deny: a table-valued
    // function that does not exist and one that takes no write argument. The view and trigger rows are TEMP objects: a persistent one is
    // refused earlier by `trusted_schema` 0 (Syntax) and tests nothing.
    let misuse = got.iter().filter(|l| l.starts_with("denied") && l.contains(" Err(Misuse) | ")).count();
    assert_eq!(misuse, 42, "denied lines that answer Err(Misuse)");
    assert_eq!(got.iter().filter(|l| l.starts_with("denied")).count(), 44, "denied lines");
    assert!(got.iter().filter(|l| l.starts_with("allowed ") || l.starts_with("read ") || l.starts_with("control ")).count() >= 40);
    let mut names: Vec<String> = std::fs::read_dir(&dir).expect("scratch dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert!(names.is_empty(), "the fixture left files behind: {names:?}");
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// Lane 480 (B-1191): SQL text cannot change a connection's settings or attach a database; the allowed pragma forms and the plain
/// statements answer as before.
#[test]
fn pragma_authorizer_denies_settings_and_attach_plain() {
    pragma_checks(Build::Plain);
}

/// Lane 480: the same under the sanitizers.
#[test]
fn pragma_authorizer_denies_settings_and_attach_sanitized() {
    pragma_checks(Build::Sanitized);
}

/// Lane 480: the authorizer is registered in one place and every prepare is the shim's own.
#[test]
fn pragma_shim_has_one_authorizer_and_one_prepare() {
    let src = read("std/sqlite/cm_sqlite.c");
    assert_eq!(src.matches("sqlite3_set_authorizer").count(), 1, "sqlite3_set_authorizer must appear exactly once");
    assert_eq!(src.matches("sqlite3_prepare").count(), 1, "sqlite3_prepare must appear exactly once, in cm_sqlite_prepare");
    assert!(!src.contains("sqlite3_exec"), "cm_sqlite.c must not call sqlite3_exec");
    // lane 489: the library's own fts3_tokenizer switch is turned off at open, beside the authorizer's name deny (no SQL text can turn it on,
    // so a fixture cannot see it; this is the only check that the call is there)
    assert!(src.contains("sqlite3_db_config(c->db, SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, 0, &out)"), "the fts3_tokenizer switch is not turned off at open");
}

/// B-1792: both SQLITE_DIRECTONLY switches are forced off at open as defense-in-depth for the TEMP-table `DEFAULT` authorizer gap,
/// and `docs/spec/STD_SQLITE.md` section 5 documents the gap, `SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER`, and every callable function
/// exposed by SQLite 3.53.4.
#[test]
fn errors_temp_default_defense_in_depth_and_spec() {
    let src = read("std/sqlite/cm_sqlite.c");
    assert!(src.contains("sqlite3_db_config(c->db, SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, 0, &out)"), "ENABLE_FTS3_TOKENIZER must be forced off at open");
    assert!(src.contains("sqlite3_db_config(c->db, SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION, 0, &out)"), "ENABLE_LOAD_EXTENSION must be forced off at open");
    let spec = read("docs/spec/STD_SQLITE.md");
    assert!(spec.contains("SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER"), "STD_SQLITE.md must document SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER");
    assert!(spec.contains("TEMP-table `DEFAULT`"), "STD_SQLITE.md must document the TEMP-table DEFAULT authorizer gap");
    for fn_name in [
        "->", "->>", "abs", "acos", "acosh", "asin", "asinh", "atan", "atan2", "atanh", "avg", "bm25", "ceil", "ceiling", "changes",
        "char", "coalesce", "concat", "concat_ws", "cos", "cosh", "count", "cume_dist", "current_date", "current_time", "current_timestamp",
        "date", "datetime", "degrees", "dense_rank", "exp", "first_value", "floor", "format", "fts3_tokenizer", "fts5", "fts5_get_locale",
        "fts5_insttoken", "fts5_locale", "fts5_source_id", "glob", "group_concat", "hex", "highlight", "if", "ifnull", "iif", "instr",
        "json", "json_array", "json_array_insert", "json_array_length", "json_error_position", "json_extract", "json_group_array",
        "json_group_object", "json_insert", "json_object", "json_patch", "json_pretty", "json_quote", "json_remove", "json_replace",
        "json_set", "json_type", "json_valid", "jsonb", "jsonb_array", "jsonb_array_insert", "jsonb_extract", "jsonb_group_array",
        "jsonb_group_object", "jsonb_insert", "jsonb_object", "jsonb_patch", "jsonb_remove", "jsonb_replace", "jsonb_set", "julianday",
        "lag", "last_insert_rowid", "last_value", "lead", "length", "like", "likelihood", "likely", "ln", "load_extension", "log", "log10",
        "log2", "lower", "ltrim", "match", "matchinfo", "max", "median", "min", "mod", "nth_value", "ntile", "nullif", "octet_length",
        "offsets", "optimize", "percent_rank", "percentile", "percentile_cont", "percentile_disc", "pi", "pow", "power", "printf", "quote",
        "radians", "random", "randomblob", "rank", "replace", "round", "row_number", "rtrim", "sign", "sin", "sinh", "snippet",
        "sqlite_compileoption_get", "sqlite_compileoption_used", "sqlite_log", "sqlite_source_id", "sqlite_version", "sqrt", "strftime",
        "string_agg", "substr", "substring", "subtype", "sum", "tan", "tanh", "time", "timediff", "total", "total_changes", "trim",
        "trunc", "typeof", "unhex", "unicode", "unistr", "unistr_quote", "unixepoch", "unlikely", "upper", "zeroblob",
    ] {
        assert!(spec.contains(&format!("`{fn_name}`")), "STD_SQLITE.md must list `{fn_name}`");
    }
}

// ---- lane 489: VACUUM under the authorizer ----

fn vacuum_checks(build: Build) {
    let dir = fresh_dir(&format!("vacuum_{}", build.name()));
    let out = run_fixture("vacuum", build, &[dir.to_str().expect("UTF-8 path")]);
    let got = lines_of(&out);
    println!("{}", got.join("\n"));
    no_fail_lines(&got);
    let want: Vec<String> = read("prototype/tests/sqlite_ffi/vacuum/main.expected").lines().map(|l| l.to_string()).collect();
    assert_eq!(got, want, "VACUUM compacts, every other ATTACH and DETACH is refused");
    // the test is not skipped: VACUUM and VACUUM main work, and the 11 refused rows answer Misuse
    assert_eq!(got.iter().filter(|l| l.starts_with("compact ") && l.contains(" | Ok(0) | freelist after 0 pages smaller true | ")).count(), 2);
    let misuse = got.iter().filter(|l| l.starts_with("refused ") && l.contains(" Err(Misuse) | ")).count();
    assert_eq!(misuse, 11, "refused lines that answer Misuse (the bound-parameter rows say `step` or `prepare` before it)");
    // only database files are left, never the targets of a refused text
    let mut names: Vec<String> = std::fs::read_dir(&dir).expect("scratch dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert!(names.iter().all(|n| n.ends_with(".db")), "files left behind: {names:?}");
    assert!(!names.iter().any(|n| n == "out.db" || n == "att.db"), "a refused text made a file: {names:?}");
    std::fs::remove_dir_all(&dir).expect("remove the scratch directory");
}

/// Lane 489 (lane 480a FINDING 2): plain `VACUUM` and `VACUUM main` compact a file-backed database again under the authorizer;
/// `VACUUM INTO` a file, `ATTACH` of a file, `:memory:`, an expression or a bound parameter, and every `DETACH` stay refused.
#[test]
fn vacuum_compacts_and_other_attach_forms_stay_refused_plain() {
    vacuum_checks(Build::Plain);
}

/// Lane 489: the same under the sanitizers.
#[test]
fn vacuum_compacts_and_other_attach_forms_stay_refused_sanitized() {
    vacuum_checks(Build::Sanitized);
}

// ---- C4 ----

fn inert_checks(build: Build) {
    let dir = repo().join("prototype/tests/sqlite_ffi");
    let out = run_fixture("inert", build, &[dir.to_str().expect("UTF-8 path")]);
    let lines = lines_of(&out);
    println!("{}", lines.iter().filter(|l| !l.starts_with("spliced ")).cloned().collect::<Vec<_>>().join("\n"));
    no_fail_lines(&lines);
    let payloads = read("prototype/tests/sqlite_ffi/payloads.txt");
    assert_eq!(payloads.lines().count(), 40);
    for want in [
        "payloads 40",
        "text round trips 40",
        "blob round trips 40",
        "schema unchanged after the insert 40",
        "row counts right 40",
        "second-order lookups right 40",
        "tables at the end 2 rows in data 80",
        "live 0",
    ] {
        has(&lines, want);
    }
    let changed = number_after(&lines, "control: spliced payloads that changed a row count or the schema ");
    let stacked = number_after(&lines, "control: spliced payloads refused as more than one statement ");
    println!("control: {changed} of 40 payloads change a row count when spliced into the SQL text; {stacked} more are stacked statements that the one-statement rule refuses");
    assert!(changed >= 5, "the corpus must be a real attack: only {changed} payloads change anything when spliced");
}

/// C4: the 40 payloads are inert as bound text and bound blob parameters, and the control shows they are not harmless as SQL text.
#[test]
fn inert_payloads_are_data_plain() {
    inert_checks(Build::Plain);
}

/// C4: the same under the sanitizers.
#[test]
fn inert_payloads_are_data_sanitized() {
    inert_checks(Build::Sanitized);
}

// ---- C5 ----

/// C5: `--foreign-audit` on an application that imports std.sqlite prints one `foreign:` line per declaration (the handle and 29
/// functions), each with a non-empty reason, and the count equals the `@foreign` attributes in sqlite.cm.
#[test]
fn scope_foreign_audit_lists_every_declaration_with_a_reason() {
    let out = run(&["--foreign-audit", "tests/sqlite_ffi/app/main.cm"], &[], scaled(60));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let decls: Vec<&str> = so.lines().filter(|l| l.contains(" lib=Sqlite ")).collect();
    let attrs = read("std/sqlite/sqlite.cm").lines().filter(|l| l.starts_with("@foreign(")).count();
    assert_eq!(decls.len(), attrs, "{}", report(&out));
    assert_eq!(decls.len(), 30);
    for l in &decls {
        let reason = l.split("reason=\"").nth(1).and_then(|r| r.strip_suffix('"')).unwrap_or("");
        assert!(reason.len() > 10, "empty or short reason: {l}");
    }
    assert!(so.ends_with("foreign: 30 declarations, 29 without stand-in\n"), "{}", report(&out));
    println!("{}", so.lines().map(|l| l.chars().take(150).collect::<String>()).collect::<Vec<_>>().join("\n"));
}

/// C5: the SQLite functions the shim calls are exactly this list, each of which exists in SQLite 3.31.0 (from the SQLite
/// documentation: the oldest is `sqlite3_bind_text` and friends from 3.0; the newest are the `db_config` switches used with
/// `SQLITE_DBCONFIG_TRUSTED_SCHEMA`, 3.31.0), and a library older than 3.31.0 is a build error.
#[test]
fn scope_shim_calls_only_the_listed_sqlite_functions() {
    let src = read("std/sqlite/cm_sqlite.c");
    let mut called: Vec<String> = Vec::new();
    let mut rest = src.as_str();
    while let Some(i) = rest.find("sqlite3_") {
        let tail = &rest[i..];
        let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(tail.len());
        let name = &tail[..end];
        if rest[i + end..].starts_with('(') {
            called.push(name.to_string());
        }
        rest = &tail[end..];
    }
    called.sort();
    called.dedup();
    let allowed = [
        "sqlite3_bind_blob", "sqlite3_bind_double", "sqlite3_bind_int64", "sqlite3_bind_null", "sqlite3_bind_parameter_count", "sqlite3_bind_text",
        "sqlite3_bind_zeroblob", "sqlite3_busy_timeout", "sqlite3_changes", "sqlite3_changes64", "sqlite3_clear_bindings", "sqlite3_close_v2",
        "sqlite3_column_blob", "sqlite3_column_bytes", "sqlite3_column_count", "sqlite3_column_double", "sqlite3_column_int64",
        "sqlite3_column_name", "sqlite3_column_type", "sqlite3_db_config", "sqlite3_errmsg", "sqlite3_extended_errcode",
        "sqlite3_extended_result_codes", "sqlite3_finalize", "sqlite3_last_insert_rowid", "sqlite3_limit", "sqlite3_open_v2",
        "sqlite3_prepare_v2", "sqlite3_reset", "sqlite3_set_authorizer", "sqlite3_step", "sqlite3_stricmp", "sqlite3_total_changes",
        "sqlite3_total_changes64",
    ];
    println!("SQLite functions called by cm_sqlite.c ({}): {}", called.len(), called.join(" "));
    assert_eq!(called, allowed, "functions called by cm_sqlite.c");
    assert!(src.contains("#if SQLITE_VERSION_NUMBER < 3031000\n#error"), "the version guard is missing");
}

/// C5: std alone is unchanged (no foreign section in `std/caiman.toml`), the package manifest has the one section, and the package
/// has no `depends`.
#[test]
fn scope_manifests() {
    assert!(!read("std/caiman.toml").contains("foreign"), "std/caiman.toml must stay free of foreign sections");
    let m = read("std/sqlite/caiman.toml");
    assert!(m.contains("[foreign.Sqlite]") && m.contains("link = \"sqlite3\"") && m.contains("header = \"sqlite3.h\"") && m.contains("c_sources = [\"cm_sqlite.c\"]"));
    assert!(!m.lines().any(|l| l.trim_start().starts_with("depends")), "std/sqlite has no depends");
    assert_eq!(m.matches("[foreign.").count(), 1);
}

/// C5 and C2: the application runs and prints `main.expected`, and STD_SQLITE.md quotes it verbatim (the spec quotes only text that
/// a test runs).
#[test]
fn scope_application_prints_expected_and_the_spec_quotes_it() {
    for build in [Build::Plain, Build::Sanitized] {
        let out = run_fixture("app", build, &[]);
        assert_eq!(text(&out.stdout), read("prototype/tests/sqlite_ffi/app/main.expected"), "{}", build.name());
    }
    let spec = read("docs/spec/STD_SQLITE.md");
    let quote = format!("`prototype/tests/sqlite_ffi/app/main.cm`\n\n```\n{}```", read("prototype/tests/sqlite_ffi/app/main.cm"));
    assert!(spec.contains(&quote), "STD_SQLITE.md does not quote the application verbatim");
    let expected = format!("`prototype/tests/sqlite_ffi/app/main.expected`\n\n```\n{}```", read("prototype/tests/sqlite_ffi/app/main.expected"));
    assert!(spec.contains(&expected), "STD_SQLITE.md does not quote the expected output verbatim");
}

fn rt3_16_checks(build: Build) {
    let env: Vec<(&str, &str)> = match build {
        Build::Plain => vec![],
        Build::Sanitized => vec![("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
    };
    let out = run(&["--run-c", "tests/testing/redteam_tw9/rt3_16_pkg/main.cm"], &env, scaled(90));
    if build == Build::Sanitized {
        no_findings(&out);
    }
    let so = text(&out.stdout);
    println!("{}", so);
    assert_eq!(out.status.code(), Some(1), "expected rt3_16 exploit to be refused:\n{}", report(&out));
    assert!(so.contains("vtable_fts5 Ok(3) fts4 Err(Misuse:23) fts3 Err(Misuse:23) rtree Err(Misuse:23) dbstat Err(Misuse:23) csv Err(Misuse:23) denied_ctrl Err(Misuse:23)"), "{}", so);
    assert!(so.contains("exec_select_param Err(Misuse:0) exec_insert_param Err(Misuse:0) null_rows 0"), "{}", so);
    assert!(so.contains("RT3_16_CONFIRMED false"), "{}", so);
}

/// B-2326 (RT3-16): cm_authorize allow-lists fts5 only on CREATE VIRTUAL TABLE, sqlite_exec refuses statements with
/// unbound parameters (Err(Misuse)), and 64-bit change-count APIs are used without sanitizer findings.
#[test]
fn rt3_16_vtable_allowlist_and_exec_param_guard_plain() {
    rt3_16_checks(Build::Plain);
}

/// B-2326 (RT3-16): the same under ASan and UBSan with leak detection.
#[test]
fn rt3_16_vtable_allowlist_and_exec_param_guard_sanitized() {
    rt3_16_checks(Build::Sanitized);
}
