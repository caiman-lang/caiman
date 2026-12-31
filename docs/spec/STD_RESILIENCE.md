# std/resilience: Zero-Allocation GCRA, Circuit Breakers, Adaptive Limiters, Bulkheads & Hedged Reads

Status: current
Area: spec
Covers: std/resilience/caiman.toml, std/resilience/types.cm, std/resilience/gcra.cm, std/resilience/breaker.cm, std/resilience/adaptive.cm, std/resilience/bulkhead.cm, std/resilience/hedge.cm, std/resilience/resilience.cm

One-line child sentence: `std/resilience` provides pure-Caiman, zero-steady-state-allocation GCRA rate limiters, three-state sliding-ring circuit breakers, deterministic integer-ppm adaptive concurrency limiters, single-shard bounded bulkheads, and cancellation-safe hedged reads.

`std/resilience` is a nested layer-2 standard-library package (`package = "resilience"`, `depends = ["std"]`, `shared = ["std"]`, `0` `@foreign` calls, `+0` keywords, `+0` error codes, `+0` restricted `__` intrinsics). Every module executes identically across the Caiman interpreter and the compiled C back end (`--engine both`).

## 1. Package Layout, Opacity & Limits

- `std/resilience/caiman.toml`: declares `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, and `opaque = ["RateLimiter", "CircuitBreaker", "ProbePermit", "AdaptiveLimiter", "ConcurrencyPermit", "Bulkhead", "BulkheadPermit", "IdempotentReadWitness"]`. External packages attempting to construct or read fields of opaque types fail compilation with `E0706`.
- `[limits]`: `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500` (all modules pass `--lint-report --lint-deny` with `0 over the limit`).

| Module | Backlog | Owns |
|---|---|---|
| `std/resilience/types.cm` | `B-2476` | `ResilienceErr`, `BreakerErr`, `Convert[BreakerErr, ResilienceErr]`, opaque `IdempotentReadWitness`, `hedge_read_witness`, `hedge_witness_digest`, `resilience_http_status`, `resilience_retry_after_sec` |
| `std/resilience/gcra.cm` | `B-2473` | `FullPolicy`, `RateDecision`, `RateLimiter`, `gcra_new`, `gcra_table_bytes`, `gcra_check_int_at`, `gcra_check_slice_at`, `gcra_check_int`, `gcra_check_slice` |
| `std/resilience/breaker.cm` | `B-2474` | `BreakerState`, `BreakerConfig`, `ProbePermit`, `CircuitBreaker`, `breaker_config_default`, `breaker_new`, `breaker_ring_bytes`, `breaker_drain_cancels`, `breaker_allow_at`, `breaker_allow`, `breaker_finish_ok_at`, `breaker_finish_ok`, `breaker_finish_err_at`, `breaker_finish_err`, `breaker_state`, `breaker_epoch`, `permit_epoch` |
| `std/resilience/adaptive.cm` | `B-2475` | `ConcurrencyPermit`, `AdaptiveLimiter`, `adaptive_new`, `adaptive_drain_cancels`, `adaptive_try_acquire_at`, `adaptive_try_acquire`, `adaptive_release_at`, `adaptive_release_ns`, `adaptive_release`, `adaptive_limit`, `adaptive_limit_ppm`, `adaptive_in_flight`, `adaptive_noload_ns` |
| `std/resilience/bulkhead.cm` | `B-2476` | `BulkheadQueuePolicy`, `BulkheadConfig`, `BulkheadPermit`, `Bulkhead`, `bulkhead_new`, `bulkhead_try_acquire`, `bulkhead_acquire`, `bulkhead_release`, `bulkhead_available`, `bulkhead_clone` |
| `std/resilience/hedge.cm` | `B-2477` | `hedge_wait_stagger_ms`, `hedged_read_call`, `hedge_sim_trace6` |
| `std/resilience/resilience.cm` | `B-2476` | Package facade importing all six submodules |

## 2. Error Model & Zero-Alloc HTTP Mapping (`types.cm`)

- `ResilienceErr` implements `Error { code: "E_RESILIENCE", retryable: true, personal: false }`.
- `BreakerErr` implements `Error { code: "E_BREAKER", retryable: true, personal: false }` and `Convert[BreakerErr, ResilienceErr]`:
  - `BreakerErr::AlreadyClosed` -> `ResilienceErr::InvalidConfig`
  - `BreakerErr::Unwound` -> `ResilienceErr::HalfOpenFull`
- `resilience_http_status(err)`:
  - `RateLimited(_)` -> `429`
  - `Overloaded(_)`, `BulkheadFull(_)`, `BreakerOpen(_)`, `HalfOpenFull`, `TableFull` -> `503`
  - `InvalidConfig` -> `400`
  - `HedgeAborted`, `ClockOverflow` -> `500`
- `resilience_retry_after_sec(err)` computes ceiling seconds (`>= 1`) using quotient-and-remainder arithmetic (`q = v / unit`, `r = v % unit`), avoiding signed 64-bit overflow all the way to `INT64_MAX`.

## 3. Memory Footprints & Zero-Allocation Invariants

1. **GCRA Rate Limiter (`gcra.cm`):**
   - Pre-allocates a single SwissTable v2 byte array (`table: Vec[UInt8]`) of exact length **`56 + (26 + key_width) * max_keys`** bytes (`34 B/entry` marginal cost at `key_width = 8`, `34,872 B` for `max_keys = 1,024`) with power-of-two `max_keys` in `[4, 1_048_576]` (`slots = 2 * max_keys`), `key_width` in `[1, 256]`, `rate_per_sec` in `[1, 1_000_000_000]`, and `burst` in `[0, (INT64_MAX / 2) / emission_ns]`.
   - Layout matches `std/data.cm` SwissTable v2: `[0..48)` header, `[48..56 + S)` `CTRL` + 8-byte wrap mirror, `[56 + S..56 + 5S)` 4-byte BE `IDX`, and `[56 + 5S..)` dense `ENT` records `[hash: 8 B | key: kw B | tat_ns: 8 B]`.
   - Subtraction-first check (`delta = max(now_ns, tat_ns) - now_ns`; reject if `delta > burst_ns` without mutating `tat_ns`) and pre-add guard (`new_tat <= INT64_MAX - emission_ns`, else `Err(ResilienceErr::ClockOverflow)`) prevent `R-RES-5` overflow panics even near `INT64_MAX` and handle 30-day `--test-clock` jumps in `O(1)`.
   - Steady-state checks perform **`0` heap allocations**, **`0` timers**, and **`0` `hk_remove` calls**. On table saturation: `FullPolicy::Reject` returns `Err(ResilienceErr::TableFull)`; `FullPolicy::EvictExpired` scans up to `16` entries from rotating `cursor` for `tat_ns <= now_ns` and performs in-place SwissTable v2 backward-shift unlinking + dense slot overwrite with `0` allocations.
2. **Three-State Circuit Breaker (`breaker.cm`):**
   - Exhaustive `BreakerState::{ Closed, Open(Int), HalfOpen(Int, Int, Int) }`.
   - Pre-allocates a `W * 16 B` sliding ring (`W = 60` default -> **`960 B`**) storing `[slot_epoch: 8 B | total: 4 B | fail: 4 B]` per bucket; advancing across arbitrary gaps (including 30-day jumps) sweeps at most `W` buckets (`O(1)` amortized, `0` allocs).
   - Monotonic `epoch` starts at `1`, increments on every state transition, and ignores stale completions (`permit_epoch != cb.epoch`).
   - Linear `resource type ProbePermit closes BreakerErr` carries `on_unwind(self) deadline 16` coalescing `(epoch << 20) | count` on a pre-allocated bounded `Fail` channel (`cap = max(8, max_probes)`, `max_probes <= 65_536`) when `self.is_probe`, preserving current-epoch cancels against stale prior-epoch unwinds and drained by `breaker_drain_cancels` / `breaker_allow*` / `breaker_finish_*` so cancelled probes never wedge `HalfOpen`.
3. **Adaptive Concurrency Limiter (`adaptive.cm`):**
   - 100% deterministic integer `ppm` (`1_000_000` scale, `0` `Float`), `RTT_FLOOR_NS = 1_000_000` (`1 ms`), `MAX_RTT_SAMPLE_NS = 60_000_000_000` (`60 s`), `1 <= min_limit <= initial_limit <= max_limit <= 65_536`.
   - Clamping every RTT to `[1 ms, 60 s]` prevents `0 ms` `monotonic_ms()` ticks from collapsing `limit` below `initial_limit`.
   - Self-scaled integer `isqrt` deadband `[alpha_q_ppm, beta_q_ppm]` suppresses steady-state oscillation (`<= 15%`), while 100-sample `rtt_noload_ns` baseline refresh adapts cleanly to latency regime shifts.
   - Linear `resource type ConcurrencyPermit closes ResilienceErr` decrements `in_flight` on cancellation without corrupting RTT EWMA baselines (`0` heap allocs on `try_acquire*`/`release*`).
4. **Bounded Bulkheads (`bulkhead.cm`):**
   - Single-shard bounded `slots_ch: Channel[Int]` (`max_concurrent` tokens) + bounded `wait_ch: Channel[Int]` (`FailImmediate`, `QueueFail`, `QueueBlock`) with `0` OS mutexes or atomics (`G2`).
   - `bulkhead_try_acquire` has `0` effects and `0` allocations. `bulkhead_acquire` installs a stack linear `_WaitSlotGuard` whose `on_unwind` pops `wait_ch` if cancelled while queued; `BulkheadPermit::on_unwind` returns its token to `slots_ch`.
   - `bulkhead_available` (`with Suspend`) counts and restores currently free tokens in `slots_ch` with `0` allocations, accurately reflecting asynchronous permit unwinds while keeping `Bulkhead` `Send`.
5. **Hedged Reads (`hedge.cm`):**
   - Composes 0-arg `race(hedge_primary_leg, hedge_delayed_backup_leg)` with cooperative `hedge_wait_stagger_ms(delay_ms)` (`R-CAN-2` cancellation checkpoint on every `yield()`, zero `cancel(h); h.join()`).
   - Pure `idempotent pub fn hedge_read_witness` (`E0408`) + opaque `IdempotentReadWitness` (`E0706`) guard against hedging non-idempotent mutations (`E0405` on `retry`, `E1101` on recursive `retry`/`race`). Same-wave ties deterministically select the first-listed branch (`primary`).

## 4. Benchmarks, Profiles & Provenance

Release measurements below follow `DECISIONS.md` 62.3, 73.1, 103.54, and 118.65. Because `bench/primitives/predictions.json` is held untouched on this parallel branch to keep zero merge overlap across sibling streams, pre-registered budgets `P-W2`, `P-W3`, and `P-W4` (`docs/design/DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md` §10) are cited here and sealed into `bench/primitives/predictions.json` on the integration train.

### Provenance

- **Compiler commit:** `e3e9bf5c06293cacf4a6907b1a4d2388aacf71d1` (release build `prototype/target/release/caiman-proto`)
- **Back end & flags:** `C via gcc -O2 -ffp-contract=off` (`gcc (GCC) 16.2.1 20260810`)
- **Host:** `Intel(R) Core(TM) i7-10750H CPU @ 2.60GHz`, `x86_64-linux-gnu`
- **Measured UTC timestamp:** `2026-12-29T20:23:57Z` (`caiman-proto bench` + `caiman-proto bench --profile --profile-ms 400`)
- **Tier 1 status:** Native `x86_64-linux-gnu` release run complete; `aarch64-macos` (`MACOS: PASS`) and `aarch64-linux-gnu` VM (`PRE-PUSH: PASS`) run on the Mac merge gate (`DECISIONS.md` 118.64).
- **Benchmarked source SHA-256 digests:**
  - `std/resilience/gcra.cm`: `05f5fdab19d37a4fa91c588c4a3ecdcbae49d89e33962d401c6aa71065e56f99`
  - `std/resilience/breaker.cm`: `f290f0ffca7d09d0f71787861fec30898632337dae855572111db2252daecc7b`
  - `std/resilience/adaptive.cm`: `7a6aac9d2e945fda28b7542cf8891459e7c9767436ac993d58db5aa2a40c3c02`

### Release Measurements (`C via gcc -O2 -ffp-contract=off`, `x86_64-linux-gnu`)

| Benchmark | Calls | Instructions (`[counters]`) | Wall Time | Total Allocs | Steady-State Allocs / Call | Budget |
|---|---:|---:|---:|---:|---:|---|
| `gcra.cm` `_gcra_bench_loop` | `100` | `86.9k` | `9.03 us` | `2.0` (setup) | `0.0` | `P-W2` (`0` steady-state allocs) |
| `gcra.cm` `_gcra_bench_loop` | `1,000` | `824.7k` (`~825/call`) | `107.5 us` (`~108 ns/call`) | `2.0` (setup) | `0.0` | `P-W2` (`0` steady-state allocs) |
| `breaker.cm` `_cb_bench_loop` | `100` | `37.8k` | `6.11 us` | `2.0` (setup) | `0.0` | `P-W3` (`0` steady-state allocs) |
| `breaker.cm` `_cb_bench_loop` | `1,000` | `370.8k` (`~371/pair`) | `61.1 us` (`~61 ns/pair`) | `2.0` (setup) | `0.0` | `P-W3` (`0` steady-state allocs) |
| `adaptive.cm` `_adp_bench_loop` | `100` | `46.3k` | `8.73 us` | `1.0` (setup) | `0.0` | `P-W3` (`0` steady-state allocs) |
| `adaptive.cm` `_adp_bench_loop` | `1,000` | `477.9k` (`~478/pair`) | `103.6 us` (`~104 ns/pair`) | `1.0` (setup) | `0.0` | `P-W3` (`0` steady-state allocs) |

*Note on non-benchmarked modules (`DECISIONS.md` 103.54):* `types.cm` (`not-hot`: status/header helpers), `bulkhead.cm` (`covered-by:resilience_pkg` 100k steady-state zero-alloc check), `hedge.cm` (`covered-by:resilience_pkg` Trace 6 unwind check).

### CPU Profile Summary (`caiman-proto bench --profile`, 1,000 Hz)

- **`gcra.cm` (`_gcra_bench_loop(1000)`, 139 samples, `0` heap growth):** `gcra._gcra_probe_int` (`30.2%`), `gcra._gcra_get_u32` (`21.6%`), `gcra.gcra_check_int_at` (`12.2%`), `gcra._gcra_decide_existing` (`11.5%`), `gcra._gcra_get_i64` (`10.8%`), `gcra._gcra_put_u32` (`7.9%`). Confirms hot path stays inside inline SwissTable v2 probes with zero allocator calls.
- **`breaker.cm` (`_cb_bench_loop(1000)`, 195 samples, `0` heap growth):** `breaker.breaker_allow_at` (`41.5%`), `breaker._cb_advance_ring` (`13.3%`), `breaker._cb_bench_loop` (`12.8%`), `breaker._cb_record_sample` (`11.3%`), `breaker.breaker_drain_cancels` (`9.7%`), `breaker.breaker_finish_ok_at` (`7.7%`). Confirms fixed-ring access dominates with zero heap activity.
- **`adaptive.cm` (`_adp_bench_loop(1000)`, 179 samples, `0` heap growth):** `adaptive._adp_isqrt` (`48.0%`), `adaptive.adaptive_try_acquire_at` (`15.6%`), `adaptive._adp_update_limit` (`12.8%`), `adaptive._adp_bench_loop` (`10.6%`), `adaptive.adaptive_drain_cancels` (`4.5%`). Integer square-root deadband computation is the top single contributor (`~110 ns` total per acquire+release pair); zero allocator frames appear.

## 5. Verification

- `caiman-proto --lint-report --lint-deny std/resilience/*.cm`
- `caiman-proto test --engine both --sanitize std/resilience/*.cm`
- `cargo test --test resilience_pkg` (manifest/hygiene checks, dual-engine sanitized units, 100k steady-state zero-alloc `CAIMAN_STATS=1` checks, 1,000-seed adaptive parity, 30-day `--test-clock` jumps, hedged-read Trace 6 cancel/unwind checks under `-O2 -ffp-contract=off` and ASan+UBSan+LSan, and `E0405`/`E0408`/`E0706`/`E1101` compile-fail checks).
