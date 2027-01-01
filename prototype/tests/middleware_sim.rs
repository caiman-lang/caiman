//! 200-seed deterministic multi-protocol chaos & PII-canary verification suite for `B-2514` (`MW-05`):
//! - Drives `mw_sim_run_seed(seed, 500)` for `seed = 1..=200` (`100,000` total interleaved Http1, Http2, Sse, Grpc requests)
//! - Verifies `S-INV-1` (0 `CANARY_*` leaks), `S-INV-2` (bijective HTTP/gRPC parity), `S-INV-3` (100% `no-store` on sensitive scopes),
//!   `S-INV-4` (strict LIFO teardown & `runtime_stat(2)` `live_delta == 0`), and `S-INV-5` (byte-identical `interp` vs `--run-c --from-mir`).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const O2_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn path_with_macos_cc() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    let mac_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && mac_bin.join("cc").exists() {
        format!("{}:{}", mac_bin.display(), base)
    } else {
        base
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
}

fn run_proto(args: &[&str], cwd: &Path, extra_env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", path_with_macos_cc())
        .env("ASAN_OPTIONS", "detect_leaks=1");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn mw_sim_200_seeds_bit_exact_interp_vs_mir_c_and_all_invariants() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/middleware_sim"), "s200");

    // 1. Full 200 seeds x 500 requests = 100,000 simulated requests on MIR-C -O2 (--run-c --from-mir --test-clock)
    let full_src = dir.join("sim_200x500_mir.cm");
    fs::write(
        &full_src,
        r#"import std.middleware.sim_harness;

pub fn main() with Clock, Suspend {
    var total_reqs = 0;
    var canary_leaks = 0;
    var parity_fails = 0;
    var nostore_fails = 0;
    var lifo_fails = 0;
    var seed = 1;
    while seed <= 200 {
        let s = mw_sim_run_seed(seed, 500);
        total_reqs = total_reqs + s.total_reqs;
        canary_leaks = canary_leaks + s.canary_leaks;
        parity_fails = parity_fails + s.parity_failures;
        nostore_fails = nostore_fails + s.nostore_failures;
        lifo_fails = lifo_fails + s.lifo_failures;
        seed = seed + 1;
    }
    print("SUMMARY");
    print(total_reqs);
    print(canary_leaks);
    print(parity_fails);
    print(nostore_fails);
    print(lifo_fails);
}
"#,
    )
    .unwrap();
    let mir_100k = run_proto(
        &["--run-c", "--from-mir", "--test-clock", full_src.to_str().unwrap()],
        &root,
        &[("CAIMAN_CFLAGS", O2_CFLAGS)],
        240,
    );
    assert_eq!(mir_100k.status.code(), Some(0), "mir-c 200x500 failed:\n{}", report(&mir_100k));
    assert_eq!(
        text(&mir_100k.stdout),
        "SUMMARY\n100000\n0\n0\n0\n0\n",
        "S-INV-1..4 failure on 100k MIR-C run:\n{}",
        report(&mir_100k)
    );

    // 2. S-INV-5 Dual-Engine Bit-Exactness across ALL 200 seeds (1..=200, covering all 9 scenarios + all 4 protocols per seed)
    //    plus full 500-request dual-engine parity on seeds 1..=3!
    let dual_src = dir.join("sim_200_dual.cm");
    fs::write(
        &dual_src,
        r#"import std.middleware.sim_harness;

pub fn main() with Clock, Suspend {
    var total_reqs = 0;
    var bad = 0;
    var seed = 1;
    while seed <= 200 {
        let reqs = if seed <= 3 { 500 } else { 18 };
        let s = mw_sim_run_seed(seed, reqs);
        total_reqs = total_reqs + s.total_reqs;
        bad = bad + s.canary_leaks + s.parity_failures + s.nostore_failures + s.lifo_failures;
        print(s.seed);
        print(s.wire_hash);
        print(s.obs_hash);
        print(s.audit_chain_hash);
        seed = seed + 1;
    }
    print("DUAL_DONE");
    print(total_reqs);
    print(bad);
}
"#,
    )
    .unwrap();
    let dual_str = dual_src.to_str().unwrap();

    let interp = run_proto(&["--test-clock", dual_str], &root, &[], 300);
    assert_eq!(interp.status.code(), Some(0), "interp 200-seed failed:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);
    assert!(
        interp_out.ends_with("DUAL_DONE\n5046\n0\n"),
        "S-INV-1..4 failure on interp 200-seed:\n{}",
        interp_out.lines().rev().take(10).collect::<Vec<_>>().join("\n")
    );

    let mir_out = run_proto(
        &["--run-c", "--from-mir", "--test-clock", dual_str],
        &root,
        &[("CAIMAN_CFLAGS", O2_CFLAGS)],
        240,
    );
    assert_eq!(mir_out.status.code(), Some(0), "run sim_200_dual mir-c:\n{}", report(&mir_out));
    let mir_stdout = text(&mir_out.stdout);

    // S-INV-5: Byte-identical stdout across ALL 200 seeds (wire_hash, obs_hash, audit_chain_hash)!
    assert_eq!(
        mir_stdout, interp_out,
        "S-INV-5 VIOLATION: --from-mir output differs from interp across 200 seeds!"
    );

    // 3. Also run MIR-C under ASan + UBSan + LSan (`detect_leaks=1`) + seeded scheduler parity check
    let san_src = dir.join("sim_san_20.cm");
    fs::write(
        &san_src,
        r#"import std.middleware.sim_harness;
pub fn main() with Clock, Suspend {
    var bad = 0;
    var seed = 1;
    while seed <= 20 {
        let s = mw_sim_run_seed(seed, 50);
        bad = bad + s.canary_leaks + s.parity_failures + s.nostore_failures + s.lifo_failures;
        seed = seed + 1;
    }
    print(bad);
}
"#,
    )
    .unwrap();
    let rs_out = run_proto(
        &["--run-c", "--from-mir", "--test-clock", san_src.to_str().unwrap()],
        &root,
        &[("CAIMAN_CFLAGS", SAN_CFLAGS)],
        180,
    );
    assert_eq!(rs_out.status.code(), Some(0), "run san_20:\n{}", report(&rs_out));
    assert_no_san(&rs_out, "sim_san_20");
    assert_eq!(text(&rs_out.stdout), "0\n");

    // 4. Deterministic --seed scheduler check (interp vs --run-c --from-mir with CAIMAN_SEED)
    let seed_src = dir.join("sim_sched_seed.cm");
    fs::write(
        &seed_src,
        r#"import std.middleware.sim_harness;
pub fn main() with Clock, Suspend {
    let s = mw_sim_run_seed(42, 30);
    print(s.canary_leaks);
    print(s.parity_failures);
    print(s.nostore_failures);
    print(s.lifo_failures);
    print(s.wire_hash);
    print(s.obs_hash);
    print(s.audit_chain_hash);
}
"#,
    )
    .unwrap();
    let si = run_proto(&["--seed", "42", "--max-delay", "0", "--test-clock", seed_src.to_str().unwrap()], &root, &[], 120);
    assert_eq!(si.status.code(), Some(0), "seed 42 interp:\n{}", report(&si));
    let sc = run_proto(
        &["--run-c", "--from-mir", "--test-clock", seed_src.to_str().unwrap()],
        &root,
        &[("CAIMAN_SEED", "42")],
        120,
    );
    assert_eq!(sc.status.code(), Some(0), "seed 42 mir-c:\n{}", report(&sc));
    let si_txt = text(&si.stdout);
    let sc_txt = text(&sc.stdout);
    let si_prints: Vec<&str> = si_txt.lines().filter_map(|l| l.split(" prints: ").nth(1)).collect();
    let sc_prints: Vec<&str> = sc_txt.lines().filter_map(|l| l.split(" prints: ").nth(1)).collect();
    assert_eq!(si_prints.len(), 7, "expected 7 seeded prints:\ninterp: {:?}", si_prints);
    assert_eq!(si_prints, sc_prints, "seeded scheduler parity mismatch:\ninterp: {:?}\nmir-c: {:?}", si_prints, sc_prints);
}

#[test]
fn mw_sim_sinv4_runtime_stat_zero_live_leak_under_lsan() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/middleware_sim"), "lsan");
    let src_path = dir.join("sim_live_delta.cm");
    // Dedicated AST-C + ASan+UBSan+LSan check verifying runtime_stat(2) live_delta == 0 across seeded runs (S-INV-4)
    let src = r#"import std.middleware.sim_harness;

pub fn main() with Clock, Suspend {
    let _ = mw_sim_run_seed(1, 20);
    let live0 = runtime_stat(2);
    var bad = 0;
    var seed = 2;
    while seed <= 11 {
        let s = mw_sim_run_seed(seed, 50);
        bad = bad + s.canary_leaks + s.parity_failures + s.nostore_failures + s.lifo_failures;
        seed = seed + 1;
    }
    let live1 = runtime_stat(2);
    print(bad);
    print(live1 - live0);
}
"#;
    fs::write(&src_path, src).unwrap();
    let out = run_proto(
        &["--run-c", "--test-clock", src_path.to_str().unwrap()],
        &root,
        &[("CAIMAN_CFLAGS", SAN_CFLAGS)],
        180,
    );
    assert_eq!(out.status.code(), Some(0), "run sim_live:\n{}", report(&out));
    assert_no_san(&out, "sim_live");
    assert_eq!(text(&out.stdout), "0\n0\n", "S-INV-4 live_delta != 0:\n{}", report(&out));
}
