# Parse a CSV line into a record

Status: current
Area: recipes
Covers: examples/recipes, std/io.cm, std/data.cm, tools/check_recipes.py

Tags: csv, parse, record, unique, result
Goal: split a `name,qty` line into a record, with a missing field or a bad number as a value
Guide: 3, 4, 6
Wrong: examples/recipes/002-parse-a-csv-line-into-a-record.wrong.cm

## Program

Find the comma with `tx_field_end`, copy the name with `bd_sub` and read the count with `tx_parse_int`. The record that holds the name is a `unique type`, and `parse_row` answers a `RowError` value for a line with no comma or a count that is not a number.

Source: `examples/recipes/002-parse-a-csv-line-into-a-record.cm`
```
// Recipe 002: parse a CSV line into a record. `parse_row` splits `name,qty` at the comma into a `Row` and answers
// with an error value for a missing field or a bad number. `main` parses three lines and prints each result.
import std.io;
import std.data;

// A record that holds a Bytes field must be `unique`; a plain `struct` cannot hold one.
unique type Row { name: Bytes, qty: Int }

enum RowError { MissingField, BadNumber }
impl Error for RowError { code: "E_ROW", retryable: false, personal: false }

// Splits `line` at the first comma. `parse_row` only reads the line; the name is copied into the new row.
fn parse_row(line: borrow Bytes): Result[RowError, Row] {
    let comma = tx_field_end(line, 0, 44); // 44 is the byte of ','
    if comma >= bytes_len(line) {
        return Err(RowError::MissingField);
    }
    let qty_len = bytes_len(line) - comma - 1;
    match tx_parse_int(line, comma + 1, qty_len) {
        Some(n) => Ok(Row { name: bd_sub(line, 0, comma), qty: n }),
        None => Err(RowError::BadNumber),
    }
}

fn show(text: Str) {
    let line = bytes_from_str(text);
    match parse_row(line) {
        Ok(row) => {
            var out = io_w_new(32);
            io_w_text(out, "name ");
            io_w_bytes(out, row.name);
            io_w_text(out, " qty ");
            io_w_int(out, row.qty);
            raw_line(out);
        }
        Err(e) => print(text, "->", e),
    }
}

pub fn main() {
    show("pears,12");
    show("figs");
    show("plums,x");
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/002-parse-a-csv-line-into-a-record.expected`
```
name pears qty 12
figs -> RowError::MissingField
plums,x -> RowError::BadNumber
```

## Why it is safe

- `parse_row(line: borrow Bytes)` only reads the line: the caller keeps it, and the name is copied into the row, so the row owns its own buffer.
- `Row` is a `unique type`, a record that may hold a `Bytes` (a plain `struct` may not); a `Result` that holds it moves the row into the `Ok(row)` arm, which owns it.
- A missing field and a bad number are values of `RowError` (it has `impl Error`), not crashes; `show` matches every result, and no function needs `?` or an effect.
- `tx_parse_int` answers `None` for an empty, non-digit or out-of-range count, so the `None` arm is the one place that case is handled.

## Wrong attempt

Declaring the record as a plain `struct` gives a counted type, and a counted type cannot hold a `Bytes` field:

Wrong source: `examples/recipes/002-parse-a-csv-line-into-a-record.wrong.cm`
```
// Recipe 002: parse a CSV line into a record. `parse_row` splits `name,qty` at the comma into a `Row` and answers
// with an error value for a missing field or a bad number. `main` parses three lines and prints each result.
import std.io;
import std.data;

// A record that holds a Bytes field must be `unique`; a plain `struct` cannot hold one.
struct Row { name: Bytes, qty: Int }

enum RowError { MissingField, BadNumber }
impl Error for RowError { code: "E_ROW", retryable: false, personal: false }

// Splits `line` at the first comma. `parse_row` only reads the line; the name is copied into the new row.
fn parse_row(line: borrow Bytes): Result[RowError, Row] {
    let comma = tx_field_end(line, 0, 44); // 44 is the byte of ','
    if comma >= bytes_len(line) {
        return Err(RowError::MissingField);
    }
    let qty_len = bytes_len(line) - comma - 1;
    match tx_parse_int(line, comma + 1, qty_len) {
        Some(n) => Ok(Row { name: bd_sub(line, 0, comma), qty: n }),
        None => Err(RowError::BadNumber),
    }
}

fn show(text: Str) {
    let line = bytes_from_str(text);
    match parse_row(line) {
        Ok(row) => {
            var out = io_w_new(32);
            io_w_text(out, "name ");
            io_w_bytes(out, row.name);
            io_w_text(out, " qty ");
            io_w_int(out, row.qty);
            raw_line(out);
        }
        Err(e) => print(text, "->", e),
    }
}

pub fn main() {
    show("pears,12");
    show("figs");
    show("plums,x");
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/002-parse-a-csv-line-into-a-record.wrong.expected_err`
```
error[E0109]: field `name` of counted type `Row` has a unique or resource type, or a `Cell` of one; a counted type has only counted fields at line 7
```

## Fix

Declare the record as `unique type`, so it may own the `Bytes`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -4,7 +4,7 @@
 import std.data;
 
 // A record that holds a Bytes field must be `unique`; a plain `struct` cannot hold one.
-struct Row { name: Bytes, qty: Int }
+unique type Row { name: Bytes, qty: Int }
 
 enum RowError { MissingField, BadNumber }
 impl Error for RowError { code: "E_ROW", retryable: false, personal: false }
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
