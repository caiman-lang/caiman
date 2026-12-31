# Arena soundness: design review and recommendation

Status: current
Area: design
Covers: arena checker

Date: 2026-10-15. Question: which rule makes the arena checker sound, at what migration and performance cost, and how is it shipped and proven. Read-only review: no compiler source changed, no commit.

Labels: (observed) run in this session; (source) read in a file; (inferred) reasoning, not run. Binaries: main 561bf5b and the lane 035 worktree at 90571dd, each built with cargo build --release into a scratch target outside both trees. Prototype checkers were built from git archive copies in the session scratch directory (not committed); section 6 says how to recreate them.

Inputs: docs/reviews/ARENA_ESCAPES_CLASSIFICATION.md (F1 to F4, 13 class-A escapes, 216 trait-free probes); lanes/done/035-OPUS-IMPL-REVIEW.md and DECISIONS 105.1 to 105.16 in the lane 035 worktree (not on main); docs/spec/CORE_CALCULUS.md section 2; prototype/src/types.rs, prototype/src/cgen.rs, prototype/src/interp.rs, runtime/rt_arena.h, runtime/rt_bytes.h; lanes/queue/110-arena-fuzz-harness.md (the fuzz harness lane, already queued).

## 1. The unsoundness model (10 lines)

1. Only two things die at an arena's end in C: every Bytes buffer made by bytes_new_in (rt_arena_free releases it) and the arena object behind the handle. Struct values made by new_in are C copies that hold no arena memory, and a Cell holds a pointer to a heap copy (source: rt_arena.h, cgen.rs). The interpreter never frees (Rc), so it prints plausible values for every escape (B-655 in the lane backlog).
2. In the checker, the arena of a value is an optional name tag beside its type (V.region, Var.region), set by a forward pass. None means "no arena, free to go" (F1).
3. A few producers set the tag (bytes_new_in, new_in, a variable read, a holder field read, Cell get, a call with a T@a result). Every other expression form must copy or join it by hand; a form that forgets drops it.
4. Sinks (block tail, return, outer var, struct literal, Cell set, send, spawn) compare the tag. A dropped tag passes every sink.
5. The handle is a first-class value of type arena with no tag (F2): it can leave its block and allocate in a dead arena.
6. T@a signatures are trusted (F3). The call site relabels the result with the argument's arena, and the body is not checked to produce a value of a. The nesting of two arena parameters is unknown, so declaration order stands in for it.
7. Arena identity is a name or a position (the regions vector, the name-keyed is_regions table, made-up ids), not a type (F4).
8. An escape is any path from a producer to a sink on which the tag is dropped, relabelled or compared under the wrong identity. That set of paths grows with every expression form and rule, so per-path patches cannot converge.
9. Observed: 108 of the 216 trait-free probes are heap-use-after-free on main. 10 still are on lane HEAD, after ten review rounds, each of which found new escapes.
10. So a sound fix must put the region in the type, so that a forgotten case is a type error (fail closed), and must remove the facts that cannot be checked locally: handle values and the nesting of arena parameters.

## 2. Options

### 2.0 What was measured, and how

- Migration (observed): an approximate prototype of option (a), three insertions in a copy of the checker. LEXA-S: a signature with an arena parameter or an @ region is an error. LEXA-H: a read of an arena-typed name as a value is an error (bytes_new_in and new_in take the name without evaluating it, so their first argument is exempt). LEXA-O: a value with a real arena tag passed to a non-borrow, non-var parameter of a user function is an error. All reuse E0202. The prototype keeps main's fail-open taint for LEXA-O, so it can undercount rejections. It is a migration and probe counter, not the design.
- Probes (observed): all 216 trait-free probes (the p directories of the lane's scratch r035e to r035i). Each is run on main's binary and on the prototype. An accepted one is built with gcc -O0 -g -DRT_FRAME_POISON -fsanitize=address,undefined and run.
- Performance (observed): instructions:u from perf stat (-r 5; deterministic to under 0.01 percent). Cycles were too noisy on this host (plus or minus 20 percent), so they are not used. C from main's --emit-c at gcc -O2 -fpeel-loops (tools/default_cflags.txt) unless stated.

### 2.1 Comparison

| | (a) lexical regions, typed | (b) full region types | (c) fail-closed tags | (d) hybrid: typed regions plus second-class arena parameters |
|---|---|---|---|---|
| Rule | The handle is not a value. No signature names an arena. T@a is part of the type and passes only as borrow or var, or as a copy when T holds no pointer. | Every pointer type carries a region variable. Region parameters are independent of handles, there are region-polymorphic structs, and parameters declare outlives constraints. | Keep today's tag. An unknown tag on a pointer-holding value is rejected at every sink. Every parameter (borrow included) gets a pseudo arena. The handle is passable only as a bare name. | As (a), but an arena parameter may name a region in its signature. Each parameter is a rigid region, distinct from the others, that outlives the body. A call substitutes the caller's bare arena names. |
| Soundness argument | Yes, half a page (2.2). Lexical scoping plus typing; one assumption: borrow soundness. | Yes, from the literature (Tofte-Talpin, Cyclone), but needs region inference or annotations. | None. It closes missing tags (F1) but not wrong tags: relabelling (F3), order-based nesting (F4, lane B-663 still a use-after-free at lane HEAD), handle values (F2). | Yes: (a) plus a parametricity lemma (2.3). The extra parts (substitution, rigid regions) are where F3 lived. |
| Probes (216) | Prototype: all 108 use-after-free probes rejected (105 by LEXA-S or LEXA-H, all 108 by LEXA-O). 1 probe still accepted, ASan clean. Observed. | Not run (inferred: same as (d)). | Closest existing code is lane HEAD: 10 use-after-free remain. Observed. | Not run (inferred: the 104 probes that use parameters must be caught by typing, not syntax). |
| Migration, main (769 accepted programs) | 1 program (rule_tests_reg_3_ok_result_in_the_callers_arena.cm), plus the R-REG-3 entries in rule_tests.rs and mutation_tests.rs. 3 without the pointer-free copy rule. Observed with the prototype. | 0 if `a: arena` stays the binder. New syntax for outlives. Inferred. | 0. Inferred. | 0. Inferred: reg_3_ok stays valid, and sum(t: Tree) is a pointer-free copy. |
| Migration, lane (1289 accepted) | 233 raw: 223 generated forms-matrix programs (generator change) and 10 hand-written. The copy rule restores 4 of them, leaving 6 hand-written (reg_3_ok, trt_8, a11_ok, h_ok, r2_f04, r5_two01_ok). Observed, except the 4, which are inferred. | As (d). | About 0. Inferred. | About 65 generated (rows that pass an arena buffer to a unique parameter) plus about 2 hand-written (a11_ok, trt_8). Inferred from the prototype's tags. |
| Runtime performance | 0 for every program accepted before and after: the change is checker-only, and cgen uses the region name only as new_in's handle (source). Rewrites cost up to +3.5 percent instructions in the worst micro-kernel (2.4). | 0 (same reason). | 0. | 0. |
| Calculus words (cap 9000) | Drafted R-REG-1 to R-REG-3: 154 words against 155 now (net -1). | Larger: outlives syntax and region variables, estimated +60 to +120 words. Needs a contextual word ("within"), but the contextual_words ratchet is already over its cap (12 of 10) and may not grow. Blocked. | 0 to +15. | Drafted: 156 words (+1). Dropping "bare" makes it 155 (net 0). |
| Error codes (cap 120) | 0 new: E0201 (handle not a bare first argument), E0202 (a type mentioning a leaves its block), E0203 (new meaning: an arena in a signature), E0204. | Likely +1 (outlives violated), or E0204 reused. | 0. | 0: E0201 to E0204 as today. |
| Checker size | Shrinks: param_regions, ret_region_arg, pseudo arenas, the escape summary (105.9), order-based outer, is_regions, try_regions and the forward join all go. | Grows most. | Grows (pseudo arenas for borrow parameters, more sink checks). | Shrinks less than (a): keeps substitution and rigid regions. |

Words were measured with the gate's command (cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w): 8906 on main 561bf5b, 8969 on lane 90571dd (observed). The brief says 8999 (unverified here). Every draft above is net 0 or less, so it fits any of these baselines. Error codes: 118 rows on main and 120 on the lane (observed).

### 2.2 Soundness argument for (a), half a page

Setting: regions come only from `arena a { B }`; a is lexically scoped. Pointer-holding types (Bytes, structs with such fields, Cell, Result and Option of them) may carry a region: T@a. Invariant I: at every point, every live pointer into a's memory is held by a binding or temporary whose static type mentions a, or by a borrow whose root binding has such a type.

- Producers establish I: bytes_new_in(a, n) has type Bytes@a, and T.new_in(a, ...) has type T@a.
- Preservation needs no extra code. let, if, match, block, `?`, Ok, Err, holder fields and Cell get build types structurally, so the region travels with the type. Any rule that does not know about regions sees T@a as a different type and rejects it (fail closed). This removes F1: there is no join to forget.
- Erasure happens only where a pointer cannot outlive the call or its root. One is a borrow or var parameter, which is second-class: R-OWN-3/4/5 and R-VAR-3 forbid storing, returning (except a borrow[p] tied to the root), sending and capturing it, and `own` of a borrow of a pointer-holding type is E0106 (105.2, generalised). The other is a type that holds no pointer: a copy has nothing to dangle.
- Escape: a cannot appear in any signature (R-REG-3), any type argument of a user function or trait, any Send type, or any type variable created outside B. The last is the level check: a type variable created at an outer level must not unify with a type mentioning an inner region. So at every exit of B (tail, return, break, `?` into an outer try, cancellation), the value that leaves has a type that does not mention a, and the bindings whose types mention a are dead. By I, no live pointer into a survives. This closes R6-B2, R8-B1, R9-B1, R10-B1 and R10-B2 by construction.
- Nesting: a holder field of an o value has type X@o, so storing a value of an inner region i is a type mismatch (E0204). Storing the other way (outer into inner) is allowed because lexical nesting is a static fact. Without arena parameters, F3 and F4 have nothing left to approximate. Cell[T@r] is invariant in its element, so an inner value cannot be written through a widened cell.
- Handle: no expression has type arena, so allocating into a closed arena cannot be written (closes F2: R6-B1, R7-B1, R10-B2).
- Assumptions (unverified, named): borrow soundness (R-OWN-3/4/5, R-VAR-3, R-SLC-1); the backend frees arena memory only at the block's exits (cgen's owned stack, source); and the instance recheck of generic bodies. This is an argument, not a mechanised proof. The fuzz harness (lane 110) is the check.

### 2.3 What (d) adds and why it is deferred

(d) adds one lemma: if the body type-checks with each arena parameter as a rigid region, distinct from the others and outliving every local block, then any caller instantiation by live arenas (two parameters may be the same arena) is safe. The reason is that the body never used a relation between two parameters. It is sound and keeps helpers that allocate in the caller's arena. It costs a substitution at each call (including inside generic type arguments), rigid region variables, and bare-name checks on arena arguments. That is exactly the code where F3 and F4 bugs lived for ten rounds. (a) is a strict subset of (d): every program valid under (a) stays valid under (d), and (d) needs (a)'s typed region as its base. So shipping (a) closes no door.

### 2.4 Performance evidence

Micro-kernels (observed, instructions:u, gcc -O2 -fpeel-loops; 3.2 million 64-byte buffers, 32 per arena block; each one written once and read once):

| Form | Instructions | Per buffer | vs today's form |
|---|---|---|---|
| Today: helper `fn mk(a: arena, k: Int): Bytes@a` | 535.7 M | 167 | base |
| (a): allocation written in the block | 551.8 M | 172 | +3.0% |
| (a): caller allocates, helper fills `out: var Bytes` | 554.3 M | 173 | +3.5% |
| No arena: helper returns a heap `unique Bytes` | 412.8 M | 129 | -23% |
| Escape by explicit copy (bytes_push_copy of 64 bytes out of the block) | 1050.3 M | 328 | +96% |

The same kernel with one buffer per arena block (2 million blocks) gives: helper 532.6 M, in the block 544.6 M, var parameter 548.6 M, heap 242.6 M, copy out 730.6 M (observed).

Findings:
- The +3.0 and +3.5 percent comes from code generation, not from arena work. In main's emitted C, the locals of main live in frame slots (f->tNN), while the helper is a leaf C function (source: the emitted C; the cause is inferred).
- In the current C runtime, an arena buffer is a pooled heap block plus a budget charge and two list links (source: rt_arena.h, rt_bytes.h). Per allocation it is not faster than the heap: 167 to 175 against 129 instructions (observed). Today an arena buys three things: the budget (R-REG-6), one free on every exit path, and no counts. It does not buy allocation speed. So removing arena parameters cannot lose allocation speed in this runtime. If a future bump allocator changes that, the reversal trigger in section 3 applies.
- (a) forces no new copy. A value that leaves its block needs a copy today too (R-REG-2). The 7 hand-written programs that break (1 on main, 6 on the lane) are rewritten as in-block allocation or a var-parameter fill (inspected).
- K4 (bench/kernels/k4/kernel_a.cm, the arena kernel of DECISIONS 52.1) uses a lexical arena only. The classifier and the prototype give it no tag, so its C does not change under any option (observed: no LEXA tag; byte-identical C is inferred from cgen not reading regions).

## 3. Recommendation: (a), lexical regions carried in the type

Recommended: option (a). The trade-off: helpers can no longer allocate into the caller's arena, so the 7 programs above are rewritten. In return the checker gets the shortest soundness argument of the four, it fails closed, and it loses code (the parameter, pseudo-arena, escape-summary and order machinery) instead of gaining it.

Not (d) now. It is sound but rebuilds the parameter machinery, and that code is where ten rounds of escapes lived. Real usage does not need it today: 1 program on main, and the K4 kernel uses lexical arenas only.

Reversal trigger, set before start: build (d) on top of (a) when a tracked program or bench kernel needs a helper allocating in the caller's arena and every (a) rewrite of it costs more than 5 percent instructions:u (perf stat, -O2), or needs a copy, compared with the arena-parameter form.

Spec text, drafted (replaces R-REG-1 to R-REG-3; 154 words against 155; R-REG-4 to R-REG-9 unchanged):
- R-REG-1: `arena a { }` creates a region; values allocated `in a` have type `T@a` and are freed together on every exit path of the block (return, `?`, cancellation, panic). `a` is only the first argument of `new_in` or `bytes_new_in`. (ok and fail as today.)
- R-REG-2: A type that mentions `a` exists only inside the block: no outer value, result, send, capture or type parameter holds it. (ok and fail as today.)
- R-REG-3: No signature names an arena; a `T@a` value is passed as `borrow` or `var`, or copied when `T` holds no pointer. ok: `fn sum(t: borrow Tree): Int`; fail: `fn build(a: arena): Tree@a // E0203 arena in a signature`.
- docs/spec/ERROR_CODES.md: the E0203 row becomes "arena in a signature". No code is added.

Interaction with lane 035 (recommended order): merge lane 035 first. Its trait surface has no open escape, and its arena patches only reject more programs (classification, answer 2). The soundness lanes then delete those patches: 105.9 to 105.11, 105.14, the parameter parts of 105.16, and the trait-method @a rule of 105.3/E0608 (the message, not the code). The lane's rule that no arena value is an argument of a trait, dyn or registry call (105.12) stays. If the owner prefers the other order, lane 035 rebases onto a changed types.rs (conflicts expected).

Migration plan: a compiler suggestion, not a rewrite tool. 7 hand-written files do not justify a tool. The help line of E0203 and E0202 names the two rewrites: "allocate in the caller's block and pass the buffer as `var` (fill pattern)" and "write the allocation inside the arena block". The forms-matrix generator (lane 035, 223 programs) is changed once: the TAINT input becomes a var binding filled through a var parameter, and the return, return-statement and `?`-exit harness becomes a function with a local arena block instead of an `a: arena` parameter.

### Lane split (ordered; at most 5 blocking checks each; Haiku builds, Sonnet plans and validates, one Opus review at high effort)

Lane 110 arena-fuzz-harness (queued; runs in parallel, starting now). It is unchanged, except that its H4 guard measurement feeds lane 113. Its ledger is the oracle for lane 112.

Lane 111 arena-lexical-cut. Goal: the handle is not a value and no signature names an arena (the syntactic half of (a)). Includes the spec text, the error-code row, help lines, migration of the 7 files, and the generator change.
- C1 An arena parameter of any mode, or a region in a parameter or result type (trait methods included), is E0203. A use of the handle other than as the bare first argument of new_in or bytes_new_in is E0201. Each has a rule test with the help line.
- C2 Corpus sweep: only the files listed in the handoff change verdict, and the emitted C is byte-identical for every program accepted before and after.
- C3 At least the 105 of the 108 use-after-free probes on main that the prototype rejected by LEXA-S or LEXA-H are rejected.
- C4 Calculus words do not exceed the count before the lane, error codes stay at most 120 with none new, and the ratchet and DECISIONS are updated together.
- C5 Parameter-arena code is deleted: the count of checker lines matching region, arena, pseudo or escape is lower, with before and after numbers in the handoff.

Lane 112 arena-typed-regions (after 111). Goal: the region is part of the type, and the forward taint is removed. Work: a region in Ty; unification compares regions; a level check for type variables; erasure only at borrow and var parameters and pointer-free copies; holder and Cell typing (Cell invariant); region types are not Send and are not type arguments of user functions or traits; `own` of a borrow of a pointer-holding type is E0106.
- C1 Every one of the 216 trait-free probes, and the 53 trait probes once lane 035 is on main, is rejected or runs ASan clean (interpreter and C at -O0 with ASan). Each of the 13 blocking repros is a regression test.
- C2 The generated forms matrix passes on typed regions. A new ExprKind without a row still fails the build (105.5 kept).
- C3 The lane 110 harness reports zero BUG_ASAN and zero BUG_DIFF on the gate seed set and on one 20x nightly run, and the known-bad ledger is empty.
- C4 No side tag remains: the region fields of V and Var are gone (shown by grep). A mutation that drops the region from unification makes the probe tests fail.
- C5 Corpus sweep: only listed verdict changes, byte-identical C for the rest, K4 and broker K/D unchanged, and the word and code caps hold.

Lane 113 arena-runtime-guard (after 110's H4; can run in parallel with 111 and 112). Goal: the guard of section 4, on by default in debug builds.
- C1 The C guard is on under the debug profile (RT_FRAME_POISON) and absent from release. Release C is byte-identical (diff), and K4 release instructions are unchanged.
- C2 Interpreter and MIR-executor guard: an arena is closed on every exit path. A read or write of a buffer of a closed arena, or a use of a closed handle, is a runtime error with the same message as C (no new code).
- C3 Without ASan, every probe that is use-after-free on main fails loudly in C debug and in the interpreter, and no accepted tracked program fails.
- C4 Costs are recorded against thresholds set before start: at most 10 percent instructions on K4 and the heap kernel, and at most 35 percent on the allocation kernel, in the -O0 debug profile.
- C5 The handoff separates verified from unverified claims.

Lane 114 arena-soundness-review (after 112, and 113 if done). Goal: one adversarial Opus review at high effort (round 11) of the typed-region checker, plus the harness's 20x nightly.
- C1 No blocking escape is found.
- C2 The 216 plus 53 probes and the 13 repros pass C1 of lane 112 again on the merge candidate.
- C3 The harness reports zero BUG after a 20x nightly.
- C4 The DECISIONS entry records (a), the trigger for (d), and the costs.
- C5 Stop rule: if the review finds a hole in the typing rules themselves (not a missed implementation case), stop and write a flag file for the owner. An implementation bug gets one Haiku fix and one Sonnet fix, per the model tiers.

Acceptance of the whole: every one of the 216+ reviewer probes is rejected or ASan-clean, and the lane 110 harness finds zero. The approximate prototype already meets the first part on main (observed: 216 of 216).

## 4. Runtime guard

Design (C runtime; one macro, RT_ARENA_GUARD, implied by RT_FRAME_POISON):
- G1: at rt_arena_free, each buffer is poisoned (memset 0xDD), marked dead in its block header (arena = a dead sentinel), and kept in a bounded FIFO quarantine of 4096 blocks; the oldest is released when the FIFO is full. The arena object is kept and marked dead, and rt_arena_charge fails on a dead arena with "arena used after its block ended".
- G2: G1 plus a header check in rt_bytes_chk and rt_bytes_wchk that fails with "arena buffer used after its arena ended".
- Caveat for G2: a slice is an interior pointer, so its header lookup reads unrelated bytes. The real lane must emit the check only for Bytes-typed operands (cgen knows the static type) or skip slices.
- rt_bytes_free already reads the header and ignores arena blocks (source), and the dead sentinel keeps that behaviour.
- Interpreter: an arena-state open flag, an arena index on arena buffers, and a close event on every exit path (the interpreter has no arena close today, source). Its cost was not measured. Inferred: one index check per access to an arena buffer, small next to interpretation.

Measured on a prototype that patches the emitted C (observed; instructions:u):

| Kernel | Profile | Off | G1 | G2 | ASan (reference) |
|---|---|---|---|---|---|
| K4, 16 MB input, 262144 records | -O0 -g -DRT_FRAME_POISON | 323.1 M | +0.3% | +2.9% | 4.9x |
| Allocation kernel (32 x 64 B per arena) | -O0 debug | 2797 M | +7.3% | +9.2% | 9.5x |
| Heap kernel (no arena) | -O0 debug | 2775 M | 0.0% | +1.8% | 9.2x |
| K4 | -O2 release flags | 40.7 M | +2.3 to +4.8% (two builds) | +6.8% | |
| Allocation kernel | -O2 | 551.8 M | +25% | +28% | |
| Heap kernel | -O2 | 412.8 M | 0.0% | +2.3% | |

Detection (observed, without ASan, -O2, on main's binary):
- G2 failed loudly on all 108 probes that are use-after-free on main and on none of the 35 accepted ASan-clean probes.
- G1 failed loudly on 58 of the 108 (the handle path). The other 50 printed poisoned values (for example 221 instead of 42), which differ from the interpreter, so a differential run catches them.
- Today's -O2 build prints the expected value for these programs (for example p01 prints 42), so the escape is invisible.

Recommendation: ship the guard on by default in debug builds (G1, plus G2 once it is slice-aware), and in the interpreter, which is the reference engine and currently hides every escape. It costs 0.3 to 9.2 percent in the debug profile, against 4.9 to 9.5 times for ASan, and turns silent wrong output into a loud error. Keep it out of release builds: the macro is absent, so release C is byte-identical and costs nothing. The guard is a backstop, not the fix. It sees only the paths a test runs, and it does not cover struct copies, which hold no memory in C.

## 5. Unverified claims

- Option (b), (c) and (d) migration counts are inferred from the prototype's tags and from inspection, not run. The (a) counts come from an approximate prototype that keeps main's fail-open taint, so the real (a) may reject a few more programs.
- That a pointer-free copy rule restores 4 lane programs (reg_1, reg_2, c05, c05b) is inferred; the prototype did not implement it.
- Borrow soundness (R-OWN-3/4/5, R-VAR-3, R-SLC-1) is assumed by the argument in 2.2, not proven. Lanes 110 and 112 test it, they do not prove it.
- That the emitted C is byte-identical for programs accepted before and after is inferred from cgen not reading regions. It is a blocking check of lanes 111 and 112.
- The brief's word count (8999) was not reproduced. Interpreter guard cost is not measured. Cycle-level performance was not measured (too noisy here).
- The estimate of +60 to +120 words for (b) is a guess.

## 6. Reproduction (scratch only, nothing committed)

- Prototype (a): in a git archive copy of prototype, runtime and tools/default_cflags.txt (main or lane), insert three checks into prototype/src/types.rs. (1) In the variable-read path, right after `let ty = self.vars[idx].ty.clone();`: E0202 "LEXA-H" when the type is arena. (2) Before the R-REG-3 signature check: E0202 "LEXA-S" when a parameter or the result is arena or carries a region. (3) In the user-call argument loop, after `let v = self.expr(a, !borrow_param);`: E0202 "LEXA-O" when v has a real (non-pseudo) region and the parameter is neither borrow nor var. Run every tracked .cm through --emit-c with both binaries and compare verdicts.
- Probes: the 216 files of the lane's scratch r035e/p to r035i/p that do not mention trait, dyn, sealed or registry. Build accepted ones with ASan as in the classification report. The guard prototype patches rt_arena_free, rt_arena_charge, rt_bytes_chk and rt_bytes_wchk in the emitted C.
- Kernels: the five forms of 2.4 as small .cm programs (2 million or 3.2 million allocations of 64 bytes), and K4 with a 16 MB random input. perf stat -e instructions:u -r 5.
