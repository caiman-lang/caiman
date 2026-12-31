//! B-2413 (`std/postgres/`): dual-engine wire_v3 codec, pure SCRAM parsers, 10,000-seed mutation fuzzing,
//! RFC 7677 SCRAM-SHA-256 vector (--engine c), and compile-fail guards (E0406, E1505, E0706).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REL_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -Wall -Werror";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "sanitized run reported `{m}`\n{}", report(out));
    }
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/postgres_wire"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_app(dir: &Path, toml: &str, main_cm: &str) {
    fs::write(dir.join("caiman.toml"), toml).expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_interp(dir: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("main.cm").current_dir(dir);
    output_within(&mut cmd, scaled(120), "caiman-proto interp main.cm").unwrap_or_else(|e| panic!("{e}"))
}

fn run_c_with_flags(dir: &Path, cflags: &str, san: bool) -> Output {
    let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", "main.cm"]).env("CAIMAN_CFLAGS", cflags).current_dir(dir);
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = output_within(&mut cmd, scaled(180), "caiman-proto --run-c main.cm").unwrap_or_else(|e| panic!("{e}"));
    if san {
        no_findings(&out);
    }
    out
}

#[test]
fn wire_v3_unit_suite_passes_both_engines() {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--json", "std/postgres/wire_v3.cm"]).current_dir(repo_root());
    let out = output_within(&mut cmd, scaled(180), "caiman-proto test --json wire_v3.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "{}", report(&out));
    let stdout = text(&out.stdout);
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"), "unit failed: {line}");
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(line.contains("\"live\":0"), "C unit leaked: {line}");
            c_pass += 1;
        }
    }
    assert!(interp_pass >= 5 && interp_pass == c_pass, "expected >= 5 units on both engines: {stdout}");
}

#[test]
fn scram_rfc7677_c_engine_passes() {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "c", "--json", "std/postgres/scram.cm"]).current_dir(repo_root());
    let out = output_within(&mut cmd, scaled(180), "caiman-proto test --engine c scram.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "{}", report(&out));
    let stdout = text(&out.stdout);
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(line.contains("\"verdict\":\"pass\""), "unit failed: {line}");
        assert!(line.contains("\"live\":0"), "C unit leaked: {line}");
        c_pass += 1;
    }
    assert!(c_pass >= 2, "expected >= 2 scram units: {stdout}");
}

#[test]
fn scram_pure_parsers_pass_both_engines() {
    let dir = scratch("scram_pure");
    let main_cm = r#"
import std.postgres.wire_v3;
import std.postgres.scram;

pub fn main() {
    let cf = scram_client_first("a=b,c", "rOprNGfwEbeRWgbNEkqO");
    let sf = bytes_from_str("r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096");
    let parsed = scram_parse_server_first(sf, "rOprNGfwEbeRWgbNEkqO");
    let sfin = scram_parse_server_final(bytes_from_str("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="));
    let ok1 = match cf { Ok(b) => bytes_eq_str(b, "n,,n=a=3Db=2Cc,r=rOprNGfwEbeRWgbNEkqO"), Err(_) => false };
    let ok2 = match parsed { Ok(p) => p.iters == 4096 && bytes_len(p.salt) == 16, Err(_) => false };
    let ok3 = match sfin { Ok(sig) => bytes_len(sig) == 32, Err(_) => false };
    let rej1 = scram_parse_server_first(bytes_from_str("r=wrong,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096"), "rOprNGfwEbeRWgbNEkqO") is Err(_);
    let rej2 = scram_parse_server_final(bytes_from_str("e=unknown-user")) is Err(_);
    print(ok1, ok2, ok3, rej1, rej2);
}
"#;
    write_app(&dir, "package = \"scram_pure_test\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\n", main_cm);
    let i_out = run_interp(&dir);
    assert!(i_out.status.success(), "{}", report(&i_out));
    let c_rel = run_c_with_flags(&dir, REL_CFLAGS, false);
    assert!(c_rel.status.success(), "{}", report(&c_rel));
    let c_san = run_c_with_flags(&dir, SAN_CFLAGS, true);
    assert!(c_san.status.success(), "{}", report(&c_san));
    assert_eq!(text(&i_out.stdout), "true true true true true\n");
    assert_eq!(text(&c_rel.stdout), text(&i_out.stdout));
    assert_eq!(text(&c_san.stdout), text(&i_out.stdout));
}

#[test]
fn wire_v3_10000_seed_mutation_fuzz_both_engines_and_sanitizers() {
    let dir = scratch("fuzz_10k");
    let main_cm = r#"
import std.postgres.wire_v3;

fn build_sample(): Bytes {
    var frame = bytes_with_cap(64);
    bytes_push_be(frame, 1, 68);
    bytes_push_be(frame, 4, 18);
    bytes_push_be(frame, 2, 2);
    bytes_push_be(frame, 4, 2);
    bytes_push_copy(frame, bytes_from_str("42"), 0, 2);
    bytes_push_be(frame, 4, 4294967295);
    frame
}

fn step(s: Int): Int {
    (s * 1103515245 + 12345) & 2147483647
}

pub fn main() {
    let base = build_sample();
    var seed = 20261229;
    var ok_frames = 0;
    var i = 0;
    var names = bytes_new(0);
    while i < 10000 {
        seed = step(seed);
        var buf = bytes_new(bytes_len(base));
        bytes_copy(buf, 0, base, 0, bytes_len(base));
        let pos = seed % bytes_len(buf);
        let bval = (seed / 13) % 256;
        bytes_put_be(buf, pos, 1, bval);
        if (i % 5) == 0 {
            let cut = (seed / 17) % bytes_len(buf);
            bytes_truncate(buf, cut);
        }
        match pg_frame_head(buf, 0, 4096) {
            Ok(Some(_)) => { ok_frames = ok_frames + 1; },
            _ => {},
        }
        let blen = if bytes_len(buf) > 5 { bytes_len(buf) - 5 } else { 0 };
        discard pg_row_cell_span(buf, 5, blen, 0);
        discard pg_decode_err_fields(buf, 5, blen);
        discard pg_decode_row_desc_names(buf, 5, blen, names);
        discard pg_decode_auth(buf, 5, blen);
        discard pg_decode_cmd_affected(buf, 5, blen);
        discard pg_bytea_decode(buf);
        i = i + 1;
    }
    print(i, ok_frames >= 0);
}
"#;
    write_app(&dir, "package = \"wire_fuzz_test\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\n", main_cm);
    let i_out = run_interp(&dir);
    assert!(i_out.status.success(), "{}", report(&i_out));
    let c_rel = run_c_with_flags(&dir, REL_CFLAGS, false);
    assert!(c_rel.status.success(), "{}", report(&c_rel));
    let c_san = run_c_with_flags(&dir, SAN_CFLAGS, true);
    assert!(c_san.status.success(), "{}", report(&c_san));
    assert_eq!(text(&i_out.stdout), "10000 true\n");
    assert_eq!(text(&c_rel.stdout), text(&i_out.stdout));
    assert_eq!(text(&c_san.stdout), text(&i_out.stdout));
}

#[test]
fn compile_fail_e0406_classified_password_and_e1505_e0706_boundaries() {
    // 1. E0406: printing Classified[Str] password
    let d1 = scratch("cf_e0406");
    write_app(
        &d1,
        "package = \"cf_e0406\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\n",
        "import std.postgres.postgres;\npub fn main() {\n    let pw = classify(\"s3cr3t\");\n    print(pw);\n}\n",
    );
    let o1 = Command::new(BIN).args(["--emit-c", "main.cm", "-o", "out.c"]).current_dir(&d1).output().expect("emit-c");
    assert!(!o1.status.success(), "expected E0406 failure\n{}", report(&o1));
    assert!(text(&o1.stderr).contains("E0406") || text(&o1.stdout).contains("E0406"), "{}", report(&o1));

    // 2. E1505: exposing postgres internal/non-shared type without listing postgres in `shared`
    let d2 = scratch("cf_e1505");
    write_app(
        &d2,
        "package = \"cf_e1505\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\nshared = [\"std\"]\nexposes = [\"*\"]\n",
        "import std.postgres.postgres;\npub fn leak_conn(c: borrow PgConn): Int { 0 }\npub fn main() {}\n",
    );
    let o2 = Command::new(BIN).args(["--emit-c", "main.cm", "-o", "out.c"]).current_dir(&d2).output().expect("emit-c");
    assert!(!o2.status.success(), "expected E1505 failure\n{}", report(&o2));
    assert!(text(&o2.stderr).contains("E1505") || text(&o2.stdout).contains("E1505"), "{}", report(&o2));

    // 3. E0706: constructing opaque PgRows outside package postgres
    let d3 = scratch("cf_e0706");
    write_app(
        &d3,
        "package = \"cf_e0706\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\n",
        "import std.postgres.wire_v3;\npub fn main() {\n    let r = PgRows { ncols: 0, nrows: 0, affected: 0, col_names: bytes_new(0), data: bytes_new(0), row_offs: bytes_new(0) };\n}\n",
    );
    let o3 = Command::new(BIN).args(["--emit-c", "main.cm", "-o", "out.c"]).current_dir(&d3).output().expect("emit-c");
    assert!(!o3.status.success(), "expected E0706 failure\n{}", report(&o3));
    assert!(text(&o3.stderr).contains("E0706") || text(&o3.stdout).contains("E0706"), "{}", report(&o3));
}

#[test]
fn pg_rows_int_bigint_bounds_and_overflow_both_engines() {
    let dir = scratch("bigint_bounds");
    let main_cm = r#"
import std.postgres.wire_v3;

fn mk_row(s: Str): Bytes {
    let b = bytes_from_str(s);
    var body = bytes_with_cap(16 + bytes_len(b));
    bytes_push_be(body, 2, 1);
    bytes_push_be(body, 4, bytes_len(b));
    bytes_push_copy(body, b, 0, bytes_len(b));
    body
}

pub fn main() {
    var data = bytes_with_cap(256);
    var offs = bytes_with_cap(64);
    let r0 = mk_row("-9223372036854775808");
    let r1 = mk_row("9223372036854775807");
    let r2 = mk_row("9223372036854775808");
    let r3 = mk_row("-9223372036854775809");
    discard pg_rows_push_into(data, offs, r0, 0, bytes_len(r0));
    discard pg_rows_push_into(data, offs, r1, 0, bytes_len(r1));
    discard pg_rows_push_into(data, offs, r2, 0, bytes_len(r2));
    discard pg_rows_push_into(data, offs, r3, 0, bytes_len(r3));
    let rows = pg_rows_finish(1, 4, 0, bytes_new(0), data, offs);
    let ok_min = match pg_rows_int(rows, 0, 0) { Ok(v) => v == (-9223372036854775807 - 1), Err(_) => false };
    let ok_max = match pg_rows_int(rows, 1, 0) { Ok(v) => v == 9223372036854775807, Err(_) => false };
    let ok_ov1 = match pg_rows_int(rows, 2, 0) { Err(PgError::Protocol) => true, _ => false };
    let ok_ov2 = match pg_rows_int(rows, 3, 0) { Err(PgError::Protocol) => true, _ => false };
    print(ok_min, ok_max, ok_ov1, ok_ov2);
}
"#;
    write_app(&dir, "package = \"bigint_bounds_test\"\nlayer = 4\ndepends = [\"std\", \"postgres\"]\n", main_cm);
    let i_out = run_interp(&dir);
    assert!(i_out.status.success(), "{}", report(&i_out));
    let c_rel = run_c_with_flags(&dir, REL_CFLAGS, false);
    assert!(c_rel.status.success(), "{}", report(&c_rel));
    let c_san = run_c_with_flags(&dir, SAN_CFLAGS, true);
    assert!(c_san.status.success(), "{}", report(&c_san));
    assert_eq!(text(&i_out.stdout), "true true true true\n");
    assert_eq!(text(&c_rel.stdout), text(&i_out.stdout));
    assert_eq!(text(&c_san.stdout), text(&i_out.stdout));
}
