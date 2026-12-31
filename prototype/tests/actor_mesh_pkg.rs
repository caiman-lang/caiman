//! B-2408 (`std/actor_mesh/`): CAMF binary frame codec + 10,000-seed mutation fuzzing, LeasePort + CH64 golden vectors,
//! 256-slot MeshDirectory fencing, ActorHost bounded mailbox (256), static Registry dispatch, 4,096-entry idempotency ring,
//! and CMSNAP01 snapshot restore under interpreter, `gcc -O2 -ffp-contract=off`, and ASan+UBSan+LSan.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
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
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn assert_zero_live(out: &Output, label: &str) {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    // Process-init runtime tables allocate 6 fixed blocks (also true for `fn main() { print(1); }`).
    assert_eq!(live, 6, "{label}: leaked user blocks beyond 6 process-init blocks: {line}\n{}", report(out));
}

fn run_bin(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo_root());
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(src: &Path, dir: &Path, tag: &str, cflags: &str, extra_env: &[(&str, &str)]) -> Output {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_bin(&["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()], &[], scaled(120));
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .args(["-Wall", "-Werror", "-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}")).unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));

    let mut run = Command::new(&bin_path);
    run.env("CAIMAN_STATS", "1");
    for (k, v) in extra_env {
        run.env(k, v);
    }
    output_within(&mut run, scaled(180), &format!("run {tag}")).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn t1_manifest_lint_and_zero_core_comments() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("std/actor_mesh/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"actor_mesh\"",
        "layer = 2",
        "depends = [\"std\"]",
        "shared = [\"std\"]",
        "exposes = [\"*\"]",
        "opaque = [\"ActorHost\", \"MeshDirectory\"]",
        "max_exposed = 200",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in caiman.toml");
    }

    for f in ["camf.cm", "lease_port.cm", "directory.cm", "host.cm", "failover.cm"] {
        let s = fs::read_to_string(root.join("std/actor_mesh").join(f)).expect(f);
        assert!(!s.contains("// core:"), "std/actor_mesh/{f} must omit `// core:` comments");
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/actor_mesh/camf.cm",
            "std/actor_mesh/lease_port.cm",
            "std/actor_mesh/directory.cm",
            "std/actor_mesh/host.cm",
            "std/actor_mesh/failover.cm",
        ],
        &[],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
}

#[test]
fn t2_dual_engine_unit_tests_pass_and_leak_zero() {
    for (rel, min_units) in [
        ("std/actor_mesh/camf.cm", 5usize),
        ("std/actor_mesh/lease_port.cm", 5usize),
        ("std/actor_mesh/directory.cm", 1usize),
        ("std/actor_mesh/host.cm", 2usize),
        ("std/actor_mesh/failover.cm", 10usize),
    ] {
        let out = run_bin(&["test", "--engine", "both", "--json", rel], &[], scaled(300));
        assert!(out.status.success(), "{rel}: test failed\n{}", report(&out));
        let stdout = text(&out.stdout);
        let mut interp_pass = 0usize;
        let mut c_pass = 0usize;
        for line in stdout.lines().filter(|l| l.starts_with('{')) {
            assert!(
                line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
                "{rel}: unit failed or engines disagreed:\n{line}"
            );
            if line.contains("\"engine\":\"interp\"") {
                interp_pass += 1;
            } else if line.contains("\"engine\":\"c\"") {
                assert!(line.contains("\"live\":0"), "{rel}: C unit leaked:\n{line}");
                c_pass += 1;
            }
        }
        assert!(
            interp_pass >= min_units && c_pass >= min_units && interp_pass == c_pass,
            "{rel}: expected >= {min_units} passing units, got interp={interp_pass} c={c_pass}"
        );
    }
}

#[test]
fn t3_opaque_types_rejected_outside_package_e0706() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_pkg"), "opaque");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"opaque_probe\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
    )
    .unwrap();

    let bad_dir = dir.join("bad_dir.cm");
    fs::write(
        &bad_dir,
        "import std.actor_mesh.directory;\npub fn main() { let d = mesh_dir_new(1); print(d.self_node_id); }\n",
    )
    .unwrap();
    let out1 = run_bin(&[bad_dir.to_str().unwrap()], &[], scaled(60));
    assert!(!out1.status.success(), "expected E0706 for MeshDirectory field access");
    assert!(text(&out1.stderr).contains("E0706"), "{}", report(&out1));

    let bad_host = dir.join("bad_host.cm");
    fs::write(
        &bad_host,
        "import std.actor_mesh.directory;\nimport std.actor_mesh.host;\npub fn main() with Spawn, Suspend, Clock {\nlet d = mesh_dir_new(1);\nlet i = actor_idem_new(4096);\nlet h = actor_host_spawn(d, i, 0, false);\nprint(h.slot);\ndiscard actor_host_stop(h);\n}\n",
    )
    .unwrap();
    let out2 = run_bin(&[bad_host.to_str().unwrap()], &[], scaled(60));
    assert!(!out2.status.success(), "expected E0706 for ActorHost field access");
    assert!(text(&out2.stderr).contains("E0706"), "{}", report(&out2));
}

#[test]
fn t4_camf_10000_seed_mutation_fuzzing_both_engines_and_sanitizers() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_pkg"), "fuzz");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"camf_fuzz\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
    )
    .unwrap();
    let src = dir.join("fuzz.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.actor_mesh.camf;

fn next_rng(s: Int): Int {
    ((s * 1103515245) + 12345) & 2147483647
}

fn run_fuzz(): Int {
    let tp = bytes_from_str("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
    let frame = camf_frame_new(CAMF_KIND_ASK, 19, 888, tp, bytes_from_str("section/17"), bytes_from_str("hold-4"));
    var base = bytes_with_cap(128);
    let enc_ok = camf_encode(base, frame);
    if !(enc_ok is Ok(_)) { return -1; }
    let blen = bytes_len(base);

    var rng = 123456789;
    var seed = 0;
    var rejected = 0;
    var roundtrips = 0;
    while seed < 10000 {
        rng = next_rng(rng);
        let mode = rng & 3;
        if mode == 0 {
            let cut = rng % blen;
            let s = slice(base, 0, cut);
            if camf_decode(s, 0) is Err(BadFrame) { rejected = rejected + 1; }
        } else if mode == 1 {
            var mutb = bd_sub(base, 0, blen);
            let pos = (rng >> 4) % blen;
            let bit = 1 << ((rng >> 12) & 7);
            bytes_put_be(mutb, pos, 1, widen(bytes_get(mutb, pos)) ^ bit);
            if camf_decode(mutb, 0) is Err(BadFrame) { rejected = rejected + 1; }
        } else if mode == 2 {
            var randb = bytes_with_cap(32);
            let rlen = (rng >> 3) % 32;
            var j = 0;
            while j < rlen {
                rng = next_rng(rng);
                bytes_push_be(randb, 1, (rng >> 8) & 255);
                j = j + 1;
            }
            if camf_decode(randb, 0) is Err(BadFrame) { rejected = rejected + 1; }
        } else {
            let dec = camf_decode(base, 0);
            if dec is Ok(_) { roundtrips = roundtrips + 1; }
        }
        seed = seed + 1;
    }
    rejected + roundtrips
}

pub fn main() with Clock {
    let live0 = runtime_stat(2);
    let total = run_fuzz();
    let live1 = runtime_stat(2);
    if live1 != live0 { print("LEAK"); return {}; }
    print(total);
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "interp fuzz failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "10000", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "fuzz_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "O2 fuzz failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "10000", "{}", report(&o2_out));
    assert_zero_live(&o2_out, "fuzz_o2");

    let san_out = compile_and_run_c(&src, &dir, "fuzz_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "ASan fuzz failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "10000", "{}", report(&san_out));
    assert_zero_live(&san_out, "fuzz_san");
    no_findings(&san_out);
}

#[test]
fn t5_actor_runtime_mailbox_registry_idem_fencing_and_cmsnap01_o2_and_san() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_pkg"), "runtime");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"mesh_e2e\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
    )
    .unwrap();
    let src = dir.join("main.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;

fn run_overload_and_idem(h: borrow ActorHost, key: borrow Bytes, epoch: Int): Bool with Suspend {
    let last_rep: Channel[Bytes] = channel(1, Block);
    var i = 0;
    while i < 256 {
        let rep: Channel[Bytes] = if i == 255 { last_rep.clone() } else { channel(1, Block) };
        var body = bytes_new(20);
        bytes_put_be(body, 0, 4, 2);
        bytes_put_be(body, 4, 8, i);
        bytes_put_be(body, 12, 8, 50);
        let kcp = bd_sub(key, 0, bytes_len(key));
        let eik = bytes_new(0);
        let env = mesh_env_make(epoch, i, kcp, eik, body, rep);
        let sr = mesh_submit(h, env);
        if !(sr is Ok(_)) { return false; }
        i = i + 1;
    }
    let rep257: Channel[Bytes] = channel(1, Block);
    let k257 = bd_sub(key, 0, bytes_len(key));
    let ik257 = bytes_new(0);
    let b257 = bytes_new(4);
    let env257 = mesh_env_make(epoch, 257, k257, ik257, b257, rep257);
    let ov = mesh_submit(h, env257);
    if !(ov is Err(Overloaded)) { return false; }
    actor_host_resume(h);
    let r255 = mesh_recv_reply(last_rep);
    match r255 {
        Ok(pl) => widen(bytes_get_i64(pl, 0)) == 305,
        Err(_) => false,
    }
}

fn run_idem_fencing_checks(h: borrow ActorHost, key: borrow Bytes, ik: borrow Bytes, epoch: Int): Bool with Suspend {
    var b1 = bytes_with_cap(8);
    bytes_push_be(b1, 4, 1);
    bytes_push_be(b1, 4, 1128353869);
    let ka = bd_sub(key, 0, bytes_len(key));
    let ika = bd_sub(ik, 0, 16);
    let r1 = mesh_ask(h, epoch, 10, ka, ika, b1);
    if !(r1 is Ok(_)) { return false; }

    var b2 = bytes_with_cap(8);
    bytes_push_be(b2, 4, 1);
    bytes_push_be(b2, 4, 99999999);
    let kb = bd_sub(key, 0, bytes_len(key));
    let ikb = bd_sub(ik, 0, 16);
    let r2 = mesh_ask(h, epoch, 11, kb, ikb, b2);
    let ok2 = match r2 { Ok(pl) => bytes_get_be(pl, 4, 4) == 1128353869, Err(_) => false };
    if !ok2 { return false; }

    let kst = bd_sub(key, 0, bytes_len(key));
    let est = bytes_new(0);
    let bst = bytes_new(4);
    let r_no = mesh_ask(h, epoch - 1, 12, kst, est, bst);
    if !(r_no is Err(NotOwner(1, 1))) { return false; }

    let kfn = bd_sub(key, 0, bytes_len(key));
    let efn = bytes_new(0);
    let bfn = bytes_new(4);
    let r_fn = mesh_ask(h, epoch + 1, 13, kfn, efn, bfn);
    r_fn is Err(Fenced)
}

fn run_restore_check(snap: borrow Bytes, key: borrow Bytes, ik: Bytes, slot: Int, epoch: Int): Bool with Spawn, Suspend, Clock {
    if widen(bytes_get_i64(snap, 8)) != CMSNAP_MAGIC || widen(bytes_get_i64(snap, 16)) != 1 { return false; }
    var mdir2 = mesh_dir_new(1);
    if !mesh_dir_claim_local(mdir2, slot, LeaseGrant { epoch: epoch, valid_until_ms: 0 }) { return false; }
    var idem2 = actor_idem_new(4096);
    let dec = actor_idem_snapshot_decode(snap, idem2);
    let meta_ok = match dec {
        Ok(sm) => sm.gen == 7 && sm.slot_id == slot && sm.epoch == epoch && sm.idem_count == 1,
        Err(_) => false,
    };
    if !meta_ok { return false; }
    let h2 = actor_host_spawn(mdir2, idem2, slot, false);
    var b3 = bytes_with_cap(8);
    bytes_push_be(b3, 4, 1);
    bytes_push_be(b3, 4, 55555555);
    let kc = bd_sub(key, 0, bytes_len(key));
    let r3 = mesh_ask(h2, epoch, 14, kc, ik, b3);
    let ok3 = match r3 { Ok(pl) => bytes_get_be(pl, 4, 4) == 1128353869, Err(_) => false };
    let execs2 = actor_host_stop(h2);
    ok3 && execs2 == 0
}

fn run_e2e(): Bool with Spawn, Suspend, Clock {
    let key = bytes_from_str("section/42");
    let slot = mesh_slot_for_key(key);
    if slot != (ch64(key, 0, bytes_len(key)) & 255) { return false; }
    var lp = lease_port_new();
    let sk = lease_slot_key(slot);
    let g = match lease_acquire(lp, sk, 1, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(x) => x,
        Err(_) => { return false; },
    };
    if !lease_valid(g) { return false; }
    var mdir = mesh_dir_new(1);
    if !mesh_dir_claim_local(mdir, slot, g) { return false; }
    let h = actor_host_spawn(mdir, actor_idem_new(4096), slot, true);
    if !run_overload_and_idem(h, key, g.epoch) { discard actor_host_stop(h); return false; }
    var ik = bytes_new(16);
    bytes_put_be(ik, 0, 8, 111);
    bytes_put_be(ik, 8, 8, 222);
    if !run_idem_fencing_checks(h, key, ik, g.epoch) { discard actor_host_stop(h); return false; }
    let snap_res = actor_host_snapshot(h, 7);
    let execs1 = actor_host_stop(h);
    match snap_res {
        Ok(snap) => execs1 == 257 && run_restore_check(snap, key, ik, slot, g.epoch),
        Err(_) => false,
    }
}

fn run_expired_lease_fenced_check(): Bool with Spawn, Suspend, Clock {
    while monotonic_ms() < 2 { yield(); }
    let key = bytes_from_str("section/expired");
    let slot = mesh_slot_for_key(key);
    var exp_dir = mesh_dir_new(1);
    if !mesh_dir_claim_local(exp_dir, slot, LeaseGrant { epoch: 5, valid_until_ms: 1 }) {
        return false;
    }
    let h = actor_host_spawn(exp_dir, actor_idem_new(4096), slot, false);
    var b = bytes_with_cap(8);
    bytes_push_be(b, 4, 1);
    bytes_push_be(b, 4, 42);
    let kcp = bd_sub(key, 0, bytes_len(key));
    let ik = bytes_new(0);
    let res = mesh_ask(h, 5, 1, kcp, ik, b);
    let execs = actor_host_stop(h);
    (res is Err(Fenced)) && execs == 0
}

pub fn main() with Spawn, Suspend, Clock {
    let warm = run_e2e();
    yield();
    let live0 = runtime_stat(2);
    let ok_all = run_e2e() && run_expired_lease_fenced_check();
    yield();
    let live1 = runtime_stat(2);
    if !warm || !ok_all { print("OK_FALSE"); }
    else if live1 != live0 { print("LIVE_DIFF"); }
    else { print("ACTOR_MESH_E2E_OK"); }
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp_out.status.success(), "interp e2e failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "ACTOR_MESH_E2E_OK", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "e2e_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "O2 e2e failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "ACTOR_MESH_E2E_OK", "{}", report(&o2_out));
    assert_zero_live(&o2_out, "e2e_o2");

    let san_out = compile_and_run_c(&src, &dir, "e2e_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "ASan e2e failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "ACTOR_MESH_E2E_OK", "{}", report(&san_out));
    assert_zero_live(&san_out, "e2e_san");
    no_findings(&san_out);
}

#[test]
fn t6_camf_magic_key_len_max_frame_delta_push_and_traceparent() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_pkg"), "camf_hardening");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"camf_hardening\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
    )
    .unwrap();
    let src = dir.join("main.cm");
    fs::write(
        &src,
        r#"import std.data;
import std.actor_mesh.camf;

fn check_camf_hardening(): Bool {
    // 1. Magic "CAMF" right after [0..4) len and [4..8) crc32c; CAMF_MIN_BODY_LEN == 27
    if CAMF_MIN_BODY_LEN != 27 || CAMF_MAX_KEY_LEN != 1024 || CAMF_MAX_FRAME != 16777216 {
        return false;
    }
    if CAMF_KIND_DELTA_PUSH != 8 || CAMF_FLAG_HAS_TRACE != 1 { return false; }

    let tp = bytes_from_str("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
    let dp = camf_frame_new(CAMF_KIND_DELTA_PUSH, 99, 777, tp, bytes_from_str("slot/42"), bytes_from_str("delta-body"));
    var wire = bytes_with_cap(256);
    if !(camf_encode(wire, dp) is Ok(_)) { return false; }
    // Verify exact wire layout: [0..4) len == byte_len(crc_input), [8..12) == "CAMF"
    let flen = bytes_get_be(wire, 0, 4);
    if flen != bytes_len(wire) - 8 { return false; }
    if !bytes_eq(wire, 8, bytes_from_str("CAMF"), 0, 4) { return false; }
    if bytes_get_be(wire, 12, 2) != CAMF_KIND_DELTA_PUSH { return false; }
    if widen(bytes_get(wire, 32)) != CAMF_FLAG_HAS_TRACE { return false; }

    let ok_dec = match camf_decode_strict(wire, 0) {
        Ok(f) => f.kind == CAMF_KIND_DELTA_PUSH
            && f.slot_epoch == 99
            && f.corr_id == 777
            && bytes_len(f.traceparent) == 55
            && bytes_eq(f.traceparent, 0, bytes_from_str("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"), 0, 55)
            && bytes_eq(f.key, 0, bytes_from_str("slot/42"), 0, 7)
            && bytes_eq(f.body, 0, bytes_from_str("delta-body"), 0, 10),
        Err(_) => false,
    };
    if !ok_dec { return false; }

    // 2. Bad magic rejected even if CRC recomputed over corrupted magic
    var bad_magic = bd_sub(wire, 0, bytes_len(wire));
    bytes_put_be(bad_magic, 8, 4, 1481592664); // "XAMF"
    bytes_put_be(bad_magic, 4, 4, widen(crc32c(bad_magic, 8, flen)));
    if !(camf_decode_checked(bad_magic, 0) is Err(BadMagic)) { return false; }

    // 3. Invalid kinds 0 and 9 rejected
    var k0 = bytes_with_cap(64);
    if !(camf_encode(k0, camf_frame_new(0, 1, 1, bytes_new(0), bytes_from_str("k"), bytes_new(0))) is Err(BadFrame)) { return false; }
    var k9 = bytes_with_cap(64);
    if !(camf_encode(k9, camf_frame_new(9, 1, 1, bytes_new(0), bytes_from_str("k"), bytes_new(0))) is Err(BadFrame)) { return false; }

    // 4. key_len == 0 rejected for Ask/DeltaPush and in camf_decode_strict; key_len == 1024 ok; key_len == 1025 rejected
    var z_ask = bytes_with_cap(64);
    if !(camf_encode(z_ask, camf_frame_new(CAMF_KIND_ASK, 1, 1, bytes_new(0), bytes_new(0), bytes_from_str("x"))) is Err(BadFrame)) { return false; }
    var k1024 = bytes_new(1024);
    var w1024 = bytes_with_cap(1100);
    if !(camf_encode(w1024, camf_frame_new(CAMF_KIND_ASK, 1, 2, bytes_new(0), k1024, bytes_from_str("ok"))) is Ok(_)) { return false; }
    if !(camf_decode_strict(w1024, 0) is Ok(_)) { return false; }
    var k1025 = bytes_new(1025);
    var w1025 = bytes_with_cap(1200);
    if !(camf_encode(w1025, camf_frame_new(CAMF_KIND_ASK, 1, 3, bytes_new(0), k1025, bytes_from_str("no"))) is Err(BadFrame)) { return false; }

    // 5. Overlong CAMF_MAX_FRAME header rejected BEFORE payload allocation (only 12-byte stub buffer!)
    var huge = bytes_new(12);
    bytes_put_be(huge, 0, 4, CAMF_MAX_FRAME + 1);
    bytes_put_be(huge, 4, 4, 0);
    bytes_put_be(huge, 8, 4, CAMF_MAGIC);
    if !(camf_decode_checked(huge, 0) is Err(FrameTooLarge)) { return false; }

    // 6. Malformed traceparent rejected
    var bad_tp = bytes_with_cap(128);
    if !(camf_encode(bad_tp, camf_frame_new(CAMF_KIND_ASK, 1, 4, bytes_from_str("not-w3c"), bytes_from_str("k"), bytes_new(0))) is Err(BadFrame)) { return false; }

    true
}

pub fn main() with Clock {
    let live0 = runtime_stat(2);
    let ok = check_camf_hardening();
    let live1 = runtime_stat(2);
    if !ok { print("FAIL"); }
    else if live1 != live0 { print("LEAK"); }
    else { print("CAMF_HARDENING_OK"); }
}
"#,
    )
    .unwrap();

    let interp_out = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp_out.status.success(), "interp failed\n{}", report(&interp_out));
    assert_eq!(text(&interp_out.stdout).trim(), "CAMF_HARDENING_OK", "{}", report(&interp_out));

    let o2_out = compile_and_run_c(&src, &dir, "camf_o2", O2_FLAGS, &[]);
    assert!(o2_out.status.success(), "O2 failed\n{}", report(&o2_out));
    assert_eq!(text(&o2_out.stdout).trim(), "CAMF_HARDENING_OK", "{}", report(&o2_out));
    assert_zero_live(&o2_out, "camf_o2");

    let san_out = compile_and_run_c(&src, &dir, "camf_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san_out.status.success(), "ASan failed\n{}", report(&san_out));
    assert_eq!(text(&san_out.stdout).trim(), "CAMF_HARDENING_OK", "{}", report(&san_out));
    assert_zero_live(&san_out, "camf_san");
    no_findings(&san_out);
}
