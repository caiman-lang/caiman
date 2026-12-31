# Extension test (paper specs for 14 libraries)

Status: current
Area: design
Covers: docs/spec/CORE_CALCULUS.md, docs/design/ARCHITECTURE.md, docs/design/AUTOMATED_DECISIONS.md

**Status:** draft for owner review, 2026-10-10. Deliverable D4. **Supersedes:** nothing.
**Authority:** DECISIONS.md wins any conflict. Rule ids are from docs/spec/CORE_CALCULUS.md (D2); guarantees G1 to G8 are from docs/design/ARCHITECTURE.md section 4. Terms: riverflow, shard, scope, channel. No performance claim appears here; any cost remark is a hypothesis (unverified).

**Method.** Each spec says what the library is, which guarantees and rules it leans on, and a verdict. `FITS` means no core change. `NEEDS SEAM` means the library cannot be written, or its guarantee is hollow, without a core fact or rule that D2 lacks. The gate from docs/archive/BACKBONE_AXIS.md applies: a seam needs two independent libraries, or one case that blocks a planned feature, plus a compile-fail test. Where a gap is only missing text in D2 and needs no new rule, it goes in the clarifications list at the end, not in the seam count.

---

## 1. Transactional DDD for web services

**What.** The default aggregate (docs/design/AUTOMATED_DECISIONS.md C1): a plain value, a pure `apply` transition, stored through a repository inside a transaction. A bounded context is a package. A value object is a type with a validating constructor returning `Result`.
**Uses.** G3: R-EFF-1 (pure `apply` declares no effects), R-EFF-4 (`Db` and `TxDb` are user capabilities; tests swap in a memory handler). G4: R-RES-1, R-RES-2. G5: R-SND-5 (a transaction retry). G6: R-VIS-1 to R-VIS-3 (contexts as packages, edges checked by the manifest tool).
**Transaction scope.** `transact` installs a `TxDb` handler for the block only. Code that needs a transaction declares `with TxDb`; a closure that escapes the block and runs later fails at the call site with E0301. No transaction handle value exists, so nothing can escape. Spawning inside the block needs `Spawn[s]`, which the body does not declare.
**Gaps found.** (a) A value object is only valid if nobody can build it without the constructor. R-VIS-1 and R-VIS-2 are item-level; they say nothing about fields or constructors of a `pub` type. Today `Email{raw: b}` may be legal outside the package. (b) Rollback on cancellation or panic: R-OWN-7 and R-CAN-4 do not say who rolls back a transaction that is unwound.
**Verdict: NEEDS SEAM: Opaque types** (S1) and **Unwind cleanup** (S2).

## 2. An event-sourced aggregate

**What.** State is a fold of an append-only event list. A command is decided purely, producing events; events are appended durably; replay rebuilds state.
**Uses.** G3: R-EFF-1 (`apply` and `decide` are pure, so replay is deterministic; `Rand` and `Clock` are excluded by absence). G4: R-RES-1, R-RES-4. G5: R-DER-1, R-DER-4 (events are `wire` types with `@schema(n)`), R-TRT-2. G6: R-VIS-2 (the event schema is in the interface file; `api-diff` checks it, a tool check, not a compiler check).
**Durable-write ordering.** The log's `append` returns `Durable[Offset]` only after `fsync` returns `Ok`; the acknowledgement function takes that value. Ordering is then a data dependency. This works only if `Durable` cannot be forged outside the log package, which is the opaque-type gap again (S1). The witness proves the call returned, not that the disk is durable (unverified, hardware and file system dependent).
**Schema versions.** D-D says readers handle older versions. R-DER-4 derives one version. Older events need a hand-written upcaster per version, in the library. That is workable; it is wording to fix in D2 (clarification C3).
**Time.** Order is by per-stream sequence number, never by wall clock, so R-EFF-8 is untouched.
**Verdict: NEEDS SEAM: Opaque types** (S1). Everything else fits.

## 3. A saga

**What.** A multi-step process across services. Each step has an action and a compensation; progress is stored in a durable log so a restart resumes.
**Uses.** G3: R-EFF-1, R-EFF-6, R-EFF-7. G5: R-SND-5 (actions and compensations must be `Idempotent`, because replay after a crash repeats them), R-SND-4 (claims with reasons). G7: R-CAN-4 (compensation runs shielded). G4: R-RES-1.
**Scope.** A saga must outlive the request that started it, but R-EFF-6 allows no detached spawn. The runner is built with a long-lived `Scope` value (the application scope) and spawns into it with `Spawn[s]`; the handler only enqueues a durable start record. This fits.
**Gaps found.** Replay repeats an action that may have drawn a fresh idempotency key; see S4. Compensation must continue after the caller is cancelled; it is shielded work in the application scope, not cleanup, so it fits R-CAN-4 only if the runner owns it. Messages between nodes need an address (DECISIONS.md D27) whose send requires `Encode`, not `Send`; a library type `Address[T: Encode]` states that with R-TRT-5, no core rule.
**Verdict: NEEDS SEAM: Idempotent body check** (S4). The rest fits.

## 4. The HTTP/1.1 server and client

**What.** Layer 1 library: parser, keep-alive, chunked bodies, typed routes using derived `Decode`, deadlines; a client with pooled connections.
**Uses.** G1: R-OWN-3, R-OWN-5 (request headers as `view`, a counted slice, never a stored borrow). G2: R-SND-1, R-RVR-2 (connections stay on one shard; stateless handlers are placed at spawn). G3: R-EFF-1 (`Net`, `Suspend`), R-EFF-6, R-EFF-7 (a scope per connection). G4: R-RES-1, R-RES-6. G5: R-SND-5 (the client retries only `Idempotent` calls; the method is a type tag, so `get` is `idempotent` and `post` is not). G7: R-CAN-2, R-CAN-3, R-CAN-4 (graceful drain is shielded). G1: R-OWN-7 (sockets are linear).
**Checks.** Size limits and slow-client defence are policy, expressed as deadlines and bounded channels. Pipelining order is the library's job. HTTP method semantics map to markers only at the API level; an `Idempotency-Key` POST needs a manual claim with a reason (R-SND-4).
**Gaps found.** A socket dropped on cancellation is a linear value; closing it needs S2. Without S2 every handler writes `cleanup` blocks by hand, which G7 intends to avoid being easy to forget.
**Verdict: FITS** (with S2 as a convenience, not a blocker; a hand-written `cleanup` per socket works under R-CAN-4).

## 5. A JSON codec using derivation

**What.** Layer 1 library. Encodes and decodes any type with derived `Encode` and `Decode`.
**Uses.** G5: R-DER-1 to R-DER-4, R-TRT-1, R-TRT-2. G4: R-RES-1 (parse errors with position). G1: R-OWN-3 (parse from a borrowed buffer into owned values).
**Gap found.** R-DER-1 forbids user-defined derivation, so the compiler derivation is the only route from a record to JSON. D2 does not say what the derivation produces. For JSON to work it must be format-neutral: the derived impl feeds field names and tags to an `Encoder` trait the format implements. Real APIs also need `rename`, `skip`, and `default` per field. The derivation cannot read an attribute that no rule defines, and the JSON library cannot add its own derive. Without this, users hand-write impls for every field with an unusual name, which defeats typed JSON for web teams (the primary audience).
**Verdict: NEEDS SEAM: Registered metadata** (S3) so derivation passes registered field attributes through. A naming policy at the `Encoder` covers case conversion only.

## 6. The Postgres client

**What.** Layer 1 or 2 library: wire protocol v3, startup, simple and extended query, a pool, transactions, a `Db` capability handler.
**Uses.** G1: R-OWN-7 (connection is linear), R-OWN-3 (rows borrow the receive buffer, then copy to owned values). G3: R-EFF-1 (`Net`, `Suspend`), R-EFF-4 (the `Db` handler). G4: R-RES-1, R-RES-3 (driver error to domain error). G5: R-DER-1 to R-DER-2 (row decode). G7: R-CAN-2, R-CAN-4.
**Gaps found.** (a) A query cancelled between sending and reading leaves the connection with unread replies. The pool must discard or drain it, on cancellation and on panic. A leased connection dropped by an unwinding owner is exactly the case R-OWN-7 does not cover (S2). (b) Protocol state (startup, query, copy) is a session type; DECISIONS.md D27 already puts session types behind a later seam, so the client checks state at run time for now. No new seam is needed, but the guarantee is runtime-only.
**Verdict: NEEDS SEAM: Unwind cleanup** (S2).

## 7. The Kafka protocol subset

**What.** The first product's wire layer: framing, request header, the chosen API keys with their versions, produce and fetch, consumer groups.
**Uses.** G1: R-OWN-3, R-OWN-5 (frame views). G2: R-SND-1, R-RVR-2 (partition leader pinned to a shard). G3: R-EFF-1 (`Net`, `Disk`, `Suspend`). G4: R-RES-1, R-RES-6 (unknown API key, error codes). G5: R-DER-4, R-SND-5 (idempotent producer via producer id and sequence, a claim with a reason). G7: R-CAN-3 (compression and `sendfile` as `blocking` with deadlines).
**Schema versions.** Kafka message fields come and go per version. R-DER-4 gives a single integer. The practical route is to generate impls from the message specs with a tool; generated impls are ordinary impls in the same package (R-TRT-2), so no core change is required. Derivation with per-field `since` attributes would use S3; it is optional here, which is why Kafka alone does not satisfy the two-library gate for S3.
**Durable ordering.** `acks=all` replies need `Durable` witnesses (S1).
**Verdict: FITS** for the wire layer; the produce path inherits S1 from section 2.

## 8. Raft consensus

**What.** Layer 2 library over core primitives (docs/design/DATA_INFRA_VISION.md D-G): leader election, log replication, persisted term and vote, snapshots, membership change. Safety is tested in the simulator with a conformance suite.
**Uses.** G2: R-SND-1, R-SND-7 (no mutable globals, so several nodes can run in one process). G3: R-EFF-1, R-EFF-4 (`Net`, `Disk`, `Clock`, `Rand` as capabilities, each node with its own handlers in its own context), R-EFF-6, R-EFF-7. G4: R-RES-1. G5: R-DER-4. G7: R-CAN-2.
**Time (D-E).** Raft orders by term and index, never by wall time, so R-EFF-8 is not violated. It does need elapsed time for election and heartbeat timeouts. R-EFF-8 defines only a wall timestamp; a monotonic `Instant` with `Ord` and no `Encode` fits the existing trait rules but must be written down (clarification C2).
**Durable ordering.** Term, vote, and log entries must be durable before replying. This is a `Durable` witness in the reply function's signature (S1).
**Multi-node simulation (D-B).** Per-node handlers work with R-EFF-4. Limit: determinism holds only if all nondeterminism flows through effects. A `blocking` foreign call (R-CAN-3, R-RVR-3) has no declared effects, so the simulator cannot intercept it (clarification C4).
**Honest limit.** No guarantee G1 to G8 proves consensus safety. Types remove whole classes of bugs; election safety is shown only by simulation and review.
**Verdict: NEEDS SEAM: Opaque types** (S1) and **Unwind cleanup** (S2, for the log file and snapshot files).

## 9. Checkpointed stream processing

**What.** Operators as riverflows linked by channels; a plan is data (D-A); barrier markers flow in the stream; state is snapshotted at a barrier; recovery replays from the checkpointed offsets; sinks are idempotent or transactional (D-H).
**Uses.** G1: R-OWN-1 (state is immutable, so a snapshot is a count increment; cost unverified), R-REG-1 (arena per batch). G2: R-SND-1, R-SND-2. G3: R-EFF-1 (an operator function with no effect variable cannot call `Clock`, `Rand`, or `Net`, so replay is deterministic), R-EFF-6, R-EFF-7. G5: R-DER-4 (state schema), R-SND-5 (sinks). G6: R-VIS-2 (plan references `pub` functions by stable name). G7: R-CAN-2.
**Gaps found.** (a) Barrier alignment is sound only if each channel is FIFO with one consumer. docs/spec/CONCEPTS.md already notes no rule states capacity, overflow, or ordering. Single consumer follows from a `unique` receiver (R-OWN-2); FIFO is a runtime contract the simulator checks. It needs one sentence in D2 (clarification C1), not a checker rule. (b) Restoring state written by an older binary needs a state upcaster; this is the schema-version point of section 2. (c) Every node must run the same binary; a build-hash handshake is a runtime job, not a language rule.
**Verdict: FITS**, given clarification C1. Its sinks inherit S1 and S2.

## 10. Columnar operators

**What.** Arrow-compatible batches (D-C): filter, project, aggregate, join kernels over typed columns, with plans as data.
**Uses.** G1: R-REG-1 to R-REG-4 (a batch in an arena freed as one), R-OWN-2 (`unique` buffers), R-OWN-3 (kernels borrow columns). G3: R-EFF-1 (kernels are pure). G5: R-TRT-5 (monomorphized kernels per element type), R-SND-4 (the stdlib's `unsafe` claims over raw buffers). G7: R-CAN-2 (checks inside kernel loops are on a slow path; cost unverified). G8: R-TGT-1 (a later GPU kernel).
**Gaps found.** docs/spec/CORE_CALCULUS.md section 0 states that value layout is not covered; D-C is still open and must precede this library. A column of `Int64` is raw memory, not reference-counted values. The library can express it with a marker `Plain` implemented by hand for the primitives and a few fixed structs, plus unsafe claims at L1 or L2 (R-SND-4). That needs no checker change. If D-C wants user structs to be columnar automatically, a structural marker would be needed; that is not required for roadmap stage S3 and is deferred.
**Verdict: FITS**, conditional on D-C (open, owner-visible). No performance claim made.

## 11. Compliance catalogs

**What.** Mappings from controls (GDPR, ISO, SOC 2, HIPAA) to evidence from the code: classification wrapper types, audit records, residency labels, the manifest.
**Uses.** G5: R-SND-6 (classified values are not `Loggable`; this is compiler-enforced), R-TRT-1. G6: R-VIS-3 (context edges), manifest residency labels (a tool and deploy-time check). R-RES-1 (the personal-data flag on errors).
**Gaps found.** The catalog itself is metadata: "this function processes personal data under control X". docs/archive/BACKBONE_AXIS.md fact kind 8 (metadata with registered schemas) has no rule in docs/spec/CORE_CALCULUS.md. Without one, a catalog library cannot attach, validate, or record attributes, and `lang audit` cannot list them. This is tool-checked, not compiler-checked, and docs must say so (docs/archive/BACKBONE_AXIS.md risk 2). It stays backlog in DECISIONS.md (6.6); the seam is only the attribute mechanism, not the catalogs. Same wrapper-type problem as section 1: a `Classified[T]` is useless if its field is readable (S1).
**Verdict: NEEDS SEAM: Registered metadata** (S3) and **Opaque types** (S1).

## 12. Deployment manifest generation

**What.** A tool reads `capacity` and `slo` declarations (docs/design/CONTROL_LEVELS.md, backlog syntax) and package manifests, and emits deployment files. One binary image (D-A); shard count from vCPU.
**Uses.** G6: R-VIS-3, interface files (R-VIS-2) as the input. Fact kind 8 for `capacity`, `slo`, and residency. No runtime effect and no new type rule. Output must be deterministic for a given input (a tool property).
**Gaps found.** Same as section 11: `capacity(...)` and `slo(...)` are only "metadata seams" in docs/design/CONTROL_LEVELS.md, and no rule defines how an attribute is declared, typed, recorded in the interface file, or rejected when unregistered. Reading the manifest is easy; trusting it requires that an unregistered attribute is an error, so a typo does not silently drop a limit.
**Verdict: NEEDS SEAM: Registered metadata** (S3).

## 13. OpenTelemetry instrumentation

**What.** Layer 2 library. Spans, metrics, and log correlation exported over OTLP; trace context carried in `context`.
**Uses.** G3: R-EFF-1 (`Net`, `Clock`, `Suspend`), R-EFF-4 (the exporter is a capability, replaced in tests). G5: R-SND-6 (span attributes require `Loggable`; compiler-enforced, which is the useful guarantee here), R-SND-1. G2: R-SND-1 (a span handle is `Send` only if its fields are). G7: R-CAN-4 (flush on shutdown is shielded).
**Checks.** Span duration needs a monotonic `Instant` (clarification C2); span order uses parent links, not wall time, so R-EFF-8 holds. Export runs in its own riverflow behind a bounded channel with a drop policy, so a slow collector cannot stall requests; the policy is a channel constructor argument. Propagation across a channel is explicit: a `Traced[T]` envelope; nothing carries context implicitly. Auto-instrumentation without macros means explicit wrappers (docs/design/ARCHITECTURE.md rejects macros for v1); that is a usability cost, not a soundness gap.
**Verdict: FITS.**

## 14. Idempotent retries

**What.** Layer 2 resilience: `retry` with budget and backoff, breakers, hedging, built on the `Idempotent` marker.
**Uses.** G5: R-SND-5, R-SND-4. G3: R-EFF-1 (`Clock` and `Rand` for backoff and jitter live in the combinator, not the body). G7: R-CAN-1 (cancellation is not an error to retry), R-CAN-4. G4: R-RES-1 (the retryable flag), R-RES-4.
**Gap found.** R-SND-5 says an operation gets the marker "by a claim or by `idempotent` on its declaration", but the claim path needs a reason and trust level L0 to L3 (R-SND-4) while the example `idempotent fn put` has neither. Either `idempotent` is a checked declaration or an unchecked claim; D2 does not say. If it is unchecked, E0405 only moves the lie to the declaration. Worse, an `idempotent` body that generates its own key with `Rand` or reads `Clock` produces a different request on each retry, which breaks the property the marker names. Both are checkable with existing fact kinds (callee markers and the effect set).
**Verdict: NEEDS SEAM: Idempotent body check** (S4).

---

## Proposed seams

**S1. Opaque types (R-VIS-6).** Missing fact: whether a `pub` type exports its fields and constructor. Minimal rule: a `pub` type exports its name only; construction, field access, and pattern matching on its fields are allowed only in the defining package, unless the declaration says `pub(fields)`. This composes with R-VIS-2 and adds no new fact kind. Compile-fail: `let e = Email{raw: b}` outside the defining package gives E0706 (constructor of opaque type outside its package). Users: transactional DDD value objects, `Durable` witnesses (event sourcing, Raft, Kafka), `Classified` wrappers (compliance). Reversal trigger: if smart constructors prove unnecessary in the D6 prototype, or if per-field `pub` is chosen instead; either way this rule's tests become the field-privacy tests.

**S2. Unwind cleanup for linear resources (R-OWN-9).** Missing fact: what happens to a linear resource (R-OWN-7) when its owner is unwound by cancellation or a panic. Minimal rule: a resource type may declare `on_unwind(self)` with a deadline; the runtime runs it shielded (R-CAN-4) when the owning riverflow is cancelled or panics; a resource type with neither a normal `close` path nor an `on_unwind` is rejected. Compile-fail: `resource type Tx { }` with a suspending `on_unwind` and no deadline gives E0805 (suspending unwind without deadline). Users: transactions, Postgres pool leases, Raft log files, stream-state files, sockets. Reversal trigger: the D6 prototype shows hand-written `cleanup` blocks (R-CAN-4) are acceptable in the pool and transaction code, with no leak in simulated cancellation runs.

**S3. Registered metadata (R-META-1 and R-DER-5).** Missing fact: fact kind 8 has no rule. Minimal rule: a package may register an attribute schema (name, target kind, value type); an attribute on a declaration must match a registered schema, is recorded in the interface file, is listed by `lang audit`, and never changes typing; derived `Encode` and `Decode` pass each field's name and its attributes, opaque, to the format's encoder trait. Compile-fail: `@renmae("id") id: Int` gives "unregistered attribute" (code E0707, to be assigned). Users: JSON codec, compliance catalogs, deployment manifests; Kafka optionally. Reversal trigger: the three reference payloads of workloads R1 and R2 round-trip with naming policy alone and compliance stays backlog.

**S4. Idempotent body check (R-SND-8).** Missing fact: what `idempotent` on a declaration asserts. Minimal rule: an `idempotent fn` body may call only `Idempotent` or pure functions and may not declare `Rand` or `Clock` (the key comes in as a parameter); a claim for anything else is R-SND-4. Compile-fail: `idempotent fn charge(c: Card) with Net, Rand` gives E0408 (idempotent body uses Rand). Users: retry, saga, HTTP client, Kafka producer. Reversal trigger: a real operation that is idempotent by design but needs a fresh `Rand` value on every attempt, shown in a reference service.

## Clarifications (D2 text, not core changes)

- **C1.** State the channel contract: bounded, FIFO, single consumer end (`unique`), close behaviour; overflow policy is a constructor argument.
- **C2.** R-EFF-8: wall time has no `Ord`; a monotonic `Instant` has `Ord`, no `Encode`, and is not comparable across nodes.
- **C3.** R-DER-4 versus D-D: derived `Decode` reads one version; older versions use library upcasters.
- **C4.** A `blocking` region declares the effects it performs, or the simulator refuses it.

## Summary

| Library | Verdict | Rule ids |
|---|---|---|
| 1 Transactional DDD | NEEDS SEAM: S1, S2 | R-EFF-1, R-EFF-4, R-VIS-1 to 3, R-SND-5, R-OWN-7 |
| 2 Event-sourced aggregate | NEEDS SEAM: S1 | R-EFF-1, R-DER-4, R-VIS-2, R-RES-1 |
| 3 Saga | NEEDS SEAM: S4 | R-EFF-6, R-EFF-7, R-SND-4, R-SND-5, R-CAN-4 |
| 4 HTTP/1.1 | FITS | R-OWN-3, R-RVR-2, R-EFF-1, R-SND-5, R-CAN-4 |
| 5 JSON codec | NEEDS SEAM: S3 | R-DER-1 to 4, R-TRT-2 |
| 6 Postgres client | NEEDS SEAM: S2 | R-OWN-7, R-EFF-4, R-CAN-4, R-RES-3 |
| 7 Kafka subset | FITS | R-DER-4, R-SND-5, R-CAN-3, R-RVR-2 |
| 8 Raft | NEEDS SEAM: S1, S2 | R-EFF-4, R-EFF-8, R-SND-7, R-DER-4 |
| 9 Checkpointed streams | FITS (given C1) | R-OWN-1, R-EFF-1, R-SND-1, R-SND-5, R-VIS-2 |
| 10 Columnar operators | FITS (given D-C) | R-REG-1 to 4, R-OWN-2, R-SND-4, R-TGT-1 |
| 11 Compliance catalogs | NEEDS SEAM: S3, S1 | R-SND-6, R-VIS-3 |
| 12 Deployment manifests | NEEDS SEAM: S3 | R-VIS-2, R-VIS-3 |
| 13 OpenTelemetry | FITS | R-SND-6, R-EFF-4, R-CAN-4 |
| 14 Idempotent retries | NEEDS SEAM: S4 | R-SND-4, R-SND-5, R-CAN-1 |

**Verdicts:** 5 FITS, 9 NEEDS SEAM (the 9 cite 4 distinct seams).

**New core changes proposed: 4.**
1. S1 Opaque types: value objects and durable-write witnesses cannot be made safe without it (4 libraries).
2. S2 Unwind cleanup: linear resources are leaked or left half-open on cancellation or panic (5 libraries).
3. S3 Registered metadata: fact kind 8 has no rule, and derivation cannot carry field attributes (3 libraries).
4. S4 Idempotent body check: G5's retry guarantee is hollow if `idempotent` is unchecked (4 libraries).
