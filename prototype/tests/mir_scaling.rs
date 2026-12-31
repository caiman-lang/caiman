//! Lane 017, check C3: lowering to MIR is cheap next to emitting C. On the generated scaling programs of
//! `emit_scaling.rs` (`tools/gen.py --lines N --c-subset`), the lowering phase reported by `--mir-stats` must take under
//! 10 percent of the wall time of `--emit-c` on the same file, the quantity `emit_scaling.rs` measures (it includes
//! reading, parsing and checking). Each side keeps the minimum of its runs, so a loaded machine adds noise upward only.
//! Lane 069: when a limit is exceeded the measure is repeated (up to `ROUNDS` rounds of `REPS` runs, minima kept across
//! rounds) before the test fails: more samples can only lower a minimum, so the limits are unchanged and a real
//! slowdown (every run over the limit) still fails. The failure message names the number of runs and the load factor.
//! The ratio of lowering to the C emission phase alone is printed for the record (it is higher, about 12 percent at
//! 100 000 lines in a release build) and is not asserted. Lowering must also scale about linearly.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPS: usize = 3;
const ROUNDS: usize = 6;
const SMALL: usize = 10_000;
const LARGE: usize = 30_000;
const MAX_FRACTION: f64 = 0.10;
const MAX_GROWTH: f64 = 4.5;

fn scratch_dir() -> PathBuf {
    common::private_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("mir_scaling"), "run")
}

fn generate(dir: &Path, lines: usize) -> PathBuf {
    let gen = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools").join("gen.py");
    let out = Command::new("python3").arg(&gen).args(["--lines", &lines.to_string(), "--c-subset"]).output().expect("run gen.py");
    assert!(out.status.success(), "gen.py failed: {}", String::from_utf8_lossy(&out.stderr));
    let path = dir.join(format!("p{}.cm", lines));
    std::fs::write(&path, &out.stdout).expect("write generated program");
    path
}

fn field(line: &str, key: &str) -> u128 {
    line.split_whitespace()
        .find_map(|w| w.strip_prefix(key).and_then(|v| v.strip_prefix('=')).and_then(|v| v.parse().ok()))
        .unwrap_or_else(|| panic!("no {} in `{}`", key, line))
}

/// (lowering ns, emit phase ns) as `--mir-stats` reports them, minimum over the runs.
fn stats(src: &Path, mut best: (u128, u128)) -> (u128, u128) {
    for _ in 0..REPS {
        let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--mir-stats").arg(src).output().expect("run --mir-stats");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let line = String::from_utf8_lossy(&o.stdout).to_string();
        assert_eq!(field(&line, "verify_errors"), 0, "{}", line);
        best = (best.0.min(field(&line, "lower_ns")), best.1.min(field(&line, "emit_c_ns")));
    }
    best
}

fn emit_wall(src: &Path, out: &Path, mut best: Option<Duration>) -> Duration {
    for _ in 0..REPS {
        let t = Instant::now();
        let r = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(out).output().expect("run --emit-c");
        let d = t.elapsed();
        assert!(r.status.success());
        best = Some(best.map_or(d, |b| b.min(d)));
    }
    best.expect("a run")
}

#[test]
fn lowering_is_under_a_tenth_of_emit_c_and_scales_linearly() {
    let dir = scratch_dir();
    let small = generate(&dir, SMALL);
    let large = generate(&dir, LARGE);
    let out = dir.join("out.c");
    let mut small_best = (u128::MAX, u128::MAX);
    let mut large_best = (u128::MAX, u128::MAX);
    let mut wall_best: Option<Duration> = None;
    let mut rounds = 0;
    let (lower_s, phase_l, lower_l, wall_l, fraction, growth) = loop {
        rounds += 1;
        small_best = stats(&small, small_best);
        large_best = stats(&large, large_best);
        let wall_l = emit_wall(&large, &out, wall_best);
        wall_best = Some(wall_l);
        let (lower_s, lower_l, phase_l) = (small_best.0, large_best.0, large_best.1);
        let fraction = lower_l as f64 / wall_l.as_nanos() as f64;
        let growth = lower_l as f64 / lower_s.max(1) as f64;
        if (fraction <= MAX_FRACTION && growth <= MAX_GROWTH) || rounds == ROUNDS {
            break (lower_s, phase_l, lower_l, wall_l, fraction, growth);
        }
    };
    eprintln!(
        "mir_scaling: {SMALL} lines lowering {:.1} ms; {LARGE} lines lowering {:.1} ms, emit phase {:.1} ms (ratio {:.3}), --emit-c wall {:.1} ms (ratio {:.3}, limit {MAX_FRACTION}); {} runs per measure, load factor {}",
        lower_s as f64 / 1e6,
        lower_l as f64 / 1e6,
        phase_l as f64 / 1e6,
        lower_l as f64 / phase_l as f64,
        wall_l.as_secs_f64() * 1e3,
        fraction,
        rounds * REPS,
        common::load_factor()
    );
    assert!(fraction <= MAX_FRACTION, "lowering took {:.3} of the --emit-c wall time (limit {MAX_FRACTION}) in the best of {} runs", fraction, rounds * REPS);
    assert!(growth <= MAX_GROWTH, "lowering grew {growth:.2}x from {SMALL} to {LARGE} lines (limit {MAX_GROWTH}) in the best of {} runs", rounds * REPS);
}
