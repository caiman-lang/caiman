# Parameter modes PM-3: proposed decisions for the B-837 gaps, lane 296's remainder and the PM-3b flip

Status: draft
Area: checker
Covers: prototype/src/types.rs, prototype/src/fix_modes.rs

Date: 2026-10-30. Research note R2 of docs/plans/V1_GOAL_COVERAGE.md (section 4.2; coverage row A5). Supersedes nothing. Every rule here is a proposal. It is not decided until a DECISIONS.md entry records it. The note does not edit DECISIONS.md, BACKLOG.md, lanes/work_queue.json or any goal. Inputs: DECISIONS 103.74(4), 103.79, 116.118, 117.28, 117.296, 117.30, 117.300; BACKLOG B-837 (and B-614, B-836, B-776, B-779); docs/design/PARAM_MODE_DESIGN.md; docs/measurements/RESULTS_PARAM_MODE_FIX.md; lanes/queue/296-param-mode-corpus-switch.md; lanes/done/296a-HANDOFF.md, 296a-VALIDATION.md, 300-HANDOFF.md, 300a-VALIDATION.md. Lane 296 has not run, so there is no lanes/done/296-HANDOFF.md.

Labels: (probe) I ran it this session with prototype/target/release/caiman-proto, built 2026-10-29 14:09 after the last prototype/src commit 21e1002c, on main 2f71ade9, under a 4 GiB memory cap. (source) I read it in the file named. (unverified) I did not check it.

## 1. Summary

B-837 lists six places where the new parameter surface has no spelling for something the old surface can say, or where a path of the checker still reads a trait declaration as written. All six can be closed by the normaliser (`types::norm_param`) and by running it on the two paths that skip it today. None needs a new error code, keyword, grammar production or contextual word. Three of the rules widen the read default beyond "kind only" to two type forms that can stand for unique data: a `dyn` and a bare type parameter. That amends the architect's clarification 103.79. It stays within the owner's 103.74(4) ("a buffer-like parameter is read by default"). An architect decision must record it before the rules are built.

| Gap (B-837) | Proposed rule (short) | Code for misuse |
|---|---|---|
| G1 `borrow dyn T` has no new spelling | an unmarked `d: dyn T` reads (internal `borrow dyn T`, takes a counted or a unique `dyn`); `own d: dyn T` is today's counted copy | E0103, E0106, E0601 |
| G2 an unmarked `x: unique dyn T` must read | `unique dyn T` is a type, never a mode: unmarked it reads (as G1); `own x: unique dyn T` moves; a `: unique dyn T` return stays as written | E0102, E0601 |
| G3 bound calls read the trait declaration as written | a call through a type-parameter bound uses the declaration normalised as R-TRT-8 normalises it, with `Self` read as the type parameter | E0103, E0118 |
| G4 a generic `borrow T` respelled `T` refuses unique type arguments | an unmarked parameter whose type is a bare type parameter reads (internal `borrow T`); `own x: T` is today's plain `x: T` | E0103, E0601 |
| G5 `own self` on a unique `dyn` changes r1_i02 | accept it: `own self` is today's `unique self`; re-point r1_i02, which keeps `expect=E0102` | E0102 |
| G6 a call through `dyn` reads the other parameters as written | `dyn_method` builds its parameters and read flags from the normalised declaration (`Self` read as the `dyn`) | E0102, E0118 |

Two more rules close the other `kept` rows of today's dry run (section 4). G7: an unmarked `self` reads for every kind of implementing type. K4: a parameter that a `borrow[p]` return names reads. K1 to K3 are tool or hand work.

Flip criteria for PM-3b (section 7), in one line: rules G1 to G7 and K4 merged, `kept 0` and `kept-file 0` judged on a named file list (like-for-like, 117.30), equivalence harness `FAIL files: 0` with no named exception, design measures (arena fuzz, broker, H1 to H4 within 2 percent), Opus review with no open blocking finding.

## 2. State on main 2f71ade9 (probe)

`git ls-files '*.cm'` gives 3,534 files. The dry run `caiman-proto fix --modes --files-from <that list>` (52 s) prints:
`summary: files 3534, parsed 3486, changed 2098, edits 20662 (...), review 3404 (counted-borrow 3228, type-change 14, kept 145, kept-file 10, unresolved 3, marker-sensitive 4), broken 0, pass4 0`, with 48 skips.

The 145 `kept` rows by the tool's reason:

| Reason (fix_modes.rs review text) | Rows | Closed by |
|---|---|---|
| `borrow[x]` kept as written (a parameter spelled `b: borrow[b] Bytes`) | 42 | K1 (tool) |
| an unexpected change, left as written (35 trait receivers `self` in files that call through `dyn`; 1 `d: borrow unique dyn Shape` in repros_035/r1_p01) | 36 | G7, G1, G2 |
| borrow of a dyn: a counted `dyn` parameter cannot take a unique dyn | 26 | G1 |
| unique return kept (22 `unique dyn` returns, 1 `unique Point` in examples/guide/04_structs_enums.cm) | 23 | G2 (22), K2 (1) |
| named by `borrow[x]` in the trait's return; bound calls read the declaration as written | 11 | G3 (with G4 or K4) |
| named by `borrow[x]` in the return; a counted copy cannot be the borrow source | 4 | K4 |
| unique self of a counted type has no new spelling | 3 | K3 |

Split by the commit that tracked each file: 104 rows are in files that e19b94bc tracks (3,323 .cm files, lane 296a's corpus), 39 more in files that 4c68a019 adds (3,392 .cm files by `git ls-tree`, lane 300's base), and 2 more in files added since (prototype/tests/programs/qs014_f1_eq_operand_borrow_return.cm, qs014_f2_print_borrow_return.cm). So 104 + 39 + 2 = 145. Main's binary gives exactly the per-corpus numbers that lane 300's binary gave (section 7.1).

## 3. The six B-837 gaps

Each gap gives what happens today (probe), the options, the proposal and its effect on DECISIONS. "Marked" means a file whose leading comment lines hold `// modes: new` (116.118). Before the flip every rule applies only in marked files. Unmarked files keep their old meaning.

### G1. `borrow dyn T` has no new spelling

Today (probe). In an old file, `fn look(d: borrow dyn Shape)` takes a `unique dyn Shape` twice and a counted `dyn Shape`, and prints 3, 3, 2. That is lane 129's lend (B-651). In a marked file, `fn look(d: dyn Shape)` is a counted copy. Given a unique `dyn` it is E0601 ("a unique `dyn Shape` cannot become a counted `dyn Shape`"). `fn look(d: unique dyn Shape)` given a counted `dyn` is E0601 too. So no new spelling takes both kinds. The tool keeps the 26 rows.

Options.
- (A, proposed) An unmarked `d: dyn T` reads. Its internal form is `borrow dyn T`, today's spelling with today's checks. `own d: dyn T` is today's unmarked `d: dyn T`: a counted copy that may be stored, returned or sent. The tool maps old `d: borrow dyn T` to `d: dyn T` and old `d: dyn T` to `own d: dyn T`. That mapping keeps meaning and is mechanical.
- (B) Keep `d: dyn T` a copy and drop the shared reader. A function that reads any `Shape` must then be written twice, or made generic, which G4 also blocks. This weakens explicit dynamic dispatch, core identity feature 3 (AGENTS.md; DECISIONS 103.26). It is listed only to be refused: **for the owner** if anyone prefers it.
- (C) Let a counted `d: dyn T` parameter accept a unique `dyn` when the body does not let it escape. This infers the mode from the body, which design section 2 option D refuses.

Rough count (grep of `fn` lines, not the tool, outside prototype/tests/arena_forms and tools/): 27 unmarked `: dyn` parameters and 28 `: borrow dyn` ones. Under (A) the 27 get `own` where their body lets the value escape. A pass-4 run can drop the others (unverified).

DECISIONS effect: (A) amends 103.79's sentence "an unmarked counted parameter stays plain own (a copy) whatever pointers its type holds" for `dyn`. Design section 3 lists `dyn` among the copies. Architect decision.

### G2. An unmarked `x: unique dyn T` must read after the switch

Today (probe). In a marked file, `fn look(d: unique dyn Shape)` called twice with one `unique dyn` is E0102: `norm_param` returns the old `unique` spelling unchanged, so it is a move. `own d: unique dyn Shape` moves too: one call prints 3, two calls are E0102.

Proposal. In a marked file `unique dyn T` is a type wherever it is written, as it is in `let u: unique dyn Shape`. It is never the old `unique` mode. Unmarked it reads, with the same internal `borrow dyn T` as G1. `own x: unique dyn T` is the move (internal `unique dyn T`). A return `: unique dyn T` stays as written. Design section 1's "return `: unique T` becomes `: T`" does not apply, because `dyn T` is a different, counted type. That clears 22 of the 23 "unique return" rows. The tool writes old `x: unique dyn T` as `own x: unique dyn T`. A read written `x: unique dyn T` means the same as `x: dyn T`, and the tool writes the shorter form.

DECISIONS effect: none beyond G1. It applies design section 1 ("`unique` stays only in `unique type`") with `unique dyn` read as a type former.

### G3. Generic bound calls read a trait declaration as written

Today (source; probe). `Ck::check_fn` builds the signature `Trait::m[T]` of each bound method from the declaration as written (types.rs, the loop over `tp.bounds`): `self` becomes `T`, a plain copy. In a marked file, `sealed trait Gt { fn lend(self): borrow[self] R2; }` with `fn use2[T: Gt](t: borrow T): Int { discard t.lend(); 5 }` is E0106 ("borrow passed where an owned `T` is expected"). The same file with `borrow self` prints 5 and 5. The tool keeps the 11 rows.

Proposal. The bound-call path builds `Trait::m[T]` from the declaration normalised as R-TRT-8 already normalises it (`Ck::normalised_decl`, `Self` read as the type parameter, the declaration's `read_default`). It also takes the read flags from it. A receiver of type `T` then reads under G4. Without G4 it reads under K4, because `borrow[self]` names it. Either rule is enough for these 11 rows.

DECISIONS effect: extends 116.118's "trait declarations are normalised per implementor when R-TRT-8 compares them" to the bound-call path. This is the normaliser at one more use, not a new rule shape (judgement).

### G4. A generic `borrow T` respelled `T` refuses unique type arguments

Today (probe). In a marked file, `fn len_of[T](x: T): Int { 0 }` given a `Bytes` is E0601 ("`unique Bytes` is passed for `T`, which has no impl of ``"; the empty trait name is the pre-existing text bug noted in 300a) plus E0102. With `x: borrow T` it takes a `Bytes` twice and an `Int`, and prints 0, 0, 0. std/data.cm `_hk_enc`, `hk_put`, `hk_get`, `hk_has`, `hk_remove` (`k: borrow K`) and std/io.cm `put` (`v: borrow T`) need the read form.

Options.
- (A, proposed) An unmarked parameter whose type is a bare type parameter reads (internal `borrow T`). `own x: T` is today's plain `x: T` (a copy; a unique argument is still E0601, lane 035). The tool maps old `x: borrow T` to `x: T` and old `x: T` to `own x: T`. A generic function cannot be spawned today: `spawn sp(n)` of `fn sp[T](x: T)` is E1402 (probe). So the read default costs no spawn case.
- (B) Keep `borrow` as a parameter word for a type parameter only. No new word is needed, since `borrow[p]` stays in returns, but it contradicts design section 1 ("`borrow` ... leave[s] parameter position") and keeps two spellings of a read.
- (C) No read form for generics. std's keyed-map helpers then lose `Bytes` keys, which weakens typeclass-style generics, core identity feature 4 (AGENTS.md). **For the owner** if preferred; not recommended.

Rough count (grep, outside prototype/tests/arena_forms): 105 plain `x: T` and 16 `x: borrow T` parameters in generic functions. The 105 get `own` from the tool, and pass 4 may drop the ones whose body only reads (unverified). `fn id[T](x: T): T { x }` then needs `own x` (E0103 otherwise).

DECISIONS effect: like G1, amends 103.79 and design section 3 ("Counted: ... including a generic `T`") for a bare type parameter. Architect decision.

### G5. `own self` through a unique `dyn` changes r1_i02

Today (probe). prototype/tests/repros_035/r1_i02_self_recv_unique_dyn.cm (old `fn m(self)` on a unique implementor, called twice through a `unique dyn`) gives E0106 ("expected `dyn Use`, found `unique dyn Use`") at both calls and E0102 at the second. Respelled with `own self` and marked, it gives one E0102 at the second call, and a one-call version prints 11. Old `unique self` called twice gives the same single E0102.

Proposal. Accept the change. `own self` is today's `unique self`: the design merges plain move and `unique` (design section 1). The old plain `self` through a `unique dyn` was always rejected, so it needs no new spelling. The PM-3 lane lists r1_i02 among its hand-re-pointed files (design C2). Its header `expect=E0102` stays true.

Note (unverified): through a counted `dyn`, `trait_recv_mode` gives `own self` the plain receiver, where `unique self` is E0101. A counted `dyn` holds only counted implementors, so the copy is sound (judgement). Any file whose verdict this changes goes on the same list.

### G6. A call through `dyn` reads the declaration's other parameters as written

Today (source; probe). `Ck::dyn_method` converts each non-receiver parameter with `conv` as written and sets every read flag false (types.rs). In a marked file, `sealed trait Sink { fn put(self, b: Bytes): Int; }` reads `b` in a direct call (prints 3 and 3), but `d.put(b)` twice through a `dyn` is E0102. repros_035/r1_l04 respelled (`b: borrow Bytes` to `b: Bytes`, `a: var Bytes` to `var a: Bytes`) gives E0118 "moved by" and E0102 on top of its two old E0118 "changed by" errors.

Proposal. `dyn_method` takes its parameter list and read flags from the normalised declaration (`normalised_decl`, `Self` read as the `dyn` type). The receiver follows G7. Then a marked declaration means the same in a direct call, a bound call (G3) and a `dyn` call.

DECISIONS effect: same as G3 (the normaliser at one more use).

## 4. Kept shapes outside B-837's text

Goal 296's PM-3b note already names these shapes. The flip needs each one closed, because an old spelling left in a file becomes a parse error.

- **G7 receivers through `dyn` (35 rows).** Today `trait_recv_mode` reads an unmarked `self` of a marked trait only for a unique `dyn`. For a counted or lent `dyn` it gives a copy. So prototype/tests/programs/dyn_leak_1_ok_borrow_only.cm respelled (`borrow self` to `self`, `unique self` to `own self`) and marked fails E0106 at `d.area()` inside `fn look(d: borrow dyn Shape)` (probe). Unchanged, it prints `200 59700`. Proposal: an unmarked `self` reads for every kind of implementing type, in the declaration, in each impl and through every `dyn`. `own self` takes it: a move of a unique implementor, a copy of a counted one. Design section 3 already says "Receivers: `self` = read". The rule makes the counted case follow it. Without it, the three views of one receiver would disagree for counted implementors: decl and impl would be a copy while a lent `dyn` passes a borrow. The C for that mismatch was not checked (unverified). Architect decision: it clarifies 103.79 for receivers. Counted receivers that escape (builder-style methods) then need `own self` (count unverified).
- **K1 `p: borrow[p] T` parameters (42 rows).** `fn head(b: Bytes): borrow[b] Bytes { b }` in a marked file prints 3 and 3, the same as `b: borrow[b] Bytes` (probe). This is a tool rule only: `fix --modes` respells the parameter and keeps the return.
- **K2 `: unique T` of a counted `T` (1 return; the 14 `type-change` rows are the parameter case).** A unique counted value is a type, so it stays as written (`own x: unique T` for parameters, as the tool already writes). examples/guide/04_structs_enums.cm:23 is converted by hand in the flip lane.
- **K3 `unique self` of a counted implementor (3 rows: prototype/tests/programs/trt_3_run_sealed_shapes.cm:17 and :22, repros_035/r1_a01_baseline.cm:14).** Spell it `own self`. For a counted type that is a copy (G7), so R-TRT-8 compares a copy with a copy. The caller loses the value under `unique self` anyway, so the change is not visible (judgement). The harness proves it per file.
- **K4 a counted parameter named by `borrow[p]` (4 rows, plus a route for G3's 11).** Proposal: a parameter or receiver that the return's `borrow[p]` names reads (internal `borrow`), whatever its kind. That is the only meaning in which `borrow[p]` is valid, it is read from the signature alone, and it keeps the E0118 repros meaningful.

## 5. What lane 296 keeps

Lane 296 (lanes/queue/296-param-mode-corpus-switch.md) says "do not launch as written". Lane 296a (117.296) took A7 and A8, and lane 300 (117.300) took A2 to A5. Both are merged (T24, T25). By 117.300 and lane 300's goal NOTES, lane 296 keeps:
- A6, the files the rewrite leaves as written: the gate-closure files (they change only with a human `--allow`), with tools/gen_arena_forms.py and the 910 files it generates; PM-1's nine `modes_*_old.cm` partners; the counted-borrow exception files, derived again on its base (lane 300's harness: 14, all confirmed); the kept rows (145 today, section 2); the 48 files the tool skips; the Rust test snippets; every file whose lines a hand-written test or baseline names, with its import group.
- The corpus run into scratch and its commits. C2 (ii) to (iv): byte equality with the write run, the last-code-commit dry run, no change to A6 files.
- The design measures: arena fuzz full gate, broker K, D and B, and the broker cost H1 to H4 (or byte-identical C).
- One emit-C baseline regeneration, test_index.jsonl and rule_mutations.json, and docs/measurements/param_mode_fix_review.tsv from its tool commit. The review file is still include-era: it lists 115 `kept` against today's 145.
- The B-614 records and the Opus review of the whole rewrite.
- The chain_values.cm choice of 117.28: teach `testlower::bindable` that a plain unique-kind read parameter of a `read_default` function is a borrow, or keep the file as written. 117.28's reversal trigger removes the named exception once either is done.

Lane 296 keeps none of the B-837 rules: its STOP RULE names "a B-837 decision" as a stop. Its goal must be rewritten before launch. It must start from main after lane 300 and re-find its facts by name, because the file counts moved: 3,323 in its FACTS, 3,534 now.

## 6. Order (recommendation)

1. Goal 322 (W2): the B-837 rules G1 to G6, G7 and K4 in the normaliser and the two call paths, plus tool rules for them and K1. This is reversible because the rules act only in marked files. It changes types.rs, so it needs an Opus soundness review (117.25). Rule tests are named `pm3b_<gap>_<shape>`.
2. Lane 296, rewritten after 322 merges: the corpus rewrite under the marker.
3. PM-3b: the one-way flip (section 7).

Trade-off: the rules come one lane before the corpus run, which delays it. In return the corpus is rewritten once (the design's "files are rewritten once" reasoning, section 6), and the 145 kept rows become edits instead of a hand list for PM-3b. If W2 must merge 322 and the rewritten 296 into one goal, it becomes size L or more and mixes a soundness review with a corpus diff. Not recommended.

Marked files on main whose meaning a rule changes: G4 turns a marked generic `x: T` from a copy into a read, and G6 turns a marked `dyn` parameter from a move into a read. Lane 322 must list every such file with its old and new verdict, as lane 300 did for A2.

## 7. PM-3b flip criteria

### 7.1 Why lane 300's `kept` comparison is like-for-like

Lane 300's goal set C3 to `kept` at most 130, taken from F4. That figure was lane 296a's dry run on main e19b94bc, over 3,323 tracked .cm files. Lane 300 ran on the T24 checkout 4c68a019, which tracks 3,392 .cm files (`git ls-tree`; DECISIONS 117.30 says 3,393, a one-file difference I did not resolve, and it does not change the split). There the base binary already gives `kept 169`. Split by whether e19b94bc tracks the file, that is 130 old plus 39 new, which reproduces F4 exactly. The 39 rows are in 35 programs that T24 added (lane 298's c298_* and leak298_*, and std192_shake_03_ok_dyn.cm). The lane binary gives 104 old plus 39 new, 143 in all. On the corpus the ceiling was measured on, the lane gives 104 against 130 and the base 130, so the clause is met. The raw 143 against 130 compares two different file lists. 117.30 ruled it so and set the rule: a threshold measured on a corpus names its file count, and a later lane is judged against its base binary on the same files. Today's main gives 104 + 39 + 2 = 145 (section 2), which confirms the split.

### 7.2 Proposed criteria (blocking, at most 5; set in the PM-3b goal before it starts)

1. **Rules in.** G1 to G7 and K4 are merged with their rule tests. The flip lane's base dry run, over `git ls-files '*.cm'` (file count and commit named in the goal), prints `kept 0` and `kept-file 0`. If the goal must allow a non-zero bar, it names the file list. That bar is judged like-for-like: the base binary and the lane binary on the same list, and rows in files added after the list are counted in a column of their own (117.30).
2. **Equivalence before the flip.** On the flip lane's tool commit, `python3 tools/fix_modes_equiv.py` gives `FAIL files: 0` with no named exception (chain_values.cm fixed by lane 296, 117.28), and every exception row is confirmed with `--keep-counted-borrow`. After the marker is deleted, `--emit-c --no-line` writes byte-identical C for every file that was marked before the flip, so the flip is mechanical (goal 296 A1).
3. **One-way surface.** Old parameter spellings (`x: borrow T`, `x: unique T` other than `unique dyn T` and a unique counted type, postfix `x: var T`, `borrow self`, `unique self`) are parse errors with a fix hint. The marker is gone. F1's program (`fn len2(b: Bytes)` called twice) prints 2 and 2 with no marker. `python3 tools/complexity_ratchet.py` prints the six counts equal to their values in tools/layers/complexity_counts.tsv: no new error or warning code, keyword, grammar production or contextual word. `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w` is at most the base count and at most 9,000.
4. **Design measures** (design sections 7 and 9). `tools/arena_fuzz/run.py --gate full` reports no BUG_ASAN or BUG_DIFF. `bash broker/run_all.sh` prints K, D and B PASS. Broker H1 to H4 per-request instructions:u are at most 1.02 times the base median, or the broker C is byte-identical. After pass 4, `own` is on at most 40 percent of the unique-kind parameters in std plus broker (trigger 3, unchanged; the share of the G1 and G4 types is reported beside it as a note).
5. **Review.** One Opus soundness review of the flip and of rules G1 to G7 and K4 (design C5; medium for a first pass, high for a re-review, 103.77) leaves no open blocking finding.

Owner item before criterion 3 can hold: a human `--allow` for the gate-closure .cm files and generators (233 under tools/arena_fuzz/ and 320 under tools/child_test/ by goal 296's F6, not recounted; tools/arena_fuzz/gen.py, tools/fuzz/gen.py, tools/gen_arena_forms.py). Goal 296's notes already file it.

Reversal: design section 9's triggers stay as set. Before the flip, any trigger falls back to option C (the architect's call). After the flip, the owner decides.

## 8. Open questions and unverified points

- Architect: G1, G4 and G7 amend 103.79's "an unmarked counted parameter stays plain own" for three forms: a `dyn`, a bare type parameter and the receiver `self`. They stay within 103.74(4). They need one DECISIONS entry before goal 322 launches. If the architect refuses G1 or G4, the remaining options weaken core identity features 3 or 4 and go to the owner (DECISIONS 103.26).
- Owner: the human `--allow` of section 7.2. No other owner question.
- Unverified: the C for G7's counted receiver through a lent `dyn` (the lane runs its pm3b tests on both engines under ASan); function types and registry types with a `dyn` or a type-parameter parameter (G1, G4 should follow the same normaliser, as registries already do); the corpus counts of escaping `dyn`, generic and counted `self` parameters, which decide how many `own` words the tool adds.
- E0102's help "declare the parameter as borrow" and E0601's empty trait name name old or missing words. PM-3b's help-text pass covers them (goal 296's PM-3b note). Neither needs a new code.

## 9. For W2: rules, codes, programs and checks per gap

Each program is the smallest that shows the gap on main 2f71ade9 (probe). A rule test or run in the lane uses the same text. `SH` is this prefix:

```
// modes: new
sealed trait Shape { fn area(self): Int; }
unique type Sq { side: Int, data: Bytes }
struct Circle { r: Int }
impl Shape for Sq { fn area(self): Int { self.side } }
impl Shape for Circle { fn area(self): Int { self.r } }
```

**G1 `dyn` parameter reads.** Rule: an unmarked `d: dyn T` is internal `borrow dyn T`, and `own d: dyn T` is the counted copy. Codes (existing): a read `d` returned is E0103, stored in a field is E0106, a unique `dyn` given to `own d: dyn T` is E0601. Program:
```
SH + fn look(d: dyn Shape): Int { d.area() }
pub fn main() { let u: unique dyn Shape = Sq{side: 3, data: bytes_new(8)}; let c: dyn Shape = Circle{r: 2}; print(look(u)); print(look(u)); print(look(c)); }
```
Today: E0601. Check: it prints `3`, `3`, `2` on the interpreter and in C. `own d: dyn Shape` given `u` rejects E0601. A read `d` stored in a struct field rejects E0106. The dry run prints no `borrow of a dyn` review line.

**G2 `unique dyn` is a type.** Rule: an unmarked `x: unique dyn T` reads (as G1), `own x: unique dyn T` moves, and a `: unique dyn T` return stays as written. Codes: E0102 for a use after `own`, E0601 for a counted `dyn` given to `own x: unique dyn T`. Program:
```
SH + fn look(d: unique dyn Shape): Int { d.area() }
pub fn main() { let u: unique dyn Shape = Sq{side: 3, data: bytes_new(8)}; print(look(u)); print(look(u)); }
```
Today: E0102. Check: it prints `3` twice. With `own d` and two calls it rejects E0102. The dry run keeps no `unique return of dyn` row.

**G3 bound calls use the normalised declaration.** Rule: `Trait::m[T]` is built from `normalised_decl` with `Self` read as `T`, read flags included. Codes: an escaping read is E0103, an aliasing call is E0118. Program:
```
// modes: new
unique type R2 { buf: Bytes, k: Int }
sealed trait Gt { fn lend(self): borrow[self] R2; }
impl Gt for R2 { fn lend(self): borrow[self] R2 { self } }
fn use2[T: Gt](t: T): Int { discard t.lend(); 5 }
pub fn main() { let r = R2 { buf: bytes_from_str("abc"), k: 1 }; print(use2(r)); print(use2(r)); }
```
Today: E0601 and E0102 as written (`t: T` is a copy, so G4 is needed too). With `t: borrow T` it is E0106 at the bound call (G3 alone). Check: it prints `5` twice. The dry run prints no `bound calls read the declaration as written` line.

**G4 a type-parameter parameter reads.** Rule: an unmarked `x: T`, with `T` a type parameter, is internal `borrow T`, and `own x: T` is today's plain `x: T`. Codes: `fn id[T](x: T): T { x }` is E0103 (write `own x`), a unique argument to `own x: T` is E0601. Program:
```
// modes: new
fn len_of[T](x: T): Int { 0 }
pub fn main() { let b = bytes_new(2); print(len_of(b)); print(len_of(b)); }
```
Today: E0601 and E0102. Check: it prints `0` twice. `id` without `own` rejects E0103, and with `own x` and `id(5)` prints 5. The `hk_*` helpers of std/data.cm, respelled `k: K`, pass their tests under the marker.

**G5 `own self` is `unique self`.** Rule: no change in the checker. r1_i02 is re-pointed in the lane's hand list. Code: E0102. Program: repros_035/r1_i02_self_recv_unique_dyn.cm with `fn m(own self)` and the marker. Check: exactly one diagnostic, E0102 at the second call. A one-call twin prints `11`.

**G6 `dyn` calls use the normalised declaration.** Rule: `dyn_method` takes the parameter list and read flags from `normalised_decl` with `Self` read as the `dyn`. Codes: E0102 for a moved `own` argument, E0118 for aliasing. Program:
```
// modes: new
sealed trait Sink { fn put(self, b: Bytes): Int; }
struct S { k: Int }
impl Sink for S { fn put(self, b: Bytes): Int { bytes_len(b) + self.k } }
pub fn main() { let d: dyn Sink = S{k: 1}; let b = bytes_new(2); print(d.put(b)); print(d.put(b)); }
```
Today: E0102. Check: it prints `3` twice. The same trait with `own b` called twice through `d` rejects E0102. repros_035/r1_l04 respelled and marked gives exactly its two old E0118 "changed by" errors, one line lower.

**G7 and K4 (outside B-837, needed for `kept 0`).** G7 rule: an unmarked `self` reads for every implementing type. Check: prototype/tests/programs/dyn_leak_1_ok_borrow_only.cm respelled and marked prints `200 59700` (today E0106), and the dry run prints no `an unexpected change` row for a `self`. K4 rule: a parameter named by the return's `borrow[p]` reads. Check: the 4 `a counted copy cannot be the borrow source` rows are gone, and their files are identical in the harness. K1 is a tool rule: `b: borrow[b] Bytes` becomes `b: Bytes`, with no `borrow[x] kept as written` row left.

Every check above runs on main after lane 300, on both engines (DECISIONS 103.54 item 1). A goal re-finds every fact here by name on its own base before citing it.
