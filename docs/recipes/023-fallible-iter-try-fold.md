# Stop a fallible fold at the first error with try_fold

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: iter, try-fold, result, short-circuit, errors
Goal: fold over a vector whose per-element step can fail, and stop at the first failure
Guide: 6, 8
Wrong: examples/recipes/023-fallible-iter-try-fold.wrong.cm

## Program

`try_fold` takes the same accumulator shape as `fold`, but its lambda returns `Result[SumErr, Int]`. The `?` inside the lambda leaves the whole fold with that `Err`, so the elements after the failure are never visited.

Source: `examples/recipes/023-fallible-iter-try-fold.cm`
```
// Recipe 023: a fallible fold that stops at the first error, with `try_fold`.
// The `?` inside the `try_fold` lambda leaves the whole fold with the first `Err`.
import std.data;

enum SumErr { Negative(Int), TooBig(Int) }
impl Error for SumErr { code: "E_SUM", retryable: false, personal: false }

fn double_checked(x: Int): Result[SumErr, Int] {
    if x < 0 { Err(SumErr::Negative(x)) } else { Ok(x * 2) }
}

fn total_doubled(xs: borrow Vec[Int]): Result[SumErr, Int] {
    xs.iter().try_fold(0, (acc, x) => {
        let v = double_checked(x)?;
        let next = acc + v;
        if next > 20 { Err(SumErr::TooBig(next)) } else { Ok(next) }
    })
}

pub fn main() {
    match total_doubled([1, 2, 3]) {
        Ok(v) => print("ok", v),
        Err(e) => print("err", e),
    }
    match total_doubled([1, -4, 8]) {
        Ok(v) => print("ok", v),
        Err(e) => print("err", e),
    }
    match total_doubled(vec_new()) {
        Ok(v) => print("ok", v),
        Err(e) => print("err", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/023-fallible-iter-try-fold.expected`
```
ok 12
err SumErr::Negative(-4)
ok 0
```

## Why it is safe

- `total_doubled` returns `Result[SumErr, Int]`, so a failure is a value the caller matches, not a crash.
- The `?` inside the `try_fold` lambda is scoped to the lambda, so it does not need the enclosing function to be a `Result` function.
- `[1, -4, 8]` prints `SumErr::Negative(-4)`: the fold stopped at `-4` and never reached `8`.

## Wrong attempt

Using `?` in `main`, which does not return a `Result`, to unwrap the fold:

Wrong source: `examples/recipes/023-fallible-iter-try-fold.wrong.cm`
```
// Recipe 023: a fallible fold that stops at the first error, with `try_fold`.
// The `?` inside the `try_fold` lambda leaves the whole fold with the first `Err`.
import std.data;

enum SumErr { Negative(Int), TooBig(Int) }
impl Error for SumErr { code: "E_SUM", retryable: false, personal: false }

fn double_checked(x: Int): Result[SumErr, Int] {
    if x < 0 { Err(SumErr::Negative(x)) } else { Ok(x * 2) }
}

fn total_doubled(xs: borrow Vec[Int]): Result[SumErr, Int] {
    xs.iter().try_fold(0, (acc, x) => {
        let v = double_checked(x)?;
        let next = acc + v;
        if next > 20 { Err(SumErr::TooBig(next)) } else { Ok(next) }
    })
}

pub fn main() {
    print("ok", total_doubled([1, 2, 3])?);
    match total_doubled([1, -4, 8]) {
        Ok(v) => print("ok", v),
        Err(e) => print("err", e),
    }
    match total_doubled(vec_new()) {
        Ok(v) => print("ok", v),
        Err(e) => print("err", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/023-fallible-iter-try-fold.wrong.expected_err`
```
error[E0502]: `?` used in a function that does not return Result at line 21
```

## Fix

Match the `Result` in `main` instead of unwrapping it with `?`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -18,7 +18,10 @@
 }
 
 pub fn main() {
-    print("ok", total_doubled([1, 2, 3])?);
+    match total_doubled([1, 2, 3]) {
+        Ok(v) => print("ok", v),
+        Err(e) => print("err", e),
+    }
     match total_doubled([1, -4, 8]) {
         Ok(v) => print("ok", v),
         Err(e) => print("err", e),
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Vectors, generics and maps (`Vec[T]`, `std/data.cm`)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
