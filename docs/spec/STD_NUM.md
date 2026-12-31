# std/num: Float math and Vec[Float] helpers written in Caiman (lane 306)

Status: current
Area: spec
Covers: std/num.cm, prototype/tests/testing/std/num_306_exp_ln.cm, prototype/tests/testing/std/num_306_pow_tanh.cm, prototype/tests/testing/std/num_306_vec.cm, prototype/tests/testing/std/num_306_bits.cm, examples/num_scoring_demo.cm

`std/num.cm` is one flat file in package `std` (`import std.num;`). It holds the scalar functions `num_*` and the vector helpers `nv_*`; the first tier of ML scoring (B-969, DECISIONS 117.32) is written on top of it. Decision record: DECISIONS 117.306.

## 1. Why pure Caiman, what it costs, how accurate it is

The file uses only `+ - * /`, comparisons, `floor`, `sqrt`, `abs`, `float`, `to_int`, `float_bits`, `float_from_bits` and `Vec[Float]`. Every one of those is an IEEE operation, so every result has the same bits in the interpreter and in the C build. A libm call would differ from any interpreter stand-in in the last bits. Nothing here needs a `[foreign]` manifest or a `-lm` beyond the one the C backend already adds for `sqrt`.

**Trade-off.** The results are accurate to the bounds below, not to the last bit of a libm. Reduction (`_num_ilog2`, `_num_p2`, `_num_frexp_e`) uses `float_bits` and `float_from_bits` (B-1013) instead of comparison ladders and square-and-multiply loops, preserving the exact bits of `num_306_bits.cm` and `g16`. No speed number is claimed and no bench row exists (reason `no-bench`). A program that needs libm exactness on the C engine can bind libm through `@foreign` (lane 302's example `examples/ffi_libm/`); both can coexist because every name here starts `num_` or `nv_`.

**Measured error.** Relative error is `|got - reference| / |reference|`. References are correctly rounded values from 60-digit decimal arithmetic (Python 3.14.8 `decimal`, exact `Fraction` powers for `num_powi`), cross-checked against Python's `math` module (glibc 2.44): the two agree to under 2.2e-16 on every table. The tables, the seed (306) and the host are named at the top of each test file; the generator is in git-ignored scratch and is not committed. Worst errors measured by `caiman-proto prototype/tests/testing/std/num_306_exp_ln.cm` and `num_306_pow_tanh.cm` (interpreter; the C build prints the same text, section 4):

| function | table | worst measured | threshold (set before the work) |
| --- | --- | --- | --- |
| `num_exp` | 200 inputs in -700..700 plus small and special points | 1.95e-16 relative | 8.88e-16 (4 epsilon) |
| `num_exp` subnormal results | 12 inputs in -745.13..-709.8 | 0 absolute | 1e-323 absolute |
| `num_ln` | 200 inputs: 1e-300..1e300, 0.5..2 densely, 1 +- 10^-k | 1.94e-16 (relative at or above 1e-3, 1000 times the absolute error below) | 8.88e-16 |
| `num_log2` | the same 200 | 2.11e-16 | 1.78e-15 (8 epsilon) |
| `num_log10` | the same 200 | 2.14e-16 | 1.78e-15 |
| `num_tanh` | 100 inputs in -20..20 | 2.22e-16 | 1.78e-15 |
| `num_sigmoid` | 100 inputs in -40..40 | 2.21e-16 | 1.78e-15 |
| `num_pow` | 150 pairs, results in 1e-299..1e299 | 4.49e-14 | 1e-12 |
| `num_powi` | 100 pairs, x in 0.5..2, n in -1024..1024 | 2.19e-16 | 1e-13 |

These are worst values on the listed tables, not proofs. `num_pow`'s error for a non-integer exponent grows with `|y * ln x|` (a rounding of 1.1e-16 on `y * ln x` becomes `|y * ln x|` times that in the result); for results up to 1e+-300 the expected worst is about 1.5e-13 (unverified beyond the table).

## 2. Scalar functions

All scalar functions take `Float` (and `Int` for the exponent of `num_powi`), never stop the program (R-FLT-3) and follow C99 Annex F on the special values below. Each example is quoted from a test in `prototype/tests/testing/std/num_306_exp_ln.cm` (E) or `num_306_pow_tanh.cm` (P).

**`num_exp(x)`.** Reduction `x = k ln2 + r` with `ln2` split in two parts (the high part has 21 trailing zero bits, so `k * hi` is exact), `exp(r) = 1 + r + r c / (2 - c)` where `c = r - r^2 P(r^2)` and `P` is a degree-5 polynomial (coefficients fitted for this file by interpolation at Chebyshev nodes on `r^2` in `[0, 0.1201]`, not copied from another library), then multiplication by `2^k` in two exact steps so the only rounding in the scaling is the last one (a subnormal result is rounded once). Special values: NaN gives NaN, +inf gives +inf, -inf gives 0, 0 gives exactly 1, above 709.782712893384 gives +inf, below -745.1332191019411 gives 0. Example (E, "exp special values"): `num_exp(1.0) == 2.7182818284590455` and `num_exp(-745.0) == 5e-324`.

**`num_ln(x)`.** `x = m 2^e` with `m` in `[0.7071, 1.4143)` computed via `float_bits` / `float_from_bits`; `ln x = e ln2 + ln m`, with `ln m = f - (f^2/2 - s (f^2/2 + R(s^2)))`, `f = m - 1`, `s = f/(2+f)` and `R` a degree-6 polynomial fitted like the one above. A subnormal input is scaled by 2^54 first. Special values: 1 gives 0, +-0 gives -inf, a negative number, -inf or NaN gives NaN, +inf gives +inf. Example (E, "ln of subnormal inputs"): `num_ln(5e-324) == -744.4400719213812`.

**`num_log2(x)`, `num_log10(x)`.** Same domain and special values as `num_ln`. `log2(x) = e + ln(m) / ln 2`, exactly `e` when `m` is 1, so `num_log2` is exact at every power of two including the subnormal ones (E, "log2 and log10 are exact at powers of two and ten": `num_log2(5e-324) == -1074.0`). `log10(x) = ln(x) / ln 10`, and exactly `k` at `10^k` for k from 0 to 22 (the powers of ten a Float holds exactly).

**`num_pow(x, y)`.** The C99 Annex F cases first: `pow(x, +-0)` and `pow(1, y)` are 1 for every other argument including NaN; any other NaN gives NaN; an infinite `y` follows `|x| < 1`, `|x| = 1` (gives 1 for -1), `|x| > 1`; `pow(+-0, y)` is +-inf or +-0 by the sign and oddness of `y`; `pow(+-inf, y)` likewise; a finite negative `x` with a non-integer `y` is NaN. For a whole-number `y` of magnitude up to 4e18 the answer is `num_powi(x, to_int(y))` (so `num_pow(2.0, 10.0) == 1024.0`, P "pow special values of C99 Annex F"); otherwise `exp(y * ln|x|)` with the sign of an odd power for a negative `x`. Overflow gives +-inf and underflow gives +-0.

**`num_powi(x, n: Int)`.** `n == 0` gives 1 for every `x` including NaN and the infinities. Otherwise `|x|^|n|` by square and multiply in double-double arithmetic (Dekker's exact two-product), rounded once, so a result a Float holds exactly is exact (`num_powi(2.0, -1074) == 5e-324`, `3^20`, `10^15`, `10^22`; P "powi reference pairs ... exact cases bit for bit") and the error elsewhere is about one rounding for a positive `n` and up to two for a negative `n` (rounded power, then one division; at most 2 ulp measured on 5,000 random cases). The double-double path holds while the result lies in 1e-299..1e299; outside it the power is split in two halves, each in double-double, and the halves are combined with one more rounding (a negative `n` divides twice, so a subnormal answer is still reached); a half that leaves the range falls back to plain Float multiplication, which happens only when the answer overflows or underflows anyway. Measured: `num_powi(1.0006902381047609, 1000000)` is `4.604606404462675e299`, equal to the decimal reference. Signs, zero and infinity follow `pow`. `n = -2^63` is treated as `-(2^63 - 1)`.

**`num_tanh(x)`.** Odd. NaN gives NaN, magnitude below 1e-9 gives `x` itself (so -0.0 stays -0.0), magnitude 19.1 or more gives exactly 1 or -1 (the true value is within half a unit of 1 from 19.1 up), otherwise `t / (t + 2)` for magnitude below 1 and `1 - 2 / (t + 2)` from 1 up, with `t = exp(2|x|) - 1` (a Taylor sum of degree 16 below 0.3466 so there is no cancellation). Never NaN for a number (P, "tanh and sigmoid give no NaN on 1000 inputs").

**`num_sigmoid(x)`.** `1 / (1 + exp(-x))` for `x >= 0` and `e / (1 + e)` with `e = exp(x)` for `x < 0`, so no step overflows and nothing is NaN. Exactly 1 from 37 up and exactly 0 at -745 and below (DECISIONS 117.306 D2 fixes these ends; the correctly rounded value at -745 is 5e-324 and at 37 is 1 minus one unit in the last place, so the ends differ from the true value by one unit of the last place at most). Example (P, "sigmoid special values"): `num_sigmoid(0.0) == 0.5`.

**`num_clamp(x, lo, hi)`** gives `lo` below `lo`, `hi` above `hi`, NaN for NaN (no check that `lo <= hi`). **`num_is_nan(x)`** is `x != x`. **`num_is_inf(x)`** is true for +inf and -inf.

## 3. Vector helpers

They take `borrow Vec[Float]` to read and `var Vec[Float]` to change in place, and never stop the program. A function can return a `Vec[Float]` (a move; probed on both engines), but these helpers take a caller-made `var` instead. Tests: `prototype/tests/testing/std/num_306_vec.cm`.

| function | result | empty vector | length mismatch | NaN inside |
| --- | --- | --- | --- | --- |
| `nv_sum(v)` | left-to-right sum | 0.0 | | NaN |
| `nv_sum_kahan(v)` | Kahan compensated sum, left to right | 0.0 | | NaN (also for an infinity inside: the compensation term is inf - inf, unlike `nv_sum`) |
| `nv_mean(v)` | `nv_sum(v) / n` | NaN | | NaN |
| `nv_var(v)` | population variance, two passes | NaN | | NaN |
| `nv_dot(a, b)` | left-to-right dot product | 0.0 (two empty) | NaN | NaN |
| `nv_norm(v)` | `sqrt(nv_dot(v, v))`, no rescaling: inf above about 1e154 per element | 0.0 | | NaN |
| `nv_scale(v, k)` | `v[i] = v[i] * k` | no change | | |
| `nv_add_scaled(y, a, x)`: Bool | `y[i] = y[i] + a * x[i]` | true | false, `y` unchanged | |
| `nv_min(v)`, `nv_max(v)` | smallest, largest | NaN | | NaN |
| `nv_argmin(v)`, `nv_argmax(v)`: Int | index of the first smallest, largest | -1 | | -1 |
| `nv_softmax(v)` | in place: subtract the maximum, `exp`, divide by the sum | no change | | all NaN (also for an infinity inside) |
| `nv_matvec(m, rows, cols, x, out)`: Bool | `out` set to `rows` elements, `m` row-major | see below | | NaN in the affected rows |

Sums add left to right with no reordering, so the bits do not depend on the engine or the host. The plain sum and the Kahan sum are different functions on purpose: 100,000 copies of 0.1 sum to 10000.000000018848 with `nv_sum` and to 10000.0 with `nv_sum_kahan` (test "Kahan sum separates from the plain sum", also printed by `caiman-proto num_306_vec.cm`).

`nv_softmax` of `[1000.0, 1000.0]` is `[0.5, 0.5]` exactly; of 1,000 values from -800 to 800 it has no NaN, every element in 0 to 1 and a sum within 1e-12 of 1 (the printed sum is 1.0000000000000002).

`nv_matvec(m, rows, cols, x, out)` answers false, and changes nothing, when `rows` or `cols` is negative, `rows` is above 0 and `cols` is 0 (the length of `m` could not bound `rows`, so a huge `rows` would allocate without limit), `rows * cols` is not the length of `m` (checked by division, so there is no overflow), or `x` does not have `cols` elements. Example (test "matrix-vector product"): the 3 by 4 matrix `[1..12]` times `[1.0, 0.0, -1.0, 2.0]` gives `[6.0, 14.0, 22.0]`.

## 4. Engines and the fused multiply-add finding

`prototype/tests/testing/std/num_306_bits.cm` prints nine results (`num_exp`, `num_ln`, `num_log2`, `num_log10`, `num_tanh`, `num_sigmoid`, `num_pow`, `num_powi`, `num_clamp`) for each of 300 fixed inputs. The interpreter and the C build (gcc -O2, the default flags of `tools/default_cflags.txt`) print byte-equal text, which is a bit-equality check because Float text reads back as the same number (R-FLT-3).

The library relies on `a * b + c` being two roundings (the double-double product of `num_powi` and the Kahan sum would break otherwise). gcc contracts `a * b + c` into one fused instruction when the target has one and `-ffp-contract` is not `off`. On this x86-64 laptop the default flags give 0 `fma` instructions and equal output. With `-march=native` (a CPU with FMA) the same C gives 85 fused instructions and 294 of the 2,700 lines differ from the interpreter; adding `-ffp-contract=off` gives 0 fused instructions and equal output again. So a build for a target where FMA is on by default (aarch64) needs `-ffp-contract=off`. Lane 501 (B-1012, DECISIONS 117.501) pins it in the cc step of `--run-c`: the flag is `tools/fp_cflags.txt`, appended after the default or the caller's `CAIMAN_CFLAGS` unless that string already names an `-ffp-contract=` option (the caller's own choice wins), so `CAIMAN_CFLAGS='-O2 -march=native' caiman-proto --run-c` prints the interpreter's bytes. It covers `--run-c` only: `--emit-c` and a build the caller runs with its own `gcc` line (a script, a Dockerfile, `caiman test`, `caiman bench`) get no pin, and the default flags (`-O2`) and the label "C via gcc -O2" did not change.

## 5. Not here

`num_sin`, `num_cos`, `num_expm1`, `num_log1p`, `num_hypot`, `nv_cumsum` and `num_erf` (B-1015), the native scorer (second half of B-969) and the FFI binding to an inference runtime (phase 4).

The file is flat in package `std` (the `// core:` map reads `std/*.cm` only, B-979). Its private helpers start with `_num_` because an underscore does not hide a name from an importer (B-1014); the file adds 48 items to the package (25 public functions and 23 helpers), which `std` carries under its own `max_exposed = 1000` (`std/caiman.toml`, lane 340), so importing several std files does not trip W1501.
