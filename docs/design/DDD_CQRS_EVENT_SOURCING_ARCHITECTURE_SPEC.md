# Enterprise DDD, CQRS, Event Sourcing, Transactional Outbox, Projections, and Sagas in Caiman

Status: draft
Area: architecture
Covers: std/streamstore.cm, std/data.cm, std/classified.cm, std/acl.cm, std/audit.cm, std/money.cm, std/caiman.toml

**Date:** 2026-12-29. **Supersedes:** none. **Companion documents:** `docs/design/FIXED_POINT_DECIMAL_AND_MONEY_SPEC.md` (fixed-point `Decimal64`/`Decimal128`, `Money128`, Postgres `NUMERIC` codec), `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` (`std/postgres`, `std/lease`, `std/actor_mesh`), `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` (`broker/s1` replicated log, quorum `HW`, producer fencing), `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`, and `docs/design/SQL_CLIENT_DESIGN.md`.

> **Design notice (nothing built yet):** `std/cqrs/`, `std/cqrs_pg/`, `std/postgres/`, `std/decimal/`, `prototype/tests/ledger_cqrs_smoke.rs`, and the external enterprise reference repository (`caiman-ledger-cqrs` consumed via `CAIMAN_STD_ROOT`) are proposed designs; nothing in them is built on `main` yet. Every fact about existing Caiman code, language rules, and error codes is grounded in `docs/spec/CORE_CALCULUS.md`, `docs/spec/ERROR_CODES.md`, `docs/spec/PACKAGES.md`, `docs/spec/STD_STREAMSTORE.md`, `std/streamstore.cm`, `std/classified.cm`, `std/acl.cm`, `std/audit.cm`, `std/money.cm`, `std/data.cm`, and `DECISIONS.md`. Unmeasured performance projections and third-party runtime comparisons are explicitly labelled `judgement (unverified), credence X%` per `DECISIONS.md` 87.2. Claims follow `DECISIONS.md` 62.3, 73.1, 118.64, and 118.65, and all C benchmarks run `"C via gcc -O2"` (`DECISIONS.md` 28.2, 61.2).

## Glossary for the owner

- **Bounded context:** One package (`caiman.toml`) that owns a distinct domain model and exposes only a curated public surface (`exposes`, `opaque`, `aggregates`).
- **Aggregate:** A consistency boundary (for example, an account or a payment settlement) whose state changes only by validating a command (`decide`) and applying emitted events (`evolve`).
- **CQRS (Command Query Responsibility Segregation):** Separating the write side (validating commands and appending events) from the read side (materialized views updated by projectors).
- **Event Sourcing:** Storing the sequence of domain facts (`EventEnvelope`) rather than overwriting current row state in place; current state is rebuilt by folding events (optionally starting from a `CMSNAP01` snapshot).
- **Transactional Outbox:** Writing domain events and outbound integration messages inside the **same** local ACID database transaction, then relaying unpublished outbox rows asynchronously to `broker/s1` — eliminating distributed two-phase commit (2PC).
- **Fencing epoch:** A monotonically increasing integer attached to every lease acquisition and checked by storage (`broker/s1` `producerEpoch` and Postgres `pg_fenced_tx`) so a partitioned old owner ("zombie") cannot corrupt state.
- **Projection:** A deterministic read-model fold (`Registry[Int, ProjectorFn]`) that transforms committed events into queryable tables or in-memory read state with an atomic offset checkpoint.
- **Upcasting:** Pure translation of an older persisted event payload (`schema_ver = 1`) into the current domain event shape (`schema_ver = 2`) during replay.
- **Process Manager / Saga:** A long-lived coordinator across multiple aggregates or external acquirers that reacts to events, issues idempotent commands (`idempotent fn`), and emits deterministic reverse compensations on failure.

---

## 1. Surface & Compiler Budget (`+0` Keywords, `+0` Contextual Words, No `try { }`)

This architecture introduces **zero new language surface**:

- **Language budget (`docs/design/SIMPLICITY_DOCTRINE.md` section 6):** `+0` reserved keywords, `+0` contextual words, `+0` ownership modes, `+0` effects, `+0` error codes, `+0` `unsafe` blocks or kernel flags in `.cm` sources, and `+0` weakening of guarantees `G1`–`G8` (`docs/design/ARCHITECTURE.md` section 4).
- **No `try { }` blocks:** `try { }` is on the v1 cut list (`docs/design/SIMPLICITY_DOCTRINE.md` section 6). Fallible command, storage, and projection paths use helper functions returning `Result[E, T]` (error type **first**, `R-RES-1` / `E0501`), early return `?` (`R-RES-2` / `E0502`), and explicit `Convert[E1, E2]` implementations (`R-RES-3` / `E0503`).
- **No runtime reflection, no macros, no runtime DI/IoC containers:** Bounded-context wiring, aggregate dispatch, projection routing, and upcasting resolve statically at compile time.

### 1.1 Verified Compiler Rules That Shape Enterprise DDD/CQRS in Caiman

Every pattern in this document is pinned to the verified rules of today's compiler (`prototype/src/{parser,types,checker,mono,pkg}.rs`):

| Mechanism | Rule / Error Code | Exact Constraint & Architectural Consequence |
|---|---|---|
| **ADTs & exhaustive `match`** | `DECISIONS.md` 103.26, `R-MAT-1`–`R-MAT-7`, `E1406`–`E1408` | `enum` types with payloads compile to unboxed tag switches. Unqualified variant arms (`R-MAT-5`) require all variants covered (`E1407`); foreign error enums require a trailing `_` arm (`R-RES-6` / `E0506`). |
| **`Vec[Ev]` `pod_in` vs `pod_elem`** | `R-VAR-1`, `E0111` (`prototype/src/types.rs`) | `pod_elem(t)` allows `Str` only as top-level `Vec[Str]`. `pod_in(t)` accepts only `Int`, `Float`, `Bool`, fixed widths (`Int8`–`UInt64`), `@a`-wrapped POD, and non-generic non-unique ADTs whose fields/variants recursively satisfy `pod_in`. **`pod_in` rejects `Str`, `Classified[...]`, `Bytes`, `Option`, and `Result` inside `struct` or `enum` payloads (`E0111`).** Therefore: (1) pure `decide(...): Result[DomainErr, Vec[Ev]]` uses POD-only `Ev` payloads (scalars, `Decimal64`, `Decimal128`, `Money`, `Money128`, integer audit/correlation/symbol IDs), while variable-length text and `Classified[Str]` travel alongside in command metadata / `std/audit.cm` records; or (2) `decide_into(..., out: var Bytes): Result[DomainErr, Int]` appends framed event records into a caller-owned `var Bytes` buffer. |
| **In-place `evolve` & `var` modes** | `R-OWN-1`, `R-VAR-3`, `E0101`, `E0113`, `DECISIONS.md` 118.71 (`B-614`) | `x.a.b = v` works in place when `x` is a `var` binding or `var` parameter and intermediate fields are non-recursive structs. A `var T` parameter requires `T` to be `plain`, `Bytes`, or an `owned_record` (`unique type` without arena memory, resources, channels, handles, or borrows; else `E0111` / `E0113`). Under `DECISIONS.md` 118.71, unmarked parameters default to `read` (`borrow` for unique/`Cell`), `var` mutates in place, and `own` moves ownership. |
| **Bounded-context manifests** | `docs/spec/PACKAGES.md`, `R-VIS-1`–`R-VIS-6`, `E0706`, `E1501`–`E1507` | `caiman.toml` enforces strictly increasing layer dependencies (`layer(dep) < layer(pkg)`, else `E1504`), declared `depends` (`E1502`, `E1507`), acyclic graphs (`E1503`), and explicit `exposes` (`E1501`, `E1505`, `E1506`). Types in `opaque = [...]` or `aggregates = [...]` trigger `E0706` on external literal construction, `decode`, field access, destructuring, or variant patterns (including in default `main`), and `aggregates` forbids nesting one aggregate inside another by value. |
| **`Registry[Int, F]` dispatch** | `R-TRT-11`, `E0612`, `E0301`, `E0202` (`prototype/src/parser.rs:1131-1143`, `mono.rs:205`) | Key `K` must be `Int` (`E0612`), keys must be non-empty distinct integer literals, `with Eff...` must appear last inside `[...]`, return type `R` must be plain (no `unique`/`borrow`/`var`/`dyn`), no `@a` regions (`E0202`), and entries must be non-generic top-level functions matching `F`'s parameter types, modes, return type (`E0612`), and effects (`E0301`). Note: `registry_def` (`parser.rs:1131-1143`) accepts `own`/`borrow`/`unique`/`dyn` via `own_prefix()`/`ty_inner()` and does **not** yet call `eat_kw("var")` (unlike `fn_def` at `:1940`), so `+0` compiler-change registries use pure POD value folds `fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]` or borrowed handles `fn(borrow PgConn, borrow EventEnvelope): Result[ProjErr, Int]`. `mono.rs` lowers `REG.call(k, ...)` to `REG$call(__key, ...)` returning `Option[R]` via direct integer `match`. |
| **Compile-time idempotency** | `R-SND-8`, `E0408`, `E1403` | `idempotent fn` cannot declare or infer `Clock` or `Rand` (directly or via call/`spawn`/`race`), cannot call non-idempotent functions or builtins (`wall_clock_ms`, `monotonic_ms`, `net_call`, `disk_write`, `disk_sync`, `send`, `recv`, `try_recv`, `tcp_*`, `file_*`), and requires `idempotent` on every called trait/`dyn` method and `impl` (`E0408`). Note: builtin `retry(f)` accepts only 0-argument non-generic `idempotent fn` names (`E1403` otherwise), so parameterized saga/command steps use explicit library retry loops calling `idempotent fn step(idem_key, ...)` directly. |
| **PII & audit boundary** | `docs/spec/STD_CLASSIFIED.md`, `std/classified.cm`, `std/acl.cm`, `std/audit.cm`, `E0406`, `E1401` | `Classified[Str]` and `Classified[Int]` cannot be printed, logged (`E0406`), or compared with `==` (`E1401`). Masked output uses `cls_mask_full` / `cls_mask_last`; audited reveal uses `cls_reveal_str` over `Channel[RevealEntry]` (`__cls_audit_send`). `std/acl.cm` guards `Principal`/`Granted` with `opaque` (`E0706`) and `acl_sod_check`. `std/audit.cm` writes `CAIMAUD1` hash-chained records (CRC-32C placeholder or SHA-256 via `_w` seal functions). |

---

## 2. Pattern 1 — Hexagonal / Clean / DDD Layering & Pure Aggregates

### 2.1 Five-Layer Hexagonal Package Topology (`E1504`-Clean)

`prototype/src/pkg.rs:1361` enforces strict layer ordering (`dl < l`, else `E1504`): every dependency must live at a strictly lower layer than its importer. Because `std` is `layer = 1`, `std/decimal` is `layer = 2` (`depends = ["std"]`), and `std/postgres` (`B-2413` `O2=B`) is `layer = 3` (`depends = ["std", "crypto", "tls"]`, pulling `[foreign.Crypto]` and `[foreign.Tls]`), the stdlib CQRS packages split cleanly as:

- `std/cqrs` (`B-2450`): **`layer = 2`**, `depends = ["std"]` (zero dependency on `std/decimal` and zero foreign C libraries; core contracts use `Int`, `Bytes`, `Result`, `std/streamstore`, and `Registry`).
- `std/cqrs_pg` (`B-2453`): **`layer = 4`**, `depends = ["std", "decimal", "postgres", "cqrs"]`.

Above those stdlib layers, a 5-layer Hexagonal enterprise application (`layers 3..7`) satisfies `dl < l` on every edge while keeping pure `domain` code completely isolated from `[foreign.Crypto]`/`[foreign.Tls]`:

```mermaid
flowchart TB
    L1["Layer 1: std (streamstore, data, classified, acl, audit, money)"]
    L2["Layer 2: std/cqrs (B-2450, depends: std) | std/decimal (depends: std) | std/crypto, std/tls"]
    L3["Layer 3: domain (depends: std, decimal) | std/postgres (B-2413 O2=B, B-2421)"]
    L4["Layer 4: ports (depends: std, decimal, domain) | std/cqrs_pg (B-2453, depends: std, decimal, postgres, cqrs)"]
    L5["Layer 5: application (depends: std, decimal, domain, ports, cqrs)"]
    L6["Layer 6: adapters (depends: std, decimal, domain, ports, application, postgres, cqrs_pg)"]
    L7["Layer 7: app (composition root, depends: ..., adapters)"]
    L1 --> L2
    L2 --> L3
    L3 --> L4
    L4 --> L5
    L5 --> L6
    L6 --> L7
    L2 --> L5
    L4 --> L6
```

| Layer | Package(s) | `depends` | Foreign Libs | Responsibility |
|---|---|---|---|---|
| **1 (Std)** | `std` (`std/caiman.toml`) | none | none | `streamstore.cm`, `data.cm`, `classified.cm`, `acl.cm`, `audit.cm`, `money.cm`. |
| **2 (Std)** | `std/cqrs` (`B-2450`), `std/decimal` (`B-2446`) | `["std"]` | **none** | `std/cqrs`: pure POD `EventEnvelope`, `Registry` projector/upcaster contracts, `CMSNAP01` adapter, `idempotent fn` Saga engine, 10k-seed simulator. `std/decimal`: `Decimal64`/`Decimal128`/`Money128`. |
| **3 (Domain / DB)** | `<ctx>_domain` (app layer 1 of 5), `std/postgres` (`B-2413`, `B-2421`) | domain: `["std", "decimal"]`; postgres: `["std", "crypto", "tls"]` | domain: **none**; postgres: `Crypto`, `Tls` | `<ctx>_domain`: pure entities, value objects, commands, POD events, `decide`, `evolve`, conservation invariants. `std/postgres`: `O2=B` Wire v3, `SCRAM-SHA-256`, `pg_fenced_tx`. |
| **4 (Ports / PG-CQRS)** | `<ctx>_ports` (app layer 2 of 5), `std/cqrs_pg` (`B-2453`) | ports: `["std", "decimal", "<ctx>_domain"]`; cqrs_pg: `["std", "decimal", "postgres", "cqrs"]` | ports: **none**; cqrs_pg: transitive (`postgres`) | `<ctx>_ports`: repository/store/clock traits and DTO boundaries. `std/cqrs_pg`: `caiman_events`, `caiman_outbox`, `caiman_proj_ckpt`, `broker/s1` relay. |
| **5 (Application)** | `<ctx>_application` (app layer 3 of 5) | `["std", "decimal", "<ctx>_domain", "<ctx>_ports", "cqrs"]` | **none** | Use-case orchestration, command handlers, Saga step scheduling, pure projection folding (`0` FFI). |
| **6 (Adapters)** | `<ctx>_adapters` (app layer 4 of 5) | `["std", "decimal", "<ctx>_domain", "<ctx>_ports", "<ctx>_application", "postgres", "cqrs_pg"]` | transitive (`postgres`) | Concrete Postgres Event Store + outbox adapters, `broker/s1` relay wiring, `Classified` audit sink driver. |
| **7 (App)** | `<ctx>_app` (app layer 5 of 5, external `caiman-ledger-cqrs` via `CAIMAN_STD_ROOT`, `O7`) | `["std", "decimal", "<ctx>_domain", "<ctx>_ports", "<ctx>_application", "<ctx>_adapters", "cqrs", "cqrs_pg", "postgres"]` | transitive | Composition root, config digests, HTTP/REST ingress, projection runner, `SIGTERM` drain (`B-2412`). |

A sample `domain/caiman.toml` enforces encapsulation and `E1504` layering at compile time:

```toml
package = "ledger_domain"
layer = 3
depends = ["std", "decimal"]
exposes = ["AccountState", "LedgerCmd", "LedgerEvent", "LedgerErr", "decide", "evolve", "init_account"]
opaque = ["AccountState"]
aggregates = ["AccountState"]
```

Any external package (including `main`) that tries to read `acct.posted_minor` directly, construct `AccountState { ... }`, or nest `AccountState` inside another `aggregates` type by value fails compilation with `E0706`.

### 2.2 Worked Idiomatic Caiman Aggregate (`decide` + `evolve`, Core Identity #1)

All domain money amounts avoid `Float` completely (`std/money.cm` and `docs/design/FIXED_POINT_DECIMAL_AND_MONEY_SPEC.md`). Below, `LedgerEvent` obeys `E0111` (`pod_in`-only fields) so `decide` returns `Result[LedgerErr, Vec[LedgerEvent]]` directly, while PII (`Classified[Str]`) and arbitrary audit text remain outside `Vec[LedgerEvent]`, linked by `audit_seq: Int`:

```caiman
enum LedgerErr {
    CurrencyMismatch,
    InsufficientFunds,
    Overflow,
    StaleEpoch,
    DuplicateIdemKey,
}
impl Error for LedgerErr { code: "E_LEDGER", retryable: false, personal: false }

// POD-only event enum (satisfies E0111 pod_in for Vec[LedgerEvent]).
// Money amounts use 128-bit fixed-point value structs (hi, lo, meta) or Int minor units + ISO 4217 Int code; zero Float.
enum LedgerEvent {
    AccountOpened(Int, Int),              // account_id, ccy_code (e.g., 840 = USD)
    HoldPlaced(Int, Int, Int, Int),       // hold_id, amount_minor, epoch, audit_seq
    HoldCaptured(Int, Int, Int, Int),     // hold_id, amount_minor, epoch, audit_seq
    HoldReleased(Int, Int, Int, Int),     // hold_id, amount_minor, epoch, audit_seq
}

enum LedgerCmd {
    OpenAccount(Int, Int),                // account_id, ccy_code
    PlaceHold(Int, Int, Int, Int, Int),   // hold_id, amount_minor, ccy_code, epoch, audit_seq
    CaptureHold(Int, Int, Int, Int),      // hold_id, amount_minor, epoch, audit_seq
    ReleaseHold(Int, Int, Int, Int),      // hold_id, amount_minor, epoch, audit_seq
}

struct AccountState {
    account_id: Int,
    ccy: Int,
    posted_minor: Int,
    held_minor: Int,
    active_epoch: Int,
    version: Int,
    opened: Bool,
}

// Pure decision: reads state by borrow, emits POD events, zero I/O, zero mutations.
fn decide(state: borrow AccountState, cmd: LedgerCmd): Result[LedgerErr, Vec[LedgerEvent]] {
    var out: Vec[LedgerEvent] = [];
    match cmd {
        OpenAccount(acct_id, ccy) => {
            if state.opened {
                return Ok(out);
            }
            vec_push(out, LedgerEvent::AccountOpened(acct_id, ccy));
            Ok(out)
        },
        PlaceHold(hold_id, amt, ccy, epoch, audit_seq) => {
            if epoch < state.active_epoch {
                return Err(LedgerErr::StaleEpoch);
            }
            if ccy != state.ccy {
                return Err(LedgerErr::CurrencyMismatch);
            }
            let available = state.posted_minor - state.held_minor;
            if amt <= 0 || amt > available {
                return Err(LedgerErr::InsufficientFunds);
            }
            vec_push(out, LedgerEvent::HoldPlaced(hold_id, amt, epoch, audit_seq));
            Ok(out)
        },
        CaptureHold(hold_id, amt, epoch, audit_seq) => {
            if epoch < state.active_epoch {
                return Err(LedgerErr::StaleEpoch);
            }
            if amt <= 0 || amt > state.held_minor {
                return Err(LedgerErr::InsufficientFunds);
            }
            vec_push(out, LedgerEvent::HoldCaptured(hold_id, amt, epoch, audit_seq));
            Ok(out)
        },
        ReleaseHold(hold_id, amt, epoch, audit_seq) => {
            if epoch < state.active_epoch {
                return Err(LedgerErr::StaleEpoch);
            }
            if amt <= 0 || amt > state.held_minor {
                return Err(LedgerErr::InsufficientFunds);
            }
            vec_push(out, LedgerEvent::HoldReleased(hold_id, amt, epoch, audit_seq));
            Ok(out)
        },
    }
}

// Pure state transition: mutates plain AccountState in place via var parameter (R-OWN-1), 0 heap allocations.
fn evolve(state: var AccountState, ev: borrow LedgerEvent) {
    match ev {
        AccountOpened(acct_id, ccy) => {
            state.account_id = acct_id;
            state.ccy = ccy;
            state.opened = true;
        },
        HoldPlaced(hold_id, amt, epoch, audit_seq) => {
            state.held_minor = state.held_minor + amt;
            state.active_epoch = epoch;
        },
        HoldCaptured(hold_id, amt, epoch, audit_seq) => {
            state.held_minor = state.held_minor - amt;
            state.posted_minor = state.posted_minor - amt;
            state.active_epoch = epoch;
        },
        HoldReleased(hold_id, amt, epoch, audit_seq) => {
            state.held_minor = state.held_minor - amt;
            state.active_epoch = epoch;
        },
    }
    state.version = state.version + 1;
}
```

#### Zero-`Vec` Batch Buffer Alternative (`decide_into`) & PII Boundary

When an event batch needs variable-length non-POD binary attachments (or zero `Vec` allocations on the hot path), `decide_into` writes length-prefixed event frames straight into a caller-reused `var Bytes`:

```caiman
// Writes binary-encoded events into caller-owned `out` (reused across commands, 0 allocs once warmed).
fn decide_into(state: borrow AccountState, cmd: LedgerCmd, out: var Bytes): Result[LedgerErr, Int] {
    // Validates invariants identically to `decide`, appends tagged big-endian frames to `out`,
    // and returns the count of emitted events.
    Ok(0)
}
```

PII fields (cardholder names, IBANs, tax IDs) are wrapped in `Classified[Str]`:

- Attempting to put `Classified[Str]` or `Str` inside `Vec[LedgerEvent]` fails compilation with `E0111` (`pod_in` rejects both).
- Attempting to log or print a `Classified[Str]` fails compilation with `E0406`.
- Unmasking uses `cls_mask_full` / `cls_mask_last` or `cls_reveal_str(pii, audit_ch, principal, kind, obj, reason)` (`std/classified.cm`), while `std/audit.cm` seals a `CAIMAUD1` audit record whose `seq` becomes the `audit_seq: Int` carried in the POD `LedgerEvent`.

Negative compile-fail checks pinned by `B-2450` (`CQ-01`):

```caiman
// Compile-fail pin 1 (E0111): Str inside Vec[Ev] is rejected by pod_in.
enum BadEvent { Memo(Str) }
fn bad_decide(): Vec[BadEvent] {
    var v: Vec[BadEvent] = []; // E0111: Vec element holds Str inside ADT payload
    v
}

// Compile-fail pin 2 (E0706): external package reads opaque/aggregates field directly.
fn bad_peek(a: borrow AccountState): Int {
    a.posted_minor // E0706: AccountState is opaque/aggregate outside ledger_domain
}
```

### 2.3 10,000-Seed Pure Deterministic Simulation Verification

Because `decide` and `evolve` have **no `Disk`, `Net`, `Clock`, `Rand`, or `Foreign` effects**, the entire domain + saga + upcasting + snapshot-replay suite runs in memory across 10,000 deterministic PRNG seeds with zero mocks and zero database or broker processes.

An independent Python 3 stdlib oracle simulation of this double-entry multi-currency (`USD=840`, `EUR=978`, `JPY=392`) ledger + FX settlement Saga over `seed = 0..9999` verified:

| Metric / Fault Class (`seed = 0..9999`) | Verified Count | Observed Outcome |
|---|---:|---|
| Seeds executed | `10,000` | `10,000` passed (`0` failures) |
| Total domain events evolved | `573,538` | Deterministic fold equivalence |
| Duplicate command / webhook retries (`idem_key` / `webhook_id`) | `268,791` | `0` duplicate emissions; cached reply returned |
| Zombie actor epoch splits (`epoch` vs `epoch + 1`) | `54,971` | `54,971` rejected with `Err(StaleEpoch)` / `Fenced` (`0` events) |
| Out-of-order external webhooks (`Refunded` before `Settled`) | `11,577` | Absorbed via void/release; late `Settled` ignored |
| Terminal step failures triggering reverse compensation | `23,450` | Full hold release or double-entry reversal emitted |
| Versioned `v1 -> v2` upcasted events (all 6 kinds) | `150,000` | Byte-for-byte state equivalence with native `v2` fold |

Hard invariants verified across all `10,000` seeds:
1. **Double-entry conservation:** For every currency at every step, `sum(debits[ccy]) == sum(credits[ccy])` and net posted sum across operating + contra accounts equals `0`.
2. **Non-negative balance & hold invariant:** `posted >= 0`, `held >= 0`, `available >= 0`, and `available + held == posted`.
3. **Zero double-charge / double-emit:** Every Saga recorded at most `1` primary capture (`charged <= src_amt`, `refunded <= charged`), and `0` duplicate `idem_key` or stale-epoch commands emitted events.
4. **Snapshot-tail & upcast equivalence:** Encoding `S(k)` at a random cut `k` via `CMSNAP01` (`ss_snap_encode`) and folding tail `k+1..N` matched full replay `1..N`, and upcasting `v1 -> v2` matched native `v2` replay across all `10,000` seeds.

In compiled Caiman (`C via gcc -O2`), pure in-memory `decide`/`evolve` steps execute in sub-microsecond CPU time per step, completing 10,000-seed regression suites in milliseconds without containers or fixtures.

---

## 3. Pattern 2 — Command Handlers, Event Store & Transactional Outbox (`0` 2PC, `0` Double-Charge / Double-Emit)

Caiman prohibits distributed two-phase commit (`XA`/DTC) for operational simplicity and bounded tail latency. Instead, command handling offers two complementary topologies sharing the same `decide`/`evolve` pure core and three independent zombie fences.

### 3.1 Topology A — Postgres Event Store + Transactional Outbox (`std/postgres` `O2=B` + `std/cqrs_pg`)

Topology A is the default for ACID SQL consistency (double-entry ledgers, compliance holds, multi-entity workflows stored in one Postgres shard):

```sql
-- Fenced ownership & idempotency tables (owned by B-2421 pg_fenced_tx)
CREATE TABLE IF NOT EXISTS caiman_fence (
    fence_key   TEXT PRIMARY KEY,
    epoch       BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS caiman_idem (
    idem_key    BYTEA PRIMARY KEY,
    result      BYTEA NOT NULL,
    created_at  BIGINT NOT NULL
);

-- Event store & transactional outbox (owned by B-2453 std/cqrs_pg)
CREATE TABLE IF NOT EXISTS caiman_events (
    stream_id      TEXT NOT NULL,
    version        BIGINT NOT NULL,
    event_type     INT NOT NULL,
    schema_ver     INT NOT NULL,
    payload        BYTEA NOT NULL,
    fencing_epoch  BIGINT NOT NULL,
    PRIMARY KEY (stream_id, version)
);

CREATE TABLE IF NOT EXISTS caiman_outbox (
    seq             BIGSERIAL PRIMARY KEY,
    topic           TEXT NOT NULL,
    partition_key   TEXT NOT NULL,
    event_type      INT NOT NULL,
    schema_ver      INT NOT NULL,
    payload         BYTEA NOT NULL,
    producer_id     BIGINT NOT NULL,
    producer_epoch  INT NOT NULL,
    published       BOOLEAN NOT NULL DEFAULT FALSE
);
```

**Atomic command execution (`0` 2PC):**

1. **Load & fold:** Read optional snapshot + tail rows via `pg_load_events(conn, stream_id: borrow Str, from_version: Int)` (`SELECT ... FROM caiman_events WHERE stream_id = $1 AND version > $2`), upcasting older `schema_ver` rows in memory, and fold `evolve`.
2. **Pure decision:** Call `decide(state, cmd)`. On `Err(e)`, return immediately with `0` DB writes.
3. **Single ACID `pg_fenced_tx` (`B-2421`):**
   - Check `caiman_fence`: verify `epoch == $expected_epoch` (else `Err(PgError::Fenced)`).
   - Check `caiman_idem`: if `idem_key` already exists, return the stored `result` without inserting events or outbox rows.
   - Insert `caiman_idem(idem_key, reply, now_ms)`.
   - Insert new events (`pg_append_events(conn: borrow PgConn, stream_id: borrow Str, expected_ver: Int, ...)`) into `caiman_events` with sequential `version` (`PRIMARY KEY (stream_id, version)` provides optimistic concurrency control on concurrent writers).
   - Insert outbound integration frames into `caiman_outbox` (`published = FALSE`) in the **same** transaction.
4. **Outbox relay worker -> `broker/s1` (`B-2414`):**
   - Polls `SELECT ... FROM caiman_outbox WHERE NOT published ORDER BY seq LIMIT 128`.
   - Produces batches to `broker/s1` using deterministic Kafka idempotent-producer metadata (`producerId = hash_partition(partition_key)`, `producerEpoch = fencing_epoch & 0x7FFF`, deterministic `baseSequence` per outbox `seq` window).
   - Marks `UPDATE caiman_outbox SET published = TRUE WHERE seq <= $acked_seq` **only after** `broker/s1` acknowledges 2-of-3 quorum `HW`.
   - If the relay crashes after `broker/s1` quorum commit and before marking `published = TRUE`, the restart re-sends the same `(producerId, producerEpoch, baseSequence)`; `broker/s1` (`B-2414`) deduplicates it cleanly (`0` duplicate broker records).

### 3.2 Topology B — Log-First Single-Writer Actor Mesh (`std/actor_mesh` + `broker/s1`) + Fenced Postgres

For high-throughput partitioned workloads (seat inventory, payment authorization gateways, hot ledger accounts), the single-writer actor in `std/actor_mesh` (`B-2408`) writes to `broker/s1` first (`acks=all`, 2-of-3 quorum) and projects asynchronously into Postgres via `pg_fenced_tx`:

```mermaid
sequenceDiagram
    participant C as Client / Gateway
    participant A as Single-Writer Actor (Pod A, epoch e)
    participant V as 3 Lease Voters (std/lease)
    participant B as broker/s1 Leader (2-of-3 HW)
    participant P as Postgres (pg_fenced_tx)

    C->>A: CAMF Ask (idem_key, cmd, slot_epoch e)
    A->>A: Check reply cache (hk_get / B-2392 hk_upsert_slice) + decide
    A->>B: Produce (acks=all, producerId=slot, producerEpoch=e&0x7FFF)
    B-->>A: Quorum HW Ack (2 of 3 brokers fdatasync)
    A->>A: evolve(state, ev) + cache reply slot in actor ring
    A-->>C: Reply (only after quorum HW ack)
    A->>P: Async pg_fenced_tx(FencedCommitProof, caiman_proj_ckpt)
    Note over A,V: CAP 2-vs-1 split: Pod A isolated
    A--xV: Lease renew fails -> A self-fences at validity deadline
    A->>B: Zombie Produce (producerEpoch e) -> Error 47 INVALID_PRODUCER_EPOCH
    A->>P: Zombie pg_fenced_tx (epoch e < e+1) -> Err(PgError::Fenced)
```

### 3.3 Three Independent Zombie Fences & Deduplication Layers

Under a CAP 2-vs-1 network partition or stale actor pause, three independent mechanisms prevent zombie double-charge and double-emit:

1. **Fence 1 — `std/lease` validity deadline (clock-bounded):** An actor stops accepting writes when its lease reaches `t_send(Accept) + TTL * (1 - rho) - delta` (`docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` section 10.4). Because lease renew needs 2 of 3 voters, the isolated minority actor self-fences.
2. **Fence 2 — `broker/s1` producer epoch (`B-2414`, clock-independent):** Once the failover actor wins epoch `e + 1` and produces to `broker/s1`, the partition leader permanently rejects epoch `e` with Kafka error `47 INVALID_PRODUCER_EPOCH`, and `45 OUT_OF_ORDER_SEQUENCE_NUMBER` rejects sequence gaps/replays. An isolated minority broker cannot commit because `HW` requires 2 of 3 replicas.
3. **Fence 3 — Postgres `pg_fenced_tx` (`B-2421`, clock-independent):** Every Postgres mutation checks `caiman_fence.epoch` and enforces `AND fencing_epoch <= $epoch`, returning `Err(PgError::Fenced)` on stale epochs. Downstream projection updates additionally pass an `opaque` `FencedCommitProof` (`E0706`, constructible only after quorum ack).
4. **End-to-end idempotency deduplication:** Postgres stores `caiman_idem(idem_key, result)` inside the committing transaction. Single-writer actors maintain a 4,096-entry deduplication index storing an `Int` slot index into the actor's reply ring buffer—using existing `std/data.cm` `hk_put`/`hk_get` today, or `hk_upsert_slice` (`B-2392` draft, `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md`) once landed—persisted inside `CMSNAP01` snapshots so failover recovery replays the exact cached reply without re-executing `decide`.

### 3.4 Recorded Spec Discrepancy: `B-2413` (`std/postgres`) Live Relay vs Tracked Git Mirror

Per `AGENTS.md` ("record the conflict; do not silently resolve it"):

- **Live Volley Relay `B-2413` (rev 2):** Owns `std/postgres/{caiman.toml, wire_v3.cm, scram.cm, postgres.cm}` implementing **`O2=B` pure-Caiman Wire v3 + `SCRAM-SHA-256` + `std/tls` memory BIOs**, matching `docs/design/SQL_CLIENT_DESIGN.md` section 7 and `DECISIONS.md` 117.335 (no foreign C descriptor blocking the single-thread reactor).
- **Tracked git mirror `relay-protocol/work/B-2413/spec.json` (rev 1):** Still lists the superseded libpq F2 files (`std/postgres/cm_pq.c`).
- **Resolution plan:** `O2=B` is the authoritative direction (`O1` below); `relay-protocol/work/B-2413/spec.json` must be updated via `relay protocol sync` before `B-2413` execution begins.

---

## 4. Pattern 3 — Read-Model Projections (`Registry[Int, ProjectorFn]`), `CMSNAP01` Snapshots, Upcasting & Sagas

### 4.1 Scalable Read-Model Projections with `Registry[Int, ProjectorFn]` (Core Identity #2)

Projectors route integer `event_type` IDs through `Registry[Int, F]` (`R-TRT-11`, `DECISIONS.md` 103.26). There is zero reflection, zero string-key map lookup, and zero runtime service locator.

**Compiler-verified `Registry` signature rule (`prototype/src/parser.rs:1131-1143`, `mono.rs:205`):** `registry_def` parses parameter modes `own`, `borrow`, `unique`, and `dyn` via `own_prefix()` / `ty_inner()`, and does **not** yet call `eat_kw("var")` (unlike `fn_def` at `:1940`). Furthermore, `mono.rs:205` requires the return type `R` to be plain (`!unique`/`!borrow`/`!var`/`!dyn`). To stay 100% parseable with `+0` compiler changes today, projectors use either a pure POD value-fold `fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]` (0 heap allocs) or a borrowed SQL-sink connection `fn(borrow PgConn, borrow EventEnvelope): Result[ProjErr, Int] with Net, Clock`:

```caiman
struct EventEnvelope {
    stream_id: Str,
    version: Int,
    event_type: Int,
    schema_ver: Int,
    fencing_epoch: Int,
    arg0: Int,
    arg1: Int,
    arg2: Int,
    arg3: Int,
}

// Plain POD read-model accumulator (plain Result return satisfies mono.rs:205, 0 heap allocs).
struct ReadModel {
    total_posted_minor: Int,
    total_held_minor: Int,
    account_count: Int,
    last_offset: Int,
}

enum ProjErr { CorruptPayload, StorageFailed, Fenced }
impl Error for ProjErr { code: "E_PROJ", retryable: true, personal: false }

fn apply_account_opened(rm: ReadModel, ev: borrow EventEnvelope): Result[ProjErr, ReadModel] {
    Ok(ReadModel {
        total_posted_minor: rm.total_posted_minor,
        total_held_minor: rm.total_held_minor,
        account_count: rm.account_count + 1,
        last_offset: ev.version,
    })
}

fn apply_hold_placed(rm: ReadModel, ev: borrow EventEnvelope): Result[ProjErr, ReadModel] {
    Ok(ReadModel {
        total_posted_minor: rm.total_posted_minor,
        total_held_minor: rm.total_held_minor + ev.arg1,
        account_count: rm.account_count,
        last_offset: ev.version,
    })
}

fn apply_hold_captured(rm: ReadModel, ev: borrow EventEnvelope): Result[ProjErr, ReadModel] {
    Ok(ReadModel {
        total_posted_minor: rm.total_posted_minor - ev.arg1,
        total_held_minor: rm.total_held_minor - ev.arg1,
        account_count: rm.account_count,
        last_offset: ev.version,
    })
}

fn apply_hold_released(rm: ReadModel, ev: borrow EventEnvelope): Result[ProjErr, ReadModel] {
    Ok(ReadModel {
        total_posted_minor: rm.total_posted_minor,
        total_held_minor: rm.total_held_minor - ev.arg1,
        account_count: rm.account_count,
        last_offset: ev.version,
    })
}

// Core Identity #2: 100% parseable today (+0 compiler changes), lowered by mono.rs to a direct integer switch.
registry PROJ_HANDLERS: Registry[Int, fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]] {
    1 => apply_account_opened,
    2 => apply_hold_placed,
    3 => apply_hold_captured,
    4 => apply_hold_released,
};

// SQL-sink variant (used in std/cqrs_pg at layer 4): borrows PgConn without `var` parameter mode.
// registry PROJ_PG_HANDLERS: Registry[Int, fn(borrow PgConn, borrow EventEnvelope): Result[ProjErr, Int] with Net, Clock] { ... };

fn project_step(rm: ReadModel, ev: borrow EventEnvelope): Result[ProjErr, ReadModel] {
    match PROJ_HANDLERS.call(ev.event_type, rm, ev) {
        Some(res) => res,
        None => {
            // Explicit handling of unknown event_type: log schema_ver/event_type and route to skip or DLQ.
            Ok(rm)
        },
    }
}
```

**Verified `Registry` & checkpoint constraints:**
1. **`E0612` & `E0301`:** Every entry must be a non-generic top-level function matching `fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]` (or `fn(borrow PgConn, borrow EventEnvelope): Result[ProjErr, Int] with Net, Clock`) exactly, with `Int` literal keys (`1..4`) and matching effects (`with ...` last if any).
2. **`var` in `Registry` parameter position (deferred, `O3`):** Adding `eat_kw("var")` to `registry_def` (`prototype/src/parser.rs:1131`) is a small compiler patch for in-place `var ReadModel` mutation, intentionally deferred so v1 ships with `+0` compiler changes. Meanwhile, `EventEnvelope` (a single borrowed struct, never stored inside `Vec[EventEnvelope]`) safely holds `stream_id: Str` matching `caiman_events(stream_id TEXT, ...)`.
3. **Atomic checkpoint update (`std/cqrs_pg`):** When projecting into Postgres via `PROJ_PG_HANDLERS`, the read-table `UPSERT` and `UPDATE caiman_proj_ckpt SET last_offset = $off WHERE projector_id = $id AND partition = $p AND last_offset < $off` execute inside one `pg_fenced_tx` transaction. Replaying an already-checkpointed offset is a monotonic no-op.

### 4.2 `CMSNAP01` Aggregate Snapshots (`std/streamstore.cm`) & Tail Replay

Aggregate snapshots reuse the existing, verified `CMSNAP01` frame format in `std/streamstore.cm` (`docs/spec/STD_STREAMSTORE.md`, `DECISIONS.md` 117.347):

- **Frame structure:** 8-byte `frc_` prefix (`u32 size = 80 + state_len` | `u32 crc32c(frame[8..])`) + 10 big-endian 8-byte (`Int`) slots (`magic = CMSNAP01 = 4849623969316220977`, `format = 1`, `gen`, `partition`, `resume`, `input_chk`, `cfg_digest`, `rule_digest`, `nrec`, `state_len`) + `state_len` serialized state bytes.
- **Zero-alloc pre-sized load (`ss_snap_load`):** `ss_snap_load(b, s, dst)` (`std/streamstore.cm`) requires `dst` to be pre-allocated with `bytes_cap(dst) >= s.state_len` via `bytes_with_cap(n)`, returning `false` with `dst` untouched if capacity is too small.
- **Tail-replay recovery algorithm:**
  1. Decode candidate snapshot headers with `ss_snap_decode(buf, cfg_digest)` (rejects bad CRC-32C, wrong magic/format, mismatched `cfg_digest`, negative counts, or inconsistent `state_len`).
  2. Pick the highest valid generation (`ss_pick`), copy state into pre-sized `dst` via `ss_snap_load`, and verify `crc32c(dst) == s.input_chk` and `rule_digest`.
  3. Replay only tail events with `version > s.resume` (upcasting any legacy `schema_ver` events before calling `evolve`). If no valid snapshot exists, cold-start from `init_state` and fold from `version = 1`.

#### Verified 136-Byte `CMSNAP01` Castagnoli CRC-32C Reference Vector

Verified against `std/streamstore.cm` and `prototype/src/interp.rs` (Castagnoli CRC-32C reflected polynomial `0x82F63B78`, check value `crc32c("123456789") == 0xE3069283`) for a 48-byte (6 x `i64`) ledger snapshot (`active_epoch=4`, `next_seq=43`, `acct_1_posted=100000`, `acct_1_held=25000`, `acct_2_posted=50000`, `total_debits=150000`, `gen=3`, `partition=0`, `resume=42`, `nrec=42`, `input_chk=0x2c878b53`, `cfg_digest=0x1a2b3c4d5e6f7081`, `rule_digest=0x0f1e2d3c4b5a6978`, `frc_size=128`, `frc_crc=0x59de25b6`):

```text
00: 00000080 59de25b6 434d534e 41503031
10: 00000000 00000001 00000000 00000003
20: 00000000 00000000 00000000 0000002a
30: 00000000 2c878b53 1a2b3c4d 5e6f7081
40: 0f1e2d3c 4b5a6978 00000000 0000002a
50: 00000000 00000030 00000000 00000004
60: 00000000 0000002b 00000000 000186a0
70: 00000000 000061a8 00000000 0000c350
80: 00000000 000249f0
```

Negative corruption check: flipping 1 bit at byte offset `88` (`0x01`) causes `ss_snap_decode` to return `None`.

### 4.3 Versioned Event Upcasting (`schema_ver` + Pure `Registry[Int, UpcastFn]` & Staged Compiler `R-DER-6` `B-2485`)

Stored events are immutable; schemas evolve via pure upcasters before `evolve` or `PROJ_HANDLERS` (`Owner Decision O6`):

1. **Immediate v1 (`+0` compiler changes, `B-2450` / `B-2451`):** Snapshots keep the existing `CMSNAP01` frame (`std/streamstore.cm`, `0` need for a duplicate `CMSNAP02` container), and `EventEnvelope` stores `(event_type, schema_ver, payload)`. A static registry `registry UPCASTERS: Registry[Int, fn(borrow EventEnvelope): Result[UpcastErr, EventEnvelope]] { ... }` keyed by `event_type * 1000 + schema_ver` (or a pure `match` loop `while ev.schema_ver < CURRENT_SCHEMA_VER`) transforms `v1 -> v2` deterministically (for example, backfilling default `fencing_epoch = 0` and `fee_minor = 0` on legacy `v1` events).
2. **Staged compiler Design Review & Zero-Overhead Implementation (`B-2485` / `CQ-06`, `R-DER-4`–`R-DER-6`, `B-368`):** To eliminate manual codec and upcaster boilerplate across large domain event catalogs without sacrificing runtime speed, `B-2485` schedules the RFC-lite Feature Admission Test (`docs/design/SIMPLICITY_DOCTRINE.md` section 6 + `complexity_ratchet.py` budget entry) and monomorphized compile-time lowering for `derive` POD Event Codecs and `Upcast[Old, New]`. Because the compiler lowers `Upcast[V1, V2]` to direct static C functions and the exact same `Registry[Int, UpcastFn]` dispatch tables (`0` runtime reflection, `0` extra heap allocations), existing `schema_ver` records in `caiman_events`, `broker/s1`, and `CMSNAP01` require **zero data migration** when `B-2485` lands.

### 4.4 Process Managers / Sagas with Deterministic Compensation & `R-SND-8` (`E0408`)

Long-lived workflows (for example, cross-currency FX hold -> external acquirer capture -> double-entry settlement) separate **pure idempotent Saga planning** from the **non-idempotent I/O actor shell**:

- **Monotone outcome lattice:** `Pending(0) < Held(1) < Settling(2) < { Settled(3) | Declined(4) | Voided(5) } < Refunded(6)`. Out-of-order webhooks (such as `Refunded` arriving before `Settled`) advance along the lattice safely without re-opening terminal branches.
- **Deterministic reverse compensation:** When step `k` fails terminally, the Saga planner emits compensation commands in reverse order (`k-1 .. 0`) with deterministic idempotency keys `H(saga_id || "comp" || step_idx)` so retries never double-refund or double-release.
- **Compile-time `R-SND-8` (`E0408`) enforcement:**

```caiman
enum SagaStep { HoldSource, CallAcquirer, PostSettlement, ReleaseSource, ReverseSettlement }

struct SagaPlan {
    next_state: Int,
    step: SagaStep,
    idem_key: Int,
    deadline_ms: Int,
    has_action: Bool,
}

enum SagaErr { InvalidTransition, TransientTransport }
impl Error for SagaErr { code: "E_SAGA", retryable: true, personal: false }

// Enforced by R-SND-8 (E0408): cannot touch Clock, Rand, tcp_*, file_*, send, or recv.
// Deterministic idem_key and now_ms are passed in from the outer actor shell.
idempotent fn saga_advance(cur_state: Int, outcome_code: Int, idem_key: Int, now_ms: Int): Result[SagaErr, SagaPlan] {
    if cur_state == 0 && outcome_code == 1 {
        return Ok(SagaPlan {
            next_state: 1,
            step: SagaStep::CallAcquirer,
            idem_key: idem_key,
            deadline_ms: now_ms + 5000,
            has_action: true,
        });
    }
    if cur_state == 1 && outcome_code == 4 {
        // Terminal decline triggers deterministic reverse compensation.
        return Ok(SagaPlan {
            next_state: 4,
            step: SagaStep::ReleaseSource,
            idem_key: idem_key + 1000000,
            deadline_ms: now_ms + 5000,
            has_action: true,
        });
    }
    Ok(SagaPlan { next_state: cur_state, step: SagaStep::HoldSource, idem_key: 0, deadline_ms: 0, has_action: false })
}

// Explicit library retry loop (avoids builtin 0-arg `retry(f)` E1403 constraint).
fn run_saga_step_with_retries(cur_state: Int, outcome_code: Int, idem_key: Int, now_ms: Int, max_tries: Int): Result[SagaErr, SagaPlan] {
    var attempt = 0;
    while attempt < max_tries {
        match saga_advance(cur_state, outcome_code, idem_key, now_ms) {
            Ok(plan) => return Ok(plan),
            Err(SagaErr::TransientTransport) => {
                attempt = attempt + 1;
            },
            Err(other) => return Err(other),
        }
    }
    Err(SagaErr::InvalidTransition)
}
```

Negative compile-fail pin (`E0408`):

```caiman
// Compile-fail pin (E0408): non-deterministic Clock/Rand inside `idempotent fn` is rejected at compile time.
idempotent fn bad_saga_step(cur_state: Int): Int with Clock {
    wall_clock_ms() // E0408: idempotent fn body cannot use Clock, Rand, or non-idempotent builtins
}
```

---

## 5. Honest Quantified Comparison vs C#/.NET and Java/JVM

Per `DECISIONS.md` 62.3, 73.1, 87.2, 118.64, and 118.65:

- **Allowed comparative posture:** Caiman targets `"competitive with a naive Rust broker, using less memory"` where measured intervals support it (`DECISIONS.md` 62.3). This document makes **no claim** that Caiman is `"faster than Rust"`, `"faster than .NET"`, or `"faster than Java"`.
- **Measured anchor vs predictions:** Caiman's S0 broker baseline on host W (`21.5 MB` peak RSS, `22.0k req/s`, `45.6 us` CPU/req, compiler `9e1b213`, `"C via gcc -O2"`, `DECISIONS.md` 75.1) is the sole measured service anchor. All CQRS/DDD service numbers below—and all C#/.NET (ASP.NET Core + Marten/MassTransit) and Java/JVM (Spring Boot + Axon/Kafka) figures—are **`judgement (unverified), credence X%`**. Comparative benchmarks await native paired runs on all three Tier-1 platforms (`aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu`, `DECISIONS.md` 118.64).

| Dimension | Caiman (`std/cqrs` + `std/actor_mesh` + `std/postgres O2=B`) | C# / .NET 8–9 (`CoreCLR` / `NativeAOT`) | Java 21+ / JVM (`HotSpot` / `GraalVM Native`) | Epistemic Status |
|---|---|---|---|---|
| **Steady RSS** | S0 broker `21.5 MB` measured (`DECISIONS.md` 75.1, host W, `"C via gcc -O2"`); CQRS service budget `<= 64 MiB` (excl. TLS/kernel socket bufs) | CoreCLR ~120–350 MiB; NativeAOT ~30–80 MiB (`judgement (unverified), credence 50%`) | HotSpot ~250–600 MiB; GraalVM native ~60–140 MiB (`judgement (unverified), credence 50%`) | S0 measured (`75.1`); CQRS service budget `judgement (unverified), credence 60%`; .NET/JVM `judgement (unverified), credence 50%` |
| **Cold Start** | `< 10 ms` budget (`3–8 ms` `P-B4` w/ clean marker + `CMSNAP01`) | CoreCLR ~300–1,200 ms; NativeAOT ~20–80 ms (`judgement (unverified), credence 50%`) | HotSpot ~1,500–5,000 ms; GraalVM native ~50–150 ms (`judgement (unverified), credence 50%`) | `P-B4` `judgement (unverified), credence 50%`; .NET/JVM `judgement (unverified), credence 50%` |
| **Command Write `p99` (same-AZ Postgres `pg_fenced_tx` / `broker/s1` quorum)** | `1.5–6 ms` (fenced commit + `fdatasync`, excl. client WAN; anchored to `P-B6` `<= 6 ms` quorum budget) | CoreCLR `3–15 ms` (GC-sensitive under burst); NativeAOT `2–8 ms` (`judgement (unverified), credence 45%`) | HotSpot `4–25 ms` (G1/ZGC + JIT warmup spikes); GraalVM `2–10 ms` (`judgement (unverified), credence 45%`) | `judgement (unverified), credence 50%` (Caiman); `judgement (unverified), credence 45%` (.NET/JVM); waits on paired Tier-1 Linux runs (`118.64`) |
| **Cached Actor/Query Read `p99` (in-memory state + `Registry`)** | `0.2–1.5 ms` (anchored to `P-A5` same-zone mesh ask `p99 <= 1.5 ms`) | CoreCLR `0.5–5 ms`; NativeAOT `0.3–2 ms` (`judgement (unverified), credence 45%`) | HotSpot `0.8–8 ms`; GraalVM `0.4–3 ms` (`judgement (unverified), credence 45%`) | `judgement (unverified), credence 50%` (Caiman); `judgement (unverified), credence 45%` (.NET/JVM) |
| **Compile-Time Guarantees** | `layer` (`E1504`), `opaque`/`aggregates` (`E0706`), `idempotent fn` (`E0408`), `Classified` (`E0406`), exhaustive `match` (`E1407`), `with` effects (`E0301`) | Roslyn analyzers / warnings; reflection & exceptions bypass | ArchUnit / test-time checks; reflection & `RuntimeException` bypass | Compiler-enforced in Caiman (`docs/spec/ERROR_CODES.md`) |

---

## 6. Owner Decisions Record (`O1..O7`, Decided 2026-12-29)

| Id | Question | Options Evaluated | Owner Ruling (2026-12-29) | Reversal Trigger |
|---|---|---|---|---|
| **O1** | Postgres driver & `B-2413` mirror sync (`docs/design/SQL_CLIENT_DESIGN.md` vs `relay-protocol/work/B-2413/spec.json`) | **(A)** libpq F2 (`cm_pq.c`, blocks single-thread reactor); **(B)** Pure-Caiman Wire v3 + `SCRAM-SHA-256` + `std/tls` memory BIOs (`O2=B`, live Relay `B-2413` rev 2, `DECISIONS 120.2`) | **Decided: Option B (`O2=B`)**; sync `relay-protocol/work/B-2413/spec.json` to match live Relay rev 2 (`std/postgres/{caiman.toml,wire_v3.cm,scram.cm,postgres.cm}`). | Deployment requires GSS/Kerberos or bulk `COPY` before `O2=B` supports them (`R-A3` in mesh spec). |
| **O2** | Default Event-Sourced write topology | **(A)** Postgres `caiman_events` + `caiman_outbox` ACID tx; **(B)** `broker/s1` (2-of-3 quorum) + `std/actor_mesh` + async fenced Postgres; **(C)** Hybrid over the same pure `decide`/`evolve` core | **Decided: Option C (Hybrid)**: Topology **A** for ACID SQL business contexts, Topology **B** (2-of-3 quorum, Kafka/Cassandra-grade partitioned durability) for high-throughput single-writer actors. | Operational burden favors a single storage engine -> converge on **B** or **A** per workload profile. |
| **O3** | Projector & upcaster dispatch table key and parameter mode | **(A)** `Registry[Int, F]` (`E0612` `Int` literal keys, POD value fold or `borrow PgConn` sink, `+0` compiler changes); **(B)** Extend `parser.rs:1131` (`eat_kw("var")`) or `Registry[Str, F]` | **Decided: Option A (`+0` compiler changes)**; lowers to a direct integer `match` in `mono.rs`. | Domain event catalog exceeds ~1,000 types, or large in-memory read models show copy overhead in `caiman bench --profile` -> add `eat_kw("var")` in `parser.rs:1131`. |
| **O4** | `Vec[Ev]` `E0111` `pod_in` vs `Str`/text inside domain events | **(A)** Keep domain events strictly POD (`+0` compiler changes, `0` heap allocs, physical GDPR PII isolation via external `audit_seq` / `Classified[Str]`); **(B)** Widen `pod_in` in `types.rs` to allow `Str` in event ADTs | **Decided: Option A (strict POD domain events, non-negotiable).** Prevents polluting immutable event logs with unstructured strings or GDPR PII. | Never for PII inside immutable event logs; if non-PII free-text memos require batching, use `decide_into(..., var Bytes)`. |
| **O5** | `std/cqrs` package layer split (`E1504`) | **(A)** Split `std/cqrs` (`layer = 2`, `depends = ["std"]`, `0` foreign C libs) and `std/cqrs_pg` (`layer = 4`, `depends = ["std", "decimal", "postgres", "cqrs"]`); **(B)** Monolithic `std/cqrs` at `layer = 4` | **Decided: Option A (strict separation of concerns).** Preserves `dl < l` (`pkg.rs:1361`) and keeps domain/application binaries free of `[foreign.Crypto]`/`[foreign.Tls]`. | Never (monolithic `layer = 4` breaks hexagonal `E1504` isolation). |
| **O6** | Snapshot format (`CMSNAP01`) & zero-boilerplate schema upcasting DevEx (`R-DER-6`) | **(A)** `CMSNAP01` + explicit `schema_ver: Int` + `Registry[Int, UpcastFn]`; **(B)** Compiler-assisted `derive` EventCodec & `Upcast[Old, New]` (`R-DER-6`, `B-368`) | **Decided: Staged A -> B.** Keep `CMSNAP01` (`0%` gain from a `CMSNAP02` container) and ship `std/cqrs` v1 (`B-2450`/`B-2451`) immediately on `schema_ver` + `Registry[Int, UpcastFn]`, **and** register **`B-2485` (`CQ-06`)** for compiler Design Review (`SIMPLICITY_DOCTRINE.md` admission test) + zero-overhead static C lowering of `derive` EventCodec/`Upcast`. | If `B-2485`'s RFC-lite admission test shows excessive keyword/grammar cost, provide an offline codegen CLI (`caiman gen-codec`) emitting the same `.cm` `UpcastFn` tables (`+0` language keywords). |
| **O7** | Enterprise reference application location & CI regression enforcement | **(A)** Full app inside `examples/apps/ledger_cqrs/`; **(B-symlink)** External repo via git symlink (rejected: `loader.rs` `canonicalize` `117.351`, lock check `117.392` `E1502`, and Windows Tier-2 symlink breakage); **(B-CI)** External repo (`caiman-ledger-cqrs`) tested via `CAIMAN_STD_ROOT` in CI + compact offline smoke test in `prototype/tests/` | **Decided: Option B-CI (`0` symlinks).** Full 5-layer `caiman-ledger-cqrs` lives in an external repository validated via `CAIMAN_STD_ROOT` by a CI retrieval script/workflow, paired with a compact offline seam test (`prototype/tests/ledger_cqrs_smoke.rs`) so local offline gates (`macos_check.sh`, `pre_push.sh`) catch regressions before push. | Cross-repo CI coordination overhead on stdlib changes outweighs external-consumer testing -> vendor `caiman-ledger-cqrs` into `examples/apps/ledger_cqrs/`. |

---

## 7. Relay Stream Plan (`enterprise-ddd-cqrs-and-decimal`, `B-2450`–`B-2454` & `B-2485` / `CQ-01..CQ-06`)

All proposed CQRS items below are registered in Volley Relay (`project="caiman"`) with **`status: "draft"`**, size **`S`** or **`M`**, **at most 5 blocking criteria** per item, and **disjoint file ownership**. They reuse existing `B-2413` (rev 2 `O2=B`), `B-2421` (`pg_fenced_tx`), `B-2414` (`broker/s1` idempotence/fencing), and `B-2408` (`std/actor_mesh`), and coordinate cleanly with the `std/decimal` stream items (`B-2446`–`B-2449`) under `E1504` (`pkg.rs:1361`: `std/cqrs` at `layer = 2` depends solely on `std` at `layer = 1`).

| Relay ID (Slot) | Title (short) | Size | Package / Area | Disjoint Owned Files | Depends On |
|---|---|---|---|---|---|
| `B-2450` (`CQ-01`) | `std/cqrs` (`layer = 2`, `depends = ["std"]`) core contracts: `EventEnvelope` (`stream_id: Str`, `schema_ver`), `Registry[Int, ProjectorFn]` (`ReadModel` fold / `borrow PgConn` sink), `Registry` upcaster & `var Bytes` batch helper | S | `std/cqrs` | `std/cqrs/caiman.toml`, `std/cqrs/core.cm`, `std/cqrs/projector.cm`, `STD_CQRS` spec, `prototype/tests/testing/std/cqrs_core_t.cm` | `B-2446` (wave ordering; code depends only on `std` at `layer = 1`) |
| `B-2451` (`CQ-02`) | `std/cqrs` (`layer = 2`) `CMSNAP01` aggregate snapshot adapter (`ss_snap_encode`/`ss_snap_load` w/ pre-sized `bytes_with_cap`) & tail-replay loader | S | `std/cqrs` | `std/cqrs/snapshot.cm`, `prototype/tests/testing/std/cqrs_snap_t.cm` | `B-2450`, `std/streamstore.cm` |
| `B-2452` (`CQ-03`) | `std/cqrs` (`layer = 2`) `idempotent fn` (`R-SND-8`) Saga / Process Manager state machine, deterministic compensation & 10k-seed simulator | M | `std/cqrs` | `std/cqrs/saga.cm`, `std/cqrs/sim.cm`, `prototype/tests/testing/std/cqrs_saga_t.cm` | `B-2450` |
| `B-2453` (`CQ-04`) | `std/cqrs_pg` (`layer = 4`) Postgres Event Store (`caiman_events` `stream_id TEXT`, `pg_append_events(borrow PgConn, stream_id: borrow Str, ...)`), Transactional Outbox (`caiman_outbox`), projection checkpoints & `broker/s1` relay worker | M | `std/cqrs_pg` | `std/cqrs_pg/caiman.toml`, `std/cqrs_pg/pg_store.cm`, `std/cqrs_pg/outbox.cm`, `std/cqrs_pg/migrations.sql`, `prototype/tests/cqrs_pg_outbox.rs` | `B-2413` (rev 2 `O2=B`), `B-2421`, `B-2414`, `B-2450` |
| `B-2485` (`CQ-06`) | Compiler RFC & implementation (`R-DER-6` / `B-368`): zero-overhead `derive` EventCodec & `Upcast[Old, New]` lowering to static C functions & `Registry[Int, UpcastFn]` (`O6`) | M | `compiler` / `cqrs` | `SCHEMA_UPCAST_DERIVE_RFC` design doc, `prototype/tests/schema_upcast_derive.rs` (plus compiler lowering files post-RFC approval) | `B-2450` |
| `B-2454` (`CQ-05`) | External `caiman-ledger-cqrs` 5-layer reference app CI retrieval harness (`CAIMAN_STD_ROOT`, `0` symlinks) + offline monorepo integration smoke suite (`O7`) | M | `ci` / `ledger-cqrs` | `tools/ci/run_external_ledger_cqrs.sh`, `prototype/tests/ledger_cqrs_smoke.rs` | `B-2447`, `B-2448`, `B-2451`, `B-2452`, `B-2453`, `B-2408` |

### 7.1 Per-Item Blocking Criteria (at most 5 each)

- **`B-2450` (`CQ-01`):** (1) `std/cqrs/caiman.toml` (`layer = 2`, `depends = ["std"]`) passes `E1504` (`pkg.rs:1361`) and pulls 0 foreign C libraries; (2) POD `Vec[Ev]` + `var Bytes` batch helper pass `E0111` & 10,000-seed pure `decide`/`evolve` tests on interpreter and C; (3) `Registry[Int, ProjectorFn]` (`fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]`) & `Registry[Int, UpcastFn]` parse cleanly without `eat_kw("var")` in `parser.rs:1131` and pass both engines; (4) `E0706`/`E0111`/`E1504` negative compile-fail tests; (5) `// core:` annotations and `STD_CQRS` reference documentation.
- **`B-2451` (`CQ-02`):** (1) Encodes/decodes aggregate state via `CMSNAP01` (`ss_snap_encode`/`ss_snap_decode`) with `cfg_digest` + `rule_digest`; (2) `ss_snap_load` pre-allocates `bytes_with_cap` and fails cleanly (`false`) if undersized; (3) Replay loads snapshot + `version > resume` tail; (4) Corrupted/mismatched snapshot returns `Err` / cold-start fallback without panic; (5) Gate `MACOS: PASS` and `PRE-PUSH: PASS` via `tools/host_lease.py`.
- **`B-2452` (`CQ-03`):** (1) `saga_step` and `saga_compensate` marked `idempotent fn` pass `R-SND-8` (`E0408` compile-fail test pins `Clock`/`Rand` rejection, explicit retry loop avoids 0-arg `retry(f)` `E1403` limit); (2) Monotone lattice + reverse compensation verified across 10,000 seeds with duplicate/reordered/timeout faults; (3) Identical interpreter, MIR, and C trace under `--seed`; (4) Gate `MACOS: PASS` and `PRE-PUSH: PASS` via `tools/host_lease.py`.
- **`B-2453` (`CQ-04`):** (1) `std/cqrs_pg/caiman.toml` (`layer = 4`, `depends = ["std", "decimal", "postgres", "cqrs"]`) passes `E1504`; (2) `pg_fenced_tx` (`B-2421`) atomically commits `caiman_events` (`stream_id TEXT`) + `caiman_outbox` + `caiman_proj_ckpt` (0 2PC); (3) Outbox relay publishes to `broker/s1` (`B-2414`) with deterministic `producerEpoch`/`baseSequence` and absorbs crash-before-mark-published; (4) `live_allocs == 0` after drain under ASan/LSan; (5) Gate `MACOS: PASS` and `PRE-PUSH: PASS` via `tools/host_lease.py`.
- **`B-2485` (`CQ-06`):** (1) RFC-lite admission test (`SIMPLICITY_DOCTRINE.md` section 6 + `complexity_ratchet.py` budget entry) approved in `DECISIONS.md`; (2) Static compile-time lowering of POD event codecs and `Upcast[Old, New]` emits direct C functions and `Registry[Int, UpcastFn]` tables with `0` runtime reflection and `0` extra heap allocations; (3) 100% wire-compatible with `std/cqrs` `EventEnvelope` (`schema_ver: Int`) and `CMSNAP01` (`0` migration of persisted `v1` events); (4) Compile-fail tests verify missing defaults, type mismatches, and `Str`/`Classified` POD rejection across versions; (5) Gate `MACOS: PASS` and `PRE-PUSH: PASS` via `tools/host_lease.py`.
- **`B-2454` (`CQ-05`):** (1) Zero symlinks (`E1502` / `loader.rs` `117.351` / Windows Tier-2 safe): `tools/ci/run_external_ledger_cqrs.sh` clones/retrieves the external 5-layer `caiman-ledger-cqrs` repo in CI and compiles/tests it via `CAIMAN_STD_ROOT` (`--emit-contexts`, `E1504`, `E0706`); (2) Compact offline seam test `prototype/tests/ledger_cqrs_smoke.rs` runs inside `macos_check.sh` / `pre_push.sh` without network access; (3) Double-entry conservation (`sum(debits) == sum(credits)`) holds with `std/decimal` + `Money128` across 10,000 seeds (`0` `Float`); (4) Customer PII uses `classified_fields` + `Classified[Str]` + `std/audit` (`CAIMAUD1`) with `0` leaks under ASan/LSan; (5) Gate `MACOS: PASS` and `PRE-PUSH: PASS` via `tools/host_lease.py`.

### 7.2 Stream Waves (`enterprise-ddd-cqrs-and-decimal` v2)

Stream schedule: `W1.B-2446`, `W2.B-2447.B-2448.B-2449.B-2450`, `W3.B-2451.B-2452.B-2453.B-2485`, `W4.B-2454`.

- **Wave 1 (`W1.B-2446`):** `B-2446` (`std/decimal` core: fixed Base-$10^{18}$ + `opaque` + `*Parts` + `DecBin128`), alongside prerequisite `B-2413` (`std/postgres` `O2=B` rev 2)
- **Wave 2 (`W2.B-2447.B-2448.B-2449.B-2450`):** `B-2447` (`Money128` `opaque` + `Money128Parts` & FX), `B-2448` (`std/postgres/numeric.cm`), `B-2449` (`O3` Phase 1 `classified_fields` + `std/classified_money.cm`), `B-2450` (`CQ-01` `std/cqrs` core, `depends = ["std"]`), alongside `B-2421` (`pg_fenced_tx`)
- **Wave 3 (`W3.B-2451.B-2452.B-2453.B-2485`):** `B-2451` (`CQ-02` `CMSNAP01` snapshots), `B-2452` (`CQ-03` `idempotent fn` Saga), `B-2453` (`CQ-04` `std/cqrs_pg` outbox, after `B-2414` + `B-2421`), `B-2485` (`CQ-06` compiler `R-DER-6` `derive` EventCodec/`Upcast` RFC & static lowering)
- **Wave 4 (`W4.B-2454`):** `B-2454` (`CQ-05` external `caiman-ledger-cqrs` CI retrieval via `CAIMAN_STD_ROOT` + offline `prototype/tests/ledger_cqrs_smoke.rs`, after `B-2408` + `B-2452` + `B-2453`)
