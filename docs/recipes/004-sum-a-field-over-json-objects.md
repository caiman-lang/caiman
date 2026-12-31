# Sum a field over JSON objects

Status: current
Area: recipes
Covers: examples/recipes, std/json.cm, std/data.cm, tools/check_recipes.py

Tags: json, sum, option, var
Goal: add up one integer field over the objects of a JSON array, skipping an object that lacks it or holds something else
Guide: 13, 5
Wrong: examples/recipes/004-sum-a-field-over-json-objects.wrong.cm

## Program

The document is a `Str` literal, with each quote inside it written `\"`, turned into `Bytes` with `bytes_from_str`. The reader in `std/json.cm` answers with positions in that buffer: `js_arr_item` gives the position of an element, `js_obj_get` the position of a key's value (or -1), and `js_int_at` reads an integer there (or `None`).

Source: `examples/recipes/004-sum-a-field-over-json-objects.cm`
```
// Recipe 004: sum a field over JSON objects. The document is a Str literal (a quote inside is written `\"`), turned
// into Bytes. The reader works on positions in the buffer, so no tree is built; an object that lacks the key or holds
// a value that is not an integer is skipped and counted.
import std.json;
import std.data;

// The integer stored under `key` in the object at `obj`, or None when the key is absent or the value is no integer.
fn field(doc: borrow Bytes, obj: Int, key: Str): Option[Int] {
    let p = js_obj_get(doc, obj, bytes_from_str(key));
    if p < 0 { opt_none() } else { js_int_at(doc, p) }
}

// Adds the field `key` of every object of the array at the root. `doc` is only read.
fn sum_field(doc: borrow Bytes, key: Str): Int {
    let root = js_skip_ws(doc, 0);
    let n = js_arr_len(doc, root);
    var total = 0;
    var i = 0;
    while i < n {
        let o = js_arr_item(doc, root, i);
        total = total + opt_or(field(doc, o, key), 0);
        i = i + 1;
    }
    total
}

// How many objects `sum_field` skips for the same key.
fn count_skipped(doc: borrow Bytes, key: Str): Int {
    let root = js_skip_ws(doc, 0);
    let n = js_arr_len(doc, root);
    var skipped = 0;
    var i = 0;
    while i < n {
        let o = js_arr_item(doc, root, i);
        if !opt_is_some(field(doc, o, key)) {
            skipped = skipped + 1;
        }
        i = i + 1;
    }
    skipped
}

pub fn main() {
    let text = "[{\"item\":\"pears\",\"qty\":12},{\"item\":\"figs\"},{\"item\":\"plums\",\"qty\":\"many\"},{\"item\":\"kiwis\",\"qty\":30}]";
    let doc = bytes_from_str(text);
    print("valid json", js_valid(doc));
    print("sum", sum_field(doc, "qty"));
    print("skipped", count_skipped(doc, "qty"));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/004-sum-a-field-over-json-objects.expected`
```
valid json true
sum 42
skipped 2
```

## Why it is safe

- `sum_field` and `count_skipped` take `doc: borrow Bytes`: they only read the buffer, so `main` still owns it.
- A position is an `Int` into the buffer and no tree is built; an absent key is -1 and a value that is no integer is `None`, both handled before any use.
- The running total is a `var` in a loop, changed only with `total = total + ...`; the `Option[Int]` is opened with `opt_or`, so no `None` reaches the addition.
- The program has no effect to declare: it reads no file and prints only from `main`.

## Wrong attempt

Writing the accumulator with `let` makes `total` a fixed name, and the loop assigns to it:

Wrong source: `examples/recipes/004-sum-a-field-over-json-objects.wrong.cm`
```
// Recipe 004: sum a field over JSON objects. The document is a Str literal (a quote inside is written `\"`), turned
// into Bytes. The reader works on positions in the buffer, so no tree is built; an object that lacks the key or holds
// a value that is not an integer is skipped and counted.
import std.json;
import std.data;

// The integer stored under `key` in the object at `obj`, or None when the key is absent or the value is no integer.
fn field(doc: borrow Bytes, obj: Int, key: Str): Option[Int] {
    let p = js_obj_get(doc, obj, bytes_from_str(key));
    if p < 0 { opt_none() } else { js_int_at(doc, p) }
}

// Adds the field `key` of every object of the array at the root. `doc` is only read.
fn sum_field(doc: borrow Bytes, key: Str): Int {
    let root = js_skip_ws(doc, 0);
    let n = js_arr_len(doc, root);
    let total = 0;
    var i = 0;
    while i < n {
        let o = js_arr_item(doc, root, i);
        total = total + opt_or(field(doc, o, key), 0);
        i = i + 1;
    }
    total
}

// How many objects `sum_field` skips for the same key.
fn count_skipped(doc: borrow Bytes, key: Str): Int {
    let root = js_skip_ws(doc, 0);
    let n = js_arr_len(doc, root);
    var skipped = 0;
    var i = 0;
    while i < n {
        let o = js_arr_item(doc, root, i);
        if !opt_is_some(field(doc, o, key)) {
            skipped = skipped + 1;
        }
        i = i + 1;
    }
    skipped
}

pub fn main() {
    let text = "[{\"item\":\"pears\",\"qty\":12},{\"item\":\"figs\"},{\"item\":\"plums\",\"qty\":\"many\"},{\"item\":\"kiwis\",\"qty\":30}]";
    let doc = bytes_from_str(text);
    print("valid json", js_valid(doc));
    print("sum", sum_field(doc, "qty"));
    print("skipped", count_skipped(doc, "qty"));
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/004-sum-a-field-over-json-objects.wrong.expected_err`
```
error[E0112]: `total` is a let or a parameter, not a var; only a `var` may be assigned at line 21
help: make `total` with `var` instead of `let` where it is first written
```

## Fix

Declare the accumulator with `var`, as the message says:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -14,7 +14,7 @@
 fn sum_field(doc: borrow Bytes, key: Str): Int {
     let root = js_skip_ws(doc, 0);
     let n = js_arr_len(doc, root);
-    let total = 0;
+    var total = 0;
     var i = 0;
     while i < n {
         let o = js_arr_item(doc, root, i);
```

## See also

- [JSON (std/json.cm)](../spec/LANGUAGE_GUIDE.md) (guide section 13)
- [Control flow](../spec/LANGUAGE_GUIDE.md) (guide section 5)
