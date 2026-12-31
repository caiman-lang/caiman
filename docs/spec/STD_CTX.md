# std/ctx: Scoped Context Propagation, Generational Cancellation & Pod Drain

Status: current
Area: spec
Covers: std/ctx/caiman.toml, std/ctx/ctx.cm, std/ctx/drain.cm, runtime/rt_task.h, runtime/rt_reactor.h, runtime/rt_net.h, runtime/rt_main.h

One-line child sentence: `Context` carries a riverflow's stop watch, cancel button, and trace badge; `with sub = ctx_timeout(ctx, 200)?` narrows the stop watch and always puts it back.

`std/ctx` is a layer-0 kernel-backed package (`package = "ctx"`, `layer = 0`, `depends = []`, `exposes = ["*"]`) providing a pointer-free 64-byte POD `Context`, linear `DeadlineScope` and `CancelScope` guards backed by an inline `rt_task` scope stack, generational cancellation (`rt_cancel_tab`), W3C `traceparent` / `x-caiman-apm` propagation, and two-phase `SIGTERM` / `SIGINT` pod drain (`B-2395`).

## 1. Package Boundaries & DDD Layer Discipline

- **Manifest (`std/ctx/caiman.toml`):** `package = "ctx"`, `layer = 0`, `depends = []`, `exposes = ["*"]`, `opaque = ["Context", "CancelToken", "TraceCtx", "DeadlineScope", "CancelScope", "DrainHandle"]`.
- **Opacity (`E0706`):** External packages cannot construct literals or read fields of `Context`, `CancelToken`, `TraceCtx`, `DeadlineScope`, `CancelScope`, or `DrainHandle`.
- **DDD layering (`G6`):**
  - Pure domain packages (`layer = 1..2` without `"ctx"` in `depends`) take no `Context`.
  - Effectful infrastructure packages (`layer = 2..5` performing `Net`, `Disk`, `Suspend`, or `Spawn`) accept `ctx: borrow Context` as their first parameter.

## 2. 64-Byte POD Layout & Zero-PII Invariant

`Context` (`rt_ctx_pod` in `runtime/rt_task.h`) is a fixed-width 64-byte Plain Old Data struct with eight 64-bit integer slots, zero heap pointers, zero `Str`/`Bytes` fields, and zero reference-counted headers (`_Static_assert(sizeof(rt_ctx_pod) == 64)`):

| Offset | Field | Width | Semantics |
|---|---|---:|---|
| `0..8` | `deadline_ns` | `8 B` | `0` = unbounded; `> 0` = monotonic nanosecond deadline (`rt_dl_clock_ns` or seeded virtual clock). |
| `8..16` | `cancel_tok` (`cancel_handle`) | `8 B` | `0` = immortal root; otherwise `((gen_u32 << 32) | slot_u32)` in `rt_cancel_tab`. |
| `16..48` | `trace` (`TraceCtx`) | `32 B` | `trace_hi`, `trace_lo`, `span_id`, and packed `apm_packed` (`apm_ring_slot | sample_ppm | x_caiman_apm | w3c_flags`). |
| `48..56` | `tenant_principal_hash` | `8 B` | Keyed SipHash-2-4 digest of tenant/principal (`0` = anonymous); prevents raw PII storage (`G5`). |
| `56..64` | `scope_epoch` | `8 B` | `[63..48]` scope depth \| `[47..0]` origin riverflow number. |

Passing `ctx: borrow Context` compiles in C to `const rt_ctx_pod*` (single register, zero heap allocations).

## 3. Error Model (`CtxErr`) & Linear Scopes

```caiman
enum CtxErr {
    DeadlineExceeded,
    Canceled,
    InvalidTimeout,
    CancelTableFull,
}
impl Error for CtxErr { code: "E_CTX", retryable: true, personal: false }
```

- Single-`l` `Canceled` satisfies `R-CAN-1` (`E0801`) and matches POSIX `ECANCELED` (`RT_OS_SET_CANCELED()`).
- `DeadlineScope` and `CancelScope` are `resource type ... closes CtxErr` with `on_unwind(self) deadline 16`. Failing to close or bind them in `with` fails compilation with `E0107`.
- `rt_task` embeds an 8-frame inline stack `ctx_inl[8]` (spilling to `ctx_stk` only past depth 8, freed on riverflow teardown).
- Entering `ctx_timeout` / `ctx_deadline_at` pushes `min_nonzero(parent_dl, cand_dl)` (`0` table allocations for `DeadlineScope`). Exiting or unwinding pops by `stack_serial`, restoring the parent deadline even on fast non-suspending paths, `?` returns, or cancellations.
- `rt_suspend_fd` and `rt_suspend_uring` check cancellation/deadline upfront before parking in `ST_WFD`, compose `eff_ns = min_nonzero(dl_ms_next_ns, top_ctx_deadline_ns)`, link `rt_cwait_attach`, and distinguish `cancel_woke` (`ECANCELED`) from `timed_out` (`ETIMEDOUT`).
- `rt_spawn` seeds the child riverflow's `ctx_inl[0]` from the parent's active frame without mutating the parent stack.

## 4. Public API (`std/ctx/ctx.cm`)

| Symbol | Signature | Purpose |
|---|---|---|
| `ctx_background` | `(): Context` | Returns an unbounded root `Context` (`0` allocs). |
| `ctx_detach` | `(parent: borrow Context, reason: Str): Context` | Preserves `trace` and `tenant_principal_hash`, clears deadline/cancel, and records an `--audit` `kind=ctx-detach` boundary (`E1401` on empty/non-literal `reason`). |
| `ctx_timeout` | `(parent: borrow Context, timeout_ms: Int): Result[CtxErr, DeadlineScope] with Clock` | Pushes narrowed monotonic deadline scope (`Err(InvalidTimeout)` if `< 0`). |
| `ctx_deadline_at` | `(parent: borrow Context, abs_deadline_ns: Int): Result[CtxErr, DeadlineScope] with Clock` | Pushes narrowed absolute deadline scope. |
| `ctx_with_cancel` / `ctx_cancel` | `(parent: borrow Context): Result[CtxErr, CancelScope]` | Allocates child `CancelToken` slot and pushes cancel scope (`Err(CancelTableFull)` if full). |
| `scope_ctx` | `(s: borrow DeadlineScope): Context` | Projects the narrowed `Context` from a `DeadlineScope`. |
| `cancel_scope_ctx` | `(s: borrow CancelScope): Context` | Projects the child `Context` from a `CancelScope`. |
| `cancel_scope_trigger` | `(s: borrow CancelScope): Unit` | Fires the scope's `CancelToken` and cascades `O(subtree)` to descendants and parked waiters. |
| `deadline_scope_close` / `cancel_scope_close` | `(own s): Result[CtxErr, Unit]` | Explicitly closes scope and pops stack frame. |
| `ctx_check` | `(ctx: borrow Context): Result[CtxErr, Unit] with Clock` | Non-suspending check returning `Err(Canceled)` or `Err(DeadlineExceeded)` when done. |
| `ctx_is_done` | `(ctx: borrow Context): Bool with Clock` | Returns `true` when cancelled or past deadline. |
| `ctx_was_canceled` | `(): Bool` | Queries and clears the riverflow's runtime `cancel_woke` flag after a failed host wait. |
| `ctx_remaining_ms` | `(ctx: borrow Context): Option[Int] with Clock` | Returns remaining whole milliseconds (`None` if unbounded, `Some(0)` if expired). |
| `ctx_deadline_ns` | `(ctx: borrow Context): Int` | Returns raw `deadline_ns` (`0` if unbounded). |
| `ctx_tenant_hash` / `ctx_with_tenant_hash` | `(ctx)` / `(parent: borrow Context, tenant_hash: Int): Context` | Reads or attaches keyed 64-bit `tenant_principal_hash`. |
| `ctx_trace` / `ctx_with_trace` / `ctx_with_child_span` | `TraceCtx` projection and updates | Interoperates with `std/apm` without heap allocation. |
| `ctx_parse_headers` / `ctx_format_traceparent` / `ctx_format_x_caiman_apm` | Header codecs | Zero-alloc 55-byte W3C `traceparent` and `x-caiman-apm` round-trip. |

## 5. Graceful `SIGTERM` / `SIGINT` Drain (`std/ctx/drain.cm`, `B-2395`)

- `enum DrainSignal { SigTerm, SigInt, Programmatic }`
- `enum DrainState { Running, Draining(DrainSignal, Int), Stopped(DrainSignal) }`
- **Opt-in preservation (`B-2412`):** When `drain_install` is not called, default `rt_on_sigterm` behavior is unchanged (`runtime/tests/test_sigterm_lsan.c`).
- **Two-phase transition:**
  1. `drain_install(grace_ms)` arms `rt_drain_active` using non-blocking OS descriptors (`signalfd` on Linux, `EVFILT_SIGNAL` `kqueue` on macOS, self-pipe portable fallback, and `drain_sim_schedule` under `--seed`).
  2. First `SIGTERM` / `SIGINT` (or `drain_trigger`) enters `Draining(sig, deadline_ns)` and immediately fires `drain_accept_ctx` (`0` new accepts, `/readyz` returns `503`) while keeping `drain_inflight_ctx` alive until `deadline_ns`.
  3. A second signal during `Draining`, or expiry of `deadline_ns`, transitions to `Stopped(sig)` and fires `drain_inflight_ctx` so in-flight transactions unwind before the `grace_ms + 1000` hard exit guard.
- **Public API:** `drain_install`, `drain_state` (`O(1)`, `0` alloc, `<= 12` instr), `drain_accept_ctx`, `drain_inflight_ctx`, `drain_trigger`, `drain_events`, `drain_sim_schedule`.

## 6. Compiler Guard `W1613`, `--audit` & Driver `*_ctx` Integration

- **Rule `R-CTX-DROP-1` (`W1613`):** Emitted when a function receiving `Context` / `DeadlineScope` / `CancelScope` calls `ctx_background()`, performs `{Net, Disk, Suspend, Spawn}` without using its context parameter, or invokes a legacy non-`_ctx` driver function that has a `*_ctx` peer. Promoted to hard error under `--lint-deny`, `[limits] strict = true`, or `[limits] deny_ctx_dropped = true`. `// allow: ctx_dropped` is rejected (`E1606`).
- **Audit (`--audit`):** Each `ctx_detach(ctx, "reason")` emits `sensitive <pkg> <fn> kind=ctx-detach reason="..."` and counts as a widening under `--audit --diff --fail-on-widening`.
- **Migrated drivers:** `std/postgres` (`pg_connect_ctx`, `pg_query_ctx`, `pg_exec_ctx`, `pg_begin_ctx`), `std/httpsclient` (`https_request_ctx`, `https_send_ctx`, `https_get_ctx`, `https_post_ctx`), and `std/httpnet.cm` (`hn_read_request_ctx`, `hn_respond_ctx`, `hn_request_ctx`, `hn_get_ctx`) install narrowed `DeadlineScope` frames (`with sub = ctx_timeout(ctx, phase_ms)?`) with zero bare `net_deadline(0)` clobbers; legacy non-`ctx` entry points compose via `min_nonzero`.

## 7. Pre-Registered Budgets (`C via gcc -O2`)

| Budget ID | Operation | Ceiling |
|---|---|---|
| **`P-CTX-1`** | `with sub = ctx_timeout(ctx, 200)? { ctx_check(sub)? }` | `0.0` heap allocs/op; `<= 45 instructions:u` per scope enter + check + exit. |
| **`P-CTX-2`** | `drain_state(dh)` / `watch_get(rx)` / `rwsnap_load(s)` | `0.0` heap allocs/op; `<= 12 instructions:u` per read; `0` locks. |
