# Guard retry with idempotent functions

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: idempotent, retry, result, effects
Goal: declare a retry-safe operation with `idempotent fn` so `retry(...)` accepts it and rejects non-idempotent helpers
Guide: 6, 9, 17
Wrong: examples/recipes/019-idempotent-and-safe-retry.wrong.cm

## Program

Mark both `build_payload` and `step` with `idempotent fn` so `retry(step)` is proven safe to repeat if `step` returns a retryable `OpsErr`.

Source: `examples/recipes/019-idempotent-and-safe-retry.cm`
```
// Recipe 019: mark retry-safe helpers `idempotent fn` so `retry(...)` accepts the operation and the compiler rejects
// any non-idempotent helper called inside it.
enum OpsErr { Timeout }
impl Error for OpsErr { code: "E_OPS", retryable: true, personal: false }

idempotent fn build_payload(): Int {
    42
}

idempotent fn step(): Result[OpsErr, Int] {
    Ok(build_payload())
}

pub fn main() {
    match retry(step) {
        Ok(v) => print("retried", v),
        Err(e) => print("failed", e),
    }
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/019-idempotent-and-safe-retry.expected`
```
retried 42
```

## Why it is safe

- `idempotent fn` promises that repeating `step` produces no duplicate external side effect, which `retry(step)` requires.
- Every callee inside an `idempotent fn` must itself be marked `idempotent`, enforced transitively at compile time.
- `OpsErr` implements `Error` with `retryable: true`, and `main` matches the `Result[OpsErr, Int]` returned by `retry(step)`.

## Wrong attempt

Calling a plain `fn build_payload()` without `idempotent` inside `idempotent fn step()` is rejected at compile time:

Wrong source: `examples/recipes/019-idempotent-and-safe-retry.wrong.cm`
```
// Recipe 019: mark retry-safe helpers `idempotent fn` so `retry(...)` accepts the operation and the compiler rejects
// any non-idempotent helper called inside it.
enum OpsErr { Timeout }
impl Error for OpsErr { code: "E_OPS", retryable: true, personal: false }

fn build_payload(): Int {
    42
}

idempotent fn step(): Result[OpsErr, Int] {
    Ok(build_payload())
}

pub fn main() {
    match retry(step) {
        Ok(v) => print("retried", v),
        Err(e) => print("failed", e),
    }
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/019-idempotent-and-safe-retry.wrong.expected_err`
```
error[E0408]: idempotent fn `step` calls `build_payload`, which is not idempotent at line 11
```

## Fix

Mark `build_payload` as `idempotent fn` so `step` only calls idempotent helpers:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -3,7 +3,7 @@
 enum OpsErr { Timeout }
 impl Error for OpsErr { code: "E_OPS", retryable: true, personal: false }
 
-fn build_payload(): Int {
+idempotent fn build_payload(): Int {
     42
 }
 
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
