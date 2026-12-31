# Design pattern detection in the compiler: analysis

Status: current
Area: design
Covers: design pattern detection, pattern map, advisor

Labels: every claim is marked documented (a decision or spec says so), reported (a source says so, not re-read), or inferred (my reading). Sources are primary (code, specs, tool docs, papers), secondary (summaries, search snippets) or opinion. Nothing was built or run. The 64 rows were analysed by seven family analysts whose value scores are not calibrated against each other. The machine-readable map is `docs/design/pattern_map.draft.json` (draft, one object per pattern).

## Question and verdict

Can the compiler detect design patterns (and the residue ported or AI-written code leaves) deterministically, and at which level and tier? Verdict [inferred]: only partly. Detection of a declared or structurally crisp shape works; recovering design intent does not, and the literature agrees (an independent replication found mostly 0 percent precision cells and tool agreement of at most 0.18 Gwet AC1 [primary, reported: Moreira et al. 2022]). The practical route is (1) a pattern map for all 64 rows that an agent reads before writing code, (2) conformance checks over declared roles and effects, and (3) a small opt-in advisor of hints on the parsed AST with declared types, admitted one detector at a time through a pre-registered precision bar. Of 64 patterns, 20 are estimated high precision, but only 7 of those run on main today and need a new detector; the rest are already enforced, native, or wait for manifest keys or lane 035. All precision figures are analyst estimates, not measurements.

## What each compiler level offers today

All rows [primary, read in code] unless marked.

| Level | Has | Missing |
|---|---|---|
| AST (parser.rs) | Program with 8 item lists; 12 statement kinds, 24 expression kinds, 4 pattern kinds, 18 operators; `for` already desugared to `while`; literal-arm `match` and `is` lowered later. | Line numbers only (no column, span or NodeId); first parse error stops; no comments; no visitor API (each pass hand-writes recursion). Spans and NodeId (COMPILER_ARCH A1) are planned [documented, secondary]. |
| Checker facts (checker.rs, types.rs) | Per-function direct effects, user call edges (spawn is not an edge), inferred effects for private functions; ownership, mode, resource and arena checks. | Typing and ownership results are private and discarded; no per-expression type table (A3 FnFacts not built); no warning channel, everything is an error string. |
| Typed declarations | Structs with unique/resource flags, enums with payloads, statics, Error and Convert impls; mir_hir Ctx has class_of and field lookups. | No traits, sealed types, generics or impl registry ("trait" appears 0 times in types.rs); the trait design (lane 035) is documented, not built on main. |
| MIR / CFG | Locals with Class, blocks, 7 terminators, explicit Move and Drop, suspend kinds, a verifier with bitset dataflow. | No loop detection, liveness or dominators; Class is Unknown where the mini-typer fails; lowering is a skeleton; MIR is a side branch, cgen still consumes the AST (DECISIONS 84). |
| Call graph | Three partial private graphs (checker, FnFacts.callees, allocs/cgen). | No shared graph, SCC, roots or reachability; tailcall.rs does not exist (lane 065 is text only). |
| Effects and ownership | Declared vs inferred effects, Class plus Move/Drop, RangeFact (only read by --mir-stats). | No escape, alias, liveness or move-site facts exported. |
| Diagnostics and lint config | `error[Exxxx]` strings split into Diag by diag.rs; `--diagnostics=json` schema 1; warnings W15xx and W16xx printed as plain text by package_gate; caiman-lint.toml and `// allow:` for the seven size rules only. | JSON severity is always error and (inferred, untested) omits package warnings; no structured edit; no generic lint level table. A new detector needs a code, a pass location, a level key, an allow name and a ratchet bump with a decision id. |

Not verified: docs/design/ARCHITECTURE.md was only outlined; the lane docs for planned work were not checked for later builds; variant counts were done by hand.

## Technique review: the Gemini note claims against evidence

| Technique | Note's claim | Verdict | Evidence and what tools do instead |
|---|---|---|---|
| MIR / CFG / dataflow as substrate | Closes the semantic gap, deterministic, "like Rust". | Partly | Any fixed algorithm over a fixed IR is deterministic, but that says nothing about intent. Clippy runs most lints on typed HIR; only a few (redundant_clone) use MIR and are conservative [documented, primary: Clippy book]. CodeQL stores AST, CFG and data flow in one database [documented, primary]. Most GoF patterns are declaration-level facts. Caiman keeps ownership checking on HIR and rejected a Rust-style MIR borrow checker (DECISIONS 41.2) [documented]. |
| Graph / subgraph isomorphism | Identifies patterns regardless of syntax. | Overstated | Subgraph isomorphism is NP-complete in general [documented, secondary]; code patterns are small and typed, so matching is a conjunctive query, polynomial for a fixed pattern (inferred). Production tools use labelled queries: CodeQL (Datalog), jQAssistant (Cypher), ArchUnit, Semgrep. Exact matching misses variants, which is why Tsantalis et al. used similarity scoring [documented, primary]. |
| Abstract interpretation | Same claim. | Partly | Needs a domain and transfer functions per property; sound analyses over-approximate; Infer's Pulse reports only errors that hold on all inputs [documented, primary]. Real tools target null, memory, races, leaks. Useful for Caiman as a fact producer, not a recogniser (inferred). |
| Refinement types | Same claim. | Unsupported | They verify written predicates (Flux, PLDI 2023 [reported, primary: abstract]). No source found using them for pattern detection. Types can enforce a declared pattern, a different product from detection. |
| Deterministic syntax-independent GoF detection overall | Level 4 closes the gap. | Overstated | Structural parts are cheap, intent is not. Only 4 of 42 published tools could be run; most precision cells were 0 percent; self-evaluations (Tsantalis 2006, DPD_F ML at over 80 percent on its own corpus) are not independent [reported, primary]. Working practice is declared conformance (ArchUnit, jQAssistant) and typed idiom lints. |
| "Like Rust" | Rust compilers detect patterns. | Unsupported | rustc and clippy detect idioms and API misuse, not GoF patterns; MIR serves borrow checking and Miri (inferred; absence of counter-evidence searched, not proven). |

Not verified: Cook 1971 and Babai citations (memory), DeMIMA figures, the numeric tables of the 2020 and 2026 reviews, SonarQube internals, MIRAI archive status.

## Taxonomy

| Class | Rows | Estimated precision (inferred) | Reading |
|---|---|---|---|
| declaration-signature | 34 | 16 high, 16 medium, 2 low | Types, effects, manifest facts and one function body shape. Where the literature finds detection works. |
| call-graph | 8 | 1 high, 4 medium, 3 low | No shared call graph; the high row (P55) reuses the package graph and baseline. |
| dataflow-ownership | 7 | 2 high, 3 medium, 2 low | Both high rows are rules that already exist (P26, P37). Ownership results are discarded by types.rs. |
| behavioural-protocol | 7 | 1 high, 1 medium, 5 low | P64 is high because enum plus exhaustive match makes the transition table declarative. |
| intent-only | 8 | 4 low, 4 unknown | P07, P22, P32, P34, P45, P51, P54, P62: map rows only. |

By level: 20 AST, 14 checker-facts, 14 multi, 2 call-graph, 4 MIR-CFG, 10 none. By estimated precision: 20 high, 24 medium, 16 low, 4 unknown. No high row needs MIR.

## The 64 patterns

Columns: class abbreviated (decl-sig, dataflow, behav, intent; call-graph unchanged), precision is an analyst estimate, AI and port are 1-5 value opinions (not calibrated across families). The JSON file carries the full set of fields, including the fix hint and porting sources.

| id | name | class | level | signature | precision | suggestion | native form | AI | port |
|---|---|---|---|---|---|---|---|---|---|
| P01 | Abstract Factory | decl-sig | checker-facts | After lane 035: a trait whose methods only build other types and which has exactly one implementor. Today: parallel functions that each match the same enum and build different structs. | low | Trait with a single implementor used only through dyn; call the functions directly or use an enum. | Enum of families plus one function per product with an exhaustive match (E1407). Trait form needs lane 035. | 2 | 3 |
| P02 | Builder | decl-sig | AST | Two or more with_*/set_* functions taking and returning type B, plus one build(b) returning another type whose fields B covers. | medium | with_* functions only copy one field each before build; this is a Java/Rust builder. | Options struct plus build(o): Result[E,T]. opaque is only proposed, so invariants are kept by not exposing the type. | 4 | 4 |
| P03 | Factory Method | decl-sig | AST | Function whose whole body is a literal of its return type with every field taken from a parameter; no Result, no effects. | high | new_x only wraps the literal; Caiman has one way to build a struct. | Struct literal at the call site; a parametrised factory is an enum plus match. Polymorphic form cannot be written. | 3 | 3 |
| P04 | Prototype | decl-sig | AST | Literal of counted struct T whose every field is src.f of one binding of type T; copy helper with that body. | high | copy_order rebuilds Order unchanged; the original can be used directly. | Counted structs are immutable and shared, so no copy is needed. clone exists only on channel ends (E1401 otherwise). | 3 | 4 |
| P05 | Singleton | call-graph | call-graph | Zero-parameter function returning a resource or unique struct, called from two or more sites (checker call edges); name filter raises precision. | medium | get_db opens a new Db per call and has several callers; there is no global instance. | Resource created once in main and passed down; static mut is rejected (E0407); immutable statics exist. | 4 | 4 |
| P06 | Adapter | decl-sig | multi | Impl of a domain trait in the wrong package, domain depending on the impl package, or Net/Disk impl outside an adapter role. Only the dependency half runs today. | high | Domain package implements an I/O port; move the impl to an adapter package. | Package of translation functions behind exposes plus E1505 today; after lane 035 an impl of a non-sealed port trait in an adapter package. | 4 | 4 |
| P07 | Bridge | intent | none | No sound signature; a dyn field is ordinary composition. | low | No diagnostic; at most an advisor note on mirrored trait families. | Struct holding a dyn, bounded generic or function value; the language already collapses the pattern. | 1 | 2 |
| P08 | Composite | decl-sig | AST | Native form: enum whose payload refers to itself. Smell (needs 035): trait with same-package implementors and a List of dyn of it. | medium | Trait with all implementors local and a container holding List of dyn; a recursive enum is checked for exhaustiveness. | Recursive enum plus exhaustive match. | 2 | 4 |
| P09 | Decorator | call-graph | multi | Struct with an inner dyn field and an impl whose methods all forward to it. Needs the 035 impl registry; same shape as Proxy. | low | Advisor note only: wrapper forwards every method; declare added effects on the trait. | Wrapper struct implementing the same trait (035); std combinators for retry, timeout, breaker. | 2 | 3 |
| P10 | Facade | decl-sig | AST | Count of exposed items versus max_exposed (exists as W1501); fan-in and fan-out metrics W1502-W1505. | high | Package exposes more items than the limit. | exposes list in the package manifest; W1501 max_exposed already enforces size. | 3 | 3 |
| P11 | Flyweight | dataflow | MIR-CFG | Allocation of a loop-invariant constant value inside a MIR loop; needs back-edge detection MIR lacks, and Class can be Unknown. | low | Loop rebuilds the same constant struct each iteration. | Counted shared values plus arenas. | 2 | 2 |
| P12 | Proxy | decl-sig | checker-facts | Impl of T for a type holding a dyn T or client handle, with a larger effect set than the in-process implementor. | medium | Remote implementor makes every caller of the trait pay Net. | Wrapper with the same trait (035); the Net effect must sit on the trait (E0608). | 3 | 3 |
| P13 | Chain of Responsibility | decl-sig | multi | Self-referential struct with a next field plus a recursive handle that calls itself on that field. | low | Linked handler chain; write one match or an ordered call sequence. | Single match on the request or an ordered sequence of functions returning Option; List of function values needs closures. | 2 | 3 |
| P14 | Command | decl-sig | AST | Three or more structs each with one same-shaped execute function, wrapped one-to-one in an enum and forwarded by one match. | medium | Each command is a struct with one function plus a forwarding enum; put payload in the variant and body in the arm. | Enum of commands with payloads plus exhaustive match; Registry of function values is not built. | 3 | 3 |
| P15 | Interpreter | decl-sig | AST | Native form; report-only tag, nothing to flag. | high | None; native. | Recursive enum AST plus recursive exhaustive eval. No nested patterns, so rewrites use nested match. | 1 | 2 |
| P16 | Iterator | dataflow | multi | Hand-made has_next/next cursor struct, or user while i < len(xs) with i used only as xs[i]; needs a desugar-origin flag on While. | medium | Index loop only reads the element; write for x in xs. | for x in xs (desugared to while in the parser). Chains need closures. | 4 | 4 |
| P17 | Mediator | behav | multi | Channel mesh among spawned functions; needs channel identity flow MIR lacks. | low | Several riverflows talk directly; consider one owner. | One owner riverflow plus a request channel carrying an enum. | 2 | 2 |
| P18 | Memento | decl-sig | AST | Struct M mirroring S field for field plus save/restore functions that only copy; exclude unique and resource types. | medium | M mirrors S and save/restore only copy; the old value is already the snapshot. | Keep the old immutable value (let before = s); clone only for unique values. | 3 | 3 |
| P19 | Observer | behav | multi | List of channels with subscribe/unsubscribe/notify; the real check is removal on every path, which is per-element and not trackable today. | low | Subscriber list; make sure each channel is removed or closed. | Channel per subscriber owned by a scope; Registry of handlers is not built. | 2 | 3 |
| P20 | State | dataflow | multi | (a) var of Int or Str assigned and compared only with literals in 3+ places; (b) enum variants never constructed or never left. | medium | (a) Int/Str state: declare an enum. (b) Variant never produced. | enum State, enum Event, step with nested match (tuple match is not expressible). | 4 | 4 |
| P21 | Strategy | decl-sig | checker-facts | After 035: trait with exactly one implementor in the closed package world. | medium | Trait with one implementation selects nothing; call the function. | Enum of algorithms plus match, or a direct call; function values after closures. | 3 | 3 |
| P22 | Template Method | intent | none | None; residue is near-duplicate functions covered by the duplicate-block lint. | unknown | Via clone lint: functions identical but for one step. | Function with an enum parameter selecting the varying step; function values later. | 2 | 3 |
| P23 | Visitor | decl-sig | AST | (a) match on a user enum with a _ arm that hides new variants; (b) visit_* functions for every variant plus a forwarding match. | medium | (a) A _ arm hides new variants. (b) visit_* functions only receive the arms of one match. | Exhaustive match over an enum. | 4 | 3 |
| P24 | Reactor | decl-sig | AST | Platform gate: readiness symbols outside runtime/os/ (tools/check_platform.py, exists). | high | Readiness polling belongs to the runtime. | Runtime owns the event loop; user code is one riverflow per source. | 1 | 2 |
| P25 | Proactor | decl-sig | checker-facts | Needs function values: an I/O function taking a completion-callback parameter. | medium | I/O function takes a completion callback; return the Result instead. | Direct-style suspending I/O; io_uring is a later runtime detail, not a user form. | 2 | 3 |
| P26 | Active Object | dataflow | checker-facts | Existing Send rules; recognition shape for reports only. | high | Mutable state cannot be shared between riverflows; give it one owner. | Owner riverflow plus request channel of an enum. Shared mutable state does not type-check (E0401/E0403). | 3 | 4 |
| P27 | Monitor | behav | MIR-CFG | Every path from mx_lock reaches mx_unlock on the same local; unlock without lock; double lock. | medium | Lock not released on every path out of this function. | Owner riverflow state; a resource guard for the rare lock so E0107 checks release. | 4 | 4 |
| P28 | Pipes and Filters | call-graph | multi | Spawns linked by channel locals; per-item transform called by middle stages should have an empty effect set. Needs spawn edges. | medium | Middle-stage transform performs I/O; keep it pure. | Riverflows joined by bounded channels; no std stream module yet. | 2 | 3 |
| P29 | Worker Pool | call-graph | AST | Spawn inside a While driven by external input with no bound. | low | Loop spawns one riverflow per item with no limit. | Dispatcher with one channel per worker, or semaphore-bounded spawn. | 4 | 4 |
| P30 | Producer-Consumer | dataflow | checker-facts | discard send(ch, v) where ch comes from channel(n, Fail); needs binding of channel to policy. | medium | Send on a Fail channel is discarded, losing the value silently. | channel(n, policy) with mandatory policy (no Block default). | 3 | 4 |
| P31 | Actor | decl-sig | checker-facts | A _ arm in the match that dispatches received messages whose type is a user enum; silent when the type is not declared. | high | Message dispatch has a _ arm; a new variant would be ignored. | Owner loop (P26); std actor module not built. | 3 | 4 |
| P32 | Supervisor tree | intent | none | None reliable; scope check E0306/E0307 is documented but not in prototype/src. | unknown | Only once scopes exist: spawn from a scope. | Parent riverflow that joins children; scope and supervisor are not built. | 2 | 3 |
| P33 | Future / Promise | decl-sig | AST | spawn in statement or tail position (handle dropped) with callee returning Result; also spawn immediately followed by join. | high | Handle of a Result-returning riverflow is dropped; its error is lost. | spawn returning Handle, consumed by join (E1301); a must-use rule for Handle of Result is not built. | 4 | 4 |
| P34 | Read-Write Lock | intent | none | None recommended; a lock around immutable data heuristic also hits ordering locks. | low | Report only: this lock guards immutable values. | Immutable shared values plus an owner publishing snapshots. | 1 | 2 |
| P35 | Double-Checked Locking | decl-sig | AST | Already rejected by E0407. | high | Help text: compute once in main and pass down. | Does not exist: no mutable globals or lazy statics (E0407). | 1 | 2 |
| P36 | Repository | decl-sig | multi | Domain-role package with Net or Disk in any function's effect set, or depending on an adapter; report the call path. | high | Domain function performs I/O; move it behind a port in an adapter package. | Package split today; trait in domain with adapter impls after lane 035. | 4 | 5 |
| P37 | Unit of Work | dataflow | checker-facts | Existing resource rules (E0107); optional work-escape lint. | high | Transaction may reach the end without commit or rollback. | resource type with closes and on_unwind; commit and rollback take it by move. | 3 | 3 |
| P38 | CQRS | decl-sig | checker-facts | Functions matching query globs must have empty effects and no var parameter. | medium | Query matches the glob but performs I/O or mutates a var parameter. | pure globs on query names; add the no var parameter rule. | 3 | 3 |
| P39 | Saga | behav | none | Not detectable; precursor is P64 reachability. | low | State after a Net step has no transition for the failure event. | State machine plus outbox; std templates and durable are not built. | 3 | 3 |
| P40 | Outbox | call-graph | MIR-CFG | Disk-effect call followed on the success path by a Net-effect call (dual write). | low | Write then publish in one function; a failed send loses the event. | Single Disk write of state plus event and a relay riverflow; no std outbox. | 4 | 4 |
| P41 | Event Sourcing | decl-sig | checker-facts | Functions matching the pure glob must have empty effects and no var parameter; apply must not end in _. | high | apply reads the clock, or uses a _ arm over the event enum. | Event enum plus pure apply(s,e) with exhaustive match. | 4 | 4 |
| P42 | Aggregate | decl-sig | AST | Field types of each listed aggregate walked transitively; a field of another aggregate is reported. | high | Aggregate holds another aggregate by value. | Struct listed in aggregates; other aggregates by id. | 3 | 4 |
| P43 | Value Object | decl-sig | multi | (1) literal or field read of an opaque type outside its package; (2) smell: domain-named Int/Str parameters. | medium | Opaque type built by a struct literal, bypassing its validator. | Opaque type (not built) plus validating constructor returning Result. | 5 | 4 |
| P44 | DTO | decl-sig | checker-facts | Two structs with equal fields in one package plus a field-copy function. | medium | Dto and domain struct are identical and only copied inside one package. | Plain struct in a wire or adapter package, forced by E1505. | 3 | 4 |
| P45 | Specification | intent | AST | Name-based only: *Spec struct with one predicate plus and/or/not combinators. | low | Specification wraps one predicate. | Named Bool function; function value after closures. | 1 | 2 |
| P46 | Service Layer | call-graph | AST | Exposed functions whose body only forwards parameters unchanged to another package. | medium | Most exposed functions only forward; the layer adds no behaviour. | App-role package of orchestration functions; role key not built. | 3 | 4 |
| P47 | Anti-Corruption Layer | decl-sig | checker-facts | E1505 exists; new rule: shared may name only kernel = true packages. | high | Exposed signature mentions a foreign type. | Translation functions at the boundary; E1505 exists; shared only for kernel packages. | 3 | 5 |
| P48 | Gateway | decl-sig | checker-facts | Net in the effect set of a function in a package whose role is not adapter. | high | Domain function performs Net; move it to an adapter. | Adapter package of Net-effect functions; trait impl after lane 035. | 4 | 4 |
| P49 | Circuit Breaker | behav | none | Hand-rolled breaker (counter, clock, Net gate) is a shape guess; no v1 detector. | low | Looks like a hand-written breaker; use the std combinator. | Std resilience.breaker (documented, not built); interim enum state machine. | 2 | 3 |
| P50 | Retry with backoff | decl-sig | multi | While loop re-calling a Net or Disk function on its Err path, callee not idempotent. | medium | Loop retries a call, bypassing the idempotence check and backoff. | idempotent fn plus retry(f), E0405 and E0408; budget and backoff not built. | 5 | 4 |
| P51 | Bulkhead | intent | none | None; isolation is sizing. | unknown | No diagnostic; report channels per dependency. | Bounded channel and fixed riverflows per dependency; std bulkhead not built. | 1 | 2 |
| P52 | Backpressure | decl-sig | multi | (a) discard send on a Fail channel in the same function; (b) capacity literal above a configured bound. | medium | (a) Err(Full) discarded; (b) capacity above project bound. | channel(n, policy) with mandatory policy (implemented). | 3 | 4 |
| P53 | Idempotency Key | decl-sig | checker-facts | idempotent fn with zero or only unused parameters; needs the private used flag. | medium | Declared idempotent but takes no key. | idempotent fn op(key, ...) checked by E0408; std key store not built. | 4 | 3 |
| P54 | Sidecar | intent | none | None; co-deployed process. | unknown | No diagnostic. | Not a language concern; deployment shape. | 1 | 1 |
| P55 | Strangler | call-graph | multi | Count of packages and call sites depending on a legacy-marked package may only shrink (needs a marker key). | high | New dependency on the legacy package. | Legacy package behind an ACL plus the shrink-only fan-in baseline. | 2 | 5 |
| P56 | Rate Limiter | behav | none | Hand-rolled limiter is a shape guess; no v1 detector. | low | No v1 diagnostic; report Net entry points without admission control. | Std resilience.ratelimit (not built); bounded channel with Fail as interim. | 2 | 3 |
| P57 | Timeout | call-graph | call-graph | At each riverflow root, a Net-suspending callee with no deadline on the path; needs spawn edges and a deadline construct. | medium | Riverflow root reaches a network call with no deadline. | scope.timeout and context deadlines (documented, not built). | 4 | 4 |
| P58 | ADT / sum type | decl-sig | AST | Struct field named kind/type/tag/op of Str or Int, compared with two or more distinct literals in conditions or literal match arms in one package; run before lowering. | medium | Field is a type code compared with several literals; use an enum. | enum with payloads plus exhaustive match. | 4 | 5 |
| P59 | Result / Option | decl-sig | AST | match with Ok arm yielding the value and an Err arm that only returns Err of the bound name; exclude try blocks and arms that log or convert. Matcher feasibility unverified. | high | This match only passes the error up; write r? instead. | Result with ? and must-use rule built; Option unverified in the prototype. | 4 | 5 |
| P60 | Fold / catamorphism | dataflow | MIR-CFG | Loop-carried single accumulator updated only from the element; needs MIR loop detection. | low | Note only: loop is a fold; keep it. | for loop with one var accumulator; fold after closures. | 1 | 2 |
| P61 | Lenses | decl-sig | AST | Literal of T copying k-1 fields from one binding of T (k at least 4). | high | Literal copies most fields from one value; counted as evidence for a struct-update feature. | Full struct literal; struct update syntax is neither built nor specified. | 2 | 2 |
| P62 | Free monad / tagless final | intent | none | None reliable; an op enum with an interpreter looks like legitimate command or event enums. | low | No diagnostic; porting guide entry. | Declared effects plus the seeded simulator are the seam. | 2 | 3 |
| P63 | Type classes | decl-sig | multi | Three or more functions with the same stem and type suffix and structurally equal bodies; dictionary-passing structs need function types. | medium | Same body under several type suffixes; one generic function after traits. | Traits with bounds and no blanket impls (lane 035, not built). | 3 | 4 |
| P64 | State machine | behav | AST | step(s,e): S with two enum parameters: (a) variants never constructed, (b) _ => s arm; exempt decode targets and exposed enums. | high | State never produced, or _ => s silently ignores pairs. | enum State, enum Event, step with nested match; std fsm planned. | 4 | 5 |

## Top 10 and not-worth list

Ranking: score = (AI value + porting value) x precision weight (high 3, medium 2, low 1, unknown 0). Rows served by one check are merged under the highest score; enforced and native rows are excluded. The score orders work; it is an opinion index and justifies no tier by itself.

| Rank | Pattern | Score | Why |
|---|---|---|---|
| 1 | P59 Result / Option | 27 | Match whose Err arm only re-returns the error; hint `r?`. Runs on the AST today (matcher feasibility unverified, see open problems). Spike detector S1. |
| 2 | P64 State machine | 27 | Variant never constructed, or `_ => s` in a step function. Already check 15 of ARCHITECTURE_RULES_DESIGN 4.1. Spike detector S2. |
| 3 | P36 Repository (with P48, P06) | 27 | Domain package with Net or Disk effects; role direction. Needs manifest keys and an E-code budget decision (118 of 120 used). |
| 4 | P33 Future / Promise | 24 | Dropped handle of a Result riverflow; better as an extension of R-RES-4/E0504 than as a hint. |
| 5 | P41 Event Sourcing (with P38, P28) | 24 | `pure` primitive: no effects, no var parameter, no `_` in apply. Key not built. |
| 6 | P47 Anti-Corruption Layer | 24 | E1505 exists; new rule that `shared` names only kernel packages. |
| 7 | P31 Actor (with P23 a) | 21 | `_` arm in message dispatch; rate medium until the type is declared on a parameter. |
| 8 | P04 Prototype (with P03, P18, P44, P61) | 21 | Field-for-field copy of a counted struct; one struct-copy detector for five rows. |
| 9 | P42 Aggregate | 21 | Type walk over the aggregates list. Key not built. |
| 10 | P55 Strangler | 21 | Shrink-only fan-in to a legacy package; doubles as port progress meter. |

Just below: P58 sum type (spike detector S3), P50 hand-rolled retry, P43 Value Object, P03.

Not worth a detector:
- Intent-only (P07, P22, P32, P34, P45, P51, P54, P62): no code shape separates them from ordinary code; P22's residue belongs to the duplicate-block lint.
- Low estimate: P13, P17, P19 (no tool reached nonzero precision on Chain of Responsibility in the replication; Observer and Singleton checks were already cut in 4.5 and 103.42), P09 and P12 (same wrapper shape), P01, P11, P60, P29, P39, P40, P49, P56. Ship std templates and combinators instead.
- Native or already enforced: P15 and P08 (native), P10, P24, P26, P35, P37 (existing rules). Remaining work is a help line naming the native form.
- P27: fix std sync so the lock returns a resource guard; E0107 then checks release.
- Not now: P57 (no deadline construct; E0803 is documented, not in prototype/src), P25 (needs function values).

## Measurement plan

All thresholds are proposed and pre-registered before results; none comes from data.

- Sources (wave 1, 10 sources, licences checked 2026-10-14 [primary]): Java apache/kafka, iluwatar/java-design-patterns (skip the LGPL-noted module), failsafe; Go gobreaker, etcd raft, cenkalti/backoff, failsafe-go, looplab/fsm; Python transitions, pybreaker. Wave 2 after lane A and 035: resilience4j, petclinic, DDD examples, hystrix-go, tenacity, microservices-demo, the brief's Kafka snippets. Excluded: cosmicpython (no derivatives), faif/python-patterns and P-MARt (no licence found).
- Licence rule: nothing copied into tracked files; the manifest stores URL, pinned commit, path, SPDX id and labels; ports of permissive sources stay in git-ignored scratch unless the owner decides otherwise. Not legal advice.
- Sets per source: L literal port (Haiku, no map), I idiomatic port (with map), M seeded mutants of I with labels by construction. Every port passes the front end and carries a caiman.toml.
- Labels frozen before any detector runs: two blind Sonnet labellers, Cohen kappa per shape, one Opus max-effort adjudication (103.69). Hash committed first.
- Runs: detectors on L, I, M and on the whole tracked corpus (1,067 .cm files, 19,409 lines [measured]) in a measurement mode, as false-positive control.
- Formulas: precision = judged-accepted firings / firings over L, I and corpus (mutants excluded), with Wilson 95 percent interval; strict precision against frozen positives; recall on L; mutant recall; firings per 1,000 corpus lines; fix validity (reported).
- Ship bar for an advisor hint: (a) judged precision at least 0.8 on at least 20 non-mutant firings (Wilson 95 percent: 16 of 20 is 0.58 to 0.92, 20 of 20 is 0.84 to 1.00 [computed]); fewer than 20 is NOT MEASURED, not a pass; (b) mutant recall at least 0.9; (c) kappa at least 0.6; (d) silent outside opted-in manifest packages; (e) compile-time cost within 103.36 or CI only. Core warn lints also need zero accepted false positives on std, broker and the I ports; core primitives keep the brief's test 3 and experiment 1 (over 20 percent false positives in 50 hand-reviewed hits falsifies the rule). The map keeps the brief's test 1 (7 of 10 native forms with the map).
- Limits: literal ports by an agent are a proxy for real AI output; judge and labellers share a model family; matching is by line only; rare shapes give small samples.

## Spike and lane shape

Three detectors on the parsed AST with declared types, taken before lower.rs rewrites matches (no MIR, no lane 035, no manifest primitive):
- S1 manual_try (P59): match with `Ok(v) => v` and an Err arm that returns Err of the bound name. Excludes matches inside `try { }` and arms that log or convert.
- S2 state_machine (P64): (a) enum variant never constructed in the package world, for enums some match inspects, exempting decode-reachable and exposed enums; (b) `_ => s` in a function with two enum parameters returning the first.
- S3 type_code (P58): Str or Int field named kind, type, tag, variant or op compared with two or more distinct literals; silent when the base type cannot be resolved; decode targets exempt.

P33 stays out (it should be a type rule); the wildcard rule (P31, P23 a) is the first follow-up. Delivery: one hint code family with rule names (no new E or W code; 12 of 40 W-codes in use [measured]), opt-in per package manifest, `// allow: <rule> reason=...` reused from lane 047, stderr text like package warnings; routing into `--diagnostics=json` is a follow-up. Effort is an inference, nothing measured: a shared AST walker (none exists) plus three small checks; the wave-1 benchmark is the larger share.

Lane: "pattern advisor spike (three AST hints and the wave-1 benchmark; type rules, code generation, MIR and default output NOT changed)". Depends on 047 (merged). Steps: freeze benchmark, labels and bars; walker and detectors; ports and mutants; run and judge; scorer and report; one Sonnet validation plus one Opus max-effort adversarial review of labels, rubric and report. Blocking checks (five):
- C1 pre-registration committed before the first detector commit.
- C2 detectors correct on seeded positives and negatives, mutant recall at least 0.9.
- C3 silent unless opted in; existing tests and std, broker, examples stderr unchanged; allow directive works.
- C4 scorer recomputes everything from raw firings and frozen labels and prints PASS, FAIL or NOT MEASURED.
- C5 no new keyword, E-code or W-code; gate passes; front-end time reported.
Outcome per detector is PASS, FAIL or NOT MEASURED; FAIL is a valid result.

Spike result (lane 389, 2026-11-01; docs/design/PATTERN_ADVISOR_SPIKE.md): `caiman-proto --advise` is built on the parsed AST with three detectors (rules `manual_try`, `state_never_built`, `state_wildcard`, `type_code`); the matcher for P59 is feasible (Ok and Err are patterns with an empty type and call nodes). On ten seeded ports every rule passes its mechanics bar (30 of 30 positives, no hint on any twin or negative mutant); on the production slice (std, broker, examples, bench: 27,398 lines) all three fire 0 times, under the bar of 1.0 per 1,000 lines; on the whole corpus only `state_never_built` fires (343 times, all in test fixtures). Precision is NOT MEASURED for all three: S1 and S3 have no natural firings, and the 50-hit review file for S2 waits for a human. Nothing becomes a default lint; B-494 stays the owner's.

## Tier recommendation and reversal

Recommendation (one option, trade-off: a precision-first advisor has low recall; the map carries the long tail with no build risk):
1. Pattern map now, all 64 rows, each native form backed by a compiling example where one exists. It never blocks a build. Many native forms in the older table are planned forms written as available, and some are wrong (tuple match in P20 and P64, a Block default in P30, one shared receiver in P29, Option in P59, struct update in P61, clone on unique in P04).
2. Core: the five manifest primitives of 103.42 (role, effects, pure, opaque, aggregates, plus kernel) are justified by that decision and their own dogfood tests, not by this ranking. Two rule candidates need decisions: extend R-RES-4/E0504 to dropped Result handles (P33), and P64 reachability at warn if S2 passes. Add help lines naming the native form to E1401, E0401/E0403 and E0407. No pattern name becomes a rule.
3. Advisor: opt-in pack, S1 and S2 first, then the wildcard and struct-copy rules; medium rows only if S3 passes; trait-based rules only after lane 035 is validated.
4. Amendments (B-556 amended by lane 389, 2026-11-01: this wording replaces the old one in the analysis; the matching backlog text is in lanes/done/389-HANDOFF.md for the train): B-556 wording becomes "signatures over the parsed AST with declared types, checker facts and the package graph; MIR/CFG only for flow detectors once MIR feeds code generation"; the bar is 20 judged firings, not 5; residue lints that run today come before trait-based idiom lints in 103.44; fix the 2E doc, which lists spawn under scope as existing though E0306 and E0307 are absent from prototype/src.

Reversal triggers (set before the spike):
- S1 and S2 miss the bar, or stay NOT MEASURED after wave 2: advisor becomes map-only.
- S3 passes: medium rows that run today enter one at a time.
- Brief test 1 fails: shrink the map to native form, status and example.
- Literal ports leave little residue: run hints in CI and agent loops only.
- One false deny on std or broker, or over 20 percent false positives in 50 hand-reviewed hits: that primitive goes to warn; if the E-code budget is refused, primitives ship as warnings.
- P33 corpus hits are mostly intentional: it stays a hint.
- Lane 035 validated: re-rank P01, P06, P09, P12, P21, P63 and measure in wave 2.
- MIR feeds code generation and A3 facts exist: P27, P40, P11, P60 become feasible.
- Owner keeps "not AST" wording: the spike first needs typed facts exported from types.rs.
- Kappa below 0.6 for a shape: its precision is untrusted until relabelled.

## Open problems from the challenge

Blocking (remain open, stated as such; each has a backlog row):
1. Judged precision on synthetic ports is model opinion (Sonnet judge, Haiku ports of files chosen for containing the shape), yet a hard 0.8 bar rests on it. Open: needs a human-reviewed sample (fixed 50-hit review) as the deciding number, plus control files not chosen for the shape.
2. Feasibility of literal ports: Java and Go sources rely on classes, traits, generics, closures and exceptions that main lacks; porters will restructure and change the residue. No expected pass rate or fallback exists. Open: pilot two sources, pre-register a minimum surviving ports per shape.
3. Alert fatigue is measured but not gated, and some hints have no available fix (P61, parts of P03 and P04). Open: pre-register a bar on firings per 1,000 corpus lines and emit no hint whose fix is "none today".
4. The tier recommendation partly rests on uncalibrated opinion scores and unmeasured precision, and the core primitives are not covered by the spike. Open: present the ranking as ordering of work only; tie each core row to its own dogfood test. This document applies that rule above; the decision is still open.

Notes (non-blocking):
- P59 rank 1 is asserted before matcher feasibility is known (bare return as arm body; Ok/Err representation). Check with an AST dump first. Whether Caiman Option exists was only grepped and the grep is uninformative, so check std and .cm tests before correcting the native column.
- Scores multiply opinion by self-estimated precision; manifest-key rows (P36, P41, P42, P47) are scored high though the keys do not exist.
- P64 rule (a) exemptions are untested; test and example blocks need a pre-registered counting rule; consider medium for (a), keeping `_ => s` as the higher-confidence part.
- P31 should be medium: the channel type is known only when declared on a parameter.
- Bar (a) is a point estimate; consider a Wilson lower bound (about 0.6) and treat too few firings as NOT MEASURED, not as evidence against the estimate.
- S3 will often stay silent (common field names, no base type); report the silent rate. The shared AST walker is a separate first deliverable.
- Hint inconsistencies: reconcile P04, P61 and P03 into one struct-copy message; downgrade P36 to medium until the import lane exists; mark P05 as a hint, not a warning.
