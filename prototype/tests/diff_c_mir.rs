//! Lane 352 (B-350 stage 1, DECISIONS 117.352): the MIR emitter (`--emit-c --from-mir`, prototype/src/cgen_mir.rs) against the AST emitter.
//!
//! For each program of `tests/programs/` and `examples/` that the AST emitter turns into C: the program is emitted from the verified MIR at
//! CAIMAN_MIR_OPT 0 and 1. A program the MIR emitter refuses (exit 2, one `mir-emit: unsupported: <form> (<fn>, line N)` per refused
//! form, or the MIR lowering's own `error: mir: unsupported`) is counted by reason and every reason must be named in
//! `tests/mir_c_scope.txt`. A program it emits is compiled with `gcc -O0 -fsanitize=undefined,address -Wall -Werror` together with the AST
//! emitter's C, both run with `CAIMAN_TRACE=on` and `ASAN_OPTIONS=detect_leaks=1`, and must print the same stdout and stderr and exit with
//! the same status (the trace carries every scheduler step, so the state-machine forms are compared step by step), and report the same
//! `allocs`, `frees` and `live` block counts under `CAIMAN_STATS=1` (the sanitizers do not see a block the runtime's own lists still hold: a
//! buffer the MIR emitter forgets to free shows only in the live count). Each MIR level is judged on its own: a level that refuses is named,
//! a level that emits is compared. Then the three
//! generated scaling programs (`gen.py --lines N --c-subset`, N = 1,000, 10,000, 100,000) must be emitted (no refusal) and print the
//! same bytes under `--run-c --from-mir` and `--run-c`.
//!
//! Generated files go to `scratch/diff_c_mir/` at the repository root (git-ignored).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const EMIT_LIMIT_SECS: u64 = 120;
const GCC_LIMIT_SECS: u64 = 300;
const PROGRAM_LIMIT_SECS: u64 = 300;

/// Programs emitted by both emitters and compared, at the last raise of this floor (it must not drop).
/// Lane 498 (B-1700) raises it by the 17 programs now compared (the 8 corpus programs with a `var` scalar or plain-record parameter and c498_01 to c498_09): 367 (350 + 17). CAIMAN_DIFF_C_ONLY=var_param_struct (4), modes_4 (2), modes_9 (2) and c498 (9) compared and equal; the whole diff_c_mir prints the true count in the train gate (DECISIONS 117.7).
/// Lane 497 (B-1699): a destructure takes its owning fields, and 50 programs of tests/programs are emitted and compared that were not
/// on its base (39 already in the corpus, among them b684_ok01 to ok05 and ok07, seven b806, six e0119_441, l295_t4, leak444_01, 02, 06
/// and 07, the two modes_7_ok, pm3b_g5, eight c444, three cancel442_b955 and mv38_9; and the eleven c497 programs), each subset run with
/// CAIMAN_DIFF_C_ONLY and equal (0 diverging): 400 (350 + 50). The whole diff_c_mir prints the true count in the train gate (DECISIONS 117.7).
/// Train T50 (measured on the merged train, lanes 498, 512 and 494 on T49): the whole diff_c_mir compares 530 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,251 programs, 1,188 lowered); the arithmetic floor was 417 (T49's 400 + lane 498's 17), so the floor is raised to the measured count.
/// Train T51 (measured on the merged train, main merged into the train, `cargo test --release --test diff_c_mir`, 6 passed, 738 s): the whole diff_c_mir compares 533 programs, all equal, 0 diverging (47 refused at one MIR level only), against 530 on train T50: the floor is raised to the measured value.
/// Train T52 (measured on the merged train, main merged into the train, `cargo test --release --test diff_c_mir mir_emitter_matches_the_ast_emitter`, 596.8 s): the whole diff_c_mir compares 549 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,328 programs, 1,263 lowered), against 533 on train T51 (+16 from lanes 537 and 528).
/// Train T53 (measured on the merged train, main merged in, lane 548 merged, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 866 s): the whole diff_c_mir compares 551 programs, all equal, 0 diverging (47 refused at one MIR level only), against 549 before lane 548 (main's count): the two programs of lane 510, c510_16 and c510_17, are now equal (lane 548); the floor is raised to the measured value.
/// Train T54 (measured on the merged train, main merged into the train, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 1,020 s): the whole diff_c_mir compares 573 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,358 programs, 1,291 lowered); lane 508 adds 24 of its 30 programs to T52's 549 (549 + 24 = 573); lane 527's programs are outside tests/programs and are not walked.
/// Train T53 (measured on the merged train, main merged in a second time after train T54, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 1,049 s): the whole diff_c_mir compares 575 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,371 programs lowered), against 573 on main after T54: the 2 more are the programs T53 added on 549 (551 at its first whole run, lane 548's gain over main's 549). The floor is raised to the measured value.
/// Train T58 (measured on the merged train, `cargo test --release --test diff_c_mir -- --nocapture`): the whole diff_c_mir compares 612 programs, all equal, 0 diverging (47 refused at one MIR level only; 575 on main before the train: lanes 522, 540, 492 and 552 add programs). The oracle test `programs_without_ast_c_agree_with_the_interpreter_or_are_refused_by_name` changed with lane 550 (B-1853): d3b and d3c are now E1401 and left the oracle, d3a, d3d, d3e and d3f are emitted and equal the interpreter.
/// Train T56 (measured on the merged train, main (T55) and train T57 merged into the train, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 443 s): the whole diff_c_mir compares 604 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,503 programs lowered, 993 refused by the MIR emitter), against 575 on main after T55: +29 from the 157 programs of lanes 495, 515, 516, 509 and 511 (the rest are refused by the MIR emitter or by the lowering). The floor is raised to the measured value.
/// Train T58 main merge (measured on the merged train, main aeefa3a6 merged into it, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 987 s): the whole diff_c_mir compares 641 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,076 refused by the MIR emitter; 604 on main, 612 on the train before the merge: 604 + the 37 programs lanes 522, 540, 492 and 552 add).
/// Train T61 main merge (measured on the merged train, main fc447940 merged into it, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 694 s): the whole diff_c_mir compares 642 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,757 programs, 1,114 refused by the MIR emitter), against 641 on main (T59 adds none that the MIR emitter compares): the pre-merge review found c543_24 the one program of lane 543's 26 that the MIR emitter newly emits (B-2023: the other whole-binder copies lower to `builtin:own`, which the MIR emitter refuses). No c543_ or leak543_ program diverges.
/// Train T60b (measured on the merged train, lanes 532, 559 and 558 on main 6691a4de, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 582 s): the whole diff_c_mir compares 641 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,419 of the 5,221 files are rejected by the front end in mir_diff); the floor stays 641 (measured).
/// Train T64 (measured on the merged train, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 888 s): the whole diff_c_mir compares 644 programs, all equal, 0 diverging (47 refused at one MIR level only; 1,089 refused by the MIR emitter), against 641 before: lane 565 adds the 3 `c565_` programs.
/// Stacked train T66 (measured on the merged train of T60b, T62, T63, lanes 577, 358 and 581, train T64 and lane 566 on main 68ae64fa, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 529 s): the whole diff_c_mir compares 645 programs, all equal, 0 diverging (47 refused at one MIR level only), against 642 on main: T64's 3 c565_ programs (642 + 3 = 645); T60b, T62 and T63 add none that the MIR emitter compares (their programs are refused by it or outside its corpus), and the six recipe programs of lane 581 and the compile-fail program of lane 566 are not compared. The floor is raised to the measured value.
/// Train T65 re-assembly (measured on the merged train of lane 576 with lanes 578, 585 and 584 on main 31bd751d, `cargo test --release --test diff_c_mir -- --nocapture`, 5 passed and 1 failed, 1,244 s): the whole diff_c_mir compares 647 programs, all equal (47 refused at one MIR level only), against 645 on main: +2 over main. One program fails, tmp576_f1_04_cell_set_through_borrow_params (`--from-mir` at MIR-O0: `mir verify: fn g: bb0: root _0 (s) is assigned while the view _2 (temporary) of it is live (R-VAR-4)`); main's binary refuses it the same way and main before T66 (ffecb056) does not, so it is not counted among the 647. Ruling 118.51 moves it to `.cm.in` (outside the walk), so 647 stays the count without it. The floor is raised to the measured value.
/// Train T67 (measured on the merged train of lanes 564, 579, 582 and 583 on main 45fbd00b, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 1,215 s): the whole diff_c_mir compares 647 programs, all equal, 0 diverging (47 refused at one MIR level only), the same as the base: the members' 82 programs add none. COMPARED_MIN stays 647.
/// Train T68 (measured on the merged train of lanes 586, 590 and 591 on main cd6b86e9a, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 692 s): the whole diff_c_mir compares 647 programs, all equal, 0 diverging (47 refused at one MIR level only), the same as the base: the members' 31 programs in prototype/tests/programs (lane 591's c591_*) add none. COMPARED_MIN stays 647.
/// Train T69 (measured on the merged train of lanes 592 (with 587), 588 and 589 on main 52bbe4216, `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed, 775 s): the whole diff_c_mir compares 647 programs, all equal, 0 diverging (47 refused at one MIR level only), the same as the base: the members' 57 programs in prototype/tests/programs (tmp587_*, tmp592_*, c588_*, c589_*) add none. COMPARED_MIN stays 647.
/// B-1740 (measured with `cargo test --release --test diff_c_mir -- --nocapture`, 6 passed): `cgen_mir` adds `try_recv` and `len`; the whole diff_c_mir compares 743 programs, all equal, 0 diverging (0 refused at one MIR level only, 0 `builtin:try_recv`, 0 `builtin:len`). The floor is raised to the measured value.
/// B-2154 (measured with `cargo test --release --test diff_c_mir -- --nocapture`, 7 passed): `cgen_mir` adds group ownership shapes (`ownership:*`, `stmt:Drop:class`, `stmt:SetPath:owning`, `rvalue:Use:copy-of-owned`); the whole diff_c_mir compares 755 programs, all equal, 0 diverging (0 refused at one MIR level only). The floor is raised to the measured value.
/// B-2155 (measured with `cargo test --release --test diff_c_mir -- --nocapture`, 7 passed): `cgen_mir` settles all reachable `ty: None` locals and removes `local:unknown` from `mir_c_scope.txt`; the whole diff_c_mir compares 762 programs, all equal, 0 diverging (0 refused at one MIR level only, 0 `local:unknown`). The floor is raised to the measured value.
/// B-2153 (measured with `CAIMAN_DIFF_C_MIR_JOBS=8 cargo test --manifest-path prototype/Cargo.toml --release --test diff_c_mir mir_emitter_matches_the_ast_emitter -- --nocapture`): `cgen_mir` adds `Vec`, `Bytes`, counted recursive nodes, and `Cell` of counted/owning types, removing `local:type:*` from `mir_c_scope.txt`; the whole diff_c_mir compares 1586 programs, all equal, 0 diverging (0 refused at one MIR level only). The floor is raised to the measured value.
/// B-2152 (measured with `CAIMAN_DIFF_C_MIR_JOBS=8 cargo test --manifest-path prototype/Cargo.toml --release --test diff_c_mir mir_emitter_matches_the_ast_emitter -- --nocapture`): `cgen_mir` adds file/directory/path builtins (`file_open`, `file_open_append`, `file_sync`, `file_read_at`, `file_size`, `file_truncate`, `file_mtime`, `file_rename`, `file_replace`, `dir_create`, `dir_sync`, `dir_list`, `dir_lock`, `path_from_bytes`) and remaining shipping builtins (`int_str`, `str_from_bytes`, `bytes_new_in`, `vec_new`, `vec_fill`, `vec_len`, `vec_lit`, `vec_index`, `parse_int`, `parse_float`, `bytes_parse_float`, `float`, `to_int`, `floor`, `ceil`, `round`, `sqrt`, `abs`, `arg`, `exit`, `now`, `wall_clock_ms`, `monotonic_ms`, `eprint`, `log`, `raw_line`), narrowing `builtin:*` in `mir_c_scope.txt` to non-shipping internal intrinsics and the B-2288 wide accessors; the whole diff_c_mir compares 2426 programs, all equal, 0 diverging (0 refused at one MIR level only, 5 refused). The floor is raised to the measured value.
/// B-2288 (measured with `CAIMAN_DIFF_C_MIR_JOBS=8 cargo test --manifest-path prototype/Cargo.toml --release --test diff_c_mir mir_emitter_matches_the_ast_emitter -- --nocapture`): `cgen_mir` adds `bytes_get_i8`, `bytes_get_u16`, `bytes_get_u32`, `bytes_get_u64` and removes them from `mir_c_scope.txt`; the whole diff_c_mir compares 2428 programs (2453 total, 22 not comparable, 3 refused), all equal, 0 diverging (0 refused at one MIR level only). The floor is raised to the measured value.
const COMPARED_MIN: usize = 2428;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn programs_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .expect("program directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |x| x == "cm"))
        .collect();
    v.sort();
    v
}

/// The lines of the scope file: the form (a trailing `*` matches a prefix).
fn scope() -> Vec<String> {
    fs::read_to_string(manifest_dir().join("tests/mir_c_scope.txt"))
        .expect("the scope file")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').next().unwrap_or("").to_string())
        .collect()
}

fn named(scope: &[String], form: &str) -> Option<usize> {
    scope.iter().position(|s| s == form || s.strip_suffix('*').is_some_and(|p| form.starts_with(p)))
}

enum Outcome {
    /// The AST emitter has no C for it (or the front end rejects): not compared.
    NotComparable,
    /// A pinned program (`KNOWN_MIR_VERIFY`) whose MIR fails verification at a level (exit 3, `mir verify:`): the defect is known and
    /// named, the program is not compared. Such a program that emits at both levels leaves the pin, and fails the test by name.
    KnownVerify,
    /// The MIR emitter refused at every level, with the form of each refusal.
    Refused(Vec<String>),
    /// Emitted by both and compared and equal at every level that emitted; the forms a level refused (empty when both levels emitted).
    Same(Vec<String>, bool),
    Failed(String),
}

/// Stream A2 block 1 (lane 884, merged with A3 in PR 19): the programs the MIR lowering turns into MIR that the verifier rejects
/// (exit 3, `mir verify:`), pinned here as `tests/mir_diff.rs` pins them (ruling 118.45). The c886_05..09 and c913_08/19/20 B-1701
/// pins were removed when B-1701 was fixed, and the six c884_* B-1848 pins were removed when B-2165 was fixed.
const KNOWN_VERIFY: [&str; 0] = [];

const SAN_FLAGS: [&str; 5] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror", "-lm"];

#[cfg(target_os = "macos")]
fn cc_cmd() -> Command {
    let shim = manifest_dir().join("../tools/macos/bin/cc");
    let clang_from_env = std::env::var_os("CAIMAN_MACOS_CLANG").map(PathBuf::from);
    let brew_arm = Path::new("/opt/homebrew/opt/llvm/bin/clang");
    let brew_intel = Path::new("/usr/local/opt/llvm/bin/clang");
    if shim.is_file() && (clang_from_env.as_deref().is_some_and(|p| p.is_file()) || brew_arm.is_file()) {
        return Command::new(shim);
    }
    let inc = manifest_dir().join("../tools/macos/include");
    for cand in clang_from_env.into_iter().chain([brew_arm.to_path_buf(), brew_intel.to_path_buf()]) {
        if cand.is_file() {
            let mut cmd = Command::new(cand);
            if inc.is_dir() {
                cmd.arg("-I").arg(&inc);
            }
            return cmd;
        }
    }
    Command::new("gcc")
}

#[cfg(not(target_os = "macos"))]
fn cc_cmd() -> Command {
    Command::new("gcc")
}

/// Compiles `c` and runs it; returns (stdout, stderr, exit code) or the failure.
fn build_and_run(name: &str, c: &Path, scratch: &Path, tag: &str) -> Result<(Vec<u8>, Vec<u8>, Option<i32>, Vec<Option<u64>>), String> {
    let bin = scratch.join(format!("{}_{}", name, tag));
    let mut gcc = cc_cmd();
    gcc.arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&bin).arg(c).arg("-lm");
    let cc = common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc {tag}"))?;
    if !cc.status.success() {
        return Err(format!("{}: gcc failed on the {} C: {}", name, tag, String::from_utf8_lossy(&cc.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
    }
    let mut prog = Command::new(&bin);
    prog.env("CAIMAN_TRACE", "on").current_dir(scratch).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STACK_MB", "1024");
    let run = common::output_within(&mut prog, common::scaled(PROGRAM_LIMIT_SECS), &format!("{name}: the {tag} C program"))?;
    let run_err = String::from_utf8_lossy(&run.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&run_err) {
        return Err(format!("{name} ({tag}): {msg}"));
    }
    // The block counts of a second run: `allocs`, `frees` and `live` of the line the runtime prints at exit (frame sizes differ between the
    // emitters, so the byte counts are not compared).
    let mut stats = Command::new(&bin);
    stats.env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").current_dir(scratch).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STACK_MB", "1024");
    let s = common::output_within(&mut stats, common::scaled(PROGRAM_LIMIT_SECS), &format!("{name}: the {tag} C program (stats)"))?;
    let text = String::from_utf8_lossy(&s.stderr).to_string();
    let counts: Vec<Option<u64>> = ["allocs=", "frees=", "live="]
        .iter()
        .map(|k| text.split_whitespace().find_map(|t| t.strip_prefix(k)).and_then(|v| v.parse().ok()))
        .collect();
    let _ = fs::remove_file(&bin);
    Ok((run.stdout, run.stderr, run.status.code(), counts))
}

fn emit(src: &Path, flags: &[&str], opt: Option<&str>, out: &Path, what: &str) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_TRACE", "on").arg("--emit-c").args(flags).arg(src).arg("-o").arg(out);
    if let Some(o) = opt {
        cmd.env("CAIMAN_MIR_OPT", o);
    }
    common::output_within(&mut cmd, common::scaled(EMIT_LIMIT_SECS), what)
}

/// The forms a refusal names: `mir-emit: unsupported: <form> (<fn>, line N)` lines, or one `lower:<message>` for the lowering's own refusal.
fn refused_forms(stderr: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for l in stderr.lines() {
        if let Some(rest) = l.strip_prefix("mir-emit: unsupported: ") {
            v.push(rest.split(" (").next().unwrap_or(rest).to_string());
        } else if l.starts_with("error: mir: unsupported") {
            v.push("lower:unsupported".to_string());
        }
    }
    v.sort();
    v.dedup();
    v
}

fn check(src: &Path, scratch: &Path) -> Outcome {
    let name = src.file_stem().expect("file name").to_string_lossy().to_string();
    let a_c = scratch.join(format!("{}_a.c", name));
    let ast = match emit(src, &[], None, &a_c, &format!("{name}: --emit-c")) {
        Ok(o) => o,
        Err(m) => return Outcome::Failed(m),
    };
    if !ast.status.success() {
        return Outcome::NotComparable;
    }
    let mut mir_c: Vec<(&str, PathBuf)> = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    for opt in ["0", "1"] {
        let c = scratch.join(format!("{}_m{}.c", name, opt));
        let o = match emit(src, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
            Ok(o) => o,
            Err(m) => return Outcome::Failed(m),
        };
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        match o.status.code() {
            Some(0) => mir_c.push((opt, c)),
            Some(2) => {
                let forms = refused_forms(&stderr);
                if forms.is_empty() {
                    return Outcome::Failed(format!("{}: --from-mir exit 2 with no named form: {}", name, stderr.trim()));
                }
                refused.extend(forms);
            }
            Some(3) if stderr.trim_start().starts_with("mir verify:") && KNOWN_VERIFY.contains(&name.as_str()) => {
                return Outcome::KnownVerify;
            }
            // A cgen error the AST emitter did not make, or a verifier rejection at MIR-O1: a bug.
            _ => return Outcome::Failed(format!("{}: --from-mir (MIR-O{}) failed: {}", name, opt, stderr.trim())),
        }
    }
    refused.sort();
    refused.dedup();
    if mir_c.is_empty() {
        return Outcome::Refused(refused);
    }
    let ast_dir = scratch.join(format!("{name}_ast_work"));
    let _ = fs::remove_dir_all(&ast_dir);
    fs::create_dir_all(&ast_dir).expect("create ast work dir");
    let ast_run = build_and_run(&name, &a_c, &ast_dir, "ast");
    let _ = fs::remove_dir_all(&ast_dir);
    let ast_run = match ast_run {
        Ok(r) => r,
        Err(m) => return Outcome::Failed(m),
    };
    let mut fewer_live = false;
    let same_text = mir_c.len() == 2 && fs::read(&mir_c[0].1).ok() == fs::read(&mir_c[1].1).ok();
    for (i, (opt, c)) in mir_c.iter().enumerate() {
        if i == 1 && same_text {
            break;
        }
        let mir_dir = scratch.join(format!("{name}_mir{opt}_work"));
        let _ = fs::remove_dir_all(&mir_dir);
        fs::create_dir_all(&mir_dir).expect("create mir work dir");
        let r = build_and_run(&name, c, &mir_dir, &format!("mir{}", opt));
        let _ = fs::remove_dir_all(&mir_dir);
        let r = match r {
            Ok(r) => r,
            Err(m) => return Outcome::Failed(m),
        };
        let stderr = String::from_utf8_lossy(&r.1).to_string();
        if r.0 != ast_run.0 {
            return Outcome::Failed(format!("{}: stdout differs (MIR-O{})", name, opt));
        }
        if r.2 != ast_run.2 {
            return Outcome::Failed(format!("{}: exit status {:?}, AST emitter {:?} (MIR-O{})", name, r.2, ast_run.2, opt));
        }
        if r.1 != ast_run.1 {
            return Outcome::Failed(format!("{}: stderr differs (MIR-O{}): {}", name, opt, stderr.lines().next().unwrap_or("")));
        }
        if stderr.contains("runtime error: ") || stderr.contains("AddressSanitizer") || stderr.contains("LeakSanitizer") {
            return Outcome::Failed(format!("{}: sanitizer report (MIR-O{}): {}", name, opt, stderr.lines().next().unwrap_or("")));
        }
        // The same blocks are allocated; the MIR emitter may leave fewer live (the AST emitter leaks a few shapes: a record printed from a call,
        // an `Option` printed) but never more.
        if r.3[0] != ast_run.3[0] || r.3[2] > ast_run.3[2] {
            return Outcome::Failed(format!("{}: block counts differ (MIR-O{}): allocs/frees/live {:?} against the AST emitter's {:?}", name, opt, r.3, ast_run.3));
        }
        if r.3[2] < ast_run.3[2] {
            fewer_live = true;
        }
    }
    for f in std::iter::once(&a_c).chain(mir_c.iter().map(|(_, c)| c)) {
        let _ = fs::remove_file(f);
    }
    Outcome::Same(refused, fewer_live)
}

fn workers() -> usize {
    std::env::var("CAIMAN_DIFF_C_MIR_JOBS").ok().and_then(|v| v.parse().ok()).unwrap_or(3).max(1)
}

#[test]
fn mir_emitter_matches_the_ast_emitter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "run");
    let mut programs = programs_in(&manifest_dir().join("tests/programs"));
    programs.extend(programs_in(&manifest_dir().join("examples")));
    // `CAIMAN_DIFF_C_ONLY=text` runs only the programs whose name contains the text (a fast subset; the floor is not checked).
    let only = std::env::var("CAIMAN_DIFF_C_ONLY").ok().filter(|v| !v.trim().is_empty());
    if let Some(text) = &only {
        programs.retain(|p| p.file_stem().map_or(false, |n| n.to_string_lossy().contains(text.as_str())));
    }
    let total = programs.len();
    let queue = std::sync::Mutex::new(programs.into_iter());
    let results: std::sync::Mutex<Vec<(String, Outcome)>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers() {
            s.spawn(|| loop {
                let next = queue.lock().unwrap().next();
                let Some(p) = next else { break };
                let name = p.file_stem().unwrap().to_string_lossy().to_string();
                let r = check(&p, &scratch);
                results.lock().unwrap().push((name, r));
            });
        }
    });
    let results = results.into_inner().unwrap();
    let scope = scope();
    let (mut compared, mut not_comparable) = (Vec::new(), 0);
    let mut refused: BTreeMap<String, usize> = BTreeMap::new();
    let mut refused_programs = 0;
    let mut one_level = 0;
    let mut fewer_live: Vec<String> = Vec::new();
    let mut failed = Vec::new();
    let mut known_verify: Vec<String> = Vec::new();
    for (name, r) in &results {
        match r {
            Outcome::NotComparable => not_comparable += 1,
            Outcome::KnownVerify => known_verify.push(name.clone()),
            Outcome::Same(forms, fewer) => {
                compared.push(name.clone());
                if *fewer {
                    fewer_live.push(name.clone());
                }
                if !forms.is_empty() {
                    one_level += 1;
                    for f in forms {
                        *refused.entry(f.clone()).or_insert(0) += 1;
                    }
                }
            }
            Outcome::Refused(forms) => {
                refused_programs += 1;
                for f in forms {
                    *refused.entry(f.clone()).or_insert(0) += 1;
                }
            }
            Outcome::Failed(m) => failed.push(m.clone()),
        }
    }
    eprintln!("MIR emitter differential: {} programs", total);
    eprintln!("  the AST emitter has no C for (or the front end rejects): {}", not_comparable);
    let lower_refused = results.iter().filter(|(_, r)| matches!(r, Outcome::Refused(f) if f.iter().all(|x| x == "lower:unsupported"))).count();
    eprintln!("  lowered to MIR (the lowering itself refuses {} more: a Vec form): {}", lower_refused, total - not_comparable - lower_refused);
    eprintln!("  emitted by both emitters, compared and equal (stdout, stderr, exit, allocs, frees, live; each MIR level that emits): {}", compared.len());
    eprintln!("    of them refused at one MIR level only (the other was compared): {}", one_level);
    eprintln!("    of them with fewer live blocks at exit than the AST emitter's C (it leaks that shape): {} {:?}", fewer_live.len(), fewer_live);
    eprintln!("  refused by the MIR emitter: {} programs (and the one-level refusals above), by reason (the lines of mir_c_scope.txt):", refused_programs);
    let mut unnamed = Vec::new();
    let mut hit = vec![0usize; scope.len()];
    for (form, n) in &refused {
        match named(&scope, form) {
            Some(i) => {
                hit[i] += n;
                eprintln!("    {:>4}  {}  <- {}", n, form, scope[i]);
            }
            None => {
                eprintln!("    {:>4}  {}  <- NOT NAMED", n, form);
                unnamed.push(form.clone());
            }
        }
    }
    let unused: Vec<&String> = scope.iter().zip(hit.iter()).filter(|(_, h)| **h == 0).map(|(s, _)| s).collect();
    eprintln!("  scope lines that no program of the corpus meets: {}", unused.len());
    for u in &unused {
        eprintln!("    {}", u);
    }
    // A pinned program must be seen as a known verifier refusal; one that emits (or is refused by name) at every level has left the pin.
    for pin in KNOWN_VERIFY.iter().filter(|_| only.is_none()) {
        if !known_verify.iter().any(|k| k == pin) {
            failed.push(format!("{pin}: pinned in KNOWN_VERIFY but not a known verifier refusal (it left the set: delete the pin)"));
        }
    }
    eprintln!("  known verifier refusals (pinned, not compared): {} {:?}", known_verify.len(), known_verify);
    eprintln!("  diverging or failing: {}", failed.len());
    for f in &failed {
        eprintln!("    {}", f);
    }
    assert!(failed.is_empty(), "the MIR emitter diverges or fails on {} program(s):\n{}", failed.len(), failed.join("\n"));
    assert!(unnamed.is_empty(), "refusals not named in mir_c_scope.txt: {:?}", unnamed);
    if only.is_none() {
        assert!(compared.len() >= COMPARED_MIN, "compared count dropped to {} (minimum {})", compared.len(), COMPARED_MIN);
    }
}

/// The forms table (`--mir-emit-forms`, built by exhaustive matches over every variant of Rvalue, StmtKind, Check and Terminator): a refused
/// form is named in the scope file, an emitted form is not.
#[test]
fn every_mir_form_is_emitted_or_named_in_the_scope_file() {
    let out = Command::new(BIN).arg("--mir-emit-forms").output().expect("run --mir-emit-forms");
    assert!(out.status.success());
    let scope = scope();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (mut emitted, mut refused) = (0, 0);
    for l in text.lines() {
        let (form, status) = l.split_once('\t').expect("form<TAB>status");
        match status {
            "emitted" => {
                emitted += 1;
                assert!(named(&scope, form).is_none(), "{} is emitted and still named in mir_c_scope.txt", form);
            }
            _ => {
                refused += 1;
                assert!(named(&scope, form).is_some(), "{} is refused and not named in mir_c_scope.txt", form);
            }
        }
    }
    eprintln!("MIR forms: {} emitted, {} refused (each named in mir_c_scope.txt)", emitted, refused);
    assert!(emitted + refused >= 36);
}

/// Lane 498 (B-1700, DECISIONS 117.498): the programs whose `var` parameters are scalars or plain records are emitted at both MIR levels
/// (their comparison with the AST emitter is `mir_emitter_matches_the_ast_emitter`, run with `CAIMAN_DIFF_C_ONLY`); the programs whose
/// `var` parameter owns a buffer stay refused, with `param:var` named for the function (D2).
const VAR_EMITTED: &[&str] = &[
    "modes_4_ok_var_int_and_var_struct",
    "modes_4_ok_var_int_and_var_struct_old",
    "modes_9_ok_var_self",
    "modes_9_ok_var_self_old",
    "var_param_struct_ok_depth2_and_scalars",
    "var_param_struct_ok_g25_bump",
    "var_param_struct_ok_loop_and_independent_copy",
    "var_param_struct_ok_pass_on_and_local_root",
    "c498_01_var_int_loop",
    "c498_02_var_bool_float",
    "c498_03_var_record_two_scalars",
    "c498_04_nested_record_path",
    "c498_05_var_self_method",
    "c498_06_forwarded_three_deep",
    "c498_07_same_local_twice",
    "c498_08_read_after_write",
    "c498_09_early_return_after_write",
    "c498_10_pin_var_bytes",
    "c498_11_pin_var_unique_record",
    "c298_x5c",
];

#[test]
fn var_parameters_of_scalars_and_plain_records_are_emitted_and_the_rest_stay_refused() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "var498");
    let dir = manifest_dir().join("tests/programs");
    let mut bad = Vec::new();
    for name in VAR_EMITTED {
        for opt in ["0", "1"] {
            let out = emit(&dir.join(format!("{name}.cm")), &["--from-mir"], Some(opt), &scratch.join(format!("{name}_{opt}.c")), &format!("{name}: --from-mir at {opt}")).expect("run");
            if !out.status.success() {
                bad.push(format!("{name} at CAIMAN_MIR_OPT {opt}: refused: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
    }
    for name in ["c498_10_pin_var_bytes", "c498_11_pin_var_unique_record", "c298_x5c"] {
        match check(&dir.join(format!("{name}.cm")), &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => bad.push(format!("{name}: refused at one MIR level: {refused:?}")),
            Outcome::Refused(forms) => bad.push(format!("{name}: refused ({})", forms.join(", "))),
            Outcome::NotComparable => bad.push(format!("{name}: AST emitter or front end rejected")),
            Outcome::KnownVerify => bad.push(format!("{name}: unexpected KnownVerify")),
            Outcome::Failed(m) => bad.push(m),
        }
    }
    assert!(bad.is_empty(), "{} var-parameter expectation(s) failed:\n{}", bad.len(), bad.join("\n"));
}

/// The split build of a generated program at -O0: `--emit-c-split` (with `flags`), every file compiled in parallel, linked, run.
fn run_split(src: &Path, flags: &[&str], dir: &Path) -> (Vec<u8>, Vec<u8>, bool) {
    let _ = fs::remove_dir_all(dir);
    let mut cmd = Command::new(BIN);
    cmd.arg("--emit-c-split").args(flags).arg(src).arg("--out-dir").arg(dir).args(["--chunk-fns", "280"]);
    let e = common::output_within(&mut cmd, common::scaled(900), "split emit").expect("emit");
    assert!(e.status.success(), "{} --emit-c-split failed: {}", flags.join(" "), String::from_utf8_lossy(&e.stderr).lines().take(5).collect::<Vec<_>>().join(" | "));
    let files: Vec<PathBuf> = fs::read_dir(dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().map_or(false, |x| x == "c")).collect();
    let queue = std::sync::Mutex::new(files.clone().into_iter());
    std::thread::scope(|s| {
        for _ in 0..workers() * 2 {
            s.spawn(|| loop {
                let next = queue.lock().unwrap().next();
                let Some(c) = next else { break };
                let cc = cc_cmd().args(["-O0", "-c", "-o"]).arg(c.with_extension("o")).arg(&c).output().expect("gcc");
                assert!(cc.status.success(), "gcc {}: {}", c.display(), String::from_utf8_lossy(&cc.stderr));
            });
        }
    });
    let objs: Vec<PathBuf> = files.iter().map(|c| c.with_extension("o")).collect();
    let bin = dir.join("prog");
    let ld = cc_cmd().arg("-o").arg(&bin).args(&objs).arg("-lm").output().expect("link");
    assert!(ld.status.success(), "link: {}", String::from_utf8_lossy(&ld.stderr));
    let mut run = Command::new(&bin);
    run.env("CAIMAN_TRACE", "on");
    let r = common::output_within(&mut run, common::scaled(900), "run split build").expect("run");
    let _ = fs::remove_dir_all(dir);
    (r.stdout, r.stderr, r.status.success())
}

/// The generated scaling programs: no refusal, and `--run-c --from-mir` prints the same bytes as `--run-c` (N = 1,000 and 10,000 here; the
/// 100,000-line program with `CAIMAN_DIFF_C_MIR_100K=1`, as a split build at -O0, it takes minutes).
#[test]
fn generated_programs_are_emitted_and_run_equal() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "gen");
    let mut sizes = vec![1_000, 10_000];
    if std::env::var("CAIMAN_DIFF_C_MIR_100K").map_or(false, |v| v == "1") {
        sizes.push(100_000);
    }
    for n in sizes {
        let src = scratch.join(format!("gen{}.cm", n));
        let gen = Command::new("python3").arg(manifest_dir().join("tools/gen.py")).args(["--lines", &n.to_string(), "--c-subset"]).output().expect("run gen.py");
        assert!(gen.status.success());
        fs::write(&src, &gen.stdout).expect("write the program");
        let (a_out, a_err, a_ok, m_out, m_err, m_ok);
        if n >= 100_000 {
            (a_out, a_err, a_ok) = run_split(&src, &[], &scratch.join("split_ast"));
            (m_out, m_err, m_ok) = run_split(&src, &["--from-mir"], &scratch.join("split_mir"));
        } else {
            let run = |flags: &[&str]| {
                let mut cmd = Command::new(BIN);
                cmd.arg("--run-c").args(flags).arg(&src).env("CAIMAN_TRACE", "on");
                common::output_within(&mut cmd, common::scaled(900), &format!("gen {n}: --run-c {}", flags.join(" "))).expect("run")
            };
            let (a, m) = (run(&[]), run(&["--from-mir"]));
            (a_out, a_err, a_ok) = (a.stdout, a.stderr, a.status.success());
            (m_out, m_err, m_ok) = (m.stdout, m.stderr, m.status.success());
        }
        assert!(a_ok, "gen {}: the AST emitter's program failed", n);
        assert!(m_ok, "gen {}: the MIR emitter's program failed (a refusal of a gen program is a failure): {}", n, String::from_utf8_lossy(&m_err).lines().take(5).collect::<Vec<_>>().join(" | "));
        assert_eq!(a_out, m_out, "gen {}: stdout differs", n);
        assert_eq!(a_err, m_err, "gen {}: stderr differs", n);
        eprintln!("gen {} lines: the AST and the MIR emitter's programs print the same {} bytes", n, a_out.len());
    }
}

/// Lane 352 fix round 352b (validation 352a, defect D1): the inference of the types the MIR left open must not reach emitted C. A channel
/// element, an `Ok`, `Err` or `Some` payload and a send of an integer literal are type-erased in C (the runtime copies `sizeof` the element
/// through a `void*`), so a literal defaulted to `Int` before the real constraint was met gave a channel an 8-byte element that the other end
/// read as `UInt8` (stack overflow), or printed `-1` for `18446744073709551615`, or gave C that gcc refuses. Each program is either emitted and
/// equal to the AST emitter's (stdout, stderr, exit, block counts, clean under the sanitizers) at MIR-O0 and O1, or refused by name (exit 2,
/// one `mir-emit: unsupported:` line, a form of the scope file). The fix gives all of these the right type, so they are expected
/// emitted: a refusal would be a loss of coverage (reported, and named or not), not a defect of memory.

/// (name, source). m1 to m4 are the validator's programs (scratch/352a/keep); the rest are fresh.
const INFERENCE_CASES: &[(&str, &str)] = &[
    // The validator's four.
    ("m1_u8_literal_before_spawn", "fn rd(c: Channel[UInt8]) with Suspend { print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 200); let h = spawn rd(c); discard h.join(); }\n"),
    ("m2_u64_after_literal", "fn neg(): UInt64 { let z: UInt64 = 0; ~z }\npub fn main() with Suspend { let c = channel(2, Block); discard send(c, 1); discard send(c, neg()); print(recv(c)); print(recv(c)); }\n"),
    ("m3_i8_after_literal", "pub fn main() with Suspend { let c = channel(2, Block); discard send(c, 1); let y: Int8 = -1; discard send(c, y); print(recv(c)); print(recv(c)); }\n"),
    ("m4_ok_u8_literal", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\nfn g(): Result[Str, UInt8] { Ok(250) }\npub fn main() { print(g()); }\n"),
    // Narrower widths, literal first.
    ("v01_u16", "fn rd(c: Channel[UInt16]) with Suspend { print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 60000); let h = spawn rd(c); discard h.join(); }\n"),
    ("v02_u32_typed_after", "fn big(): UInt32 { let z: UInt32 = 0; ~z }\npub fn main() with Suspend { let c = channel(2, Block); discard send(c, 7); discard send(c, big()); print(recv(c)); print(recv(c)); }\n"),
    ("v03_i16_after_literal", "pub fn main() with Suspend { let c = channel(2, Block); discard send(c, 5); let y: Int16 = -2; discard send(c, y); print(recv(c)); print(recv(c)); }\n"),
    ("v04_i32_literal_in_loop", "fn rd(c: Channel[Int32]) with Suspend { let a = recv(c); print(a); let b = recv(c); print(b); let d = recv(c); print(d); }\npub fn main() with Spawn, Suspend {\n    let c = channel(4, Block);\n    var i = 0;\n    while i < 3 { discard send(c, 100000); i = i + 1; }\n    let h = spawn rd(c);\n    discard h.join();\n}\n"),
    ("v05_u8_literal_in_loop", "fn rd(c: Channel[UInt8]) with Suspend { var n = 0; while n < 3 { print(recv(c)); n = n + 1; } }\npub fn main() with Spawn, Suspend {\n    let c = channel(4, Block);\n    var i = 0;\n    while i < 3 { discard send(c, 250); i = i + 1; }\n    let h = spawn rd(c);\n    discard h.join();\n}\n"),
    // Send after the spawn (the order that already worked), a channel passed through a function.
    ("v06_u8_literal_after_spawn", "fn rd(c: Channel[UInt8]) with Suspend { print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); let h = spawn rd(c); discard send(c, 201); discard h.join(); }\n"),
    ("v07_i16_through_fn", "fn put(c: Channel[Int16]) with Suspend { discard send(c, 5); discard send(c, -3); }\npub fn main() with Suspend { let c = channel(4, Block); discard send(c, 9); put(c); print(recv(c)); print(recv(c)); print(recv(c)); }\n"),
    ("v08_str_through_fn", "fn put(c: Channel[Str]) with Suspend { discard send(c, \"hi\"); }\npub fn main() with Suspend { let c = channel(4, Block); put(c); print(recv(c)); }\n"),
    // Float (there is no Float32), the widest unsigned, the receiving end only.
    ("v09_float", "fn rd(c: Channel[Float]) with Suspend { print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 1.5); let h = spawn rd(c); discard h.join(); }\n"),
    ("v10_u64_two_literals", "fn rd(c: Channel[UInt64]) with Suspend { print(recv(c)); print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 3); discard send(c, 4); let h = spawn rd(c); discard h.join(); }\n"),
    ("v11_u8_writer_after_literal", "fn wr(c: Channel[UInt8]) with Suspend { discard send(c, 255); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 1); let h = spawn wr(c); discard h.join(); print(recv(c)); print(recv(c)); }\n"),
    // Result and Option payloads.
    ("v12_ok_i8_literal", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\nfn g(): Result[Str, Int8] { Ok(-100) }\npub fn main() { print(g()); }\n"),
    ("v13_some_u8_literal", "fn g(): Option[UInt8] { Some(200) }\npub fn main() { print(g()); }\n"),
    ("v14_option_i16_and_u16", "fn h(): Option[Int16] { let x: Int16 = -7; Some(x) }\nfn g(): Option[UInt16] { Some(65535) }\npub fn main() { print(h()); print(g()); }\n"),
    // More in the same family that the base got wrong (a channel element or a `Result` payload of a narrower width than `Int`).
    ("v16_result_u16_literal", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\nfn g(): Result[Str, UInt16] { Ok(60000) }\npub fn main() { print(g()); }\n"),
    ("v17_i8_two_literals", "fn rd(c: Channel[Int8]) with Suspend { print(recv(c)); print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(4, Block); discard send(c, 100); discard send(c, 101); let h = spawn rd(c); discard h.join(); }\n"),
    ("v18_result_u32_in_branch", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\nfn g(n: Int): Result[Str, UInt32] { if n > 1 { Ok(4000000000) } else { Err(\"small\") } }\npub fn main() { print(g(2)); print(g(0)); }\n"),
    ("v19_u32_literal_before_spawn", "fn rd(c: Channel[UInt32]) with Suspend { print(recv(c)); }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 4000000000); let h = spawn rd(c); discard h.join(); }\n"),
    ("v20_u16_literal_then_fn_then_spawn", "fn rd(c: Channel[UInt16]) with Suspend { var n = 0; while n < 2 { print(recv(c)); n = n + 1; } }\nfn fill(c: Channel[UInt16]) with Suspend { discard send(c, 65535); }\npub fn main() with Spawn, Suspend { let c = channel(4, Block); discard send(c, 1); fill(c); let h = spawn rd(c); discard h.join(); }\n"),
    // Validation 352c, defect D2: `SetPath` unifies the stored value with the field's type. A channel stored into a field keeps the
    // field's element type; before the fix it kept an open element that a literal send defaulted to `Int` (stack overflow in `rt_chan_pop`).
    ("d2a_setpath_channel_into_field", "struct S { c: Channel[Int8] }\npub fn main() with Suspend { let o: Channel[Int8] = channel(1, Block); var s = S { c: o }; let c = channel(2, Block); discard send(c, 5); s.c = c; print(recv(s.c)); }\n"),
    ("d2b_setpath_writer_reads_field", "struct S { c: Channel[UInt16] }\nfn wr(s: S) with Suspend { discard send(s.c, 65535); }\npub fn main() with Spawn, Suspend { let o: Channel[UInt16] = channel(1, Block); var s = S { c: o }; let c = channel(2, Block); s.c = c; let h = spawn wr(s); discard h.join(); discard send(c, 1); print(recv(c)); print(recv(c)); }\n"),
    ("d2c_setpath_nested_field", "struct I { c: Channel[UInt8] }\nstruct O { i: I }\npub fn main() with Suspend { let o: Channel[UInt8] = channel(1, Block); var s = O { i: I { c: o } }; let c = channel(2, Block); discard send(c, 200); s.i.c = c; print(recv(s.i.c)); }\n"),
    ("d2d_setpath_callee_reads_field", "struct S { c: Channel[UInt8] }\nfn get(s: S): UInt8 with Suspend { recv(s.c) }\npub fn main() with Suspend { let o: Channel[UInt8] = channel(1, Block); var s = S { c: o }; let c = channel(2, Block); s.c = c; discard send(c, 200); let t = get(s); print(t); }\n"),
    ("d2e_setpath_spawned_reader", "struct S { c: Channel[UInt8] }\nfn rd(s: S) with Suspend { print(recv(s.c)); }\npub fn main() with Spawn, Suspend { let o: Channel[UInt8] = channel(1, Block); var s = S { c: o }; let c = channel(2, Block); discard send(c, 200); s.c = c; let h = spawn rd(s); discard h.join(); }\n"),
    ("d2f_setpath_option_field", "struct S { o: Option[UInt8] }\npub fn main() { var s = S { o: None }; s.o = Some(250); print(s.o); }\n"),
    // Round 352d, the builtin forms: an operand or result of a Bytes builtin, `widen`, `slice` and `cancel` has the type of the builtin's
    // signature (the AST emitter's table); an open value flowing into one is typed by it and never conflicts with a correct program.
    ("w01_bytes_set_of_recv", "pub fn main() with Suspend { var b = bytes_new(2); let c = channel(2, Block); discard send(c, 200); bytes_set(b, 0, recv(c)); print(bytes_get(b, 0)); }\n"),
    ("w02_cancel_of_recv_handle", "fn f(): Int with Suspend { 1 }\npub fn main() with Spawn, Suspend { let c = channel(1, Block); discard send(c, spawn f()); let h = recv(c); cancel(h); print(1); }\n"),
    ("w03_slice_offset_of_recv", "pub fn main() with Suspend { var b = bytes_new(4); let c = channel(2, Block); discard send(c, 2); let k = recv(c); print(bytes_len(slice(b, k, 1))); }\n"),
    ("w04_put_i16_of_recv", "pub fn main() with Suspend { var b = bytes_new(4); let c = channel(2, Block); discard send(c, 300); bytes_put_i16(b, 0, recv(c)); print(bytes_get_i16(b, 0)); }\n"),
    // Round 352d, the remaining value-moving forms: a `Variant` argument and its `Payload`, a `Call` result, a `Branch` condition.
    ("x01_variant_payload_channel", "enum E { Ch(Channel[UInt8]), No }\nfn rd(e: E) with Suspend { match e { E::Ch(c) => print(recv(c)), E::No => print(0) } }\npub fn main() with Spawn, Suspend { let c = channel(2, Block); discard send(c, 200); let h = spawn rd(E::Ch(c)); discard h.join(); }\n"),
    ("x02_branch_on_recv", "pub fn main() with Suspend { let c = channel(1, Block); discard send(c, true); if recv(c) { print(1); } else { print(2); } }\n"),
    ("x03_call_result_channel", "fn id(c: Channel[UInt8]): Channel[UInt8] { c }\npub fn main() with Suspend { let c = channel(2, Block); discard send(c, 200); let d = id(c); print(recv(d)); }\n"),
    // The default is still `Int` where nothing else says a width.
    ("v15_unannotated_ints", "pub fn main() with Suspend { let c = channel(2, Block); discard send(c, 1); discard send(c, 2); print(recv(c)); print(recv(c)); }\n"),
];

#[test]
fn an_unsettled_or_conflicting_type_never_reaches_emitted_c() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "infer");
    let scope = scope();
    let mut failures = Vec::new();
    for (name, src) in INFERENCE_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => failures.push(format!("{name}: refused at one MIR level: {refused:?}")),
            Outcome::Refused(forms) => {
                // A refusal is allowed by D3 and D4 when it is named; these programs have the right type, so it is a lost coverage here.
                let named_all = forms.iter().all(|f| named(&scope, f).is_some());
                failures.push(format!("{name}: refused ({}), expected emitted ({})", forms.join(", "), if named_all { "named" } else { "NOT NAMED" }));
            }
            Outcome::NotComparable => failures.push(format!("{name}: the front end or the AST emitter rejects the program")),
            Outcome::KnownVerify => {}
            Outcome::Failed(m) => failures.push(format!("{name}: {m}")),
        }
    }
    eprintln!("inference cases: {} programs, {} failed", INFERENCE_CASES.len(), failures.len());
    assert!(failures.is_empty(), "the MIR emitter's inference reached emitted C wrongly:\n{}", failures.join("\n"));
}

/// B-1740: `try_recv` and `len` emit at MIR-O0 and MIR-O1 and match the AST emitter (stdout, stderr, exit, allocs, frees, live, sanitizers).
const TRY_RECV_AND_LEN_CASES: &[(&str, &str)] = &[
    (
        "try_recv_int_some_none",
        "fn poll(ch: Channel[Int]): Int { match try_recv(ch) { Some(v) => v, None => -1 } }\npub fn main() with Suspend { let ch = channel(2, Block); print(poll(ch)); discard send(ch, 41); print(poll(ch)); print(try_recv(ch)); }\n",
    ),
    (
        "try_recv_u8_literal_inferred",
        "fn rd(rx: borrow Receiver[UInt8]): Option[UInt8] { try_recv(rx) }\npub fn main() with Suspend { let (tx, rx) = channel(2, Block); print(rd(rx)); discard send(tx, 200); print(rd(rx)); }\n",
    ),
    (
        "try_recv_struct_str_and_len",
        "struct Entry { code: Int, label: Str }\nfn poll(ch: Channel[Entry]): Int { match try_recv(ch) { Some(e) => e.code + len(e.label), None => -1 } }\npub fn main() with Suspend { let ch = channel(4, Block); print(poll(ch)); discard send(ch, Entry { code: 10, label: \"abc\" }); discard send(ch, Entry { code: 20, label: \"héllo\" }); print(poll(ch)); print(poll(ch)); print(len(\"\")); }\n",
    ),
    (
        "try_recv_channel_of_channel",
        "pub fn main() with Suspend { let inner = channel(2, Block); let outer = channel(2, Block); discard send(inner, 77); discard send(outer, inner); match try_recv(outer) { Some(c) => print(recv(c)), None => print(0) } }\n",
    ),
    (
        "len_str_literal_field_and_channel",
        "struct Msg { s: Str }\nfn measure(s: Str): Int { len(s) }\npub fn main() with Suspend { let ch = channel(2, Block); discard send(ch, \"world\"); let m = Msg { s: recv(ch) }; print(measure(m.s), len(\"a\"), len(\"\")); }\n",
    ),
];

#[test]
fn try_recv_and_len_match_the_ast_emitter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "try_recv_len");
    let mut failures = Vec::new();
    for (name, src) in TRY_RECV_AND_LEN_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => failures.push(format!("{name}: refused at one MIR level: {refused:?}")),
            Outcome::Refused(forms) => failures.push(format!("{name}: refused ({})", forms.join(", "))),
            Outcome::NotComparable => failures.push(format!("{name}: the front end or the AST emitter rejects the program")),
            Outcome::KnownVerify => {}
            Outcome::Failed(m) => failures.push(format!("{name}: {m}")),
        }
    }
    eprintln!("try_recv/len cases: {} programs, {} failed", TRY_RECV_AND_LEN_CASES.len(), failures.len());
    assert!(failures.is_empty(), "try_recv/len MIR emitter diverges or fails:\n{}", failures.join("\n"));
}

/// Lane 352 fix round 352d (validation 352c, defect D3 and note N1). A program the AST emitter has no C for has no differential oracle but the
/// interpreter: each case is emitted `--from-mir` at MIR-O0 and O1 and either (`Emit`) compiled with gcc under ASan and UBSan and again at -O2
/// and run, and must print what the interpreter prints (exit 0), or (`Refuse`) refused with exit 2 and the one named form. The refusal path
/// is pinned here: a conflicting unification (a `Str` channel read with `+`, a `join` whose result the code types differently from the task)
/// reaches the emitted text if `un` drops its failure (352c N1: with `un` as `let _ = unify` the `Str` case exits 0 and gcc refuses its C).
#[allow(dead_code)]
enum Want {
    Emit,
    Refuse(&'static str),
}

const JOIN_LOOP_HEAD: &str = "pub fn main() with Spawn, Suspend { let c = channel(1, Block); var i = 0; while i < 2 { if i == 1 { let h = recv(c); ";
const JOIN_LOOP_TAIL: &str = " } else { discard send(c, spawn f()); } i = i + 1; } }\n";

fn join_case(f: &str, body: &str) -> String {
    format!("{f}\n{JOIN_LOOP_HEAD}{body}{JOIN_LOOP_TAIL}")
}

fn oracle_cases() -> Vec<(&'static str, String, Want)> {
    let i8f = "fn f(): Int8 with Suspend { -1 }";
    let into_int = "var v = 0; v = h.join(); print(v);";
    let open = "let v = h.join(); print(v);";
    vec![
        // D3: the destination of a `join` is unified with the handle's element. The front end types the join destination `Int` in these
        // programs (the AST emitter refuses them: `type mismatch between Int(Int8) and Int(Int)`), so the unification conflicts and the emitter
        // refuses by name; before the fix it exited 0 and `rt_result_copy` copied 8 bytes out of the real result (Int8 -1 printed 255, a Float an
        // integer, a Str a pointer, an `Option[UInt8]` `Some(0)`).
        ("d3a_int8_join_into_int", join_case(i8f, into_int), Want::Emit),
        ("d3d_u64_join_into_int", join_case("fn f(): UInt64 with Suspend { let z: UInt64 = 0; ~z }", into_int), Want::Emit),
        ("d3e_int8_join_plus_one", join_case(i8f, "print(h.join() + 1);"), Want::Emit),
        ("d3f_option_join_merge", join_case("fn f(): Option[UInt8] with Suspend { Some(200) }", "let v = if i > 5 { Some(5) } else { h.join() }; print(v);"), Want::Emit),
        // Train T58 (lane 550, B-1853): `join` on a handle whose type is still open is now tied to `Handle[T]` by the checker, so the destination no longer
        // conflicts with the element. d3b (a Float) and d3c (a Str) joined into an `Int` are refused by the front end (E1401, the interpreter does not run
        // them) and left this oracle; d3a, d3d, d3e and d3f type correctly, so they are emitted and must equal the interpreter, like the open-destination cases below.
        // A join whose destination the code leaves open takes the handle's element: emitted and equal to the interpreter.
        ("d3g_int8_join_open_dest", join_case(i8f, open), Want::Emit),
        ("d3h_str_join_open_dest", join_case("fn f(): Str with Suspend { \"hi\" }", open), Want::Emit),
        ("d3i_float_join_open_dest", join_case("fn f(): Float with Suspend { 1.5 }", open), Want::Emit),
        ("d3j_option_join_open_dest", join_case("fn f(): Option[UInt8] with Suspend { Some(200) }", open), Want::Emit),
        // N1: B-2156 emits `bin:Str`, so `recv(c) + recv(c)` emits and agrees with the interpreter.
        ("n1_str_channel_plus", "pub fn main() with Suspend { let c = channel(2, Block); discard send(c, \"a\"); discard send(c, \"b\"); let s = recv(c) + recv(c); print(s); }\n".to_string(), Want::Emit),
    ]
}

fn run_text(cmd: &mut Command, what: &str) -> (Vec<u8>, Option<i32>, String) {
    let o = common::output_within(cmd, common::scaled(PROGRAM_LIMIT_SECS), what).unwrap_or_else(|e| panic!("{e}"));
    (o.stdout, o.status.code(), String::from_utf8_lossy(&o.stderr).to_string())
}

#[test]
fn programs_without_ast_c_agree_with_the_interpreter_or_are_refused_by_name() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "oracle");
    let scope = scope();
    let mut failures = Vec::new();
    let cases = oracle_cases();
    for (name, src, want) in &cases {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");
        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if i_code != Some(0) {
            failures.push(format!("{name}: the interpreter does not run it: {}", i_err.lines().next().unwrap_or("")));
            continue;
        }
        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            match (o.status.code(), want) {
                (Some(2), Want::Refuse(form)) => {
                    let forms = refused_forms(&stderr);
                    if forms != vec![form.to_string()] || named(&scope, form).is_none() {
                        failures.push(format!("{name} (MIR-O{opt}): refused {forms:?}, expected only `{form}` (named in the scope file)"));
                    }
                }
                (Some(2), Want::Emit) => failures.push(format!("{name} (MIR-O{opt}): refused ({}), expected emitted", refused_forms(&stderr).join(", "))),
                (Some(0), Want::Refuse(form)) => failures.push(format!("{name} (MIR-O{opt}): emitted, expected a refusal `{form}`")),
                (Some(0), Want::Emit) => {
                    for (tag, flags) in [("san", vec!["-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined"]), ("o2", vec!["-O2", "-w"])] {
                        let bin = scratch.join(format!("{name}_m{opt}_{tag}"));
                        let mut gcc = cc_cmd();
                        gcc.args(&flags).arg("-o").arg(&bin).arg(&c).arg("-lm");
                        match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc {tag}")) {
                            Ok(g) if g.status.success() => {}
                            Ok(g) => {
                                failures.push(format!("{name} (MIR-O{opt}, {tag}): gcc refuses the C: {}", String::from_utf8_lossy(&g.stderr).lines().find(|l| l.contains("error")).unwrap_or("")));
                                continue;
                            }
                            Err(m) => {
                                failures.push(m);
                                continue;
                            }
                        }
                        let mut run = Command::new(&bin);
                        run.env("ASAN_OPTIONS", "detect_leaks=1").current_dir(&scratch);
                        let (out, code, err) = run_text(&mut run, &format!("{name}: the {tag} program"));
                        if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                            failures.push(format!("{name} (MIR-O{opt}, {tag}): sanitizer report: {}", err.lines().next().unwrap_or("")));
                        } else if out != i_out || code != Some(0) {
                            failures.push(format!("{name} (MIR-O{opt}, {tag}): prints {:?} (exit {code:?}), the interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
                        }
                        let _ = fs::remove_file(&bin);
                    }
                }
                (code, _) => failures.push(format!("{name} (MIR-O{opt}): exit {code:?}: {}", stderr.trim())),
            }
            let _ = fs::remove_file(&c);
        }
    }
    eprintln!("oracle cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "the MIR emitter's C disagrees with the interpreter, or a refusal is missing:\n{}", failures.join("\n"));
}

/// B-2153 (`--from-mir` stage 2: `Vec`, `Bytes`, counted recursive nodes, and `Cell` of counted/owning types).
/// Each `(name, arena_count, src)` program is run through the interpreter and `--emit-c --from-mir` at MIR-O0 and MIR-O1, compiled
/// with ASan/UBSan/LSan (`-O0 -DRT_FRAME_POISON -fsanitize=undefined,address -fno-sanitize-recover=undefined -Wall -Werror`) and `-O2`,
/// and run with `ASAN_OPTIONS=detect_leaks=1` and `CAIMAN_STATS=1`, asserting identical stdout, exit 0, no sanitizer reports, and
/// zero leaked blocks above the runtime baseline (`ast_live` when the AST emitter also emits it, or `base_live + arena_count` under
/// `-DRT_FRAME_POISON`'s `RT_ARENA_GUARD` quarantine / `base_live` at `-O2`).
const B2153_CASES: &[(&str, u64, &str)] = &[
    (
        "b2153_bytes_direct",
        0,
        "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }
fn sum_borrow(b: borrow Bytes): Int { bytes_len(b) + widen(bytes_get(b, 0)) }
fn make_bytes(tag: UInt8): Bytes {
    var b = bytes_new(3);
    bytes_set(b, 0, tag);
    bytes_set(b, 1, 7);
    b
}
pub fn main() {
    var b = make_bytes(10);
    var total = sum_borrow(b);
    var i = 0;
    while i < 4 {
        b = make_bytes(20);
        bytes_push_be(b, 2, i);
        total = total + bytes_len(slice(b, 1, 3));
        i = i + 1;
    }
    let s = bytes_from_str(\"abc\");
    let o: Option[Bytes] = Some(bytes_new(2));
    let r: Result[Str, Bytes] = Ok(s);
    let r_len = match r { Ok(x) => bytes_len(x), Err(_) => 0 };
    print(total, sum_borrow(b), o is Some(_), r_len);
}
",
    ),
    (
        "b2153_bytes_channel",
        0,
        "pub fn main() with Suspend {
    let ch: Channel[Bytes] = channel(4, Block);
    var b1 = bytes_new(3);
    bytes_set(b1, 0, 11);
    discard send(ch, b1);
    discard send(ch, bytes_from_str(\"hello\"));
    discard send(ch, bytes_new(5));
    let g1 = recv(ch);
    let g2 = try_recv(ch);
    let g2_len = if g2 is Some(_) { 1 } else { 0 };
    print(widen(bytes_get(g1, 0)), g2_len);
}
",
    ),
    (
        "b2153_bytes_handle",
        0,
        "fn echo_bytes(b: Bytes): Bytes with Suspend {
    yield();
    var out = bytes_new(bytes_len(b) + 1);
    bytes_set(out, 0, bytes_get(b, 0));
    out
}
fn slow_bytes(): Bytes with Suspend {
    yield();
    yield();
    bytes_from_str(\"unused\")
}
pub fn main() with Spawn, Suspend {
    var b = bytes_new(2);
    bytes_set(b, 0, 33);
    let h1 = spawn echo_bytes(b);
    let ch: Channel[Handle[Bytes]] = channel(2, Block);
    discard send(ch, spawn echo_bytes(bytes_from_str(\"xy\")));
    let dropped = spawn slow_bytes();
    cancel(dropped);
    let j1 = h1.join();
    let h2 = recv(ch);
    let j2 = h2.join();
    print(bytes_len(j1), widen(bytes_get(j1, 0)), bytes_len(j2), widen(bytes_get(j2, 0)));
}
",
    ),
    (
        "b2153_bytes_handle_opt_res",
        0,
        "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }
fn make_buf(tag: UInt8): Bytes with Suspend {
    yield();
    var b = bytes_new(3);
    bytes_set(b, 0, tag);
    bytes_set(b, 1, 42);
    b
}
fn opt_h(flag: Bool): Option[Handle[Bytes]] with Spawn {
    if flag { Some(spawn make_buf(7)) } else { None }
}
fn res_h(flag: Bool): Result[Str, Handle[Bytes]] with Spawn {
    if flag { Ok(spawn make_buf(9)) } else { Err(\"skip\") }
}
fn use_res(flag: Bool): Result[Str, Int] with Spawn, Suspend {
    let h = res_h(flag)?;
    let b = h.join();
    Ok(bytes_len(b) + widen(bytes_get(b, 0)))
}
fn mk_opt_b(): Option[Bytes] with Suspend { yield(); Some(bytes_from_str(\"ok\")) }
fn mk_res_b(): Result[Str, Bytes] with Suspend { yield(); Ok(bytes_new(4)) }
pub fn main() with Spawn, Suspend {
    let o_some = opt_h(true);
    let o_none = opt_h(false);
    let r_ok = res_h(true);
    let r_err = res_h(false);
    let ho = spawn mk_opt_b();
    let hr = spawn mk_res_b();
    let jo = ho.join();
    let jr = hr.join();
    let jr_len = match jr { Ok(b) => bytes_len(b), Err(_) => 0 };
    print(o_some is Some(_), o_none is Some(_), r_ok is Ok(_), r_err is Ok(_));
    print(use_res(true), use_res(false), jo is Some(_), jr_len);
}
",
    ),
    (
        "b2153_vec_chan_param_unique",
        1,
        "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }
unique type BoxV { items: Vec[Int], tag: Int }
unique type HolderV { c: Cell[Vec[Int]], k: Int }
fn id_vec(v: Vec[Int]): Vec[Int] { v }
fn borrow_vec(v: borrow Vec[Int]): Int { 1 }
fn take_opt_vec(o: Option[Vec[Int]]): Int {
    match o {
        Some(v) => { let w = id_vec(v); borrow_vec(w) }
        None => 0
    }
}
fn take_opt_box(o: Option[BoxV]): Int {
    match o {
        Some(b) => b.tag,
        None => 7
    }
}
fn vec_cell(): Int {
    arena a {
        let hv = HolderV.new_in(a, k: 5);
        hv.k
    }
}
fn err_vec(): Result[Str, Vec[Int]] { Err(\"empty\") }
fn task_opt_vec(): Option[Vec[Int]] with Suspend { yield(); None }
pub fn main() with Spawn, Suspend {
    let ch: Channel[Vec[Int]] = channel(2, Block);
    let o1: Option[Vec[Int]] = try_recv(ch);
    let ch2: Channel[BoxV] = channel(2, Block);
    let o2: Option[BoxV] = try_recv(ch2);
    let r = err_vec();
    let r_code = match r { Ok(v) => borrow_vec(v), Err(_) => 9 };
    let h = spawn task_opt_vec();
    let hv = h.join();
    print(take_opt_vec(o1), take_opt_box(o2), r_code, take_opt_vec(hv), vec_cell());
}
",
    ),
    (
        "b2153_node_struct_recursive",
        0,
        "struct N { v: Int, next: Option[N] }
fn sum_n(n: N): Int {
    match n.next {
        Some(nx) => n.v + sum_n(nx),
        None => n.v,
    }
}
fn sum_borrow(n: borrow N): Int {
    match n.next {
        Some(nx) => n.v + sum_borrow(nx),
        None => n.v,
    }
}
fn worker(base: Int): N with Suspend {
    yield();
    N { v: base, next: Some(N { v: base + 1, next: None }) }
}
pub fn main() with Spawn, Suspend {
    let tail = N { v: 3, next: None };
    let a = N { v: 1, next: Some(N { v: 2, next: Some(tail) }) };
    let b = a;
    var cur = b;
    var i = 0;
    while i < 5 {
        cur = N { v: i, next: Some(tail) };
        i = i + 1;
    }
    let ch: Channel[N] = channel(2, Block);
    discard send(ch, cur);
    let got = recv(ch);
    let h = spawn worker(10);
    let j = h.join();
    print(sum_borrow(a), sum_n(b), sum_n(got), sum_n(j));
}
",
    ),
    (
        "b2153_node_enum_tree",
        0,
        "enum Tree { Leaf, Branch(Tree, Tree, Int) }
fn sum_t(t: Tree): Int {
    match t {
        Tree::Leaf => 0,
        Tree::Branch(l, r, v) => v + sum_t(l) + sum_t(r),
    }
}
fn sum_tb(t: borrow Tree): Int {
    match t {
        Tree::Leaf => 0,
        Tree::Branch(l, r, v) => v + sum_tb(l) + sum_tb(r),
    }
}
fn mk(depth: Int): Tree with Suspend {
    yield();
    if depth <= 0 {
        Tree::Leaf
    } else {
        let sub = Tree::Branch(Tree::Leaf, Tree::Leaf, depth);
        Tree::Branch(sub, sub, depth * 10)
    }
}
pub fn main() with Spawn, Suspend {
    let leaf = Tree::Leaf;
    let s1 = Tree::Branch(leaf, leaf, 5);
    let root = Tree::Branch(s1, s1, 100);
    let ch: Channel[Tree] = channel(2, Block);
    discard send(ch, root);
    let got = recv(ch);
    let h = spawn mk(2);
    print(sum_tb(root), sum_t(root), sum_t(got), sum_t(h.join()));
}
",
    ),
    (
        "b2153_node_unique_bytes",
        0,
        "unique type Nn { buf: Bytes, next: Option[Nn] }
fn nn_sum_own(x: Nn): Int {
    let Nn { buf, next } = x;
    let head = bytes_len(buf) + widen(bytes_get(buf, 0));
    if next is Some(nx) {
        head + nn_sum_own(nx)
    } else {
        head
    }
}
fn nn_len(x: borrow Nn): Int { bytes_len(x.buf) }
fn mk_nn(tag: UInt8): Nn {
    var b1 = bytes_new(2);
    bytes_set(b1, 0, tag);
    var b2 = bytes_new(3);
    bytes_set(b2, 0, tag + 1);
    Nn { buf: b1, next: Some(Nn { buf: b2, next: None }) }
}
fn worker(): Nn with Suspend {
    yield();
    mk_nn(30)
}
pub fn main() with Spawn, Suspend {
    var acc = 0;
    var i = 0;
    while i < 3 {
        let u = mk_nn(20);
        acc = acc + nn_len(u) + nn_sum_own(u);
        i = i + 1;
    }
    let ch_nn: Channel[Nn] = channel(2, Block);
    discard send(ch_nn, mk_nn(10));
    let got_nn = recv(ch_nn);
    let h = spawn worker();
    print(acc, nn_sum_own(got_nn), nn_sum_own(h.join()));
}
",
    ),
    (
        "b2153_node_unique_holds_struct",
        0,
        "struct N { v: Int, next: Option[N] }
unique type H { b: Bytes, n: N }
fn sum_n(n: borrow N): Int {
    match n.next {
        Some(nx) => n.v + sum_n(nx),
        None => n.v,
    }
}
fn send_h(n: N): H with Suspend {
    yield();
    H { b: bytes_from_str(\"hi\"), n: n }
}
pub fn main() with Spawn, Suspend {
    let n = N { v: 7, next: Some(N { v: 8, next: None }) };
    let n_copy = n;
    let h1 = H { b: bytes_from_str(\"abc\"), n: n };
    let ch_h: Channel[H] = channel(2, Block);
    discard send(ch_h, h1);
    let got_h = recv(ch_h);
    let task_h = spawn send_h(n_copy);
    let j_h = task_h.join();
    let oh: Option[H] = Some(got_h);
    print(bytes_len(j_h.b) + sum_n(j_h.n), oh is Some(_));
}
",
    ),
    (
        "b2153_cell_bytes",
        5,
        "enum PE { Bad }
impl Error for PE { code: \"E_BAD\", retryable: false, personal: false }
unique type HolderB { c: Cell[Bytes], id: Int }
fn pick(i: Int): Result[PE, Int] { if i % 2 == 0 { Err(PE::Bad) } else { Ok(i) } }
fn early_exit(i: Int): Result[PE, Int] {
    arena a {
        let u = HolderB.new_in(a, id: 1);
        u.c.set(bytes_new(4));
        let k = pick(i)?;
        u.c.set(bytes_new(6));
        Ok(k + bytes_len(u.c.get()))
    }
}
pub fn main() {
    var total = 0;
    arena a {
        var b0 = bytes_new(2);
        bytes_set(b0, 0, 5);
        let hb = HolderB.new_in(a, c: b0, id: 1);
        total = total + widen(bytes_get(hb.c.get(), 0));
        var i = 0;
        while i < 5 {
            hb.c.set(bytes_new(i + 3));
            i = i + 1;
        }
        total = total + bytes_len(hb.c.get());
    }
    var j = 0;
    while j < 4 {
        match early_exit(j) { Ok(v) => { total = total + v; }, Err(_) => { total = total + 1; } }
        j = j + 1;
    }
    print(total);
}
",
    ),
    (
        "b2153_cell_opt_bytes",
        1,
        "unique type HolderOB { c: Cell[Option[Bytes]], id: Int }
pub fn main() {
    var total = 0;
    arena a {
        let h_init = HolderOB.new_in(a, c: Some(bytes_new(3)), id: 2);
        h_init.c.set(None);
        let hob = HolderOB.new_in(a, id: 4);
        var i = 0;
        while i < 6 {
            if i % 2 == 0 {
                hob.c.set(None);
            } else {
                hob.c.set(Some(bytes_new(i + 1)));
            }
            i = i + 1;
        }
        total = total + h_init.id + hob.id;
    }
    print(total);
}
",
    ),
    (
        "b2153_cell_unique_in_arena",
        1,
        "unique type U { b: Bytes, n: Int }
unique type HolderU { c: Cell[U], k: Int }
fn read_u(u: borrow U): Int { bytes_len(u.b) + u.n }
pub fn main() {
    var total = 0;
    arena a {
        var ub0 = bytes_new(4);
        let u0 = U { b: ub0, n: 10 };
        let hu = HolderU.new_in(a, c: u0, k: 3);
        total = total + read_u(hu.c.get());
        var i = 0;
        while i < 4 {
            var ubi = bytes_new(i + 2);
            let ui = U { b: ubi, n: i + 20 };
            hu.c.set(ui);
            i = i + 1;
        }
        total = total + read_u(hu.c.get()) + hu.k;
    }
    print(total);
}
",
    ),
    (
        "b2153_cell_counted_struct",
        1,
        "struct N { v: Int, next: Option[N] }
unique type HolderN { c: Cell[N], k: Int }
unique type HolderON { c: Cell[Option[N]], k: Int }
fn sum_n(n: borrow N): Int {
    match n.next {
        Some(nx) => n.v + sum_n(nx),
        None => n.v,
    }
}
pub fn main() {
    var total = 0;
    arena a {
        let n0 = N { v: 1, next: Some(N { v: 2, next: None }) };
        let hn = HolderN.new_in(a, c: n0, k: 1);
        let hon = HolderON.new_in(a, k: 2);
        var i = 0;
        while i < 4 {
            hn.c.set(N { v: i + 10, next: Some(n0) });
            if i % 2 == 0 {
                hon.c.set(Some(N { v: i, next: Some(n0) }));
            } else {
                hon.c.set(None);
            }
            i = i + 1;
        }
        total = total + sum_n(hn.c.get()) + (if hon.c.get() is Option::Some(_) { 50 } else { 0 });
    }
    print(total);
}
",
    ),
];

fn parse_stats_counts(stderr: &str) -> Vec<Option<u64>> {
    ["allocs=", "frees=", "live="]
        .iter()
        .map(|k| stderr.split_whitespace().find_map(|t| t.strip_prefix(k)).and_then(|v| v.parse().ok()))
        .collect()
}

#[test]
fn b2153_bytes_vec_nodes_and_cells_agree_with_the_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2153");
    // Runtime scheduler leaves 6 permanent blocks at exit even on `pub fn main() { print(1); }`;
    // measure that baseline so we catch any user-block leak above it (and compare against the AST emitter when it emits).
    let base_src = scratch.join("_b2153_base.cm");
    fs::write(&base_src, "pub fn main() { print(1); }\n").expect("write base");
    let base_c = scratch.join("_b2153_base.c");
    let base_emit = emit(&base_src, &["--from-mir"], Some("0"), &base_c, "b2153 base emit").expect("emit base");
    assert!(base_emit.status.success(), "base emit failed");
    let mut base_live_by_tag: BTreeMap<&str, u64> = BTreeMap::new();
    for (tag, flags) in [
        ("san", vec!["-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"]),
        ("o2", vec!["-O2", "-w"]),
    ] {
        let bin = scratch.join(format!("_b2153_base_{tag}"));
        let cc = cc_cmd().args(&flags).arg("-o").arg(&bin).arg(&base_c).arg("-lm").output().expect("gcc base");
        assert!(cc.status.success(), "gcc base {tag} failed");
        let mut run = Command::new(&bin);
        run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (_, code, err) = run_text(&mut run, &format!("base {tag}"));
        assert_eq!(code, Some(0));
        let counts = parse_stats_counts(&err);
        let live = counts[2].expect("base live count");
        base_live_by_tag.insert(tag, live);
        let _ = fs::remove_file(&bin);
    }
    let _ = fs::remove_file(&base_c);
    let _ = fs::remove_file(&base_src);

    let mut failures = Vec::new();
    for (name, arena_count, src) in B2153_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");
        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if i_code != Some(0) {
            failures.push(format!("{name}: the interpreter does not run it: {}", i_err.lines().next().unwrap_or("")));
            continue;
        }
        // Optional AST reference for live-block parity when the AST emitter also supports the program.
        let ast_c = scratch.join(format!("{name}_ast.c"));
        let mut ast_live: BTreeMap<&str, u64> = BTreeMap::new();
        if let Ok(a_out) = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c")) {
            if a_out.status.success() {
                for (tag, flags) in [
                    ("san", vec!["-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"]),
                    ("o2", vec!["-O2", "-w"]),
                ] {
                    let bin = scratch.join(format!("{name}_ast_{tag}"));
                    if let Ok(g) = cc_cmd().args(&flags).arg("-o").arg(&bin).arg(&ast_c).arg("-lm").output() {
                        if g.status.success() {
                            let mut run = Command::new(&bin);
                            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
                            let (_, code, err) = run_text(&mut run, &format!("{name}: ast {tag}"));
                            if code == Some(0) {
                                if let Some(l) = parse_stats_counts(&err)[2] {
                                    ast_live.insert(tag, l);
                                }
                            }
                            let _ = fs::remove_file(&bin);
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}): emit failed ({:?}): {}", o.status.code(), stderr.trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            for (tag, flags) in [
                ("san", vec!["-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"]),
                ("o2", vec!["-O2", "-w"]),
            ] {
                let bin = scratch.join(format!("{name}_m{opt}_{tag}"));
                let mut gcc = cc_cmd();
                gcc.args(&flags).arg("-o").arg(&bin).arg(&c).arg("-lm");
                match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc {tag}")) {
                    Ok(g) if g.status.success() => {}
                    Ok(g) => {
                        failures.push(format!("{name} (MIR-O{opt}, {tag}): gcc refuses the C: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                        continue;
                    }
                    Err(m) => {
                        failures.push(m);
                        continue;
                    }
                }
                let mut run = Command::new(&bin);
                run.env("ASAN_OPTIONS", "detect_leaks=1")
                    .env("CAIMAN_STATS", "1")
                    .env("CAIMAN_STACK_MB", "1024")
                    .current_dir(&scratch);
                let (out, code, err) = run_text(&mut run, &format!("{name}: the {tag} program"));
                let counts = parse_stats_counts(&err);
                if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                    failures.push(format!("{name} (MIR-O{opt}, {tag}): sanitizer report: {}", err.lines().next().unwrap_or("")));
                } else if out != i_out || code != Some(0) {
                    failures.push(format!("{name} (MIR-O{opt}, {tag}): prints {:?} (exit {code:?}), the interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
                } else if let Some(live) = counts[2] {
                    let max_live = ast_live.get(tag).copied().unwrap_or_else(|| {
                        if tag == "san" {
                            base_live_by_tag[tag] + arena_count
                        } else {
                            base_live_by_tag[tag]
                        }
                    });
                    if live > max_live {
                        failures.push(format!("{name} (MIR-O{opt}, {tag}): leaked {} block(s) at exit (live={live}, expected <= {max_live}; stats={counts:?}): {}", live - max_live, err.lines().find(|l| l.starts_with("stats:")).unwrap_or("")));
                    } else {
                        eprintln!("  PASS {name} (MIR-O{opt}, {tag}): allocs={:?} frees={:?} live={live} (limit {max_live})", counts[0], counts[1]);
                    }
                } else {
                    failures.push(format!("{name} (MIR-O{opt}, {tag}): missing stats line in stderr: {}", err.trim()));
                }
                let _ = fs::remove_file(&bin);
            }
            let _ = fs::remove_file(&c);
        }
    }
    eprintln!("B-2153 cases: {} programs, {} failed", B2153_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2153 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2148 (`--from-mir` stage 2: `var` parameters of owning types — `Bytes`, `Str`, `Vec`, `unique` records, `struct`s holding
/// owning fields, `Option`/`Result`/counted recursive nodes, and `with Suspend` state machines).
/// Each case is checked against both AST C parity (`check()`, ASan/LSan/UBSan + `CAIMAN_STATS=1`) and `-O2` + interpreter parity
/// (`0` sanitizer reports, `live` matching AST/baseline).
const B2148_CASES: &[(&str, &str)] = &[
    (
        "b2148_var_bytes_mutate_grow_forward",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
fn push_val(b: var Bytes, tag: Int) {
    bytes_push_be(b, 1, tag);
}
fn grow_and_set(b: var Bytes, fail: Bool): Result[E, Int] {
    bytes_set(b, 0, 77);
    var i = 0;
    while i < 32 {
        push_val(b, i + 1);
        i = i + 1;
    }
    if fail {
        let r: Result[E, Int] = Err(E::Bad);
        let x = r?;
        return Ok(x);
    }
    bytes_push_be(b, 2, 1234);
    Ok(bytes_len(b))
}
fn forward_bytes(b: var Bytes, fail: Bool): Int {
    match grow_and_set(b, fail) {
        Ok(n) => n,
        Err(_) => -1,
    }
}
pub fn main() {
    var b = bytes_with_cap(2);
    bytes_push_be(b, 1, 5);
    let r1 = forward_bytes(b, true);
    let r2 = forward_bytes(b, false);
    print(r1, r2, bytes_len(b), widen(bytes_get(b, 0)), widen(bytes_get(b, 1)));
    bytes_truncate(b, 2);
    push_val(b, 99);
    print(bytes_len(b), widen(bytes_get(b, 2)));
    bytes_clear(b);
    push_val(b, 12);
    print(bytes_len(b), widen(bytes_get(b, 0)));
}
",
    ),
    (
        "b2148_var_str_reassign_and_forward",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
fn swap_str(s: var Str, next: Str): Int {
    let before = len(s);
    s = next;
    before + len(s)
}
fn step_str(s: var Str, ch: Channel[Str], fail: Bool): Result[E, Int] with Suspend {
    let a = swap_str(s, recv(ch));
    if fail {
        let r: Result[E, Int] = Err(E::Bad);
        let x = r?;
        return Ok(x);
    }
    let b = swap_str(s, \"next\");
    Ok(a + b)
}
pub fn main() with Suspend {
    let ch: Channel[Str] = channel(8, Block);
    var s = \"init\";
    print(len(s), swap_str(s, \"first\"), len(s), s);
    var i = 0;
    var acc = 0;
    while i < 4 {
        discard send(ch, \"mid_text\");
        let res = step_str(s, ch, i % 2 == 0);
        acc = acc + match res { Ok(v) => v, Err(_) => len(s) };
        i = i + 1;
    }
    print(acc, len(s), s);
}
",
    ),
    (
        "b2148_var_vec_read_forward",
        "unique type HolderV { c: Cell[Vec[Int]], k: Int }
unique type HolderVS { c: Cell[Vec[Str]], k: Int }
fn read_vi(v: borrow Vec[Int]): Int { 1 }
fn read_vs(v: borrow Vec[Str]): Int { 2 }
fn fwd_vi(v: var Vec[Int]): Int { read_vi(v) }
fn take_vi(v: var Vec[Int]): Int { fwd_vi(v) }
fn fwd_vs(v: var Vec[Str]): Int { read_vs(v) }
fn take_vs(v: var Vec[Str]): Int { fwd_vs(v) }
fn read_holder(h: borrow HolderV): Int { h.k }
pub fn main() {
    let ch_i: Channel[Vec[Int]] = channel(2, Block);
    let ch_s: Channel[Vec[Str]] = channel(2, Block);
    let oi = try_recv(ch_i);
    let os = try_recv(ch_s);
    let ri = match oi {
        Some(v) => { var mv = v; take_vi(mv) }
        None => 10
    };
    let rs = match os {
        Some(v) => { var mv = v; take_vs(mv) }
        None => 20
    };
    arena a {
        let hi = HolderV.new_in(a, k: 1);
        let hs = HolderVS.new_in(a, k: 2);
        let hk = read_holder(hi);
        print(ri, rs, hk, hs.k);
    }
}
",
    ),
    (
        "b2148_var_unique_record_fields_nested_try_loop",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
unique type Inner { b: Bytes, s: Str, tag: Int }
unique type BoxU { inner: Inner, b: Bytes, s: Str, n: Int }
fn mutate_box(u: var BoxU, fail: Bool): Result[E, Int] {
    u.n = u.n + 1;
    var nb = bytes_new(4);
    bytes_set(nb, 1, 33);
    u.b = nb;
    u.s = \"updated\";
    u.inner.b = bytes_new(5);
    u.inner.s = \"inner_next\";
    u.inner.tag = u.inner.tag + 10;
    if fail {
        let r: Result[E, Int] = Err(E::Bad);
        let x = r?;
        return Ok(x);
    }
    u.n = u.n + 100;
    Ok(u.n)
}
fn forward_box(u: var BoxU, fail: Bool): Result[E, Int] {
    mutate_box(u, fail)
}
pub fn main() {
    var u = BoxU { inner: Inner { b: bytes_new(1), s: \"s0\", tag: 5 }, b: bytes_new(2), s: \"u0\", n: 0 };
    var i = 0;
    while i < 4 {
        let r1 = forward_box(u, i % 2 == 0);
        let v1 = match r1 { Ok(v) => v, Err(_) => -1 };
        print(v1, u.n, bytes_len(u.b), widen(bytes_get(u.b, 1)), len(u.s), bytes_len(u.inner.b), u.inner.tag, len(u.inner.s));
        i = i + 1;
    }
}
",
    ),
    (
        "b2148_var_struct_owning_fields",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct InnerS { label: Str, opt: Option[Str], k: Int }
struct OuterS { inner: InnerS, name: Str, count: Int }
fn step_outer(o: var OuterS, reset: Bool, fail: Bool): Result[E, Int] {
    o.count = o.count + 1;
    o.name = \"step\";
    o.inner.label = \"nested_path\";
    o.inner.opt = Some(\"changed\");
    o.inner.k = o.inner.k + 2;
    if fail {
        let r: Result[E, Int] = Err(E::Bad);
        let x = r?;
        return Ok(x);
    }
    if reset {
        o = OuterS { inner: InnerS { label: \"fresh\", opt: None, k: 0 }, name: \"reset\", count: 10 };
    }
    Ok(o.count + o.inner.k)
}
fn fwd_outer(o: var OuterS, reset: Bool, fail: Bool): Result[E, Int] {
    step_outer(o, reset, fail)
}
pub fn main() {
    var o = OuterS { inner: InnerS { label: \"l0\", opt: Some(\"o0\"), k: 1 }, name: \"n0\", count: 0 };
    var i = 0;
    while i < 4 {
        let r = fwd_outer(o, i == 2, i % 2 == 1);
        let rv = match r { Ok(v) => v, Err(_) => -1 };
        let ol = match o.inner.opt { Some(s) => len(s), None => 0 };
        print(rv, o.count, len(o.name), len(o.inner.label), ol, o.inner.k);
        i = i + 1;
    }
}
",
    ),
    (
        "b2148_var_suspend_state_machine",
        "unique type Rec { b: Bytes, s: Str, n: Int }
struct PlainRec { s: Str, n: Int }
fn fill_bytes(b: var Bytes, tag: Int) with Suspend {
    bytes_push_be(b, 1, tag);
    yield();
    bytes_set(b, 0, 99);
}
fn step_rec(r: var Rec, p: var PlainRec) with Suspend {
    r.b = bytes_new(2);
    r.s = \"mid\";
    p.s = \"p_mid\";
    yield();
    var nb = bytes_new(4);
    bytes_set(nb, 0, 44);
    r.b = nb;
    r.s = \"done\";
    r.n = r.n + 10;
    p = PlainRec { s: \"p_done\", n: p.n + 5 };
}
pub fn main() with Suspend {
    var b = bytes_with_cap(2);
    bytes_push_be(b, 1, 7);
    fill_bytes(b, 10);
    var r = Rec { b: bytes_with_cap(2), s: \"start\", n: 1 };
    var p = PlainRec { s: \"p_start\", n: 2 };
    step_rec(r, p);
    print(bytes_len(b), widen(bytes_get(b, 0)), r.n, bytes_len(r.b), widen(bytes_get(r.b, 0)), r.s, p.s, p.n);
}
",
    ),
    (
        "b2148_var_option_result_recursive_node",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct Rec { s: Str, k: Int }
struct Node { v: Int, s: Str, next: Option[Node] }
fn sum_node(n: borrow Node): Int {
    let cur = n.v + len(n.s);
    match n.next {
        Some(nx) => cur + sum_node(nx),
        None => cur,
    }
}
fn swap_opt_str(o: var Option[Str], v: Option[Str]) {
    o = v;
}
fn swap_opt_rec(o: var Option[Rec], v: Option[Rec]) {
    o = v;
}
fn swap_res(r: var Result[E, Str], ok: Bool) {
    if ok {
        r = Ok(\"ok_str\");
    } else {
        r = Err(E::Bad);
    }
}
fn update_node(n: var Node, val: Int, wrap: Bool) {
    n.v = val;
    n.s = \"updated_node\";
    if wrap {
        n = Node { v: val + 10, s: \"head\", next: Some(Node { v: 1, s: \"tail\", next: None }) };
    } else {
        n.next = Some(Node { v: 2, s: \"branch\", next: None });
    }
}
pub fn main() {
    var os: Option[Str] = Some(\"init\");
    swap_opt_str(os, None);
    swap_opt_str(os, Some(\"after\"));
    var orec: Option[Rec] = None;
    swap_opt_rec(orec, Some(Rec { s: \"rec1\", k: 3 }));
    swap_opt_rec(orec, None);
    swap_opt_rec(orec, Some(Rec { s: \"rec2\", k: 9 }));
    var rs: Result[E, Str] = Err(E::Bad);
    swap_res(rs, true);
    swap_res(rs, false);
    swap_res(rs, true);
    var nd = Node { v: 1, s: \"a\", next: None };
    update_node(nd, 5, false);
    update_node(nd, 7, true);
    let os_len = match os { Some(s) => len(s), None => 0 };
    let orec_k = match orec { Some(rc) => rc.k + len(rc.s), None => 0 };
    let rs_len = match rs { Ok(s) => len(s), Err(_) => 0 };
    print(os_len, orec_k, rs_len, sum_node(nd));
}
",
    ),
    (
        "b2148_var_cell_bytes_borrow_reset",
        "unique type Slot { b: Cell[Bytes], n: Int }
fn reset_slot(s: borrow Slot, k: Int) {
    s.b.set(bytes_new(k));
}
fn len_slot(s: borrow Slot): Int {
    bytes_len(s.b.get())
}
pub fn main() {
    var total = 0;
    arena a {
        let s = Slot.new_in(a, n: 1);
        s.b.set(bytes_new(4));
        var i = 0;
        while i < 8 {
            reset_slot(s, i + 2);
            total = total + len_slot(s);
            i = i + 1;
        }
    }
    print(total);
}
",
    ),
];

#[test]
fn b2148_owning_var_parameters_match_the_ast_emitter_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2148");
    let mut failures = Vec::new();
    for (name, src) in B2148_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");

        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if i_code != Some(0) {
            failures.push(format!("{name}: interpreter failed ({i_code:?}): {}", i_err.lines().next().unwrap_or("")));
            continue;
        }

        // AST C parity (ASan/LSan/UBSan + CAIMAN_STATS=1 via `check()`).
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }
    eprintln!("B-2148 cases: {} programs, {} failed", B2148_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2148 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2150 (`--from-mir` stage 2, statics and constants): scalar, width-typed int, Float (plus non-finite float arithmetic), Bool, and Str
/// statics used from helpers, `if`/`while`/`match`, structs/enums/Option/Result/unique/Cell, and `with Suspend` / `spawn` functions.
const B2150_CASES: &[(&str, &str)] = &[
    (
        "b2150_scalar_and_width_statics",
        "static S_INT: Int = 100;
static S_NEG: Int = -42;
static S_ZERO: Int = 0;
static S_BIG_I: Int = 4611686018427387903;
static S_I8: Int8 = -128;
static S_U8: UInt8 = 255;
static S_I16: Int16 = -32768;
static S_U16: UInt16 = 65535;
static S_I32: Int32 = -100000;
static S_U32: UInt32 = 4000000000;
static S_I64: Int64 = -9223372036854775807;
static S_U64: UInt64 = 1000000000000;
static S_BT: Bool = true;
static S_BF: Bool = false;
static S_FLT: Float = -2.5;
static S_FNEG0: Float = -0.0;
static S_FBIG: Float = 1e300;
static S_FTINY: Float = 5e-324;

fn scale(x: Float): Float { x * S_FLT + 0.5 }
fn pick(n: Int): Int {
    if S_BT && !S_BF {
        match n {
            0 => S_ZERO,
            1 => S_INT,
            _ => S_NEG + n,
        }
    } else {
        0
    }
}
pub fn main() {
    print(S_INT, S_NEG, S_ZERO, S_BIG_I);
    print(widen(S_I8), widen(S_U8), widen(S_I16), widen(S_U16), widen(S_I32), widen(S_U32), S_I64, S_U64);
    print(S_BT, S_BF, S_FLT, S_FNEG0, S_FBIG, S_FTINY);
    print(scale(4.0), -S_FLT / 5.0, S_FLT < 0.0);
    print(1.0 / 0.0, -1.0 / 0.0, 0.0 / 0.0);
    var i = 0;
    var acc = 0;
    while i < 4 {
        acc = acc + pick(i);
        i = i + 1;
    }
    print(acc);
}
",
    ),
    (
        "b2150_str_static_ownership_containers",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct Pair { s: Str, n: Int }
enum Msg { Empty, Text(Str, Int), PairVal(Pair) }
unique type UBox { label: Str, n: Int }
unique type Holder { c: Cell[Str], n: Int }

static S_STR: Str = \"caiman_static\";
static S_ALT: Str = \"alt_text\";
static S_EMPTY: Str = \"\";
static S_ESC: Str = \"a\\nb\\\"\\\\\";
static S_N: Int = 7;

fn helper_str(flag: Bool): Str {
    if flag { S_STR } else { S_ALT }
}
fn make_opt(flag: Bool): Option[Str] {
    if flag { Some(S_STR) } else { None }
}
fn make_res(flag: Bool): Result[E, Str] {
    if flag { Ok(S_ESC) } else { Err(E::Bad) }
}
pub fn main() {
    print(S_STR, len(S_EMPTY), len(S_ESC), helper_str(true), helper_str(false));
    let p = Pair { s: S_STR, n: S_N };
    let m1 = Msg::Text(S_ALT, S_N);
    let m2 = Msg::PairVal(p);
    match m1 {
        Msg::Empty => print(\"empty\"),
        Msg::Text(t, n) => print(t, n),
        Msg::PairVal(_) => print(\"pair\"),
    }
    match m2 {
        Msg::PairVal(pv) => print(pv.s, pv.n),
        _ => print(\"other\"),
    }
    var ub = UBox { label: S_STR, n: S_N };
    var i = 0;
    while i < 3 {
        if i % 2 == 0 { ub.label = S_ALT; } else { ub.label = S_STR; }
        i = i + 1;
    }
    print(ub.label, ub.n);
    let o1 = make_opt(true);
    let o2 = make_opt(false);
    let r1 = make_res(true);
    let r2 = make_res(false);
    print(
        match o1 { Some(s) => len(s), None => -1 },
        match o2 { Some(s) => len(s), None => -1 },
        match r1 { Ok(s) => len(s), Err(_) => -1 },
        match r2 { Ok(s) => len(s), Err(_) => -1 }
    );
    arena a {
        let h = Holder.new_in(a, c: S_STR, n: S_N);
        print(h.c.get(), h.n);
        h.c.set(S_ESC);
        print(len(h.c.get()));
    }
}
",
    ),
    (
        "b2150_statics_in_suspend_and_spawn",
        "static S_BASE: Int = 10;
static S_MULT: Float = 1.5;
static S_FLAG: Bool = true;
static S_TAG: Str = \"worker_tag\";
static S_DONE: Str = \"done\";

fn susp_loop(iters: Int): Int with Suspend {
    var acc = S_BASE;
    let tag = S_TAG;
    var i = 0;
    while i < iters {
        yield();
        if S_FLAG {
            acc = acc + len(tag) + i;
        }
        i = i + 1;
    }
    acc
}

fn worker(ch: Channel[Str], done: Channel[Int]) with Suspend {
    let msg = recv(ch);
    yield();
    let extra = if S_FLAG { len(S_DONE) } else { 0 };
    discard send(done, len(msg) + S_BASE + extra);
}

pub fn main() with Spawn, Suspend {
    let r1 = susp_loop(3);
    let ch: Channel[Str] = channel(2, Block);
    let done: Channel[Int] = channel(1, Block);
    let h = spawn worker(ch, done);
    discard send(ch, S_TAG);
    let r2 = recv(done);
    h.join();
    print(r1, r2, S_MULT);
}
",
    ),
];

#[test]
fn b2150_statics_and_constants_agree_with_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2150");
    let mut failures = Vec::new();
    for (name, src) in B2150_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");

        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if i_code != Some(0) {
            failures.push(format!("{name}: interpreter failed ({i_code:?}): {}", i_err.lines().next().unwrap_or("")));
            continue;
        }

        // AST C parity (ASan/LSan/UBSan + CAIMAN_STATS=1 via `check()`).
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }
    eprintln!("B-2150 cases: {} programs, {} failed", B2150_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2150 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2156 (`--from-mir` stage 2, operators and misc): `Str` `+`/`==`/`!=` (plus `Int`/`Float` `<`/`<=`/`>`/`>=`), aggregate equality
/// (`==`/`!=` on `struct`, `unique type`, recursive `Node`, `enum`, `Option`, `Result`, `Bytes`, `Cell`), non-enum `Switch` (`match` on
/// `Int`, `Bool`, `Str`, `Float`, `struct`), `Payload` paths, and `StmtKind::Mutate` (`Bytes` mutators and `Vec` mutators).
const B2156_DIFF_CASES: &[(&str, &str)] = &[
    (
        "b2156_str_concat_and_eq",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct Named { label: Str, n: Int }
fn join_borrow(a: borrow Str, b: borrow Str): Str { a + \"-\" + b }
fn susp_str(s: Str): Str with Suspend {
    var acc = s;
    var i = 0;
    while i < 3 {
        yield();
        acc = acc + \"x\";
        i = i + 1;
    }
    acc
}
pub fn main() with Suspend {
    let a = \"hello\";
    let b = \"world\";
    let c = a + \" \" + b;
    let d = join_borrow(a, b);
    let empty = \"\";
    let e_cat = empty + a + empty;
    print(c, d, len(e_cat), e_cat == a, c == \"hello world\", c != \"other\", d == \"hello-world\", d != a);
    var s = \"s\";
    var i = 0;
    while i < 4 {
        s = s + \"a\";
        i = i + 1;
    }
    let su = susp_str(\"p\");
    print(s, s == \"saaaa\", s != \"saaa\", su, su == \"pxxx\");
    let o: Option[Str] = Some(a + \"!\");
    let r: Result[E, Str] = Ok(b + \"!\");
    let rec = Named { label: c + \"!\", n: 1 };
    print(o == Some(\"hello!\"), o != Some(\"no\"), r == Ok(\"world!\"), rec.label == \"hello world!\");
    let m = match d { \"nope\" => 1, \"hello-world\" => 2, _ => 3 };
    print(m, 1 < 2, 2 <= 2, 3 > 1, 3 >= 4, 1.5 < 2.5, 2.5 <= 2.5, 3.5 > 2.5, 1.5 >= 2.5);
}
",
    ),
    (
        "b2156_aggregate_equality",
        "enum E { Bad, Code(Int, Str) }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct Plain { a: Int, s: Str }
struct Outer { p: Plain, flag: Bool }
struct Node { v: Int, s: Str, next: Option[Node] }
unique type URec { b: Bytes, s: Str, n: Int }
unique type BoxCell { c: Cell[Int] }

fn mk_node(v: Int): Node {
    Node { v: v, s: \"n\", next: Some(Node { v: v + 1, s: \"tail\", next: None }) }
}
fn mk_opt_bytes(k: Int): Option[Bytes] {
    if k > 0 { Some(bytes_from_str(\"abc\")) } else { None }
}
fn susp_eq(o1: Option[Str], o2: Option[Str]): Bool with Suspend {
    yield();
    o1 == o2
}
fn cell_eq_check() {
    arena a {
        let c1 = BoxCell.new_in(a, c: 9);
        let c2 = BoxCell.new_in(a, c: 9);
        let c3 = BoxCell.new_in(a, c: 4);
        print(c1 == c2, c1 != c3);
    }
}
pub fn main() with Suspend {
    let p1 = Plain { a: 1, s: \"x\" + \"y\" };
    let p2 = Plain { a: 1, s: \"xy\" };
    let p3 = Plain { a: 2, s: \"xy\" };
    print(p1 == p2, p1 != p3, Outer { p: p1, flag: true } == Outer { p: p2, flag: true });

    let e1 = E::Code(7, \"a\" + \"b\");
    let e2 = E::Code(7, \"ab\");
    let e3 = E::Bad;
    print(e1 == e2, e1 != e3, e3 == E::Bad);

    let n1 = mk_node(10);
    let n2 = mk_node(10);
    let n3 = mk_node(20);
    print(n1 == n2, n1 != n3);
    let on1: Option[Node] = Some(mk_node(5));
    let on2: Option[Node] = Some(mk_node(5));
    let on3: Option[Node] = None;
    print(on1 == on2, on1 != on3, on3 == None);

    let oi1: Option[Int] = Some(42);
    let oi2: Option[Int] = Some(42);
    print(oi1 == oi2, oi1 != None);
    print(susp_eq(Some(\"a\" + \"b\"), Some(\"ab\")), susp_eq(Some(\"a\"), None));

    let r1: Result[E, Str] = Ok(\"o\" + \"k\");
    let r2: Result[E, Str] = Ok(\"ok\");
    let r3: Result[E, Str] = Err(E::Bad);
    print(r1 == r2, r1 != r3, r3 == Err(E::Bad));

    let b1 = bytes_from_str(\"hello\");
    let b2 = bytes_from_str(\"hello\");
    print(b1 == b2, b1 != bytes_from_str(\"world\"), bytes_from_str(\"ab\") == bytes_from_str(\"ab\"), slice(b1, 1, 3) == bytes_from_str(\"ell\"));
    print(mk_opt_bytes(1) == Some(bytes_from_str(\"abc\")), mk_opt_bytes(0) == None, mk_opt_bytes(1) != None);

    let u1 = URec { b: bytes_from_str(\"u\"), s: \"z\", n: 3 };
    let u2 = URec { b: bytes_from_str(\"u\"), s: \"z\", n: 3 };
    print(u1 == u2);
    cell_eq_check();
}
",
    ),
    (
        "b2156_non_enum_switch_and_payload_paths",
        "enum E { Bad }
impl Error for E { code: \"E_BAD\", retryable: false, personal: false }
struct P { x: Int, s: Str }
fn unwrap_add(r: Result[E, Int]): Result[E, Int] {
    let v = r?;
    Ok(v + 1)
}
fn susp_try(r: Result[E, Str]): Result[E, Int] with Suspend {
    yield();
    let s = r?;
    Ok(len(s))
}
pub fn main() with Suspend {
    let ki = 5;
    let kb = true;
    let ks = \"abc\" + \"d\";
    let kf = 2.5;
    let kp = P { x: 7, s: \"hi\" };
    let r1 = match ki { _ => 11 };
    let r2 = match ki { m => m + 1 };
    let r3 = match kb { _ => false };
    let r4 = match kb { b2 => !b2 };
    let r5 = match ks { _ => 1 };
    let r6 = match ks { s2 => len(s2 + \"!\") };
    let r7 = match kf { _ => 3.5 };
    let r8 = match kf { f2 => f2 + 1.0 };
    let r9 = match kp { p2 => p2.x + len(p2.s) };
    let r10 = match ki { 0 => 100, 5 => 200, _ => 300 };
    let r11 = match kb { true => 1, false => 2 };
    print(r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11);

    let o: Option[Int] = Some(10);
    if o is Some(v) && v > 5 { print(v); } else { print(0); }
    var wo: Option[Int] = Some(2);
    while wo is Some(wv) {
        print(wv);
        wo = if wv > 1 { Some(wv - 1) } else { None };
    }
    print(unwrap_add(Ok(4)), unwrap_add(Err(E::Bad)), susp_try(Ok(\"xyz\")), susp_try(Err(E::Bad)));
}
",
    ),
    (
        "b2156_bytes_and_vec_mutates",
        "struct Pair { a: Int, b: Int }
fn mut_bytes_all(b: var Bytes) with Suspend {
    bytes_set(b, 0, 65);
    bytes_put_i16(b, 1, -123);
    bytes_put_i32(b, 3, 456789);
    yield();
    bytes_put_i64(b, 7, -9876543210);
    bytes_put_be(b, 15, 2, 4660);
    let written = bytes_put_text_int(b, 17, 42);
    print(written, widen(bytes_get(b, 0)), bytes_get_i16(b, 1), bytes_get_i32(b, 3), bytes_get_i64(b, 7), bytes_get_be(b, 15, 2));
    var src = bytes_from_str(\"ZZ\");
    bytes_copy(b, 1, src, 0, 2);
    print(widen(bytes_get(b, 1)), widen(bytes_get(b, 2)));
    bytes_truncate(b, 4);
    print(bytes_len(b));
    bytes_push_be(b, 2, 1286);
    bytes_push_copy(b, src, 0, 2);
    print(bytes_len(b), bytes_get_be(b, 4, 2), widen(bytes_get(b, 6)));
    bytes_clear(b);
    print(bytes_len(b));
}
fn mut_vec_all(vi: var Vec[Int], vp: var Vec[Pair]) {
    vec_push(vi, 10);
    vec_push(vi, 20);
    vi[0] = 30;
    vec_swap(vi, 0, 1);
    print(vec_pop(vi));
    vec_clear(vi);
    vec_push(vp, Pair { a: 1, b: 2 });
    vp[0].b = 99;
    print(vec_pop(vp));
}
pub fn main() with Suspend {
    var b = bytes_new(24);
    mut_bytes_all(b);
    let ci: Channel[Vec[Int]] = channel(1, Block);
    let cp: Channel[Vec[Pair]] = channel(1, Block);
    match try_recv(ci) {
        Some(vi) => match try_recv(cp) {
            Some(vp) => { var mvi = vi; var mvp = vp; mut_vec_all(mvi, mvp); }
            None => print(\"vec_empty\"),
        }
        None => print(\"vec_empty\"),
    }
}
",
    ),
];

/// Checked overflow programs (non-trapping boundary cases and trapping `Neg`/`Add`/`Sub`/`Mul`/`Div`/`Rem` overflow):
/// interpreter and `--run-c --from-mir` must agree on exit code and stdout at both `-O0` and `-O2`.
const B2156_OVERFLOW_CASES: &[(&str, bool, &str)] = &[
    (
        "b2156_ovf_non_trapping",
        true,
        "fn neg_i64(x: Int): Int { -x }
fn neg_i8(x: Int8): Int8 { -x }
fn neg_i16(x: Int16): Int16 { -x }
fn neg_i32(x: Int32): Int32 { -x }
fn neg_f(x: Float): Float { -x }
pub fn main() {
    let a = neg_i64(-9223372036854775807);
    let b: Int8 = neg_i8(-127);
    let c: Int16 = neg_i16(-32767);
    let d: Int32 = neg_i32(-2147483647);
    let e = neg_f(0.0);
    let x8: Int8 = 100;
    let y8: Int8 = 27;
    let s8: Int8 = -100;
    let t8: Int8 = 28;
    let m8: Int8 = -128;
    print(a, widen(b), widen(c), widen(d), e);
    print(widen(x8 + y8), widen(s8 - t8), widen(m8 / 2), widen(m8 % 3));
}
",
    ),
    ("b2156_ovf_neg_i64_min", false, "pub fn main() { print(\"before\"); let x = -9223372036854775807 - 1; print(-x); }\n"),
    ("b2156_ovf_neg_i8_min", false, "pub fn main() { print(\"before\"); let x: Int8 = -128; print(widen(-x)); }\n"),
    ("b2156_ovf_neg_suspend", false, "fn f(x: Int): Int with Suspend { yield(); -x }\npub fn main() with Suspend { print(\"before\"); let x = -9223372036854775807 - 1; print(f(x)); }\n"),
    ("b2156_ovf_add_i8", false, "pub fn main() { print(\"before\"); let a: Int8 = 120; let b: Int8 = 10; print(widen(a + b)); }\n"),
    ("b2156_ovf_sub_u8", false, "pub fn main() { print(\"before\"); let a: UInt8 = 0; let b: UInt8 = 1; print(widen(a - b)); }\n"),
    ("b2156_ovf_mul_i8", false, "pub fn main() { print(\"before\"); let a: Int8 = 20; let b: Int8 = 10; print(widen(a * b)); }\n"),
    ("b2156_ovf_div_i8_min", false, "pub fn main() { print(\"before\"); let a: Int8 = -128; let b: Int8 = -1; print(widen(a / b)); }\n"),
    ("b2156_ovf_rem_i8_min", false, "pub fn main() { print(\"before\"); let a: Int8 = -128; let b: Int8 = -1; print(widen(a % b)); }\n"),
    ("b2156_ovf_div_zero", false, "pub fn main() { print(\"before\"); let a = 9; let b = 0; print(a / b); }\n"),
    ("b2156_ovf_rem_zero", false, "pub fn main() { print(\"before\"); let a = 9; let b = 0; print(a % b); }\n"),
];

#[test]
fn b2156_operators_switches_payloads_mutates_overflow_and_field_const() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2156");
    let mut failures = Vec::new();
    for (name, src) in B2156_DIFF_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");

        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if i_code != Some(0) {
            failures.push(format!("{name}: interpreter failed ({i_code:?}): {}", i_err.lines().next().unwrap_or("")));
            continue;
        }

        // AST C parity (ASan/LSan/UBSan + CAIMAN_STATS=1 via `check()`).
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    let run_c_scratch = scratch.join("run_c");
    let _ = fs::create_dir_all(&run_c_scratch);
    for (name, expect_ok, src) in B2156_OVERFLOW_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the overflow program");
        let (i_out, i_code, _) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        if *expect_ok {
            if i_code != Some(0) {
                failures.push(format!("{name}: expected interpreter exit 0, got {i_code:?}"));
                continue;
            }
        } else if i_code == Some(0) {
            failures.push(format!("{name}: expected interpreter trap (exit != 0), got 0"));
            continue;
        }
        for mir_opt in ["0", "1"] {
            for cflags in ["-O0", "-O2"] {
                let mut cmd = Command::new(BIN);
                cmd.arg("--run-c")
                    .arg("--from-mir")
                    .arg(&path)
                    .env("CAIMAN_MIR_OPT", mir_opt)
                    .env("CAIMAN_CFLAGS", cflags)
                    .env("CAIMAN_SCRATCH", &run_c_scratch);
                let (m_out, m_code, m_err) = run_text(&mut cmd, &format!("{name}: --run-c --from-mir (MIR-O{mir_opt}, {cflags})"));
                if m_code != i_code || m_out != i_out {
                    failures.push(format!(
                        "{name} (MIR-O{mir_opt}, {cflags}): exit {m_code:?} stdout {:?}, expected exit {i_code:?} stdout {:?} (stderr: {})",
                        String::from_utf8_lossy(&m_out),
                        String::from_utf8_lossy(&i_out),
                        m_err.trim()
                    ));
                }
            }
        }
    }

    eprintln!("B-2156 cases: {} diff + {} overflow programs, {} failed", B2156_DIFF_CASES.len(), B2156_OVERFLOW_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2156 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2147 (`--from-mir` stage 2, group resources and `on_unwind`): explicit `r.close()` (`Rvalue::Close`) on success and error
/// `Result` paths including owning fields (`Str`/`Bytes`), `with r = open()? { ... }` (`Rvalue::WithClose`) across all exits and
/// nested LIFO order, and `on_unwind` cleanup chains across `spawn`/`cancel`, `with Suspend` (`yield()`), and deadline abandon.
const B2147_CASES: &[(&str, &str)] = &[
    (
        "b2147_explicit_close_and_owning_fields",
        "enum AppError { Bad, Refused }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, label: Str, buf: Bytes, on_unwind(self) {
    print(\"unwound\", self.fd, self.label, bytes_len(self.buf));
    let Doc { fd, label, buf } = self;
} }

fn mk_doc(fd: Int, tag: Str): Doc {
    let b = bytes_from_str(tag);
    Doc { fd: fd, label: \"doc_\" + tag, buf: b }
}

fn close_checked(fd: Int, tag: Str): Result[AppError, Int] {
    let d = mk_doc(fd, tag);
    d.close()?;
    Ok(fd)
}

fn close_in_loop_and_try(): Result[AppError, Int] {
    var i = 0;
    var sum = 0;
    while i < 4 {
        i = i + 1;
        let d = mk_doc(i, \"loop\");
        if i == 2 {
            discard d.close();
            continue;
        }
        if i == 4 {
            d.close()?;
            break;
        }
        let r = d.close();
        match r {
            Ok(_) => { sum = sum + i; }
            Err(e) => { return Err(e); }
        }
    }
    let d_try = mk_doc(9, \"try\");
    d_try.close()?;
    let t = try {
        let e: Result[AppError, Int] = Err(AppError::Refused);
        let v = e?;
        Ok(v)
    };
    match t {
        Ok(v) => Ok(sum + v),
        Err(_) => Ok(sum + 100),
    }
}

fn close_across_suspend(fd: Int): Result[AppError, Int] with Suspend {
    let d = mk_doc(fd, \"susp\");
    yield();
    d.close()?;
    yield();
    Ok(fd * 10)
}

pub fn main() with Suspend {
    let d0 = mk_doc(1, \"ok\");
    print(d0.close());
    print(close_checked(2, \"chk\"));
    print(close_in_loop_and_try());
    print(close_across_suspend(3));
}
",
    ),
    (
        "b2147_with_close_exits_and_nested_lifo",
        "enum AppError { Bad, Worse }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, tag: Str, on_unwind(self) {
    print(\"unwound_doc\", self.fd, self.tag);
    discard self.close();
} }
resource type Inner closes AppError { id: Int, on_unwind(self) {
    print(\"unwound_inner\", self.id);
    discard self.close();
} }

fn open_doc(fd: Int, tag: Str): Result[AppError, Doc] {
    if fd < 0 { Err(AppError::Worse) } else { Ok(Doc { fd: fd, tag: tag }) }
}
fn open_inner(id: Int): Result[AppError, Inner] {
    Ok(Inner { id: id })
}
fn fail_if(cond: Bool): Result[AppError, Int] {
    if cond { Err(AppError::Worse) } else { Ok(5) }
}

fn normal_and_str(fd: Int): Result[AppError, Str] {
    with d = open_doc(fd, \"n\")? {
        Ok(\"v_\" + d.tag)
    }
}

fn early_returns(mode: Int): Result[AppError, Int] {
    with d = open_doc(10, \"ret\")? {
        if mode == 1 { return Ok(101); }
        if mode == 2 { return Err(AppError::Worse); }
        Ok(d.fd)
    }
}

fn question_and_try(fail: Bool): Result[AppError, Int] {
    let inner_res = try {
        with d = open_doc(20, \"try\")? {
            let k = fail_if(fail)?;
            Ok(d.fd + k)
        }
    };
    inner_res
}

fn loop_with_break_continue(): Result[AppError, Int] {
    var i = 0;
    var acc = 0;
    while i < 5 {
        i = i + 1;
        with d = open_doc(i, \"lp\")? {
            if d.fd == 2 { continue; }
            if d.fd == 4 { break; }
            acc = acc + i;
        }
    }
    Ok(acc)
}

fn manual_close_in_with(): Result[AppError, Int] {
    with d = open_doc(30, \"hand\")? {
        let fd = d.fd;
        discard d.close();
        Ok(fd + 7)
    }
}

fn nested_lifo(mode: Int): Result[AppError, Int] {
    with o = open_doc(100, \"outer\")? {
        with inn = open_inner(200)? {
            if mode == 1 { return Ok(o.fd + inn.id); }
            if mode == 2 { let k = fail_if(true)?; discard k; }
            Ok(o.fd + inn.id + 1)
        }
    }
}

fn nested_loop_break(): Result[AppError, Int] {
    var i = 0;
    while i < 3 {
        i = i + 1;
        with o = open_doc(i, \"no\")? {
            with inn = open_inner(i * 10)? {
                if i == 2 { break; }
            }
        }
    }
    Ok(i)
}

fn with_suspend(): Result[AppError, Int] with Suspend {
    with o = open_doc(7, \"ws\")? {
        yield();
        with inn = open_inner(8)? {
            yield();
            Ok(o.fd + inn.id)
        }
    }
}

pub fn main() with Suspend {
    print(normal_and_str(1));
    print(early_returns(0), early_returns(1), early_returns(2));
    print(question_and_try(false), question_and_try(true));
    print(loop_with_break_continue());
    print(manual_close_in_with());
    print(nested_lifo(0), nested_lifo(1), nested_lifo(2));
    print(nested_loop_break());
    print(with_suspend());
}
",
    ),
    (
        "b2147_on_unwind_spawn_cancel_suspend",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }

resource type Link closes AppError { fd: Int, on_unwind(self) deadline 50 {
    print(\"unwound_link\", self.fd);
    discard self.close();
} }

resource type TagRes closes AppError { fd: Int, note: Str, buf: Bytes, on_unwind(self) deadline 80 {
    var tmp = bytes_new(4);
    bytes_set(tmp, 0, 77);
    let msg = \"uw_\" + self.note;
    print(\"unwound_tag\", self.fd, msg, bytes_len(self.buf), widen(bytes_get(tmp, 0)));
    let TagRes { fd, note, buf } = self;
} }

fn mk_link(fd: Int): Result[AppError, Link] { Ok(Link { fd: fd }) }

fn with_sub(): Result[AppError, Int] with Suspend {
    with w = mk_link(60)? {
        yield();
        print(\"unreachable_sub\");
        Ok(w.fd)
    }
}

fn chain_worker(param_l: Link, ch: Channel[unique Link]): Int with Suspend {
    let sent_l = Link { fd: 10 };
    discard send(ch, sent_l);
    let a = Link { fd: 20 };
    let b = TagRes { fd: 30, note: \"n\" + \"1\", buf: bytes_from_str(\"abc\") };
    let opt: Option[Link] = Some(Link { fd: 40 });
    let res: Result[AppError, Link] = Ok(Link { fd: 50 });
    let sub = with_sub();
    print(\"unreachable\");
    discard a.close();
    let TagRes { fd, note, buf } = b;
    match opt { Some(l) => { discard l.close(); }, None => {} }
    match res { Ok(l) => { discard l.close(); }, Err(_) => {} }
    discard param_l.close();
    match sub { Ok(v) => v, Err(_) => -1 }
}

fn prestart_worker(l: Link): Int with Suspend {
    yield();
    let k = l.fd;
    discard l.close();
    k
}

pub fn main() with Spawn, Suspend {
    let ch: Channel[unique Link] = channel(1, Block);
    let h1 = spawn chain_worker(Link { fd: 1 }, ch);
    yield();
    cancel(h1);
    let moved_out = recv(ch);
    print(\"recv_moved\", moved_out.fd);
    discard moved_out.close();

    let h2 = spawn prestart_worker(Link { fd: 2 });
    cancel(h2);
    yield();
    yield();
    print(\"done\");
}
",
    ),
    (
        "b2147_on_unwind_deadline_abandon",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }

resource type ShortDl closes AppError { fd: Int, buf: Bytes, on_unwind(self) deadline 12 {
    var tmp = bytes_new(16);
    bytes_set(tmp, 0, 5);
    var i = 0;
    while i < 20 {
        i = i + 1;
    }
    print(\"never_short\", self.fd, widen(bytes_get(tmp, 0)));
    let ShortDl { fd, buf } = self;
} }

resource type CleanTail closes AppError { fd: Int, on_unwind(self) deadline 40 {
    print(\"clean_tail\", self.fd);
    discard self.close();
} }

fn worker(): Int with Suspend {
    let outer = CleanTail { fd: 99 };
    let inner = ShortDl { fd: 11, buf: bytes_from_str(\"xyz\") };
    yield();
    print(\"not_reached\");
    let ShortDl { fd, buf } = inner;
    discard outer.close();
    0
}

pub fn main() with Spawn, Suspend {
    let h = spawn worker();
    yield();
    cancel(h);
    yield();
    yield();
    print(\"after_abandon\");
}
",
    ),
];

/// Cases also checked under `CAIMAN_CLOSE_FAIL=Doc` and `CAIMAN_CLOSE_TRACE=1` to cover `Result` error paths of `close()` and `WithClose`.
const B2147_CLOSE_HOOK_CASES: &[&str] = &[
    "b2147_explicit_close_and_owning_fields",
    "b2147_with_close_exits_and_nested_lifo",
];

#[test]
fn b2147_resources_close_with_and_unwind_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2147");
    let mut failures = Vec::new();
    for (name, src) in B2147_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");

        // Verify interpreter and AST C (-O0 ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on) pass and match first.
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_TRACE", "on").arg(&path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());

        let (i_out, i_plain_code, i_plain_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(&path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(ast_san_run.0, i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        let _ = fs::remove_file(&ast_san_c);

        // AST C vs MIR-O0 / MIR-O1 C parity (ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on via `check()`).
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    // Close-error and LIFO close-trace hook checks (`CAIMAN_CLOSE_FAIL=Doc`, `CAIMAN_CLOSE_TRACE=1`).
    for &name in B2147_CLOSE_HOOK_CASES {
        let path = scratch.join(format!("{name}.cm"));
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_CLOSE_FAIL", "Doc").env("CAIMAN_CLOSE_TRACE", "1").arg(&path);
        let (i_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (close hook)"));
        assert_eq!(i_code, Some(0), "{name} (close hook): interpreter failed: {}", i_err.trim());
        let i_closes: Vec<&str> = i_err.lines().filter(|l| l.starts_with("close ")).collect();

        let ast_c = scratch.join(format!("{name}_hook_ast.c"));
        let mut ast_em = Command::new(BIN);
        ast_em.env("CAIMAN_CLOSE_FAIL", "Doc").env("CAIMAN_CLOSE_TRACE", "1").arg("--emit-c").arg(&path).arg("-o").arg(&ast_c);
        let ast_o = common::output_within(&mut ast_em, common::scaled(EMIT_LIMIT_SECS), &format!("{name}: AST emit (close hook)")).expect("ast emit");
        assert!(ast_o.status.success(), "{name} (close hook): AST emit failed");
        let ast_bin = scratch.join(format!("{name}_hook_ast"));
        let ast_cc = cc_cmd().arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast hook");
        assert!(ast_cc.status.success(), "{name} (close hook): gcc AST failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: AST -O0 (close hook)"));
        assert_eq!(a_code, Some(0), "{name} (close hook): AST -O0 failed: {a_err}");
        assert_eq!(a_out, i_out, "{name} (close hook): AST -O0 stdout differs from interpreter");
        let a_closes: Vec<&str> = a_err.lines().filter(|l| l.starts_with("close ")).collect();
        assert_eq!(a_closes, i_closes, "{name} (close hook): AST close trace differs from interpreter");
        assert!(
            !a_err.contains("runtime error: ") && !a_err.contains("AddressSanitizer") && !a_err.contains("LeakSanitizer"),
            "{name} (close hook): AST sanitizer report: {a_err}"
        );
        let ast_live = parse_stats_counts(&a_err)[2].expect("ast hook live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_hook_m{opt}.c"));
            let mut mir_em = Command::new(BIN);
            mir_em.env("CAIMAN_CLOSE_FAIL", "Doc").env("CAIMAN_CLOSE_TRACE", "1").env("CAIMAN_MIR_OPT", opt).arg("--emit-c").arg("--from-mir").arg(&path).arg("-o").arg(&c);
            let o = common::output_within(&mut mir_em, common::scaled(EMIT_LIMIT_SECS), &format!("{name}: MIR-O{opt} emit (close hook)")).expect("mir emit");
            if o.status.code() != Some(0) {
                let forms = refused_forms(&String::from_utf8_lossy(&o.stderr));
                failures.push(format!("{name} (close hook, MIR-O{opt}): refused ({})", if forms.is_empty() { String::from_utf8_lossy(&o.stderr).trim().to_string() } else { forms.join(", ") }));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_hook_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            let g = common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} (close hook)")).expect("gcc mir hook");
            if !g.status.success() {
                failures.push(format!("{name} (close hook, MIR-O{opt}): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                let _ = fs::remove_file(&c);
                continue;
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O0 (close hook)"));
            let m_closes: Vec<&str> = err.lines().filter(|l| l.starts_with("close ")).collect();
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") {
                failures.push(format!("{name} (close hook, MIR-O{opt}): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) || m_closes != i_closes {
                failures.push(format!("{name} (close hook, MIR-O{opt}): output/close-trace mismatch"));
            } else if let Some(live) = counts[2] {
                if live > ast_live {
                    failures.push(format!("{name} (close hook, MIR-O{opt}): leaked {} block(s) (live={live}, ast_live={ast_live})", live - ast_live));
                } else {
                    eprintln!("  PASS {name} (close hook, MIR-O{opt}): closes={} live={live} (ast {ast_live})", m_closes.len());
                }
            } else {
                failures.push(format!("{name} (close hook, MIR-O{opt}): missing stats line: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    eprintln!("B-2147 cases: {} programs + {} close-hook checks, {} failed", B2147_CASES.len(), B2147_CLOSE_HOOK_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2147 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2157 (`--from-mir` stage 2, group arenas in frames and text charges):
/// - `rvalue:NewArena:frame`: unbudgeted and budgeted `arena` inside `with Suspend` state machines (`spawn`, `yield()`,
///   normal exit, `?`/early return, nested arenas, and `cancel(h)` while the frame arena is live) and `on_unwind` deadline abandon.
/// - `rvalue:ArenaCharge:text`: `new_in` (`R-REG-6`) of records holding `Str`, `Bytes`, counted records (`cs_named_kind`,
///   `Option[Str]`, `Result[IoError, Str]`, counted enum), exact-fit boundaries, and `Cell` fields (`Cell[Bytes]`, `Cell[Str]`,
///   `Cell[Int]`) inside such records.
const B2157_CASES: &[(&str, &str)] = &[
    (
        "b2157_frame_arenas_suspend_and_cancel",
        "enum AppError { Fail }
impl Error for AppError { code: \"E_FAIL\", retryable: false, personal: false }
struct Boxed { k: Int, label: Str }
unique type FrameText { k: Int, label: Str, buf: Bytes }

fn normal_worker(n: Int): Int with Suspend {
    let r1 = arena a {
        let b = Boxed.new_in(a, k: n, label: \"ok\");
        yield();
        b.k + len(b.label)
    };
    let r2 = arena b budget 256 {
        let x = Boxed.new_in(b, k: 10, label: \"bud\");
        yield();
        arena c budget 128 {
            let y = Boxed.new_in(c, k: 2, label: \"in\");
            yield();
            x.k + len(x.label) + y.k + len(y.label)
        }
    };
    r1 + r2
}

fn early_ret_worker(flag: Bool): Result[AppError, Int] with Suspend {
    arena a budget 256 {
        let b = Boxed.new_in(a, k: 7, label: \"early\");
        yield();
        if flag {
            return Err(AppError::Fail);
        }
        let res: Result[AppError, Int] = if b.k > 5 { Err(AppError::Fail) } else { Ok(1) };
        let v = res?;
        Ok(v)
    }
}

fn cancel_worker(ch: Channel[Int]): Int with Suspend {
    arena a budget 256 {
        let b = FrameText.new_in(a, k: 42, label: \"live_\" + \"1\", buf: bytes_from_str(\"xyz\"));
        discard send(ch, len(b.label) + bytes_len(b.buf));
        yield();
        yield();
        b.k
    }
}

fn cancel_unbudgeted(ch: Channel[Int]): Int with Suspend {
    arena a {
        let b = Boxed.new_in(a, k: 9, label: \"unb\");
        discard send(ch, b.k);
        yield();
        b.k
    }
}

pub fn main() with Spawn, Suspend {
    let h1 = spawn normal_worker(5);
    print(\"normal\", h1.join());
    print(\"early_t\", early_ret_worker(true));
    print(\"early_f\", early_ret_worker(false));
    var i = 0;
    var acc = 0;
    while i < 20 {
        let ch: Channel[Int] = channel(1, Block);
        let h = spawn cancel_worker(ch);
        acc = acc + recv(ch);
        cancel(h);
        yield();
        let ch2: Channel[Int] = channel(1, Block);
        let h2 = spawn cancel_unbudgeted(ch2);
        acc = acc + recv(ch2);
        cancel(h2);
        yield();
        i = i + 1;
    }
    print(\"cancelled\", acc);
}
",
    ),
    (
        "b2157_frame_arena_unwind_abandon",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }
resource type Guard closes AppError { fd: Int, on_unwind(self) deadline 10 {
    arena a budget 100 {
        let x = self.fd + 1;
        let y = x + 1;
        let z = y + 1;
        print(\"unwound\", z);
    }
    discard self.close();
} }
fn holder(c: Channel[Int]) with Suspend {
    let g = Guard { fd: 3 };
    let k = recv(c);
    print(\"unreachable\", k);
    discard g.close();
}
pub fn main() with Spawn, Suspend {
    var i = 0;
    while i < 10 {
        let c: Channel[Int] = channel(1, Block);
        let h = spawn holder(c);
        yield();
        cancel(h);
        yield();
        i = i + 1;
    }
    print(\"done\", i);
}
",
    ),
    (
        "b2157_new_in_text_charges_and_cells",
        "struct Inner { s: Str, k: Int }
enum Tok { Word(Str), Num(Int) }
unique type TextRec { x: Int, label: Str, buf: Bytes }
unique type BytesRec { k: Int, buf: Bytes }
struct StrRec { s: Str, k: Int }
struct CountedRec { inn: Inner, opt: Option[Str], res: Result[IoError, Str], tok: Tok }
unique type CellText { c: Cell[Bytes], empty_c: Cell[Bytes], cs: Cell[Int], c_str: Cell[Str], label: Str }

fn mk_str(tag: Str): Str { \"v_\" + tag }

fn worker_cell_text(ch: Channel[Int]): Int with Suspend {
    arena a budget 256 {
        let ct = CellText.new_in(a, c: bytes_from_str(\"abc\"), c_str: mk_str(\"7\"), label: \"w_\" + \"1\");
        ct.empty_c.set(bytes_from_str(\"de\"));
        ct.cs.set(5);
        discard send(ch, bytes_len(ct.c.get()) + bytes_len(ct.empty_c.get()) + ct.cs.get());
        yield();
        ct.c.set(bytes_from_str(\"replaced\"));
        ct.c_str.set(mk_str(\"8\"));
        len(ct.label) + len(ct.c_str.get())
    }
}

pub fn main() with Spawn, Suspend {
    arena a budget 64 {
        let r = TextRec.new_in(a, x: 1, label: \"abc\", buf: bytes_from_str(\"hello\"));
        print(\"exact64\", r.x, r.label, bytes_len(r.buf));
    }
    arena a2 budget 72 {
        let r = TextRec.new_in(a2, x: 2, label: \"abcd\", buf: bytes_from_str(\"hello\"));
        print(\"exact72\", r.x, r.label, bytes_len(r.buf));
    }
    arena a3 budget 48 {
        let s = StrRec.new_in(a3, s: \"abc\", k: 9);
        print(\"exact48_str\", s.s, s.k);
    }
    arena a4 budget 48 {
        let b = BytesRec.new_in(a4, k: 11, buf: bytes_from_str(\"hello\"));
        print(\"exact48_bytes\", b.k, bytes_len(b.buf));
    }
    arena a5 budget 128 {
        let ct0 = CellText.new_in(a5, c: bytes_from_str(\"xy\"), c_str: \"p\", label: \"ab\");
        print(\"exact128_cell\", bytes_len(ct0.c.get()), ct0.c_str.get(), ct0.label);
    }
    arena b budget 512 {
        let i1 = Inner { s: mk_str(\"1\"), k: 10 };
        let cr = CountedRec.new_in(
            b,
            inn: i1,
            opt: Some(mk_str(\"2\")),
            res: Ok(mk_str(\"3\")),
            tok: Tok::Word(mk_str(\"4\"))
        );
        let tok_len = match cr.tok { Tok::Word(w) => len(w), Tok::Num(n) => n };
        print(\"counted\", cr.inn.s, cr.inn.k, cr.opt, cr.res, tok_len);
        let ct = CellText.new_in(b, c: bytes_from_str(\"xy\"), c_str: mk_str(\"5\"), label: \"lab\");
        ct.cs.set(99);
        ct.c.set(bytes_from_str(\"zzzz\"));
        print(\"cell\", bytes_len(ct.c.get()), ct.cs.get(), ct.c_str.get(), ct.label);
    }
    let ch1: Channel[Int] = channel(1, Block);
    let h1 = spawn worker_cell_text(ch1);
    let got1 = recv(ch1);
    print(\"join_ct\", got1, h1.join());

    let ch2: Channel[Int] = channel(1, Block);
    let h2 = spawn worker_cell_text(ch2);
    let got2 = recv(ch2);
    cancel(h2);
    yield();
    print(\"cancel_ct\", got2);
}
",
    ),
];

/// Exact R-REG-6 budget exhaustion cases for `new_in` with `Str`, `Bytes`, alignment rounding, and `Cell` fields:
/// interpreter, AST `--run-c`, and `--run-c --from-mir` (MIR-O0/MIR-O1, `-O0`/`-O2`) must all trap with the same exit
/// status, stdout, and `arena budget exceeded` message.
const B2157_TRAP_CASES: &[(&str, &str, &str)] = &[
    (
        "b2157_trap_text_bytes_63",
        "help: raise the budget to at least 64 bytes",
        "unique type TextRec { x: Int, label: Str, buf: Bytes }
pub fn main() {
    print(\"before\");
    arena a budget 63 {
        let r = TextRec.new_in(a, x: 1, label: \"abc\", buf: bytes_from_str(\"hello\"));
        print(\"after\", r.x);
    }
}
",
    ),
    (
        "b2157_trap_round_71",
        "help: raise the budget to at least 72 bytes",
        "unique type TextRec { x: Int, label: Str, buf: Bytes }
pub fn main() {
    print(\"before\");
    arena a budget 71 {
        let r = TextRec.new_in(a, x: 1, label: \"abcd\", buf: bytes_from_str(\"hello\"));
        print(\"after\", r.x);
    }
}
",
    ),
    (
        "b2157_trap_str_only_47",
        "help: raise the budget to at least 48 bytes",
        "struct StrRec { s: Str, k: Int }
pub fn main() {
    print(\"before\");
    arena a budget 47 {
        let r = StrRec.new_in(a, s: \"abc\", k: 1);
        print(\"after\", r.k);
    }
}
",
    ),
    (
        "b2157_trap_bytes_only_47",
        "help: raise the budget to at least 48 bytes",
        "unique type BytesRec { k: Int, buf: Bytes }
pub fn main() {
    print(\"before\");
    arena a budget 47 {
        let r = BytesRec.new_in(a, k: 1, buf: bytes_from_str(\"hello\"));
        print(\"after\", r.k);
    }
}
",
    ),
    (
        "b2157_trap_cell_text_63",
        "help: raise the budget to at least 64 bytes",
        "unique type CellText { c: Cell[Bytes], label: Str }
pub fn main() {
    print(\"before\");
    arena a budget 63 {
        let ct = CellText.new_in(a, c: bytes_from_str(\"xy\"), label: \"ab\");
        print(\"after\", ct.label);
    }
}
",
    ),
];

#[test]
fn b2157_frame_arenas_and_text_charges_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2157");
    let mut failures = Vec::new();
    for (name, src) in B2157_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the program");

        // Verify interpreter and AST C (-O0 ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on) pass and match first.
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_TRACE", "on").arg(&path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());

        let (i_out, i_plain_code, i_plain_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(&path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(ast_san_run.0, i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        let _ = fs::remove_file(&ast_san_c);

        // AST C vs MIR-O0 / MIR-O1 C parity (ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on via `check()`).
        match check(&path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(&path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(&path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    let run_c_scratch = scratch.join("run_c");
    let _ = fs::create_dir_all(&run_c_scratch);
    for (name, expected_help, src) in B2157_TRAP_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write the budget trap program");
        let (i_out, i_code, i_err) = run_text(Command::new(BIN).arg(&path), &format!("{name}: interpreter"));
        assert_ne!(i_code, Some(0), "{name}: expected interpreter budget trap (exit != 0), got 0");
        assert!(i_err.contains("arena budget exceeded") && i_err.contains(expected_help), "{name}: interpreter stderr missing {expected_help}: {i_err}");

        let mut ast_cmd = Command::new(BIN);
        ast_cmd.arg("--run-c").arg(&path).env("CAIMAN_SCRATCH", &run_c_scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_cmd, &format!("{name}: --run-c AST"));
        assert_eq!(a_code, i_code, "{name}: AST --run-c exit {a_code:?}, expected {i_code:?} (stderr: {a_err})");
        assert_eq!(a_out, i_out, "{name}: AST --run-c stdout differs from interpreter");
        assert!(a_err.contains("arena budget exceeded") && a_err.contains(expected_help), "{name}: AST --run-c stderr missing {expected_help}: {a_err}");

        for mir_opt in ["0", "1"] {
            for cflags in ["-O0", "-O2"] {
                let mut cmd = Command::new(BIN);
                cmd.arg("--run-c")
                    .arg("--from-mir")
                    .arg(&path)
                    .env("CAIMAN_MIR_OPT", mir_opt)
                    .env("CAIMAN_CFLAGS", cflags)
                    .env("CAIMAN_SCRATCH", &run_c_scratch);
                let (m_out, m_code, m_err) = run_text(&mut cmd, &format!("{name}: --run-c --from-mir (MIR-O{mir_opt}, {cflags})"));
                if m_code != i_code || m_out != i_out || !m_err.contains("arena budget exceeded") || !m_err.contains(expected_help) {
                    failures.push(format!(
                        "{name} (MIR-O{mir_opt}, {cflags}): exit {m_code:?} stdout {:?} stderr {:?}, expected exit {i_code:?} stdout {:?} and {expected_help}",
                        String::from_utf8_lossy(&m_out),
                        m_err.trim(),
                        String::from_utf8_lossy(&i_out)
                    ));
                }
            }
        }
    }

    eprintln!("B-2157 cases: {} diff + {} budget-trap programs, {} failed", B2157_CASES.len(), B2157_TRAP_CASES.len(), failures.len());
    assert!(failures.is_empty(), "B-2157 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2149 (`--from-mir` stage 2, group `Decode`):
/// - `rvalue:Decode` (`decode[T](raw)`) and `builtin:raw_input` (`raw_input(s)`) match AST C and interpreter semantics
///   across `Int`, `Int8`/`Int16`/`Int32`/`Int64`, `UInt8`/`UInt16`/`UInt32`/`UInt64`, `Float`, `Bool`, and `Str` fields.
/// - Valid boundaries, field-order independence, first-pair-wins, skipped pieces without `=`, `DecodeError::Missing` and
///   `DecodeError::Malformed` paths, ownership/RC cleanup of decoded `Str` fields and `Bytes` buffers, and `with Suspend` /
///   loops / `?` propagation / `cancel`.
const B2149_CASES: &[(&str, &str)] = &[
    (
        "b2149_decode_widths_and_types",
        "struct AllTypes {
    i: Int,
    i8: Int8,
    i16: Int16,
    i32: Int32,
    i64: Int64,
    u8: UInt8,
    u16: UInt16,
    u32: UInt32,
    u64: UInt64,
    f: Float,
    b: Bool,
    s: Str,
}

fn dec(s: Str): Result[DecodeError, AllTypes] {
    decode[AllTypes](raw_input(s))
}

pub fn main() {
    let base = \"i=-42;i8=-128;i16=-32768;i32=-2147483648;i64=-9223372036854775808;u8=255;u16=65535;u32=4294967295;u64=18446744073709551615;f=2.5;b=true;s=hi=there\";
    match dec(base) {
        Ok(v) => print(v.i, v.i8, v.i16, v.i32, v.i64, v.u8, v.u16, v.u32, v.u64, v.f, v.b, v.s),
        Err(e) => print(e),
    }
    let reordered = \"s=héllo;b=false;f=-0.0;u64=0;u32=-0;u16=+0;u8=0;i64=9223372036854775807;i32=2147483647;i16=32767;i8=127;i=+99;junk_no_eq;s=ignored;\";
    match dec(reordered) {
        Ok(v) => print(v.i, v.i8, v.i16, v.i32, v.i64, v.u8, v.u16, v.u32, v.u64, v.f, v.b, v.s),
        Err(e) => print(e),
    }
    let long_f = \"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000005;b=false;s=\";
    match dec(long_f) {
        Ok(v) => print(v.f, len(v.s)),
        Err(e) => print(e),
    }
    print(
        dec(\"\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true\"),
        dec(\"ii=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=128;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=-129;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=32768;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=2147483648;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=9223372036854775808;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=-9223372036854775809;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=-1;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=256;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=65536;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=4294967296;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=18446744073709551616;f=1.0;b=true;s=x\"),
        dec(\"i=99999999999999999999999999999999999999999999999999;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=+;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i= 1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=01;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=+1;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=inf;b=true;s=x\"),
        dec(\"i=1;i8=0;i16=0;i32=0;i64=0;u8=0;u16=0;u32=0;u64=0;f=1.0;b=yes;s=x\")
    );
}
",
    ),
    (
        "b2149_decode_str_rc_and_bytes_cleanup",
        "struct Pair { a: Str, b: Str, n: UInt8 }

fn make_and_decode(tag: Str): Result[DecodeError, Pair] {
    let raw = raw_input(\"a=\" + tag + \";b=mid_\" + tag + \";n=7\");
    decode[Pair](raw)
}

fn step_bytes(tag: Str): Result[DecodeError, Int] {
    let p = make_and_decode(tag)?;
    let buf: Bytes = bytes_from_str(p.a + \":\" + p.b);
    let n = bytes_len(buf) + widen(p.n);
    Ok(n)
}

pub fn main() {
    var i = 0;
    var acc = 0;
    while i < 50 {
        let s = if i % 2 == 0 { \"even\" + \"_v\" } else { \"odd\" + \"_w\" };
        match make_and_decode(s) {
            Ok(p) => {
                let x = p.a + \"!\" + p.b;
                acc = acc + len(x) + widen(p.n);
            },
            Err(_) => { acc = acc - 1000; },
        }
        match step_bytes(s) {
            Ok(k) => { acc = acc + k; },
            Err(_) => { acc = acc - 1000; },
        }
        discard make_and_decode(\"unused_\" + s);
        i = i + 1;
    }
    let bad_try = step_bytes(\"bad;n=999\");
    print(acc, bad_try);
}
",
    ),
    (
        "b2149_decode_suspend_try_loops_cancel",
        "struct Msg { tag: Str, seq: Int, flag: Bool }

fn decode_try(s: Str): Result[DecodeError, Int] with Suspend {
    yield();
    let m = decode[Msg](raw_input(s))?;
    yield();
    let joined = m.tag + \"_ok\";
    Ok(len(joined) + m.seq + (if m.flag { 1 } else { 0 }))
}

fn worker(ch: Channel[Int], payload: Str): Int with Suspend {
    let r = decode[Msg](raw_input(\"tag=\" + payload + \";seq=11;flag=true\"));
    yield();
    match r {
        Ok(m) => {
            discard send(ch, len(m.tag) + m.seq);
            yield();
            len(m.tag + \"!\") + m.seq
        },
        Err(_) => {
            discard send(ch, -1);
            -1
        },
    }
}

pub fn main() with Spawn, Suspend {
    var i = 0;
    var sum = 0;
    while i < 10 {
        let r1 = decode_try(\"tag=k\" + (if i % 2 == 0 { \"0\" } else { \"1\" }) + \";seq=5;flag=true\");
        match r1 {
            Ok(v) => { sum = sum + v; },
            Err(_) => { sum = sum - 100; },
        }
        i = i + 1;
    }
    print(\"ok\", sum, decode_try(\"tag=a;seq=bad;flag=true\"), decode_try(\"tag=a\"));

    let ch1: Channel[Int] = channel(1, Block);
    let h1 = spawn worker(ch1, \"live_\" + \"1\");
    let got1 = recv(ch1);
    print(\"join\", got1, h1.join());

    let ch2: Channel[Int] = channel(1, Block);
    let h2 = spawn worker(ch2, \"cancel_\" + \"2\");
    let got2 = recv(ch2);
    cancel(h2);
    yield();
    print(\"cancel\", got2);
}
",
    ),
];

#[test]
fn b2149_decode_matches_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2149");
    let mut cases: Vec<(String, PathBuf)> = Vec::new();
    for (name, src) in B2149_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2149 case");
        cases.push(((*name).to_string(), path));
    }
    for corpus in [
        "tests/float_static_decode/decode_malformed.cm",
        "tests/float_static_decode/decode_round_trip.cm",
        "tests/programs/decode_edges.cm",
        "tests/programs/decode_int8_in_range.cm",
        "tests/programs/decode_int8_out_of_range.cm",
        "tests/programs/decode_uint8_negative.cm",
        "tests/programs/der_7_ok_raw_input_is_decoded_to_a_typed_value.cm",
        "tests/programs/rule_tests_der_7_ok_raw_input_is_decoded_to_a_typed_value.cm",
    ] {
        let path = manifest_dir().join(corpus);
        let name = path.file_stem().expect("stem").to_string_lossy().to_string();
        cases.push((name, path));
    }

    let mut failures = Vec::new();
    for (name, path) in &cases {
        // Verify interpreter and AST C (-O0 ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on) pass and match first.
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_TRACE", "on").arg(path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());

        let (i_out, i_plain_code, i_plain_err) = run_text(Command::new(BIN).arg(path), &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(ast_san_run.0, i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        let _ = fs::remove_file(&ast_san_c);

        // AST C vs MIR-O0 / MIR-O1 C parity (ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on via `check()`).
        match check(path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    eprintln!("B-2149 cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "B-2149 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2151 (`--from-mir` stage 2, group `spawn` and tail calls):
/// - `spawn` of a plain function (no `with Suspend`), returning scalar, `Str`, `Bytes`, `Option`, `Result`, taking owned
///   args (and copied/borrowed inputs from the caller), `join`, `cancel`, and detached/unjoined handles, plus a plain function
///   both spawned and called directly.
/// - Self-tail recursion (`tc_top`) with deep recursion (50,000+ iterations), argument swap/rotation, nested `if`/`match`/
///   explicit `return`, `Str` parameters (`tco` slot ownership/no-leak), `borrow Bytes`/`borrow Str` forwarding, `var` and
///   owned-`Bytes` non-tail exclusions (`tce_7`/`tce_9` style), and `on_unwind` deadline tick parity (`tc_owed`).
/// - Mutual tail recursion (`musttail`) across 2- and 3-function cycles, mixed self + mutual tail call in the same function
///   (`self_musttail`), plain loop helper reachable from a `musttail` function (`loop_reached` / `noinline`), and mixed
///   non-tail + `musttail` (`tce_17` style), compiled and run under both `gcc` and `clang` at `-O0` and `-O2`.
const B2151_CASES: &[(&str, &str)] = &[
    (
        "b2151_spawn_plain_shapes",
        "enum MyErr { Bad(Str) }
impl Error for MyErr { code: \"E_MY\", retryable: false, personal: false }
unique type Pair { tag: Str, buf: Bytes }
struct TagInfo { label: Str, count: Int }

fn sp_scalar(a: Int, b: Int): Int { a + b }
fn sp_bool(x: Int): Bool { x % 2 == 0 }
fn sp_str(s: Str, k: Str): Str { s + \":\" + k }
fn sp_bytes(b: Bytes, n: Int): Bytes {
    var out = bytes_with_cap(bytes_len(b) + 4);
    bytes_push_copy(out, b, 0, bytes_len(b));
    bytes_push_be(out, 4, n);
    out
}
fn sp_opt(x: Int): Option[Str] {
    if x > 0 { Some(\"ok_\" + \"v\") } else { None }
}
fn sp_res(x: Int): Result[MyErr, Bytes] {
    if x > 0 { Ok(bytes_from_str(\"res_ok\")) } else { Err(MyErr::Bad(\"err_\" + \"x\")) }
}
fn sp_pair(p: Pair): Int { len(p.tag) + bytes_len(p.buf) }
fn sp_info(t: TagInfo): Str { t.label + \"#tag\" }
fn sp_shared(x: Int): Int { x * 3 + 1 }
fn plain_caller(x: Int): Int { sp_shared(x) + 2 }

fn spawn_from_borrow(s: borrow Str): Handle[Str] with Spawn {
    let owned_s = s + \"!\";
    let h = spawn sp_str(owned_s, \"from_borrow\");
    h
}

pub fn main() with Spawn, Suspend {
    let h1 = spawn sp_scalar(19, 23);
    let h2 = spawn sp_bool(7);
    let s1 = \"hi\" + \"_a\";
    let s2 = \"yo\" + \"_b\";
    let h3 = spawn sp_str(s1, s2);
    let b1 = bytes_from_str(\"abc\");
    let h4 = spawn sp_bytes(b1, 7);
    let h5 = spawn sp_opt(1);
    let h6 = spawn sp_opt(0);
    let h7 = spawn sp_res(1);
    let h8 = spawn sp_res(0);
    let h9 = spawn sp_pair(Pair { tag: \"p\" + \"1\", buf: bytes_from_str(\"data\") });
    let h10 = spawn_from_borrow(\"arg_\" + \"b\");
    let h11 = spawn sp_shared(10);
    let h12 = spawn sp_info(TagInfo { label: \"tag_\" + \"k\", count: 5 });

    print(h1.join(), h2.join(), h3.join(), bytes_len(h4.join()), h5.join(), h6.join());
    match h7.join() {
        Ok(b) => print(\"ok\", bytes_len(b)),
        Err(e) => print(\"err\", e),
    }
    match h8.join() {
        Ok(b) => print(\"ok\", bytes_len(b)),
        Err(e) => print(\"err\", e),
    }
    print(h9.join(), h10.join(), h11.join(), plain_caller(10), h12.join());

    let h_det1 = spawn sp_bytes(bytes_from_str(\"detached\"), 9);
    let h_det2 = spawn sp_str(\"det_\" + \"s\", \"x\");
    let h_det3 = spawn sp_res(0);
    let h_can1 = spawn sp_bytes(bytes_from_str(\"cancel_b\"), 1);
    let h_can2 = spawn sp_pair(Pair { tag: \"can_\" + \"p\", buf: bytes_from_str(\"cancel_buf\") });
    cancel(h_can1);
    cancel(h_can2);
    yield();
    yield();
    discard h_det1;
    discard h_det2;
    discard h_det3;
    print(\"done\");
}
",
    ),
    (
        "b2151_self_tail_deep_and_tco",
        "fn self_sum(n: Int, acc: Int): Int {
    if n == 0 { acc } else { self_sum(n - 1, acc + 1) }
}

fn rot(a: Int, b: Int, c: Int, k: Int): Int {
    if k == 0 { a * 100 + b * 10 + c } else { rot(b, c, a, k - 1) }
}

fn nested_ret(n: Int, acc: Int): Int {
    match n % 3 {
        0 => if n == 0 { acc } else { return nested_ret(n - 1, acc + 1); },
        1 => { { nested_ret(n - 1, acc + 2) } },
        _ => nested_ret(n - 1, acc + 3),
    }
}

fn str_tco(a: Str, b: Str, k: Int, acc: Int): Str {
    if k == 0 {
        return a + \":\" + b + \":\" + (if acc > 0 { \"pos\" } else { \"zero\" });
    } else if k % 4 == 0 {
        str_tco(own(b), own(a), k - 1, acc + 1)
    } else if k % 4 == 1 {
        str_tco(a, a, k - 1, acc + 2)
    } else if k % 4 == 2 {
        str_tco(\"p\" + (if k % 8 == 2 { \"2\" } else { \"6\" }), b, k - 1, acc + 3)
    } else {
        str_tco(own(a), \"q\" + \"r\", k - 1, acc + 4)
    }
}

fn borrow_fwd(b: borrow Bytes, s: borrow Str, k: Int, acc: Int): Int {
    if k == 0 { acc + bytes_len(b) + len(s) }
    else { borrow_fwd(b, s, k - 1, acc + 1) }
}

fn fill_var(n: Int, out: var Bytes): Int {
    if n == 0 { bytes_len(out) } else { fill_var(n - 1, out) }
}

fn drain_bytes(n: Int, b: Bytes): Int {
    if n == 0 { bytes_len(b) } else { drain_bytes(n - 1, b) }
}

pub fn main() {
    print(self_sum(60000, 0));
    print(rot(1, 2, 3, 50000));
    print(nested_ret(50000, 0));
    print(str_tco(\"init_a\", \"init_b\", 50000, 0));
    let bb = bytes_from_str(\"hello_bytes\");
    let ss = \"hi_\" + \"str\";
    print(borrow_fwd(bb, ss, 50000, 0));
    var vb = bytes_new(5);
    print(fill_var(40, vb));
    print(drain_bytes(40, bytes_from_str(\"xyz\")));
}
",
    ),
    (
        "b2151_mutual_and_mixed_musttail",
        "fn loop_helper(x: Int): Int {
    var i = 0;
    var acc = 0;
    while i < x {
        acc = acc + i;
        i = i + 1;
    }
    acc
}

fn even(n: Int): Bool {
    if n == 0 { true } else { odd(n - 1) }
}

fn odd(n: Int): Bool {
    if n == 0 { false } else { even(n - 1) }
}

fn c1(n: Int, acc: Int): Int {
    if n == 0 { acc } else { c2(n - 1, acc + 1) }
}

fn c2(n: Int, acc: Int): Int {
    if n == 0 { acc } else { c3(n - 1, acc + 2) }
}

fn c3(n: Int, acc: Int): Int {
    if n == 0 { acc } else { c1(n - 1, acc + 3) }
}

fn ma(n: Int, acc: Int): Int {
    if n == 0 { acc + loop_helper(5) } else { mc(n - 1, acc + 1) }
}

fn mc(n: Int, acc: Int): Int {
    if n <= 0 { acc }
    else if n % 5 == 0 { mc(n - 1, acc + 2) }
    else { ma(n - 1, acc + 3) }
}

fn ping(n: Int): Int {
    if n == 0 { 10 } else { let k = n; pong(k - 1) }
}

fn pong(n: Int): Int {
    if n == 0 { 20 } else { ping(n - 1) }
}

pub fn main() {
    print(even(60000), odd(60000), even(60001));
    print(c1(60000, 0), c1(60001, 0));
    print(ma(60000, 0));
    print(ping(40), ping(41));
}
",
    ),
    (
        "b2151_tail_unwind_deadline_ticks",
        "enum AppError { Closing }
impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }

resource type Link closes AppError {
    fd: Int,
    on_unwind(self) deadline 62 {
        print(\"start\");
        let a = cnt(self.fd, 0);
        let b = ev(self.fd);
        let c = ma(self.fd, 0);
        print(a, b, c);
        discard self.close();
    }
}

fn cnt(n: Int, acc: Int): Int { if n == 0 { acc } else { cnt(n - 1, acc + 1) } }
fn ev(n: Int): Bool { if n == 0 { true } else { od(n - 1) } }
fn od(n: Int): Bool { if n == 0 { false } else { ev(n - 1) } }
fn ma(n: Int, acc: Int): Int { if n == 0 { acc } else { mc(n - 1, acc + 1) } }
fn mc(n: Int, acc: Int): Int { if n <= 0 { acc } else if n % 2 == 0 { mc(n - 1, acc + 2) } else { ma(n - 1, acc + 3) } }

fn holder() with Suspend {
    let c = Link { fd: 6 };
    yield();
    discard c.close();
}

pub fn main() with Spawn, Suspend {
    let h = spawn holder();
    yield();
    cancel(h);
    yield();
    print(\"main done\");
}
",
    ),
];

fn strip_stack_trace_line(out: &[u8]) -> Vec<u8> {
    let s = String::from_utf8_lossy(out);
    if let Some(rest) = s.strip_prefix("trace: stack ") {
        if let Some((_, after)) = rest.split_once('\n') {
            return after.as_bytes().to_vec();
        }
    }
    out.to_vec()
}

#[test]
fn b2151_spawn_plain_and_tail_calls_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2151");
    let mut cases: Vec<(String, PathBuf)> = Vec::new();
    for (name, src) in B2151_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2151 case");
        cases.push(((*name).to_string(), path));
    }
    for corpus in [
        "tests/programs/c915_c5_tail_generic_int.cm",
        "tests/programs/rec_tree_mutual.cm",
        "tests/programs/tce_1_ok_sum_acc.cm",
        "tests/programs/tce_2_ok_swap_args.cm",
        "tests/programs/tce_3_ok_borrow_forward.cm",
        "tests/programs/tce_4_ok_result_return.cm",
        "tests/programs/tce_5_ok_return_statement.cm",
        "tests/programs/tce_6_ok_nested_tail_if.cm",
        "tests/programs/tce_7_ok_var_arg_stays_a_call.cm",
        "tests/programs/tce_12_ok_rotation_order.cm",
        "tests/programs/tce_13_ok_mutual_calls_stay_calls.cm",
        "tests/programs/tce_15_ok_mutual_tail_even_odd.cm",
        "tests/programs/tce_16_ok_mutual_tail_three_cycle.cm",
        "tests/programs/tce_17_ok_mutual_tail_local_stays_a_call.cm",
        "tests/programs/tce_18_ok_match_on_field_is_a_jump.cm",
        "tests/programs/tce_19_ok_state_machine_self_call_stays_a_call.cm",
    ] {
        let path = manifest_dir().join(corpus);
        let name = path.file_stem().expect("stem").to_string_lossy().to_string();
        cases.push((name, path));
    }

    let has_clang = Command::new("clang").arg("--version").output().map(|o| o.status.success()).unwrap_or(false);
    let mut compilers: Vec<(&str, &str)> = vec![("gcc", "-O0"), ("gcc", "-O2")];
    if has_clang {
        compilers.push(("clang", "-O0"));
        compilers.push(("clang", "-O2"));
    }

    let mut failures = Vec::new();
    for (name, path) in &cases {
        // 1. Verify interpreter and AST C pass and match on base first.
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_TRACE", "on").arg(path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());

        let (i_out, i_plain_code, i_plain_err) = run_text(Command::new(BIN).arg(path), &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c (AST)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(strip_stack_trace_line(&ast_san_run.0), i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );

        let mut ast_o2_live = None;
        for (cc, opt_flag) in &compilers {
            let bin = scratch.join(format!("{name}_ast_{cc}_{opt_flag}"));
            let mut compile_cmd = if *cc == "gcc" { cc_cmd() } else { Command::new(cc) };
            let compile = compile_cmd.args([*opt_flag, "-Wall", "-Werror"]).arg("-o").arg(&bin).arg(&ast_san_c).arg("-lm").output().expect("compile AST C");
            assert!(compile.status.success(), "{name}: {cc} {opt_flag} failed on AST C: {}", String::from_utf8_lossy(&compile.stderr));
            let mut run = Command::new(&bin);
            run.env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: AST {cc} {opt_flag}"));
            assert_eq!(code, Some(0), "{name}: AST {cc} {opt_flag} exited {code:?}: {err}");
            assert_eq!(out, i_out, "{name}: AST {cc} {opt_flag} stdout differs from interpreter");
            if *cc == "gcc" && *opt_flag == "-O2" {
                ast_o2_live = Some(parse_stats_counts(&err)[2].expect("ast -O2 live count"));
            }
            let _ = fs::remove_file(&bin);
        }
        let ast_o2_live = ast_o2_live.expect("ast gcc -O2 live count");
        let _ = fs::remove_file(&ast_san_c);

        // 2. AST C vs MIR-O0 / MIR-O1 C parity (`gcc -O0` ASan/UBSan/LSan + `CAIMAN_STATS=1` + `CAIMAN_TRACE=on` via `check()`).
        match check(path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // 3. Compile and run MIR-O0 / MIR-O1 under both `gcc` and `clang` at `-O0` and `-O2`.
        for mir_opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_mir_o{mir_opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(mir_opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{mir_opt})")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{mir_opt}): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            for (cc, opt_flag) in &compilers {
                let bin = scratch.join(format!("{name}_m{mir_opt}_{cc}_{opt_flag}"));
                let mut cmd = if *cc == "gcc" { cc_cmd() } else { Command::new(cc) };
                cmd.args([*opt_flag, "-Wall", "-Werror"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
                match common::output_within(&mut cmd, common::scaled(GCC_LIMIT_SECS), &format!("{name}: {cc} {opt_flag} MIR-O{mir_opt}")) {
                    Ok(g) if g.status.success() => {}
                    Ok(g) => {
                        failures.push(format!("{name} (MIR-O{mir_opt}, {cc} {opt_flag}): compile failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                        continue;
                    }
                    Err(m) => {
                        failures.push(m);
                        continue;
                    }
                }
                let mut run = Command::new(&bin);
                run.env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
                if *cc == "gcc" && *opt_flag == "-O0" {
                    run.env("ASAN_OPTIONS", "detect_leaks=1");
                }
                let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{mir_opt} {cc} {opt_flag}"));
                let counts = parse_stats_counts(&err);
                if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                    failures.push(format!("{name} (MIR-O{mir_opt}, {cc} {opt_flag}): sanitizer report: {}", err.lines().next().unwrap_or("")));
                } else if out != i_out || code != Some(0) {
                    failures.push(format!("{name} (MIR-O{mir_opt}, {cc} {opt_flag}): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
                } else if let Some(live) = counts[2] {
                    if live > ast_o2_live {
                        failures.push(format!("{name} (MIR-O{mir_opt}, {cc} {opt_flag}): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                    } else {
                        eprintln!("  PASS {name} (MIR-O{mir_opt}, {cc} {opt_flag}): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                    }
                } else {
                    failures.push(format!("{name} (MIR-O{mir_opt}, {cc} {opt_flag}): missing stats line in stderr: {}", err.trim()));
                }
                let _ = fs::remove_file(&bin);
            }
            let _ = fs::remove_file(&c);
        }
    }

    eprintln!("B-2151 cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "B-2151 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2145 (`--from-mir` stage 2: `suspend:Race` lowering):
/// - Basic 2- and 3-branch `race` with immediate completion, tie-breaking (first listed wins), `yield()` parking, and channel `recv()`
///   parking so actively running/parked losers are cancelled.
/// - Winner selection across multiple result types (`Int`, `Bool`, `Str`, `Bytes`, `struct`, `enum`, `unique type`, `Option`, `Result`,
///   recursive counted `unique type`, `Handle[Int]`), plus `discard race(...)` and `var` overwrites.
/// - Loser cancellation and unwinding: losers holding `Str`, `Bytes`, `Vec` (`Channel[Vec[Int]]`/`Option[Vec[Int]]`/`Cell[Vec[Int]]`),
///   `Arena`, `with` bindings (both direct `Result`-returning branch and `try`), `Option[Resource]`, and `Resource` with `on_unwind`,
///   plus same-tick losers whose unclaimed results are freed via the race result-drop hook with zero leaks under ASan/LSan and `CAIMAN_STATS=1`.
/// - Sequential and looped `race` calls in the same state-machine function, nested `race` inside branches and helpers, and `spawn`ed
///   racers both joined and cancelled mid-race.
/// - Live locals and `borrow` views (`Str`, `Bytes`, `unique type`, `Option[Bytes]`, `Channel`, `with` resource, `var`) held across `race`.
const B2145_CASES: &[(&str, &str)] = &[
    (
        "b2145_race_basic_2_and_3_branches_parking",
        "fn tie_a(): Int { print(\"tie_a\"); 10 }
fn tie_b(): Int { print(\"tie_b\"); 20 }

fn slow_y(): Int with Suspend {
    yield();
    yield();
    yield();
    print(\"slow_y_never\");
    1
}
fn fast_imm(): Int {
    print(\"fast_imm\");
    2
}

fn parked_chan(): Int with Suspend {
    let ch: Channel[Int] = channel(1, Block);
    let v = recv(ch);
    print(\"parked_never\", v);
    v
}
fn feed(ch: Channel[Int], v: Int): Int with Suspend {
    yield();
    yield();
    yield();
    discard send(ch, v);
    v
}
fn parked_spawned_feed(): Int with Spawn, Suspend {
    let ch: Channel[Int] = channel(1, Block);
    let h = spawn feed(ch, 77);
    let v = recv(ch);
    discard h.join();
    v
}
fn slow_3(): Int with Suspend {
    yield();
    yield();
    yield();
    print(\"slow_3_never\");
    30
}
fn mid_win(): Int with Suspend {
    yield();
    print(\"mid_win\");
    40
}

pub fn main() with Spawn, Suspend {
    print(\"tie\", race(tie_a, tie_b));
    print(\"imm\", race(slow_y, fast_imm));
    print(\"three_mid\", race(parked_chan, slow_3, mid_win));
    print(\"three_first\", race(mid_win, parked_spawned_feed, slow_3));
}
",
    ),
    (
        "b2145_race_result_types_and_var_overwrite",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }
struct Pair { id: Int, tag: Str }
enum Kind { Alpha(Str, Int), Beta(Int) }
unique type UChoice { tag: Str, buf: Bytes }
unique type Node { buf: Bytes, next: Option[Node] }

fn r_bool_s(): Bool with Suspend { yield(); yield(); false }
fn r_bool_f(): Bool with Suspend { yield(); true }

fn r_str_s(): Str with Suspend { yield(); yield(); \"slow_\" + \"str\" }
fn r_str_f(): Str with Suspend { yield(); \"win_\" + \"str\" }

fn r_bytes_s(): Bytes with Suspend { yield(); yield(); bytes_from_str(\"slow_bytes\") }
fn r_bytes_f(): Bytes with Suspend { yield(); bytes_from_str(\"win_bytes\") }

fn r_pair_s(): Pair with Suspend { yield(); yield(); Pair { id: 1, tag: \"s_\" + \"p\" } }
fn r_pair_f(): Pair with Suspend { yield(); Pair { id: 2, tag: \"w_\" + \"p\" } }

fn r_kind_s(): Kind with Suspend { yield(); yield(); Kind::Beta(5) }
fn r_kind_f(): Kind with Suspend { yield(); Kind::Alpha(\"ch_\" + \"ok\", 9) }

fn r_uchoice_s(): UChoice with Suspend { yield(); yield(); UChoice { tag: \"u_s\", buf: bytes_new(5) } }
fn r_uchoice_f(): UChoice with Suspend { yield(); UChoice { tag: \"u_f\", buf: bytes_new(7) } }

fn r_opt_s(): Option[Str] with Suspend { yield(); yield(); None }
fn r_opt_f(): Option[Str] with Suspend { yield(); Some(\"opt_\" + \"v\") }

fn r_ov_s(): Option[Vec[Int]] with Suspend { yield(); yield(); None }
fn r_ov_f(): Option[Vec[Int]] with Suspend { yield(); let c: Channel[Vec[Int]] = channel(1, Block); try_recv(c) }

fn r_res_s(): Result[AppError, Bytes] with Suspend { yield(); yield(); Err(AppError::Bad) }
fn r_res_f(): Result[AppError, Bytes] with Suspend { yield(); Ok(bytes_from_str(\"res_ok\")) }

fn mk_node(tag: UInt8): Node {
    var b = bytes_new(3);
    bytes_set(b, 0, tag);
    Node { buf: b, next: Some(Node { buf: bytes_from_str(\"tail\"), next: None }) }
}
fn r_node_s(): Node with Suspend { yield(); yield(); mk_node(11) }
fn r_node_f(): Node with Suspend { yield(); mk_node(44) }

fn h_work(): Int { 123 }
fn r_h_s(): Handle[Int] with Spawn, Suspend { yield(); yield(); let h = spawn h_work(); h }
fn r_h_f(): Handle[Int] with Spawn, Suspend { yield(); let h = spawn h_work(); h }

pub fn main() with Spawn, Suspend {
    print(race(r_bool_s, r_bool_f));
    print(race(r_str_s, r_str_f));
    let wb = race(r_bytes_s, r_bytes_f);
    print(bytes_len(wb));
    let wp = race(r_pair_s, r_pair_f);
    print(wp.id, wp.tag);
    match race(r_kind_s, r_kind_f) {
        Kind::Alpha(s, k) => print(\"A\", s, k),
        Kind::Beta(k) => print(\"B\", k),
    }
    let wu = race(r_uchoice_s, r_uchoice_f);
    print(wu.tag, bytes_len(wu.buf));
    print(race(r_opt_s, r_opt_f));
    print(race(r_ov_s, r_ov_f) is Some(_));
    match race(r_res_s, r_res_f) {
        Ok(b) => print(\"Ok\", bytes_len(b)),
        Err(_) => print(\"Err\"),
    }
    let wn = race(r_node_s, r_node_f);
    print(widen(bytes_get(wn.buf, 0)));
    let wh = race(r_h_s, r_h_f);
    print(wh.join());
    discard race(r_str_s, r_str_f);
    discard race(r_bytes_s, r_bytes_f);
    var vs = \"init_\" + \"0\";
    vs = race(r_str_s, r_str_f);
    var vb = bytes_new(2);
    vb = race(r_bytes_s, r_bytes_f);
    print(vs, bytes_len(vb));
}
",
    ),
    (
        "b2145_race_loser_cleanup_str_bytes_arena_vec_with",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }

resource type Res closes AppError {
    fd: Int,
    tag: Str,
    buf: Bytes,
    on_unwind(self) {
        print(\"uw_res\", self.fd, self.tag, bytes_len(self.buf));
        let Res { fd, tag, buf } = self;
    }
}

unique type HolderB { c: Cell[Bytes], k: Int }
unique type HolderV { c: Cell[Vec[Int]], k: Int }
unique type Node { buf: Bytes, next: Option[Node] }

fn open_res(fd: Int, tag: Str): Result[AppError, Res] {
    Ok(Res { fd: fd, tag: tag + \"_r\", buf: bytes_from_str(\"rbuf\") })
}

fn loser_heavy(): Int with Suspend {
    let s = \"los_\" + \"str\";
    var b = bytes_new(12);
    bytes_set(b, 0, 7);
    let chv: Channel[Vec[Int]] = channel(2, Block);
    let ov: Option[Vec[Int]] = try_recv(chv);
    let direct_r = Res { fd: 10, tag: \"dir\", buf: bytes_from_str(\"db\") };
    let opt_r: Option[Res] = Some(Res { fd: 20, tag: \"opt\", buf: bytes_from_str(\"ob\") });
    let t_res = try {
        arena a {
            let hb = HolderB.new_in(a, c: bytes_new(8), k: 4);
            let hv = HolderV.new_in(a, k: 3);
            with wr = open_res(30, \"with\")? {
                yield();
                yield();
                yield();
                print(\"never\", len(s), bytes_len(b), ov is Some(_), bytes_len(hb.c.get()), hv.k, wr.fd);
                Ok(1)
            }
        }
    };
    discard direct_r.close();
    match opt_r { Some(x) => { discard x.close(); }, None => {} }
    match t_res { Ok(v) => v, Err(_) => 0 }
}

fn winner_fast(): Int with Suspend {
    yield();
    99
}

fn loser_with_direct(): Result[AppError, Int] with Suspend {
    with wr = open_res(40, \"direct_with\")? {
        yield();
        yield();
        Ok(wr.fd)
    }
}
fn winner_res_direct(): Result[AppError, Int] with Suspend {
    yield();
    Ok(77)
}

fn tie_yield_a(): Node with Suspend {
    yield();
    Node { buf: bytes_from_str(\"win_node\"), next: None }
}
fn tie_yield_b(): Node with Suspend {
    yield();
    Node { buf: bytes_from_str(\"lose_node_unclaimed\"), next: Some(Node { buf: bytes_new(4), next: None }) }
}
fn tie_str_a(): Str with Suspend { yield(); \"w_\" + \"s\" }
fn tie_str_b(): Str with Suspend { yield(); \"l_\" + \"unclaimed_str\" }

pub fn main() with Spawn, Suspend {
    print(\"heavy\", race(loser_heavy, winner_fast));
    print(\"with_direct\", race(loser_with_direct, winner_res_direct));
    let n = race(tie_yield_a, tie_yield_b);
    print(\"tie_node\", bytes_len(n.buf));
    print(\"tie_str\", race(tie_str_a, tie_str_b));
}
",
    ),
    (
        "b2145_race_sequential_looped_nested_and_spawned",
        "unique type Node { buf: Bytes, next: Option[Node] }

fn step_a(): Str with Suspend { yield(); \"a_\" + \"1\" }
fn step_b(): Str with Suspend { yield(); yield(); \"b_\" + \"2\" }

fn inner_fast(): Bytes with Suspend { yield(); bytes_from_str(\"inner_ok\") }
fn inner_slow(): Bytes with Suspend { yield(); yield(); yield(); bytes_from_str(\"inner_slow\") }

fn run_inner(): Int with Spawn, Suspend {
    let b = race(inner_fast, inner_slow);
    bytes_len(b)
}

fn outer_slow_nested(): Int with Spawn, Suspend {
    let x = race(inner_slow, inner_slow);
    yield();
    bytes_len(x)
}

fn outer_fast_nested(): Int with Spawn, Suspend {
    yield();
    run_inner()
}

fn mk_node_fast(): Node with Suspend {
    yield();
    Node { buf: bytes_new(4), next: Some(Node { buf: bytes_new(2), next: None }) }
}
fn mk_node_slow(): Node with Suspend {
    yield();
    yield();
    yield();
    Node { buf: bytes_new(9), next: None }
}

fn racer(cancel_inner: Int): Int with Spawn, Suspend {
    if cancel_inner == 1 {
        let s = race(step_b, step_b);
        len(s)
    } else {
        let n = race(mk_node_fast, mk_node_slow);
        bytes_len(n.buf)
    }
}

pub fn main() with Spawn, Suspend {
    let s1 = race(step_a, step_b);
    let b1 = race(inner_fast, inner_slow);
    print(\"seq\", s1, bytes_len(b1));

    var i = 0;
    var acc = 0;
    while i < 6 {
        let n = race(mk_node_fast, mk_node_slow);
        acc = acc + bytes_len(n.buf);
        let h = spawn racer(if i % 2 == 0 { 1 } else { 0 });
        yield();
        if i % 2 == 0 {
            cancel(h);
        } else {
            acc = acc + h.join();
        }
        yield();
        yield();
        i = i + 1;
    }
    print(\"loop\", acc);
    print(\"nested\", race(outer_slow_nested, outer_fast_nested));
}
",
    ),
    (
        "b2145_race_live_locals_and_borrows_across_branches",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }
resource type TagRes closes AppError {
    fd: Int,
    tag: Str,
    on_unwind(self) {
        print(\"uw_caller\", self.fd, self.tag);
        discard self.close();
    }
}
unique type Info { label: Str, buf: Bytes }

fn open_tag(fd: Int, tag: Str): Result[AppError, TagRes] {
    Ok(TagRes { fd: fd, tag: tag })
}
fn peek_str(s: borrow Str): Int { len(s) }
fn peek_bytes(b: borrow Bytes): Int { bytes_len(b) + widen(bytes_get(b, 0)) }

fn br_a(): Str with Suspend { yield(); yield(); \"br_\" + \"a\" }
fn br_b(): Str with Suspend { yield(); \"br_\" + \"b\" }

fn worker(ch: Channel[Bytes]): Int with Suspend {
    yield();
    discard send(ch, bytes_from_str(\"from_worker\"));
    1
}

fn run_with_live(ch: Channel[Bytes]): Result[AppError, Int] with Spawn, Suspend {
    let s = \"live_\" + \"str\";
    var b = bytes_new(4);
    bytes_set(b, 0, 15);
    let info = Info { label: \"info_\" + \"1\", buf: bytes_from_str(\"ibuf\") };
    let opt_b: Option[Bytes] = Some(bytes_new(3));
    var mut_n = 10;
    let h = spawn worker(ch);
    with tr = open_tag(5, \"caller\")? {
        let before = peek_str(s) + peek_bytes(b);
        let won = race(br_a, br_b);
        mut_n = mut_n + len(won);
        let got = recv(ch);
        let after = peek_str(s) + peek_bytes(b) + len(info.label) + bytes_len(info.buf) + bytes_len(got);
        let opt_n = match opt_b { Some(x) => bytes_len(x), None => 0 };
        discard h.join();
        Ok(before + after + mut_n + tr.fd + opt_n)
    }
}

pub fn main() with Spawn, Suspend {
    let ch: Channel[Bytes] = channel(2, Block);
    print(run_with_live(ch));
}
",
    ),
];

#[test]
fn b2145_race_branches_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2145");
    let mut cases: Vec<(String, PathBuf)> = Vec::new();
    for (name, src) in B2145_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2145 case");
        cases.push(((*name).to_string(), path));
    }
    for corpus in [
        "tests/programs/can_1_ok_cancelled_riverflow_is_a_signal_not_an_error_value.cm",
        "tests/programs/cancel_bytes_2_ok_race_loser_holds_bytes.cm",
        "tests/programs/cgen_s4_cancel_race.cm",
        "tests/programs/cgen_s11_race_loser.cm",
        "tests/programs/cgen_s19_misc2.cm",
        "tests/programs/c492_11_race_branches_own_channels.cm",
        "tests/programs/c533_11_option_in_a_race_loser.cm",
        "tests/programs/c916_03_race_loser_bytes.cm",
        "tests/programs/c916_04_race_counted_result.cm",
        "tests/programs/c916_c2_race_int.cm",
        "tests/programs/c916_c3_race_late.cm",
        "tests/programs/msg460_b859_raced_retried.cm",
        "tests/programs/rule_tests_can_1_ok_cancelled_riverflow_is_a_signal_not_an_error_value.cm",
        "tests/programs/rule_tests_scp_2_ok_race_takes_the_first_and_cancels_the_rest.cm",
        "tests/programs/rule_tests_scp_2_ok_race_tie_goes_to_the_first_listed_branch.cm",
        "tests/programs/scp_2_ok_race_takes_the_first_and_cancels_the_rest.cm",
        "tests/unwind_590/b71_bare_bytes_resource_beside_node_option_held_by_the_race_loser_n.cm",
        "tests/unwind_590/p69_node_option_held_by_the_race_loser_n.cm",
        "tests/unwind_590/p71_node_and_bytes_options_held_by_the_race_loser_n.cm",
    ] {
        let path = manifest_dir().join(corpus);
        let name = path.file_stem().expect("stem").to_string_lossy().to_string();
        cases.push((name, path));
    }

    let mut failures = Vec::new();
    for (name, path) in &cases {
        // Verify interpreter and AST C (-O0 ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on) pass and match first.
        let mut interp_cmd = Command::new(BIN);
        interp_cmd.env("CAIMAN_TRACE", "on").arg(path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());

        let (i_out, i_plain_code, i_plain_err) = run_text(Command::new(BIN).arg(path), &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(strip_stack_trace_line(&ast_san_run.0), i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        let _ = fs::remove_file(&ast_san_c);

        // AST C vs MIR-O0 / MIR-O1 C parity (ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_TRACE=on via `check()`).
        match check(path, &scratch) {
            Outcome::Same(refused, _) if refused.is_empty() => {}
            Outcome::Same(refused, _) => {
                failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                continue;
            }
            Outcome::Refused(forms) => {
                failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                continue;
            }
            Outcome::NotComparable => {
                failures.push(format!("{name}: AST emitter or front end rejected the program"));
                continue;
            }
            Outcome::KnownVerify => {
                failures.push(format!("{name}: unexpected KnownVerify"));
                continue;
            }
            Outcome::Failed(m) => {
                failures.push(m);
                continue;
            }
        }

        // -O2 + interpreter parity (0 sanitizer reports, `live` matching AST -O2).
        let ast_c = scratch.join(format!("{name}_o2_ast.c"));
        let ast_emit = emit(path, &[], None, &ast_c, &format!("{name}: --emit-c (-O2 ref)")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed");
        let ast_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_run = Command::new(&ast_bin);
        ast_run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (a_out, a_code, a_err) = run_text(&mut ast_run, &format!("{name}: ast -O2"));
        assert_eq!(a_code, Some(0), "{name}: ast -O2 failed");
        assert_eq!(a_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&a_err)[2].expect("ast -O2 live count");
        let _ = fs::remove_file(&ast_bin);
        let _ = fs::remove_file(&ast_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            let mut run = Command::new(&bin);
            run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
            let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
            let counts = parse_stats_counts(&err);
            if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
            } else if out != i_out || code != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
            } else if let Some(live) = counts[2] {
                if live > ast_o2_live {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                } else {
                    eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                }
            } else {
                failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    eprintln!("B-2145 cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "B-2145 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2146 (`--from-mir` stage 2: `suspend:Io` lowering, `tcp_*` and suspending I/O builtins):
/// - Ephemeral-port loopback TCP (`tcp_listen(0)`, `tcp_listener_port`, `tcp_accept`, `tcp_connect`, `tcp_write`, `tcp_read`,
///   `tcp_peer_ip4`, `close()`) with client-server `spawn` exchanges, chunked reads/writes, and EOF.
/// - `tcp_listen_at("127.0.0.1", 0)` and `tcp_connect_to("127.0.0.1", port)` multi-chunk exchange plus `Result[IoError, ...]`
///   error paths (bad port, invalid host, refused/closed port, peer closed immediately).
/// - `tcp_sendfile` loopback transfer with offset/count edge cases (`n > len`, at/past EOF, negative `off`/`n`, `n = 0`, full send).
/// - Cancellation (`cancel`) of riverflows parked in `tcp_accept` and `tcp_read`, and `race` losing a branch parked in `tcp_accept`
///   with live `Listener`/`Conn`/`Bytes`/`Str` and `with` resource unwinding, followed by fresh socket reuse.
/// - `stdin_read` (EOF on closed stdin) and `net_deadline` (timeout `IoError::TimedOut` and in-time completion) with live `Bytes`,
///   `Str`, `Option[Bytes]`, `unique type`, and `with` resources held across sequential I/O suspend points.
const B2146_CASES: &[(&str, &str)] = &[
    (
        "b2146_tcp_echo_loopback_ephemeral",
        "fn echo_loop(c: borrow Conn): Result[IoError, Int] with Net, Suspend {
    var buf = bytes_new(8);
    var total = 0;
    while true {
        let n = tcp_read(c, buf, 0, 8)?;
        if n == 0 {
            break;
        }
        var sent = 0;
        while sent < n {
            let w = tcp_write(c, buf, sent, n - sent)?;
            sent = sent + w;
        }
        total = total + n;
    }
    Ok(total)
}

fn exchange(c: borrow Conn, b: borrow Bytes): Result[IoError, Bool] with Net, Suspend {
    let n = bytes_len(b);
    var sent = 0;
    while sent < n {
        let w = tcp_write(c, b, sent, n - sent)?;
        sent = sent + w;
    }
    var back = bytes_new(n);
    var got = 0;
    while got < n {
        let r = tcp_read(c, back, got, n - got)?;
        if r == 0 {
            break;
        }
        got = got + r;
    }
    let peer = tcp_peer_ip4(c)?;
    if got == n && peer == 2130706433 {
        Ok(bytes_eq(back, 0, b, 0, n))
    } else {
        Ok(false)
    }
}

fn client_once(port: Int, msg: Str): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect(port)?;
    let b = bytes_from_str(msg);
    let r = exchange(c, b);
    discard c.close();
    let ok = r?;
    if ok { Ok(bytes_len(bytes_from_str(msg))) } else { Ok(0 - 2) }
}

fn client(port: Int, msg: Str): Int with Net, Suspend {
    match client_once(port, msg) {
        Ok(n) => n,
        Err(_) => 0 - 3,
    }
}

fn round(l: borrow Listener, port: Int, msg: Str): Result[IoError, Int] with Net, Suspend, Spawn {
    let ch = spawn client(port, msg);
    let a = match tcp_accept(l) {
        Ok(v) => v,
        Err(e) => { discard ch.join(); return Err(e); }
    };
    let speer_r = tcp_peer_ip4(a);
    let r = echo_loop(a);
    discard a.close();
    let speer = speer_r?;
    let srv = r?;
    let cli = ch.join();
    print(\"round\", speer == 2130706433, srv, cli);
    Ok(srv + cli)
}

fn run(): Result[IoError, Int] with Net, Suspend, Spawn {
    let l = tcp_listen(0)?;
    let p_res = tcp_listener_port(l);
    let r = match p_res {
        Ok(port) => {
            let r1 = round(l, port, \"alpha\");
            let r2 = match r1 {
                Ok(n1) => match round(l, port, \"beta-gamma-0123456789\") {
                    Ok(n2) => Ok(n1 + n2),
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            r2
        }
        Err(e) => Err(e),
    };
    discard l.close();
    r
}

pub fn main() with Net, Suspend, Spawn {
    print(run());
}
",
    ),
    (
        "b2146_tcp_listen_at_connect_to_chunks_and_errors",
        "fn pattern(n: Int): Bytes {
    var b = bytes_new(n);
    var i = 0;
    while i < n {
        bytes_put_be(b, i, 1, i * 7 + 3);
        i = i + 1;
    }
    b
}

fn echo_chunks(c: borrow Conn): Result[IoError, Int] with Net, Suspend {
    var buf = bytes_new(128);
    var total = 0;
    while true {
        let n = tcp_read(c, buf, 0, 128)?;
        if n == 0 {
            break;
        }
        var sent = 0;
        while sent < n {
            let w = tcp_write(c, buf, sent, n - sent)?;
            sent = sent + w;
        }
        total = total + n;
    }
    Ok(total)
}

fn exchange_chunks(c: borrow Conn, b: borrow Bytes, n: Int): Result[IoError, Int] with Net, Suspend {
    var sent = 0;
    while sent < n {
        let w = tcp_write(c, b, sent, n - sent)?;
        sent = sent + w;
    }
    var back = bytes_new(n);
    var got = 0;
    while got < n {
        let r = tcp_read(c, back, got, n - got)?;
        if r == 0 {
            break;
        }
        got = got + r;
    }
    if got == n && bytes_eq(back, 0, b, 0, n) { Ok(got) } else { Ok(0 - 1) }
}

fn client_at(host: Str, port: Int, n: Int): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect_to(host, port)?;
    let b = pattern(n);
    let r = exchange_chunks(c, b, n);
    discard c.close();
    r
}

fn client_worker(host: Str, port: Int, n: Int): Int with Net, Suspend {
    match client_at(host, port, n) {
        Ok(k) => k,
        Err(_) => 0 - 3,
    }
}

fn probe_close_client(port: Int): Int with Net, Suspend {
    match tcp_connect(port) {
        Ok(c) => {
            var b = bytes_new(4);
            let r = tcp_read(c, b, 0, 4);
            discard c.close();
            match r { Ok(n) => n, Err(_) => 0 - 2 }
        }
        Err(_) => 0 - 3,
    }
}

fn is_err_listener(r: Result[IoError, Listener]): Bool {
    match r {
        Ok(l) => { discard l.close(); false }
        Err(_) => true,
    }
}

fn is_err_conn(r: Result[IoError, Conn]): Bool {
    match r {
        Ok(c) => { discard c.close(); false }
        Err(_) => true,
    }
}

fn test_errors(): Result[IoError, Int] with Net, Suspend, Spawn {
    let bad_port = is_err_listener(tcp_listen(70000));
    let bad_host = is_err_listener(tcp_listen_at(\"not-an-ip\", 0));
    let bad_conn = is_err_conn(tcp_connect_to(\"localhost\", 1));
    print(\"bad_args\", bad_port, bad_host, bad_conn);

    let tmp = tcp_listen(0)?;
    let closed_p = match tcp_listener_port(tmp) {
        Ok(p) => p,
        Err(e) => { discard tmp.close(); return Err(e); }
    };
    discard tmp.close();
    let refused_1 = is_err_conn(tcp_connect(closed_p));
    let refused_2 = is_err_conn(tcp_connect_to(\"127.0.0.1\", closed_p));
    print(\"closed_err\", refused_1, refused_2);

    let l = tcp_listen(0)?;
    let p = match tcp_listener_port(l) {
        Ok(v) => v,
        Err(e) => { discard l.close(); return Err(e); }
    };
    let ch = spawn probe_close_client(p);
    let a = match tcp_accept(l) {
        Ok(v) => v,
        Err(e) => { discard l.close(); discard ch.join(); return Err(e); }
    };
    discard l.close();
    discard a.close();
    print(\"peer_closed\", ch.join());
    Ok(1)
}

fn run_at(): Result[IoError, Int] with Net, Suspend, Spawn {
    let l = tcp_listen_at(\"127.0.0.1\", 0)?;
    let port = match tcp_listener_port(l) {
        Ok(p) => p,
        Err(e) => { discard l.close(); return Err(e); }
    };
    let ch = spawn client_worker(\"127.0.0.1\", port, 1500);
    let a = match tcp_accept(l) {
        Ok(v) => v,
        Err(e) => { discard l.close(); discard ch.join(); return Err(e); }
    };
    discard l.close();
    let srv = echo_chunks(a);
    discard a.close();
    let s = srv?;
    let c = ch.join();
    print(\"chunks\", s, c);
    Ok(s + c)
}

pub fn main() with Net, Suspend, Spawn {
    print(test_errors());
    print(run_at());
}
",
    ),
    (
        "b2146_tcp_sendfile_loopback_and_edges",
        "fn fill(path: Str): Result[IoError, Int] with Disk {
    let f = file_create(path)?;
    var b = bytes_new(100);
    var i = 0;
    while i < 100 {
        bytes_put_be(b, i, 1, i);
        i = i + 1;
    }
    let w = file_append(f, b, 0, 100);
    discard f.close();
    w
}

fn sf_one(c: borrow Conn, f: borrow File, off: Int, n: Int): Int with Net, Suspend {
    match tcp_sendfile(c, f, off, n) {
        Ok(w) => w,
        Err(_) => 0 - 1,
    }
}

fn drain_conn(c: borrow Conn): Result[IoError, Int] with Net, Suspend {
    var b = bytes_new(512);
    var got = 0;
    while true {
        let r = tcp_read(c, b, got, 512 - got)?;
        if r == 0 {
            break;
        }
        got = got + r;
    }
    if got > 0 {
        print(\"sf_client\", got, widen(bytes_get(b, 0)), widen(bytes_get(b, got - 1)));
    }
    Ok(got)
}

fn drain_client(port: Int): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect(port)?;
    let r = drain_conn(c);
    discard c.close();
    r
}

fn sf_client_task(port: Int): Int with Net, Suspend {
    match drain_client(port) {
        Ok(n) => n,
        Err(_) => 0 - 2,
    }
}

fn push_all(c: borrow Conn, f: borrow File): Int with Net, Suspend {
    let a = sf_one(c, f, 90, 1000);
    let b = sf_one(c, f, 100, 10);
    let d = sf_one(c, f, 5000, 10);
    let e = sf_one(c, f, 0 - 1, 10);
    let g = sf_one(c, f, 0, 0 - 1);
    let z = sf_one(c, f, 0, 0);
    let h = sf_one(c, f, 0, 100);
    print(\"sf_edges\", a, b, d, e, g, z, h);
    a + h
}

fn run(path: Str): Result[IoError, Int] with Disk, Net, Suspend, Spawn {
    discard fill(path)?;
    let f = file_open_read(path)?;
    let l = match tcp_listen(0) {
        Ok(v) => v,
        Err(e) => { discard f.close(); return Err(e); }
    };
    let port = match tcp_listener_port(l) {
        Ok(p) => p,
        Err(e) => { discard l.close(); discard f.close(); return Err(e); }
    };
    let ch = spawn sf_client_task(port);
    let acc = tcp_accept(l);
    discard l.close();
    let a = match acc {
        Ok(v) => v,
        Err(e) => { discard f.close(); discard ch.join(); return Err(e); }
    };
    let sent = push_all(a, f);
    discard a.close();
    discard f.close();
    let got = ch.join();
    Ok(sent + got)
}

pub fn main() with Disk, Net, Suspend, Spawn {
    let path = \"b2146_sf_tmp.dat\";
    print(run(path));
    discard file_unlink(path);
}
",
    ),
    (
        "b2146_io_cancel_race_and_live_cleanup",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }

resource type GuardRes closes AppError {
    id: Int,
    tag: Str,
    buf: Bytes,
    on_unwind(self) {
        print(\"uw_guard\", self.id, self.tag, bytes_len(self.buf));
        let GuardRes { id, tag, buf } = self;
    }
}

fn open_guard(id: Int): Result[AppError, GuardRes] {
    Ok(GuardRes { id: id, tag: \"g_\" + \"uw\", buf: bytes_from_str(\"gbuf\") })
}

fn accept_parked(l: borrow Listener, s: borrow Str, b: borrow Bytes): Result[IoError, Int] with Net, Suspend {
    let a = tcp_accept(l)?;
    print(\"unexpected_accept\", len(s), bytes_len(b));
    discard a.close();
    Ok(1)
}

fn waiter_accept_r(): Result[IoError, Int] with Net, Suspend {
    let s = \"acc_\" + \"live\";
    let b = bytes_from_str(\"acc_buf\");
    let l = tcp_listen(0)?;
    let r = accept_parked(l, s, b);
    discard l.close();
    r
}

fn waiter_accept(): Int with Net, Suspend {
    match waiter_accept_r() { Ok(n) => n, Err(_) => 0 - 1 }
}

fn read_parked(c: borrow Conn, s: borrow Str): Result[IoError, Int] with Net, Suspend {
    var b = bytes_new(16);
    let n = tcp_read(c, b, 0, 16)?;
    print(\"unexpected_read\", len(s), n);
    Ok(n)
}

fn waiter_read(c: Conn): Int with Net, Suspend {
    let s = \"rd_\" + \"live\";
    let r = read_parked(c, s);
    discard c.close();
    match r { Ok(n) => n, Err(_) => 0 - 2 }
}

fn silent_client_r(port: Int, done: Channel[Int]): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect(port)?;
    discard recv(done);
    discard c.close();
    Ok(0)
}

fn silent_client(port: Int, done: Channel[Int]): Int with Net, Suspend {
    match silent_client_r(port, done) { Ok(n) => n, Err(_) => 0 - 3 }
}

fn slow_race_io(): Result[AppError, Int] with Net, Suspend {
    let s = \"race_\" + \"str\";
    let b = bytes_from_str(\"race_buf\");
    with g = open_guard(9)? {
        match tcp_listen(0) {
            Ok(l) => {
                let r = accept_parked(l, s, b);
                discard l.close();
                match r { Ok(v) => Ok(v + g.id), Err(_) => Ok(0 - 1) }
            }
            Err(_) => Ok(0 - 2),
        }
    }
}

fn slow_race_branch(): Int with Net, Suspend {
    match slow_race_io() { Ok(n) => n, Err(_) => 0 - 4 }
}

fn fast_race_branch(): Int with Suspend {
    yield();
    yield();
    77
}

fn ok_client_r(port: Int): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect(port)?;
    let b = bytes_from_str(\"ping\");
    let w = tcp_write(c, b, 0, 4);
    discard c.close();
    w
}

fn ok_client(port: Int): Int with Net, Suspend {
    match ok_client_r(port) { Ok(n) => n, Err(_) => 0 - 5 }
}

fn after_exchange(): Result[IoError, Int] with Net, Suspend, Spawn {
    let l = tcp_listen(0)?;
    let p = match tcp_listener_port(l) {
        Ok(v) => v,
        Err(e) => { discard l.close(); return Err(e); }
    };
    let ch = spawn ok_client(p);
    let a = match tcp_accept(l) {
        Ok(v) => v,
        Err(e) => { discard l.close(); discard ch.join(); return Err(e); }
    };
    discard l.close();
    var buf = bytes_new(8);
    let r = tcp_read(a, buf, 0, 8);
    discard a.close();
    let n = r?;
    print(\"after_ok\", n, ch.join());
    Ok(n)
}

fn run(): Result[IoError, Int] with Net, Suspend, Spawn {
    let h1 = spawn waiter_accept();
    yield();
    yield();
    cancel(h1);
    yield();

    let done: Channel[Int] = channel(1, Block);
    let l2 = tcp_listen(0)?;
    let p2 = match tcp_listener_port(l2) {
        Ok(v) => v,
        Err(e) => { discard l2.close(); return Err(e); }
    };
    let c2 = spawn silent_client(p2, done.clone());
    let a2 = match tcp_accept(l2) {
        Ok(v) => v,
        Err(e) => { discard l2.close(); discard send(done, 1); discard c2.join(); return Err(e); }
    };
    discard l2.close();
    let h2 = spawn waiter_read(a2);
    yield();
    yield();
    cancel(h2);
    yield();
    yield();
    discard send(done, 1);
    let c2_r = c2.join();

    let rw = race(slow_race_branch, fast_race_branch);
    let ex = after_exchange()?;
    print(\"summary\", c2_r, rw, ex);
    Ok(rw + ex)
}

pub fn main() with Net, Suspend, Spawn {
    print(run());
}
",
    ),
    (
        "b2146_stdin_read_net_deadline_and_live_across_io",
        "enum AppError { Bad }
impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }

resource type TagRes closes AppError {
    id: Int,
    tag: Str,
    on_unwind(self) {
        print(\"uw_tag\", self.id, self.tag);
        discard self.close();
    }
}

unique type Boxed { label: Str, buf: Bytes }

fn open_tag(id: Int): Result[AppError, TagRes] {
    Ok(TagRes { id: id, tag: \"live_\" + \"tag\" })
}

fn quick_writer_r(port: Int): Result[IoError, Int] with Net, Suspend {
    let c = tcp_connect(port)?;
    let msg = bytes_from_str(\"ping\");
    let w = tcp_write(c, msg, 0, 4);
    discard c.close();
    w
}

fn quick_writer(port: Int): Int with Net, Suspend {
    match quick_writer_r(port) { Ok(n) => n, Err(_) => 0 - 1 }
}

fn run_live(): Result[AppError, Int] with Disk, Net, Suspend, Spawn {
    var sin = bytes_new(16);
    let sin_n = match stdin_read(sin, 0, 16) {
        Ok(n) => n,
        Err(_) => 0 - 1,
    };

    let s = \"keep_\" + \"str\";
    var b = bytes_new(4);
    bytes_set(b, 0, 21);
    let bx = Boxed { label: \"bx_\" + \"1\", buf: bytes_from_str(\"bxbuf\") };
    let opt_b: Option[Bytes] = Some(bytes_new(3));

    with tr = open_tag(12)? {
        let to_timed = match tcp_listen(0) {
            Ok(lt) => {
                net_deadline(40);
                let acc = tcp_accept(lt);
                net_deadline(0);
                discard lt.close();
                match acc {
                    Ok(c) => { discard c.close(); 0 }
                    Err(IoError::TimedOut) => 1,
                    Err(_) => 2,
                }
            }
            Err(_) => 0 - 1,
        };

        let got_n = match tcp_listen(0) {
            Ok(l) => {
                let p = match tcp_listener_port(l) {
                    Ok(v) => v,
                    Err(_) => 0 - 1,
                };
                if p > 0 {
                    let ch = spawn quick_writer(p);
                    match tcp_accept(l) {
                        Ok(a) => {
                            discard l.close();
                            var rbuf = bytes_new(8);
                            net_deadline(5000);
                            let r = tcp_read(a, rbuf, 0, 8);
                            net_deadline(0);
                            discard a.close();
                            let w_res = ch.join();
                            match r {
                                Ok(n) => n + w_res,
                                Err(_) => 0 - 2,
                            }
                        }
                        Err(_) => { discard l.close(); discard ch.join(); 0 - 3 }
                    }
                } else {
                    discard l.close();
                    0 - 4
                }
            }
            Err(_) => 0 - 1,
        };

        let opt_n = match opt_b { Some(x) => bytes_len(x), None => 0 };
        let live_sum = len(s) + widen(bytes_get(b, 0)) + len(bx.label) + bytes_len(bx.buf) + opt_n + tr.id;
        print(\"live_io\", sin_n, to_timed, got_n, live_sum);
        Ok(sin_n + to_timed + got_n + live_sum)
    }
}

pub fn main() with Disk, Net, Suspend, Spawn {
    print(run_live());
}
",
    ),
];

#[test]
fn b2146_io_suspend_points_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2146");
    let mut cases: Vec<(String, PathBuf)> = Vec::new();
    for (name, src) in B2146_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2146 case");
        cases.push(((*name).to_string(), path));
    }

    let expected: &[(&str, &[&str])] = &[
        ("b2146_tcp_echo_loopback_ephemeral", &["round true 5 5", "round true 21 21", "Ok(52)"]),
        ("b2146_tcp_listen_at_connect_to_chunks_and_errors", &["bad_args true true true", "closed_err true true", "peer_closed 0", "chunks 1500 1500", "Ok(3000)"]),
        ("b2146_tcp_sendfile_loopback_and_edges", &["sf_edges 10 0 0 -1 -1 0 100", "sf_client 110 90 99", "Ok(220)"]),
        ("b2146_io_cancel_race_and_live_cleanup", &["uw_guard 9 g_uw 4", "after_ok 4 4", "summary 0 77 4", "Ok(81)"]),
        ("b2146_stdin_read_net_deadline_and_live_across_io", &["live_io 0 1 8 53", "Ok(62)"]),
    ];

    let mut failures = Vec::new();
    for (name, path) in &cases {
        // 1. Verify the interpreter runs cleanly on every case (socket calls return `Err(IoError::Failed)` cleanly).
        let mut interp_trace = Command::new(BIN);
        interp_trace.env("CAIMAN_TRACE", "on").current_dir(&scratch).arg(path);
        let (_, i_code, i_err) = run_text(&mut interp_trace, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter (trace) failed: {}", i_err.trim());

        let mut interp_plain = Command::new(BIN);
        interp_plain.current_dir(&scratch).arg(path);
        let (_, i_plain_code, i_plain_err) = run_text(&mut interp_plain, &format!("{name}: interpreter"));
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        // 2. Verify AST C (-O0 ASan/UBSan/LSan + CAIMAN_STATS=1 + CAIMAN_EPOLL=0/1, plus -O2) builds and runs cleanly with 0 leaks.
        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));
        let ast_san_run = build_and_run(name, &ast_san_c, &scratch, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        let ast_san_out = String::from_utf8_lossy(&ast_san_run.0);
        assert!(!ast_san_out.contains("unexpected_"), "{name}: AST -O0 hit unexpected branch:\n{ast_san_out}");

        let ast_o2_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_o2_bin).arg(&ast_san_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let mut ast_o2_cmd = Command::new(&ast_o2_bin);
        ast_o2_cmd.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
        let (ast_o2_out, ast_o2_code, ast_o2_err) = run_text(&mut ast_o2_cmd, &format!("{name}: ast -O2"));
        assert_eq!(ast_o2_code, Some(0), "{name}: ast -O2 failed: {ast_o2_err}");
        let ast_o2_live = parse_stats_counts(&ast_o2_err)[2].expect("ast -O2 live count");
        let ast_o2_text = String::from_utf8_lossy(&ast_o2_out);
        for want in expected.iter().find(|(k, _)| k == name).expect("expected output").1 {
            assert!(ast_o2_text.contains(want), "{name}: AST -O2 missing `{want}` in:\n{ast_o2_text}");
        }
        let _ = fs::remove_file(&ast_o2_bin);

        // 3. AST C vs MIR-O0 / MIR-O1 C parity (ASan/UBSan/LSan + CAIMAN_STATS=1).
        let mut step3_ok = true;
        if name == "b2146_tcp_sendfile_loopback_and_edges" {
            // MIR skips `Borrow`-param slot registration and unregisters closed slots (B-2147), so it allocates <= AST's blocks.
            let mut mir_c_files = Vec::new();
            for opt in ["0", "1"] {
                let c = scratch.join(format!("{name}_san_m{opt}.c"));
                let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                    Ok(o) => o,
                    Err(m) => {
                        failures.push(m);
                        step3_ok = false;
                        break;
                    }
                };
                if o.status.code() != Some(0) {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    let forms = refused_forms(&stderr);
                    failures.push(if forms.is_empty() {
                        format!("{name}: --from-mir (MIR-O{opt}) failed: {}", stderr.trim())
                    } else {
                        format!("{name}: refused by MIR emitter ({})", forms.join(", "))
                    });
                    let _ = fs::remove_file(&c);
                    step3_ok = false;
                    break;
                }
                mir_c_files.push((opt, c));
            }
            if step3_ok {
                for (opt, c) in &mir_c_files {
                    match build_and_run(name, c, &scratch, &format!("mir{opt}_san")) {
                        Ok(r) => {
                            let stderr = String::from_utf8_lossy(&r.1);
                            if r.0 != ast_san_run.0 {
                                failures.push(format!("{name}: stdout/trace differs (MIR-O{opt})"));
                                step3_ok = false;
                            } else if r.2 != ast_san_run.2 {
                                failures.push(format!("{name}: exit status {:?}, AST emitter {:?} (MIR-O{opt})", r.2, ast_san_run.2));
                                step3_ok = false;
                            } else if r.1 != ast_san_run.1 {
                                failures.push(format!("{name}: stderr differs (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                                step3_ok = false;
                            } else if stderr.contains("runtime error: ") || stderr.contains("AddressSanitizer") || stderr.contains("LeakSanitizer") {
                                failures.push(format!("{name}: sanitizer report (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                                step3_ok = false;
                            } else if r.3[0].is_none() || ast_san_run.3[0].is_none() || r.3[2].is_none() || ast_san_run.3[2].is_none() || r.3[0] > ast_san_run.3[0] || r.3[2] > ast_san_run.3[2] {
                                failures.push(format!("{name}: block counts exceed AST (MIR-O{opt}): allocs/frees/live {:?} against AST {:?}", r.3, ast_san_run.3));
                                step3_ok = false;
                            }
                        }
                        Err(m) => {
                            failures.push(m);
                            step3_ok = false;
                        }
                    }
                }
            }
            for (_, c) in mir_c_files {
                let _ = fs::remove_file(c);
            }
        } else if name == "b2146_io_cancel_race_and_live_cleanup" {
            // Loopback connect vs accept scheduling makes `CAIMAN_TRACE=on` step lines non-deterministic, so compare without tracing across both reactors.
            let ast_san_bin = scratch.join(format!("{name}_ast_san_notrace"));
            let ast_san_cc = cc_cmd().arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&ast_san_bin).arg(&ast_san_c).arg("-lm").output().expect("gcc ast -O0");
            assert!(ast_san_cc.status.success(), "{name}: gcc ast -O0 failed: {}", String::from_utf8_lossy(&ast_san_cc.stderr));
            let mut ast_runs: Vec<(&str, Vec<u8>, Option<i32>, Vec<Option<u64>>)> = Vec::new();
            for ep in ["0", "1"] {
                let mut cmd = Command::new(&ast_san_bin);
                cmd.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_EPOLL", ep).env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
                let (out, code, err) = run_text(&mut cmd, &format!("{name}: ast -O0 CAIMAN_EPOLL={ep}"));
                assert_eq!(code, Some(0), "{name}: ast -O0 (epoll={ep}) failed: {err}");
                assert!(
                    !err.contains("runtime error: ") && !err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("buffer overflow detected"),
                    "{name}: ast -O0 (epoll={ep}) sanitizer report: {err}"
                );
                let counts = parse_stats_counts(&err);
                assert!(counts[0].is_some() && counts[2].is_some(), "{name}: ast -O0 (epoll={ep}) missing stats: {err}");
                ast_runs.push((ep, out, code, counts));
            }
            let _ = fs::remove_file(&ast_san_bin);

            for opt in ["0", "1"] {
                let c = scratch.join(format!("{name}_san_m{opt}.c"));
                let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                    Ok(o) => o,
                    Err(m) => {
                        failures.push(m);
                        step3_ok = false;
                        continue;
                    }
                };
                if o.status.code() != Some(0) {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    let forms = refused_forms(&stderr);
                    failures.push(if forms.is_empty() {
                        format!("{name}: --from-mir (MIR-O{opt}) failed: {}", stderr.trim())
                    } else {
                        format!("{name}: refused by MIR emitter ({})", forms.join(", "))
                    });
                    let _ = fs::remove_file(&c);
                    step3_ok = false;
                    continue;
                }
                let bin = scratch.join(format!("{name}_san_m{opt}"));
                let mut gcc = cc_cmd();
                gcc.arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&bin).arg(&c).arg("-lm");
                match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O0")) {
                    Ok(g) if g.status.success() => {}
                    Ok(g) => {
                        failures.push(format!("{name} (MIR-O{opt}, -O0): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                        let _ = fs::remove_file(&c);
                        step3_ok = false;
                        continue;
                    }
                    Err(m) => {
                        failures.push(m);
                        let _ = fs::remove_file(&c);
                        step3_ok = false;
                        continue;
                    }
                }
                for (ep, ast_out, ast_code, ast_counts) in &ast_runs {
                    let mut run = Command::new(&bin);
                    run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_EPOLL", *ep).env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
                    let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O0 CAIMAN_EPOLL={ep}"));
                    let counts = parse_stats_counts(&err);
                    if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                        failures.push(format!("{name} (MIR-O{opt}, -O0, epoll={ep}): sanitizer report: {}", err.lines().next().unwrap_or("")));
                        step3_ok = false;
                    } else if out != *ast_out || code != *ast_code {
                        failures.push(format!("{name} (MIR-O{opt}, -O0, epoll={ep}): prints {:?} (exit {code:?}), ast -O0 {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(ast_out)));
                        step3_ok = false;
                    } else if counts[0].is_none() || counts[2].is_none() || counts[0] > ast_counts[0] || counts[2] > ast_counts[2] {
                        failures.push(format!("{name} (MIR-O{opt}, -O0, epoll={ep}): block counts exceed AST: allocs/frees/live {:?} against AST {:?}", counts, ast_counts));
                        step3_ok = false;
                    }
                }
                let _ = fs::remove_file(&bin);
                let _ = fs::remove_file(&c);
            }
        } else {
            match check(path, &scratch) {
                Outcome::Same(refused, _) if refused.is_empty() => {}
                Outcome::Same(refused, _) => {
                    failures.push(format!("{name}: refused at one MIR level: {refused:?}"));
                    step3_ok = false;
                }
                Outcome::Refused(forms) => {
                    failures.push(format!("{name}: refused by MIR emitter ({})", forms.join(", ")));
                    step3_ok = false;
                }
                Outcome::NotComparable => {
                    failures.push(format!("{name}: AST emitter or front end rejected the program"));
                    step3_ok = false;
                }
                Outcome::KnownVerify => {
                    failures.push(format!("{name}: unexpected KnownVerify"));
                    step3_ok = false;
                }
                Outcome::Failed(m) => {
                    failures.push(m);
                    step3_ok = false;
                }
            }
        }
        let _ = fs::remove_file(&ast_san_c);
        if !step3_ok {
            continue;
        }

        // 4. MIR-O0 / MIR-O1 -O2 across both reactor modes (`CAIMAN_EPOLL=0` and `1`), 0 leaks and identical output to AST -O2.
        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_o2_m{opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt}, -O2)")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                failures.push(format!("{name} (MIR-O{opt}, -O2): emit failed ({:?}): {}", o.status.code(), String::from_utf8_lossy(&o.stderr).trim()));
                let _ = fs::remove_file(&c);
                continue;
            }
            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {}
                Ok(g) => {
                    failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
                    let _ = fs::remove_file(&c);
                    continue;
                }
                Err(m) => {
                    failures.push(m);
                    let _ = fs::remove_file(&c);
                    continue;
                }
            }
            for ep in ["0", "1"] {
                let mut run = Command::new(&bin);
                run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_EPOLL", ep).env("CAIMAN_STACK_MB", "1024").current_dir(&scratch);
                let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2 CAIMAN_EPOLL={ep}"));
                let counts = parse_stats_counts(&err);
                if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                    failures.push(format!("{name} (MIR-O{opt}, -O2, epoll={ep}): sanitizer report: {}", err.lines().next().unwrap_or("")));
                } else if out != ast_o2_out || code != Some(0) {
                    failures.push(format!("{name} (MIR-O{opt}, -O2, epoll={ep}): prints {:?} (exit {code:?}), ast -O2 {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&ast_o2_out)));
                } else if let Some(live) = counts[2] {
                    if live > ast_o2_live {
                        failures.push(format!("{name} (MIR-O{opt}, -O2, epoll={ep}): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                    } else {
                        eprintln!("  PASS {name} (MIR-O{opt}, -O2, epoll={ep}): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                    }
                } else {
                    failures.push(format!("{name} (MIR-O{opt}, -O2, epoll={ep}): missing stats line in stderr: {}", err.trim()));
                }
            }
            let _ = fs::remove_file(&bin);
            let _ = fs::remove_file(&c);
        }
    }

    eprintln!("B-2146 cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "B-2146 MIR emitter failures:\n{}", failures.join("\n"));
}

/// B-2152 (`--from-mir` stage 2: file, directory, and path builtins):
/// - File lifecycle (`file_create`, `file_open`, `file_open_append`, `file_open_read`, `file_append`, `file_read_at`,
///   `file_sync`, `file_size`, `file_truncate`, `file_mtime`, `file_unlink`, `close()`), including `Result[IoError, ...]`
///   errors (`NotFound`, `Denied`, `Failed`), edge offsets (0, middle, at EOF, past EOF, negative pos/size), capacity-grown
///   `bytes_with_cap` buffers on `file_read_at`, and reading through an unlinked open handle.
/// - Directory and atomic file builtins (`dir_create`, `dir_sync`, `dir_list`, `dir_lock`, `file_rename`, `file_replace`)
///   with sorted length-prefixed entry decoding, lock contention and release, rename overwrite with open reader, and error paths.
/// - Resource `with` / `?` / loop `break` / `spawn`+`cancel` `on_unwind` cleanup holding open `File` handles, plus `path_from_bytes`
///   success and `ConvertError` (`Short`, `Format`) paths.
const B2152_CASES: &[(&str, &str)] = &[
    (
        "b2152_file_lifecycle_and_edges",
        "fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => \"NotFound\",
        IoError::Denied => \"Denied\",
        IoError::Closed => \"Closed\",
        IoError::TimedOut => \"TimedOut\",
        IoError::Failed => \"Failed\",
    }
}

fn unit_s(r: Result[IoError, Unit]): Str {
    match r { Ok(_) => \"ok\", Err(e) => \"err:\" + cause(e) }
}

fn int_s(r: Result[IoError, Int]): Str {
    match r { Ok(_) => \"ok\", Err(e) => \"err:\" + cause(e) }
}

fn open_s(r: Result[IoError, File]): Str with Disk {
    match r { Ok(f) => { discard f.close(); \"ok\" }, Err(e) => \"err:\" + cause(e) }
}

fn read_n(f: borrow File, pos: Int, b: var Bytes, off: Int, n: Int): Int with Disk {
    match file_read_at(f, pos, b, off, n) {
        Ok(k) => k,
        Err(_) => 0 - 1,
    }
}

fn run(): Result[IoError, Int] with Disk {
    dir_create(\"b2152_f\")?;

    // Missing parent and missing file error paths.
    print(\"open_read_missing\", open_s(file_open_read(\"b2152_f/missing.bin\")));
    print(\"create_no_parent\", open_s(file_create(\"b2152_f/nope/a.bin\")));
    print(\"open_over_dir\", open_s(file_open(\"b2152_f\")));
    print(\"append_over_dir\", open_s(file_open_append(\"b2152_f\")));
    print(\"mtime_missing\", int_s(file_mtime(\"b2152_f/missing.bin\")));

    // file_create + file_append + file_sync + file_size.
    with fc = file_create(\"b2152_f/a.bin\")? {
        let w1 = file_append(fc, bytes_from_str(\"hello\"), 0, 5)?;
        file_sync(fc)?;
        let s1 = file_size(fc)?;
        print(\"create\", w1, s1);
    }

    // file_open preserves existing contents; file_open_append appends at end.
    let so = {
        with fo = file_open(\"b2152_f/a.bin\")? {
            file_size(fo)?
        }
    };
    with fa = file_open_append(\"b2152_f/a.bin\")? {
        let w2 = file_append(fa, bytes_from_str(\"world!\"), 0, 6)?;
        file_sync(fa)?;
        let sa = file_size(fa)?;
        print(\"append\", so, w2, sa);
    }

    // file_open (creates if absent) + file_truncate (shrink, extend, negative, read-only).
    with fn_ = file_open(\"b2152_f/b.bin\")? {
        let s_new = file_size(fn_)?;
        discard file_append(fn_, bytes_from_str(\"abcdef\"), 0, 6)?;
        file_truncate(fn_, 3)?;
        let s_sh = file_size(fn_)?;
        file_truncate(fn_, 5)?;
        let s_ex = file_size(fn_)?;
        print(\"neg_trunc\", unit_s(file_truncate(fn_, 0 - 1)));
        print(\"trunc\", s_new, s_sh, s_ex);
    }

    // Read-only handle refuses writes/truncates and handles edge offsets cleanly.
    var len_after = 0;
    var s_unlinked = 0;
    with fr = file_open_read(\"b2152_f/a.bin\")? {
        print(\"ro_append\", int_s(file_append(fr, bytes_from_str(\"x\"), 0, 1)));
        print(\"ro_trunc\", unit_s(file_truncate(fr, 0)));

        var cap_buf = bytes_with_cap(32);
        let r_head = read_n(fr, 0, cap_buf, 0, 5);
        let r_tail = read_n(fr, 5, cap_buf, 5, 16);
        len_after = bytes_len(cap_buf);
        let r_eof = read_n(fr, 11, cap_buf, 0, 4);
        let r_past = read_n(fr, 99, cap_buf, 0, 4);
        let r_neg = match file_read_at(fr, 0 - 1, cap_buf, 0, 2) {
            Ok(k) => k,
            Err(_) => 0 - 9,
        };
        print(\"reads\", r_head, r_tail, len_after, bytes_eq_str(cap_buf, \"helloworld!\"), r_eof, r_past, r_neg);

        // file_mtime on file and dir (positive without printing wall-clock value).
        let mt_f = file_mtime(\"b2152_f/a.bin\")?;
        let mt_d = file_mtime(\"b2152_f\")?;
        print(\"mtime_pos\", mt_f > 0, mt_d > 0);

        // file_unlink while reader is still open; second unlink and missing parent are Ok; unlink on dir fails.
        print(\"unlink_ok\", unit_s(file_unlink(\"b2152_f/a.bin\")));
        print(\"unlink_again\", unit_s(file_unlink(\"b2152_f/a.bin\")));
        print(\"unlink_missing_dir\", unit_s(file_unlink(\"b2152_f/nope/z.bin\")));
        print(\"unlink_dir\", match file_unlink(\"b2152_f\") { Ok(_) => \"ok\", Err(_) => \"err\" });
        print(\"open_after_unlink\", open_s(file_open_read(\"b2152_f/a.bin\")));

        var still_buf = bytes_new(11);
        let r_unlinked = read_n(fr, 0, still_buf, 0, 11);
        s_unlinked = file_size(fr)?;
        print(\"unlinked_reader\", r_unlinked, s_unlinked, bytes_eq_str(still_buf, \"helloworld!\"));
    }

    discard file_unlink(\"b2152_f/b.bin\");
    Ok(s_unlinked + len_after)
}

pub fn main() with Disk {
    print(run());
}
",
    ),
    (
        "b2152_dir_ops_lock_rename_replace",
        "fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => \"NotFound\",
        IoError::Denied => \"Denied\",
        IoError::Closed => \"Closed\",
        IoError::TimedOut => \"TimedOut\",
        IoError::Failed => \"Failed\",
    }
}

fn unit_s(r: Result[IoError, Unit]): Str {
    match r { Ok(_) => \"ok\", Err(e) => \"err:\" + cause(e) }
}

fn touch(path: Str, txt: Str): Result[IoError, Int] with Disk {
    with f = file_create(path)? {
        file_append(f, bytes_from_str(txt), 0, len(txt))
    }
}

fn decode_list(b: borrow Bytes): Str {
    var out = \"\";
    var pos = 0;
    while pos < bytes_len(b) {
        let n = widen(bytes_get_i16(b, pos));
        match path_from_bytes(slice(b, pos + 2, n)) {
            Ok(s) => { out = out + s + \",\"; },
            Err(_) => { out = out + \"?,\"; },
        }
        pos = pos + 2 + n;
    }
    out
}

fn run(): Result[IoError, Int] with Disk {
    // dir_create idempotency and error paths.
    print(\"mkdir_nested\", unit_s(dir_create(\"b2152_d/sub/leaf\")));
    print(\"mkdir_again\", unit_s(dir_create(\"b2152_d/sub/leaf\")));
    print(\"sync_empty\", unit_s(dir_sync(\"b2152_d/sub/leaf\")));
    print(\"sync_missing\", unit_s(dir_sync(\"b2152_d/absent\")));

    let empty_list = dir_list(\"b2152_d/sub/leaf\")?;
    print(\"empty_len\", bytes_len(empty_list));

    discard touch(\"b2152_d/sub/B\", \"B\")?;
    discard touch(\"b2152_d/sub/a\", \"a\")?;
    discard touch(\"b2152_d/sub/a.log\", \"alog\")?;
    discard touch(\"b2152_d/sub/ab\", \"ab\")?;
    dir_sync(\"b2152_d/sub\")?;

    print(\"mkdir_over_file\", unit_s(dir_create(\"b2152_d/sub/a\")));
    print(\"mkdir_below_file\", unit_s(dir_create(\"b2152_d/sub/a/x\")));
    print(\"list_missing\", match dir_list(\"b2152_d/absent\") { Ok(_) => \"ok\", Err(e) => \"err:\" + cause(e) });
    print(\"list_file\", match dir_list(\"b2152_d/sub/a\") { Ok(_) => \"ok\", Err(e) => \"err:\" + cause(e) });

    let listed = dir_list(\"b2152_d/sub\")?;
    print(\"listed\", decode_list(listed));

    // dir_lock contention, release, and missing dir.
    print(\"lock_missing\", match dir_lock(\"b2152_d/absent\") { Ok(l) => { discard l.close(); \"ok\" }, Err(e) => \"err:\" + cause(e) });
    with lk1 = dir_lock(\"b2152_d/sub\")? {
        print(\"lock_held\", match dir_lock(\"b2152_d/sub\") { Ok(l) => { discard l.close(); \"ok\" }, Err(e) => \"err:\" + cause(e) });
    }
    with lk2 = dir_lock(\"b2152_d/sub\")? {
        print(\"lock_reacquired\", \"ok\");
    }

    // file_rename: overwrite target while open reader keeps old bytes, plus error paths.
    discard touch(\"b2152_d/sub/src.txt\", \"new_data\")?;
    discard touch(\"b2152_d/sub/dst.txt\", \"old_data\")?;
    var old_n = 0;
    var old_ok = false;
    with old_rd = file_open_read(\"b2152_d/sub/dst.txt\")? {
        print(\"rename_ok\", unit_s(file_rename(\"b2152_d/sub/src.txt\", \"b2152_d/sub/dst.txt\")));
        print(\"rename_missing\", unit_s(file_rename(\"b2152_d/sub/src.txt\", \"b2152_d/sub/other.txt\")));
        print(\"rename_cross_dir\", unit_s(file_rename(\"b2152_d/sub/dst.txt\", \"b2152_d/dst.txt\")));
        print(\"rename_onto_dir\", unit_s(file_rename(\"b2152_d/sub/dst.txt\", \"b2152_d/sub/leaf\")));

        var old_buf = bytes_new(8);
        old_n = file_read_at(old_rd, 0, old_buf, 0, 8)?;
        old_ok = bytes_eq_str(old_buf, \"old_data\");
    }
    var new_n = 0;
    var new_ok = false;
    with new_rd = file_open_read(\"b2152_d/sub/dst.txt\")? {
        var new_buf = bytes_new(8);
        new_n = file_read_at(new_rd, 0, new_buf, 0, 8)?;
        new_ok = bytes_eq_str(new_buf, \"new_data\");
    }
    print(\"rename_contents\", old_n, old_ok, new_n, new_ok);

    // file_replace: new file, overwrite existing, error paths.
    print(\"replace_new\", unit_s(file_replace(\"b2152_d/sub/rep.txt\", bytes_from_str(\"rep1\"), 0, 4)));
    print(\"replace_over\", unit_s(file_replace(\"b2152_d/sub/rep.txt\", bytes_from_str(\"rep22\"), 0, 5)));
    print(\"replace_no_parent\", unit_s(file_replace(\"b2152_d/absent/rep.txt\", bytes_from_str(\"x\"), 0, 1)));
    print(\"replace_onto_dir\", unit_s(file_replace(\"b2152_d/sub/leaf\", bytes_from_str(\"x\"), 0, 1)));
    let rep_n = {
        with rep_rd = file_open_read(\"b2152_d/sub/rep.txt\")? {
            var rep_buf = bytes_new(5);
            let n = file_read_at(rep_rd, 0, rep_buf, 0, 5)?;
            print(\"replace_read\", n, bytes_eq_str(rep_buf, \"rep22\"));
            n
        }
    };

    discard file_unlink(\"b2152_d/sub/B\");
    discard file_unlink(\"b2152_d/sub/a\");
    discard file_unlink(\"b2152_d/sub/a.log\");
    discard file_unlink(\"b2152_d/sub/ab\");
    discard file_unlink(\"b2152_d/sub/dst.txt\");
    discard file_unlink(\"b2152_d/sub/rep.txt\");
    Ok(rep_n + new_n)
}

pub fn main() with Disk {
    print(run());
}
",
    ),
    (
        "b2152_with_unwind_and_path_from_bytes",
        "resource type FileGuard closes IoError {
    id: Int,
    f: File,
    on_unwind(self) {
        print(\"uw_file\", self.id);
        let FileGuard { id, f } = self;
        discard f.close();
    }
}

fn conv_kind(e: ConvertError): Str {
    match e {
        ConvertError::Range => \"Range\",
        ConvertError::Format => \"Format\",
        ConvertError::Short => \"Short\",
    }
}

fn conv_s(b: borrow Bytes): Str {
    match path_from_bytes(b) {
        Ok(s) => \"ok:\" + s,
        Err(e) => \"err:\" + conv_kind(e),
    }
}

fn with_normal(p: Str): Result[IoError, Int] with Disk {
    with fl = file_open_read(p)? {
        let sz = file_size(fl)?;
        Ok(sz)
    }
}

fn with_try_err(p: Str): Result[IoError, Int] with Disk {
    with fl = file_open_read(p)? {
        let _ = file_append(fl, bytes_from_str(\"x\"), 0, 1)?;
        Ok(99)
    }
}

fn with_early_ret_and_break(p: Str, k: Int): Result[IoError, Int] with Disk {
    var total = 0;
    var i = 0;
    while i < 3 {
        with fl = file_open_read(p)? {
            let sz = file_size(fl)?;
            if k == 1 && i == 1 {
                return Ok(total + sz + 100);
            }
            total = total + sz;
            if i == 1 {
                break;
            }
        }
        i = i + 1;
    }
    Ok(total)
}

fn parked_guard(p: Str, ch: Channel[Int]): Result[IoError, Int] with Disk, Suspend {
    with fg = Ok(FileGuard { id: 7, f: file_open_read(p)? })? {
        discard send(ch, 1);
        while true {
            yield();
        }
        Ok(fg.id)
    }
}

fn worker_uw(p: Str, ch: Channel[Int]): Int with Disk, Suspend {
    match parked_guard(p, ch) {
        Ok(n) => n,
        Err(_) => 0 - 1,
    }
}

fn run(): Result[IoError, Int] with Disk, Spawn, Suspend {
    dir_create(\"b2152_w\")?;
    with f = file_create(\"b2152_w/data.bin\")? {
        discard file_append(f, bytes_from_str(\"01234567\"), 0, 8)?;
    }

    print(\"with_ok\", with_normal(\"b2152_w/data.bin\"));
    print(\"with_missing\", with_normal(\"b2152_w/none.bin\"));
    print(\"with_err\", with_try_err(\"b2152_w/data.bin\"));
    print(\"with_break\", with_early_ret_and_break(\"b2152_w/data.bin\", 0));
    print(\"with_ret\", with_early_ret_and_break(\"b2152_w/data.bin\", 1));

    let ch: Channel[Int] = channel(1, Block);
    let h = spawn worker_uw(\"b2152_w/data.bin\", ch);
    discard recv(ch);
    cancel(h);
    yield();

    // path_from_bytes cases: valid ASCII/UTF-8, slice, empty (Short), embedded NUL (Format), invalid UTF-8 (Format).
    print(\"p_ascii\", conv_s(bytes_from_str(\"seg/001.log\")));
    print(\"p_utf8\", conv_s(bytes_from_str(\"café\")));
    let sl = bytes_from_str(\"xxabyy\");
    print(\"p_slice\", conv_s(slice(sl, 2, 2)));
    print(\"p_empty\", conv_s(bytes_new(0)));

    var nul = bytes_new(3);
    bytes_set(nul, 0, 97);
    bytes_set(nul, 1, 0);
    bytes_set(nul, 2, 98);
    print(\"p_nul\", conv_s(nul));

    var bad = bytes_new(2);
    bytes_set(bad, 0, 97);
    bytes_set(bad, 1, 255);
    print(\"p_bad\", conv_s(bad));

    discard file_unlink(\"b2152_w/data.bin\");
    Ok(1)
}

pub fn main() with Disk, Spawn, Suspend {
    print(run());
}
",
    ),
];

#[test]
fn b2152_file_and_dir_builtins_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2152");
    let mut cases: Vec<(String, PathBuf)> = Vec::new();
    for (name, src) in B2152_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2152 case");
        cases.push(((*name).to_string(), path));
    }

    let expected: &[(&str, &[&str])] = &[
        (
            "b2152_file_lifecycle_and_edges",
            &[
                "open_read_missing err:NotFound",
                "create_no_parent err:NotFound",
                "open_over_dir err:Failed",
                "append_over_dir err:Failed",
                "mtime_missing err:NotFound",
                "create 5 5",
                "append 5 6 11",
                "neg_trunc err:Failed",
                "trunc 0 3 5",
                "ro_append err:Denied",
                "ro_trunc err:Denied",
                "reads 5 6 11 true 0 0 -9",
                "mtime_pos true true",
                "unlink_ok ok",
                "unlink_again ok",
                "unlink_missing_dir ok",
                "unlink_dir err",
                "open_after_unlink err:NotFound",
                "unlinked_reader 11 11 true",
                "Ok(22)",
            ],
        ),
        (
            "b2152_dir_ops_lock_rename_replace",
            &[
                "mkdir_nested ok",
                "mkdir_again ok",
                "sync_empty ok",
                "sync_missing err:NotFound",
                "empty_len 0",
                "mkdir_over_file err:Failed",
                "mkdir_below_file err:NotFound",
                "list_missing err:NotFound",
                "list_file err:NotFound",
                "listed B,a,a.log,ab,leaf,",
                "lock_missing err:NotFound",
                "lock_held err:Failed",
                "lock_reacquired ok",
                "rename_ok ok",
                "rename_missing err:NotFound",
                "rename_cross_dir err:Failed",
                "rename_onto_dir err:Failed",
                "rename_contents 8 true 8 true",
                "replace_new ok",
                "replace_over ok",
                "replace_no_parent err:NotFound",
                "replace_onto_dir err:Failed",
                "replace_read 5 true",
                "Ok(13)",
            ],
        ),
        (
            "b2152_with_unwind_and_path_from_bytes",
            &[
                "with_ok Ok(8)",
                "with_missing Err(IoError::NotFound)",
                "with_err Err(IoError::Denied)",
                "with_break Ok(16)",
                "with_ret Ok(116)",
                "uw_file 7",
                "p_ascii ok:seg/001.log",
                "p_utf8 ok:café",
                "p_slice ok:ab",
                "p_empty err:Short",
                "p_nul err:Format",
                "p_bad err:Format",
                "Ok(1)",
            ],
        ),
    ];

    let isolated_dir = |tag: &str| {
        let dir = scratch.join(format!("work_{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create isolated work dir");
        dir
    };

    let mut failures = Vec::new();
    for (name, path) in &cases {
        // 1. Interpreter (CAIMAN_TRACE=on and plain) in isolated working dirs.
        let interp_trace_dir = isolated_dir(&format!("{name}_interp_trace"));
        let mut interp_trace_cmd = Command::new(BIN);
        interp_trace_cmd.env("CAIMAN_TRACE", "on").current_dir(&interp_trace_dir).arg(path);
        let (i_trace_out, i_code, i_err) = run_text(&mut interp_trace_cmd, &format!("{name}: interpreter (trace)"));
        let _ = fs::remove_dir_all(&interp_trace_dir);
        assert_eq!(i_code, Some(0), "{name}: interpreter (trace) failed: {}", i_err.trim());

        let interp_plain_dir = isolated_dir(&format!("{name}_interp_plain"));
        let mut interp_plain_cmd = Command::new(BIN);
        interp_plain_cmd.current_dir(&interp_plain_dir).arg(path);
        let (i_out, i_plain_code, i_plain_err) = run_text(&mut interp_plain_cmd, &format!("{name}: interpreter"));
        let _ = fs::remove_dir_all(&interp_plain_dir);
        assert_eq!(i_plain_code, Some(0), "{name}: plain interpreter failed: {}", i_plain_err.trim());

        // 2. AST C (-O0 ASan/UBSan/LSan + CAIMAN_TRACE=on + CAIMAN_STATS=1, and -O2).
        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_san_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c (ASan)")).expect("ast emit");
        assert!(ast_san_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_san_emit.stderr));

        let ast_san_dir = isolated_dir(&format!("{name}_ast_san"));
        let ast_san_run = build_and_run(name, &ast_san_c, &ast_san_dir, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_dir_all(&ast_san_dir);
        let ast_san_stderr = String::from_utf8_lossy(&ast_san_run.1);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed: {ast_san_stderr}");
        assert_eq!(strip_stack_trace_line(&ast_san_run.0), i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        assert!(
            !ast_san_stderr.contains("runtime error: ") && !ast_san_stderr.contains("AddressSanitizer") && !ast_san_stderr.contains("LeakSanitizer"),
            "{name}: AST -O0 sanitizer report: {ast_san_stderr}"
        );
        assert!(
            ast_san_run.3[0].is_some() && ast_san_run.3[2].is_some(),
            "{name}: AST -O0 missing stats: {ast_san_stderr}"
        );

        let ast_o2_bin = scratch.join(format!("{name}_o2_ast"));
        let ast_cc = cc_cmd().args(["-O2", "-w"]).arg("-o").arg(&ast_o2_bin).arg(&ast_san_c).arg("-lm").output().expect("gcc ast -O2");
        assert!(ast_cc.status.success(), "{name}: gcc ast -O2 failed");
        let ast_o2_dir = isolated_dir(&format!("{name}_ast_o2"));
        let mut ast_o2_cmd = Command::new(&ast_o2_bin);
        ast_o2_cmd.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&ast_o2_dir);
        let (ast_o2_out, ast_o2_code, ast_o2_err) = run_text(&mut ast_o2_cmd, &format!("{name}: ast -O2"));
        let _ = fs::remove_dir_all(&ast_o2_dir);
        let _ = fs::remove_file(&ast_o2_bin);
        let _ = fs::remove_file(&ast_san_c);
        assert_eq!(ast_o2_code, Some(0), "{name}: ast -O2 failed: {ast_o2_err}");
        assert_eq!(ast_o2_out, i_out, "{name}: ast -O2 stdout differs from interpreter");
        let ast_o2_live = parse_stats_counts(&ast_o2_err)[2].expect("ast -O2 live count");
        let ast_o2_text = String::from_utf8_lossy(&ast_o2_out);
        for want in expected.iter().find(|(k, _)| k == name).expect("expected output").1 {
            assert!(ast_o2_text.contains(want), "{name}: AST -O2 missing `{want}` in:\n{ast_o2_text}");
        }

        // 3. MIR-O0 / MIR-O1 parity (ASan/UBSan/LSan + CAIMAN_TRACE=on + CAIMAN_STATS=1, and -O2).
        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_m{opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                let stderr = String::from_utf8_lossy(&o.stderr);
                let forms = refused_forms(&stderr);
                failures.push(if forms.is_empty() {
                    format!("{name} (MIR-O{opt}): --from-mir failed: {}", stderr.trim())
                } else {
                    format!("{name} (MIR-O{opt}): refused by MIR emitter ({})", forms.join(", "))
                });
                let _ = fs::remove_file(&c);
                continue;
            }

            let mir_san_dir = isolated_dir(&format!("{name}_mir{opt}_san"));
            match build_and_run(name, &c, &mir_san_dir, &format!("mir{opt}_san")) {
                Ok(r) => {
                    let stderr = String::from_utf8_lossy(&r.1);
                    if r.0 != ast_san_run.0 {
                        failures.push(format!("{name}: stdout/trace differs (MIR-O{opt})"));
                    } else if r.2 != ast_san_run.2 {
                        failures.push(format!("{name}: exit status {:?}, AST emitter {:?} (MIR-O{opt})", r.2, ast_san_run.2));
                    } else if r.1 != ast_san_run.1 {
                        failures.push(format!("{name}: stderr differs (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                    } else if stderr.contains("runtime error: ") || stderr.contains("AddressSanitizer") || stderr.contains("LeakSanitizer") {
                        failures.push(format!("{name}: sanitizer report (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                    } else if r.3[0] != ast_san_run.3[0] || r.3[2] > ast_san_run.3[2] {
                        failures.push(format!("{name}: block counts differ (MIR-O{opt}): allocs/frees/live {:?} against AST {:?}", r.3, ast_san_run.3));
                    }
                }
                Err(m) => failures.push(m),
            }
            let _ = fs::remove_dir_all(&mir_san_dir);

            let bin = scratch.join(format!("{name}_o2_m{opt}"));
            let mut gcc = cc_cmd();
            gcc.args(["-O2", "-w"]).arg("-o").arg(&bin).arg(&c).arg("-lm");
            match common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("{name}: gcc MIR-O{opt} -O2")) {
                Ok(g) if g.status.success() => {
                    let mir_o2_dir = isolated_dir(&format!("{name}_mir{opt}_o2"));
                    let mut run = Command::new(&bin);
                    run.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS", "1").env("CAIMAN_STACK_MB", "1024").current_dir(&mir_o2_dir);
                    let (out, code, err) = run_text(&mut run, &format!("{name}: MIR-O{opt} -O2"));
                    let _ = fs::remove_dir_all(&mir_o2_dir);
                    let counts = parse_stats_counts(&err);
                    if err.contains("runtime error: ") || err.contains("AddressSanitizer") || err.contains("LeakSanitizer") || err.contains("buffer overflow detected") {
                        failures.push(format!("{name} (MIR-O{opt}, -O2): sanitizer report: {}", err.lines().next().unwrap_or("")));
                    } else if out != i_out || code != Some(0) {
                        failures.push(format!("{name} (MIR-O{opt}, -O2): prints {:?} (exit {code:?}), interpreter {:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&i_out)));
                    } else if let Some(live) = counts[2] {
                        if live > ast_o2_live {
                            failures.push(format!("{name} (MIR-O{opt}, -O2): leaked {} block(s) at exit (live={live}, ast_o2_live={ast_o2_live}; stats={counts:?})", live - ast_o2_live));
                        } else {
                            eprintln!("  PASS {name} (MIR-O{opt}, -O2): allocs={:?} frees={:?} live={live} (ast {ast_o2_live})", counts[0], counts[1]);
                        }
                    } else {
                        failures.push(format!("{name} (MIR-O{opt}, -O2): missing stats line in stderr: {}", err.trim()));
                    }
                    let _ = fs::remove_file(&bin);
                }
                Ok(g) => failures.push(format!("{name} (MIR-O{opt}, -O2): gcc failed: {}", String::from_utf8_lossy(&g.stderr).lines().take(6).collect::<Vec<_>>().join(" | "))),
                Err(m) => failures.push(m),
            }
            let _ = fs::remove_file(&c);
        }
    }

    let _ = fs::remove_dir_all(&scratch);
    eprintln!("B-2152 cases: {} programs, {} failed", cases.len(), failures.len());
    assert!(failures.is_empty(), "B-2152 MIR emitter failures:\n{}", failures.join("\n"));
}

const B2288_CASES: &[(&str, &str)] = &[
    (
        "b2288_window_and_const_be",
        "fn sum_u32_window(b: borrow Bytes): Int {\n\
         \x20   var pos = 0;\n\
         \x20   var acc = 0;\n\
         \x20   while pos + 16 <= bytes_len(b) {\n\
         \x20       acc = acc + widen(bytes_get_u32(b, pos)) + widen(bytes_get_u32(b, pos + 4))\n\
         \x20           + widen(bytes_get_u32(b, pos + 8)) + widen(bytes_get_u32(b, pos + 12));\n\
         \x20       pos = pos + 16;\n\
         \x20   }\n\
         \x20   acc\n\
         }\n\
         fn sum_be_window(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos + 16 <= bytes_len(b) {\n\
         \x20           return bytes_get_be(b, pos, 4) + bytes_get_be(b, pos + 4, 4)\n\
         \x20               + bytes_get_be(b, pos + 8, 4) + bytes_get_be(b, pos + 12, 4);\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0 - 1\n\
         }\n\
         fn fill_be_window(b: var Bytes) {\n\
         \x20   var pos = 0;\n\
         \x20   while pos + 16 <= bytes_len(b) {\n\
         \x20       bytes_put_be(b, pos, 4, pos + 1);\n\
         \x20       bytes_put_be(b, pos + 4, 4, pos + 2);\n\
         \x20       bytes_put_be(b, pos + 8, 4, pos + 3);\n\
         \x20       bytes_put_be(b, pos + 12, 4, pos + 4);\n\
         \x20       pos = pos + 16;\n\
         \x20   }\n\
         }\n\
         fn mix_window(b: borrow Bytes, pos: Int): Int {\n\
         \x20   if pos >= 0 {\n\
         \x20       if pos + 16 <= bytes_len(b) {\n\
         \x20           let a = widen(bytes_get_i8(b, pos));\n\
         \x20           let c = widen(bytes_get_u16(b, pos + 1));\n\
         \x20           let d = widen(bytes_get_u32(b, pos + 4));\n\
         \x20           let e = if bytes_get_u64(b, pos + 8) >= 0 { 1 } else { 0 };\n\
         \x20           return a + c + d + e;\n\
         \x20       }\n\
         \x20   }\n\
         \x20   0\n\
         }\n\
         fn dyn_be(b: borrow Bytes, pos: Int, w: Int): Int { bytes_get_be(b, pos, w) }\n\
         pub fn main() {\n\
         \x20   var b = bytes_new(32);\n\
         \x20   fill_be_window(b);\n\
         \x20   print(\"u32_win\", sum_u32_window(b));\n\
         \x20   print(\"be_win\", sum_be_window(b, 0), sum_be_window(b, 16), sum_be_window(b, 20));\n\
         \x20   print(\"mix_win\", mix_window(b, 0), mix_window(b, 16));\n\
         \x20   print(\"dyn_be\", dyn_be(b, 4, 4), dyn_be(b, 24, 8));\n\
         \x20   let n = 64;\n\
         \x20   let nbytes = (n + 7) / 8;\n\
         \x20   var bm = bytes_new(nbytes);\n\
         \x20   var j = 0;\n\
         \x20   var bsum = 0;\n\
         \x20   while j < nbytes {\n\
         \x20       bytes_put_be(bm, j, 1, j + 1);\n\
         \x20       bsum = bsum + widen(bytes_get(bm, j));\n\
         \x20       j = j + 1;\n\
         \x20   }\n\
         \x20   print(\"bm\", bsum);\n\
         }\n",
    ),
];

fn parse_ops_line(stderr: &str) -> Option<u64> {
    stderr.lines().find_map(|l| l.strip_prefix("ops: ").and_then(|v| v.trim().parse().ok()))
}

#[test]
fn b2288_wide_accessors_match_ast_and_interpreter() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2288");
    let mut cases: Vec<(String, PathBuf)> = vec![
        ("bytes_wide_435_engines".to_string(), manifest_dir().join("tests/programs/bytes_wide_435_engines.cm")),
    ];
    for (name, src) in B2288_CASES {
        let path = scratch.join(format!("{name}.cm"));
        fs::write(&path, src).expect("write b2288 case");
        cases.push(((*name).to_string(), path));
    }
    let k1_small_src = fs::read_to_string(manifest_dir().join("../bench/kernels/k1/kernel.cm"))
        .expect("read k1 kernel")
        .replace("static N: Int = 10000000;", "static N: Int = 64;");
    let k1_path = scratch.join("b2288_k1_small.cm");
    fs::write(&k1_path, k1_small_src).expect("write k1 small");
    cases.push(("b2288_k1_small".to_string(), k1_path));

    let isolated_dir = |tag: &str| {
        let dir = scratch.join(format!("work_{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create isolated work dir");
        dir
    };

    let mut failures = Vec::new();
    for (name, path) in &cases {
        let mut interp_trace_cmd = Command::new(BIN);
        interp_trace_cmd.env("CAIMAN_TRACE", "on").arg(path);
        let (i_trace_out, i_trace_code, i_trace_err) = run_text(&mut interp_trace_cmd, &format!("{name}: interpreter (trace)"));
        assert_eq!(i_trace_code, Some(0), "{name}: interpreter (trace) failed: {}", i_trace_err.trim());

        let mut interp_plain_cmd = Command::new(BIN);
        interp_plain_cmd.env("CAIMAN_OPS", "1").arg(path);
        let (i_out, i_code, i_err) = run_text(&mut interp_plain_cmd, &format!("{name}: interpreter (ops)"));
        assert_eq!(i_code, Some(0), "{name}: interpreter failed: {}", i_err.trim());
        let i_ops = parse_ops_line(&i_err).expect("AST interpreter CAIMAN_OPS=1");

        for opt in ["0", "1"] {
            let mut mir_cmd = Command::new(BIN);
            mir_cmd.env("CAIMAN_MIR_OPT", opt).env("CAIMAN_OPS", "1").arg("--run-mir").arg(path);
            let (m_out, m_code, m_err) = run_text(&mut mir_cmd, &format!("{name}: --run-mir (MIR-O{opt})"));
            if m_code != Some(0) || m_out != i_out {
                failures.push(format!("{name}: --run-mir (MIR-O{opt}) code={m_code:?} err={}", m_err.trim()));
            } else if parse_ops_line(&m_err) != Some(i_ops) {
                failures.push(format!("{name}: Rule T-1 ops mismatch (MIR-O{opt}): {:?} vs AST {}", parse_ops_line(&m_err), i_ops));
            }
        }

        let ast_san_c = scratch.join(format!("{name}_ast_san.c"));
        let ast_emit = emit(path, &[], None, &ast_san_c, &format!("{name}: --emit-c")).expect("ast emit");
        assert!(ast_emit.status.success(), "{name}: AST emit failed: {}", String::from_utf8_lossy(&ast_emit.stderr));
        let ast_san_dir = isolated_dir(&format!("{name}_ast_san"));
        let ast_san_run = build_and_run(name, &ast_san_c, &ast_san_dir, "ast_san").unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_dir_all(&ast_san_dir);
        assert_eq!(ast_san_run.2, Some(0), "{name}: AST -O0 failed");
        assert_eq!(strip_stack_trace_line(&ast_san_run.0), i_trace_out, "{name}: AST -O0 stdout/trace differs from interpreter");
        let _ = fs::remove_file(&ast_san_c);

        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_m{opt}.c"));
            let o = match emit(path, &["--from-mir"], Some(opt), &c, &format!("{name}: --emit-c --from-mir (MIR-O{opt})")) {
                Ok(o) => o,
                Err(m) => {
                    failures.push(m);
                    continue;
                }
            };
            if o.status.code() != Some(0) {
                let stderr = String::from_utf8_lossy(&o.stderr);
                let forms = refused_forms(&stderr);
                failures.push(if forms.is_empty() {
                    format!("{name} (MIR-O{opt}): --from-mir failed: {}", stderr.trim())
                } else {
                    format!("{name} (MIR-O{opt}): refused by MIR emitter ({})", forms.join(", "))
                });
                let _ = fs::remove_file(&c);
                continue;
            }
            let mir_san_dir = isolated_dir(&format!("{name}_mir{opt}_san"));
            match build_and_run(name, &c, &mir_san_dir, &format!("mir{opt}_san")) {
                Ok(r) => {
                    let stderr = String::from_utf8_lossy(&r.1);
                    if r.0 != ast_san_run.0 {
                        failures.push(format!("{name}: stdout/trace differs (MIR-O{opt})"));
                    } else if r.2 != ast_san_run.2 {
                        failures.push(format!("{name}: exit status {:?}, AST emitter {:?} (MIR-O{opt})", r.2, ast_san_run.2));
                    } else if r.1 != ast_san_run.1 {
                        failures.push(format!("{name}: stderr differs (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                    } else if stderr.contains("runtime error: ") || stderr.contains("AddressSanitizer") || stderr.contains("LeakSanitizer") {
                        failures.push(format!("{name}: sanitizer report (MIR-O{opt}): {}", stderr.lines().next().unwrap_or("")));
                    } else if r.3[0] != ast_san_run.3[0] || r.3[2] > ast_san_run.3[2] {
                        failures.push(format!("{name}: block counts differ (MIR-O{opt}): {:?} against AST {:?}", r.3, ast_san_run.3));
                    }
                }
                Err(m) => failures.push(m),
            }
            let _ = fs::remove_dir_all(&mir_san_dir);
            let _ = fs::remove_file(&c);

            // Also verify `--run-c --from-mir` directly.
            let runc_dir = isolated_dir(&format!("{name}_runc{opt}"));
            let mut runc_cmd = Command::new(BIN);
            runc_cmd
                .env("CAIMAN_MIR_OPT", opt)
                .env("CAIMAN_HARDEN", "0")
                .env("CAIMAN_CFLAGS", "-O0 -fsanitize=undefined,address")
                .current_dir(&runc_dir)
                .args(["--run-c", "--from-mir"])
                .arg(path);
            let (rc_out, rc_code, rc_err) = run_text(&mut runc_cmd, &format!("{name}: --run-c --from-mir (MIR-O{opt})"));
            let _ = fs::remove_dir_all(&runc_dir);
            if rc_code != Some(0) || rc_out != i_out || rc_err.contains("runtime error: ") || rc_err.contains("AddressSanitizer") {
                failures.push(format!("{name}: --run-c --from-mir (MIR-O{opt}) failed code={rc_code:?} err={}", rc_err.trim()));
            }
        }
    }

    let _ = fs::remove_dir_all(&scratch);
    assert!(failures.is_empty(), "B-2288 parity failures:\n{}", failures.join("\n"));
}

#[test]
fn b2288_bounds_and_width_edges_agree_across_engines() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c_mir"), "b2288_edges");
    let src = "\
fn argi(i: Int, d: Int): Int { match parse_int(arg(i)) { Ok(v) => v, Err(_) => d } }
fn dyn_get(b: borrow Bytes, pos: Int, w: Int): Int { bytes_get_be(b, pos, w) }
fn dyn_put(b: var Bytes, pos: Int, w: Int, v: Int) { bytes_put_be(b, pos, w, v); }
fn win_guard(b: borrow Bytes, pos: Int): Int {
    if pos >= 0 {
        if pos + 16 <= bytes_len(b) {
            return widen(bytes_get_u32(b, pos + 12));
        }
    }
    0 - 1
}
fn win_unbounded_neg(b: borrow Bytes, pos: Int): Int {
    if pos + 16 <= bytes_len(b) {
        return widen(bytes_get_u32(b, pos));
    }
    0 - 1
}
fn win_off_by_one(b: borrow Bytes, pos: Int): Int {
    if pos >= 0 {
        if pos + 12 <= bytes_len(b) {
            return widen(bytes_get_u32(b, pos + 9));
        }
    }
    0 - 1
}
pub fn main() {
    let k = argi(0, 0);
    var b1 = bytes_new(1);
    var b2 = bytes_new(2);
    var b4 = bytes_new(4);
    var b8 = bytes_new(8);
    var b12 = bytes_new(12);
    var b16 = bytes_new(16);
    if k == 0 { print(widen(bytes_get_i8(b1, 0))); }
    else if k == 1 { print(widen(bytes_get_i8(b1, 1))); }
    else if k == 2 { print(widen(bytes_get_i8(b1, 0 - 1))); }
    else if k == 3 { print(widen(bytes_get_u16(b2, 0))); }
    else if k == 4 { print(widen(bytes_get_u16(b2, 1))); }
    else if k == 5 { print(widen(bytes_get_u16(b2, 0 - 1))); }
    else if k == 6 { print(widen(bytes_get_u32(b4, 0))); }
    else if k == 7 { print(widen(bytes_get_u32(b4, 1))); }
    else if k == 8 { print(widen(bytes_get_u32(b4, 0 - 1))); }
    else if k == 9 { print(bytes_get_u64(b8, 0) == 0); }
    else if k == 10 { print(bytes_get_u64(b8, 1) == 0); }
    else if k == 11 { print(bytes_get_u64(b8, 0 - 1) == 0); }
    else if k == 12 { print(bytes_get_be(b4, 0, 4)); }
    else if k == 13 { print(bytes_get_be(b4, 1, 4)); }
    else if k == 14 { print(bytes_get_be(b4, 0 - 1, 0)); }
    else if k == 15 { print(bytes_get_be(b4, 0 - 1, 9)); }
    else if k == 16 { bytes_put_be(b4, 0, 4, 9); print(bytes_get_be(b4, 0, 4)); }
    else if k == 17 { bytes_put_be(b4, 1, 4, 9); }
    else if k == 18 { bytes_put_be(b4, 0 - 1, 0, 1); }
    else if k == 19 { bytes_put_be(b4, 0 - 1, 9, 1); }
    else if k == 20 { print(dyn_get(b4, 0 - 1, 0)); }
    else if k == 21 { dyn_put(b4, 0 - 1, 9, 1); }
    else if k == 22 { print(win_guard(b16, 9223372036854775800)); }
    else if k == 23 { print(win_unbounded_neg(b16, 0 - 16)); }
    else if k == 24 { print(win_off_by_one(b12, 0)); }
    else { print(win_guard(b16, 0)); }
}
";
    let cm = scratch.join("edges.cm");
    fs::write(&cm, src).expect("write edges.cm");

    let ast_c = scratch.join("edges_ast.c");
    let ast_emit = emit(&cm, &[], None, &ast_c, "edges: --emit-c").expect("ast emit");
    assert!(ast_emit.status.success(), "edges AST emit failed: {}", String::from_utf8_lossy(&ast_emit.stderr));
    let ast_bin = scratch.join("edges_ast_bin");
    let cc_ast = cc_cmd().arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&ast_bin).arg(&ast_c).arg("-lm").output().expect("gcc ast");
    assert!(cc_ast.status.success(), "edges gcc ast failed: {}", String::from_utf8_lossy(&cc_ast.stderr));

    let mut mir_bins: Vec<(&str, PathBuf)> = Vec::new();
    let mut failures = Vec::new();
    for opt in ["0", "1"] {
        let mc = scratch.join(format!("edges_m{opt}.c"));
        let o = emit(&cm, &["--from-mir"], Some(opt), &mc, &format!("edges: --emit-c --from-mir (MIR-O{opt})")).expect("mir emit");
        if o.status.code() != Some(0) {
            failures.push(format!("edges (MIR-O{opt}) refused/failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
            continue;
        }
        let bin = scratch.join(format!("edges_m{opt}_bin"));
        let cc = cc_cmd().arg("-O0").args(&SAN_FLAGS[..4]).arg("-o").arg(&bin).arg(&mc).arg("-lm").output().expect("gcc mir");
        if !cc.status.success() {
            failures.push(format!("edges (MIR-O{opt}) gcc failed: {}", String::from_utf8_lossy(&cc.stderr).lines().take(5).collect::<Vec<_>>().join(" | ")));
            continue;
        }
        mir_bins.push((opt, bin));
    }

    if failures.is_empty() {
        for k in 0..=25 {
            let ks = k.to_string();
            let (ast_out, ast_code, ast_err) = run_text(Command::new(BIN).env("CAIMAN_OPS", "1").arg(&cm).arg(&ks), &format!("edges k={k} interp"));
            let ast_ops = parse_ops_line(&ast_err).expect("AST ops");
            let expect_ok = matches!(k, 0 | 3 | 6 | 9 | 12 | 16 | 25);
            assert_eq!(ast_code == Some(0), expect_ok, "unexpected interp exit for k={k}: code={ast_code:?} err={ast_err}");

            for opt in ["0", "1"] {
                let (m_out, m_code, m_err) = run_text(
                    Command::new(BIN).env("CAIMAN_MIR_OPT", opt).env("CAIMAN_OPS", "1").arg("--run-mir").arg(&cm).arg(&ks),
                    &format!("edges k={k} mir{opt}"),
                );
                if m_out != ast_out || m_code != ast_code || parse_ops_line(&m_err) != Some(ast_ops) {
                    failures.push(format!("k={k} --run-mir (MIR-O{opt}) mismatch: code={m_code:?}/{ast_code:?} ops={:?}/{} err={}", parse_ops_line(&m_err), ast_ops, m_err.trim()));
                }
            }

            let leak_flag = if expect_ok { "detect_leaks=1" } else { "detect_leaks=0" };
            let (ac_out, ac_code, ac_err) = run_text(
                Command::new(&ast_bin).env("ASAN_OPTIONS", leak_flag).env("CAIMAN_STACK_MB", "1024").arg(&ks),
                &format!("edges k={k} ast_c"),
            );
            for (opt, bin) in &mir_bins {
                let (mc_out, mc_code, mc_err) = run_text(
                    Command::new(bin).env("ASAN_OPTIONS", leak_flag).env("CAIMAN_STACK_MB", "1024").arg(&ks),
                    &format!("edges k={k} mir_c{opt}"),
                );
                if mc_out != ac_out || mc_code != ac_code || mc_err != ac_err {
                    failures.push(format!("k={k} MIR-O{opt} C differs from AST C: code={mc_code:?}/{ac_code:?} out={:?}/{:?} err={:?}/{:?}", String::from_utf8_lossy(&mc_out), String::from_utf8_lossy(&ac_out), mc_err, ac_err));
                }
                if let Some(msg) = common::sanitizer_setup_error(&mc_err).or_else(|| common::sanitizer_setup_error(&ac_err)) {
                    failures.push(format!("k={k} MIR-O{opt}: {msg}"));
                }
                if mc_err.contains("runtime error: ") || mc_err.contains("AddressSanitizer") || mc_err.contains("LeakSanitizer") {
                    failures.push(format!("k={k} MIR-O{opt} C sanitizer report: {mc_err}"));
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&scratch);
    assert!(failures.is_empty(), "B-2288 edges failures:\n{}", failures.join("\n"));
}

#[test]
fn b992_vec_field_path_parity_across_all_four_engines() {
    let src = "\
struct Item { x: Int, y: Int }
unique type Inner { slots: Vec[Int], items: Vec[Item] }
unique type State { slots: Vec[Int], inner: Inner, names: Vec[Str] }
fn step_var(var s: State): Int {
    s.slots[0] = 4;
    vec_push(s.slots, 9);
    vec_swap(s.slots, 0, 2);
    s.inner.items[0].x = 7;
    vec_push(s.names, \"ok\");
    s.names[0] = \"hi\";
    let popped = match vec_pop(s.slots) { Some(v) => v, None => -1 };
    vec_clear(s.inner.slots);
    vec_push(s.inner.slots, 12);
    popped + s.inner.items[0].x + s.inner.slots[0] + vec_len(s.names)
}
pub fn main() {
    var s = State {
        slots: [1, 2],
        inner: Inner { slots: [5], items: [Item { x: 1, y: 2 }] },
        names: [\"a\"],
    };
    print(step_var(s));
    print(s.slots[0], s.slots[1], s.names[0], s.names[1], s.inner.items[0].x);
}
";
    let scratch = manifest_dir().parent().unwrap().join("scratch").join("b992_parity");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).unwrap();
    let cm = scratch.join("b992.cm");
    fs::write(&cm, src).unwrap();

    let (ast_out, ast_code, ast_err) = run_text(Command::new(BIN).arg(&cm), "b992 interp");
    assert_eq!(ast_code, Some(0), "interp failed: {ast_err}");

    for opt in ["0", "1"] {
        let (m_out, m_code, m_err) = run_text(
            Command::new(BIN).env("CAIMAN_MIR_OPT", opt).arg("--run-mir").arg(&cm),
            &format!("b992 mir{opt}"),
        );
        assert_eq!((m_code, m_out), (ast_code, ast_out.clone()), "--run-mir (MIR-O{opt}) mismatch: err={m_err}");
    }

    let ast_c = scratch.join("ast.c");
    let ast_bin = scratch.join("ast_bin");
    let e = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&ast_c).output().unwrap();
    assert!(e.status.success(), "ast emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    let cc = cc_cmd().args(["-std=c11", "-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&ast_bin).arg(&ast_c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "ast gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let (ac_out, ac_code, ac_err) = run_text(Command::new(&ast_bin).env("ASAN_OPTIONS", "detect_leaks=1"), "b992 ast_c");
    assert_eq!((ac_code, ac_out.clone()), (ast_code, ast_out.clone()), "ast_c mismatch: err={ac_err}");
    assert_eq!(common::sanitizer_setup_error(&ac_err), None, "sanitizer setup: {ac_err}");

    for opt in ["0", "1"] {
        let mir_c = scratch.join(format!("mir_{opt}.c"));
        let mir_bin = scratch.join(format!("mir_bin_{opt}"));
        let e = Command::new(BIN).env("CAIMAN_MIR_OPT", opt).args(["--emit-c", "--from-mir"]).arg(&cm).arg("-o").arg(&mir_c).output().unwrap();
        assert!(e.status.success(), "mir emit-c (O{opt}) failed: {}", String::from_utf8_lossy(&e.stderr));
        let cc = cc_cmd().args(["-std=c11", "-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&mir_bin).arg(&mir_c).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "mir gcc (O{opt}) failed: {}", String::from_utf8_lossy(&cc.stderr));
        let (mc_out, mc_code, mc_err) = run_text(Command::new(&mir_bin).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("b992 mir_c{opt}"));
        assert_eq!((mc_code, mc_out), (ast_code, ast_out.clone()), "mir_c (O{opt}) mismatch: err={mc_err}");
        assert_eq!(common::sanitizer_setup_error(&mc_err), None, "sanitizer setup: {mc_err}");
    }
    let _ = fs::remove_dir_all(&scratch);
}

#[test]
fn b1013_float_bits_parity_across_all_four_engines() {
    let cm = manifest_dir().join("tests/testing/std/float_bits_conformance.cm");
    let scratch = manifest_dir().parent().unwrap().join("scratch").join("b1013_parity");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).unwrap();

    let (ast_out, ast_code, ast_err) = run_text(Command::new(BIN).arg(&cm), "b1013 interp");
    assert_eq!(ast_code, Some(0), "interp failed: {ast_err}");

    for opt in ["0", "1"] {
        let (m_out, m_code, m_err) = run_text(
            Command::new(BIN).env("CAIMAN_MIR_OPT", opt).arg("--run-mir").arg(&cm),
            &format!("b1013 mir{opt}"),
        );
        assert_eq!((m_code, m_out), (ast_code, ast_out.clone()), "--run-mir (MIR-O{opt}) mismatch: err={m_err}");
    }

    let ast_c = scratch.join("ast.c");
    let ast_bin = scratch.join("ast_bin");
    let e = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&ast_c).output().unwrap();
    assert!(e.status.success(), "ast emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    let cc = cc_cmd().args(["-std=c11", "-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&ast_bin).arg(&ast_c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "ast gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let (ac_out, ac_code, ac_err) = run_text(Command::new(&ast_bin).env("ASAN_OPTIONS", "detect_leaks=1"), "b1013 ast_c");
    assert_eq!((ac_code, ac_out.clone()), (ast_code, ast_out.clone()), "ast_c mismatch: err={ac_err}");

    for opt in ["0", "1"] {
        let mir_c = scratch.join(format!("mir_{opt}.c"));
        let mir_bin = scratch.join(format!("mir_bin_{opt}"));
        let e = Command::new(BIN).env("CAIMAN_MIR_OPT", opt).args(["--emit-c", "--from-mir"]).arg(&cm).arg("-o").arg(&mir_c).output().unwrap();
        assert!(e.status.success(), "mir emit-c (O{opt}) failed: {}", String::from_utf8_lossy(&e.stderr));
        let cc = cc_cmd().args(["-std=c11", "-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&mir_bin).arg(&mir_c).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "mir gcc (O{opt}) failed: {}", String::from_utf8_lossy(&cc.stderr));
        let (mc_out, mc_code, mc_err) = run_text(Command::new(&mir_bin).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("b1013 mir_c{opt}"));
        assert_eq!((mc_code, mc_out), (ast_code, ast_out.clone()), "mir_c (O{opt}) mismatch: err={mc_err}");
    }
    let _ = fs::remove_dir_all(&scratch);
}
