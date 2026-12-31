# Freeing Str values in the C backend

Status: current
Area: design
Covers: runtime/rt_types.h, runtime/rt_text.h, runtime/rt_file.h, runtime/rt_bytes.h, runtime/rt_rc.h, prototype/src/cgen.rs

Date: 2026-10-30. Queue item D-STR (design writer, Opus 5.5 high). Backlog: B-700 (Str never freed in C), B-928 (`str_from_bytes` result never freed). Context: the owner's decision of 2026-10-30 (leak-baseline rows for Str values made by std code, entry 1 of the T32 train entries; it amends 116.186 and lapses when this fix merges). Supersedes nothing. Goal written from it: lanes/queue/350-str-freeing-c.md. No product code changes here.

## 0. Answer

- **Recommended: option A, a counted Str.** A heap Str carries the count header that docs/design/VALUE_LAYOUT.md L1, L2 and L5 already chose for immutable text (a 32-bit count, 32-bit flags with the `shared` and `immortal` bits, a descriptor word), and the same header that lane 120 built for recursive types (DECISIONS 107.3, runtime/rt_rc.h). `rt_str` gains a third word, the header pointer, NULL for a literal or other static text. The emitter retains a Str when a second holder takes it and releases it when a holder ends.
- **Staged.** Stage 1 (goal 350) counts Str in bindings, parameters, results, temporaries, and `Result` and `Option` payloads, and *pins* (sets `immortal` on) any Str that enters any other holder: a record or enum field, a `Vec`, a `Map`, a `Cell`, a channel, a spawn capture, a closure, a `dyn`, a decoded view, or a lowered tail call. A pinned Str is never freed, exactly as today, so Stage 1 never frees what it cannot account for. Stage 2 (a later goal) adds retain and release glue for those holders.
- **Language meaning: unchanged.** Str stays a plain (counted) immutable type: no rule, keyword, error code or checker change. No core identity feature of DECISIONS 103.26 is touched (section 3). No owner question is needed, so the goal is written.
- **Trade-off.** Every Str copy into a second holder costs a retain and a release (about 23 user instructions per escaping copy in probe s5, against 0 today and 78 plus one allocation for copy on escape), every `rt_str` grows from 16 to 24 bytes, and the first stage still leaks the Str values that sit in records, collections and channels.

## 1. Why Str leaks in C today

Facts on main 67e37344 with the release binary built from 2bfcf01e (prototype/target/release/caiman-proto, 2026-10-30 07:43); line numbers are of that tree.

1. **No owner, no mark.** `rt_str` is `{ const char* p; size_t n; }` (runtime/rt_types.h:13). A literal points at static data (prototype/src/cgen.rs:4038 emits `(rt_str){ "...", n }`), `arg` points at argv (runtime/rt_file.h:10), a decoded field points into the middle of another Str (below), and the producers return a block from `rt_alloc`: `rt_int_str` (runtime/rt_file.h:137), `rt_str_cat` for `+` (runtime/rt_text.h:178, emitted at cgen.rs:4458), `rt_str_from_bytes` (runtime/rt_bytes.h:229, emitted at cgen.rs:5614). The value carries nothing that says which kind it is, so no free is safe.
2. **Copied by value, many holders.** Str is a plain type to the checker (`holds_unique` is false for it, prototype/src/types.rs:7345), so a Str is copied freely: into a second `let`, a parameter, a struct field, a `Vec`, a channel. In C each copy is a 16-byte struct copy that shares one block.
3. **The ownership machinery is Bytes-only.** The frame's owned list holds Bytes, Vec, counted, `dyn`, handle and `Result` entries (`release`, cgen.rs:227; `own_place`, cgen.rs:2399, "every Bytes binding is owned", cgen.rs:170-174), and `res_mask` marks only Bytes and Vec payloads (cgen.rs:2441). A Str never enters it, so no scope end, no cancel drop (`f<N>_drop`, cgen.rs:7570) and no exit path frees one; the blocks are reclaimed only by the free-all at exit.
4. **Views.** `decode` writes each Str field as `out.u.ok.f_<name> = v_` (cgen.rs:7151), where `v_` comes from `rt_dec_find` (runtime/rt_text.h:138): a pointer into the middle of the raw text, not a copy. `raw_input(s)` returns its argument (cgen.rs:6154-6161). Any free of the raw text while the record lives is a use after free (probe s6).
5. **Tail calls.** A self tail call is a `goto` to the top of the function and a mutual one a `musttail` (DECISIONS 103.68-update4); the caller's frame is gone when the callee runs, so a Str argument cannot be released after the call as it can for a plain call (probe s7).

**Measured (probes in lanes/queue/str-probes/, `--emit-c` with CAIMAN_TRACE=on, gcc 16.2.1 -O2 -Wall -Werror, live blocks from the `stats:` line of CAIMAN_STATS=1; ASan and UBSan at -O0 with leak detection on; this laptop, loaded).** Interpreter and C print the same lines in every probe, and ASan reports 0 in every probe today.

| probe | shape | live n=200 | live n=400 | blocks per round | D3 of lane 320 frees (inference from its text) |
|---|---|---|---|---|---|
| s1_std_return | std-like function: `int_str`, a `"0" + digits` pad loop, `dir + "/" + digits + ".seg"`, returned (au_seg_path) | 1516 | 2916 | 7 | the pad and `+` temporaries inside; not the returned Str, and not the call result in `len(seg_path(..))` (a user call is not a D3 producer): 1 per round stays |
| s2_from_bytes_return | `match str_from_bytes(..) { Ok(s) => s, .. }` returned, compared with `==` (money_show, jd_get_str) | 406 | 806 | 2 | the `int_str` operand of `bytes_from_str`; not the `str_from_bytes` result (B-928, outside 320): 1 stays |
| s3_shared_holders | one Str in two lets, a struct field, a struct copy, a user function argument and result | 406 | 806 | 2 | the `int_str` operand of `+`; the bound result escapes: 1 stays |
| s4_literal_mix | a `var` holding a literal or a heap Str by round, reassigned and read | 405 | 804 | 2 | all (a private binding with a drop flag): 0 |
| s6_decode_view | heap raw text decoded in a callee, the record's Str field read in the caller | 606 | 1206 | 3 | the two inner temporaries; the raw text escapes into `raw_input`: 1 stays |
| s7_tail_call | `grow(s + "x", k - 1)` as a self tail call, three rounds | 806 | 1606 | 4 | none (every value is a user-call argument): 4 stay |

**What lane 320's D3 will and will not free.** D3 (goal lanes/queue/320-cancel-and-str-leaks-in-c.md) narrows B-700 to Str values with a single provable holder, found by an AST walk per function: (a) a fresh `int_str` or `+` temporary used as an operand of a non-retaining builtin is freed at the end of its statement; (b) a `let` or `var` whose every use is such an operand and whose every value is a fresh producer or a literal is private, with a drop flag for heap versus literal. It will free s4 completely and the inner temporaries of s1, s2, s3 and s6. It will not free: a Str returned from any function (s1, s2, and every std function that returns Str: money_show, money_show_places, au_seg_path, jd_get_str, text_str_slice, text_str_trim), any `str_from_bytes` result (B-928, goal 320 F4), a Str with two holders (s3), a Str passed to a user function (s7), a Str in a record, collection or channel, and a decoded view's base (s6). That residue is why the owner admitted leak-baseline rows for std Str results.

## 2. Options

Each option is judged on five points: meaning, the 103.26 features, cost, its fit with lane 320's D3, and soundness with the tests that would catch a fault.

### A. A counted Str (count header in the block, header pointer in `rt_str`)

How: `rt_str` becomes `{ const char* p; size_t n; rt_hdr* h; }`. A producer allocates one block: the L1 header (`rt_hdr`, count 1, a static Str descriptor) followed by the text. `h` is NULL for a literal, `arg`, or any other static text, so a C compound literal `(rt_str){ "x", 1 }` stays valid and means static (C zero-fills the missing member). Retain and release are rt_rc.h's (non-atomic while the `shared` bit is clear, L2), with the `immortal` bit as the pin. The emitter's convention: a producer and a user function result are owned (+1); a read of a place is borrowed (+0); a parameter is borrowed in the callee (the caller keeps its holder alive across the call); storing a borrowed value into a holder retains it; every holder (a binding, an owned temporary at the end of its statement, a `Result` or `Option` payload, a frame's cancel and failure drop) releases. Stage 1 pins what enters any other holder (section 0).

- **Meaning:** none. Str stays plain and immutable. The design documents already describe text this way: VALUE_LAYOUT L5 ("immutable `Bytes` and `String` use (a): header, 8-byte length, data, one allocation"), L2 (the shared bit set by a send) and DECISIONS 14.2 and 17.1 ("a counted immutable value may be sent and its shared bit is set"); docs/spec/SYNTAX.md line 204 notes `struct Entry { index: Int, body: Str } // counted: a send shares it, no copy`. Counting implements that layout; it adds no rule.
- **103.26:** no. Enums still compile to tag switches with no boxing (Stage 1 pins an enum's Str payload and adds no glue; Stage 2 adds a per-variant release that is one more case in the same tag switch). Registries and `dyn` are not touched, and a call through a function value or a `dyn` follows the same calling convention as a direct call, so those calls free Str exactly like direct ones; an analysis that needs to see the callee (option B) cannot do that. Item 4 (103.24: no garbage-collected runtime) holds: counts reclaim deterministically at the release, with no tracer, as for the recursive types of 107.3.
- **Cost:** 0 extra allocations (the header shares the text's block), 16 bytes more per heap text, 8 bytes more per `rt_str` everywhere (24 instead of 16; VALUE_LAYOUT L12's arena size model counts Str at 16 as an accounting contract, not a footprint, DECISIONS 50.1, and stays). Probe s5 (C, gcc -O2, `perf stat -e instructions:u`, 10^6 rounds, one 12-byte text handed to 4 holders through a non-inlined call): one known owner 127.1 M instructions, counted 218.1 M, copy on escape 441.1 M, so about 23 instructions per escaping copy for counting (the retain, the release and the 24-byte argument) against 78 plus one malloc for copy on escape; malloc stands in for `rt_alloc`, so the absolute numbers are not the runtime's (measured; the per-copy split is an inference from the totals). A copy into a binding, a return or a payload costs a retain only when the value was borrowed; a fresh value moves in at no cost. The broker uses Str only for its start path and `parse_int` (broker/broker.cm:58 and :1012), so its H1 to H4 throughput should not move (estimated, not measured). Every emitted C file changes (rt_types.h is in each one): one regenerated emit baseline.
- **D3:** subsumed. A private binding of D3 is a counted binding whose count stays 1: D3's free sites become releases, D3's drop flag becomes `h != NULL`, and its leak_700 tests and escape twin stay as regression tests. D3's walk is then only an elision (skip a retain and release pair that cancel), which the probe shows is worth at most about 23 instructions per copy; the goal lets the lane keep it as that or remove it.
- **Soundness:** the risks are a missing retain (use after free), an extra release (double free), a pin forgotten on an untracked holder (use after free in a later round: probe s3 under ASan), a view whose base is released (s6), a tail call that releases what the callee still reads (s7), and a free of static text (a release with `h == NULL` is a no-op by construction). Tests: the C corpus under ASan and UBSan at -O0 and -O2 (diff_c), the probes s1 to s7 under ASan with live blocks equal at two sizes, the cancel and failure unwinds (flow_cancel), and mutants shown once (drop one retain, drop one pin) that ASan must report. A leak shows as live blocks growing with n; a fault shows as an ASan report. The pin makes the first stage fail safe: what it does not track it never frees.

### B. Holder tracking from ownership facts (D3 extended across calls)

How: extend lane 320's walk with a per-function summary ("returns a fresh Str", "keeps parameter k") computed bottom-up over the call graph, and treat a call result with a fresh summary as a D3 producer. Str keeps its 16 bytes; the drop flag stays per binding.

- **Meaning:** none, if it stays in the emitter. The checker has no ownership facts for Str (a plain type has no move, so 103.79's kind and region facts say nothing about it), so the summaries are new analysis, in cgen.rs or the checker.
- **103.26:** no change of meaning, but a cost asymmetry: a call through `dyn`, a registry entry or a closure has no static callee, so its result has no summary and escapes (leaks), while the same call written directly is freed. That penalises items 2 and 3 in practice; it is a reason against B, not a violation.
- **Cost:** 0 allocations, 0 instructions per copy, but it frees only single-holder values: s1 and s2 become 0 (inference), s3, s6 and s7 stay, and every Str in a record, collection or channel stays (estimated: about the leaks D3 leaves plus the std results, not the shared ones).
- **D3:** builds directly on it.
- **Soundness:** a summary that is wrong under recursion, a trait method or a later edit frees a value another holder keeps (use after free or double free); a drop flag lost across a `match` frees static text. The same ASan corpus catches what it runs; the analysis has no fail-safe mode, because an error in "fresh" is a free.

### C. Region- or arena-owned Str

How: allocate Str in a region (the function's, or one per loop round) that is freed as a whole at its end, and copy a Str out when it leaves the region.

- **Meaning:** yes. DECISIONS 103.79 says a value carries a region only when its type can hold arena memory, and that every such type is unique-kind; Str is plain. Region-typed Str needs either Str to become unique-kind (copies become moves or errors) or an amendment of 103.79 and 112.1. Both need the owner. An implicit, untyped region is option D under another name.
- **103.26:** yes. Arena values never become part of a `dyn` and never cross a trait method boundary (104.1), and a spawn capture or a return of an arena value is E0202: a region-bound Str could not be captured by a closure, held by a `dyn` or returned from a trait method, which weakens items 3 and 4.
- **Cost:** cheapest per Str (a bump allocation, a bulk free); a loop in `main` that never leaves its region still grows unless every round is a region, and every Str that outlives a round is a copy (estimated).
- **D3:** replaces it; D3's frees would double free inside a region.
- **Soundness:** a Str still held when its region ends is a use after free; the checker's region rules would have to carry Str, a checker change with its own soundness lane.

### D. Copy on escape (one owner per text)

How: every Str has exactly one owner, like Bytes; a copy into a second holder (a second binding, a field, a `Vec`, a send, the return of a parameter) duplicates the text, and each owner frees its copy.

- **Meaning:** none observable (immutable text has no identity), but it contradicts the stated cost model: SYNTAX.md line 204 and DECISIONS 14.2 say a counted value is shared by a send, with no copy.
- **103.26:** no change of meaning. Item 4's cost goal suffers: copying a record with Str fields, a common shape in data code, becomes one allocation and one copy per field.
- **Cost:** probe s5: about 78 instructions plus one allocation per escaping copy, and the copy is O(length) (a 1 MB text sent to 8 workers is 8 MB of copies). The allocation count rises by one per escaping copy, so allocation-based bench rows and the allocations-per-request comparison of VALUE_LAYOUT L1 move the wrong way.
- **D3:** D3's private bindings are exactly the copy-free case; every escape becomes a copy instead of a leak.
- **Soundness:** good where it works (each block has one owner, as for Bytes, with the existing drop-flag machinery), but a missed copy is a double free, and it needs the same glue for records and collections that A's Stage 2 needs, with an allocation behind each.

### Summary

| | meaning | 103.26 | cost per escaping copy (s5) | frees s3 (shared) | frees s6, s7 | D3 |
|---|---|---|---|---|---|---|
| A counted, staged | none | no | ~23 instr, 0 alloc | Stage 1: the bound value no (pinned by the field); Stage 2: yes | Stage 1: no (pinned, sound); Stage 2: yes | subsumed |
| B summaries | none | no (asymmetry for `dyn`, registries) | 0 | no | no | extended |
| C regions | changes (103.79) | yes (104.1, E0202) | bump alloc, copies out | yes at region end | yes, by copy | replaced |
| D copy on escape | none (contradicts 14.2's cost text) | no | ~78 instr + 1 alloc | yes | yes | extended |

## 3. Recommendation

**Option A, staged, with Stage 1 in goal 350.** It is the only option that frees the shapes the owner's rule admits (std functions that return Str, `str_from_bytes` results: s1, s2) and the shared shape (s3, in Stage 2) without a language change and without an allocation per copy, and it is the layout the design documents already chose. Its first stage fails safe: anything it does not track is pinned and leaks exactly as today, so no Stage-1 bug class is "freed too early" except a missing retain or a missing pin, both of which ASan sees on the probes and the corpus. Trade-off: about 23 instructions per escaping copy and 8 bytes per `rt_str` everywhere, a runtime change (rt_types.h and the producers, conflict group rt_main as well as cgen-checker), and a second goal for records, collections and channels.

Core identity check (103.26): enums with payloads, exhaustive `match`, sealed traits, registries and `dyn` keep their syntax, meaning and lowering; Stage 1 adds no code to tag switches and no boxing; calls through function values and `dyn` free like direct calls. No feature is cut, deferred or weakened, so the goal is written without an owner question.

Reversal trigger: (1) a core bench row that makes Str copies rises by more than 25 percent in instructions after Stage 1; or (2) a use after free or double free from counting reaches a train gate or main twice; or (3) Stage 2 needs more than one glue function per record type (a per-field cost the ratchet cannot hold). Then fall back to B for std results only and keep the owner's baseline rows.

## 4. Stage 2 (not in goal 350; for the next goal)

Records and enums of counted types holding Str get retain and release glue on copy and drop (one case per variant in the existing tag switch); `Vec[Str]` (the first holder: lane 452 pins each stored Str, B-888), `Map` keys, `Cell[Str]` and channel elements retain on store and release on removal and on drop; a send or spawn capture sets the `shared` bit and uses atomic counts (L2; the runtime is single-threaded today, so this is a bit, not a cost, until threads exist); a decoded field retains the raw text's header instead of pinning it; a lowered tail call passes owned Str arguments to callees whose Str parameters are owned. Its success test is that s3, s6 and s7 leave equal live blocks at two sizes.

**Status of stage 2 (lane 540, DECISIONS 117.540, B-1528): record and enum fields are done; the other holders are open.** A plain (not `unique`) record or enum whose parts are scalars, `Str`, an `Option` or `Result` of those, or a plain record or enum of the same kind holds one count per `Str` part (kind `T<type>;`, one glue function `csg_<type>(op, &holder)` per type: retain, release, pin). A copy retains each part, the end of a binding, a temporary, a field overwrite and a cancelled or failed frame release each part, and a struct literal or variant constructor of such a type is an owned value. The `ss_dir` shape (three `+` results in one record) now leaves no block, and the 35 `B-700` rows of `tests/leaks_baseline.tsv` are deleted. Still pinned (D2 of the lane): a `unique type` that holds a `Str`, a counted node, a recursive enum, a record in a channel element, a spawn argument, a `Cell`, a closure capture, a `dyn` or a tail-call argument, a decoded record, a destructuring `let` of a record, a record in a `var x = None` whose type is known late (B-1530), and `Vec[Str]`, `Map` keys and `Cell[Str]` (stage 2 still open for those).

