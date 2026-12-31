# NOT_IMPLEMENTED: caiman-proto (D7)

Status: current
Area: plan
Covers: prototype/src/lexer.rs, prototype/src/parser.rs, prototype/src/checker.rs, prototype/src/interp.rs, docs/spec/CORE_CALCULUS.md

What the prototype does, and everything from the D7 brief and docs/spec/CORE_CALCULUS.md that it does not do.
Rule ids refer to docs/spec/CORE_CALCULUS.md. "Not done" means no code and no check exists; a rule marked
"partial" is not counted as tested. Round 17 (DECISIONS.md, "Architect decisions, round 17") changed
this file's scope; RULE_FINDINGS.md has the per-rule table and the findings.

## What is implemented

- Lexer (`src/lexer.rs`): identifiers, integers, strings with escapes, operators, `//` comments, line numbers.
- Parser (`src/parser.rs`): `fn` with optional `pub`, `idempotent` and `nocancel`; typed parameters, return
  type, `with` effect list; `let` (optional type), `let T { a, .. } = x;` (field destructuring, R-OWN-11),
  `return`, `if`/`else`, blocks with tail value, `spawn f(args)`, calls, `e?`, `e.join()`, `e.clone()`,
  integer arithmetic and comparisons, unary minus, `true`/`false`.
- Declarations: `struct Name { f: T }` (counted), `unique type Name { ... }` (unique),
  `resource type Name closes E { ... }` (resource), each optionally `pub` (R-VIS-2); `enum Name { V(T), W }`
  (constructed as `Enum::V(e)`, matched by `match`, round 25); `static NAME: T = literal;` (R-SND-7; `static mut` parses and
  is E0407); `impl Error for X { code, retryable, personal }`; `impl Convert[A, B] for A { fn convert(self): B }`.
- Effect checker (`src/checker.rs`): `Net`, `Clock`, `Suspend`, `Spawn`. Undeclared use is E0301. Private
  functions without `with` get inferred effects (fixpoint over calls), printed as a note, never checked.
  `join` is `Suspend`; `race` is `Spawn` and `Suspend`; `retry(f)` is a call of `f`.
- Interpreter and scheduler (`src/interp.rs`): stackless. Each function is compiled to a flat op list; each
  riverflow is a heap-only task (frames, locals, operands). No OS thread per riverflow. Deterministic
  round-robin; switches at send, recv, `yield()`, `join`, and `race`. Trace line per event.
  - Channels: bounded (`channel(n, policy)`), FIFO, overflow policies `Block`, `DropNewest`, `DropOldest`,
    `Fail` (`send` returns `Err(Full)`, round 19, DECISIONS.md 19.7). `send` returns a Result in general (19.6).
  - Handles: `spawn` returns a handle; `join()` waits and returns the riverflow's result. A dropped handle is
    abandoned (R-EFF-7), as before.
  - Cancellation: `cancel(h)` sets a flag, and the riverflow acts on it at its next checkpoint: function
    entry, or resumption after a suspend. It then runs the `on_unwind` of each resource value it holds
    (innermost frame first, once each), shielded from further cancellation, and finishes with no result.
    An `on_unwind` with `deadline N` is abandoned when N operations have run (a stand-in for the duration).
  - `race(f, g, ...)`: starts the branches, returns the first to finish, cancels and awaits the others.
  - Statics: read as immutable globals.
  - Builtins: `print`, `log` (trace line, R-SND-6), `channel`, `send`, `recv`, `yield`, `cancel`, `race`,
    `net_call` (stub), `now` (logical stub), `disk_write`, `disk_sync` (simulated disk, N4), `Ok`, `Err`, `own(x)`,
    `raw_input(s)` (the boundary where untyped input enters, R-DER-7), and `decode[T](raw)` (a typed value; the
    wire format is a stand-in: `name=value;` pairs with Int, Bool, Str and fixed-width integer fields).
  - Arenas (round 19, budget round 107): `arena a { }` or `arena a budget N { }` is a block whose name is a value of
    type `arena`; `T.new_in(a, f: e)` and `bytes_new_in(a, n)` allocate in it. Values are copies at run time; the budget
    is charged in both engines (R-REG-6 to R-REG-8), and the C backend frees the arena's buffers at block exit (finding 60).
  - Moves (round 19): a bare name in a move position (`let`, a by-value call argument, `send`, `spawn`, a struct
    or variant field, `close`, `return`) empties its binding when it holds a resource, so unwinding skips it.
- Type and ownership checker (`src/types.rs`), run after the effect checker. Types: `Int`, `Int8`..`Int64`,
  `UInt8`..`UInt64`, `Bool`, `String`, `Unit`, `Result[E, T]`, `Channel[T]`, `Sender[T]` (counted),
  `Receiver[T]` (unique), `Cell[T]` (non-Send stand-in), `unique T`, `borrow T`, `borrow[p] T`, `T@a` and `T@` (round
  19 arena types; `T@` in a struct field is the holder's arena), `Raw[Bytes]` (round 19), join handles
  (internal `Handle[T]`), and opaque named types. Rules: see the table in RULE_FINDINGS.md.
- Resources (R-OWN-7, R-OWN-9, R-OWN-10, round 17 changes): a resource value is unique; `close()` consumes it
  and returns `Result[E, Unit]`. Use after close or move, a drop at scope end, an early exit (`return`, `?`,
  `try`) with it open, a close on one `if` branch only, `own(x)` of it: E0107. Destructuring a resource
  struct binds its fields as resources; a field left open (by `..` or by an early exit) is E0107, and closing
  fields out of their declared order is E0107. A resource type has `on_unwind(self) [deadline N] { ... }`
  (E0805 without it, or when it suspends without a deadline). The outer `close()` of a resource with resource
  fields is allowed, because its `on_unwind` is checked to close them in order (finding 48).
- Field reads (R-OWN-11): a field read is a borrow; passing a `unique` field to a `unique` parameter is E0110.
- Cycles (R-OWN-8): a cycle through a `Cell` is E0108; a cycle with no `Cell` is accepted.
- Send through fields (R-SND-3): a struct, enum or `Result` with a `Cell` field sent or captured is E0403.
- Convert (R-RES-3), `try { }` blocks (R-RES-2), `discard`, constant overflow (R-RES-5): as before.
- Tests: 254 unit tests (round 25 adds 32 in `src/rule_tests.rs`), in `cargo test` (169 from before N4, 10 seeded-simulator unit tests in `src/sim_tests.rs`, 3 CLI
  tests that spawn the binary in `tests/sim_cli.rs`). Round 17 tests are in `src/rule_tests.rs`; each rule has an
  ok and a fail test.
  The 1,000-riverflow run checks the OS thread count does not grow (Linux only, `/proc/self/status`).

## Round 17 changes to earlier tests (all said in RULE_FINDINGS.md, Totals)

- `channel(n)` became `channel(n, Block)` in five test sources and in `examples/producer_consumer.cm`. This
  is the R-CHN-4 spelling (finding 38), not a change of behaviour. The E1403 test became `channel(1, Block, 2)`.
- `own_10_closing_a_resource_that_holds_a_resource_is_rejected` was replaced by two tests (R-OWN-7 round 17):
  the close is accepted when `on_unwind` closes the fields in order, and rejected when it does not.

## Brief items not implemented

- **Parser subset gaps.** `for i in a..b` and `continue` are in since round 67 (`for x in v` is not, 33.7). `while` and
  `break` are in since round 25; `break` is a statement only, so an arm is written `=> { break; }`. No `match` on a resource, unique, handle or channel value
  (E0115, round 25). No closures or function values (race and retry take function
  names), no `scope` block, no `pub use`, no import lists or `as`, no attributes, no unit literal `()`,
  no `!Send` declaration, no `unsafe impl`, no `blocking`, no `shield` or `cleanup`, no list type or
  literal, no `pub(fields)`, no tuples except the channel pair `let (tx, rx) = channel(...)`, no method syntax other than `close`, `join`, `set`, `get`,
  `clone` (and `recv_where`, `is_closed`, which are rejected by name).
- **Types, gaps.** Generic user functions do not exist. Struct and enum declarations take no type parameters.
  `Classified[T]` is an erased wrapper made by `classify` (lane 342): payload `Int` or `Str` only, no route to the inner value outside `std/classified.cm`; `Classified[Bytes]`, other payloads, serialization of a wrapper and a classified `Option` payload are not built (docs/spec/STD_CLASSIFIED.md).
- **Integer widths are range-checked, not wrapped.** Arithmetic that leaves the type's range is an overflow panic
  in both engines (DECISIONS.md 22.2, round 24). `wrapping_*`, `saturating_*`, `checked_*` are not provided, and
  widths do not mix in one expression (there is no conversion between integer types).
  Integer literals are read as `i64` (the lexer rejects `9223372036854775808` and above), so a `UInt64` value above
  `Int`'s maximum is written by arithmetic, not by a literal.
- **Channel close.** No `close` on a channel, no `Err(Closed)`, no `select` (R-CHN-5 is skipped).
- **Clock.** Unseeded, `now()` returns the scheduler step count, a stand-in, not a clock (R-EFF-8 not done).
  `wall_clock_ms()` and `monotonic_ms()` (lane 078, R-CLK-1) are the real clocks; seeded runs read a virtual time (the interpreter under `--seed N`, a compiled program under `CAIMAN_SEED=N`, lane 077; the C seeded model ports the pick, the message delay and the clock skew, not `--loss`, `--max-delay`, `--max-skew`, `--torn`, the simulated disk or the replay of descriptor waits). The test clock (lane 081, `--test-clock`, `test_clock_advance(ms)`, R-CLK-3) overrides both clocks in the interpreter and in a C build made with the flag; `caiman test` units use it only with `CAIMAN_TEST_CLOCK=1` set; a split build does not support it.
  Seeded (N4), `now()` is the logical tick plus the riverflow's skew; see the seeded simulator section.
- **Net.** `net_call` returns `Ok("stub response from <addr>")` and opens no socket. Host sockets (`tcp_*`, round 27)
  open real ones in the C backend only (see Round 27 below).
- **Disk.** `disk_write` and `disk_sync` perform it (N4); E0301 applies to them. Simulated, see below. Host files
  (`file_open` and the other `file_*` builtins, round 27) also perform Disk.
- **Rand.** Accepted in a `with` list as known names; no builtin performs it, so nothing is checked for it
  (R-EFF-1 covers `Net`, `Clock`, `Suspend`, `Spawn`, `Disk` only).
- **Print and log.** Both write to the trace (as `riverflow R prints: ...` and `riverflow R logs: ...`).
- **Timeouts and deadlines.** The deadline of `on_unwind` is a count of operations (finding 34). `timeout`
  is not in the subset (R-SCP-4 is skipped).
- **Codeless errors left.** An unknown effect name in `with` (finding 17), and a built-in type given the
  wrong number of type arguments (`Int[T]`), are `error:` with no code; the calculus has no rule for them.

## Seeded simulator (N4, `--seed N`)

Off by default: without `--seed` the trace is the same as before N4 (checked byte for byte). With `--seed N`,
a splitmix64 generator (`src/interp.rs`, `Rng`, no crates) drives the choices below, and the trace gets fault
events and a last line `trace-hash: <16 hex digits>` (FNV-1a 64 over the trace lines, each followed by a newline).

Simulated, all from the seed:
- **Scheduling order.** The next riverflow is drawn uniformly among the runnable ones (round-robin is off).
- **Message delay.** A message is visible to the receiver after 0 to `--max-delay` (default 2) logical ticks. A
  tick is one scheduling decision or one disk operation. When nothing can run but a message is in flight, the
  clock advances to its tick (`clock advances to tick T`). Messages stay FIFO, so a later message cannot
  overtake an earlier one. In-flight messages count toward channel capacity.
- **Message loss.** `--loss P` (per mille, default 0). A dropped send returns normally to the sender, and the
  message never arrives (`fault: ... dropped`). Nothing retries, so a lost message can end in a deadlock.
- **Clock skew.** Each riverflow's `now()` is the logical tick plus its skew, drawn in
  -`--max-skew`..=`--max-skew` (default 3) when it starts. Negative results are clamped to 0.
- **Simulated disk.** `disk_write(x)` adds `x` to the unsynced set. `disk_sync()` makes the unsynced set durable.
  The first disk operation arms a power cut at a seed-chosen tick within 6 ticks after it. If the program ends
  first, the cut happens at the end of the run. At the cut, each unsynced write independently survives or is
  lost. With `--torn`, a surviving write may persist only its first half (characters). Synced writes always
  survive. The cut abandons unfinished riverflows and halts the run; the durable state is printed in the trace.

Not simulated: a network. The only network effect is the `net_call` stub. There are no nodes, no partitions, no
reordering beyond the delay, no bandwidth or latency model, no retries or timeouts. Loss is per message, not per
link. Disk: no sector or block layout, no I/O errors, no crash during `disk_sync` itself (the cut fires before
an operation), no reads back from disk (the program cannot read it), no fsync latency. Clock: no drift, no
per-riverflow rate, and `now()` does not advance on every operation, only on scheduling and disk ticks. The
simulator does not prove that the real backend behaves the same (docs/plans/BUILD_PLAN.md 1f). Findings 56 to 58 in
RULE_FINDINGS.md record the open ambiguities.

## docs/spec/CORE_CALCULUS.md rules skipped or not implemented

Skipped rules need syntax or run time the subset cannot host. The reason is given for each.

### Skipped in round 17 (N3)

- **R-SND-4** manual marker claims with a reason (E0404): trust levels (docs/design/AUTOMATED_DECISIONS.md Part A) and
  packages are not in the subset; one file has neither, so "L4 code" has no referent.
- **R-CHN-5** closed state (E1205 is hosted; the rest is not): the closed state is observed only through the
  `Err(Closed)` of `send` and `recv`, which needs `match` and Result-typed send and recv (finding 41).
- **R-SCP-3** `all` (E1303): returns a list, and the subset has no list type or literal.
- **R-SCP-4** `timeout` (E1304): takes a block and returns `Timeout`; no block arguments in the subset.
- **R-CAN-3** `blocking` regions (E0803): no foreign-call region in the subset.
- **R-CAN-4** shielded cleanup (E0804): no `cleanup` or `shield` block. `on_unwind` is the cleanup form (R-OWN-9),
  and it does run on cancellation.
- **R-VIS-1 to R-VIS-4** are the package rules (E1501, E1505, E1502, E1503) of `caiman.toml` packages, checked on
  resolved names since lane 158 (prototype/src/pkg_tests.rs). **R-VIS-5** is removed (no re-export, lane 158).
  **R-VIS-6** waits for lane 159.

### Not implemented (rules outside round 17's list, and the reasons)

- **R-EFF-2** (partial): E0301 covers an undeclared effect in a public function; E0302 is never emitted.
- **R-EFF-3** effect variables (E0303): no higher-order functions.
- **R-EFF-4, R-EFF-5** capabilities and one-shot handlers (E0304, E0305): no handlers.
- **R-EFF-6, R-EFF-7** scopes (E0306, E0307): no scope; spawn needs only `Spawn`; handles are not scope-indexed.
- **R-EFF-8, R-EFF-9** clock sources and `Instant` (E0308, E0309): no such types.
- **R-RES-6** non-exhaustive foreign enums (E0506): not implemented; the subset has no foreign enums (`match` exists, round 25).
- **R-RVR-2..4** (E1102..E1104): one shard, no `spawn_on`, no `blocking` region.
- **R-TRT-1..7** (E0601..E0607): no traits; `impl` is only `Error` and `Convert`.
- **R-TGT-1, R-TGT-2** (E0901, E0902): no target attribute.
- **R-DER-1..6** (E1001..E1006): no derivation, no wire types, no schema versions.
- **R-META-1** (E0707): no attribute schemas.

## Scheduler and runtime: where the prototype departs from the design

- **Stackless, not a state-machine compiler.** A riverflow is a `Task` with a heap `Vec` of frames. The frames
  keep every binding in scope at a suspend point, not only the live ones (no liveness analysis).
- **Moves at run time (finding 47, fixed in round 19, DECISIONS.md 19.12).** A moved resource leaves its binding,
  so a cancelled sender does not unwind it. Still open: a resource left in a channel buffer at exit is unwound by
  nobody (finding 65).
- **Cancellation checkpoints (finding 46).** Function entry and resumption after a suspend. The subset has no
  loops, so there is no loop checkpoint. A riverflow cancelled while it runs is stopped at its next call or
  suspend.
- **One shard.** No shard concept and no cross-shard communication.
- **Structured end.** When `main` returns, unfinished riverflows are reported as `abandoned at exit`.
- **Deadlock.** Every unfinished riverflow blocked halts the run with an error. Detection is correct for this
  model; it is not a general liveness analysis.
- **Preemption.** None. Only `send`, `recv`, `yield`, `join` and `race` switch riverflows. A riverflow that
  loops without suspending would hang the run; loops are not in the subset.
- **Fairness.** Round-robin by id; no priorities, no timers.
- **Errors inside riverflows.** A runtime error in a riverflow other than `main` ends that riverflow only: it unwinds as if cancelled and a join of it fails (DECISIONS 117.284). There is no supervision or restart. What the failure jumps over is not freed or unwound: a plain function's C frame and the step function's own C locals (a Bytes moved into an argument, an arena and its buffers; a bounded number of blocks per failure, 117.284 F7).
- **Join of a cancelled riverflow** halts the run with an error (finding 44).
- **Arena values** are copies: a cycle through arena cells (Order and OrderItem) is accepted by the checker but has
  no run-time identity. The budget (round 107) is charged in both engines, and the C backend frees its arena's
  Bytes buffers at block exit; the interpreter has no memory to free (finding 60, updated). R-REG-3 is checked for an
  `arena` parameter named in the signature only.

## Other items not covered by the brief

- Standard library, I/O, files, sockets (beyond the `net_call` stub), time sources.
- Tooling: no formatter, no LSP, no package manager, no build integration beyond cargo.
- Diagnostics: no source spans, no column numbers. Every diagnostic ends with `at line N`.
- Benchmarks and performance: none. No speed claim is made.
- The shared bit (R-SND-2, docs/design/VALUE_LAYOUT.md L2): a spawn capture of a counted value is checked by the static
  rules (E0401, E0403) but sets no shared bit, because values have no counts at run time (finding 55).

## Coverage

Rule ids in docs/spec/CORE_CALCULUS.md: 82 (80 after round 17, plus R-REG-5 and R-DER-7 from round 19). A rule is tested when
its row in the "Coverage table (rounds 17 and 19)" of RULE_FINDINGS.md says `tested`, and both named tests exist as
`fn NAME(` in `src/*.rs`. Result after round 19:

**Coverage: 43 / 82 rule ids tested.** (Tests: 222 unit tests and 4 integration tests in round 24.) Check it from the prototype directory with:

```
python3 -c "import re,glob;r=open('RULE_FINDINGS.md').read();r=r[r.index('## Coverage table (rounds 17 and 19)'):r.index('## Totals')];s=''.join(open(f).read() for f in glob.glob('src/*.rs'));f=set(re.findall(r'fn (\w+)\(',s));print(sum(1 for l in r.splitlines() if '| tested |' in l and all(c.strip() in f for c in l.split('|')[3:5] if c.strip() and ' ' not in c.strip())))"
```

The 39 rule ids not tested: 11 skipped with reasons above (R-SND-4, R-CHN-5, R-SCP-3, R-SCP-4, R-CAN-3, R-CAN-4, R-VIS-1,
R-VIS-3, R-VIS-4, R-VIS-5, R-VIS-6), and the other 28 not implemented (listed in the table).

## Round 25 (DECISIONS.md 25.3)

Added: `var` and `x = e;` (plain names only), `while cond { }`, `break;`, `match` on enums and Result with
exhaustiveness and unreachable-arm checks. Restrictions, each with its code (docs/spec/CORE_CALCULUS.md section 14b):
- A `var` holds only plain values: not a resource, channel or channel end, join handle, unique, borrow or Cell
  (E0111). Finding 78.
- A `match` scrutinee is plain, so a match never moves a resource (E0115). Finding 79.
- A `while` body is checked once: a binding from before the loop moved in the body is E0114, even when the body
  always breaks (finding 80).
- `break` is a statement; it cannot be an arm body (finding 82).

## Round 26 (DECISIONS.md 25.3, Bytes)

Added the `Bytes` type and the builtins of docs/spec/CORE_CALCULUS.md section 14c (R-BYT-1 to R-BYT-6): `bytes_new`,
`bytes_from_str`, `bytes_len`, `bytes_get`, `bytes_set`, `bytes_copy`, `bytes_get_i16/i32/i64`,
`bytes_put_i16/i32/i64`, `bytes_eq` and `crc32c`, in the checker, the interpreter and the C backend. Restrictions:
- Mutation only through a `unique` parameter (E0113, finding 88). A `let` buffer, a `borrow` and a `var` are refused.
- Not Loggable (E0406, finding 89). Send and moved through channels (E0102 after a send).
- Size limit 2^24 bytes; a bad offset, range or size stops the program with exit status 1 (E1410, finding 90).
- Not lowered: none. `==` on two whole Bytes values is accepted and compares contents in both engines, but the calculus does not state it (finding 95).
Tests: `interp::bytes_tests` (10 unit tests) and tests/programs/bytes_1 to bytes_10 (differential; the five
run-time cases compare stdout and exit status with the C build).

## Round 21 deferrals
- Arena values are copies (finding 60, 21.2). Round 107 gave the arena a budget and a C-side free (see Round 107 below).
- `decode` checks classified fields only through the manifest list `classified_fields` (lane 342, finding 64, 21.6): a package without the key, the default package and a misspelled name have no registry (docs/spec/STD_CLASSIFIED.md section 2).
- Values left in a channel buffer at scope end are not dropped or unwound (finding 65, 21.7).

## C backend (cgen.rs)

`caiman-proto --emit-c <file.cm> [-o out.c]` emits one C99 file: a runtime that mirrors `src/interp.rs`
(scheduler, channels with the four policies, cancel, race, join, yield, the unseeded simulated disk, resources and
their unwinding with deadlines, arenas, cells, decoding, the trace texts), the program's types and its functions.
Suspending, cancelling, recursive and spawned functions are explicit state machines with heap frames (freed on
return); the rest are plain C. Differential test: `tests/diff_c.rs` (gcc `-O0 -fsanitize=undefined,address -Wall
-Werror`, `detect_leaks=1`). Anything else fails with `cgen: unsupported: <feature> at line N`. Covered,
unsupported and diverging counts are printed by the test. Round 24: 78 covered, 0 unsupported, 0 diverging, 1
skipped (`examples/undeclared_net.cm`, rejected by the front end). `COVERED_MIN` is 78.
Round 25: 94 covered, 0 unsupported, 0 diverging, 1 skipped; `COVERED_MIN` is 94. Lowered: `var`, `x = e;`,
`while` (loop labels; a state machine's `break` releases the slots pushed since the loop began), `break`, and
`match` on enums and Result (one tag test per arm). `Sender` and `Receiver` as types lower to the channel type
(lane 248; before it `cgen: unsupported: type Sender`, finding 86).
Round 26: 104 covered, 0 unsupported, 0 diverging, 1 skipped; `COVERED_MIN` is 104. Lowered: the Bytes type and its
builtins, as `rt_bytes` (a pointer and a length) over `rt_alloc` blocks; the owner frees most of them early (round 35, see below), the rest at exit.

Lowered in round 24 (DECISIONS.md 22.2, 22.5, 23.2, 23.3):
- **Fixed-width integers** `Int8`..`UInt64`: every operation carries the type the checker resolved (`IntTy`, on the
  AST node); a result outside the type's range is `integer overflow` (division: `division by zero or overflow`), in
  both engines. `UInt64` values above the `Int` range are exact (the interpreter stores integers as `i128`).
- **Resources** (`resource type`, `close`, `on_unwind`, `deadline N`): a resource value carries a serial; a move
  empties its binding; a cancelled riverflow unwinds the resource bindings of its state-machine frames, innermost
  first, each value once (by serial). The deadline counts the operations of the unwind (and of the functions it
  calls) as the interpreter does: one per operation, an operation with no budget left abandons the unwind (also
  when the budget runs out exactly at the end of the unwind). Operations are counted by `rt_tick` in the functions
  reachable from an `on_unwind`; other functions are not counted. An abandonment in a plain function is a
  `longjmp` to the scheduler step.
- **Arenas** (`arena a { }`, `T.new_in`, the `arena` type): values are copies, as in the interpreter (finding 60). The budget
  and the free of Bytes buffers at block exit are round 107 (below).
- **`Cell[T]`**: a struct field that starts empty; `set` stores a copy, `get` reads it, equality and display match.
  The cell's content is a pointer to an immutable copy, so a struct can refer to itself through a cell.
- **`decode[T]`** and **`raw_input`**: the same `name=value;` stand-in format, the first pair of each name, the
  same `Missing` and `Malformed` errors (`Int` parses as Rust's `i64::from_str`). A fixed-width integer field
  (`Int8`..`UInt64`) parses the text as an integer and must lie in its width, else `Malformed` (DECISIONS.md 24.2).

Not lowered (each fails with `cgen: unsupported`):
- **Seeded simulator, the knobs** (`--loss`, `--max-delay`, `--max-skew`, `--torn`, the simulated disk, `trace-hash`). A
  compiled program takes `CAIMAN_SEED=N` (lane 077) and ports the pick, the message delay (0 to 2 ticks), the clock skew and
  the virtual clocks with the default knobs; the rest is interpreter only (a seeded compiled program that calls `disk_write`
  or `disk_sync` stops with a runtime error; the C program prints no `trace-hash` line).
- **Recursive types by value.** A struct that contains itself other than through a `Cell` is refused as a recursive
  type when a function uses it.

Known differences that the differential test cannot see or that the backend does not match:
- **Reading a `Cell` that was never set** is a run-time error in both engines: `Cell read before it is set`, exit 1
  (DECISIONS.md 24.1). The interpreter marks an unset field as `Value::Unset`, distinct from `()`.
- **Bytes buffers are freed early when their owner is known (round 35, DECISIONS.md 35.4; round 41, M1); other values
  are freed at exit.** The C backend frees a `Bytes` buffer at the end of the block that owns it, when a `break` leaves a
  loop whose body owns it, and on every return from the function (`return`, the implicit return, a failed `?` that leaves
  the function). Owned: a `let` or `var` of type `Bytes`, a plain `Bytes` parameter (not `unique` or `borrow`), a
  `Bytes` field destructured from a consumed owner, and a `Bytes` temporary passed to a `borrow` parameter of a user
  function (freed after the call). A name is treated as moved if it appears in a value position anywhere in its
  function (`moved_names` in cgen.rs: passed to a plain parameter, sent, stored in a struct or variant, returned,
  bound by `let`, used as a match scrutinee); a moved name is never freed by the giver, so a buffer has one owner.
  Round 41 adds two cases: a `var` that is reassigned frees its old value (the new value is read into a temporary
  first), and a `Bytes` temporary built by a call and passed to a Bytes builtin (`bytes_eq`, `crc32c`, ...) is freed
  after the call (no Bytes builtin keeps or returns a Bytes argument). Lane 133 (DECISIONS 114.133) frees a Bytes held in a field of a unique struct when the struct's owner dies and a Bytes channel message that
  is dropped (`discard recv(c)`). Still freed at exit: a buffer put into a channel
  message, a struct or enum field, or a `Result` payload, unless its new owner is one of the owned forms above (a
  destructured field, a plain parameter, a `let` of the result of `?`, or a `let` of `take_data(r)` in broker.cm); a
  `Result` payload bound by a pattern; buffers of a riverflow that is abandoned or unwound; and temporaries that are
  not call results (not measured). Strings, struct and enum values, channel buffers, `Cell` contents and task records
  are still freed at exit; `Cell` contents are copied to fresh memory on each `set`. Frames are freed on return, as
  before. The tests that check this are the differential corpus under ASan and LeakSanitizer (`tests/diff_c.rs`,
  `tests/host_c.rs`) and the broker's K and D tests; the corpus does not cover every shape above.
- **CRC-32C (round 75, DECISIONS 75.3).** `crc32c` uses the SSE4.2 `crc32` instruction when the CPU has it (selected at
  startup; x86-64 little-endian builds only) and the table otherwise; `CAIMAN_CRC=table` forces the table. The values are
  the same; `prototype/tests/crc_runtime.rs` checks both paths.
- **Trace off and stats (round 41, M1; DECISIONS.md D1 and 38.2).** With `CAIMAN_TRACE=off` no trace line is built: no
  allocation and no formatting. `print` and `log` still evaluate their arguments, in order, and format nothing. Each
  trace site is one branch on `rt_trace_mode`, a single global word: there is one shard, so there is no per-shard
  word yet. A built trace line is freed after it is written. `CAIMAN_STATS=1` prints one line on stderr,
  `stats: allocs=N frees=N live=N bytes_new=N peak_live_bytes=N bytes_copied=N`, at normal exit and on SIGTERM.
  `bytes_copied` (DECISIONS 52.3, round 75) counts the bytes moved by `bytes_copy`, by `bytes_from_str`, by `Str`
  concatenation, and by host reads and writes (files and sockets); it is a copy count, not a timing. `allocs` and `frees`
  count every block: `rt_alloc`, `rt_bytes_new` and state-machine frames (so frames are in `allocs`); `live` is their
  difference when the line is printed; `bytes_new` counts `rt_bytes_new` calls. The counts are totals, not per kind;
  per-kind figures come from scratch-only instrumentation of the emitted C and are not kept in the repository.
- **Coverage of the differential test is the corpus**: `tests/programs/` (the rule-test programs the interpreter
  runs, `cgen_*.cm` written for this backend, the fixed-width, decode and cell programs, and the `cgen_dl_*.cm`
  deadline programs) and `examples/`. Programs outside it are not compared. Beyond the corpus, the deadline shapes
  were swept over deadlines 0 to 29 (two shapes), 30 to 43 (one shape) and 0 to 15 (two shapes, one blocking on a
  full channel, one with a `try` block): the outputs matched in every case.

## Round 22 deferrals
- Range checks for `Int8`..`UInt64` arithmetic (finding 70, 22.2): enforced in both engines since round 24.
- Plain recursion lowered to heap frames (22.3) and exit-only freeing (22.4) are implemented in cgen.rs and are not a memory model.

## Round 27 (DECISIONS.md 27.1 to 27.5, 25.4)

Part A: a `var` may hold a Bytes buffer (27.1, R-VAR-1): `bytes_set`, `bytes_put_*`, `bytes_copy` take a `var` or a
`unique` parameter (R-BYT-1). The size limit is 2^28 bytes in both engines (27.3); a failed allocation is a run-time
error. `==` on two Bytes compares contents (27.4, R-BYT-2). A `match` on a Bytes value is still E0115.

Part B: host I/O (R-IO-1 to R-IO-7, docs/spec/CORE_CALCULUS.md 14d).
- Built in: `IoError` (field-less, one value `IoError::Failed`, code `"io"`), and the resources `File`, `Conn` and
  `Listener` (unique, closed by `close()`, which returns `Result[IoError, Unit]`; unwinding closes the descriptor). A
  program that declares one of these names is E0116.
- Builtins: `file_open_read`, `file_create`, `file_open_append`, `file_open` (alias, round 67), `file_append`, `file_sync`,
  `file_read_at`, `file_size`, `file_truncate` (Disk);
  `tcp_listen` and `tcp_listen_at` (Net); `tcp_accept`, `tcp_read`, `tcp_write`, `tcp_sendfile`, `tcp_connect`, `tcp_connect_to` (Net and Suspend);
  `stdin_read` (Disk and Suspend; lane 303: C backend only, descriptor 0 is polled and never made non-blocking);
  `arg(i)` and `exit(code)` (pure). `tcp_connect` is not in the brief; it is needed for a client in the same program
  (finding 97).
- Interpreter (`src/interp.rs`, `HostSim`): files are in memory and last for the run; a socket call returns
  `Err(IoError::Failed)` and one trace line `... host I/O needs the C backend`. `arg` reads the arguments after the
  program file (`caiman-proto file.cm a b`). `exit(code)` ends the run with that status (the process exits with the
  low eight bits).
- C backend (`src/cgen.rs`, runtime): real files (`open`, `pread`, `pwrite`, `fsync`, `ftruncate`) and loopback sockets
  on 127.0.0.1 (SO_REUSEADDR, backlog 128), all non-blocking; `tcp_listen_at` and `tcp_connect_to` take a dotted-quad IPv4 host (lane 303). A call that would block suspends its riverflow (the
  state-machine lowering of `recv`). When no riverflow can run, the scheduler waits with `poll(2)` on the descriptors
  of the waiting riverflows, with no timeout. A wake-up and a host I/O call are not traced (finding 99).
- `caiman-proto --run-c <file.cm> [args...]` emits C, compiles it with `cc -O2` into `scratch/run_c/` at the repository
  root, runs it with the arguments, and passes stdout, stderr and the exit status through.
- `tcp_write` makes one send and returns how many bytes it sent, which may be fewer than `n`; the caller loops.
- `tcp_sendfile(c, f, off, n)` (lane 012) makes one `sendfile(2)` of up to `n` bytes of file `f` from `off` to `c` and
  returns the count (0 only past the end of the file; the caller treats that as an error); no byte passes through a
  buffer of the program. Where `sendfile` is not supported for the pair (EINVAL, ENOSYS, EOPNOTSUPP) the C runtime
  reads up to 64 KiB with `pread` and sends it (same result, same contract). The interpreter has no sockets: `Err`.
- The scheduler waits with `epoll` instead of `poll(2)` when the environment variable `CAIMAN_EPOLL=1` is set at run
  time (lane 012): level-triggered, a descriptor below 4096 registered once for the direction first waited on and
  until closed; a waiting descriptor at or above 4096 keeps the scheduler on `poll(2)`. Wake-up order follows the
  events, not task ids, so a trace of a socket program can differ between the two (host I/O waits are not traced).
- `IoError`'s code `"io"` and `retryable` flag are not stored: nothing reads an error's code at run time, as for `Full` and
  `DecodeError`.
- Not done: no deadline on a socket wait (finding 101, built by lane 135 as `net_deadline`); no IPv6, no name lookup (a host must be a dotted-quad), no UDP, no sockets in the interpreter,
  no simulated network for host I/O in the seeded simulator; `file_open` does not lock the file; `IoError` has no detail
  (finding 98); no `Bytes` for `file_size`; the interpreter has no restart (its files start empty each run).
- Tests: `interp::host_tests` (6), the rule tests `io_*` (15), `tests/host_c.rs` (7 integration tests: files and restart,
  loopback echo with two clients, non-blocking wait, cancellation with an open file, arguments and exit, error values,
  `--run-c`). The programs are in `tests/host/`. Each C test is compiled with `gcc -O0 -fsanitize=undefined,address -Wall
  -Werror` and run under `timeout 60`. The differential test covers 106 programs; `COVERED_MIN` is 106.

## Round 107 (arena memory budget, DECISIONS.md 46.3(a))
- **Done:** `arena a budget N { }` (R-REG-6, E0206 for a non-constant or negative N); the size table of docs/design/VALUE_LAYOUT.md
  L12 (`prototype/src/layout.rs`, one table for both engines); the run-time error `arena budget exceeded (budget B bytes,
  used U, attempted S bytes)` at the crossing allocation (R-REG-8); `bytes_new_in(a, n)` with its escape rule (R-REG-9,
  E0202, also for a store into an outer `var`, which was not checked before); the C backend frees an arena's buffers and
  its own block at block exit on return, `break` and block end (`rt_arena_free`, `arena:` entries on the owned stack).
- **Lint:** an unbudgeted `arena a { }` is allowed and gets a `note:` line (R-REG-6).
- **Not done:** channel buffers are not counted against a budget (out of scope). Cancellation does not free an arena in
  the C backend: a riverflow that unwinds skips the block's exit (read from cgen.rs; no test; the Bytes buffers have the same gap). A struct's
  charge comes from the table, not from the C layout. Enum payloads count Str and Bytes at their header only.
- **Not measured:** how close the size table is to a real footprint (finding 114). No benchmark was run.

## Round 67 (DECISIONS.md 67.1 to 67.3, operators, `for`, conversions, file openers)
- **Done, both engines (interpreter and C backend, with the same answers):** `%`; `<=`, `>=`; `&&` and `||` (short-circuit,
  Bool); `!`; `&`, `|`, `^` and `~` on one integer type; `<<` and `>>` (count range-checked, `shift out of range`; `>>`
  arithmetic for signed and logical for unsigned; `<<` wraps to the width, documented); C precedence (`binary_at` and
  `level_op` in parser.rs); the same precedence in constant folding (`/`, `%` and the bit operators fold; shifts and `~` do
  not, since their width is unknown before checking); `for i in a..b` (bounds read once, `i` immutable) and `continue`
  (both loops and state machines); `parse_int` (`ConvertError` with Range, Format, Short), `int_str`,
  `bytes_put_text_int` (returns the new offset); `file_open_read` (fails when missing), `file_create` (empties),
  `file_open_append` (creates, keeps), `file_open` (alias of append, a `note:` line); the `help: declare the parameter as
  borrow` line for a Bytes passed to a by-value helper parameter.
- **How `for` is lowered:** the parser turns it into a `while` with two hidden `var`s (names `for#idx<N>` and `for#hi<N>`,
  which no program can write); the index moves on before the body, so `continue` only jumps to the test.
- **Shadowing:** a program's own `parse_int` or `int_str` replaces the builtin (the broker defines `parse_int(Str): Int`).
- **C backend:** `&&` and `||` are `if` blocks, so the right side is not evaluated eagerly; shifts go through `uint64_t`
  after a count check; `~` converts back to the width (implementation-defined for out-of-range unsigned values, defined by
  gcc; not undefined behaviour). `>>` of a negative signed value uses the compiler's arithmetic shift (implementation-defined
  in C, not undefined; gcc and clang do it).
- **Not done:** `for x in v` (33.7); a read-only mode for `file_open_read` (done in round 70); the interpreter has no real disk, so `file_open_read` of a file that exists on the host fails in the
  interpreter (its files start empty each run); a `Bytes` view type (finding 7 of bench/kernels/FINDINGS.md); `str_bytes`
  (not asked); channel and scope builtins are unchanged; `on_unwind` deadline tick counts for the new operators and the desugared
  `for` are approximate (one tick per operation in both engines, not checked against each other); no test exercises that.
- **Calculus:** R-OPS-1 to R-OPS-4, R-LOP-4, R-CNV-1 and R-CNV-2, R-BYT-9 added (docs/spec/CORE_CALCULUS.md 14e); R-IO-1 changed;
  E1411 added; E0116 covers `ConvertError`. The calculus and docs/spec/CONCEPTS.md total is over the 9,000-word cap (see
  RULE_FINDINGS.md finding 123).
- **Tests:** `interp::op_tests` (9 unit tests); rule tests `ops_*`, `lop_4_*`, `cnv_*`, `bytes_9_*`, `own_2_help_*` and
  `io_1_*` (23); host test `file_create_empties_append_keeps_and_read_needs_the_file` (tests/host/create_open.cm); 17 new
  differential programs (`ops_1` to `ops_10`, `for_1` to `for_3`, `conv_1`, `bytes_13`, `bytes_14`, `io_1`), all equal to
  the interpreter under ASan and UBSan. `COVERED_MIN` is 130 (of 131; the one not run is rejected by the front end).

## Round 70 (DECISIONS.md 70.5, 70.9, 70.13, operators pass fixes)
- **Done, both engines:** operator precedence is Rust's (R-OPS-5): `* / %` > `+ -` > `<< >>` > `&` > `^` > `|` > comparisons (non-associative) > `&&` > `||`, with unary `! ~ -` tightest. `a < b < c` is a parse error with a `help:` line. Constant folding follows the parser; the interpreter and the C backend agree (`ops_1_ok_precedence`, `ops_11_ok_rust_order`).
- **Done:** `file_open_read` opens read-only (`O_RDONLY`; the interpreter keeps a set of such handles). `file_append` and `file_truncate` on it return `Err(IoError)` and write nothing, in both engines.
- **Done:** a program's own function named like a builtin is the one called (in the checker, the effect walk, the interpreter and the C backend), and the checker adds `note: <name> shadows a built-in`. Before round 70 only `parse_int` and `int_str` were shadowable. `decode` is not a builtin call (it is a parser form with `[`), so a user `decode` is not shadowing.
- **Done:** the error-code table moved to `docs/spec/ERROR_CODES.md` (97 codes, unchanged); `prototype/tools/trace_matrix.py` reads it from there.
- **Not done:** a shadowing user function does not get the idempotency marker of the builtin it shadows (`builtin_marker` is by name); a user function named `send` inside an idempotent body is still flagged. No program in the repository does this.
- **Tests:** unit tests 357 (6 parser precedence tests, `interp::host_tests::file_open_read_refuses_writes_and_keeps_the_file`, 4 rule tests `ops_5_*` and `lint_shadow_*`); host test `file_open_read_refuses_every_write` (`tests/host/create_open.cm`, step `read_write`); differential programs +2 (`ops_11_ok_rust_order`, `lint_1_ok_user_fn_shadows_builtins`), all equal under ASan and UBSan. `ops_1_ok_precedence` was rewritten: its `3 < 4 == true` is now a chained comparison, so it is written `(3 < 4) == true`.


## Round 83 (broker leak, Fetch plan, runtime syscalls and allocator; broker/FINDINGS.md F10, F22, F24 to F26)
- **Done:** a `unique Bytes` parameter is owned by its function (cgen.rs `gen_fn`); before, a buffer moved into one was
  never freed. Test: `diff_c.rs` `unique_bytes_parameter_is_freed_by_the_callee`.
- **Done:** file append is `write(2)` on an `O_APPEND` handle (`rt_file_open`, `rt_file_create`); no `lseek` per
  append. The read-only guard is the kernel's (`EBADF` on `O_RDONLY`); an empty append still checks the flag.
- **Done:** a read waits for readability first after a short read or after a write on the same descriptor (cgen.rs
  `rt_short_fd`), so no `EAGAIN` read is made. Safe by construction (a wait returns at once when data is there).
  The rule assumes a request/response peer; a pipelining peer gets one extra wait per reply, not a wrong answer.
- **Done:** size-class free list (cgen.rs `rt_blk_get`, `rt_blk_release`): blocks up to 64 KiB per power-of-two class,
  at most 256 kept per class, all freed at exit. Off under AddressSanitizer (`__SANITIZE_ADDRESS__`), so the sanitizer
  tests do not exercise it; `prototype/tests/pool_runtime.rs` runs it without sanitizers. The pool changes the
  cost of allocation, not the `allocs` count. Its time effect is not measured (no timing claims on this host).
- **Done:** `bytes_zeroed` in `CAIMAN_STATS` (the requested size of every block and frame; the field follows
  `bytes_copied`).
- **Not done:** a flow-sensitive free for a name moved on some paths only (FINDINGS F25: clear a moved-from Bytes place,
  free every owned binding at scope exit). The broker avoids the pattern in source instead.
- **Not done:** a read-ahead buffer per connection (one read for header and body), which would take a Produce from 5.0
  to about 3 to 4 syscalls; it needs the handlers to take a message length (FINDINGS F24b).
- **Not done:** a grow-only per-connection read buffer and a per-connection write buffer; the handlers take the
  whole buffer as the message, so a reused buffer must have the request's size (FINDINGS F24b).
- **Leak test bound:** `prototype/tests/leak_broker.rs` allows 10 percent of the 500-request peak plus 64 bytes per
  extra request and 4 KiB. The sparse index keeps one 16-byte entry per batch and its doubling copy holds two buffers
  for a moment, which measured about 35 bytes per request. A leak of 11 KB per request is far above the allowance.
