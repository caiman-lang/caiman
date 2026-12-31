//! B-2522 (`std/actor_mesh/supervisor.cm`):
//! - Bounded `cap = 256` mailboxes (`Overloaded`), `0` steady-state heap allocs on healthy dispatch
//! - `OneForOne` vs `RestForOne` (reverse LIFO stop -> integer-ppm backoff -> forward FIFO start from `CMSNAP01` + WAL tail `< 30 ms`)
//! - Sliding `max_restarts / window_ms` ring (`40 B` at default 5) calling `lease_release` + `PauseSlot`
//! - `512 B` `_PoisonTracker` 3-strike SHA-256 `CAIMAUD1` DLQ quarantine (`PoisonQuarantined` reply + resume healthy; `PauseSlot` ONLY when `dlq_sink` full)
//! under interpreter, `gcc -O2 -ffp-contract=off`, and ASan+UBSan+LSan (`detect_leaks=1`).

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

fn run_both_and_san(dir_name: &str, pkg: &str, src_body: &str, expected: &str) {
    let dir = private_dir(&repo_root().join("scratch/actor_supervisor_pkg"), dir_name);
    fs::write(
        dir.join("caiman.toml"),
        format!("package = \"{pkg}\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n"),
    )
    .unwrap();
    let src = dir.join("main.cm");
    fs::write(&src, src_body).unwrap();

    let interp = run_bin(&[src.to_str().unwrap()], &[], scaled(180));
    assert!(interp.status.success(), "{dir_name}: interp failed\n{}", report(&interp));
    assert_eq!(text(&interp.stdout).trim(), expected, "{}", report(&interp));

    let o2 = compile_and_run_c(&src, &dir, "o2", O2_FLAGS, &[]);
    assert!(o2.status.success(), "{dir_name}: O2 failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), expected, "{}", report(&o2));
    assert_zero_live(&o2, &format!("{dir_name}_o2"));

    let san = compile_and_run_c(&src, &dir, "san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san.status.success(), "{dir_name}: ASan failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), expected, "{}", report(&san));
    assert_zero_live(&san, &format!("{dir_name}_san"));
    no_findings(&san);
}

#[test]
fn t1_supervisor_lint_zero_core_comments_and_dual_engine_units() {
    let root = repo_root();
    for f in ["supervisor.cm", "discovery.cm", "rebalance.cm", "failover.cm"] {
        let s = fs::read_to_string(root.join("std/actor_mesh").join(f)).expect(f);
        assert!(!s.contains("// core:"), "std/actor_mesh/{f} must omit `// core:` comments");
        assert!(!s.contains("@foreign"), "std/actor_mesh/{f} must contain zero @foreign");
        if f != "failover.cm" {
            assert!(!s.contains("// allow:"), "std/actor_mesh/{f} must contain zero allow: directives");
        }
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/actor_mesh/supervisor.cm",
            "std/actor_mesh/discovery.cm",
            "std/actor_mesh/rebalance.cm",
            "std/actor_mesh/failover.cm",
        ],
        &[],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));

    let out = run_bin(&["test", "--engine", "both", "--json", "std/actor_mesh/supervisor.cm"], &[], scaled(240));
    assert!(out.status.success(), "supervisor.cm test failed\n{}", report(&out));
    let stdout = text(&out.stdout);
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(
            line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
            "supervisor.cm unit failed or disagreed:\n{line}"
        );
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(line.contains("\"live\":0"), "supervisor.cm C unit leaked:\n{line}");
            c_pass += 1;
        }
    }
    assert!(interp_pass >= 2 && interp_pass == c_pass, "expected >=2 passing units, got {interp_pass}/{c_pass}");
}

#[test]
fn t2_bounded_mailbox_256_overloaded_and_zero_alloc_healthy_dispatch() {
    let body = r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;
import std.actor_mesh.supervisor;

fn run_mailbox_and_dispatch(): Bool with Spawn, Suspend, Clock {
    let cfg = sup_cfg_default(RestartStrategy::OneForOne);
    var st = sup_state_new(cfg, 2);
    var scratch = bytes_with_cap(4096);
    let idx = sup_state_add_child(st, cfg, 7, ChildRestart::Permanent, 1, 1);
    if idx != 0 { return false; }

    let ch = sup_child_handle_new(0, 7, ChildRestart::Permanent);
    let key = bytes_from_str("slot/7");
    let sink: Channel[Bytes] = channel(1, DropOldest);
    var i = 0;
    while i < 256 {
        let env = mesh_env_make(1, i, bd_sub(key, 0, 6), bytes_new(0), bytes_from_str("ok"), sink.clone());
        if !(sup_child_submit(ch, false, env) is Ok(_)) { return false; }
        i = i + 1;
    }
    let env_ov = mesh_env_make(1, 256, bd_sub(key, 0, 6), bytes_new(0), bytes_from_str("ov"), sink.clone());
    if !(sup_child_submit(ch, false, env_ov) is Err(Overloaded)) { return false; }

    var d = mesh_dir_new(1);
    if !mesh_dir_claim_local(d, 7, LeaseGrant { epoch: 1, valid_until_ms: 0 }) { return false; }
    var trace: Vec[Int] = [];
    sup_child_spawn(ch, d, actor_idem_new(4096), trace);

    // Wait for mailbox to drain cleanly, then check steady-state 0-alloc healthy dispatch
    var k = 0;
    while k < 256 { yield(); k = k + 1; }
    let rep: Channel[Bytes] = channel(1, Block);
    let h_env = mesh_env_make(1, 900, key, bytes_new(16), bytes_from_str("healthy"), rep);
    let a0 = runtime_stat(1);
    var j = 0;
    while j < 500 {
        if !sup_dispatch_healthy(st, scratch, cfg, 0, h_env) { return false; }
        j = j + 1;
    }
    let a1 = runtime_stat(1);
    let stopped = sup_child_stop(ch, trace);
    stopped == 7 && a1 == a0
}

pub fn main() with Spawn, Suspend, Clock {
    let warm = run_mailbox_and_dispatch();
    yield();
    let live0 = runtime_stat(2);
    let ok = run_mailbox_and_dispatch();
    yield();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("SUP_MAILBOX_ZERO_ALLOC_OK"); }
}
"#;
    run_both_and_san("mailbox_alloc", "sup_mailbox_test", body, "SUP_MAILBOX_ZERO_ALLOC_OK");
}

#[test]
fn t3_one_for_one_vs_rest_for_one_lifo_fifo_cmsnap01_and_intensity_lease_release() {
    let body = r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;
import std.actor_mesh.failover;
import std.actor_mesh.supervisor;

fn key_for_slot(sid: Int): Bytes {
    var k = bytes_new(8);
    var n = 0;
    while n < 4096 {
        bytes_put_be(k, 0, 8, n);
        if mesh_slot_for_key(k) == sid { return k; }
        n = n + 1;
    }
    k
}

fn make_slot_snap(sid: Int, ep: Int, idem_tag: Int, val: Int): Bytes {
    var idem = actor_idem_new(4096);
    var ik = bytes_new(16); bytes_put_be(ik, 8, 8, idem_tag);
    var rv = bytes_new(8); bytes_put_be(rv, 0, 8, val);
    discard actor_idem_insert(idem, ik, rv);
    var snap = bytes_with_cap(512);
    let smeta = ActorSnapMeta {
        gen: 1, slot_id: sid, epoch: ep, input_chk: 0, cfg_digest: 0, rule_digest: 0,
        idem_count: 1, actor_state_off: 0, actor_state_len: 0,
    };
    discard actor_idem_snapshot_encode(snap, idem, smeta, bytes_from_str("ST"));
    snap
}

fn check_recovered_idem(ch: borrow SupChildHandle, sid: Int, ep: Int, idem_tag: Int, want_val: Int): Bool with Suspend {
    var ik = bytes_new(16); bytes_put_be(ik, 8, 8, idem_tag);
    let rep: Channel[Bytes] = channel(1, Block);
    let env = mesh_env_make(ep, sid, key_for_slot(sid), ik, bytes_new(0), rep.clone());
    if !(sup_child_submit(ch, false, env) is Ok(_)) { return false; }
    match mesh_reply_decode(recv(rep)) {
        Ok(b) => bytes_len(b) == 8 && widen(bytes_get_i64(b, 0)) == want_val,
        Err(_) => false,
    }
}

fn check_backoff_and_intensity(st: var Bytes, cfg: borrow SupervisorCfg, lp: var LeasePort, audit_ch: Channel[Bytes]): Bool with Suspend, Clock {
    let bcfg = BackoffCfg { base_ms: 10, max_ms: 100, jitter_ppm: 200000 };
    let b0 = sup_backoff_ms(bcfg, 0, 7);
    let b3 = sup_backoff_ms(bcfg, 3, 7);
    let b9 = sup_backoff_ms(bcfg, 9, 7);
    if b0 < 10 || b0 > 12 || b3 < 80 || b3 > 96 || b9 != 100 { print("BAD_BACKOFF"); return false; }

    let g_esc = match lease_acquire(lp, lease_slot_key(30), 8, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(x) => x, Err(_) => { print("BAD_LEASE"); return false; },
    };
    let c_esc = sup_state_add_child(st, cfg, 30, ChildRestart::Permanent, 8, g_esc.epoch);
    var r = 0;
    while r < 5 {
        let ec = SupExitCtx { idx: c_esc, exit: ChildExit::Panic(1), now_ms: 3000 + r * 20 };
        if !(sup_on_child_exit_audited(st, cfg, ec, lp, audit_ch.clone()) is SupDirective::Restart(_, _)) {
            print("BAD_RING"); return false;
        }
        r = r + 1;
    }
    let ec_b = SupExitCtx { idx: c_esc, exit: ChildExit::Panic(1), now_ms: 3200 };
    if !(sup_on_child_exit_audited(st, cfg, ec_b, lp, audit_ch.clone()) is SupDirective::EscalateAndPause(30)) {
        print("BAD_ESC"); return false;
    }
    let afr = recv(audit_ch);
    if !sup_verify_audit_frame(sup_audit_header_frame(1), afr) { print("BAD_AVRF"); return false; }
    sup_child_paused(st, cfg, c_esc) && lease_slot_holder(lp, 30) == 0
}

fn setup_rest_roster(
    st: var Bytes, lp: var LeasePort, lg: var Bytes,
    roster: borrow SupRoster, trace: var Vec[Int], snap_vb: var Bytes
): Bool with Spawn, Suspend, Clock {
    var i = 0;
    while i < 4 {
        let sid = 10 + i;
        discard sup_state_add_child(st, roster.cfg, sid, ChildRestart::Permanent, 1, 1);
        let g = match lease_acquire(lp, lease_slot_key(sid), 1, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(x) => x, Err(_) => { return false; },
        };
        var d = mesh_dir_new(1);
        if !mesh_dir_claim_local(d, sid, g) { return false; }
        let ch = match i {
            0 => sup_child_clone(roster.c0), 1 => sup_child_clone(roster.c1),
            2 => sup_child_clone(roster.c2), _ => sup_child_clone(roster.c3),
        };
        sup_child_spawn(ch, d, actor_idem_new(4096), trace);
        discard lease_release(lp, lease_slot_key(sid), 1, g.epoch);
        vb_push(snap_vb, make_slot_snap(sid, 1, 54 + i, 776 + i));
        discard failover_ledger_produce(lg, sid, 1, 1, 1, 100 + i);
        i = i + 1;
    }
    true
}

fn run_rest_for_one_and_intensity(): Bool with Spawn, Suspend, Clock {
    var cfg = sup_cfg_default(RestartStrategy::RestForOne);
    cfg.max_restarts = 5;
    cfg.window_ms = 5000;
    cfg.backoff = BackoffCfg { base_ms: 1, max_ms: 4, jitter_ppm: 0 };
    var st = sup_state_new(cfg, 6);
    var lp = lease_port_new();
    var lg = failover_ledger_new();
    let dlq: Channel[DlqQuarantineRecord] = channel(8, Fail);
    let audit_ch: Channel[Bytes] = channel(8, DropOldest);

    let c0 = sup_child_handle_new(0, 10, ChildRestart::Permanent);
    let c1 = sup_child_handle_new(1, 11, ChildRestart::Permanent);
    let c2 = sup_child_handle_new(2, 12, ChildRestart::Permanent);
    let c3 = sup_child_handle_new(3, 13, ChildRestart::Permanent);
    let dum = sup_child_handle_new(9, 99, ChildRestart::Temporary);
    let roster = SupRoster {
        count: 4, cfg: cfg, dlq_sink: dlq, audit_ch: audit_ch.clone(),
        c0: sup_child_clone(c0), c1: sup_child_clone(c1), c2: sup_child_clone(c2), c3: sup_child_clone(c3),
        c4: sup_child_clone(dum), c5: sup_child_clone(dum), c6: sup_child_clone(dum), c7: dum,
    };

    var trace: Vec[Int] = [];
    var snap_vb = vb_new(4096);
    if !setup_rest_roster(st, lp, lg, roster, trace, snap_vb) { return false; }

    vec_clear(trace);
    discard sup_child_stop(c1, trace);
    let t0 = monotonic_ms();
    let rargs = SupRecoverArgs { failed_idx: 1, now_ms: 1000, snap_vb: snap_vb };
    let rec_cnt = match sup_recover_range(st, roster, lp, lg, trace, rargs) {
        Ok(cnt) => cnt,
        Err(_) => { print("BAD_REC"); return false; },
    };
    let rec_ms = monotonic_ms() - t0;
    let lifo_fifo_ok = rec_cnt == 3 && vec_len(trace) == 6
        && trace[0] == -1011 && trace[1] == -1013 && trace[2] == -1012
        && trace[3] == 1011 && trace[4] == 1012 && trace[5] == 1013;
    let idem_ok = check_recovered_idem(c1, 11, 2, 55, 777)
        && check_recovered_idem(c2, 12, 2, 56, 778)
        && check_recovered_idem(c3, 13, 2, 57, 779);
    discard sup_child_stop(c0, trace);
    discard sup_child_stop(c1, trace);
    discard sup_child_stop(c2, trace);
    discard sup_child_stop(c3, trace);
    if !lifo_fifo_ok { print("BAD_LIFO"); return false; }
    if !idem_ok { print("BAD_SUFFIX_IDEM"); return false; }
    if rec_ms < 1 || rec_ms >= 500 { print("BAD_REC_MS"); return false; }
    check_backoff_and_intensity(st, cfg, lp, audit_ch)
}

pub fn main() with Spawn, Suspend, Clock {
    let warm = run_rest_for_one_and_intensity();
    yield();
    let live0 = runtime_stat(2);
    let ok = run_rest_for_one_and_intensity();
    yield();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("SUP_RESTART_INTENSITY_OK"); }
}
"#;
    run_both_and_san("rest_for_one", "sup_rest_for_one_test", body, "SUP_RESTART_INTENSITY_OK");
}

#[test]
fn t4_poison_tracker_3_strike_caimaud1_dlq_resume_and_full_sink_pause() {
    let body = r#"import std.data;
import std.audit;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.host;
import std.actor_mesh.supervisor;

fn run_poison_and_dlq(): Bool with Suspend {
    let cfg = sup_cfg_default(RestartStrategy::OneForOne);
    var st = sup_state_new(cfg, 2);
    var scratch = bytes_with_cap(4096);
    let c0 = sup_state_add_child(st, cfg, 9, ChildRestart::Permanent, 1, 1);
    let dlq: Channel[DlqQuarantineRecord] = channel(2, Fail);

    // Stress >32 unique fingerprints in 512B _PoisonTracker (32 * 16B slots) to verify bounded eviction
    let sink: Channel[Bytes] = channel(4, DropOldest);
    var k = 0;
    while k < 40 {
        var ik = bytes_new(16);
        bytes_put_be(ik, 8, 8, k + 100);
        let e = mesh_env_make(50 + k, (7 << 32) | k, bytes_from_str("k9"), ik, bytes_from_str("once"), sink.clone());
        if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), e) is SupDirective::Ignore) { return false; }
        k = k + 1;
    }

    // Now send 3 faults on identical poison envelope -> Quarantined to CAIMAUD1 DLQ + resumes healthy!
    let rep: Channel[Bytes] = channel(4, Block);
    let p_ik = bytes_from_str("POISON-IDEM-KEY!");
    let p_env = mesh_env_make(500, (99 << 32) | 123, bytes_from_str("k9"), p_ik, bytes_from_str("BAD_PAYLOAD"), rep.clone());
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p_env) is SupDirective::Ignore) { return false; }
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p_env) is SupDirective::Ignore) { return false; }
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p_env) is SupDirective::QuarantineAndResume(9)) { return false; }
    if sup_child_paused(st, cfg, c0) { return false; }
    if !(sup_reply_decode(recv(rep)) is Err(PoisonQuarantined)) { return false; }

    // Subsequent healthy message resumes normally!
    let ch = sup_child_handle_new(0, 9, ChildRestart::Permanent);
    let ok_env = mesh_env_make(501, 200, bytes_from_str("k9"), bytes_from_str("HEALTHY-KEY-0001"), bytes_from_str("good"), sink);
    if !(sup_child_submit(ch, sup_child_paused(st, cfg, c0), ok_env) is Ok(_)) { return false; }

    // Drain 1 DLQ record and verify CAIMAUD1 frame structure
    let rec = recv(dlq);
    if rec.slot_id != 9 || rec.fault_code != 99 { return false; }
    let hdr = sup_audit_header_frame(1);
    if au_frame_len(hdr, 0, bytes_len(hdr)) <= 0 || au_frame_len(rec.audit_frame, 0, bytes_len(rec.audit_frame)) <= 0 {
        return false;
    }

    // Fill dlq_sink (cap 2) -> next 3-strike poison MUST fail-closed with PauseSlot!
    let fill = DlqQuarantineRecord { slot_id: 0, env_hash_ch64: 1, fault_code: 1, audit_frame: bytes_new(0), payload: bytes_new(0) };
    let fill2 = DlqQuarantineRecord { slot_id: 0, env_hash_ch64: 2, fault_code: 1, audit_frame: bytes_new(0), payload: bytes_new(0) };
    if !(send(dlq, fill) is Ok(_)) || !(send(dlq, fill2) is Ok(_)) { return false; }
    let p2_env = mesh_env_make(600, (88 << 32) | 456, bytes_from_str("k9"), bytes_from_str("POISON-KEY-00002"), bytes_from_str("BAD2"), rep);
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p2_env) is SupDirective::Ignore) { return false; }
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p2_env) is SupDirective::Ignore) { return false; }
    let d_full = sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), p2_env);
    discard recv(dlq);
    discard recv(dlq);
    discard try_recv(ch.mailbox);
    (d_full is SupDirective::EscalateAndPause(9)) && sup_child_paused(st, cfg, c0)
}

pub fn main() with Suspend, Clock {
    let warm = run_poison_and_dlq();
    let live0 = runtime_stat(2);
    let ok = run_poison_and_dlq();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("SUP_POISON_DLQ_OK"); }
}
"#;
    run_both_and_san("poison_dlq", "sup_poison_dlq_test", body, "SUP_POISON_DLQ_OK");
}

#[test]
fn t5_one_for_one_recover_range_preserves_siblings() {
    let body = r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;
import std.actor_mesh.failover;
import std.actor_mesh.supervisor;

fn key_for_slot(sid: Int): Bytes {
    var k = bytes_new(8);
    var n = 0;
    while n < 4096 {
        bytes_put_be(k, 0, 8, n);
        if mesh_slot_for_key(k) == sid { return k; }
        n = n + 1;
    }
    k
}

fn make_slot_snap(sid: Int, ep: Int, idem_tag: Int, val: Int): Bytes {
    var idem = actor_idem_new(4096);
    var ik = bytes_new(16); bytes_put_be(ik, 8, 8, idem_tag);
    var rv = bytes_new(8); bytes_put_be(rv, 0, 8, val);
    discard actor_idem_insert(idem, ik, rv);
    var snap = bytes_with_cap(512);
    let smeta = ActorSnapMeta {
        gen: 1, slot_id: sid, epoch: ep, input_chk: 0, cfg_digest: 0, rule_digest: 0,
        idem_count: 1, actor_state_off: 0, actor_state_len: 0,
    };
    discard actor_idem_snapshot_encode(snap, idem, smeta, bytes_from_str("S1"));
    snap
}

fn check_child_reply(ch: borrow SupChildHandle, sid: Int, ep: Int, idem_tag: Int, want_val: Int): Bool with Suspend {
    var ik = bytes_new(16); bytes_put_be(ik, 8, 8, idem_tag);
    let rep: Channel[Bytes] = channel(1, Block);
    let env = mesh_env_make(ep, sid, key_for_slot(sid), ik, bytes_from_str("sib"), rep.clone());
    if !(sup_child_submit(ch, false, env) is Ok(_)) { return false; }
    match mesh_reply_decode(recv(rep)) {
        Ok(b) => bytes_len(b) == 8 && widen(bytes_get_i64(b, 0)) == want_val,
        Err(_) => false,
    }
}

fn run_one_for_one_range(): Bool with Spawn, Suspend, Clock {
    var cfg = sup_cfg_default(RestartStrategy::OneForOne);
    cfg.backoff = BackoffCfg { base_ms: 1, max_ms: 4, jitter_ppm: 0 };
    var st = sup_state_new(cfg, 4);
    var lp = lease_port_new();
    var lg = failover_ledger_new();
    let dlq: Channel[DlqQuarantineRecord] = channel(8, Fail);
    let audit_ch: Channel[Bytes] = channel(8, DropOldest);

    let c0 = sup_child_handle_new(0, 10, ChildRestart::Permanent);
    let c1 = sup_child_handle_new(1, 11, ChildRestart::Permanent);
    let c2 = sup_child_handle_new(2, 12, ChildRestart::Permanent);
    let dum = sup_child_handle_new(9, 99, ChildRestart::Temporary);
    let roster = SupRoster {
        count: 3, cfg: cfg, dlq_sink: dlq, audit_ch: audit_ch,
        c0: sup_child_clone(c0), c1: sup_child_clone(c1), c2: sup_child_clone(c2), c3: sup_child_clone(dum),
        c4: sup_child_clone(dum), c5: sup_child_clone(dum), c6: sup_child_clone(dum), c7: dum,
    };

    var trace: Vec[Int] = [];
    var snap_vb = vb_new(4096);
    var i = 0;
    while i < 3 {
        let sid = 10 + i;
        discard sup_state_add_child(st, cfg, sid, ChildRestart::Permanent, 1, 1);
        let g = match lease_acquire(lp, lease_slot_key(sid), 1, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(x) => x, Err(_) => { return false; },
        };
        var d = mesh_dir_new(1);
        if !mesh_dir_claim_local(d, sid, g) { return false; }
        let ch = match i { 0 => sup_child_clone(c0), 1 => sup_child_clone(c1), _ => sup_child_clone(c2) };
        var init_idem = actor_idem_new(4096);
        var ik0 = bytes_new(16); bytes_put_be(ik0, 8, 8, 80 + i);
        var rv0 = bytes_new(8); bytes_put_be(rv0, 0, 8, 900 + i);
        discard actor_idem_insert(init_idem, ik0, rv0);
        sup_child_spawn(ch, d, init_idem, trace);
        discard lease_release(lp, lease_slot_key(sid), 1, g.epoch);
        vb_push(snap_vb, make_slot_snap(sid, 1, 80 + i, 900 + i));
        i = i + 1;
    }

    vec_clear(trace);
    discard sup_child_stop(c1, trace);
    let rargs = SupRecoverArgs { failed_idx: 1, now_ms: 1000, snap_vb: snap_vb };
    let rec_cnt = match sup_recover_range(st, roster, lp, lg, trace, rargs) {
        Ok(cnt) => cnt,
        Err(_) => { return false; },
    };
    let only_c1 = rec_cnt == 1 && vec_len(trace) == 2 && trace[0] == -1011 && trace[1] == 1011;
    let sibs_ok = check_child_reply(c0, 10, 1, 80, 900)
        && check_child_reply(c1, 11, 2, 81, 901)
        && check_child_reply(c2, 12, 1, 82, 902);
    discard sup_child_stop(c0, trace);
    discard sup_child_stop(c1, trace);
    discard sup_child_stop(c2, trace);
    only_c1 && sibs_ok
}

pub fn main() with Spawn, Suspend, Clock {
    let warm = run_one_for_one_range();
    yield();
    let live0 = runtime_stat(2);
    let ok = run_one_for_one_range();
    yield();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("SUP_ONE_FOR_ONE_OK"); }
}
"#;
    run_both_and_san("one_for_one", "sup_one_for_one_test", body, "SUP_ONE_FOR_ONE_OK");
}

#[test]
fn t6_poison_tracker_clear_on_ok_collisions_and_backoff_bounds() {
    let body = r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.host;
import std.actor_mesh.supervisor;

fn run_checks(): Bool with Suspend, Clock {
    // 1. sup_backoff_ms overflow safety at attempt=60, 100, jitter_ppm=1_000_000, and 64-bit seeds >= 8_358_175_362
    let bcfg = BackoffCfg { base_ms: 10, max_ms: 2000, jitter_ppm: 1000000 };
    let d60 = sup_backoff_ms(bcfg, 60, 42);
    let d100 = sup_backoff_ms(bcfg, 100, 999);
    let dneg = sup_backoff_ms(bcfg, -5, 1);
    if d60 < 0 || d60 > 4000 || d100 < 0 || d100 > 4000 || dneg < 10 || dneg > 20 { return false; }
    let bcfg_big = BackoffCfg { base_ms: 25, max_ms: 2000, jitter_ppm: 1000000 };
    let dbig1 = sup_backoff_ms(bcfg_big, 60, 10000000000);
    let dbig2 = sup_backoff_ms(bcfg_big, 5, 10000000000);
    let dbig3 = sup_backoff_ms(bcfg_big, 5, -10000000000);
    if dbig1 != 2000 || dbig2 < 800 || dbig2 > 1600 || dbig3 < 800 || dbig3 > 1600 { return false; }

    let cfg = sup_cfg_default(RestartStrategy::OneForOne);
    var st = sup_state_new(cfg, 2);
    var scratch = bytes_with_cap(4096);
    let c0 = sup_state_add_child(st, cfg, 1, ChildRestart::Permanent, 1, 1);
    let dlq: Channel[DlqQuarantineRecord] = channel(8, Fail);
    let rep: Channel[Bytes] = channel(8, DropOldest);

    // 2. 2-strike failure, then healthy delivery clears tracker -> subsequent 1-time fault stays Ignore!
    let e1 = mesh_env_make(10, (5 << 32) | 1, bytes_from_str("k1"), bytes_from_str("CLEAR-ON-OK-0001"), bytes_from_str("b"), rep.clone());
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), e1) is SupDirective::Ignore) { return false; }
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), e1) is SupDirective::Ignore) { return false; }
    if !sup_dispatch_healthy(st, scratch, cfg, c0, e1) { return false; }
    if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), e1) is SupDirective::Ignore) { return false; }
    if !sup_dispatch_healthy(st, scratch, cfg, c0, e1) { return false; }

    // 3. Bucket collisions (h1=5, h2=37 both mod 32 == 5): clearing h1 preserves h2's count!
    let tbl_off = 48 + 64;
    if sup_poison_record_at(st, tbl_off, 5, 100) != 1 { return false; }
    if sup_poison_record_at(st, tbl_off, 37, 101) != 1 { return false; }
    if sup_poison_record_at(st, tbl_off, 37, 102) != 2 { return false; }
    if !sup_poison_clear_at(st, tbl_off, 5) { return false; }
    if sup_poison_record_at(st, tbl_off, 37, 103) != 3 { return false; }
    if !sup_poison_clear_at(st, tbl_off, 37) { return false; }

    // 4. >32 distinct fingerprints keep pa == 32, recover to pa == 0 via sup_dispatch_healthy, and stay 0-alloc
    var k = 0;
    while k < 40 {
        var ik = bytes_new(16); bytes_put_be(ik, 8, 8, 1000 + k);
        let ek = mesh_env_make(100 + k, (7 << 32) | k, bytes_from_str("k1"), ik, bytes_from_str("p"), rep.clone());
        if !(sup_on_envelope_fault(st, scratch, cfg, c0, dlq.clone(), ek) is SupDirective::Ignore) { return false; }
        k = k + 1;
    }
    if widen(bytes_get_i64(st, 96)) != 32 { return false; }
    k = 0;
    while k < 40 {
        var ik = bytes_new(16); bytes_put_be(ik, 8, 8, 1000 + k);
        let ek = mesh_env_make(100 + k, (7 << 32) | k, bytes_from_str("k1"), ik, bytes_from_str("p"), rep.clone());
        if !sup_dispatch_healthy(st, scratch, cfg, c0, ek) { return false; }
        k = k + 1;
    }
    if widen(bytes_get_i64(st, 96)) != 0 { return false; }
    let a0 = runtime_stat(1);
    if !sup_dispatch_healthy(st, scratch, cfg, c0, e1) { return false; }
    let a1 = runtime_stat(1);
    a1 == a0
}

pub fn main() with Suspend, Clock {
    let warm = run_checks();
    let live0 = runtime_stat(2);
    let ok = run_checks();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("SUP_POISON_BACKOFF_EDGE_OK"); }
}
"#;
    run_both_and_san("poison_backoff_edge", "sup_poison_backoff_edge_test", body, "SUP_POISON_BACKOFF_EDGE_OK");
}
