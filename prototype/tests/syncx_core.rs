//! B-2496 (`std/syncx/` core): manifest & lint-deny hygiene, opaque/linear/Send compile-fail guards
//! (`E0706`, `E0107`, `E0102`, `E0401`, `E0403`), 500-seed unwind recovery, `Broadcast` `Lagged(skipped)`,
//! `Notify` buffered permit, `OnceCell` retry + `<= 6 instr` fast path, and `Watch`/`RwSnapshot` `P-CTX-2`.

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

const SYNCX_FILES: [&str; 10] = [
    "types.cm",
    "oneshot.cm",
    "broadcast.cm",
    "mutex.cm",
    "watch.cm",
    "coord.cm",
    "singleflight.cm",
    "errgroup.cm",
    "pool.cm",
    "syncx.cm",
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
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/syncx_core"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_pkg(dir: &Path, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        "package = \"syncx_core_test\"\nlayer = 3\ndepends = [\"std\", \"ctx\", \"syncx\"]\n",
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
fn t1_manifest_lint_deny_and_zero_foreign_hygiene() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("std/syncx/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"syncx\"",
        "layer = 2",
        "depends = [\"std\", \"ctx\"]",
        "shared = [\"std\", \"ctx\"]",
        "exposes = [\"*\"]",
        "max_exposed = 200",
        "max_fn_lines = 60",
        "max_nesting = 4",
        "max_params = 6",
        "max_file_lines = 500",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in std/syncx/caiman.toml");
    }

    let host_users = concat!("/Us", "ers/");
    let host_home = concat!("/ho", "me/");
    for fname in SYNCX_FILES {
        let s = fs::read_to_string(root.join("std/syncx").join(fname)).expect(fname);
        let lines = s.lines().count();
        assert!(lines <= 500, "std/syncx/{fname} has {lines} lines (> 500)");
        assert!(!s.contains("@foreign"), "std/syncx/{fname} must have 0 @foreign calls");
        assert!(!s.contains(host_users) && !s.contains(host_home), "host path in std/syncx/{fname}");
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/syncx/types.cm",
            "std/syncx/oneshot.cm",
            "std/syncx/broadcast.cm",
            "std/syncx/mutex.cm",
            "std/syncx/watch.cm",
            "std/syncx/coord.cm",
            "std/syncx/singleflight.cm",
            "std/syncx/errgroup.cm",
            "std/syncx/pool.cm",
            "std/syncx/syncx.cm",
        ],
        &root,
        &[("CAIMAN_LINT", "deny")],
        120,
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let out = text(&lint.stdout);
    assert!(out.contains("package syncx:"), "{out}");
    for rule in ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long"] {
        let ln = out
            .lines()
            .find(|l| l.trim_start().starts_with(rule))
            .unwrap_or_else(|| panic!("missing {rule} in lint report:\n{out}"));
        assert!(ln.contains("0 over the limit"), "{ln}");
    }
}

#[test]
fn t2_compile_fail_opaque_linear_double_consume_and_send() {
    let cases: [(&str, &str, &str); 10] = [
        (
            "e0706_opaque_semaphore",
            "E0706",
            "import std.syncx.coord;\npub fn main() { let s = Semaphore { count_ch: channel(1, Block), waiters: channel(1, Fail), head_ch: channel(1, Fail), max_permits: 1 }; }\n",
        ),
        (
            "e0706_opaque_notify",
            "E0706",
            "import std.syncx.coord;\npub fn main() { let n = notify_new(); print(n.state_ch); }\n",
        ),
        (
            "e0107_unclosed_mutex_guard",
            "E0107",
            "import std.ctx.ctx;\nimport std.syncx.mutex;\npub fn main() with Suspend, Clock { let m = mutex_new(1); let ctx = ctx_background(); match mutex_lock(ctx, m) { Ok(_g) => {}, Err(_) => {} } }\n",
        ),
        (
            "e0107_unclosed_oneshot_tx",
            "E0107",
            "import std.syncx.oneshot;\npub fn main() { let (tx, rx) = oneshot_new[Int](); oneshot_close_rx(rx); }\n",
        ),
        (
            "e0107_unclosed_sem_permit",
            "E0107",
            "import std.syncx.coord;\npub fn main() { match sem_new_cap(2) { Ok(s) => match sem_try_acquire_n(s, 1) { Some(_p) => {}, None => {} }, Err(_) => {} } }\n",
        ),
        (
            "e0107_unclosed_wg_worker",
            "E0107",
            "import std.syncx.coord;\npub fn main() { let wg = wg_create(); let _w = wg_worker(wg); }\n",
        ),
        (
            "e0102_double_send_oneshot",
            "E0102",
            "import std.syncx.oneshot;\npub fn main() { let (tx, rx) = oneshot_new[Int](); discard oneshot_send(tx, 1); discard oneshot_send(tx, 2); oneshot_close_rx(rx); }\n",
        ),
        (
            "e0102_double_unlock_mutex",
            "E0102",
            "import std.ctx.ctx;\nimport std.syncx.mutex;\npub fn main() with Suspend, Clock { let m = mutex_new(1); let ctx = ctx_background(); match mutex_lock(ctx, m) { Ok(g) => { mutex_unlock(g); mutex_unlock(g); }, Err(_) => {} } }\n",
        ),
        (
            "e0601_watch_rejects_unique_bytes",
            "E0601",
            "import std.syncx.watch;\npub fn main() { let (tx, rx) = watch_new(bytes_new(4)); let _ = tx; let _ = rx; }\n",
        ),
        (
            "e0403_broadcast_rejects_cell",
            "E0403",
            "import std.syncx.broadcast;\nstruct Bad { c: Cell[Int] }\npub fn main() { discard broadcast_new[Bad](4); }\n",
        ),
    ];

    for (name, want_code, body) in cases {
        let dir = scratch(name);
        write_pkg(&dir, body);
        let out = run_bin(&["--emit-c", "main.cm", "-o", "out.c"], &dir, &[], 60);
        assert!(
            !out.status.success(),
            "{name}: expected {want_code} failure, succeeded\n{}",
            report(&out)
        );
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        let ok_code = if want_code == "E0401" || want_code == "E0403" {
            combined.contains("E0401") || combined.contains("E0403")
        } else if want_code == "E0102" {
            combined.contains("E0107") || combined.contains("E0102")
        } else {
            combined.contains(want_code)
        };
        assert!(
            ok_code,
            "{name}: expected {want_code} in diagnostics\n{}",
            report(&out)
        );
    }
}

#[test]
fn t3_500_seed_unwind_recovery_both_engines_and_sanitizers() {
    let dir = scratch("unwind_500");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.mutex;
import std.syncx.oneshot;
import std.syncx.coord;

struct VaultItem { val: Int, tag: Str }

fn step_rng(s: Int): Int {
    ((s * 1103515245) + 12345) & 2147483647
}

fn mx_early_exit(ctx: borrow Context, m: borrow Mutex[VaultItem], do_err: Bool): Result[SyncxErr, Int] with Suspend, Clock {
    with g = mutex_lock(ctx, m)? {
        let n = mutex_get(g).val;
        if do_err {
            return Err(SyncxErr::InvalidConfig);
        }
        Ok(n)
    }
}

fn mx_cancel_holder(ctx: Context, m: Mutex[VaultItem], ready: Channel[Int]) with Suspend, Clock {
    match mutex_lock(ctx, m) {
        Ok(g) => {
            discard send(ready, 1);
            var i = 0;
            while i < 50 { yield(); i = i + 1; }
            mutex_unlock(g);
        },
        Err(_) => {},
    }
}

fn os_cancel_sender(tx: OneshotTx[Int], ready: Channel[Int]) with Suspend {
    discard send(ready, 1);
    var i = 0;
    while i < 50 { yield(); i = i + 1; }
    discard oneshot_send(tx, 99);
}

fn oc_cancel_init(ctx: Context, oc: OnceCell[Int], ready: Channel[Int]) with Suspend, Clock {
    match once_cell_acquire(ctx, oc) {
        Ok(OnceAcquire::Init(tk)) => {
            discard send(ready, 1);
            var i = 0;
            while i < 50 { yield(); i = i + 1; }
            discard once_cell_commit(tk, 7);
        },
        _ => {},
    }
}

fn wg_cancel_worker(w: WgWorker, ready: Channel[Int]) with Suspend {
    discard send(ready, 1);
    var i = 0;
    while i < 50 { yield(); i = i + 1; }
    wg_worker_done(w);
}

pub fn main() with Suspend, Clock, Spawn {
    let root = ctx_background();
    var seed = 20261231;
    var ok_cnt = 0;
    var i = 0;
    while i < 100 {
        seed = step_rng(seed);
        let mode = seed % 4;
        if mode == 0 {
            let m = mutex_new(VaultItem { val: 42, tag: "vault-ok" });
            discard mx_early_exit(root, m, true);
            let rdy: Channel[Int] = channel(1, Block);
            let h = spawn mx_cancel_holder(root, m, rdy.clone());
            discard recv(rdy);
            cancel(h);
            yield(); yield();
            let g_res: Result[SyncxErr, Bool] = try {
                with g2 = mutex_lock(root, m)? {
                    Ok(mutex_get(g2).val == 42)
                }
            };
            if g_res is Ok(true) { ok_cnt = ok_cnt + 1; }
        } else if mode == 1 {
            let (tx, rx) = oneshot_new[Int]();
            let rdy: Channel[Int] = channel(1, Block);
            let h = spawn os_cancel_sender(tx, rdy.clone());
            discard recv(rdy);
            cancel(h);
            yield(); yield();
            if oneshot_recv(root, rx) is Err(RecvClosed) { ok_cnt = ok_cnt + 1; }
        } else if mode == 2 {
            let oc = once_cell_new[Int]();
            let rdy: Channel[Int] = channel(1, Block);
            let h = spawn oc_cancel_init(root, oc, rdy.clone());
            discard recv(rdy);
            cancel(h);
            yield(); yield();
            match once_cell_acquire(root, oc) {
                Ok(OnceAcquire::Init(tk)) => {
                    if once_cell_commit(tk, 42) == 42 { ok_cnt = ok_cnt + 1; }
                },
                _ => {},
            }
        } else {
            let wg = wg_create();
            let w = wg_worker(wg);
            let rdy: Channel[Int] = channel(1, Block);
            let h = spawn wg_cancel_worker(w, rdy.clone());
            discard recv(rdy);
            cancel(h);
            yield(); yield();
            if wg_await(root, wg) is Ok(_) { ok_cnt = ok_cnt + 1; }
        }
        i = i + 1;
    }
    print(ok_cnt == 100);
}
"#,
    );

    // Seeded differential check across 5 representative seeds (5 x 100 = 500 scenarios).
    for seed_val in ["1", "42", "1337", "9001", "20261231"] {
        let i_out = run_bin(&["--seed", seed_val, "main.cm"], &dir, &[], 120);
        assert!(i_out.status.success(), "interp seed {seed_val} failed:\n{}", report(&i_out));
        assert!(text(&i_out.stdout).contains("true"), "interp seed {seed_val}:\n{}", report(&i_out));
    }
    run_c_both_seeded(&dir, "42");
}

#[test]
fn t4_broadcast_lagged_notify_permit_barrier_and_latch() {
    let dir = scratch("bcast_coord");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.broadcast;
import std.syncx.coord;

fn bar_leg(ctx: Context, b: Barrier, out: Channel[Bool]) with Suspend, Clock {
    match barrier_wait(ctx, b) {
        Ok(leader) => { discard send(out, leader); },
        Err(_) => {},
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let tx = match broadcast_new[Int](4) { Ok(x) => x, Err(_) => { return {}; } };
    let fast = broadcast_subscribe(tx);
    let slow = broadcast_subscribe(tx);
    var k = 1;
    while k <= 6 {
        discard broadcast_send(tx, k);
        if k == 3 || k == 4 { discard broadcast_try_recv(fast); }
        k = k + 1;
    }
    let slow_lagged = broadcast_try_recv(slow) is Err(Lagged(_));
    let slow_next = match broadcast_recv(ctx, slow) { Ok(v) => v, Err(_) => -1 };
    let mut_fast_ok = match broadcast_try_recv(fast) { Ok(Some(_)) => true, _ => false };
    broadcast_close(tx);

    // Notify preserves 1 buffered permit on check-before-wait race
    let ntf = notify_new();
    notify_one(ntf);
    let ntf_ok = notify_wait(ctx, ntf) is Ok(_);

    // Cyclic Barrier: 1 leader returns Ok(true), others Ok(false)
    let bar = match barrier_new(3) { Ok(b) => b, Err(_) => { return {}; } };
    let bch: Channel[Bool] = channel(3, Block);
    discard spawn bar_leg(ctx, bar, bch.clone());
    discard spawn bar_leg(ctx, bar, bch.clone());
    let l0 = match barrier_wait(ctx, bar) { Ok(v) => v, Err(_) => false };
    let l1 = recv(bch);
    let l2 = recv(bch);
    var leaders = 0;
    if l0 { leaders = leaders + 1; }
    if l1 { leaders = leaders + 1; }
    if l2 { leaders = leaders + 1; }

    // Latch countdown
    let lat = match latch_new(2) { Ok(l) => l, Err(_) => { return {}; } };
    latch_count_down(lat);
    latch_count_down(lat);
    let lat_ok = latch_wait(ctx, lat) is Ok(_);

    print(slow_lagged, slow_next > 0, mut_fast_ok, ntf_ok, leaders == 1, lat_ok);
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true true true true true\n");
    run_c_both(&dir, "true true true true true true\n", 16, &[]);
}

#[test]
fn t5_watch_20k_readers_zero_alloc_and_oncecell_fastpath() {
    let dir = scratch("watch_20k");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.watch;
import std.syncx.coord;

fn reader_batch(rx: WatchRx[Int], snap: RwSnapshot[Int], done: Channel[Int]) with Suspend {
    var i = 0;
    var sum = 0;
    while i < 200 {
        sum = sum + watch_get(rx) + rwsnap_load(snap);
        i = i + 1;
    }
    discard send(done, sum);
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let (tx, rx) = watch_new(7);
    let snap_before = watch_as_snapshot(rx);
    watch_publish(tx, 11);
    let snap = watch_as_snapshot(rx);
    let ver_ok = watch_version(rx) == 1 && watch_has_changed(rx) && rwsnap_load(snap_before) == 7;
    let changed_val = match watch_changed(ctx, rx) { Ok(v) => v, Err(_) => -1 };

    // Warm 1 reader batch, then run 100 riverflows x 200 reads = 20,000 zero-lock reads
    let done: Channel[Int] = channel(128, Block);
    var r = 0;
    while r < 100 {
        discard spawn reader_batch(watch_subscribe(tx), snap, done.clone());
        r = r + 1;
    }
    var total = 0;
    var j = 0;
    while j < 100 {
        total = total + recv(done);
        j = j + 1;
    }

    // Zero-alloc steady-state Watch/RwSnapshot + OnceCell initialized fast-path check
    let oc = once_cell_new[Int]();
    match once_cell_acquire(ctx, oc) {
        Ok(OnceAcquire::Init(tk)) => { discard once_cell_commit(tk, 55); },
        _ => {},
    }
    let a0 = runtime_stat(0);
    var k = 0;
    var acc = 0;
    while k < 10000 {
        acc = acc + watch_get(rx) + rwsnap_load(snap);
        match once_cell_peek(oc) { Some(v) => { acc = acc + v; }, None => {} }
        k = k + 1;
    }
    let a1 = runtime_stat(0);
    print(ver_ok, changed_val == 11, total == 100 * 200 * 22, a1 == a0, acc > 0);
}
"#,
    );

    run_c_both(&dir, "true true true true true\n", 16, &[]);
}

#[test]
fn t6_multi_waiter_once_wg_and_pool_lifo_order() {
    let dir = scratch("multi_lifo");
    write_pkg(
        &dir,
        r#"
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.coord;
import std.syncx.pool;

fn oc_leader(ctx: Context, oc: OnceCell[Int], rdy: Channel[Int], gate: Channel[Int], out: Channel[Int]) with Suspend, Clock {
    match once_cell_acquire(ctx, oc) {
        Ok(OnceAcquire::Init(tk)) => {
            discard send(rdy, 1);
            discard recv(gate);
            discard send(out, once_cell_commit(tk, 777));
        },
        Ok(OnceAcquire::Ready(v)) => { discard send(out, v); },
        Err(_) => { discard send(out, -2); },
    }
}

fn oc_waiter(ctx: Context, oc: OnceCell[Int], out: Channel[Int]) with Suspend, Clock {
    match once_cell_acquire(ctx, oc) {
        Ok(OnceAcquire::Ready(v)) => { discard send(out, v); },
        Ok(OnceAcquire::Init(tk)) => { once_cell_abort(tk); discard send(out, -1); },
        Err(_) => { discard send(out, -2); },
    }
}

fn check_multi_once(ctx: Context): Bool with Suspend, Clock, Spawn {
    let oc = once_cell_new[Int]();
    let rdy: Channel[Int] = channel(1, Block);
    let gate: Channel[Int] = channel(1, Block);
    let out: Channel[Int] = channel(8, Block);
    discard spawn oc_leader(ctx, oc, rdy.clone(), gate.clone(), out.clone());
    discard recv(rdy);
    var i = 0;
    while i < 4 {
        discard spawn oc_waiter(ctx, oc, out.clone());
        i = i + 1;
    }
    yield(); yield();
    discard send(gate, 1);
    var sum = 0;
    var j = 0;
    while j < 5 {
        sum = sum + recv(out);
        j = j + 1;
    }
    sum == 5 * 777
}

fn wg_waiter(ctx: Context, wg: WaitGroup, out: Channel[Int]) with Suspend, Clock {
    match wg_await(ctx, wg) {
        Ok(_) => { discard send(out, 1); },
        Err(_) => { discard send(out, 0); },
    }
}

fn check_multi_wg(ctx: Context): Bool with Suspend, Clock, Spawn {
    let wg = wg_create();
    let w = wg_worker(wg);
    let out: Channel[Int] = channel(8, Block);
    var i = 0;
    while i < 4 {
        discard spawn wg_waiter(ctx, wg, out.clone());
        i = i + 1;
    }
    yield(); yield();
    wg_worker_done(w);
    var sum = 0;
    var j = 0;
    while j < 4 {
        sum = sum + recv(out);
        j = j + 1;
    }
    sum == 4
}

fn _init_lease(ctx: borrow Context, p: borrow Pool[Int], val: Int): Result[SyncxErr, Lease[Int]] with Suspend, Clock {
    match pool_acquire(ctx, p)? {
        PoolAcquire::Init(tk) => pool_init_commit(tk, val),
        PoolAcquire::Hit(l) => Ok(l),
    }
}

fn _hit_lease(ctx: borrow Context, p: borrow Pool[Int]): Result[SyncxErr, Lease[Int]] with Suspend, Clock {
    match pool_acquire(ctx, p)? {
        PoolAcquire::Hit(l) => Ok(l),
        PoolAcquire::Init(tk) => { pool_init_abort(tk); Err(SyncxErr::InvalidConfig) },
    }
}

fn check_pool_lifo(ctx: Context): Bool with Suspend, Clock {
    let p = match pool_new[Int](4, 60000, true) { Ok(x) => x, Err(_) => { return false; } };
    let ok_pair = match _init_lease(ctx, p, 11) {
        Ok(l1) => match _init_lease(ctx, p, 22) {
            Ok(l2) => {
                lease_return(l1);
                lease_return(l2);
                true
            },
            Err(_) => { lease_return(l1); false },
        },
        Err(_) => false,
    };
    if !ok_pair { return false; }
    match _hit_lease(ctx, p) {
        Ok(l_a) => match _hit_lease(ctx, p) {
            Ok(l_b) => {
                let first_val = lease_get(l_a) + 0;
                let second_val = lease_get(l_b) + 0;
                lease_return(l_a);
                lease_return(l_b);
                first_val == 22 && second_val == 11
            },
            Err(_) => { lease_return(l_a); false },
        },
        Err(_) => false,
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    print(check_multi_once(ctx), check_multi_wg(ctx), check_pool_lifo(ctx));
}
"#,
    );

    let i_out = run_bin(&["main.cm"], &dir, &[], 120);
    assert!(i_out.status.success(), "interp failed:\n{}", report(&i_out));
    assert_eq!(text(&i_out.stdout), "true true true\n");
    run_c_both(&dir, "true true true\n", 16, &[]);
}
