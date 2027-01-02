# Trip a circuit breaker, cap concurrency with a bulkhead and race a hedged read

Status: current
Area: recipes
Covers: examples/recipes, std/resilience/breaker.cm, std/resilience/bulkhead.cm, std/resilience/hedge.cm, tools/check_recipes.py
Tags: resilience, breaker, bulkhead, hedge, race
Goal: open a circuit breaker on failures, refuse a second caller at a full bulkhead, and answer a read from whichever hedged leg finishes first
Guide: 6, 7, 9, 10, 11, 17
Wrong: examples/recipes/033-circuit-breaker-bulkhead-and-hedged-retry.wrong.cm

## Program

Drive `breaker_allow_at` and `breaker_finish_*_at` on fixed instants: 5 successes and 5 failures trip the breaker open for 5 s, a call before the deadline is refused with `BreakerOpen`, two probes half-open it and close it again. Then take the only bulkhead permit and show the second acquire refused.

`hedge_demo` races twice. `hedged_read_call` is the library race, and its primary leg answers first. The second race is written here: `slow_primary` yields 200 times before it answers and `fast_backup` answers after one yield, so the backup leg wins and the slow primary unwinds at its next checkpoint. The second race counts yields, not time, so its winner does not depend on a clock.

Source: `examples/recipes/033-circuit-breaker-bulkhead-and-hedged-retry.cm`
```
// Recipe 033: trip a three-state circuit breaker on a fixed instant, cap concurrency with a bulkhead whose permits
// are linear, and race a hedged read so a slow primary does not hold the caller. The breaker runs on a
// deterministic clock (`breaker_allow_at`), so the same sequence gives the same states on both engines.
import std.resilience.types;
import std.resilience.breaker;
import std.resilience.bulkhead;
import std.resilience.hedge;

fn state_name(s: BreakerState): Str {
    match s {
        BreakerState::Closed => "closed",
        BreakerState::Open(_) => "open",
        BreakerState::HalfOpen(_, _, _) => "half-open",
    }
}

// 5 successes and 5 failures at one instant reach min_samples at 50% failures, so the breaker trips open for 5 s.
fn breaker_demo(): Str {
    var cb = match breaker_new(breaker_config_default()) { Ok(x) => x, Err(_) => { return "bad config"; } };
    var n = 0;
    while n < 10 {
        match breaker_allow_at(cb, 1000000000) {
            Ok(p) => {
                if n < 5 { discard breaker_finish_ok_at(cb, p, 1000000000); }
                else { discard breaker_finish_err_at(cb, p, 1000000000); }
            },
            Err(_) => {},
        }
        n = n + 1;
    }
    var open = "";
    match breaker_allow_at(cb, 5999999999) {
        Ok(p) => { discard p.close(); open = "not open"; },
        Err(e) => { open = "open http " + int_str(resilience_http_status(e)) + " retry " + int_str(resilience_retry_after_sec(e)); },
    }
    let p1 = match breaker_allow_at(cb, 6000000000) { Ok(p) => p, Err(_) => { return "no probe"; } };
    let p2 = match breaker_allow_at(cb, 6000000000) { Ok(p) => p, Err(_) => { discard p1.close(); return "no probe"; } };
    var third = "";
    match breaker_allow_at(cb, 6000000000) {
        Ok(p) => { discard p.close(); third = "third probe"; },
        Err(e) => { third = "third http " + int_str(resilience_http_status(e)); },
    }
    discard breaker_finish_ok_at(cb, p1, 6000000000);
    discard breaker_finish_ok_at(cb, p2, 6000000000);
    open + " " + third + " " + state_name(breaker_state(cb)) + " epoch " + int_str(breaker_epoch(cb))
}

// One slot, fail immediately: the second caller is refused with a retry hint instead of queueing.
fn bulkhead_demo(): Str with Suspend {
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 25 };
    let bh = match bulkhead_new(cfg) { Ok(x) => x, Err(_) => { return "bad config"; } };
    let first = match bulkhead_acquire(bh) { Ok(p) => p, Err(_) => { return "no permit"; } };
    var second = "";
    match bulkhead_acquire(bh) {
        Ok(p) => { discard bulkhead_release(bh, p); second = "second permit"; },
        Err(e) => { second = "full http " + int_str(resilience_http_status(e)) + " retry " + int_str(resilience_retry_after_sec(e)); },
    }
    discard bulkhead_release(bh, first);
    second + " free " + int_str(bulkhead_available(bh))
}

// The primary leg of the second race: it yields 200 times before it answers, so the backup leg gets there first.
fn slow_primary(): Result[ResilienceErr, Bytes] with Suspend {
    var i = 0;
    while i < 200 {
        yield();
        i = i + 1;
    }
    Ok(bytes_from_str("hedge:primary"))
}

// The backup leg of the second race: it answers after one yield, and the slow primary unwinds at its next checkpoint.
fn fast_backup(): Result[ResilienceErr, Bytes] with Suspend {
    yield();
    Ok(bytes_from_str("hedge:backup"))
}

// Two structured races: `hedged_read_call` answers from its primary, and a slow primary against a fast backup answers
// from the backup, so the hedge wins the second one.
fn hedge_demo(): Str with Clock, Suspend, Spawn {
    var out = "";
    match hedged_read_call() {
        Ok(b) => { match str_from_bytes(b) { Ok(s) => { out = "primary " + s; }, Err(_) => { out = "bad bytes"; } } },
        Err(e) => { out = "hedge http " + int_str(resilience_http_status(e)); },
    }
    match race(slow_primary, fast_backup) {
        Ok(b) => { match str_from_bytes(b) { Ok(s) => { out = out + " backup " + s; }, Err(_) => { out = out + " bad bytes"; } } },
        Err(e) => { out = out + " race http " + int_str(resilience_http_status(e)); },
    }
    out
}

pub fn main() with Clock, Suspend, Spawn {
    print("breaker", breaker_demo());
    print("bulkhead", bulkhead_demo());
    print("hedge", hedge_demo());
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/033-circuit-breaker-bulkhead-and-hedged-retry.expected`
```
breaker open http 503 retry 1 third http 503 closed epoch 4
bulkhead full http 503 retry 1 free 1
hedge primary hedge:primary backup hedge:backup
```

## Why it is safe

- `ProbePermit` and `BulkheadPermit` are linear: each permit is consumed by exactly one `breaker_finish_*` or `bulkhead_release`, so a probe or a slot cannot leak.
- The breaker runs on the instants the program passes to `breaker_allow_at`, not on a clock, so both engines print the same states.
- `hedged_read_call` and `race(slow_primary, fast_backup)` are structured races of zero-argument legs; `main` declares `with Clock, Suspend, Spawn` for them, and the losing leg unwinds at its next checkpoint.
- The two races print `hedge:primary` and then `hedge:backup`, so the hedge wins one race and the primary the other.

## Wrong attempt

Finishing one probe permit and forgetting the other leaves a linear `ProbePermit` open when the function ends, which is rejected.

Wrong source: `examples/recipes/033-circuit-breaker-bulkhead-and-hedged-retry.wrong.cm`
```
// Recipe 033: trip a three-state circuit breaker on a fixed instant, cap concurrency with a bulkhead whose permits
// are linear, and race a hedged read so a slow primary does not hold the caller. The breaker runs on a
// deterministic clock (`breaker_allow_at`), so the same sequence gives the same states on both engines.
import std.resilience.types;
import std.resilience.breaker;
import std.resilience.bulkhead;
import std.resilience.hedge;

fn state_name(s: BreakerState): Str {
    match s {
        BreakerState::Closed => "closed",
        BreakerState::Open(_) => "open",
        BreakerState::HalfOpen(_, _, _) => "half-open",
    }
}

// 5 successes and 5 failures at one instant reach min_samples at 50% failures, so the breaker trips open for 5 s.
fn breaker_demo(): Str {
    var cb = match breaker_new(breaker_config_default()) { Ok(x) => x, Err(_) => { return "bad config"; } };
    var n = 0;
    while n < 10 {
        match breaker_allow_at(cb, 1000000000) {
            Ok(p) => {
                if n < 5 { discard breaker_finish_ok_at(cb, p, 1000000000); }
                else { discard breaker_finish_err_at(cb, p, 1000000000); }
            },
            Err(_) => {},
        }
        n = n + 1;
    }
    var open = "";
    match breaker_allow_at(cb, 5999999999) {
        Ok(p) => { discard p.close(); open = "not open"; },
        Err(e) => { open = "open http " + int_str(resilience_http_status(e)) + " retry " + int_str(resilience_retry_after_sec(e)); },
    }
    let p1 = match breaker_allow_at(cb, 6000000000) { Ok(p) => p, Err(_) => { return "no probe"; } };
    let p2 = match breaker_allow_at(cb, 6000000000) { Ok(p) => p, Err(_) => { discard p1.close(); return "no probe"; } };
    var third = "";
    match breaker_allow_at(cb, 6000000000) {
        Ok(p) => { discard p.close(); third = "third probe"; },
        Err(e) => { third = "third http " + int_str(resilience_http_status(e)); },
    }
    discard breaker_finish_ok_at(cb, p1, 6000000000);
    open + " " + third + " " + state_name(breaker_state(cb)) + " epoch " + int_str(breaker_epoch(cb))
}

// One slot, fail immediately: the second caller is refused with a retry hint instead of queueing.
fn bulkhead_demo(): Str with Suspend {
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 25 };
    let bh = match bulkhead_new(cfg) { Ok(x) => x, Err(_) => { return "bad config"; } };
    let first = match bulkhead_acquire(bh) { Ok(p) => p, Err(_) => { return "no permit"; } };
    var second = "";
    match bulkhead_acquire(bh) {
        Ok(p) => { discard bulkhead_release(bh, p); second = "second permit"; },
        Err(e) => { second = "full http " + int_str(resilience_http_status(e)) + " retry " + int_str(resilience_retry_after_sec(e)); },
    }
    discard bulkhead_release(bh, first);
    second + " free " + int_str(bulkhead_available(bh))
}

// The primary leg of the second race: it yields 200 times before it answers, so the backup leg gets there first.
fn slow_primary(): Result[ResilienceErr, Bytes] with Suspend {
    var i = 0;
    while i < 200 {
        yield();
        i = i + 1;
    }
    Ok(bytes_from_str("hedge:primary"))
}

// The backup leg of the second race: it answers after one yield, and the slow primary unwinds at its next checkpoint.
fn fast_backup(): Result[ResilienceErr, Bytes] with Suspend {
    yield();
    Ok(bytes_from_str("hedge:backup"))
}

// Two structured races: `hedged_read_call` answers from its primary, and a slow primary against a fast backup answers
// from the backup, so the hedge wins the second one.
fn hedge_demo(): Str with Clock, Suspend, Spawn {
    var out = "";
    match hedged_read_call() {
        Ok(b) => { match str_from_bytes(b) { Ok(s) => { out = "primary " + s; }, Err(_) => { out = "bad bytes"; } } },
        Err(e) => { out = "hedge http " + int_str(resilience_http_status(e)); },
    }
    match race(slow_primary, fast_backup) {
        Ok(b) => { match str_from_bytes(b) { Ok(s) => { out = out + " backup " + s; }, Err(_) => { out = out + " bad bytes"; } } },
        Err(e) => { out = out + " race http " + int_str(resilience_http_status(e)); },
    }
    out
}

pub fn main() with Clock, Suspend, Spawn {
    print("breaker", breaker_demo());
    print("bulkhead", bulkhead_demo());
    print("hedge", hedge_demo());
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/033-circuit-breaker-bulkhead-and-hedged-retry.wrong.expected_err`
```
error[E0107]: resource `p2` goes out of scope without being closed at line 37
help: call `p2.close()` before the block ends, or move it; or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Finish every permit: `breaker_finish_ok_at` (or `breaker_finish_err_at`) consumes it.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -41,6 +41,7 @@
         Err(e) => { third = "third http " + int_str(resilience_http_status(e)); },
     }
     discard breaker_finish_ok_at(cb, p1, 6000000000);
+    discard breaker_finish_ok_at(cb, p2, 6000000000);
     open + " " + third + " " + state_name(breaker_state(cb)) + " epoch " + int_str(breaker_epoch(cb))
 }
 
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
