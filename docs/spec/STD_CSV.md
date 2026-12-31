# std/csv: a CSV reader fed in chunks, a writer that round-trips, typed field reads

Status: current
Area: std
Covers: std/csv.cm, prototype/tests/testing/std/csv_308_reader_t.cm, prototype/tests/testing/std/csv_308_errors_t.cm, prototype/tests/testing/std/csv_308_writer_t.cm, prototype/tests/testing/std/csv_308_typed_t.cm, prototype/tests/csv_308.rs, examples/csv_etl.cm

`std/csv.cm` (lane 308, B-963, DECISIONS 117.308) reads and writes comma-separated text (RFC 4180 quoting) in Caiman, on both engines. It adds no builtin, keyword, effect or error code and edits no other std file. `import std.csv;` gives all of it (it imports `std.data`, `std.io` and `std.text`). The reader is a pull parser: you feed it chunks of any size, one byte included, and it answers one event per call. No performance claim is made.

## 1. The dialect

| Case | Rule |
|---|---|
| Record end | LF, or CR LF. A CR directly before LF is part of the line break and is not data. |
| CR alone | Data in an unquoted field (`a\rb` is one field). At the very end of input a CR is data too. |
| Quoted field | A field whose first byte is a quote. Inside it `""` is one quote, and the delimiter, CR and LF are data (a CR LF inside quotes is kept as the two bytes). |
| After the closing quote | Only the delimiter, a line break or the end of input may follow. Anything else is error 1. |
| Quote inside an unquoted field | Data (`a"b` is the field `a"b`), unless flag bit 1 is set: then error 3. A field that starts with a space and then a quote is not quoted. |
| Byte order mark | EF BB BF at offset 0 is skipped. Anywhere else it is data. Offsets (events, errors) count the skipped bytes. |
| Blank line | A line with no bytes before its line break is skipped. With flag bit 2 it is a record of one empty field. A last line without a line break is a record; a final line break gives no extra record. |
| Delimiter at the end of a line | Gives a last empty field (`a,b,` has three fields). |
| Field counts | Records may differ in field count. The reader checks no header; `csv_col` tells the caller the column. |
| Text | Fields are bytes. UTF-8 is checked only under flag bit 0 and never converted. |
| Delimiter | One byte chosen by the caller (comma, tab, semicolon, pipe, any byte but quote, CR, LF). The reader never guesses it. |

Not chosen: a reader that returns a whole record at once (memory would depend on the record), a reader that infers the delimiter (a guess is a correctness and security risk for ETL), a lenient reader that repairs an unterminated quote (it would hide corrupt input).

## 2. The memory rule

The reader state is **one `Bytes` made by `csv_new`**, of `248 + max_field + window` bytes: a header of 8-byte slots, a field accumulator of `max_field` bytes, and the input window. No reader function allocates after `csv_new`; `csv_field_into` writes into the caller's buffer. Each field is unquoted into the accumulator as the bytes are read, so a field longer than `max_field` is **error 4**, and a record with more than `max_fields` fields is **error 5**: the reader stops and never grows. An unterminated quote runs until the end of input or until the field exceeds `max_field` (error 4 at that point), so a bad input cannot make the reader hold more than the window plus one field. These limits are the parser-security requirement of publication gate 6. `prototype/tests/csv_308.rs` reads 10,000 and 100,000 generated records through a 4,096-byte window and checks the closed-form counts and that `peak_live_bytes` differs by at most 4,096.

`window` is 64 to 1,048,576 bytes; `max_field` is 1 to `window`; `max_fields` is 1 to 1,048,576. When `csv_next` answers NEED_MORE at most 3 bytes of the window are unconsumed (a CR and the byte order mark need a look at the next bytes), so a window of the chunk size plus 3 takes every chunk whole. `csv_feed` moves the unconsumed bytes to the start of the window one byte at a time when the window is nearly full, so feed on NEED_MORE (the loop of section 5), not before: feeding a nearly full window with many bytes unconsumed costs a copy of them on each call (measured by the validator: about 5 ms per call with 1 MiB unconsumed on the C engine, no claim).

## 3. Calls and events

| Call | Meaning |
|---|---|
| `csv_new(delim, window, max_field, max_fields, flags): Bytes` | New reader. Flags: bit 0 (1) strict UTF-8, bit 1 (2) strict quotes, bit 2 (4) keep blank lines. A bad argument gives a reader in error 7. |
| `csv_feed(s, chunk, off, n): Int` | Copies up to `n` bytes of `chunk` from `off` into the window; answers the number taken, 0 when the window is full, when `n` is 0, or after an error. A negative `off` or `n`, a range outside `chunk`, or a feed after `csv_end` is error 7. |
| `csv_end(s)` | No more input. Later `csv_next` calls finish the last record. |
| `csv_next(s): Int` | 0 NEED_MORE (feed more or call `csv_end`), 1 FIELD, 2 END_RECORD, 3 END_OF_INPUT (again on every later call), -1 ERROR (again on every later call). |
| `csv_field_into(s, out): Bool` | Replaces `out` with the current field (quotes removed, `""` collapsed). False when the last event was not FIELD. |
| `csv_field_len(s)`, `csv_field_quoted(s)` | Length of the current field (-1 if none); whether it was written in quotes. |
| `csv_col(s)`, `csv_record(s)`, `csv_line(s)` | 0-based column of the last field; 0-based record number; 1-based line on which that record began (a line break inside quotes counts). |
| `csv_err(s)`, `csv_offset(s)` | Error code and absolute 0-based byte offset (0 for none). |

An END_RECORD follows the last FIELD of every record. After an error nothing stops the program: `csv_next` answers -1 and `csv_feed` answers 0 on every later call.

## 4. Errors

| Code | Cause | Offset |
|---|---|---|
| 1 | a byte other than the delimiter or a line break after a closing quote (a CR not followed by LF is such a byte) | the offending byte |
| 2 | the input ended inside a quoted field | the opening quote |
| 3 | a quote inside an unquoted field (flag bit 1 only) | the quote |
| 4 | a field longer than `max_field` after unquoting | the first raw byte of the byte that did not fit (the first quote of a `""` pair) |
| 5 | more than `max_fields` fields in a record | the delimiter that starts the extra field |
| 6 | invalid UTF-8 (flag bit 0 only): an overlong form, a surrogate, a value above U+10FFFF, a stray continuation byte, or a truncated tail at `csv_end` | the first byte of the ill-formed sequence |
| 7 | a bad argument: `csv_new` with a delimiter equal to quote, CR or LF or outside 0 to 255, a window outside 64 to 1,048,576, `max_field` outside 1 to `window`, `max_fields` outside 1 to 1,048,576, flags outside 0 to 7, or flag bit 0 with a delimiter of 128 or more (it could be part of a UTF-8 sequence, and the events would then depend on the chunking); `csv_feed` with a negative or out-of-range `off` or `n`, or after `csv_end` | 0 for `csv_new`; the scan offset for `csv_feed` |

Fields read before the error are delivered first; the field being read is not. Error 6 is found by a state machine over the bytes as they enter the window, so on an input with one error its offset does not depend on how the input is cut into chunks. On an input with two overlapping errors (strict UTF-8 together with a small `max_field` or `max_fields`, or with a stray quote) the code, and sometimes the offset, can depend on the chunking: the input is rejected at every chunking, but which error is reported first is not fixed (for example delimiter 124, flags 1, `max_field` 4, bytes EF AC A9 22 E2 C3 EF 0A BF gives error 6 at 4 whole and error 4 at 4 in one-byte chunks). The code can also depend on call order: when another error is due at the very offset of an incomplete trailing lead byte (for example `"a" ` then E2 with max_field 1), the answer is that error if `csv_next` runs before `csv_end` and error 6 if `csv_end` came first. Only a `Bytes` made by `csv_new` is a reader: any other value (an empty `Bytes`, say) stops the program in the first slot read, as a bad index does anywhere.

## 5. A loop over a file in 4,096-byte chunks

This is the loop of `examples/csv_etl.cm` (the example runs it on both engines and `examples/csv_etl.expected` is its output):

```
    var s = csv_new(44, 8192, 1024, 16, 1);
    var chunk = bytes_new(4096);
    var fld = io_w_new(32);
    var row = vb_new(512);
    let names = countries();
    var off = 0;
    var eof = false;
    var done = false;
    var first = true;
    var ia = 0;
    var it = 1;
    var im = 2;
    var ic = 3;
    while !done {
        let e = csv_next(s);
        if e == 0 {
            if eof {
                done = true;
            } else {
                match file_read_at(f, off, chunk, 0, 4096) {
                    Ok(r) => {
                        if r == 0 {
                            eof = true;
                            csv_end(s);
                        } else {
                            off = off + r;
                            discard csv_feed(s, chunk, 0, r);
                        }
                    },
                    Err(_) => {
                        bytes_put_be(stats, 32, 8, 99);
                        done = true;
                    },
                }
            }
        } else if e == 1 {
            discard csv_field_into(s, fld);
            discard vb_push(row, fld);
        } else if e == 2 {
            let line = csv_line(s);
            var reason = 0;
            if first {
                first = false;
                ia = csv_header_index(row, bytes_from_str("account"));
                it = csv_header_index(row, bytes_from_str("timestamp"));
                im = csv_header_index(row, bytes_from_str("amount"));
                ic = csv_header_index(row, bytes_from_str("country"));
            } else {
                madd(stats, 0, 1);
                var cents = 0;
                var key = -1;
                var cidx = -1;
                if vb_len(row) != 4 {
                    reason = 1;
                } else {
                    match csv_float(vb_get(row, im)) {
                        Some(x) => { cents = to_int(round(x * 100.0)); },
                        None => { reason = 2; },
                    }
                    match csv_ts(vb_get(row, it)) {
                        Some(ms) => {},
                        None => { reason = 3; },
                    }
                    key = opt_or(csv_int(vb_get(row, ia)), -1);
                    cidx = csv_header_index(names, vb_get(row, ic));
                    if reason == 0 && (key < 0 || cidx < 0) {
                        reason = 4;
                    }
                }
                if reason == 0 {
                    discard mi_add(acct, key, cents);
                    discard mi_add(ctry, cidx, cents);
                    madd(stats, 1, 1);
                    madd(stats, 3, cents);
                } else {
                    bytes_put_be(stats, (8 + bytes_get_be(stats, 16, 8)) * 8, 8, line);
                    madd(stats, 2, 1);
                    io_w_int(rej, line);
                    csv_w_sep(rej, 44);
                    io_w_int(rej, reason);
                    csv_w_sep(rej, 44);
                    if vb_len(row) > 0 {
                        csv_w_field(rej, vb_get(row, 0), 44);
                    }
                    csv_w_end(rej, false);
                }
            }
            row = vb_new(512);
        } else if e == 3 {
            done = true;
        } else {
            bytes_put_be(stats, 32, 8, csv_err(s));
            done = true;
        }
    }
```

## 6. The writer

`csv_w_field(w, field, delim)` appends the field, quoted only when it holds the delimiter, a quote, CR or LF (a quote inside is doubled); a field with none of those four bytes is never quoted. `csv_w_sep(w, delim)`, `csv_w_end(w, crlf)` (LF, or CR LF when `crlf` is true), `csv_w_row(w, fields, delim, crlf)` (a `vb_` vector of fields) and `csv_w_needs_quote(field, delim)` complete it. **The one corner case:** a record of one empty field written as a bare line break is a blank line, and the reader skips blank lines. `csv_w_lone_empty(w)` writes `""` for it (`csv_w_row` does this by itself), and the reader returns it as a quoted empty field. **The second corner case:** a first field that starts with a byte order mark (EF BB BF) would lose it to the reader at offset 0, so `csv_w_row` quotes such a first field (the one place a field with none of the four bytes is quoted); with `csv_w_field` use `csv_w_field_quoted(w, field)`, which always quotes.

By default, `csv_w_field`, `csv_w_field_quoted`, and `csv_w_row` do not alter a field that starts with `=`, `+`, `-` or `@`, so existing round-trip behaviour is preserved. For spreadsheet exports that need formula-injection defence, `csv_w_field_safe(w, field, delim)` prefixes a single quote (`'`) to any field starting with `=`, `+`, `-`, `@`, `|`, `\t`, `\r`, or `\n`, or whose first non-whitespace byte (after ASCII whitespace `0x09..0x0D` or `0x20`) is `=`, `+`, `-`, `@`, or `|` (quoting the prefixed field if `delim` is `'`, or if `field` holds `delim`, a quote, CR or LF), and writes all other fields identically to `csv_w_field`. Both `csv_w_row` and `csv_header_index` walk `vb_` vectors sequentially via `vb_first` and `vb_next` in linear O(N) time.

## 7. Typed reads

`csv_int`, `csv_float`, `csv_date` and `csv_ts` each trim ASCII white space (bytes 9 to 13 and 32), answer `None` for an empty or bad field, and never stop the program. `csv_int` is a decimal Int with an optional sign (None for `1e3` and for a value outside the Int range); `csv_float` follows the JSON number grammar of R-FLT-6 (so `.5`, `1.`, `+1` and `01` are None) and answers None for a value that overflows to infinity; `csv_date` is `YYYY-MM-DD` (years 0001 to 9999) as days since 1970-01-01; `csv_ts` is an RFC 3339 timestamp as milliseconds since the epoch, UTC (a zone offset is subtracted; second 60 and hour 24 are None, as in `text_ts_parse`). The writer functions write the delimiter byte they are given; a value outside 0 to 255 is not checked. `csv_header_index(names, name)` is the index of a name in a `vb_` vector of header fields, or -1.

## 8. Not built

A header-aware reader that fills typed struct fields (it needs derive over a record, the compiler work of B-977); a writer that protects against formula injection by default; encodings other than UTF-8 and ASCII; a bench row (the reader is not hot until a loop uses it).
