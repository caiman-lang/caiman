# Caiman Language Glossary and Concepts

Status: current
Area: docs
Covers: docs/spec/LANGUAGE_GUIDE.md, docs/spec/CORE_CALCULUS.md, docs/spec/ERROR_CODES.md, prototype/src/, std/classified.cm

This glossary explains every Caiman-specific concept in plain language for web and enterprise backend engineers. Each entry explains technical terms on first use, shows verified `caiman-proto` syntax, and labels whether the capability is **Shipped today** on `main` or **In flight / Roadmap**.

> **Platform & evidence note (`DECISIONS.md` `118.64`, `118.65`):** Native Tier-1 verification runs on `aarch64-macos` (`kqueue`) and `aarch64-linux-gnu` (`epoll` default, `io_uring` opt-in). `x86_64-linux-gnu` currently carries `x86_64-linux no-evidence` until a native runner (`P4`) lands, and `x86_64-windows-gnu` is Tier-2 cross-build only. Emitted code compiles to native `C via gcc -O2` or `C via clang -O2` with zero JVM and zero tracing garbage collector (GC).

---

## At-a-Glance Concept Index

| Concept | Cluster | Status | Key Rules / Codes |
|---|---|---|---|
| Riverflow (`spawn`, `join`, `yield`, `race`, `cancel`) | 1. Riverflow | **Shipped today** (single-shard); multi-shard `B-2376` & `Scope` **Roadmap** | `G2`, `G7`, `E0403`, `E0801`, `E0805` |
| Effects (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`) | 2. Effects & Compliance | **Shipped today**; effect variables / `capability` handlers **Roadmap** | `G3`, `E0301` (`E0303` reserved) |
| `Classified[T]` & `opaque` witnesses | 2. Effects & Compliance | **Shipped today** (`Int`, `Str`, `std/acl`); `Classified[Bytes]` **Roadmap** | `E0406`, `E0706`, `E1002`, `E1401`, `E1501` |
| Layer 0–3 plain values vs. Layer 4 owned values | 3. Ownership & Memory | **Shipped today** | `G1`, `E0101`–`E0120` |
| Parameter modes (`borrow`/`var`/`unique` vs. `// modes: new`) | 3. Ownership & Memory | **Shipped today** (`// modes: new` opt-in); `B-614` default flip **In flight** | `E0102`, `E0113`, `E0118`, `E0119` |
| Lexical `arena a budget N { ... }` & `T@a` | 3. Ownership & Memory | **Shipped today** (`unbudgeted ... reason` cut) | `E0201`–`E0206` |
| `unique type` & linear `resource type` + `with` + `on_unwind` | 3. Ownership & Memory | **Shipped today** | `E0107`, `E0109`, `E0111`, `E0805` |
| Dispatch Triad (`enum`/`match`/`is`, static `Registry`, `dyn Trait`) | 4. Dispatch Triad | **Shipped today** (`sealed trait` + `const` `Registry`); dynamic `Registry`/unsealed `dyn` **Roadmap** | `E0601`, `E0606`, `E0608`, `E0612`, `E1407` |
| `map_cpu` vs. keyed `map_io` (`idempotent fn`) | 5. Scatter-Gather & Backpressure | `idempotent fn` / `E0408` **Shipped today**; `std/dist` `B-2374` **Roadmap v1.0** | `R-SND-8`, `E0408` |
| Bounded `channel(cap, Policy)` (`Block`, `Fail`, `DropNewest`, `DropOldest`) | 5. Scatter-Gather & Backpressure | **Shipped today**; multi-shard `XSHARD` `B-2376` **Roadmap v1.0** | `G2`, `E1201`–`E1205` |
| `CMSNAP01` atomic snapshots (`std/streamstore`) & `std/obs` lag metrics | 5. Scatter-Gather & Backpressure | **Shipped today** | `DECISIONS.md` `117.347`, `117.349` |

---

## 1. Riverflow Concurrency & Isolation (`G2`, `G7`)

### What is a riverflow? — **Shipped today** (single-shard)
A **riverflow** is Caiman's lightweight unit of concurrent execution. Unlike an OS thread (which reserves megabytes of stack) or a Go goroutine (a stackful green thread that allocates and grows a call stack), a riverflow is **stackless** and **cooperative**:
- **Stackless:** The compiler lowers suspending functions into compact state machines. An idle riverflow consumes only its local state frame in memory, with no `Future` wrapper objects or Rust-style `Pin` annotations.
- **Cooperative:** A riverflow yields control only at explicit suspension checkpoints (`recv`, `send` on a full `Block` channel, `yield()`, `h.join()`, `race(...)`, or suspending I/O).

You start a riverflow with `spawn f(args)` (which requires `with Spawn`), wait for its return value with `h.join()` (`with Suspend`), yield voluntarily with `yield()`, or race branches with `race(f, g)`.

### Why `"fiber"` and `"task"` are retired
Per `DECISIONS.md` round 2, `"fiber"` and `"task"` are retired across Caiman code, diagnostics, and specifications. Both terms carry baggage from thread-like green-thread models with arbitrary shared memory. **Riverflow** names Caiman's specific execution model: bounded, non-blocking, message-isolated dataflows where work moves along typed channels with explicit backpressure.

### `G2` State Isolation & `Send` (`E0403`) — **Shipped today**
Guarantee `G2` (`docs/design/ARCHITECTURE.md`) enforces **zero shared mutable state** across riverflows and shards:
- Every argument captured by `spawn f(args)` or sent across a `Channel[T]` must satisfy the `Send` marker trait.
- Plain data (`Int`, `Float`, `Str`, `Bool`, plain `struct`/`enum`), `Bytes` (moved on send), and `Channel` ends (`ch.clone()`) are `Send`.
- Types pinned to a single execution context fail at compile time with **`E0403`** (`R-SND-3`): `dyn Trait` values in v1, `@foreign` handles, `Raw[Bytes]` untyped input, and `Cell` holders (`E0401`). Moving a counted value into a `unique` channel fails with `E0402`.

### Cancellation & `on_unwind` (`G7`, `E0801`, `E0805`) — **Shipped today**
- `cancel(h)` marks riverflow `h` for cancellation at its next suspension or call checkpoint inside suspending code (non-suspending code runs to completion).
- Cancellation is a control-flow signal, **not** an exception you can catch (`E0801`). Joining a cancelled riverflow is a runtime error. To stop a worker gracefully and collect a final state, send a sentinel stop message over a channel and wait on a reply channel before `h.join()`.
- When a riverflow is cancelled or panics, the runtime unwinds all open linear resources in reverse order by running their `on_unwind(self)` blocks (`E0805` if a resource omits `on_unwind` or suspends inside `on_unwind` without a `deadline N`).

```cm
enum LeaseErr { Closed }
impl Error for LeaseErr { code: "E_LEASE", retryable: false, personal: false }

resource type Lease closes LeaseErr {
    id: Int,
    on_unwind(self) {
        // Runs automatically if the owning riverflow is cancelled before close().
        discard self.close();
    }
}

fn open_lease(id: Int): Result[LeaseErr, Lease] {
    if id <= 0 { Err(LeaseErr::Closed) } else { Ok(Lease { id: id }) }
}

fn worker(jobs: Channel[Int], done: Channel[Int]) with Suspend {
    discard try {
        with l = open_lease(7)? {
            while true {
                let v = recv(jobs);
                if v < 0 { break; }
                discard send(done, v + l.id);
            }
            Ok(0)
        }
    };
}

pub fn main() with Spawn, Suspend {
    let jobs = channel(2, Block);
    let done = channel(2, Block);
    let h = spawn worker(jobs.clone(), done.clone());
    discard send(jobs, 10);
    print("result", recv(done));
    cancel(h);
    yield(); // gives worker a checkpoint to unwind `Lease`
}
```

**In flight / Roadmap:** Multi-shard thread-per-core scheduling (`B-2376`, `CAIMAN_SHARDS=N`, lock-free `XSHARD` MPSC queues, `Place::Shard`/`Key`/`Any`), structured `Scope` (`s.spawn`, `E0306`), and `std/actor` supervision (`B-2377`) are Roadmap v1.0 / v1.5 items.

---

## 2. Effect Annotations & Compliance (`G3`, `G5`)

### What effects mean (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`) — **Shipped today**
An **effect** declared in a function's `with ...` clause states what external capabilities or scheduling operations that function may invoke:

| Effect | Permits | Notes |
|---|---|---|
| `Net` | Sockets (`tcp_listen`, `tcp_connect`, `tcp_read`, `net_deadline`) | Real sockets require `--run-c` |
| `Disk` | Filesystem & stdin (`file_open_read`, `disk_write`, `dir_sync`, `stdin_read`) | Note: conceptual `"Fs"` in early design docs is spelled **`Disk`** in `caiman-proto` |
| `Clock` | Wall & monotonic clocks (`wall_clock_ms`, `monotonic_ms`, `now`, `test_clock_advance`, `runtime_stat`) | Virtualized under `--seed` / `--test-clock` |
| `Rand` | Randomness | Prohibited inside `idempotent fn` (`E0408`) |
| `Suspend` | Yielding/blocking (`recv`, blocking `send`, `yield`, `h.join()`, `race`, socket/stdin waits) | Compiled into a stackless state machine |
| `Spawn` | Starting concurrent riverflows (`spawn f(...)`, `race(...)`) | Propagates callee's non-`Suspend` effects |
| `Foreign[X]` | Calling C functions bound to `@foreign(lib: X, ...)` | Requires `[foreign.X]` in `caiman.toml` (`E1502`) |

### Pure functions & effect propagation (`E0301`) — **Shipped today**
- **Zero hidden I/O:** A function with no `with` clause is **pure**—it cannot open a socket, touch disk, read a clock, draw random numbers, call C via `@foreign`, or suspend.
- **Inference vs. explicit boundaries (`R-EFF-2`):** Private `fn` infers its effects automatically. Every `pub fn` (and any function in a package's `exposes` list) must declare its full effect set in `with ...`, or compilation fails with **`E0301`**.
- **Propagation across `spawn`:** Starting a riverflow with `spawn f(args)` (or naming `f` in `race(...)`) performs every effect of `f` **except `Suspend`**. If `f` uses `Clock` or `Disk`, the caller that spawns `f` must also declare `Clock` or `Disk` (`E0301`), while `Suspend` remains inside the spawned riverflow unless the caller awaits it with `h.join()` or `race(...)`.
- **Deterministic simulation (`--seed`, `CAIMAN_SEED`, `--test-clock`):** Because `Clock` and `Rand` are tracked effects, `--seed N` (interpreter) and `CAIMAN_SEED=N` (compiled C) reproduce scheduler picks, `0..2` tick message delays, `now()` skew, and virtual clocks. Adding `--test-clock` (or `CAIMAN_TEST_CLOCK=1`) freezes wall/monotonic clocks so they advance only via `test_clock_advance(ms)`. Note: `--loss`, `--max-delay`, `--max-skew`, `--torn`, and simulated disk faults are **interpreter-only** (not ported to compiled C).

**In flight / Roadmap:** Generic effect variables (`E0303`), user-defined `capability` handlers (`E0303`), and `Instant` wire restrictions (`E0308`) are post-P6b Roadmap items.

### `Classified[T]` & `opaque` witness protection (`E0406`, `E0706`, `E1002`, `E1401`, `E1501`) — **Shipped today**
**Important syntax distinction:** `Classified[T]` is a **compiler-enforced erased wrapper type** (`std/classified.cm`), **not** a `with` effect. Never write `with Classified`.

- **Zero runtime cost:** `classify(x)` wraps an `Int` or `Str` (`E1401` for any other payload in v1). At runtime in the interpreter, MIR, and C backend, `Classified[T]` is erased to `T` with zero extra allocations.
- **Compile-time sink & operator refusals:**
  - **`E0406` (`R-SND-6`):** Refuses `log`, `print`, `__unit`, and `__bench` on any value containing `Classified[T]` (bare, inside `struct`, `enum`, `Option`, `Result`, `Vec`, `Cell`, `unique`, `borrow`, or `dyn Trait`).
  - **`E1002`:** Refuses `disk_write` on a value holding `Classified[T]`.
  - **`E1401`:** Refuses `==`, `!=`, ordering (`<`, `>`), `+`, `len`, field reads, `obs_f_str`, and any struct field listed in a package's `caiman.toml` `classified_fields = ["pan", "ssn"]` manifest key whose declared type is not `Classified[...]` (`Classified[Int]` or `Classified[Str]`).
  - **`E0601`:** Disallows `Classified[T]` as a generic type argument in v1.
  - **`E1501`:** Confines raw `__cls_unwrap` and `__cls_audit_send` strictly to `classified.cm` inside the toolchain's `std` root (forged `package = "std"` manifests also fail with `E1501`).
- **Safe display, comparison & audited reveal (`std/classified.cm`):**
  - Masking: `cls_mask_full(c)` returns `"****"`; `cls_mask_last(c, k)` returns `"****"` plus the last `k` (`0..4`) UTF-8 bytes when length `>= 8`.
  - Explicit compare: `cls_same_str(a, b)` and `cls_same_int(a, b)` return `Bool` (an explicit, auditable site instead of implicit `==`).
  - Audited reveal: `cls_reveal_str` / `cls_reveal_int` send a `RevealEntry { principal, kind, object, reason }` via `__cls_audit_send` *before* releasing the inner value. Unlike plain `send`, `__cls_audit_send` fails closed (`Err(AuditFail::Refused)`) on full `Fail`, `DropNewest`, `DropOldest`, or freed channels so audit evidence is never dropped before release.
- **Companion `E0706` `opaque` / `aggregates` witness protection (`std/acl.cm`):** Listing a type in a package manifest's `opaque = ["Principal", "Granted"]` forbids struct literals, field reads, and destructuring outside the defining package (`E0706`), so callers cannot forge authorization witnesses.

```cm
import std.classified;

struct Customer { id: Int, pan: Classified[Str] }

// Pure helper: zero I/O, zero clocks, zero suspension.
fn mask_pan(c: borrow Customer): Str {
    let pan = c.pan;
    cls_mask_last(pan, 4)
}

fn audit_reveal(c: borrow Customer, audit: Channel[RevealEntry]): Result[AuditFail, Str] with Suspend {
    // Sends RevealEntry first; refuses release if the audit queue cannot accept it.
    let pan = c.pan;
    cls_reveal_str(pan, audit, 7, 1, c.id, 1)
}

pub fn main() with Spawn, Suspend {
    let cust = Customer { id: 101, pan: classify("4111111111111111") };
    // `print(cust.pan);` or `cust.pan == cust.pan` would fail compile with E0406 / E1401.
    print("masked", mask_pan(cust));
    let audit = channel(2, Block);
    match audit_reveal(cust, audit.clone()) {
        Ok(raw) => {
            let entry = recv(audit);
            print("audited", entry.principal, entry.object, len(raw));
        },
        Err(_) => print("audit refused"),
    }
}
```

**In flight / Roadmap:** `Classified[Bytes]`, classified `Option`, cryptographic key zeroing, and automatic `derive Decode` classification tags are Roadmap items.

---

## 3. Ownership, Parameter Modes & Deterministic Memory (`G1`)

### Layer 0–3 Plain Values vs. Layer 4 Owned Values — **Shipped today**
Caiman splits types into two tiers so everyday business logic stays simple while hot paths remain deterministic:
- **Layer 0–3 (Plain, value-like — copy freely, never move):** `Int` (64-bit), `Float` (64-bit), `Int8`..`Int64`, `UInt8`..`UInt64`, `Bool`, `Str`, plain `struct`, plain `enum`, and `Option[T]` / `Result[E, T]` holding plain payloads. Passing or returning these never invalidates the caller's variable.
- **Layer 4 (Owned / linear / scoped):** `Bytes`, `Vec[T]`, `unique type`, `resource type`, `@foreign` handles, `arena` regions (`T@a`), and any `struct`/`enum`/`Option`/`Result` containing one.

### Parameter Modes: Current Default vs. `// modes: new` (`B-614`)
Only Layer 4 parameters care about ownership modes:

| Intent | Current Default (**Shipped today**) | `// modes: new` (**Opt-in today**; `B-614` default flip **In flight**) |
|---|---|---|
| Read without moving | `b: borrow Bytes` | `b: Bytes` (unmarked defaults to `read`) |
| Mutate caller's `var` in place | `b: var Bytes` | `var b: Bytes` |
| Move ownership into callee | `b: Bytes` or `b: unique Bytes` | `own b: Bytes` |

- **Current default trap (`E0102`, `E0113`, `E0118`, `E0119`):** Under the current default, an unmarked `b: Bytes` parameter **moves** the buffer (`E0102` on subsequent use); in-place mutation (`bytes_set`) requires a `var` binding (`E0113`); reading and mutating the same root in one call (`write_at(b, read_len(b))`) is a call-scoped alias error (`E0118`); holding an owned temporary across a `Suspend` point is `E0119`.
- **Opt-in `// modes: new` & `B-614`:** Adding `// modes: new` at the top of a `.cm` file switches the file to read-by-default (`DECISIONS.md` `118.71` verified 1,609/3,018 files with zero equivalence failures). Flipping the repo-wide parser default without `// modes: new` is tracked in `B-614` (**In flight**).

### Lexical Arenas (`arena a budget N { ... }`) & Region Escape (`E0201`–`E0205`) — **Shipped today**
An **arena** is a fixed-budget scratch allocator tied to a lexical `{ ... }` block. Everything allocated inside (`bytes_new_in(a, n)` or `T.new_in(a, ...)`) is freed together in O(1) at block exit with zero per-object destructor overhead.
- **Inferred regions (`T@a`):** The compiler tracks region membership `T@a` internally—you never write `@a` in function signatures.
- **Region safety (`E0201`–`E0206`):**
  - `E0201`: arena `a` not in scope, or handle `a` used as a value instead of the first argument to `*_new_in`.
  - `E0202`: region value escapes the block (via `return`, `?`, outer `var`/`Vec`/`Option`, `spawn`, `send`, or a trait/`dyn`/`registry` call).
  - `E0203`: `arena` or `T@a` named in a function or trait signature.
  - `E0204`: outer arena object references an inner nested arena object.
  - `E0205`: `resource type` or recursive type allocated in an arena.
  - `E0206`: arena budget is not a non-negative constant.
- **Hardening:** `RT_ARENA_GUARD=1` poisons freed arena memory in debug/ASan builds (`0` overhead in `-O2` release). Note: `unbudgeted ... reason` syntax was cut (`docs/design/SIMPLICITY_DOCTRINE.md`).

### `unique type` & Linear `resource type` (`closes`, `with`, `on_unwind`) — **Shipped today**
- **`unique type`:** A single-owner mutable record allowed to contain `Bytes` or `Vec[T]` fields (`E0109` if a plain `struct` holds them). Bind it with `let x: unique MyRec = ...;` (cannot sit in `var`, `E0111`).
- **Linear `resource type`:** OS handles, leases, and transactions must be closed **exactly once** on every path (`r.close()`, `with r = open()? { ... }`, or `on_unwind`).
  - **Syntax check:** A native resource declaration writes **`closes ErrorType` with NO colon** (`resource type Lease closes LeaseErr { ... }`), whereas a `@foreign(...)` attribute uses a colon inside its metadata (`@foreign(lib: X, reason: "...", closes: c_fn)`).
  - **Compiler checks:** `E0805` if `on_unwind(self)` is missing or suspends without `deadline N`; `E0107` on any unclosed path, double close, or dropped `Result` holding a resource.

```cm
// modes: new
enum BufErr { BadSize }
impl Error for BufErr { code: "E_BUF", retryable: false, personal: false }

unique type Packet { payload: Bytes, seq: Int }

resource type ScratchHandle closes BufErr {
    tag: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_handle(tag: Int): Result[BufErr, ScratchHandle] {
    if tag <= 0 { Err(BufErr::BadSize) } else { Ok(ScratchHandle { tag: tag }) }
}

fn checksum_packet(p: Packet): Int {
    // Under `// modes: new`, `p` is `read` (no move) and stays valid at caller.
    widen(bytes_get(p.payload, 0)) + p.seq
}

fn run_step(tag: Int): Result[BufErr, Int] {
    with h = open_handle(tag)? {
        var score = 0;
        arena scratch budget 64 {
            var tmp = bytes_new_in(scratch, 8);
            bytes_set(tmp, 0, 12);
            let pkt = Packet { payload: bytes_from_str("A"), seq: widen(bytes_get(tmp, 0)) };
            score = checksum_packet(pkt) + h.tag;
        }
        Ok(score)
    }
}

test "modes, arena, unique type, and linear with" {
    check run_step(3) == Ok(65 + 12 + 3);
    check run_step(0) is Err(BadSize);
}
```

---

## 4. The Dispatch Triad (`DECISIONS.md` `103.26`, `G5`)

Core identity features (`DECISIONS.md` `103.26`) preserve Scala/Haskell-style expressiveness without JVM boxing or hidden runtime reflection. Caiman provides three distinct, explicit dispatch tools:

### 1. Algebraic Data Types (`enum`) + Exhaustive `match` + `is` + `sealed trait` — **Shipped today**
- `enum` variants carry unboxed positional payloads and compile to dense C tag switches.
- `match` enforces exhaustiveness (`E1407` missing arm, `E1408` unreachable arm, `E0506` requiring `_` on foreign error enums).
- `x is Pattern` / `x is not Pattern` replaces `if let` / `while let` / `let ... else` (`E1414` on out-of-scope binders).
- `sealed trait` restricts `impl`s to types in the defining package (`E0608`), allowing checked exhaustiveness when matching on `dyn Trait`.

### 2. Static `Registry[K, F]` Dispatch Tables — **Shipped today** (`const` `Int` keys)
- Declared as `registry NAME: Registry[Int, fn(P...): R with E...] { 1 => fn_a, 2 => fn_b };`.
- `NAME.call(k, args...)` returns `Option[R]` (`None` if `k` is absent) and carries the exact `with` effects of `F`.
- Duplicate/non-literal keys or mismatched signatures fail at compile time with **`E0612`**.
- During lowering (`prototype/src/mono.rs`), the compiler converts the registry into a static `match` with **direct function calls** (zero function-pointer indirection or heap allocation).

### 3. Explicit `dyn Trait` over `sealed trait` — **Shipped today** (closed-world)
- `dyn Trait` makes dynamic dispatch visible in types (`borrow dyn Shape`, `unique dyn Shape`).
- Object safety (`E0606`) requires `Self` only as receiver and no generic methods. Illegal coercions (resources, `Cell`, arena values, unsealed traits, or mode mismatches) fail with `E0601`.
- In v1, `mono.rs` devirtualizes `dyn Trait` over a `sealed trait` into a closed-world tagged enum `Trait$dyn` switch (no vtable pointer heap overhead). `dyn Trait` values are non-`Send` (`E0403`) in v1.

```cm
sealed trait Shape {
    fn area(borrow self): Int;
}

struct Circle { r: Int }
struct Rect { w: Int, h: Int }

impl Shape for Circle { fn area(borrow self): Int { 3 * self.r * self.r } }
impl Shape for Rect { fn area(borrow self): Int { self.w * self.h } }

enum Route { Fast(Int), Fallback }

fn route_fast(x: Int): Int { x * 2 }
fn route_safe(x: Int): Int { x + 10 }

registry HANDLERS: Registry[Int, fn(Int): Int] {
    1 => route_fast,
    2 => route_safe,
};

fn render_shape(s: borrow dyn Shape): Int {
    s.area()
}

fn describe_shape(s: dyn Shape): Int {
    match s {
        Circle(c) => c.r,
        Rect(r) => r.w,
    }
}

test "dispatch triad: enum/is, static registry, closed-world dyn" {
    let rt = Route::Fast(1);
    let key = if rt is Fast(k) { k } else { 2 };
    check HANDLERS.call(key, 5) == Some(10);
    check HANDLERS.call(99, 5) == None;
    let s: dyn Shape = Rect { w: 3, h: 4 };
    check render_shape(s) == 12;
    check describe_shape(s) == 3;
}
```

**In flight / Roadmap:** Runtime mutable `Registry` tables, unsealed `dyn` vtables (`S5`), and first-class closures (`P6b`) are Roadmap items.

---

## 5. Distributed Scatter-Gather, Snapshots & Backpressure

### `map_cpu` vs. Keyed `map_io` (`idempotent fn` + `IdempotencyKey`, `E0408`)
Caiman separates pure compute kernels from retriable I/O operations (`docs/design/CONTROL_LEVELS.md`):
- **`map_cpu` (Compute Pattern):** A pure, non-suspending register loop operating over primitive values or borrowed `Bytes` with zero heap allocations and zero effects.
- **Keyed `map_io` (`idempotent fn` — Shipped today):** Any operation that may be retried or fanned out across workers uses `idempotent fn` plus an explicit `IdempotencyKey` parameter. Rule `R-SND-8` (**`E0408`**) rejects `Clock`, `Rand`, non-idempotent callees, and non-`idempotent` trait/`dyn` methods inside an `idempotent fn` body so retries stay deterministic.

### Bounded `channel(cap, Policy)` Backpressure — **Shipped today**
Unbounded channels do not exist in Caiman because unbounded queues cause out-of-memory tail collapses under load. Every channel requires a positive constant capacity (`E1201`) and one of four overflow policies (`E1204`):
- **`Block`:** Producer riverflow suspends until space frees—enforcing true end-to-end backpressure.
- **`Fail`:** `send` returns `Err(Full::Full)` immediately without suspending.
- **`DropNewest` / `DropOldest`:** Drops the newest or oldest item (`__cls_audit_send` refuses both so audit evidence is never silently dropped).

### `CMSNAP01` Atomic Snapshots (`std/streamstore.cm`) — **Shipped today**
`std/streamstore.cm` implements crash-safe local state persistence (`DECISIONS.md` `117.347`) using a `CMSNAP01` binary snapshot header and two alternating slot files:
1. Flush and `file_sync` the 80-byte append-only sink log (`CRC-32C` framed records).
2. Write the new snapshot to a temporary file, `file_sync`, atomically `file_replace` the older alternating slot, and `dir_sync` the directory.
3. On recovery, `ss_rec_scan` truncates any incomplete torn-tail record, loads the newest valid snapshot slot matching the sink prefix, and deduplicates replay by `(partition, offset, rule_digest)`.

### `std/obs.cm` Preallocated Prometheus & HPA Lag Gauges — **Shipped today**
`std/obs.cm` (`DECISIONS.md` `117.349`) provides observability with predictable memory:
- **Zero-allocation updates:** `obs_reg_new(max)` preallocates `1..64` counters, gauges, and histograms inside a single `Bytes` buffer; `obs_add`, `obs_set`, and `obs_observe` allocate **0 bytes** and saturate at `2^62`.
- **Prometheus & HPA lag signals:** `obs_w_metrics` renders Prometheus `0.0.4` text including self-metrics (`caiman_obs_bad_updates_total`, `caiman_obs_log_truncated_total`, and `caiman_obs_lost_updates_total`) alongside queue-lag gauges (`obs_gauge`) used to drive Horizontal Pod Autoscaler (HPA) scaling.
- **Compliance-safe JSON logs:** `obs_f_str` / `obs_f_int` / `obs_f_bool` emit valid JSON lines with prepared `obs_key` keys; passing a `Classified[Str]` fails to compile (`E1401`).

```cm
import std.obs;

struct IdempotencyKey { req_id: Int, chunk_id: Int }

fn map_cpu(n: Int): Int {
    var acc = 0;
    for i in 0..n { acc = acc + i; }
    acc
}

idempotent fn map_io(key: IdempotencyKey, val: Int): Int {
    // Calling Clock or Rand here fails at compile time with E0408.
    key.req_id * 100 + key.chunk_id + val
}

fn scatter_worker(req: Int, jobs: Channel[Int], out: Channel[Int]) with Suspend {
    while true {
        let cid = recv(jobs);
        if cid < 0 { break; }
        let v = map_cpu(cid + 2);
        discard send(out, map_io(IdempotencyKey { req_id: req, chunk_id: cid }, v));
    }
}

pub fn main() with Spawn, Suspend {
    var reg = obs_reg_new(2);
    let done = obs_counter(reg, "chunks_total");
    let lag = obs_gauge(reg, "queue_lag");
    let jobs = channel(2, Block);
    let out = channel(2, Block);

    spawn scatter_worker(5, jobs.clone(), out.clone());
    for i in 1..3 {
        discard send(jobs, i);
        obs_set(reg, lag, i);
    }
    discard send(jobs, -1);

    var sum = 0;
    for k in 0..2 {
        sum = sum + recv(out);
        obs_add(reg, done, 1);
        obs_set(reg, lag, 1 - k);
    }
    print("sum", sum, "done", obs_value(reg, done), "lag", obs_value(reg, lag));
}
```

**In flight / Roadmap:**
- **`std/dist` (`B-2374`):** High-level `Sim` / `Local` / `Cluster` scatter-gather executors (`CONTROL_LEVELS.md` L0–L2 wrappers) are **Roadmap v1.0** (gated on `P6b` closures, `B-2359` loop fusion, and `P3` completion I/O).
- **Multi-shard runtime (`B-2376`):** `CAIMAN_SHARDS=N`, lock-free `XSHARD` MPSC queues, and `Place::Shard` / `Place::Key` / `Place::Any` routing are **Roadmap v1.0**.

---

## Further Reading

- Authoring quick-reference & top-10 compiler traps: `docs/CAIMAN_AUTHOR_SKILL.md`
- Complete runnable language tour: `docs/spec/LANGUAGE_GUIDE.md`
- Architecture guarantees (`G1`–`G8`): `docs/design/ARCHITECTURE.md`
- Authoritative checker error catalog: `docs/spec/ERROR_CODES.md`
- Compliance & `Classified[T]` spec: `docs/spec/STD_CLASSIFIED.md`
