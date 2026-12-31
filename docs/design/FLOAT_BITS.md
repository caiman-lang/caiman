# FLOAT_BITS: a Float bit builtin pair, `float_bits` and `float_from_bits` (design note, no compiler change)

Status: draft
Area: design
Covers: std/num.cm, docs/spec/STD_NUM.md, docs/spec/STD_BUILTINS.md, tools/caiman/gaps/g14_no_float_bits.cm, tools/caiman/gaps/g15_no_float_from_bits.cm, tools/caiman/gaps/g16_num_exponent_ladder.cm

Lane 426, backlog row B-1013 (the row stays open: a build lane closes it). This note leaves the build lane everything it needs: what the pair means, the NaN rule, the types and names, a conformance table computed outside Caiman, the files a build touches, a sketch of the std/num helpers over the pair, the test plan, the risks, the measured cost of the code the pair would replace and the NaN facts of this host. Nothing here is built or validated in the compiler. **No gain is claimed:** the numbers in section 10 are a baseline for the later lane to compare against, not a prediction (COMMON 8, DECISIONS 87.2).

## 1. The gap

No builtin reads or writes the 64 bits of a `Float`. `print(float_bits(1.0))` on the release binary of the lane base prints `error[E1402]: unknown function `float_bits``, shown by the gap programs g14 and g15 (`python3 tools/caiman/test_gaps.py`). R-FLT-1 names `float`, `to_int`, `floor`, `ceil`, `round` as the only conversions and R-FLT-7 names `sqrt` and `abs` as the only Float math builtins; `& | ^ << >> ~` take whole numbers only (R-FLT-2). So std/num finds the exponent of `num_ln`, `num_log2` and `num_log10` by a comparison ladder (`_num_ilog2`) and builds `2^n` by square and multiply (`_num_p2`); g16 pins the line the ladder must keep giving (`num_log2(5e-324)` is `-1074.0`). Other lanes met the same wall: a Float cannot be stored in a `Bytes` (lanes 332, 336, 337), and std/mlscore rounds to float32 by arithmetic (lane 339) and a binary model file would need the builtin (B-1158).

## 2. Operations

Two prelude builtins. `Float` is an IEEE 754 binary64 number and `Int` is a 64-bit signed integer, so the 64 bits of a Float fit an Int.

- `float_bits(x: Float): Int` is the 64 IEEE bits of `x` read as a two's-complement `Int`: bit 63 is the sign, bits 62 to 52 the biased exponent, bits 51 to 0 the fraction. A negative Float (sign bit set) gives a negative Int; `-0.0` gives `-9223372036854775808`. A NaN gives the canonical NaN (section 3).
- `float_from_bits(b: Int): Float` is the inverse: the Float whose 64 bits are the 64 bits of `b`. Every one of the 2^64 patterns is defined. A pattern with an all-ones exponent and a non-zero fraction gives the canonical NaN (section 3).
- Round trip: `float_from_bits(float_bits(x))` has the bits of `x` for every non-NaN `x` (zeros with their sign, subnormals, infinities exact); for a NaN it is the canonical NaN. `float_bits(float_from_bits(b)) == b` for every `b` that is not a NaN pattern.
- Neither operation stops the program, allocates, or has an effect (they join the no-effect list of `sqrt` and `abs`).

## 3. NaN rule: canonical NaN (decision D2)

`float_bits` of any NaN answers `9221120237041090560` (`7ff8000000000000`, the positive quiet NaN). `float_from_bits` of any pattern with exponent field 2047 and a non-zero fraction answers that same NaN. Infinities, zeros (the sign of `-0.0` included) and subnormals are exact both ways. So every NaN is one value to a program on every engine and host, and the promise of R-FLT-3 (the same bits in every engine) stays true.

Why a rule at all. The hardware does not make one NaN: gcc and the x86 divider make `0.0 / 0.0` the negative quiet NaN `fff8000000000000`, ARM is said to make the positive one (unverified here: this host is x86-64), and rustc folds the same expression to `7ff8000000000000` at compile time while its run-time division gives `fff8000000000000` (table 3.1). Today a program cannot see the difference, because `print` writes `NaN` and a comparison with NaN is false. The pair is the first operation that can, so the rule must be fixed with the pair, not after.

**Table 3.1.** NaN bits on this host, from `tools/caiman/gaps/g17_nan_bits.c` (gcc) and `tools/caiman/gaps/g17_nan_bits.rs` (rustc). Versions: gcc 16.2.1 20260810, rustc 1.95.0, x86-64. Commands (from the repository root, scratch under `scratch/p`):
`gcc -O0 tools/caiman/gaps/g17_nan_bits.c -o scratch/p/cO0 -lm && scratch/p/cO0`, the same with `-O2` (`cO2`);
`rustc -C opt-level=0 tools/caiman/gaps/g17_nan_bits.rs -o scratch/p/r0 && scratch/p/r0`, the same with `opt-level=3` (`r3`).

| # | expression (C / Rust) | gcc -O0 | gcc -O2 | rustc opt-level=0 | rustc opt-level=3 |
|---|---|---|---|---|---|
| 1 | `0.0 / 0.0` constant | fff8000000000000 | fff8000000000000 | 7ff8000000000000 | 7ff8000000000000 |
| 2 | `0.0 / vz` (volatile / black_box zero) | fff8000000000000 | fff8000000000000 | fff8000000000000 | fff8000000000000 |
| 3 | `-(0.0 / 0.0)` constant | 7ff8000000000000 | 7ff8000000000000 | fff8000000000000 | fff8000000000000 |
| 4 | `inf - inf` constant | fff8000000000000 | fff8000000000000 | 7ff8000000000000 | 7ff8000000000000 |
| 5 | `sqrt(vm)`, vm = -1.0 (volatile / black_box) | fff8000000000000 | fff8000000000000 | fff8000000000000 | fff8000000000000 |
| 6 | library NaN: C `nan("")`, Rust `f64::NAN` | 7ff8000000000000 | 7ff8000000000000 | 7ff8000000000000 | 7ff8000000000000 |

What the table can show: on this host (Intel i7-10750H, x86-64) a compiler fold and a run-time operation can give different NaN bits for the same source expression (rows 1, 3 and 4 of the rustc columns, folded, against rows 2 and 5, run time), and the sign of `-(0.0 / 0.0)` follows the sign of the NaN it negates. What it cannot show: a difference between the Caiman engines. The interpreter is a Rust program that divides two `f64` values at run time (so on x86 it is expected, unverified, to give `fff8000000000000`, like the C build through gcc, whose fold agrees with the hardware here), and there is no way to read its NaN bits until the pair exists. The CPU families differ in the default NaN (x86 sets the sign bit, ARM does not) and this host cannot show that. The rule of D2 therefore rests on the R-FLT-3 promise, not on an observed split between the engines. A NaN can still reach a C library through `@foreign`; the rule does not cover that path (risk R6).

Alternative refused: pass the payload and sign through. It makes the result depend on how the engine or the C compiler produced the NaN, which table 3.1 shows is not one thing. Reversal trigger: a std library needs NaN payloads (NaN boxing, a tagged number); then a separate raw pair is added with its own rule and the canonical pair stays.

## 4. Types and names

- `float_bits` and `float_from_bits` are prelude builtins like `sqrt` and `abs`: not keywords, not contextual words, no grammar change, no new error code and no new warning code. No program in the repository defines either name today (grep over .cm, .rs, .h and .md found them only in planning documents and this lane's probes). A user function of the same name wins over a builtin: the lane ran `fn sqrt(x: Float): Float { x }` with `print(sqrt(4.0))` on the base binary and it printed `4.0`; the pair behaves the same way.
- An `Int` where a `Float` is wanted, and the reverse, stays E1401, as R-FLT-7 says for `sqrt`: `float_bits(1)` and `float_from_bits(1.0)` are errors. A whole-number literal takes `Float` from its context (R-FLT-1): `print(sqrt(4))` and `print(abs(-3))` print `2.0` and `3.0` on the base binary, so `float_bits(1)` is expected to be accepted the same way (inferred from `sqrt` and `abs`, untested; the builtin does not exist yet) and to mean `float_bits(1.0)`, while `float_bits(n)` with `let n = 1` is E1401. The tests of section 8 cover both.
- `float_from_bits` takes any `Int`.
- The shift operators on a negative Int need care (R-FLT-2, R-OPS-4: `>>` of a signed Int is arithmetic, shown by the unit test `Int, -1 >> 63 == -1` in interp.rs). The form `(bits >> 52) & 2047` is correct under an arithmetic or a logical shift, because the mask drops the copied sign bits. The form `bits >> 63` is **not**: it gives `-1`, not `1`, for a negative Float. Test the sign with `bits < 0`.
- Why the pair and not `frexp` and `ldexp` (decision D1). The pair covers the three needs of B-1013 (the exponent, the mantissa, a power of two by exponent) with two builtins. `frexp` returns two values and the language has no tuples (a struct carries two results, gap probe g03), so it would be two builtins by itself; `ldexp` covers only the third need. Refused: `frexp` and `ldexp` as builtins; a `float_exponent` and `float_mantissa` pair (reading only, no way to build a power of two). Reversal trigger: the build lane finds that the shift forms need more instructions than an `ldexp` call would (the baseline of section 10 is what to compare with), or a user needs a correctly rounded `ldexp` into the subnormal range, which two shifts cannot give; then `ldexp` is added next to the pair.

## 5. Conformance table

Expected values are computed outside Caiman with Python's `struct` module by the script below (the NaN rows use the constant of D2, since the rule is a choice, not a hardware fact). The script is the indented block between the `script` marker lines; the two tables after it, between the `tables` marker lines, are its output. Check, from the repository root (prints nothing and exits 0 when the table is byte for byte the script's output):
`cmp <(awk '/^<!-- script end -->$/{f=0} f{print} /^<!-- script begin -->$/{f=1}' docs/design/FLOAT_BITS.md | sed 's/^    //' | python3 -) <(awk '/^<!-- tables end -->$/{f=0} f{print} /^<!-- tables begin -->$/{f=1}' docs/design/FLOAT_BITS.md)`

Cross-checks made by the lane, not part of the table: (a) a C program (gcc `-O0`, `memcpy`) that prints the bits of 34 of the 37 `float_bits` input expressions (the three NaN rows `0.0 / 0.0`, `-(0.0 / 0.0)` and `sqrt(-1.0)` left out) gives the table's 16-digit word in 33; the `inf - inf` row gives `fff8000000000000` raw against the canonical word of the table, which is the rule of D2; (b) the 15 non-NaN values of the second table print on the base release binary as the text the script computes (`print(5e-324)` prints `5e-324`, `print(0.0 / 0.0)` prints `NaN`, and so on), so the input literals mean what the table says and the Float text of R-FLT-3 is what the script reproduces.

<!-- script begin -->

    # Conformance tables for float_bits and float_from_bits (D1, D2), computed with Python's struct module.
    # Usage: python3 table.py      (prints two markdown tables)
    import struct
    from decimal import Decimal

    CANON = 0x7FF8000000000000  # D2: the one NaN a program can see


    def bits_of(x):
        return struct.unpack("<Q", struct.pack("<d", x))[0]


    def signed(u):
        return u - (1 << 64) if u >> 63 else u


    def from_bits(u):
        return struct.unpack("<d", struct.pack("<Q", u & ((1 << 64) - 1)))[0]


    def text(x):
        """Float text of R-FLT-3: shortest digits, positional for decimal exponents -5 to 15, else scientific."""
        if x != x:
            return "NaN"
        if x in (float("inf"), float("-inf")):
            return "inf" if x > 0 else "-inf"
        if x == 0:
            return "-0.0" if bits_of(x) >> 63 else "0.0"
        sign, digs, ex = Decimal(repr(abs(x))).as_tuple()
        ds = "".join(map(str, digs)).rstrip("0") or "0"
        e10 = len(digs) + ex - 1
        sg = "-" if x < 0 else ""
        if -5 <= e10 <= 15:
            if e10 >= 0:
                ds = ds.ljust(e10 + 1, "0")
                return sg + ds[: e10 + 1] + "." + (ds[e10 + 1 :] or "0")
            return sg + "0." + "0" * (-e10 - 1) + ds
        return sg + ds[0] + ("." + ds[1:] if len(ds) > 1 else "") + "e" + str(e10)


    # (Caiman expression, Python value or None for a NaN)
    NAN = None
    BITS = [
        ("0.0", 0.0), ("-0.0", -0.0), ("1.0", 1.0), ("-1.0", -1.0), ("0.5", 0.5), ("2.0", 2.0), ("1.5", 1.5), ("-2.5", -2.5),
        ("3.0", 3.0), ("100.0", 100.0), ("0.1", 0.1), ("-0.1", -0.1), ("0.3", 0.3), ("3.141592653589793", 3.141592653589793),
        ("2.718281828459045", 2.718281828459045), ("123456.789", 123456.789), ("1e21", 1e21), ("1e-5", 1e-5),
        ("1.0000000000000002", 1.0000000000000002), ("0.9999999999999999", 0.9999999999999999),
        ("4503599627370496.0", 2.0**52), ("8.98846567431158e307", 2.0**1023), ("5e-324", 5e-324),
        ("4.9406564584124654e-324", 2.0**-1074), ("1e-320", 1e-320), ("2.225073858507201e-308", 2.225073858507201e-308),
        ("2.2250738585072014e-308", 2.2250738585072014e-308), ("1e308", 1e308), ("1.7976931348623157e308", 1.7976931348623157e308),
        ("-1.7976931348623157e308", -1.7976931348623157e308), ("-5e-324", -5e-324), ("1.0 / 0.0", float("inf")),
        ("-1.0 / 0.0", float("-inf")), ("0.0 / 0.0", NAN), ("(1.0 / 0.0) - (1.0 / 0.0)", NAN), ("-(0.0 / 0.0)", NAN),
        ("sqrt(-1.0)", NAN),
    ]
    FROM = [
        0, -(1 << 63), 0x3FF0000000000000, signed(0xBFF0000000000000), 0x3FB999999999999A, 0x400921FB54442D18, 1,
        0x000FFFFFFFFFFFFF, 0x0010000000000000, 0x7FEFFFFFFFFFFFFF, 0x7FF0000000000000, signed(0xFFF0000000000000),
        0x7FF8000000000000, 0x7FF0000000000001, signed(0xFFF8000000000000), 0x7FF8DEADBEEF0001, -1, 0x7FFFFFFFFFFFFFFF,
        0x4330000000000000, 0x7FE0000000000000, signed(0x8000000000000001),
    ]


    def main():
        print("| # | expression | bits (hex) | `float_bits` answer (Int) |")
        print("|---|---|---|---|")
        for i, (expr, v) in enumerate(BITS, 1):
            u = CANON if v is NAN else bits_of(v)
            print("| %d | `float_bits(%s)` | %016x | %d |" % (i, expr, u, signed(u)))
        print()
        print("| # | expression | pattern (hex) | `float_from_bits` answer (printed) |")
        print("|---|---|---|---|")
        for i, n in enumerate(FROM, 1):
            u = n & ((1 << 64) - 1)
            exp, man = (u >> 52) & 2047, u & ((1 << 52) - 1)
            x = float("nan") if exp == 2047 and man else from_bits(u)
            print("| %d | `float_from_bits(%d)` | %016x | %s |" % (i, n, u, text(x)))


    main()

<!-- script end -->

<!-- tables begin -->
| # | expression | bits (hex) | `float_bits` answer (Int) |
|---|---|---|---|
| 1 | `float_bits(0.0)` | 0000000000000000 | 0 |
| 2 | `float_bits(-0.0)` | 8000000000000000 | -9223372036854775808 |
| 3 | `float_bits(1.0)` | 3ff0000000000000 | 4607182418800017408 |
| 4 | `float_bits(-1.0)` | bff0000000000000 | -4616189618054758400 |
| 5 | `float_bits(0.5)` | 3fe0000000000000 | 4602678819172646912 |
| 6 | `float_bits(2.0)` | 4000000000000000 | 4611686018427387904 |
| 7 | `float_bits(1.5)` | 3ff8000000000000 | 4609434218613702656 |
| 8 | `float_bits(-2.5)` | c004000000000000 | -4610560118520545280 |
| 9 | `float_bits(3.0)` | 4008000000000000 | 4613937818241073152 |
| 10 | `float_bits(100.0)` | 4059000000000000 | 4636737291354636288 |
| 11 | `float_bits(0.1)` | 3fb999999999999a | 4591870180066957722 |
| 12 | `float_bits(-0.1)` | bfb999999999999a | -4631501856787818086 |
| 13 | `float_bits(0.3)` | 3fd3333333333333 | 4599075939470750515 |
| 14 | `float_bits(3.141592653589793)` | 400921fb54442d18 | 4614256656552045848 |
| 15 | `float_bits(2.718281828459045)` | 4005bf0a8b145769 | 4613303445314885481 |
| 16 | `float_bits(123456.789)` | 40fe240c9fbe76c9 | 4683220299150161609 |
| 17 | `float_bits(1e21)` | 444b1ae4d6e2ef50 | 4921056587992461136 |
| 18 | `float_bits(1e-5)` | 3ee4f8b588e368f1 | 4532020583610935537 |
| 19 | `float_bits(1.0000000000000002)` | 3ff0000000000001 | 4607182418800017409 |
| 20 | `float_bits(0.9999999999999999)` | 3fefffffffffffff | 4607182418800017407 |
| 21 | `float_bits(4503599627370496.0)` | 4330000000000000 | 4841369599423283200 |
| 22 | `float_bits(8.98846567431158e307)` | 7fe0000000000000 | 9214364837600034816 |
| 23 | `float_bits(5e-324)` | 0000000000000001 | 1 |
| 24 | `float_bits(4.9406564584124654e-324)` | 0000000000000001 | 1 |
| 25 | `float_bits(1e-320)` | 00000000000007e8 | 2024 |
| 26 | `float_bits(2.225073858507201e-308)` | 000fffffffffffff | 4503599627370495 |
| 27 | `float_bits(2.2250738585072014e-308)` | 0010000000000000 | 4503599627370496 |
| 28 | `float_bits(1e308)` | 7fe1ccf385ebc8a0 | 9214871658872686752 |
| 29 | `float_bits(1.7976931348623157e308)` | 7fefffffffffffff | 9218868437227405311 |
| 30 | `float_bits(-1.7976931348623157e308)` | ffefffffffffffff | -4503599627370497 |
| 31 | `float_bits(-5e-324)` | 8000000000000001 | -9223372036854775807 |
| 32 | `float_bits(1.0 / 0.0)` | 7ff0000000000000 | 9218868437227405312 |
| 33 | `float_bits(-1.0 / 0.0)` | fff0000000000000 | -4503599627370496 |
| 34 | `float_bits(0.0 / 0.0)` | 7ff8000000000000 | 9221120237041090560 |
| 35 | `float_bits((1.0 / 0.0) - (1.0 / 0.0))` | 7ff8000000000000 | 9221120237041090560 |
| 36 | `float_bits(-(0.0 / 0.0))` | 7ff8000000000000 | 9221120237041090560 |
| 37 | `float_bits(sqrt(-1.0))` | 7ff8000000000000 | 9221120237041090560 |

| # | expression | pattern (hex) | `float_from_bits` answer (printed) |
|---|---|---|---|
| 1 | `float_from_bits(0)` | 0000000000000000 | 0.0 |
| 2 | `float_from_bits(-9223372036854775808)` | 8000000000000000 | -0.0 |
| 3 | `float_from_bits(4607182418800017408)` | 3ff0000000000000 | 1.0 |
| 4 | `float_from_bits(-4616189618054758400)` | bff0000000000000 | -1.0 |
| 5 | `float_from_bits(4591870180066957722)` | 3fb999999999999a | 0.1 |
| 6 | `float_from_bits(4614256656552045848)` | 400921fb54442d18 | 3.141592653589793 |
| 7 | `float_from_bits(1)` | 0000000000000001 | 5e-324 |
| 8 | `float_from_bits(4503599627370495)` | 000fffffffffffff | 2.225073858507201e-308 |
| 9 | `float_from_bits(4503599627370496)` | 0010000000000000 | 2.2250738585072014e-308 |
| 10 | `float_from_bits(9218868437227405311)` | 7fefffffffffffff | 1.7976931348623157e308 |
| 11 | `float_from_bits(9218868437227405312)` | 7ff0000000000000 | inf |
| 12 | `float_from_bits(-4503599627370496)` | fff0000000000000 | -inf |
| 13 | `float_from_bits(9221120237041090560)` | 7ff8000000000000 | NaN |
| 14 | `float_from_bits(9218868437227405313)` | 7ff0000000000001 | NaN |
| 15 | `float_from_bits(-2251799813685248)` | fff8000000000000 | NaN |
| 16 | `float_from_bits(9221365074855133185)` | 7ff8deadbeef0001 | NaN |
| 17 | `float_from_bits(-1)` | ffffffffffffffff | NaN |
| 18 | `float_from_bits(9223372036854775807)` | 7fffffffffffffff | NaN |
| 19 | `float_from_bits(4841369599423283200)` | 4330000000000000 | 4503599627370496.0 |
| 20 | `float_from_bits(9214364837600034816)` | 7fe0000000000000 | 8.98846567431158e307 |
| 21 | `float_from_bits(-9223372036854775807)` | 8000000000000001 | -5e-324 |
<!-- tables end -->

## 6. Touch list for the build lane

Re-found by grep on the lane base (995c2c9f) by name, not by line; the build lane re-finds them. `sqrt` is the model.

| File | Where (function or table) | Change |
|---|---|---|
| prototype/src/checker.rs | `builtin_effects` (the name list that answers `Some(&[])`), `is_builtin_name`, `is_conversion` (the `matches!` that holds `float`, `to_int`, `floor`, `ceil`, `round`, `parse_float`, `sqrt`, `abs`) | add both names to `builtin_effects` and to `is_conversion`; `is_conversion` is where `sqrt` and `abs` are, and the rule that a user function of the same name wins reads it |
| prototype/src/types.rs | `conv_call` (the signature table: `"sqrt" \| "abs" => (vec![BArg::Float], Ty::Float)`), `builtin_marker` (the Idempotent marker list) | add `"float_bits" => (vec![BArg::Float], Ty::Int)` and `"float_from_bits" => (vec![BArg::Int], Ty::Float)`; add both to the marker list as idempotent-safe (no effect) |
| prototype/src/mir_hir.rs | `builtin_ret` (the result type of the Float builtins: `"float" \| "floor" \| ... \| "sqrt" \| "abs"`, and the Int-result list that holds `"len" \| "to_int" \| ...`) | `float_bits` goes to the Int-result list, `float_from_bits` to the Float list |
| prototype/src/interp.rs | `builtin` (the dispatch arm `"float" \| "to_int" \| ... \| "abs" if !self.code.iter().any(...)`), `float_builtin` (the arm `("sqrt", Value::Float(x)) => ...`) | arms `("float_bits", Value::Float(x))` (`x.to_bits() as i64`, a NaN gives the canonical word) and `("float_from_bits", Value::Int(b))` (`f64::from_bits(b as u64)`, a NaN result replaced by the canonical NaN). Note `Value::Int` holds an `i128`; convert through `i64` so a negative Int keeps its bits |
| prototype/src/cgen.rs | `conv_call` (the table `"sqrt" => (Ty::Float, Ty::Float, "__builtin_sqrt")` and the `matches!` above it) | add `"float_bits" => (Ty::Float, Ty::Int(IntTy::Int), "rt_f_bits")` and `"float_from_bits" => (Ty::Int(IntTy::Int), Ty::Float, "rt_f_from_bits")` |
| runtime/rt_text.h | next to `rt_f_floor` (a `static inline` with a `core:` header comment) | the two helpers, by `memcpy`, never a cast of the address (risk R5); a NaN is replaced by the canonical word |
| docs/spec/STD_BUILTINS.md | R-FLT-1 (the list of conversions), R-FLT-7 (the Float math builtins), a new rule R-FLT-11 (R-FLT-10 is the last today) | state the pair, the canonical NaN and the E1401 rule |
| docs/spec/STD_NUM.md and the header of std/num.cm | STD_NUM.md section 1 ("because no builtin reads the bits of a Float"), section 5 ("Not here") and section 4 (the engines) | rewrite once the helpers use the pair |
| docs/spec/LANGUAGE_GUIDE.md | the builtin list near "Text to Float, square root, absolute value" | add the pair |
| prototype/tests/testing/rules/ | new `flt_11_*` rule tests next to `flt_1_*` and `flt_3_*` | section 8 |
| tools/caiman/gaps/g14, g15 | the two probes | they stop showing their gap when the build lands; update them with the BACKLOG row (the header of test_gaps.py says so) |

Sites that read `is_builtin_name` or `is_conversion` and need no edit once the two names are in those lists (the build lane re-checks them): `resolve.rs` (`builtin`, the user-function-wins rule), `cgen.rs` (the shadow check near the `is_conversion` branch of `call`), `interp.rs` (the shadow check in `builtin`), `types.rs` (the shadow check in the call typing), `mir_lower.rs` (two `is_builtin_name` tests) and `allocs.rs`. No other site mentions `"sqrt"` in prototype/src (grep on the base). Builtins are prelude names; no parser, lexer, grammar or error-code table change.

## 7. std/num over the pair (sketch, NOT COMPILED, NOT RUN)

The helpers keep their names and contracts; only their bodies change. This sketch has not been compiled; the build lane must compile, test and re-measure it.

```
// _num_ilog2: for a finite x >= 2^-1022 the unbiased exponent (same contract as today: 1 <= x / 2^e < 2).
fn _num_ilog2(x: Float): Int {
    ((float_bits(x) >> 52) & 2047) - 1023
}

// _num_p2: 2^n, exact for -1074 <= n <= 1023; the guards keep today's answers outside that range.
fn _num_p2(n: Int): Float {
    if n > 1023 {
        return 1.0 / 0.0;
    }
    if n >= -1022 {
        return float_from_bits((n + 1023) << 52);
    }
    if n >= -1074 {
        return float_from_bits(1 << (n + 1074));
    }
    0.0
}

// _num_frexp_e / _num_frexp_m: the bits give m1 in [1, 2) exactly; the existing threshold moves it to [0.7071, 1.4143).
//   let b = float_bits(y);                                              // y is x, or x * 2^54 for a subnormal x
//   let e1 = ((b >> 52) & 2047) - 1023;
//   let m1 = float_from_bits((b & 4503599627370495) | 4607182418800017408);
//   if m1 > 1.4142135623730951 { e = e1 + 1; m = m1 * 0.5 } else { e = e1; m = m1 }   // 0.5 * m1 is exact
// The mantissa in [0.5, 1) of D1 is the same form with 4602678819172646912 (0x3fe0000000000000) as the or-mask.
```

`_num_scale2(y, k)` stays `y * _num_p2(a) * _num_p2(k - a)` so the only rounding in the scaling is the last multiplication (a subnormal result is rounded once); only the two `_num_p2` calls get cheaper. The exponent and the threshold are the same numbers as today, so the build lane should find `prototype/tests/testing/std/num_306_bits.cm` unchanged byte for byte; that is an expectation to test, not a claim. The ladder and the square-and-multiply loop disappear; the sketch does not change `num_exp`, `num_powi` (its double-double path has its own scaling; whether it could use the pair is a finding in the handoff) or the polynomial cores.

## 8. Test plan for the build lane

1. Rule tests in prototype/tests/testing/rules/: `flt_11_ok_*` (both builtins on both engines, the round trip, `-0.0`, a subnormal, infinities) and `flt_11_err_*` (an Int to `float_bits` and a Float to `float_from_bits` are E1401; the wrong number of arguments gets the code `sqrt` gets).
2. The conformance table of section 5 as a test file (for example prototype/tests/testing/std/float_bits_conformance.cm): one `test` per row, expected Int or Float text from the table, run with `caiman-proto test FILE` on both engines (interpreter and C at `-O0`).
3. NaN rule tests: `float_bits(0.0 / 0.0)`, `float_bits(-(0.0 / 0.0))`, `float_bits(sqrt(-1.0))` and `float_bits(float_from_bits(-1))` all equal `9221120237041090560` on both engines; `float_from_bits(n) != float_from_bits(n)` for the NaN rows.
4. `num_306_bits.cm` unchanged: record the interpreter output and the C-build output before the change, and `cmp` both after (STD_NUM.md section 4 has the commands).
5. The instruction counts of section 10 re-measured with the same programs and flags, both runs equal to the instruction, and the table of this note compared with the new one. A gain is claimed only from that comparison.
6. A C build under the differential corpus with ASan and UBSan (the `-O0` gate does this) must stay clean; the helpers use `memcpy`.
7. Flip g14 and g15 (and their BACKLOG rows) when they stop showing their gap; keep g16 (`-1074.0`) as it is.
8. Docs: the sites of section 6; `docs_check.py`, `docs_lint.py`, `links_check.py`.

## 9. Risks

- R1 Shifts on a negative Int. `>>` is arithmetic on a signed Int (interp `a >> c` on `i128`; the C backend emits a signed `int64_t` shift and relies on gcc's arithmetic shift). `(bits >> 52) & 2047` is right under either shift; `bits >> 63` is not (section 4). R-OPS-4 checks only the count (0 to 63); `<<` wraps in two's complement on both engines, so `1 << 63` is the Int minimum and no result is out of range (the lane's validator ran `1 << 63` and `2046 << 52` on both engines: `-9223372036854775808` and `9214364837600034816`). The build lane tests `(n + 1023) << 52` for the whole range of the sketch and the patterns with bit 63 set for equality on both engines.
- R2 Subnormals. The exponent field is 0 for zero and for every subnormal, so `((bits >> 52) & 2047) - 1023` is wrong below 2^-1022. The sketch keeps the existing `x * 2^54` scaling for `x < 2.2250738585072014e-308`; a build that drops it is wrong for `num_log2(5e-324)` (g16 catches it). `_num_p2` below `-1022` is a one-bit subnormal pattern, not an exponent field.
- R3 `-0.0`. `float_bits(-0.0)` is `-9223372036854775808`, and `float_bits(0.0 - 0.0)` is `0`; code that tests `bits == 0` for "is zero" misses `-0.0`. Compare with `x == 0.0`.
- R4 NaN. The canonical rule (section 3) makes `float_bits` lose the payload and sign of a NaN; a program that wants them cannot have them from this pair (the raw pair of the reversal trigger).
- R5 C strict aliasing. The C backend must copy through `memcpy` (or a union), never `*(int64_t*)&x`; gcc at `-O2` may reorder or drop a cast of the address. The helpers are `static inline` in the runtime, so `-O2` turns the copy into one register move.
- R6 NaN through `@foreign`. A NaN passed to C code keeps whatever bits the engine made. The canonical rule covers only what a Caiman program can read with the pair.
- R7 Interpreter integers are `i128` (`Value::Int`). `x.to_bits() as i64 as i128` keeps the sign; `b as u64` for the inverse. A direct `u64 as i128` would give a positive Int for a negative Float and break the table.
- R8 The gain is unverified. Section 10 is a baseline; the shifts may be cheaper, equal or (with the guards of the sketch) not much cheaper for `num_exp`, whose cost is dominated by the polynomial.

## 10. Measured baseline: the code the pair would replace

What was measured: instructions executed (valgrind callgrind `Collected` line) by the C build of a program that calls one std/num function over fixed inputs, minus the same program with the call replaced by a use of the input; no timing is read.

Provenance: compiler commit 995c2c9f (the lane base; the release binary was built in the lane worktree at 1dbb407e, whose only difference from the base is the five files of tools/caiman/gaps), `caiman-proto --emit-c` then `gcc (GCC) 16.2.1 20260810` with `-O2` (the default of tools/default_cflags.txt) and `-lm`, `valgrind-3.25.1` with `--tool=callgrind`, Intel Core i7-10750H, Linux 6.18.55-1-lts (EndeavourOS), 2026-11-01. Every total was taken twice and the two runs are equal to the instruction. A callgrind total depends on the length of the executable's file name (the twin program gave 629,265 as `num_exp_twin` and 629,279 as `num_ln_twin`, with identical sources, by up to 14 instructions through the process start-up); the per-call differences are not affected, but the later lane must run its two builds under the same names as these (`<fn>_call`, `<fn>_twin`) for the equality check, in the same directory (start-up cost follows the length of argv[0] and the path), or compare the differences only.

Inputs: the 2,098 powers of two from 5e-324 to 2^1023 (`x` doubled 2,097 times, exact) and the same values times 1.3, while the value is finite (all 4,196 are finite, printed by the program as `4196`). The program and its twin are produced by the generator at the end of this section. Note for `num_exp`: 2,028 of the 4,196 inputs are above 709.782712893384 and take the early `+inf` return, so the first `num_exp` row is mostly the cost of that test; the supplementary row calls `num_exp` for 4,196 steps of 0.3465 from -745 to 709 (the full path, including the scaling by `_num_p2`).

| Function | Calls | Callgrind total, call build (run 1 / run 2) | Callgrind total, twin build (run 1 / run 2) | Difference | Instructions per call |
|---|---|---|---|---|---|
| `num_exp` (inputs of this section; 2,028 take the early return) | 4,196 | 825,705 / 825,705 | 629,265 / 629,265 | 196,440 | 46.8 |
| `num_ln` | 4,196 | 2,203,959 / 2,203,959 | 629,279 / 629,279 | 1,574,680 | 375.3 |
| `num_log2` | 4,196 | 2,207,602 / 2,207,602 | 629,279 / 629,279 | 1,578,323 | 376.1 |
| `num_log10` | 4,196 | 2,323,942 / 2,323,942 | 629,279 / 629,279 | 1,694,663 | 403.9 |
| `num_exp` supplement (x from -745 to 709, full path) | 4,196 | 1,290,229 / 1,290,229 | 640,936 / 640,936 | 649,293 | 154.7 |

The per-call figure is the difference over the number of calls. It includes the work of the function and the cost of the call itself, and `num_log10` includes its `num_ln` call.

**Inclusive share of the helpers in `num_log2`** (callgrind function table, same inputs; one run, the second run of the same total is equal):

| Build | Function (C name as callgrind shows it) | Inclusive Ir | Per call | Share of `std_num__num_log2` inclusive |
|---|---|---|---|---|
| default `-O2` | `std_num___num_ilog2` | 486,360 | 115.9 | 32.6% |
| default `-O2` | `std_num___num_frexp_e` (contains `_num_ilog2`) | 812,548 | 193.6 | 54.4% |
| default `-O2` | `std_num___num_p2`, `std_num___num_scale2` | inlined, no symbol | n/a | n/a |
| `-O2 -fno-inline` | `std_num___num_p2` (every call) | 1,600,253 | 381.4 | 59.8% |
| `-O2 -fno-inline` | `std_num___num_scale2` (contains `_num_p2`) | 1,122,227 | 267.5 | 42.0% |
| `-O2 -fno-inline` | `std_num___num_ilog2` | 486,360 | 115.9 | 18.2% |
| `-O2 -fno-inline` | `std_num___num_frexp_e` | 1,170,200 | 278.9 | 43.8% |
| `-O2 -fno-inline` | `std_num___num_frexp_m` | 1,134,815 | 270.5 | 42.4% |
| `-O2 -fno-inline` | `std_num___num_ln_core` (the polynomial, for comparison) | 94,365 | 22.5 | 3.5% |

At the default `-O2` gcc inlines `_num_p2` and `_num_scale2` (no symbol of their own), so only `_num_ilog2` can be read there: 486,360 instructions, 115.9 per call, 32.6% of the inclusive cost of `num_log2` (1,492,423 instructions, 355.7 per call). The other rows come from a second build of the same C file with `-O2 -fno-inline` (not the default flags; used only to separate the helpers, so its absolute totals are higher than the default build's and the shares overlap: `_num_scale2` contains its `_num_p2` calls and `_num_frexp_e` contains `_num_ilog2`). `_num_frexp_e` plus `_num_frexp_m`, which hold all the ladder code, are 86.2% of the inclusive cost of `num_log2` in that build; `_num_ln_core` is 3.5%.

**No gain is claimed.** The baseline is for the later lane to compare against with the same programs, flags and host (test plan item 5).

Reproduce (from the repository root; `P=prototype/target/release/caiman-proto`):
`cd scratch/c2 && python3 gen.py` (the generator below, saved as gen.py) writes `<fn>_call.cm` and `<fn>_twin.cm` for `num_exp`, `num_ln`, `num_log2`, `num_log10` and the `num_exp_spread` pair (generator below);
`$P --emit-c F.cm -o F.c && gcc -O2 -o F F.c -lm` for each file; `valgrind --tool=callgrind --callgrind-out-file=cg.out ./F` (run twice, read the `Collected` line); `callgrind_annotate --inclusive=yes cg.out` for the function table; `gcc -O2 -fno-inline` for the helper shares. Every command ran under `ulimit -v 4000000` and a timeout; the binaries, C files and callgrind outputs were deleted after the numbers were recorded.

```python
# Writes the C2 probe programs into the current directory: <fn>_call.cm and <fn>_twin.cm for num_exp, num_ln, num_log2 and
# num_log10 (4,196 finite inputs: the 2,098 powers of two from 5e-324 to 2^1023, and the same times 1.3), and the num_exp_spread
# pair (4,196 steps of 0.3465 from -745). The twin uses the input where the call stood.
fns = ["num_exp", "num_ln", "num_log2", "num_log10"]
tmpl = """import std.num;
pub fn main() {{
    var x = 5e-324;
    var i = 0;
    var s = 0.0;
    var n = 0;
    while i < 2098 {{
        var k = 0;
        while k < 2 {{
            var y = x;
            if k == 1 {{
                y = x * 1.3;
            }}
            if y - y == 0.0 {{
                s = s + {use};
                n = n + 1;
            }}
            k = k + 1;
        }}
        x = x * 2.0;
        i = i + 1;
    }}
    print(n);
    print(s);
}}
"""
for f in fns:
    open(f + "_call.cm", "w").write(tmpl.format(use=f + "(y)"))
    open(f + "_twin.cm", "w").write(tmpl.format(use="y"))
sp = """import std.num;
pub fn main() {
    var i = 0;
    var s = 0.0;
    var n = 0;
    while i < 4196 {
        let y = -745.0 + float(i) * 0.3465;
        s = s + %s;
        n = n + 1;
        i = i + 1;
    }
    print(n);
    print(s);
}
"""
open("num_exp_spread_call.cm", "w").write(sp % "num_exp(y)")
open("num_exp_spread_twin.cm", "w").write(sp % "y")
```

## 11. Decisions this note records

DECISIONS 117.426 records D1 to D4 (the pair, the canonical NaN, types and names, the contents of this note), each with its alternative and reversal trigger. The row B-1013 stays open until a build lane lands the pair; B-1158 (std/mlscore) and the float32 rounding of lane 339 are users of the same pair.
