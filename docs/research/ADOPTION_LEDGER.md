# ADOPTION_LEDGER: outside techniques, ranked against where our cycles go

Status: current
Area: research
Covers: docs/research/RESEARCH_SURVEY.md, runtime/rt_trace.h, prototype/src/cgen.rs, prototype/src/mir_opt.rs, bench/primitives/predictions.json

**Status:** research harvest for DECISIONS 103.17, 2026-10-12. Nothing built or measured here; DECISIONS.md wins any conflict. First-cut ranks are proposals for Fable and the owner.

**Evidence classes.** S vendor or project documentation, R independent writing, P paper (abstract only unless stated), M measured by us (repo file named), U memory, unverified (not opened this session). Every URL below was opened this session unless marked U. WebFetch summarises pages with a small model, so S/R/P claims are "as summarised". All gains are estimates (unverified) unless an M or a quoted source number is given.

**Sources opened (URLs).** llvm.org/docs/{Coroutines,Passes,Vectorizers,LangRef}.html (LangRef first 100k characters); clang.llvm.org/docs/{ThinLTO,AddressSanitizer}.html; gcc.gnu.org/onlinedocs/gcc/Common-Attributes.html; github.com/{AliveToolkit/alive2, google/souper, intel/yarpgen, csmith-project/csmith, microsoft/snmalloc, rui314/mold}; microsoft.com/en-us/research/publication/{mimalloc-free-list-sharding-in-action, perceus-garbage-free-reference-counting-with-reuse}; tmandry.gitlab.io/blog/posts/optimizing-await-1; github.com/bytecodealliance/rfcs/blob/main/accepted/cranelift-egraph.md; arxiv.org/abs/1807.06735 (BOLT); research.google/pubs/autofdo-automatic-feedback-directed-optimization-for-warehouse-scale-applications; go.dev/blog/pgo; rustc-dev-guide.rust-lang.org/{mir/optimizations,queries/incremental-compilation}.html; salsa-rs.github.io/salsa; ccache.dev/manual/latest.html; ABCD via search summary (homes.cs.washington.edu/~bodik/ucb/research/pldi00.html). Rows name the source; "survey Tn" = docs/research/RESEARCH_SURVEY.md (secondary).

**Licences.** LLVM: Apache-2.0 with LLVM exception (the owner's note; the pages opened did not state it). Alive2 MIT, mold MIT, snmalloc MIT, YARPGen Apache-2.0, Souper Apache-2.0 (all as summarised). Csmith: licence not stated on the page. GCC (GPLv3 with runtime exception, U): no GCC code is proposed; only documented attributes are emitted and ideas are reimplemented from papers.

## 0. Where the cycles are (sets every rank)

- Broker Produce 100: 10,320 user instructions (twin 3,234); kernel is 85.6 percent of wall on W, so user-space items are bounded by about 8 percent on H1 (M). CRC 3,279 is the floor.
- Allocation map (lane 020, M): state-machine frames are 99.2 percent of zeroed bytes and 4 of 5 allocations per Produce; `produce_body` frame 3,208 B, `fetch_body` 4,656 B. Per-connection leak 708 B.
- Lane 021 (M): the checked-arithmetic form (`__int128` to overflow builtins) cut K1 41.0, K2 46.8, K4 40.3 to 53.1 percent, Produce 3.5, Fetch 6.0 percent. `restrict` on `var` slots: 0.00 percent everywhere. Lesson: the cost is in the shape of what we emit, not in missing exotic passes; the kernels are where user-space quality shows.
- Tree: user functions are emitted without `static`; `rt_fail_s` in `runtime/rt_trace.h:70` is `static inline void` with no `noreturn`/`cold` (the bench `prim.c` copy has both); `mir_opt.rs` has only dead-block and copy propagation and says "no inliner"; no backend consumes MIR yet.

## 1. Candidates

Lever status comes from the coordinator's audit (Runtime 16 applied, 4 partial, 8 not done; Language 3/3/8; Compiler 0/4/14) and I re-verified those marked (v). **Audit correction:** C1 (native-width overflow lowering) landed in lane 021 (PROFILE_L021, v), so Compiler is at least 1 applied. "Std test" = prediction registered first (87.2, `bench/primitives/predictions.json`), callgrind instructions A/B on K1 to K4 and broker Produce/Fetch (3 repeats, spread reported), corpus under ASan+UBSan, `arith_edges`; only the metric and falsifier are listed per row. Cost S under a week, M two to three, L more.

### A. Generic compiler optimizations

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain (unverified) / cost | Proof: std test, falsifier | Rank |
|---|---|---|---|---|---|---|
| A1 | Emit proven facts as C attributes: `pure`/`const` from empty effect sets, `nonnull`, `returns_nonnull`, `malloc`/`alloc_size` on `rt_alloc`, `cold`+`noreturn` on failure paths, `access`, `assume`. Prereq: FnFacts effects (exist). | GCC attributes (S, semantics read) | 103.16 tier 1: not done, no lane queued (v) | K1-K4 0 to 3 percent; broker under 1 percent (L021 `restrict` gave 0.00). S | K1-K4 instructions; stop if under 1 percent on all | **Adopt now** (one lane; same facts become LLVM attributes later) |
| A2 | Split-pointer internal ABI so `borrow Bytes` gets `const uint8_t* restrict p, n`. Prereq: emitter ABI change. | LangRef `noalias` (S); L021 (M) | PERF_LANG #1, L021 "next": partial | Small until a loop reads one buffer and writes another; M | K2 decode, Produce parse group; falsifier under 1 percent | Queue (after K2 full size) |
| A3 | MIR inliner for small non-recursive, effect-free callees; bottom-up over call graph; cross-module via interface HIR bodies; cost threshold, later PGO-raised. Prereq: MIR (exists), FnFacts. | LLVM `inline` (S); rustc dev guide: optimise generic MIR once, LLVM does less (S); Go PGO: hot-site inlining beyond threshold (S) | C4: not done (v: `mir_opt.rs` header) | R-C about 0; Cranelift deficit 3 to 8x is "no inliner" (spike, non-final, SQUEEZE_COMPILER s0); M | R-CL/R-C ratio on K1-K3: falls under 2.2x or the deficit is not calls | **Adopt now** (precondition of any direct backend, 69.3b) |
| A4 | SROA on MIR: split by-value aggregates (`rt_bytes {p,n}`, `Result`, enum payload) into scalar locals. | LLVM `sroa` (S) | none; partly C6 | R-C 0 (gcc does it); R-CL maybe real; M | R-CL K1-K4 instructions | Later (at the bake-off gate) |
| A5 | GVN/CSE and LICM on MIR driven by purity: hoist `bytes_len`, pure calls, loop-invariant `Check`. | LLVM `gvn`, `licm` (S); Cranelift egraph RFC: scoped elaboration subsumes GVN and LICM; prototype run time -13 percent, compile +1 percent on SpiderMonkey, -3/-15 on bz2 (P, own prototype); survey T17 later reports +2 percent run time, +7 to 8 percent compile (R) | C5, L14: not done | R-C about 0; R-CL 0 to 10; M | K1 on R-CL; compile-time share of pass under 10 percent of front end | Later |
| A7 | Vectorization enablers: `restrict` and no aliasing remove the runtime overlap check; `#pragma clang loop` hints on LLVM route; no own vectorizer. | LLVM Vectorizers (S: runtime pointer checks, pragmas, `switch` blocks vectorization) | PERF_LANG s2.1: not done | K1 only; unmeasured; S | K1 full size, vector instruction count; falsifier under 5 percent | Later |
| A8 | Bounds-check elimination by demand-driven range analysis on SSA/MIR (`Check(Bounds)` against `bytes_len`). Prereq: 33.7 loop form, MIR. | ABCD: removes 45 percent of dynamic bounds checks on average, under 10 analysis steps per check (P, Java benchmarks) | C5, L9: not done | Broker under 1 percent (PROFILE_B1, M); K1 -0 to -10 percent R-C; M | K1 checks on/off (flag does not exist yet) | Queue (MIR-O1a) |
| A9 | Overflow-check elimination from induction-variable ranges and type ranges. Checked arithmetic is where K1/K2 spent 41 to 47 percent (L021, M), so the check form matters more than assumed. | LLVM `indvars`, `correlated-propagation` (S, the latter not described) | C5: not done | K1/K2: unknown, upper bound the remaining check cost; M | K1 overflow-checks-off build vs on; threshold is DECISIONS 103.65 (the one check-elimination threshold: under 3 drop, 3 to 10 bounded loops only, above 10 MIR pass) | Queue |
| A10 | Self tail call to loop. Plain recursion is a heap-frame state machine (22.3), so a self tail call currently allocates a frame per iteration. | LLVM `tailcallelim` (S) | none | Recursive kernels only; unmeasured; S | New K-recursion kernel, frames per call | Queue |
| A11 | Devirtualization of sealed `dyn`/Registry to `switch`; PGO-guarded type check + direct call. | Go PGO (S) | C8: not done, A7-gated | Broker 0 today; registry within 3 percent of `match` (SQUEEZE_COMPILER) | K-dispatch | Later (A7) |
| A12 | PGO on the C route (`-fprofile-use`) and LLVM route. | Go: 2 to 7 percent CPU, 3.8 percent on its own benchmark (S); AutoFDO 10.5 percent geomean, 85 percent of FDO gain from sampling (P, Google fleet) | C27/88.3: not done; registered under 10 percent, P 0.6 | Fleet numbers do not transfer: our user space is 3 to 15 percent of wall. S | Produce/Fetch instructions and K1-K4, train/test split to avoid overfit (36.3) | Queue (one experiment) |
| A14 | BOLT post-link layout. | BOLT: up to 8.0 percent on data-center binaries over PGO+LTO, up to 20.4 percent on GCC/Clang (P, large binaries) | none | Our hot path is about 10k instructions per request in a small binary; i-cache is not the cost. | none | **Reject** (revisit if hot text exceeds L2) |
| A15 | ThinLTO idea: per-module summaries plus import budget, parallel backends. As a tool it needs lld/gold plugin we lack (C25: absent). The idea is what interface-file HIR bodies already do. | ThinLTO docs (S: summary index, cross-module import, parallel backends, cache) | C25, C21: not done | Cross-module inlining without whole-program IR; M | A3 cross-module vs per-package IR within 5 percent (C25 rule) | Queue (idea only; no tool) |
| A18 | Dead frame-store elimination: drop stores to frame slots dead after the next suspend. | LLVM `dse` (S; local to a block only) | C2/C7 text: not done | Part of the frame work (B1) | frame stores per Produce | Queue with B1 |

### B. Coroutines and state-machine lowering

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain (unverified) / cost | Proof | Rank |
|---|---|---|---|---|---|---|
| B1 | `suspend_lower` with liveness: a frame holds only locals live across a suspend; split the huge request loops out of `produce_body`/`fetch_body`. Prereq: MIR, liveness. | LLVM switched-resume spills only values live across suspends (S); rustc: size is the max over suspend points, not the sum; Fuchsia futures over 400 kB before it (R) | C2/R5: not done (v: frames still 99 percent of zeroed bytes, lane 020 M); lane 029 queued for the loop-split half | Removes up to 6.4 KB (Produce) and 8.8 KB (Fetch) zeroing per request (M); about 1,000+ instructions estimate. M | Frame bytes per site (`alloc_run.py`) and Produce instructions; falsifier: zeroed bytes stay above 2 KB | **Adopt now** |
| B2 | Slot overlap: locals that are never live together share frame bytes (interference colouring per suspend point); avoid moving locals between states. | Mandry (R: overlapping locals, no before/after sizes given) | C2: not done | Beyond B1, shrinks the largest frames further; M | frame size test on one program | Queue with B1 |
| B3 | Size-inlining: a callee's frame is part of the caller's frame and called directly; scheduler only on a real suspend. | Mandry: early futures grew "exponentially" per await level without it (R); LLVM retcon: frame in caller-provided buffer (S) | C2, R18: not done | Scheduler+dispatch 944 instructions, about 9.7 percent of cycles (PLAN_PERF_V1, M) | `rt_step_dispatch+rt_run_task+frame alloc` under 4 percent of Produce | **Adopt now** (A4) |
| B4 | Lazy frame: run on the caller's stack until the first suspend actually executes, then materialize the frame. | Design from C2 "return to the scheduler only on an actual suspend"; LLVM coro HALO elision (S) | none | Unknown: needs the dynamic share of calls that never suspend; counters R38 not complete | Count calls that never suspend per request first | Queue (measure first) |
| B5 | Stackful coroutines or segmented stacks for deep recursion. | none opened (U) | 22.3 decided; COMPILER_ARCH s7 "bounded-stack reversal" | Breaks determinism/simulator and cancellation points | none | **Reject** (decided) |
| B6 | Per-function size-class frame pool, unzeroed where definite assignment is proven by MIR liveness. | LLVM retcon/async ABIs (S) | R5, R4: not done / applied for Bytes; lane 029(2) queued | 12 to 20 instructions per pop (SQUEEZE_RUNTIME, estimate) | Produce zeroed bytes; allocations per request | **Adopt now** (lane 029) |

### C. Memory and allocation

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain (unverified) / cost | Proof | Rank |
|---|---|---|---|---|---|---|
| C1 | Free-list sharding, page-local lists, header-free size classes. | mimalloc paper: +7 percent over tcmalloc, +14 percent over jemalloc on redis (P, authors) | R2: rejected as priority (94.4) | The pool cut cost per block not count (PLAN_PERF_V1); removing allocations wins (90.3c). | Revisit when allocations/request <2 | **Reject** now |
| C2 | Message-passing remote free (one atomic per batch of frees). | snmalloc (S, no numbers) | R26-R29: not done, gated by R24 | Only for multi-shard | Ping-pong gate R24 | Later |
| C3 | Region/arena with `reset`, bump pages returned on pop. | survey T10 (R: bumpalo docs) | L1/R6 contested, defer to B6 decision | Fetch plan's allocations; Produce nothing | allocation count after B1 | Later |
| C4 | Escape analysis to stack for non-escaping small values. Ordering: inliner first (Go's inlining enabled stack allocation). | Go PGO (S) | C6/L2: not done | Broker about 0 after frames (lane 020: one non-frame site per request); K2 has 10 allocations for 10,000 records (bench/alloc/kernel_k2_small.json); it copies 119 bytes per record and does not allocate | K2 allocation count | Later (after A3, K2 data) |
| C5 | Perceus precise RC with reuse. | Perceus (P, no numbers on page); survey T8 | L18/#13: rejected | 0 to 2 percent (T8) | none | **Reject** (reopen for a tree-heavy self-hosted compiler) |
| C7 | Non-atomic shard-local RC, borrow inference to elide count pairs. | survey T9 (S only, unverified) | C7/P2: not done | K2/K3 counts -40 to -60 percent if counted values appear | RC gate 15 percent | Later (P2) |

### D. Compile speed

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain (unverified) / cost | Proof | Rank |
|---|---|---|---|---|---|---|
| D1 | Salsa/red-green queries: early cutoff when a recomputed result is unchanged. | Salsa (S), rustc red-green (S: results hashed, serialization is costly, so only hashes saved) | 41.3 rejected | Our interface hash already cuts off; front end 3.6 us/line (M) | LSP latency miss triggers it | **Reject** (trigger recorded) |
| D2 | Content-addressed object cache keyed by MIR hash (or emitted C hash on R-C), manifest of inputs, remote option. Avoid ccache's known misses: absolute paths, timestamps, `__FILE__`. | ccache (S: direct vs preprocessor mode, remote storage) | C21: not done | 3.8 of 5.04 s was one gcc chunk (M), so only unchanged chunks gain; S for C hash cache | four edit kinds timed (72.2), byte-identical objects on a hit | Queue (A5b; C-hash cache earlier) |
| D3 | Parallel codegen units in waves; process pool `opt|llc`. | ThinLTO parallel backends (S); survey T20: rustc `-Zthreads` claims vary (S) | C22: not done | Pooled scaling 2.0 to 2.4x under load (M, non-final) | quiet `-j` scaling | Queue (A5b) |
| D4 | Cranelift as dev backend. | survey T17 (R: LWN self-build 29.6 vs 37.5 s) | 41.4 decided; 94.2 gated | 3 to 10x faster dev builds (survey estimate) | P3 gate | Decided |
| D5 | Declarative rewrite rules (ISLE-style) for MIR peepholes instead of hand-written passes. | egraph RFC: easier to verify, contribute; fuel needed (P) | none | Maintainability and E1 link | one rewrite family under test | Later |
| D6 | Fast linker (mold, wild, lld). Link is the incremental floor (about 1 s). | mold README: 4.9x lld, 1.9x wild, medians (S, vendor, MIT); not installed (C23, v) | C23: not done; owner question | Saves part of the 1.0 s link floor | one-function rebuild link time | Queue (ask owner to install) |
| D7 | Emit less text: per-module runtime declarations, minimized frames. | M (C12: 22 percent saved per chunk header) | C11-C13: partial | 100k C text at most 0.6x today (A4 criterion) | emitted bytes at 100k | **Adopt now** (inside A2/A4) |

### E. Correctness tooling

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain / cost | Proof | Rank |
|---|---|---|---|---|---|---|
| E1 | Translation validation for MIR passes: refinement check of each rewrite on small functions (SMT), counterexample on failure. Alive2 itself checks LLVM IR only and not interprocedural changes, so it validates the LLVM release route's `opt`, not our passes. | Alive2 (S, MIT) | 41.7 soundness plan: partial | Catches pass bugs before they reach corpus; L | a planted-bug mutant of the inliner is caught | Later (with A3) |
| E2 | Random program generator with value-range tracking to keep UB out, print a hash of final state, compare engines. Caiman's overflow is a defined panic, so the generator needs less range tracking than C. | YARPGen: more than 260 bugs found in other compilers (S); Csmith (S) | lane 026 queued (v) | survey T30 falsifier: under 1 bug per CPU-hour in week 1 | bugs per CPU-hour | **Adopt now** (lane 026) |
| E3 | Sanitizers in the matrix: ASan about 2x slowdown (S), UBSan, LSan; TSan for multi-shard code. | ASan docs (S) | applied (L021 C1); TSan gated | already paying | n/a | Decided |
| E4 | Differential matrix: interpreter, C -O0/-O2, restrict on/off, MIR O0/O1, later Cranelift/LLVM, shared conformance suite (103.15). | L021 (M) | applied for C; backend-parametric tests not done | cheap, high yield | trace hash equal | **Adopt now** (extend per backend) |
| E5 | Mutation testing of MIR passes (mutate the pass, corpus must fail). | lane 004 method (M) | partial (checker only) | M | kill ratio 95 percent | Queue (with A3) |

### F. Language-level facts

| ID | Technique, fit, prerequisite | Source (class) | Overlaps lever: status | Gain / cost | Proof | Rank |
|---|---|---|---|---|---|---|
| F1 | `restrict`/`noalias` from E0118 on `var` slots. | L021 (M) | PERF_LANG #1: applied; 0.00 percent | none measured | done | Applied; keep as soundness-proved fact |
| F2 | LLVM-route facts: `noalias`, `nonnull`, `dereferenceable(n)`, `align` on slices, `!range`, `nsw/nuw`, `!invariant.load`. | LangRef (S; `noalias`, `nonnull`, `dereferenceable`, `align` read; `!range`, `!invariant.load`, `nsw` not read, U) | D4 of SQUEEZE_COMPILER: not done | LLVM route only; C route 0 | K1-K4 R-LL vs R-C | Later (A8) |
| F3 | Compile-time evaluation: `const` over `const`, sizes for `[T;N]`, budgets. | Zig comptime (U) | PERF_LANG #3: not done | 0 instructions; unblocks C6 and budgets; S | static total derived | Queue |
| F5 | Closed-world internal linkage: emit `static` for every non-exposed function so gcc may clone, specialise constants and drop dead code. User functions currently have none (v). | GCC attributes page does not cover linkage (U) | PERF_LANG #2 facts: not done | R-C: gcc already sees one TU, so 0 to 2 percent; large only with split chunks (`--emit-c-split`) | split-C build instructions on K1-K4 | Queue (S) |

### G. I/O and runtime strategy

| ID | Technique | Source (class) | Overlaps lever: status | Rank |
|---|---|---|---|---|
| G1 | io_uring (multishot recv, zero-copy receive) | survey T3, T4 (S, vendor and anecdote) | R13: contested; 94.3 no reactor | **Decided: no** (null-server experiment only) |
| G2 | `sendfile`, cork | survey T5 (S) | R15: applied locally (B5b: syscalls 3.01, Fetch system time 243 to 38.8 us, M) | Decided, applied |
| G3 | Thread-per-core | survey T6 (R: independent Redpanda and Iggy accounts) | R24, R30, 94.1: gated | Decided: gated |
| G4 | Batching: `recv_many`, group commit, one `read` per burst | survey (S) | R21, R36: not done | Queue (B5/B6) |
| G6 | Vectored `writev`/`MSG_MORE` for Fetch headers | SQUEEZE_RUNTIME s2 | R15: partial | Queue with G2 follow-up |

## 2. Eight best candidates (first cut)

1. **B1 + B6** frame minimization and unzeroed pooled frames: the only broker item the profile points at (frames 99 percent of zeroed bytes).
2. **A3** MIR inliner for small pure functions: precondition of every direct backend.
3. **B3** direct step calls and size-inlined frames (scheduler 944 instructions).
4. **A1** C attributes from checked facts (incl. `cold`/`noreturn` on failure paths): one cheap lane.
5. **E2** generator-based differential testing (lane 026).
6. **E4** backend-parametric conformance matrix (103.15).
7. **A9 + A8** overflow and bounds check elimination: lane 021 showed check shape dominates kernels.
8. **D7 + D2** less emitted text, then a content-addressed cache.

## 3. Attractive but probably not worth it

1. **mimalloc/snmalloc-class allocator (C1, C2):** allocation count, not cost per block, is the lever (90.3c).
2. **BOLT, AutoFDO (A14, A12):** big-binary layout wins; our hot path is tiny and 85 to 97 percent kernel.
3. **Perceus reuse (C5):** buffers, not trees; 0 to 2 percent.
4. **Salsa-style queries (D1):** interface hashing already gives early cutoff.
5. **Own loop passes or a vectorizer (A7):** the backends do them; `restrict` bought 0.00.

## 4. Squeeze levers not done and what outside work supports or contradicts them

- **C2 frames/direct calls:** supported by LLVM spill-only-live and rustc max-over-variants layout; adds slot overlap (B2). No contradiction.
- **C4 inliner, C6 allocation elimination:** supported by rustc and Go (inlining unlocks stack allocation), which fixes the order; lane 020 says the broker has nothing left outside frames.
- **C5 range checks:** ABCD supports (45 percent of dynamic checks, Java); our broker contradicts in size (under 1 percent), kernels decide.
- **C7 Perceus/borrow elision, C9 safepoints, L7/L8:** no outside number opened; survey T8/T9/T22 are S only.
- **C8 devirtualization:** Go PGO supports the guarded form.
- **C25-C28 PGO:** Go 2 to 7 percent, AutoFDO 10.5 percent; contradicted for us by the kernel share. Keep the registered under-10-percent prediction.
- **C21-C23 caches, parallelism, linker:** ccache, ThinLTO describe mechanisms; mold gives a vendor number.
- **R5 pooled frames:** supported by B1/B6. **R21 timers, R36 group commit:** nothing opened. **R2 pool (rejected):** mimalloc's 7/14 percent on redis is another regime; stays rejected.

## 5. Open questions

1. Does `restrict` ever pay once buffer-level ABI exists (A2), or is it 0.00 everywhere on gcc?
2. What is the dynamic share of calls that never suspend (B4)? Needs the R38 counters.
3. Egraph evidence conflicts (RFC -13 percent run time vs survey +2 percent): which holds on our MIR shape, and do we need A5 at all?
4. Can the user-space share ever show on W wall clock, or do we judge only on K1-K4 instructions?
5. Is `-fuse-ld=mold` allowed to install (owner)?
6. Audit mismatch: is C1 counted as applied (lane 021) in the lever audit?
7. LangRef `!range`, `!invariant.load`, GCC `__builtin_assume_aligned` semantics were not read; verify before F2/A1.
