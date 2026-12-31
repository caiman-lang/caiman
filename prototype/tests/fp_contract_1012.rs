//! Lane 501 (B-1012): the C step of `--run-c` pins `-ffp-contract=off`, so a build with `-march=native` (or on aarch64) prints the
//! interpreter's last bits for `a * b + c` instead of a fused result.
//!
//! The program is the F1 reproducer of the goal: 1,000 steps of `s = s * 1.0000001 + 0.3333333333333333` in a function. The
//! interpreter rounds twice per step; a fused C build rounds once, and the printed value differs in the last digits.
//!
//! Which half runs (D3): on a host whose /proc/cpuinfo lists `fma` (x86-64), the native flag is `-march=native`; on aarch64 gcc fuses by
//! default (documented gcc behaviour, unverified here) so no extra flag is needed; on any other host there is no way to get a fused build, the
//! fused half is NOT run and every test says so on stdout (it never skips silently), then runs the default-flag half only.
//!
//! Tests: `fused_without_the_pin` (a control: gcc on the emitted C with `-ffp-contract=fast` fuses and prints a different line),
//! `run_c_native_prints_the_interpreters_line` (the pin), `caller_choice_wins` (a caller's `-ffp-contract=fast` is not overridden),
//! `default_flags_unchanged` (no `CAIMAN_CFLAGS`: the default cc line still prints the interpreter's line, and the default file is `-O2`).
//! Generated files go to `scratch/fp_contract_1012/<test>/` at the repository root (git-ignored), removed by each test.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 300;

const PROGRAM: &str = "fn axpy(a: Float, x: Float, y: Float): Float { a * x + y }\n\
pub fn main() {\n    var i = 0;\n    var s = 0.1;\n    while i < 1000 {\n        s = axpy(s, 1.0000001, 0.3333333333333333);\n        i = i + 1;\n    }\n    print(s);\n}\n";

/// The value the interpreter prints for the program, from the goal's measurement (F1). The tests compare against a live interpreter run;
/// this constant only guards against both sides drifting together.
const INTERP_LINE: &str = "333.4499938877445";

/// How a host gets a fused build.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fma {
    /// x86-64 with `fma` in /proc/cpuinfo: `-march=native` fuses.
    X86Native,
    /// aarch64: gcc fuses by default (unverified here).
    Aarch64Default,
    /// No FMA known: the fused half cannot run.
    None,
}

fn host_fma() -> Fma {
    if cfg!(target_arch = "aarch64") {
        return Fma::Aarch64Default;
    }
    let info = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let has = info.lines().any(|l| l.starts_with("flags") && l.split_whitespace().any(|w| w == "fma"));
    if cfg!(target_arch = "x86_64") && has {
        Fma::X86Native
    } else {
        Fma::None
    }
}

/// The caller flags that make the target fuse (without any `-ffp-contract` option).
fn native_flags(h: Fma) -> &'static str {
    match h {
        Fma::X86Native => "-O2 -march=native",
        _ => "-O2",
    }
}

fn write_stderr_raw(line: &str) {
    extern "C" {
        fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    }
    let bytes = line.as_bytes();
    unsafe {
        let _ = write(2, bytes.as_ptr(), bytes.len());
    }
}

fn record_status_ledger(line: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("fp_contract_1012");
    if fs::create_dir_all(&dir).is_ok() {
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(dir.join("half_status.log")) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

fn say(test: &str, h: Fma) {
    let msg = match h {
        Fma::X86Native => format!("{test}: host half = x86-64 with fma (the native flags are -march=native)"),
        Fma::Aarch64Default => format!("{test}: host half = aarch64 (gcc/cc fuses by default)"),
        Fma::None => format!("{test}: NOT RUN (fused half): this host lists no fma; ran the default-flag/argv half only"),
    };
    println!("{msg}");
    // B-1865: `cargo test` swallows `println!` without `--nocapture`, so also emit to fd 2 and the status ledger.
    let line = format!("[fp_contract_1012] {msg}\n");
    write_stderr_raw(&line);
    record_status_ledger(&line);
}

fn work_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("fp_contract_1012").join(test);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

fn write_program(dir: &Path) -> PathBuf {
    let p = dir.join("fma.cm");
    fs::write(&p, PROGRAM).expect("write program");
    p
}

/// The interpreter's stdout (one line) for `prog`.
fn interp_line(prog: &Path) -> String {
    let o = run(Command::new(BIN).arg(prog), "interpreter");
    assert!(o.status.success(), "interpreter failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// `caiman-proto --run-c prog` with `CAIMAN_CFLAGS` set to `flags` (or unset for `None`); the files of the run go to `dir`.
fn run_c_line(prog: &Path, dir: &Path, flags: Option<&str>) -> String {
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c").arg(prog).env("CAIMAN_SCRATCH", dir).current_dir(dir).env_remove("CAIMAN_CFLAGS").env_remove("CAIMAN_HARDEN");
    if let Some(f) = flags {
        cmd.env("CAIMAN_CFLAGS", f);
    }
    let o = run(&mut cmd, "--run-c");
    assert!(o.status.success(), "--run-c failed (flags {flags:?}): {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn count_fused(asm: &str) -> usize {
    asm.lines()
        .filter(|l| {
            let l = l.trim_start();
            ["vfmadd", "vfmsub", "vfnmadd", "vfnmsub", "fmadd", "fmsub", "fnmadd", "fnmsub"].iter().any(|p| l.starts_with(p))
        })
        .count()
}

#[test]
fn fused_without_the_pin() {
    // A control, not the pin: it passes on the base and on the head. It shows that this host fuses at all.
    let h = host_fma();
    say("fused_without_the_pin", h);
    let dir = work_dir("control");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    assert_eq!(want, INTERP_LINE, "the interpreter's line moved");
    if h == Fma::None {
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    let c = dir.join("fma.c");
    let o = run(Command::new(BIN).arg("--emit-c").arg(&prog), "--emit-c");
    assert!(o.status.success());
    fs::write(&c, &o.stdout).unwrap();
    let flags: Vec<&str> = native_flags(h).split_whitespace().chain(["-ffp-contract=fast"]).collect();
    let asm = run(Command::new("gcc").args(&flags).args(["-S", "-o", "-"]).arg(&c), "gcc -S");
    assert!(asm.status.success(), "gcc -S failed: {}", String::from_utf8_lossy(&asm.stderr));
    let fused = count_fused(&String::from_utf8_lossy(&asm.stdout));
    let bin = dir.join("fma_fast");
    let b = run(Command::new("gcc").args(&flags).arg("-o").arg(&bin).arg(&c).arg("-lm"), "gcc");
    assert!(b.status.success(), "gcc failed: {}", String::from_utf8_lossy(&b.stderr));
    let got = String::from_utf8_lossy(&run(&mut Command::new(&bin), "fused binary").stdout).trim().to_string();
    println!("control: {fused} fused instructions with `{}`; interpreter {want}, fused C {got}", flags.join(" "));
    if h == Fma::X86Native {
        assert!(fused > 0, "no fused instruction with {flags:?}: the control shows nothing");
    }
    assert_ne!(got, want, "a fused build must differ from the interpreter on this program");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_c_native_prints_the_interpreters_line() {
    let h = host_fma();
    say("run_c_native_prints_the_interpreters_line", h);
    let dir = work_dir("native");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    let flags = native_flags(h);
    let got = run_c_line(&prog, &dir, Some(flags));
    println!("CAIMAN_CFLAGS='{flags}' --run-c prints {got}; interpreter prints {want}");
    assert_eq!(got, want, "the cc step must pin -ffp-contract=off (B-1012)");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn caller_choice_wins() {
    // The caller's own -ffp-contract option is not overridden: with `fast` the build fuses and differs from the interpreter.
    let h = host_fma();
    say("caller_choice_wins", h);
    let dir = work_dir("caller");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    let flags = format!("{} -ffp-contract=fast", native_flags(h));
    let got = run_c_line(&prog, &dir, Some(&flags));
    println!("CAIMAN_CFLAGS='{flags}' --run-c prints {got}; interpreter prints {want}");
    if h == Fma::None {
        assert_eq!(got, want, "no FMA on this host: nothing to fuse");
    } else {
        assert_ne!(got, want, "the caller's -ffp-contract=fast must reach gcc after the pin (it must win)");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn default_flags_unchanged() {
    let h = host_fma();
    say("default_flags_unchanged", h);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    assert_eq!(fs::read_to_string(root.join("tools/default_cflags.txt")).unwrap().trim(), "-O2");
    let dir = work_dir("default");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    let got = run_c_line(&prog, &dir, None);
    println!("default cc line --run-c prints {got}; interpreter prints {want}");
    assert_eq!(got, want);
    let _ = fs::remove_dir_all(&dir);
}

fn find_real_cc() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    for entry in std::env::split_paths(&path_var) {
        let cand = entry.join("cc");
        if cand.is_file() {
            return cand;
        }
    }
    panic!("no `cc` binary found on PATH");
}

#[cfg(unix)]
fn install_cc_wrapper(dir: &Path, real_cc: &Path, log_file: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin_dir = dir.join("wrap_bin");
    fs::create_dir_all(&bin_dir).expect("create wrapper bin dir");
    let wrapper = bin_dir.join("cc");
    let script = format!(
        "#!/bin/sh\n\
         printf 'INVOCATION' >> \"{}\"\n\
         for a in \"$@\"; do printf '\\t%s' \"$a\" >> \"{}\"; done\n\
         printf '\\n' >> \"{}\"\n\
         exec \"{}\" \"$@\"\n",
        log_file.display(),
        log_file.display(),
        log_file.display(),
        real_cc.display(),
    );
    fs::write(&wrapper, script).expect("write cc wrapper");
    let mut perms = fs::metadata(&wrapper).expect("wrapper metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).expect("chmod +x cc wrapper");
    bin_dir
}

/// B-1864: verify via a `cc` wrapper in `PATH` that `--run-c` with `CAIMAN_CFLAGS` unset appends `-ffp-contract=off`
/// on every `cc` invocation (hardening probe and compile), even on x86-64 hosts without hardware FMA.
#[test]
fn default_run_c_cc_argv_pins_fp_contract_off() {
    let dir = work_dir("cc_argv_pin");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    let real_cc = find_real_cc();
    let log_file = dir.join("cc_argv.log");
    let wrap_bin = install_cc_wrapper(&dir, &real_cc, &log_file);
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![wrap_bin];
    paths.extend(std::env::split_paths(&orig_path));
    let wrapped_path = std::env::join_paths(paths).expect("join PATH");

    // 1. Default `--run-c` (CAIMAN_CFLAGS unset, hardening enabled).
    let o1 = run(
        Command::new(BIN)
            .arg("--run-c")
            .arg(&prog)
            .env("CAIMAN_SCRATCH", &dir)
            .env("PATH", &wrapped_path)
            .env_remove("CAIMAN_CFLAGS")
            .env_remove("CAIMAN_HARDEN")
            .current_dir(&dir),
        "--run-c wrapped default",
    );
    assert!(o1.status.success(), "--run-c wrapped failed: {}", String::from_utf8_lossy(&o1.stderr));
    assert_eq!(String::from_utf8_lossy(&o1.stdout).trim(), want);

    let log1 = fs::read_to_string(&log_file).expect("read cc_argv.log");
    let lines1: Vec<&str> = log1.lines().filter(|l| l.starts_with("INVOCATION\t")).collect();
    assert!(!lines1.is_empty(), "cc wrapper saw zero invocations: {log1}");
    for inv in &lines1 {
        let args: Vec<&str> = inv.split('\t').skip(1).collect();
        let o2_pos = args.iter().position(|a| *a == "-O2");
        let pin_pos = args.iter().position(|a| *a == "-ffp-contract=off");
        assert!(pin_pos.is_some(), "missing -ffp-contract=off in default `--run-c` cc argv: {args:?}");
        assert!(o2_pos.is_some() && o2_pos < pin_pos, "expected -O2 before -ffp-contract=off in cc argv: {args:?}");
    }

    // 2. Default `--run-c` with `CAIMAN_HARDEN=0`: single compile still carries `-ffp-contract=off`.
    let _ = fs::remove_file(&log_file);
    let o2 = run(
        Command::new(BIN)
            .arg("--run-c")
            .arg(&prog)
            .env("CAIMAN_SCRATCH", &dir)
            .env("PATH", &wrapped_path)
            .env_remove("CAIMAN_CFLAGS")
            .env("CAIMAN_HARDEN", "0")
            .current_dir(&dir),
        "--run-c wrapped no-harden",
    );
    assert!(o2.status.success(), "--run-c no-harden failed: {}", String::from_utf8_lossy(&o2.stderr));
    let log2 = fs::read_to_string(&log_file).expect("read cc_argv.log no-harden");
    let lines2: Vec<&str> = log2.lines().filter(|l| l.starts_with("INVOCATION\t")).collect();
    assert_eq!(lines2.len(), 1, "expected 1 compile with CAIMAN_HARDEN=0: {lines2:?}");
    let args2: Vec<&str> = lines2[0].split('\t').skip(1).collect();
    assert!(args2.contains(&"-ffp-contract=off"), "missing -ffp-contract=off with CAIMAN_HARDEN=0: {args2:?}");

    // 3. Caller override (`CAIMAN_CFLAGS="-O2 -ffp-contract=fast"`): `-ffp-contract=fast` wins and `-ffp-contract=off` is absent.
    let _ = fs::remove_file(&log_file);
    let o3 = run(
        Command::new(BIN)
            .arg("--run-c")
            .arg(&prog)
            .env("CAIMAN_SCRATCH", &dir)
            .env("PATH", &wrapped_path)
            .env("CAIMAN_CFLAGS", "-O2 -ffp-contract=fast")
            .current_dir(&dir),
        "--run-c wrapped caller fast",
    );
    assert!(o3.status.success(), "--run-c caller fast failed: {}", String::from_utf8_lossy(&o3.stderr));
    let log3 = fs::read_to_string(&log_file).expect("read cc_argv.log caller fast");
    let lines3: Vec<&str> = log3.lines().filter(|l| l.starts_with("INVOCATION\t")).collect();
    assert_eq!(lines3.len(), 1, "expected 1 compile with CAIMAN_CFLAGS set: {lines3:?}");
    let args3: Vec<&str> = lines3[0].split('\t').skip(1).collect();
    assert!(args3.contains(&"-ffp-contract=fast"), "missing caller -ffp-contract=fast: {args3:?}");
    assert!(!args3.contains(&"-ffp-contract=off"), "unexpected -ffp-contract=off overriding caller choice: {args3:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// B-1864: on x86-64 hosts (even without native FMA hardware), verify `-mfma` emits fused instructions without the pin
/// and `-ffp-contract=off` suppresses them at assembly level (without executing `-mfma` machine code on non-FMA CPUs).
#[test]
#[cfg_attr(not(target_arch = "x86_64"), ignore = "x86_64 -mfma assembly check")]
fn x86_64_mfma_asm_pin_without_hardware_fma() {
    let dir = work_dir("x86_mfma_asm");
    let prog = write_program(&dir);
    let c = dir.join("fma.c");
    let o = run(Command::new(BIN).arg("--emit-c").arg(&prog), "--emit-c");
    assert!(o.status.success());
    fs::write(&c, &o.stdout).unwrap();

    let asm_fast = run(Command::new("cc").args(["-O2", "-mfma", "-ffp-contract=fast", "-S", "-o", "-"]).arg(&c), "cc -mfma fast -S");
    assert!(asm_fast.status.success(), "cc -mfma -S failed: {}", String::from_utf8_lossy(&asm_fast.stderr));
    let fused_fast = count_fused(&String::from_utf8_lossy(&asm_fast.stdout));
    assert!(fused_fast > 0, "expected fused vfmadd* instructions with -mfma -ffp-contract=fast");

    let asm_pinned = run(Command::new("cc").args(["-O2", "-mfma", "-ffp-contract=off", "-S", "-o", "-"]).arg(&c), "cc -mfma off -S");
    assert!(asm_pinned.status.success(), "cc -mfma -ffp-contract=off -S failed: {}", String::from_utf8_lossy(&asm_pinned.stderr));
    let fused_pinned = count_fused(&String::from_utf8_lossy(&asm_pinned.stdout));
    assert_eq!(fused_pinned, 0, "expected -ffp-contract=off to suppress fused FMA instructions under -mfma");
    let _ = fs::remove_dir_all(&dir);
}

/// B-1865: explicit split test name for the aarch64 native FMA half (visible without `--nocapture` in gate logs).
#[test]
#[cfg_attr(not(target_arch = "aarch64"), ignore = "aarch64 native FMA half")]
fn aarch64_native_fused_half_pins_fp_contract_off() {
    let h = host_fma();
    assert_eq!(h, Fma::Aarch64Default);
    say("aarch64_native_fused_half_pins_fp_contract_off", h);
    let dir = work_dir("aarch64_half");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    assert_eq!(want, INTERP_LINE);
    let got_pinned = run_c_line(&prog, &dir, Some("-O2"));
    assert_eq!(got_pinned, want, "aarch64 --run-c with -O2 must pin -ffp-contract=off");
    let got_fast = run_c_line(&prog, &dir, Some("-O2 -ffp-contract=fast"));
    assert_ne!(got_fast, want, "aarch64 caller -ffp-contract=fast must fuse");
    let _ = fs::remove_dir_all(&dir);
}

/// B-1865: explicit split test name for the x86-64 native FMA half (visible without `--nocapture` in gate logs).
#[test]
#[cfg_attr(not(target_arch = "x86_64"), ignore = "x86_64 native FMA half")]
fn x86_64_native_fused_half_pins_fp_contract_off() {
    let h = host_fma();
    say("x86_64_native_fused_half_pins_fp_contract_off", h);
    if h != Fma::X86Native {
        return;
    }
    let dir = work_dir("x86_64_half");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    assert_eq!(want, INTERP_LINE);
    let got_pinned = run_c_line(&prog, &dir, Some("-O2 -march=native"));
    assert_eq!(got_pinned, want, "x86_64 native --run-c must pin -ffp-contract=off");
    let got_fast = run_c_line(&prog, &dir, Some("-O2 -march=native -ffp-contract=fast"));
    assert_ne!(got_fast, want, "x86_64 native caller -ffp-contract=fast must fuse");
    let _ = fs::remove_dir_all(&dir);
}

/// B-1829: quoted flags in `CAIMAN_CFLAGS` are split using POSIX shell word splitting and unterminated quotes exit 2.
#[test]
fn b1829_caiman_cflags_quoted_flags_and_malformed_error() {
    let dir = work_dir("quoted_cflags");
    let prog = write_program(&dir);
    let want = interp_line(&prog);
    assert_eq!(want, INTERP_LINE);

    // 1. Quoted `-march=native` works and pins `-ffp-contract=off`.
    let got_native = run_c_line(&prog, &dir, Some("-O2 \"-march=native\""));
    assert_eq!(got_native, want, "CAIMAN_CFLAGS='-O2 \"-march=native\"' must succeed and pin -ffp-contract=off");

    // 2. Quoted `-ffp-contract=fast` is unquoted, reaches cc, and suppresses `-ffp-contract=off`.
    #[cfg(unix)]
    {
        let real_cc = find_real_cc();
        let log_file = dir.join("cc_quoted.log");
        let wrap_bin = install_cc_wrapper(&dir, &real_cc, &log_file);
        let orig_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![wrap_bin];
        paths.extend(std::env::split_paths(&orig_path));
        let wrapped_path = std::env::join_paths(paths).expect("join PATH");

        let o_fast = run(
            Command::new(BIN)
                .arg("--run-c")
                .arg(&prog)
                .env("CAIMAN_SCRATCH", &dir)
                .env("PATH", &wrapped_path)
                .env("CAIMAN_CFLAGS", "-O2 \"-ffp-contract=fast\"")
                .env_remove("CAIMAN_HARDEN")
                .current_dir(&dir),
            "--run-c quoted -ffp-contract=fast",
        );
        assert!(o_fast.status.success(), "--run-c quoted fast failed: {}", String::from_utf8_lossy(&o_fast.stderr));
        if host_fma() != Fma::None {
            assert_ne!(
                String::from_utf8_lossy(&o_fast.stdout).trim(),
                want,
                "quoted -ffp-contract=fast must fuse on FMA hosts"
            );
        }
        let log_fast = fs::read_to_string(&log_file).expect("read cc_quoted.log");
        let lines_fast: Vec<&str> = log_fast.lines().filter(|l| l.starts_with("INVOCATION\t")).collect();
        assert_eq!(lines_fast.len(), 1, "expected 1 compile: {lines_fast:?}");
        let args_fast: Vec<&str> = lines_fast[0].split('\t').skip(1).collect();
        assert!(args_fast.contains(&"-ffp-contract=fast"), "expected unquoted -ffp-contract=fast: {args_fast:?}");
        assert!(!args_fast.contains(&"-ffp-contract=off"), "unexpected -ffp-contract=off: {args_fast:?}");
    }

    // 3. Unterminated quote exits 2 with a clear diagnostic.
    let o_bad = run(
        Command::new(BIN)
            .arg("--run-c")
            .arg(&prog)
            .env("CAIMAN_SCRATCH", &dir)
            .env("CAIMAN_CFLAGS", "-O2 \"-march=native")
            .env_remove("CAIMAN_HARDEN")
            .current_dir(&dir),
        "--run-c unterminated quote",
    );
    assert_eq!(o_bad.status.code(), Some(2), "unterminated quote must exit 2; stderr={}", String::from_utf8_lossy(&o_bad.stderr));
    let err_bad = String::from_utf8_lossy(&o_bad.stderr);
    assert!(err_bad.contains("error:") && err_bad.contains("CAIMAN_CFLAGS"), "unexpected stderr: {err_bad}");
    let _ = fs::remove_dir_all(&dir);
}
