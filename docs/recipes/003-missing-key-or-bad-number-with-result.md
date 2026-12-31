# Report a missing key or a bad number with Result

Status: current
Area: recipes
Covers: examples/recipes, std/data.cm, tools/check_recipes.py

Tags: result, errors, parsing, settings
Goal: read a number from a settings text and report a missing key or a bad number as a value, not a crash
Guide: 6, 20
Wrong: examples/recipes/003-missing-key-or-bad-number-with-result.wrong.cm

## Program

`setting` looks for `key=` at the start of a line with `bd_find`, finds the end of the line with `bd_find_byte`, reads the number with `tx_parse_int` and answers `Err(ConfigError::Missing)` or `Err(ConfigError::BadNumber)`. `capacity` chains two settings with `?`, and `main` matches each result itself, because `?` is allowed only in a function that returns a `Result` and `main` returns nothing. The first text holds `max_workers=9` before `workers=4`, so the key search must skip a match inside another key.

Source: `examples/recipes/003-missing-key-or-bad-number-with-result.cm`
```
// Recipe 003: report a missing key or a bad number with Result. Settings are lines of `key=number` in a Bytes.
// `setting` answers the number of one key, or a ConfigError; `capacity` chains two settings with `?`;
// `main` returns nothing, so it cannot use `?`: it matches each Result and prints the outcome.
import std.data;

enum ConfigError { Missing, BadNumber }
impl Error for ConfigError { code: "E_CONFIG", retryable: false, personal: false }

// Where the value of the key starts, or -1. A key counts only at the start of a line, so `workers=` does not
// match inside `max_workers=`.
fn value_start(cfg: borrow Bytes, needle: borrow Bytes): Int {
    var from = 0;
    var found = -1;
    var searching = true;
    while searching {
        let p = bd_find(cfg, needle, from);
        if p < 0 {
            searching = false;
        } else if p == 0 || widen(bytes_get(cfg, p - 1)) == 10 {
            found = p + bytes_len(needle);
            searching = false;
        } else {
            from = p + 1;
        }
    }
    found
}

fn setting(cfg: borrow Bytes, key: Str): Result[ConfigError, Int] {
    let needle = bd_cat(bytes_from_str(key), bytes_from_str("="));
    let start = value_start(cfg, needle);
    if start < 0 {
        return Err(ConfigError::Missing);
    }
    var end = bd_find_byte(cfg, start, 10);
    if end < 0 {
        end = bytes_len(cfg);
    }
    match tx_parse_int(cfg, start, end - start) {
        Some(n) => Ok(n),
        None => Err(ConfigError::BadNumber),
    }
}

// Two settings in a row: the first failure leaves `capacity` at once and becomes its result.
fn capacity(cfg: borrow Bytes): Result[ConfigError, Int] {
    let workers = setting(cfg, "workers")?;
    let per_worker = setting(cfg, "per_worker")?;
    Ok(workers * per_worker)
}

pub fn main() {
    let good = bytes_from_str("max_workers=9\nworkers=4\nper_worker=3\n");
    match capacity(good) {
        Ok(n) => print("good capacity", n),
        Err(e) => print("good failed:", e),
    }
    let missing = bytes_from_str("workers=4\n");
    match capacity(missing) {
        Ok(n) => print("missing capacity", n),
        Err(e) => print("missing failed:", e),
    }
    let bad = bytes_from_str("workers=4\nper_worker=x3\n");
    match capacity(bad) {
        Ok(n) => print("bad number capacity", n),
        Err(e) => print("bad number failed:", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/003-missing-key-or-bad-number-with-result.expected`
```
good capacity 12
missing failed: ConfigError::Missing
bad number failed: ConfigError::BadNumber
```

## Why it is safe

- A failure is a value of a type: `ConfigError` has `impl Error`, `setting` and `capacity` return `Result[ConfigError, Int]`, and `?` leaves `capacity` with the first `Err`.
- `cfg` is a `borrow Bytes` in `value_start`, `setting` and `capacity`, so reading it leaves the owner in `main`; the needle buffer is made with `bd_cat` inside `setting` and is freed there.
- `var` marks every name that changes (`from`, `found`, `searching` and `end`); a `let` name is never assigned.

## Wrong attempt

Writing `?` in `main`, which returns nothing, to get the number out of the first result:

Wrong source: `examples/recipes/003-missing-key-or-bad-number-with-result.wrong.cm`
```
// Recipe 003: report a missing key or a bad number with Result. Settings are lines of `key=number` in a Bytes.
// `setting` answers the number of one key, or a ConfigError; `capacity` chains two settings with `?`;
// `main` returns nothing, so it cannot use `?`: it matches each Result and prints the outcome.
import std.data;

enum ConfigError { Missing, BadNumber }
impl Error for ConfigError { code: "E_CONFIG", retryable: false, personal: false }

// Where the value of the key starts, or -1. A key counts only at the start of a line, so `workers=` does not
// match inside `max_workers=`.
fn value_start(cfg: borrow Bytes, needle: borrow Bytes): Int {
    var from = 0;
    var found = -1;
    var searching = true;
    while searching {
        let p = bd_find(cfg, needle, from);
        if p < 0 {
            searching = false;
        } else if p == 0 || widen(bytes_get(cfg, p - 1)) == 10 {
            found = p + bytes_len(needle);
            searching = false;
        } else {
            from = p + 1;
        }
    }
    found
}

fn setting(cfg: borrow Bytes, key: Str): Result[ConfigError, Int] {
    let needle = bd_cat(bytes_from_str(key), bytes_from_str("="));
    let start = value_start(cfg, needle);
    if start < 0 {
        return Err(ConfigError::Missing);
    }
    var end = bd_find_byte(cfg, start, 10);
    if end < 0 {
        end = bytes_len(cfg);
    }
    match tx_parse_int(cfg, start, end - start) {
        Some(n) => Ok(n),
        None => Err(ConfigError::BadNumber),
    }
}

// Two settings in a row: the first failure leaves `capacity` at once and becomes its result.
fn capacity(cfg: borrow Bytes): Result[ConfigError, Int] {
    let workers = setting(cfg, "workers")?;
    let per_worker = setting(cfg, "per_worker")?;
    Ok(workers * per_worker)
}

pub fn main() {
    let good = bytes_from_str("max_workers=9\nworkers=4\nper_worker=3\n");
    let n = capacity(good)?;
    print("good capacity", n);
    let missing = bytes_from_str("workers=4\n");
    match capacity(missing) {
        Ok(n) => print("missing capacity", n),
        Err(e) => print("missing failed:", e),
    }
    let bad = bytes_from_str("workers=4\nper_worker=x3\n");
    match capacity(bad) {
        Ok(n) => print("bad number capacity", n),
        Err(e) => print("bad number failed:", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/003-missing-key-or-bad-number-with-result.wrong.expected_err`
```
error[E0502]: `?` used in a function that does not return Result at line 54
```

## Fix

Match the `Result` in `main` and print each outcome, so a failure becomes a line of output:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -51,8 +51,10 @@
 
 pub fn main() {
     let good = bytes_from_str("max_workers=9\nworkers=4\nper_worker=3\n");
-    let n = capacity(good)?;
-    print("good capacity", n);
+    match capacity(good) {
+        Ok(n) => print("good capacity", n),
+        Err(e) => print("good failed:", e),
+    }
     let missing = bytes_from_str("workers=4\n");
     match capacity(missing) {
         Ok(n) => print("missing capacity", n),
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Idioms and small answers](../spec/LANGUAGE_GUIDE.md) (guide section 20)
