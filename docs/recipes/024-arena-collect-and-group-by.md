# Collect into an arena and group into a map

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: arena, collect-in, group-by, map, iter
Goal: group values by a key and collect a filtered pipeline into a lexical arena
Guide: 7, 8
Wrong: examples/recipes/024-arena-collect-and-group-by.wrong.cm

## Program

`group_by` materialises a `Map[K, Vec[A]]` keyed by its lambda; `collect_in(a)` materialises a pipeline in the arena `a` instead of the heap. Both are consumers, so both end a pipeline.

Source: `examples/recipes/024-arena-collect-and-group-by.cm`
```
// Recipe 024: `group_by` into a `Map` and `collect_in(a)` inside a lexical `arena`.
// The arena-allocated `Vec` is read inside its block; only the `Int` total leaves it.
import std.data;

fn arena_total(): Int {
    arena a budget 256 {
        let doubled = (1..11).filter(x => x % 2 == 0).map(x => x * 2).collect_in(a);
        doubled[0] + doubled[4]
    }
}

pub fn main() {
    let words = ["ant", "bee", "ant", "cows", "bee", "bee"];
    let by_len = words.iter().group_by(w => len(w));
    let three = match by_len.get(3) { Some(vs) => vs.len(), None => 0 };
    let four = match by_len.get(4) { Some(vs) => vs.len(), None => 0 };
    print("three", three, "four", four, "total", arena_total());
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/024-arena-collect-and-group-by.expected`
```
three 5 four 1 total 24
```

## Why it is safe

- `arena a budget 256 { ... }` releases every allocation of the block at its end; `doubled` is read inside the block and only the `Int` total leaves it.
- The budget caps the arena, so a pipeline that grows past it fails at run time instead of growing without bound.
- `by_len` is a heap `Map`, so `main` can read `by_len.get(3)` after `arena_total` has returned.

## Wrong attempt

Binding the arena block's value to a `let` outside the block lets a value of the arena escape:

Wrong source: `examples/recipes/024-arena-collect-and-group-by.wrong.cm`
```
// Recipe 024: `group_by` into a `Map` and `collect_in(a)` inside a lexical `arena`.
// The arena-allocated `Vec` is read inside its block; only the `Int` total leaves it.
import std.data;

fn arena_total(): Int {
    let doubled = arena a budget 256 { (1..11).filter(x => x % 2 == 0).map(x => x * 2).collect_in(a) };
    doubled[0] + doubled[4]
}

pub fn main() {
    let words = ["ant", "bee", "ant", "cows", "bee", "bee"];
    let by_len = words.iter().group_by(w => len(w));
    let three = match by_len.get(3) { Some(vs) => vs.len(), None => 0 };
    let four = match by_len.get(4) { Some(vs) => vs.len(), None => 0 };
    print("three", three, "four", four, "total", arena_total());
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/024-arena-collect-and-group-by.wrong.expected_err`
```
error[E0202]: a value of arena `a` escapes its block at line 6
help: write the allocation inside the arena block, or allocate in the caller's block and pass the buffer as `var` (fill pattern)
```

## Fix

Keep the allocation and its uses inside the `arena` block and return the plain `Int`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -3,8 +3,10 @@
 import std.data;
 
 fn arena_total(): Int {
-    let doubled = arena a budget 256 { (1..11).filter(x => x % 2 == 0).map(x => x * 2).collect_in(a) };
-    doubled[0] + doubled[4]
+    arena a budget 256 {
+        let doubled = (1..11).filter(x => x % 2 == 0).map(x => x * 2).collect_in(a);
+        doubled[0] + doubled[4]
+    }
 }
 
 pub fn main() {
```

## See also

- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Vectors, generics and maps (`Vec[T]`, `std/data.cm`)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
