//! Package tests for `std/lease/` (`B-2400`: General 3-Voter Quorum Lease & 200-Seed Simulator):
//! - Runs `caiman-proto test --engine both --sanitize` on `std/lease/{lease,voter,sim}.cm`
//! - Verifies `CAIMAN_LINT=deny` limits (`max_fn_lines=60`, `max_nesting=4`, `max_params=6`, `max_file_lines=500`, `max_cognitive=15`)
//! - Verifies `lease_valid` exact `t_send + TTL*(1-rho) - delta` boundary via `--test-clock` on both `interp` and `--run-c`
//! - Verifies 10,500-key voter table, durable fsync-before-reply, crash recovery with torn-tail truncation, and up-to-date hint
//! - Verifies real 3-voter TCP cluster quorum, renewal, commit, release, 1-voter failover, 2-voter stall, and restart recovery
//! - Verifies 200-seed simulator (`lease_sim_run(200)`) on `interp` AND `--emit-c --from-mir` (`-O2 -ffp-contract=off` & `-O0 -fsanitize=address,undefined` with `ASAN_OPTIONS=detect_leaks=1`)
//! - Verifies package manifest isolation (`E1502`, `E1504`, missing dependency) & core-map hygiene (`no // core:`, `no test_clock_advance`)

mod common;

use common::{free_ports, output_within, private_dir, scaled, spawn_locked};
use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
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

fn assert_no_san_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
    assert!(
        !err.contains("detect_leaks is not supported"),
        "{label}: LeakSanitizer not active:\n{}",
        report(out)
    );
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

fn compile_mir_c(src: &Path, dir: &Path, tag: &str, opt_flags: &[&str]) -> PathBuf {
    let root = repo();
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_proto(
        &["--emit-c", "--from-mir", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()],
        &root,
        &[],
        120,
    );
    assert_eq!(emit.status.code(), Some(0), "emit-c {tag}:\n{}", report(&emit));
    let mut cc = Command::new("cc");
    cc.args(opt_flags)
        .arg("-o")
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm")
        .env("PATH", path_with_macos_cc());
    let cc_out = output_within(&mut cc, scaled(120), &format!("cc {tag}")).expect("run cc");
    assert_eq!(cc_out.status.code(), Some(0), "cc {tag}:\n{}", report(&cc_out));
    bin_path
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }
    fn kill_now(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

fn wait_for_port(port: u16) {
    let start = Instant::now();
    while start.elapsed() < scaled(10) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("voter did not listen on 127.0.0.1:{port} in time");
}

#[test]
fn lease_unit_tests_both_engines_and_sanitized() {
    let root = repo();
    for file in ["std/lease/lease.cm", "std/lease/voter.cm", "std/lease/sim.cm"] {
        let out = run_proto(
            &["test", "--engine", "both", "--sanitize", file],
            &root,
            &[("CAIMAN_LINT", "deny")],
            300,
        );
        assert_eq!(out.status.code(), Some(0), "{file}:\n{}", report(&out));
        assert_no_san_findings(&out, file);
        let so = text(&out.stdout);
        assert!(so.contains("0 failed;"), "{file}:\n{}", report(&out));
        assert!(so.contains("0 engine diffs;"), "{file}:\n{}", report(&out));
    }
}

#[test]
fn lease_lint_limits_hold_under_deny() {
    let root = repo();
    let out = run_proto(
        &["--lint-report", "std/lease/lease.cm", "std/lease/voter.cm", "std/lease/sim.cm"],
        &root,
        &[("CAIMAN_LINT", "deny")],
        120,
    );
    assert_eq!(out.status.code(), Some(0), "lint-report:\n{}", report(&out));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("package lease:"), "{stdout}");
    for rule in ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long"] {
        let line = stdout
            .lines()
            .find(|l| l.trim_start().starts_with(rule))
            .unwrap_or_else(|| panic!("missing lint line for {rule}:\n{stdout}"));
        assert!(line.contains("0 over the limit"), "{line}");
    }
}

#[test]
fn lease_hygiene_no_core_comments_and_no_test_clock() {
    let root = repo();
    for rel in ["std/lease/lease.cm", "std/lease/voter.cm", "std/lease/sim.cm"] {
        let content = fs::read_to_string(root.join(rel)).unwrap();
        assert!(!content.contains("// core:"), "{rel} must not contain // core:");
        assert!(!content.contains("test_clock_advance"), "{rel} must not contain test_clock_advance");
    }
    let mut cmd = Command::new("python3");
    cmd.args(["tools/core_map.py", "--check"]).current_dir(&root);
    let out = output_within(&mut cmd, scaled(60), "core_map.py").expect("run core_map.py");
    assert_eq!(out.status.code(), Some(0), "core_map check:\n{}", report(&out));
}

#[test]
fn lease_test_clock_validity_boundary_both_engines() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "test_clock");
    let cm = dir.join("clock_boundary.cm");
    let src = r#"import std.lease.lease;

pub fn main() with Clock {
    let cfg = lease_config_default();
    let t0 = monotonic_ms();
    let vu0 = lease_valid_until(t0, cfg);
    let g0 = LeaseGrant { epoch: 1, valid_until_ms: vu0, t_send_ms: t0 };
    print("D_START", vu0 - t0, lease_valid(g0));
    test_clock_advance(1879);
    print("D_BEFORE", lease_valid(g0));
    test_clock_advance(1);
    print("D_AT", lease_valid(g0));
    test_clock_advance(1);
    print("D_AFTER", lease_valid(g0));

    let cs = lease_config_cspark();
    let t1 = monotonic_ms();
    let vu1 = lease_valid_until(t1, cs);
    let g1 = LeaseGrant { epoch: 2, valid_until_ms: vu1, t_send_ms: t1 };
    print("C_START", vu1 - t1, lease_valid(g1));
    test_clock_advance(9399);
    print("C_BEFORE", lease_valid(g1));
    test_clock_advance(1);
    print("C_AT", lease_valid(g1));
}
"#;
    fs::write(&cm, src).unwrap();
    for args in [&["--test-clock", cm.to_str().unwrap()][..], &["--run-c", "--test-clock", cm.to_str().unwrap()][..]] {
        let out = run_proto(args, &root, &[], 120);
        assert_eq!(out.status.code(), Some(0), "{args:?}:\n{}", report(&out));
        let so = text(&out.stdout);
        assert!(so.contains("D_START 1880 true"), "{args:?}:\n{so}");
        assert!(so.contains("D_BEFORE true"), "{args:?}:\n{so}");
        assert!(so.contains("D_AT false"), "{args:?}:\n{so}");
        assert!(so.contains("D_AFTER false"), "{args:?}:\n{so}");
        assert!(so.contains("C_START 9400 true"), "{args:?}:\n{so}");
        assert!(so.contains("C_BEFORE true"), "{args:?}:\n{so}");
        assert!(so.contains("C_AT false"), "{args:?}:\n{so}");
    }
}

#[test]
fn lease_sim_200_seeds_interp_and_mir_c_opt_and_sanitized() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "sim_200");
    let cm = dir.join("sim_driver.cm");
    fs::write(
        &cm,
        "import std.lease.sim;\npub fn main() {\n    print(\"SIM_200\", lease_sim_run(200));\n}\n",
    )
    .unwrap();

    let interp = run_proto(&[cm.to_str().unwrap()], &root, &[], 180);
    assert_eq!(interp.status.code(), Some(0), "interp sim_200:\n{}", report(&interp));
    let i_out = text(&interp.stdout);
    assert!(i_out.contains("SIM_200 true"), "{i_out}");

    let bin_opt = compile_mir_c(&cm, &dir, "sim_opt", &["-O2", "-ffp-contract=off", "-Wall", "-Werror"]);
    let r_opt = output_within(&mut Command::new(&bin_opt), scaled(120), "run sim_opt").unwrap();
    assert_eq!(r_opt.status.code(), Some(0), "sim_opt:\n{}", report(&r_opt));
    assert_eq!(text(&r_opt.stdout), i_out, "interp vs -O2 MIR C differ");

    let bin_san = compile_mir_c(
        &cm,
        &dir,
        "sim_san",
        &["-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"],
    );
    let mut san_cmd = Command::new(&bin_san);
    san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let r_san = output_within(&mut san_cmd, scaled(120), "run sim_san").unwrap();
    assert_eq!(r_san.status.code(), Some(0), "sim_san:\n{}", report(&r_san));
    assert_no_san_findings(&r_san, "sim_200_san");
    assert_eq!(text(&r_san.stdout), i_out, "interp vs sanitized MIR C differ");
}

#[test]
fn lease_voter_10k_keys_and_durable_recovery() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "voter_10k");
    let log_path = dir.join("voter_10k.log");
    let cm = dir.join("voter_10k.cm");
    let src = format!(
        r#"import std.lease.lease;
import std.lease.voter;

pub fn main() with Disk {{
    let cfg = lease_config_default();
    let path = "{}";
    discard file_unlink(path);
    var st = voter_new(path, cfg);
    var i = 0;
    while i < 10500 {{
        let k = bytes_from_str("k/" + int_str(i));
        let p = voter_handle_mem(st, lease_msg_prepare(k, 1, 0, 0), 100);
        if !p.ok {{ print("FAIL_PREP", i); break; }}
        let a = voter_handle_mem(st, lease_msg_accept(k, 1, 7, 2000), 100);
        if !a.ok {{ print("FAIL_ACC", i); break; }}
        i = i + 1;
    }}
    let probe = bytes_from_str("k/10499");
    let stale = voter_handle_mem(st, lease_msg_prepare(probe, 2, 0, 0), 200);
    print("KEYS_10K_OK", !stale.ok);

    let dk = bytes_from_str("durable/0");
    match file_open_append(path) {{
        Err(_) => {{ print("OPEN_FAIL"); }},
        Ok(f) => {{
            var dst = voter_new(path, cfg);
            voter_set_watermark(dst, dk, 4, 50);
            let r1 = voter_handle_durable(dst, f, lease_msg_prepare(dk, 3, 4, 50), 100);
            let r2 = voter_handle_durable(dst, f, lease_msg_accept(dk, 3, 11, 2000), 100);
            let r3 = voter_handle_durable(dst, f, lease_msg_commit(dk, 3, bytes_from_str("dig-ok")), 150);
            var torn = bytes_from_str("PARTIAL_FRAME_BYTES");
            discard file_append(f, torn, 0, bytes_len(torn));
            discard f.close();
            print("DURABLE_OK", r1 is Ok(_), r2 is Ok(_), r3 is Ok(_));

            var rec_st = voter_new(path, cfg);
            let cnt = match voter_recover(rec_st, path) {{ Ok(n) => n, Err(_) => -1 }};
            let after_p = voter_handle_mem(rec_st, lease_msg_prepare(dk, 4, 4, 50), 200);
            let after_rel = voter_handle_mem(rec_st, lease_msg_prepare(dk, 4, 4, 50), 2200);
            let diff_c = voter_handle_mem(rec_st, lease_msg_commit(dk, 4, bytes_from_str("dig-bad")), 2200);
            let same_c = voter_handle_mem(rec_st, lease_msg_commit(dk, 4, bytes_from_str("dig-ok")), 2200);
            print("REC_OK", cnt, !after_p.ok, after_rel.ok, !diff_c.ok, same_c.ok);
            discard file_unlink(path);
        }},
    }}
}}
"#,
        log_path.display()
    );
    fs::write(&cm, src).unwrap();

    let bin = compile_mir_c(
        &cm,
        &dir,
        "voter_10k_san",
        &["-O2", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"],
    );
    let mut run_cmd = Command::new(&bin);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut run_cmd, scaled(120), "run voter_10k").unwrap();
    assert_eq!(out.status.code(), Some(0), "voter_10k:\n{}", report(&out));
    assert_no_san_findings(&out, "voter_10k");
    let so = text(&out.stdout);
    assert!(so.contains("KEYS_10K_OK true"), "{so}");
    assert!(so.contains("DURABLE_OK true true true"), "{so}");
    assert!(so.contains("REC_OK 3 true true true true"), "{so}");
}

#[test]
fn lease_3_voter_tcp_quorum_failover_and_release() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "tcp_quorum");
    let ports = free_ports(3);

    let srv_cm = dir.join("voter_srv.cm");
    fs::write(
        &srv_cm,
        r#"import std.lease.lease;
import std.lease.voter;
pub fn main() with Net, Disk, Suspend, Clock {
    let port = match parse_int(arg(0)) { Ok(p) => p, Err(_) => 0 };
    voter_serve(port, arg(1), lease_config_default());
}
"#,
    )
    .unwrap();
    let srv_bin = compile_mir_c(&srv_cm, &dir, "voter_srv", &["-O2", "-ffp-contract=off"]);

    let cli_cm = dir.join("lease_cli.cm");
    fs::write(
        &cli_cm,
        r#"import std.lease.lease;
pub fn main() with Net, Suspend, Clock {
    let p0 = match parse_int(arg(0)) { Ok(p) => p, Err(_) => 0 };
    let p1 = match parse_int(arg(1)) { Ok(p) => p, Err(_) => 0 };
    let p2 = match parse_int(arg(2)) { Ok(p) => p, Err(_) => 0 };
    let mode = arg(3);
    var cl = lease_client_new(42, lease_config_default());
    discard lease_client_set_voter(cl, 0, "127.0.0.1", p0);
    discard lease_client_set_voter(cl, 1, "127.0.0.1", p1);
    discard lease_client_set_voter(cl, 2, "127.0.0.1", p2);
    let key = bytes_from_str("group/7");
    let hint = bytes_new(0);
    if mode == "full" {
        match lease_acquire(cl, key, hint, 1000) {
            Err(_) => { print("ACQ_FAIL"); },
            Ok(g) => {
                print("ACQ_OK", g.epoch, lease_valid(g));
                match lease_renew(cl, key, g, 1000) {
                    Err(_) => { print("REN_FAIL"); },
                    Ok(g2) => {
                        print("REN_OK", g2.epoch, lease_valid(g2));
                        let rel = lease_release(cl, key, g2, 1000);
                        print("REL_OK", rel is Ok(_));
                    },
                }
            },
        }
    } else if mode == "two_up" {
        let r0 = lease_acquire(cl, key, hint, 800);
        print("TWO_FIRST_CONT", r0 is Err(Contended(_)));
        match lease_acquire(cl, key, hint, 800) {
            Ok(g) => {
                print("TWO_ACQ_OK", g.epoch);
                let cm = lease_commit(cl, key, g, bytes_from_str("digest-7"), 800);
                print("TWO_CM_OK", cm is Ok(_));
                let bad = lease_commit(cl, key, g, bytes_from_str("digest-bad"), 800);
                print("TWO_BAD_REFUSED", bad is Err(_));
            },
            Err(_) => { print("TWO_FAIL"); },
        }
    } else if mode == "active_blocked" {
        discard lease_acquire(cl, key, hint, 800);
        let r1 = lease_acquire(cl, key, hint, 800);
        print("BLOCKED_ACTIVE", r1 is Err(_));
    } else {
        let r = lease_acquire(cl, key, hint, 400);
        print("ONE_UP_ERR", r is Err(_));
    }
}
"#,
    )
    .unwrap();
    let cli_bin = compile_mir_c(&cli_cm, &dir, "lease_cli", &["-O2", "-ffp-contract=off"]);

    let logs: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("v{i}.log"))).collect();
    let spawn_voter = |idx: usize| -> ChildGuard {
        let mut cmd = Command::new(&srv_bin);
        cmd.arg(ports[idx].to_string())
            .arg(&logs[idx])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let ch = spawn_locked(&mut cmd).expect("spawn voter");
        wait_for_port(ports[idx]);
        ChildGuard::new(ch)
    };

    let mut v0 = spawn_voter(0);
    let mut v1 = spawn_voter(1);
    let _v2 = spawn_voter(2);

    let run_cli = |mode: &str| -> Output {
        let mut cmd = Command::new(&cli_bin);
        cmd.args([
            ports[0].to_string(),
            ports[1].to_string(),
            ports[2].to_string(),
            mode.to_string(),
        ]);
        output_within(&mut cmd, scaled(30), &format!("cli {mode}")).unwrap()
    };

    // 1. All 3 voters up: acquire -> renew -> release
    let o1 = run_cli("full");
    assert_eq!(o1.status.code(), Some(0), "full:\n{}", report(&o1));
    let s1 = text(&o1.stdout);
    assert!(s1.contains("ACQ_OK 1 true"), "{s1}");
    assert!(s1.contains("REN_OK 1 true"), "{s1}");
    assert!(s1.contains("REL_OK true"), "{s1}");

    // 2. Kill voter 0: 2-of-3 quorum still acquires & commits
    v0.kill_now();
    let o2 = run_cli("two_up");
    assert_eq!(o2.status.code(), Some(0), "two_up:\n{}", report(&o2));
    let s2 = text(&o2.stdout);
    assert!(s2.contains("TWO_ACQ_OK"), "{s2}");
    assert!(s2.contains("TWO_CM_OK true"), "{s2}");
    assert!(s2.contains("TWO_BAD_REFUSED true"), "{s2}");

    // 3. Kill voter 1 too: 1-of-3 cannot reach quorum
    v1.kill_now();
    let o3 = run_cli("one_up");
    assert_eq!(o3.status.code(), Some(0), "one_up:\n{}", report(&o3));
    assert!(text(&o3.stdout).contains("ONE_UP_ERR true"), "{}", report(&o3));

    // 4. Restart voter 1: durably remembers active lease (blocks premature takeover), then allows takeover after TTL*(1+rho)
    let _v1_re = spawn_voter(1);
    let o4 = run_cli("active_blocked");
    assert_eq!(o4.status.code(), Some(0), "active_blocked:\n{}", report(&o4));
    assert!(text(&o4.stdout).contains("BLOCKED_ACTIVE true"), "{}", report(&o4));

    std::thread::sleep(Duration::from_millis(2100));
    let o5 = run_cli("two_up");
    assert_eq!(o5.status.code(), Some(0), "recovered_expired:\n{}", report(&o5));
    let s5 = text(&o5.stdout);
    assert!(s5.contains("TWO_CM_OK true"), "{s5}");
    assert!(s5.contains("TWO_BAD_REFUSED true"), "{s5}");
}

#[test]
fn lease_manifest_and_package_isolation_compile_fail() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "manifest_fail");

    // 1. Duplicate package name "lease" -> E1502
    let dup_dir = dir.join("dup_pkg");
    fs::create_dir_all(&dup_dir).unwrap();
    fs::write(dup_dir.join("caiman.toml"), "package = \"lease\"\nlayer = 3\ndepends = [\"std\"]\nexposes = [\"*\"]\n").unwrap();
    fs::write(dup_dir.join("app.cm"), "pub fn main() { }\n").unwrap();
    let dup_out = run_proto(&[dup_dir.join("app.cm").to_str().unwrap()], &root, &[], 60);
    assert!(!dup_out.status.success(), "duplicate package must fail");

    // 2. Layer violation: layer = 2 depending on std/lease (layer = 2) -> E1504
    let lay_dir = dir.join("layer_pkg");
    fs::create_dir_all(&lay_dir).unwrap();
    fs::write(lay_dir.join("caiman.toml"), "package = \"lease_bad_layer\"\nlayer = 2\ndepends = [\"std\", \"lease\"]\nexposes = [\"*\"]\n").unwrap();
    fs::write(lay_dir.join("app.cm"), "import std.lease.lease;\npub fn main() { }\n").unwrap();
    let lay_out = run_proto(&[lay_dir.join("app.cm").to_str().unwrap()], &root, &[], 60);
    assert!(!lay_out.status.success(), "layer <= dependency layer must fail:\n{}", report(&lay_out));
    assert!(text(&lay_out.stderr).contains("E1504"), "expected E1504:\n{}", report(&lay_out));

    // 3. Missing dependency in manifest -> fail
    let mis_dir = dir.join("missing_dep_pkg");
    fs::create_dir_all(&mis_dir).unwrap();
    fs::write(mis_dir.join("caiman.toml"), "package = \"lease_missing_dep\"\nlayer = 3\ndepends = [\"std\"]\nexposes = [\"*\"]\n").unwrap();
    fs::write(mis_dir.join("app.cm"), "import std.lease.lease;\npub fn main() { }\n").unwrap();
    let mis_out = run_proto(&[mis_dir.join("app.cm").to_str().unwrap()], &root, &[], 60);
    assert!(!mis_out.status.success(), "undeclared dependency must fail:\n{}", report(&mis_out));
}

#[test]
fn lease_edge_cases_malformed_frames_mid_corrupt_release_and_utd() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/lease_pkg"), "edge_cases");
    let log_path = dir.join("mid_corrupt.log");
    let cm = dir.join("lease_edge_cases.cm");
    let src = format!(
        r#"import std.lease.lease;
import std.lease.voter;
import std.data;
import std.io;

pub fn main() with Disk {{
    let key = bytes_from_str("group/0");
    var wire = bytes_with_cap(128);
    discard lease_msg_encode(wire, lease_msg_prepare(key, 1, 0, 0));
    let plen = bytes_get_be(wire, 0, 4);

    // Wrong key_hash with valid CRC -> InvalidMsg
    var bad_kh = bytes_new(bytes_len(wire));
    bytes_copy(bad_kh, 0, wire, 0, bytes_len(wire));
    bytes_put_be(bad_kh, 12, 8, 1234567);
    bytes_put_be(bad_kh, 4, 4, widen(crc32c(bad_kh, 8, plen)));
    print("BAD_KH", lease_msg_decode(bad_kh, 0) is Err(InvalidMsg));

    // Truncated frame -> -1 and InvalidMsg
    var trunc = bytes_new(bytes_len(wire) - 1);
    bytes_copy(trunc, 0, wire, 0, bytes_len(wire) - 1);
    print("TRUNC", lease_msg_frame_next(trunc, 0) == -1, lease_msg_decode(trunc, 0) is Err(InvalidMsg));

    // key_len == 0 with valid CRC -> InvalidMsg
    var zero_kl = bytes_with_cap(64);
    bytes_push_be(zero_kl, 4, 38);
    bytes_push_be(zero_kl, 4, 0);
    bytes_push_be(zero_kl, 2, 16);
    bytes_push_be(zero_kl, 2, 1);
    bytes_push_be(zero_kl, 8, lease_key_hash(bytes_new(0)));
    bytes_push_be(zero_kl, 2, 0);
    bytes_push_be(zero_kl, 8, 1);
    bytes_push_be(zero_kl, 8, 0);
    bytes_push_be(zero_kl, 8, 0);
    bytes_put_be(zero_kl, 4, 4, widen(crc32c(zero_kl, 8, 38)));
    print("ZERO_KL", lease_msg_decode(zero_kl, 0) is Err(InvalidMsg));

    // Out-of-range kind == 15 with valid CRC -> InvalidMsg
    var bad_k = bytes_new(bytes_len(wire));
    bytes_copy(bad_k, 0, wire, 0, bytes_len(wire));
    bytes_put_be(bad_k, 8, 2, 15);
    bytes_put_be(bad_k, 4, 4, widen(crc32c(bad_k, 8, plen)));
    print("BAD_KIND", lease_msg_decode(bad_k, 0) is Err(InvalidMsg));

    // Release by wrong holder, wrong epoch, and after commit
    let cfg = lease_config_default();
    var vst = voter_new_with_buckets(cfg, 64);
    let rk = bytes_from_str("slot/9");
    discard voter_handle_mem(vst, lease_msg_prepare(rk, 1, 0, 0), 1000);
    discard voter_handle_mem(vst, lease_msg_accept(rk, 1, 100, 2000), 1000);
    let rel_wh = voter_handle_mem(vst, lease_msg_release(rk, 1, 101), 1100);
    let rel_we = voter_handle_mem(vst, lease_msg_release(rk, 2, 100), 1100);
    discard voter_handle_mem(vst, lease_msg_commit(rk, 1, bytes_from_str("d")), 1200);
    let rel_ac = voter_handle_mem(vst, lease_msg_release(rk, 1, 100), 1200);
    print("REL_GUARDS", !rel_wh.ok, !rel_we.ok, !rel_ac.ok);

    // Mid-log corruption in voter_recover truncates at damaged record 2, preserves record 1
    let lpath = "{}";
    discard file_unlink(lpath);
    match file_open_append(lpath) {{
        Err(_) => {{ print("OPEN_ERR"); }},
        Ok(f) => {{
            var st1 = voter_new_with_buckets(cfg, 64);
            let k1 = bytes_from_str("k/1");
            let k2 = bytes_from_str("k/2");
            let k3 = bytes_from_str("k/3");
            discard voter_handle_durable(st1, f, lease_msg_prepare(k1, 1, 0, 0), 100);
            let pos1 = match file_size(f) {{ Ok(s) => s, Err(_) => -1 }};
            discard voter_handle_durable(st1, f, lease_msg_prepare(k2, 2, 0, 0), 100);
            discard voter_handle_durable(st1, f, lease_msg_prepare(k3, 3, 0, 0), 100);
            discard f.close();
            match file_open_read(lpath) {{
                Ok(rf) => {{
                    var all = bytes_with_cap(512);
                    discard io_file_read_all(rf, all);
                    discard rf.close();
                    let cur_b = widen(bytes_get(all, pos1 + 10));
                    bytes_put_be(all, pos1 + 10, 1, cur_b ^ 255);
                    discard file_replace(lpath, all, 0, bytes_len(all));
                }},
                Err(_) => {{}},
            }}
            var st2 = voter_new_with_buckets(cfg, 64);
            let rec_n = match voter_recover(st2, lpath) {{ Ok(n) => n, Err(_) => -1 }};
            let sz_after = match file_open_read(lpath) {{
                Ok(rf2) => {{ let s = match file_size(rf2) {{ Ok(v) => v, Err(_) => -1 }}; discard rf2.close(); s }},
                Err(_) => -1,
            }};
            let p1 = voter_handle_mem(st2, lease_msg_prepare(k1, 1, 0, 0), 200);
            let p2 = voter_handle_mem(st2, lease_msg_prepare(k2, 2, 0, 0), 200);
            print("MID_CORRUPT", rec_n == 1, sz_after == pos1, !p1.ok, p2.ok);
            discard file_unlink(lpath);
        }},
    }}

    // Up-to-date tie-breaking: (3, 99) < (3, 100), (2, 999) < (3, 100), (4, 0) > (3, 100)
    var utd = voter_new_with_buckets(cfg, 64);
    let uk = bytes_from_str("group/5");
    voter_set_watermark(utd, uk, 3, 100);
    let u1 = voter_handle_mem(utd, lease_msg_prepare(uk, 1, 3, 99), 1000);
    let u2 = voter_handle_mem(utd, lease_msg_prepare(uk, 1, 2, 999), 1000);
    let u3 = voter_handle_mem(utd, lease_msg_prepare(uk, 1, 4, 0), 1000);
    print("UTD_TIE", !u1.ok, !u2.ok, u3.ok);
}}
"#,
        log_path.display()
    );
    fs::write(&cm, src).unwrap();

    let bin = compile_mir_c(
        &cm,
        &dir,
        "lease_edge_san",
        &["-O2", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"],
    );
    let mut run_cmd = Command::new(&bin);
    run_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut run_cmd, scaled(60), "run lease_edge_san").unwrap();
    assert_eq!(out.status.code(), Some(0), "lease_edge_san:\n{}", report(&out));
    assert_no_san_findings(&out, "lease_edge_san");
    let so = text(&out.stdout);
    assert!(so.contains("BAD_KH true"), "{so}");
    assert!(so.contains("TRUNC true true"), "{so}");
    assert!(so.contains("ZERO_KL true"), "{so}");
    assert!(so.contains("BAD_KIND true"), "{so}");
    assert!(so.contains("REL_GUARDS true true true"), "{so}");
    assert!(so.contains("MID_CORRUPT true true true true"), "{so}");
    assert!(so.contains("UTD_TIE true true true"), "{so}");
}
