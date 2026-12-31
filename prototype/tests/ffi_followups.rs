//! Lane 302 (FFI stage F1 follow-ups, B-851 to B-856; checks C1 to C3): the link step under `caiman test` and `caiman bench`,
//! the `--foreign-audit` listing, a `Foreign[X]` effect written on a trait method, and the single diagnostic prefix. Every test
//! runs the real binary. Generated files go to `scratch/ffi_followups/` at the repository root (git-ignored).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run(args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// `scratch/ffi_followups/<name>` at the repository root, emptied first.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("ffi_followups").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn write_file(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 path")
}

/// A copy of `tests/ffi_link/` (its manifest changed by `edit`) in a fresh directory.
fn link_copy(name: &str, edit: impl Fn(&str) -> String) -> PathBuf {
    let dir = fresh_dir(name);
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ffi_link");
    for f in ["cm_mix.c", "link.cm"] {
        std::fs::copy(src.join(f), dir.join(f)).expect("copy a fixture file");
    }
    write_file(&dir.join("caiman.toml"), &edit(&std::fs::read_to_string(src.join("caiman.toml")).expect("the fixture manifest")));
    dir
}

/// C1 (B-856): `caiman test` links the manifest's `c_sources` and `-l` flags, so the C half runs: ok, no engine diff and no
/// "the C engine did not run this unit" note.
#[test]
fn c1_test_links_the_foreign_libraries() {
    let out = run(&["test", "tests/ffi_link/link.cm"], scaled(300));
    let (so, se) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("test result: ok. 4 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 4 units, engines interp+c"), "{}", report(&out));
    assert!(!so.contains("did not run this unit") && !se.contains("did not run this unit"), "{}", report(&out));
}

/// C1 (B-856): `caiman bench` links them too, and the row prints its result line.
#[test]
fn c1_bench_links_the_foreign_libraries() {
    let out = run(&["bench", "tests/ffi_link/link.cm"], scaled(300));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("ok   tests/ffi_link/link.cm:") && so.contains(" mix "), "{}", report(&out));
    assert!(so.contains("1 bench row(s)"), "{}", report(&out));
}

/// C1 (D1): without the shim in `c_sources` the C half cannot link; for a program with a `@foreign` function that is an
/// ERROR naming the libraries, never `ok` with a note.
#[test]
fn c1_missing_c_sources_is_an_error_verdict_naming_the_libraries() {
    let dir = link_copy("no_c_sources", |m| m.lines().filter(|l| !l.starts_with("c_sources")).collect::<Vec<_>>().join("\n") + "\n");
    let out = run(&["test", path_str(&dir.join("link.cm"))], scaled(300));
    let so = text(&out.stdout);
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("4 errors") && !so.contains("test result: ok"), "{}", report(&out));
    // GNU ld says `undefined reference to`; Apple ld (clang) says `Undefined symbols for architecture ...`.
    assert!(so.contains("@foreign functions of Libm, Shim") && (so.contains("undefined reference to") || so.contains("Undefined symbols for")) && so.contains("cm_mix"), "{}", report(&out));
}

/// C1 (D1): a missing `-l` flag is an ERROR too (`cm_mix.c` is linked; `cos` needs libm, which cc adds anyway, so the
/// library under test is a real one: libz with `crc32_z`).
#[test]
fn c1_missing_link_flag_is_an_error_verdict() {
    let dir = fresh_dir("no_link_flag");
    write_file(&dir.join("caiman.toml"), "package = \"nolink\"\nlayer = 2\n[foreign.Zlib]\nheader = \"zlib.h\"\n");
    write_file(
        &dir.join("z.cm"),
        r#"@foreign(lib: Zlib, reason: "reads buf inside its length only; keeps nothing")
fn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib] {
    crc
}
test "crc of nothing" {
    check crc32_z(0, bytes_from_str("")) == 0;
}
"#,
    );
    let out = run(&["test", path_str(&dir.join("z.cm"))], scaled(300));
    let so = text(&out.stdout);
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("1 errors") && so.contains("@foreign functions of Zlib") && so.contains("crc32_z"), "{}", report(&out));
}

/// C2 (B-851): the audit lists the three declarations of the lane 221 package, sorted, with the summary.
#[test]
fn c2_foreign_audit_lists_the_declarations() {
    let out = run(&["--foreign-audit", "tests/ffi/ffi.cm"], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    let lines: Vec<&str> = so.lines().collect();
    assert_eq!(lines.len(), 4, "{}", report(&out));
    assert!(lines[0].starts_with("foreign: ffi cos lib=Libm symbol=cos header=math.h stand-in=yes reason=\""), "{}", lines[0]);
    assert!(lines[1].starts_with("foreign: ffi crc32_z lib=Zlib symbol=crc32_z header=zlib.h stand-in=yes reason=\""), "{}", lines[1]);
    assert!(lines[2].starts_with("foreign: ffi getrandom lib=Libc symbol=cm_getrandom header=sys/random.h stand-in=no reason=\""), "{}", lines[2]);
    assert_eq!(lines[3], "foreign: 3 declarations, 1 without stand-in");
}

/// C2 (B-851): a program with no `@foreign` function prints the zero summary and exits 0.
#[test]
fn c2_foreign_audit_of_a_program_without_foreign_functions() {
    let dir = fresh_dir("audit_none");
    write_file(&dir.join("none.cm"), "fn main() { print(1); }\n");
    let out = run(&["--foreign-audit", path_str(&dir.join("none.cm"))], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "foreign: 0 declarations, 0 without stand-in\n", "{}", report(&out));
}

/// A package declaring `Shim`; `trait Mixer` has `mix2` with `effect` on the trait signature, the impl declares none, and the
/// caller `go` is declared `with {caller}`.
fn trait_program(effect: &str, caller: &str) -> String {
    format!(
        "trait Mixer {{\n    fn mix2(borrow self, a: Int): Int with {effect};\n}}\nstruct M {{ k: Int }}\nimpl Mixer for M {{\n    fn mix2(borrow self, a: Int): Int {{ a + self.k }}\n}}\nfn go(m: M): Int with {caller} {{\n    m.mix2(1)\n}}\nfn main() with {caller} {{\n    print(go(M{{k: 2}}));\n}}\n"
    )
}

fn run_trait_case(name: &str, effect: &str, caller: &str) -> Output {
    let dir = fresh_dir(name);
    write_file(&dir.join("caiman.toml"), "package = \"tr\"\nlayer = 2\n[foreign.Shim]\nlink = \"c\"\nheader = \"stdlib.h\"\n");
    write_file(&dir.join("t.cm"), &trait_program(effect, caller));
    run(&[path_str(&dir.join("t.cm"))], scaled(60))
}

/// C2 (B-853): a caller of a trait method written `with Foreign[Shim]` must declare it: E0301 naming the effect and the method.
#[test]
fn c2_trait_method_foreign_effect_binds_the_caller() {
    let out = run_trait_case("trait_neg", "Foreign[Shim]", "Net");
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(err.contains("error[E0301]: function `go` uses effect `Foreign[Shim]` it did not declare (via trait method `mix2`)"), "{}", report(&out));
}

/// C2 (B-853): the same caller with `Foreign[Shim]` compiles and runs.
#[test]
fn c2_trait_method_foreign_effect_declared_runs() {
    let out = run_trait_case("trait_pos", "Foreign[Shim]", "Foreign[Shim]");
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "3\n", "{}", report(&out));
}

/// C2 (B-853, regression): a trait method `with Net` still binds a caller without `Net`, and a caller with it runs.
#[test]
fn c2_trait_method_net_effect_is_unchanged() {
    let neg = run_trait_case("trait_net_neg", "Net", "Foreign[Shim]");
    assert_eq!(neg.status.code(), Some(1), "{}", report(&neg));
    assert!(text(&neg.stderr).contains("error[E0301]: function `go` uses effect `Net` it did not declare (via trait method `mix2`)"), "{}", report(&neg));
    let pos = run_trait_case("trait_net_pos", "Net", "Net");
    assert_eq!(pos.status.code(), Some(0), "{}", report(&pos));
}

/// C2 (B-853, B-997): an effect name that is neither known nor a `Foreign[X]` on a trait method is rejected as it is on a
/// `fn` (lane 448): exit 1, the message on stderr, the program not run.
#[test]
fn c2_unknown_effect_on_a_trait_method_is_rejected() {
    let out = run_trait_case("trait_unknown", "Frobnicate", "Net");
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(text(&out.stderr).contains("unknown effect `Frobnicate` in the `with` clause of trait method `mix2`"), "{}", report(&out));
    assert!(!text(&out.stdout).contains('3'), "{}", report(&out));
}

/// C3 (B-854): `--run-c` on a package whose manifest lacks a library prints the E1502 line once, with one prefix.
#[test]
fn c3_package_diagnostic_has_one_prefix() {
    let dir = fresh_dir("one_prefix");
    write_file(&dir.join("caiman.toml"), "package = \"nolib\"\nlayer = 2\n");
    write_file(
        &dir.join("p.cm"),
        "@foreign(lib: Libm, reason: \"pure\")\nfn cos(x: Float): Float with Foreign[Libm];\nfn main() with Foreign[Libm] { print(cos(0.0)); }\n",
    );
    let file = path_str(&dir.join("p.cm")).to_string();
    for args in [vec!["--run-c", &file], vec![&file], vec!["bench", &file], vec!["--emit-mir", &file], vec!["test", &file]] {
        let out = run(&args, scaled(60));
        // `caiman test` prints its load error on stdout, the others on stderr
        let err = text(&out.stderr) + &text(&out.stdout);
        assert_ne!(out.status.code(), Some(0), "{}", report(&out));
        assert_eq!(err.matches("E1502").count(), 1, "{}", report(&out));
        assert!(!err.contains("error: error["), "{}", report(&out));
        if args[0] != "test" {
            assert!(err.starts_with("error[E1502]:"), "{}", report(&out));
        }
    }
}

/// B-2124: sibling C `long` / `unsigned long` bindings (`labs`, `adler32_z`) compile cleanly against system/library headers
/// without wrapper headers, wrong Caiman types still fail `cc` with `conflicting types`, and non-`long` `@foreign` programs
/// keep unchanged prototypes (`double cos(double);`, `int64_t cm_mix(int64_t);`).
#[test]
fn b2124_sibling_long_bindings_and_non_long_unchanged() {
    let dir = fresh_dir("b2124_siblings");
    write_file(
        &dir.join("caiman.toml"),
        "package = \"b2124_sib\"\nlayer = 2\n[foreign.Libc]\nlink = \"c\"\nheader = \"stdlib.h\"\n[foreign.Zlib]\nlink = \"z\"\nheader = \"zlib.h\"\n",
    );
    write_file(
        &dir.join("main.cm"),
        r#"@foreign(lib: Libc, reason: "pure")
fn labs(x: Int): Int with Foreign[Libc];
@foreign(lib: Zlib, reason: "pure; reads buf within its length")
fn adler32_z(adler: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];
fn main() with Foreign[Libc], Foreign[Zlib] {
    let data = bytes_from_str("Wikipedia");
    print(labs(-42), adler32_z(1, data));
}
"#,
    );
    let main_cm = dir.join("main.cm");
    let emit = run(&["--emit-c", path_str(&main_cm)], scaled(120));
    assert_eq!(emit.status.code(), Some(0), "{}", report(&emit));
    let emitted = text(&emit.stdout);
    assert!(emitted.contains("long labs(long);"), "labs must emit `long`:\n{emitted}");
    assert!(emitted.contains("unsigned long adler32_z(unsigned long, const uint8_t*, size_t);"), "adler32_z must emit `unsigned long`:\n{emitted}");

    let c_file = dir.join("sib.c");
    let bin_file = dir.join("sib");
    write_file(&c_file, &emitted);
    let cc_bin = if cfg!(target_os = "macos") && Path::new("/opt/homebrew/opt/llvm/bin/clang").is_file() {
        "/opt/homebrew/opt/llvm/bin/clang"
    } else if cfg!(target_os = "macos") {
        "/usr/bin/cc"
    } else {
        "cc"
    };
    let mut cc = Command::new(cc_bin);
    cc.args(["-O1", "-g", "-o"]).arg(&bin_file).arg(&c_file).args(["-lz", "-lm"]);
    let cc_out = output_within(&mut cc, scaled(120), "cc sibling long bindings").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cc_out.status.code(), Some(0), "{}", report(&cc_out));
    let run_bin = output_within(&mut Command::new(&bin_file), scaled(60), "run sib").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(run_bin.status.code(), Some(0), "{}", report(&run_bin));
    assert_eq!(text(&run_bin.stdout), "42 300286872\n");

    // Non-long program (`tests/ffi_link/link.cm`) keeps exact `double cos(double);` and `int64_t cm_mix(int64_t);` prototypes.
    let link_emit = run(&["--emit-c", "tests/ffi_link/link.cm"], scaled(120));
    assert_eq!(link_emit.status.code(), Some(0), "{}", report(&link_emit));
    let link_c = text(&link_emit.stdout);
    assert!(link_c.contains("double cos(double);"), "non-long cos prototype changed");
    assert!(link_c.contains("int64_t cm_mix(int64_t, int64_t);"), "non-long shim prototype changed");

    // Wrong signature on `crc32_z` (`Int32` instead of `UInt64`) is still caught by `cc` against `zlib.h`.
    let bad_dir = fresh_dir("b2124_bad_sig");
    write_file(&bad_dir.join("caiman.toml"), "package = \"bad_crc\"\nlayer = 2\n[foreign.Zlib]\nlink = \"z\"\nheader = \"zlib.h\"\n");
    write_file(
        &bad_dir.join("bad.cm"),
        "@foreign(lib: Zlib, reason: \"pure\")\nfn crc32_z(crc: Int32, buf: borrow Bytes): Int32 with Foreign[Zlib];\nfn main() with Foreign[Zlib] { print(crc32_z(0, bytes_from_str(\"a\"))); }\n",
    );
    let bad_out = run(&["--run-c", path_str(&bad_dir.join("bad.cm"))], scaled(120));
    assert_ne!(bad_out.status.code(), Some(0), "{}", report(&bad_out));
    assert!(text(&bad_out.stderr).contains("conflicting types"), "{}", report(&bad_out));
}
