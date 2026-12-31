# Context Propagation (`std/ctx`), Zero-GC Concurrency Arsenal (`std/syncx`), and Typed `select`

Status: draft
Area: runtime-stdlib
Covers: runtime/rt_task.h, runtime/rt_net.h, runtime/rt_reactor.h, std/sync.cm, std/resilience/, prototype/src/checker.rs, prototype/src/parser.rs, prototype/src/mir_lower.rs, prototype/src/cgen_mir.rs

**Date:** 2026-12-30 (base 31a40ea2a). **Builds on:** [DECISIONS.md](../../DECISIONS.md) (12.5, 14.2, 17.5, 21.7, 34.1–34.5, 73.1, 87.2, 103.26, 103.54, 103.61, 103.76, 116.118, 116.155, 116.252, 118.11), [ARCHITECTURE.md](ARCHITECTURE.md), [SHARED_STATE_DESIGN.md](SHARED_STATE_DESIGN.md), [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md), [FAILURE_MODEL.md](FAILURE_MODEL.md), [STDLIB_LAYERS.md](STDLIB_LAYERS.md), [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md), [STD_APM.md](../spec/STD_APM.md). **Supersedes:** nothing (draft for owner review).

## Glossary

Terms explained on first appearance ([START_HERE.md](../../START_HERE.md) §4):

- **Riverflow**: Caiman's lightweight, stackless unit of concurrency. Each riverflow compiles to a compact C state-machine frame (`rt_fhdr`) multiplexed onto an OS thread without per-unit call-stack allocation. The legacy words "fiber" and "task" are retired ([DECISIONS.md](../../DECISIONS.md) round 2); `rt_task` in `runtime/rt_task.h` is strictly the C runtime struct identifier for a riverflow record.
- **POD (Plain Old Data)**: A fixed-width value containing only scalar 64-bit integers with zero heap pointers and zero reference-count headers (`rt_hdr`). Copying or borrowing a 64-byte POD performs zero allocator calls.
- **Linear resource (`resource type ... on_unwind`)**: A value tracked by the compiler (`R-OWN-7`, [ERROR_CODES.md](../spec/ERROR_CODES.md) `E0107`) so every control-flow path must explicitly consume or close it. If its owning riverflow exits early via `?`, is cancelled, or panics, its `on_unwind(self) deadline N` cleanup runs automatically in reverse-binding (LIFO) order.
- **Cache stampede (thundering herd)**: A load spike when a hot cached key expires and hundreds of concurrent requests simultaneously query a downstream database for the same key; `Singleflight` coalesces concurrent callers into one shared leader execution.
- **Counted immutable snapshot (`Watch[T]` / `RwSnapshot[T]`)**: A zero-lock read-mostly cell (analogous to Rust's `ArcSwap` and `tokio::sync::watch`) where thousands of riverflows read a reference-counted immutable value in `O(1)` without blocking writers or each other.
- **4-ary deadline min-heap (`rt_dl_heap`)**: The C runtime's flat cache-aligned priority tree (`4` children per node in `runtime/rt_reactor.h`) providing `O(1)` nearest-deadline peek and `O(log_4 M)` insertion and removal across `M` timed waits.
- **MIR stackless state machine**: The compiler's Mid-level Intermediate Representation lowering (`prototype/src/mir_lower.rs`, `prototype/src/cgen_mir.rs`) that splits a suspending function into numbered resume states stored in an explicit frame struct rather than parking an OS thread stack.

## 1. Executive Scope, Simplicity Doctrine & Complexity Ratchet Admission

Backend services built on Caiman today ([STD_POSTGRES.md](../spec/STD_POSTGRES.md), [STD_HTTPSCLIENT.md](../spec/STD_HTTPSCLIENT.md), [STD_UDS_TLS.md](../spec/STD_UDS_TLS.md), [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md)) assemble deadlines, cancellation, coordination, and multi-channel waiting from three low-level primitives that do not compose safely under `?` or cancellation:

1. **Ambient single-slot socket deadlines (`runtime/rt_net.h`)**: `net_deadline(ms)` writes a bare `dl_ms_next` integer onto `rt_tasks[rt_cur]`. A call that completes from user/kernel buffers without suspending leaves `dl_ms_next` armed for the *next* unrelated socket operation (`rt_net.h` line 6), while an inner helper calling `net_deadline(0)` wipes out its caller's outer deadline.
2. **Unwinding-unsafe channel locks (`std/sync.cm`)**: `mx_lock`, `sem_acquire`, and `wg_wait` wrap bare `Channel[Int]` tokens with no linear guard. Any `?` early return, cancellation, or panic between `mx_lock(m)` and `mx_unlock(m)` permanently drops the token and deadlocks every contender.
3. **No multi-event suspension**: Waiting simultaneously on a work channel, a reply channel, a `Context` deadline/cancellation token, and a stagger timer requires either spawning per-wait helper riverflows via `race` (allocating riverflow records and result blocks on every turn) or busy-polling `try_recv` + `yield()`.

This specification resolves all three gaps in one coherent architecture while keeping **zero tracing GC**, **zero higher-kinded types (`F[_]`)**, **zero hidden reflection**, and **strict compliance with [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md)**.

### 1.1 Feature Admission Table (RFC-Lite, [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §6)

| Dimension | `std/ctx` (`Context`, `DeadlineScope`, `CancelScope`, `W1613`) | `std/syncx` (`Singleflight`, `ErrGroup`, `Mutex`, `Watch`, `Pool`, `Oneshot`, `Broadcast`, `B-2395` drain) | Language-Level Typed `select` |
|---|---|---|---|
| **Child sentence** | "`Context` carries a request's stop watch, cancel button, and trace badge; `with sub = ctx_timeout(ctx, 200)?` narrows the stop watch and always puts it back." | "`std/syncx` coordinates riverflows with linear tickets and guards that always unlock, release, or return pooled handles even when cancelled." | "`select` waits on several channels, a `Context`, or a timer at once, and runs the single arm that becomes ready first." |
| **3-line `.cm` example** | `with sub = ctx_timeout(ctx, 200)? {`<br>`    let c = scope_ctx(sub);`<br>`    pg_query_ctx(c, conn, sql, params)? }` | `with g = mutex_lock(ctx, acct_mx)? {`<br>`    let bal = mutex_get(g).balance;`<br>`    Ok(bal) }` | `select { msg <- recv(work_rx) => handle(ctx, msg),`<br>`         _ <- ctx_done(ctx) => Err(AppErr::Stopped),`<br>`         after 500 => heartbeat(ctx) }` |
| **Boilerplate / hazard replaced** | Replaces manual `net_deadline(ms)` / `net_deadline(0)` pairs across `std/postgres`, `std/httpsclient`, `std/httpnet`, `std/kafkanet`, and `std/uds_tls`, plus Go's forgotten `defer cancel()` leak. | Replaces deadlock-prone `mx_lock`/`mx_unlock`, `O(n)` `sem_new`, unrescued `wg_wait` in `std/sync.cm`, ad-hoc request coalescing, and one-consumer `rt_term_signal` (`B-2412`). | Replaces `try_recv` + `yield()` spin loops and multi-spawn `race` wrappers when multiplexing channels against `Context` cancellation or timers. |
| **Explicit non-goals** | Zero `context.WithValue(any, any)` key-value bags; zero heap linked lists; zero PII or domain objects in `Context` (those belong in `ReqScope` DI in `docs/design/CORE_TYPE_SYSTEM_DI_AND_LIFETIMES_SPEC.md`). | Zero OS-thread blocking mutexes; zero GC-dependent weak caches (unlike Go's `sync.Pool`); zero lock poisoning on cancelled holders; zero arbitrary cross-shard `Atomic[T]` before stage `S-A` ([SHARED_STATE_DESIGN.md](SHARED_STATE_DESIGN.md)). | Zero dynamic slice-of-channels reflection (`reflect.Select`); zero priority-ordered arm starvation; zero silent dropping of linear `resource type` values across losing arms (`E0107`). |
| **Removal plan** | Mechanical rewrite of `ctx_timeout` scopes to explicit deadline parameters if cut; zero core grammar impact. | Pure library package `std/syncx/` (+ runtime signal bridge); removable without grammar or MIR changes. | Rewrite `select` sites to `std/syncx` helper combinators + `race`; revert 1 keyword and 3 EBNF rules. |
| **Learning & stdlib layer** | Doctrine **Layer 4**; [STDLIB_LAYERS.md](STDLIB_LAYERS.md) **Layer 1** (`std/ctx`, runtime-backed). Layers 0–3 (`L0.words`..`L3.words`) untouched. | Doctrine **Layer 4**; [STDLIB_LAYERS.md](STDLIB_LAYERS.md) **Layer 2** (`std/syncx`, library patterns). Layers 0–3 untouched. | Doctrine **Layer 4**; [STDLIB_LAYERS.md](STDLIB_LAYERS.md) **Layer 0** (core control-flow + MIR `Suspend` placement `G7`). Layers 0–3 untouched. |

### 1.2 Exact `tools/complexity_ratchet.py` Delta (Base `31a40ea2a`)

| Ratchet Counter (`tools/layers/complexity_counts.tsv`) | Base Value | Hard Cap | Spec Delta | Post-Spec Value | Notes |
|---|---:|---:|---:|---:|---|
| `reserved_keywords` (`prototype/src/parser.rs` `KEYWORDS`) | `30` | `35` | **`+1`** (`"select"`) | **`31`** | Keeps total reserved keywords `<= 32 <= 35` across the v1 design suite. |
| `contextual_words` (`tools/layers/contextual_words.txt`) | `13` | `10` (debt) | **`+0`** | **`13`** | `after` and `default` parse by position at the head of a `SelectArm` only (like `each`/`where` in `examples` rows, `parser.rs` line 150). |
| `directive_words` (`prototype/src/loader.rs` `DIRECTIVES`) | `1` | — | **`+0`** | **`1`** | `import` unchanged. |
| `grammar_productions` (`GRAMMAR.ebnf`) | `127` | — | **`+3`** | **`130`** | Adds `SelectExpr`, `SelectArm`, `SelectRecvBind`. |
| `error_codes` ([ERROR_CODES.md](../spec/ERROR_CODES.md)) | `99` | `120` | **`+1`** (`E1206`) | **`100`** | `E1206` enforces `R-SEL-1` (`select` structural validity); ownership and types reuse `E0107`, `E0118`, `E0119`, `E0301`, `E1401`. |
| `warning_codes` ([ERROR_CODES.md](../spec/ERROR_CODES.md) & lints) | `15` | `40` | **`+1`** (`W1613`) | **`16`** | `W1613` (`ctx_dropped`), promoted to hard error under `--lint-deny` or `[limits] deny_ctx_dropped = true`. |

## 2. Google-Style `Context` Propagation (`std/ctx`) Without Go's 3 Flaws

### 2.1 Eliminating Go's Three Structural Flaws

1. **Zero `context.WithValue(any, any)` heap chains, zero service-locator abuse, zero PII**:
   Go's `context.Context` is an interface backed by heap-allocated linked-list nodes (`valueCtx`, `timerCtx`, `cancelCtx`). Because `WithValue(ctx, key, val)` accepts arbitrary `any` payloads, teams stuff database handles, feature clients, raw JWTs, and user emails into `ctx`, hiding dependencies from type checking and leaking personal data into telemetry.
   - **Caiman rule**: `Context` is an `opaque` (`E0706` outside `std/ctx`) **fixed-size 64-byte POD value** containing eight 64-bit integer slots (`0` pointers, `0` `Str`/`Bytes`, `0` `rt_hdr` reference-count allocation). There is **no** `ctx_with_value` function and **no** dynamic key-value map. Request-scoped domain services, authenticated principals, and database sessions travel explicitly through typed `ReqScope` dependency injection (`docs/design/CORE_TYPE_SYSTEM_DI_AND_LIFETIMES_SPEC.md`). Tenant/principal correlation inside `Context` is restricted to a one-way 64-bit keyed hash (`tenant_principal_hash: Int`), making PII storage in `Context` structurally impossible (`G5`).
2. **Compile-time impossibility of forgotten `defer cancel()` (`E0107`)**:
   In Go, `ctx, cancel := context.WithTimeout(...)` returns a plain closure; omitting `defer cancel()` on one branch leaks child registrations in the parent `cancelCtx` until the parent dies.
   - **Caiman rule**: Narrowing a deadline or creating a cancellable sub-tree yields a linear `resource type DeadlineScope closes CtxErr` or `resource type CancelScope closes CtxErr`. Dropping either without closing or binding via `with sub = ctx_timeout(ctx, 200)? { ... }` fails compilation with **`E0107`** (`R-OWN-7`). Every normal scope exit, `?` propagation, riverflow cancellation, or panic runs `on_unwind(self) deadline 16`, restoring the parent deadline and releasing the runtime cancel slot in `O(1)`.
3. **Eliminating `rt_net.h`'s flat `net_deadline(0)` stale/clobbered deadline hazard**:
   Today `rt_net_deadline(ms)` (`runtime/rt_net.h` lines 10–12) mutates a single riverflow scalar `t->dl_ms_next`. If a helper sets `net_deadline(50)`, reads cached bytes without suspending, and returns early via `?`, `dl_ms_next = 50` lingers and kills the caller's next `tcp_read`. Conversely, calling `net_deadline(0)` on exit erases whatever outer deadline the caller had armed.
   - **Caiman rule**: `rt_task` (`runtime/rt_task.h`) gains an inline 8-deep `(deadline_ns, cancel_tok)` stack (`ctx_stack_inl[8]`, spilling to heap `ctx_stack` only past nesting depth 8). Entering `DeadlineScope` or `CancelScope` pushes `min_nonzero(parent.deadline_ns, now_ns + delta_ns)` onto `rt_tasks[rt_cur]`; exiting or unwinding pops the exact entry by stack token, deterministically restoring the outer deadline across `tcp_*`, `std/postgres`, `std/httpsclient`, `std/uds_tls`, and `select`.

### 2.2 Strict DDD Layer Rule & Signature Discipline

Caiman enforces a clean boundary between pure domain logic and effectful infrastructure ([ARCHITECTURE.md](ARCHITECTURE.md) §6, `R-CTX-4` / `E1504`):

| Architecture Tier | `caiman.toml` `layer` | Effect Clause (`with ...`) | `Context` Rule | Examples |
|---|---:|---|---|---|
| **Pure Domain & Value Algebra** | `layer = 1..2` | Empty (`no effects`) | **Takes NO `Context`**. Domain packages do not list `"ctx"` in `depends`, so `E1502` forbids naming `Context` inside pure domain models. | `std/decimal`, `std/money`, `std/mlscore`, `std/cqrs` pure aggregates, `std/workflow` `decide_step`. |
| **Application, Ports & Adapters** | `layer = 3..5` (and effectful `layer = 2` runtime adapters) | `with Net`, `Disk`, `Suspend`, or `Spawn` (plus `Clock` when checking deadlines) | **Takes `ctx: borrow Context` as its FIRST parameter** (written `ctx: Context` under `// modes: new` once `B-614` read-default POD parameters land). | HTTP/gRPC handlers, `std/postgres` queries, `std/httpsclient` requests, `std/uds_tls` RPCs, `broker/s1` replication I/O, `std/syncx` blocking calls. |

### 2.3 Exact 64-Byte POD Memory & C ABI Layout

`std/ctx/caiman.toml` declares `package = "ctx"`, `layer = 1`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, and `opaque = ["Context", "CancelToken", "TraceCtx", "DeadlineScope", "CancelScope", "DrainHandle"]`.

```caiman
// std/ctx/ctx.cm — 64-byte POD Context (zero heap pointers, zero Classified/PII fields)
struct CancelToken {
    handle: Int, // 0 = immortal background token; else ((gen_u32 << 32) | slot_u32)
}

struct TraceCtx {
    trace_hi: Int,   // Upper 64 bits of 128-bit W3C traceparent trace-id (0 = untraced)
    trace_lo: Int,   // Lower 64 bits of 128-bit W3C traceparent trace-id
    span_id: Int,    // 64-bit W3C parent/current span-id
    apm_packed: Int, // [63..32] apm_ring_slot_u32 | [31..16] sample_ppm_u16 | [15..8] x_caiman_apm_u8 | [7..0] w3c_flags_u8
}

struct Context {
    deadline_ns: Int,           // 0 = unbounded; > 0 = absolute monotonic ns (rt_dl_clock_ns / virtual seeded clock)
    cancel_tok: CancelToken,    // Generational handle into runtime rt_cancel_tab tree
    trace: TraceCtx,            // 32-byte inline W3C traceparent + x-caiman-apm metadata
    tenant_principal_hash: Int, // Keyed 64-bit SipHash-2-4 of (tenant_id, principal_id); 0 = anonymous/system
    scope_epoch: Int,           // [63..48] scope_depth_u16 | [47..0] origin_riverflow_num_u48
}
```

Corresponding C ABI layout in `runtime/rt_task.h` (one cache line on `aarch64` and `x86_64`):

```c
typedef struct rt_trace_pod {
    int64_t trace_hi;
    int64_t trace_lo;
    int64_t span_id;
    int64_t apm_packed;
} rt_trace_pod;

typedef struct rt_ctx_pod {
    int64_t deadline_ns;           /* offset  0..8  */
    int64_t cancel_handle;         /* offset  8..16 */
    rt_trace_pod trace;            /* offset 16..48 */
    int64_t tenant_principal_hash; /* offset 48..56 */
    int64_t scope_epoch;           /* offset 56..64 */
} rt_ctx_pod;
_Static_assert(sizeof(rt_ctx_pod) == 64, "rt_ctx_pod must be exactly 64 bytes (1 cache line)");
```

Passing `ctx: borrow Context` compiles in C to `const rt_ctx_pod* v1` (`1` register, `0` copies, `0` retain/release calls). Constructing or returning `Context` by value copies 64 bytes via four 128-bit NEON/SSE stores (`ldp`/`stp` on ARM64, `movups` on x86_64) with zero heap activity.

### 2.4 Linear `DeadlineScope` / `CancelScope` & `rt_task` Stack Integration

```caiman
enum CtxErr {
    DeadlineExceeded,
    Cancelled,
    InvalidTimeout,
    CancelTableFull,
}
impl Error for CtxErr { code: "E_CTX", retryable: true, personal: false }

resource type DeadlineScope closes CtxErr {
    child_ctx: Context,
    stack_serial: Int,
    owned_cancel_handle: Int,
    on_unwind(self) deadline 16 {
        let DeadlineScope { child_ctx, stack_serial, owned_cancel_handle } = self;
        discard child_ctx;
        __rt_ctx_scope_exit(stack_serial, owned_cancel_handle);
    }
}

resource type CancelScope closes CtxErr {
    child_ctx: Context,
    stack_serial: Int,
    owned_cancel_handle: Int,
    on_unwind(self) deadline 16 {
        let CancelScope { child_ctx, stack_serial, owned_cancel_handle } = self;
        discard child_ctx;
        __rt_ctx_scope_exit(stack_serial, owned_cancel_handle);
    }
}
```

Exact public surface of `std/ctx` (all `Result[E, T]` error-first per [FAILURE_MODEL.md](FAILURE_MODEL.md) rule 1):

```caiman
// Root & audited detachment
pub fn ctx_background(): Context;
pub fn ctx_detach(parent: borrow Context, reason: Str): Context;

// Scoped deadline narrowing & cancellation trees (must be consumed or bound in `with`; else E0107)
pub fn ctx_timeout(parent: borrow Context, timeout_ms: Int): Result[CtxErr, DeadlineScope] with Clock;
pub fn ctx_deadline_at(parent: borrow Context, abs_deadline_ns: Int): Result[CtxErr, DeadlineScope] with Clock;
pub fn ctx_with_cancel(parent: borrow Context): Result[CtxErr, CancelScope];

// Scope accessors, explicit trigger, and closers
pub fn scope_ctx(s: borrow DeadlineScope): Context;
pub fn cancel_scope_ctx(s: borrow CancelScope): Context;
pub fn cancel_scope_trigger(s: borrow CancelScope);
pub fn deadline_scope_close(own s: DeadlineScope): Result[CtxErr, Unit];
pub fn cancel_scope_close(own s: CancelScope): Result[CtxErr, Unit];

// Non-suspending queries & W3C / x-caiman-apm metadata projections
pub fn ctx_check(ctx: borrow Context): Result[CtxErr, Unit] with Clock;
pub fn ctx_is_done(ctx: borrow Context): Bool with Clock;
pub fn ctx_remaining_ms(ctx: borrow Context): Option[Int] with Clock;
pub fn ctx_deadline_ns(ctx: borrow Context): Int;
pub fn ctx_tenant_hash(ctx: borrow Context): Int;
pub fn ctx_trace(ctx: borrow Context): TraceCtx;
pub fn ctx_with_trace(parent: borrow Context, trace: TraceCtx, tenant_hash: Int): Context;
pub fn ctx_with_child_span(parent: borrow Context, new_span_id: Int): Context;
pub fn ctx_parse_headers(parent: borrow Context, traceparent: borrow Bytes, x_caiman_apm: borrow Bytes, tenant_hash: Int): Context;
pub fn ctx_format_traceparent(ctx: borrow Context, out: var Bytes): Bool;
pub fn ctx_format_x_caiman_apm(ctx: borrow Context, out: var Bytes): Bool;
```

#### Runtime Stack & Generational Cancel Tree (`runtime/rt_task.h`, `runtime/rt_reactor.h`, `runtime/rt_net.h`)

1. **`rt_task` Scoped Context Stack**:
   ```c
   typedef struct rt_ctx_frame {
       uint64_t deadline_ns;   /* 0 = none; monotonic ns */
       int64_t  cancel_handle; /* 0 = none; ((gen << 32) | slot) */
       int64_t  serial;        /* matches DeadlineScope.stack_serial for out-of-order move safety */
   } rt_ctx_frame;
   ```
   Each `rt_task` embeds `rt_ctx_frame ctx_inl[8]; rt_ctx_frame* ctx_stk; int ctx_depth; int ctx_cap; int cancel_woke;` (`0` heap allocations for nesting `<= 8`).
   - **Narrowing invariant**: `ctx_timeout(parent, timeout_ms)` rejects `timeout_ms < 0` with `Err(CtxErr::InvalidTimeout)`, clamps `timeout_ms` to `RT_NET_DEADLINE_MAX_MS` (`10^12 ms`), computes `cand_ns = rt_dl_clock_ns() + (uint64_t)timeout_ms * 1000000ull`, sets `child_dl = (parent->deadline_ns > 0 && parent->deadline_ns < cand_ns) ? parent->deadline_ns : cand_ns`, allocates a child slot in `rt_cancel_tab` parented to `parent->cancel_tok` (only when `CancelScope` is requested; `DeadlineScope` without child cancel reuses `parent->cancel_tok` directly with **`0` table slot allocations**!), and pushes `(child_dl, child_cancel, ++rt_ctx_serial)` onto `rt_tasks[rt_cur]`.
   - **Unified reactor deadline & cancel wakeup**: When `rt_suspend_fd(fd, write)` or `rt_suspend_uring(fd, slot)` parks `rt_cur` in `ST_WFD`:
     - Effective deadline is `eff_ns = min_nonzero(legacy_dl_ms_next_ns, top_ctx_deadline_ns)`. If `eff_ns > 0`, `t->wait_deadline_ns = eff_ns` is pushed into the existing 4-ary `rt_dl_heap` (`rt_dl_heap_push(rt_cur)`).
     - If `top_ctx_cancel_handle != 0`, `rt_cur` links an inline `rt_cancel_waiter` node (`t->cwait_node`) onto `rt_cancel_tab[slot]`. If that `CancelToken` (or any ancestor in `rt_cancel_tab`) fires while `t` is parked in `ST_WFD`, `rt_cancel_fire` calls `rt_wfd_detach(tid)`, closes any pending `connect` fd (`t->pend_plus1`), sets `t->cancel_woke = 1`, and enqueues `tid` (`RT_OS_SET_ECANCELED()`, mapped to `IoError::Cancelled` / `CtxErr::Cancelled`, distinct from `ETIMEDOUT`!).
     - Popping `__rt_ctx_scope_exit(serial, owned_cancel_handle)` removes the matching frame from `ctx_stk`, fires and reclaims `owned_cancel_handle` (cascading to any unclosed descendant tokens in `O(subtree)`), and restores the outer `top_ctx_deadline_ns` untouched!
   - **Cross-riverflow propagation**: At `spawn f(child_ctx, ...)`, `rt_spawn` seeds the child riverflow's `ctx_inl[0]` from the top frame (or explicit `Context` argument), so spawned children inherit the narrowed deadline and `CancelToken` without ever mutating the parent riverflow's stack.

### 2.5 Compiler Advisor & Lint Rule `ctx_dropped` (`W1613`) and `--audit` Evidence

To prevent developers or AI coding agents from silently dropping caller deadlines and trace lineage by passing `ctx_background()` mid-call-chain:

- **Rule `R-CTX-DROP-1` (`W1613`)** in `prototype/src/lint_cli.rs` (invoked during `caiman-proto` check and `--advise`):
  Let `f` be any function (or trait `impl` method) that declares at least one parameter `p` of type `Context`, `borrow Context`, `DeadlineScope`, `borrow DeadlineScope`, `CancelScope`, or `borrow CancelScope`:
  1. **Direct background forgery**: Calling `ctx_background()` anywhere inside `f` emits `W1613`:
     ```text
     warning[W1613]: `ctx_background()` inside `fetch_profile` drops caller `ctx` (deadline, cancellation, and trace lineage) at line 42
     help: forward `ctx` (or narrow it with `with sub = ctx_timeout(ctx, ms)?`), or call `ctx_detach(ctx, "reason")` for audited out-of-band work
     ```
  2. **Unused `Context` across effectful calls**: If `f` performs any effect in `{Net, Disk, Suspend, Spawn}` and never reads `p` (neither forwards `p` to a callee, passes `p` to `ctx_timeout`/`ctx_with_cancel`/`ctx_check`/`ctx_detach`, nor awaits `ctx_done(p)` in `select`), `W1613` flags the dropped `p` parameter at `f`'s signature line.
- **Promotion & Suppression**:
  - Promoted to a hard compile error (`exit 1`) by `--lint-deny`, `caiman.toml` `[limits] strict = true`, or `[limits] deny_ctx_dropped = true`.
  - No `// allow: ctx_dropped` comment escape is permitted; legitimate fire-and-forget outbox/audit/cleanup work **must** call `ctx_detach(ctx, "reason")` (`reason` must be a non-empty string literal, else `E1401`), which preserves `trace` (`traceparent` + `x-caiman-apm`) and `tenant_principal_hash` while clearing `deadline_ns` and `cancel_tok`.
- **Audit Integration (`caiman-proto --audit` & `--audit --diff`, [LANG_AUDIT.md](../spec/LANG_AUDIT.md))**:
  Every `ctx_detach(ctx, "...")` call emits an audit row `sensitive <pkg> <fn> kind=ctx-detach reason="..."` and counts as a trust-boundary widening in `caiman-proto --audit --diff --fail-on-widening` whenever a new detach site is added.

## 3. Zero-GC Concurrency & Synchronization Arsenal (`std/syncx`, Layer 2)

### 3.1 Audit of Legacy `std/sync.cm`: Why Bare-Channel Locks Deadlock

Inspection of `std/sync.cm` (lines 110–189) reveals four structural defects when used in production services:

| Legacy Helper (`std/sync.cm`) | Implementation Today | Failure Under `?`, Cancellation, or High Scale | `std/syncx` Replacement |
|---|---|---|---|
| `mx_new` / `mx_lock` / `mx_unlock` | `Channel[Int]` (`cap = 1, Block`) pre-filled with `1`; `recv` locks, `send` unlocks. | (1) Early `?` return, panic, or riverflow cancellation between `mx_lock` and `mx_unlock` loses the token and **deadlocks all waiters forever**. (2) Protects zero data (`B-209`). (3) Extra `mx_unlock` blocks forever on full `Block` channel. | `Mutex[T]` + linear `resource type MutexGuard[T]` (`on_unwind` always unlocks and restores `T`; `E0107` prevents forgotten unlock; `E0102` prevents double unlock). |
| `sem_new(n)` / `sem_acquire` / `sem_release` | `Channel[Int]` (`cap = n, Block`) pre-filled by a `while i < n` loop of `n` `send` calls. | (1) `O(n)` startup allocations/copies for large `n` (e.g., `10,000` connection permits). (2) Leaks permits permanently on `?` or cancellation. (3) Cannot acquire `k > 1` weighted permits atomically without lock-order deadlock. | `Semaphore` (`O(1)` counter + FIFO waiter queue) + linear `resource type SemaphorePermit` (`on_unwind` returns `count` permits). |
| `wg_new(n)` / `wg_done` / `wg_wait(w, n)` | `Channel[Int]` (`cap = n, Block`); `wg_wait` loops `n` times calling `recv(w)`. | (1) Caller must know static `n` before creating `w`. (2) Only one riverflow can call `wg_wait`. (3) Any worker exiting via `?`, panic, or cancel before `wg_done` hangs `wg_wait` forever. | `WaitGroup` (dynamic counter, multi-waiter broadcast wake) + linear `resource type WgWorker` (`on_unwind` auto-decrements counter). |
| Ad-hoc `Channel[T]` request/reply & pools | Per-call `channel(1, Block)` allocation; manual `PgConn` / `Bytes` return calls. | Allocates a `rt_chan` + ring buffer per RPC; dropped sender hangs receiver forever; forgotten buffer/connection return leaks capacity under load spikes. | `Oneshot[T]` (0-ring-buffer cell, move-consumed `OneshotTx`, `on_unwind -> Err(RecvClosed)`) and `Pool[T]` / `BufferPool` (`resource type Lease[T]` `O(1)` LIFO return or broken-handle eviction). |

Legacy `std/sync.cm` channel stream helpers (`ch_int_*`, `ch_bytes_*`) remain intact for backward compatibility; `mx_*`, `sem_*`, and `wg_*` are marked deprecated in favor of `std/syncx` (`std/syncx/caiman.toml`: `package = "syncx"`, `layer = 2`, `depends = ["std", "ctx"]`, `shared = ["std", "ctx"]`, `0` `@foreign` calls, `0` tracing GC).

### 3.2 Unified Error Model (`std/syncx/types.cm`)

```caiman
enum SyncxErr {
    DeadlineExceeded,
    Cancelled,
    Closed,
    RecvClosed,
    Lagged(Int),      // Broadcast subscriber fell behind by N overwritten ring messages
    LeaderAborted,    // Singleflight leader cancelled or panicked before completing
    Full,
    PoolExhausted,
    InvalidConfig,
    AlreadyResolved,
}
impl Error for SyncxErr { code: "E_SYNCX", retryable: true, personal: false }

impl Convert[CtxErr, SyncxErr] for CtxErr {
    fn convert(self): SyncxErr {
        match self {
            CtxErr::DeadlineExceeded => SyncxErr::DeadlineExceeded,
            CtxErr::Cancelled => SyncxErr::Cancelled,
            CtxErr::InvalidTimeout => SyncxErr::InvalidConfig,
            CtxErr::CancelTableFull => SyncxErr::Full,
        }
    }
}
```

### 3.3 `Oneshot[T]`, `Broadcast[T]`, and `Pool[T]` / `BufferPool`

#### 3.3.1 `Oneshot[T]` (Zero-Ring-Buffer Single-Shot Reply Channel)

`Oneshot[T]` (`T: Send`) replaces per-RPC `channel(1, Block)` with a fixed freelist-pooled 48-byte runtime cell (`state: uint8_t` in `{EMPTY=0, FILLED=1, TX_DROPPED=2, RX_DROPPED=3}`, `holds: uint8_t`, `waiter_rf: int32_t`, inline/boxed `T` slot, and `void (*drop)(void*)`):

```caiman
// Opaque in std/syncx/caiman.toml; OneshotTx is linear so forgetting to reply runs on_unwind!
resource type OneshotTx[T] closes SyncxErr {
    cell_id: Int,
    on_unwind(self) deadline 16 {
        let OneshotTx { cell_id } = self;
        __rt_oneshot_tx_abort(cell_id); // Sets TX_DROPPED, wakes waiter -> Err(SyncxErr::RecvClosed)
    }
}
resource type OneshotRx[T] closes SyncxErr {
    cell_id: Int,
    on_unwind(self) deadline 16 {
        let OneshotRx { cell_id } = self;
        __rt_oneshot_rx_drop(cell_id); // Sets RX_DROPPED, drops buffered T if already FILLED
    }
}
struct OneshotPair[T] { tx: OneshotTx[T], rx: OneshotRx[T] }

pub fn oneshot_new[T](): OneshotPair[T];
pub fn oneshot_send[T](own tx: OneshotTx[T], own val: T): Result[SyncxErr, Unit];
pub fn oneshot_recv[T](ctx: borrow Context, own rx: OneshotRx[T]): Result[SyncxErr, T] with Suspend, Clock;
pub fn oneshot_try_recv[T](rx: var OneshotRx[T]): Result[SyncxErr, Option[T]];
```

- **Compile-time double-send prevention (`E0102`)**: `oneshot_send` takes `own tx: OneshotTx[T]`, consuming `tx` by move. Any second `oneshot_send(tx, ...)` fails compilation with `E0102`.
- **Zero hung receivers**: If the producer riverflow panics, exits early via `?`, or is cancelled before calling `oneshot_send`, `OneshotTx::on_unwind` transitions the cell to `TX_DROPPED` and wakes the waiting receiver with `Err(SyncxErr::RecvClosed)`.

#### 3.3.2 `Broadcast[T]` (Bounded 1-to-N Ring Fan-Out with `Lagged(skipped)`)

`Broadcast[T]` (`T` counted immutable `Send`, checked via `R-OWN-10` / `R-SND-1`) fans events out from 1+ publishers to `N` subscribers over a single power-of-two ring (`cap` in `[2, 65_536]`) without per-subscriber queues:

```caiman
pub fn broadcast_new[T](capacity: Int): Result[SyncxErr, BroadcastTx[T]];
pub fn broadcast_subscribe[T](tx: borrow BroadcastTx[T]): BroadcastRx[T];
pub fn broadcast_send[T](tx: borrow BroadcastTx[T], val: T): Result[SyncxErr, Int];
pub fn broadcast_close[T](own tx: BroadcastTx[T]);
pub fn broadcast_recv[T](ctx: borrow Context, rx: var BroadcastRx[T]): Result[SyncxErr, T] with Suspend, Clock;
pub fn broadcast_try_recv[T](rx: var BroadcastRx[T]): Result[SyncxErr, Option[T]];
```

- Each ring slot holds `(seq: Int, val: T)`. Each `BroadcastRx[T]` stores only `(ring_id: Int, next_seq: Int)` (`16 bytes`).
- When a slow subscriber calls `broadcast_recv` and `rx.next_seq < head_seq - cap`, `skipped = (head_seq - cap) - rx.next_seq` messages were overwritten: `rx.next_seq` advances to `head_seq - cap` and the call returns `Err(SyncxErr::Lagged(skipped))` so the subscriber can resync from a snapshot (matching [STD_SSE.md](../spec/STD_SSE.md) slow-consumer discipline) while fast subscribers never stall.

#### 3.3.3 `Pool[T]` and `BufferPool` (Deterministic Zero-GC Linear Leases)

Unlike Go's `sync.Pool`—which silently discards pooled entries on every garbage-collection cycle and therefore cannot manage stateful connections or guarantee p99 allocation stability—`Pool[T]` and `BufferPool` hand out linear `resource type` leases backed by a bounded LIFO hot stack (`max_size` in `[1, 65_536]`):

```caiman
resource type Lease[T] closes SyncxErr {
    pool_id: Int,
    item: Option[T],
    clean_on_unwind: Bool, // true for stateless workspaces; false for wire sockets (evicts if unwound mid-IO!)
    on_unwind(self) deadline 16 {
        let Lease { pool_id, item, clean_on_unwind } = self;
        __syncx_pool_unwind_item(pool_id, item, clean_on_unwind);
    }
}

enum PoolAcquire[T] {
    Ready(Lease[T]),
    NeedInit(PoolInitTicket[T]), // Returned when idle stack is empty and total_live < max_size
}

resource type BufLease closes SyncxErr {
    pool_id: Int,
    buf: Bytes,
    max_keep_cap: Int,
    on_unwind(self) deadline 16 {
        let BufLease { pool_id, buf, max_keep_cap } = self;
        __syncx_bufpool_return(pool_id, buf, max_keep_cap);
    }
}

// Generic resource/workspace pool (PgConn, MlnnWorkspace, TLS loopbacks)
pub fn pool_new[T](max_size: Int, idle_ttl_ms: Int, clean_on_unwind: Bool): Result[SyncxErr, Pool[T]];
pub fn pool_acquire[T](ctx: borrow Context, p: borrow Pool[T]): Result[SyncxErr, PoolAcquire[T]] with Suspend, Clock;
pub fn pool_init_commit[T](own ticket: PoolInitTicket[T], own item: T): Lease[T];
pub fn lease_get[T](l: borrow Lease[T]): borrow[l] T;
pub fn lease_return[T](own l: Lease[T]);              // O(1) LIFO push + wake 1 waiter
pub fn lease_evict_broken[T](own l: Lease[T]): T;     // Extracts broken handle for close(), frees capacity slot

// Zero-alloc Bytes scratch pool (clears length to 0; drops buffers whose cap grew past max_keep_cap)
pub fn bufpool_new(max_buffers: Int, default_cap: Int, max_keep_cap: Int): Result[SyncxErr, BufferPool];
pub fn bufpool_acquire(ctx: borrow Context, bp: borrow BufferPool): Result[SyncxErr, BufLease] with Suspend, Clock;
pub fn bufpool_try_acquire(bp: borrow BufferPool): Result[SyncxErr, BufLease];
pub fn buflease_return(own bl: BufLease);
```

- **Wire-handle safety on cancellation**: For `Pool[PgConn]` (`clean_on_unwind = false`), if a riverflow is cancelled mid-query while holding `Lease[PgConn]`, the socket stream may contain unread Postgres `DataRow` frames. `Lease::on_unwind` automatically **evicts and closes** the tainted `PgConn` and decrements `total_live` (`O(1)` permit release) instead of returning a half-read socket to the pool! Only explicit `lease_return(own l)` after `ReadyForQuery` (`'Z'`) recycles the connection. For stateless `BufferPool` and `MlnnWorkspace` (`clean_on_unwind = true`), `on_unwind` resets `bytes_clear` / zero-scrubs scratch headers and returns the slab to the LIFO hot stack in `O(1)` with `0` allocations.

### 3.4 `Singleflight[K, V, E]` (Anti-Cache-Stampede Coalescing)

`Singleflight[K, V, E]` (`V` and `E` counted immutable `Send`) coalesces concurrent lookups for the same key `K` (`Int` or `Bytes`/`Str` slice) over an inline **SwissTable v2** hash index (matching [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md) §3 `gcra.cm`: `56 B` header + `CTRL`/`IDX`/`ENT` arrays, `0` steady-state allocations on probe) paired with a pre-sized flight-slot pool (`max_flights` power of two in `[4, 65_536]`):

```caiman
resource type SfLeader[V, E] closes SyncxErr {
    sf_id: Int,
    slot_id: Int,
    epoch: Int,
    on_unwind(self) deadline 32 {
        let SfLeader { sf_id, slot_id, epoch } = self;
        // Unlinks (key, slot_id) if still current epoch & !forgotten, and fans out
        // Err(SyncxErr::LeaderAborted) to every attached waiter OneshotTx!
        __syncx_sf_leader_abort(sf_id, slot_id, epoch);
    }
}

enum SfOutcome[V, E] {
    Lead(SfLeader[V, E]),         // Caller is the single leader and must compute Result[E, V]
    Shared(Result[E, V], Int),    // Coalesced waiter received shared Result[E, V] (with total sharers count)
}

pub fn singleflight_new[V, E](max_flights: Int, key_width: Int): Result[SyncxErr, Singleflight[V, E]];
pub fn sf_enter_int[V, E](ctx: borrow Context, sf: borrow Singleflight[V, E], key: Int): Result[SyncxErr, SfOutcome[V, E]] with Suspend, Clock;
pub fn sf_enter_slice[V, E](ctx: borrow Context, sf: borrow Singleflight[V, E], key: borrow Bytes): Result[SyncxErr, SfOutcome[V, E]] with Suspend, Clock;
pub fn sf_complete[V, E](own leader: SfLeader[V, E], res: Result[E, V]);
pub fn sf_forget_int[V, E](sf: borrow Singleflight[V, E], key: Int): Bool;
pub fn sf_forget_slice[V, E](sf: borrow Singleflight[V, E], key: borrow Bytes): Bool;
```

Three production failure modes solved by design:

1. **Per-waiter `Context` deadline withdrawal**: Each non-leader caller entering `sf_enter_*` registers a `OneshotTx` on the flight slot's waiter list and blocks in `select` across `(oneshot_rx, ctx_done(ctx))`. If an impatient caller with a `40 ms` SLA times out while the leader's cold DB query takes `150 ms`, that waiter's `OneshotRx` drops cleanly (`RX_DROPPED`) and `sf_enter_*` returns `Err(SyncxErr::DeadlineExceeded)` immediately—**without cancelling the leader** or disturbing sibling waiters with `300 ms` SLAs.
2. **`sf_forget_*` invalidation during in-flight mutation**: Calling `sf_forget_int(sf, key)` marks the active flight slot `forgotten = true` and backward-shift deletes `key` from SwissTable v2 immediately (`0` allocs). Waiters already attached to the old epoch receive the old flight's result, while the next caller arriving 1 microsecond later misses the table and launches a fresh `SfLeader` epoch.
3. **Leader panic/cancel rescue (`LeaderAborted`)**: In Go's `x/sync/singleflight`, a `runtime.Goexit()` or unhandled panic inside the leader function can wedge waiters or require complex `recover()` re-panicking across goroutines. In Caiman, if the leader riverflow is cancelled, panics, or returns early via `?` before calling `sf_complete(own leader, res)`, `SfLeader::on_unwind` unlinks the key (if `slot.epoch == epoch && !slot.forgotten`) and resolves every live waiter's `OneshotTx` with `Err(SyncxErr::LeaderAborted)`.

### 3.5 `ErrGroup` (Structured Bounded Fan-Out with Sibling Cancellation)

`ErrGroup[E]` (`E` counted `Send`, `impl Error for E`) implements structured concurrency (`G3`, `G7`) with optional concurrency bounding (`with_limit`):

```caiman
resource type EgWorker[E] closes SyncxErr {
    eg_id: Int,
    on_unwind(self) deadline 16 {
        let EgWorker { eg_id } = self;
        // Releases concurrency permit, marks sibling aborted if not closed via eg_worker_ok/fail,
        // triggers group CancelToken, and decrements active count.
        __syncx_eg_worker_unwind(eg_id);
    }
}

resource type ErrGroup[E] closes SyncxErr {
    eg_id: Int,
    on_unwind(self) deadline 64 {
        let ErrGroup { eg_id } = self;
        __syncx_eg_cancel_and_drain(eg_id); // Cancels group CancelToken and waits for active == 0
    }
}

pub fn errgroup_new[E](parent_ctx: borrow Context): Result[SyncxErr, ErrGroup[E]];
pub fn errgroup_with_limit[E](parent_ctx: borrow Context, max_concurrency: Int): Result[SyncxErr, ErrGroup[E]];
pub fn errgroup_ctx[E](eg: borrow ErrGroup[E]): Context;
pub fn errgroup_checkout[E](eg: borrow ErrGroup[E]): Result[SyncxErr, EgWorker[E]] with Suspend, Clock;
pub fn eg_worker_attach[E](eg: borrow ErrGroup[E], handle_id: Int);
pub fn eg_worker_ok[E](own w: EgWorker[E]);
pub fn eg_worker_fail[E](own w: EgWorker[E], err: E);
pub fn errgroup_wait[E](own eg: ErrGroup[E]): Result[E, Unit] with Suspend;
```

- **Lifecycle invariant**: `errgroup_checkout` acquires a permit from the group's internal `Semaphore(max_concurrency)` *before* spawning (returning `Err(SyncxErr::Cancelled)` immediately if an earlier sibling already failed!) and hands the linear `EgWorker[E]` to the spawned riverflow. On the **first** `eg_worker_fail(own w, err)` (or unhandled worker panic/cancel in `EgWorker::on_unwind`), the group latches `first_err = Some(err)` and fires its child `CancelToken`, waking all sibling riverflows out of `select`, channel waits, and socket I/O. `errgroup_wait` suspends in `ST_WALL` until `active_workers == 0`—guaranteeing every losing sibling's `on_unwind` cleanup has finished before `Err(first_err)` returns to the caller.

### 3.6 `Mutex[T]`, `Watch[T]` / `RwSnapshot[T]`, `Semaphore`, `WaitGroup`, `Once` / `OnceCell[T]`, `Barrier`, `Latch`, `Notify`

```caiman
// 1. Data-carrying linear Mutex[T] (T: Send, unique or counted; 0 data races, 0 unlock leaks)
resource type MutexGuard[T] closes SyncxErr {
    mx_id: Int,
    val: T,
    on_unwind(self) deadline 16 {
        let MutexGuard { mx_id, val } = self;
        __syncx_mx_unlock_put(mx_id, val); // Moves T back into vault and wakes head FIFO waiter
    }
}
pub fn mutex_new[T](own init: T): Mutex[T];
pub fn mutex_lock[T](ctx: borrow Context, m: borrow Mutex[T]): Result[SyncxErr, MutexGuard[T]] with Suspend, Clock;
pub fn mutex_try_lock[T](m: borrow Mutex[T]): Option[MutexGuard[T]];
pub fn mutex_get[T](g: borrow MutexGuard[T]): borrow[g] T;
pub fn mutex_replace[T](g: var MutexGuard[T], own next: T): T;
pub fn mutex_unlock[T](own g: MutexGuard[T]);

// 2. Watch[T] & RwSnapshot[T] (T: counted immutable Send; 0-lock O(1) reader for Config/JWKS/Flags across 20k riverflows)
pub fn watch_new[T](init: T): WatchPair[T]; // struct WatchPair[T] { tx: WatchTx[T], rx: WatchRx[T] }; WatchTx is unique!
pub fn watch_publish[T](tx: var WatchTx[T], next: T);
pub fn watch_get[T](rx: borrow WatchRx[T]): T;              // Pure O(1) load + rt_retain (0 locks, 0 Suspend, 0 allocs!)
pub fn watch_version[T](rx: borrow WatchRx[T]): Int;
pub fn watch_has_changed[T](rx: borrow WatchRx[T]): Bool;
pub fn watch_changed[T](ctx: borrow Context, rx: var WatchRx[T]): Result[SyncxErr, T] with Suspend, Clock;
pub fn watch_as_snapshot[T](rx: borrow WatchRx[T]): RwSnapshot[T];
pub fn rwsnap_load[T](s: borrow RwSnapshot[T]): T;          // Read-only O(1) ArcSwap-equivalent projection

// 3. O(1)-counter Semaphore + linear SemaphorePermit
resource type SemaphorePermit closes SyncxErr {
    sem_id: Int,
    count: Int,
    on_unwind(self) deadline 16 {
        let SemaphorePermit { sem_id, count } = self;
        __syncx_sem_release(sem_id, count);
    }
}
pub fn sem_new_cap(permits: Int): Result[SyncxErr, Semaphore];
pub fn sem_acquire_n(ctx: borrow Context, s: borrow Semaphore, n: Int): Result[SyncxErr, SemaphorePermit] with Suspend, Clock;
pub fn sem_try_acquire_n(s: borrow Semaphore, n: Int): Option[SemaphorePermit];
pub fn sem_release_permit(own p: SemaphorePermit);
pub fn sem_available(s: borrow Semaphore): Int;

// 4. Dynamic WaitGroup + linear WgWorker
resource type WgWorker closes SyncxErr {
    wg_id: Int,
    on_unwind(self) deadline 16 {
        let WgWorker { wg_id } = self;
        __syncx_wg_done(wg_id);
    }
}
pub fn wg_create(): WaitGroup;
pub fn wg_worker(wg: borrow WaitGroup): WgWorker;
pub fn wg_worker_done(own w: WgWorker);
pub fn wg_await(ctx: borrow Context, wg: borrow WaitGroup): Result[SyncxErr, Unit] with Suspend, Clock;

// 5. Once & Non-Poisoning OnceCell[T] (retries cleanly if initializer returns Err or cancels)
resource type OnceTicket[T] closes SyncxErr {
    oc_id: Int,
    on_unwind(self) deadline 16 {
        let OnceTicket { oc_id } = self;
        __syncx_once_abort(oc_id); // Resets Initializing -> Uninit and wakes next queued contender!
    }
}
enum OnceAcquire[T] { Ready(T), Init(OnceTicket[T]) }
pub fn once_cell_new[T](): OnceCell[T];
pub fn once_cell_peek[T](oc: borrow OnceCell[T]): Option[T];
pub fn once_cell_acquire[T](ctx: borrow Context, oc: borrow OnceCell[T]): Result[SyncxErr, OnceAcquire[T]] with Suspend, Clock;
pub fn once_cell_commit[T](own ticket: OnceTicket[T], val: T): T;
pub fn once_cell_abort[T](own ticket: OnceTicket[T]);       // Explicit rollback when init_fn returns Err(e)

// 6. Cyclic Barrier, monotonic Latch, and lost-wakeup-free Notify
pub fn barrier_new(parties: Int): Result[SyncxErr, Barrier];
pub fn barrier_wait(ctx: borrow Context, b: borrow Barrier): Result[SyncxErr, Bool] with Suspend, Clock;
pub fn latch_new(count: Int): Result[SyncxErr, Latch];
pub fn latch_count_down(l: borrow Latch);
pub fn latch_wait(ctx: borrow Context, l: borrow Latch): Result[SyncxErr, Unit] with Suspend, Clock;
pub fn notify_new(): Notify;
pub fn notify_one(n: borrow Notify); // Stores 1 buffered permit when waiter list is empty (0 lost wakeups)
pub fn notify_all(n: borrow Notify); // Advances generation epoch, waking all current waiters
pub fn notify_wait(ctx: borrow Context, n: borrow Notify): Result[SyncxErr, Unit] with Suspend, Clock;
```

- **Shard-readiness of `Watch[T]` / `RwSnapshot[T]`**: At `N = 1` OS thread (v1 baseline, [SHARED_STATE_DESIGN.md](SHARED_STATE_DESIGN.md) §1), `watch_get` is a non-atomic pointer load + `rt_retain` (`~4` instructions). When shard stage `S-A` lands (`N > 1` OS threads), `watch_publish` and `watch_get` switch transparently to the `G4`/`G5` release-store / acquire-load + quiescent-epoch reclamation protocol specified in [SHARED_STATE_DESIGN.md](SHARED_STATE_DESIGN.md) §4 without changing a single line of user `.cm` code.

### 3.7 Graceful `SIGTERM` / `SIGINT` Pod Drain (`B-2395`, Extending `B-2412`)

Today `rt_term_signal_with_drain` (`runtime/rt_main.h` lines 297–305, `B-2412`) watches only `SIGTERM` and pushes `15` into a 1-slot `Channel[Int]`, allowing only **one** consumer to notice shutdown. For Kubernetes HPA rolling deploys (`preStop` + `SIGTERM` or local `SIGINT`), every listener, health probe (`/readyz`), worker loop, and outbox flusher must observe the drain transition simultaneously.

#### OS Reactor Bridge & State Machine (`runtime/rt_reactor.h`, `runtime/rt_main.h`, `std/ctx`)

1. **Non-polling OS signal descriptor (`rt_term_fd`)**:
   - **Linux (`aarch64-linux-gnu`, `x86_64-linux-gnu`)**: `signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC)` covering `SIGTERM` and `SIGINT` (fallback: async-signal-safe `pipe2(O_NONBLOCK | O_CLOEXEC)` self-pipe writing 1 byte `(uint8_t)sig`).
   - **macOS (`aarch64-macos`)**: `kqueue` `EVFILT_SIGNAL` filters for `SIGTERM` and `SIGINT` registered directly on `rt_ep_fd` (with async-signal-safe self-pipe fallback when `CAIMAN_EPOLL=0`, preserving lane 461's scheduler-thread signal routing so `test_sigterm_lsan` LeakSanitizer checks remain intact).
   - **Windows (`x86_64-windows-gnu`, Tier 2)**: `SetConsoleCtrlHandler` writing to a non-blocking loopback socket watched by the reactor.
   - **Seeded simulator (`--seed` / `CAIMAN_SEED`)**: `sim_schedule_signal(sig: DrainSignal, at_tick: Int)` triggers the exact same transition deterministically at `rt_sim_tick == at_tick` with zero OS signals.

2. **Two-Phase Drain Lifecycle (`Running -> Draining(sig, deadline_ns) -> Stopped(sig)`)**:

```caiman
enum DrainSignal { SigTerm, SigInt, Programmatic }

enum DrainState {
    Running,
    Draining(DrainSignal, Int), // (signal, abs_deadline_ns): stop accepts, finish in-flight work
    Stopped(DrainSignal),       // Grace budget elapsed: root inflight CancelToken fired
}

pub fn drain_install(grace_ms: Int): Result[CtxErr, DrainHandle] with Clock;
pub fn drain_state_watch(dh: borrow DrainHandle): WatchRx[DrainState];
pub fn drain_accept_ctx(dh: borrow DrainHandle): Context;   // Cancelled immediately at Running -> Draining!
pub fn drain_inflight_ctx(dh: borrow DrainHandle): Context; // Cancelled at Draining -> Stopped (deadline_ns)!
pub fn drain_trigger(dh: borrow DrainHandle, grace_ms: Int) with Clock;
```

- **At `t = 0` (`SIGTERM` or `SIGINT` consumed by `rt_term_on_ready`)**:
  1. Computes `deadline_ns = rt_dl_clock_ns() + (uint64_t)grace_ms * 1000000ull` (default `grace_ms = 25000`, leaving `5 s` cushion inside a `30 s` Kubernetes `terminationGracePeriodSeconds`; OS hard guard armed at `grace_ms + 1000`).
  2. Publishes `DrainState::Draining(sig, deadline_ns)` into the runtime `Watch[DrainState]` cell (`O(1)` read by `/readyz` health handlers to immediately return `HTTP 503`).
  3. Fires `accept_cancel_tok` immediately—waking `tcp_accept`, `uds_accept_mtls_h2`, and consumer fetch loops out of `ST_WFD` / `select` so **zero new requests are accepted**.
  4. Arms an internal deadline timer at `deadline_ns` in the 4-ary `rt_dl_heap` while leaving `inflight_cancel_tok` **alive** so in-flight `PgTx` commits and HTTP responses complete cleanly.
- **At `t = deadline_ns` (if process has not already exited cleanly with `active_requests == 0`)**:
  1. Publishes `DrainState::Stopped(sig)` and fires `inflight_cancel_tok`, forcing any hung in-flight riverflows to unwind (`PgTx::on_unwind` rollback, TLS shutdown, file sync) within the remaining `1,000 ms` window before `rt_on_drain_guard` exits.

## 4. Language-Level Typed `select` Multi-Channel + `Context` Multiplexer

### 4.1 Surface Grammar (`GRAMMAR.ebnf`, `+1` Reserved Keyword, `+0` Contextual Words)

`"select"` is added to `KEYWORDS` in `prototype/src/parser.rs` (`30 -> 31 <= 35`). Three productions are added to `GRAMMAR.ebnf` (and `BlockLike` adds `| SelectExpr`):

```ebnf
SelectExpr     = "select" , "{" , SelectArm , { "," , SelectArm } , [ "," ] , "}" ;
SelectArm      = ( SelectRecvBind , "<" , "-" , ( "recv" , "(" , Expr , ")"
                                                | "ctx_done" , "(" , Expr , ")" )
                 | "send" , "(" , Expr , "," , Expr , ")"
                 | "after" , Expr
                 | "default" ) , "=>" , Expr ;
SelectRecvBind = LowerIdent | Wildcard ;
```

#### Lexical & LL(2) Disambiguation Rules

1. **No lexer `<-` maximal-munch hazard**: `<-` is parsed in `SelectArm` as adjacent `Tok::Lt` and `Tok::Minus` (`tok[pos].end == tok[pos + 1].start`). Expressions outside `SelectArm` headers such as `if x<-5 { ... }` continue to lex and parse unambiguously as `x < (-5)`.
2. **Positional `after` and `default` (`+0` contextual words)**: Inside `SelectArm`:
   - `default` immediately followed by `=>` parses as the non-blocking fallback arm (`LL(2)`). Everywhere else in Caiman, `default` remains an ordinary identifier.
   - `after` not followed by `<` or `(`-as-`send` parses `after <ms_expr> => <body_expr>` (`after (timeout_ms) => ...` parses `<ms_expr>` as a parenthesized `Expr`). Everywhere else, `after` remains an ordinary identifier.
   - `send` followed by `(` parses `send(ch_expr, val_expr) => <body_expr>`.
   - `LowerIdent` or `_` followed by adjacent `<-` parses either `recv(ch_expr)` or `ctx_done(ctx_expr)`.

### 4.2 Static Typing, Effect & Ownership Rules (`R-SEL-1`..`R-SEL-4`)

| Rule ID | Code | Enforced Invariant |
|---|---|---|
| **`R-SEL-1`** | **`E1206`** *(new)* | **Structural validity**: `select` must have `1..=64` arms (`0` or `> 64` -> `E1206`); at most one `default` arm; at most one `after` arm; at most one `ctx_done` arm; `default` and `after` cannot appear together in the same `select` (`default` never suspends, making `after` unreachable). |
| **`R-SEL-2`** | `E0301` | **Effects (`G3`)**: A `select` *without* `default` performs `Suspend` (plus `Clock` if an `after` or `ctx_done` arm is present). A `select` *with* `default` never suspends (`0` `Suspend` effect from the header; `Clock` if `ctx_done` is present). Total effects equal header effects $\cup \bigcup_i \text{effects}(\text{body}_i)$. |
| **`R-SEL-3`** | `E1401` | **Operand & result types**: `recv(ch)` requires `ch: Channel[T]` or `Receiver[T]` (binding `v: T`); `send(ch, val)` requires `ch: Channel[T]` or `Sender[T]` and `val: T`; `ctx_done(c)` requires `c: Context` or `borrow Context` (binding `e: CtxErr`); `after ms` requires `ms: Int`; all non-diverging arm bodies unify to result type `R`. |
| **`R-SEL-4`** | `E0107`, `E0118`, `E0119` | **Linear ownership & alias safety (`G1`)**: (a) Header operands evaluate left-to-right, top-to-bottom into frame locals *before* the poll/suspend boundary (`R-CAN-1` / `E0119`). (b) `_ <- recv(ch)` where `T` owns a `resource type` is `E0107`. (c) `send(ch, val)` where `val` owns a linear `resource type` in a `select` with `>= 2` arms is `E0107` (preventing silent resource loss when another arm wins; memory-owning `Bytes`/`Vec`/`unique type` values are dropped automatically on non-winning paths). (d) Borrowing a buffer root in one arm header and mutating/moving it in a later arm header of the same `select` is `E0118`. |

### 4.3 MIR Stackless State-Machine Lowering (`prototype/src/mir_lower.rs`, `prototype/src/cgen_mir.rs`)

MIR adds `Terminator::Select(MirSelect)` with `SuspendKind::Select`. For an $N$-arm `select` ($1 \le N \le 64$), `mir_lower.rs` emits a 4-stage CFG with **zero heap allocations**:

```text
  [bb_eval]  Evaluate ch_0..k, val_0..k, ctx, after_ms top-to-bottom into frame locals _sel_*
      |
      v
  [bb_select] Terminator::Select { arms: [0..N), has_default, resume_bb, unwind_bb }
      |         1. R-CAN-2 check: if rt_forced(rt_cur) -> unwind_bb (frame drops all evaluated _sel_val_*)
      |         2. Poll ready_mask (uint64_t):
      |              - recv(ci):     rt_front_visible(rt_chans[ci])
      |              - send(ci, v):  rt_has_room(ci) || rt_chans[ci]->policy != POL_BLOCK
      |              - ctx_done(c):  rt_cancel_is_fired(c.cancel_tok) || (c.deadline_ns > 0 && now >= c.deadline_ns)
      |              - after(ms):    ms <= 0 || now >= arm_after_dl_ns
      |         3. If ready_mask != 0: pick uniform winner w (1 bit -> ctzll; >1 bits -> seeded/fair RNG),
      |            commit winner transfer atomically, set _sel_win = w -> bb_cleanup
      |         4. Else if has_default: _sel_win = DEFAULT_IDX -> bb_cleanup
      |         5. Else: link frame-embedded nodes[0..N) onto rt_chan / rt_cancel_tab + push min deadline
      |            onto 4-ary rt_dl_heap; status = ST_WSELECT, sel_winner = -1; return RT_SUSP
      v
  [bb_cleanup] For each send arm j != _sel_win with owned memory payload: Drop(_sel_val_j);
      |        Switch(_sel_win) -> [bb_arm_0, bb_arm_1, ..., bb_arm_{N-1}]
      v
  [bb_join]   Phi / destination local _sel_out
```

### 4.4 C Runtime Data Structures, `O(1)` Single-Winner Claim & `--seed` Tie-Breaking

To guarantee **zero regression on 1-channel `send`/`recv` (`K3`)** and **zero per-`select` heap allocations**, `rt_sel_node[N]` lives inline inside the generated C state-machine frame `struct F_<fn>`:

```c
/* runtime/rt_task.h — embedded inline in generated C state-machine frames (32 B/arm, 0 malloc) */
enum { RT_SEL_RECV = 0, RT_SEL_SEND = 1, RT_SEL_CTX = 2, RT_SEL_AFTER = 3 };

typedef struct rt_sel_node {
    struct rt_sel_node* prev; /* O(1) doubly-linked unlink from rt_chan or rt_cancel_slot */
    struct rt_sel_node* next;
    int32_t task_id;          /* waiting riverflow slot in rt_tasks */
    int32_t target_id;        /* channel slot ci, or cancel_tab slot */
    int16_t arm_idx;          /* 0 .. N-1 */
    uint8_t kind;             /* RT_SEL_RECV | RT_SEL_SEND | RT_SEL_CTX | RT_SEL_AFTER */
    uint8_t active;           /* 1 while linked on target wait list */
} rt_sel_node;
_Static_assert(sizeof(rt_sel_node) == 32, "rt_sel_node must be 32 bytes");
```

- **Non-intrusive `rt_chan` integration (`runtime/rt_task.h`, `runtime/rt_chan.h`)**:
  `rt_chan` keeps its existing `int sw_head, sw_tail, rw_head, rw_tail` single-channel FIFO lists untouched and appends `rt_sel_node* sel_rw_head; rt_sel_node* sel_sw_head;`. On `rt_chan_push` and `rt_chan_pop`, the 1-channel fast path executes one predicted not-taken check `if (__builtin_expect(c->sel_rw_head != NULL, 0)) rt_sel_wake_chan(c, 0);` (sitting in the same cache line already fetched for `c->count` and `c->rw_head`).
- **`O(1)` Single-Winner Claim & `O(N)` Unlink (`rt_sel_try_claim`)**:
  `rt_task` carries `rt_sel_node* sel_nodes; int16_t sel_n; int16_t sel_winner;` (`-1` while parked).
  When *any* watched channel becomes ready, `ctx.cancel_tok` fires, or `rt_dl_expire` pops `t` from the 4-ary `rt_dl_heap`:
  ```c
  static inline int rt_sel_try_claim(int tid, int16_t arm_idx) {
      rt_task* t = rt_tasks[tid];
      if (t->status != ST_WSELECT || t->sel_winner >= 0) return 0; /* already claimed! */
      t->sel_winner = arm_idx;
      rt_sel_unlink_all(tid); /* O(N) doubly-linked splice + O(log_4 M) rt_dl_heap_remove(tid) */
      rt_enqueue(tid);
      return 1;
  }
  ```
  Because `rt_sel_try_claim` returns `0` if `t` was already claimed by an earlier event in the same reactor batch, `rt_sel_wake_chan` immediately continues down `c->sel_sw_head` / `c->sw_head` to wake the next genuine sender—preserving lane 470's (`B-838`, [DECISIONS.md](../../DECISIONS.md) 118.11) exact wakeup conservation with **zero lost wakeups**.
- **Deterministic `--seed` (`CAIMAN_SEED`) Tie-Breaking**:
  1. When `k == 1` arm is ready (`(ready_mask & (ready_mask - 1)) == 0`), `__builtin_ctzll(ready_mask)` selects the unique ready arm with **zero RNG draws** (preserving 100% trace compatibility with existing seeded tests).
  2. When `k >= 2` arms are simultaneously ready:
     - Under `--seed` / `CAIMAN_SEED` (`rt_seeded == 1`), both the interpreter (`interp.rs`, `mir_exec.rs`) and C (`rt_sim_below((uint64_t)k)`) draw **one** number `r` in `0..k` from `rt_sim_rng` (`splitmix64`) and choose the `r`-th set bit of `ready_mask` in ascending arm order `0..N-1`.
     - Under unseeded production runs (`rt_seeded == 0`), `rt_sel_pick_fair(ready_mask, k)` advances a shard-local `xorshift64*` state (`4` ALU ops, `0` syscalls) to pick uniformly among ready arms, preventing lexical arm-0 starvation under sustained overload.

## 5. Guarantees (`G1..G8`), Failure Matrix, Simulation & Pre-Registered Budgets

### 5.1 Mapping to Core Guarantees ([ARCHITECTURE.md](ARCHITECTURE.md) §4)

| ID | Core Guarantee | Enforcement Mechanism in `D1` | Evidence |
|---|---|---|---|
| **G1** | Memory safety | `Context` is a pointer-free 64B POD; `MutexGuard`, `Lease`, `BufLease`, `OneshotTx/Rx`, `DeadlineScope`, `CancelScope` are linear (`E0107`); `select` drops unsent owned payloads on losing arms and embeds `rt_sel_node[N]` in the frame. | `E0102`, `E0107`, `E0118`, `E0119` compile-fail tests; ASan + UBSan + LSan (`detect_leaks=1`) + `--debug-heap`. |
| **G2** | Isolation (0 data races) | `Mutex[T]` moves `own T` into `MutexGuard[T]` (1 holder at a time); `WatchTx[T]` is `unique` and `Watch[T]` requires counted immutable `Send` `T`; no shared mutable globals (`E0407`). | `E0401`, `E0403`, `E0407` compile-fail tests; shard-stage `S-A` TSan litmus ready. |
| **G3** | Effect honesty & structured `Spawn` | Blocking `std/syncx` and non-default `select` require `with Suspend` (`+ Clock` for deadlines); `ErrGroup` cancels and drains all child riverflows before returning (`ST_WALL`). | `E0301` compile-fail tests; `caiman-proto --audit` effect listings. |
| **G4** | Failure discipline | All recoverable errors use error-first `Result[CtxErr, T]` / `Result[SyncxErr, T]` with 3-field `impl Error` and `E0504` must-use checking. | `E0501`..`E0504` matrix rows; zero swallowed errors. |
| **G5** | Type & PII discipline | `Context` has `0` `Str`/`Bytes`/`any` fields (`tenant_principal_hash: Int` only); all handles are `opaque` (`E0706`); `Broadcast` and `Watch` reject `Classified` leaks via `E0406`. | `E0706`, `E0406` compile-fail tests. |
| **G6** | Package & DDD boundaries | Pure `layer = 1..2` packages omit `ctx`; effectful `layer = 3..5` functions take `ctx` first; `W1613` (`ctx_dropped`) blocks silent `ctx_background()` forgery; `ctx_detach` emits `--audit` rows. | `E1502`, `E1504`, `W1613` (`--lint-deny`), `caiman-proto --audit --diff`. |
| **G7** | Cancellation & termination | Every `select` and `std/syncx` wait checks `R-CAN-2` (`rt_forced`), honors `rt_task` `Context` deadline/cancel stacks, and obeys `on_unwind` step budgets (`deadline 16..64`); `B-2395` bounds pod drain. | Seeded cancellation fuzzing (`1,000` seeds) + `B-2395` drain timeout tests. |
| **G8** | Execution target seam | `Terminator::Select` is target-neutral MIR with explicit frame-local operands and no inline target assembly. | `--run-mir` and `--emit-c --from-mir` differential parity. |

### 5.2 Failure Modes Matrix ([FAILURE_MODEL.md](FAILURE_MODEL.md))

| Failure Category ([FAILURE_MODEL.md](FAILURE_MODEL.md)) | Concrete Scenario in `D1` | Representation | Owner & Default Policy |
|---|---|---|---|
| **#4 Deadline exceeded** | `DeadlineScope` expires during `pg_query_ctx`, `mutex_lock`, `sf_enter_*`, or `select { after ms => ... }`. | `Err(CtxErr::DeadlineExceeded)` / `Err(SyncxErr::DeadlineExceeded)` / `after` arm | Scope / caller cancels wait, unlinks from wait list + `rt_dl_heap`, evicts tainted wire `Lease[T]`, restores parent deadline. |
| **#5 Cancellation** | Parent `CancelScope`, `ErrGroup` sibling failure, or `B-2395` drain cancels a riverflow holding `MutexGuard`, `SfLeader`, `Pool` `Lease`, or `OneshotTx`. | Cooperative unwind signal (`rt_forced`) | `on_unwind` unlocks `Mutex`, aborts `SfLeader` (`Err(LeaderAborted)` to waiters), returns/evicts `Lease`, marks `OneshotTx` `TX_DROPPED` (`Err(RecvClosed)`). |
| **#6 Resource exhaustion** | `Broadcast` subscriber lags behind ring `cap`; `Pool` hits `max_size` under deadline; `rt_cancel_tab` reaches cap. | `Err(SyncxErr::Lagged(n))`, `Err(SyncxErr::DeadlineExceeded)`, `Err(CtxErr::CancelTableFull)` | Explicit bounded refusal; slow subscriber resyncs from `Watch` snapshot; never unbounded queue growth. |
| **#8 / #9 Bug or panic during hold / cleanup** | `Singleflight` leader or `OnceCell` initializer panics; `on_unwind` exceeds step `deadline`. | Riverflow failure unwind (`rt_fail_jb` / `rt_abandon_jb`) | `SfLeader::on_unwind` wakes waiters with `LeaderAborted`; `OnceTicket::on_unwind` resets cell to `Uninit` (no poisoning); runtime abandons runaway unwinder at budget `0`. |
| **#12 Process `SIGTERM` / `SIGINT` drain (`B-2395`)** | Kubernetes sends `SIGTERM` during active traffic. | `Watch[DrainState]` `Running -> Draining(sig, dl) -> Stopped(sig)` | Stop accepts immediately (`accept_ctx`), let in-flight requests finish until `dl`, then fire `inflight_ctx` before `grace_ms + 1000` OS exit guard. |
| **#18 Build & lint violations** | Unclosed `DeadlineScope`/`Lease`/`MutexGuard`; `ctx_background()` inside `ctx`-bearing fn; invalid `select` arms. | `E0107`, `W1613` (`--lint-deny`), `E1206` | Rejected at compile time before binary emission. |

### 5.3 Pre-Registered Budgets & Reversal Triggers (*Set Before Start*, [DECISIONS.md](../../DECISIONS.md) 73.1, 87.2, 103.54, 118.65)

All thresholds below are frozen prior to implementation and registered in `bench/primitives/predictions.json` before benchmarking on `C via gcc -O2` (instruction counts primary on shared `aarch64-macos` and `aarch64-linux-gnu` VM; paired within-run ratios on `x86_64-linux-gnu`):

| Budget ID | Target Operation | Pre-Registered Ceiling | Reversal Trigger & Fallback Action |
|---|---|---|---|
| **`P-CTX-1`** | `with sub = ctx_timeout(ctx, 200)?` enter + `ctx_check` + scope exit | **`0.0` heap allocs/op**; `<= 45 instructions:u` per scope pair | If function-call boundary prevents inlining `__rt_ctx_scope_enter/exit`, emit inline stack push/pop macros in `rt_task.h`. |
| **`P-CTX-2`** | `watch_get(rx)` / `rwsnap_load(s)` snapshot read | **`0.0` heap allocs/op**; `<= 12 instructions:u` (`N = 1` shard) | If wrapper indirection exceeds `12 instructions:u`, inline snapshot pointer + `rt_retain` builtin fast path. |
| **`P-SYNC-1`** | `Singleflight` 100-waiter stampede (`key_width = 8`) | **`1` leader execution**; `0` leaked flight/oneshot blocks (`live_allocs == 0` at exit) | If dynamic waiter `Vec` causes >1 alloc per stampede, thread intrusive stack-allocated waiter nodes on `SfSlot`. |
| **`P-SYNC-2`** | `BufferPool` / `Pool[T]` warm acquire + `lease_return` | **`0.0` steady-state allocs/op**; `<= 140 instructions:u` per cycle | If channel-based semaphore exceeds `140 instructions:u`, back `Pool` directly by `rt_pool_cell` integer LIFO index stack. |
| **`P-SEL-1`** | 1-channel `send`/`recv` regression check on `K3` (`bench/kernels/k3`) | **`<= +1.0%` instructions:u** vs. base `31a40ea2a` (paired v2.1) | **Hard STOP RULE**: if unified channel wait nodes regress `K3` > `1.0%`, keep `sw_head`/`rw_head` untouched and gate `sel_*_head` behind one predicted-false NULL check. |
| **`P-SEL-2`** | 4-arm `select` (1 ready arm fast-path / parked wakeup) | **`0.0` heap allocs/iter**; `<= 320` / `<= 650 instructions:u` | If `N`-arm unlink scan costs > `650 instructions:u` at `N <= 8`, specialize 2-arm and 4-arm unrolled C helpers. |
| **`P-SEL-3`** | Compiler front-end + MIR time on `gen.py` 100k lines | **`<= +2.0%` instructions:u** (`--time-front` + `mir_lower`) | Cap `select` arm analysis tables to stack `SmallVec<[ArmInfo; 8]>` with zero per-expression `HashMap` allocations. |

## 6. Open Owner Decisions (`O1..O5`)

Each decision lists concrete options with trade-offs, **one clear recommendation**, and a measurable **reversal trigger** ([START_HERE.md](../../START_HERE.md) §4).

| ID | Question | Options & Trade-Offs | Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **`O1`** | **`Context` parameter mode spelling before `B-614` lands** (`ctx: borrow Context` vs. immediate `ctx: Context` read-default for POD structs). | **A.** Write `ctx: borrow Context` today (`0` special cases in `types.rs`), migrating mechanically via `caiman-proto fix --modes` when `B-614` lands.<br>**B.** Exempt `@pod` / pointer-free structs immediately so `ctx: Context` passes `const rt_ctx_pod*` without `borrow` today (cleaner signatures now, +25 lines in `types.rs`). | **Recommend A** (`ctx: borrow Context` under current modes, `ctx: Context` in `// modes: new` files, unified globally by `B-614`) so mode rules have zero type-specific exceptions. | If blind-author trials (`PV-4`) show `> 10%` `E0106`/`E1401` errors on `ctx` signatures before `B-614` merges, enable Option B for pointer-free POD structs immediately. |
| **`O2`** | **Default severity of `W1613` (`ctx_dropped`)**. | **A.** Emit `warning[W1613]` by default; promote to hard compile error under `--lint-deny`, `[limits] strict = true`, and in all `std/*` and `broker/*` manifests.<br>**B.** Make `ctx_dropped` an unconditional hard error (`E0310`) in every package, including 10-line scratch prototypes. | **Recommend A** (`W1613` warn by default, hard error under `--lint-deny` / `strict = true`). Matches `W1601..W1605` ([ERROR_CODES.md](../spec/ERROR_CODES.md)) and keeps scratch prototyping friction-free while locking production packages tight. | If any production or benchmark package ships an unintended `ctx_background()` call without `--lint-deny` enabled, promote `W1613` to default-deny across all manifest packages (`caiman.toml`). |
| **`O3`** | **Holding `MutexGuard[T]` across a `Suspend` point** ([DECISIONS.md](../../DECISIONS.md) 34.2). | **A.** Allow holding `MutexGuard[T]` across `Suspend` in `std/syncx` (`Mutex` suspends waiting riverflows cooperatively, never the OS thread, so shard deadlock cannot occur; add opt-in advisor `W1614` flagging long I/O under lock).<br>**B.** Reject holding `MutexGuard[T]` across *any* `Suspend` with new hard error `E0410` immediately. | **Recommend A** for `std/syncx::Mutex[T]` (an async-aware cooperative mutex, like `tokio::sync::Mutex`, needed when guarding a multi-step state transition across a local channel/journal step), while reserving non-suspending `Guarded[T]` (`E0410`) for cross-shard spin/futex locks after stage `S-A`. | If lock-contention profiles (`caiman-proto bench --profile`) in any reference app show `> 5%` p99 tail latency from I/O held inside `MutexGuard`, turn `W1614` on under `strict = true`. |
| **`O4`** | **`select` timer and non-blocking arm spellings** (`after ms =>` / `default =>` vs. `_ =>` and explicit `DeadlineScope`). | **A.** Support all 5 explicit forms (`v <- recv(ch)`, `send(ch, val)`, `_ <- ctx_done(ctx)`, `after ms`, `default`) with positional `after`/`default` (`+0` contextual words).<br>**B.** Replace `default =>` with `_ =>` (matching `match`) and cut `after ms =>` in favor of wrapping `select` in `with sub = ctx_timeout(ctx, ms)?`. | **Recommend A**. `default =>` makes non-blocking polling visually unmistakable (whereas `_ =>` in `match` is passive Exhaustiveness, in `select` it changes suspension semantics and removes `with Suspend`!), and `after ms =>` avoids creating a `DeadlineScope` for periodic heartbeats inside a loop. | If `tools/layer_check.sh` or blind-author tests show authors confusing `default =>` in `match` vs. `select` (`> 1` failure in 10 trials), accept `_ =>` as a parser diagnostic hint pointing to `default =>`. |
| **`O5`** | **Disposition of legacy `std/sync.cm` (`mx_*`, `sem_*`, `wg_*`) and bare `net_deadline(ms)`**. | **A.** Keep `std/sync.cm` and `net_deadline(ms)` working as compatibility shims (with `net_deadline` composing via `min_nonzero` against the `rt_task` `Context` stack) during v1 migration, deprecating them in docs and `--advise`.<br>**B.** Delete `mx_*`, `sem_*`, `wg_*`, and `net_deadline` in the same train that lands `std/ctx` and `std/syncx`. | **Recommend A** so existing guide examples (`examples/guide/11_sync.cm`) and completed stdlib tests stay green without a flag-day rewrite, while migrating `std/postgres`, `std/httpsclient`, `std/uds_tls`, and `std/httpnet` in `D1-08`. | Once `0` non-test callers of `mx_lock` and `net_deadline` remain in `std/` and `broker/`, remove the legacy shims before the v1 public freeze. |

## 7. Implementation Backlog Breakdown (Volley Relay Ready)

Eight ordered work items (`S` = ~2–3 h, `M` = ~4–6 h), each with **at most 5 testable blocking criteria**, disjoint or cleanly sequenced file scopes, and zero circular dependencies:

### `D1-01` — Runtime `Context` Stack, Generational `CancelToken` Table & `rt_net.h` Composition
- **Size:** `M` | **Depends on:** none
- **File scope:** `runtime/rt_task.h`, `runtime/rt_reactor.h`, `runtime/rt_sched.h`, `runtime/rt_net.h`, `runtime/tests/test_ctx_stack.c`
- **Blocking criteria (`<= 5`):**
  1. `_Static_assert(sizeof(rt_ctx_pod) == 64)` holds; `rt_task` inline 8-frame `ctx_inl[8]` pushes, narrows (`min_nonzero`), and pops deadlines with `0` heap allocations up to depth `8` and clean spill/free above `8`.
  2. Generational `rt_cancel_tab` cascades parent-to-child cancellation in `O(subtree)`, rejects stale generation handles safely as no-ops, and returns `live_allocs == 0` at exit.
  3. `rt_suspend_fd` and `rt_suspend_uring` bound socket waits by `min_nonzero(dl_ms_next_ns, top_ctx_deadline_ns)` in the 4-ary `rt_dl_heap` and wake immediately (`IoError::Cancelled` vs. `IoError::TimedOut`) when `top_ctx_cancel` fires.
  4. Non-suspending `tcp_read` / `tcp_write` inside an inner `DeadlineScope` followed by scope exit leaves the outer riverflow's deadline intact (eliminating the `rt_net.h` stale-deadline bug).
  5. `MACOS: PASS` and Linux arm64 VM `PRE-PUSH: PASS` under ASan + UBSan + LSan (`detect_leaks=1`).

### `D1-02` — `std/ctx` Package (`Context`, `TraceCtx`, Linear `DeadlineScope` / `CancelScope`, `ctx_detach`)
- **Size:** `M` | **Depends on:** `D1-01`
- **File scope:** `std/ctx/caiman.toml`, `std/ctx/ctx.cm`, `prototype/src/checker.rs`, `prototype/src/types.rs`, `prototype/src/interp.rs`, `prototype/src/cgen.rs`, `prototype/src/cgen_mir.rs`, `prototype/tests/ctx_pkg.rs`
- **Blocking criteria (`<= 5`):**
  1. `Context`, `CancelToken`, `TraceCtx`, `DeadlineScope`, and `CancelScope` are `opaque` (`E0706` outside `std/ctx`); `Context` contains `0` heap/string fields and is `Send`.
  2. Unclosed or discarded `DeadlineScope` / `CancelScope` fails compilation with `E0107`; `with sub = ctx_timeout(ctx, 200)? { ... }` restores parent deadline on normal exit, `?` early return, and riverflow cancellation (`--engine both`).
  3. `ctx_parse_headers` / `ctx_format_traceparent` / `ctx_format_x_caiman_apm` round-trip 55-byte W3C `traceparent` (`00-<32hex>-<16hex>-<2hex>`) and `x-caiman-apm` flags with `0` steady-state heap allocations, interoperating with [STD_APM.md](../spec/STD_APM.md).
  4. Seeded virtual clock (`--seed` and `CAIMAN_SEED`) produces identical `ctx_remaining_ms` and `CtxErr::DeadlineExceeded` outcomes across AST interpreter, MIR executor, and C.
  5. Pre-registered budget `P-CTX-1` (`0.0` allocs, `<= 45 instructions:u`) verified via `caiman-proto bench`.

### `D1-03` — Compiler Advisor `W1613` (`ctx_dropped`) & `--audit` Detach Evidence
- **Size:** `S` | **Depends on:** `D1-02`
- **File scope:** `prototype/src/lint_cli.rs`, `prototype/src/pkg.rs`, `prototype/src/audit.rs`, `docs/spec/ERROR_CODES.md`, `docs/spec/LANG_AUDIT.md`, `tools/layers/complexity_counts.tsv`, `prototype/tests/ctx_lint_audit.rs`
- **Blocking criteria (`<= 5`):**
  1. Calling `ctx_background()` or ignoring `ctx` across `{Net, Disk, Suspend, Spawn}` calls inside a function taking `Context`/`DeadlineScope`/`CancelScope` emits `W1613` with actionable rewrite help.
  2. `--lint-deny`, `[limits] strict = true`, and `[limits] deny_ctx_dropped = true` promote `W1613` to exit code `1`.
  3. `ctx_detach(ctx, "reason")` suppresses `W1613`, preserves `trace` + `tenant_principal_hash`, clears `deadline_ns` + `cancel_tok`, and emits `sensitive <pkg> <fn> kind=ctx-detach reason="..."` in `caiman-proto --audit` and `--audit --diff --fail-on-widening`.
  4. `tools/complexity_ratchet.py` passes (`warning_codes` `15 -> 16`, decision id cited).

### `D1-04` — Typed `select` Parser, Static Checker (`E1206`) & Seeded Interpreter Execution
- **Size:** `M` | **Depends on:** `D1-02`
- **File scope:** `GRAMMAR.ebnf`, `prototype/src/parser.rs`, `prototype/src/checker.rs`, `prototype/src/types.rs`, `prototype/src/interp.rs`, `docs/spec/ERROR_CODES.md`, `tools/layers/complexity_counts.tsv`, `prototype/tests/select_front.rs`
- **Blocking criteria (`<= 5`):**
  1. `select` parses all 5 arm forms (`v <- recv(ch)`, `send(ch, val)`, `_ <- ctx_done(ctx)`, `after ms`, `default`) with `+1` reserved keyword (`31 <= 35`), `+0` contextual words (`13`), and zero regression on `if x<-5` comparison expressions.
  2. `E1206` rejects empty `select`, `> 64` arms, duplicate `default`/`after`/`ctx_done` arms, and `default` + `after` combinations; `E0107` rejects dropping linear resources via `_ <- recv(ch)` or multi-arm `send(ch, res)`; `E0301` checks `Suspend`/`Clock` effects.
  3. `tools/layer_check.sh` passes with zero vocabulary leaks into `L0..L3`.
  4. AST interpreter executes `select` across `1,000` `--seed` schedules with uniform `splitmix64` tie-breaking (`0` RNG draws when `k == 1` ready arm) and zero deadlocks.

### `D1-05` — Typed `select` MIR Lowering, Frame-Embedded C Runtime & `K3` Regression Gate
- **Size:** `M` | **Depends on:** `D1-01`, `D1-04`
- **File scope:** `prototype/src/mir.rs`, `prototype/src/mir_lower.rs`, `prototype/src/mir_exec.rs`, `prototype/src/cgen_mir.rs`, `prototype/src/cgen.rs`, `runtime/rt_task.h`, `runtime/rt_chan.h`, `runtime/rt_sched.h`, `prototype/tests/select_mir_c.rs`
- **Blocking criteria (`<= 5`):**
  1. `mir_lower.rs` lowers `select` to `Terminator::Select`, dropping unsent owned payloads (`Bytes`, `Vec`, `unique type`) on losing arms and passing the MIR ownership/suspend verifier (`R-CAN-1`).
  2. C emitters (`cgen_mir.rs` and `cgen.rs`) embed `rt_sel_node[N]` directly in the state-machine frame (`0` heap allocations per `select` iteration, verified by `CAIMAN_STATS=1`).
  3. `rt_sel_try_claim` enforces `O(1)` single-winner selection, `O(N)` doubly-linked unlinking, `rt_dl_heap` cleanup, and lane 470 (`B-838`) sender-wake conservation with zero lost wakeups.
  4. 3-way differential parity (`interp`, `--run-mir`, `--run-c --from-mir` under ASan+UBSan+LSan) holds bit-for-bit across `500` `CAIMAN_SEED` values.
  5. Pre-registered budgets `P-SEL-1` (`K3 <= +1.0%`), `P-SEL-2` (`0` allocs), and `P-SEL-3` (`100k` compile `<= +2.0%`) pass.

### `D1-06` — `std/syncx` Core Primitives (`Mutex`, `Watch`, `Semaphore`, `WaitGroup`, `OnceCell`, `Oneshot`, `Broadcast`, `Notify`)
- **Size:** `M` | **Depends on:** `D1-02`, `D1-05`
- **File scope:** `std/syncx/caiman.toml`, `std/syncx/types.cm`, `std/syncx/oneshot.cm`, `std/syncx/broadcast.cm`, `std/syncx/mutex.cm`, `std/syncx/watch.cm`, `std/syncx/coord.cm`, `prototype/tests/syncx_core.rs`
- **Blocking criteria (`<= 5`):**
  1. Every guard/permit/sender (`MutexGuard[T]`, `SemaphorePermit`, `WgWorker`, `OnceTicket[T]`, `OneshotTx[T]`, `OneshotRx[T]`) is `opaque` (`E0706`) and linear (`E0107` if unclosed, `E0102` on double consume).
  2. Simulated `?` early exits, panics, and mid-wait `Context` cancellations across `500` seeds trigger `on_unwind` cleanly: `Mutex` unlocks without losing `T`, `OneshotRx` receives `Err(RecvClosed)`, `OnceCell` resets to `Uninit` and succeeds on retry, and `WaitGroup` reaches `0` without hanging.
  3. `Broadcast[T]` delivers `Err(SyncxErr::Lagged(skipped))` to slow subscribers without stalling fast subscribers; `Notify` preserves 1 buffered permit across check-before-wait races.
  4. `Watch[T]` / `RwSnapshot[T]` passes `P-CTX-2` (`0.0` allocs, `<= 12 instructions:u` per read across `20,000` reader riverflows) and rejects `unique` / `Cell` payloads (`E0401`/`E0403`).
  5. `--lint-report --lint-deny` and dual-engine sanitized tests pass with `live_allocs == 0`.

### `D1-07` — `std/syncx` `Singleflight[K, V, E]`, `ErrGroup`, and `Pool[T]` / `BufferPool`
- **Size:** `M` | **Depends on:** `D1-06`
- **File scope:** `std/syncx/singleflight.cm`, `std/syncx/errgroup.cm`, `std/syncx/pool.cm`, `std/syncx/syncx.cm`, `prototype/tests/syncx_advanced.rs`
- **Blocking criteria (`<= 5`):**
  1. `Singleflight` coalesces 100 concurrent callers into `1` leader execution (`P-SYNC-1`), supports per-waiter `Context` timeout withdrawal without aborting the leader, supports `sf_forget_*` mid-flight epoch rotation, and delivers `Err(SyncxErr::LeaderAborted)` to all waiters when the leader cancels or panics.
  2. `ErrGroup` enforces `with_limit(max_concurrency)`, latches the first `Err(e)`, cancels all sibling riverflows via child `CancelToken`, and returns `Err(e)` only after every sibling's `on_unwind` finishes (`active == 0`).
  3. `Pool[T]` and `BufferPool` meet `P-SYNC-2` (`0.0` steady-state allocs/cycle, `O(1)` LIFO reuse), drop oversized buffers (`cap > max_keep_cap`), and evict tainted wire handles (`clean_on_unwind == false`) on riverflow cancellation.
  4. 1,000-seed chaos test combining `Singleflight` + `ErrGroup` + `Pool` under random deadlines and cancellations finishes with `0` deadlocks and `0` LSan/`--debug-heap` leaks.

### `D1-08` — Graceful `SIGTERM` / `SIGINT` Drain (`B-2395`) & Stdlib Driver `Context` Migration
- **Size:** `M` | **Depends on:** `D1-05`, `D1-07`
- **File scope:** `runtime/os/linux/sys.h`, `runtime/os/macos/sys.h`, `runtime/os/windows/sys.h`, `runtime/rt_reactor.h`, `runtime/rt_main.h`, `std/ctx/drain.cm`, `std/postgres/postgres.cm`, `std/httpsclient/client.cm`, `std/uds_tls/uds_tls.cm`, `std/httpnet.cm`, `DOCS_MAP.md`, `prototype/tests/drain_2395.rs`
- **Blocking criteria (`<= 5`):**
  1. `SIGTERM` and `SIGINT` bridge non-blockingly (`signalfd` on Linux, `EVFILT_SIGNAL`/self-pipe on macOS, `sim_schedule_signal` under `--seed`) into `Watch[DrainState]` (`Running -> Draining(sig, dl) -> Stopped(sig)`) while keeping `test_sigterm_lsan` green on macOS and Linux.
  2. Upon `SIGTERM`, `drain_accept_ctx` cancels immediately (`0` new accepts, `/readyz` -> `503`), in-flight transactions on `drain_inflight_ctx` complete before `dl`, and stragglers past `dl` unwind cleanly before the `grace_ms + 1000` guard.
  3. `std/postgres`, `std/httpsclient`, `std/uds_tls`, and `std/httpnet` expose `*_ctx(ctx: borrow Context, ...)` entry points using `rt_task` `DeadlineScope` stacks with zero bare `net_deadline(0)` clobber bugs.
  4. Tier-1 merge gates (`MACOS: PASS` and Linux arm64 VM `PRE-PUSH: PASS`), `tools/docs_lint.py`, `tools/links_check.py`, `tools/publish_audit.sh`, and `docs/spec/STD_<pkg>.md` documentation rows in [DOCS_MAP.md](../../DOCS_MAP.md) all pass cleanly.
