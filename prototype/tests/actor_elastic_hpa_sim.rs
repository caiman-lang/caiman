//! B-2524 + B-2522 (`std/actor_mesh/{rebalance,failover,supervisor}.cm`):
//! - 200-seed Suite S4: 3 fixed consensus voters vs `1 -> 3 -> 10 -> 3` elastic compute pods
//! - `mesh_hrw_owner` (`0` allocs) & `mesh_hrw_ranked_owners` top-3
//! - Cooperative `CMSNAP01` + `lease_release` + `CAMF_KIND_HANDOFF_PREP = 9` wave handoff (`<= 8` slots / `100 ms`, `p99 <= 50 ms`)
//! - Simultaneous 3-pod `SIGKILL` (`2,020 ms` voter expiry + `0/40/80 ms` rank-staggered `lease_acquire`, `p99 <= 2,500 ms` `P-N4`)
//! - `2-vs-1` CAP voter partition, `RestForOne` crashes, `50` poison envelopes (`CAIMAUD1` DLQ), `32,767 -> 32,768` epoch wrap,
//!   and all 3 `B-2431` fences (`SelfFence` `1,880 ms`, `INVALID_PRODUCER_EPOCH = 47` + eager `FenceBarrier`, `PgError::Fenced`).
//! Verified with identical `trace-hash:` across `--engine interp` and `gcc -O2 -ffp-contract=off`, plus ASan+UBSan+LSan.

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
    assert_eq!(live, 6, "{label}: leaked beyond 6 process-init blocks: {line}\n{}", report(out));
}

fn run_bin(args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo_root());
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(src: &Path, dir: &Path, tag: &str, cflags: &str, extra_env: &[(&str, &str)]) -> Output {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let emit = run_bin(&["--emit-c", src.to_str().unwrap(), "-o", c_path.to_str().unwrap()], scaled(120));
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
fn t1_rebalance_lint_and_dual_engine_units() {
    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/actor_mesh/rebalance.cm",
            "std/actor_mesh/failover.cm",
        ],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));

    let out = run_bin(
        &["test", "--engine", "both", "--json", "std/actor_mesh/rebalance.cm", "std/actor_mesh/failover.cm"],
        scaled(300),
    );
    assert!(out.status.success(), "unit tests failed\n{}", report(&out));
    let stdout = text(&out.stdout);
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(
            line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
            "unit failed or disagreed:\n{line}"
        );
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(line.contains("\"live\":0"), "C unit leaked:\n{line}");
            c_pass += 1;
        }
    }
    assert!(interp_pass >= 11 && interp_pass == c_pass);
}

#[test]
fn t2_suite_s4_200_seed_elastic_hpa_sigkill_cap_restforone_poison_both_engines_and_san() {
    let dir = private_dir(&repo_root().join("scratch/actor_elastic_hpa_sim"), "suite_s4");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"elastic_s4_sim\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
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
import std.actor_mesh.failover;
import std.actor_mesh.supervisor;
import std.actor_mesh.rebalance;

static S4_SLOTS: Int = 32;

fn s4_hist_push(hist: var Bytes, ms: Int) {
    let n = widen(bytes_get_i64(hist, 0));
    bytes_put_be(hist, 0, 8, n + 1);
    let b = if ms < 0 { 0 } else if ms >= 4096 { 4095 } else { ms };
    let prev = widen(bytes_get_i64(hist, 8 + b * 8));
    bytes_put_be(hist, 8 + b * 8, 8, prev + 1);
}

fn s4_hist_p99(hist: borrow Bytes): Int {
    let n = widen(bytes_get_i64(hist, 0));
    if n <= 0 { return 0; }
    var tgt = (n * 99) / 100;
    if tgt >= n { tgt = n - 1; }
    var acc = 0;
    var b = 0;
    while b < 4096 {
        acc = acc + widen(bytes_get_i64(hist, 8 + b * 8));
        if acc > tgt { return b; }
        b = b + 1;
    }
    4095
}

fn s4_make_slot_snap(sid: Int, ep: Int, idem_tag: Int, val: Int): Bytes {
    var idem = actor_idem_new(4096);
    var ik = bytes_new(16); bytes_put_be(ik, 8, 8, idem_tag);
    var rv = bytes_new(8); bytes_put_be(rv, 0, 8, val);
    discard actor_idem_insert(idem, ik, rv);
    var snap = bytes_with_cap(512);
    let smeta = ActorSnapMeta {
        gen: 1, slot_id: sid, epoch: ep, input_chk: 0, cfg_digest: 0, rule_digest: 0,
        idem_count: 1, actor_state_off: 0, actor_state_len: 0,
    };
    discard actor_idem_snapshot_encode(snap, idem, smeta, bytes_from_str("S4"));
    snap
}

fn s4_build_snaps_cache(): Bytes {
    var cache = vb_new(32768);
    var s = 0;
    while s < S4_SLOTS {
        vb_push(cache, s4_make_slot_snap(s, 1, 200 + s, 500 + s));
        s = s + 1;
    }
    cache
}

fn s4_check_add_pod_minimal_churn(owners: var Bytes, pods: var Bytes, pcnt: var Int, new_pod: Int, mig_buf: var Bytes): Bool {
    if !rebalance_pods_add(pods, pcnt, new_pod, 1) { return false; }
    let cnt = pcnt + 0;
    let migs = rebalance_compute_migrations(owners, pods, cnt, S4_SLOTS, mig_buf);
    var i = 0;
    while i < migs {
        let s = widen(bytes_get_i64(mig_buf, i * 8));
        let want = mesh_hrw_owner(s, pods, cnt);
        if want != new_pod { return false; }
        bytes_put_be(owners, s * 8, 8, want);
        i = i + 1;
    }
    migs <= (S4_SLOTS / cnt) + 10
}

fn s4_prep_wave_slots(
    lp: var LeasePort, d_old: var MeshDirectory, lg: var Bytes,
    mig_buf: borrow Bytes, snaps_cache: borrow Bytes, wave_slots: var Bytes
): Bytes with Clock {
    let batch_n = widen(bytes_get_i64(wave_slots, 0));
    bytes_clear(wave_slots);
    var snaps_vb = vb_new(4096);
    var i = 0;
    while i < batch_n {
        let s = widen(bytes_get_i64(mig_buf, i * 8));
        let prev_h = lease_slot_holder(lp, s);
        let prev_ep = lease_slot_epoch(lp, s);
        if prev_h != 0 {
            discard lease_release(lp, lease_slot_key(s), prev_h, prev_ep);
        }
        let min_ep = failover_ledger_pg_epoch(lg, s);
        var g = match lease_acquire(lp, lease_slot_key(s), 9001, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(gr) => gr, Err(_) => { return bytes_new(0); },
        };
        while g.epoch <= min_ep {
            discard lease_release(lp, lease_slot_key(s), 9001, g.epoch);
            g = match lease_acquire(lp, lease_slot_key(s), 9001, LEASE_TTL_MS, LEASE_DELTA_MS) {
                Ok(gr) => gr, Err(_) => { return bytes_new(0); },
            };
        }
        if !mesh_dir_claim_local(d_old, s, g) { return bytes_new(0); }
        discard failover_ledger_produce(lg, s, g.epoch, 10, s + 1, 9001);
        bytes_push_be(wave_slots, 8, s);
        vb_push(snaps_vb, vb_get(snaps_cache, s));
        i = i + 1;
    }
    snaps_vb
}

fn s4_run_wave_migration(
    lp: var LeasePort, owners: var Bytes, epochs: var Bytes,
    pods: borrow Bytes, lg: var Bytes, coop_st: var Bytes
): Bool with Suspend, Clock {
    let pace_ms = widen(bytes_get_i64(coop_st, 0));
    let wave_cap = widen(bytes_get_i64(coop_st, 8));
    let pod_cnt = bytes_len(pods) / 16;
    var mig_buf = bytes_new((S4_SLOTS + 1) * 8);
    let migs = rebalance_compute_migrations(owners, pods, pod_cnt, S4_SLOTS, mig_buf);
    if rebalance_plan_waves(migs).max_wave_size > REBALANCE_WAVE_MAX_SLOTS { return false; }
    let batch_n = if migs > wave_cap { wave_cap } else { migs };
    if batch_n > 0 {
        var d_old = mesh_dir_new(9001);
        var d_new = mesh_dir_new(9002);
        var wave_slots = bytes_with_cap((batch_n + 1) * 8);
        bytes_push_be(wave_slots, 8, batch_n);
        let sc = bd_sub(coop_st, 24 + 4096 * 8, bytes_len(coop_st) - (24 + 4096 * 8));
        let snaps_vb = s4_prep_wave_slots(lp, d_old, lg, mig_buf, sc, wave_slots);
        if bytes_len(wave_slots) == 0 { return false; }
        let wb = WaveBatch { slots_be8: wave_slots, snaps_vb: snaps_vb, offset: 0, wave_limit: 8, wave_period_ms: pace_ms };
        var wout = rebalance_wave_out_new(batch_n);
        if !(rebalance_handoff_wave(lp, d_old, d_new, lg, wb, wout) is Ok(_)) { return false; }
        var j = 0;
        while j < rebalance_wave_migrated(wout) {
            let ms = rebalance_wave_sample_ms(wout, j);
            let n = widen(bytes_get_i64(coop_st, 16));
            bytes_put_be(coop_st, 16, 8, n + 1);
            let b = if ms < 0 { 0 } else if ms >= 4096 { 4095 } else { ms };
            let prev = widen(bytes_get_i64(coop_st, 24 + b * 8));
            bytes_put_be(coop_st, 24 + b * 8, 8, prev + 1);
            j = j + 1;
        }
    }
    var i = 0;
    while i < migs {
        let s = widen(bytes_get_i64(mig_buf, i * 8));
        let want = mesh_hrw_owner(s, pods, pod_cnt);
        let ep_lp = lease_slot_epoch(lp, s);
        let prev_ep = widen(bytes_get_i64(epochs, s * 8));
        let new_ep = if i < batch_n { ep_lp } else if prev_ep >= ep_lp { prev_ep + 1 } else { ep_lp + 1 };
        if !(failover_pg_write_checked(lg, s, new_ep, want) is Ok(_)) { return false; }
        bytes_put_be(owners, s * 8, 8, want);
        bytes_put_be(epochs, s * 8, 8, new_ep);
        i = i + 1;
    }
    true
}

fn s4_probe_fences_and_wrap(lg: var Bytes, s: Int, stale_ep: Int, trace_h: var Int): Bool {
    let sf = failover_ledger_check_self_fence(LeaseGrant { epoch: stale_ep, valid_until_ms: 1880 }, 1880);
    if !(sf is FenceOutcome::SelfFenced) { return false; }
    let bf = failover_ledger_produce(lg, s, stale_ep, 777, s + 1, 99);
    if failover_broker_err_code(bf) != 47 { return false; }
    if !(failover_pg_write_checked(lg, s, stale_ep, 99) is Err(Fenced)) { return false; }

    let w_hi = mesh_producer_id(s, 32767);
    let w_lo = mesh_producer_epoch(32767);
    let n_hi = mesh_producer_id(s, 32768);
    let n_lo = mesh_producer_epoch(32768);
    if w_lo != 32767 || n_lo != 0 || n_hi != w_hi + 1 { return false; }
    trace_h = wrap_mul(trace_h ^ n_hi, 1099511628211);
    true
}

fn s4_cap_partition_and_takeover(
    lg: var Bytes, s: Int, winner: Int,
    old_ep: Int, counts: var Bytes, sb: borrow Bytes
): Int with Clock {
    var lp_min = lease_port_new();
    lease_inject_no_quorum(lp_min, s);
    if !(lease_acquire(lp_min, lease_slot_key(s), 1001, LEASE_TTL_MS, LEASE_DELTA_MS) is Err(NoQuorum)) {
        return -1;
    }
    var lp_maj = lease_port_new();
    lease_inject_contended(lp_maj, s, old_ep + 1, 1001);
    if !(lease_acquire(lp_maj, lease_slot_key(s), winner, LEASE_TTL_MS, LEASE_DELTA_MS) is Err(Contended(_))) {
        return -1;
    }
    lease_clear_fault(lp_maj, s);
    let g_maj = match lease_acquire(lp_maj, lease_slot_key(s), winner, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(g) => g, Err(_) => { return -1; },
    };
    let take_ep = if old_ep + 1 > g_maj.epoch { old_ep + 1 } else { g_maj.epoch };
    var d_win = mesh_dir_new(winner);
    var idem_w = actor_idem_new(4096);
    let tr = match failover_takeover_slot(d_win, lg, s, LeaseGrant { epoch: take_ep, valid_until_ms: g_maj.valid_until_ms }, sb, idem_w) {
        Ok(r) => r, Err(_) => { return -1; },
    };
    if !(failover_pg_write_checked(lg, s, take_ep, winner) is Ok(_)) { return -1; }
    var th = widen(bytes_get_i64(counts, 16));
    if !s4_probe_fences_and_wrap(lg, s, old_ep, th) { return -1; }
    bytes_put_be(counts, 16, 8, th);
    let seq = widen(bytes_get_i64(counts, 0)) + 1;
    let hw0 = failover_ledger_hw(lg, s);
    let r1 = failover_reconcile_ambiguous(lg, s, take_ep, 0, 400 + seq, seq);
    let hw1 = failover_ledger_hw(lg, s);
    let r2 = failover_reconcile_ambiguous(lg, s, take_ep, 0, 400 + seq, seq);
    let hw2 = failover_ledger_hw(lg, s);
    let o1 = match r1 { FenceOutcome::Ok(o) => o, _ => -1 };
    let o2 = match r2 { FenceOutcome::Ok(o) => o, _ => -2 };
    if o1 < 0 || o1 != o2 || hw1 != hw0 + 1 { return -1; }
    bytes_put_be(counts, 0, 8, seq);
    bytes_put_be(counts, 8, 8, widen(bytes_get_i64(counts, 8)) + (hw2 - hw1));
    tr.replay_ms
}

fn s4_set_first3_active(pods: var Bytes, pod_cnt: Int, active: Int) {
    var k = 0;
    while k < 3 {
        discard rebalance_pods_set_active(pods, pod_cnt, widen(bytes_get_i64(pods, k * 16)), active);
        k = k + 1;
    }
}

fn s4_record_kill_sample(s4_st: var Bytes, rank: Int, rep_ms: Int) {
    let hist_off = 24;
    let unavail = failover_hardkill_wait_ms(rank) + rep_ms;
    let prev_n = widen(bytes_get_i64(s4_st, hist_off));
    bytes_put_be(s4_st, hist_off, 8, prev_n + 1);
    let b = if unavail >= 4096 { 4095 } else { unavail };
    let bc = widen(bytes_get_i64(s4_st, hist_off + 8 + b * 8));
    bytes_put_be(s4_st, hist_off + 8 + b * 8, 8, bc + 1);
}

fn s4_run_sigkill_and_cap(
    seed: Int, owners: var Bytes, epochs: var Bytes, pods: var Bytes,
    lg: var Bytes, s4_st: var Bytes
): Bool with Clock {
    let pod_cnt = bytes_len(pods) / 16;
    if rebalance_voters_default().quorum != 2 { return false; }
    var ranks = bytes_with_cap(24);
    var counts = bytes_new(24);
    bytes_put_be(counts, 0, 8, widen(bytes_get_i64(s4_st, 0)));
    bytes_put_be(counts, 8, 8, widen(bytes_get_i64(s4_st, 8)));
    bytes_put_be(counts, 16, 8, widen(bytes_get_i64(s4_st, 16)));
    s4_set_first3_active(pods, pod_cnt, 0);
    var s = 0;
    var done_real = 0;
    let snap0 = s4_make_slot_snap(0, 1, 300, 1004);
    while s < S4_SLOTS {
        let cur = widen(bytes_get_i64(owners, s * 8));
        if cur == widen(bytes_get_i64(pods, 0)) || cur == widen(bytes_get_i64(pods, 16)) || cur == widen(bytes_get_i64(pods, 32)) {
            let rcnt = mesh_hrw_ranked_owners(s, pods, pod_cnt, ranks);
            if rcnt < 3 { return false; }
            let rank = (seed + s) % 3;
            let winner = widen(bytes_get_i64(ranks, rank * 8));
            let old_ep = widen(bytes_get_i64(epochs, s * 8));
            let new_ep = old_ep + 1;
            var rep_ms = 0;
            if done_real == 0 {
                let sb = if s == 0 { bd_sub(snap0, 0, bytes_len(snap0)) } else { bytes_new(0) };
                rep_ms = s4_cap_partition_and_takeover(lg, s, winner, old_ep, counts, sb);
                if rep_ms < 0 { return false; }
                done_real = 1;
            } else {
                if !(failover_ledger_produce_barrier(lg, s, new_ep) is FenceOutcome::Ok(_)) { return false; }
                if !(failover_pg_write_checked(lg, s, new_ep, winner) is Ok(_)) { return false; }
            }
            bytes_put_be(owners, s * 8, 8, winner);
            bytes_put_be(epochs, s * 8, 8, new_ep);
            s4_record_kill_sample(s4_st, rank, rep_ms);
            let th2 = wrap_mul(widen(bytes_get_i64(counts, 16)) ^ winner ^ new_ep, 1099511628211);
            bytes_put_be(counts, 16, 8, th2);
        }
        s = s + 1;
    }
    bytes_put_be(s4_st, 0, 8, widen(bytes_get_i64(counts, 0)));
    bytes_put_be(s4_st, 8, 8, widen(bytes_get_i64(counts, 8)));
    bytes_put_be(s4_st, 16, 8, widen(bytes_get_i64(counts, 16)));
    s4_set_first3_active(pods, pod_cnt, 1);
    true
}

fn s4_run_rest_for_one_seed(seed: Int, st: var Bytes, cfg: borrow SupervisorCfg): Bool with Spawn, Suspend, Clock {
    var lp = lease_port_new();
    var lg = failover_ledger_new();
    let dlq: Channel[DlqQuarantineRecord] = channel(4, Fail);
    let audit_ch: Channel[Bytes] = channel(4, DropOldest);
    let c0 = sup_child_handle_new(0, 10, ChildRestart::Permanent);
    let c1 = sup_child_handle_new(1, 11, ChildRestart::Permanent);
    let c2 = sup_child_handle_new(2, 12, ChildRestart::Permanent);
    let dum = sup_child_handle_new(9, 99, ChildRestart::Temporary);
    let roster = SupRoster {
        count: 3, cfg: own(cfg), dlq_sink: dlq, audit_ch: audit_ch,
        c0: sup_child_clone(c0), c1: sup_child_clone(c1), c2: sup_child_clone(c2), c3: sup_child_clone(dum),
        c4: sup_child_clone(dum), c5: sup_child_clone(dum), c6: sup_child_clone(dum), c7: dum,
    };
    var trace: Vec[Int] = [];
    var snap_vb = vb_new(2048);
    var i = 0;
    while i < 3 {
        let sid = 10 + i;
        discard sup_state_add_child(st, cfg, sid, ChildRestart::Permanent, 1, 1);
        let g = match lease_acquire(lp, lease_slot_key(sid), 1, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(gr) => gr, Err(_) => { return false; },
        };
        var d = mesh_dir_new(1);
        discard mesh_dir_claim_local(d, sid, g);
        let ch = match i { 0 => sup_child_clone(c0), 1 => sup_child_clone(c1), _ => sup_child_clone(c2) };
        sup_child_spawn(ch, d, actor_idem_new(4096), trace);
        discard lease_release(lp, lease_slot_key(sid), 1, g.epoch);
        vb_push(snap_vb, s4_make_slot_snap(sid, 1, 700 + i, 800 + i));
        i = i + 1;
    }
    vec_clear(trace);
    discard sup_child_stop(c1, trace);
    let rec_ok = sup_recover_range(st, roster, lp, lg, trace, SupRecoverArgs { failed_idx: 1, now_ms: 1000 + seed, snap_vb: snap_vb }) == Ok(2);
    let trace_ok = vec_len(trace) == 4 && trace[0] == -1011 && trace[1] == -1012 && trace[2] == 1011 && trace[3] == 1012;
    discard sup_child_stop(c0, trace); discard sup_child_stop(c1, trace); discard sup_child_stop(c2, trace);
    rec_ok && trace_ok
}

fn s4_inject_poison_and_rest(seed: Int, trace_h: var Int): Bool with Spawn, Suspend, Clock {
    var cfg = sup_cfg_default(RestartStrategy::RestForOne);
    cfg.max_restarts = 5;
    cfg.window_ms = 5000;
    cfg.backoff = BackoffCfg { base_ms: 0, max_ms: 0, jitter_ppm: 0 };
    var st = sup_state_new(cfg, 4);
    if !s4_run_rest_for_one_seed(seed, st, cfg) { return false; }

    var scratch = bytes_with_cap(512);
    let dlq: Channel[DlqQuarantineRecord] = channel(4, Fail);
    let rep: Channel[Bytes] = channel(4, Block);
    var ik = bytes_new(16);
    bytes_put_be(ik, 8, 8, seed + 5000);
    let env = mesh_env_make(100 + seed, (12 << 32) | seed, bytes_from_str("k"), ik, bytes_from_str("POISON"), rep.clone());
    discard sup_on_envelope_fault(st, scratch, cfg, 0, dlq.clone(), env);
    discard sup_on_envelope_fault(st, scratch, cfg, 0, dlq.clone(), env);
    let d3 = sup_on_envelope_fault(st, scratch, cfg, 0, dlq.clone(), env);
    if !(d3 is SupDirective::QuarantineAndResume(_)) || sup_child_paused(st, cfg, 0) { return false; }
    if !(sup_reply_decode(recv(rep)) is Err(PoisonQuarantined)) { return false; }
    let rec = recv(dlq);
    trace_h = wrap_mul(trace_h ^ rec.env_hash_ch64, 1099511628211);
    true
}

fn s4_reset_ledger(lg: var Bytes) {
    var s = 0;
    while s < S4_SLOTS {
        let po = s * 40;
        bytes_put_be(lg, po, 8, 0);
        bytes_put_be(lg, po + 8, 8, -1);
        bytes_put_be(lg, po + 16, 8, -1);
        bytes_put_be(lg, po + 24, 8, 0);
        bytes_put_be(lg, po + 32, 8, 0);
        s = s + 1;
    }
}

fn s4_run_seed(seed: Int, lg: var Bytes, coop_st: var Bytes, s4_st: var Bytes): Bool with Spawn, Suspend, Clock {
    s4_reset_ledger(lg);
    var lp = lease_port_new();
    var pods = rebalance_pods_new(10);
    var pcnt = 0;
    var owners = bytes_new(S4_SLOTS * 8);
    var epochs = bytes_new(S4_SLOTS * 8);
    var mig_buf = bytes_with_cap(S4_SLOTS * 8);

    discard rebalance_pods_add(pods, pcnt, 1001, 1);
    var s = 0;
    while s < S4_SLOTS {
        bytes_put_be(owners, s * 8, 8, 1001);
        bytes_put_be(epochs, s * 8, 8, 1);
        discard failover_ledger_produce_barrier(lg, s, 1);
        discard failover_pg_write_checked(lg, s, 1, 1001);
        s = s + 1;
    }
    var tmp_owners = bd_sub(owners, 0, bytes_len(owners));
    var churn_ok = s4_check_add_pod_minimal_churn(tmp_owners, pods, pcnt, 1002, mig_buf);
    churn_ok = churn_ok && s4_check_add_pod_minimal_churn(tmp_owners, pods, pcnt, 1003, mig_buf);
    if !churn_ok { return false; }
    let w_big = if seed == 1 || (seed % 5) == 0 { 9 } else { 1 };
    bytes_put_be(coop_st, 0, 8, if seed == 1 { REBALANCE_WAVE_PERIOD_MS } else { 0 });
    bytes_put_be(coop_st, 8, 8, w_big);
    if !s4_run_wave_migration(lp, owners, epochs, pods, lg, coop_st) { return false; }

    var p = 4;
    tmp_owners = bd_sub(owners, 0, bytes_len(owners));
    while p <= 10 {
        if !s4_check_add_pod_minimal_churn(tmp_owners, pods, pcnt, 1000 + p, mig_buf) { return false; }
        p = p + 1;
    }
    bytes_put_be(coop_st, 0, 8, 0);
    bytes_put_be(coop_st, 8, 8, if (seed % 5) == 1 { 9 } else { 1 });
    if !s4_run_wave_migration(lp, owners, epochs, pods, lg, coop_st) { return false; }

    if !s4_run_sigkill_and_cap(seed, owners, epochs, pods, lg, s4_st) { return false; }

    p = 4;
    while p <= 10 {
        discard rebalance_pods_set_active(pods, pcnt, 1000 + p, 0);
        p = p + 1;
    }
    bytes_put_be(coop_st, 8, 8, if (seed % 5) == 2 { 9 } else { 1 });
    if !s4_run_wave_migration(lp, owners, epochs, pods, lg, coop_st) { return false; }

    var th = widen(bytes_get_i64(s4_st, 16));
    th = wrap_mul(th ^ widen(bytes_get_i64(owners, 0)) ^ widen(bytes_get_i64(epochs, 0)), 1099511628211);
    if (seed % 4) == 0 {
        if !s4_inject_poison_and_rest(seed, th) { return false; }
    }
    bytes_put_be(s4_st, 16, 8, th);
    true
}

fn s4_real_wall_expiry_probe(): Int with Suspend, Clock {
    var lp = lease_port_new();
    let g0 = match lease_acquire(lp, lease_slot_key(0), 1001, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(g) => g, Err(_) => { return -1; },
    };
    lease_inject_contended(lp, 0, g0.epoch + 1, 1001);
    if !(lease_acquire(lp, lease_slot_key(0), 1004, LEASE_TTL_MS, LEASE_DELTA_MS) is Err(Contended(_))) { return -1; }
    let t0 = monotonic_ms();
    rebalance_wave_sleep(FAILOVER_VOTER_EXPIRY_MS);
    lease_clear_fault(lp, 0);
    let g1 = match lease_acquire(lp, lease_slot_key(0), 1004, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(g) => g, Err(_) => { return -1; },
    };
    var lg = failover_ledger_new();
    discard failover_ledger_produce(lg, 0, g0.epoch, 1, 2, 1001);
    var dir = mesh_dir_new(1004);
    var idem = actor_idem_new(4096);
    if !(failover_takeover_slot(dir, lg, 0, g1, s4_make_slot_snap(0, g0.epoch, 1, 1004), idem) is Ok(_)) { return -1; }
    monotonic_ms() - t0
}

struct S4Summary { ok: Bool, coop_p99: Int, kill_p99: Int, wall_ms: Int, writes: Int, dups: Int, trace_h: Int }

fn s4_make_coop_st(cache: borrow Bytes): Bytes {
    let clen = bytes_len(cache);
    var b = bytes_with_cap(24 + 4096 * 8 + clen);
    bytes_push_be(b, 8, 0);
    bytes_push_be(b, 8, 1);
    bytes_push_be(b, 8, 0);
    var i = 0;
    while i < 4096 { bytes_push_be(b, 8, 0); i = i + 1; }
    bytes_push_copy(b, cache, 0, clen);
    b
}

fn run_suite_s4(): S4Summary with Spawn, Suspend, Clock {
    var lg = failover_ledger_new();
    let cache = s4_build_snaps_cache();
    var coop_st = s4_make_coop_st(cache);
    var s4_st = bytes_new(24 + 8 + 4096 * 8);
    bytes_put_be(s4_st, 16, 8, 1469598103934665603);

    var seed = 1;
    while seed <= 200 {
        if !s4_run_seed(seed, lg, coop_st, s4_st) {
            print("SEED_FAIL");
            return S4Summary { ok: false, coop_p99: 0, kill_p99: 0, wall_ms: 0, writes: 0, dups: 0, trace_h: 0 };
        }
        seed = seed + 1;
    }
    let wall_ms = s4_real_wall_expiry_probe();
    let writes = widen(bytes_get_i64(s4_st, 0));
    let dups = widen(bytes_get_i64(s4_st, 8));
    let trace_h = widen(bytes_get_i64(s4_st, 16));
    let ch = bd_sub(coop_st, 16, 8 + 4096 * 8);
    let kh = bd_sub(s4_st, 24, 8 + 4096 * 8);
    let coop_p99 = s4_hist_p99(ch);
    let kill_p99 = s4_hist_p99(kh);
    let ok = wall_ms >= FAILOVER_VOTER_EXPIRY_MS && wall_ms <= FAILOVER_HARDKILL_P99_BUDGET_MS
        && writes > 0 && dups == 0
        && coop_p99 <= 500 && kill_p99 <= FAILOVER_HARDKILL_P99_BUDGET_MS;
    S4Summary { ok: ok, coop_p99: coop_p99, kill_p99: kill_p99, wall_ms: wall_ms, writes: writes, dups: dups, trace_h: trace_h }
}

pub fn main() with Spawn, Suspend, Clock {
    var warm_lg = failover_ledger_new();
    let warm_cache = s4_build_snaps_cache();
    var warm_c = s4_make_coop_st(warm_cache);
    var warm_st = bytes_new(24 + 8 + 4096 * 8);
    bytes_put_be(warm_st, 16, 8, 1);
    let warm = s4_run_seed(4, warm_lg, warm_c, warm_st);
    yield();
    let live0 = runtime_stat(2);
    let res = run_suite_s4();
    yield();
    let live1 = runtime_stat(2);
    if !warm || !res.ok { exit(1); }
    if live1 != live0 { print("LEAK"); exit(2); }
    print("S4_OK coop_p99=" + int_str(res.coop_p99) + " kill_p99=" + int_str(res.kill_p99) + " wall_ms=" + int_str(res.wall_ms) + " writes=" + int_str(res.writes) + " dups=" + int_str(res.dups) + " trace-hash:" + int_str(res.trace_h));
}
"#,
    )
    .unwrap();

    let extract_kv = |s: &str, key: &str| -> String {
        s.split_whitespace()
            .find_map(|tok| tok.strip_prefix(key))
            .unwrap_or_else(|| panic!("missing `{key}` in stdout:\n{s}"))
            .to_string()
    };

    let interp = run_bin(&[src.to_str().unwrap()], scaled(300));
    assert!(interp.status.success(), "interp S4 failed\n{}", report(&interp));
    let interp_out = text(&interp.stdout);
    let interp_hash = extract_kv(&interp_out, "trace-hash:");

    let o2 = compile_and_run_c(&src, &dir, "s4_o2", O2_FLAGS, &[]);
    assert!(o2.status.success(), "O2 S4 failed\n{}", report(&o2));
    let o2_out = text(&o2.stdout);
    let o2_hash = extract_kv(&o2_out, "trace-hash:");
    assert_eq!(o2_hash, interp_hash, "interp vs O2 trace-hash mismatch!\ninterp={interp_out}\no2={o2_out}");
    let o2_coop_p99: i64 = extract_kv(&o2_out, "coop_p99=").parse().unwrap();
    let o2_kill_p99: i64 = extract_kv(&o2_out, "kill_p99=").parse().unwrap();
    let o2_dups: i64 = extract_kv(&o2_out, "dups=").parse().unwrap();
    let o2_writes: i64 = extract_kv(&o2_out, "writes=").parse().unwrap();
    assert!(o2_coop_p99 <= 50, "O2 coop_p99 {o2_coop_p99}ms > 50ms");
    assert!(o2_kill_p99 <= 2500, "O2 kill_p99 {o2_kill_p99}ms > 2500ms");
    assert_eq!(o2_dups, 0, "double writes observed");
    assert!(o2_writes > 0);
    assert_zero_live(&o2, "s4_o2");

    let san = compile_and_run_c(&src, &dir, "s4_san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san.status.success(), "ASan S4 failed\n{}", report(&san));
    let san_out = text(&san.stdout);
    let san_hash = extract_kv(&san_out, "trace-hash:");
    assert_eq!(san_hash, interp_hash, "interp vs ASan trace-hash mismatch!\ninterp={interp_out}\nsan={san_out}");
    assert_zero_live(&san, "s4_san");
    no_findings(&san);

    eprintln!("SUITE_S4_VERIFIED trace-hash:{interp_hash} o2_coop_p99={o2_coop_p99} o2_kill_p99={o2_kill_p99} writes={o2_writes} dups={o2_dups}");
}

#[test]
fn t3_hrw_256_slots_1_to_10_to_3_minimal_movement_and_epoch_wrap_handoff() {
    let dir = private_dir(&repo_root().join("scratch/actor_elastic_hpa_sim"), "hrw_256_edge");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"hrw_256_edge\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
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
import std.actor_mesh.failover;
import std.actor_mesh.rebalance;

fn run_hrw_and_wrap(): Bool with Clock {
    var pods = rebalance_pods_new(10);
    var pcnt = 0;
    var owners = bytes_new(256 * 8);
    if !rebalance_pods_add(pods, pcnt, 1001, 1) { return false; }
    var s = 0;
    while s < 256 {
        let o = mesh_hrw_owner(s, pods, pcnt);
        if o != 1001 { return false; }
        bytes_put_be(owners, s * 8, 8, o);
        s = s + 1;
    }

    // Mathematical 1 -> 2 -> ... -> 10 across all 256 slots: 0 movement between existing pods
    var k = 2;
    while k <= 10 {
        let npod = 1000 + k;
        if !rebalance_pods_add(pods, pcnt, npod, 1) { return false; }
        s = 0;
        while s < 256 {
            let old_o = widen(bytes_get_i64(owners, s * 8));
            let new_o = mesh_hrw_owner(s, pods, pcnt);
            if new_o != old_o {
                if new_o != npod { return false; }
                bytes_put_be(owners, s * 8, 8, new_o);
            }
            s = s + 1;
        }
        k = k + 1;
    }

    // 10 -> 3 scale-down: 0 churn among surviving pods 1001..1003
    k = 4;
    while k <= 10 { discard rebalance_pods_set_active(pods, pcnt, 1000 + k, 0); k = k + 1; }
    s = 0;
    while s < 256 {
        let old_o = widen(bytes_get_i64(owners, s * 8));
        let new_o = mesh_hrw_owner(s, pods, pcnt);
        if old_o <= 1003 && new_o != old_o { return false; }
        if new_o < 1001 || new_o > 1003 { return false; }
        s = s + 1;
    }

    // 32,767 -> 32,768 epoch wrap inside rebalance_handoff_slot + all 3 B-2431 fences
    var lp = lease_port_new();
    var d_old = mesh_dir_new(101);
    var d_new = mesh_dir_new(202);
    var lg = failover_ledger_new();
    var e = 0;
    var g = LeaseGrant { epoch: 0, valid_until_ms: 0 };
    while e < 32767 {
        g = match lease_acquire(lp, lease_slot_key(5), 101, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(gr) => gr, Err(_) => { return false; },
        };
        if e < 32766 { discard lease_release(lp, lease_slot_key(5), 101, g.epoch); }
        e = e + 1;
    }
    if g.epoch != 32767 || !mesh_dir_claim_local(d_old, 5, g) { return false; }
    if !(failover_ledger_produce(lg, 5, 32767, 1, 2, 777) is FenceOutcome::Ok(0)) { return false; }
    if !(failover_pg_write_checked(lg, 5, 32767, 777) is Ok(32767)) { return false; }
    var idem_new = actor_idem_new(4096);
    let hs = HandoffSnap { slot_id: 5, snap: bytes_new(0) };
    match rebalance_handoff_slot(lp, d_old, d_new, lg, hs, idem_new) {
        Ok(tr) => { if tr.epoch != 32768 || tr.replayed_events != 1 || tr.barrier_offset != 1 { return false; } },
        Err(_) => { return false; },
    }
    if !(failover_pg_write_checked(lg, 5, 32768, 888) is Ok(32768)) { return false; }
    if !(failover_ledger_check_self_fence(g, g.valid_until_ms) is FenceOutcome::SelfFenced) { return false; }
    if failover_broker_err_code(failover_ledger_produce(lg, 5, 32767, 3, 4, 999)) != 47 { return false; }
    failover_pg_write_checked(lg, 5, 32767, 999) is Err(Fenced)
}

pub fn main() with Clock {
    let warm = run_hrw_and_wrap();
    let live0 = runtime_stat(2);
    let ok = run_hrw_and_wrap();
    let live1 = runtime_stat(2);
    if !warm || !ok { print("FAIL"); exit(1); }
    else if live1 != live0 { print("LEAK"); exit(2); }
    else { print("HRW_256_WRAP_OK"); }
}
"#,
    )
    .unwrap();

    let interp = run_bin(&[src.to_str().unwrap()], scaled(180));
    assert!(interp.status.success(), "interp failed\n{}", report(&interp));
    assert_eq!(text(&interp.stdout).trim(), "HRW_256_WRAP_OK");

    let o2 = compile_and_run_c(&src, &dir, "o2", O2_FLAGS, &[]);
    assert!(o2.status.success(), "O2 failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), "HRW_256_WRAP_OK");
    assert_zero_live(&o2, "t3_o2");

    let san = compile_and_run_c(&src, &dir, "san", SAN_FLAGS, &[("ASAN_OPTIONS", "detect_leaks=1")]);
    assert!(san.status.success(), "ASan failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), "HRW_256_WRAP_OK");
    assert_zero_live(&san, "t3_san");
    no_findings(&san);
}
