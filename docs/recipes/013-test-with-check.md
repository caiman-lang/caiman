# Test a function with check and an examples table

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: testing, check, examples, test
Goal: test a small function in the same file with `check` lines and an `examples` table, and run the tests on both engines
Guide: 16
Mode: test
Wrong: examples/recipes/013-test-with-check.wrong.cm

## Program

A `test "name" { ... }` block holds `check` lines: each is a `Bool` expression (or an `is` pattern test such as `size(double(7)) is Large`) that records a failure and keeps going. An `examples double { 21 => 42; }` table under the function is one more test per row and also documents the function. The file has no `main`: test items exist only under `caiman-proto test`.

Source: `examples/recipes/013-test-with-check.cm`
```
// Recipe 013: test a function with `check` and `examples`. Test items sit in the same file as the function and exist
// only under `caiman-proto test`: a normal run ignores them, so this file has no `main`.
enum Size { Small, Large }

fn double(n: Int): Int {
    n * 2
}

fn size(n: Int): Size {
    if n > 10 { Size::Large } else { Size::Small }
}

test "double" {
    check double(3) == 6;
    check double(0) == 0;
    check size(double(7)) is Large;
}

examples double {
    21 => 42;
}
```

Run with `caiman-proto test examples/recipes/013-test-with-check.cm` (it runs the interpreter and C itself), it prints one result line, with the seconds at its end masked as `<time>`:

Output: `examples/recipes/013-test-with-check.expected`
```
test result: ok. 2 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 2 units, engines interp+c (cc -O0), <time>
```

## Why it is safe

- Test items are parsed always and run only under `caiman-proto test`; a normal build ignores them, so tests add nothing to the program.
- `check` never changes the function under test: `double` and `size` are pure functions that take and return plain `Int` and enum values.
- The `0 engine diffs` figure says the interpreter and the C build agreed on every unit.

## Wrong attempt

There is no `assert` function: a check is written with the keyword `check`, and a test that calls `assert` does not compile:

Wrong source: `examples/recipes/013-test-with-check.wrong.cm`
```
// Recipe 013: test a function with `check` and `examples`. Test items sit in the same file as the function and exist
// only under `caiman-proto test`: a normal run ignores them, so this file has no `main`.
enum Size { Small, Large }

fn double(n: Int): Int {
    n * 2
}

fn size(n: Int): Size {
    if n > 10 { Size::Large } else { Size::Small }
}

test "double" {
    assert(double(3) == 6);
    check double(0) == 0;
    check size(double(7)) is Large;
}

examples double {
    21 => 42;
}
```

The runner prints the compiler's error once for every unit of the file, because the whole file does not compile, and ends with a `test result: FAILED` line:

Message: `examples/recipes/013-test-with-check.wrong.expected_err`
```
FAIL <root>/examples/recipes/013-test-with-check.wrong.cm:13  double
    error[E1402]: unknown function `assert` (R-TYP-2) at line 14
help: check the spelling, or define the function with `fn`
  replay: caiman test <root>/examples/recipes/013-test-with-check.wrong.cm:13
FAIL <root>/examples/recipes/013-test-with-check.wrong.cm:20  double examples
    21 => 42
    error[E1402]: unknown function `assert` (R-TYP-2) at line 14
help: check the spelling, or define the function with `fn`
  replay: caiman test <root>/examples/recipes/013-test-with-check.wrong.cm:20
test result: FAILED. 0 passed; 0 failed; 0 todo; 2 errors; 0 engine diffs; 2 units, engines interp+c (cc -O0), <time>
```

## Fix

Write `check` instead of calling `assert`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -11,7 +11,7 @@
 }
 
 test "double" {
-    assert(double(3) == 6);
+    check double(3) == 6;
     check double(0) == 0;
     check size(double(7)) is Large;
 }
```

## See also

- [Testing](../spec/LANGUAGE_GUIDE.md) (guide section 16)
