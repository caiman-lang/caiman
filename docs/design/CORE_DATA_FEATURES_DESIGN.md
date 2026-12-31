# Core data features: Option, Vec, var parameters of any plain type, recursive types in C

Status: current
Area: design
Covers: Option, Vec, mutable references, recursive types

Date: 2026-10-15. Question: how to add the four core data features that the algorithm suite found missing (`docs/measurements/ALGO_SUITE_REPORT.md`, `bench/algos/gaps/`), without new error codes and without opening new arena escapes. Design only: no compiler source changed, no commit.

Labels: (observed) run in this session on main 15097cb with `prototype/target/release/caiman-proto`; (source) read in a file; (inferred) reasoning, not run; (unverified) a claim that a lane must check.

Inputs: `bench/algos/gaps/` (FEATURES.tsv, needs.tsv, COUNTS.txt, RESULTS.txt, probes g10, g14, g15, g23, g25, g26, g28, g29); the suite report; DECISIONS 103.74 (parameter modes), 103.78 (arena soundness), 105.8 (E-codes at the 120 cap), 105.12, 103.71 (E0120), 76.2; `docs/design/ARENA_SOUNDNESS_DESIGN.md`; `docs/design/VALUE_LAYOUT.md` L1, L2, L4; `docs/spec/CORE_CALCULUS.md` R-OWN-1, R-OWN-8, R-VAR-1 to R-VAR-4; `docs/spec/ERROR_CODES.md`; `std/data.cm`.

## 0. Where the language stands (facts the design builds on)

- Demand (source, COUNTS.txt; 42 programs): arrays or `Vec[T]` 19, Option 7, recursive types in C 6, mutable references 6. The entries for the 23 spec-only programs are the report author's assessment, not compile results.
- Generic functions work on main: g04 runs in the interpreter and in C (observed). Generic type declarations do not exist: the parser has type parameters on `fn` only (source, parser.rs `FnDef.tparams`). `Result[E, T]` is a builtin type (source, types.rs `Ty::Result`).
- `Some` is unknown to user code (observed: g29, E1402). `std/data.cm` simulates it with `OptInt` and simulates Int vectors in `Bytes` (`vi_*`, source). One `Option` already exists inside the compiler: `mono.rs` lowers a Registry call to a per-result-type enum `Option$<R>` with variants `Some(R)` and `None`, and rewrites every `Option[R]` that names a registry result type to it (source: mono.rs 22, 33, 43, 221-232). Programs that use it: `prototype/tests/programs/trt_6_run_registry.cm`, `bench/kernels/k5/kernel_registry.cm` (matches `Some(v)`/`None`), `broker/broker_registry.cm` (lines 810 and 836), and `prototype/tests/repros_035/r2_g01_registry_dyn_result_sent.cm` (the only other file with `Option[`); 88 tests under prototype/tests mention a registry (grep) and must keep their verdicts. User-declared names `Some`/`None` exist too: `enum OptInt { None, Some(Int) }` in std/data.cm (used, qualified, by std/io.cm, std/json.cm, 6 tests under prototype/tests/std and testing/std, examples/guide/15_testing.cm, examples/json_to_frames.cm and lanes/done/036-results/R5-b/solution.cm; the grep for `OptInt` over tracked .cm files lists exactly these), `enum Opt { Some(Bytes), None }` in the rule test mat_3_fail_enum_with_a_bytes_payload_is_e0109.cm, and `struct Some` in prototype/tests/repros_035/r1_t02_impl_named_some.cm (all grep).
- A recursive enum runs in the interpreter and stops in C with `cgen: unsupported: recursive type` (observed: g10). The checker already allows recursion through immutable counted or `unique` fields (R-OWN-8) and rejects cycles through `Cell` (E0108).
- In C, a struct value is a by-value C struct copy. There is no reference counting in the C runtime today (source: cgen.rs, runtime/ has no retain or release).
- A `var` parameter must be `Bytes` (observed: g25, E0113). `var t = Task {..}` and whole-value reassignment work (observed). A field write `p.x = v` needs a `unique` path (R-OWN-1, E0101).
- E-codes: 120 of 120 (DECISIONS 105.8, `tools/layers/complexity_counts.tsv`). Reserved keywords 29 of 35; contextual words 12 over a budget of 10, a debt that may not grow.
- Arena checker: the forward tag fails open for any form that forgets it (ARENA_SOUNDNESS_DESIGN section 1). Lanes 111 (lexical cut) and 112 (region in the type) are queued. Section 2.2 of that design already names "Result and Option" and "structs with pointer fields" as types that carry a region.

## 1. Decisions in one table

| Feature | Decision | New keyword | New E-code | Lands |
|---|---|---|---|---|
| Option | Builtin `Option[T]` in the checker, shaped like `Result`; `Some(x)`, `None`, matched by patterns | none | none | first |
| Mutable references | Second-class only: `var` parameters of any type a `var` may hold, and field or element assignment through a `var` root. No first-class `&mut` type | none | none | parallel with Option |
| Arrays | One type: `Vec[T]`, a unique growable buffer of unboxed elements, literal `[a, b, c]`, index `v[i]` | none | none | after Option and var parameters |
| Recursive types | Members of a recursive type group are heap nodes behind a pointer, with the L1 header and a count; every other type keeps by-value C | none | none | after Option |

All four together: zero new codes, zero new keywords, zero contextual words. If a lane proves a new code unavoidable, the retirement candidate is E1409 (`bytes_copy` with the same binding as source and destination): it is a special case of the aliasing rule R-VAR-4 and can fold into E0118. That frees exactly one slot; any further code needs the owner to raise the cap (105.8).

## 2. Option

**Decision.** `Option[T]` is a builtin type constructor beside `Result`, not a prelude enum, because generic type declarations do not exist (section 0). Rejected: generic `enum` declarations now (a parser, checker and monomorphiser feature for one type; larger than the four features combined, inferred); keeping `OptInt` per element type (no generality, `vec_pop` and `downcast` (76.2) need `Option[T]`).

**Syntax.** Type `Option[T]`. Constructors `Some(e)` and `None` (prelude names, not keywords). Patterns `Some(x)`, `None`, usable in `match` and `is`. No `?` on Option in v1: `?` stays Result-only, so early-exit typing does not change.

**Semantics.** `Option[T]` has the mode of `T`: counted if `T` is counted, `unique` if `T` is unique, a resource if `T` is a resource (must be consumed, as R-OWN-7 says for Result). Exhaustive match (E1407). `Option[T]` is `Send` iff `T` is.

**Soundness.**
- Ownership: every Result rule that is about the payload applies unchanged to Option: moving a unique payload out by one match, the nesting rule (E0120 widens to "a Result or Option holding a unique payload is a type argument of another Result or Option"), resource consumption (E0107), match on a handle, channel end, `Cell` or borrow inside (E0115).
- Arenas, before lane 112: `Some(x)` is a call form that the forward tag would not know (fail open). DECISIONS 103.79: a value carries a region only when its type can hold arena memory (Bytes and holders of it, all unique-kind); counted types are copied. So `Option` of a counted type holding no arena memory is copied and accepted (a `Cell[Bytes]` field in a counted type is rejected by lane 122, E0109, so counted types hold none), and `Option[Bytes]` or `Option` of any arena holder is rejected with E0202 (`Some(x)` where the type of `x` can hold arena memory) until lane 112 types it. The lane adds Some, None and the two patterns as rows of the generated forms matrix (105.5 makes a missing row a build failure). After lane 112, `Option[T@a]` carries the region structurally and the rejection is deleted (ARENA_SOUNDNESS_DESIGN 2.2). If lane 112 merged first and the forward tag is gone, this lane types `Some(x)` by the ordinary region rules of 112 and adds no rejection (its C2 then becomes: the 112 oracle accepts and rejects the Option cases as for Result, and the forms-matrix rows exist).
- Cell: `Cell[Option[Node]]` is already the E0108 example (R-OWN-8); no change.

**Relation to the mono.rs enum (CD1).** The builtin `Option[T]` replaces the `Option$<R>` enum of mono.rs: the registry lowering builds the builtin value instead of the synthetic enum, and `option_enum`, `option_type` and the enum push are deleted. The C of programs that use a Registry may therefore change; CD1 lists them and requires each to keep passing with identical stdout and exit code in the interpreter and C: trt_6_run_registry.cm, bench/kernels/k5/kernel_registry.cm, bench/kernels/k5/kernel_match.cm, broker/broker_registry.cm and every other test that mentions a registry (88, found by grep for `registry` under prototype/tests). Byte-identical C is required only for programs with no Registry and no Option.

**Name rule.** A pattern `Some(x)` or `None` resolves by the type being matched: against an `Option[T]` scrutinee it is the builtin pattern; against a user enum it is that enum's variant. Only a user-declared VARIANT named `Some` or `None` (in an `enum`) shadows the builtin constructor in expression position; a user `struct` or `type` of that name does not (a struct is built with braces, `Some{x: 3}`, which never meant the constructor). So `OptInt::Some(v)` and mat_3's `Opt` keep their meaning, and `prototype/tests/repros_035/r1_t02_impl_named_some.cm` (expect=ok: `struct Some` and `struct None` beside a Registry `match` with `Some(x)`/`None` patterns) must keep passing. A qualified `Enum::Some` never means the builtin.

**C lowering.** One typedef per instantiation, as cgen does for Result (`R{n}`): `{ unsigned char tag; T some; }`. Niche (VALUE_LAYOUT L4): when `T` is a heap-node pointer (section 5), `Option[T]` is the pointer and NULL is `None`. The niche is required for recursive types and optional elsewhere.

**E-code cost.** 0. Reused: E1401, E1402, E1406, E1407, E0107, E0115, E0120 (widened text), E0202.

**Gaps closed.** OPTION in 7 programs (bfs-dijkstra, trie, richards, deltablue, havlak, list, chameneos), probe g29; replaces `OptInt` in `std/data.cm`.

**Reversal trigger.** Generic type declarations land: then `Option` becomes `enum Option[T] { Some(T), None }` in the prelude, with no surface change, and the builtin is deleted.

## 3. Mutable references (`var` parameters of any plain type)

**Decision.** No first-class mutable reference type. Widen the two existing second-class forms: (1) a `var` parameter may have any type a `var` binding may hold (R-VAR-1), not only `Bytes`; (2) an assignment `x.f = e`, `x.f.g = e`, `x[i] = e` or `x[i].f = e` is allowed when the root `x` is a `var` binding or `var` parameter. The written value replaces part of the var's own value; nothing shared is mutated. Rejected: a `&mut T` type (a new reference kind with lifetimes, the class of checker code where the arena escapes lived, 103.78); `Cell` for every in-place update (interior mutability, not lowered to C (22.5), and a count per update).

**Syntax.** No new syntax: `fn bump(t: var Task) { t.prio = t.prio + 1; }`, called `bump(t)` on a var binding `t` (g25 as written). Consistent with 103.74(4): an unmarked buffer-like parameter is read, `var` mutates, `own` takes.

**Semantics.** Value semantics. `var u = t` makes `u` an independent value (observed today for whole values). A field write through a var root changes only that root's value. If the C value is a counted heap node (section 5), the write copies the node first when its count is above 1 (copy on write); a write through a field whose type is a recursive heap node is out of v1 (E0101 stays), so a write never reaches a shared node in v1. Passing an element or field as a `var` argument (`bump(v[i])`) stays E0113 in v1: arguments are bare names (R-VAR-3).

**Soundness.**
- Aliasing: R-VAR-4 already forbids a second argument naming or borrowing the same root (E0118), and R-VAR-3 already forbids storing, returning, sending, capturing or spawning a var parameter (E0103). Both rules are stated over roots and paths, so they cover struct roots without new text (inferred; the lane checks it with the forms matrix).
- Arenas: ARENA_SOUNDNESS_DESIGN 2.2 erases regions only at borrow and var parameters, so a var parameter of `T@a` is in the soundness argument already. Before lane 112, a field write `x.f = e` is a sink: the lane adds it to the forward-tag sink list (compare the tag of `e` with the root's), plus a forms-matrix row. After lane 112, a mismatch is an ordinary type error (E0204).
- Shards: a var passed to `spawn` is copied (R-VAR-1); no change.

**C lowering.** A `var` parameter of struct type is a C pointer to the caller's slot (`S_Task *t`); field writes are `t->prio = ...`. A var root that is a local is the frame slot. The call passes `&slot`. No runtime change.

**E-code cost.** 0. E0113 loses the "must be a Bytes buffer" case for var parameters; E0101 loses the var-root case. Reused: E0103, E0112, E0113, E0118, E0202.

**Gaps closed.** MUTREF in 6 programs (n-body, richards, deltablue, havlak, cd, bounce), probe g25. Together with Vec, in-place updates of n-body bodies and Richards tasks (`bodies[i].vx = ...`).

**Not closed, named.** A graph of shared mutable objects (DeltaBlue, Richards' task list, probe g26 as a cyclic graph). The Caiman form is indices into a `Vec` (R-OWN-8 forbids counted cycles); a `Cell`-in-C lane is separate.

**Reversal trigger.** A tracked program needs an element or field as a `var` argument, and the rewrite (copy out, call, write back) costs more than 5 percent instructions:u or a copy of a buffer: then allow path arguments for `var` (R-VAR-4 already handles paths).

## 4. Arrays: `Vec[T]`

**Decision.** One array type, `Vec[T]`: a unique, growable, heap buffer of unboxed elements, held by a `var` like `Bytes` is. No fixed-size array type and no separate `Array[T]` in v1. Rejected: fixed arrays `[T; N]` (a second type with its own rules; no measured need yet); a counted immutable array (every write would copy or need copy on write; the kernels write in place); keeping arrays as `Bytes` plus `vi_*` helpers (the report's cause 2: byte loops and calls, k-nucleotide at 13 times Rust).

**Syntax.** Type `Vec[T]`. Literal `[e1, e2, ...]` has type `Vec[T]` (fresh, unique; `[]` needs a type from its binding). Index read `v[i]`; index write `v[i] = e` and `v[i].f = e` on a var root (section 3). Builtins, prelude functions, not keywords: `vec_new()`, `vec_fill(n, x)`, `vec_len(v)`, `vec_push(v, x)`, `vec_pop(v): Option[T]`, `vec_swap(v, i, j)`, `vec_clear(v)`. Parser (source): a postfix `[` in expression position is free except after `decode`, and a primary `[` is free; the lane confirms there is no clash with explicit type arguments (unverified).

**Semantics.**
- `Vec[T]` is `unique` (R-OWN-2): binding moves, a var may hold it (R-VAR-1 widens "the one unique type it may hold is Bytes" to "Bytes and Vec[T]"), a struct with a `Vec` field is a `unique type` (R-OWN-10). Parameters: read by default after 103.74(4) lands (`borrow` until then), `var` to mutate or grow, `own` or `unique` to take.
- Element types in v1 (stage A): pointer-free plain types only: Int, Float, fixed widths, Bool, and structs and enums built only from those. Anything else as `T` is E0111 (text widened: "a var or Vec element holds ..."). Stage B (after section 5) adds counted elements: Str, heap nodes, `Option` of those. Channels and channel ends in a Vec (CHANVAR, g23) are out of scope here.
- Bounds: every index is checked; a miss is the run-time error E1410, its text widened from "bytes index out of range" to "index out of range" with the container named.
- `Send` iff `T` is; a send moves the Vec.

**Soundness.**
- Aliasing: `v[i]` is a read of the root; `v[i] = e` is a mutation of the root, so R-VAR-4 applies as for `Bytes` writes (`f(v, v[0])` with `f` taking `var` is E0118). A slice or borrow of a Vec in scope freezes the root, as R-SLC-2 does for `Bytes`.
- Arenas (103.79): stage A has no `vec_new_in`, and its elements are plain pointer-free types that cannot hold arena memory, so they carry no region and a Vec of them is copied and accepted. A Vec of Bytes or of an arena holder is already E0111 (non-plain element); no arena-tagged element can reach a Vec. If a sink on `vec_push`, index write or the literal sees a type that can hold arena memory, it is E0202 until lane 112 types it. `vec_new_in` is a later lane after 112, where `Vec[T]@a` carries the region like `Bytes@a`.
- No `Cell` element in stage A, so no R-OWN-8 change.

**C lowering.** One typedef per element type: `typedef struct { T *data; int64_t len; int64_t cap; } V_T;`. Index is a bounds check plus a direct load or store, emitted `static inline` (the report's cause 2 lever, and the same rule as lane 115). Growth doubles through `rt_alloc`. Freed on every exit path of its owner, as `Bytes` is (owned-stack in cgen). Literals of constants are static data copied once into a fresh buffer (inferred cost: one allocation).

**E-code cost.** 0. Widened text: E0111, E1410. Reused: E0103, E0113, E0118, E1401, E1403.

**Gaps closed.** ARRAY in 19 programs (matmul, quicksort, n-body, spectral-norm, fasta, reverse-complement, mergesort, levenshtein, base64, crc32, sha256, bfs-dijkstra, heap, richards, deltablue, havlak, cd, bounce, storage), probes g14, g15, g28 (and the need behind g01). Stage A alone covers the Int and Float kernels; stage B covers storage and the Str or tree elements of the C-tier programs.

**Reversal triggers.** (1) A bench kernel where heap allocation of a small fixed-size Vec costs more than 5 percent instructions:u against a stack array in the Rust twin's form: add `[T; N]`. (2) Stage A index access on matmul or quicksort stays above 3.0 times Rust (the report's bar) after lane 115's inlining (CD4 C3 records the measurement against this threshold; the threshold is fixed here and not changed after results exist): the cost model of section 4's lowering is wrong and is re-measured before stage B.

## 5. Recursive types in the C backend

**Decision.** The checker rules stay (R-OWN-8). In C, every type in a recursive group (a strongly connected set of type declarations that refer to each other through fields or variant payloads, after instantiation) becomes a pointer to a heap node with the L1 header (count and flags word, descriptor pointer with drop glue; VALUE_LAYOUT L1, L2). Types outside every group stay by-value C structs, so the C of existing programs does not change. Counted nodes are shared and immutable; `unique` recursive types use the same node with the count fixed at 1 and are freed by their owner. Rejected: boxing every struct (changes the C of every program and adds a count per value, inferred cost); unique-only recursion (binary-trees and persistent lists share subtrees); a tracing collector (not in the runtime design).

**Syntax.** None new: `enum Tree { Node(Tree, Tree), Leaf }`, `struct List { head: Int, tail: Option[List] }`.

**Semantics.** Immutable sharing: binding or passing a counted node retains it; the last owner's end releases it. Nullary variants (`Leaf`) are static nodes with the immortal bit (L2), so they cost no allocation. The shared bit makes counts atomic once a node is sent or captured by a spawn (L2). Drop is iterative (a worklist), so releasing a list of 10^6 nodes does not grow the C stack.

**Soundness.**
- Cycles: none can form. Counted nodes are immutable and built from existing values, and R-OWN-8 rejects a path through `Cell` (E0108). So counting reclaims everything (inferred from R-OWN-8's argument).
- Arenas: a heap node made by `new_in` would hold arena memory, so its type would carry a region (103.79) that today's checker does not track (ARENA_SOUNDNESS_DESIGN section 1, item 1). That would be a new fail-open path. So, before lane 112, `new_in` of a type in a recursive group is rejected (E0205, text widened to "resource or recursive type allocated in arena"). A later lane, after 112, allows it with `T@a` carrying the region, nodes freed with the arena, no counts (R-REG-5). That lane adds a counted type that holds arena memory, so it fires the 103.79 reversal trigger by design and needs its own decision.
- Shards: the shared bit rule is the one L2 already tests.

**C lowering.** `typedef struct N_Tree N_Tree;` forward declarations for the whole group first, then `struct N_Tree { rt_hdr h; unsigned char tag; union {...} u; };` and values of type `Tree` are `N_Tree *`. `Option[Tree]` is the pointer with NULL as `None` (L4). Retain and release are `static inline` with the shared-bit branch. Match reads the tag through the pointer. Release placement uses the existing owned-stack exit paths in cgen (inferred: the same paths that free `Bytes`).

**E-code cost.** 0. Widened text: E0205. Unchanged: E0108.

**Gaps closed.** RECTYPE in 6 programs (binary-trees, trie, deltablue, json, list, storage), probe g10 in C; with Option, the lists and tries of the C tier. Probe g26 (`struct Node { next: Node }`) lowers but has no finite value; a warning is a note, not this design.

**Reversal trigger.** Binary-trees in C at more than 3.0 times its Rust twin with the heap form, and the count traffic is the top cost by callgrind: then add the arena form first (lane after 112) and measure again before changing the node layout (L1 reversal trigger (c) applies to the header).

## 6. Order

1. Option and var parameters, in parallel (no shared code beyond the forms matrix; both small).
2. Recursive types (needs Option for `Option[List]` and the niche) and Vec stage A (needs `vec_pop: Option[T]`, section 3's index writes, and lane 115's inlined bytes access). Both change cgen type naming; run them one after the other, or in parallel and accept a rebase (inferred conflict in cgen.rs type emission).
3. Vec stage B (counted elements; needs the counting runtime of the recursive-types lane).
4. After lane 112 merges: arena forms (`new_in` of recursive types, `vec_new_in`) and deletion of the pre-112 E0202 and E0205 rejections.

Interaction with the arena lanes: none of lanes CD1 to CD5 waits for lane 112, because each rejects the arena case it cannot type yet (fail closed). Each adds its new forms to the generated forms matrix and to the lane 110 harness's grammar, so lane 112's oracle covers them.

## 7. Lane split

Lane numbers: 116 (CD1) and 117 (CD2) are taken (lanes/queue/116-option-builtin.md, 117-var-params-any-type.md). The queue also holds 110, 110b, 111, 112, 113 and 115. BACKLOG has no lane 118 to 121 reservation (grep, observed), so CD3 to CD6 use 118, 119, 120 and 121 if still free when they are written (check `ls lanes/queue lanes/done` first). Model tiers per the repo rules. Each lane: at most 5 blocking checks; everything else is a note.

Test surface: the tests of every CD lane are written on today's parameter surface (unmarked, `borrow`, `unique`, `var`). When the parameter-mode lanes (PARAM_MODE_DESIGN, PM-3) switch the corpus, `caiman-proto fix --modes` rewrites these tests with the rest.

Lane 112 note (recorded here; lanes/queue/112-arena-typed-regions.md is in the queue with no worktree, so a note row may be added there by the operator, not by this pass): lane 112's goal must type `Option[T]`, `Vec[T]` and field or element writes through a var root, because CD1 and CD2 reject their arena cases only as a stopgap and the CD6 lane deletes those rejections. Its C1 probe set and forms matrix must include them.

**Calculus word budget (blocking in every lane that edits the spec).** The gate's word_cap counts `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w`: 8,969 of 9,000 today (observed). The plan stays sound without raising the cap, because every lane ends at or below its own start count (a fixed rule: a lane whose net change is above zero stops and reports). Each lane offsets what it adds by deleting words in its own area. Default offset for every lane: delete the ok/fail example lines of the rules it edits where an existing rule test already covers them (2,705 of 7,582 CORE_CALCULUS words are code examples, observed; coverage per rule is unverified, so the lane checks it rule by rule). Estimated additions and named extra offsets (estimates, inferred, not measured):

| Lane | Net add (est.) | Named offset (besides the default) |
|---|---|---|
| CD1 | about 40 (Option in R-OWN-7/8 text, E0120 widening) | the Result-only phrasing it generalises; the worked example of R-OWN-7 |
| CD2 | about 30 (R-VAR-1, R-OWN-1 var-root case) | the "the one unique type is Bytes" sentences |
| CD3 | about 20 (recursive heap node note in R-OWN-8) | the cycle explanation sentence |
| CD4 | about 40 (Vec rows) | the `Counted` marker paragraph's Vec clauses |
| CD5, CD6 | about 10 each | per lane |

Order: CD1 and CD2 land before the parameter-mode lane PM-3 (PARAM_MODE_DESIGN), so no word is counted twice; PM-3 keeps builtin `own(x)` (DECISIONS 103.79), so it has no `own(x)` text offset and offsets itself from the parameter examples the new default makes redundant, ending at or below its own start count. Note: the owner may raise the 9,000 cap; the plan does not need it.

**CD1 option-builtin (S; no dependency).**
- C1 `Option[T]`, `Some`, `None` and the two patterns type-check, run in the interpreter and in C; g29 runs; exhaustiveness (E1407) and the Result payload rules (E0107, E0115, E0120 widened) have one rule test each.
- C2 `Some(x)` where the type of `x` can hold arena memory (Bytes or an arena holder) is E0202, and `Some(x)` of a counted type (which holds no arena memory, lane 122) is copied and accepted (one rule test each way); the forms matrix has rows for Some, None and both patterns, and a missing row fails the build.
- C3 `std/data.cm` `OptInt` users (data, io, json, their tests, examples/guide/15_testing.cm, examples/json_to_frames.cm, lanes/done/036-results/R5-b/solution.cm) migrate to `Option[Int]` and OptInt is deleted; the name rule of section 2 holds (a user enum variant named Some or None shadows the builtin; a struct does not; mat_3 `Opt` and r1_t02_impl_named_some.cm keep their verdicts); the mono.rs `Option$<R>` enum is deleted; the registry programs listed in section 2 (trt_6_run_registry.cm, kernel_registry.cm, kernel_match.cm, broker_registry.cm and every other test that mentions a registry) pass with identical stdout and exit code in the interpreter and in C; corpus sweep: only listed files change verdict, emitted C byte-identical for programs with no Registry and no Option.
- C4 Error codes stay 120, keywords 29, contextual words unchanged by this lane, and calculus plus concepts words are at most 9000 and at most the count before the lane (blocking; see the budget table and its default offset, stop and report if it does not fit); ERROR_CODES.md and CORE_CALCULUS.md updated in the same commit.

**CD2 var-params-any-plain (S; no dependency).**
- C1 g25 runs in the interpreter and in C and prints `2 1`; a `var` parameter of struct, Int and Float type works; field writes through a var root work at depth 2.
- C2 R-VAR-4 aliasing (`f(t, t.prio)` with `f` taking `var`) is E0118 and escape of a var struct parameter is E0103, each with a rule test.
- C3 Before lane 112, a field write of an arena-tagged value into a var root of another arena or no arena is E0202 (rule test plus forms-matrix row).
- C4 Corpus sweep as CD1 C3; codes, keywords and contextual words unchanged by this lane; calculus words at most the count before the lane.

**CD3 recursive-types-c (L; after CD1).**
- C1 g10, `bench/algos/tierB/bintrees.cm` and a `List` with `Option[List]` tails run in C with the same output as the interpreter, ASan and LSan clean (no leak, no use after free).
- C2 Releasing a 10^6-node list and a depth-10^5 tree does not overflow the C stack.
- C3 `size_of(Option[Tree]) == size_of(Tree *)` in the generated C (niche), and nullary variants allocate nothing (allocation count from `CAIMAN_STATS`).
- C4 Sharing across shards: a counted tree sent to another shard (the probe: a 3-shard send of one tree, `bench/algos/gaps/` style, named `cd3_shared_tree` in the lane's tests) passes the L2 test: ThreadSanitizer run clean (a `-fsanitize=thread` build of the generated C, runtime/tests style) and `CAIMAN_STATS` reports live blocks 0 at exit (rt_stats.h has no per-object count, so no new counter is in scope; the check is live blocks, not a per-tree count). The runtime header work this needs is in scope and in the size estimate: the L1 header and the L2 shared bit in `runtime/rt.h` and `rt_alloc.h`, retain and release (`static inline`, shared-bit branch) and the iterative drop worklist. Today runtime/ has no retain or release for counted values (grep, observed), so this is new runtime code, not a cgen-only change; the L effort includes it.
- C5 `new_in` of a recursive type is E0205; emitted C is byte-identical for every program with no recursive type.
- Note (not blocking, tested in C1): moving a unique payload out of a heap node by a match needs per-field drop handling: the node is freed with the moved field excluded from its drop glue (R-OWN-11 take-out), and the other fields are released once. A test moves a unique `Bytes` payload out of a node and checks LSan clean and no double free.

**CD4 vec-stage-a (L; after CD1, CD2 and lane 115 merged).**
- C1 g14, g15, g28 run in C and the interpreter; literals, index read and write, `v[i].f = e`, push, pop, fill, swap and clear each have a rule or run test; out of range is E1410 in both executors.
- C2 A non-plain element type is E0111; R-VAR-4 and R-SLC-2 cases on a Vec root are E0118; an element type that can hold arena memory (Bytes or an arena holder) is rejected (E0111, or E0202 at a push, write or literal sink), with forms-matrix rows (rule tests).
- C3 matmul and quicksort rewritten on `Vec[Int]` are measured in instructions:u against their Rust twins and the ratios recorded in the handoff; the recorded value is compared with the 3.0x threshold of the reversal trigger in section 4 (set before start, never changed after results exist); a ratio above 3.0x is recorded as a trigger fired, not hidden.
- C4 ASan clean on the Vec tests in C; a Vec freed on every exit path (return, `?`, cancellation) shown by a leak test.
- C5 Codes 120, keywords 29, contextual words unchanged by this lane; spec rows updated in the same commit; calculus words at most the count before the lane.
- Dependency note: lane 115 (bytes access fast path, the `static inline` bounds-checked access) must be merged first, because C3 measures index access after its inlining.

**CD5 vec-stage-b (M; after CD3 and CD4).**
- C1 `Vec[Str]`, `Vec[Tree]` and `Vec[Option[Tree]]` run in C, ASan and LSan clean; element drop releases each count once. (`Vec[Str]` is done by lane 452, B-888, with each stored Str pinned; `Tree` and `Option[Tree]` are not.)
- C2 storage (or its kernel) builds and runs; output equals the interpreter's.
- C3 Push, pop and overwrite of a counted element retain and release exactly once (count test on a probe).
- C4 Stage A kernels' instructions:u do not rise more than 2 percent (pointer-free elements take no count path).

**CD6 arena-data-forms (M; after lane 112, CD3, CD4).**
- C1 `new_in` of a recursive type and `vec_new_in(a)` type as `T@a` and `Vec[T]@a`; the pre-112 E0202 rejection of CD1 and CD2 and the E0205 case of CD3 are deleted.
- C2 The lane 110 harness, with the new forms in its grammar, reports zero BUG_ASAN and zero BUG_DIFF on the gate seeds and one 20x nightly.
- C3 binary-trees with one arena per tree runs in C, ASan clean, and its instructions:u are recorded against the heap form.
- C4 Codes, keywords and contextual words unchanged by this lane.

## 8. Unverified claims

- That R-VAR-3 and R-VAR-4, written for `Bytes`, need no new text for struct and Vec roots (CD2 and CD4 test it).
- That postfix and primary `[` in expressions clash with no planned explicit type-argument syntax.
- The word-budget table of section 7 (net additions per lane) is an estimate, not a measurement; only the 8,969 total is observed.
- The cost claims (one allocation per literal, the 2 percent bound in CD5, count traffic as binary-trees' top cost) are hypotheses; no measurement exists.
- The program-level gap counts for the 23 spec-only programs come from the report author's assessment, not compile results.
