# std/decimal, std/classified_money, and std/postgres/numeric: Fixed-Point Decimal, Money128, PCI/GDPR Boundary, and PG NUMERIC

Status: current
Area: spec
Covers: std/decimal/caiman.toml, std/decimal/limbs.cm, std/decimal/decimal.cm, std/decimal/codec.cm, std/decimal/money128.cm, std/classified_money/caiman.toml, std/classified_money/classified_money.cm, std/postgres/numeric.cm

**Date:** 2026-12-29. **Supersedes:** none. **Design:** `docs/design/FIXED_POINT_DECIMAL_AND_MONEY_SPEC.md`.

`std/decimal` (`layer = 2`, `depends = ["std"]`, `shared = ["std"]`) provides exact fixed-point base-10 arithmetic, 128-bit currency-safe money, canonical and scale-preserving binary codecs, and lossless interoperability with `std/money.cm`. `std/classified_money` (`layer = 3`, `depends = ["std", "decimal"]`) provides PCI/GDPR compliance wrappers over `Classified[Str]` and `Classified[Int]` with `CAIMAUD1` audit framing. Companion module `std/postgres/numeric.cm` encodes and decodes PostgreSQL Wire v3 `NUMERIC` (OID `1700`, `NBASE=10000`) directly against `Decimal128`.

Every scalar operation runs in pure checked 64-bit `Int` base-$10^9$ / 30-bit limb arithmetic: zero `__int128`, zero `_umul128`, zero IEEE-754 `Float`, and zero heap allocations.

## 1. Package Layout & Opaque Boundary

- `std/decimal/caiman.toml`: `package = "decimal"`, `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, `opaque = ["Decimal64", "Decimal128", "Money128"]`, `[limits] max_exposed = 200`.
- `std/decimal/limbs.cm`: internal checked 64-bit `Int` multi-limb base-$10^9$ arithmetic (`Limbs4`, `Limbs8`, `Limbs12`), max-heap remainder helpers, and zero-allocation ASCII writers/scanners.
- `std/decimal/decimal.cm`: `Decimal64`, `Dec64Parts`, `Decimal128`, `Dec128Parts`, `Dec128DivRem`, `DecRounding`, `DecimalError`, arithmetic, allocation, and text formatting/parsing.
- `std/decimal/codec.cm`: `Eq`, `Hash`, `Encode`, and `Decode` impls for `Decimal64` (16 B) and `Decimal128` (24 B), `dec128_encode_canon` / `dec128_encode_exact` / `dec128_decode_exact`, and `DecBin128` / `Bin128U` 30-bit binary 128-bit conversion and arithmetic helpers.
- `std/decimal/money128.cm`: `Currency`, `Money128`, `Money128Parts`, `FxRate128`, `impl Convert[Rounding, DecRounding]`, high-precision single-rounding FX conversion, and bridges with `std/money.cm`.
- `std/classified_money/caiman.toml` and `std/classified_money/classified_money.cm`: `layer = 3` compliance boundary over `std/classified.cm` and `std/audit.cm`.

Because `Decimal64`, `Decimal128`, and `Money128` are `opaque` (`R-VIS-6`), external packages cannot forge raw struct literals or read private fields directly (`E0706`). Open POD inspection and validated boundary entry use `Dec64Parts`, `Dec128Parts`, and `Money128Parts` (`*_parts` / `*_from_parts`).

## 2. Core Types & Constants (`std/decimal/decimal.cm`)

```caiman
static DEC64_MAX_SCALE: Int = 18;
static DEC128_MAX_SCALE: Int = 28;
static DEC128_BASE: Int = 1000000000000000000;
static DEC_ALLOC_MAX: Int = 100000;

struct Decimal64 { coeff: Int, scale: Int }           // opaque, 16 B; |coeff| <= INT64_MAX, scale in 0..18
struct Dec64Parts { coeff: Int, scale: Int }          // open POD
struct Decimal128 { hi: Int, lo: Int, meta: Int }     // opaque, 24 B; Base-10^18 sign-magnitude, 36 digits
struct Dec128Parts { neg: Bool, hi: Int, lo: Int, scale: Int }
struct Dec128DivRem { quot: Decimal128, rem: Decimal128 }
enum DecRounding { HalfEven, HalfUp, Down, Floor, Ceiling }
enum DecimalError {
    Overflow, DivideByZero, InvalidScale, BadText,
    CurrencyMismatch, BadRate, AllocationError, NaNOrInfinity, BadWireNumeric,
}
// impl Error for DecimalError { code: "E_DECIMAL", retryable: false, personal: false }
```

### Representation Invariants

- **`Decimal64`**: `coeff` in `[-9223372036854775807, 9223372036854775807]` (`INT64_MIN` returns `Err(Overflow)`), `scale` in `0..18`. No `-0`.
- **`Decimal128`**: unsigned magnitude `hi * 10^18 + lo` with `0 <= hi, lo <= 999999999999999999` (36 full decimal digits, `0 .. 10^36 - 1`). `meta = (neg << 8) | scale`, where `scale in 0..28`, `neg in {0, 1}`, and `(meta & -512) == 0`. Whenever `hi == 0 && lo == 0`, `neg` is forced to `0` (`meta == scale`, strict `+0` normalization). `dec128_from_int` handles `INT64_MIN = -9223372036854775808` cleanly without negation overflow.

### Rounding Modes (`DecRounding`)

For magnitude `M = q * 10^k + rem` (`0 <= rem < 10^k`) and sign `neg`:
- `HalfEven` (default): round to nearest; exact ties go to even `q`.
- `HalfUp`: round to nearest; exact ties go away from zero (`-0.5 -> -1`).
- `Down`: truncate toward zero (`-0.9 -> 0`).
- `Floor`: round toward negative infinity (`-0.04 -> -1`, `0.04 -> 0`).
- `Ceiling`: round toward positive infinity (`0.04 -> 1`, `-0.04 -> 0`).

Zero results normalize to `+0` after rounding.

### Arithmetic, Allocation, and Zero-`Str` Text APIs

| Group | Public Functions | Guarantees |
|---|---|---|
| `Decimal64` | `dec64_zero`, `dec64_new`, `dec64_from_int`, `dec64_parts`, `dec64_from_parts`, `dec64_neg`, `dec64_abs`, `dec64_cmp`, `dec64_eq`, `dec64_add`, `dec64_sub`, `dec64_rescale`, `dec64_to_dec128`, `dec128_to_dec64` | `INT64_MIN` rejected; exact 128-bit cancellation before range check. |
| `Decimal128` core | `dec128_zero`, `dec128_zero_scaled`, `dec128_from_int`, `dec128_from_minor`, `dec128_parts`, `dec128_from_parts`, `dec128_is_valid`, `dec128_is_zero`, `dec128_is_neg`, `dec128_scale`, `dec128_neg`, `dec128_abs`, `dec128_cmp`, `dec128_eq`, `dec128_lt`, `dec128_le`, `dec128_normalize`, `dec128_rescale` | Exact cross-scale comparison via 8-limb ($10^{72}$) alignment; `+0` normalized. |
| `Decimal128` math | `dec128_add`, `dec128_sub`, `dec128_mul`, `dec128_mul_round`, `dec128_div_rem`, `dec128_div` | 8-limb add/sub cancellation (`10^34 + (-999...9.99) = 0.01`); 4x4->8-limb exact mul; 12-limb exact long division (`quot * b + rem == a`, `|rem| < |b|`, `rem` takes `a`'s sign); single-step rounding in all 5 modes. |
| Allocation | `dec128_allocate_equal`, `dec128_allocate_weights` | Exact Hamilton largest-remainder split (ties broken by smallest index); rejects non-zero sub-scale digits with `Err(AllocationError)`; `sum(parts) == total` for positive and negative totals; bounded by `DEC_ALLOC_MAX`. |
| Text (`0` `Str` writers) | `dec64_write`, `dec64_show`, `dec64_parse`, `dec64_parse_str`, `dec128_write`, `dec128_write_json`, `dec128_show`, `dec128_parse`, `dec128_parse_str` | `dec*_write` and `dec128_write_json` append directly into `var Bytes` with 0 `Str` and 0 temp buffer allocations (`alloc_grow == 0` when pre-sized). Strict `[+-]?[0-9]+('.'[0-9]+)?` parse grammar; normalizes `-0`/`-0.00` to `+0`. |

## 3. Binary Codecs & `DecBin128` (`std/decimal/codec.cm`)

- `impl Eq`, `impl Hash`, `impl Encode`, `impl Decode` for `Decimal64` (16 B big-endian) and `Decimal128` (24 B big-endian).
- `Encode` and `Hash` canonicalize via `dec128_normalize` (stripping trailing fractional zeros and mapping zero to `(0, 0, 0)`), so `hk_put(m, 1.2, v)` matches `hk_get(m, 1.20) == Some(v)` in `std/data.cm`.
- `dec128_encode_canon(d, w)` writes the canonical 24-byte form; `dec128_encode_exact(d, w)` and `dec128_decode_exact(r, at)` preserve exact scale for snapshots and event stores while validating all invariants on decode.
- `struct DecBin128 { hi_bits: Int, lo_bits: Int, scale: Int, neg: Bool }`, `dec128_to_bin128`, `dec128_from_bin128`, plus 30-bit unsigned 128-bit helpers (`Bin128U`, `Bin128DivRem`, `bin128_uadd`, `bin128_usub`, `bin128_umul`, `bin128_udiv_rem`) provide lossless/checked binary 96/128-bit interchange without `__int128`.

## 4. Currency-Safe `Money128`, `FxRate128`, & `std/money.cm` Bridge (`std/decimal/money128.cm`)

- `struct Currency { code: Int, places: Int }`, opaque `struct Money128 { amount: Decimal128, ccy: Int }`, open `struct Money128Parts { neg: Bool, hi: Int, lo: Int, scale: Int, ccy: Int }`, `struct FxRate128 { from: Int, to: Int, rate: Decimal128, at: Int }`.
- `impl Convert[Rounding, DecRounding] for Rounding`.
- `currency_new`, `money128_new`, `money128_zero`, `money128_from_minor`, `money128_parts`, `money128_from_parts`, `money128_amount`, `money128_ccy`, `money128_neg`, `money128_abs`, `money128_add`, `money128_sub`, `money128_cmp`, `money128_eq`, `money128_with_places`, `money128_allocate_weights`, `money128_write`, `money128_show`.
- Fault order: `a.ccy != b.ccy => Err(DecimalError::CurrencyMismatch)` is checked first in `money128_add`, `money128_sub`, `money128_cmp`, `money128_eq`, and `fx128_convert`.
- `fx128_rate_new` rejects non-positive rates, `from == to`, `at < 0`, or non-positive currency codes with `Err(BadRate)`. `fx128_convert` multiplies in the 8-limb accumulator and rounds once to `to_places` (`0..18`), avoiding two-stage rounding drift on 8-12+ decimal rates.
- Bridges: `money_to_dec64`, `money_to_dec128`, `money_to_money128` (lossless for valid `Money`), and `dec128_to_money`, `money128_to_money` (rescaling + range check). `std/money.cm` remains untouched.

## 5. PCI/GDPR Compliance Boundary (`std/classified_money/classified_money.cm`)

Implements Owner Decision `O3` Phase 1 without compiler changes or pulling `std/io` into `std/classified.cm`:
- Regulated structs declare `classified_fields = [...]` in `caiman.toml` (`E1401` if a listed field is not wrapped in `Classified[...]`). `print`/`log` of `Classified` is `E0406`; `==` is `E1401`.
- `enum ClsMoneyErr { Refused, BadDecimal }` (`impl Error`).
- Classification & masking: `cls_classify_dec128`, `cls_classify_money128`, `cls_classify_money_minor`, `cls_mask_money_str`, `cls_mask_money128`.
- Unaudited equality oracle: `cls_same_money_str`, `cls_same_money_minor`.
- Audited reveals (`with Suspend`, taking `Channel[RevealEntry]`): `cls_reveal_money_str`, `cls_reveal_money128`, `cls_reveal_dec128`, `cls_reveal_money128_val`, `cls_reveal_money_minor`. A full `Fail`, `DropNewest`, or `DropOldest` audit channel refuses the reveal (`Err(AuditFail::Refused)` / `Err(ClsMoneyErr::Refused)`) and releases nothing.
- `cls_audit_reveal_frame(entry, seq, ts_ms, prev_hash)` seals a `CAIMAUD1` `AuAction::Read` frame via `std/audit.cm` containing only integer codes and constant label `"cls.reveal"` (zero plaintext).

## 6. Companion PostgreSQL Wire v3 `NUMERIC` (`std/postgres/numeric.cm`)

`std/postgres/numeric.cm` (delivered in companion item `B-2448`) maps `Decimal128` directly to PostgreSQL OID `1700` binary format (`NBASE = 10000`, big-endian 16-bit header `[ndigits, weight, sign, dscale]` + `digits[]`):
- Public functions: `pg_numeric_encode_dec128`, `pg_numeric_decode_dec128`, `pg_params_push_numeric`, `pg_rows_dec128`, `pg_json_write_dec128`, `pg_json_decode_field_into`, `pg_json_decode_field_str`, and `pg_json_parse_token`.
- `sign` codes: `0x0000` positive, `0x4000` negative; `0xC000` (`NaN`), `0xD000` (`+Inf`), and `0xF000` (`-Inf`) are rejected with `Err(DecimalError::NaNOrInfinity)`.
- Truncated headers/digits, extra bytes, non-canonical zero groups, invalid signs, or digits outside `0..9999` return `Err(DecimalError::BadWireNumeric)`; scale > 28 returns `Err(DecimalError::InvalidScale)`; magnitude `>= 10^36` returns `Err(DecimalError::Overflow)`.
- JSON payloads transport decimals strictly as quoted decimal strings or exact `Bytes` tokens via `jd_get_str_into`, `jd_get_str`, `js_str_into`, `js_num_end`, `dec128_write_json`, and `dec128_parse` with zero `Float` conversion.

## 7. Verification

- Lint gate: `caiman-proto --lint-report --lint-deny std/decimal/limbs.cm std/decimal/decimal.cm std/decimal/codec.cm std/decimal/money128.cm std/classified_money/classified_money.cm`.
- Dual-engine unit tests (`interp` + `c`, `live == 0`): `caiman-proto test --engine both --json` on every module.
- Integration, golden vectors (Sections 7.2-7.9), 2,600+ vector Python `decimal.Decimal(prec=80)` randomized cross-check, `gcc -O2` and ASan+UBSan+LSan (`ASAN_OPTIONS=detect_leaks=1`, `CAIMAN_STATS=1`, `live == 6`, `alloc_grow == 0`), POD `Vec` checks, and negative compile-fail pins (`E0706`, `E0406`, `E1401`): `cargo test --test decimal_pkg`.
