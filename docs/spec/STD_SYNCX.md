# std/syncx: Zero-GC Linear Concurrency, RCU Watch, Singleflight, ErrGroup & Pools

Status: current
Area: spec
Covers: std/syncx/caiman.toml, std/syncx/types.cm, std/syncx/oneshot.cm, std/syncx/broadcast.cm, std/syncx/mutex.cm, std/syncx/watch.cm, std/syncx/coord.cm, std/syncx/singleflight.cm, std/syncx/errgroup.cm, std/syncx/pool.cm, std/syncx/syncx.cm

One-line child sentence: `std/syncx` coordinates riverflows with linear tickets and guards that always unlock, release, or return pooled handles even when cancelled.

`std/syncx` is a layer-2 nested standard-library package (`package = "syncx"`, `layer = 2`, `depends = ["std", "ctx"]`, `shared = ["std", "ctx"]`, `0` `@foreign` calls, `0` tracing GC) replacing deadlock-prone bare-channel synchronization (`mx_*`, `sem_*`, `wg_*` in `std/sync.cm`) with linear-resource guards, zero-lock counted snapshots, SwissTable v2 request coalescing, bounded structured fan-out, and deterministic LIFO pooling.

## 1. Package Layout, Opacity & Limits

- **Manifest (`std/syncx/caiman.toml`):** `layer = 2`, `depends = ["std", "ctx"]`, `shared = ["std", "ctx"]`, `exposes = ["*"]`, `opaque = ["Semaphore", "SemaphorePermit", "WaitGroup", "WgWorker", "Barrier", "Latch", "Notify", "BufferPool", "BufLease"]`. Parameterized `std/syncx` types are compiler-known opaque types (`E0706` on external literal/field access).
- **Size limits:** `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500` (`--lint-report --lint-deny` passes with `0 over the limit`).

| Module | Backlog | Owns |
|---|---|---|
| `std/syncx/types.cm` | `B-2496` | `SyncxErr`, `impl Error for SyncxErr`, `impl Convert[CtxErr, SyncxErr]` |
| `std/syncx/oneshot.cm` | `B-2496` | `OneshotTx[T]`, `OneshotRx[T]`, `OneshotPair[T]`, `oneshot_new`, `oneshot_send`, `oneshot_recv`, `oneshot_try_recv` |
| `std/syncx/broadcast.cm` | `B-2496` | `BroadcastTx[T]`, `BroadcastRx[T]`, `BroadcastPair[T]`, `broadcast_new`, `broadcast_subscribe`, `broadcast_send`, `broadcast_close`, `broadcast_recv`, `broadcast_try_recv` |
| `std/syncx/mutex.cm` | `B-2496` | `Mutex[T]`, `MutexGuard[T]`, `mutex_new`, `mutex_lock`, `mutex_try_lock`, `mutex_get`, `mutex_replace`, `mutex_unlock` |
| `std/syncx/watch.cm` | `B-2496` | `Watch[T]`, `WatchTx[T]`, `WatchRx[T]`, `WatchPair[T]`, `RwSnapshot[T]`, `watch_new`, `watch_channel`, `watch_publish`, `watch_get`, `watch_version`, `watch_has_changed`, `watch_changed`, `watch_as_snapshot`, `rwsnap_new`, `rwsnap_load`, `syncx_drain_watch` |
| `std/syncx/coord.cm` | `B-2496` | `Semaphore`, `SemaphorePermit`, `WaitGroup`, `WgWorker`, `OnceCell[T]`, `OnceTicket[T]`, `OnceAcquire[T]`, `Barrier`, `Latch`, `Notify` |
| `std/syncx/singleflight.cm` | `B-2497` | `Singleflight[V, E]`, `SfLeader[V, E]`, `SfOutcome[V, E]`, `singleflight_new`, `sf_new`, `sf_enter_int`, `sf_enter_slice`, `sf_complete`, `sf_forget_int`, `sf_forget_slice` |
| `std/syncx/errgroup.cm` | `B-2497` | `ErrGroup[E]`, `EgWorker[E]`, `errgroup_new`, `errgroup_with_limit`, `errgroup_ctx`, `errgroup_checkout`, `eg_worker_ok`, `eg_worker_fail`, `errgroup_wait` |
| `std/syncx/pool.cm` | `B-2497` | `Pool[T]`, `PoolInitTicket[T]`, `Lease[T]`, `PoolAcquire[T]`, `BufferPool`, `BufLease`, `pool_*`, `lease_*`, `bufpool_*`, `buflease_*` |
| `std/syncx/syncx.cm` | `B-2497` | Package facade re-exporting all `std/syncx` submodules |

## 2. Error Algebra (`types.cm`)

```caiman
enum SyncxErr {
    DeadlineExceeded,
    Canceled,
    Closed,
    RecvClosed,
    Lagged(Int),
    LeaderAborted,
    Full,
    PoolExhausted,
    InvalidConfig,
    AlreadyResolved,
}
impl Error for SyncxErr { code: "E_SYNCX", retryable: true, personal: false }
```

`Convert[CtxErr, SyncxErr]` maps `DeadlineExceeded -> DeadlineExceeded`, `Canceled -> Canceled`, `InvalidTimeout -> InvalidConfig`, `CancelTableFull -> Full`.

## 3. Core Synchronization Primitives (`B-2496`)

1. **Linear Guards & Tickets (`E0107` / `E0102` / `E0706`):** `MutexGuard[T]`, `SemaphorePermit`, `WgWorker`, `OnceTicket[T]`, `OneshotTx[T]`, `OneshotRx[T]`, `PoolInitTicket[T]`, `Lease[T]`, `BufLease`, `SfLeader[V, E]`, and `EgWorker[E]` are linear `closes SyncxErr` resources. Early `?` exits, riverflow cancellations, and panics execute `on_unwind` deterministically without dropping locks, permits, or pooled handles.
2. **`Oneshot[T]`:** Backed by a freelist-recycled 48-byte cell (`EMPTY`, `FILLED`, `TX_DROPPED`, `RX_DROPPED`, zero ring buffer). `oneshot_send` moves `own tx` (`E0102` on double send); dropping or cancelling `OneshotTx` resolves `OneshotRx` with `Err(SyncxErr::RecvClosed)`; `oneshot_recv` multiplexes wait against `ctx_done(ctx)` via `select`.
3. **`Broadcast[T]`:** Bounded power-of-two ring (`capacity` in `[2, 65_536]`) requiring `T` counted immutable `Send` (`E0401`/`E0403` on `unique`/`Cell`/`Classified` leaks). Slow subscribers whose `next_seq < head_seq - cap` advance cleanly and receive `Err(SyncxErr::Lagged(skipped))` without blocking fast subscribers.
4. **`Mutex[T]`:** Owns `T` inside an isolated vault (`Send`, unique or counted). `mutex_lock` moves `T` into `MutexGuard[T]` (`Suspend`-cooperative across riverflows); `mutex_unlock` and `MutexGuard::on_unwind` return `T` to the vault and wake the next FIFO contender.
5. **`Watch[T]` & `RwSnapshot[T]` (`P-CTX-2`):** Counted immutable `Send` snapshot (`E0401`/`E0403` on `unique`/`Cell`). `watch_get` and `rwsnap_load` execute an `O(1)` lock-free pointer load + retain (`0.0` heap allocs/op, `<= 12 instructions:u`), scaling across `20,000+` concurrent readers and remaining ABI-ready for multi-shard stage `S-A`. `syncx_drain_watch(dh)` bridges `DrainState` into `WatchRx[DrainState]`.
6. **Coordination (`coord.cm`):**
   - `Semaphore`: `O(1)` permit counter (`permits >= 1`), weighted `sem_acquire_n` with `Context` cancellation, linear `SemaphorePermit`.
   - `WaitGroup`: dynamic counter, multi-waiter broadcast wake in `wg_await`, linear `WgWorker` (`on_unwind` always signals completion).
   - `OnceCell[T]`: **non-poisoning** lazy initializer (`once_cell_peek` / `once_cell_acquire` initialized fast-path `<= 6 instructions:u`). If the winner of `OnceAcquire::Init(ticket)` returns `Err` or unwinds without calling `once_cell_commit`, `OnceTicket::on_unwind` resets `Initializing -> Uninit` and wakes the next contender to retry.
   - `Barrier`, `Latch`, `Notify`: cyclic generation barrier (`Exactly one` riverflow receives `Ok(true)`), monotonic countdown latch, and 1-permit-buffered `Notify` eliminating check-before-wait lost wakeups.

## 4. Advanced Patterns (`B-2497`)

1. **`Singleflight[V, E]` (`singleflight.cm`, `P-SYNC-1`):**
   - Bounded flight-slot pool (`max_flights` power of two in `[4, 65_536]`) indexed by SwissTable v2 (`0` steady-state probe allocs) for `Int` (`sf_enter_int`) and `Bytes` (`sf_enter_slice`) keys.
   - Returns `SfOutcome::Lead(SfLeader[V, E])` to the first caller and coalesces concurrent arrivals onto `SfOutcome::Shared(Result[E, V], Int)`.
   - **Per-waiter timeout isolation:** Impatient waiters time out via `select { ... _ <- ctx_done(ctx) => ... }` and withdraw their `OneshotRx` without cancelling the leader or sibling waiters.
   - **Epoch invalidation & panic rescue:** `sf_forget_int` / `sf_forget_slice` marks the active slot `forgotten = true` and unlinks the key immediately so subsequent requests start a fresh epoch. If the leader unwinds or cancels before `sf_complete`, `SfLeader::on_unwind` unlinks the slot and resolves all attached waiters with `Err(SyncxErr::LeaderAborted)`.
2. **`ErrGroup[E]` (`errgroup.cm`):**
   - Wraps a child `CancelScope` and optional `Semaphore(max_concurrency)` (`errgroup_with_limit`).
   - `errgroup_checkout` fails fast with `Err(SyncxErr::Canceled)` once any sibling fails. The first `eg_worker_fail` (or unclosed `EgWorker` unwind) latches `first_err` and triggers the group `CancelToken`; `errgroup_wait` drains all active workers (`active == 0`) before returning `Err(first_err)`.
3. **`Pool[T]` & `BufferPool` (`pool.cm`, `P-SYNC-2`):**
   - Bounded LIFO idle stack (`max_size` in `[1, 65_536]`), `PoolInitTicket[T]` for cold initialization, and linear `Lease[T]` / `BufLease` guards (`0.0` steady-state allocs/op, `<= 140 instructions:u`).
   - **Wire safety & scrubbing:** Returning `Lease[T]` invokes mandatory reset/scrubbing. When `clean_on_unwind == false` (network/DB sockets), riverflow cancellation mid-operation evicts and drops the tainted handle and releases the capacity slot instead of poisoning the pool.
   - **`BufferPool` size-class buckets:** Maintains deterministic **`512 B`**, **`4 KiB`**, and **`32 KiB`** slab buckets (`bufpool_acquire` / `bufpool_try_acquire` / `buflease_return`), zeroing/clearing returned buffers (`bytes_clear`) and dropping slabs whose capacity grew past `max_keep_cap` (`<= 32 KiB`).

## 5. Failure Semantics & Pre-Registered Budgets (`C via gcc -O2`)

| Budget ID | Target Operation | Pre-Registered Ceiling |
|---|---|---|
| **`P-CTX-2`** | `watch_get(rx)` / `rwsnap_load(s)` | `0.0` heap allocs/op; `<= 12 instructions:u`; `0` locks across `20,000` readers. |
| **`P-SYNC-1`** | `Singleflight` 100-waiter stampede | `1` leader execution; `0` leaked flight/oneshot blocks (`live_allocs == 0`). |
| **`P-SYNC-2`** | `Pool[T]` / `BufferPool` warm acquire + release | `0.0` steady-state heap allocs/op; `<= 140 instructions:u` per cycle. |
