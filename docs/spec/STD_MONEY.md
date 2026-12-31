# std/money: checked money in minor units, with rounding modes and an exact split

Status: current
Area: std
Covers: std/money.cm, std/moneycodec.cm, std/io.cm, prototype/tests/testing/std/money_310_arith_t.cm, prototype/tests/testing/std/money_310_round_t.cm, prototype/tests/testing/std/money_310_text_t.cm, prototype/tests/testing/std/money_310_prop.cm, prototype/tests/testing/std/money_310_recipe_t.cm, prototype/tests/testing/compile/money_310_add_int.cm, prototype/tests/testing/std/money_377_edges_t.cm, prototype/tests/testing/std/money_377_split_t.cm, prototype/tests/testing/std/money_378_fx_t.cm, prototype/tests/testing/std/money_378_codec_t.cm

`std/money.cm` (lane 310, B-980, DECISIONS 117.310; BANKING_FRAMEWORK.md section 2.2) holds an amount of money as a whole number of minor units (cents) and a currency code. Arithmetic on it never stops the program and never touches `Float`. Use it with `import std.money;` (it imports `std.io` for the text writer).

**Floats must never carry money.** There is no function in this file that reads, makes or prints a `Float`, and none converts to or from one. **Not covered:** tax rules, banking-day calendars, rate sources, inverse and cross rates (conversion through an explicit rate is section 7, lane 378), arbitrary-precision decimals (`Money` is an `Int` amount: at most 9223372036854775807 minor units, which is 92233720368547758.07 for two places). Whether an amount is personal data is the caller's call (an amount tied to an account often is); the type has no logging behaviour.

## 1. The type and the rules

```
struct Money { minor: Int, ccy: Int }
enum MoneyError { Overflow, CurrencyMismatch, DivideByZero, BadText, BadRate }   // impl Error: code "E_MONEY", not retryable, not personal
enum Rounding { Down, HalfUp, HalfEven }
```

- `minor` is signed. It lies in -9223372036854775807 .. 9223372036854775807: the most negative `Int` is rejected by `money_new` (`Err(Overflow)`), so negation never overflows. The fields are public and there is no opaque type (B-492), so a `Money { ... }` written by hand skips that check; build amounts with `money_new` when the number comes from outside. Every function of this file that takes a `Money` rejects a hand-written amount below -9223372036854775807 with `Err(Overflow)` as its first check on the amount (lane 377, B-1160), so none of them stops the program on it. Two groups answer something else, and neither stops: `money_cmp` orders such an amount below every valid one, and the writers (`money_write`, `money_write_places`, `money_show`, `money_show_places`) write its exact text (section 4). `ccy` is never checked by any function: any `Int` is a currency code (the caller's table).
- Order of faults, so the answers are fixed: `money_add` and `money_sub` answer `CurrencyMismatch` first, then `Overflow` for an invalid amount in either position; `money_mul_int` checks that `m` is valid (`Overflow`), then returns `Ok(Money { minor: 0, ccy: m.ccy })` when `m.minor == 0 || k == 0` before checking `k < -9223372036854775807` (so `money_mul_int(usd(0), min_int)` returns `Ok(0)` by design as the exact mathematical product); `money_mul_rate_bp` answers `BadRate` for the rate first (including `min_int` even when `m.minor == 0`), then `Overflow` for the amount; `money_div_int` answers `DivideByZero` for `n` 0, then `Overflow` for the amount, then `Overflow` for `n` equal to `min_int` (even when `m.minor == 0`); `money_split` answers `DivideByZero` for `n` below 1, then `Overflow` for the amount, then `Overflow` for `n` above `MONEY_SPLIT_MAX`.
- `ccy` is an `Int`. An ISO 4217 numeric code (840 USD, 978 EUR, 392 JPY) is the convention; whether a code is valid is the caller's table. Two amounts of different codes never combine.
- Every operation that can leave the range, mix codes, divide by zero or read bad text returns `Result[MoneyError, ...]`. Without this library `a + 1` on the largest `Int` stops the program (`runtime error in `main`: integer overflow`, both engines, checked 2026-10-30 on the base of lane 310).

| Function | Result | Notes |
| --- | --- | --- |
| `money_new(minor, ccy)` | `Result[MoneyError, Money]` | `Err(Overflow)` for the most negative `Int` |
| `money_add(a, b)`, `money_sub(a, b)` | `Result[MoneyError, Money]` | `CurrencyMismatch`, `Overflow` |
| `money_neg(m)` | `Result[MoneyError, Money]` | `Overflow` for the most negative `Int` (a hand-written amount) |
| `money_cmp(a, b)` | `Result[MoneyError, Int]` | -1, 0 or 1; `CurrencyMismatch` |
| `money_mul_int(m, k)` | `Result[MoneyError, Money]` | `Overflow`; for a valid `m`, `m.minor == 0` or `k == 0` returns `Ok(0)` before checking `k` (so `money_mul_int(usd(0), min_int)` is `Ok(0)`, exact product) |
| `money_mul_rate_bp(m, bp, mode)` | `Result[MoneyError, Money]` | `bp` in basis points (10000 is one, negative allowed); `Overflow`; `BadRate` for the most negative `Int` as a rate (checked before `m`) |
| `money_div_int(m, n, mode)` | `Result[MoneyError, Money]` | `DivideByZero` for `n` 0; `Overflow` for the most negative `Int` as `n` (checked even when `m.minor == 0`) |
| `money_split(m, n)` | `Result[MoneyError, Vec[Int]]` | n parts in minor units; `DivideByZero` for `n` below 1; `Overflow` for `n` above `MONEY_SPLIT_MAX` (100000) |
| `money_parse(b, ccy)`, `money_parse_places(b, ccy, places)` | `Result[MoneyError, Money]` | `b` is a `borrow Bytes`; `BadText`, `Overflow` |
| `money_write(w, m)` | nothing | appends the text to a growable `var Bytes` with the places of `money_places`; no `Str` is made |
| `money_write_places(w, m, places)` | `Result[MoneyError, Int]` | the same with the stated places; `Ok(n)` with `n` the bytes appended; `Overflow` for `places` outside 0 to 18, nothing appended |
| `money_show(m)`, `money_show_places(m, places)` | `Str` | the same text; `""` for `places` outside 0 to 18; see section 5 on `Str` in the C build |
| `money_places(ccy)` | `Int` | decimal places: 0 for 392, 410, 152; 3 for 48, 414, 512; else 2 |

`mul_int`, `mul_rate_bp` and `div_int` keep the currency of `m`. The product of `mul_rate_bp` is computed exactly without a wider integer (the amount and the rate are each split into quotient and remainder of 10000), so it overflows only when the rounded result itself leaves the range.

## 2. Recipe

The program `prototype/tests/testing/std/money_310_recipe_t.cm` is this section; `caiman-proto FILE` and `caiman-proto --run-c FILE` print the same text (compared byte for byte on 2026-10-30). Its helpers match the result and print the amount with `money_write`:

```
import std.io;
import std.money;

fn total(a: Money, b: Money) {
    match money_add(a, b) {
        Ok(t) => line("total", t),
        Err(e) => show_err("total", e),
    }
}

pub fn main() {
    let a = Money { minor: 1999, ccy: 840 };
    let b = Money { minor: 501, ccy: 840 };
    total(a, b);                                                            // 25.00
    total(a, Money { minor: 501, ccy: 978 });                               // CurrencyMismatch
    total(Money { minor: 9223372036854775807, ccy: 840 }, Money { minor: 1, ccy: 840 });   // Overflow
    bill(Money { minor: 10000, ccy: 840 }, 3);                              // 3334, 3333, 3333
    bill(Money { minor: 10000, ccy: 840 }, 0);                              // DivideByZero
    tax(Money { minor: 12345, ccy: 840 }, 250, Rounding::Down);             // 3.08
    tax(Money { minor: 12345, ccy: 840 }, 250, Rounding::HalfUp);           // 3.09
    tax(Money { minor: 12345, ccy: 840 }, 250, Rounding::HalfEven);         // 3.09
    tax(Money { minor: 5, ccy: 840 }, 5000, Rounding::HalfEven);            // 0.02
    read("123.45", 840);   read("-0.05", 840);   read("12", 392);           // 123.45, -0.05, 12
    read("1.234", 840);    read("1.", 840);                                 // BadText, BadText
}
```

Output (interpreter and C, identical): `total`, `25.00`, `total failed: MoneyError::CurrencyMismatch`, `total failed: MoneyError::Overflow`, `part 0 = 3334`, `part 1 = 3333`, `part 2 = 3333`, `split failed: MoneyError::DivideByZero`, then `rate` with `3.08`, `3.09`, `3.09`, `0.02`, then `parsed` with `123.45`, `-0.05`, `12`, then `parse 1.234 failed: MoneyError::BadText` and `parse 1. failed: MoneyError::BadText`.

**Add two amounts.** `money_add(a, b)?` in a function that returns `Result[MoneyError, ...]`, or a `match`. Subtraction is `money_sub`; compare with `money_cmp`.

**Split a bill.** `money_split(m, n)` gives `n` minor amounts that always add up to `m.minor`. The first `|m| mod n` parts get one extra unit; the sign is applied after splitting the absolute value, so `-100` over 3 is `-34, -33, -33`. Each part has the currency of `m` (the vector holds minor units only; wrap a part with `Money { minor: parts[i], ccy: m.ccy }`).

**Apply a rate.** `money_mul_rate_bp(m, 250, mode)` is 2.50 percent. `money_div_int(m, n, mode)` divides. The three modes are in section 3.

**Parse and print.** `money_parse(bytes_from_str("123.45"), 840)` and `money_write(w, m)` (or `money_show`). Section 4 has the grammar.

**What overflow and mismatch return.** `Err(MoneyError::Overflow)` and `Err(MoneyError::CurrencyMismatch)`: values, never a stop. `print` of the error shows `MoneyError::Overflow`.

## 3. Rounding and split: the tables

`Down` rounds toward zero. `HalfUp` rounds to the nearest and sends a tie away from zero (so `-2.5` becomes `-3`). `HalfEven` rounds to the nearest and sends a tie to the even result. The sign is applied after rounding the magnitude, so the result for `-x` is the negative of the result for `x`. These rows are the tests (`money_310_round_t.cm`; every expected value was written from this rule, not copied from the library):

| exact value | Down | HalfUp | HalfEven |
| --- | --- | --- | --- |
| 2.5 (`5` at 5000 bp, or `5` / 2) | 2 | 3 | 2 |
| -2.5 | -2 | -3 | -2 |
| 7.5 (`15` at 5000 bp) | 7 | 8 | 8 |
| 3.5 (`7` / 2) | 3 | 4 | 4 |
| -3.5 | -3 | -4 | -4 |
| 5.85 (`9` at 6500 bp) | 5 | 6 | 6 |
| 5.4 (`9` at 6000 bp) | 5 | 5 | 5 |
| 3.33 (`10` / 3) | 3 | 3 | 3 |
| 3.67 (`11` / 3) | 3 | 4 | 4 |
| 0 (zero amount or zero rate) | 0 | 0 | 0 |
| 308.625 (`12345` at 250 bp) | 308 | 309 | 309 |

A negative divisor or rate flips the sign (`5` / -2 with `HalfUp` is `-3`). Split rows: `100 / 3` is `34,33,33`; `-100 / 3` is `-34,-33,-33`; `0 / 3` is `0,0,0`; `1 / 3` is `1,0,0`; `10 / 4` is `3,3,2,2`; `n` of 0 or below is `DivideByZero`.

## 4. Text

`money_parse` accepts: an optional `+` or `-`, one or more digits, and optionally a `.` followed by one to `places` digits (fewer digits than `places` are padded with zeros, so `1.5` is 150 for two places). Everything else is `BadText`: `1.` and `.5` (a digit is needed on each side of the point), `1.234` for two places, `12a`, spaces, an empty input, a sign alone, a second point. An amount past the range, or a `places` outside 0 to 18, is `Overflow`; errors are found left to right, so the first fault wins (`99999999999999999999x` is `Overflow`). `-0` is 0. `money_write` / `money_show` print the sign, the whole part, and a `.` with exactly `places` digits (none when `places` is 0): `-0.05`, `0.00`, `500` for a zero-place currency. For canonical text, show of parse is the identity (tested on 14 rows, and by the property loop for 10000 random amounts). The writers write the exact text of any amount, the most negative `Int` included (`-92233720368547758.08` for two places, `-9223372036854775808` for none, `-9.223372036854775808` for 18): the whole part and the remainder come from the signed division, so the amount is never negated. That text is not parseable: `money_parse` answers `Overflow` for it.

## 5. Currencies, extension and known limits

- **Places.** `money_places` knows six codes (section 1) and answers 2 otherwise. A program cannot redefine it: `fn money_places` next to `import std.money;` is `E1402` (checked 2026-10-30, both engines). To use another currency, call `money_parse_places` and `money_show_places` / `money_write_places` with the places yourself.
- **`Str` in the C build.** A `Str` is never freed in the C build (B-700): a loop that calls `money_show` leaves one block live per call (measured on the C build: `live` is 1006 after 1000 calls, and 6 for an empty `main`). The `Bytes` writers `money_write` and `money_write_places` make no `Str`; the property loop uses them and ends with the `live` count of an empty `main`.
- **Cost of `money_split`.** It builds a `Vec` of `n` parts, so time and memory grow with `n`. `static MONEY_SPLIT_MAX: Int = 100000;` bounds a call: `n` above it is `Err(Overflow)` before the `Vec` is made (3,000,000,000 answers at once; at most 100000 parts, about 800,000 bytes). A split into more parts is several calls; the constant is raised in one place if a caller needs more (lane 377, B-1161).
- **Places of the writers.** `money_write_places` and `money_parse_places` check `places` the same way: outside 0 to 18 is `Err(Overflow)` (`money_show_places` answers `""`). A negative `places` used to be written like 0.
- **Hand-written values.** The fields of `Money` stay public (B-492). A program that builds a `Money` by hand may put the most negative `Int` or any currency code in it: every function treats the first as `Overflow` (section 1), and `ccy` is never checked. `money_places` still cannot be extended or shadowed by a caller (B-1105).
- **Names.** Public names start `money_`; helpers start `_mn_`. An underscore does not hide a name from an importer (B-1014).
- **Package size.** `import std.money;` with `std.io` prints no W1501 warning, and neither does `import std.moneycodec;` (checked 2026-11-04 on the base of lane 378, both outputs empty): since lane 340 `std/caiman.toml` sets `max_exposed = 1000` for the flat kernel, so the 233 items counted by lane 310 (B-979) are under the limit. `std.moneycodec` is a file of its own so that an importer of `std.money` does not also load `std.data`.
- **Not built (backlog):** places carried in the type (needs type parameters, B-1106), a currency table loaded from data, a `Decimal` of arbitrary precision (B-1108), inverse and cross rates (a rounding rule of their own), `Encode` / `Decode` of `FxRate`, a rate table and a clock-aware conversion (lane 078). Conversion with an explicit rate and time is section 7 and `Encode` / `Decode` of `Money` is section 8 (lane 378).

## 6. Tests and commands

```
caiman-proto test prototype/tests/testing/std/money_310_arith_t.cm    # 25 rows, both engines
caiman-proto test prototype/tests/testing/std/money_310_round_t.cm    # 61 rows
caiman-proto test prototype/tests/testing/std/money_310_text_t.cm     # 64 rows
caiman-proto test prototype/tests/testing/std/money_310_prop.cm       # 10000-iteration seeded loop (LCG, seed 310)
caiman-proto test prototype/tests/testing/std/money_310_recipe_t.cm
caiman-proto test prototype/tests/testing/compile/money_310_add_int.cm   # `Money + Int` is E1401
caiman-proto test prototype/tests/testing/std/money_377_edges_t.cm    # 91 rows: the most negative Int in every function (including usd(0) * min_int), both engines
caiman-proto test prototype/tests/testing/std/money_377_split_t.cm    # 21 rows: MONEY_SPLIT_MAX, the 100000-part boundary, order of faults
caiman-proto test prototype/tests/testing/std/money_378_fx_t.cm       # 121 rows: rows 1 to 8 of section 7, the sign rule, a 150-draw seeded model loop
caiman-proto test prototype/tests/testing/std/money_378_codec_t.cm    # 9 tests, 81 checks: the layout, round trips, money_decode, a Money key of hk_, the JSON recipe
caiman-proto --run-c --stats-json OUT.json prototype/tests/testing/std/money_310_prop.cm 10000   # the C resource record
```

`Money + Int` is rejected by the existing checker with `E1401` (type mismatch: expected integer, found Money); no code was added.

## 7. Exchange rates (lane 378, B-1107; DECISIONS 117.378)

A rate is a value of its own. Use `fx_*` from `std/money.cm` (the same `import std.money;`):

```
struct FxRate { from: Int, to: Int, scaled: Int, at: Int }
```

- `from` and `to` are currency codes; `scaled` is the rate times 10^8 for one major unit of `from` in major units of `to` (the market quote: 1 USD = 0.92345678 EUR is `scaled` 92345678, eight decimal places, no `Float`); `at` is the instant of the quote in whole seconds since 1970-01-01 UTC. The unit of `at` is a convention: the library only compares two instants and never reads a clock (no clock exists yet, B-365). `scaled` lies in 1 .. 9223372036854775807, so a rate is at most 92,233,720,368.54775807.
- `fx_rate_new(from, to, scaled, at)` answers `Err(BadRate)` for `scaled` below 1, `from == to` or `at` below 0. `fx_rate_parse(b, from, to, at)` reads decimal text such as `0.92345678` or `149.5` (at most 8 places) with `money_parse_places(b, 0, 8)` and then checks as `fx_rate_new` does: `1.123456789` is `BadText`, `92233720369` is `Overflow`, `-1` and `0` are `BadRate`.
- `fx_convert(m, rate, mode)` turns an amount of `rate.from` into an amount of `rate.to`; `fx_convert_places(m, rate, from_places, to_places, mode)` takes the places itself (the places table cannot be extended by a caller, B-1105). The result is `Money { minor: v, ccy: rate.to }` with `v` = `|m.minor| * scaled / 10^8 * 10^(to_places - from_places)` computed exactly and rounded by `mode` once, at the end, in the minor units of the target; the sign is applied after rounding the magnitude (section 3). There is no intermediate rounding: rounding in the rate step and again in the places step gives a different answer (row 5). Places outside 0 .. 9 for either currency are `Err(Overflow)`.
- Order of faults: `CurrencyMismatch` (the amount's `ccy` is not `rate.from`), then `BadRate` (`scaled` below 1, `from == to`, `at` below 0: a hand-written rate), then `Overflow` for an amount below -9223372036854775807 or places out of range, then `Overflow` when the rounded result leaves the range (the rounding itself can: an exact 9223372036854775807.5 rounds up out of range with `HalfUp` and `HalfEven`, not with `Down`). `Err(Overflow)` is otherwise never answered for an intermediate value.
- `fx_fresh(rate, now, max_age)` is a question the caller asks, not an error of the conversion: it is true when `rate.at` is 0 or more, `rate.at <= now`, `max_age` is 0 or more and `now - rate.at <= max_age`; a quote in the future of `now`, a negative `max_age` and a quote before the epoch are not fresh. `fx_convert` never judges age, so the library has no hidden time and `MoneyError` gets no new variant (an exhaustive `match` in user code keeps compiling). The caller composes `fx_fresh` and `fx_convert`.

How the product is exact with `Int` only: for `k = 8 + from_places - to_places` (from -1 to 17) and `d = 10^k`, the magnitude `a` is `qa*d + ra` and `a*scaled/d = qa*scaled + ra*scaled/d`. The second term is built digit by digit over the decimal digits of `scaled`, most significant first, holding the exact quotient and remainder so far (each step is `t = 10*r + ra*digit`, below 1.9e18, `q = 10*q + t/d`, `r = t mod d`). The remainder is exact, so the half-way comparison of section 3 is exact; the only `Overflow` answers are a quotient that leaves the range and a places value out of range.

| row | call | exact value | Down | HalfUp | HalfEven |
| --- | --- | --- | --- | --- | --- |
| 1 | `m` 10000 USD to EUR, `scaled` 92345678 | 9234.5678 | 9234 | 9235 | 9235 |
| 2 | `m` 1000 JPY to USD, `scaled` 670000 | 670 | 670 | 670 | 670 |
| 3 | `m` 1234 USD to JPY, `scaled` 14950000000 | 1844.83 | 1844 | 1845 | 1845 |
| 4a | `m` 1 USD to JPY, `scaled` 5000000000 | 0.5 | 0 | 1 | 0 |
| 4b | `m` 3, same rate | 1.5 | 1 | 2 | 2 |
| 4c | `m` 5, same rate | 2.5 | 2 | 3 | 2 |
| 4d | `m` -3, same rate | -1.5 | -1 | -2 | -2 |
| 5 | `m` 3 USD to JPY, `scaled` 1666666667 | 0.5000000001 | 0 | 1 | 1 (a two-stage rounding gives 0) |

Rows 6 to 8 (range, faults, freshness) are in `money_378_fx_t.cm`: `m` 9223372036854775807 at `scaled` 100000000 between currencies of equal places is `Ok` 9223372036854775807 and at 100000001 is `Err(Overflow)`; `m` 92233720368547758 at `scaled` 10000000000 is `Ok` 9223372036854775800 and `...759` is `Err(Overflow)`; `m` 1 at the largest `scaled` is 92233720368 (`Down`) or 92233720369 (`HalfUp`); quote at 1000: now 1000 with `max_age` 0 and now 1060 with 60 are fresh, now 1061 with 60, now 999 and `max_age` -1 are not. The expected values were derived by hand from the rule, not copied from the library; the test also compares 150 seeded draws (three modes each, amounts to 30,000,000, `scaled` to 3,000,000,000, places 0 to 2) with an oracle written in the test.

## 8. The codec: Encode, Decode, Eq and Hash of Money (lane 378, B-1109)

`import std.moneycodec;` (it imports `std.data` and `std.money`; the impls are in a file of their own so that `import std.money;` alone does not load `std.data`) gives `Money`:

- `impl Encode for Money`: 16 fixed bytes, `minor` as 8 bytes big-endian two's complement (the bytes `Int` writes), then `ccy` as 8 bytes the same way. `Money { minor: 12345, ccy: 840 }` is `00 00 00 00 00 00 30 39 00 00 00 00 00 00 03 48`; `minor` -1 is eight `ff` bytes then the currency. The width is fixed, so `hk_new(n, 16)` can hold a `Money` as a key (`hk_put`, `hk_get`, `hk_has`, `hk_remove`); two amounts with the same `minor` and different `ccy` are two entries.
- `impl Decode for Money`: reads those 16 bytes at an offset, called as `T::decode(r, at)` for a `T` bounded by `Decode`. Like the `Int` impl it stops the program on a read past the end (it is for bytes this program wrote), and it can return the most negative `Int` (a hand-written byte string), which every function of the file then rejects with `Overflow`.
- `money_decode(r, at)` is the checked reader for bytes that come from outside: `Err(BadText)` when `at` is below 0 or fewer than 16 bytes are left (a malformed encoding; no new error variant; 16 bytes that end exactly at the length are `Ok`), `Err(Overflow)` for the most negative `Int` as the amount, else `Ok`.
- `impl Eq for Money {}` and `impl Hash for Money` (`hash_mix` of `minor` and `ccy`). There is no derive, so the four impls are written by hand.
- Decimal text is not decoded here. A JSON string field reads through `jd_*` and `money_parse(bytes_from_str(text), ccy)`, which uses the places of the currency (the last test of `money_378_codec_t.cm` reads `{"amount":"123.45","ccy":840}` into `Money { minor: 12345, ccy: 840 }`). A decoder that read text would have to guess the places.
- `FxRate` has no `Encode` yet.
