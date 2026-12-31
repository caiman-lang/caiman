//! Lane 891 (A3.1.4, rows B-1958, B-1959, B-1858 of BACKLOG.md): pins of the MIR C emitter (`--emit-c --from-mir`, prototype/src/cgen_mir.rs)
//! against the AST emitter (prototype/src/cgen.rs).
//!
//! * B-1958 (C1): the channel sites of the programs named in the row leave the same live blocks under the MIR C as under the AST C
//!   (no `fewer live` program for them).
//! * B-1959 (C2): the hold places of the channel locals do not change the first refusal reason of a refused program.
//! * B-1858 (C3): a call-result `let` with a declared `borrow` type owns its block in MIR C: the loop of `tests/mir_c_891/` leaves the
//!   same 6 live blocks as the AST C at 200 and at 400 iterations.
//!
//! The block counts are the `live=` of the `CAIMAN_STATS=1` line the runtime prints at exit, as `diff_c_mir.rs` reads them. The sanitizer
//! leak check is off here (`detect_leaks=0`): this host does not support it (B-2130); a leak shows in the live count.
//! Generated files go to `scratch/891/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const EMIT_LIMIT_SECS: u64 = 120;
const GCC_LIMIT_SECS: u64 = 300;
const PROGRAM_LIMIT_SECS: u64 = 300;
const SAN_FLAGS: [&str; 4] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"];

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    common::private_dir(&manifest_dir().join("../scratch/891"), "mir891")
}

fn emit(src: &Path, mir: bool, opt: &str, out: &Path, what: &str) -> Result<Output, String> {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_TRACE", "on").arg("--emit-c");
    if mir {
        cmd.arg("--from-mir").env("CAIMAN_MIR_OPT", opt);
    }
    cmd.arg(src).arg("-o").arg(out);
    common::output_within(&mut cmd, common::scaled(EMIT_LIMIT_SECS), what)
}

/// Compiles the C at -O0 with the sanitizers and runs it with the block-count line; returns (allocs, frees, live) or the failure.
fn live_counts(c: &Path, scratch: &Path, tag: &str) -> Result<[u64; 3], String> {
    let bin = scratch.join(format!("{}_{}", c.file_stem().expect("stem").to_string_lossy(), tag));
    let mut gcc = Command::new("gcc");
    gcc.arg("-O0").args(SAN_FLAGS).arg("-o").arg(&bin).arg(c).arg("-lm");
    let cc = common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("gcc {tag}"))?;
    if !cc.status.success() {
        return Err(format!("gcc failed on {}: {}", c.display(), String::from_utf8_lossy(&cc.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
    }
    let mut run = Command::new(&bin);
    run.env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=0").env("CAIMAN_STACK_MB", "1024").current_dir(scratch);
    let r = common::output_within(&mut run, common::scaled(PROGRAM_LIMIT_SECS), &format!("{} ({tag})", bin.display()))?;
    let text = String::from_utf8_lossy(&r.stderr).to_string();
    let get = |k: &str| text.split_whitespace().find_map(|t| t.strip_prefix(k)).and_then(|v| v.parse::<u64>().ok());
    let _ = fs::remove_file(&bin);
    match (get("allocs="), get("frees="), get("live=")) {
        (Some(a), Some(f), Some(l)) => Ok([a, f, l]),
        _ => Err(format!("{}: no block counts in the stderr: {}", c.display(), text.lines().last().unwrap_or(""))),
    }
}

/// The AST C's counts and the MIR C's counts (at MIR-O0 and MIR-O1) of one program.
fn counts_of(src: &Path, scratch: &Path, name: &str) -> Result<Vec<(String, [u64; 3])>, String> {
    let ast_c = scratch.join(format!("{name}_a.c"));
    let ast = emit(src, false, "0", &ast_c, &format!("{name}: --emit-c"))?;
    if !ast.status.success() {
        return Err(format!("{name}: the AST emitter refused: {}", String::from_utf8_lossy(&ast.stderr).trim()));
    }
    let mut out = vec![("ast".to_string(), live_counts(&ast_c, scratch, &format!("{name}_ast"))?)];
    for opt in ["0", "1"] {
        let c = scratch.join(format!("{name}_m{opt}.c"));
        let o = emit(src, true, opt, &c, &format!("{name}: --from-mir at {opt}"))?;
        if !o.status.success() {
            return Err(format!("{name}: --from-mir at MIR-O{opt} refused: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        out.push((format!("mir-O{opt}"), live_counts(&c, scratch, &format!("{name}_m{opt}"))?));
    }
    Ok(out)
}

/// B-1958 (C1): the channel sites of the rows leave the AST emitter's live blocks under the MIR C.
#[test]
fn channel_sites_of_the_b1958_rows_leave_the_ast_live_blocks() {
    let scratch = scratch();
    let dir = manifest_dir().join("tests/programs");
    let names = [
        "b806_r19_across_a_suspension",
        "c451_06_chan_recv_control",
        "c492_pin_05_block_tail",
        "c492_pin_07_conditional_creation",
        "chn_3_ok_channel_pair_binds_both_ends",
    ];
    let mut bad = Vec::new();
    for name in names {
        match counts_of(&dir.join(format!("{name}.cm")), &scratch, name) {
            Ok(rows) => {
                let ast = rows[0].1;
                for (tag, c) in &rows[1..] {
                    if *c != ast {
                        bad.push(format!("{name} {tag}: allocs/frees/live {:?} against the AST C's {:?}", c, ast));
                    }
                }
            }
            Err(m) => bad.push(m),
        }
    }
    assert!(bad.is_empty(), "{} channel site(s) differ from the AST emitter:\n{}", bad.len(), bad.join("\n"));
}

/// B-1959 (C2) & B-2152/B-2153: the 3 previously-refused cases (`c298_m18`, `c319_b847_ok01_closed_before_try`, `args`) now emit cleanly
/// at MIR-O0 and MIR-O1 with the AST C's block counts, while a genuine non-shipping form in `mir_c_scope.txt` still refuses cleanly with
/// its first refusal reason unchanged.
#[test]
fn hold_places_do_not_change_the_first_refusal_reason() {
    let scratch = scratch();
    let unlocked = [
        manifest_dir().join("tests/programs/c298_m18.cm"),
        manifest_dir().join("tests/programs/c319_b847_ok01_closed_before_try.cm"),
        manifest_dir().join("tests/host/args.cm"),
    ];
    let mut bad = Vec::new();
    for src in unlocked {
        let name = src.file_stem().expect("stem").to_string_lossy().to_string();
        match counts_of(&src, &scratch, &name) {
            Ok(rows) => {
                let ast = rows[0].1;
                for (tag, c) in &rows[1..] {
                    if *c != ast {
                        bad.push(format!("{name} {tag}: allocs/frees/live {:?} against the AST C's {:?}", c, ast));
                    }
                }
            }
            Err(m) => bad.push(m),
        }
    }

    let refused: [(PathBuf, &str); 2] = [
        (manifest_dir().join("tests/host/runtime_stat.cm"), "builtin:runtime_stat (file_steps, line 28)"),
        (manifest_dir().join("tests/host/runtime_stat_range.cm"), "builtin:runtime_stat (main, line 5)"),
    ];
    for (src, first) in refused {
        let name = src.file_stem().expect("stem").to_string_lossy().to_string();
        for opt in ["0", "1"] {
            let c = scratch.join(format!("{name}_refuse{opt}.c"));
            let o = match emit(&src, true, opt, &c, &format!("{name}: --from-mir at {opt}")) {
                Ok(o) => o,
                Err(m) => {
                    bad.push(m);
                    continue;
                }
            };
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            let got = err.lines().find_map(|l| l.strip_prefix("mir-emit: unsupported: ")).unwrap_or("");
            if o.status.code() != Some(2) || got != first {
                bad.push(format!("{name} at MIR-O{opt}: first refusal `{got}`, expected `{first}` (status {:?})", o.status.code()));
            }
        }
    }
    assert!(bad.is_empty(), "{} case(s) failed:\n{}", bad.len(), bad.join("\n"));
}

/// B-1858 (C3): the loop of a call-result `let` with a declared `borrow` type leaves the AST emitter's 6 live blocks at 200 and at 400.
#[test]
fn a_borrow_let_of_a_call_result_is_owned_in_a_loop() {
    let scratch = scratch();
    let dir = manifest_dir().join("tests/mir_c_891");
    let mut bad = Vec::new();
    for n in [200, 400] {
        let src = dir.join(format!("b1858_loop_{n}.cm"));
        match counts_of(&src, &scratch, &format!("b1858_loop_{n}")) {
            Ok(rows) => {
                for (tag, c) in &rows {
                    if c[2] != 6 {
                        bad.push(format!("{n} iterations, {tag}: live {} (allocs {}, frees {}), expected the AST C's 6", c[2], c[0], c[1]));
                    }
                }
            }
            Err(m) => bad.push(m),
        }
    }
    assert!(bad.is_empty(), "{} loop count(s) differ:\n{}", bad.len(), bad.join("\n"));
}
