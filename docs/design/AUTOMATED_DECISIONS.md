# Architect decisions, round 10 (decided, with reversal triggers)

Status: current
Area: authority
Covers: docs/design/TRUST_AND_AUDIENCE.md

**Date:** 2026-10-10
**Basis:** the owner asked for decisions on items 4 and 5 (docs/design/TRUST_AND_AUDIENCE.md) to be made by the architect, not by further questions. The owner also clarified two things that change item 5: DDD must work for web development, and the language must serve high-throughput services that scale from 2 to 40 vCPU. Each decision lists its reversal trigger, the evidence that would change it.

---

## Part A. Trusted libraries (item 4): decided

**Decision.** Adopt the five trust levels in docs/design/TRUST_AND_AUDIENCE.md Part 1 as written:
- L0 toolchain, L1 standard library, L2 project code, L3 listed trusted dependencies, L4 everything else.
- Unknown code has no claims. Claims need a reason string. Trust is per marker and per scope.
- Trusted dependencies are vendored and pinned. No automatic upgrades. Revocation is a deletion.
- Every claim should ship with a test. Claims without tests are reported by the audit.

**Two additions I decided on:**
1. **Most web libraries need no claims.** A Postgres driver, a JSON codec, or a router has no `Idempotent` or `Loggable` claim to make. So the trusted list stays short, and the default L4 covers most dependencies. This keeps the list reviewable, which was the main risk.
2. **Approval roles scale with team size.** For a team of one or two people, the owner approves, and the checklist is written down. For larger teams, a second engineer reviews the claim sites. The rule stays the same: the claim site is read by a human who is not the author.

**Why this is the right decision.** The alternatives were to trust packages by default (the Go and npm model, which fails the guarantees), or to forbid claims entirely (which makes `Idempotent` retries impossible for library authors). Five levels with explicit grants give both safety and a path to ecosystem growth.

**Reversal trigger.** If the audit shows that most real trusted claims are wrong in review or in tests (for example, more than one wrong claim per ten reviewed), tighten the rules: forbid foreign-type claims entirely and move `Idempotent` claims to the project level only.

---


## Part C. What these decisions change

### C1. DDD is for web development

The DDD library's default model changes. In a web service, aggregates are usually persisted in a database and changed inside a transaction. The default aggregate is therefore:
- a plain value with a pure transition function, stored through a repository (a transaction boundary);
- **not** an actor, and not an event stream.

Actors and event sourcing remain available as options for high-throughput cases. The library exposes both, and the default is the transactional one. This reverses the round 6 DDD example, which made aggregates actors by default.

**Facts used:** effects (the transition is pure, so `apply` is checked), boundaries (bounded contexts map to packages), the repository capability (a user-declared effect for the database, which tests replace with an in-memory handler).

### C2. The scale range is 2 to 40 vCPU

- **Shards:** one per vCPU, as decided. On a 2 vCPU instance, that's two shards. The runtime's fixed per-shard overhead must be small enough that this range is efficient.
- **Work-stealing:** allowed for stateless request handlers only, as already decided. A web request is stateless after routing, so handlers can run on any shard. Connections stay on one shard for locality.
- **NUMA:** on the 40 vCPU class, memory placement matters across sockets. Decision: the runtime keeps each shard's allocations local where the OS supports it, and the benchmark records NUMA effects. Not a v1 blocker, but measured.
- **Blocking pool:** sized separately from shards, as the blocking foreign calls already are.

### C3. Reference hardware for benchmarks

- **Development:** the owner's Linux machine.
- **Benchmarks:** cloud virtual machines at 2, 8, and 40 vCPU, from one x86_64 family, rented on demand. The exact instance type is chosen when the benchmark is scheduled. Cloud spend is a cost to approve, not a design decision.
- **Two reference workloads** replace the single reference service:
  - **R1, the broker:** produce and fetch, as before.
  - **R2, the web API:** HTTP/1.1 requests with JSON responses, Postgres reads and writes, at a fixed request mix.

### C4. The ecosystem comes from wire protocols

The owner envies Scala's Spark and Kafka libraries and its JVM ecosystem. We won't rebuild that ecosystem. Our strategy is to speak the protocols the ecosystem already uses, so we don't need its libraries:
- **Kafka:** the broker and a client library for the wire subset.
- **Postgres:** a client over the wire protocol, which is a documented, well-defined protocol. Scheduled after the broker prototype (v1.5).
- **HTTP:** server and client, starting with HTTP/1.1. HTTP/2 comes after v1 (v1.5). This reverses the earlier backlog cut for HTTP/2 specifically; QUIC and HTTP/3 stay in backlog.
- **Arrow:** the C Data Interface, so Arrow-based tools (including Spark, Python, and DuckDB) can exchange columnar data without copying.
- **C ABI:** for everything else.

**Spark itself is not in scope.** Spark is a distributed query planner and execution engine built over many years. Our honest version is a columnar, single-service query library over Arrow, planned for v2. We don't claim Spark-equivalence.

### C5. Derivation is a fixed core facility, not user macros

Web and wire services need generated code: equality, hashing, JSON encoding and decoding, and binary codecs for the Kafka protocol. Writing these by hand is the main source of bugs in this kind of code. The rule R4 bans macros, so:
- The compiler provides **structural derivation** for a fixed set: `Eq`, `Hash`, `Encode`, `Decode`.
- It is a compiler feature, not a user-extensible mechanism. Its output is checkable by the compiler.
- It passes the three-feature rule: JSON, the Kafka codec, and Arrow layouts all depend on it.

This adds one checker feature to the core. It doesn't add a guarantee in G1 to G8, so it's recorded as a fixed facility, and the concept budget counts it as one concept.

### C6. Effects in web services are honest, and testable

A handler's signature shows what it does: `Net`, `Clock`, `Rand`, `Suspend`, `Spawn`, and a user-declared `Db` capability from the Postgres library. Tests replace `Db` with an in-memory handler, and replace `Net` with the simulator. This is the Haskell-style discipline the owner wants, in a form a web developer can read.

### C7. Concept budget

The web audience adds concepts users must learn: routes, requests, responses, JSON codecs, repositories, and derivation. The budget (about 12 day-one concepts) still holds only if these are library APIs, not language features. Routes and requests are library types. Derivation is one core facility. Repositories are a library pattern over the `Db` capability.

---

## Part D. The honest comparison the owner asked for

| Dimension | Go | Scala (JVM) | Haskell | Caiman (target) |
|---|---|---|---|---|
| Types | Simple, limited generics | Rich | Rich, strongest purity | Rich traits, typed effects, immutability by default |
| Functional style | Minimal | Strong | Strongest | Strong for everyday code (`Result`, `?`, traits). Higher-kinded types limited in v1, full in v2. |
| Effects in types | No | No (implicit) | Yes (IO monad) | Yes: fixed set plus variables and user capabilities |
| Startup and footprint | Excellent | Poor (JVM warm-up, memory) | Good (GHC runtime) | Target: Go-class |
| Concurrency model | Goroutines | Akka, Futures, cats-effect | Green threads, STM | Riverflows, typed channels, actors as library |
| Ecosystem | Large, pragmatic | Very large (Spark, Kafka, JVM) | Mature but smaller | Small at launch. Wire protocols and C ABI first. |
| Compile time | Fast | Slow (sbt) | Slow for large code | Target: 5 s incremental, 2 min clean on reference service |
| Tooling | Excellent | Good, build tools complex | Good | Built-in simulator, audit, profiler, formatter |

**Where we're honestly behind:** ecosystem depth, Spark-class data processing, higher-kinded type richness in v1, and years of production hardening. **Where we're honestly ahead, if the benchmarks confirm it:** startup and footprint versus Scala, typed effects with deterministic testing versus Go, and a single toolchain with no build-tool complexity.

---

## Part E. Scope changes these decisions cause

| Item | Before | After | Phase |
|---|---|---|---|
| HTTP/1.1 server and client | Not in v1 | In v1 (library, Layer 1) | v1 |
| JSON codec | Not in v1 | In v1, with derivation | v1 |
| Structural derivation | Not planned | Core facility (fixed set) | v1 |
| Postgres wire client | Not planned | Library | v1.5 |
| HTTP/2 | Backlog | v1.5 | v1.5 |
| Columnar query library | Not planned | Library over Arrow | v2 |
| DDD (transactional default) | Backlog | Library, web-first | v2 (seams in v1) |
| Reference workloads | Broker only | Broker and web API | v1 |

**Honest consequence:** this adds real work to v1: HTTP, JSON, and derivation. I've kept the Postgres client and HTTP/2 out of the first milestone to protect the broker and the core. If the team is one or two engineers, v1 with HTTP/1.1 and JSON is still a large scope. I'd flag it as the biggest schedule risk in BUILD_PLAN.

---

## Part F. Risks I accept

1. **Web ecosystem gap.** Without a mature ORM, auth stack, and frontend story, W1 adoption will be slow. The Postgres client and HTTP/2 mitigate it, but don't close it.
2. **Scope growth.** HTTP, JSON, and derivation are not in the original backbone. They pass the three-feature rule, but the team has to build them.
3. **Benchmarks may disagree with the thesis.** If Go matches us on footprint, or the JVM matches us on throughput at 40 vCPU after warm-up, the W1 pitch weakens. The benchmark gate must be able to say so.
4. **Two reference workloads double the benchmark cost.** Accepted, because R2 tests the audience we now target.

---

## Part G. Documents to update

These changes are decided. The following documents need the matching edits, and I'll do them next unless you say otherwise:
- **docs/archive/PRD.md:** non-goals list (web services are now in scope), audience, reference workloads.
- **docs/design/STDLIB_LAYERS.md:** HTTP, JSON, derivation in Layer 1. Postgres and Kafka in Layer 2.
- **docs/plans/BUILD_PLAN.md:** R1 and R2 workloads, 2/8/40 vCPU benchmark configs, the v1 scope change, and the Phase 1h discovery questions for W1.
- **docs/archive/BACKBONE_AXIS.md and DDD examples:** the transactional aggregate default.
- **DECISIONS.md:** round 10 pointer.
