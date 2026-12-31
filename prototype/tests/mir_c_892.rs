//! Lane 892 (B-1700, first group: arenas and `Cell`): the MIR C emitter (`--emit-c --from-mir`, prototype/src/cgen_mir.rs) against the AST
//! emitter (prototype/src/cgen.rs, the oracle) on the probes of `tests/mir_c_892/`.
//!
//! Each probe is emitted by both emitters. The MIR C is emitted at CAIMAN_MIR_OPT 0 and 1 and each C file is built at gcc -O0 and -O2
//! with `-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`. Every MIR build must print the same stdout, the same stderr and
//! exit with the same status as the AST build, and the `CAIMAN_STATS=1` run must leave the same allocs, frees and live blocks.
//!
//! The sanitizer leak check is off here (`detect_leaks=0`): this host does not support it (B-2130); a leak shows in the live count.
//! Generated files go to `scratch/892/` (git-ignored).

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
    common::private_dir(&manifest_dir().join("../scratch/892"), "mir892")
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

/// What one build prints and leaves: stdout, stderr (the stats line removed), the exit status, and the block counts of a second run.
#[derive(Debug, PartialEq)]
struct Behaviour {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<i32>,
    counts: [u64; 3],
}

/// Builds the C at gcc `opt` with the sanitizers and runs it twice: once for the output, once with `CAIMAN_STATS=1` for the block counts.
fn behaviour_of(c: &Path, scratch: &Path, tag: &str, opt: &str) -> Result<Behaviour, String> {
    let bin = scratch.join(format!("{}_{}_{}", c.file_stem().expect("stem").to_string_lossy(), tag, opt.trim_start_matches('-')));
    let mut gcc = Command::new("gcc");
    gcc.arg(opt).args(SAN_FLAGS).arg("-o").arg(&bin).arg(c).arg("-lm");
    let cc = common::output_within(&mut gcc, common::scaled(GCC_LIMIT_SECS), &format!("gcc {tag} {opt}"))?;
    if !cc.status.success() {
        return Err(format!("gcc {opt} failed on {}: {}", c.display(), String::from_utf8_lossy(&cc.stderr).lines().take(6).collect::<Vec<_>>().join(" | ")));
    }
    let mut run = Command::new(&bin);
    run.env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=0").env("CAIMAN_STACK_MB", "1024").current_dir(scratch);
    let r = common::output_within(&mut run, common::scaled(PROGRAM_LIMIT_SECS), &format!("{} ({tag} {opt})", bin.display()))?;
    let mut stats = Command::new(&bin);
    stats.env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=0").env("CAIMAN_STACK_MB", "1024").current_dir(scratch);
    let s = common::output_within(&mut stats, common::scaled(PROGRAM_LIMIT_SECS), &format!("{} stats ({tag} {opt})", bin.display()))?;
    let _ = fs::remove_file(&bin);
    let text = String::from_utf8_lossy(&s.stderr).to_string();
    let get = |k: &str| text.split_whitespace().find_map(|t| t.strip_prefix(k)).and_then(|v| v.parse::<u64>().ok());
    let counts = match (get("allocs="), get("frees="), get("live=")) {
        (Some(a), Some(f), Some(l)) => [a, f, l],
        _ => return Err(format!("{}: no block counts in the stderr: {}", c.display(), text.lines().last().unwrap_or(""))),
    };
    Ok(Behaviour { stdout: r.stdout, stderr: r.stderr, status: r.status.code(), counts })
}

/// The AST C's behaviour and the MIR C's behaviour at MIR-O0 and MIR-O1, each at gcc -O0 and -O2. Errors name the step that failed.
fn compare(src: &Path, scratch: &Path, name: &str) -> Result<Vec<String>, String> {
    let ast_c = scratch.join(format!("{name}_a.c"));
    let ast = emit(src, false, "0", &ast_c, &format!("{name}: --emit-c"))?;
    if !ast.status.success() {
        return Err(format!("{name}: the AST emitter refused: {}", String::from_utf8_lossy(&ast.stderr).trim()));
    }
    let mut bad = Vec::new();
    for gcc_opt in ["-O0", "-O2"] {
        let want = behaviour_of(&ast_c, scratch, "ast", gcc_opt)?;
        for mopt in ["0", "1"] {
            let c = scratch.join(format!("{name}_m{mopt}.c"));
            let o = emit(src, true, mopt, &c, &format!("{name}: --from-mir at MIR-O{mopt}"))?;
            if !o.status.success() {
                return Err(format!("{name}: --from-mir at MIR-O{mopt} refused: {}", String::from_utf8_lossy(&o.stderr).trim()));
            }
            let got = behaviour_of(&c, scratch, &format!("m{mopt}"), gcc_opt)?;
            if got != want {
                bad.push(format!("{name} MIR-O{mopt} gcc {gcc_opt}: stdout {:?} / {:?}, stderr {:?} / {:?}, status {:?} / {:?}, counts {:?} / {:?} (MIR / AST)",
                    String::from_utf8_lossy(&got.stdout), String::from_utf8_lossy(&want.stdout),
                    String::from_utf8_lossy(&got.stderr).lines().last().unwrap_or(""), String::from_utf8_lossy(&want.stderr).lines().last().unwrap_or(""),
                    got.status, want.status, got.counts, want.counts));
            }
        }
    }
    Ok(bad)
}

/// Every probe of `tests/mir_c_892/` leaves the same output, the same exit status and the same block counts under the MIR C as under the AST C.
#[test]
fn arena_and_cell_probes_match_the_ast_emitter() {
    let scratch = scratch();
    let dir = manifest_dir().join("tests/mir_c_892");
    let mut probes: Vec<PathBuf> = fs::read_dir(&dir).expect("tests/mir_c_892").map(|e| e.expect("entry").path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
    probes.sort();
    assert!(!probes.is_empty(), "no probes in tests/mir_c_892");
    let mut bad = Vec::new();
    for src in &probes {
        let name = src.file_stem().expect("stem").to_string_lossy().to_string();
        match compare(src, &scratch, &name) {
            Ok(mut b) => bad.append(&mut b),
            Err(m) => bad.push(m),
        }
    }
    assert!(bad.is_empty(), "{} probe build(s) differ from the AST emitter:\n{}", bad.len(), bad.join("\n"));
}
