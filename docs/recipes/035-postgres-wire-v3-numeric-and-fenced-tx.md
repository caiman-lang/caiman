# Encode PostgreSQL Wire v3 frames and a binary NUMERIC without a socket

Status: current
Area: recipes
Covers: examples/recipes, std/postgres/wire_v3.cm, std/postgres/numeric.cm, std/postgres/fenced.cm, tools/check_recipes.py

Tags: postgres, wire, numeric, decimal, bytes
Goal: build startup, query and bind frames, round-trip a binary NUMERIC parameter, and decode an in-memory backend stream into rows with the fence rule applied to the decoded frames
Guide: 3, 6, 17
Wrong: examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.wrong.cm

## Program

Encode the startup and simple-query frames, round-trip 12345.67 through `pg_numeric_encode_dec128` and `pg_numeric_decode_dec128`, push it as a binary parameter into a Bind frame, and walk an in-memory backend stream (DataRow, CommandComplete, ReadyForQuery) with `pg_frame_head`. The last two blocks apply the fenced transaction's rule to decoded frames: an UPDATE that touched 0 rows fences the caller, and a serialization failure is retryable.

Source: `examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.cm`
```
// Recipe 035: encode PostgreSQL Wire v3 startup, query and bind frames, round-trip a binary NUMERIC (OID 1700)
// parameter, and decode an in-memory backend stream into `PgRows` with `pg_rows_dec128`. `pg_fenced_tx` itself
// needs a socket-backed `PgConn`, so the recipe re-encodes its fence statement and applies its decision rule
// (an UPDATE that touched 0 rows fences the caller) to frames decoded from bytes.
import std.decimal.decimal;
import std.postgres.wire_v3;
import std.postgres.numeric;

fn frame(tag: Int, body: borrow Bytes): Bytes {
    var out = bytes_with_cap(5 + bytes_len(body));
    bytes_push_be(out, 1, tag);
    bytes_push_be(out, 4, 4 + bytes_len(body));
    bytes_push_copy(out, body, 0, bytes_len(body));
    out
}

fn cstr(s: Str): Bytes {
    var out = bytes_with_cap(len(s) + 1);
    let b = bytes_from_str(s);
    bytes_push_copy(out, b, 0, bytes_len(b));
    bytes_push_be(out, 1, 0);
    out
}

fn data_row(num: borrow Bytes, label: Str): Bytes {
    var body = bytes_with_cap(16 + bytes_len(num) + len(label));
    let text = bytes_from_str(label);
    bytes_push_be(body, 2, 2);
    bytes_push_be(body, 4, bytes_len(num));
    bytes_push_copy(body, num, 0, bytes_len(num));
    bytes_push_be(body, 4, bytes_len(text));
    bytes_push_copy(body, text, 0, bytes_len(text));
    body
}

fn err_body(severity: Str, code: Str, message: Str): Bytes {
    var out = bytes_with_cap(96);
    let s = cstr(severity);
    let c = cstr(code);
    let m = cstr(message);
    bytes_push_be(out, 1, 83);
    bytes_push_copy(out, s, 0, bytes_len(s));
    bytes_push_be(out, 1, 67);
    bytes_push_copy(out, c, 0, bytes_len(c));
    bytes_push_be(out, 1, 77);
    bytes_push_copy(out, m, 0, bytes_len(m));
    bytes_push_be(out, 1, 0);
    out
}

pub fn main() {
    // 1. Frontend frames: startup (protocol 196608) and a simple query.
    var startup = bytes_with_cap(64);
    match pg_enc_startup(startup, "app_user", "appdb") {
        Ok(n) => { print("startup", n, "proto", bytes_get_be(startup, 4, 4)); },
        Err(e) => { print("startup error", e); },
    }
    var query = bytes_with_cap(32);
    match pg_enc_query(query, "BEGIN") {
        Ok(_) => { print("query tag", widen(bytes_get(query, 0)), "len", bytes_get_be(query, 1, 4)); },
        Err(e) => { print("query error", e); },
    }

    // 2. Binary NUMERIC: 12345.67 is 3 base-10000 digits, weight 1, sign 0, display scale 2, 14 bytes in all.
    let amount = match dec128_parse_str("12345.67") { Ok(d) => d, Err(_) => { print("bad decimal"); return {}; } };
    var num = bytes_with_cap(32);
    match pg_numeric_encode_dec128(num, amount) {
        Ok(n) => { print("numeric", n, "ndigits", bytes_get_be(num, 0, 2), "weight", bytes_get_be(num, 2, 2), "sign", bytes_get_be(num, 4, 2), "dscale", bytes_get_be(num, 6, 2)); },
        Err(e) => { print("encode error", e); },
    }
    match pg_numeric_decode_dec128(num, 0, bytes_len(num)) {
        Ok(d) => { print("decoded", dec128_show(d)); },
        Err(e) => { print("decode error", e); },
    }

    // 3. Extended protocol: one binary NUMERIC parameter and one text parameter in a Bind frame.
    var params = pg_params_new();
    discard pg_params_push_numeric(params, amount);
    discard pg_params_push_text(params, "seat-12");
    var bind = bytes_with_cap(128);
    match pg_enc_bind(bind, "", "", params) {
        Ok(n) => { print("bind", n, "tag", widen(bytes_get(bind, 0)), "params", pg_params_count(params)); },
        Err(e) => { print("bind error", e); },
    }
    match sql_prepare_checked("UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2", 2) {
        Ok(n) => { print("fence sql params", n); },
        Err(e) => { print("fence sql refused", e); },
    }

    // 4. An in-memory backend stream: DataRow, CommandComplete, ReadyForQuery, walked frame by frame.
    var stream = bytes_with_cap(256);
    let row = frame(68, data_row(num, "seat-12"));
    let done = frame(67, cstr("SELECT 1"));
    let ready = frame(90, bytes_from_str("I"));
    bytes_push_copy(stream, row, 0, bytes_len(row));
    bytes_push_copy(stream, done, 0, bytes_len(done));
    bytes_push_copy(stream, ready, 0, bytes_len(ready));
    var data = bytes_with_cap(128);
    var offs = bytes_with_cap(32);
    var pos = 0;
    var ncols = 0;
    var nrows = 0;
    var affected = 0;
    while pos < bytes_len(stream) {
        match pg_frame_head(stream, pos, 16777216) {
            Ok(Some(h)) => {
                print("frame tag", h.tag, "body", h.body_len);
                if h.tag == 68 {
                    ncols = match pg_rows_push_into(data, offs, stream, h.body_off, h.body_len) { Ok(n) => n, Err(_) => -1 };
                    nrows = nrows + 1;
                } else if h.tag == 67 {
                    affected = match pg_decode_cmd_affected(stream, h.body_off, h.body_len) { Ok(n) => n, Err(_) => -1 };
                } else if h.tag == 90 {
                    print("ready state", match pg_decode_ready(stream, h.body_off, h.body_len) { Ok(s) => s, Err(_) => -1 });
                }
                pos = h.next_pos;
            },
            Ok(None) => { pos = bytes_len(stream); },
            Err(e) => { print("frame error", e); pos = bytes_len(stream); },
        }
    }
    let rows = pg_rows_finish(ncols, nrows, affected, bytes_new(0), data, offs);
    match pg_rows_dec128(rows, 0, 0) {
        Ok(d) => { print("row 0 col 0", dec128_show(d)); },
        Err(e) => { print("numeric column error", e); },
    }
    match pg_rows_str(rows, 0, 1) {
        Ok(s) => { print("row 0 col 1", s, "affected", pg_rows_affected(rows)); },
        Err(e) => { print("text column error", e); },
    }

    // 5. The fence rule: an UPDATE that touched 0 rows means a newer epoch owns the key, so the caller is fenced.
    let fence = frame(67, cstr("UPDATE 0"));
    match pg_frame_head(fence, 0, 16777216) {
        Ok(Some(h)) => {
            let n = match pg_decode_cmd_affected(fence, h.body_off, h.body_len) { Ok(v) => v, Err(_) => -1 };
            if n <= 0 { print("fenced", pg_error_is_retryable(PgError::Fenced)); }
        },
        Ok(None) => { print("short fence frame"); },
        Err(e) => { print("fence frame error", e); },
    }

    // 6. A serialization failure is retryable, so the whole fenced transaction can run again.
    let failed = frame(69, err_body("ERROR", "40001", "could not serialize access"));
    match pg_frame_head(failed, 0, 16777216) {
        Ok(Some(h)) => {
            match pg_decode_err_fields(failed, h.body_off, h.body_len) {
                Ok(f) => {
                    let e = pg_error_from_sqlstate(slice(failed, f.code_off, f.code_len));
                    print("sqlstate", e, "retryable", pg_error_is_retryable(e));
                },
                Err(e) => { print("error fields", e); },
            }
        },
        Ok(None) => { print("short error frame"); },
        Err(e) => { print("error frame", e); },
    }
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.expected`
```
startup 59 proto 196608
query tag 81 len 10
numeric 14 ndigits 3 weight 1 sign 0 dscale 2
decoded 12345.67
bind 48 tag 66 params 2
fence sql params 2
frame tag 68 body 31
frame tag 67 body 9
frame tag 90 body 1
ready state 73
row 0 col 0 12345.67
row 0 col 1 seat-12 affected 1
fenced false
sqlstate PgError::Serialization retryable true
```

## Why it is safe

- Every frame is a value: the encoders append to a `Bytes` buffer and the decoders read one, so the exchange runs on both engines with no socket and no clock.
- `PgRows` is opaque outside `std/postgres`: rows exist only through `pg_rows_push_into` and `pg_rows_finish`, and `pg_rows_dec128` reads a NUMERIC column back into a `Decimal128`.
- The binary NUMERIC codec checks its header (digit count, length, digits below 10000, canonical first and last digit) before it decodes, so a malformed value is a `DecimalError`.
- `sql_prepare_checked` accepts the fence statement only with its two placeholders, so a statement with a comment, a quote or a second statement is refused before it is sent.

## Wrong attempt

Building `PgRows` by hand instead of pushing decoded rows into it is rejected: the type is opaque outside package `postgres`.

Wrong source: `examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.wrong.cm`
```
// Recipe 035: encode PostgreSQL Wire v3 startup, query and bind frames, round-trip a binary NUMERIC (OID 1700)
// parameter, and decode an in-memory backend stream into `PgRows` with `pg_rows_dec128`. `pg_fenced_tx` itself
// needs a socket-backed `PgConn`, so the recipe re-encodes its fence statement and applies its decision rule
// (an UPDATE that touched 0 rows fences the caller) to frames decoded from bytes.
import std.decimal.decimal;
import std.postgres.wire_v3;
import std.postgres.numeric;

fn frame(tag: Int, body: borrow Bytes): Bytes {
    var out = bytes_with_cap(5 + bytes_len(body));
    bytes_push_be(out, 1, tag);
    bytes_push_be(out, 4, 4 + bytes_len(body));
    bytes_push_copy(out, body, 0, bytes_len(body));
    out
}

fn cstr(s: Str): Bytes {
    var out = bytes_with_cap(len(s) + 1);
    let b = bytes_from_str(s);
    bytes_push_copy(out, b, 0, bytes_len(b));
    bytes_push_be(out, 1, 0);
    out
}

fn data_row(num: borrow Bytes, label: Str): Bytes {
    var body = bytes_with_cap(16 + bytes_len(num) + len(label));
    let text = bytes_from_str(label);
    bytes_push_be(body, 2, 2);
    bytes_push_be(body, 4, bytes_len(num));
    bytes_push_copy(body, num, 0, bytes_len(num));
    bytes_push_be(body, 4, bytes_len(text));
    bytes_push_copy(body, text, 0, bytes_len(text));
    body
}

fn err_body(severity: Str, code: Str, message: Str): Bytes {
    var out = bytes_with_cap(96);
    let s = cstr(severity);
    let c = cstr(code);
    let m = cstr(message);
    bytes_push_be(out, 1, 83);
    bytes_push_copy(out, s, 0, bytes_len(s));
    bytes_push_be(out, 1, 67);
    bytes_push_copy(out, c, 0, bytes_len(c));
    bytes_push_be(out, 1, 77);
    bytes_push_copy(out, m, 0, bytes_len(m));
    bytes_push_be(out, 1, 0);
    out
}

pub fn main() {
    // 1. Frontend frames: startup (protocol 196608) and a simple query.
    var startup = bytes_with_cap(64);
    match pg_enc_startup(startup, "app_user", "appdb") {
        Ok(n) => { print("startup", n, "proto", bytes_get_be(startup, 4, 4)); },
        Err(e) => { print("startup error", e); },
    }
    var query = bytes_with_cap(32);
    match pg_enc_query(query, "BEGIN") {
        Ok(_) => { print("query tag", widen(bytes_get(query, 0)), "len", bytes_get_be(query, 1, 4)); },
        Err(e) => { print("query error", e); },
    }

    // 2. Binary NUMERIC: 12345.67 is 3 base-10000 digits, weight 1, sign 0, display scale 2, 14 bytes in all.
    let amount = match dec128_parse_str("12345.67") { Ok(d) => d, Err(_) => { print("bad decimal"); return {}; } };
    var num = bytes_with_cap(32);
    match pg_numeric_encode_dec128(num, amount) {
        Ok(n) => { print("numeric", n, "ndigits", bytes_get_be(num, 0, 2), "weight", bytes_get_be(num, 2, 2), "sign", bytes_get_be(num, 4, 2), "dscale", bytes_get_be(num, 6, 2)); },
        Err(e) => { print("encode error", e); },
    }
    match pg_numeric_decode_dec128(num, 0, bytes_len(num)) {
        Ok(d) => { print("decoded", dec128_show(d)); },
        Err(e) => { print("decode error", e); },
    }

    // 3. Extended protocol: one binary NUMERIC parameter and one text parameter in a Bind frame.
    var params = pg_params_new();
    discard pg_params_push_numeric(params, amount);
    discard pg_params_push_text(params, "seat-12");
    var bind = bytes_with_cap(128);
    match pg_enc_bind(bind, "", "", params) {
        Ok(n) => { print("bind", n, "tag", widen(bytes_get(bind, 0)), "params", pg_params_count(params)); },
        Err(e) => { print("bind error", e); },
    }
    match sql_prepare_checked("UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2", 2) {
        Ok(n) => { print("fence sql params", n); },
        Err(e) => { print("fence sql refused", e); },
    }

    // 4. An in-memory backend stream: DataRow, CommandComplete, ReadyForQuery, walked frame by frame.
    var stream = bytes_with_cap(256);
    let row = frame(68, data_row(num, "seat-12"));
    let done = frame(67, cstr("SELECT 1"));
    let ready = frame(90, bytes_from_str("I"));
    bytes_push_copy(stream, row, 0, bytes_len(row));
    bytes_push_copy(stream, done, 0, bytes_len(done));
    bytes_push_copy(stream, ready, 0, bytes_len(ready));
    var data = bytes_with_cap(128);
    var offs = bytes_with_cap(32);
    var pos = 0;
    var ncols = 0;
    var nrows = 0;
    var affected = 0;
    while pos < bytes_len(stream) {
        match pg_frame_head(stream, pos, 16777216) {
            Ok(Some(h)) => {
                print("frame tag", h.tag, "body", h.body_len);
                if h.tag == 68 {
                    ncols = match pg_rows_push_into(data, offs, stream, h.body_off, h.body_len) { Ok(n) => n, Err(_) => -1 };
                    nrows = nrows + 1;
                } else if h.tag == 67 {
                    affected = match pg_decode_cmd_affected(stream, h.body_off, h.body_len) { Ok(n) => n, Err(_) => -1 };
                } else if h.tag == 90 {
                    print("ready state", match pg_decode_ready(stream, h.body_off, h.body_len) { Ok(s) => s, Err(_) => -1 });
                }
                pos = h.next_pos;
            },
            Ok(None) => { pos = bytes_len(stream); },
            Err(e) => { print("frame error", e); pos = bytes_len(stream); },
        }
    }
    let rows = PgRows { ncols: ncols, nrows: nrows, affected: affected, col_names: bytes_new(0), data: data, row_offs: offs };
    match pg_rows_dec128(rows, 0, 0) {
        Ok(d) => { print("row 0 col 0", dec128_show(d)); },
        Err(e) => { print("numeric column error", e); },
    }
    match pg_rows_str(rows, 0, 1) {
        Ok(s) => { print("row 0 col 1", s, "affected", pg_rows_affected(rows)); },
        Err(e) => { print("text column error", e); },
    }

    // 5. The fence rule: an UPDATE that touched 0 rows means a newer epoch owns the key, so the caller is fenced.
    let fence = frame(67, cstr("UPDATE 0"));
    match pg_frame_head(fence, 0, 16777216) {
        Ok(Some(h)) => {
            let n = match pg_decode_cmd_affected(fence, h.body_off, h.body_len) { Ok(v) => v, Err(_) => -1 };
            if n <= 0 { print("fenced", pg_error_is_retryable(PgError::Fenced)); }
        },
        Ok(None) => { print("short fence frame"); },
        Err(e) => { print("fence frame error", e); },
    }

    // 6. A serialization failure is retryable, so the whole fenced transaction can run again.
    let failed = frame(69, err_body("ERROR", "40001", "could not serialize access"));
    match pg_frame_head(failed, 0, 16777216) {
        Ok(Some(h)) => {
            match pg_decode_err_fields(failed, h.body_off, h.body_len) {
                Ok(f) => {
                    let e = pg_error_from_sqlstate(slice(failed, f.code_off, f.code_len));
                    print("sqlstate", e, "retryable", pg_error_is_retryable(e));
                },
                Err(e) => { print("error fields", e); },
            }
        },
        Ok(None) => { print("short error frame"); },
        Err(e) => { print("error frame", e); },
    }
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.wrong.expected_err`
```
warning[W1505]: package `std` has 430 top-level items (limit 400)
error[E0706]: `PgRows` is opaque outside package `postgres`: a literal in package `main`; only a function that `postgres` exposes may build or open it at line 122 of <root>/examples/recipes/035-postgres-wire-v3-numeric-and-fenced-tx.wrong.cm
help: use public accessors: `pg_rows_new()`, `pg_rows_finish(ncols, nrows, affected, col_names, data, row_offs)`, `pg_rows_count(rows)`, `pg_rows_cols(rows)`, `pg_rows_affected(rows)`, `_pg_row_span(rows, row, col)`, `pg_rows_is_null(rows, row, col)`, `pg_rows_bytes(rows, row, col)`, `pg_rows_str(rows, row, col)`, `pg_rows_int(rows, row, col)`, `pg_rows_col_name(rows, col)`, `pg_rows_dec128(rows, row, col)`
```

## Fix

Push each decoded DataRow with `pg_rows_push_into` and seal the rows with `pg_rows_finish`.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -119,7 +119,7 @@
             Err(e) => { print("frame error", e); pos = bytes_len(stream); },
         }
     }
-    let rows = PgRows { ncols: ncols, nrows: nrows, affected: affected, col_names: bytes_new(0), data: data, row_offs: offs };
+    let rows = pg_rows_finish(ncols, nrows, affected, bytes_new(0), data, offs);
     match pg_rows_dec128(rows, 0, 0) {
         Ok(d) => { print("row 0 col 0", dec128_show(d)); },
         Err(e) => { print("numeric column error", e); },
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
