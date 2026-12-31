# Concepts a day-one user must know (D3)

Status: current
Area: spec
Covers: docs/spec/CORE_CALCULUS.md

**Status:** draft for owner review, 2026-10-10. Deliverable D3. **Supersedes:** nothing.
**Authority:** DECISIONS.md wins any conflict. Decision 14 (round 5) caps day-one concepts at about 12; this file holds the day-one list to 12 or fewer.

## Method

- **Day-one** means needed to write and run a first multi-core backend service: a web handler, a channel, and a riverflow.
- **Classes** follow docs/archive/MECHANISM_LEVELS.md. *Core*: the checker enforces a rule (cited by docs/spec/CORE_CALCULUS.md id). *Runtime*: the runtime implements it below the language; the checker adds no rule of its own. *Library*: built from the first two, with no special rules; it lists the core facts it depends on.
- **Terms:** riverflow, shard, scope, channel, arena (docs/spec/CORE_CALCULUS.md section 0).
- **Guarantees:** G1 memory safety, G2 isolation, G3 effect honesty, G4 failure discipline, G5 type discipline, G6 boundaries, G7 cancellation placement, G8 execution-target seam.

## Day-one concepts (12)

| # | Concept | Class | Meaning | Core rules / depends on |
|---|---|---|---|---|
| 1 | Values and ownership modes | core | Values are immutable and counted; `unique` moves; `borrow` reads without a count and cannot escape; modes are written in every signature. | R-OWN-1, R-OWN-2, R-OWN-3, R-OWN-4, R-OWN-5, R-OWN-6, R-OWN-11 (G1) |
| 2 | `Result`, `?`, must-use | core | Recoverable failure is `Result[E, T]`; `?` returns early; a `Result` cannot be silently dropped. | R-RES-1, R-RES-2, R-RES-3, R-RES-4 (G4) |
| 3 | Nominal traits and derivation | core | A type implements a trait only by explicit `impl`; `Eq`, `Hash`, `Encode`, `Decode` are derived; one impl per type and trait. | R-TRT-1, R-TRT-2, R-TRT-3, R-TRT-4, R-DER-1, R-DER-2, R-DER-3 (G5) |
| 4 | Effects and `Suspend` | core | A function declares what it may do (`Net`, `Disk`, `Suspend`...); public effects are written, private ones inferred. | R-EFF-1, R-EFF-2 (G3) |
| 5 | Packages and `exposes` | core | A package is a directory with `caiman.toml`; `exposes` is the only visibility across packages; `import a.b;` loads a module, not transitively; `m.name` qualifies a name. Dependencies are declared and acyclic. | R-VIS-1, R-VIS-2, R-VIS-3, R-VIS-4 (G6) |
| 6 | Riverflow | core (checker) and runtime | A stackless lightweight unit of execution that stays on its shard; started only through a scope. | R-EFF-6, R-RVR-1, R-RVR-2 (G3, G7) |
| 7 | `Send` | core | A value crosses a shard only if its type is `Send`; a send moves a `unique` value and shares a counted one; `Send` is derived from fields. | R-SND-1, R-SND-2, R-SND-3 (G2) |
| 8 | Shard | runtime | One OS thread with its own scheduler; users see it only as the boundary `Send` guards. | Placement R-RVR-2; boundary R-SND-1 (G2) |
| 9 | Channel | runtime (API in `sync`) | A typed bounded queue: FIFO, one `unique` receiver end, an overflow policy, close; receive is `Suspend`; the element type must be `Send`. | R-CHN-1 to R-CHN-5, R-SND-1, R-SND-2, R-EFF-1 (G2, G3) |
| 10 | Scope | library over core facts | Owns riverflows: `s.spawn`, then `join`, `race`, `all`, `timeout`; nothing outlives its scope. | R-EFF-6, R-EFF-7, R-SCP-1 to R-SCP-4, R-CAN-2 (G3, G7) |
| 11 | HTTP server (`net/http`) | library | Handler functions served per request on riverflows; the network is an effect the simulator can replace. | R-EFF-1 (`Net`, `Suspend`), R-SND-1, R-RES-1, R-RES-3 (G2, G3, G4) |
| 12 | JSON codec | library | Encodes and decodes any type that derives `Encode` and `Decode`; decode failure is a `Result`. | R-DER-1, R-DER-2, R-DER-4, R-DER-7, R-RES-1 (G4, G5) |

## Later (not needed for a first service)

| Concept | Class | Meaning | Core rules / depends on |
|---|---|---|---|
| `arena` and `T@a` | core | Batch region with a byte budget, freed as one on every exit path. | R-REG-1 to R-REG-9 (G1) |
| Linear resources (`close`) | core | Files, sockets, leases must be consumed once, on every exit path; `unique` fields only in `unique` types; a type with a resource field is a resource type. | R-OWN-7, R-OWN-9, R-OWN-10, R-OWN-12 (G1) |
| Acyclic values | core | Types reaching themselves through a mutable cell are rejected; list and tree types are fine. | R-OWN-8 (G1) |
| Cancellation points | core | Signal, not an error; checks are compiler-inserted; cleanup is shielded if it suspends. | R-CAN-1, R-CAN-2, R-CAN-4 (G7) |
| `blocking` region and foreign calls | core and runtime | Runs on an OS thread; no `Suspend` or `Spawn`; needs a deadline. | R-CAN-3, R-RVR-3 (G7) |
| User capabilities and handlers | core | `capability` declares a user effect; handlers resume at most once. | R-EFF-4, R-EFF-5 (G3) |
| Effect variables | core | Higher-order functions repeat a set variable on parameter and result. | R-EFF-3 (G3) |
| Generics and `dyn` | core | Bounded, monomorphized generics; audited dynamic dispatch. | R-TRT-5, R-TRT-6 (G5) |
| Kinds | core | Higher-kinded types arrive after v1. | R-TRT-7 (G5) |
| Marker claims, `Idempotent`, `Loggable` | core | Manual claims need a reason and trust level L0 to L3. | R-SND-4, R-SND-5, R-SND-6 (G2, G5) |
| Cross-shard sharing | core and runtime | A send or spawn capture moves `unique` values and sets the shared bit of counted ones, so counts turn atomic. | R-SND-2 (G2) |
| No mutable globals | core | Globals are immutable and `Send`. | R-SND-7 (G2) |
| Checked arithmetic, foreign enums | core | Overflow panics; foreign enums need a wildcard arm. | R-RES-5, R-RES-6 (G4) |
| Execution target | core | `host` only in v1. | R-TGT-1, R-TGT-2 (G8) |
| Clock source | core | Wall time has no order without a declared source. | R-EFF-8 (G3) |
| `lang audit` | tool | Lists `own`, `discard`, `dyn`, claims. Unclassified; outside the three classes. | R-OWN-6, R-RES-4, R-TRT-6, R-SND-4 |
| Timers, `disk`, `rand` | runtime | Real implementations behind effects. | R-EFF-1, R-EFF-8 (G3) |
| `sim` and test runner | library | Deterministic simulator swaps effect handlers. | R-EFF-4 (G3) |
| `context` | library | Cancellation, deadlines, trace, typed slots. | R-EFF-4, R-CAN-1 (G3, G7) |
| `view` | library | Reference-counted slice. | R-OWN-1, R-OWN-3 (G1) |
| Actors, supervisors, streams | library | Riverflow plus channel mailbox; restart policy; credit backpressure. | R-EFF-6, R-SND-1, R-OWN-2 (G1, G2, G3) |
| Resilience (retry, breaker, shedding) | library | Combinators bounded by `Idempotent`. | R-SND-5, R-EFF-1 (G3) |
| Classification and redaction | library | Wrapper types without `Loggable`. | R-SND-6 (G5) |
| Telemetry, audit records, Postgres client | library | Built on effects and derivation. | R-EFF-1, R-DER-4 (G3, G5) |

## Totals

| Class | Day-one | Later |
|---|---|---|
| core | 7 (rows 1 to 7) | 16 |
| runtime | 2 (rows 8, 9) | 1 |
| library | 3 (rows 10 to 12) | 7 |
| tool (outside classes) | 0 | 1 |
| **Total** | **12** | **25** |

Row 6 counts once, as core. Two later rows span two classes (`blocking`, cross-shard sharing) and count as core.

## Borderline classifications

Rationale for the borderline class calls (scope, channel, riverflow, derivation, HTTP and JSON) moved to docs/design/CONCEPTS_NOTES.md; the day-one table above is the authority.

## Consistency with docs/spec/CORE_CALCULUS.md

- docs/design/STDLIB_LAYERS.md lists `arena` as an open question; docs/spec/CORE_CALCULUS.md section 2 treats it as core.
