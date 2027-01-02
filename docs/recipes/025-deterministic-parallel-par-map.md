# Map and reduce in parallel with a deterministic result

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: par, parallel, map, reduce, deterministic
Goal: map a large vector in parallel and reduce it to one number that does not depend on the thread count
Guide: 8, 9, 10
Wrong: examples/recipes/025-deterministic-parallel-par-map.wrong.cm

## Program

`par_map` splits `xs` into chunks, maps each chunk on its own riverflow and writes the results back at the input index, so the output order is the input order. `par_reduce` then folds the mapped vector to one `Option[Int]`.

Source: `examples/recipes/025-deterministic-parallel-par-map.cm`
```
// Recipe 025: deterministic data-parallel `par_map` and `par_reduce` from `std/par`.
// `par_map` keeps the input order, so the reduced total and the printed indices never depend on the thread count.
import std.data;
import std.par.par;

fn make_seq(n: Int): Vec[Int] {
    var xs: Vec[Int] = vec_new();
    var i = 0;
    while i < n {
        vec_push(xs, (i % 17) + 1);
        i = i + 1;
    }
    xs
}

pub fn main() with Spawn, Suspend {
    let xs = make_seq(2500);
    let ys = par_map(xs, x => x * x);
    let total = match par_reduce(ys, (a, b) => a + b) { Some(v) => v, None => 0 };
    print("len", vec_len(ys), "first", ys[0], "second", ys[1], "last", ys[2499], "total", total);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/025-deterministic-parallel-par-map.expected`
```
len 2500 first 1 second 4 last 1 total 262396
```

## Why it is safe

- `par_map` requires `A: Send` and `B: Send`, so the callback cannot capture a value that is unsafe to share across riverflows.
- The callback is pure (`x => x * x`); an impure one is rejected with `E0301`.
- The printed total comes from `par_reduce` over `Int`, and `Int` addition is associative, so it is the same for 1, 2, 4 or 8 threads.

## Wrong attempt

Capturing a `dyn Shape` in the `par_map` callback makes the callback non-`Send`:

Wrong source: `examples/recipes/025-deterministic-parallel-par-map.wrong.cm`
```
// Recipe 025: deterministic data-parallel `par_map` and `par_reduce` from `std/par`.
// `par_map` keeps the input order, so the reduced total and the printed indices never depend on the thread count.
import std.data;
import std.par.par;

sealed trait Shape { fn area(borrow self): Int; }
struct Boxed { side: Int }
impl Shape for Boxed { fn area(borrow self): Int { self.side } }

fn make_seq(n: Int): Vec[Int] {
    var xs: Vec[Int] = vec_new();
    var i = 0;
    while i < n {
        vec_push(xs, (i % 17) + 1);
        i = i + 1;
    }
    xs
}

pub fn main() with Spawn, Suspend {
    let xs = make_seq(2500);
    let d: dyn Shape = Boxed { side: 5 };
    let ys = par_map(xs, x => x * x + d.area());
    let total = match par_reduce(ys, (a, b) => a + b) { Some(v) => v, None => 0 };
    print("len", vec_len(ys), "first", ys[0], "second", ys[1], "last", ys[2499], "total", total);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/025-deterministic-parallel-par-map.wrong.expected_err`
```
error[E0403]: fn(Int): Int is not Send, so it cannot be passed to `par_map`: a `dyn Shape`, and a trait has no Send bound in v1 at line 23
```

## Fix

Map with a pure function over `Send` data and drop the `dyn Shape` capture:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -2,10 +2,6 @@
 // `par_map` keeps the input order, so the reduced total and the printed indices never depend on the thread count.
 import std.data;
 import std.par.par;
-
-sealed trait Shape { fn area(borrow self): Int; }
-struct Boxed { side: Int }
-impl Shape for Boxed { fn area(borrow self): Int { self.side } }
 
 fn make_seq(n: Int): Vec[Int] {
     var xs: Vec[Int] = vec_new();
@@ -19,8 +15,7 @@
 
 pub fn main() with Spawn, Suspend {
     let xs = make_seq(2500);
-    let d: dyn Shape = Boxed { side: 5 };
-    let ys = par_map(xs, x => x * x + d.area());
+    let ys = par_map(xs, x => x * x);
     let total = match par_reduce(ys, (a, b) => a + b) { Some(v) => v, None => 0 };
     print("len", vec_len(ys), "first", ys[0], "second", ys[1], "last", ys[2499], "total", total);
 }
```

## See also

- [Vectors, generics and maps (`Vec[T]`, `std/data.cm`)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
