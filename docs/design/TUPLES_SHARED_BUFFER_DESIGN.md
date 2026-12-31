# Tuples or a second return value, and a read-only buffer shared between riverflows

Status: current
Area: design
Covers: tools/caiman/backlog.cm, examples/channel_pipeline.cm, examples/guide/10_channels_cancel.cm, tools/caiman/gaps/g03_no_tuples.cm, GRAMMAR.ebnf, docs/spec/CORE_CALCULUS.md

Date: 2026-10-21. Lane 162 (design, docs only). Backlog: B-627 (no tuples or second return value), B-609 (no read-only buffer shared between riverflows), B-636 (list literal, closed here), B-086 (Result helpers, split for lane 163). Decision: DECISIONS 116.162. No product code and no spec rule text changes in this lane; section 6 proposes rule text and lane 163 writes it.

## 0. Answer

- **B-627: the struct-return idiom.** A function that has two or more results returns one named struct, and the caller binds it with `let S { a, b } = f();`. It works today in the interpreter and in C (probes in section 1). It needs no keyword, no contextual word, no production and no error code. The tuple forms that GRAMMAR.ebnf already has stay in the grammar, but they are deferred: the prototype does not build them in v1. A second return value and `var` out-parameters are refused as the documented form (section 3).
- **B-609: parked at P3.** 0 of the 91 scanned programs share one Bytes between riverflows. The trigger to reopen it is fixed: "a Kafka lane (067 to 108) needs one buffer read by two riverflows without a copy". Section 5 states in words what building it would do to R-OWN-1 and R-SND-2.
- **B-636: done.** Lane 121 added the Vec literal (DECISIONS 107.4). It was closed with `python3 tools/backlog.py set`, note "Vec literal by lane 121, DECISIONS 107.4; List[T] stays B-425".
- The STOP RULE does not fire, because the struct-return form needs no new keyword, contextual word or error code.

## 1. Facts re-checked by this lane

All probes used the release binary `prototype/target/release/caiman-proto` of the main checkout. It was built at main 7ba50946, which has the same code as this lane's base 64a9df04 (the commits between them change only docs). The probe programs are in the worktree's git-ignored `scratch/p162/`. "Both engines" means the interpreter and `--run-c` (C via the host cc), with the same output.

| Fact | Probe | Result |
|---|---|---|
| g03 still fails | `tools/caiman/gaps/g03_no_tuples.cm` | `error: parse error at line 4: expected type name, found (` (both engines); the JSON diagnostic has `"code": null` |
| Struct return plus destructuring | `ok1_span.cm` | prints `4` and `7` (both engines) |
| A struct sent on a channel | `ok2_chan.cm` | `contiguous batches 3`, `sum 150` (both engines) |
| A struct returned through `spawn` and `join` | `ok5_join.cm` | `4 6` (both engines) |
| A `unique type` with a Bytes field returned and destructured | `ok9_unique.cm` | `3 2` (both engines) |
| `..` in a let pattern, and shadowing by a second destructuring | `ok3b.cm`, `ok6_shadow.cm` | `9`; `1 3` then `10 12` (both engines) |
| Field renaming `let Span { lo: a, .. }` | `ok3_rename.cm` | parse error `expected }, found :` (the grammar has it, FieldPat; the prototype parser does not) |
| Struct pattern in a match arm | `ok4_qd.cm` | parse error `expected =>, found {` |
| Generic struct `struct Pair[A, B]` | `ok7_generic.cm` | parse error `expected {, found [` (so no generic pair type is possible today) |
| `var Int` out-parameter | `p_varint.cm` | `1 3` (both engines) |
| Bytes moved into two spawns | `sb1_two.cm` | E0102 `b is used after it was moved`; its help text says "clone `b` before the move" |
| `.clone()` on a Bytes | `sb2_clone.cm` | E1401 `clone needs a channel end, found unique Bytes` |
| A Str shared by two spawns | `sb3_str.cm` | prints `10` (both engines) |
| B-086 helpers generic over T with a fixed error type | `b086_ok.cm` (`unwrap_or[T]`, `ok_or[T]` over `ConvertError`) | `12 7`, `5` (both engines) |
| B-086 generic over the error type | `b086_fail.cm` (`[E: Error, T]`) | E0601 "`E` is bounded by `Error`, which is not a user trait", plus E0501 |
| Function values | `bench/algos/gaps/g16_fn_value.cm` | parse error `expected type name, found fn` |
| List literal | `tools/caiman/gaps/g12_no_list_literal.cm` | prints `Vec(3)`. `python3 tools/caiman/test_gaps.py` therefore reports "1 no longer show their gap" (g12) on main |

## 2. Counts over the 91 programs (A-R-M)

**Scanned set** (verified: `find`, 91 files): tools/caiman/gaps g01 to g13 (13), tools/caiman/backlog.cm (1), examples/ including the guide and pkg_demo (27), bench/algos tierA to tierD (19), bench/algos/gaps g01 to g31 (31).

**Method.** All scans are grep runs over the 91 files, and every hit was read by hand.

1. Paired function names (lo/hi, start/end, min/max, first/last, q/r, x/y).
2. Scalar `var` out-parameters (`: var Int|Float|Bool|Str|...`). There are 0 hits.
3. Packing arithmetic: `* <constant> +` or `<<` into one Int, decoded again with `/` and `%`.
4. Every `spawn` call site, with the type of each argument. There are 20 sites in 8 programs.

Every hit listed below is verified. That the scan finds every need is not verified: a pair that has neither a paired name nor packing arithmetic would be missed.

| Set | Programs scanned | Need a tuple or second value | Need a shared read-only buffer |
|---|---|---|---|
| tools/caiman/gaps | 13 | 1: g03_no_tuples.cm:4 | 0 (no spawn) |
| tools/caiman/backlog.cm | 1 | 1: backlog.cm:460 `bl_lo` and :477 `bl_hi`, each through `bl_bar` (:412); 21 paired call sites (:509 to :1302) | 0 (no spawn) |
| examples (27) | 27 | 2: channel_pipeline.cm:29 (packs `ok * 1000000 + vi_sum(batch)`, decoded at :44 and :45); guide/10_channels_cancel.cm:26 (packs `seen * 1000 + sum`, decoded at :44) | 0 (spawn sites channel_pipeline.cm:38 to :41, guide/09_riverflows.cm:23, :24, :28, :29, guide/10_channels_cancel.cm:41, :42, :47, guide/11_sync.cm:23, :24, :31, guide/21_idioms.cm:78, :87: Int arguments and channel ends only) |
| bench/algos tierA to tierD | 19 | 0 | 0 (spawn sites tierD/pingpong.cm:20, tierD/threadring.cm:25, :35: Int and channels) |
| bench/algos/gaps | 31 | 0 | 0 (spawn site g24_recursive_spawn_ring.cm:2: Int and a channel) |
| **Total** | **91** | **4** (FACTS: 3) | **0** (FACTS: 0) |

**Differences from FACTS, per file.**
- examples/guide/10_channels_cancel.cm:26 is **added**. The consumer packs two results, `seen * 1000 + sum`, into one Int so it can send them on the `report` channel, and main decodes them at line 44. This is the same pattern as channel_pipeline.cm. The FACTS scan listed channel_pipeline only. The struct form removes this packing too (lane 163, section 7).
- **Excluded hits** (read, judged not a need):
  - bench/algos/tierA/collatz.cm:20 (`best * 10000000 + best_start`) and tierA/fannkuch.cm:86 (`checksum * 100 + maxflips`) are checksums whose format the benchmark contract and the Rust twins fix ("checksum = steps * 10^7 + start", collatz.cm:1). They are not two values.
  - tools/caiman/backlog.cm:1131 packs a three-part sort key into one Int, so that an Int vector can be sorted. Its fix is a sort over structs (bench gap g17), not a pair return.
  - examples/guide/07_vec_map.cm:22 calls `vi_min` and `vi_max` on the same vector. That line shows the library to the reader. It is not a program that needs both from one scan.

The shared-buffer count matches FACTS: 0. The only source of the need is docs/research/mechanisms/kafka-segmented-log.md line 368 (section 9, "No read-only shared buffer between riverflows"). Kafka lanes 067 to 108 are P3.

## 3. Forms compared for B-627

Four forms are compared:

- **(S) Struct return:** `fn f(): Span { Span { lo: a, hi: b } }` with `let Span { lo, hi } = f();` or `let c = f(); c.lo`.
- **(T) Tuples as in GRAMMAR.ebnf:** tuple types at line 154, patterns at line 171, expressions at line 204.
- **(R) A second return value:** Go-like multiple results, `fn f(): Int, Int` and `let a, b = f();`. These are not in the grammar.
- **(V) `var` out-parameters:** `fn f(..., hi: var Int): Int`. This works today.

**Programs.** "Lines" counts the lines of code that change. backlog.cm has 1,390 non-blank, non-comment lines (`grep -cvE '^\s*(//.*)?$'`). Rescans are counted as `bl_bar` calls per (lo, hi) pair.

| Program | Today | (S) struct | (T) tuples | (R) second value | (V) var out |
|---|---|---|---|---|---|
| backlog.cm definitions | `bl_bar` 15 + `bl_lo` 7 + `bl_hi` 3 = 25 lines | `struct Span` 1 + `bl_span` 24 = 25 lines (probe) | 24 (no struct line) | 24 | 24 |
| backlog.cm call sites (21) | 7 sites use two `let` lines, 10 use both calls inline, 4 are mixed | -7 + 10 = **+3 lines** (estimate) | +3 | +3 | +27 (a `var` line before each call; estimate) |
| backlog.cm `bl_bar` scans per cell | 5 for k >= 1, 3 for k = 0 | **1** (one scan stops at bar k+1) | 1 | 1 | 1 |
| channel_pipeline.cm (47 lines) | 1 pack, 2 decodes; the sum must stay under 1,000,000 | 49 lines, **packing removed** (probe: output byte-identical, both engines) | 47 lines, removed, but it needs tuple element types in `Channel[...]` | **not removed**: a second result is not a value and cannot be sent | **not removed**: same reason |
| guide/10_channels_cancel.cm (52 lines) | 1 pack, 2 decodes; the sum must stay under 1,000 | 54 lines, **packing removed** (probe `cc_struct.cm`: output byte-identical, both engines, and equal to the `.expected` file) | removed | not removed | not removed |
| g03_no_tuples.cm (9 lines) | parse error | rewritten in struct form (+1 line); runs | compiles unchanged | needs new syntax | rewritten |

**Cost.**

| Cost | (S) struct | (T) tuples | (R) second value | (V) var out |
|---|---|---|---|---|
| Reserved keywords | +0 | +0 | +0 | +0 |
| Contextual words | +0 | +0 | +0 | +0 |
| Grammar productions (127 today) | +0 | +0 (already in the grammar) | +2 or more (a result list and a multi-binding let; estimate) | +0 |
| Error codes (106) | +0; E1401 text widened | +0 likely (arity mismatch as E1401; unverified) | +0 likely (unverified) | +0 |
| Calculus plus concepts words | +115 (section 6) | more (estimate 200 or more: tuple type, pattern, `Send` and modes of a tuple of unique parts, move of one part) | about as many as tuples | +0 |
| Compiler files touched | 2: parser.rs (fix text of a code-less parse error), types.rs (E1401 text at `let (a, b)`) | at least 6: parser, types, checker, mono, interp, cgen. The 11 files that handle `Stmt::LetFields` today (allocs, cgen, checker, interp, lower, mir_lower, mono, parser, tailcall, testlower, types) are the likely set (estimate) | the tuple set, plus result-list lowering in cgen and MIR | 0 |

**Why (S) is chosen, and why each alternative is refused.**
- (S) removes the rescans and the packing in all 4 programs. It costs 0 keywords, 0 words, 0 productions and 0 codes, and it touches 2 compiler files, for diagnostic text only. It also names the parts (`lo`, `hi`, `ok`, `sum`), so a reader of the call site sees what each part is. B-627 turns out to be mainly a teaching gap. LANGUAGE_GUIDE.md line 23 says "no tuples" and does not point to the struct form. Why lane 066 did not use the struct form is not verified.
- (T) is refused for v1. It is the second cheapest form in syntax: 0 productions, because the grammar already has it. Its build cost, however, is a new type kind in every pass (at least 6 files). Its fields have no names, and it adds 200 or more words of rule text, all for a need that (S) already meets on every scanned program. The grammar keeps the forms, so adding them later is not a breaking change (reversal trigger 1).
- (R) is refused. It needs new productions, and a second result is not a value: it cannot be sent on a channel, stored or returned through `join`. It therefore leaves the packing in channel_pipeline.cm and 10_channels_cancel.cm.
- (V) stays legal but is not the documented form. It needs a `var` before every call, it cannot be sent, and it brings the call under R-VAR-4 aliasing (E0118).

**Is (S) still worth it on backlog.cm alone?** Yes, because it costs no language change; the only work is rewriting the program. The lane 066 handoff names a "scan each row once" lever: keep the bar positions of a row in a Vec once per row. That lever needs neither a struct nor a tuple, and it would remove more work when several cells of one row are read. Its effect is not measured (unverified). The two levers combine: `bl_span` takes the scans per cell from 5 to 1, and a row cache would take them to 0 after the first cell. Lane 066 measured the rescans at 74 percent of the instructions of `list` (lanes/done/066-HANDOFF.md line 18). This note does not predict how much of that `bl_span` removes. Lane 163 measures it and follows DECISIONS 87.2 if it makes a prediction.

## 4. The chosen form: examples

**ok** (each was probed in both engines; section 1):
```
struct Span { lo: Int, hi: Int }
fn bounds(n: Int): Span { Span { lo: n, hi: n + 2 } }
let Span { lo, hi } = bounds(1);              // ok1: prints 4 for lo + hi
let Span { hi, .. } = bounds(7);              // ok3b: `..` skips the other fields
let s = bounds(7); print(s.hi - s.lo);        // ok3c: field reads, no destructuring
let Tally { ok, sum } = recv(result);         // ok2: a struct on a Channel[Tally] replaces packing
let h = spawn bounds(4);
let Span { lo, hi } = h.join();               // ok5: a struct through spawn and join
let Buf { b, n } = make();                    // ok9: unique type Buf { b: Bytes, n: Int } moves b out
```
**fail** (each probed; the code is the one the checker emits today, and lane 163 reuses it, no new code):
```
let Span { lo } = bounds(1);        // E1403 missing field `hi` in the destructuring of `Span`
let Span { lo, mid } = bounds(1);   // E1402 struct `Span` has no field `mid` (plus E1403 for `hi`)
let Pair { a, b } = bounds(1);      // E1401 `let Pair { .. }` destructures a `Span`
let (lo, hi) = bounds(1);           // E1401 today "expected Channel[_], found Span"; 163 widens the text to name the struct form
fn width(s: borrow Span): Int { let Span { lo, hi } = s; hi - lo }   // E0106 a borrow cannot be destructured
let x = make(); let Buf { b, n } = x; print(x.n);                     // E0102 `x` used after it was moved
let Span { lo, hi } = bounds(1); lo = 3;                              // E0112 `lo` is a let, not a var
fn bounds(n: Int): (Int, Int) { (n, n + 2) }                          // parse error (no code); 163 adds a fix text naming the struct form
```

**backlog.cm `bl_lo` and `bl_hi`, rewritten.** This version was probed. It was added to a scratch copy of backlog.cm together with a test that compares it with `bl_lo` and `bl_hi` for rows 0 to 2 and k from 0 to 11. `caiman-proto test` passed 93 of 93 units in the interpreter and in C; a negative control, the same test asserting a mismatch, failed. It keeps the current behaviour exactly, including the case of fewer than k bars, where lo is one past the end of the body.
```
struct Span { lo: Int, hi: Int }

// Cell k (0 is the item) of row r without surrounding spaces, [lo, hi), in one scan of the row.
fn bl_span(t: borrow Bytes, rows: borrow Bytes, r: Int, k: Int): Span {
    let e = bl_f(rows, r, 5);
    var s = bl_f(rows, r, 4);
    if k > 0 {
        s = e + 1;
    }
    var stop = e;
    var p = bl_f(rows, r, 4);
    var seen = 0;
    while p < e {
        if bl_at(t, p) == 124 {
            seen = seen + 1;
            if seen == k {
                s = p + 1;
            }
            if seen == k + 1 {
                stop = p;
                break;
            }
        }
        p = p + 1;
    }
    let lo = bl_skip_ws(t, s, stop);
    Span { lo: lo, hi: bl_trim_end(t, lo, stop) }
}
```
At a call site, `let sl = bl_lo(t, rows, r, 3); let sh = bl_hi(t, rows, r, 3);` becomes `let c = bl_span(t, rows, r, 3);`, and the uses read `c.lo` and `c.hi`. A call site with one cell can write `let Span { lo, hi } = bl_span(...)` instead. `bl_bar`, `bl_lo` and `bl_hi` are then unused and are deleted together with their tests.

## 5. B-609: parked

**Decision.** B-609 stays open at P3, note "parked by DECISIONS 116.162". Lane 163 drops it. **Reversal trigger:** "a Kafka lane (067 to 108) needs one buffer read by two riverflows without a copy".

**Forms considered.**
- **(a) Park** (chosen). The reason is that 0 of 91 programs need it. The one need is a P3 study line (kafka-segmented-log.md:368). The Kafka broker today keeps sealed summaries with their owner, which is the workaround B-609's own row names.
- **(b) A frozen buffer.** A builtin `freeze(b: unique Bytes): Frozen` would turn a unique Bytes into a counted, immutable, read-only buffer that the Bytes read builtins accept as `borrow Bytes`. It is refused for now. It needs a new prelude type name (not a keyword), rule text (about 80 words, estimate), cgen and runtime work for an atomically counted byte payload, and a test matrix, all for no program that needs it. It is the form to design first when the trigger fires.
- **(c) A copy:** `clone` on Bytes, which is E1401 today. It is refused, because the need is sharing without a copy and a clone is a copy. It also widens `clone`, which takes only channel ends today.
- **(d) Str as the shared form,** plus a moving Bytes-to-Str conversion (B-625). A Str is already a counted immutable value that two spawns share (probe `sb3_str.cm` prints 10). It is refused for now, because Str has no byte indexing (bench gap g30) and B-625 is its own open item. When the trigger fires, it is the cheapest option to check against (b).

**Effect on the ownership calculus** (stated now, even though B-609 is parked). With form (b), the text of **R-OWN-1** does not change: a frozen buffer is a counted, immutable value, which is the default R-OWN-1 already describes. Bytes itself stays `unique` (the checker names it `unique Bytes`). `freeze` consumes the unique Bytes, so no mutable alias remains. The Bytes builtins that write (put, push, clear) do not accept a frozen buffer; that refusal reuses E1401. **R-SND-2** applies unchanged: a send or a spawn capture of a frozen buffer shares it and sets its shared bit, so its count is atomic from then on. Because the payload is never written after `freeze`, no other synchronization is needed. The new rule would sit in section 14c (Bytes) of the calculus. Its word cost is counted when it is designed: 0 words now, because B-609 is parked.

## 6. Budget statement

| Item | Before | After lane 163 (proposed) | Delta |
|---|---|---|---|
| Reserved keywords | 30 | 30 | +0 |
| Contextual words (recorded debt, cap 10) | 12 | 12 | +0 |
| Grammar productions | 127 | 127 | **+0**. The tuple forms stay in GRAMMAR.ebnf with a "deferred, 116.162" comment, and FieldPat renaming is not built |
| Error codes | 106 | 106 | +0. Reused: **E1401** (its text is widened for `let (a, b) = e` when `e` is not a channel, under DECISIONS 106.150 W1); E1402, E1403, E0106, E0102, E0112 unchanged |
| Calculus plus concepts words | 8,309 | 8,424 | **+115** (`wc -w` of the proposed text below, the fence lines included); total at or below 9,000 |

`python3 tools/complexity_ratchet.py` on this lane's final commit prints PASS (keywords 30, contextual words 12, productions 127, error codes 106).

**Proposed rule text** (lane 163 writes it into docs/spec/CORE_CALCULUS.md section 14, after R-TYP-3; its tests go in rule_tests.rs):
```
**R-TYP-4** Two or more results travel as one struct: a function returns `S { a: x, b: y }` and the caller binds `let S { a, b } = f();`, which names every field of `S` unless `..` is written (E1403), names no field `S` lacks (E1402), needs a value of type `S` (E1401) and consumes it as R-OWN-11 says (a borrow is E0106). `let (a, b) = e` binds only a channel pair (E1401); the tuple forms of the grammar are deferred (DECISIONS 116.162).
ok:   let Span { lo, hi } = bounds(1)          // fn bounds(n: Int): Span
fail: let Span { lo } = bounds(1)              // E1403 missing field `hi`
```
(The two example lines go inside a code fence, as in the rest of section 14.)

## 7. Scope of lane 163

**Builds (B-627, struct-return form):**
1. tools/caiman/backlog.cm: `struct Span` and `bl_span` (section 4) replace `bl_bar`, `bl_lo` and `bl_hi`, at all 21 call sites. Acceptance: `python3 tools/caiman/test_backlog_cm.py` gives 590 of 590 on C and in the interpreter, and `caiman-proto test` passes every unit in both engines. `list` is re-measured with instructions:u (provenance per DECISIONS 73.1).
2. examples/channel_pipeline.cm and examples/guide/10_channels_cancel.cm send a struct instead of a packed Int. Their output must stay byte-identical; the `.expected` file of the guide does not change.
3. Diagnostics, with no new code. The code-less parse error at `(` in a type position gets the fix text "return a struct: declare `struct S { a: T, b: U }`, return `S { a: x, b: y }`, bind `let S { a, b } = f();`". The E1401 text at `let (a, b) = e`, when `e` is not a channel, names the same form.
4. Spec and docs: R-TYP-4 (section 6) with an ok test and a fail test; LANGUAGE_GUIDE.md line 23, which says "no tuples (except a channel pair); return two values as a struct", with a short example in the structs section; a GRAMMAR.ebnf comment on the three tuple alternatives (0 productions).
5. The gap programs. g03 is rewritten in the struct form with `// expect: run:`, and B-627 is set done with `tools/backlog.py`. g12, which prints `Vec(3)` today, gets its expectation updated (B-636 is done). `python3 tools/caiman/test_gaps.py` must then pass.

**Builds (B-086, the part writable now):** helpers generic over T with a fixed error type, such as `unwrap_or[T](r: Result[ConvertError, T], d: T): T` and `ok_or[T](o: Option[T], e: ConvertError): Result[ConvertError, T]`, in std/data.cm, and their IoError twins in std/io.cm. Lane 163 picks the names, which must not clash with the existing `opt_or`. They are tested in both engines (the probe `b086_ok.cm` passes today).

**Waits (B-086, the rest, which stays open):**
- Helpers generic over the error type (`[E: Error, T]`) wait until `Error` can be a bound (E0601 and E0501 today).
- `map_err` waits for function values (`let f: fn(Int): Int = inc;` is a parse error, bench gap g16).

**Dropped from lane 163:**
- B-609 (parked, section 5).
- The list literal (done by lane 121).
- Tuples (deferred).
- FieldPat renaming `let S { a: x }` and struct patterns in match arms. Both are in the grammar, but neither is needed for B-627, because a call site uses `c.lo` when the names clash.

## 8. Reversal triggers (set now, not changed after results exist)

- **B-627:**
  1. Generics reach struct declarations or `List[T]` (B-425), and at least 2 std or program functions need a result that is a pair of type parameters (for example `zip`, `partition` or map entries). Then build (T) as already written in GRAMMAR.ebnf.
  2. A re-scan of the same 91-program set, or of its successor, finds at least 5 structs declared only to be destructured at the line after the call. Then reconsider (T).
- **B-609:** "a Kafka lane (067 to 108) needs one buffer read by two riverflows without a copy". Then design (b) and check it against (d).

## 9. Unverified claims and open findings

- **Unverified:**
  - That the scan of section 2 finds every need.
  - The estimates of line deltas at the 21 call sites, the tuple word count and the files a tuple lane would touch.
  - Why lane 066 did not use the struct form.
  - The share of the 74 percent that `bl_span` removes.
- **Finding:** the E0102 help text "clone `b` before the move" is wrong for a Bytes: `clone` on a Bytes is E1401. Whether a backlog row tracks this is not checked.
- **Finding:** `python3 tools/caiman/test_gaps.py` fails on main for g12, which now prints `Vec(3)`. Lane 163 fixes it in step 5.
- **Prior art:** none claimed. The comparison is made on Caiman's own programs only.
