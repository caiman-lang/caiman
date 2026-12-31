# Read fields from JSON text and write a JSON object

Status: current
Area: recipes
Covers: examples/recipes, std/json.cm, std/io.cm, tools/check_recipes.py

Tags: json, bytes, std-json
Goal: check a JSON document, read a string field and an array length from it, and write a new JSON object
Guide: 13, 3
Wrong: examples/recipes/011-json-read-and-write.wrong.cm

## Program

The document is a `Str` literal (a quote inside it is written `\"`), turned into `Bytes` with `bytes_from_str`. The readers of `std/json.cm` take the document as a `borrow Bytes` and a position and build no tree: `js_skip_ws(doc, 0)` is the root, `js_obj_get` finds a member by its `Bytes` key and answers its position (`-1` when absent), and `js_str_get` and `js_arr_len` read the value there. The writers append to a `var Bytes` and insert the commas themselves.

Source: `examples/recipes/011-json-read-and-write.cm`
```
// Recipe 011: read a few values out of a JSON document and write a small JSON object. std/json.cm readers are pure
// functions of a `borrow Bytes` and a position in it; the writers append to a `var Bytes`.
import std.json;
import std.io;

pub fn main() {
    let doc = bytes_from_str("{\"name\":\"ada\",\"langs\":[\"c\",\"rust\",\"caiman\"]}");
    print("valid", js_valid(doc));
    let root = js_skip_ws(doc, 0);
    let name_pos = js_obj_get(doc, root, bytes_from_str("name"));
    let name = js_str_get(doc, name_pos);
    var line = io_w_new(32);
    io_w_text(line, "name: ");
    io_w_bytes(line, name);
    raw_line(line);
    let langs = js_obj_get(doc, root, bytes_from_str("langs"));
    let count = js_arr_len(doc, langs);
    print("langs", count);

    var out = io_w_new(64);
    js_w_open_obj(out);
    js_w_member_str(out, bytes_from_str("owner"), name);
    js_w_member_int(out, bytes_from_str("count"), count);
    js_w_close_obj(out);
    raw_line(out);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/011-json-read-and-write.expected`
```
valid true
name: ada
langs 3
{"owner":"ada","count":3}
```

## Why it is safe

- The readers only look at `doc` through `borrow`: six calls read the same document and it stays intact, and the string field is copied out into its own `Bytes`.
- A position is an `Int`, so a key that is not there is `-1`, a value, not a crash; `js_valid` tells a malformed document apart before anything is read.
- The writer buffer `out` is a `var Bytes` that grows as it is written (64 is only its first capacity), and `js_w_open_obj`, `js_w_member_str`, `js_w_member_int` and `js_w_close_obj` place the braces, quotes and commas themselves.

## Wrong attempt

A key is a `Bytes`, not a `Str`. Writing it as a string literal is the usual slip:

Wrong source: `examples/recipes/011-json-read-and-write.wrong.cm`
```
// Recipe 011: read a few values out of a JSON document and write a small JSON object. std/json.cm readers are pure
// functions of a `borrow Bytes` and a position in it; the writers append to a `var Bytes`.
import std.json;
import std.io;

pub fn main() {
    let doc = bytes_from_str("{\"name\":\"ada\",\"langs\":[\"c\",\"rust\",\"caiman\"]}");
    print("valid", js_valid(doc));
    let root = js_skip_ws(doc, 0);
    let name_pos = js_obj_get(doc, root, "name");
    let name = js_str_get(doc, name_pos);
    var line = io_w_new(32);
    io_w_text(line, "name: ");
    io_w_bytes(line, name);
    raw_line(line);
    let langs = js_obj_get(doc, root, bytes_from_str("langs"));
    let count = js_arr_len(doc, langs);
    print("langs", count);

    var out = io_w_new(64);
    js_w_open_obj(out);
    js_w_member_str(out, bytes_from_str("owner"), name);
    js_w_member_int(out, bytes_from_str("count"), count);
    js_w_close_obj(out);
    raw_line(out);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/011-json-read-and-write.wrong.expected_err`
```
error[E1401]: type mismatch: expected Bytes, found String at line 10
help: give a value of type Bytes here, or change what it is used for
```

## Fix

Turn the literal into `Bytes` with `bytes_from_str`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -7,7 +7,7 @@
     let doc = bytes_from_str("{\"name\":\"ada\",\"langs\":[\"c\",\"rust\",\"caiman\"]}");
     print("valid", js_valid(doc));
     let root = js_skip_ws(doc, 0);
-    let name_pos = js_obj_get(doc, root, "name");
+    let name_pos = js_obj_get(doc, root, bytes_from_str("name"));
     let name = js_str_get(doc, name_pos);
     var line = io_w_new(32);
     io_w_text(line, "name: ");
```

## See also

- [JSON (std/json.cm)](../spec/LANGUAGE_GUIDE.md) (guide section 13)
- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
