//! Lane 375 (DECISIONS 117.375, B-1095; checks C1 and C3): `wipe` of `std/crypto/` overwrites the whole capacity of a buffer.
//! C1: a program (`crypto_wipe_375/app/main.cm`) fills buffers with 0xAA, cuts them back with `bytes_clear` or `bytes_truncate`,
//! wipes them and reads every byte of their capacity back through `peek` (`crypto_wipe_375/peek`, a test-only foreign function that
//! reads a live block and never a freed one); every line must say `nonzero=0` and the length and capacity must be unchanged. The
//! program runs plain, under ASan and UBSan with leak detection, and with `-O2` and `-O3`. C3: the shim is compiled with `-O2` and
//! `-O3` and calls the library's cleanse function and nothing the optimizer may delete, and the C that `--emit-c` writes calls
//! the shim after the zero fill. Generated files go to `scratch/crypto_wipe_375/` (git-ignored). The runs of the program share the
//! stem `main`, so they happen in one test.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];
const APP: &str = "tests/crypto_wipe_375/app/main.cm";

/// What the program prints when every byte of every capacity is zero, the lengths are kept and the capacities do not change.
const EXPECTED: &str = "\
clear 32 len=0 cap=32 nonzero=0
cut 64 to 20 len=20 cap=64 nonzero=0
cap 1 len=1 cap=1 nonzero=0
cap 1 cleared to 0 len=0 cap=1 nonzero=0
cap 7 len=3 cap=7 nonzero=0
cap 8 len=8 cap=8 nonzero=0
cap 9 len=2 cap=9 nonzero=0
cap 16 len=5 cap=16 nonzero=0
cap 4096 len=100 cap=4096 nonzero=0
full 64 len=64 cap=64 nonzero=0
cap 0 len=0 cap=0 nonzero=0
";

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

/// `scratch/crypto_wipe_375/<name>`, emptied first.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("crypto_wipe_375").join(name);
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

/// One run of the program with the given C flags; its output must be `EXPECTED`.
fn run_app(label: &str, flags: Option<&str>, sanitized: bool) {
    let mut env: Vec<(&str, &str)> = Vec::new();
    if let Some(f) = flags {
        env.push(("CAIMAN_CFLAGS", f));
    }
    if sanitized {
        env.push(("ASAN_OPTIONS", "detect_leaks=1"));
    }
    let out = run(&["--run-c", APP], &env, scaled(300));
    println!("{label}: exit {:?}\n{}", out.status.code(), text(&out.stdout));
    assert_eq!(out.status.code(), Some(0), "{label}\n{}", report(&out));
    assert_eq!(text(&out.stdout), EXPECTED, "{label}\n{}", report(&out));
    if sanitized {
        no_findings(&out);
    }
}

/// C1: after `bytes_clear` or `bytes_truncate` and `wipe`, every byte of the whole capacity reads back as zero, the length is kept
/// and the capacity is unchanged, for the edges of the 8-byte step (1, 7, 8, 9, 16, 4096), a full buffer and capacity 0; plain,
/// under ASan and UBSan with leak detection, and with `-O2` and `-O3`.
#[test]
fn c1_wipe_zeroes_the_whole_capacity_plain_sanitized_and_optimized() {
    run_app("plain", None, false);
    run_app("asan+ubsan", Some(SAN_FLAGS), true);
    run_app("-O2", Some("-O2"), false);
    run_app("-O3", Some("-O3"), false);
}

fn cc_object(dir: &Path, opt: &str) -> PathBuf {
    let obj = dir.join(format!("cm_crypto{opt}.o"));
    let cc = Command::new("cc").args([opt, "-c", "-o"]).arg(&obj).arg(repo().join("std/crypto/cm_crypto.c")).output().expect("cc starts");
    assert!(cc.status.success(), "cc {opt} -c failed:\n{}", report(&cc));
    obj
}

fn tool(name: &str, args: &[&str], obj: &Path) -> String {
    let out = Command::new(name).args(args).arg(obj).output().unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(out.status.success(), "{name} failed:\n{}", report(&out));
    text(&out.stdout)
}

/// C3: the shim compiled with `-O2` and `-O3` imports `OPENSSL_cleanse` and none of the plain clearing functions the optimizer may
/// delete as a dead store, and the `-O2` body of `cm_wipe` calls or jumps to `OPENSSL_cleanse`.
#[test]
fn c3_shim_object_calls_the_cleanse_function_and_nothing_deletable() {
    let dir = fresh_dir("objects");
    for opt in ["-O2", "-O3"] {
        let obj = cc_object(&dir, opt);
        let undefined = tool("nm", &["-u"], &obj);
        println!("nm -u ({opt}):\n{undefined}");
        // Mach-O prefixes C symbols with an underscore (`_OPENSSL_cleanse`); ELF does not.
        let names: Vec<&str> = undefined.lines().filter_map(|l| l.split_whitespace().last()).map(|n| n.trim_start_matches('_')).collect();
        assert!(names.iter().any(|n| n.starts_with("OPENSSL_cleanse")), "{opt}: OPENSSL_cleanse is not imported\n{undefined}");
        for banned in ["memset", "bzero", "explicit_bzero"] {
            assert!(!names.iter().any(|n| n.starts_with(banned)), "{opt}: the object imports {banned}\n{undefined}");
        }
    }
    let obj = cc_object(&dir, "-O2");
    let dis = tool("objdump", &["-d", "-r", "--no-show-raw-insn"], &obj);
    // Mach-O labels the function `<_cm_wipe>:`; the `cm_wipe>:` suffix matches both spellings.
    let body: Vec<&str> = dis.lines().skip_while(|l| !l.contains("cm_wipe>:")).skip(1).take_while(|l| !l.trim().is_empty()).collect();
    assert!(!body.is_empty(), "no body of cm_wipe in the disassembly\n{dis}");
    // A relocation line (`R_X86_64_PLT32 OPENSSL_cleanse`) follows the `call` or `jmp` instruction it belongs to.
    let reloc = body.iter().position(|l| l.contains("OPENSSL_cleanse")).unwrap_or_else(|| panic!("cm_wipe names no OPENSSL_cleanse\n{}", body.join("\n")));
    // Relocation lines are `R_X86_64_PLT32` on ELF and `ARM64_RELOC_BRANCH26` on Mach-O (arm64 branches with `bl`).
    let instr = body[..reloc].iter().rev().find(|l| !l.contains("RELOC") && !l.contains("R_X86_64")).copied().unwrap_or("");
    println!("cm_wipe at -O2:\n{}\n{}", instr, body[reloc]);
    assert!(instr.contains("call") || instr.contains("jmp") || instr.contains("bl"), "cm_wipe does not call or jump to OPENSSL_cleanse\n{}", body.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// C3: in the C that `--emit-c` writes for the program, `std_crypto_crypto__wipe` calls the shim after the zero fill (the pushes of
/// zero bytes) and cuts the length back after the call. The line numbers are printed.
#[test]
fn c3_emitted_c_calls_the_shim_after_the_zero_fill() {
    let dir = fresh_dir("emit");
    let c = dir.join("e.c");
    let out = run(&["--emit-c", APP, "-o", c.to_str().expect("UTF-8 path")], &[], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let src = std::fs::read_to_string(&c).expect("the emitted C");
    let start = src.find("rt_unit std_crypto_crypto__wipe(rt_bytes* restrict v1) {").expect("the wipe function in the emitted C");
    let end = start + src[start..].find("\n}\n").expect("the end of the wipe function");
    let lines: Vec<&str> = src[start..end].lines().collect();
    let first = |pat: &str| lines.iter().position(|l| l.contains(pat));
    let push = first("rt_bytes_push").unwrap_or_else(|| panic!("no zero fill in wipe\n{}", lines.join("\n")));
    let call = first("std_crypto_crypto__cr_wipe_raw(").unwrap_or_else(|| panic!("no call of the shim wrapper\n{}", lines.join("\n")));
    let cut = lines.iter().rposition(|l| l.contains("rt_bytes_truncate")).unwrap_or_else(|| panic!("no truncate\n{}", lines.join("\n")));
    let base = src[..start].matches('\n').count() + 1;
    println!("zero fill at line {}, shim call at line {}, truncate at line {} of the emitted C", base + push, base + call, base + cut);
    assert!(push < call && call < cut, "order in wipe: push {push}, call {call}, truncate {cut}\n{}", lines.join("\n"));
    let wrapper = src
        .find("return cm_wipe(((*v1).p ? (*v1).p : &rt_foreign_empty_byte), (size_t)(*v1).n);")
        .expect("the raw wrapper passes the normalized data pointer and the length to cm_wipe");
    assert!(wrapper < start, "cr_wipe_raw is defined before wipe");
    let _ = std::fs::remove_dir_all(&dir);
}

fn run_probe_pkg(name: &str, main_src: &str, expected_stdout: &str) {
    let dir = fresh_dir(name);
    let peek_dst = dir.join("peek");
    std::fs::create_dir_all(&peek_dst).unwrap();
    let peek_src = repo().join("prototype/tests/crypto_wipe_375/peek");
    for f in ["caiman.toml", "peek.cm", "cm_peek.c"] {
        std::fs::copy(peek_src.join(f), peek_dst.join(f)).unwrap();
    }
    let app_dir = dir.join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::write(app_dir.join("caiman.toml"), "package = \"probe_app\"\nlayer = 3\ndepends = [\"crypto\", \"peek\"]\n").unwrap();
    let main_path = app_dir.join("main.cm");
    std::fs::write(&main_path, main_src).unwrap();
    let out = run(&["--run-c", main_path.to_str().expect("UTF-8 path")], &[("ASAN_OPTIONS", "detect_leaks=1"), ("CAIMAN_CFLAGS", SAN_FLAGS)], scaled(300));
    assert_eq!(out.status.code(), Some(0), "{name}\n{}", report(&out));
    assert_eq!(text(&out.stdout), expected_stdout, "{name}\n{}", report(&out));
    no_findings(&out);
    let _ = std::fs::remove_dir_all(&dir);
}

/// B-1429: moving a `Bytes` wipes the single underlying block (`wipe` reaches it), while `str_from_bytes` and `bytes_copy`
/// create separate copies that remain unwiped after `wipe` on the source buffer.
#[test]
fn b1429_str_and_move_vs_copy_probe() {
    let src = r#"
import std.crypto.crypto;
import peek.peek;

fn nonzero_in(b: borrow Bytes, cap: Int): Int {
    var n = 0;
    var i = 0;
    while i < cap {
        if peek(b, cap, i) != 0 { n = n + 1; }
        i = i + 1;
    }
    n
}

pub fn main() with Foreign[Crypto], Foreign[Peek] {
    var buf = bytes_from_str("topsecret-key-01");
    let sr = str_from_bytes(buf);
    var cp = bytes_with_cap(16);
    bytes_push_copy(cp, buf, 0, 16);
    wipe(buf);
    print("buf_nz=" + int_str(nonzero_in(buf, bytes_cap(buf))));
    print("copy_nz=" + int_str(nonzero_in(cp, bytes_cap(cp))));
    match sr {
        Ok(s) => {
            let kept = if s == "topsecret-key-01" { "true" } else { "false" };
            let sb = bytes_from_str(s);
            print("str_kept=" + kept + " str_nz=" + int_str(nonzero_in(sb, bytes_cap(sb))));
        }
        Err(_) => print("str_err"),
    }
    var m0 = bytes_from_str("moved-secret-key");
    var m1 = m0;
    wipe(m1);
    print("moved_nz=" + int_str(nonzero_in(m1, bytes_cap(m1))));
}
"#;
    run_probe_pkg("b1429", src, "buf_nz=0\ncopy_nz=16\nstr_kept=true str_nz=16\nmoved_nz=0\n");
}

/// B-1430: an early return via `?` or `Err` skips `wipe` and leaves the buffer unwiped unless `wipe` ran beforehand.
#[test]
fn b1430_early_return_leaves_buffer_unwiped_probe() {
    let src = r#"
import std.crypto.crypto;
import peek.peek;

fn nonzero_in(b: borrow Bytes, cap: Int): Int {
    var n = 0;
    var i = 0;
    while i < cap {
        if peek(b, cap, i) != 0 { n = n + 1; }
        i = i + 1;
    }
    n
}

fn fill_all(b: var Bytes, cap: Int) {
    var i = 0;
    while i < cap {
        bytes_push_be(b, 1, 170);
        i = i + 1;
    }
}

fn step(fail: Bool): Result[CryptoError, Int] {
    if fail { Err(CryptoError::InvalidLength) } else { Ok(1) }
}

fn use_with_q(b: var Bytes, fail: Bool): Result[CryptoError, Int] with Foreign[Crypto] {
    let _ = step(fail)?;
    wipe(b);
    Ok(0)
}

pub fn main() with Foreign[Crypto], Foreign[Peek] {
    var b = bytes_with_cap(32);
    fill_all(b, 32);
    let r_fail = use_with_q(b, true);
    print("after_err_nz=" + int_str(nonzero_in(b, bytes_cap(b))));
    let r_ok = use_with_q(b, false);
    print("after_ok_nz=" + int_str(nonzero_in(b, bytes_cap(b))));
    match r_fail { Err(e) => print("err=1"), Ok(v) => print("ok=" + int_str(v)) }
    match r_ok { Err(e) => print("err=1"), Ok(v) => print("ok=" + int_str(v)) }
}
"#;
    run_probe_pkg("b1430", src, "after_err_nz=32\nafter_ok_nz=0\nerr=1\nok=0\n");
}

