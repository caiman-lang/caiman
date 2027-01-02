# Add, split and round Money128 amounts with std.decimal

Status: current
Area: recipes
Covers: examples/recipes, std/decimal/decimal.cm, std/decimal/money128.cm, tools/check_recipes.py

Tags: decimal, money, rounding, allocation, result
Goal: keep money in a currency-tagged Decimal128, add and compare it, split it by weights without losing a cent, and round half to even
Guide: 2, 6, 17
Wrong: examples/recipes/034-banking-decimal128-and-money128-allocation.wrong.cm

## Program

Build `Money128` from minor units, add two USD amounts, show that USD plus EUR is a `DecimalError::CurrencyMismatch` value, split 100.00 by weights 3:2:1 with `money128_allocate_weights` and check that the parts sum to the total, then rescale 2.50 and 3.50 to whole units with half-even and half-up.

Source: `examples/recipes/034-banking-decimal128-and-money128-allocation.cm`
```
// Recipe 034: keep money in `Money128` (a `Decimal128` amount plus a currency code), add and compare it, split it
// by weights with the largest-remainder rule, and round half to even. A currency mismatch is a `DecimalError` value
// the program handles, and a `Float` is never accepted where a `Decimal128` or a `Money128` is expected.
import std.decimal.decimal;
import std.decimal.money128;

fn show(m: Money128): Str {
    money128_show(m) + " ccy " + int_str(money128_ccy(m))
}

fn run(): Result[DecimalError, Str] {
    let usd = money128_from_minor(10000, 840, 2)?;
    let fee = money128_from_minor(250, 840, 2)?;
    let total = money128_add(usd, fee)?;
    print("total", show(total), "cmp", money128_cmp(total, usd)?);

    // Two currencies: the sum is refused as a value, and the program decides what to do with it.
    let eur = money128_from_minor(10000, 978, 2)?;
    match money128_add(usd, eur) {
        Ok(m) => { print("added", show(m)); },
        Err(e) => { print("mismatch", e); },
    }

    // 100.00 split 3:2:1 is 50.00 + 33.33 + 16.67: the parts add up to the total, no cent lost or invented.
    let weights: Vec[Int] = [3, 2, 1];
    let parts = money128_allocate_weights(usd, weights, 2)?;
    var sum = money128_from_minor(0, 840, 2)?;
    var i = 0;
    while i < vec_len(parts) {
        print("part", show(parts[i]));
        sum = money128_add(sum, parts[i])?;
        i = i + 1;
    }
    print("parts sum to total", money128_eq(sum, usd)?);

    // Banker's rounding to whole units: 2.50 -> 2 and 3.50 -> 4, while half-up gives 3 and 4.
    let two = money128_from_minor(250, 840, 2)?;
    let three = money128_from_minor(350, 840, 2)?;
    print("half-even", show(money128_with_places(two, 0, DecRounding::HalfEven)?), show(money128_with_places(three, 0, DecRounding::HalfEven)?));
    print("half-up", show(money128_with_places(two, 0, DecRounding::HalfUp)?));

    // An amount that starts as text goes through the decimal parser first.
    let amount = dec128_parse_str("102.50")?;
    print("parsed", show(money128_new(amount, 840)?));
    Ok("done")
}

pub fn main() {
    match run() {
        Ok(s) => print(s),
        Err(e) => print("decimal error", e),
    }
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/034-banking-decimal128-and-money128-allocation.expected`
```
total 102.50 ccy 840 cmp 1
mismatch DecimalError::CurrencyMismatch
part 50.00 ccy 840
part 33.33 ccy 840
part 16.67 ccy 840
parts sum to total true
half-even 2 ccy 840 4 ccy 840
half-up 3 ccy 840
parsed 102.50 ccy 840
done
```

## Why it is safe

- `Money128` and `Decimal128` are opaque outside `std/decimal`: amounts are built by `money128_from_minor` or `dec128_parse_str` and read by `money128_show`, never by a literal.
- A currency mismatch is a `DecimalError` value, so `run` returns `Result[DecimalError, Str]` and `?` propagates it instead of trapping.
- `money128_allocate_weights` distributes the leftover units by largest remainder, so the parts add up to the total exactly.
- `DecRounding::HalfEven` rounds a tie to the even neighbour, which is what keeps a ledger from drifting in one direction.

## Wrong attempt

Passing a `Float` literal where the amount is expected is rejected: `money128_new` takes a `Decimal128`.

Wrong source: `examples/recipes/034-banking-decimal128-and-money128-allocation.wrong.cm`
```
// Recipe 034: keep money in `Money128` (a `Decimal128` amount plus a currency code), add and compare it, split it
// by weights with the largest-remainder rule, and round half to even. A currency mismatch is a `DecimalError` value
// the program handles, and a `Float` is never accepted where a `Decimal128` or a `Money128` is expected.
import std.decimal.decimal;
import std.decimal.money128;

fn show(m: Money128): Str {
    money128_show(m) + " ccy " + int_str(money128_ccy(m))
}

fn run(): Result[DecimalError, Str] {
    let usd = money128_from_minor(10000, 840, 2)?;
    let fee = money128_from_minor(250, 840, 2)?;
    let total = money128_add(usd, fee)?;
    print("total", show(total), "cmp", money128_cmp(total, usd)?);

    // Two currencies: the sum is refused as a value, and the program decides what to do with it.
    let eur = money128_from_minor(10000, 978, 2)?;
    match money128_add(usd, eur) {
        Ok(m) => { print("added", show(m)); },
        Err(e) => { print("mismatch", e); },
    }

    // 100.00 split 3:2:1 is 50.00 + 33.33 + 16.67: the parts add up to the total, no cent lost or invented.
    let weights: Vec[Int] = [3, 2, 1];
    let parts = money128_allocate_weights(usd, weights, 2)?;
    var sum = money128_from_minor(0, 840, 2)?;
    var i = 0;
    while i < vec_len(parts) {
        print("part", show(parts[i]));
        sum = money128_add(sum, parts[i])?;
        i = i + 1;
    }
    print("parts sum to total", money128_eq(sum, usd)?);

    // Banker's rounding to whole units: 2.50 -> 2 and 3.50 -> 4, while half-up gives 3 and 4.
    let two = money128_from_minor(250, 840, 2)?;
    let three = money128_from_minor(350, 840, 2)?;
    print("half-even", show(money128_with_places(two, 0, DecRounding::HalfEven)?), show(money128_with_places(three, 0, DecRounding::HalfEven)?));
    print("half-up", show(money128_with_places(two, 0, DecRounding::HalfUp)?));

    // An amount that starts as text goes through the decimal parser first.
    let amount = 102.50;
    print("parsed", show(money128_new(amount, 840)?));
    Ok("done")
}

pub fn main() {
    match run() {
        Ok(s) => print(s),
        Err(e) => print("decimal error", e),
    }
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/034-banking-decimal128-and-money128-allocation.wrong.expected_err`
```
error[E1401]: type mismatch: expected Decimal128, found Float at line 44
help: give a value of type Decimal128 here, or change what it is used for
```

## Fix

Parse the text into a `Decimal128` with `dec128_parse_str` and pass that.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -40,7 +40,7 @@
     print("half-up", show(money128_with_places(two, 0, DecRounding::HalfUp)?));
 
     // An amount that starts as text goes through the decimal parser first.
-    let amount = 102.50;
+    let amount = dec128_parse_str("102.50")?;
     print("parsed", show(money128_new(amount, 840)?));
     Ok("done")
 }
```

## See also

- [Types, numbers and widths](../spec/LANGUAGE_GUIDE.md) (guide section 2)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
