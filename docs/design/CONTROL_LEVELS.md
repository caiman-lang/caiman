# Control levels (draft)

Status: unclear
Area: design
Covers: docs/design/ARCHITECTURE.md, docs/spec/CORE_CALCULUS.md, prototype/src

**Purpose:** let developers choose how much control they take, without the language changing meaning behind their back.

Three levels. Each level is visible in the code or in `lang audit`.

## Level 0: default

Write ordinary code. The compiler chooses everything.

- Values are immutable and reference-counted (RC).
- Functions suspend when they wait, and the compiler infers that.
- Errors are `Result` values.
- Dispatch is static.
- Channels are bounded with a declared overflow policy.

**Example:** a broker handler takes a request and returns a response. No annotations.

```
handle(req: Request): Result[BrokerError, Response]
```

**Who this is for:** most code, most of the time.

## Level 1: declared intent (checked, not changing meaning)

Small annotations state what the developer expects. The compiler checks them and reports a diagnostic if the code breaks the promise. They don't change how the code runs.

- `hot`: this function must not do reference-count updates on its main path. A violation is reported as a lint (SUPERSEDED: not a compile error; round 9 and 12.1, DECISIONS.md 12.5 item 6).
- `reactive`: this long-lived riverflow must have cancellation points.
- `budget(n)`: bounded runtime fuel for recursion.
- `decreases`: a structural measure, checked as a lint (SUPERSEDED: not proven by the compiler; round 9 and 12.1, DECISIONS.md 12.5 item 6). `budget(n)` and `reactive` are lints too.
- `idempotent`: a retried operation is safe. Required before the compiler lets a retry wrap it.
- `classify(...)`: the data classification of a value.
- `slo(...)` and `capacity(...)`: backlog syntax. Only their metadata seams exist for now.

**Example:** a checksum loop that must stay allocation-free.

```
hot checksum(bytes: borrow Bytes): UInt32
```

**Who this is for:** code where a reviewer or the compiler must know a property holds.

## Level 2: explicit mechanism (changes how the code runs, always audited)

These change memory or concurrency behavior. Each one shows in the signature, and each one is listed by `lang audit`.

- `borrow` parameters: no reference count is taken. The borrow cannot outlive the call.
- `unique` values: one owner, in-place mutation, moves between owners.
- `arena` regions: batch allocation, freed together.
- `own(x)`: an explicit conversion between modes. Lists are a cost the audit reports.
- `dyn`: dynamic dispatch.
- Foreign calls: run on the blocking pool, marked as such. They are the boundary where the compiler can no longer check memory safety, so the boundary is written in the signature and listed by the audit.

**Example:** a hot parser that reads a buffer without copying it.

```
parse(buf: borrow Bytes): Result[ParseError, Record]
```

**Who this is for:** the broker's hot paths and performance-critical libraries, where the team wants the speed of Rust.

## Rules across all levels

1. **No silent level change.** The compiler never moves code to a stronger mode without a warning, and never changes semantics because of a hint.
2. **Level is visible.** A reviewer sees `borrow`, `unique`, `arena`, `dyn`, and foreign calls in the signature, not hidden in a block.
3. **No module default.** Each function states its ownership mode in its signature. Per-expression overrides are not allowed. (Removed in round 5, item 15.)
4. **Audit lists the cost.** `lang audit` reports conversions, dynamic dispatch sites, foreign calls, and modes per module.
5. **Each level has a test.** Level 0 programs compile unchanged when hints are removed. Level 1 hints produce diagnostics when broken. Level 2 mechanisms are covered by the memory-gate benchmarks.
6. **Escape hatches are audited.** Foreign code is the one place the compiler trusts the developer. It is marked, listed, and reviewed.

## Open questions for the owner

- Confirm that `hot` is a Level 1 check and not a Level 2 mode. It only checks, so it stays at Level 1 in this draft.
- Confirm whether Level 2 should need a reason string, like the overrides in the compliance section.
