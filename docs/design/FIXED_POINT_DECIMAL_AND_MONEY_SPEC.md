# Fixed-Point Decimal Arithmetic, Currency-Safe Money, and PostgreSQL NUMERIC Specification

Status: draft
Area: stdlib
Covers: std/money.cm, std/moneycodec.cm, std/classified.cm, std/data.cm, std/json.cm, std/jsondecode.cm, std/caiman.toml

**Date:** 2026-12-29. **Supersedes:** none. **Companion documents:** `docs/design/DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md` (Enterprise DDD, CQRS, Event Sourcing, Outbox, and Sagas), `docs/spec/STD_MONEY.md` (existing 64-bit minor-unit `Money` and `FxRate`), `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md` (portable C11 without `__int128`), `docs/spec/STD_CLASSIFIED.md` (`Classified[T]` compliance model), and `docs/design/SQL_CLIENT_DESIGN.md` (`std/postgres` wire protocol).

> **Design notice (nothing built yet):** `std/decimal/` and `std/postgres/numeric.cm` are proposed designs; nothing in them is built on `main` yet. Every statement about existing Caiman types, builtins, standard library modules, and compiler rules is grounded in `docs/spec/CORE_CALCULUS.md`, `docs/spec/STD_BUILTINS.md`, `docs/spec/ERROR_CODES.md`, `docs/spec/PACKAGES.md`, `docs/spec/STD_MONEY.md`, `docs/spec/STD_CLASSIFIED.md`, `std/money.cm`, `std/moneycodec.cm`, `std/classified.cm`, `std/data.cm`, `std/json.cm`, `std/jsondecode.cm`, `std/caiman.toml`, `prototype/src/types.rs`, `prototype/src/parser.rs`, `prototype/src/layout.rs`, `prototype/src/mir_lower.rs`, `prototype/src/cgen.rs`, `prototype/src/cgen_mir.rs`, `prototype/src/pkg.rs`, `prototype/NOT_IMPLEMENTED.md`, `BACKLOG.md`, and `DECISIONS.md`.

## Glossary for the Owner

- **Fixed-point decimal:** A number stored as an exact base-10 integer coefficient (`coeff` or `(hi, lo)`) paired with a decimal `scale` (`value = coeff * 10^(-scale)`), avoiding IEEE-754 binary floating-point rounding drift (`0.1 + 0.2 != 0.3`).
- **Sign-magnitude representation:** Storing the sign bit (`neg` in `{0, 1}`) separately from the unsigned magnitude, so negating a boundary value never overflows two's complement and `+0` normalization is explicit.
- **Multi-limb arithmetic:** Splitting a large 128-bit or 192-bit number into small 64-bit `Int` chunks ("limbs") each below $10^9$, so every intermediate multiplication stays strictly below $10^{18} < 2^{63}-1$ and compiles in pure portable Caiman without `__int128`.
- **Banker's rounding (`HalfEven`):** Rounding ties (`.5`) to the nearest even digit rather than always away from zero, preventing systematic upward bias across millions of financial postings.
- **Hamilton largest-remainder allocation (`allocate`):** Splitting an indivisible total across weights by giving each share its exact integer quotient first and awarding the remaining 1-unit pieces to the shares with the largest exact remainders, guaranteeing `sum(parts) == total`.
- **Canonical vs exact encoding:** Canonical encoding strips trailing fractional zeros (`1.20` -> `1.2`) so hash-table keys (`hk_`) match mathematical equality; exact encoding preserves the original `scale` (`1.20` keeps `scale = 2`) for audit logs and event stores.
- **NBASE=10000:** PostgreSQL's binary `NUMERIC` wire format (OID `1700`), which groups decimal digits 4 at a time into signed 16-bit big-endian words around the decimal point.

---

## 1. Compiler Constraints, Complexity Budget & Package Layout

### 1.1 Complexity Budget (`+0` Language Surface)

This specification adds **zero new compiler surface**: `+0` reserved keywords, `+0` contextual words, `+0` grammar productions, `+0` error codes, and `+0` new builtins (`docs/design/SIMPLICITY_DOCTRINE.md`). All arithmetic compiles on `main` today using pure checked 64-bit `Int` operations.

### 1.2 Verified Type-System & Stdlib Constraints

| Rule / Constraint | Verified Source | Architectural Consequence for `std/decimal` |
|---|---|---|
| **No generic structs/enums or const generics** | `prototype/NOT_IMPLEMENTED.md`, `prototype/src/parser.rs`, `BACKLOG.md` (`B-1106`) | Type-level scale/currency (`Decimal[2]`, `Money[USD, 2]`) cannot exist in v1; `scale` and `ccy` are value fields inside `Decimal64`, `Decimal128`, and `Money128`. |
| **No user operator overloading** | `docs/spec/ERROR_CODES.md` (`E1401`), `docs/spec/STD_BUILTINS.md` | `+`, `-`, `*`, `/`, `%`, `<` apply only to built-in scalars. Fixed-point operations use explicit prefix functions (`dec128_add`, `dec128_mul`, `dec128_lt`, etc.); `trait Eq {}` is a structural marker trait. |
| **Checked 64-bit `Int`, no `wrapping_*` yet** | `docs/spec/CORE_CALCULUS.md` (`R-RES-5`), `DECISIONS.md` 22.2, `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md` F8 (`B-2392`) | `Int` spans `[-9223372036854775808, 9223372036854775807]` and traps on overflow or `INT64_MIN / -1`. Because `wrapping_*` (`B-2392`) is still `draft` and unimplemented in `prototype/src/types.rs`, base-$10^9$ / base-$10^{18}$ checked `Int` limb arithmetic is used so `std/decimal` runs today with `0` new intrinsics. |
| **POD value-type `struct` & `Vec[T]`** | `prototype/src/types.rs` (`pod_in`), `prototype/src/cgen_mir.rs` | Plain structs composed solely of `Int` fields have `0` heap allocations, are passed/returned by value, are `Send`, and are accepted inside `Vec[T]` and `enum` payloads (`E0111`-clean). |
| **Error-first `Result[E, T]` & `?`** | `docs/spec/CORE_CALCULUS.md` (`R-RES-1`–`R-RES-6`), `DECISIONS.md` 70.2 | Fallible decimal functions return `Result[DecimalError, T]` (`E0504` must-use). Cross-package `match` on `DecimalError` requires `_` (`E0506`). |
| **`Str` non-freeing caveat in C** | `BACKLOG.md` (`B-700`), `docs/spec/STD_MONEY.md` section 5 | Bootstrap C (`cgen`) retains `Str` allocations until exit. Every formatting API MUST provide `dec*_write(w: var Bytes, ...)` alongside `dec*_show(...)`. |

### 1.3 Nested Package Layout (`layer = 2`)

`std/caiman.toml` sets `layer = 1`, `exposes = ["*"]`, `max_exposed = 1000`, and states that a library adding roughly 60 new items belongs in a nested package (`docs/spec/PACKAGES.md`). To keep the flat `std` kernel lean and avoid forcing `std.data` on callers who only need arithmetic:

```text
std/decimal/
  caiman.toml     # package = "decimal", layer = 2, depends = ["std"], shared = ["std"],
                  # opaque = ["Decimal64", "Decimal128", "Money128"] (Owner Decision O2)
  decimal.cm      # Decimal64, Decimal128 (Base-10^18 fixed, O1), Dec64Parts, Dec128Parts,
                  # DecRounding, DecimalError, arithmetic, allocate, dec*_write/parse
  codec.cm        # impl Encode/Decode/Eq/Hash, dec128_encode_exact/decode_exact,
                  # DecBin128 & dec128_to_bin128/dec128_from_bin128 (128/96-bit binary codec, O1)
  money128.cm     # Currency, Money128, Money128Parts, FxRate128, Convert[Rounding, DecRounding],
                  # std/money.cm bridges (O4 = Option A)
```

Setting `shared = ["std"]` in `std/decimal/caiman.toml` permits `std/decimal/money128.cm` to re-export/expose `Money` and `Rounding` from `std` cleanly under `prototype/src/pkg.rs:1387-1389` (`E1505`). Every public symbol in `std/decimal/` carries a `// core: id=std.decimal.<fn> ...` comment matching `docs/spec/CORE_MAP_SPEC.md`, and `std/decimal/caiman.toml` uses an explicit `exposes = [...]` list (`R-VIS-6`). Existing `std/money.cm` and `std/moneycodec.cm` remain untouched.

---

## 2. Value-Type Representations (`0` Heap Allocs, `0` `__int128`)

### 2.1 Portability Requirement (`HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md`)

Per `DECISIONS.md` 118.64 and `docs/plans/VERIFICATION_PLAN.md` section 2.5, Caiman's Tier 1 platforms (`aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu`) and Tier 2 platform (`x86_64-windows-gnu` via MinGW) require strictly portable C11 output across the Rust interpreter, `--run-mir`, and `"C via gcc -O2"` (`DECISIONS.md` 28.2, 61.2). Just as `HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md` forbids `__uint128_t` and `_umul128` (`CH64`), `std/decimal` MUST execute **with zero `__int128`, zero `_umul128`, zero FFI calls, and zero IEEE-754 `Float`**.

### 2.2 `Decimal64` (16 Bytes, Value Type)

```caiman
struct Decimal64 { coeff: Int, scale: Int }
```

- **Value:** `coeff * 10^(-scale)` (`16` bytes, `0` heap allocations).
- **Exact invariants:**
  - `coeff` in `[-9223372036854775807, 9223372036854775807]` (`±INT64_MAX`; `INT64_MIN = -9223372036854775808` is excluded so `-coeff` never traps). Provides 18 full decimal digits and partial 19th up to `9.22e18`.
  - `scale` in `0 .. 18` (`DEC64_MAX_SCALE = 18`).
  - **No `-0`:** Whenever `coeff == 0`, `coeff` is `0` (signed zero does not exist; `dec64_cmp(0.0, 0.00) == 0`).
  - **Lossless `std/money.cm` bridge:** Every valid `std/money.cm` `Money` (`|minor| <= INT64_MAX`, `places in 0..18`) embeds 1:1 into `Decimal64`.
- **Opaque invariant + open POD parts DTO (`Owner Decision O2`):** `Decimal64` is listed in `opaque = ["Decimal64", "Decimal128", "Money128"]` in `std/decimal/caiman.toml` (`E0706` blocks external hand-written literals), while `struct Dec64Parts { coeff: Int, scale: Int }` provides open 1-line field inspection (`dec64_parts(d: Decimal64): Dec64Parts`) and checked construction (`dec64_from_parts(p: Dec64Parts): Result[DecimalError, Decimal64]`). Defense-in-depth entry validation (`coeff >= -9223372036854775807 && scale >= 0 && scale <= 18`) still runs inside `std/decimal/` so internal or decoded values never trap.

### 2.3 `Decimal128` (24 Bytes, Value Type) — Fixed Base-$10^{18}$ Canonical Layout + Explicit `DecBin128` Binary Codec (`Owner Decision O1`)

```caiman
struct Decimal128 { hi: Int, lo: Int, meta: Int }                   // opaque in std/decimal/caiman.toml (O2)
struct Dec128Parts { neg: Bool, hi: Int, lo: Int, scale: Int }      // open POD inspection/entry DTO (O2)
struct DecBin128 { hi_bits: Int, lo_bits: Int, scale: Int, neg: Bool } // explicit 128/96-bit binary DTO (O1)
```

> **Why `Decimal128` has no compile-time / `caiman.toml` representation switch (`O1` ruling):** Caiman intentionally omits conditional compilation (`docs/design/SIMPLICITY_DOCTRINE.md` section 1: *"a line means what it says, with no hidden dependency on something far away"*). Furthermore, switching `Decimal128`'s 24-byte layout via configuration would create silent 18x financial corruption across services or persisted `CMSNAP01` snapshots (`(hi = 1, lo = 0)` means $10^{18}$ in Base-$10^{18}$ vs $2^{64} \approx 1.84467 \times 10^{19}$ in Binary 128-bit). Instead, **`Decimal128` is permanently fixed to Option B (Base-$10^{18}$)**, and binary 128/96-bit interchange is exposed explicitly via **`DecBin128`** (`dec128_to_bin128` / `dec128_from_bin128`).

#### Canonical `Decimal128` Layout — Sign-Magnitude Base-$10^{18}$ `(hi, lo)` (Option B, Fixed Default)

- **Fields & exact bit invariants:**
  - `lo`: `Int` in `0 .. 999_999_999_999_999_999` (`10^18 - 1 < 2^60`).
  - `hi`: `Int` in `0 .. 999_999_999_999_999_999` (`10^18 - 1 < 2^60`).
  - Unsigned magnitude = `hi * 10^18 + lo`, spanning `0 .. 10^36 - 1` (**36 exact decimal digits**).
  - `meta = (neg << 8) | scale`, where:
    - `scale = meta & 255`, constrained to `0 .. 28` (`DEC128_MAX_SCALE = 28`), guaranteeing **at least 8 whole-number digits** (`>= 99,999,999` integer part) even at maximum scale 28, and strictly covering 96-bit .NET `Decimal` (`7.9228e28`, scale `0..28`).
    - `neg = (meta >> 8) & 1` (`0` = non-negative, `1` = negative).
    - All upper `meta` bits MUST be zero: `(meta & -512) == 0 && scale <= 28`.
  - **Strict `+0` normalization:** Whenever `hi == 0 && lo == 0`, `neg` MUST be `0` (`meta == scale`, never `-0`).
- **Why Option B is recommended:**
  1. **Zero new compiler builtins:** Every magnitude decomposes into 4 non-negative base-$10^9$ limbs `[d3, d2, d1, d0]` (`0 <= d_i < 10^9`) where `d_i * d_j < 10^{18} < INT64_MAX`.
  2. **Zero base-2 <-> base-10 conversion overhead:** Parsing, canonical JSON formatting, scale alignment (`* 10^k`, `/ 10^k`), and PostgreSQL `NBASE=10000` encoding require no 128-bit binary division loops.
  3. **36 full decimal digits:** Exceeds 96-bit binary (`28–29` digits) and IEEE-754 `decimal128` (`34` digits) without requiring `__int128`.

#### Explicit 96/128-Bit Binary Interchange Codec — `DecBin128` (Option A Companion, `Owner Decision O1`)

- **Purpose & explicit boundary (`std/decimal/codec.cm`):** Rather than duplicating ~1,000 lines of `div_rem`, `allocate`, and 5-mode rounding across two arithmetic engines, `DecBin128` provides lossless/checked conversion between canonical `Decimal128` and raw 128-bit (Apache Arrow `Decimal128`) or 96-bit (`.NET Decimal`) binary integer magnitudes:
  - `hi_bits`, `lo_bits` hold a 128-bit unsigned binary integer in two 64-bit two's-complement bit patterns (`value_u128 = ((u64)hi_bits << 64) | (u64)lo_bits`, range `0 .. 2^128 - 1`; for 96-bit `.NET` layout, `0 <= hi_bits <= 4_294_967_295`).
  - `dec128_to_bin128(d: Decimal128): DecBin128` — exact for all valid `Decimal128` (`10^36 - 1 < 2^120 < 2^128 - 1`); normalizes zero to `neg = false`.
  - `dec128_from_bin128(b: DecBin128): Result[DecimalError, Decimal128]` — checks `0 <= b.scale <= 28` (`Err(InvalidScale)` otherwise), converts `(b.hi_bits, b.lo_bits)` via 30-bit checked-`Int` limbs, rejects magnitudes `>= 10^36` with `Err(Overflow)`, and normalizes `-0` to `+0`.
- **Portable conversion without `__int128` or `wrapping_*`:**
  - Decompose each 64-bit `Int` word `x` into three non-negative 30/4-bit limbs (`lo30 = x & 1073741823`, `mid30 = (x >> 30) & 1073741823`, `top4 = (x >> 60) & 15`, masking arithmetic sign extension). A full 128-bit unsigned integer becomes five limbs `[l4..l0]` where every intermediate step stays `< 2^{60} < INT64_MAX` in pure checked `Int` (see verified boundary vectors in Section 7.9). If an Arrow/FFI workload later proves binary-native arithmetic is a bottleneck, a distinct `DecBin128` arithmetic module can be added without ever changing `Decimal128`'s wire or memory meaning.

#### `opaque` Encapsulation + Open `*Parts` Inspection (`Owner Decision O2`)

Following the `Classified` boundary pattern (`docs/spec/STD_CLASSIFIED.md` — unforgeable domain value paired with explicit boundary unwrap/construct), `std/decimal/caiman.toml` declares `opaque = ["Decimal64", "Decimal128", "Money128"]`:
1. External packages cannot forge malformed structs (`E0706`), while `dec128_parts(d: Decimal128): Dec128Parts` and `dec128_from_parts(p: Dec128Parts): Result[DecimalError, Decimal128]` give tests, debuggers, and custom codecs zero-friction open POD access.
2. Defense-in-depth `_dec128_valid(d)` checks (`0 <= hi, lo <= 999999999999999999`, `(meta & -512) == 0`, `(meta & 255) <= 28`, and `!(hi == 0 && lo == 0 && ((meta >> 8) & 1) != 0)`) still guard internal/decoded paths, returning `Err(InvalidScale)` or `Err(Overflow)` — never a runtime panic.

---

## 3. Currency Safety, `std/money.cm` Bridge & Zero-`Str` Writers

### 3.1 `Currency`, `Money128`, `FxRate128`

```caiman
struct Currency { code: Int, places: Int }                                      // places in 0..18 (ISO 4217 numeric code convention)
struct Money128 { amount: Decimal128, ccy: Int }                                // 32 bytes, 0 heap allocs, opaque (O2)
struct Money128Parts { neg: Bool, hi: Int, lo: Int, scale: Int, ccy: Int }      // open POD inspection/entry DTO (O2)
struct FxRate128 { from: Int, to: Int, rate: Decimal128, at: Int }
```

- **Open inspection & validated boundary (`O2`):** `money128_parts(m: Money128): Money128Parts` unpacks a `Money128` into open POD fields without allocation, and `money128_from_parts(p: Money128Parts): Result[DecimalError, Money128]` validates `Dec128Parts` + `ccy > 0` at the package boundary.

- **Currency safety invariants:**
  - Mixing `Money128` with `Int` or `Decimal128` via `+` is a compile-time type error (`E1401`, identical to `Money + Int` in `docs/spec/STD_MONEY.md`).
  - `money128_add(a, b)`, `money128_sub(a, b)`, and `money128_cmp(a, b)` check `a.ccy != b.ccy => Err(DecimalError::CurrencyMismatch)` **first**, before validating `a.amount` / `b.amount` (matching `std/money.cm` fault order).
  - **Explicit scale alignment:** `money128_with_places(m: Money128, places: Int, mode: DecRounding)` and `dec128_rescale(d: Decimal128, target_scale: Int, mode: DecRounding)` perform explicit scale changes. `money128_add(USD 10.0, USD 1.25)` aligns scales without loss (`11.25`, scale `max(s_a, s_b)`), whereas narrowing scale requires an explicit rounding mode.
  - **High-precision FX conversion (`8`–`12+` decimal places, single end-rounding):**
    - `fx128_rate_new(from, to, rate, at)`: rejects `from == to`, `at < 0`, or `rate <= 0` with `Err(DecimalError::BadRate)`.
    - `fx128_convert(m: Money128, fx: FxRate128, to_places: Int, mode: DecRounding): Result[DecimalError, Money128]`:
      1. `m.ccy != fx.from => Err(DecimalError::CurrencyMismatch)`
      2. `fx.from == fx.to || fx.at < 0 || !_dec128_valid(fx.rate) || _dec128_is_zero(fx.rate) || _dec128_is_neg(fx.rate) => Err(DecimalError::BadRate)`
      3. `to_places < 0 || to_places > 18 => Err(DecimalError::InvalidScale)`
      4. Computes exact `|m.amount| * fx.rate` in the 8-limb $10^{72}$ accumulator and rounds **once** to `to_places` using `mode`, applying sign after rounding (`+0` normalized). Single-step rounding matches `DECISIONS.md` 117.378 (`std/money.cm` section 7) and avoids two-stage rounding drift (verified in Section 7.6).

### 3.2 Zero Breaking Changes & Migration Bridge with `std/money.cm`

`std/money.cm` (`Money`, `MoneyError`, `Rounding`, `FxRate`) and `std/moneycodec.cm` remain **100% unchanged**; all `money_310_*`, `money_377_*`, and `money_378_*` tests continue to pass untouched.

| Backlog Item | How This Design Addresses It |
|---|---|
| `B-1105` (closed 6-code `money_places` table) | `Currency { code, places }` and `fx128_convert(..., to_places, mode)` carry explicit `places` without modifying `std/money.cm`'s `money_places`. |
| `B-1106` (type-level `places` needs const generics) | Respected: `scale` and `places` remain runtime-validated `Int` fields (`0..28` / `0..18`). |
| `B-1108` (`Decimal` of extended precision) | Resolved by `Decimal64` (16 B) and `Decimal128` (24 B, 36 digits). |

**Lossless & checked bridge APIs (`std/decimal/money128.cm`):**
- `impl Convert[Rounding, DecRounding]`: `Rounding::Down -> DecRounding::Down`, `Rounding::HalfUp -> DecRounding::HalfUp`, `Rounding::HalfEven -> DecRounding::HalfEven`.
- `money_to_dec64(m: Money, places: Int): Result[DecimalError, Decimal64]` — lossless for all valid `Money` (`|minor| <= INT64_MAX`, `places in 0..18`; rejects `INT64_MIN` with `Err(Overflow)`).
- `money_to_dec128(m: Money, places: Int): Result[DecimalError, Decimal128]` — lossless for all valid `Money`, splitting `|m.minor|` at `10^18` into `(hi, lo)` (`hi = 0` or `1` since `INT64_MAX < 9.23 * 10^{18}`).
- `money_to_money128(m: Money, places: Int): Result[DecimalError, Money128]` — preserves `m.ccy`.
- `dec128_to_money(d: Decimal128, ccy: Int, places: Int, mode: DecRounding): Result[DecimalError, Money]` — rescales `d` with `mode` to `places` (`0..18`) and checks `|coeff| <= 9223372036854775807`, returning `Err(DecimalError::Overflow)` if out of 64-bit `Money` range.

### 3.3 Zero-`Str` Streaming Writers (`B-700`)

Because C `Str` allocations are retained until exit (`B-700`), `std/decimal` provides both allocation-free `Bytes` writers and convenience `Str` wrappers:
- `dec64_write(w: var Bytes, d: Decimal64): Result[DecimalError, Int]` (returns byte count appended; `0` bytes appended on `Err`)
- `dec128_write(w: var Bytes, d: Decimal128): Result[DecimalError, Int]`
- `dec128_write_json(w: var Bytes, d: Decimal128): Result[DecimalError, Int]` (canonical JSON string `"..."` or unquoted decimal token)
- `dec64_show(d: Decimal64): Str`, `dec128_show(d: Decimal128): Str` (thin wrappers around `dec*_write` + `str_from_bytes`)

---

## 4. Formal Arithmetic, 5 Rounding Modes, `div_rem`, `allocate`, & `hk_` `Encode`/`Eq`/`Hash`

### 4.1 `DecimalError` & Fault Ordering

```caiman
enum DecimalError {
    Overflow,
    DivideByZero,
    InvalidScale,
    BadText,
    CurrencyMismatch,
    BadRate,
    AllocationError,
    NaNOrInfinity,
    BadWireNumeric,
}
impl Error for DecimalError { code: "E_DECIMAL", retryable: false, personal: false }
```

Every operation validates inputs deterministically before touching accumulators:
1. Currency mismatch (`Money128` / `FxRate128`) -> `Err(CurrencyMismatch)`
2. Invalid rate (`FxRate128`) -> `Err(BadRate)`
3. Divide by zero (`b == 0` or `sum(weights) == 0`) -> `Err(DivideByZero)` / `Err(AllocationError)`
4. Invalid scale or malformed input struct -> `Err(InvalidScale)` / `Err(Overflow)`
5. Arithmetic or representation overflow (`|val| >= 10^36`) -> `Err(Overflow)`

### 4.2 Pure Checked 64-Bit `Int` Multi-Limb Algorithms (Option B)

Every `Decimal128` magnitude `M = hi * 10^{18} + lo` decomposes into **4 non-negative base-$10^9$ limbs** `[d3, d2, d1, d0]` where `B = 10^9`:
```text
d0 = lo % 1_000_000_000    d1 = lo / 1_000_000_000
d2 = hi % 1_000_000_000    d3 = hi / 1_000_000_000
```
Since `0 <= d_i < 10^9`, every limb product `d_i * d_j <= (10^9 - 1)^2 < 10^{18} < 2^{60} < INT64_MAX`, guaranteeing **zero signed `Int` overflow** on any intermediate step.

1. **Addition & Subtraction (`dec128_add`, `dec128_sub`):**
   - Target scale `s = max(a.scale, b.scale)`.
   - Align the lower-scale operand into a **5-limb** buffer `[u4..u0]` (supporting shifts up to $10^{28}$ without false overflow when opposite signs cancel, e.g. `10^34 + (-9999...9.99) = 0.01`, or when `s_a = 0, s_b = 28`: if exact alignment exceeds 5 limbs and signs match, overflow is immediate; if signs oppose, shift only within an 8-limb window or compare shifted leading digits directly so large-scale cancellations stay exact).
   - Compare 5-limb (or aligned) magnitudes; add when signs match, subtract smaller from larger when signs differ; normalize `0` to `neg = 0`; check `top limb == 0` (`|result| < 10^36`) else `Err(Overflow)`.

2. **Multiplication (`dec128_mul(a: Decimal128, b: Decimal128): Result[DecimalError, Decimal128]`, `dec128_mul_round(a: Decimal128, b: Decimal128, target_scale: Int, mode: DecRounding): Result[DecimalError, Decimal128]`):**
   - Compute exact `4 x 4` schoolbook convolution of `[a3..a0]` and `[b3..b0]` into an **8-limb ($10^{72}$) accumulator** `[p7..p0]` (normalizing carries by `10^9` at each partial sum so no column exceeds `2 * 10^{18} < INT64_MAX`).
   - Exact raw scale is `s_raw = a.scale + b.scale` (`0 .. 56`).
   - For `dec128_mul(a, b)`, use default `DecRounding::HalfEven` and target scale `min(s_raw, 28)` (reducing further only if needed to fit `10^36 - 1`). For `dec128_mul_round(a, b, target_scale, mode)`, validate `target_scale in 0..28` (`Err(InvalidScale)` otherwise); if `target_scale > s_raw`, multiply `P` by `10^(target_scale - s_raw)` (overflowing if `>= 10^36`), otherwise drop `k = s_raw - target_scale` digits (or minimum `k >= s_raw - target_scale` if needed to fit `10^36 - 1`; if `k > s_raw`, the integer part itself is `>= 10^36`, returning `Err(Overflow)`).
   - Extract exact quotient `Q = floor(P / 10^k)`, first dropped digit `lead_digit`, and `sticky` bit (whether any remaining dropped digit is non-zero), apply **single-step rounding** via `mode` at target scale `s_raw - k`, and re-check `Q == 10^36` (if rounding carried to `10^36` and `s_raw - k > 0`, divide by `10` once more and decrement scale; else `Err(Overflow)`).

3. **Exact Division with Remainder (`dec128_div_rem(a: Decimal128, b: Decimal128): Result[DecimalError, Dec128DivRem]`) & Rounded Division (`dec128_div(a: Decimal128, b: Decimal128, scale: Int, mode: DecRounding): Result[DecimalError, Decimal128]`):**
   - `struct Dec128DivRem { quot: Decimal128, rem: Decimal128 }`
   - `b == 0 => Err(DivideByZero)`.
   - Align `a` and `b` to `s_common = max(a.scale, b.scale)` in an 8-limb numerator buffer `A` and 4/5-limb divisor `B` (for `dec128_div`, pre-scale `A` by `10^{scale}` into up to 11 base-$10^9$ limbs).
   - Run **base-$10^9$ long division** (Knuth Algorithm D or binary-search quotient limb `q_i in 0 .. 10^9 - 1`, where each trial step `q_i * d_j < 10^{18} < INT64_MAX`).
   - **`dec128_div_rem` contract:** Returns `Dec128DivRem { quot, rem }` where `quot` has `scale = 0`, `rem` has `scale = max(a.scale, b.scale)`, `rem` takes `a`'s sign (`+0` when zero), `|rem| < |b|`, and `dec128_add(dec128_mul(quot, b)?, rem)? == a` (truncating division toward zero, matching integer `/` and `%`).
   - **`dec128_div` contract:** Computes `quot` at `scale` (`0..28`) and rounds **once** by comparing `2 * |rem|` against `|b|` in multi-limb integer arithmetic.

4. **Exact Proportional Allocation (`dec128_allocate_equal(total, n, scale)` & `dec128_allocate_weights(total, weights, scale)`):**
   - `dec128_allocate_equal(total, n, scale)`: validates `1 <= n <= DEC_ALLOC_MAX` (`100_000`, else `Err(AllocationError)` / `Err(Overflow)`), rescales `total` to `scale` requiring exactness (if finer non-zero fractional digits exist below `scale`, return `Err(AllocationError)` — never silently drop sub-cent fractions), divides `|total_units|` by `n`, gives the first `r = |total_units| % n` parts `q + 1` and the rest `q`, restores sign (`+0` for zero parts).
   - `dec128_allocate_weights(total, weights: borrow Vec[Int], scale): Result[DecimalError, Vec[Decimal128]]`:
     1. Reject empty `weights`, any `w_i < 0`, `vec_len(weights) > DEC_ALLOC_MAX`, or `W = sum(weights) == 0` (`Err(AllocationError)` / `Err(DivideByZero)` / `Err(Overflow)`). Check `sum(weights)` in checked `Int` (or 3-limb if needed, rejecting `W` overflow cleanly).
     2. Rescale `total` to `scale` requiring exactness (`Err(AllocationError)` otherwise).
     3. Decompose `|total_units|` into 4 limbs `[u3..u0]` and each weight `w_i` (`0 <= w_i <= INT64_MAX`) into 3 base-$10^9$ limbs `[w2, w1, w0]` (`w2 in 0..9`).
     4. Compute the **6-limb ($10^{54}$, ~180–192-bit) exact product** `|total_units| * w_i` and divide by `W` via base-$10^9$ long division to obtain exact `(q_i, r_i)` — **zero overflow even when `|total_units| * w_i >> INT64_MAX`**.
     5. Distribute `leftover = |total_units| - sum(q_i)` extra 1-unit increments (`+1` at `scale`) in descending order of exact remainder `r_i`, breaking ties by **smallest index `i`**. Restore `total`'s sign (`+0` for zero parts).
     6. **Conservation invariant:** `sum(parts) == total` holds identically for positive and negative totals.

### 4.3 Formal Specification of the 5 Rounding Modes (`DecRounding`)

```caiman
enum DecRounding { HalfEven, HalfUp, Down, Floor, Ceiling }  // HalfEven is default
```

Let an exact magnitude be `M = q * 10^k + rem_units`, with sign `neg in {0, 1}`, truncated magnitude `q >= 0`, dropped remainder `0 <= rem_units < 10^k`, and `half = 5 * 10^(k-1)` (`k >= 1`; if `k == 0`, all modes return `q` unchanged). Define `tie_cmp = cmp(rem_units, half)` in `{-1, 0, +1}`:

| Mode | Exact Rule (`inc_mag in {0, 1}` added to `q`) | Sign & `-0` Behavior |
|---|---|---|
| `HalfEven` (default) | `inc_mag = 1` iff `tie_cmp > 0`, OR (`tie_cmp == 0` AND `q % 2 == 1`) | Symmetric on magnitude; `-0.04` at scale `0` -> `+0` |
| `HalfUp` | `inc_mag = 1` iff `tie_cmp >= 0` (ties away from zero) | Symmetric on magnitude; `-0.5` -> `-1`; `-0.04` -> `+0` |
| `Down` | `inc_mag = 0` always (truncation toward `0`) | Symmetric on magnitude; `-0.9` -> `+0` |
| `Floor` | `inc_mag = 1` iff `neg == 1 && rem_units > 0` (toward `-inf`) | Asymmetric: `-0.04` at scale `0` -> **`-1`**, `+0.04` -> `+0` |
| `Ceiling` | `inc_mag = 1` iff `neg == 0 && rem_units > 0` (toward `+inf`) | Asymmetric: `+0.04` at scale `0` -> **`+1`**, `-0.04` -> `+0` |

After computing `(neg, q + inc_mag)`, if `q + inc_mag == 0`, force `neg = 0` (`+0` normalization).

### 4.4 `hk_` `Encode` / `Decode` vs `Eq` / `Hash` Reconciliation (`std/data.cm`)

In `std/data.cm:1530`, `_hk_find` checks key equality by comparing **`Encode` byte slices** (`bd_eq_range`) rather than calling `==`, whereas `trait Eq {}` in Caiman performs structural field-by-field comparison (`docs/spec/STD_BUILTINS.md`). Without reconciliation, `1.2` (`lo = 12, scale = 1`) and `1.20` (`lo = 120, scale = 2`) would collide inconsistently or miss in `hk_get`.

**Reconciled rule (`std/decimal/codec.cm`):**
1. **`dec128_normalize(d: Decimal128): Result[DecimalError, Decimal128]`** strips all trailing fractional zeros (`while scale > 0 && lo % 10 == 0` — dividing the 4-limb magnitude by `10` and decrementing `scale`) and maps zero to `(0, 0, 0)`.
2. **`impl Encode for Decimal128` & `impl Hash for Decimal128`** canonicalize via `dec128_normalize` first, then write/mix the canonical 24 bytes (`hi`, `lo`, `meta` big-endian; same pattern for `Decimal64` as 16 bytes `coeff`, `scale`). Therefore:
   - `1.2` and `1.20` produce **identical** `Hash` values and **identical** 24-byte `hk_` keys (`hk_put(m, d_1_2, v)` -> `hk_get(m, d_1_20) == Some(v)`).
   - `0`, `0.00`, and `-0.00` all encode to 24 zero bytes.
3. **`dec128_eq(a, b)` & `dec128_cmp(a, b)`** compare mathematically across arbitrary scales (`dec128_eq(1.2, 1.20) == true`). Structural `==` (`impl Eq for Decimal128 {}`) agrees with `dec128_eq` whenever operands are normalized.
4. **Scale-preserving persistence codec:** `dec128_encode_exact(d: Decimal128, w: var Bytes)` and `dec128_decode_exact(r: borrow Bytes, at: Int): Result[DecimalError, Decimal128]` write and validate the raw 24 bytes **without** stripping trailing zeros, preserving display scale (`"10.00"` stays `scale = 2`) for event sourcing and `CMSNAP01` snapshots (`impl Decode for Decimal128` decodes the validated 24-byte layout).

---

## 5. `Classified[Money]` & `Classified[Decimal128]` Compliance Boundary (PCI/GDPR)

In financial and GDPR-regulated payloads, monetary amounts tied to an identifiable customer or cardholder (`Classified[Money]`, `Classified[Money128]`, `Classified[Decimal128]`) must obey Caiman's non-disclosure rules (`E0406` on `log`/`print`/`__unit`/`__bench`, `E1002` on `disk_write`, `E1401` on `==`, and audited release via `Channel[RevealEntry]` / `__cls_audit_send`).

Today, `prototype/src/types.rs:11680` restricts `Classified[T]` to `T = Int | Str` (`docs/spec/STD_CLASSIFIED.md`), while `caiman.toml` already enforces declarative field policies via `classified_fields = ["salary", "credit_limit", ...]` (`E1401` if a matching struct field is not wrapped in `Classified[...]`). Per **Owner Decision `O3` (2026-12-29)**, Caiman adopts a **two-phase compliance boundary** so `std/decimal` ships immediately with zero compiler risk while preserving the exact blueprint for native POD `Classified[Money128]` when triggered:

### Phase 2 (On Compliance Trigger) — Compiler Extension for POD Value-Type Payloads (`Classified[Money]` / `Money128` / `Decimal64` / `Decimal128`)

Because `Money`, `Money128`, `Decimal64`, and `Decimal128` are pure `Int`-field POD structs with zero heap drops or arena references, erasing `Classified[T]` over them preserves every ownership predicate (`linear`, `held_owned`, `owned_record`, `holds_arena_memory`). **Required compiler & stdlib touchpoints:**
1. **`prototype/src/types.rs`:** Extend `classified_payload` (`:11680`) and its diagnostic help text (`:2930`, `:11695`) to admit `Decimal64`, `Decimal128`, `Money`, `Money128` alongside `Int` and `Str`. Keep `decode_field_ok` (`:5032`) aligned only if `decode[T]` is extended to nested structs (currently disallowed per `B-1965` at `:5011`).
2. **`prototype/src/cgen.rs:3226` & `prototype/src/cgen_mir.rs`:** `conv_ty` in `cgen.rs` already unwraps `Classified[T]` to `conv_ty(T)`; verify `cgen_mir.rs` type erasure emits the identical C struct typedef for `Classified[Money]` / `Classified[Decimal128]`.
3. **`prototype/src/mir_lower.rs:146`:** `decls` already unwraps `Classified[T]` to `t.name.clone()`; verify MIR struct field lowering over erased POD structs.
4. **`prototype/src/layout.rs:26`:** `unwrap_classified` already unwraps `Classified[T]` for arena accounting.
5. **`prototype/src/pkg.rs` & separate `std/classified_money.cm`:** `RESTRICTED_INTRINSICS` (`__cls_unwrap`, `__cls_audit_send`) is currently locked solely to `std/classified.cm`. Adding `cls_reveal_money` directly to `std/classified.cm` would force `std/classified.cm` to import `std/money` (which pulls `std/io`), causing unwanted `std/io` fan-out into `std/onnx/onnx.cm`, `std/audit.cm`, and `std/obs.cm`. **Therefore**, place `cls_mask_money`, `cls_same_money`, `cls_reveal_money`, `cls_reveal_dec128` (each taking `audit: Channel[RevealEntry]`, `principal: Int, kind: Int, object: Int, reason: Int`, `with Suspend`, returning `Result[AuditFail, ...]` per `DECISIONS.md` 117.351) in **`std/classified_money.cm`** (or `std/decimal/`) and allowlist that file alongside `std/classified.cm` in `prototype/src/pkg.rs`.
6. **`prototype/tests/classified_342.rs:176`:** Update `the_unwrap_appears_only_in_the_bodies_of_the_reveal_mask_and_compare_functions` for the new functions and file.
7. **`docs/spec/STD_CLASSIFIED.md`:** Update Section 1 (D2 payload list and guarantees table).

### Phase 1 (Chosen for v1 Delivery, `B-2449`) — Declarative `classified_fields` + Zero-Compiler-Change Bridge

In v1 without modifying `prototype/src/`, non-PII financial quantities (prices, FX rates, aggregate ledger balances) use `Money128` / `Decimal128` directly, while regulated customer/cardholder fields declare `classified_fields = [...]` in `caiman.toml` (`E1401` if unwrapped) and wrap either:
- `Classified[Str]` holding the canonical decimal representation (`classify(dec128_show(d))`) or `Classified[Int]` holding `Money.minor` (`classify(m.minor)`), keeping the currency code `ccy` non-classified (`Int`).
- Pure wrapper helpers in `std/classified_money.cm` matching `std/classified.cm`'s `RevealEntry` (`Int` codes) and `R-SND-6` (`Channel[RevealEntry]`, never `Sender`):
  - `cls_mask_money128(c: borrow Classified[Str], k: Int): Str` — returns `cls_mask_full(c)` (`"****"`) or `cls_mask_last(c, k)` on `Classified[Str]`.
  - `cls_reveal_money128(c: borrow Classified[Str], audit: Channel[RevealEntry], principal: Int, kind: Int, object: Int, reason: Int): Result[AuditFail, Str] with Suspend` — delegates to `cls_reveal_str(c, audit, principal, kind, object, reason)` (and equivalently `cls_reveal_int` for `Classified[Int]`), so a full or dropping audit queue refuses the reveal (`Err(AuditFail::Refused)`) cleanly per `DECISIONS.md` 117.351; callers parse the revealed canonical text back via `dec128_parse`.
- All `E0406` / `E1002` / `E1401` compiler guarantees hold on `main` today with zero compiler edits. (See Owner Decision `O3`.)

---

## 6. PostgreSQL Wire v3 `NUMERIC` (`std/postgres/numeric.cm`) & Canonical JSON (`0` `Float`)

### 6.1 Clean Ownership Boundary with `B-2413` (`std/postgres`)

Live Relay `B-2413` (rev 2, `O2=B`) already owns creating `std/postgres/caiman.toml`, `std/postgres/wire_v3.cm`, `std/postgres/scram.cm`, `std/postgres/postgres.cm`, and the `std/postgres` spec/tests, while `B-2421` owns `fenced.cm`. Accordingly:
- The `NUMERIC` codec item (`DM-03`) **depends on `B-2413` and `DM-01` (`std/decimal`)** and creates **only** `std/postgres/numeric.cm`, the postgres-numeric spec, and `prototype/tests/testing/std/postgres_numeric_t.cm`.
- `DM-03` **MUST NOT** re-create `std/postgres/caiman.toml` (see Open Decision `O5`).

### 6.2 PostgreSQL Wire v3 `NUMERIC` Binary Format (OID `1700`, `NBASE = 10000`)

PostgreSQL transmits `NUMERIC` in binary (`format = 1`) as big-endian 16-bit words:

| Offset | Width | Field | Exact Semantics |
|---:|---:|---|---|
| `0` | `uint16` | `ndigits` | Number of base-10000 digit groups (`0..10`, `0` for zero/special values) |
| `2` | `int16` | `weight` | Signed base-10000 weight of the first digit (`digits[0] * 10000^weight`) |
| `4` | `uint16` | `sign` | `0x0000` (`NUMERIC_POS`), `0x4000` (`NUMERIC_NEG`), `0xC000` (`NUMERIC_NAN`), `0xD000` (`NUMERIC_PINF`), `0xF000` (`NUMERIC_NINF`) |
| `6` | `uint16` | `dscale` | Display scale (`0..16383`; `std/decimal` accepts `0..28`) |
| `8` | `2 * ndigits` | `digits[]` | `ndigits` big-endian `int16` values, each strictly in `0 .. 9999` |

**Encode contract (`pg_numeric_encode_dec128(w: var Bytes, d: Decimal128): Result[DecimalError, Int]`):**
1. Validate `_dec128_valid(d)`.
2. If `d.hi == 0 && d.lo == 0`: emit `ndigits = 0`, `weight = 0`, `sign = 0x0000`, `dscale = d.scale` (`8` bytes total; preserves `0.00` `dscale=2` while normalizing `-0` to `0x0000`).
3. Otherwise: decompose the 36-digit magnitude into integer part and fractional part at `d.scale`; pad fractional digits right with zeros to a multiple of `4`; split both into base-`10000` groups; strip leading zero groups (adjusting `weight`) and trailing zero groups; emit `ndigits`, signed `weight` (`bytes_put_i16`), `sign` (`0x0000` or `0x4000`), `dscale = d.scale`, and each group (`bytes_put_i16`).

**Decode contract (`pg_numeric_decode_dec128(b: borrow Bytes, off: Int, len: Int): Result[DecimalError, Decimal128]`):**
1. Require `off >= 0`, `len >= 8`, and `off + len <= bytes_len(b)` (`Err(BadWireNumeric)` otherwise).
2. Read `ndigits` (`u16`), `weight` (`bytes_get_i16`), `sign` (`u16`), `dscale` (`u16`).
3. If `sign` is `0xC000` (`NaN`), `0xD000` (`+Inf`), or `0xF000` (`-Inf`): reject with `Err(NaNOrInfinity)` (requires exact `len == 8 && ndigits == 0`, else `Err(BadWireNumeric)`).
4. If `sign != 0x0000 && sign != 0x4000` or `len != 8 + 2 * ndigits`: return `Err(BadWireNumeric)`.
5. Check each `digit[i]` in `0 .. 9999` (`Err(BadWireNumeric)` on `< 0 || >= 10000`).
6. Check `dscale <= 28` (`Err(InvalidScale)` if `dscale > 28`; `Err(BadWireNumeric)` if `dscale > 16383`).
7. If `ndigits == 0`: return `Ok(Decimal128 { hi: 0, lo: 0, meta: dscale })` (`+0`, ignoring `sign == 0x4000` if any).
8. Check highest group `weight`: if `weight >= 9` (`10000^9 = 10^36`), return `Err(Overflow)` (unless leading groups are zero, which are skipped before checking `weight`).
9. Compute exact fractional scale required by non-zero trailing digits: `min_frac_scale = max(0, (ndigits - 1 - weight) * 4)` (trimmed of trailing zeros within the last group). If `max(dscale, min_frac_scale) > 28` (and non-zero digits exist beyond `10^-28`), return `Err(InvalidScale)`. Assemble the 4-limb magnitude at `target_scale = max(dscale, min_frac_scale)` (verify `< 10^36`, else `Err(Overflow)`). No silent truncation ever occurs.

### 6.3 Canonical JSON Decimal String (`0` IEEE-754 `Float`)

Monetary amounts in JSON MUST travel as canonical decimal strings (`"12345.67"`, `"-0.05"`), **never** passing through `Float`, `parse_float`, or `bytes_parse_float`.

- **Encoding:** `dec128_write_json(w, d)` writes `"` + canonical positional `-? [0-9]+ ('.' [0-9]+)?` + `"` via `bytes_put_text_int` and fixed zero-padded digit emission (`-0` normalized to `"0"` or `"0.<zeros>"` per `d.scale`).
- **Decoding via verified `std/jsondecode.cm` & `std/json.cm` symbols:**
  - Object/field decode uses `std/jsondecode.cm`: `jd_get_str_into(o, f, out)` (zero-`Str` copy into a reusable `var Bytes` scratch buffer) or `jd_get_str(o, f)` + `bytes_from_str`, then calls `dec128_parse(out, 0, bytes_len(out))`.
  - Streaming/token-level decode uses `std/json.cm`: `js_str_into(b, pos, out)` (for JSON string `"123.45"`) or `js_num_end(b, pos)` (for unquoted JSON number tokens `b[pos .. end)` parsed directly from `Bytes` without converting to `Float`), then calls `dec128_parse(...)`.
  - **Strict parse grammar (`dec128_parse`):** `[+-]? [0-9]+ ('.' [0-9]+)?`. Rejects `""`, `"."`, `"1."`, `".5"`, `"1e5"`, `"1,000"`, `"NaN"`, `"Infinity"`, spaces, leading/trailing garbage (`Err(BadText)`), `scale > 28` (`Err(InvalidScale)`), and `|value| >= 10^36` (`Err(Overflow)`). Normalizes `"-0"` and `"-0.00"` to `+0`.

---

## 7. Mathematically Verified Reference Vector Tables

All vectors below were executed under strict Caiman signed 64-bit checked `Int` rules (`[-9223372036854775808, 9223372036854775807]`, trap on overflow, `0` `__int128`, `0` `wrapping_*`, `0` `Float`) and cross-checked against Python stdlib `decimal.Decimal(prec=80)` (and an exact 128-bit integer oracle for Option A).

### 7.1 Verification Summary (28,984 Checks, 0 Failures)

| Suite | Passed | Failed |
| --- | ---: | ---: |
| `carry_boundaries` | 10 | 0 |
| `rounding_modes` | 102 | 0 |
| `rounding_modes_rand` | 1500 | 0 |
| `add_sub_rand` | 3783 | 0 |
| `mul_rand` | 1619 | 0 |
| `div_rem_exact` | 10 | 0 |
| `div_rem_rand` | 5924 | 0 |
| `div_rand` | 1500 | 0 |
| `allocate_weights` | 4 | 0 |
| `allocate_weights_rand` | 1000 | 0 |
| `allocate_equal_rand` | 1000 | 0 |
| `fx_convert` | 7 | 0 |
| `fx_convert_rand` | 500 | 0 |
| `double_entry` | 1 | 0 |
| `double_entry_rand` | 500 | 0 |
| `codec` | 6 | 0 |
| `parse_reject` | 10 | 0 |
| `pg_wire_vectors` | 20 | 0 |
| `pg_wire_reject` | 11 | 0 |
| `pg_wire_rand` | 1500 | 0 |
| `opt_a_pack` | 15 | 0 |
| `opt_a_add` | 2000 | 0 |
| `opt_a_sub` | 2000 | 0 |
| `opt_a_mul` | 2000 | 0 |
| `opt_a_div_rem` | 3962 | 0 |

### 7.2 64 -> 128-Bit Carry & Boundary Vectors (Option B)

| Operation | Input A | Input B | Expected Output | `(hi, lo, meta)` |
| --- | --- | --- | --- | --- |
| `add` | `9223372036854775807` | `1` | `9223372036854775808` | `(9, 223372036854775808, 0)` |
| `add` | `999999999999999999` | `1` | `1000000000000000000` | `(1, 0, 0)` |
| `mul` | `10^18` | `10^18` | `Err(Overflow)` | `-` |
| `add` | `18446744073709551615` | `1` | `18446744073709551616` | `(18, 446744073709551616, 0)` |
| `add` | `79228162514264337593543950335` | `1` | `79228162514264337593543950336` | `(79228162514, 264337593543950336, 0)` |
| `add` | `10^36 - 1` | `1` | `Err(Overflow)` | `-` |
| `add` | `10^34` | `-9999999999999999999999999999999999.99` | `0.01` | `(0, 1, 2)` |
| `parse` | `99999999.9999999999999999999999999999` | `-` | `99999999.9999999999999999999999999999` | `(999999999999999999, 999999999999999999, 28)` |

### 7.3 All 5 Rounding Modes (`DecRounding`) & `-0` Normalization

| Input | Scale | `HalfEven` | `HalfUp` | `Down` | `Floor` | `Ceiling` |
| --- | ---: | --- | --- | --- | --- | --- |
| `0.5` | 0 | `0` | `1` | `0` | `0` | `1` |
| `1.5` | 0 | `2` | `2` | `1` | `1` | `2` |
| `2.5` | 0 | `2` | `3` | `2` | `2` | `3` |
| `-0.5` | 0 | `0` | `-1` | `0` | `-1` | `0` |
| `-1.5` | 0 | `-2` | `-2` | `-1` | `-2` | `-1` |
| `-2.5` | 0 | `-2` | `-3` | `-2` | `-3` | `-2` |
| `1.250000000000000001` | 1 | `1.3` | `1.3` | `1.2` | `1.2` | `1.3` |
| `-1.250000000000000001` | 1 | `-1.3` | `-1.3` | `-1.2` | `-1.3` | `-1.2` |
| `1.249999999999999999` | 1 | `1.2` | `1.2` | `1.2` | `1.2` | `1.3` |
| `-1.249999999999999999` | 1 | `-1.2` | `-1.2` | `-1.2` | `-1.3` | `-1.2` |
| `-0.04` | 0 | `0` | `0` | `0` | `-1` | `0` |
| `0.04` | 0 | `0` | `0` | `0` | `0` | `1` |
| `-0.00` | 0 | `0` | `0` | `0` | `0` | `0` |
| `-0.50` | 0 | `0` | `-1` | `0` | `-1` | `0` |
| `99.995` | 2 | `100.00` | `100.00` | `99.99` | `99.99` | `100.00` |
| `-99.995` | 2 | `-100.00` | `-100.00` | `-99.99` | `-100.00` | `-99.99` |

### 7.4 `dec128_div_rem` Identity Vectors (`q * b + rem == a`, `|rem| < |b|`)

| `a` | `b` | `quot` | `quot (hi, lo, meta)` | `rem` | `rem (hi, lo, meta)` |
| --- | --- | --- | --- | --- | --- |
| `100.00` | `3` | `33` | `(0, 33, 0)` | `1.00` | `(0, 100, 2)` |
| `-100.00` | `3` | `-33` | `(0, 33, 256)` | `-1.00` | `(0, 100, 258)` |
| `100.00` | `-3` | `-33` | `(0, 33, 256)` | `1.00` | `(0, 100, 2)` |
| `999999999999999999999999999999999999` | `999999999999999999` | `1000000000000000001` | `(1, 1, 0)` | `0` | `(0, 0, 0)` |
| `1.0000000000000000000000000001` | `0.0000000000000000000000000003` | `3333333333333333333333333333` | `(3333333333, 333333333333333333, 0)` | `0.0000000000000000000000000002` | `(0, 2, 28)` |

### 7.5 `dec128_allocate_weights` (`128x64 -> 192`-Bit) Vectors (`sum(parts) == total`)

| Total | Weights | Scale | Allocated Parts |
| --- | --- | ---: | --- |
| `100.00` | `[3, 7, 13, 97]` | 2 | `['2.50', '5.84', '10.83', '80.83']` |
| `-100.00` | `[3, 7, 13, 97]` | 2 | `['-2.50', '-5.84', '-10.83', '-80.83']` |
| `10000000000000000000.01` | `[9000000000000000001, 97, 3]` | 2 | `['9999999999999999888.90', '107.78', '3.33']` |
| `0.05` | `[1, 1, 1]` | 2 | `['0.02', '0.02', '0.01']` |

### 7.6 FX Conversions (8–12 Decimal Rates & Single-Rounding Divergence)

| Amount | From -> To | Rate | Places | Mode | Output | `(hi, lo, meta)` |
| --- | --- | --- | ---: | --- | --- | --- |
| `1000000.00` | `840 -> 392` | `157.891234567891` | 0 | `HalfEven` | `157891235` | `(0, 157891235, 0)` |
| `1000000.00` | `840 -> 360` | `16234.56789123` | 2 | `HalfEven` | `16234567891.23` | `(0, 1623456789123, 2)` |
| `1000000.00` | `840 -> 704` | `25412.8765432198` | 0 | `HalfUp` | `25412876543` | `(0, 25412876543, 0)` |
| `100000000.00` | `360 -> 840` | `0.000064123456` | 2 | `HalfEven` | `6412.35` | `(0, 641235, 2)` |
| `100.00` | `840 -> 978` | `0.92345000` | 2 | `HalfEven` | `92.34` | `(0, 9234, 2)` |
| `10.00` | `840 -> 978` | `1.0045000001` | 2 | `HalfEven` | `10.05` | `(0, 1005, 2)` |

### 7.7 Double-Entry Multi-Leg Accounting Reconciliation (`sum(debits) == sum(credits)`)

| Gross Debit | Platform Fee (2.9%) | Merchant A (70%) | Merchant B (30%) | Sum Debits | Sum Credits |
| --- | --- | --- | --- | --- | --- |
| `12345.67` | `358.02` | `8391.36` | `3596.29` | `12345.67` | `12345.67` |

### 7.8 `encode_canon` (`hk_` Key) vs `encode_exact` (24-Byte Hex Vectors)

| Input | `(hi, lo, meta)` | `encode_canon` (24B hex) | `encode_exact` (24B hex) |
| --- | --- | --- | --- |
| `1.2` | `(0, 12, 1)` | `0000000000000000000000000000000c0000000000000001` | `0000000000000000000000000000000c0000000000000001` |
| `1.20` | `(0, 120, 2)` | `0000000000000000000000000000000c0000000000000001` | `000000000000000000000000000000780000000000000002` |
| `0` | `(0, 0, 0)` | `000000000000000000000000000000000000000000000000` | `000000000000000000000000000000000000000000000000` |
| `0.00` | `(0, 0, 2)` | `000000000000000000000000000000000000000000000000` | `000000000000000000000000000000000000000000000002` |
| `-0.00` | `(0, 0, 2)` | `000000000000000000000000000000000000000000000000` | `000000000000000000000000000000000000000000000002` |

### 7.9 Option A 128-Bit Binary `(hi, lo)` 30-Bit Limb Boundary Vectors

| Case | Input A `(hi, lo)` | Output `(hi, lo)` | Exact Value / Error |
| --- | --- | --- | --- |
| `INT64_MAX + 1` | `(0, 9223372036854775807)` | `(0, -9223372036854775808)` | `9223372036854775808` |
| `(2^64 - 1) + 1` | `(0, -1)` | `(1, 0)` | `18446744073709551616` |
| `(2^96 - 1) + 1` | `(4294967295, -1)` | `(4294967296, 0)` | `79228162514264337593543950336` |
| `(2^128 - 1) + 1` | `(-1, -1)` | `-` | `Err(Overflow)` |

### 7.10 PostgreSQL Wire v3 `NUMERIC` (`OID 1700`, `NBASE=10000`) Hex Vectors

| Value / Case | `Decimal128 (hi, lo, meta)` | Exact Wire Hex Bytes / Result |
| --- | --- | --- |
| `0` | `(0, 0, 0)` | `0000000000000000` |
| `0.00` | `(0, 0, 2)` | `0000000000000002` |
| `-0.00` | `(0, 0, 2)` | `0000000000000002` |
| `1` | `(0, 1, 0)` | `00010000000000000001` |
| `-1` | `(0, 1, 256)` | `00010000400000000001` |
| `0.1` | `(0, 1, 1)` | `0001ffff0000000103e8` |
| `0.0001` | `(0, 1, 4)` | `0001ffff000000040001` |
| `10000` | `(0, 10000, 0)` | `00010001000000000001` |
| `12345.67` | `(0, 1234567, 2)` | `0003000100000002000109291a2c` |
| `999999999999999999999999999999999999` | `(999999999999999999, 999999999999999999, 0)` | `0009000800000000270f270f270f270f270f270f270f270f270f` |
| `NaN` | `-` | `00000000c0000000 -> Err(NaNOrInfinity)` |
| `+Inf` | `-` | `00000000d0000000 -> Err(NaNOrInfinity)` |
| `-Inf` | `-` | `00000000f0000000 -> Err(NaNOrInfinity)` |
| `Truncated header` | `-` | `000100000000 -> Err(BadWireNumeric)` |
| `Truncated digit` | `-` | `0001000000000000 -> Err(BadWireNumeric)` |
| `Extra trailing byte` | `-` | `0001000000000000000100 -> Err(BadWireNumeric)` |
| `Digit >= 10000` | `-` | `00010000000000002710 -> Err(BadWireNumeric)` |
| `Invalid sign 0x1234` | `-` | `0000000012340000 -> Err(BadWireNumeric)` |
| `dscale > 28 (dscale=29)` | `-` | `000000000000001d -> Err(InvalidScale)` |
| `weight = -8 (10^-32, scale > 28)` | `-` | `0001fff80000001c0001 -> Err(InvalidScale)` |
| `Overflow 10^36` | `-` | `00010009000000000001 -> Err(Overflow)` |

---

## 8. Owner Decisions Record (`O1`–`O5`, Decided 2026-12-29)

| ID | Question | Options Evaluated | Owner Ruling (2026-12-29) | Reversal Trigger |
|---|---|---|---|---|
| `O1` | `Decimal128` internal layout & binary 128-bit interop | **(B)** Fixed sign-magnitude base-$10^{18}$ (`36` digits, `scale 0..28`); **(A)** 96/128-bit binary `(hi, lo)` via 30-bit limbs; **(Config flag)** switchable layout on one type (rejected: violates `SIMPLICITY_DOCTRINE.md` and risks 18x wire/snapshot silent corruption). | **Decided: Fixed Option B (Base-$10^{18}$) on `Decimal128` + explicit `DecBin128` codec** (`dec128_to_bin128` / `dec128_from_bin128` in `std/decimal/codec.cm`, `0` config flags). | Measured Arrow/FFI workload proves binary-to-decimal conversion at the FFI edge is a bottleneck -> add a distinct `DecBin128` arithmetic module without altering `Decimal128`. |
| `O2` | Field visibility of `Decimal64`, `Decimal128`, `Money128` | **`opaque`** (`E0706` blocks forged external literals) vs **public fields** (open inspection/DTOs) vs **hybrid `Classified`-style boundary**. | **Decided: Hybrid (`opaque` domain types + open `*Parts` POD DTOs).** `opaque = ["Decimal64", "Decimal128", "Money128"]` in `std/decimal/caiman.toml` paired with open `Dec64Parts`, `Dec128Parts`, `Money128Parts` (`*_parts` / `*_from_parts`). | Generic `decode[T]` gains first-class support for `opaque` validated constructors and no external callers use `*Parts`. |
| `O3` | `Classified[Money]` / `Classified[Decimal128]` PCI/GDPR path | **Phase 1 (Option 2):** declarative `classified_fields` in `caiman.toml` (`E1401`) + `Classified[Str]`/`Classified[Int]` audited helpers (`+0` compiler edits); **Phase 2 (Option 1):** compiler `types.rs` extension for native POD `Classified[Money128]`. | **Decided: Phase 1 for v1 (`B-2449`)** using `classified_fields` + `std/classified_money.cm` audited wrappers; retain Section 5 Phase 2 blueprint as the ready compiler upgrade path. | PCI/GDPR audit policy requires direct `Classified[Money128]` arithmetic wrappers without canonical `Str`/`Int` conversion -> execute Section 5 Phase 2 compiler extension. |
| `O4` | Placement of `Currency`, `Money128`, `FxRate128` | **(A)** `std/decimal/money128.cm` (keeps `std/caiman.toml` flat kernel untouched); **(B)** modify `std/money.cm` directly. | **Decided: Option A (`std/decimal/money128.cm`).** | `std/money.cm` is later migrated into `std/decimal/` or flat-kernel `max_exposed` rules change. |
| `O5` | Wiring `std/postgres/numeric.cm` into `std/postgres/caiman.toml` | **(A)** Separate follow-up patch adding `"decimal"` to `depends` and `pg_numeric_*` to `exposes` after `B-2413` lands; **(B)** modify `B-2413` directly. | **Decided: Option A (follow-up patch after `B-2413` merges)** to keep file ownership 100% disjoint. | `B-2413` merges to `main` before `B-2448` (`DM-03`) is claimed, allowing `B-2448` to edit `std/postgres/caiman.toml` directly. |

---

## 9. Relay Atomic Implementation Breakdown (`DM-01`–`DM-04` / `B-2446`–`B-2449`, `status: "draft"`)

Registered in Volley Relay (`project = "caiman"`, stream `enterprise-ddd-cqrs-and-decimal` v2: `W1.B-2446`, `W2.B-2447.B-2448.B-2449.B-2450`, `W3.B-2451.B-2452.B-2453.B-2485`, `W4.B-2454`). Each implementation item is sized `S` or `M` with disjoint file ownership and at most 5 blocking criteria per story (`AGENTS.md`):

| Item | Relay ID | Size | Depends On | Owned Files (Disjoint) | Scope & Core Blocking Criteria |
|---|---|---|---|---|---|
| `DM-01` | `B-2446` | `M` | `none` | `create`: `std/decimal/caiman.toml`, `std/decimal/decimal.cm`, `std/decimal/codec.cm`, `STD_DECIMAL` spec, `prototype/tests/testing/std/decimal_core_t.cm`, `prototype/tests/testing/std/decimal_prop_t.cm` | Pure `layer = 2` `opaque` `Decimal64` & `Decimal128` (fixed `Option B` Base-$10^{18}$), open `Dec64Parts`/`Dec128Parts`, explicit `DecBin128` (`dec128_to_bin128`/`dec128_from_bin128`), 5 `DecRounding` modes, `div_rem`, `128x64->192`-bit `allocate_weights` (`sum(parts) == total`), canonical `Encode`/`Hash` + `dec128_encode_exact`, `dec*_write` (`0` `Str`), Section 7 golden vectors on both engines. |
| `DM-02` | `B-2447` | `S` | `B-2446` (`DM-01`) | `create`: `std/decimal/money128.cm`, `prototype/tests/testing/std/money_128_fx_t.cm`; `modify`: `std/decimal/caiman.toml`, `docs/spec/STD_MONEY.md` | `Currency`, `opaque` `Money128` + open `Money128Parts`, `FxRate128`, `Convert[Rounding, DecRounding]`, lossless `money_to_dec64`/`money_to_dec128`, checked `dec128_to_money`, `USD + EUR -> CurrencyMismatch`, 8–12 decimal FX vectors, zero regression on existing `money_310_*`/`377_*`/`378_*`. |
| `DM-03` | `B-2448` | `S` | `B-2413`, `B-2446` (`DM-01`) | `create`: `std/postgres/numeric.cm`, `STD_POSTGRES_NUMERIC` spec, `prototype/tests/testing/std/postgres_numeric_t.cm` (does **not** re-create `std/postgres/caiman.toml`, `O5=A`) | OID `1700` `NBASE=10000` `pg_numeric_encode_dec128` & `pg_numeric_decode_dec128`, `NaN`/`±Inf -> NaNOrInfinity`, canonical JSON decimal strings via `jd_get_str_into`, `jd_get_str`, `js_str_into`, `js_num_end` (`0` `Float`), exact Section 7.10 hex vectors. |
| `DM-04` | `B-2449` | `S` | `B-2446` (`DM-01`) | `create`: `std/classified_money.cm`, `prototype/tests/testing/std/classified_money_t.cm` (`O3` Phase 1) | `O3` Phase 1 PCI/GDPR boundary (`E0406`/`E1002`/`E1401`) pairing `classified_fields` in `caiman.toml` with `Classified[Str]`/`Classified[Int]` helpers (`cls_mask_money_str`, `cls_reveal_money_str` over `Channel[RevealEntry]` per `117.351`) without pulling `std/io` into `std/classified.cm`. |
