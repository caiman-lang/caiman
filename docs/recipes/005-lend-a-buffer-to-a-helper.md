# Lend a buffer to a helper

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: ownership, borrow, var, bytes
Goal: give one buffer to helpers that read it, change it in place and take it, and know which of them lets you keep using it
Guide: 7
Wrong: examples/recipes/005-lend-a-buffer-to-a-helper.wrong.cm

## Program

One buffer goes to three helpers in turn: `count_spaces` only reads it (`borrow`), `upper_first` changes it in place (`var`) and `consume` takes it (a plain parameter), so it comes last.

Source: `examples/recipes/005-lend-a-buffer-to-a-helper.cm`
```
// Recipe 005: lend a buffer to a helper. One buffer goes to three helpers, one for each parameter mode: `borrow`
// reads it and the caller keeps it, `var` changes the caller's buffer in place, and a plain parameter takes it away.
fn count_spaces(b: borrow Bytes): Int {
    var n = 0;
    var i = 0;
    while i < bytes_len(b) {
        if bytes_get(b, i) == 32 {
            n = n + 1;
        }
        i = i + 1;
    }
    n
}

// Changes the first byte in place when it is a lower case letter. `bytes_put_be` takes an Int and writes its low byte.
fn upper_first(b: var Bytes) {
    if bytes_len(b) > 0 {
        let c = widen(bytes_get(b, 0));
        if c >= 97 && c <= 122 {
            bytes_put_be(b, 0, 1, c - 32);
        }
    }
}

// Takes ownership: the buffer is freed when `consume` ends, so the caller cannot use it after the call.
fn consume(b: Bytes): Int {
    raw_line(b);
    bytes_len(b)
}

pub fn main() {
    var text = bytes_from_str("hello big world");
    print("spaces", count_spaces(text));
    upper_first(text);
    raw_line(text);
    print("length", consume(text));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/005-lend-a-buffer-to-a-helper.expected`
```
spaces 2
Hello big world
Hello big world
length 15
```

## Why it is safe

- `borrow Bytes` reads only: the caller keeps the buffer, so `main` still uses `text` after `count_spaces`.
- `var Bytes` changes the caller's own buffer in place, and the caller passes a bare `var` binding (`text` is a `var`).
- A plain `Bytes` parameter takes ownership and frees the buffer when it ends, so `main` gives `text` away only in its last call.
- The buffer has one owner at a time and no effect is needed: nothing here touches a disk, a channel or a clock.

## Wrong attempt

Writing `count_spaces(b: Bytes)` without `borrow` makes the helper take the buffer, so every later use of `text` in `main` is a use after the move:

Wrong source: `examples/recipes/005-lend-a-buffer-to-a-helper.wrong.cm`
```
// Recipe 005: lend a buffer to a helper. One buffer goes to three helpers, one for each parameter mode: `borrow`
// reads it and the caller keeps it, `var` changes the caller's buffer in place, and a plain parameter takes it away.
fn count_spaces(b: Bytes): Int {
    var n = 0;
    var i = 0;
    while i < bytes_len(b) {
        if bytes_get(b, i) == 32 {
            n = n + 1;
        }
        i = i + 1;
    }
    n
}

// Changes the first byte in place when it is a lower case letter. `bytes_put_be` takes an Int and writes its low byte.
fn upper_first(b: var Bytes) {
    if bytes_len(b) > 0 {
        let c = widen(bytes_get(b, 0));
        if c >= 97 && c <= 122 {
            bytes_put_be(b, 0, 1, c - 32);
        }
    }
}

// Takes ownership: the buffer is freed when `consume` ends, so the caller cannot use it after the call.
fn consume(b: Bytes): Int {
    raw_line(b);
    bytes_len(b)
}

pub fn main() {
    var text = bytes_from_str("hello big world");
    print("spaces", count_spaces(text));
    upper_first(text);
    raw_line(text);
    print("length", consume(text));
}
```

The compiler stops with the same message on both engines (one line for each later use, with the same help):

Message: `examples/recipes/005-lend-a-buffer-to-a-helper.wrong.expected_err`
```
error[E0102]: `text` is used after it was moved to a helper (moved at line 33) at line 34
help: declare the parameter as borrow
error[E0102]: `text` is used after it was moved to a helper (moved at line 33) at line 35
help: declare the parameter as borrow
error[E0102]: `text` is used after it was moved to a helper (moved at line 33) at line 36
help: declare the parameter as borrow
```

## Fix

Declare the reading parameter as `borrow Bytes`, as the help line says, so the caller keeps the buffer:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -1,6 +1,6 @@
 // Recipe 005: lend a buffer to a helper. One buffer goes to three helpers, one for each parameter mode: `borrow`
 // reads it and the caller keeps it, `var` changes the caller's buffer in place, and a plain parameter takes it away.
-fn count_spaces(b: Bytes): Int {
+fn count_spaces(b: borrow Bytes): Int {
     var n = 0;
     var i = 0;
     while i < bytes_len(b) {
```

## See also

- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
