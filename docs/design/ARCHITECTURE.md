# Caiman architecture (draft v1)

Status: current
Area: design
Covers: docs/design/DATA_INFRA_VISION.md, broker/broker.cm, runtime

**Status:** the consolidated architecture, round 8 (2026-10-10). It replaces the axis parts of docs/archive/BACKBONE_AXIS.md and docs/archive/MECHANISM_LEVELS.md, which are now background. Needs owner confirmation of the open decisions at the end.

## 1. End goal

Caiman makes it practical to build and prove data-intensive, failure-tolerant, compliance-bound distributed services, with:
- Go-class startup and memory cost for idle and mostly idle services
- near-Rust throughput on hot paths
- rules that must never be broken, enforced by the compiler
- deterministic testing, evidence for auditors, and profiling built into the toolchain

The first product is a Kafka-wire-compatible broker. It is the test that the architecture works.

**Long-term destination (round 11):** replacements for Kafka, Spark, Flink, and similar data systems that are usually built on the JVM. These are staged in docs/design/DATA_INFRA_VISION.md, and they require the decisions listed there (plans as data, a multi-node simulator, Arrow-compatible columns, versioned schemas, and so on). They are not v1 scope.

## 2. Priorities (ranked, used to break ties)

1. **Enforceable guarantees.** If a rule matters, the compiler or runtime enforces it, not convention.
2. **Footprint and startup.** Idle riverflows cost bytes, and startup is measured.
3. **Hot-path throughput.** Ownership modes and `borrow` reach Rust-class speed where it matters.
4. **Deterministic testing and evidence.** Every guarantee has a test and an audit output.
5. **Expressiveness.** Functional style, actors, and streams, delivered mainly through libraries.
6. **Ecosystem breadth.** Later. Interop goes through the C ABI and wire protocols.

**Explicit trade-off:** expressiveness ranks below the enforcement and footprint goals. Full functional richness therefore comes from libraries and a limited higher-kinded form, not from an ever-growing core. This is the cost of meeting goals 1 to 4 with a small team.

## 3. The axis

Architecture is decided by one question:

> **Could code the caller did not write break a guarantee the caller relies on, silently?**

- **Yes → core (enforced by the compiler).** A library must not be able to route around it.
- **Needs OS or scheduler access → runtime.** Implemented below the language, behind handlers that the simulator can replace.
- **Otherwise → library.** Policy and API. Users may choose another library.
- **Evidence → tools.** Every guarantee and every cost is reported, so reviewers and auditors can check it.

This replaces the "fact kinds" framing from round 6. A fact kind is needed only when a guarantee must be enforced, which is the same test in other words.

## 4. Level 1: core guarantees

The compiler enforces these. There are eight, and adding a ninth is a language change with a version.

| # | Guarantee | Mechanisms | Why it must be core |
|---|---|---|---|
| G1 | Memory safety: no use-after-free, no dangling views | Reference counting, `unique`, `borrow` (second-class), `arena` escape rule | A library could otherwise free memory another library still uses |
| G2 | Isolation: no data races | `Send` marker, shard-owned state, no shared mutable values | Actors and riverflows depend on it |
| G3 | Effect honesty | Effects (Net, Disk, Clock, Rand, Suspend), user-declared capabilities, effect variables, `Spawn` bound to a `scope` capability | A library could hide a network call or an unscoped riverflow |
| G4 | Failure discipline | `Result[E, T]` with `?`, must-use results, panics only for broken invariants | Errors must not be silently dropped |
| G5 | Type discipline | Nominal traits, coherence (orphan rule, no overlap), marker traits `Idempotent`, `Loggable`, `Send`, kind seam | Classification and retry safety depend on it |
| G6 | Boundaries | Package visibility, declared dependencies between packages and contexts | Bounded contexts and residency rules depend on it |
| G7 | Cancellation and termination placement | Suspension and cancellation points inserted by the compiler; termination measures (lints in v1, round 9) | Long-running work must be stoppable |
| G8 | Execution target | Reserved in the IR. No v1 feature. | GPU support would otherwise force a core change |

**Two rules that make this list work:**
- **`Spawn` is an effect.** A riverflow can only be started through a `scope` capability (or the runtime root). A library can't create a riverflow that outlives its caller, because that would break cancellation. This makes structured concurrency a core guarantee, while the `scope` API stays a library. This settles the borderline case in docs/archive/MECHANISM_LEVELS.md.
- **Retries require `Idempotent`.** The retry combinator's bound requires the marker. A library can't retry a non-idempotent operation unless its author declares it idempotent.

## 5. Level 2: runtime mechanisms

Implemented below the language, behind handlers. Production and simulation use different handlers, and everything else is the same code.

- Riverflow scheduler: one per shard, stackless riverflows only (decision 1)
- Shard placement and the skew policy (open: unit of placement)
- Reactor backends: epoll and io_uring on Linux in v1; kqueue and IOCP as tier 2 after the Linux prototype (decision 12)
- Timers, clocks, and the watchdog for preemption (decision 5)
- Allocator, reference-count operations, and the linear-resource close path (decision 2)
- Simulator handler set: deterministic Clock, Net, Disk (with the storage fault model), and Rand

## 6. Level 3: libraries (shipped with the toolchain, no download)

Policy and API. Replaceable, versioned with the toolchain.

- **Concurrency:** `sync` (typed channels and coordination helpers), `scope` API, actors, supervisors, streams with credit-based backpressure
- **Context and time:** context (cancellation, deadlines, trace context, typed slots), deadlines, timers
- **Resilience:** retry with budget and jitter, circuit breaker, rate limit, load shedding, bulkhead (all require `Idempotent` where they retry)
- **Data:** immutable collections, `view` (reference-counted slice), codecs, Arrow-compatible columnar types with the C Data Interface for exchange
- **Compliance and operations:** classification wrappers (no `Loggable` for classified types), audit records, policy checks, OpenTelemetry instrumentation, deployment manifest generation (v2)
- **Web (round 10):** HTTP/1.1 server and client and JSON with derivation in v1. Postgres client and HTTP/2 in v1.5. Columnar query library in v2.
- **Domain patterns:** DDD for web services, with transactional aggregates by default (a pure transition stored through a repository over the `Db` capability). Actor-based and event-sourced aggregates are options for high-throughput cases. Sagas and value objects.
- **Product:** the Kafka wire-compatible broker, built on all of the above

## 7. Level 4: tools (the evidence)

- `lang audit`: effects, trust boundaries (every trait implementation for a classified type), unsafe and foreign calls, dynamic dispatch sites, ownership conversions, and which guarantees are compiler-enforced versus tool-checked
- `api-diff`: public surface changes (pre-1.0), with event schema changes
- Simulator, test runner, and schedule explorer
- Race detection for `unsafe`, foreign calls, and atomic shared buffers
- Profiler: CPU sampling in pprof format, allocations by arena and reference-count site, per-riverflow CPU for billing
- Formatter, language server
- `lang cost` (v2): retry amplification and fan-out, checked in CI

## 8. Approaches considered

| Approach | What it is | Verdict | Reason |
|---|---|---|---|
| Large core | Many features built into the language (Scala-style) | Rejected | Concept budget, compile time, and slow evolution |
| Small core plus ecosystem | Crates or modules from third parties (Rust, Go) | Rejected as the default | Needs dependency downloads (owner's constraint). Third-party code can't be checked against our guarantees. Interop stays available through the C ABI. |
| Macro extension | User-defined syntax (Lisp, Rust proc macros, Scala macros) | Rejected for v1 | Unbounded compile time, opaque to audit, hard for AI assistants. Revisit only as restricted, declared sugar in v2. |
| Batteries, no enforcement | Large standard library with no checks (Go, Python) | Rejected | Cannot enforce effects, classification, or memory rules |
| **Enforced core, runtime behind handlers, shipped libraries, evidence tools** | The architecture above | **Chosen** | Meets goals 1 to 4 for a small team, with no downloads and evidence built in |

## 9. Design rules

- **R1.** Enforce only what can't be bypassed. Everything else is policy in a library.
- **R2.** A feature enters the core only with a guarantee in G1 to G8 and a test showing library code cannot route around it.
- **R3.** Every guarantee has evidence: a compile-fail test and an audit line.
- **R4.** No macros in v1. Extension is by library, plus a declared fact schema that tools check.
- **R5.** The core rule set is finite and documented. A new guarantee is a version change.
- **R6.** The runtime sits behind handlers. Tests and production differ only in handlers.
- **R7.** Libraries cannot weaken core guarantees. Where a library is trusted to implement a core marker (for example `Loggable` for a classified type), the audit lists it.

## 10. Feature coverage

| Feature | Level | Status |
|---|---|---|
| Immutable values, `unique`, `borrow`, `arena` | Core (G1) | v1 |
| Typed channels | Core rule (G2) + runtime + `sync` | v1 |
| Actors, supervisors, streams | Library | v1 |
| Structured concurrency (`scope`) | Core (`Spawn` effect) + library API | v1 |
| Effects and user capabilities | Core (G3) | v1 |
| `Result`, `?`, must-use | Core (G4) | v1 |
| Traits and coherence | Core (G5) | v1 |
| Limited higher-kinded types | Core seam (G5), delivery after v1 | Seam now |
| Full higher-kinded types | Core, version 2 | Backlog |
| Classification and redaction | Library + core `Loggable` rule (G5) | v1 |
| Residency | Core boundary (G6) + deploy-time check | v1 (deploy), v2 (full) |
| Bounded contexts | Core visibility (G6) + manifest tool | v1 (manifest), v2 (rules) |
| DDD, event sourcing, sagas | Library | Backlog, seams reserved |
| Retry, breakers, shedding | Library + `Idempotent` (G5) | v1 |
| Deadlines and cancellation | Library + core cancellation points (G7) | v1 |
| OpenTelemetry | Library | v1 |
| Semver checks | Tool (`api-diff`), core in v2 | v1 (pre-1.0) |
| Deterministic simulation | Runtime handlers + tool | v1 |
| Profiler and race detection | Tools | v1 |
| GPU execution | Core seam (G8) | Backlog |
| Kafka-compatible broker | Library (product) | v1 |
| Replication | Library over the segment format's reserved seams | Phase 7 |
| Full compliance mapping (GDPR, ISO, SOC 2, HIPAA) | Library catalogs + audit evidence | Backlog |

## 11. Residual risks

1. **Trusted libraries.** A library that implements a core marker for a type can weaken a guarantee. The audit lists these, and the trusted set is a small, named list.
2. **The unsafe boundary.** Foreign code is outside G1 to G3. A crash in C takes down the process in v1. Accepted, documented, and audited.
3. **Compile-time budget.** Enforced rules cost compile time. The compile-budget experiment must include G3 effect variables and G5 coherence checks.
4. **Tool-checked facts are weaker.** The audit must say which guarantees are compiler-enforced.
5. **Focused scope.** Designing for strict compile-time and deterministic guarantees targets infrastructure and backend workloads rather than scripting.

## 12. Decisions

1. **`Spawn` effect that binds riverflows to a `scope`: accepted (round 9).** Structured concurrency is a core guarantee. The `scope` API stays a library.
2. **Retries require `Idempotent`: accepted (round 9).**
3. **Termination measures (`decreases`, `budget`, `reactive`): lints in v1, accepted (round 9).** The cancellation points stay in the core (G7). Items 4 and 5 were decided in round 10 (docs/design/AUTOMATED_DECISIONS.md).
4. **The trusted-library list:** which libraries may implement core markers? Recommendation: a fixed list in the toolchain, reported by the audit.
5. **Target workloads.** Platform, backend, and data-infrastructure systems that need deterministic testing, compile-time data rules, and compliance evidence.
