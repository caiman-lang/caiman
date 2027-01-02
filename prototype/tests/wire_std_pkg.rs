//! Lifetime helpers exercised from a consuming package in each engine.
mod common;

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

fn package(name: &str, source: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned();
    let dir = common::private_dir(&root.join("scratch/wire_std_pkg"), name);
    fs::write(
        dir.join("caiman.toml"),
        "package = \"wire_client\"\nlayer = 3\ndepends = [\"std\", \"wire\"]\n",
    )
    .unwrap();
    fs::write(dir.join("main.cm"), source).unwrap();
    dir
}

fn run(dir: &std::path::Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_caiman-proto"));
    cmd.current_dir(dir)
        .args(args)
        .arg("main.cm")
        .env(
            "CAIMAN_STD_ROOT",
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("std"),
        )
        .env(
            "CAIMAN_CFLAGS",
            "-O2 -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer",
        )
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("UBSAN_OPTIONS", "halt_on_error=1")
        .env("CAIMAN_STATS", "1");
    common::output_within(&mut cmd, common::scaled(180), "wire").unwrap()
}

fn parity(name: &str, source: &str, want: &str) {
    let dir = package(name, source);
    for args in [&[][..], &["--run-mir"], &["--run-c"]] {
        let out = run(&dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            want,
            "{args:?}: {err}"
        );
        if args == ["--run-c"] {
            assert!(err.contains("stats: allocs="), "{err}");
            assert!(common::sanitizer_setup_error(&err).is_none(), "{err}");
            eprintln!("{name} {err}");
        }
    }
    // The process counters above include scheduler tables that are freed after
    // reporting. Test units measure the actual live-block delta around the call.
    let unit = source.replace("pub fn main()", "fn wire_run()")
        + "\ntest \"wire releases every block\" { wire_run(); }\n";
    fs::write(dir.join("main.cm"), unit).unwrap();
    let out = run(
        &dir,
        &[
            "test",
            "--engine",
            "c",
            "--sanitize",
            "--leaks",
            "--json",
            "--timeout-ms",
            "60000",
        ],
    );
    let records = String::from_utf8_lossy(&out.stdout);
    eprintln!("{records}");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        records.lines().any(
            |line| line.contains("\"name\":\"wire releases every block\"")
                && line.contains("\"verdict\":\"pass\"")
                && line.contains("\"live\":0,")
        ),
        "{records}"
    );
}

#[test]
fn stack_preserves_actual_order_and_mask_pops_highest_rank() {
    parity(
        "scope",
        r#"
import std.wire.scope;
pub fn main() {
    var mask = scope_mask_new();
    var stack = app_stack_new();
    print(scope_pop(mask));
    print(app_pop(stack));
    print(scope_mark(mask, -1) || scope_mark(mask, 64) || app_push(stack, -1) || app_push(stack, 64));
    var i = 0;
    while i < 64 {
        let slot = (i * 29) & 63;
        if !scope_mark(mask, slot) || !app_push(stack, slot) { print(-2); }
        i = i + 1;
    }
    print(scope_mark(mask, 63) || app_push(stack, 53));
    while i > 0 {
        i = i - 1;
        if scope_pop(mask) != i || app_pop(stack) != ((i * 29) & 63) { print(-3); }
    }
    print(scope_pop(mask));
    print(app_pop(stack));
    print(app_push(stack, 63) && app_pop(stack) == 63);
}
"#,
        "-1\n-1\nfalse\nfalse\n-1\n-1\ntrue\n",
    );
}

#[test]
fn pool_scrubs_before_return_and_times_out_when_exhausted() {
    parity(
        "pool",
        r#"
import std.wire.pool;
fn init(i: Int): Int { i + 100 }
fn scrub(x: Int): Int { x - 100 }
fn exercise(p: borrow Pool[Int]) with Clock, Suspend {
    match pool_acquire[Int](p, 0) {
        Err(_) => { print(-1); },
        Ok(l) => {
            print(own(lease_borrow[Int](l)));
            match pool_acquire[Int](p, 1) {
                Err(PoolErr::AcquireTimeout) => { print(1); },
                Err(_) => { print(-2); },
                Ok(extra) => { discard lease_close[Int](extra); print(-3); },
            }
            discard l.close();
        },
    }
    match pool_acquire[Int](p, 0) {
        Err(_) => { print(-4); },
        Ok(l) => {
            print(own(lease_borrow[Int](l)));
            discard lease_close[Int](l);
        },
    }
}
pub fn main() with Clock, Suspend {
    match pool_new[Int](1, init, scrub) {
        Ok(pool) => { exercise(pool); discard pool_close[Int](pool); },
        Err(_) => { print(-5); },
    }
}
"#,
        "100\n1\n0\n",
    );
}

#[test]
fn unclosed_lease_is_a_compile_error() {
    let dir = package(
        "unclosed",
        r#"
import std.wire.pool;
fn leak(own lease: Lease[Int]) {}
pub fn main() {}
"#,
    );
    let out = run(&dir, &["--emit-c"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("E0107"), "{err}");
}

#[test]
fn specialized_lease_is_still_opaque() {
    let dir = package(
        "opaque",
        r#"
import std.wire.pool;
fn bypass(lease: borrow Lease[Int]): Int { lease.item }
fn id(n: Int): Int { n }
pub fn main() with Clock, Suspend {
    match pool_new[Int](1, id, id) {
        Err(_) => {},
        Ok(p) => {
            match pool_acquire[Int](p, 0) {
                Err(_) => {},
                Ok(l) => { print(bypass(l)); discard lease_close[Int](l); },
            }
            discard pool_close[Int](p);
        },
    }
}
"#,
    );
    let out = run(&dir, &["--emit-c"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && err.contains("E0706")
            && err.contains("opaque outside package `wire`"),
        "{err}"
    );
}

#[test]
fn one_failure_shared_then_success_cached() {
    parity(
        "once",
        r#"
import std.wire.once_cell;
enum OnceErr { Transient }
impl Error for OnceErr { code: "E_ONCE", retryable: true, personal: false }
fn fail(): Result[OnceErr, Int] with Suspend { yield(); Err(OnceErr::Transient) }
fn succeed(): Result[OnceErr, Int] with Suspend { yield(); Ok(42) }
fn call(ref: OnceRef[OnceErr, Int], done: Channel[Int]) with Suspend {
    let n = match once_get[OnceErr, Int](ref, succeed) { Ok(x) => x, Err(_) => -1 };
    discard send(done, n);
}
fn first(ref: OnceRef[OnceErr, Int], done: Channel[Int]) with Suspend {
    let n = match once_get[OnceErr, Int](ref, fail) { Ok(x) => x, Err(_) => -1 };
    discard send(done, n);
}
pub fn main() with Suspend, Spawn {
    let cell = once_new[OnceErr, Int]();
    let reader = once_share[OnceErr, Int](cell);
    let done: Channel[Int] = channel(2, Block);
    discard spawn first(reader, done.clone());
    discard spawn call(reader, done.clone());
    print(recv(done));
    print(recv(done));
    print(match once_get[OnceErr, Int](reader, succeed) { Ok(x) => x, Err(_) => -2 });
    print(match once_get[OnceErr, Int](reader, fail) { Ok(x) => x, Err(_) => -3 });
}
"#,
        "-1\n-1\n42\n42\n",
    );
}

#[test]
fn one_thousand_schedules_cancel_leader_and_join_sixteen_waiters() {
    parity(
        "handoff",
        r#"
import std.wire.once_cell;
enum OnceErr { Transient }
impl Error for OnceErr { code: "E_ONCE", retryable: true, personal: false }
fn blocked(started: Channel[Int]): Result[OnceErr, Int] with Suspend {
    let gate: Channel[Int] = channel(1, Block);
    discard send(started, 1);
    Ok(recv(gate))
}
fn fail(): Result[OnceErr, Int] with Suspend { yield(); Err(OnceErr::Transient) }
fn succeed(attempts: Channel[Int]): Result[OnceErr, Int] with Suspend { discard send(attempts, 1); yield(); Ok(42) }
fn lead(reader: OnceRef[OnceErr, Int], started: Channel[Int]) with Suspend {
    discard once_get[OnceErr, Int](reader, () => blocked(started.clone()));
}
fn call(reader: OnceRef[OnceErr, Int], done: Channel[Int], attempts: Channel[Int], delay: Int) with Suspend {
    var i = 0;
    while i < delay { yield(); i = i + 1; }
    let n = match once_get[OnceErr, Int](reader, () => succeed(attempts.clone())) { Ok(v) => v, Err(_) => -1 };
    discard send(done, n);
}
fn check_one(seed: Int): Bool with Suspend, Spawn {
    let cell = once_new[OnceErr, Int]();
    let reader = once_share[OnceErr, Int](cell);
    if once_get[OnceErr, Int](reader, fail) != Err(OnceErr::Transient) { return false; }
    let attempts: Channel[Int] = channel(16, Block);
    let started: Channel[Int] = channel(1, Block);
    let done: Channel[Int] = channel(16, Block);
    let h = spawn lead(reader, started.clone());
    discard recv(started);
    var i = 0;
    var n = seed;
    while i < 16 {
        n = ((n * 1664525) + 1013904223) & 2147483647;
        discard spawn call(reader, done.clone(), attempts.clone(), n >> 29);
        i = i + 1;
    }
    var d = 1 + (seed & 3);
    while d > 0 { yield(); d = d - 1; }
    cancel(h);
    var sum = 0;
    while i > 0 {
        sum = sum + recv(done);
        i = i - 1;
    }
    try_recv(attempts) == Some(1) && try_recv(attempts) == None && sum == 42 * 16 && once_get[OnceErr, Int](reader, fail) == Ok(42)
}
pub fn main() with Suspend, Spawn {
    var seed = 1;
    while seed <= 1000 {
        if !check_one(seed) { print(-seed); return {}; }
        seed = seed + 1;
    }
    print(seed - 1);
}
"#,
        "1000\n",
    );
}

#[test]
fn cancellation_scrubs_and_returns_the_lease_once() {
    parity(
        "lease_cancel",
        r#"
import std.wire.pool;
fn make_slot(i: Int): Int { 11 + i }
fn reset_slot(x: Int): Int { x + 1 }
fn hold(own l: Lease[Int], ready: Channel[Int]) with Suspend {
    let gate: Channel[Int] = channel(1, Block);
    discard send(ready, 1);
    discard recv(gate);
    discard lease_close[Int](l);
}
fn cancel_lease(p: borrow Pool[Int]) with Spawn, Suspend, Clock {
    let ready: Channel[Int] = channel(1, Block);
    match pool_acquire[Int](p, 0) {
        Err(_) => { print(-1); },
        Ok(l) => {
            let h = spawn hold(l, ready.clone());
            discard recv(ready);
            cancel(h);
            match pool_acquire[Int](p, 1000) {
                Err(_) => { print(-2); },
                Ok(next) => {
                    print(own(lease_borrow[Int](next)));
                    discard lease_close[Int](next);
                },
            }
        },
    }
}
pub fn main() with Spawn, Suspend, Clock {
    match pool_new[Int](1, make_slot, reset_slot) {
        Ok(p) => { cancel_lease(p); discard pool_close[Int](p); },
        Err(_) => { print(-3); },
    }
}
"#,
        "12\n",
    );
}
