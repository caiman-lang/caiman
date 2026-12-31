# Language core, standard library, and what stays out (draft)

Status: unclear
Area: design
Covers: std, runtime

**Status:** proposal from the owner's direction, 2026-10-10. Needs confirmation.

## The idea

Not every concept has to be part of the core language. A concept belongs in the core only if the compiler must understand it to prove something. Everything else can be a library: written in the language, shipped with the toolchain, and imported explicitly.

"Still part of the base language" here means: part of the distribution, versioned with the compiler, present on install, and needing no separate package download. It does not mean the compiler has special syntax or rules for it.

**Correction to a premise:** in Go, channels are built into the language as a type and operators. They are not in the `sync` package. `sync` holds Mutex, WaitGroup, Once, and similar. Our proposal is closer to Go's split than the premise suggests: channels are a core type with a library API, and locks and coordination helpers live in a `sync` package.

## Three layers

**Layer 0: core language.** The compiler must check these.
- Values, immutable by default, with reference counting
- `unique` and `borrow` parameter modes, and `arena` (its escape check is compiler work)
- `Result[E, T]` and `?` (the parameter order is decision 9)
- Nominal traits, with the coherence rule
- Effects, including `Suspend`, with effect variables and user-declared capabilities
- The riverflow (spawn) and the `Suspend` point, so the compiler can place preemption and cancellation checks
- The `Send` marker: whether a value may cross a riverflow boundary. The checker must know it, so it is core.
- `dyn` for dynamic dispatch

**Layer 1: runtime-backed standard library.** Shipped with the toolchain, explicit imports, no separate download. Round 10 additions: the HTTP/1.1 server and client, and a JSON codec that uses structural derivation (`Eq`, `Hash`, `Encode`, `Decode`).
- `sync`: channels (the typed API over the core channel type), locks, and coordination helpers
- `scope`: structured lifetimes for riverflows, with `join`, `race`, `all`, and `timeout`
- `time` and `timer`, `net`, `disk`, `rand`: each provides the real implementation behind the matching effect
- `context`: cancellation, deadlines, trace context, and typed slots
- `view`: the reference-counted slice type
- `sim`: the deterministic simulator, with the test runner

**Layer 2: library patterns.** Also shipped, optional to import. Built on Layers 0 and 1.
- Actors, supervisors, streams
- Resilience: retry with budget, circuit breaker, rate limit, load shedding, bulkhead
- Classification and redaction as wrapper types (no `Display` implementation, so they cannot be logged by accident)
- OpenTelemetry instrumentation
- The Kafka-compatible broker and its wire protocol
- Audit records and policy checks

## The rule for moving a concept

A concept goes to Layer 0 only if a check depends on it. Otherwise it goes to Layer 1 or Layer 2.

Checks that depend on the core:
- effects (called by any function that suspends or touches the outside world)
- ownership (mode and escape)
- sendability across riverflows
- termination and cancellation placement

Checks that do not: actor, supervisor, stream, redaction, resilience, telemetry. They are API design, so they belong in a library.

## What this changes

- **Concept budget.** The day-one concept count is what Layer 0 exposes. Layer 1 and 2 names appear only when someone imports them. This is how we meet decision 14 (a budget of about 12) without dropping features.
- **Actors and supervisors** are no longer language features. They can be replaced or versioned as libraries. This answers the reviewer's point about concept count, and it matches the owner's direction.
- **Classification** is a wrapper type plus the absence of a trait. No core syntax is needed, which answers decision 16.
- **The Kafka broker** is an application built on the stdlib. It is also the first real test of the standard library's shape.

## Trade-offs to accept

1. **The checker must know the core types it relies on.** If a library type needs a compile-time rule, such as sendability, the rule must be a core marker (like `Send`) that the library implements. Libraries cannot add new compile-time rules. This is the main constraint.
2. **Stdlib size is a maintenance cost.** A small team is building a large library. Phase it: Layer 0 first, Layer 1 for what the broker needs, Layer 2 on demand.
3. **Releases are tied together.** Layer 1 and 2 ship with the compiler, so a security fix in a library needs a toolchain release. Mitigation: versioned library packages inside the toolchain, which can be updated on their own, but still installed locally with no network download at build time.
4. **Ecosystem pressure.** A large standard library means fewer third-party packages, and that is the intent. But it also means no escape hatch when a library is missing something. Decide the process for adding things to Layer 1 before the first release.
5. **Narrow audience.** The owner's positioning is now people who need the tooling and capabilities (deterministic simulation, compile-time data rules, shard-per-core throughput, compliance evidence), not migrants from Go, Java, or Rust. That gives clear design permission.

## Open points for the owner

- Confirm that Layer 0 is the list above. In particular: is `arena` core (my default), or a library over `borrow`? Is `view` library-only (my default)?
- Confirm that `sync` holds channels, as the owner asked, with the core channel type underneath. Or should channels be a core type with no `sync` API at all?
- Confirm that release cadence is tied to the toolchain, with the mitigation in trade-off 3.
