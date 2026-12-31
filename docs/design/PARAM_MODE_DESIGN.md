# Parameter passing modes: design

Status: current
Area: design
Covers: prototype/src/parser.rs, prototype/src/types.rs, docs/spec/CORE_CALCULUS.md

Date: 2026-10-15. Design for BACKLOG B-614 (B-446 tracks the same change) under DECISIONS 103.74 item 4. Source brief: docs/design/PARAM_MODE_DEFAULT_BRIEF.md (counts, precedent, hazards). Arena interaction: DECISIONS 103.78, 103.79 (option C: parameter modes and regions) and docs/design/ARENA_SOUNDNESS_DESIGN.md. Read-only design pass; nothing was built. Labels: (source) read in a file this session; (brief) taken from the brief, not re-measured; (inferred) reasoning, not run. The `Covers:` paths are the expected touch points (inferred).

## 1. Decision

Decided by the owner in 103.74 item 4; this file fixes the details.

- An unmarked parameter **reads**. `var x: T` changes the caller's binding. `own x: T` takes the value.
- `borrow`, `unique` and postfix `var` leave parameter position. `unique` stays only in `unique type`. `borrow[p]` stays in return position (not respelled by this lane).
- It is a **front-end normalisation**: after kinds are known, each parameter is rewritten into today's internal modes. The checker, interpreter, MIR and C backend see the same trees as today.
- No new E-code. One contextual word (`own` as a parameter prefix), recorded against the word ratchet (103.74 accepts it); the +1 entry lands with PM-1, the lane that first parses `own x: T`.
- Return `: unique T` becomes `: T` (the result is owned by the caller either way).
- The builtin expression `own(x)` (R-OWN-2, R-OWN-6; source: checker.rs 37, allocs.rs 716) is NOT removed. It is not in 103.74 item 4, and 103.79 puts its removal out of scope for B-614 (cut list). Two forms of `own` therefore exist after this change: the builtin expression `own(x)` and the parameter prefix `own x: T`; the word count counts the prefix once (+1). The 33 `own(` hits in .cm files under prototype/tests (grep, observed this session) and the Rust snippets stay as they are; no test is retired or rewritten for `own(x)`.
- Merging plain move and `unique` makes every owned parameter mutable: `own x: T` binds a mutable owned value for unique-kind `T`, where an unmarked move today binds an immutable one (R-BYT-1). Accepted: the owner is the only holder, so nothing shared changes. Under pass 4 an `own` the body never mutates or moves may be dropped.

## 2. Alternatives rejected

| Option | Why not |
|---|---|
| A. Keep: unmarked = own (move for unique-kind types) | The silent spelling is the 16 % case (move) and the written one the 84 % case (read) for unique-kind parameters (brief); hides moves, which is DECISIONS 14.1's own reversal trigger. Blocks the Layer 3 contract for list helpers (lane 046). |
| C. Mode required for unique-kind types (Swift SE-0390 style) | Sound and smaller, but adds words instead of removing them and needs a new E-code (E-codes are 120 of 120 on main, `tools/layers/complexity_counts.tsv`, DECISIONS 105.8; the brief's 118 is stale). Option C is possible only if E1409 is retired first (it folds into E0118, CORE_DATA_FEATURES_DESIGN section 1), which frees exactly one code. Kept as the fallback if a reversal trigger fires, with that precondition. |
| D. Infer mode from the body | Breaks R-OWN-6 (the signature states the mode), function types, Registry signatures and interface files. |
| E. No modes (Go style copy) | Unsound for unique buffers: mutation through a parameter is invisible at the call site. |
| B' Counted reads at +0 (Swift guaranteed convention) | A performance change, not a surface change; a separate measured lane later. |

## 3. Semantics

Kind of `T` decides the internal mode, and nothing else does (103.79). Unique-kind: Bytes, File, Conn, Listener, Receiver, `unique type`, Vec/Map/StrBuf per DATA_MODEL, `unique dyn`, and any struct, enum, Result or Option holding one (transitively). Counted: everything else, including a generic `T` (lane 035: unique type arguments are E0601).

Parameters and regions (architect, 2026-10-15, DECISIONS 103.79: clarifies 103.74(4), does not amend it; replaces the earlier pointer rule). The normaliser decides by kind only and reads no pointer predicate and no region. An unmarked counted parameter stays internal plain `own` (a copy) whatever pointers its type holds (a String, a `dyn`, a closure, a recursive heap node, a `Channel`, a type variable). A value carries a region only when its type can hold arena memory (Bytes and holders of it, transitively); every such type is unique-kind (the predicate is holds_unique, prototype/src/types.rs:5201, which looks inside Cell; lane 122 makes it true by rejecting a `Cell[T]` field with holds_unique(T) in a counted type, E0109, and by a guard test), so an unmarked parameter of it is read (internal `borrow`) and the erasure point of ARENA_SOUNDNESS_DESIGN 2.2 (regions erased only at borrow and var parameters) holds. Basis (source): no counted value holds arena memory once lane 122 has merged (ARENA_SOUNDNESS_DESIGN.md:15: only Bytes from bytes_new_in dies at arena end; structs from new_in are C copies). Before lane 122 this was false: `struct H { c: Cell[Bytes] }` was accepted as counted (R-OWN-10 check types.rs:1669 rejected only Unique or owning-Result fields) and cgen.rs:2715 boxes a shallow copy of a Cell value that keeps the arena pointer. R-REG-3's "holds no pointer" becomes "holds no arena memory", and lane 112 uses that arena-memory predicate (not `holds_pointer`, which prototype/src/types.rs:5224-5244 answers true for Channel, `dyn`, closures and type variables through its `_ => true` arm). Trade-off, stated plainly: until the arena-node lane decides how a recursive node made in an arena is typed (CORE_DATA_FEATURES_DESIGN, section 5), a counted helper cannot read an arena-allocated recursive node without a copy; `new_in` of a recursive type stays rejected (E0205) until then. Spawn is unaffected: a `Channel` parameter and a generic `T` stay plain `own`, so they stay spawnable and accepted (broker/broker.cm:908 `session(c: Conn, port: Int, ch: Channel[Req])`; bench/algos/gaps/g04_generics.cm). Note: `c: Conn` is unique-kind, so it is read by default in the new spelling and the function is not spawnable unless it is written `own c` (fix tool pass 2). PM-1 tests exactly that in its spawn probe: the `Channel` and generic `T` parameters stay spawnable unmarked, and `own c: Conn` is accepted.

| Surface | Unique-kind T | Counted T |
|---|---|---|
| `x: T` | internal `borrow`: read, +0, cannot escape, function not spawnable (R-OWN-3/4/5) | internal plain `own`, a copy (+1 in the calculus; a by-value copy in C, section 5), may be stored, returned, sent, spawned |
| `var x: T` | internal `var` (R-VAR-3, R-VAR-4) | internal `var` |
| `own x: T` | internal `unique`: move in, caller loses `x`, mutable owned binding (merges today's plain move and `unique`) | internal plain `own` (what an unmarked counted parameter already gets; accepted, the same as unmarked) |

Receivers: `self` = read, `var self`, `own self` (replaces `unique self`, e.g. `close`). R-TRT-8 compares normalised modes, so `self` in a trait matches `self` in an impl whatever the old spelling was. Function types: `fn(Bytes): Int` reads; `fn(own Bytes): Int` takes; a function with a `var` parameter is still not a value.

Normalisation point: after type and kind resolution, before the ownership checker. The normaliser is total: every parameter gets exactly one internal mode, and an unresolved kind is a hard stop (internal error in debug builds), never a default to counted. That rule closes hazard 1 (a mis-kinded struct holding Bytes copied as counted).

Diagnostics reuse codes, new words: E0103 "`b` is only read here; write `own b` to keep it"; E0113 "`b` is read-only; write `var b`"; E0106 is unchanged, including the builtin `own(x)` triggers (section 1); E0102 unchanged. Old spellings `x: borrow T`, `x: unique T`, `x: var T` are parse errors with a fix hint (parse errors carry no E-code), switched on in the same commit as the corpus rewrite.

## 4. Soundness and arenas (103.78)

- Ownership: no new rule shape; soundness rests on today's rules applied to normalised trees (brief section 3). The five hazards of the brief (kinds, spawn, 038 match moves, receivers, function types) become rejection tests (criterion C4).
- Arenas, after lanes 111 and 112: R-REG-3 says a `T@a` value passes only as `borrow` or `var`, or as a copy when `T` holds no arena memory (103.79; predicate: holds_unique-based, rooted in lane 122); erasure happens only at borrow and var parameters (ARENA_SOUNDNESS_DESIGN 2.2, source). No signature writes `T@a` (103.78, lane 111), so the normaliser decides by kind only (section 3). Arena memory lives only in Bytes made by bytes_new_in and values holding them, all unique-kind and so internal `borrow` when unmarked; a counted value holds no arena memory (lane 122 rejects a `Cell[T]` field with holds_unique(T) in a counted type and guards the invariant by a test), so an unmarked counted parameter is a copy and carries no region. Lane 112 uses the arena-memory predicate for R-REG-3 and for the "`own` of a borrow" E0106 rule (105.2), one source of truth with the kind functions. Rewritten R-REG-3 example, no written region: `fn total(b: Bytes): Int { len(b) }` called as `total(x)` with `x` from `bytes_new_in(a, ..)`: `b` is internal `borrow`, accepted. `fn keep(b: Bytes): Bytes { b }` is rejected (a read parameter cannot be returned), help line "write `own b`"; `own b` with that argument is a move out of the region and is rejected (E0202/E0204 per lane 112). Read-by-default shortens the arena fix: "pass it as `borrow`" becomes "pass it to a plain parameter".
- `own x: T` with a `T@a` argument is internal `unique`: a move out of the region, rejected as today (E0202/E0204 per lane 112).
- Order: the arena argument assumes the kind classification is the one lane 112 types against. The normaliser reads kinds from the same functions the checker uses. PM-1 tests the kind-only cases and the closure, `dyn`, `Cell[Bytes]@a`, `Option[Bytes@a]` and spawn probes (section 7, C4); the cases that need lane 112's typed regions are in PM-3's C4.
- Assumption (unverified, named): borrow soundness (R-OWN-3/4/5, R-VAR-3), the same assumption 103.78 rests on, plus 103.79's claim that no counted type can hold arena memory (true after lane 122 and its guard test; reversal trigger in section 9). The lane 110 fuzz harness is the check, not a proof.

## 5. Lowering to C

No backend change. Backends test the internal mode by name (source: `cgen.rs` 1044, 1518 to 1548, 3324, 3334; `interp.rs` 290, 299, 336; `mir_lower.rs` 137, 158, 837, 1012). After normalisation they receive the same names as today, so the emitted C for a rewritten program is the same as for its old spelling (inferred; criterion C2 checks outputs, an optional byte diff of `--emit-c` checks it directly).

| Internal mode | C today (source, cgen.rs) |
|---|---|
| `borrow` | element type passed by pointer or value, no retain, no drop at callee exit |
| `var` | pointer to the caller's slot |
| `unique` / plain own of Bytes | owned buffer, callee drops it at exit, caller's drop flag cleared |
| plain own of counted | value passed as a by-value C copy; no retain or release is emitted today (source: cgen.rs has no retain or release for counted values; runtime/ has none) |

The "+1 at the call" of the calculus (R-OWN-1) is the accounting of the checker and interpreter (`Rc`), not an instruction in today's C. Both this file and CORE_DATA_FEATURES_DESIGN say the same: counted values are by-value copies in C until lane CD3 adds heap nodes with a count (section 5 there). The normaliser changes neither side. Section 3's "+1 at the call" is read in that sense.

## 6. Migration cost

Counts from the brief (heuristic, ±5 %, main at de26eb3; not re-measured): 1,067 tracked .cm files, 2,227 parameters. To rewrite: 599 syntax-only spellings (415 `borrow`, 141 `var`, 43 `unique`) plus 11 `: unique` returns; 61 plain unique-kind moves that need `own`; about 244 `borrow`, 74 `var`, 141 `unique` spellings in Rust test snippets; about 197 spellings in 35 Markdown files. Not all of the 1,557 counted parameters stay: a counted parameter written `borrow` changes internal mode from borrow to own (the unmarked form is a copy); an unmarked counted parameter keeps its mode. Example: `own_11_fail_destructuring_a_borrow_is_e0106` (prototype/src/rule_tests.rs:530, `c: borrow Link`, `Link { fd: Int }`) flips from E0106 to accepted once respelled `c: Link` (source: read; the flip itself is inferred, PM-1 and C2 confirm it). The count of counted `borrow` parameters is not known; pass 1 lists each one for hand review.

Tool: `caiman-proto fix --modes` (compiler subcommand, spans from the parser, kinds from the checker), also run on extracted Rust test snippets. Passes: (1) respelling, syntax-only for `var` and `unique` parameters and for `borrow` of unique-kind types, kind-aware for a `borrow` of a counted type (it becomes unmarked and changes mode from borrow to a copy, so each is listed; rule_tests.rs:530 is one); (2) kind-aware `own` on unmarked unique-kind parameters; (3) equivalence proof (item C2); (4) optional, separate commit: drop each `own` the body never moves or mutates, kept only if outputs match. Markdown is rewritten by hand. Since lane 035e and 111 rewrite arena test files too, the corpus commit lands after 112 merges so files are rewritten once (inferred cost of the other order: rebase conflicts in rule tests).

## 7. Blocking acceptance criteria (implementing lanes, at most 5)

- C1 Normaliser maps the new surface onto today's internal modes; zero edits to mode logic in `interp.rs`, `cgen.rs`, `mir*.rs`; an unresolved kind is never defaulted to counted.
- C2 Every tracked .cm program and Rust test snippet is rewritten; interpreter and C (ASan/UBSan) give identical stdout and exit codes, and every compile_fail test the same E-code at the same line, except a hand-re-pointed list recorded in the handoff, which must name every counted `borrow` parameter whose internal mode changes (for example rule_tests.rs:530). No test is retired (builtin `own(x)` stays, section 1).
- C3 Zero new E-codes, zero new reserved keywords; the contextual-word change (+1, `own`: 12 to 13 in `tools/layers/contextual_words.txt`) is recorded against the ratchet with a DECISIONS entry (103.74(4) cites it), in PM-1; calculus plus concepts words (`cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w`, the gate's word_cap) are at most the count before the lane and at most 9000 (fixed). Measured now: 8,969 of 9,000 (observed). Both `own` forms stay, so there is no `own(x)` text to offset: PM-3 offsets itself by deleting the "unmarked is own" sentence of the header and every `borrow`/`unique` parameter example's explanatory words that the new default makes redundant; default offset: delete the ok/fail example lines of the rules it edits where an existing rule test already covers them (2,705 of 7,582 CORE_CALCULUS words are code examples, observed; coverage per rule unverified: the lane checks). Order against the core-data lanes: CD1 and CD2 (lanes 116 and 117) land before PM-3, and each lane ends at or below its own start count.
- C4 Adversarial tests (PM-1 probes, kind-only: a closure and a `dyn` capturing an arena Bytes; `Cell[Bytes]@a`; `Option[Bytes@a]`; spawn tests where a `Channel` parameter and a generic `T` stay spawnable and are accepted, citing broker/broker.cm:908 and bench/algos/gaps/g04_generics.cm): at least two rejected programs per brief hazard 1 to 5 (including a read `Result[_, Bytes]` match move, a spawned unique read, a struct holding Bytes) plus the kind-only cases of sections 3 and 4 (an unmarked counted parameter of any type is a copy and may be stored, returned and sent), all with today's codes; the lane 110 harness reports zero BUG_ASAN on the gate seed set.
- C5 One Opus adversarial review reports no open blocking soundness finding. Effort: the first pass is **medium** (DECISIONS 103.77: Opus at medium for first reviews); a re-review after a failed pass is **high** (103.77: high is the revalidation level; 103.75 and 103.77 amend the brief's and B-446's "max"; DECISIONS wins). This design's own first review already ran, so a review of PM-3 after a failed one is a re-review at high; a first review of the PM-3 diff is medium.

Notes (not blocking, but the word-count part of C3 is blocking): CORE_CALCULUS R-OWN-2/3/6, R-VAR-3, R-BYT-1, R-RES-3 wording; guide section 7 table; layer_check vocabulary; `borrow[p]` respelling; the +0 counted convention lane.

## 8. Lane split

| Lane | Size | Content | Depends on |
|---|---|---|---|
| PM-1 normaliser | M | New surface parsed alongside the old (both accepted), kind-only normaliser (103.79), new diagnostics text, the +1 contextual-word ratchet entry citing 103.74(4) (word ratchet entry stays in PM-1), C1 and the kind-only C4 tests (hazards 1 to 5, the closure, `dyn`, `Cell[Bytes]@a`, `Option[Bytes@a]` and spawn probes) on new-spelling programs | 035b merged (103.74), lane 122 merged; can run in parallel with 111/112 |
| PM-2 fix tool | S | `caiman-proto fix --modes` passes 1, 2 and 4 (pass 1 lists every counted `borrow` parameter, rule_tests.rs:530), snippet extraction for Rust tests; dry-run report only | PM-1 |
| PM-3 corpus switch | L | Run the tool on the corpus, hand-rewrite Markdown, old spellings become parse errors (builtin `own(x)` stays), spec rewrite (net zero or negative words), the region-carrying cases and the lane 110 harness "zero BUG_ASAN" check of C4, C2, C3; then the Opus review (C5) | PM-2, lane 110b merged, lane 112 merged (lane 112 uses the arena-memory predicate for R-REG-3 and the "own of a borrow" E0106 rule), lanes 116, 117 and 122 merged |

The lane 110 harness check and the region cases wait for PM-3 because they need typed regions (112) and the guard cost fix (110b). PM-1 and PM-2 are reversible (old surface still accepted). PM-3 is the one-way step and carries C5. Lanes 116 and 117 (CD1, CD2) are dependencies of PM-3: their test programs use today's surface (unmarked, `borrow`, `unique`, `var`) and the fix tool of PM-2 rewrites them with the rest, so they merge first and need no change. Dependencies 110b and 112 are kept.

## 9. Reversal trigger (set before start)

Reversal triggers (103.79), any one: (1) a type that can hold arena memory is not unique-kind (the lane 122 guard test fails), or a counted type is added that can hold arena memory; (2) a C4 probe or the lane 110 harness reports BUG_ASAN through an unmarked counted parameter; (3) after pass 4, `own` remains on more than 40 % of unique-kind parameters in std plus broker (estimate today 16 %). Also: (4) a blind-author round on the new surface shows more mode-related compile errors per attempt than a same-task run on the old surface (needs fix-round errors logged); (5) the adversarial review finds a hole whose fix needs a new E-code or a rule beyond the normaliser; (6) the change costs more than 2 % on the broker H1 to H4 paired throughput ratio. On any, fall back to option C of section 2 before PM-3 lands (it needs E1409 retired first); after PM-3, the owner decides.

## Unknowns

- Whether Vec/Map/StrBuf stay unique-kind after 035 and doctrine action 7 (if counted, the Layer 3 argument weakens).
- Whether every arena-memory holder is unique-kind: closed by lane 122 (a `Cell[Bytes]` field in a counted type is E0109, guard test); PM-1 tests `Cell[Bytes]@a` as a kind-only probe.
- Atomic or plain counts for counted parameters in the C runtime.
