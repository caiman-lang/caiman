# Coalesce duplicate work with singleflight and bound fan-out with an errgroup

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: syncx, singleflight, errgroup, concurrency, resource
Goal: let callers share one in-flight computation and cap how many workers run at once
Guide: 6, 7, 10, 11
Wrong: examples/recipes/028-singleflight-and-bounded-errgroup.wrong.cm

## Program

`sf_enter_int` either leads a flight (`SfOutcome::Lead(leader)`) or joins one (`SfOutcome::Shared(...)`), and the leader ends it with `sf_complete`, which wakes every waiter. `errgroup_with_limit` caps the workers, `errgroup_checkout` takes a slot, and `errgroup_wait` returns the first failure.

`bounded_demo` runs three workers under a limit of two. The first two hold both slots, so the third `errgroup_checkout` is granted only after one of them completes; every worker counts itself in on `cur` and keeps the highest count on `peak`, and `freed` reports which worker gave its slot back. The printed peak is the number of workers that ran at once.

Source: `examples/recipes/028-singleflight-and-bounded-errgroup.cm`
```
// Recipe 028: coalesce duplicate work with `Singleflight` and bound fan-out with an `ErrGroup`.
// `sf_complete` and `eg_worker_ok`/`eg_worker_fail` each consume a linear handle exactly once.
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;
import std.syncx.errgroup;

enum JobErr { Failed(Int) }
impl Error for JobErr { code: "E_JOB", retryable: false, personal: false }

fn fetch(ctx: borrow Context, sf: borrow Singleflight[Int, JobErr], key: Int): Result[SyncxErr, Int] with Suspend, Clock {
    match sf_enter_int(ctx, sf, key)? {
        SfOutcome::Lead(leader) => {
            sf_complete(leader, Ok(key * 10));
            Ok(key * 10)
        },
        SfOutcome::Shared(Ok(v), _waiters) => Ok(v),
        SfOutcome::Shared(Err(_e), _waiters) => Ok(-1),
    }
}

fn run_group(ctx: borrow Context, fail_at: Int): Result[SyncxErr, Bool] with Suspend, Clock {
    let eg = errgroup_with_limit[JobErr](ctx, 2)?;
    var i = 1;
    while i <= 2 {
        let w = errgroup_checkout(eg)?;
        if i == fail_at { eg_worker_fail(w, JobErr::Failed(i)); } else { eg_worker_ok(w); }
        i = i + 1;
    }
    match errgroup_wait(eg) {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

// One worker of the bounded group: it counts itself in, holds its slot until `go` arrives, then frees the slot with
// `eg_worker_ok`, which is what lets a waiting checkout through.
fn slot_worker(w: EgWorker[JobErr], cur: Channel[Int], peak: Channel[Int], live: Channel[Int], go: Channel[Int], freed: Channel[Int], id: Int) with Suspend, Clock {
    let c = recv(cur) + 1;
    let p = recv(peak);
    discard send(peak, if c > p { c } else { p });
    discard send(cur, c);
    discard send(live, id);
    discard recv(go);
    let c2 = recv(cur) - 1;
    discard send(cur, c2);
    eg_worker_ok(w);
    discard send(freed, id);
}

// Two workers hold both slots of a limit of two, so the third checkout is granted only after one of them completes.
fn bounded_demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock, Spawn {
    let eg = errgroup_with_limit[JobErr](ctx, 2)?;
    let cur: Channel[Int] = channel(1, Block);
    discard send(cur, 0);
    let peak: Channel[Int] = channel(1, Block);
    discard send(peak, 0);
    let live: Channel[Int] = channel(4, Block);
    let go: Channel[Int] = channel(4, Block);
    let freed: Channel[Int] = channel(4, Block);
    let w1 = errgroup_checkout(eg)?;
    discard spawn slot_worker(w1, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 1);
    let w2 = errgroup_checkout(eg)?;
    discard spawn slot_worker(w2, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 2);
    var holding = 0;
    discard recv(live);
    holding = holding + 1;
    discard recv(live);
    holding = holding + 1;
    print("limit 2 holding", holding);
    discard send(go, 1);
    let w3 = errgroup_checkout(eg)?;
    var finished = 1;
    let done1 = recv(freed);
    print("third slot after worker", done1, "finished");
    discard spawn slot_worker(w3, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 3);
    discard recv(live);
    discard send(go, 2);
    discard send(go, 3);
    discard recv(freed);
    finished = finished + 1;
    discard recv(freed);
    finished = finished + 1;
    match errgroup_wait(eg) {
        Ok(_) => { print("peak", recv(peak), "workers", finished); Ok({}) },
        Err(_) => { print("group failed"); Ok({}) },
    }
}

fn demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock, Spawn {
    let sf = sf_new[Int, JobErr](4, 8)?;
    let a = fetch(ctx, sf, 7)?;
    let b = fetch(ctx, sf, 7)?;
    let g1 = run_group(ctx, 0)?;
    let g2 = run_group(ctx, 2)?;
    print("first", a, "second", b, "group ok", g1, "group failed", g2);
    bounded_demo(ctx)?;
    Ok({})
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    match demo(ctx) {
        Ok(_) => print("done"),
        Err(e) => print("err", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/028-singleflight-and-bounded-errgroup.expected`
```
first 70 second 70 group ok true group failed false
limit 2 holding 2
third slot after worker 1 finished
peak 2 workers 3
done
```

## Why it is safe

- `sf` and `eg` are passed as `borrow`, so `fetch` and `run_group` share them without moving them.
- `SfLeader` and `EgWorker` are linear: `sf_complete`, `eg_worker_ok` and `eg_worker_fail` each consume the handle exactly once.
- The two `fetch` calls run one after the other, so the second one leads a new flight and prints `70` again; `errgroup_wait` reports the first failure of the group.
- Three workers finish under a limit of two while `peak` stays at 2, so the third slot was granted only after a worker completed.

## Wrong attempt

Completing the same leader twice uses a linear handle after it was moved:

Wrong source: `examples/recipes/028-singleflight-and-bounded-errgroup.wrong.cm`
```
// Recipe 028: coalesce duplicate work with `Singleflight` and bound fan-out with an `ErrGroup`.
// `sf_complete` and `eg_worker_ok`/`eg_worker_fail` each consume a linear handle exactly once.
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;
import std.syncx.errgroup;

enum JobErr { Failed(Int) }
impl Error for JobErr { code: "E_JOB", retryable: false, personal: false }

fn fetch(ctx: borrow Context, sf: borrow Singleflight[Int, JobErr], key: Int): Result[SyncxErr, Int] with Suspend, Clock {
    match sf_enter_int(ctx, sf, key)? {
        SfOutcome::Lead(leader) => {
            sf_complete(leader, Ok(key * 10));
            sf_complete(leader, Ok(key * 20));
            Ok(key * 10)
        },
        SfOutcome::Shared(Ok(v), _waiters) => Ok(v),
        SfOutcome::Shared(Err(_e), _waiters) => Ok(-1),
    }
}

fn run_group(ctx: borrow Context, fail_at: Int): Result[SyncxErr, Bool] with Suspend, Clock {
    let eg = errgroup_with_limit[JobErr](ctx, 2)?;
    var i = 1;
    while i <= 2 {
        let w = errgroup_checkout(eg)?;
        if i == fail_at { eg_worker_fail(w, JobErr::Failed(i)); } else { eg_worker_ok(w); }
        i = i + 1;
    }
    match errgroup_wait(eg) {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

// One worker of the bounded group: it counts itself in, holds its slot until `go` arrives, then frees the slot with
// `eg_worker_ok`, which is what lets a waiting checkout through.
fn slot_worker(w: EgWorker[JobErr], cur: Channel[Int], peak: Channel[Int], live: Channel[Int], go: Channel[Int], freed: Channel[Int], id: Int) with Suspend, Clock {
    let c = recv(cur) + 1;
    let p = recv(peak);
    discard send(peak, if c > p { c } else { p });
    discard send(cur, c);
    discard send(live, id);
    discard recv(go);
    let c2 = recv(cur) - 1;
    discard send(cur, c2);
    eg_worker_ok(w);
    discard send(freed, id);
}

// Two workers hold both slots of a limit of two, so the third checkout is granted only after one of them completes.
fn bounded_demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock, Spawn {
    let eg = errgroup_with_limit[JobErr](ctx, 2)?;
    let cur: Channel[Int] = channel(1, Block);
    discard send(cur, 0);
    let peak: Channel[Int] = channel(1, Block);
    discard send(peak, 0);
    let live: Channel[Int] = channel(4, Block);
    let go: Channel[Int] = channel(4, Block);
    let freed: Channel[Int] = channel(4, Block);
    let w1 = errgroup_checkout(eg)?;
    discard spawn slot_worker(w1, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 1);
    let w2 = errgroup_checkout(eg)?;
    discard spawn slot_worker(w2, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 2);
    var holding = 0;
    discard recv(live);
    holding = holding + 1;
    discard recv(live);
    holding = holding + 1;
    print("limit 2 holding", holding);
    discard send(go, 1);
    let w3 = errgroup_checkout(eg)?;
    var finished = 1;
    let done1 = recv(freed);
    print("third slot after worker", done1, "finished");
    discard spawn slot_worker(w3, cur.clone(), peak.clone(), live.clone(), go.clone(), freed.clone(), 3);
    discard recv(live);
    discard send(go, 2);
    discard send(go, 3);
    discard recv(freed);
    finished = finished + 1;
    discard recv(freed);
    finished = finished + 1;
    match errgroup_wait(eg) {
        Ok(_) => { print("peak", recv(peak), "workers", finished); Ok({}) },
        Err(_) => { print("group failed"); Ok({}) },
    }
}

fn demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock, Spawn {
    let sf = sf_new[Int, JobErr](4, 8)?;
    let a = fetch(ctx, sf, 7)?;
    let b = fetch(ctx, sf, 7)?;
    let g1 = run_group(ctx, 0)?;
    let g2 = run_group(ctx, 2)?;
    print("first", a, "second", b, "group ok", g1, "group failed", g2);
    bounded_demo(ctx)?;
    Ok({})
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    match demo(ctx) {
        Ok(_) => print("done"),
        Err(e) => print("err", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/028-singleflight-and-bounded-errgroup.wrong.expected_err`
```
error[E0107]: resource `leader` is used after it was closed or moved (moved at line 14) at line 15
help: or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Complete the leader once; a flight has exactly one completion:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -12,7 +12,6 @@
     match sf_enter_int(ctx, sf, key)? {
         SfOutcome::Lead(leader) => {
             sf_complete(leader, Ok(key * 10));
-            sf_complete(leader, Ok(key * 20));
             Ok(key * 10)
         },
         SfOutcome::Shared(Ok(v), _waiters) => Ok(v),
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
