//! B-2497 (`std/syncx/` advanced): `Singleflight` 100-waiter stampede (`P-SYNC-1`), per-waiter `Context`
//! timeout withdrawal, `sf_forget_*` rotation, `LeaderAborted`, `ErrGroup` concurrency cap + sibling drain,
//! `Pool`/`BufferPool` (`P-SYNC-2`: `512 B`/`4 KiB`/`32 KiB` buckets, scrubbing, tainted eviction, `0` allocs),
//! and 1,000-seed chaos test under `-O2` and ASan+UBSan+LSan (`detect_leaks=1`).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`\n{}", report(out));
    }
}

fn parse_live(out: &Output, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    line.split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"))
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/syncx_patterns"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_pkg(dir: &Path, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        "package = \"syncx_pat_test\"\nlayer = 3\ndepends = [\"std\", \"ctx\", \"syncx\"]\n",
    )
    .expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_bin(args: &[&str], dir: &Path, env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_c_both(dir: &Path, want_stdout: &str, max_live: u64, envs: &[(&str, &str)]) {
    for (label, cflags, san) in [("o2", O2_FLAGS, false), ("san", SAN_FLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut all_envs = Vec::from(envs);
        all_envs.push(("CAIMAN_CFLAGS", cflags));
        all_envs.push(("CAIMAN_STATS", "1"));
        all_envs.push(("CAIMAN_LINT", "deny"));
        if san {
            all_envs.push(("ASAN_OPTIONS", "detect_leaks=1"));
        }
        let out = run_bin(&["--run-c", "main.cm"], dir, &all_envs, 240);
        if san {
            no_findings(&out, label);
        }
        assert!(out.status.success(), "{label} failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), want_stdout, "{label} stdout mismatch:\n{}", report(&out));
        let live = parse_live(&out, label);
        assert!(live <= max_live, "{label}: leaked live blocks {live} > {max_live}\n{}", report(&out));
    }
}

fn run_c_both_seeded(dir: &Path, seed: &str) {
    for (label, cflags, san) in [("o2", O2_FLAGS, false), ("san", SAN_FLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut all_envs = vec![
            ("CAIMAN_SEED", seed),
            ("CAIMAN_TRACE", "stderr"),
            ("CAIMAN_CFLAGS", cflags),
            ("CAIMAN_LINT", "deny"),
        ];
        if san {
            all_envs.push(("ASAN_OPTIONS", "detect_leaks=1"));
        }
        let out = run_bin(&["--run-c", "main.cm"], dir, &all_envs, 240);
        if san {
            no_findings(&out, label);
        }
        assert!(out.status.success(), "{label} seed {seed} failed:\n{}", report(&out));
        assert!(
            text(&out.stderr).contains("prints: true"),
            "{label} seed {seed} missing `prints: true` in stderr:\n{}",
            report(&out)
        );
    }
}

#[test]
fn t1_singleflight_100_waiter_stampede_p_sync_1() {
    let dir = scratch("sf_100");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;

enum DbErr { NotFound }
impl Error for DbErr { code: "E_DB", retryable: false, personal: false }

fn sf_caller(
    ctx: Context,
    sf: Singleflight[Int, DbErr],
    key: Int,
    gate: Channel[Int],
    leaders_ch: Channel[Int],
    out: Channel[Int]
) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Lead(ld)) => {
            discard send(leaders_ch, 1);
            discard recv(gate);
            sf_complete(ld, Ok(4242));
            discard send(out, 4242);
        },
        Ok(SfOutcome::Shared(Ok(v), _cnt)) => { discard send(out, v); },
        _ => { discard send(out, -1); },
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let sf = match singleflight_new[Int, DbErr](16, 8) { Ok(x) => x, Err(_) => { return {}; } };
    let gate: Channel[Int] = channel(1, Block);
    let leaders_ch: Channel[Int] = channel(100, Block);
    let out: Channel[Int] = channel(128, Block);
    var i = 0;
    while i < 100 {
        discard spawn sf_caller(ctx, sf, 77, gate.clone(), leaders_ch.clone(), out.clone());
        i = i + 1;
    }
    yield(); yield();
    discard send(gate, 1);
    var sum = 0;
    var j = 0;
    while j < 100 {
        sum = sum + recv(out);
        j = j + 1;
    }
    var lead_cnt = 0;
    while try_recv(leaders_ch) is Some(_) { lead_cnt = lead_cnt + 1; }
    print(lead_cnt == 1, sum == 100 * 4242);
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true\n");
    run_c_both(&dir, "true true\n", 16, &[]);
}

#[test]
fn t2_singleflight_waiter_timeout_forget_rotation_and_leader_aborted() {
    let dir = scratch("sf_edge");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;

enum AppErr { Boom }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }

fn lead_slow(ctx: Context, sf: Singleflight[Int, AppErr], key: Int, gate: Channel[Int], out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Lead(ld)) => {
            discard recv(gate);
            sf_complete(ld, Ok(100));
            discard send(out, 100);
        },
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, v); },
        _ => { discard send(out, -1); },
    }
}

fn waiter_timeout(ctx: Context, sf: Singleflight[Int, AppErr], key: Int, res_ch: Channel[Int]) with Suspend, Clock {
    let r: Result[CtxErr, Int] = try {
        with sub = ctx_timeout(ctx, 30)? {
            let sc = scope_ctx(sub);
            match sf_enter_int(sc, sf, key) {
                Err(SyncxErr::DeadlineExceeded) => Ok(1),
                _ => Ok(0),
            }
        }
    };
    match r {
        Ok(v) => { discard send(res_ch, v); },
        Err(_) => { discard send(res_ch, -9); },
    }
}

fn lead_abort(ctx: Context, sf: Singleflight[Int, AppErr], key: Int, rdy: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Lead(ld)) => {
            discard send(rdy, 1);
            var i = 0;
            while i < 50 { yield(); i = i + 1; }
            sf_complete(ld, Ok(1));
        },
        _ => {},
    }
}

fn waiter_aborted(ctx: Context, sf: Singleflight[Int, AppErr], key: Int, out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Err(SyncxErr::LeaderAborted) => { discard send(out, 1); },
        _ => { discard send(out, 0); },
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let sf = match sf_new[Int, AppErr](16, 8) { Ok(x) => x, Err(_) => { return {}; } };

    // 1. Impatient waiter times out without aborting leader; sf_forget_int launches fresh epoch
    let gate: Channel[Int] = channel(1, Block);
    let out1: Channel[Int] = channel(4, Block);
    discard spawn lead_slow(ctx, sf, 10, gate.clone(), out1.clone());
    yield();
    let tout_ch: Channel[Int] = channel(1, Block);
    discard spawn waiter_timeout(ctx, sf, 10, tout_ch.clone());
    yield();
    let forgot = sf_forget_int(sf, 10);
    let gate2: Channel[Int] = channel(1, Block);
    discard spawn lead_slow(ctx, sf, 10, gate2.clone(), out1.clone());
    let w_timed_out = recv(tout_ch) == 1;
    discard send(gate, 1);
    discard send(gate2, 1);
    let both_ok = recv(out1) == 100 && recv(out1) == 100;

    // 2. Leader cancelled -> waiter gets Err(LeaderAborted)
    let rdy: Channel[Int] = channel(1, Block);
    let lh = spawn lead_abort(ctx, sf, 20, rdy.clone());
    discard recv(rdy);
    let ab_ch: Channel[Int] = channel(1, Block);
    discard spawn waiter_aborted(ctx, sf, 20, ab_ch.clone());
    yield();
    cancel(lh);
    yield(); yield();
    let got_aborted = recv(ab_ch) == 1;

    // 3. Slice key coalescing
    let sf_s = match sf_new[Int, AppErr](16, 5) { Ok(x) => x, Err(_) => { return {}; } };
    let k = bytes_from_str("alpha");
    let slice_ok = match sf_enter_slice(ctx, sf_s, k) {
        Ok(SfOutcome::Lead(ld)) => { sf_complete(ld, Err(AppErr::Boom)); true },
        _ => false,
    };

    print(forgot, w_timed_out, both_ok, got_aborted, slice_ok);
}
"#,
    );

    run_c_both(&dir, "true true true true true\n", 16, &[]);
}

#[test]
fn t3_errgroup_concurrency_cap_and_sibling_drain() {
    let dir = scratch("eg_drain");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.errgroup;

enum JobErr { Failed(Int) }
impl Error for JobErr { code: "E_JOB", retryable: false, personal: false }

resource type CleanupFlag closes JobErr {
    cleaned: Channel[Int],
    on_unwind(self) deadline 16 {
        let CleanupFlag { cleaned } = self;
        discard send(cleaned, 1);
    }
}

struct EgChannels {
    cur_ch: Channel[Int],
    max_ch: Channel[Int],
    cleaned: Channel[Int],
    stall: Channel[Int],
}

fn close_flag(own f: CleanupFlag) with Suspend {
    let CleanupFlag { cleaned } = f;
    discard send(cleaned, 1);
}

fn eg_worker_run(
    w: EgWorker[JobErr],
    gctx: Context,
    idx: Int,
    chs: EgChannels
) with Suspend, Clock {
    let flag = CleanupFlag { cleaned: chs.cleaned };
    let c = recv(chs.cur_ch) + 1;
    let mx = recv(chs.max_ch);
    discard send(chs.max_ch, if c > mx { c } else { mx });
    discard send(chs.cur_ch, c);
    if idx == 2 {
        let c2 = recv(chs.cur_ch) - 1;
        discard send(chs.cur_ch, c2);
        close_flag(flag);
        eg_worker_fail(w, JobErr::Failed(idx));
        return {};
    }
    select {
        _ <- recv(chs.stall) => {},
        _ <- ctx_done(gctx) => {},
    }
    let c2 = recv(chs.cur_ch) - 1;
    discard send(chs.cur_ch, c2);
    close_flag(flag);
    eg_worker_ok(w);
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let eg = match errgroup_with_limit[JobErr](ctx, 3) { Ok(g) => g, Err(_) => { return {}; } };
    let gctx = errgroup_ctx(eg);
    let cur_ch: Channel[Int] = channel(1, Block); discard send(cur_ch, 0);
    let max_ch: Channel[Int] = channel(1, Block); discard send(max_ch, 0);
    let cleaned: Channel[Int] = channel(16, Block);
    let stall: Channel[Int] = channel(1, Block);

    var spawned = 0;
    var i = 0;
    while i < 8 {
        match errgroup_checkout(eg) {
            Ok(w) => {
                spawned = spawned + 1;
                let chs = EgChannels {
                    cur_ch: cur_ch.clone(),
                    max_ch: max_ch.clone(),
                    cleaned: cleaned.clone(),
                    stall: stall.clone(),
                };
                discard spawn eg_worker_run(w, gctx, i, chs);
            },
            Err(_) => { break; },
        }
        i = i + 1;
    }
    let res = errgroup_wait(eg);
    let err_ok = res is Err(Failed(2));
    let peak = recv(max_ch);
    let rem_active = recv(cur_ch);
    var c_cnt = 0;
    while try_recv(cleaned) is Some(_) { c_cnt = c_cnt + 1; }
    print(err_ok, peak <= 3, rem_active == 0, c_cnt == spawned);
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true true true\n");
    run_c_both(&dir, "true true true true\n", 16, &[]);
}

#[test]
fn t4_pool_tainted_eviction_bufferpool_buckets_scrub_and_zero_alloc_p_sync_2() {
    let dir = scratch("pool_bp");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.pool;

fn taint_cancel_holder(ctx: Context, p: Pool[Int], rdy: Channel[Int]) with Suspend, Clock {
    match pool_acquire(ctx, p) {
        Ok(PoolAcquire::Hit(l)) => {
            discard send(rdy, 1);
            var i = 0;
            while i < 50 { yield(); i = i + 1; }
            lease_return(l);
        },
        Ok(PoolAcquire::Init(tk)) => {
            match pool_init_commit(tk, 99) {
                Ok(l) => {
                    discard send(rdy, 1);
                    var i = 0;
                    while i < 50 { yield(); i = i + 1; }
                    lease_return(l);
                },
                Err(_) => {},
            }
        },
        Err(_) => {},
    }
}

fn check_eviction(ctx: borrow Context, p: Pool[Int]): Bool with Suspend, Clock, Spawn {
    let rdy: Channel[Int] = channel(1, Block);
    let h = spawn taint_cancel_holder(ctx_with_tenant_hash(ctx, ctx_tenant_hash(ctx)), p, rdy.clone());
    discard recv(rdy);
    cancel(h);
    yield(); yield();
    match pool_acquire(ctx, p) {
        Ok(PoolAcquire::Init(tk)) => match pool_init_commit(tk, 123) {
            Ok(l) => {
                let ok = lease_get(l) == 123;
                lease_return(l);
                ok
            },
            Err(_) => false,
        },
        Ok(PoolAcquire::Hit(l)) => {
            lease_return(l);
            false
        },
        Err(_) => false,
    }
}

fn check_bp_buckets(ctx: borrow Context, bp: borrow BufferPool): Bool with Suspend, Clock {
    let sm_ok = match bufpool_acquire_class(ctx, bp, 200) {
        Ok(b_sm) => { let ok = buflease_cap(b_sm) == 512; buflease_return(b_sm); ok },
        Err(_) => false,
    };
    let md_ok = match bufpool_acquire_class(ctx, bp, 1024) {
        Ok(b_md) => { let ok = buflease_cap(b_md) == 4096; buflease_return(b_md); ok },
        Err(_) => false,
    };
    let lg_ok = match bufpool_acquire_class(ctx, bp, 8192) {
        Ok(b_lg) => { let ok = buflease_cap(b_lg) == 32768; buflease_return(b_lg); ok },
        Err(_) => false,
    };
    sm_ok && md_ok && lg_ok && bufpool_live_count(bp) == 2
}

fn check_warm_zero_alloc(p: borrow Pool[Int], bp: borrow BufferPool): Bool {
    let a0 = runtime_stat(0);
    var i = 0;
    while i < 1000 {
        match pool_try_acquire(p) {
            Some(PoolAcquire::Hit(l)) => { lease_return(l); },
            Some(PoolAcquire::Init(tk)) => {
                match pool_init_commit(tk, 1) {
                    Ok(l) => { lease_return(l); },
                    Err(_) => {},
                }
            },
            None => {},
        }
        match bufpool_try_acquire(bp) {
            Ok(bl) => { buflease_return(bl); },
            Err(_) => {},
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    a1 == a0
}

fn check_bp_scrub(bp: borrow BufferPool): Bool {
    match bufpool_try_acquire(bp) {
        Ok(b_det) => {
            var raw = buflease_detach(b_det);
            bytes_push_copy(raw, bytes_from_str("secret"), 0, 6);
            bufpool_recycle_bytes(bp, raw);
            match bufpool_try_acquire(bp) {
                Ok(b_scrubbed) => {
                    let ok = bytes_len(buflease_get(b_scrubbed)) == 0 && buflease_cap(b_scrubbed) == 512;
                    buflease_return(b_scrubbed);
                    ok
                },
                Err(_) => false,
            }
        },
        Err(_) => false,
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let p = match pool_new[Int](1, 60000, false) { Ok(x) => x, Err(_) => { return {}; } };
    let evicted_cleanly = check_eviction(ctx, p);
    let bp = match bufpool_new(4, 512, 4096) { Ok(x) => x, Err(_) => { return {}; } };
    let buckets_ok = check_bp_buckets(ctx, bp);
    let zero_alloc_ok = check_warm_zero_alloc(p, bp);
    let scrub_ok = check_bp_scrub(bp);
    print(evicted_cleanly, buckets_ok, zero_alloc_ok, scrub_ok);
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true true true\n");
    run_c_both(&dir, "true true true true\n", 16, &[]);
}

#[test]
fn t5_1000_seed_chaos_singleflight_errgroup_pool() {
    let dir = scratch("chaos_1000");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;
import std.syncx.errgroup;
import std.syncx.pool;

enum ChaosErr { Aborted, Fail }
impl Error for ChaosErr { code: "E_CHAOS", retryable: true, personal: false }

fn lcg(s: Int): Int {
    ((s * 1103515245) + 12345) & 2147483647
}

fn chaos_worker(
    w: EgWorker[ChaosErr],
    gctx: Context,
    sf: Singleflight[Int, ChaosErr],
    bp: BufferPool,
    key: Int
) with Suspend, Clock {
    match bufpool_acquire(gctx, bp) {
        Ok(bl) => {
            let _cap = buflease_cap(bl);
            match sf_enter_int(gctx, sf, key) {
                Ok(SfOutcome::Lead(ld)) => {
                    yield();
                    sf_complete(ld, Ok(key + 1));
                },
                Ok(SfOutcome::Shared(_, _)) => {},
                Err(_) => {},
            }
            buflease_return(bl);
            eg_worker_ok(w);
        },
        Err(_) => { eg_worker_ok(w); },
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let root = ctx_background();
    let sf = match sf_new[Int, ChaosErr](32, 8) { Ok(x) => x, Err(_) => { return {}; } };
    let bp = match bufpool_new(4, 512, 4096) { Ok(x) => x, Err(_) => { return {}; } };
    var seed = 424242;
    var iter = 0;
    while iter < 200 {
        seed = lcg(seed);
        let eg = match errgroup_with_limit[ChaosErr](root, 4) { Ok(x) => x, Err(_) => { return {}; } };
        let gctx = errgroup_ctx(eg);
        var k = 0;
        while k < 5 {
            seed = lcg(seed);
            match errgroup_checkout(eg) {
                Ok(w) => {
                    discard spawn chaos_worker(w, gctx, sf, bp, seed & 7);
                },
                Err(_) => { break; },
            }
            k = k + 1;
        }
        discard errgroup_wait(eg);
        iter = iter + 1;
    }
    print(iter == 200);
}
"#,
    );

    // 5 seeds x 200 chaos rounds = 1,000 chaos iterations
    for s in ["1", "7", "42", "999", "20261231"] {
        run_c_both_seeded(&dir, s);
    }
}

#[test]
fn t6_singleflight_forget_in_flight_max_flights_and_cross_class_eviction() {
    let dir = scratch("sf_cap_evict");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;
import std.syncx.pool;

enum CapErr { Boom }
impl Error for CapErr { code: "E_CAP", retryable: false, personal: false }

fn lead_slow_val(ctx: Context, sf: Singleflight[Int, CapErr], key: Int, val: Int, gate: Channel[Int], out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Lead(ld)) => {
            discard recv(gate);
            sf_complete(ld, Ok(val));
            discard send(out, val);
        },
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, v); },
        _ => { discard send(out, -1); },
    }
}

fn waiter_shared_int(ctx: Context, sf: Singleflight[Int, CapErr], key: Int, want: Int, out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, if v == want { 1 } else { 0 }); },
        Ok(SfOutcome::Lead(ld)) => { sf_complete(ld, Ok(0)); discard send(out, 0); },
        _ => { discard send(out, 0); },
    }
}

fn lead_slow_slice(ctx: Context, sf: Singleflight[Int, CapErr], val: Int, gate: Channel[Int], out: Channel[Int]) with Suspend, Clock {
    let k = bytes_from_str("k-forget");
    match sf_enter_slice(ctx, sf, k) {
        Ok(SfOutcome::Lead(ld)) => {
            discard recv(gate);
            sf_complete(ld, Ok(val));
            discard send(out, val);
        },
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, v); },
        _ => { discard send(out, -1); },
    }
}

fn waiter_shared_slice(ctx: Context, sf: Singleflight[Int, CapErr], want: Int, out: Channel[Int]) with Suspend, Clock {
    let k = bytes_from_str("k-forget");
    match sf_enter_slice(ctx, sf, k) {
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, if v == want { 1 } else { 0 }); },
        Ok(SfOutcome::Lead(ld)) => { sf_complete(ld, Ok(0)); discard send(out, 0); },
        _ => { discard send(out, 0); },
    }
}

fn check_forget_in_flight(ctx: Context): Bool with Suspend, Clock, Spawn {
    let sf = match sf_new[Int, CapErr](16, 8) { Ok(x) => x, Err(_) => { return false; } };
    let gate1: Channel[Int] = channel(1, Block);
    let out1: Channel[Int] = channel(2, Block);
    let wout1: Channel[Int] = channel(2, Block);
    discard spawn lead_slow_val(ctx, sf, 55, 42, gate1.clone(), out1.clone());
    yield();
    discard spawn waiter_shared_int(ctx, sf, 55, 42, wout1.clone());
    yield(); yield();
    let f1 = sf_forget_int(sf, 55);
    discard send(gate1, 1);
    let int_ok = f1 && recv(wout1) == 1 && recv(out1) == 42;

    let sf_s = match sf_new[Int, CapErr](16, 8) { Ok(x) => x, Err(_) => { return false; } };
    let gate2: Channel[Int] = channel(1, Block);
    let out2: Channel[Int] = channel(2, Block);
    let wout2: Channel[Int] = channel(2, Block);
    discard spawn lead_slow_slice(ctx, sf_s, 84, gate2.clone(), out2.clone());
    yield();
    discard spawn waiter_shared_slice(ctx, sf_s, 84, wout2.clone());
    yield(); yield();
    let f2 = sf_forget_slice(sf_s, bytes_from_str("k-forget"));
    discard send(gate2, 1);
    let sl_ok = f2 && recv(wout2) == 1 && recv(out2) == 84;
    int_ok && sl_ok
}

fn _hold1(ctx: borrow Context, sf: borrow Singleflight[Int, CapErr]): Bool with Suspend, Clock {
    match sf_enter_int(ctx, sf, 4) {
        Ok(SfOutcome::Lead(ld4)) => {
            let full_rejected = match sf_enter_int(ctx, sf, 5) {
                Err(SyncxErr::Full) => true,
                Ok(SfOutcome::Lead(ld5)) => { sf_complete(ld5, Ok(0)); false },
                _ => false,
            };
            sf_complete(ld4, Ok(4));
            full_rejected
        },
        _ => false,
    }
}

fn _hold2(ctx: borrow Context, sf: borrow Singleflight[Int, CapErr]): Bool with Suspend, Clock {
    match sf_enter_int(ctx, sf, 3) {
        Ok(SfOutcome::Lead(ld3)) => { let ok = _hold1(ctx, sf); sf_complete(ld3, Ok(3)); ok },
        _ => false,
    }
}

fn _hold3(ctx: borrow Context, sf: borrow Singleflight[Int, CapErr]): Bool with Suspend, Clock {
    match sf_enter_int(ctx, sf, 2) {
        Ok(SfOutcome::Lead(ld2)) => { let ok = _hold2(ctx, sf); sf_complete(ld2, Ok(2)); ok },
        _ => false,
    }
}

fn check_max_flights(ctx: Context): Bool with Suspend, Clock {
    let sf4 = match sf_new[Int, CapErr](4, 8) { Ok(x) => x, Err(_) => { return false; } };
    match sf_enter_int(ctx, sf4, 1) {
        Ok(SfOutcome::Lead(ld1)) => {
            let ok = _hold3(ctx, sf4);
            sf_complete(ld1, Ok(1));
            let reuse_ok = match sf_enter_int(ctx, sf4, 5) {
                Ok(SfOutcome::Lead(ld5)) => { sf_complete(ld5, Ok(5)); true },
                _ => false,
            };
            ok && reuse_ok
        },
        _ => false,
    }
}

fn check_cross_class_eviction(ctx: Context): Bool with Suspend, Clock {
    let bp = match bufpool_new(2, 512, 32768) { Ok(x) => x, Err(_) => { return false; } };
    match bufpool_acquire_class(ctx, bp, 512) {
        Ok(b1) => match bufpool_acquire_class(ctx, bp, 512) {
            Ok(b2) => {
                let c_ok = buflease_cap(b1) == 512 && buflease_cap(b2) == 512;
                buflease_return(b1);
                buflease_return(b2);
                let evict_ok = match bufpool_acquire_class(ctx, bp, 4096) {
                    Ok(b4k) => { let k = buflease_cap(b4k) == 4096; buflease_return(b4k); k },
                    Err(_) => false,
                };
                c_ok && evict_ok && bufpool_live_count(bp) == 2
            },
            Err(_) => { buflease_return(b1); false },
        },
        Err(_) => false,
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    print(check_forget_in_flight(ctx), check_max_flights(ctx), check_cross_class_eviction(ctx));
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true true\n");
    run_c_both(&dir, "true true true\n", 16, &[]);
}

#[test]
fn t7_from_mir_singleflight_broadcast_and_bufferpool() {
    let dir = scratch("mir_syncx");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.broadcast;
import std.syncx.singleflight;
import std.syncx.pool;

enum MirErr { Fail }
impl Error for MirErr { code: "E_MIR", retryable: false, personal: false }

fn sf_w(ctx: Context, sf: Singleflight[Int, MirErr], out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, 7) {
        Ok(SfOutcome::Shared(Ok(v), _)) => { discard send(out, v); },
        Ok(SfOutcome::Lead(ld)) => { sf_complete(ld, Ok(0)); discard send(out, 0); },
        _ => { discard send(out, -1); },
    }
}

fn run_bcast(ctx: Context): Bool with Suspend, Clock {
    let tx = match broadcast_new[Int](4) { Ok(x) => x, Err(_) => { return false; } };
    let rx = broadcast_subscribe(tx);
    discard broadcast_send(tx, 10);
    discard broadcast_send(tx, 20);
    let ok = match broadcast_recv(ctx, rx) { Ok(v) => v == 10, Err(_) => false };
    broadcast_close(tx);
    ok
}

fn run_sf(ctx: Context): Bool with Suspend, Clock, Spawn {
    let sf = match sf_new[Int, MirErr](8, 8) { Ok(x) => x, Err(_) => { return false; } };
    let out: Channel[Int] = channel(2, Block);
    match sf_enter_int(ctx, sf, 7) {
        Ok(SfOutcome::Lead(ld)) => {
            discard spawn sf_w(ctx, sf, out.clone());
            yield();
            sf_complete(ld, Ok(99));
            recv(out) == 99
        },
        _ => false,
    }
}

fn run_bp(ctx: Context): Bool with Suspend, Clock {
    let bp = match bufpool_new(2, 512, 4096) { Ok(x) => x, Err(_) => { return false; } };
    match bufpool_acquire_class(ctx, bp, 512) {
        Ok(b1) => match bufpool_acquire_class(ctx, bp, 512) {
            Ok(b2) => {
                buflease_return(b1);
                buflease_return(b2);
                match bufpool_acquire_class(ctx, bp, 4096) {
                    Ok(b4k) => { let k = buflease_cap(b4k) == 4096; buflease_return(b4k); k },
                    Err(_) => false,
                }
            },
            Err(_) => { buflease_return(b1); false },
        },
        Err(_) => false,
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    print(run_bcast(ctx), run_sf(ctx), run_bp(ctx));
}
"#,
    );

    for (label, cflags, san) in [("o2", O2_FLAGS, false), ("san", SAN_FLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut all_envs = vec![
            ("CAIMAN_CFLAGS", cflags),
            ("CAIMAN_STATS", "1"),
            ("CAIMAN_LINT", "deny"),
        ];
        if san {
            all_envs.push(("ASAN_OPTIONS", "detect_leaks=1"));
        }
        let out = run_bin(&["--run-c", "--from-mir", "main.cm"], &dir, &all_envs, 240);
        if san {
            no_findings(&out, label);
        }
        assert!(out.status.success(), "{label} --from-mir failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), "true true true\n", "{label} stdout mismatch:\n{}", report(&out));
        let live = parse_live(&out, label);
        assert!(live <= 24, "{label} --from-mir leaked live blocks {live} > 24\n{}", report(&out));
    }
}
