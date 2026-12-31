# Stream over 1 MiB of JSON objects with bounded memory

Status: current
Area: recipes
Covers: examples/recipes, std/jsondecode.cm, tools/check_recipes.py

Tags: json, streaming, bytes, borrow
Goal: decode more than 1 MiB of JSON objects in chunks by reusing one reader, one stream state, and one slots buffer
Guide: 7, 13
Wrong: examples/recipes/017-streaming-json-over-1mib.wrong.cm

## Program

Build a schema with `jd_schema` and `jd_add_int`, open a 4 KiB multi-object reader with `jd_rows_new(4096, true)` and `jd_stream_new(true)`, and feed 260 chunks of 4,096 bytes (`1,064,960` bytes total) while draining decoded rows into one reused slots buffer `o`.

Source: `examples/recipes/017-streaming-json-over-1mib.cm`
```
// Recipe 017: stream over 1 MiB of JSON objects through `std.jsondecode` (`jd_stream_new` + `jd_stream_next`)
// reusing one reader, one stream state, and one slots buffer across 4 KiB chunks.
import std.jsondecode;
import std.io;

// Builds one 4,096-byte JSONL chunk containing two objects (`{"v":1,"p":"..."}`), each 2,048 bytes.
fn make_chunk(): Bytes {
    var row = io_w_new(2048);
    io_w_text(row, "{\"v\":1,\"p\":\"");
    var i = 0;
    while i < 2033 {
        io_w_byte(row, 97);
        i = i + 1;
    }
    io_w_text(row, "\"}\n");
    var chunk = io_w_new(4096);
    io_w_bytes(chunk, row);
    io_w_bytes(chunk, row);
    chunk
}

fn drain_ready(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, rows: var Int, sum: var Int): Bool {
    while true {
        let rc = jd_stream_next(r, st, sc, o, 0);
        if rc == 1 {
            rows = rows + 1;
            sum = sum + jd_get_int(o, f_val);
        } else if rc == 3 || rc == 0 {
            return true;
        } else {
            return false;
        }
    }
    true
}

fn feed_all(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, chunk: borrow Bytes, rows: var Int, sum: var Int): Int {
    let clen = bytes_len(chunk);
    var total = 0;
    var i = 0;
    while i < 260 {
        var off = 0;
        while off < clen {
            let took = jd_rows_feed(r, chunk, off, clen - off);
            off = off + took;
            total = total + took;
            discard drain_ready(r, st, sc, o, f_val, rows, sum);
        }
        i = i + 1;
    }
    total
}

pub fn main() {
    var sc = jd_schema(1);
    let f_val = jd_add_int(sc, -1, "v", 0);
    var r = jd_rows_new(4096, true);
    var st = jd_stream_new(true);
    var o = bytes_new(128);
    let chunk = make_chunk();

    var rows = 0;
    var sum = 0;
    let total_bytes = feed_all(r, st, sc, o, f_val, chunk, rows, sum);
    jd_rows_end(r);
    discard drain_ready(r, st, sc, o, f_val, rows, sum);
    print("bytes", total_bytes, "chunk", bytes_len(chunk), "rows", rows, "sum", sum);
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/017-streaming-json-over-1mib.expected`
```
bytes 1064960 chunk 4096 rows 520 sum 520
```

## Why it is safe

- `feed_all` takes `chunk: borrow Bytes`, so `main` keeps owning `chunk` across all 260 chunks and can read `bytes_len(chunk)` afterward.
- `jd_rows_new(4096, true)` caps the reader window at 4,096 bytes and `jd_stream_next` reuses `st` and `o` across every row.
- `drain_ready` reads `jd_get_int(o, f_val)` into `var` counters without retaining decoded objects in memory.

## Wrong attempt

Declaring `chunk: Bytes` instead of `chunk: borrow Bytes` on `feed_all` moves `chunk` into the helper so `bytes_len(chunk)` in `main` fails:

Wrong source: `examples/recipes/017-streaming-json-over-1mib.wrong.cm`
```
// Recipe 017: stream over 1 MiB of JSON objects through `std.jsondecode` (`jd_stream_new` + `jd_stream_next`)
// reusing one reader, one stream state, and one slots buffer across 4 KiB chunks.
import std.jsondecode;
import std.io;

// Builds one 4,096-byte JSONL chunk containing two objects (`{"v":1,"p":"..."}`), each 2,048 bytes.
fn make_chunk(): Bytes {
    var row = io_w_new(2048);
    io_w_text(row, "{\"v\":1,\"p\":\"");
    var i = 0;
    while i < 2033 {
        io_w_byte(row, 97);
        i = i + 1;
    }
    io_w_text(row, "\"}\n");
    var chunk = io_w_new(4096);
    io_w_bytes(chunk, row);
    io_w_bytes(chunk, row);
    chunk
}

fn drain_ready(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, rows: var Int, sum: var Int): Bool {
    while true {
        let rc = jd_stream_next(r, st, sc, o, 0);
        if rc == 1 {
            rows = rows + 1;
            sum = sum + jd_get_int(o, f_val);
        } else if rc == 3 || rc == 0 {
            return true;
        } else {
            return false;
        }
    }
    true
}

fn feed_all(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, chunk: Bytes, rows: var Int, sum: var Int): Int {
    let clen = bytes_len(chunk);
    var total = 0;
    var i = 0;
    while i < 260 {
        var off = 0;
        while off < clen {
            let took = jd_rows_feed(r, chunk, off, clen - off);
            off = off + took;
            total = total + took;
            discard drain_ready(r, st, sc, o, f_val, rows, sum);
        }
        i = i + 1;
    }
    total
}

pub fn main() {
    var sc = jd_schema(1);
    let f_val = jd_add_int(sc, -1, "v", 0);
    var r = jd_rows_new(4096, true);
    var st = jd_stream_new(true);
    var o = bytes_new(128);
    let chunk = make_chunk();

    var rows = 0;
    var sum = 0;
    let total_bytes = feed_all(r, st, sc, o, f_val, chunk, rows, sum);
    jd_rows_end(r);
    discard drain_ready(r, st, sc, o, f_val, rows, sum);
    print("bytes", total_bytes, "chunk", bytes_len(chunk), "rows", rows, "sum", sum);
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/017-streaming-json-over-1mib.wrong.expected_err`
```
warning[W1505]: package `std` has 403 top-level items (limit 400)
error[E0102]: `chunk` is used after it was moved to a helper (moved at line 64) at line 67
help: declare the parameter as borrow
```

## Fix

Change `chunk: Bytes` to `chunk: borrow Bytes` on `feed_all` so the helper borrows the buffer:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -34,7 +34,7 @@
     true
 }
 
-fn feed_all(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, chunk: Bytes, rows: var Int, sum: var Int): Int {
+fn feed_all(r: var Bytes, st: var Bytes, sc: borrow Bytes, o: var Bytes, f_val: Int, chunk: borrow Bytes, rows: var Int, sum: var Int): Int {
     let clen = bytes_len(chunk);
     var total = 0;
     var i = 0;
```

## See also

- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [JSON (std/json.cm)](../spec/LANGUAGE_GUIDE.md) (guide section 13)
