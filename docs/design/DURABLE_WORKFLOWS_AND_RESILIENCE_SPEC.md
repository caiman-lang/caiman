# Durable Workflows (`std/workflow`) and Resilience (`std/resilience`): Effect-Checked Execution, Journals, Timers, Sagas, GCRA, Circuit Breakers, Adaptive Limiters, Bulkheads, and Hedged Reads

Status: draft
Area: stdlib
Covers: std/data.cm, std/streamstore.cm, std/sync.cm, std/time.cm, std/classified.cm, std/audit.cm, prototype/src/types.rs, prototype/src/checker.rs, prototype/src/pkg.rs, runtime/rt_reactor.h, runtime/rt_testclock.h, runtime/rt_net.h

**Date:** 2026-12-29. **Supersedes:** none. **Base:** `c2640f500` (`origin/main`).
**Companion proof:** `docs/reviews/DURABLE_WORKFLOW_DETERMINISM_AND_CHAOS_PROOF.md`.
**Related architecture specs:** `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`, `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md`, `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`, `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md`.

> **Design notice:** `std/workflow` and `std/resilience` do not exist yet. All code sketches are uncompiled design specifications against `c2640f500`. Every performance, latency, instruction, and footprint target is marked **`(unverified)`** until measured on release builds (`C via gcc -O2`) with full provenance (`DECISIONS.md` 62.3, 73.1, 118.65).

---

## 1. Glossary for the Owner & Complexity Budget

### 1.1 Glossary

- **Durable execution:** a style of long-running service code whose progress is recorded step by step in an append-only log ("journal"), so if a process crashes, restarts, or moves to another node, it resumes from the last committed step without repeating completed work.
- **Replay:** re-running a workflow's orchestration function over previously recorded journal events to reconstruct its in-memory state after a crash or wakeup. Replay is safe only if the orchestration function produces the exact same decisions given the exact same inputs.
- **Effect row (`with ...`):** the list of side effects a public function is allowed to perform (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, or `Foreign[X]`). An empty effect row (`[]`, written with no `with` clause on `pub fn`) means the function is pure and deterministic.
- **Activity:** a side-effecting step (HTTP call, database write, payment charge) triggered by a workflow. Unlike the pure orchestration step, activities can fail, time out, and be retried.
- **Idempotency / `IdempotencyKey`:** an operation is idempotent if executing it multiple times with the same key has the same external effect as executing it once. Here, `IdempotencyKey` is a 32-byte deterministic SHA-256 digest of `workflow_id || step_seq`.
- **Opaque witness:** a type listed in a package manifest's `opaque` list (`E0706` outside its declaring package) whose values cannot be constructed or forged by external callers, proving that a prior check or pure step ran.
- **Saga / compensation:** a multi-step business transaction without a single global database lock. If a downstream step fails permanently, the engine runs recorded undo actions ("compensations") for completed prior steps in reverse (LIFO) order.
- **Poison pill:** a workflow event or failing compensation step that cannot succeed even after bounded retries; left unchecked it would trap a worker shard in an infinite retry loop.
- **Lease & fencing epoch:** a time-bounded lock (`std/lease`) giving one shard exclusive ownership of a workflow partition, paired with a monotonically increasing `epoch` number so storage refuses stale writes from a superseded ("zombie") owner.
- **Riverflow:** Caiman's stackless, single-shard unit of concurrent execution (`G2`, `G7`), scheduled cooperatively at `Suspend` points.
- **`TestClock` (`--test-clock`):** Caiman's deterministic virtual clock (`runtime/rt_testclock.h`) that jumps simulated time without sleeping in wall-clock time.
- **GCRA (Generic Cell Rate Algorithm):** a token-less leaky-bucket rate limiter that tracks one 8-byte Theoretical Arrival Time (`tat_ns`) per key instead of refilling tokens with background timers.
- **Circuit breaker:** a state machine (`Closed` / `Open` / `HalfOpen`) that stops calling a failing downstream dependency for a cooldown period so it can recover.
- **Adaptive concurrency limiter:** a controller that adjusts the maximum in-flight request limit dynamically from observed queueing delay (RTT relative to no-load RTT), shedding excess load with `503 Retry-After`.
- **Bulkhead:** an isolated per-dependency concurrency cap and bounded wait queue that prevents one slow downstream service from exhausting shard capacity for unrelated endpoints.
- **Hedged read request:** sending a duplicate read request after a short stagger delay if the primary request is slow, keeping whichever returns first and cancelling the loser cleanly.

### 1.2 Architecture Overview & Complexity Budget

`std/workflow` (durable execution at Temporal/Restate capability) and `std/resilience` (zero-allocation production fault-tolerance primitives) are designed strictly as **Level 3 standard libraries** (`docs/design/ARCHITECTURE.md` section 6; **Layer 2** stdlib packages under `docs/design/STDLIB_LAYERS.md`) with:

- **`0` JVM**, **`0` external orchestration server**, and **`0` tracing GC**;
- **`+0` reserved keywords**, **`+0` contextual words**, **`+0` grammar productions**, **`+0` error codes**, **`+0` warning codes**, and **`+0` restricted `__` intrinsics**;
- **`+0` weakening of core guarantees `G1–G8`** (`docs/design/ARCHITECTURE.md` section 4).

Rather than embedding a separate coordinator daemon, `std/workflow` composes over existing and companion Caiman infrastructure: `std/actor_mesh` (partitioned single-writer actors), `broker/s1` (quorum-replicated append-only log), `std/streamstore.cm` (`CMSNAP01` compacted snapshots), `std/lease` (3-voter fencing epochs), `std/postgres` (`pg_fenced_tx`), and `B-596` scheduler deadline timers. `std/resilience` runs in-process over `std/data.cm` (SwissTable v2, `B-2392`), `monotonic_ms()`, bounded `Channel`s, `race`, and `retry`.

| Metric (`tools/layers/complexity_counts.tsv`) | Current Baseline | Delta (This Spec) | New Total / Cap | Justification |
|---|---:|---:|---:|---|
| `reserved_keywords` | 30 | **+0** | 30 / 35 | No new syntax; `idempotent`, `enum`, `match`, `Registry`, `Result`, `with`, `trait`, `impl`, `resource` already exist. |
| `contextual_words` | 13 | **+0** | 13 / 10 (debt) | Strictly zero growth on existing 13-word debt. |
| `grammar_productions` | 127 | **+0** | 127 | All workflow & resilience primitives are library types and functions. |
| `error_codes` | 99 | **+0** | 99 / 120 | Reuses `E0107`, `E0109`, `E0111`, `E0119`, `E0301`, `E0401`, `E0405`, `E0406`, `E0407`, `E0408`, `E0501–E0506`, `E0601`, `E0612`, `E0706`, `E0805`, `E1002`, `E1101`, `E1201`, `E1204`, `E1302`, `E1401–E1403`, `E1407`, `E1409`, `E1501`, `E1504`, `E1505`. |
| `warning_codes` | 15 | **+0** | 15 / 40 | No new warnings. |
| Restricted `__` intrinsics | 2 (`prototype/src/pkg.rs:725`) | **+0** | 2 (+2 in `B-2406`) | `std/workflow` and `std/resilience` introduce zero new compiler builtins or `__` intrinsics. |
| Core guarantees `G1–G8` | 8 | **+0** | 8 | Zero weakening of `G1–G8`. |

| Layer (`docs/design/ARCHITECTURE.md` §§4–6) | Component | Responsibility for `std/workflow` & `std/resilience` |
|---|---|---|
| **Level 1 (Core Compiler)** | Type, Effect & Ownership Checkers | Enforces `G1` (`unique`, `borrow`, `resource type`), `G2` (`Send`, no mutable globals), `G3` (`R-EFF-1`/`R-EFF-2` `E0301`), `G4` (`Result[E, T]` must-use `E0504`), `G5` (`Idempotent` `E0405`/`E0408`, `Loggable` `E0406`, `sealed trait`, `Registry`), `G6` (`opaque` `E0706`), `G7` (`E1101`, `R-CAN-2`). |
| **Level 2 (Runtime)** | `rt_reactor.h`, `rt_testclock.h`, `B-596` | Single-shard cooperative riverflow scheduler, `O(log n)` 4-ary deadline min-heap (`B-596` / `B-2405`), deterministic `--test-clock` + `--seed` handlers (`rt_dl_virt_clock`, `B-2315`). |
| **Level 3 (Std Libraries)** | `std/workflow`, `std/resilience` | Pure journal/snapshot state machine, 4-level timer wheel, LIFO saga stack, versioned `Registry` upcaster chain (`Upcast` on `R-DER-6`), GCRA, 3-state circuit breaker, adaptive limiter, bulkheads, hedged reads. |

---

## 2. Verified Compiler/Runtime Baseline & Contradictions

This specification was audited directly against `origin/main` (`c2640f500`). Five verified baseline facts and two backlog contradictions constrain the design:

1. **Effect Naming (`Disk` vs `Fs`):** Caiman tracks six built-in effects (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`) plus `Foreign[X]` (`prototype/src/checker.rs:20`). Filesystem builtins (`file_open`, `file_read_at`, `file_replace`, `dir_sync`, etc.) carry **`Disk`**, not `Fs` (`prototype/src/checker.rs:50-56`).
2. **`RT1-03` (`B-2300`) Already Fixed on `c2640f500` — Contradiction `C-W1`:** `CallNames::for_idempotence` at `prototype/src/types.rs:1368-1431` and `13026-13101` (tested at `prototype/src/rule_tests.rs:17839`) already enforces `E0408` across `ExprKind::Spawn`, `ExprKind::Try`/`With` `Convert::convert` sites, and `ExprKind::StaticCall` against `ck.idempotent`. However, `BACKLOG.md:2258` still lists `B-2300` as `open` (**Contradiction `C-W1`**).
3. **`RT1-02` (`B-2301`) Status Note:** `BACKLOG.md:2259` still lists `B-2301` (`retry`/`race` recursive suspension bypass of `E1101`) as `open`, although `prototype/src/types.rs:12304,13008-13022` and `prototype/src/rule_tests.rs:17924` add `retry`/`race` edges when `!names.for_idem`. Because `B-2301` remains open in `BACKLOG.md`, `std/workflow` and `std/resilience` explicitly ban recursive `retry`/`race` loops outright and enforce iterative state-machine loops (`B-2477`, `B-2478`).
4. **`RT3-12` (`B-2322`) & `RT3-13` (`B-2323`) Already Fixed on `c2640f500` — Contradiction `C-W2`:** `std/streamstore.cm:539-544` zeroes keyed-hash secret slots before encoding `CMSNAP01` frames and recomputes CRC-32C; `runtime/rt_file.h:413` (`rt_file_replace`) uses `RT_OS_OPEN_CREATE_PRIVATE` (`0600` + `O_NOFOLLOW` in `runtime/os/linux/io.h:27-30`); `std/streamstore.cm:446` validates `ss_rec_ok(rec, 0)` before `ss_emit`; and `std/streamstore.cm:231-249` enforces full `[state_off, state_off + state_len)` slice bounds in `ss_snap_state` / `ss_snap_load`. However, `BACKLOG.md:2280-2281` still lists `B-2322` and `B-2323` as `open` (**Contradiction `C-W2`**).
5. **`B-614` Parameter-Mode Migration (`DECISIONS.md` 118.71, `docs/plans/B614_READ_MODE_MIGRATION_PLAN.md`):** Signatures in this specification use `borrow`, `var`, and `unique` matching `c2640f500`. When the atomic `B-614` migration lands, read parameters omit `borrow` (default `read`) while `var` and `own` stay explicit.
6. **Compiler Extension Seams (`Upcast`, `R-SND-4`, `Registry`, `E0706`):**
   - `Upcast[Old, New]` / `R-DER-6` (`docs/spec/CORE_CALCULUS.md:453-456`; `docs/spec/ERROR_CODES.md:83`): `0` occurrences of `Upcast` exist in `prototype/src/*.rs`, `trait_def`/`trait_impl` (`prototype/src/parser.rs:1224-1267`) do not parse generic traits (`trait Upcast[Old, New]`), and `E1002` currently enforces only `R-DER-2`.
   - `R-SND-4` (`E0404`): reserved, not yet active (`docs/spec/ERROR_CODES.md:45`).
   - `Registry[K, F]` (`prototype/src/parser.rs:1111-1221`): does not parse an `idempotent fn` qualifier inside `F`.
   - `opaque` visibility (`E0706` at `prototype/src/pkg.rs:248, 1452`) and MIR suspension safety (`E0119` backstop at `prototype/src/mir_verify.rs:714-730`) are enforced on `c2640f500`.
   - `on_unwind` deadlines (`prototype/src/parser.rs:312`): take an integer logical-step bound (`deadline N`), not a duration literal yet.

---

# Part 1: Effect-System Compile-Time Determinism

## 3. Why Caiman's Effect System Uniquely Solves Temporal's Biggest Pain Point

### 3.1 Runtime Convention (Temporal SDKs) vs. Compile-Time Proof (Caiman)

In mainstream durable-execution frameworks (Temporal Go, TypeScript, and Java SDKs), workflow determinism rests on **developer discipline and runtime replay-history matching**:

- **Go SDK:** developers must remember to call `workflow.Now(ctx)`, `workflow.Go(...)`, and `workflow.SideEffect(...)` instead of standard `time.Now()`, `go`, `math/rand`, or `net/http`. Calling standard Go I/O or iterating a `map` nondeterministically compiles without warning; the bug surfaces only during replay in production as a `NonDeterminismError` or silently corrupted branch selection.
- **TypeScript SDK:** isolates code inside a V8 `isolated-vm` sandbox and monkey-patches `Date.now()` and `Math.random()`, requiring custom bundler rules and runtime command-sequence checks to detect replay divergence after deployment.
- **Java SDK:** relies on static-analysis plugins, `@WorkflowMethod` conventions, and thread-local replay checks (`Workflow.currentTimeMillis()`, `Workflow.newRandom()`) that cannot stop a shared helper library from reading system properties, wall clocks, or sockets inside the workflow thread.

Caiman eliminates this entire failure class at **compile time** using four core guarantees (`docs/design/ARCHITECTURE.md` section 4; `docs/spec/CORE_CALCULUS.md`):

1. **Effect Honesty (`G3`, `R-EFF-1`, `R-EFF-2`, `E0301`):** Any `pub fn` without a declared effect in its `with` clause is prohibited from calling `Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, or `Foreign[X]`—directly, transitively, or through `spawn`/`race` (`prototype/src/checker.rs:863-883, 926-932`).
2. **Idempotence Discipline (`G5`, `R-SND-5` `E0405`, `R-SND-8` `E0408`):** Deterministic key/command builders (`idempotent fn`) and `retry` enforce `Idempotent` statically.
3. **Shard Isolation (`G2`, `R-SND-1` `E0401`, `R-SND-7` `E0407`):** Mutable globals do not exist, and `Cell[T]` cannot cross shard channels, preventing hidden shared-state races during replay.
4. **Structured Suspension & Termination (`G7`, `R-RVR-1` `E1101`, `R-CAN-2`):** Suspending loops cannot hide unbounded recursion, and cancellation checkpoints are compiler-inserted.

### 3.2 The `decide_step` Pure Orchestration Contract

Every durable workflow in `std/workflow` expresses its state-transition logic as a public function with an **empty effect row `[]`**:

```caiman
// Orchestration transition: ZERO effects allowed (no Net, Disk, Clock, Rand, Suspend, Spawn, Foreign[X]).
// `pub fn` is mandatory under R-EFF-2 so the checker cannot infer hidden effects.
// `WfState`, `WfEvent`, and `WfDecision` hold `Bytes`, so they MUST be `unique type` / `unique enum` (R-OWN-10, E0109).
pub fn decide_step(state: borrow WfState, ev: WfEvent): WfDecision
```

Writing `pub fn` (`R-EFF-2`, `prototype/src/checker.rs:6-8`) is mandatory because private `fn` declarations infer their effect set silently, whereas `pub fn` functions must declare every effect in their `with` clause. With no `with` clause, the compiler proves that `decide_step` and its entire transitive call graph perform **zero** effects (`[]`).

```caiman
// Error types used in Result[E, T] MUST implement `Error` (R-RES-1, E0501).
enum WfErr {
    MalformedEvent,
    PermanentDownstream,
    PoisonPillLimit,
    Poisoned,
    SchemaGap,
    InvalidTimerDuration,
    Corrupt,
    AuditFailed,
}

impl Error for WfErr {
    code: "E_WF",
    retryable: false,
    personal: false,
}

unique type WfState {
    step_seq: Int,
    status: Int,
    // Deterministic PRNG seed derived from SHA-256(workflow_id || step_seq); never from Rand.
    det_seed: Bytes,
    // User payload serialized as Bytes; sensitive strings stay wrapped in Classified[Str].
    user_payload: Bytes,
}

// Journaled inputs delivered to `decide_step`; holds Bytes/Classified[Str], so `unique enum` (R-OWN-10).
unique enum WfEvent {
    Started(Int, Bytes),                          // (logical_ts_ms, initial_input)
    ActivityOk(Int, Bytes),                       // (step_seq, result_bytes)
    ActivityErr(Int, WfErr),                      // (step_seq, err)
    TimerFired(Int, Int),                         // (timer_id, logical_ts_ms)
    SignalArrived(Int, Classified[Str], Bytes),   // (signal_id, sender_pii, payload)
    ChildDone(Int, Bytes),                        // (child_seq, child_result)
}

// Exhaustive tag-switched ADT (core identity feature 1; R-MAT-2 E1407, R-OWN-10 E0109).
unique enum WfDecision {
    RunActivity(ActivityCmd),
    ArmTimer(TimerCmd),
    SpawnChild(ChildCmd),
    AwaitSignal(SignalSpec),
    Compensate(CompSpec),
    Complete(Bytes),
    FailPermanent(WfErr),
}
```

#### Compile-Fail Determinism & Privacy Proofs (`E0301` and `E0406`)

All nondeterministic inputs—logical timestamps (`logical_ts_ms: Int`), deterministic PRNG seeds, external signals, timer firings, and activity results—enter `decide_step` **only inside the journaled `WfEvent` value**. Attempting any side effect inside `decide_step` (or any callee) fails compilation with **`E0301`**, and leaking a `Classified[Str]` payload to a log/print sink fails with **`E0406`**:

```caiman
// COMPILE-FAIL EXAMPLES inside `pub fn decide_step(state: borrow WfState, ev: WfEvent): WfDecision`

let t = wall_clock_ms();                 // E0301: effect `Clock` not declared (R-EFF-1)
let r = rand(100);                       // E0301: effect `Rand` not declared (R-EFF-1)
let c = tcp_connect("10.0.0.1", 5432);   // E0301: effects `Net, Suspend` not declared (R-EFF-1)
let f = file_open("/tmp/wf.state");      // E0301: effect `Disk` not declared (R-EFF-1)
let h = spawn background_sync();         // E0301: effect `Spawn` (plus callee effects) not declared (R-EFF-1)
print(sender_pii);                       // E0406: Classified[Str] is not Loggable (R-SND-6)
```

Because `decide_step` takes `borrow WfState` and a journaled `WfEvent` with `[]` effects, replaying the same journal prefix in the interpreter, MIR, or native C (`gcc -O2`) produces bit-identical `WfDecision` values.

### 3.3 Decoupled Two-Layer Activity Architecture (Compiles Today on `c2640f500`)

Under `R-SND-8` (`prototype/src/types.rs:1368-1431`), an `idempotent fn` may call only pure builtins or functions marked `Idempotent`, and may never use `Clock` or `Rand`. On `c2640f500`, `builtin_marker` (`prototype/src/types.rs:12694-12714`) classifies:

- **`Some(true)` (`Idempotent`):** `bytes_*`, `vec_*`, `parse_int`, `int_str`, `parse_float`, `sqrt`, `abs`, `float_bits`, `float_from_bits`, `classify`, `Ok`, `Err`, `Some`, `None`, `decode`.
- **`Some(false)` (Non-`Idempotent`):** `wall_clock_ms`, `monotonic_ms`, `runtime_stat`, `rand`, `net_call`, `disk_write`, `disk_sync`, `send`, `recv`, `try_recv`, `cancel`, `yield`, `race`, `tcp_*`, `file_*`, `dir_*`, `eprint`, `raw_line`.

Because `R-SND-4` (`E0404`) is reserved and `Registry[K, F]` does not parse `idempotent fn` in `F`, `std/workflow` cleanly decouples **deterministic key/command derivation** from **effectful transport execution** in two layers that compile on `c2640f500` today:

1. **Layer 1 — Pure `idempotent fn` Key & Command Builder (`E0408` + `opaque` `IdempotencyKey`):**
   - `IdempotencyKey` is a `unique type` holding a `32 B` SHA-256 digest of `workflow_id || step_seq`, listed in `opaque` inside `std/workflow/caiman.toml`. External packages cannot construct or forge an `IdempotencyKey` (`E0706`, `R-VIS-6`).
   - Inside `idempotent fn build_charge_cmd(...)`, `R-SND-8` (`E0408`) guarantees at compile time that no `Clock`, `Rand`, `spawn` of a non-idempotent target, `?`/`with` non-idempotent `Convert::convert`, or non-idempotent `StaticCall` can contaminate key or frame construction.
2. **Layer 2 — Effectful Transport Adapter (`sealed trait IdempotentActivity` + `opaque IdempotentWitness` + `Registry`):**
   - Transport adapters in `std/actor_mesh`, `std/httpnet`, and `std/postgres` (`pg_fenced_tx`) perform `with Net, Suspend` (or `with Disk`) I/O by accepting `borrow IdempotencyKey` and `borrow IdempotentWitness` (`E0706` outside `std/workflow`), forwarding the key on the wire (`Idempotency-Key` HTTP header, `caiman_idem` row in `pg_fenced_tx`, or `broker/s1` sequence).
   - Adapters are registered in a closed-world `Registry[Int, ActivityFn]` (`prototype/src/parser.rs:1121-1168`; duplicates fail compile-time with `E0612`):

```caiman
// Layer 1 (pure, idempotent): builds deterministic request bytes.
// Any call to `wall_clock_ms()`, `rand()`, `tcp_connect()`, or `spawn` fails compile-time with E0408.
idempotent fn build_charge_cmd(
    key: borrow IdempotencyKey,
    order_id: Int,
    amount_cents: Int,
): Bytes {
    encode_charge_frame(key, order_id, amount_cents)
}

// Layer 2: sealed trait + static Registry dispatch (core identity features 1 & 2, R-TRT-10, R-TRT-11).
sealed trait IdempotentActivity {
    fn execute(
        borrow self,
        key: borrow IdempotencyKey,
        witness: borrow IdempotentWitness,
        payload: borrow Bytes,
    ): Result[ActivityErr, Bytes] with Net, Suspend;
}

registry ACTIVITIES: Registry[Int, fn(borrow IdempotencyKey, borrow Bytes): Result[ActivityErr, Bytes] with Net, Suspend] {
    1 => charge_http_adapter,
    2 => reserve_pg_adapter,
    3 => refund_http_adapter,
};
```

- Because `retry(f)` (`prototype/src/types.rs:11645-11675`) requires a 0-argument, non-generic `idempotent fn` (`E0405` / `E1403` / `E1402`), transport retries inside `std/workflow` are driven iteratively by the engine's `ActivityScheduled` / `ActivityFailed` journaled state machine with `B-596` backoff timers rather than recursive `retry` calls (also avoiding `RT1-02` / `B-2301`).
- **Open Decision `O1` (`R-SND-4`, `E0404`):** Retain this two-layer builder + `opaque` witness split today, migrating to `R-SND-4` L0–L3 marker claims (`lang audit`) if scheduled later.

---

# Part 2: `std/workflow` Durable Execution Engine

## 4. Package Architecture, `WFJ1` Binary Journal & `CMSNAP01` Snapshots

### 4.1 Package Manifest (`std/workflow/caiman.toml`) & Module Layout

`std/workflow` is a Layer 2 stdlib package (`docs/design/STDLIB_LAYERS.md`; `docs/spec/PACKAGES.md`):

```toml
package = "workflow"
layer = 2
depends = ["std"]
shared = ["std"]
exposes = [
    "IdempotencyKey",
    "IdempotentWitness",
    "WfJournalHandle",
    "WfId",
    "WfEvent",
    "WfDecision",
    "WfErr",
    "ActivityErr",
    "ActivityCmd",
    "TimerCmd",
    "ChildCmd",
    "SignalSpec",
    "CompSpec",
    "CompensationEntry",
    "decode_versioned_state",
    "WfEngine",
    "wf_engine_new",
    "wf_step",
    "wf_recover",
    "wf_checkpoint",
    "wf_derive_idem_key",
]
opaque = ["IdempotencyKey", "IdempotentWitness", "WfJournalHandle"]

[limits]
max_exposed = 80
max_fn_lines = 60
max_nesting = 4
max_params = 6
max_file_lines = 500
```

**Manifest Layering & `E1504` Compatibility (`prototype/src/pkg.rs:1355-1367`):** `E1504` enforces `dep.layer < pkg.layer` whenever both packages declare `layer`. With `std/caiman.toml` at `layer = 1`, keeping `std/workflow/caiman.toml` at `layer = 2` (like `std/tls`, `std/sqlite`, `std/crypto`, `std/h2`) allows direct dependence on `"std"` (`std/data.cm`, `std/streamstore.cm`, `std/kafka.cm`, `std/kafkanet.cm`, `std/classified.cm`, `std/audit.cm`, and `B-596` timers) while receiving `std/actor_mesh`, `std/lease`, and `std/postgres` (`pg_fenced_tx`) bindings from a Layer 3+ host package via traits/adapters (or setting `workflow` at `layer = 4` if those packages are direct manifest dependencies).

| Module | Owns | Underlying Caiman Dependencies |
|---|---|---|
| `std/workflow/journal.cm` | `WFJ1` 52-byte big-endian codec, `WfJournalHandle`, per-workflow `seq_no` check, Kafka v2 framing, `(producerId, producerEpoch)` mapping, `CMSNAP01` packing (`WfSnapshotBody`) | `broker/s1` (`wf.<kind>`, `snap.wf.<kind>`), `std/kafka.cm`, `std/kafkanet.cm`, `std/streamstore.cm`, `std/data.cm` (`crc32c`, `bytes_hash64`), `std/lease` |
| `std/workflow/timer_wheel.cm` | 4-level coarse hierarchical timer wheel (`1 s / 1 min / 1 h / 1 day`, up to `32 days`), durable `TimerArmed` / `TimerFired`, `--test-clock` `O(1)` advance | `B-596` 4-ary min-heap deadline timer (`wait_deadline_ns`), `rt_dl_virt_clock` (`runtime/rt_reactor.h:148`) |
| `std/workflow/saga.cm` | `CompensationEntry` LIFO stack, reverse unwind state machine, bounded exponential backoff, `CompPoisonPill` DLQ + `CAIMAUD1` audit emission | `std/audit.cm`, `std/classified.cm`, `Registry[Int, CompTransportFn]` |
| `std/workflow/schema.cm` | Pure per-version upcaster functions (`fn upcast_vN_to_vM`) + `Registry[Int, F]` decoder chain, fail-closed gap rejection | `Registry[K, F]` (core identity feature 2), exhaustive `match` (core identity feature 1) |
| `std/workflow/engine.cm` | Single-writer slot-actor `WfEngine` loop, pure `decide_step` dispatch, 4,096-entry SwissTable dedup window (`B-2392`), child `CAMF` ask/cancel, external signals, `pg_fenced_tx`, `term_signal()` drain | `std/actor_mesh` (`CAMF`, `Channel[Envelope]` cap `256`), `std/lease` (3-voter slot leases), `std/postgres` (`pg_fenced_tx`), `term_signal()` (`B-2412`) |

```mermaid
flowchart TB
    subgraph Caller["Application / Gateway (Layer 3+)"]
        Decide["Pure decide_step(borrow WfState, WfEvent): WfDecision<br/>(0 effects: no Net/Disk/Clock/Rand/Suspend)"]
        Act["Activity / Compensation Adapter<br/>(with Net, Suspend + opaque IdempotencyKey/Witness)"]
    end

    subgraph Engine["std/workflow (WfEngine Slot-Actor Riverflow)"]
        Eng["engine.cm: Single-writer slot mailbox<br/>(Channel[Envelope] cap 256, 4,096-entry dedup table)"]
        Jrn["journal.cm: WFJ1 52 B codec + CMSNAP01 codec"]
        Whl["timer_wheel.cm: 4-level wheel (1s..32d)"]
        Sag["saga.cm: LIFO CompensationEntry + Poison-Pill DLQ"]
        Sch["schema.cm: schema_ver + Registry upcaster chain"]
    end

    subgraph Infra["Caiman Distributed Primitives"]
        Lease["std/lease: 3-voter slot/<n> epoch e<br/>(self-fence TTL*(1-rho)-delta)"]
        Broker["broker/s1: wf.<kind> & snap.wf.<kind><br/>(2-of-3 quorum, group commit, error 45/47)"]
        Pg["std/postgres: pg_fenced_tx<br/>(caiman_fence + caiman_idem)"]
        Timer["B-596: 4-ary min-heap wakeup<br/>(rt_dl_virt_clock under --test-clock)"]
    end

    Caller --> Eng
    Decide --> Eng
    Eng --> Jrn
    Eng --> Whl
    Eng --> Sag
    Eng --> Sch
    Eng --> Act
    Eng <-->|"lease_epoch e"| Lease
    Jrn -->|"Produce acks=all<br/>(producerId, producerEpoch, baseSequence)"| Broker
    Jrn -->|"CMSNAP01 (cfg_digest = hash(kind))"| Broker
    Act -->|"fenced SQL side-effects"| Pg
    Whl -->|"next fire_at_ms"| Timer
```

### 4.2 Binary Journal Record Format (`WFJ1`)

- **Topic & Partitioning:** Partition `p = bytes_hash64(workflow_id) % P` on `broker/s1` topic `wf.<kind>`. All events for one `workflow_id` map to partition `wf.<kind>/<p>`, owned exclusively by the slot-actor holding `std/lease` for `slot(p)`.
- **Batching & Quorum (`acks=all`):** `WFJ1` records travel inside Kafka v2 record batches (`std/kafka.cm`, `acks=all`). `broker/s1` runs `group_commit` (`docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §6), advancing the High Watermark (**HW**) only once the batch is durable via `fdatasync` on **2 of 3** replicas.

Every `WFJ1` record has a fixed **52-byte big-endian header** (`[0..52)`) followed by `payload_len` bytes (`[52..52 + payload_len)`):

| Byte Offset | Size (B) | Field | Type / Encoding | Constraints & Semantics |
|---|---:|---|---|---|
| `[0..4)` | 4 | `magic` | `u32` big-endian | Fixed `0x57464A31` (`"WFJ1"`). Any mismatch fails decode immediately (`WfErr::Corrupt`). |
| `[4..8)` | 4 | `crc32c` | `u32` big-endian | `crc32c(rec, 8, 44 + payload_len)` covering `[8..52 + payload_len)`. Verified before decoding any field. |
| `[8..10)` | 2 | `record_kind` | `u16` big-endian | Enum code `1..13` (below). Any code outside `1..13` fails closed. |
| `[10..12)` | 2 | `schema_ver` | `u16` big-endian | Payload schema version (`>= 1`); feeds `schema.cm` `Registry` upcaster chain (`R-DER-6` `Upcast`-ready). |
| `[12..16)` | 4 | `flags` | `u32` big-endian | Must be `0` in v1 (non-zero fails closed). |
| `[16..32)` | 16 | `workflow_id` | `[u8; 16]` | 128-bit workflow instance ID; verified against target workflow during replay. |
| `[32..40)` | 8 | `seq_no` | `u64` big-endian | Strictly monotonic per `workflow_id` (`1, 2, 3, ...`; `0` invalid). Gaps or backward steps fail stop. |
| `[40..48)` | 8 | `logical_ts_ms` | `u64` big-endian | Journaled orchestration timestamp (ms). Replay passes this value to `decide_step`, never live clock reads. |
| `[48..52)` | 4 | `payload_len` | `u32` big-endian | Hard-capped at `<= 1_048_576` (`1 MiB`), well below `RT_BYTES_MAX = 268_435_456` (`runtime/rt_bytes.h:8`) to prevent oversized-allocation aborts. |
| `[52..52+payload_len)` | `payload_len` | `payload` | `Bytes` | Versioned record body; sensitive fields remain `Classified[T]`-wrapped or redacted prior to persistence/logging. |

Total record size is bounded in `[52, 1_048_628]` bytes.

| Code | `record_kind` | Emitted When | Payload Contents |
|---:|---|---|---|
| `1` | `Start` | New workflow instance accepted | `workflow_kind_id`, initial input `Bytes` (`schema_ver`), parent `workflow_id` (or zeros), caller `idem_key` (`16 B`) |
| `2` | `ActivityScheduled` | `decide_step` returns `RunActivity` | `step_seq`, `activity_id`, `IdempotencyKey` (`32 B`), encoded request frame |
| `3` | `ActivityCompleted` | Activity transport returns `Ok(res)` | `step_seq`, `IdempotencyKey` (`32 B`), result `Bytes` |
| `4` | `ActivityFailed` | Activity transport returns `Err(e)` | `step_seq`, `error_code`, `retryable: Bool`, `attempt`, redacted error metadata |
| `5` | `TimerArmed` | `decide_step` returns `ArmTimer` | `timer_id: u64`, `fire_at_ms: u64` (plus `delay_ms: u64` and `wall_anchor_ms: u64` for cross-reboot residual recovery) |
| `6` | `TimerFired` | `timer_wheel` pops expired `timer_id` | `timer_id: u64`, `fired_at_ms: u64` |
| `7` | `SignalReceived` | Deduplicated external webhook/signal arrives | `signal_id` (`16 B`), `signal_kind`, signal payload `Bytes` |
| `8` | `ChildSpawned` | `decide_step` returns `SpawnChild` | `child_wf_id` (`16 B`), `child_kind`, initial input `Bytes` |
| `9` | `ChildCompleted` | Child slot replies with terminal outcome | `child_wf_id` (`16 B`), terminal status (`Ok`/`Err`/`Cancelled`), result `Bytes` |
| `10` | `CompPushed` | Forward step registers reverse undo | `step_seq`, `handler_id`, `IdempotencyKey` (`32 B`), `max_attempts`, undo payload `Bytes` |
| `11` | `CompApplied` | LIFO compensation succeeds (`Ok`) | `step_seq`, `IdempotencyKey` (`32 B`), `attempts` |
| `12` | `CompPoisonPill` | Compensation fails past `max_attempts` | `step_seq`, `handler_id`, `attempts`, last `error_code`, `CAIMAUD1` audit ref |
| `13` | `Completed` | `Complete(out)` / `FailPermanent(err)` / unwound | Terminal status tag, output or terminal `WfErr` code |

### 4.3 Kafka `baseSequence` vs `WFJ1.seq_no` Separation & 30-Day Epoch Wraparound

1. **Per-Partition Slot-Actor `baseSequence` (Kafka v2 Header):**
   - Multiple `workflow_id` instances hash into one `wf.<kind>/<p>` partition driven by one slot-actor riverflow, which maintains a contiguous `i32` `baseSequence` per `(producerId, producerEpoch, partition)`.
   - `broker/s1` validates `baseSequence` before append: duplicates within the last 5 entries return the original offset (transport idempotence), while gaps fail with **error 45 `OUT_OF_ORDER_SEQUENCE_NUMBER`**.
2. **Per-Workflow `WFJ1.seq_no` (`[32..40)`):**
   - Each `workflow_id` maintains its own contiguous `u64` sequence `1, 2, 3, ...` (`WfState.last_seq_no`). Interleaved batches on `wf.<kind>/<p>` advance `baseSequence` (`100, 101, 102`) while individual `WFJ1.seq_no` streams advance independently per workflow (`(wf_A, 1)`, `(wf_B, 42)`, `(wf_A, 2)`). Replay enforces `ev.seq_no == wf.last_seq_no + 1` per workflow.
3. **30-Day `producerEpoch` Wraparound & 3-Layer Zombie Fencing:**
   - Across 30 days (`2,592,000,000 ms`), rolling upgrades and failovers push `lease_epoch` (`u64`) up monotonically. Following `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §4 and `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` §10.4, the 15-bit signed-positive Kafka `producerEpoch` (`0..32767`) never wraps backward into a stale epoch:
     - `producerId = slot_id * 2^20 + (lease_epoch >> 15)`
     - `producerEpoch = lease_epoch & 0x7FFF`
   - The fence family stored by `broker/s1` is `producerId >> 20` (`= slot_id`). At `lease_epoch = 32,767 -> 32,768`, `(slot_id * 2^20 + 1, 0) > (slot_id * 2^20 + 0, 32767)` lexicographically, supporting up to `2^35` (`> 34 billion`) lease transitions per slot without `i16` overflow or fence inversion.
   - **Three independent zombie fences:** (1) `std/lease` self-fence stops local writes past `t_send(Accept) + TTL*(1-rho) - delta`; (2) `broker/s1` rejects stale `(producerId, producerEpoch)` batches with **error 47 `INVALID_PRODUCER_EPOCH`** (and minority brokers cannot reach 2-of-3 HW); (3) `std/postgres` `pg_fenced_tx` runs `UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2`, rolling back with `Err(PgError::Fenced)` if a newer epoch already committed.

#### Crash-Atomic Ordering & Corruption Policy (`FAILURE_MODEL.md` Rules 10–11)

1. **No Uncommitted Visibility:** `WfEngine` commits `WFJ1` via `Produce (acks=all)` and waits for 2-of-3 `HW` confirmation *before* mutating `WfState` or invoking `decide_step`. Uncommitted records above `HW` are truncated on leader change and never seen on replay.
2. **Corrupt CRC Before `HW` -> Fail Stop (`Rule 10`):** Bad `magic`, bad `crc32c`, or `payload_len > 1 MiB` at or below `HW` returns `Err(WfErr::Corrupt)` and fails stop without skipping records.
3. **Torn Tail Beyond `HW` -> Truncate (`Rule 11`):** Partial writes beyond `HW` after power loss fail tail CRC during windowed recovery and are truncated to the last valid offset, followed by `fdatasync` + `dir_sync`.
4. **Transport Desync Hygiene:** `std/kafkanet.cm` poisons connection slot 4 on negative framing errors (`RT3-04` / `B-2304`), and `payload_len <= 1 MiB` prevents `RT_BYTES_MAX` traps (`RT3-05` / `B-2302`).

### 4.4 `CMSNAP01` Snapshots (`snap.wf.<kind>`) & Log Compaction

To bound failover replay under **`< 30 ms` p99** `(unverified)` for 30-day workflows, `WfEngine` checkpoints snapshots to compacted topic `snap.wf.<kind>` via `ss_snap_encode` (`std/streamstore.cm:170-189`, `SS_HDR = 80`, `88 + state_len` bytes total):

| Slot | Byte Offset | `std/streamstore.cm` Field | `std/workflow` Assignment & Invariant |
|---:|---:|---|---|
| `0` | `[8..16)` | `SS_MAGIC` | `4849623969316220977` (`"CMSNAP01"`). Verified by `ss_snap_decode` (`std/streamstore.cm:200`). |
| `1` | `[16..24)` | `SS_FORMAT` | `1` (container format version, separate from `WfSnapshotBody.schema_ver`). |
| `2` | `[24..32)` | `gen` | `lease_epoch` (clamped `<= SS_LIM = 2^62 - 1`) of snapshot writer. |
| `3` | `[32..40)` | `partition` | `bytes_hash64(workflow_id) % P` (`_ss_slot_part_ok`). |
| `4` | `[40..48)` | `resume` | `last_seq_no` (`WFJ1.seq_no`) reflected in snapshot; replay applies only `seq_no > resume`. |
| `5` | `[48..56)` | `input_chk` | `crc32c(workflow_id, 0, 16)` binding frame to exact `workflow_id`. |
| `6` | `[56..64)` | `cfg_digest` | **Invariant per workflow kind:** `bytes_hash64(workflow_kind_id)`. **MUST NOT** vary across compatible schema versions (`v1`, `v2`, ...). |
| `7` | `[64..72)` | `rule_digest` | Digest of registered activity/compensation handler IDs. |
| `8` | `[72..80)` | `nrec` | Active LIFO compensation stack depth (`>= 0`). |
| `9` | `[80..88)` | `state_len` | Byte length of `WfSnapshotBody` (`== n - SS_HDR`, checked at `std/streamstore.cm:203`). |

**Why `slot 6 (cfg_digest)` MUST stay invariant across schema upgrades:** `ss_snap_decode(b, cfg_digest)` (`std/streamstore.cm:199-203`) returns `None` immediately when `slot 6 != cfg_digest`. If `cfg_digest` hashed `schema_ver`, a `v2` node would silently reject every valid `v1` snapshot *before* `schema.cm`'s `Registry` upcaster chain (`R-DER-6` `Upcast`-ready) could migrate it. Placing `schema_ver` at `[0..4)` of `WfSnapshotBody` preserves rolling upgrades while keeping `0600` private permissions (`runtime/rt_file.h:413`) and full slice bounds (`std/streamstore.cm:231-249`, `RT3-12`/`RT3-13` fixed):

```text
WfSnapshotBody [88..88 + state_len):
  [0..4)    u32   schema_ver          (workflow state schema version, >= 1)
  [4..8)    u32   flags               (0 reserved; bit 0 = unwinding, bit 1 = poisoned)
  [8..16)   u64   wal_resume_offset   (broker/s1 partition offset of last_seq_no for O(1) seek)
  [16..20)  u32   wf_state_len
  [20..)    Bytes wf_state_bytes      (user WfState encoded at schema_ver)
            u32   comp_count          (== SsSnap.nrec)
            ...   comp_entries[]      (step_seq u64 | handler_id u32 | max_attempts u16 | attempts u16 |
                                       idem_key [32 B] | payload_len u32 | payload Bytes)
            u32   timer_count
            ...   timer_entries[]     (timer_id u64 | fire_at_ms u64 | wheel_level u8 | flags u8)
            u32   dedup_table_len     (<= 4,096 entries in SwissTable v2 bytes; ~196 KiB cap (unverified))
            ...   dedup_table_bytes   (B-2392 SwissTable v2: (workflow_id, signal/cmd_id) -> cached reply)
            u32   child_count
            ...   child_entries[]     (child_wf_id [16 B] | child_kind_hash u64 | status u8 | last_seq u64)
```

- **Cadence & Compaction:** `WfEngine` snapshots every **1,000 `WFJ1` events** or **5 seconds** of active work, and on graceful `term_signal()` drain (`B-2412`) before `lease_release`. `broker/s1` `compact.cm` retains the latest `CMSNAP01` per `workflow_id` and deletes obsolete WAL segments only after copying forward active snapshot keys.

---

## 5. Durable Timers, LIFO Saga Compensation, Schema `Upcast`, Child Workflows & Signals

### 5.1 4-Level Coarse Hierarchical Timer Wheel (`std/workflow/timer_wheel.cm`)

| Level | Slots | Resolution | Span Covered | Overflow / Cascade Target |
|---|---:|---:|---:|---|
| `L0` | `64` | `1 s` (`1,000 ms`) | `0 .. 63 s` | Fires into `decide_step` queue |
| `L1` | `64` | `1 min` (`60,000 ms`) | `64 s .. 63 min 59 s` | Cascades into `L0` (`delta < 64 s`) |
| `L2` | `64` | `1 hour` (`3,600,000 ms`) | `64 min .. 63 h 59 m` | Cascades into `L1` (`delta < 64 min`) |
| `L3` | `32` | `1 day` (`86,400,000 ms`) | `64 h .. 32 days` (`2,764,800,000 ms`) | Cascades into `L2` (`delta < 64 h`) |

- **Zero Per-Tick Heap Allocations:** `TimerWheel` (`unique type`, `R-OWN-10`) pre-allocates `wheel_heads: Bytes` (`224 * 4 B = 896 B` `Int32` slot indices, `-1` = empty) and `timer_pool: Bytes` (`max_timers * 48 B` fixed-stride intrusive free-list nodes: `wf_id_lo`, `wf_id_hi`, `timer_id`, `fire_at_ms`, `seq_no`, `next_idx`, `flags`). Insert, cascade, and cancel (`O(1)` tombstone) perform `0` heap allocations.
- **30-Day Coverage & Reboot Safety:** `32 days = 2,764,800,000 ms > 30 days = 2,592,000,000 ms`. Durations `> 32 days` chain 30-day hops (`<= 31.7 y`); negative durations return `Err(WfErr::InvalidTimerDuration)`. Across host reboots, recovery computes `remaining_ms = clamp(fire_wall_ms - recovered_wall_ms, 0, delay_ms)` before re-arming monotonic `wait_deadline_ns`, preventing backward NTP steps from stretching or negative-wrapping a timer.
- **Journal-Before-Arm & Journal-Before-Fire:** `WFJ1` `TimerArmed` commits at 2-of-3 `HW` *before* inserting into `TimerWheel` and registering the **single** earliest next-deadline wakeup (`wait_deadline_ns = next_fire_ms * 1_000_000`) on the `B-596` 4-ary min-heap. When no timer is armed, the shard registers **0** timers and wakes **0** times per day. Upon expiration, `WFJ1` `TimerFired` commits at 2-of-3 `HW` *before* `decide_step` sees `WfEvent::TimerFired`.

#### Bypassing `net_deadline` (`10^12 ms`) & `TestClock` `< 5 ms` Jumps

- **Why `net_deadline` MUST NOT carry durable sleeps:** `runtime/rt_net.h:8-12` (`R-IO-2`, `docs/spec/STD_BUILTINS.md:188`) clamps `net_deadline(ms)` at `RT_NET_DEADLINE_MAX_MS = 1_000_000_000_000` (`10^12 ms`) and binds deadlines exclusively to socket descriptors (`tcp_*`, `stdin_read`). Routing durable sleeps through `net_deadline` would lose timers across socket reconnects/failovers and hit the pre-`B-596` `O(N)` scan (`runtime/rt_reactor.h:158-189`). Durable sleeps bypass `net_deadline` entirely and use `TimerWheel` + `B-596` `wait_deadline_ns`.
- **`--test-clock` `O(1)` Jump:** `test_clock_advance(ms)` (`runtime/rt_testclock.h:27-32`, `R-CLK-3`) advances `rt_tc_off` directly (`0 <= ms <= 2^52 - rt_tc_off` ≈ 142,000 years) and runs `rt_dl_expire()`. A 30-day jump (`2,592,000,000 ms`) skips empty wheel buckets via `O(1)` bitmask scans with `0` intermediate wakeups, completing a 30-day multi-step saga in **`< 5 ms` wall-clock time `(unverified)`** (`P-W1`).

### 5.2 Reverse-Order LIFO Saga Compensation & Poison-Pill Quarantine (`std/workflow/saga.cm`)

```caiman
unique type CompensationEntry {
    step_seq: Int,              // forward seq_no that registered this undo step
    handler_id: Int,            // static key into Registry[Int, CompTransportFn]
    idem_key: IdempotencyKey,   // opaque 32 B SHA-256(workflow_id || step_seq || "comp")
    payload: Bytes,             // pure deterministic undo request bytes
    attempts: Int,              // persisted retry count (0..max_attempts)
    max_attempts: Int,          // bounded poison-pill cap (default: 8, Open Decision O4)
}
```

1. **Crash-Atomic `CompPushed` Before Forward Execution:** When a forward step carries a compensating action, `engine.cm` commits `WFJ1` `CompPushed` (`record_kind = 10`) together with or strictly before `ActivityScheduled` (`record_kind = 2`) at 2-of-3 `HW` *before* dispatching the forward activity. Even if the pod crashes after the downstream mutation succeeds and before `ActivityCompleted` is journaled, replay restores the `CompensationEntry` onto the LIFO stack.
2. **Strict LIFO Unwind & Two-Layer Idempotence:** On `FailPermanent`, state transitions to `Unwinding` and pops `stack[len - 1]` strictly LIFO. Compensation payloads and `IdempotencyKey` are built in `idempotent fn` (`E0408`), executed via `Registry[Int, CompTransportFn]` (`E0612`), and committed as `WFJ1` `CompApplied` (`record_kind = 11`) at `HW` *before* popping the entry (`R-CAN-1` `E0119` satisfied by binding `Bytes` locals before suspending; verified by `prototype/src/mir_verify.rs:714-730`).
3. **Poison-Pill Quarantine (`max_attempts = 8`, `O4`):** Transient failures increment `attempts` and park on `TimerWheel` with capped seeded exponential backoff (`base_ms * 2^(attempts - 1) + det_jitter_ms`, clamping shift depth to prevent `R-RES-5` overflow). Once `attempts >= max_attempts` (or `retryable == false`), the engine commits `WFJ1` `CompPoisonPill` (`record_kind = 12`), moves the workflow to terminal `Poisoned` (DLQ), emits a `CAIMAUD1` audit record (`std/audit.cm`, zero unwrapped `Classified` PII per `E0406`), and **releases the riverflow slot** so healthy workflows on the shard experience `0` starvation or infinite spin.

### 5.3 Workflow Schema Versioning (`std/workflow/schema.cm`, `@schema(v)` + `Registry` Upcaster Chain)

On `c2640f500`, `trait_def` and `trait_impl` (`prototype/src/parser.rs:1224-1267`) require `{` immediately after `trait <name>` and `for` immediately after `impl <trait_name>`, so generic traits such as `trait Upcast[Old, New]` / `impl Upcast[V1, V2] for V1` are **not supported yet** (`0` occurrences of `Upcast` in `prototype/src/*.rs`, and `R-DER-6` / `E1002` automation is unimplemented). `schema.cm` therefore implements versioned migration in valid `c2640f500` pure Caiman today (`+0` keywords, `+0` error codes), while keeping the wire framing ready for future `R-DER-6` syntax:

```caiman
// Valid c2640f500 pure-Caiman upcaster pattern (0 effects, deterministic across interpreter and C).
fn upcast_v1_to_v2(old: borrow StateV1): StateV2 {
    StateV2 { order_id: old.order_id, currency: "USD", amount_cents: old.amount_cents }
}

fn step_v1_to_v2(raw_v1: borrow Bytes): Result[WfErr, Bytes] {
    let v1 = decode_state_v1(raw_v1)?;
    let v2 = upcast_v1_to_v2(v1);
    Ok(encode_state_v2(v2))
}

registry UPCAST_STEPS: Registry[Int, fn(borrow Bytes): Result[WfErr, Bytes]] {
    1 => step_v1_to_v2,
};

// Future R-DER-6 compiler syntax (NOT parsed on c2640f500; parser.rs:1224-1267):
//   trait Upcast[Old, New] { fn upcast(old: Old): New; }
//   impl Upcast[StateV1, StateV2] for StateV1 { ... }
```

- When `@schema(v)` (`R-META-1`) and `R-DER-4`/`R-DER-6` derivation land, workflow state types annotate `@schema(v)` directly; today `WFJ1[10..12)` and `WfSnapshotBody[0..4)` carry the explicit `schema_ver` header while `CMSNAP01` `slot 6 (cfg_digest)` stays invariant (`hash(workflow_kind_id)`).
- Because `Registry[Int, F]` requires one concrete non-generic function type `F` (`R-TRT-11`, `E0612`), `schema.cm` registers sequential per-version steps `fn(borrow Bytes): Result[WfErr, Bytes]` keyed by source version `v => step_v_to_v1`.
- `decode_versioned_state(raw, ver, current_ver)` walks `ver -> ... -> current_ver`. Unknown future versions (`ver > current_ver`), `ver <= 0`, or missing intermediate upcasters (`None` from `UPCAST_STEPS`) **fail closed** (`Err(WfErr::SchemaGap)` / `Err(WfErr::MalformedEvent)`, matching `R-DER-6` `E1002`; never silently zero-filling fields).

### 5.4 Child Workflows & External-Signal Awaits (`std/workflow/engine.cm`)

1. **Child Workflows (`CAMF` `Ask` / `Cancel`):** `SpawnChild` deterministically derives `child_wf_id` from `(parent_wf_id, seq_no)`, commits `WFJ1` `ChildSpawned` (`record_kind = 8`) at 2-of-3 `HW`, and sends `CAMF` `kind=1 (Ask)` over `std/actor_mesh` to `hash(child_wf_id) % 256`. On child completion, the parent commits `ChildCompleted` (`record_kind = 9`) before waking `decide_step`. Parent cancellation or `Unwinding` sends `CAMF` `kind=7 (Cancel)` to active children (`NotOwner` redirects on lease epoch changes). On `SIGTERM` (`term_signal()`, `B-2412`), the mesh host pauses dispatch, flushes atomic `CMSNAP01` checkpoints, and calls `lease_release`.
2. **External Signals (3DS Webhooks / Compliance Approvals):**
   - Each slot actor owns a bounded `Channel[Envelope]` (capacity `256`, overflow policy `Fail` per `R-CHN-1` `E1201` and `R-CHN-4` `E1204`). Saturation immediately rejects with `Overloaded` (gateway HTTP `503 Retry-After`), preventing unbounded queue growth.
   - Each actor maintains a fixed 4,096-entry SwissTable v2 (`B-2392`, `0` steady-state allocations, persisted in `WfSnapshotBody`) keyed by `(workflow_id, signal_id)` (`32 B`). Duplicate webhook retries return the cached `Ack` in `O(1)` without re-invoking `decide_step`.
   - Sensitive webhook fields (cardholder PAN fragments, compliance notes, national IDs) MUST arrive wrapped in `Classified[Str]` / `Classified[Int]` (`E0406` blocks unmasked `print`/`log`; `E1401` blocks unredacted equality; `cls_mask_last` / audited `cls_reveal_str` required).
   - Non-duplicate signals commit `WFJ1` `SignalReceived` (`record_kind = 7`) at 2-of-3 `HW` *before* waking `decide_step`, establishing a strict total order between concurrent signals and timer expirations via `WFJ1.seq_no`.

```mermaid
sequenceDiagram
    autonumber
    participant Client as Gateway / Caller
    participant Eng as Workflow Engine (Slot Owner)
    participant TW as TimerWheel + B-596
    participant Brk as broker/s1 (2-of-3 Quorum)
    participant Pay as Payment / Shipping Reg
    participant DLQ as CAIMAUD1 + DLQ

    Client->>Eng: Start(OrderSaga v1, Classified[Card])
    Eng->>Brk: WFJ1 Start + CompPushed(ReleaseStock) + ActivityScheduled(ReserveStock)
    Brk-->>Eng: Quorum Ack (seq=1..3)
    Eng->>Pay: Registry.call(ReserveStock, idem_key_1)
    Pay-->>Eng: Ok(Reserved)
    Eng->>Brk: WFJ1 ActivityCompleted + CompPushed(VoidAuth) + TimerArmed(30d_Expiry)
    Brk-->>Eng: Quorum Ack (seq=4..6)
    Eng->>TW: Insert 30d Timer into L3 (day ring) + arm single wait_deadline_ns

    alt 3DS Webhook arrives within 30 days
        Client->>Eng: CAMF Signal(3ds_approved, signal_id)
        Note over Eng: Channel cap=256; 4,096-entry SwissTable dedup check
        Eng->>Brk: WFJ1 SignalReceived (seq=7)
        Brk-->>Eng: Quorum Ack
        Eng->>TW: Cancel 30d Timer (O(1) flag)
        Eng->>Eng: decide_step (0 effects) -> Complete or next step
    else 30-day timer expires (or --test-clock jumps 30d in < 5 ms (unverified))
        TW-->>Eng: TimerFired (30d_Expiry)
        Eng->>Brk: WFJ1 TimerFired (seq=7) -> FailPermanent(Expired)
        Brk-->>Eng: Quorum Ack
        Note over Eng: Switch to Unwinding (strict LIFO: VoidAuth then ReleaseStock)
        Eng->>Pay: Registry.call(VoidAuth, comp_idem_2)
        Pay-->>Eng: Ok(Voided)
        Eng->>Brk: WFJ1 CompApplied(VoidAuth)
        Eng->>Pay: Registry.call(ReleaseStock, comp_idem_1)
        alt ReleaseStock succeeds
            Pay-->>Eng: Ok(Released)
            Eng->>Brk: WFJ1 CompApplied(ReleaseStock) + Completed(Unwound)
        else ReleaseStock fails >= max_attempts (8)
            Pay-->>Eng: Err(retryable=false or attempts==8)
            Eng->>Brk: WFJ1 CompPoisonPill (seq=N)
            Eng->>DLQ: Emit CAIMAUD1 Outcome + quarantine to Poisoned DLQ + release slot
        end
    end
```

---

# Part 3: `std/resilience` Zero-Allocation Fault-Tolerance Library

## 6. Package Contract, Zero-Allocation Invariants & Unified `ResilienceErr`

### 6.1 Package Manifest (`std/resilience/caiman.toml`)

```toml
package = "resilience"
layer = 2
depends = ["std"]
shared = ["std"]
exposes = [
    "ResilienceErr",
    "BreakerErr",
    "FullPolicy",
    "RateDecision",
    "RateLimiter",
    "BreakerState",
    "BreakerConfig",
    "ProbePermit",
    "CircuitBreaker",
    "AdaptiveLimiter",
    "ConcurrencyPermit",
    "BulkheadQueuePolicy",
    "BulkheadConfig",
    "Bulkhead",
    "BulkheadPermit",
    "IdempotentReadWitness",
    "gcra_new",
    "gcra_check_int_at",
    "gcra_check_slice_at",
    "gcra_check_int",
    "gcra_check_slice",
    "breaker_new",
    "breaker_allow_at",
    "breaker_allow",
    "breaker_finish_ok_at",
    "breaker_finish_ok",
    "breaker_finish_err_at",
    "breaker_finish_err",
    "breaker_drain_cancels",
    "breaker_state",
    "breaker_epoch",
    "permit_epoch",
    "adaptive_new",
    "adaptive_try_acquire",
    "adaptive_release",
    "adaptive_limit",
    "bulkhead_new",
    "bulkhead_try_acquire",
    "bulkhead_release",
    "hedged_read_call",
]
opaque = [
    "RateLimiter",
    "CircuitBreaker",
    "ProbePermit",
    "AdaptiveLimiter",
    "ConcurrencyPermit",
    "Bulkhead",
    "BulkheadPermit",
    "IdempotentReadWitness",
]

[limits]
max_exposed = 200
max_fn_lines = 60
max_nesting = 4
max_params = 6
max_file_lines = 500
```

Listing all handles, limiters, permits, and `IdempotentReadWitness` in `opaque` prevents external callers from forging permits, bypassing idempotency guards, or mutating internal `Bytes` tables (`E0706`, `R-VIS-6`).

### 6.2 Four Hot-Path Invariants

1. **0 heap allocations on the hot path:** All SwissTable v2 buffers (`gcra.cm`) and sliding rings (`breaker.cm`) are pre-allocated once in `*_new`. Steady-state checks, updates, acquires, releases, and rejections allocate `0` bytes.
2. **0 background timers:** Expiration, recovery cooldown, and rate refill compute lazily from monotonic timestamps with zero background riverflows or idle timer entries.
3. **0 OS mutexes or CAS loops (`G2`):** Every limiter/breaker/bulkhead is a single-shard `unique type` (`owned_record` per `R-OWN-10`, `R-VAR-1`) mutated via `var` parameters (`R-VAR-3`).
4. **Pure deterministic core + `with Clock` wrappers (`G3`):** `*_at(..., now_ns)` functions are pure (`[]` effects) for bit-identical replay and testing; convenience wrappers declare `with Clock` and convert `monotonic_ms() * 1_000_000`.

### 6.3 Unified Error Model (`R-RES-1`, `FAILURE_MODEL.md`)

```caiman
enum ResilienceErr {
    RateLimited(Int),     // retry_after_ns > 0 (HTTP 429 Retry-After)
    BreakerOpen(Int),     // retry_after_ns > 0 (fast-fail while Open)
    HalfOpenFull,         // HalfOpen probe concurrency saturated
    Overloaded(Int),      // retry_after_ms >= 1 (adaptive limiter shed -> HTTP 503 Retry-After)
    BulkheadFull(Int),    // retry_after_ms >= 1 (bulkhead concurrency + wait queue full -> HTTP 503)
    TableFull,            // GCRA fixed-capacity table full under Reject policy
    HedgeAborted,         // internal unwind/close marker (never leaked across close)
    InvalidConfig,        // constructor parameter out of domain bounds
    ClockOverflow,        // monotonic timestamp near INT64_MAX would overflow
}

impl Error for ResilienceErr {
    code: "E_RESILIENCE",
    retryable: true,
    personal: false,      // keys are integers/hashes; never holds Classified PII (R-SND-6 safe)
}

enum BreakerErr {
    AlreadyClosed,
    Unwound,
}

impl Error for BreakerErr {
    code: "E_BREAKER",
    retryable: true,
    personal: false,
}

impl Convert[BreakerErr, ResilienceErr] for BreakerErr {
    fn convert(self): ResilienceErr {
        match self {
            BreakerErr::AlreadyClosed => ResilienceErr::InvalidConfig,
            BreakerErr::Unwound => ResilienceErr::HalfOpenFull,
        }
    }
}
```

HTTP ingress (`std/httpnet.cm`) maps `RateLimited(ns)` to HTTP `429` (`Retry-After: max(1, (ns + 999_999_999) / 1_000_000_000)`) and `Overloaded(ms)` / `BulkheadFull(ms)` to HTTP `503 Service Unavailable` with `Retry-After: max(1, (ms + 999) / 1000)` with **0 heap allocations** on the rejection path (`no` string formatting). Foreign matches include a trailing `_` arm (`R-RES-6`, `E0506`).

---

## 7. GCRA Rate Limiter (`std/resilience/gcra.cm`)

### 7.1 Mathematical Model

GCRA tracks one 64-bit monotonic **Theoretical Arrival Time (`tat_ns: Int`)** per key instead of refilling tokens with timers:

- `rate_per_sec` is bounded to `1 <= rate_per_sec <= 1_000_000_000`, so `emission_ns = T = floor(1_000_000_000 / rate_per_sec) >= 1 ns`.
- `burst >= 0` is bounded by `burst <= (INT64_MAX / 2) / T`, so `burst_ns = tau = burst * T >= 0`.
- For an arrival at `now_ns >= 0` (unseen key initialized to `tat_ns = now_ns`):
  - `new_tat = max(now_ns, tat_ns)`
  - `delta = new_tat - now_ns` (always `>= 0` and `<= INT64_MAX`, so subtraction never overflows)
  - If `delta > tau`: **Reject** (`allowed = false`, `retry_after_ns = delta - tau > 0`); `tat_ns` unchanged.
  - Else (`delta <= tau`): check `new_tat <= INT64_MAX - T` (else `Err(ResilienceErr::ClockOverflow)`), set `tat_ns = new_tat + T`, and **Admit** (`allowed = true`, `retry_after_ns = 0`).

With `burst = B`, an idle key immediately admits `B + 1` back-to-back requests at the same `now_ns` and rejects request `B + 2` with `retry_after_ns = T`.

### 7.2 SwissTable v2 Layout (`56 + (26 + kw) * M`) & Inline `8 B` `tat_ns`

`RateLimiter` pre-allocates one fixed-capacity SwissTable v2 `Bytes` buffer via `hk_new(max_keys, key_width)` (`std/data.cm:1477-1490`, upgraded by `B-2392` in `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md:234-247`):

```text
[0,   48)               Header (6 x 8 B): n, S, M, kw, dead=0, tag=2
[48,  48 + S + 8)       CTRL: S 1-byte fingerprints + 8 B mirror
[IDX, IDX + 4*S)        IDX = 56 + S: 4-byte BE (entry_index + 1) per slot
[ENT, ENT + (kw+16)*M)  ENT = IDX + 4*S: M dense entries, each [ hash: 8 B | key: kw B | tat_ns: 8 B ]
```

For power-of-two `M >= 4` (`S = 2M`), the exact fixed footprint is **`56 + (26 + kw) * M` bytes**:
- At `kw = 8` (64-bit `Int` keys or 64-bit `bytes_hash64`/`str_hash64` digests): **`34 B/entry` marginal cost** (`34,872 B` for `M = 1,024`; `2.13 MiB` for `M = 65,536`).
- At `kw = 16` (128-bit UUID/IPv6 keys): **`42 B/entry` marginal cost**.
- `tat_ns` sits directly in the inline `8 B` value slot (`hk_value_at` / `hk_set_at`), requiring **0** auxiliary tables, **0** timers, and **0** steady-state heap allocations under `B-2392` (`hk_find_int`, `hk_upsert_int`, `hk_find_slice`, `hk_upsert_slice`).

### 7.3 Overflow-Safe Arithmetic, `1 ms` Resolution & Zero-Alloc Eviction

1. **Bounded Clock Conversion & `R-RES-5` Overflow Guards:** `monotonic_ms()` is checked against `MAX_MS_FOR_NS = 9_223_372_036_854` before `ms * 1_000_000`. Using subtraction (`new_tat - now_ns > tau`) plus pre-add saturation (`new_tat <= INT64_MAX - T`) guarantees `0` signed 64-bit overflow traps (`R-RES-5`).
2. **`1 ms` Resolution & 30-Day `--test-clock` Jumps:** Storing `tat_ns` in nanoseconds meters rates up to `10^9 req/s` even when multiple requests share one `1 ms` `monotonic_ms()` tick. Advancing `--test-clock` by `30 days` (`2,592,000,000 ms << 2^52 ms`) yields `now_ns > tat_ns`, restoring full burst in **`O(1)` time with `0` intermediate ticks**.
3. **Zero-Alloc Table-Full Policy (Prohibiting `hk_remove`, Open Decision `O5`):** Because `hk_remove` allocates a `kw + 16 B` scratch buffer to satisfy `R-BYT-3` (`E1409` aliasing rule in `std/data.cm:1633-1636`), `gcra.cm` **MUST NOT** call `hk_remove` on the hot path. At `hk_len(table) == max_keys`:
   - `FullPolicy::Reject` (fail-closed default): returns `Err(ResilienceErr::TableFull)` with `0` allocs and immunity to key-flood eviction attacks.
   - `FullPolicy::EvictExpired`: scans up to `EVICT_PROBE_BUDGET = 16` dense entries from rotating `lim.cursor` for an idle slot (`tat_ns <= now_ns`), replacing it in-place with `0` hot-path allocations (`hk_replace_at` or pre-allocated `kw + 16 B` scratch in `gcra_new`), or returns `Err(ResilienceErr::TableFull)` if all 16 probed entries remain active.

### 7.4 API Signatures & Worked Trace (`100 req/s`, `burst = 10`)

```caiman
enum FullPolicy { Reject, EvictExpired }

struct RateDecision {
    allowed: Bool,
    retry_after_ns: Int,   // 0 when allowed == true; > 0 when allowed == false
}

unique type RateLimiter {
    table: Bytes,          // SwissTable v2: 56 + (26 + kw) * M bytes
    emission_ns: Int,      // T = 1_000_000_000 / rate_per_sec (>= 1)
    burst_ns: Int,         // tau = burst * T (>= 0)
    policy: FullPolicy,
    cursor: Int,           // rotating eviction cursor in [0, M)
}

pub fn gcra_new(max_keys: Int, key_width: Int, rate_per_sec: Int, burst: Int, policy: FullPolicy): Result[ResilienceErr, RateLimiter]
pub fn gcra_check_int_at(lim: var RateLimiter, key: Int, now_ns: Int): Result[ResilienceErr, RateDecision]
pub fn gcra_check_slice_at(lim: var RateLimiter, key: borrow Bytes, off: Int, len: Int, now_ns: Int): Result[ResilienceErr, RateDecision]
pub fn gcra_check_int(lim: var RateLimiter, key: Int): Result[ResilienceErr, RateDecision] with Clock
pub fn gcra_check_slice(lim: var RateLimiter, key: borrow Bytes, off: Int, len: Int): Result[ResilienceErr, RateDecision] with Clock
```

Trace for `gcra_new(1024, 8, 100, 10, FullPolicy::Reject)` (`34,872 B`, `T = 10 ms`, `tau = 100 ms`) starting at `t0 = 1_000_000_000 ns`:

| Step | `now_ns` | Prior `tat_ns` | `delta = new_tat - now_ns` | Decision | Updated `tat_ns` |
|---|---|---|---:|---|---|
| Req #1 | `1_000_000_000` | *(absent)* | `0` | `allowed: true, retry_after_ns: 0` | `1_010_000_000` |
| Req #2..#11 | `1_000_000_000` | `1_010M..1_100M` | `10M..100M` | `allowed: true, retry_after_ns: 0` | `1_020M..1_110M` |
| Req #12 | `1_000_000_000` | `1_110_000_000` | `110_000_000` (`> 100M`) | `allowed: false, retry_after_ns: 10_000_000` | `1_110_000_000` (unchanged) |
| Req #13 (+10 ms) | `1_010_000_000` | `1_110_000_000` | `100_000_000` | `allowed: true, retry_after_ns: 0` | `1_120_000_000` |
| Req #14 (+30d jump) | `2_593_000_000_000_000` | `1_120_000_000` | `0` | `allowed: true, retry_after_ns: 0` | `2_593_000_010_000_000` |

**Design budget `(unverified)`:** `0` heap allocs and `<= 90` C instructions (`gcc -O2`) per check (`P-W2`).

---

## 8. Three-State Circuit Breaker (`std/resilience/breaker.cm`)

### 8.1 Algebraic State Machine & `960 B` Sliding Ring

```caiman
enum BreakerState {
    Closed,
    Open(Int),                   // until_ns: monotonic ns when Open cooldown expires
    HalfOpen(Int, Int, Int),     // in_flight_probes, probe_successes, epoch
}
```

```mermaid
stateDiagram-v2
    [*] --> Closed : breaker_new() [epoch = 1]

    Closed --> Closed : allow() -> ProbePermit(is_probe=false, epoch)<br/>finish_*(ep == epoch) -> update ring<br/>finish_*(ep != epoch) -> ignore (stale)
    Closed --> Open : finish_err(ep == epoch) &&<br/>win_total >= min_samples &&<br/>win_fail * 10000 >= failure_bps * win_total<br/>[epoch++, until_ns = now_ns + open_duration_ns]

    Open --> Open : allow(now_ns < until_ns) -> Err(BreakerOpen)<br/>finish_*(any) -> ignore
    Open --> HalfOpen : allow(now_ns >= until_ns)<br/>[epoch++, in_flight=1, successes=0]<br/>-> Ok(ProbePermit(is_probe=true, epoch))

    HalfOpen --> HalfOpen : allow(in_flight < max_probes) [in_flight++]<br/>allow(in_flight >= max_probes) -> Err(HalfOpenFull)<br/>cancel_rx unwind(ep == epoch) -> in_flight--<br/>finish_*(ep != epoch) -> ignore<br/>finish_ok(ep == epoch, successes+1 < threshold) [in_flight--, successes++]
    HalfOpen --> Closed : finish_ok(ep == epoch, successes+1 >= threshold)<br/>[epoch++, reset ring]
    HalfOpen --> Open : finish_err(ep == epoch)<br/>[epoch++, until_ns = now_ns + open_duration_ns]
```

Failure rates in `Closed` use a pre-allocated `Bytes` sliding ring of `W` fixed 16-byte buckets (default `W = 60` × `1 s` buckets = **`960 B`**): `[bucket_epoch_s: 8 B | total: 4 B | fail: 4 B]`. Advancing `cur_slot = now_ns / bucket_ns` sweeps at most `min(cur_slot - last_slot_time, W)` buckets (`<= 60` writes even after a 30-day jump), keeping `win_total` / `win_fail` updates **`O(1)` amortized with `0` heap allocs** and integer basis-point tripping (`win_fail * 10_000 >= failure_bps * win_total`, `0` `Float`).

### 8.2 Stale-Epoch Guard & Linear `ProbePermit` (`on_unwind`)

1. **Stale-Epoch Guard:** Every state transition increments `cb.epoch`. `ProbePermit` captures `epoch = cb.epoch`; `breaker_finish_ok*` and `breaker_finish_err*` ignore any completion where `permit_epoch != cb.epoch`. A slow pre-`Open` RPC completing during `HalfOpen` can never corrupt `probe_successes` or trip `HalfOpen -> Open`.
2. **Linear `ProbePermit` (`G7`, `R-OWN-7`, `R-OWN-9`):** Declared as an `opaque` `resource type ProbePermit closes BreakerErr`, forcing every caller path to either pass `permit` to `breaker_finish_*` (`E0107` if forgotten) or run `on_unwind` on riverflow cancellation:

```caiman
resource type ProbePermit closes BreakerErr {
    epoch: Int,
    is_probe: Bool,
    cancel_tx: Sender[Int],
    on_unwind(self) deadline 5 {   // logical-step bound (prototype/src/parser.rs:312)
        if self.is_probe {
            discard send(self.cancel_tx, self.epoch);
        }
        discard self.close();
    }
}
```

With `(cancel_tx, cancel_rx)` created alongside the breaker (`let (cancel_tx, cancel_rx) = channel(max_probes, DropOldest);` — note `channel` is a builtin taking zero type arguments per `prototype/src/types.rs:10455-10457, 10538-10565`, `E1403` otherwise), `Closed` requests skip channel traffic (`is_probe = false`), while cancelled `HalfOpen` probes post `self.epoch` via `on_unwind` and `breaker_allow_at` / `breaker_drain_cancels` drain `try_recv(cancel_rx)` (`0` effects, `0` allocs) so `in_flight_probes` can never wedge.

### 8.3 API Signatures (`std/resilience/breaker.cm`)

```caiman
struct BreakerConfig {
    ring_len: Int,               // W (>= 1, default 60 -> 960 B)
    bucket_ns: Int,              // bucket width in ns (default 1_000_000_000 = 1 s)
    min_samples: Int,            // min win_total before Closed -> Open can trip
    failure_bps: Int,            // threshold in basis points (1..10_000)
    open_duration_ns: Int,       // Open dwell duration in ns (> 0)
    max_probes: Int,             // max concurrent probes in HalfOpen (>= 1)
    success_threshold: Int,      // HalfOpen probe successes to Close (>= 1)
}

unique type CircuitBreaker {
    buckets: Bytes,              // W * 16 B sliding ring (default W = 60 -> 960 B)
    ring_len: Int,               // W (>= 1)
    bucket_ns: Int,              // bucket width in ns (default 1_000_000_000 = 1 s)
    state: BreakerState,
    epoch: Int,                  // monotonic transition counter, starts at 1
    min_samples: Int,
    failure_bps: Int,            // threshold in basis points (1..10_000)
    open_duration_ns: Int,
    max_probes: Int,
    success_threshold: Int,
    last_slot_time: Int,
    win_total: Int,
    win_fail: Int,
}

// Single-parameter config struct obeys max_params = 6 (prototype/src/lint_size.rs:58,70).
pub fn breaker_new(cfg: borrow BreakerConfig): Result[ResilienceErr, CircuitBreaker]
pub fn breaker_allow_at(cb: var CircuitBreaker, cancel_tx: borrow Sender[Int], cancel_rx: borrow Receiver[Int], now_ns: Int): Result[ResilienceErr, ProbePermit]
pub fn breaker_finish_ok_at(cb: var CircuitBreaker, permit: ProbePermit, now_ns: Int): Result[ResilienceErr, Unit]
pub fn breaker_finish_err_at(cb: var CircuitBreaker, permit: ProbePermit, now_ns: Int): Result[ResilienceErr, Unit]
pub fn breaker_drain_cancels(cb: var CircuitBreaker, cancel_rx: borrow Receiver[Int])
pub fn breaker_allow(cb: var CircuitBreaker, cancel_tx: borrow Sender[Int], cancel_rx: borrow Receiver[Int]): Result[ResilienceErr, ProbePermit] with Clock
pub fn breaker_finish_ok(cb: var CircuitBreaker, permit: ProbePermit): Result[ResilienceErr, Unit] with Clock
pub fn breaker_finish_err(cb: var CircuitBreaker, permit: ProbePermit): Result[ResilienceErr, Unit] with Clock
pub fn breaker_state(cb: borrow CircuitBreaker): BreakerState
pub fn breaker_epoch(cb: borrow CircuitBreaker): Int
pub fn permit_epoch(p: borrow ProbePermit): Int
```

**Design budget `(unverified)`:** `0` heap allocs and `<= 75` C instructions (`gcc -O2`) per steady-state call (`P-W3`).

---

## 9. Adaptive Concurrency Limiter, Bounded Bulkheads & Hedged Read Requests

### 9.1 Adaptive Concurrency Limiter (`std/resilience/adaptive.cm`)

`adaptive.cm` implements a **TCP Vegas / Gradient2 queue-delay controller** that continuously self-calibrates `limit` inside `[min_limit, max_limit]` (`min_limit >= 1`, `max_limit <= 1_000_000`) with **zero manual magic concurrency thresholds** and **100% deterministic integer `ppm` (`1_000_000` scale, `0` `Float`) arithmetic** (bit-identical across interpreter, MIR, and C across all Tier 1 architectures). Clamping `rtt_ns <= MAX_RTT_SAMPLE_NS = 60_000_000_000` (`60 s`) keeps `rtt_noload_ns * PPM <= 6e16 << INT64_MAX` and `limit_ppm * PPM <= 1e18 << INT64_MAX`, eliminating `R-RES-5` arithmetic traps.

#### Zero-Load / `1 ms` `monotonic_ms()` Floor Guard (Proof Against Collapse)

On `c2640f500`, `monotonic_ms()` has `1 ms` granularity (`R-CLK-1`). Fast local/cached RPCs routinely report `end_ms - start_ms == 0`. Without a positive RTT floor:
1. A `0 ms` completion sets `rtt_noload_ns = 0`.
2. The next `1 ms` boundary crossing yields `short_rtt_ns > 0`, making `gradient_raw = (0 * 1_000_000) / short_rtt_ns = 0`, which clamps to `gradient_ppm = 500_000`.
3. `queue_size_ppm = limit_ppm * 500_000 / 1_000_000 = limit_ppm / 2`. For any healthy `limit > 2 * beta_q`, the controller mistakes `0 ms` vs `1 ms` tick jitter for `50%` severe queueing and slashes `limit` down to `min_limit`.

`adaptive.cm` enforces **`RTT_FLOOR_NS = 1_000_000` (`1 ms`)** (`Open Decision O6`): every sample is clamped to `[1_000_000, 60_000_000_000]`, and `rtt_noload_ns` and `short_rtt_ns` never drop below `RTT_FLOOR_NS`. Under zero load, `gradient_ppm = 1_000_000` and `queue_size_ppm = 0 < alpha_q_ppm`, keeping capacity wide open.

#### State, `ConcurrencyPermit`, and Fixed-Point Update Equations

```caiman
unique type AdaptiveLimiter {
    in_flight: Int,
    min_limit: Int,
    max_limit: Int,
    limit_ppm: Int,          // limit * 1_000_000 (sub-unit EWMA damping without truncation stall)
    rtt_noload_ns: Int,      // >= 1_000_000
    short_rtt_ns: Int,       // >= 1_000_000
    window_min_rtt_ns: Int,
    window_samples: Int,
    next_permit_id: Int,
}

resource type ConcurrencyPermit closes ResilienceErr {
    permit_id: Int,
    start_ms: Int,
    rel_tx: Channel[Int],
    on_unwind(self) deadline 5 {
        // Cancellation path: decrement in_flight via sentinel (-1) without corrupting RTT EWMA.
        let ConcurrencyPermit { permit_id, start_ms, rel_tx } = self;
        discard send(rel_tx, -1);
    }
}
```

- **Admission (`adaptive_try_acquire`):** If `lim.in_flight >= max(lim.min_limit, lim.limit_ppm / 1_000_000)`, returns `Err(ResilienceErr::Overloaded(max(1, lim.short_rtt_ns / 1_000_000)))` (`0` heap allocs -> HTTP `503 Retry-After`). Else increments `in_flight` and returns `Ok(ConcurrencyPermit)`.
- **Normal Completion (`rtt_ms >= 0`, via `adaptive_release`):**
  1. Clamp `rtt_ns = cv_clamp(rtt_ms * 1_000_000, 1_000_000, 60_000_000_000)`.
  2. Fast EWMA: `short_rtt_ns = max(1_000_000, (200_000 * rtt_ns + 800_000 * short_rtt_ns) / 1_000_000)`.
  3. Baseline `rtt_noload_ns` + periodic drift relaxation (`100`-sample window, `+1%` `1_010_000 / 1_000_000` toward `min(window_min_rtt_ns, short_rtt_ns)`) prevents permanent stale-min lock-in when baseline latency shifts upward.
  4. Gradient & queue estimate:
     `gradient_ppm = cv_clamp((rtt_noload_ns * 1_000_000) / max(1_000_000, short_rtt_ns), 500_000, 1_000_000)`
     `queue_size_ppm = (limit_ppm * (1_000_000 - gradient_ppm)) / 1_000_000`
  5. Self-scaled integer `isqrt_int` thresholds: `alpha_q_ppm = max(3, isqrt_int(effective_limit)) * 1_000_000`, `beta_q_ppm = alpha_q_ppm * 2` (deadband `[alpha_q_ppm, beta_q_ppm]` eliminates steady-state limit-cycle oscillation).
     - `queue_size_ppm < alpha_q_ppm`: `target_limit_ppm = min(max_limit * 1_000_000, limit_ppm + gradient_ppm)`.
     - `queue_size_ppm > beta_q_ppm`: `step_down_ppm = max(1_000_000, (limit_ppm * 50_000) / 1_000_000)`; `target_limit_ppm = max(min_limit * 1_000_000, limit_ppm - step_down_ppm)`.
     - Inside deadband: `target_limit_ppm = limit_ppm`.
  6. Damped update: `limit_ppm = cv_clamp((200_000 * target_limit_ppm + 800_000 * limit_ppm) / 1_000_000, min_limit * 1_000_000, max_limit * 1_000_000)`.
- **Cancellation (`rtt_ms < 0` from `on_unwind`):** Decrements `in_flight` without modifying `short_rtt_ns`, `rtt_noload_ns`, or `limit_ppm`.

### 9.2 Bounded Bulkheads (`std/resilience/bulkhead.cm`)

Single-shard fault-domain isolation (`0` OS mutexes, `0` CAS loops per `G2`):

- `BulkheadQueuePolicy::{ FailImmediate, QueueFail, QueueBlock }` backed by `in_flight < max_concurrent` fast path (`0` allocs, `0` suspensions) and a bounded `Channel[Channel[Int]]` waiter queue (`queue_capacity >= 1`, explicit `Fail` or `Block` policy per `R-CHN-1` `E1201` and `R-CHN-4` `E1204`). Unbounded wait queues are forbidden.
- Linear `resource type BulkheadPermit closes ResilienceErr` carries `on_unwind(self) deadline 5` posting `slot_id` back to `rel_tx` so cancelled/timed-out riverflows never leak bulkhead capacity (`G7`).

### 9.3 Hedged Read Requests (`std/resilience/hedge.cm`)

Because Caiman `c2640f500` has no capturing closures and `race` takes 0-arg non-generic top-level functions (`prototype/src/types.rs:11582-11635`, `E1402`/`E1403`), hedged reads compose `race(primary_leg, delayed_backup_leg)` with a `B-596` `hedge_delay_ms` timer on `delayed_backup_leg`:

```caiman
// 0-arg top-level branch functions per R-SCP-2 (`types.rs:11582-11635`), equal Send result types (E1302).
pub fn hedged_read_call(): Result[ResilienceErr, Bytes] with Net, Clock, Suspend, Spawn {
    race(primary_leg, delayed_backup_leg)
}
```

- **Cancellation Safety (`G7`, `R-CAN-2`, `R-OWN-9`):** If `primary_leg` finishes before `hedge_delay_ms`, `race` cancels `delayed_backup_leg` during its `B-596` sleep (`0` backup network I/O sent) and awaits full `on_unwind` completion (`prototype/src/interp.rs:2899-2915`, freeing all `Conn`/`ProbePermit`/`BulkheadPermit` handles, `live_allocs == 0`). `cancel(h); h.join()` is strictly forbidden (`docs/spec/LANGUAGE_GUIDE.md:1980`).
- **Compile-Time Idempotency Guard (`E0405` / `E0408` / `E0706`):**
  1. Hedgeable request frames and `IdempotencyKey` are built in `idempotent fn` (`E0408`, `R-SND-8`).
  2. Transport read adapters mint `opaque` `IdempotentReadWitness` (`E0706` outside `std/resilience`).
  3. Non-idempotent mutations (`charge_card`, `hold_seats`, `db_insert`) fail at compile time with `E0405` under `retry(...)`, `E0408` if declared `idempotent fn` while calling `Clock`/`Rand`/`Net` mutation builtins, or `E0706` if attempting to forge `IdempotentReadWitness`:

```caiman
// COMPILE-FAIL EXAMPLES for hedging / retry idempotency guards:
fn charge_card(): Result[WfErr, Int] with Net, Suspend { Ok(1) }
pub fn bad_retry() with Net, Suspend {
    discard retry(charge_card);          // E0405: `charge_card` is not Idempotent (R-SND-5)
}
idempotent fn bad_hold(seat: Int): Result[WfErr, Int] with Clock, Net, Suspend {
    let ts = wall_clock_ms();            // E0408: `wall_clock_ms` is not Idempotent (R-SND-8)
    Ok(ts)
}
fn bad_forge(): IdempotentReadWitness {
    IdempotentReadWitness { op_id: 99 }  // E0706: `IdempotentReadWitness` is opaque outside std/resilience
}
```

- **Prototype Caveat (`Open Decision O8`):** In `prototype/src/interp.rs:2892` (`docs/spec/LANGUAGE_GUIDE.md:1980`), same-wave ties in `race(f, g)` pick the **first listed** finished branch. `hedge.cm` always passes `primary_leg` first so same-wave ties prefer the primary request cleanly, and depends on `B-596` stagger timers and `B-2301` (`RT1-02`).

---

# Part 4: Budgets, Open Decisions & Volley Relay Backlog

## 10. Pre-Registered Design Budgets, Predictions & Reversal Triggers

Per `DECISIONS.md` 62.3, 73.1, and 87.2, every target below is **`(unverified)`** until registered in `bench/primitives/predictions.json` prior to measurement and benchmarked (`C via gcc -O2`) with full provenance on Tier 1 platforms (`aarch64-macos`, `aarch64-linux-gnu`, and `x86_64-linux-gnu`, noting `x86_64-linux no-evidence` until item `P4` lands per `DECISIONS.md` 118.64).

### 10.1 Budgets & Predictions (`P-W1..P-W6`)

| Id | Component / Scenario | Budget or Prediction (`(unverified)`) | Kind | Basis & Bound Alignment |
|---|---|---|---|---|
| **P-W1** | 30-day durable saga execution under `--test-clock` + `--seed` | **`< 5 ms`** wall-clock simulation time; **`0` idle wakeups** per simulated day with no armed timers `(unverified)` | budget + judgement (credence 65%) | 4-level wheel + `B-596` min-heap jumps directly to next `fire_at_ms` without polling ticks; `2,592,000,000 ms << 2^52 ms` (`runtime/rt_testclock.h:27-32`) and bypasses `net_deadline` `10^12 ms` clamp (`runtime/rt_net.h:8-12`). |
| **P-W2** | `std/resilience/gcra` steady-state check & update | **`0` heap allocations**, **`O(1)` lookup**, **`56 + (26 + kw) * M` bytes** fixed pre-allocated footprint (`34 B/entry` at `kw = 8`), **`0` timers** `(unverified)` | arithmetic + budget | Built on SwissTable v2 (`B-2392`, `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md:234-247`) storing `8 B` `tat_ns` inline; hot path never calls `hk_remove`. |
| **P-W3** | `std/resilience/breaker`, `adaptive`, and `bulkhead` hot paths | **`0` heap allocations** on `allow`/`finish_*`/`acquire`/`release`; **`0` limit collapse** on `0 ms` `monotonic_ms()` deltas; fixed `960 B` ring (`W = 60` × `16 B`) `(unverified)` | arithmetic + budget | Pre-allocated `Bytes` ring (`breaker.cm`); integer `ppm` Vegas/Gradient2 math (`0` `Float`) with `RTT_FLOOR_NS = 1_000_000` (`adaptive.cm`); single-shard counter + bounded `Channel` (`bulkhead.cm`). |
| **P-W4** | `std/resilience/hedge` cancellation & resource safety | **`0` leaked allocations (`live_allocs == 0`)** after `race` loser cancel unwind; **`0`** non-idempotent mutations compiled `(unverified)` | invariant budget | Structured `race(primary_leg, delayed_backup_leg)` cancels losing/unfired branch (`G7`, `R-SCP-2`, `R-CAN-2`, `R-OWN-9`); non-idempotent callees fail at compile time (`E0405` / `E0408` / `E0706`). |
| **P-W5** | `WFJ1` journal append latency (`acks=all`, 2-of-3 quorum) | **`p50 <= 1.5 ms`**, **`p99 <= 6 ms`** same-zone NVMe (`52 B` fixed header + `<= 1 MiB` payload) `(unverified)` | judgement (credence 50%) | Inherits `broker/s1` smart-batching group commit `P-B6` (`docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` §8) without adding extra `fsync` timers. |
| **P-W6** | `CMSNAP01` + `WFJ1` tail failover recovery | **`< 30 ms` at `p99`** replay for `<= 200 KiB` snapshot (incl. `4,096`-entry dedup SwissTable) + `<= 1,000`-event tail; **bit-identical** replay across interpreter, MIR, and `C via gcc -O2` `(unverified)` | judgement (credence 60%) + invariant | Aligns with `broker/s1` `P-B2` and `std/actor_mesh` `P-A4`; `decide_step` zero-effect purity (`E0301`) + journaled `logical_ts_ms` prevent drift. |

### 10.2 Explicit Reversal Triggers (`R-W1..R-W5`)

| Id | Trigger Condition | Reversal / Mitigation Action |
|---|---|---|
| **R-W1** | 30-day simulated saga (`--test-clock --seed`) exceeds `5 ms` or records `> 0` idle wakeups per simulated day without armed timers | Profile `B-596` heap wakeups and 4-level wheel cascade cost; switch between wheel cascade vs direct `B-596` min-heap (`O7`) without relaxing the `0` idle-wakeup invariant. |
| **R-W2** | `CMSNAP01` + `WFJ1` tail replay exceeds `30 ms` at `p99` | Lower snapshot cadence from `1,000` events / `5 s` to `250` events, or shrink in-snapshot dedup table from `4,096` to `1,024` entries. |
| **R-W3** | GCRA steady-state path performs `> 0` heap allocations or probe collisions degrade `O(1)` latency above budget | Audit SwissTable v2 lowering (`B-2392`), or lower max load factor to `0.75` with strict fail-closed `Reject` (`O5`). |
| **R-W4** | Adaptive concurrency limiter oscillates `> 15%` peak-to-trough under steady step-load or collapses to `min_limit` on fast RPCs | Verify `RTT_FLOOR_NS = 1_000_000` floor, widen `short_rtt_ns` EWMA damping, or gate on sub-ms monotonic timestamps from `B-596` (`O6`). |
| **R-W5** | `race(f, g)` list-order tie-breaking (`docs/spec/LANGUAGE_GUIDE.md:1980`) causes `> 5%` wasted cancellations, or pure-builder + `opaque` witness boilerplate blocks developer ergonomics | Add first-to-finish wake fairness in prototype `race` (`O8`) or schedule `R-SND-4` L0–L3 `Idempotent` marker claims (`O1`). |

---

## 11. Open Owner Decisions (`O1..O8`)

These decisions are scoped specifically to **`std/workflow` and `std/resilience` (`O1..O8`)** and are distinct from `O1..O17` in `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` §12 (inheriting shared mesh/broker decisions `O3`, `O5`, `O8`, `O9` from that spec). Nothing below is decided until recorded in `DECISIONS.md` (`AGENTS.md`).

| Id | Question | Options | Recommendation and why | Reversal trigger |
|---|---|---|---|---|
| **O1** | How should network/DB activities and hedged reads satisfy compile-time idempotence without compiler `R-SND-4`? | **(A)** Pure `idempotent fn` key/payload builder (`E0408`) + `opaque` `Idempotent` witness for `with Net, Suspend` transport adapters; **(B)** Implement `R-SND-4` L0–L3 `Idempotent` marker claims (`E0404`) across `prototype/src/types.rs` first | **(A) now, migrating to (B) when `R-SND-4` lands.** Today `builtin_marker` marks `Net`/`Suspend` builtins `Some(false)` (`prototype/src/types.rs:12694-12714`), so an `idempotent fn` cannot perform `Net` I/O directly without `E0408`. Splitting pure key/frame construction from `opaque` witness-gated transports compiles cleanly today with `+0` compiler changes. | `R-W5`: witness wrapping proves too verbose across `std/httpnet` and `std/postgres` callers once `R-SND-4` (`E0404`) is scheduled. |
| **O2** | What is the default durable journal backend for `std/workflow`? | **(A)** `broker/s1` (`wf.<kind>` partitioned log + `CMSNAP01` compacted snapshots, `acks=all` 2-of-3 quorum) as default, with `std/postgres` `pg_fenced_tx` (`B-2421`) as an optional WAL/outbox adapter; **(B)** PostgreSQL-only journal | **(A).** Reuses `broker/s1` group commit (`P-B6`), `std/lease` `producerEpoch` fencing, and `CMSNAP01` replay without coupling step throughput to SQL row locks, while keeping `pg_fenced_tx` for ACID finance steps. | Single-node or SQL-first deployments show `broker/s1` operational overhead outweighs group-commit latency. |
| **O3** | How should workflow schema evolution work before `R-DER-6` `Upcast[Old, New]` compiler derivation and generic traits exist? | **(A)** Interim pure-Caiman per-version functions (`fn upcast_vN_to_vM`) + `Registry[Int, fn(borrow Bytes): Result[WfErr, Bytes]]` + `decode_versioned_state` keyed by explicit `schema_ver` bytes (keeping `CMSNAP01` `slot 6` invariant per workflow kind); **(B)** Block `std/workflow` versioning on `R-DER-6` / generic traits | **(A).** `prototype/src/*.rs` has `0` hits for `Upcast`, `trait_def`/`trait_impl` (`prototype/src/parser.rs:1224-1267`) do not parse generic traits (`trait Upcast[Old, New]`), and `E1002` currently only enforces `R-DER-2` (`docs/spec/CORE_CALCULUS.md:453-456`). Explicit `schema_ver` + pure `Registry` upcasters preserve 30-day workflows across rolling deploys with `+0` compiler changes. | `R-DER-6` and generic traits land early with a trait signature compatible with wrapping manual `upcast_vN_to_vM` helpers inside generated `impl Upcast[Old, New] for Old`. |
| **O4** | How should repeated compensation failures (poison pills) be bounded? | **(A)** Bounded exponential backoff up to `max_attempts = 8` (configurable), then journal `CompPoisonPill`, quarantine to `Poisoned` DLQ, emit `CAIMAUD1` audit record, and release the riverflow slot; **(B)** Fail-fast halt on first error; **(C)** Unbounded retry | **(A).** Option (C) spins a shard forever (`G7` breach); option (B) gives up on transient 503 blips during unwind. Quarantining at `max_attempts = 8` preserves transient recovery while guaranteeing bounded shard work. | Production unwinds show `max_attempts = 8` causes premature DLQ entries during multi-minute downstream outages. |
| **O5** | What eviction policy should GCRA use when its fixed-capacity SwissTable v2 (`B-2392`) is full? | **(A)** Fail-closed `Reject` (`TableFull`), or optional in-place overwrite of an expired slot (`tat_ns <= now_ns`) without `hk_remove`; **(B)** LRU eviction or `hk_remove` + re-insert on hot path | **(A).** `hk_remove` allocates a `kw + 16 B` scratch buffer (`docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md:301-303`), violating `0` heap allocs (`P-W2`). In-place replacement of expired `tat_ns <= now_ns` slots is `0`-alloc, and `Reject` blocks key-flood eviction attacks. | `R-W3` or legitimate cardinality spikes cause `> 1%` false rejects under `75%` load. |
| **O6** | How should the adaptive concurrency limiter represent RTTs and avoid zero-load collapse on `monotonic_ms()`? | **(A)** 100% deterministic integer `ppm` (`1_000_000` scale, `0` `Float`) with `RTT_FLOOR_NS = 1_000_000` (`1 ms`); **(B)** `Float` EWMA; **(C)** Block `adaptive.cm` on sub-ms clocks | **(A) now, adopting sub-ms timestamps when `B-596` exposes them.** Integer `ppm` guarantees bit-identical behavior across interpreter, MIR, and C, and the `1 ms` floor prevents `0 ms` ticks from clamping `gradient_ppm` to `500_000` (`P-W3`). | `R-W4`: sub-ms LAN workloads (`< 200 us` RPCs) lose queue-delay signal under `1 ms` quantization. |
| **O7** | How should 30-day durable timers be scheduled in memory? | **(A)** 4-level coarse hierarchical timer wheel (`1 s / 1 m / 1 h / 1 d`, up to `32 days`) backed by a single next-deadline `B-596` min-heap wakeup; **(B)** Insert every workflow timer directly into the runtime `B-596` heap | **(A).** Bounds runtime `B-596` entries to `1` per shard actor, isolates wheel state in serializable `Bytes` for `CMSNAP01` snapshots, and skips empty days in `O(1)` under `--test-clock` (`P-W1`). | `R-W1`: coarse wheel cascade overhead exceeds direct `B-596` heap cost when `> 10,000` timers fire per second on one shard. |
| **O8** | How should `std/resilience/hedge` handle `race(f, g)` list-order tie-breaking? | **(A)** Ship `race(primary_leg, delayed_backup_leg)` over existing 0-arg `race` + `B-596` stagger delay and document the `docs/spec/LANGUAGE_GUIDE.md:1980` same-wave list-order tie-breaker; **(B)** Modify prototype `race` scheduler semantics first | **(A).** Under staggered hedging (`5..50 ms`), primary and backup rarely finish in the exact same wave, and when they do, picking `primary_leg` (index 0) is already preferred. Keeps `+0` compiler/runtime changes. | `R-W5`: benchmark traces show `> 5%` same-wave tie-breaks where `delayed_backup_leg` finished earlier in the wave. |

---

## 12. Proposed Volley Relay `S`/`M` Backlog Breakdown (`B-2473..B-2484`)

Fresh IDs **`B-2473..B-2484`** have zero collision with `B-2398..B-2434` (`distributed-actors-and-broker`) and `B-2435` (`docs/spec/STD_MLNN.md`). Every item has **`<= 5` `Acceptance-blocking` criteria** (`AGENTS.md`).

### 12.1 External Prerequisites (Existing Items, Not Duplicated)

- **Compiler / Soundness:** `B-2301` (`RT1-02`, `retry`/`race` `E1101` check in `prototype/src/types.rs`).
- **Stdlib Hash & Tables:** `B-2392` (`std/data.cm` SwissTable v2 `hk_find_slice` / `hk_upsert_slice` / `hk_set_at`, `bytes_hash64`).
- **Runtime Timers & Reactor:** `B-596` (scheduler timer primitive + `TestClock` deadline wakeup), `B-2405` (`epoll`/`kqueue` default + 4-ary `rt_dl_wait_ms`/`rt_dl_expire` min-heap).
- **Distributed Infrastructure:** `B-2400` (`std/lease`), `B-2401` / `B-2407` / `B-2414` / `B-2415` / `B-2422` / `B-2427` (`broker/s1`), `B-2408` / `B-2420` / `B-2431` (`std/actor_mesh`), `B-2421` (`std/postgres` `pg_fenced_tx`).

### 12.2 Item Table (`B-2473..B-2484`)

| Id | Title (short) | Area | Size | Depends | Acceptance-blocking criteria (`<= 5` each) |
|---|---|---|---|---|---|
| **B-2473** | `std/resilience/gcra`: zero-alloc GCRA rate limiter over SwissTable v2 | `std/resilience` | M | `B-2392` | `Acceptance-blocking[1]`: Pre-allocated table footprint equals `56 + (26 + kw) * M` bytes (`8 B` inline `tat_ns`) and `CAIMAN_STATS=1` shows `0` heap allocations across 100k steady-state `gcra_check_*` calls (`P-W2`).<br>`Acceptance-blocking[2]`: Overflow-safe integer ns subtraction passes boundary tests near `INT64_MAX`, `rate_per_sec` in `1..1_000_000_000`, `burst >= 0`, and 30-day `--test-clock` jumps.<br>`Acceptance-blocking[3]`: Table-full behavior obeys `O5` (fail-closed `Err(ResilienceErr::TableFull)` or in-place expired `tat_ns <= now_ns` overwrite) with `0` `hk_remove` calls on hot path.<br>`Acceptance-blocking[4]`: Dual-engine (`--engine both`: interpreter and `C via gcc -O2`) produces bit-identical `RateDecision` (`allowed`, `retry_after_ns`) and `live_allocs == 0` on exit.<br>`Acceptance-blocking[5]`: `bench` row registered in `bench/primitives/predictions.json` prior to measurement and passes `MACOS: PASS` + `PRE-PUSH: PASS`. |
| **B-2474** | `std/resilience/breaker`: 3-state circuit breaker with sliding ring & `ProbePermit` | `std/resilience` | S | none | `Acceptance-blocking[1]`: Exhaustive `match` over `BreakerState::{ Closed, Open(Int), HalfOpen(Int, Int, Int) }` with pre-allocated `Bytes` ring (`W * 16 B`) and `0` heap allocs on `breaker_allow*`/`breaker_finish_*` (`P-W3`).<br>`Acceptance-blocking[2]`: Monotonic `epoch` guard drops stale pre-`Open` `breaker_finish_err*` completions so `HalfOpen` is never prematurely tripped.<br>`Acceptance-blocking[3]`: `ProbePermit` linear resource `on_unwind` decrements `in_flight_probes` on riverflow cancellation (`G7`, `R-OWN-9`), verified by cancel test with `live_allocs == 0`.<br>`Acceptance-blocking[4]`: `Closed -> Open -> HalfOpen -> Closed` and `HalfOpen -> Open` transitions pass unit/edge tests (zero samples, exact `min_samples`, `failure_bps` boundary) on `--engine both`. |
| **B-2475** | `std/resilience/adaptive`: integer `ppm` Vegas/Gradient2 limiter + `503` shed | `std/resilience` | M | none | `Acceptance-blocking[1]`: Uses 100% deterministic integer `ppm` (`1_000_000` scale, `0` `Float`) with `RTT_FLOOR_NS = 1_000_000` guard; `0 ms` `monotonic_ms()` RTTs never collapse `limit` below `initial_limit` under zero load (`P-W3`).<br>`Acceptance-blocking[2]`: Step-load queue buildup lowers `limit` smoothly within `[min_limit, max_limit]` and returns `Err(ResilienceErr::Overloaded(retry_after_ms))` (`503 Retry-After` mapping) with `0` heap allocs.<br>`Acceptance-blocking[3]`: Periodic `rtt_noload_ns` baseline refresh prevents permanent stale-min drift across changing latency regimes without `> 15%` steady-state oscillation (`R-W4`).<br>`Acceptance-blocking[4]`: Dual-engine (`--engine both`) matches bit-for-bit across `1,000` seeded RTT samples with `live_allocs == 0`. |
| **B-2476** | `std/resilience/bulkhead`: bounded bulkheads, `ResilienceErr`, & package facade | `std/resilience` | S | `B-2473`, `B-2474`, `B-2475` | `Acceptance-blocking[1]`: Single-shard bulkhead enforces `max_concurrent` and bounded `Channel` wait policy (`Fail` vs `Block`) with `0` OS mutexes/atomics (`G2`) and `Err(ResilienceErr::BulkheadFull(retry_after_ms))` overflow.<br>`Acceptance-blocking[2]`: `ResilienceErr` and `BreakerErr` implement `impl Error` (`R-RES-1`) with explicit `code`, `retryable`, and `personal` flags.<br>`Acceptance-blocking[3]`: Package `std/resilience/caiman.toml` exports clean facade with `+0` keywords, `+0` error codes, `+0` restricted `__` intrinsics, and `// core:` comments.<br>`Acceptance-blocking[4]`: Dual-engine tests + cancel-while-queued test (`BulkheadPermit::on_unwind`) pass with `live_allocs == 0`. |
| **B-2477** | `std/resilience/hedge`: hedged reads over `race` + `B-596` delay + idempotence guard | `std/resilience` | S | `B-2476`, `B-596`, `B-2301` | `Acceptance-blocking[1]`: Uses 0-arg `race(primary_leg, delayed_backup_leg)` + `B-596` `hedge_delay_ms` stagger without calling `cancel(h); h.join()` (`docs/spec/LANGUAGE_GUIDE.md:1980`).<br>`Acceptance-blocking[2]`: Primary winning before `hedge_delay_ms` cancels backup before backup I/O executes; `on_unwind` frees all handles (`live_allocs == 0`, `P-W4`).<br>`Acceptance-blocking[3]`: Compile-fail tests confirm non-idempotent mutations fail with `E0405` / `E0408` and external packages cannot forge `opaque` `IdempotentReadWitness` (`E0706`).<br>`Acceptance-blocking[4]`: Unbounded recursive `retry`/`race` patterns checked against `B-2301` (`E1101`) with dual-engine pass on `--test-clock --seed`. |
| **B-2478** | `std/workflow/core`: pure `decide_step`, `WfDecision`, `IdempotencyKey`, & `Classified` | `std/workflow` | M | `B-2301` | `Acceptance-blocking[1]`: `decide_step` is a pure `pub fn` (`[]` effects); calling `Clock`, `Rand`, `Net`, `Disk`, `Spawn`, or `Suspend` fails compilation with `E0301` (`R-EFF-1`, `R-EFF-2`).<br>`Acceptance-blocking[2]`: `WfDecision` is a `unique enum` (`R-OWN-10`) exhaustively matched (`E1407`), and `WfErr`/`ActivityErr` implement `Error` (`R-RES-1`).<br>`Acceptance-blocking[3]`: `IdempotencyKey` (`32 B` `SHA-256(workflow_id \|\| step_seq)`) is built in `idempotent fn` (`E0408`) and declared `opaque` in `std/workflow/caiman.toml` (`E0706` outside package).<br>`Acceptance-blocking[4]`: Sensitive workflow payloads use `Classified[T]` so accidental `print`/`log` fails with `E0406` (`R-SND-6`).<br>`Acceptance-blocking[5]`: Compile-fail rows exist for `E0301`, `E0408`, `E0706`, `E0406`, `E1407` and dual-engine tests pass with `live_allocs == 0`. |
| **B-2479** | `std/workflow/journal`: `WFJ1` 52-byte binary codec & `CMSNAP01` snapshot codec | `std/workflow` | M | `B-2478`, `B-2392` | `Acceptance-blocking[1]`: Encodes/decodes big-endian 52-byte `WFJ1` header (`0x57464A31`, `crc32c`, `record_kind`, `schema_ver`, `workflow_id`, `seq_no`, `logical_ts_ms`, `payload_len <= 1 MiB`) and refuses torn/corrupt CRC records without skipping (`FAILURE_MODEL.md` rule 10).<br>`Acceptance-blocking[2]`: Encodes/decodes `CMSNAP01` via `ss_snap_encode`/`ss_snap_decode` keeping `slot 6 (cfg_digest)` invariant across workflow schema versions and storing `[0..4) schema_ver` inside `WfSnapshotBody`.<br>`Acceptance-blocking[3]`: Preserves `0600` private file mode and `[state_off, state_off + state_len)` bounds checks (`std/streamstore.cm:231-249`, `runtime/rt_file.h:413`).<br>`Acceptance-blocking[4]`: Dual-engine property tests cover empty, 1 B, 1 MiB max, truncated, bad-CRC, and malformed-`seq_no` records with `live_allocs == 0`. |
| **B-2480** | `std/workflow/schema`: pure `Registry` version upcaster chain (`R-DER-6`-ready) | `std/workflow` | S | `B-2479` | `Acceptance-blocking[1]`: Defines pure, `0`-effect per-version upcaster functions (`fn upcast_vN_to_vM`) registered in `Registry[Int, fn(borrow Bytes): Result[WfErr, Bytes]]` + `decode_versioned_state` sequential chain `v -> v+1 -> ... -> CURRENT_VER` (compatible with future `R-DER-6` `Upcast[Old, New]`).<br>`Acceptance-blocking[2]`: Loading a `v1` `CMSNAP01` snapshot + `v1` `WFJ1` tail on a `v2` workflow engine succeeds deterministically without dropping state.<br>`Acceptance-blocking[3]`: Missing upcaster for an unsupported `schema_ver` fails closed with `Err(WfErr::SchemaGap)` / `Err(WfErr::MalformedEvent)` (never panics or silently drops fields).<br>`Acceptance-blocking[4]`: Dual-engine (`--engine both`) tests pass across multi-hop `v1 -> v2 -> v3` migrations with `live_allocs == 0`. |
| **B-2481** | `std/workflow/timer_wheel`: 4-level 30-day timer wheel + `--test-clock` harness | `std/workflow` | M | `B-2478`, `B-2479`, `B-596`, `B-2405` | `Acceptance-blocking[1]`: 4-level coarse wheel (`64×1s`, `64×1m`, `64×1h`, `32×1d` covering `30 days = 2,592,000,000 ms`) runs in pre-allocated `Bytes` rings and arms a single next-deadline `B-596` wakeup (never passing `> 10^12 ms` through `net_deadline`).<br>`Acceptance-blocking[2]`: `TimerArmed` is journaled at quorum before arming wakeup and `TimerFired` is journaled before `decide_step` sees the event.<br>`Acceptance-blocking[3]`: Under `--test-clock --seed`, a 30-day saga simulation executes in `< 5 ms` with `0` idle wakeups per empty day (`P-W1`, registered in `bench/primitives/predictions.json`).<br>`Acceptance-blocking[4]`: Handles NTP wall-clock jumps (`monotonic_ms` used for relative elapsed waits) and `test_clock_advance` `2^52 ms` boundary checks cleanly on `--engine both`. |
| **B-2482** | `std/workflow/saga`: LIFO compensation stack, backoff retry, & poison-pill DLQ | `std/workflow` | M | `B-2478`, `B-2479`, `B-2481` | `Acceptance-blocking[1]`: `CompPushed` is journaled before/with forward activity execution; permanent downstream failure switches to `Unwinding` and executes `CompensationEntry` items strictly LIFO.<br>`Acceptance-blocking[2]`: Each compensation step derives `IdempotencyKey` in `idempotent fn` (`E0408`) and records `CompApplied` before popping.<br>`Acceptance-blocking[3]`: Exceeding `max_attempts` (default `8`, `O4`) journals `CompPoisonPill`, moves workflow to `Poisoned` DLQ, emits `CAIMAUD1` audit entry, and releases the slot with `0` infinite loops.<br>`Acceptance-blocking[4]`: Mid-compensation crash/restart tests prove already-applied compensations are skipped and remaining stack resumes strictly LIFO on `--engine both`. |
| **B-2483** | `std/workflow/engine`: durable actor engine, `broker/s1`/`pg_fenced_tx`, signals, & children | `std/workflow` | M | `B-2480`, `B-2481`, `B-2482`, `B-2400`, `B-2408`, `B-2414`, `B-2415`, `B-2420`, `B-2421`, `B-2422`, `B-2427`, `B-2431` | `Acceptance-blocking[1]`: Integrates `std/actor_mesh` slots + `std/lease` epochs (`producerId`/`producerEpoch` wrap-safe mapping) + `broker/s1` `acks=all` + `pg_fenced_tx` storage fence.<br>`Acceptance-blocking[2]`: External signals arrive via capacity-256 `Channel[Envelope]` (`Overloaded` -> `503`), deduplicate via 4,096-entry SwissTable (`B-2392`), and journal `SignalReceived` at quorum before waking `decide_step`.<br>`Acceptance-blocking[3]`: Child workflows propagate `CAMF` `kind=7 (Cancel)` cleanly on parent cancel/drain (`SIGTERM` `term_signal()`) and respect `drain_ms`.<br>`Acceptance-blocking[4]`: `CMSNAP01` + `WFJ1` tail failover recovery replays in `< 30 ms` at `p99` (`P-W6`) with `live_allocs == 0`. |
| **B-2484** | `std/workflow` + `std/resilience`: 10-trace chaos suite & bench baseline ratification | `verification` | M | `B-2477`, `B-2483` | `Acceptance-blocking[1]`: Implements seeded automated tests covering all 10 adversarial chaos traces from `docs/reviews/DURABLE_WORKFLOW_DETERMINISM_AND_CHAOS_PROOF.md` (`I1..I10`).<br>`Acceptance-blocking[2]`: Verifies `0` double-executions, `0` skipped compensations, `0` poison-pill spins, `0` adaptive collapses, and `live_allocs == 0` across `200` `--seed` runs.<br>`Acceptance-blocking[3]`: Registers predictions in `bench/primitives/predictions.json` and records `caiman bench --profile` output + provenance (`DECISIONS.md` 73.1, 103.54).<br>`Acceptance-blocking[4]`: Passes `MACOS: PASS` (`bash tools/macos_check.sh`) and `PRE-PUSH: PASS` (`tools/container/pre_push.sh`) via `tools/host_lease.py` with `+0` ratchet regressions. |

### 12.3 Dependency Graph & Wave Execution Order

```mermaid
flowchart LR
    X2392["B-2392 SwissTable v2"]
    X596["B-596 Timer + TestClock"]
    X2301["B-2301 RT1-02 retry/race E1101"]
    X2405["B-2405 Reactor + Min-Heap"]
    XMESH["B-2400/2408/2420/2431 Lease + Mesh"]
    XBROK["B-2401/2407/2414/2415/2422/2427 Broker S1"]
    XPG["B-2421 pg_fenced_tx"]

    X2392 --> B2473["B-2473 gcra"]
    B2474["B-2474 breaker"]
    B2475["B-2475 adaptive"]
    B2473 --> B2476["B-2476 bulkhead + facade"]
    B2474 --> B2476
    B2475 --> B2476

    B2476 --> B2477["B-2477 hedge"]
    X596 --> B2477
    X2301 --> B2477
    X2301 --> B2478["B-2478 workflow core"]
    B2478 --> B2479["B-2479 WFJ1 + CMSNAP01"]
    X2392 --> B2479
    B2479 --> B2480["B-2480 schema upcasters"]

    B2479 --> B2481["B-2481 4-level timer wheel"]
    X596 --> B2481
    X2405 --> B2481
    B2481 --> B2482["B-2482 LIFO saga + DLQ"]

    B2480 --> B2483["B-2483 workflow engine"]
    B2482 --> B2483
    XMESH --> B2483
    XBROK --> B2483
    XPG --> B2483
    B2477 --> B2484["B-2484 10-trace chaos + bench"]
    B2483 --> B2484
```

| Wave | Items | External Gates Needed | Parallelism Notes |
|---|---|---|---|
| **Wave R1** (`std/resilience` core) | `B-2473`, `B-2474`, `B-2475`, then `B-2476` | `B-2392` (for `B-2473`) | `B-2473`, `B-2474`, `B-2475` are file-disjoint (`gcra.cm`, `breaker.cm`, `adaptive.cm`) and run in parallel. |
| **Wave R2** (Hedge & `std/workflow` pure core) | `B-2477`, `B-2478` -> `B-2479` -> `B-2480` | `B-596`, `B-2301`, `B-2392` | `B-2477` (`std/resilience/hedge.cm`) is disjoint from `std/workflow/{core,journal,schema}.cm`. |
| **Wave W1** (Timers & Saga) | `B-2481` -> `B-2482` | `B-596`, `B-2405` | Single-package sequence (`timer_wheel.cm` -> `saga.cm`). |
| **Wave W2** (Engine & Chaos Verification) | `B-2483` -> `B-2484` | `B-2400`, `B-2401`, `B-2407`, `B-2408`, `B-2414`, `B-2415`, `B-2420`, `B-2421`, `B-2422`, `B-2427`, `B-2431` | Lands after `distributed-actors-and-broker` infrastructure waves. |

---

## 13. Contradictions, Stale-Backlog Notes & `DOCS_MAP.md` Rows

This design PR leaves `BACKLOG.md` untouched to avoid merge conflicts with active trains. When pasting `B-2473..B-2484`, reconcile these baseline findings:

1. **Contradiction `C-W1` (`BACKLOG.md:2258` stale `open` for `B-2300` / `RT1-03`):** Fixed at `prototype/src/types.rs:1368-1431,13026-13101` (`CallNames::for_idempotence`) and tested at `prototype/src/rule_tests.rs:17839`; flip `B-2300` to `done` once confirmed on the merge gate.
2. **Contradiction `C-W2` (`BACKLOG.md:2280-2281` stale `open` for `B-2322` / `RT3-12` and `B-2323` / `RT3-13`):** Fixed in commit `270e11cbf` (`std/streamstore.cm:166-249,446,539-544`, `runtime/rt_file.h:413`); flip `B-2322` and `B-2323` to `done` citing `270e11cbf`.
3. **Open Dependencies Tracked:** `B-2301` (`RT1-02`, `BACKLOG.md:2259`) remains gated before `B-2477` and `B-2478`; `B-614` (`DECISIONS.md` 118.71) migrates `borrow` annotations to implicit `read` upon landing.
4. **Companion `DOCS_MAP.md` Rows (under `## DESIGN`):**

```markdown
| `docs/design/DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md` | `std/workflow` (effect-checked durable execution, `WFJ1`/`CMSNAP01` journals, 4-level 30-day timer wheel, LIFO saga compensation with poison-pill DLQ, `Registry` schema upcasting ready for `R-DER-6` `Upcast`, child workflows & signals) and `std/resilience` (zero-alloc GCRA, 3-state circuit breaker, integer `ppm` adaptive concurrency limiter, bounded bulkheads, hedged reads), open decisions `O1..O8`, and `B-2473..B-2484` breakdown | draft | std/data.cm, std/streamstore.cm, std/sync.cm, std/time.cm, std/classified.cm, std/audit.cm, prototype/src/types.rs, prototype/src/checker.rs, prototype/src/pkg.rs, runtime/rt_reactor.h, runtime/rt_testclock.h, runtime/rt_net.h; nothing built |
| `docs/reviews/DURABLE_WORKFLOW_DETERMINISM_AND_CHAOS_PROOF.md` | Formal invariant verification (`I1..I10` mapped to `G1..G8`), 10 adversarial chaos traces (crash mid-ack, lease takeover mid-compensation, 30-day clock jump, poison-pill loop, adaptive oscillation, hedged cancel unwind, GCRA saturation, schema `Upcast`, signal/timer race, SIGTERM drain), and Critic+Challenger falsification matrix | current | review; prototype/src/types.rs, prototype/src/checker.rs, runtime/rt_reactor.h, runtime/rt_testclock.h, runtime/rt_net.h, std/streamstore.cm, std/data.cm, docs/design/DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md |
```
