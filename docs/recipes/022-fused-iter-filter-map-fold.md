# Filter, map and fold an Iter in one fused pass

Status: current
Area: recipes
Covers: examples/recipes, std/iter.cm, tools/check_recipes.py

Tags: iter, fusion, vec, fold, pipeline
Goal: sum the squares of the even numbers of a vector in one fused iterator pipeline
Guide: 7, 8
Wrong: examples/recipes/022-fused-iter-filter-map-fold.wrong.cm

## Program

Build the pipeline with method syntax on `Iter`: `xs.iter()` opens the source, `.filter(...)` and `.map(...)` are lazy stages, and `.fold(0, ...)` is the consumer. The three stages fuse into one loop, so no intermediate `Vec` is allocated.

Source: `examples/recipes/022-fused-iter-filter-map-fold.cm`
```
// Recipe 022: one fused `Iter` pipeline, `.filter(...).map(...).fold(...)`, over a `Vec[Int]`.
// The three stages fuse into a single loop with no intermediate `Vec`.
import std.data;
import std.iter;

fn total_even_squares(xs: borrow Vec[Int]): Int {
    xs.iter().filter(x => x % 2 == 0).map(x => x * x).fold(0, (acc, x) => acc + x)
}

pub fn main() {
    let xs = [1, 2, 3, 4, 5, 6];
    let empty: Vec[Int] = vec_new();
    print("six", total_even_squares(xs));
    print("empty", total_even_squares(empty));
    print("odd", total_even_squares([7]));
    print("even", total_even_squares([8]));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/022-fused-iter-filter-map-fold.expected`
```
six 56
empty 0
odd 0
even 64
```

## Why it is safe

- `total_even_squares` takes `xs: borrow Vec[Int]`, so the caller keeps the vector and the pipeline only reads it.
- The stages are lazy: nothing runs until `.fold(...)` consumes the pipeline, and a pipeline that is never consumed is rejected with `E1417`.
- `.fold(0, (acc, x) => acc + x)` starts from an owned `Int`, so the accumulator never borrows from the source.

## Wrong attempt

Binding the pipeline to a `let` and never consuming it leaves a lazy `Iter` with no consumer:

Wrong source: `examples/recipes/022-fused-iter-filter-map-fold.wrong.cm`
```
// Recipe 022: one fused `Iter` pipeline, `.filter(...).map(...).fold(...)`, over a `Vec[Int]`.
// The three stages fuse into a single loop with no intermediate `Vec`.
import std.data;
import std.iter;

fn total_even_squares(xs: borrow Vec[Int]): Int {
    let pending = xs.iter().filter(x => x % 2 == 0).map(x => x * x);
    0
}

pub fn main() {
    let xs = [1, 2, 3, 4, 5, 6];
    let empty: Vec[Int] = vec_new();
    print("six", total_even_squares(xs));
    print("empty", total_even_squares(empty));
    print("odd", total_even_squares([7]));
    print("even", total_even_squares([8]));
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/022-fused-iter-filter-map-fold.wrong.expected_err`
```
error[E1417]: iterator pipeline is never consumed (add .to_vec(), .collect_in(a), .fold(...), or a for loop) at line 7
```

## Fix

Consume the pipeline with `.fold(0, ...)` instead of binding it:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -4,8 +4,7 @@
 import std.iter;
 
 fn total_even_squares(xs: borrow Vec[Int]): Int {
-    let pending = xs.iter().filter(x => x % 2 == 0).map(x => x * x);
-    0
+    xs.iter().filter(x => x % 2 == 0).map(x => x * x).fold(0, (acc, x) => acc + x)
 }
 
 pub fn main() {
```

## See also

- [Vectors, generics and maps (`Vec[T]`, `std/data.cm`)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
