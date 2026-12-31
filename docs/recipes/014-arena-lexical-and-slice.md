# Allocate scratch bytes in an arena and read a slice safely

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: arena, slice, borrow, var, ownership
Goal: allocate a scratch buffer inside a lexical arena, read a zero-copy slice before mutating it, and return a plain scalar
Guide: 3, 7
Wrong: examples/recipes/014-arena-lexical-and-slice.wrong.cm

## Program

Open a bounded lexical `arena`, allocate `buf` inside it with `bytes_new_in(scratch, 8)`, and take a zero-copy `Slice` with `slice(buf, 0, 4)`. Read the slice with `sum_slice(head)` first, then mutate `buf` with `stamp_byte`, and return the scalar sum when the arena frees `buf` on exit.

Source: `examples/recipes/014-arena-lexical-and-slice.cm`
```
// Recipe 014: allocate a temporary buffer in a lexical `arena`, read a zero-copy `slice` view before mutating the
// buffer, then return a plain scalar out of the arena block.

fn sum_slice(s: Slice): Int {
    var total = 0;
    var i = 0;
    while i < bytes_len(s) {
        total = total + widen(bytes_get(s, i));
        i = i + 1;
    }
    total
}

fn stamp_byte(buf: var Bytes, idx: Int, v: Int) {
    bytes_put_be(buf, idx, 1, v);
}

fn run_frame(): Int {
    arena scratch budget 128 {
        var buf = bytes_new_in(scratch, 8);
        bytes_put_be(buf, 0, 4, 16909060);
        let head = slice(buf, 0, 4);
        let head_sum = sum_slice(head);
        stamp_byte(buf, 0, 99);
        head_sum + widen(bytes_get(buf, 0))
    }
}

pub fn main() {
    print("checksum", run_frame());
    print("done");
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/014-arena-lexical-and-slice.expected`
```
checksum 109
done
```

## Why it is safe

- `arena scratch budget 128` bounds temporary memory to 128 bytes and frees `buf` all at once when the block exits.
- `head` is a zero-copy `Slice` borrowing `buf`: `sum_slice(head)` finishes reading it before `stamp_byte(buf, ...)` mutates `buf`.
- `run_frame` returns a plain `Int`, so no arena-backed `Bytes` or `Slice` escapes the `arena` block.

## Wrong attempt

Calling `stamp_byte(buf, 0, 99)` before `sum_slice(head)` mutates the backing buffer while the `Slice` borrow `head` is still live:

Wrong source: `examples/recipes/014-arena-lexical-and-slice.wrong.cm`
```
// Recipe 014: allocate a temporary buffer in a lexical `arena`, read a zero-copy `slice` view before mutating the
// buffer, then return a plain scalar out of the arena block.

fn sum_slice(s: Slice): Int {
    var total = 0;
    var i = 0;
    while i < bytes_len(s) {
        total = total + widen(bytes_get(s, i));
        i = i + 1;
    }
    total
}

fn stamp_byte(buf: var Bytes, idx: Int, v: Int) {
    bytes_put_be(buf, idx, 1, v);
}

fn run_frame(): Int {
    arena scratch budget 128 {
        var buf = bytes_new_in(scratch, 8);
        bytes_put_be(buf, 0, 4, 16909060);
        let head = slice(buf, 0, 4);
        stamp_byte(buf, 0, 99);
        let head_sum = sum_slice(head);
        head_sum + widen(bytes_get(buf, 0))
    }
}

pub fn main() {
    print("checksum", run_frame());
    print("done");
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/014-arena-lexical-and-slice.wrong.expected_err`
```
error[E0118]: `buf` is changed by `stamp_byte` while the borrow `head` of it is in scope at line 23
```

## Fix

Read the slice before mutating the buffer so the `Slice` borrow ends before `stamp_byte` takes `var Bytes`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -20,8 +20,8 @@
         var buf = bytes_new_in(scratch, 8);
         bytes_put_be(buf, 0, 4, 16909060);
         let head = slice(buf, 0, 4);
+        let head_sum = sum_slice(head);
         stamp_byte(buf, 0, 99);
-        let head_sum = sum_slice(head);
         head_sum + widen(bytes_get(buf, 0))
     }
 }
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
