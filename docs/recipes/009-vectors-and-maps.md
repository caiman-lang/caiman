# Keep numbers in a vector and count them in a map

Status: current
Area: recipes
Covers: examples/recipes, std/data.cm, tools/check_recipes.py

Tags: vectors, maps, option, std-data
Goal: keep a list of numbers and a count per number with std/data.cm, and read a key that may be missing without a crash
Guide: 8
Wrong: examples/recipes/009-vectors-and-maps.wrong.cm

## Program

`std/data.cm` has no generic collections: a vector `vi_` and a map `mi_` are each one `Bytes` with a fixed capacity. Create them into a `var`, change them through `var` parameters and read them through `borrow`. `vi_push` answers `false` when the vector is full, and `mi_get` answers an `Option[Int]` that `match` takes apart (or `mi_get_or` replaces with a default).

Source: `examples/recipes/009-vectors-and-maps.cm`
```
// Recipe 009: a vector and a map from std/data.cm. Both have a fixed capacity: a push into a full vector answers
// false, and a key that is not in a map is a value (an `Option`), not a crash.
import std.data;

// Counts how often each number of `items` appears. `items` is only read; `counts` is changed in place.
fn tally(items: borrow Bytes, counts: var Bytes) {
    var i = 0;
    while i < vi_len(items) {
        discard mi_add(counts, vi_get(items, i), 1);
        i = i + 1;
    }
}

pub fn main() {
    var v = vi_new(4);
    discard vi_push(v, 30);
    discard vi_push(v, 10);
    discard vi_push(v, 20);
    discard vi_push(v, 10);
    print("fifth push", vi_push(v, 99), "len", vi_len(v), "sum", vi_sum(v));
    print("first", vi_get(v, 0), "last", vi_get(v, 3));

    var counts = mi_new(8);
    tally(v, counts);
    print("keys", mi_len(counts));
    let ten = mi_get_or(counts, 10, 0);
    print("ten seen", ten, "times");
    print("fifty seen", mi_get_or(counts, 50, 0), "times");
    match mi_get(counts, 20) {
        Some(n) => print("twenty seen", n),
        None => print("twenty never seen"),
    }
    match mi_get(counts, 50) {
        Some(n) => print("fifty seen", n),
        None => print("fifty never seen"),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/009-vectors-and-maps.expected`
```
fifth push false len 4 sum 70
first 30 last 10
keys 3
ten seen 2 times
fifty seen 0 times
twenty seen 1
fifty never seen
```

## Why it is safe

- `tally(items: borrow Bytes, counts: var Bytes)` reads the vector and changes only the map: the caller keeps both and no copy is made.
- The capacity is fixed when `vi_new(4)` and `mi_new(8)` run, so a full vector answers `false` (the fifth push is refused, nothing is overwritten) instead of growing.
- A key that is not in the map is a value: `mi_get_or` gives the default and `mi_get` gives `None`, which `match` forces the caller to handle.

## Wrong attempt

Reading a map into an `Int` forgets that the key may be missing, because `mi_get` answers an `Option[Int]`:

Wrong source: `examples/recipes/009-vectors-and-maps.wrong.cm`
```
// Recipe 009: a vector and a map from std/data.cm. Both have a fixed capacity: a push into a full vector answers
// false, and a key that is not in a map is a value (an `Option`), not a crash.
import std.data;

// Counts how often each number of `items` appears. `items` is only read; `counts` is changed in place.
fn tally(items: borrow Bytes, counts: var Bytes) {
    var i = 0;
    while i < vi_len(items) {
        discard mi_add(counts, vi_get(items, i), 1);
        i = i + 1;
    }
}

pub fn main() {
    var v = vi_new(4);
    discard vi_push(v, 30);
    discard vi_push(v, 10);
    discard vi_push(v, 20);
    discard vi_push(v, 10);
    print("fifth push", vi_push(v, 99), "len", vi_len(v), "sum", vi_sum(v));
    print("first", vi_get(v, 0), "last", vi_get(v, 3));

    var counts = mi_new(8);
    tally(v, counts);
    print("keys", mi_len(counts));
    let ten: Int = mi_get(counts, 10);
    print("ten seen", ten, "times");
    print("fifty seen", mi_get_or(counts, 50, 0), "times");
    match mi_get(counts, 20) {
        Some(n) => print("twenty seen", n),
        None => print("twenty never seen"),
    }
    match mi_get(counts, 50) {
        Some(n) => print("fifty seen", n),
        None => print("fifty never seen"),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/009-vectors-and-maps.wrong.expected_err`
```
error[E1401]: type mismatch: expected Int, found Option[Int] at line 26
help: give a value of type Int here, or change what it is used for
```

## Fix

Use `mi_get_or` with a default, or `match` on the `Option`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -23,7 +23,7 @@
     var counts = mi_new(8);
     tally(v, counts);
     print("keys", mi_len(counts));
-    let ten: Int = mi_get(counts, 10);
+    let ten = mi_get_or(counts, 10, 0);
     print("ten seen", ten, "times");
     print("fifty seen", mi_get_or(counts, 50, 0), "times");
     match mi_get(counts, 20) {
```

## See also

- [Vectors and maps (std/data.cm)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
