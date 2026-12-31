//! Scaling of `--emit-c` (cgen.rs `emit`): emission time must grow about linearly with the program size.
//!
//! Programs come from `tools/gen.py --lines N --c-subset` (python3 must be on the PATH). For N = 10 000 and
//! N = 30 000, each emission is measured `REPS` times and the minimum is kept. The measure is the user-mode
//! instruction count of the process (`perf stat -e instructions:u`), which does not depend on the load of the host
//! (lane 029c: the wall-clock version failed at 4.68x on a host at load average 25 while the instruction ratio
//! was 3.14x). Without a working `perf` the test falls back to wall time with a looser limit (`MAX_RATIO_WALL`).
//! The test asserts measure(30k) <= 4.5 x measure(10k). Linear scaling gives about 3; the quadratic
//! per-function scan that this test guards against gave about 15, and the quadratic flag fill of lane 029 7.1. Files go to `scratch/emit_scaling/` at the
//! repository root (git-ignored).

use std::fs;

mod common;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPS: usize = 3;
const SMALL: usize = 10_000;
const LARGE: usize = 30_000;
const MAX_RATIO: f64 = 4.5;
/// Wall time on a loaded host is noisy even as a minimum; a quadratic pass still shows (7 to 15).
const MAX_RATIO_WALL: f64 = 6.0;

fn scratch_dir() -> PathBuf {
    common::private_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("emit_scaling"), "run")
}

/// The generated program with `lines` lines, written once to `dir`.
fn generate(dir: &Path, lines: usize) -> PathBuf {
    let gen = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools").join("gen.py");
    let out = Command::new("python3")
        .arg(&gen)
        .args(["--lines", &lines.to_string(), "--c-subset"])
        .output()
        .expect("run python3 tools/gen.py (python3 must be installed)");
    assert!(out.status.success(), "gen.py failed: {}", String::from_utf8_lossy(&out.stderr));
    let path = dir.join(format!("p{}.cm", lines));
    fs::write(&path, &out.stdout).expect("write generated program");
    path
}

/// User-mode instructions of one run of `--emit-c` on `src`, or None when `perf stat` does not work here.
fn instructions(src: &Path, out: &Path) -> Option<f64> {
    let run = Command::new("perf")
        .env("CAIMAN_TRACE", "on")
        .args(["stat", "-x,", "-e", "instructions:u", "--"])
        .arg(BIN)
        .arg("--emit-c")
        .arg(src)
        .arg("-o")
        .arg(out)
        .output()
        .ok()?;
    if !run.status.success() {
        return None;
    }
    String::from_utf8_lossy(&run.stderr).lines().find(|l| l.contains("instructions:u"))?.split(',').next()?.trim().parse().ok()
}

/// The minimum of `REPS` measures of `--emit-c` on `src`: instructions when `perf` works (`counted`), else seconds.
fn min_emit(src: &Path, out: &Path, counted: bool) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..REPS {
        let m = if counted {
            instructions(src, out).expect("perf stat worked once")
        } else {
            let start = Instant::now();
            let run = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(out).output().expect("run --emit-c");
            assert!(run.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&run.stderr));
            start.elapsed().as_secs_f64()
        };
        best = best.min(m);
    }
    best
}

#[test]
fn emit_c_scales_about_linearly() {
    let dir = scratch_dir();
    let small_src = generate(&dir, SMALL);
    let large_src = generate(&dir, LARGE);
    let out = dir.join("out.c");

    let counted = instructions(&small_src, &out).is_some();
    let (unit, limit) = if counted { ("instructions", MAX_RATIO) } else { ("seconds", MAX_RATIO_WALL) };
    let small = min_emit(&small_src, &out, counted);
    let large = min_emit(&large_src, &out, counted);
    let ratio = large / small.max(1e-9);
    eprintln!("emit-c min of {REPS} ({unit}): {SMALL} lines {small:.3}, {LARGE} lines {large:.3}, ratio {ratio:.2} (limit {limit})");
    assert!(
        ratio <= limit,
        "emit-c ({unit}) grew {ratio:.2}x from {SMALL} to {LARGE} lines (limit {limit}); {SMALL} lines {small:.3}, {LARGE} lines {large:.3}"
    );
}
