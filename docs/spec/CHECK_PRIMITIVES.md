# Check primitives: Check(Bounds) and Check(Overflow) in the MIR (B-434, B-220)

Status: current
Area: mir
Covers: prototype/src/mir.rs, prototype/src/mir_lower.rs, prototype/src/mir_exec.rs, prototype/src/mir_verify.rs, prototype/src/mir_opt.rs, prototype/src/mir_cli.rs

Source: lane 139, DECISIONS 106.139 (architect decisions K1 to K5). The C backend reads the AST, not MIR (`cgen.rs` has no MIR input; C over MIR is B-350), so nothing here changes the instructions of any C binary: the counts below are static checks in the MIR, never a speed claim.

## 1. What a check is

A run-time check is a MIR statement of its own, `StmtKind::Check(Check)`, placed just before the operation it guards. It fails with the message and exit status of the check it was split from (the run prints ``error: runtime error in `main`: <message>`` and exits 1 in `--run-mir`, as the AST interpreter does) or it does nothing. The operation after it is the plain operation: `Rvalue::Bin`, `Rvalue::Neg`, `Rvalue::Builtin` and `StmtKind::Mutate` carry `checked: bool`; lowering clears it when it emits the check (`.unchecked` in `--emit-mir`), and also lowers `wrapping_add`/`wrapping_sub`/`wrapping_mul` directly with `checked: false` and no `Check` (two's-complement wrap never traps). The `Check` takes the pending ticks of the operation, so a failing check spends what the failing operation spent and the `on_unwind` deadline count (R-OWN-9) is unchanged; a pass that deletes a check moves its ticks to the next instruction.

The executor keeps a guard in an unchecked operation: if the operation would have failed its old check, it fails with `internal: unchecked operation failed: <old message>`. A check deleted without proof is therefore a visible difference in the differential, never a silently wrong value.

## 2. Check(Overflow): `+ - * / %` and negation

`Check::Overflow { op, ty, l, r }` (`r = None` is a negation). The exact result of the operation, computed in 128 bits, must lie in the range of `ty` (R-RES-5, DECISIONS 22.2); for `/` and `%` the divisor must also be non-zero. Messages: `integer overflow` for `+ - *` and negation; `division by zero or overflow` for `/` and `%`. `%` fails exactly when `/` does (R-OPS-1: a zero divisor, or `MIN % -1`).

| op | fails when (per width W with range [MIN, MAX]) | message |
|---|---|---|
| add | a + b > MAX or a + b < MIN | integer overflow |
| sub | a - b < MIN or a - b > MAX (unsigned: a < b) | integer overflow |
| mul | a * b outside [MIN, MAX] (the 128-bit product of two UInt64 may itself overflow: that is an overflow too) | integer overflow |
| neg | -a outside [MIN, MAX]: signed MIN, and any unsigned a != 0 | integer overflow |
| div | b == 0, or a / b outside the range (signed MIN / -1) | division by zero or overflow |
| rem | b == 0, or a / b outside the range (signed MIN % -1) | division by zero or overflow |

Widths: Int8, Int16, Int32, Int, Int64, UInt8, UInt16, UInt32, UInt64 (`Int` is 64 bits). Shifts (`<<`, `>>`, R-OPS-4, message `shift out of range`) are not split: they keep their own check inside `Rvalue::Bin` (`checked` stays true); so do the bit operations, which cannot fail. Float and Str operands have no integer check: lowering emits no `Check` when the facts type an operand as Float, and the executor does nothing on a non-integer value when the facts could not tell.

Test per operation and width: `mir_check_tests::checked_add_sub_mul_div_rem_fail_exactly_as_before_per_width` runs, for each of the eight widths, an overflowing and an in-range case of add, sub, mul, div and rem (plus `MIN / -1`, `MIN % -1`, `MIN * -1` for signed widths) and both cases of negation; each is run on the AST interpreter, on the MIR and on the optimised MIR, which must give the same trace, error text and operation count, and the MIR must hold a `Check(Overflow)` for it. The interpreter's own tests of the same edges are `interp::tests::each_width_has_its_own_edges`, `int8_minimum_divided_by_minus_one_leaves_the_range`, `negation_leaves_the_range_only_at_the_bottom_for_signed_and_above_zero_for_unsigned` and `int64_min_divided_by_minus_one_is_the_division_panic`.

## 3. Check(Bounds): `bytes_get`, `bytes_set`, `slice`, wide accessors, and constant-width `bytes_get_be`/`bytes_put_be`

`Check::Bounds { op, buf, idx, n }`; the message is `bytes index out of range` (the C runtime's text).

| op | passes when (len = filled length, cap = capacity) | note |
|---|---|---|
| Get `bytes_get(buf, i)` (`n = None`, width 1), `bytes_get_i8/u16/u32/u64` (`n = Some(1/2/4/8)`), `bytes_get_be(buf, i, w)` (`1 <= w <= 8`, `n = Some(w)`) | `0 <= i` and `0 <= w` and `i <= len` and `w <= len - i` | |
| Set `bytes_set(buf, i, v)` (`n = None`, width 1), `bytes_put_be(buf, i, w, v)` (`1 <= w <= 8`, `n = Some(w)`) | `0 <= i` and `0 <= w` and `i <= len` and `w <= cap - i` | a write at `len` extends the buffer (R-BYT-1); one past it is an error |
| Slice `slice(buf, off, n)` (`n = Some(n)`) | `0 <= off <= len` and `0 <= n <= len - off` | the range is checked once, at the slice (R-SLC-1) |

Test: `mir_check_tests::bytes_get_set_and_slice_fail_exactly_as_before` and `mir_check_tests::b2288_wide_accessor_and_be_failure_edges_match_exactly` (in range, one past, negative, at `len`, past `len`, empty slice at the end, slice too long, negative length, width edges), three-way as above. Existing: `interp::tests::an_index_past_the_end_is_a_run_time_error`.

## 4. Lowering findings (what is and is not split)

- Split: add, sub, mul, div, rem and negation of integers; `bytes_get`, `bytes_set`, `slice`, `bytes_get_i8`, `bytes_get_u16`, `bytes_get_u32`, `bytes_get_u64`, and constant-width `bytes_get_be` / `bytes_put_be` (when the width operand is an integer constant in `1..=8`).
- Not split, still inside the operation: shifts; `wrapping_add`/`wrapping_sub`/`wrapping_mul` (lowered with `checked: false` and no check); dynamic-width or out-of-range-width (`<= 0` or `> 8`) `bytes_get_be` / `bytes_put_be` (preserving `"bytes width out of range"` before `"bytes index out of range"`); `bytes_get_i16`/`i32`/`i64`, `bytes_put_i16`/`i32`/`i64`, `bytes_copy`, `bytes_push_*`, `bytes_put_text_int`, `bytes_eq`, `crc32c`, `crc32c_update`, `bytes_hash64`, `str_hash64` (each checks a width and a range of its own); the host builtins. The backend-parametric `arith_edges` suite is section 7.
- The check reads its operands as copies (a `Move` of a temporary would empty it); the verifier requires every integer operand to be an integer constant or a local the facts did not type as something else, a buffer operand to be a local, `Get`/`Set` to carry `n = None` or `n = Some(Int)`, and `Slice` to carry `n = Some(_)` (test: `the_verifier_rejects_a_malformed_check`).
- The two operands are evaluated before the check, so the failure order of the source is kept (the operands of `a + f(x)` run before the add checks).
- After `copy_propagate` a temporary that feeds both a check and its operation is read twice and is no longer a forwarding candidate; the passes' counts of copies removed fall a little, the program is the same.

## 5. The pass (`mir_opt::eliminate_checks`, `CAIMAN_MIR_OPT=1`)

`CAIMAN_MIR_OPT` is `0` or unset (off), `1` (copy propagation, dead blocks, check elimination) or an error (exit 2, `CAIMAN_MIR_OPT must be 0 or 1`). The pass reads the MIR, not the source-string `RangeFact`s (those stay a reporting aid).

Facts, per function:
- *Definitions and offsets.* Every local updates its facts on each definition (a `TakeVar` of a local, a `var` argument, kills its facts unless interprocedural analysis proves the `var` parameter read-only: lane 527, B-1897). `nonneg(x)` holds when every reaching definition is a constant >= 0, a copy or sum of non-negative locals, `bytes_len`, or guarded by a branch comparison (`x >= 0`, `!(x < 0)`, `0 <= x`, `lo <= x` with `nonneg(lo)`). For functions with `Check(Bounds)`, `add_const` flow-sensitively tracks `d == base + k` (`k >= 0`) from overflow-checked `Int` additions (killed whenever `d` or `base` is redefined or mutating-`TakeVar`ed).
- *Guards.* A forward must-analysis of comparison facts `x + k < rhs` and `x + k <= rhs` (`k >= 0`, `rhs` a local or constant) on integer (`ty != Float`) comparisons (`<`, `<=`, `>`, `>=`), seeded on both `then` and `els` edges and killed by any definition of either side; a copy `d = x` inherits the facts of `x`. A block no path reaches has no facts.
- *Buffers.* `len_of(h) = b` when `h` currently holds `bytes_len(b)` (or a copy). `new_of(n) = b` when `b = bytes_new(n)` for a local `n` (killed when `n` is redefined or mutating-`TakeVar`ed). `b` is *stable* when it has at most one definition (a parameter counts), is never `TakeVar`ed by a mutating callee, is never read as a `Move` operand, and any `Mutate` that names it is non-shrinking (`bytes_set`, `bytes_put_be`, `bytes_put_i16/i32/i64`, `bytes_put_text_int`, `bytes_copy`, `bytes_push_be`, `bytes_push_copy`; `bytes_clear` and `bytes_truncate` mark it reshaped).

Removed when proved, otherwise kept (when in doubt, keep):
- `Check(Bounds, Get | Set)` of `buf` at `idx` with width `w` (`n = None` -> `w = 1`, `n = Some(Const(Int(w)))` with `w >= 0`), where `idx` resolves to `(base, k)` (`k = 0` or `add_const[idx] = (base, k)` with `k >= 0`), when `stable(buf)`, `nonneg(base)`, and a guard `(base, cap_k, cmp, Local(h))` holds with `(len_of(h) == buf || new_of(h) == buf)` and `k + w <= slack` (`cap_k` for `<=`, `cap_k + 1` for `<`). `Slice` is never removed.
- `Check(Overflow)` of `x + 1` when a guard `x < y` (`k = 0`, `y` any local, which the checker types as `x`, or a constant not above the maximum of the type) holds: the sum cannot pass the maximum. This is the `for#idx + 1` of the parser's `for` rewrite and the `i = i + 1` of a counting `while`.

Soundness conditions K3 and PV-1, as tests (`mir_check_tests::negative_*`, `mir_check_tests::take_var_*`, `mir_check_tests::b2288_*`): buffer reassigned in the loop; buffer shrunk in the loop (`bytes_clear`); buffer passed as `var`; the index, the bound, the `bytes_new(n)` size, or the guarded counter passed as `var`; lower bound negative (`(0 - 1)..n`) or unknown (a parameter); bound not tied to `bytes_len`/`bytes_new` of the same buffer (a literal, or the length of another buffer); index computed as `i + 1`; `pos + K <= len` without `nonneg(pos)`; `Int::MAX` overflow trap on `pos + K`; off-by-one window bounds (`off + w == K + 1`, `pos + 15 <= len`, `while j <= n`); plus a loop that rewrites its counter before the increment. Each keeps the check (count unchanged at `=1`) and gives the same run as at `=0`.

## 6. Static counts on the kernels (`--mir-stats`, keys `checks_*` and `removed_*`)

Counts are of MIR statements, not executions (`caiman-proto --mir-stats` with `CAIMAN_MIR_OPT=1` on B-2288).

| kernel | bounds checks | removed | overflow checks | removed |
|---|---|---|---|---|
| K1 `bench/kernels/k1/kernel.cm` | 11 | 2 | 37 | 5 |
| K2 `bench/kernels/k2/kernel.cm` | 26 | 0 | 75 | 5 |
| K4a `bench/kernels/k4/kernel_a.cm` | 13 | 0 | 32 | 2 |

K1's bitmap buffer `bm = bytes_new(nbytes)` loses both of its `Check(Bounds)` statements (`bytes_put_be(bm, j, 1, acc)` and `bytes_get(bm, j)` under `while j < nbytes`); its remaining bounds checks are in `emit` and the `i * 8` / `row * 8` column accesses. K2 reads at positions read from the data (and `emit` constant positions); K4a reads through `bytes_get_be` at computed/data offsets. The overflow checks removed are the `i = i + 1` of the counting loops. Ceiling reference: `docs/measurements/CEILING_L062.md` (all checks off 14.30 percent; bounds only K1 -2.8, K2 -11.8, K4a -14.1 percent). Those are ceilings, not forecasts; any percent claim follows DECISIONS 87.2.

## 7. Not here (K5)

General intervals; hoisting loop-invariant checks; stride-scaled `i * 8` elimination; B-223's K1 on/off ratio.

The rule for adding a backend (B-434): the backend-parametric conformance suite is `prototype/tests/arith_edges.rs`. Its engines are the `ENGINES` list there, one `(name, runner)` entry each (the interpreter, `--run-mir` and C today). A new backend adds one `ENGINES` entry with its runner and must pass the suite unchanged: every (width, operation) edge must print the oracle's result or stop with the oracle's message, and match the first engine in full. The suite adds no check for it; a failure names the engine, and the fix belongs in that backend's lowering of the `Check` primitives.

## 8. The deadline tick rule (B-213, lane 194 M3, DECISIONS 117.194)

**Rule T-1.** A deadline counts logical operations (DECISIONS 17.5): the unit is the operation the AST interpreter counts, not time and not a MIR instruction. Every executor of a program keeps, on each executed path, the same operation total as the AST interpreter: the total of an `on_unwind` deadline, of a whole run (`CAIMAN_OPS=1` prints `ops: N` on stderr) and of a loop body are equal across engines. An engine that does not execute the AST's operations one by one (the MIR executor, a later backend) pays them through a per-instruction count and must keep the total, whatever it runs in place of an operation.

How the MIR keeps it. Every `Stmt` and `Block` carries `ticks`, the AST operations it stands for (`mir.rs`, `Stmt::ticks`); lowering sets them so that each path adds up to the AST's count, and the executor charges them as it runs the instruction. A statement lowering adds that has no AST operation (`Check`, `Drop`, `ArenaEnd`, the drop of a `with` close on the error path) has `ticks: 0` or takes the pending ticks of the operation it follows, so it never moves a total. A pass that deletes an instruction (`mir_opt`: dead blocks, forwarding copies, `eliminate_checks`) moves the deleted ticks to the next instruction of the block, or to the block's own `ticks` (section 5, `mir_opt.rs` header).

The test. `prototype/tests/mir_diff.rs` runs every corpus program in the AST interpreter, in the MIR executor and in the MIR executor after `CAIMAN_MIR_OPT=1`, and requires the same stdout, the same stderr (which carries the `ops:` line) and the same exit status: equality of the operation count is the check of T-1 for whole runs. `prototype/src/mir_check_tests.rs` (`Runs::agree`) compares the count per program in unit tests. Lane 194 ran it on 3382 files (2090 lowered and compared) and on the kernels k1, k1 std and k2 at full size (`lanes/done/194-HANDOFF.md`).

What T-1 does not say. Equal totals on whole runs do not prove equal totals at every instant: a deadline that expires part-way through a path depends on where the ticks fall inside it. The per-instruction placement is fitted to the AST interpreter (lane 017, finding 2), and the loop-deadline sweep of DECISIONS 26.10 is still not written; both stay open. The C backend reads the AST until B-350 and keeps its own count (`rt_tick`); when it reads MIR, T-1 is its requirement and `mir_diff` gains its engine (section 7).
