# Stampede and overload shedding in production

Status: current
Area: operations
Covers: std/resilience/gcra.cm, std/resilience/types.cm, std/resilience/breaker.cm, std/resilience/bulkhead.cm, std/resilience/adaptive.cm, std/syncx/singleflight.cm, std/syncx/types.cm, docs/spec/STD_RESILIENCE.md, docs/spec/STD_SYNCX.md

Keep a hot key from being computed many times at once, and refuse work cleanly when the service is over its limit. `std/resilience` holds a pre-allocated GCRA rate limiter, a circuit breaker, a bulkhead and an adaptive concurrency limiter; `std/syncx` holds a singleflight coalescer. Both packages map their refusals to HTTP status codes.

## When to use

- A cache miss or an expensive key makes many callers do the same work at the same time (a stampede).
- A dependency is failing and the service must stop sending it work.
- A traffic spike must be shed without allocating and without queueing unbounded work.

## Preconditions

- The limiter is built once at start-up and shared; `gcra_new` pre-allocates its table, so a limiter per request would defeat it.
- The limits are chosen: rate and burst for GCRA, `max_keys` and `key_width` for its table, `max_flights` for the coalescer.
- The caller has a `Context` from `std/ctx` for the singleflight calls.

## Steps

### 1. Rate-limit with a pre-allocated GCRA table

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.resilience.types;
import std.resilience.gcra;

fn verdict(lim: var RateLimiter, key: Int): Int with Clock {
    match gcra_check_int(lim, key) {
        Ok(d) => { if d.allowed { 200 } else { 429 } },
        Err(e) => { resilience_http_status(e) },
    }
}

pub fn main() with Clock {
    var lim = match gcra_new(64, 8, 100, 5, FullPolicy::Reject) {
        Ok(x) => x,
        Err(_) => { print("limiter init failed"); return {}; },
    };
    print("table bytes", gcra_table_bytes(lim));
    var allowed = 0;
    var shed = 0;
    var i = 0;
    while i < 8 {
        let status = verdict(lim, 7);
        if status == 200 { allowed = allowed + 1; } else { shed = shed + 1; }
        i = i + 1;
    }
    print("allowed", allowed);
    print("shed", shed);
}
```

- `gcra_new(max_keys, key_width, rate_per_sec, burst, policy)` refuses an invalid configuration with `ResilienceErr::InvalidConfig`: `max_keys` must be a power of two between 4 and 1048576, `key_width` between 1 and 256, `rate_per_sec` at least 1, `burst` at least 0.
- `gcra_check_int(lim, key)` and `gcra_check_slice(lim, key, off, len)` read the clock; `gcra_check_int_at` and `gcra_check_slice_at` take `now_ns` for a replay.
- The answer is a `RateDecision { allowed, retry_after_ns }`. `FullPolicy::Reject` refuses a new key when the table is full; `FullPolicy::EvictExpired` makes room by dropping an expired entry.
- `gcra_table_bytes(lim)` is the footprint, allocated once: 2232 bytes for 64 keys of width 8.

Measured on this revision with `caiman build --release` and `CAIMAN_STATS=1`, on the 64-key limiter of step 1: a loop of 1,000 checks and a loop of 100,000 checks both report `allocs=9 frees=3 live=6 peak_live_bytes=3552`. A check allocates nothing, so shedding costs no memory under load.

### 2. Answer with the right status and a retry hint

`resilience_http_status(err)` maps a refusal to a status code and `resilience_retry_after_sec(err)` to whole seconds, with no allocation:

| Refusal | Status |
|---|---|
| `ResilienceErr::RateLimited(_)` | 429 |
| `ResilienceErr::Overloaded(_)` | 503 |
| `ResilienceErr::BulkheadFull(_)` | 503 |
| `ResilienceErr::BreakerOpen(_)` | 503 |
| `ResilienceErr::HalfOpenFull` | 503 |
| `ResilienceErr::TableFull` | 503 |
| `ResilienceErr::InvalidConfig` | 400 |
| `ResilienceErr::HedgeAborted`, `ClockOverflow` | 500 |

A GCRA rejection is a rate limit, so it answers 429; the 503 answers come from the overload, bulkhead and breaker paths. Send the retry hint from `RateDecision.retry_after_ns` or from `resilience_retry_after_sec`.

### 3. Coalesce duplicate work with singleflight

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.singleflight;

enum LoadErr { Missing }
impl Error for LoadErr { code: "E_LOAD", retryable: false, personal: false }

fn caller(ctx: Context, sf: Singleflight[Int, LoadErr], key: Int, gate: Channel[Int], leaders: Channel[Int], out: Channel[Int]) with Suspend, Clock {
    match sf_enter_int(ctx, sf, key) {
        Ok(SfOutcome::Lead(ld)) => {
            discard send(leaders, 1);
            discard recv(gate);
            sf_complete(ld, Ok(key * 100));
            discard send(out, key * 100);
        },
        Ok(SfOutcome::Shared(Ok(v), _waiters)) => { discard send(out, v); },
        Ok(SfOutcome::Shared(Err(_), _waiters)) => { discard send(out, -1); },
        Err(e) => { discard send(out, 0 - syncx_http_status(e)); },
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ctx = ctx_background();
    let sf = match singleflight_new[Int, LoadErr](16, 8) {
        Ok(x) => x,
        Err(_) => { print("singleflight init failed"); return {}; },
    };
    let gate: Channel[Int] = channel(4, Block);
    let leaders: Channel[Int] = channel(8, Block);
    let out: Channel[Int] = channel(8, Block);
    discard spawn caller(ctx, sf, 77, gate.clone(), leaders.clone(), out.clone());
    discard spawn caller(ctx, sf, 77, gate.clone(), leaders.clone(), out.clone());
    discard spawn caller(ctx, sf, 77, gate.clone(), leaders.clone(), out.clone());
    yield();
    yield();
    discard send(gate, 1);
    discard send(gate, 1);
    discard send(gate, 1);
    var total = 0;
    var i = 0;
    while i < 3 {
        total = total + recv(out);
        i = i + 1;
    }
    var leader_count = 0;
    while try_recv(leaders) is Some(_) { leader_count = leader_count + 1; }
    print("total", total);
    print("leaders", leader_count);
}
```

Three callers ask for key 77; one becomes the leader and the other two wait for its result. The program prints `total 23100` and `leaders 1`.

- `singleflight_new[V, E](max_flights, key_width)` needs `max_flights` to be a power of two between 4 and 65536.
- `sf_enter_int(ctx, sf, key)` and `sf_enter_slice(ctx, sf, key)` answer `SfOutcome::Lead(leader)` for the first caller and `SfOutcome::Shared(result, waiters)` for the others.
- `sf_complete(leader, result)` broadcasts to every attached waiter. A waiter whose `Context` is cancelled withdraws without aborting the leader.
- `sf_forget_int` and `sf_forget_slice` remove a key so the next caller starts a fresh flight.
- `syncx_http_status(err)` maps the refusals: 503 for `Full`, `PoolExhausted`, `Closed`, `RecvClosed` and `Lagged`, 504 for `DeadlineExceeded`, 499 for `Canceled`, 409 for `AlreadyResolved`, 500 for `LeaderAborted`, 400 for `InvalidConfig`.

### 4. Stop sending work to a failing dependency

- Breaker: `breaker_new(breaker_config_default())`, then `breaker_allow(cb)` for a permit, and `breaker_finish_ok(cb, permit)` or `breaker_finish_err(cb, permit)` when the call ends. `breaker_state(cb)` and `breaker_epoch(cb)` are the readings; `breaker_ring_bytes(cb)` is 960 bytes by default.
- Bulkhead: `bulkhead_new(cfg)`, `bulkhead_try_acquire(bh)` or `bulkhead_acquire(bh)`, then `bulkhead_release(bh, permit)`; `bulkhead_available(bh)` is the free capacity.
- Adaptive limit: `adaptive_new(min_limit, initial_limit, max_limit)`, `adaptive_try_acquire(lim)`, `adaptive_release(lim, permit)`, and `adaptive_limit(lim)` to read the current limit.

## Verify

- A burst above the limit answers 429 with a retry hint, and the allowed count matches the rate and burst you configured.
- `gcra_table_bytes` and the counters do not grow with the number of checks.
- Under a stampede, `leaders` stays at 1 per key and every waiter receives the leader's result.
- A cancelled waiter returns without the leader's result being lost, and a refused call answers with the mapped status instead of blocking.

## Rollback

- Every limiter is an object the program builds: remove the call and the limit disappears. Lower a limit by rebuilding the limiter and restarting (runbook 001 for the drain).
- A forgotten singleflight key (`sf_forget_int`) makes the next caller lead a new flight; use it when a leader is stuck.

## Not on this version

- No HTTP layer applies these limits for you: the program calls the limiter and writes the status it maps to.
- No distributed rate limit: the GCRA table is per process.
- No adaptive retry budget or queue-depth controller beyond `std/resilience/adaptive.cm`.
- No helper ties a singleflight key to a cache; the coalescer returns one value to its waiters and forgets it.

## See also

- [std/resilience](../spec/STD_RESILIENCE.md)
- [std/syncx](../spec/STD_SYNCX.md)
- [std/ctx](../spec/STD_CTX.md)
