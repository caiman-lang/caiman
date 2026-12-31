# STD_JSON_STREAM: the streaming JSON reader of std/jsonstream.cm (lane 307)

Status: current
Area: std library
Covers: std/jsonstream.cm, examples/json_stream_sum.cm, prototype/tests/json_stream_307.rs

Decision: DECISIONS 117.307 (lane 307; backlog B-194, B-188 part). Tests: `prototype/tests/testing/std/jsonstream_307_equiv.cm` (equivalence with `js_valid` and the whole-document walker under every chunking), `jsonstream_307_limits.cm` (limits, cuts, sticky error, bad arguments), `jsonstream_307_scalars.cm` (token reads, `multi`, generated streams), `prototype/tests/json_stream_307.rs` (memory, C engine, sanitizers) and the example `examples/json_stream_sum.cm`. Everything quoted below is text one of those runs.

## 1. The memory rule

The whole state of a reader is ONE `Bytes` made by `jsr_new(window, max_token, multi)`: a 224-byte header and stack, then a window of `window` bytes (64 to 1,048,576) that holds the input not yet consumed. Nothing else allocates. A program that reads a file, a socket or standard input of any size holds the window and the chunk it reads into, and nothing that grows with the document. Two limits make this true by construction:

- A token (a string or a number, counted in raw bytes with its quotes) longer than `max_token` is error 7. It is never grown into.
- Code 7 is raised as soon as a string holds `max_token` bytes and is not closed (or a number would take a byte past its limit), whether or not the next byte has arrived: with `max_token` equal to `window` that byte could never be held, and waiting for it would wait for ever (found by the first validation pass; `jsonstream_307_limits.cm` has the rows).
- A string or number split across chunks is held in the window until its last byte arrives, so `max_token` is also the longest carry. A UTF-8 sequence split across chunks is carried the same way.

`jsr_str_into` is the one call that allocates: it makes a temporary copy of one token (at most `max_token` bytes) and frees it, and writes the text into a buffer the caller owns. A number needs one byte of look-ahead to know it has ended, so its limit is at most `window - 1`.

`prototype/tests/json_stream_307.rs` builds records into one reused buffer and reads them through a window of 4,096 bytes with `max_token` 1,024: `peak_live_bytes` for 10,000 and 100,000 records differs by at most 4,096 (the numbers are in the lane handoff, `lanes/done/307-HANDOFF.md`), and a 12.6 MB array passes through a window of 64 bytes. No timing is claimed.

## 2. What this is not: typed decoding

`decode[T](raw)` does NOT read JSON. For `struct Rec { a: Int, b: Float }`, `decode[Rec](raw_input("{\"a\":2,\"b\":2.5}"))` printed `Err(DecodeError::Missing)` and `decode[Rec](raw_input("a=2;b=2.5"))` printed `Ok(Rec { a: 2, b: 2.5 })` (probe of 2026-10-28, interpreter and C): its wire format is the `name=value;` text stand-in (R-DER-7, R-FLT-10). A JSON codec behind `derive Encode, Decode` is not built (backlog B-977). This reader gives events and scalar reads, and a program fills its own struct from them by hand, as the example does with its sums.

## 3. Functions

All are in package `std` (`import std.jsonstream;`), prefix `jsr_`. The reader adds no builtin, keyword, effect or error code, and std/json.cm is unchanged (the reader calls `js_str_into` and `js_int_at`, and `bytes_parse_float` for floats).

| Function | Meaning |
|---|---|
| `jsr_new(window, max_token, multi): Bytes` | a reader; `multi` true reads several top-level values; a bad argument gives a reader already in error 9 |
| `jsr_feed(s: var Bytes, chunk: borrow Bytes, off, n): Int` | copies up to `n` bytes of `chunk` from `off` into the window and answers how many it took (0 when the window is full, after `jsr_end`, after an error, or for `n` 0); a negative `off` or `n`, or a range outside `chunk`, is error 9 |
| `jsr_end(s)` | no more input will come |
| `jsr_next(s): Int` | one event code (section 4); -1 after an error |
| `jsr_kind(s)` | the last event (0 after NEED_MORE, -1 after an error) |
| `jsr_multi(s): Bool` | true when the reader was made with `multi` true, whatever its error state (a reader made by a bad `jsr_new` call reports the flag it was given) |
| `jsr_str_into(s, out: var Bytes): Bool` | appends the unescaped UTF-8 of the last KEY or STRING; false for other events (a string with a lone surrogate escape never reaches it: the reader refuses it as error 4) |
| `jsr_raw_into(s, out: var Bytes): Bool` | appends the raw bytes of the last KEY, STRING (with quotes) or NUMBER |
| `jsr_int(s): Option[Int]`, `jsr_float(s): Option[Float]` | the last NUMBER with the `js_int_at` and `js_float_at` meaning (None for a fraction, an exponent or an overflow in `jsr_int`) |
| `jsr_depth(s)`, `jsr_err(s)`, `jsr_offset(s)` | open containers; the error code (0 when none); the absolute 0-based offset of the first byte that made the stream invalid (the stream length when input ended inside a value), or of the next unread byte when there is no error |

A token (KEY, STRING, NUMBER) can be read until the next `jsr_next` call, or the next `jsr_feed` that needs room.

## 4. Events and errors

| Code | Event | | Code | Error (`jsr_err`) |
|---|---|---|---|---|
| 0 | NEED_MORE: feed more, or call `jsr_end` | | 1 | unexpected byte |
| 1 / 2 | BEGIN_OBJECT / END_OBJECT | | 2 | unexpected end of input |
| 3 / 4 | BEGIN_ARRAY / END_ARRAY | | 3 | bad number (also a leading zero) |
| 5 | KEY | | 4 | bad string or escape, or a control byte |
| 6 | STRING | | 5 | bad UTF-8 |
| 7 | NUMBER | | 6 | nesting deeper than 64 |
| 8 / 9 / 10 | TRUE / FALSE / NULL | | 7 | token longer than `max_token` |
| 11 | END_OF_INPUT (only after `jsr_end`) | | 8 | bytes after the single value (`multi` false) |
| 12 | VALUE_END (`multi` only) | | 9 | bad argument |
| -1 | ERROR | | | |

The error offset follows one rule that does not depend on how the input was cut: it is the length of the longest prefix of the stream that is a prefix of some valid document (for code 7, the offset of the first byte past the limit). After an error every `jsr_next` answers -1 and every `jsr_feed` answers 0; the program is never stopped.

## 5. What is accepted

With `multi` false the reader accepts exactly what `js_valid` accepts, for every chunking (the equivalence test runs 249 documents — 93 valid, 156 invalid — under eight chunk sizes, a 64-byte window and every split point of each document of 80 bytes or fewer). The rules are those of std/json.cm: RFC 8259 with nesting at most 64, no control byte in a string, well-formed UTF-8 (RFC 3629), numbers by the RFC grammar. White space is space, tab, CR and LF.

A lone UTF-16 surrogate escape such as `"\ud800"` is malformed (error 4), as the header of std/json.cm and RFC 8259 section 8.2 say, and `js_valid` agrees (lane 355, B-1016; before it, `js_valid` accepted such a string and the reader followed it). A high surrogate escape must be followed at once by the `\u` escape of a low one, and a low one may not stand alone. The offset is the first byte that cannot be part of a valid pair: the second hex digit of a lone low surrogate (`\udc00` gives the `c`), the byte after a high surrogate that is not the next byte of `\u`, `d`, `c` to `f` and two hex digits (`"\ud800"` gives the closing quote). The answer is the same whatever the cut of the input (`jsonstream_307_equiv.cm` rows 147 to 155, `json_355_surrogate.cm`).

With `multi` true, each value is accepted when `js_valid` accepts it alone, and white space between values is skipped. Two values may touch only where the first ends at a closing bracket, brace or quote: `[1][2]`, `{}{}` and `"a""b"` are two values each; `1 2` is two values, `12` is one, and `truefalse`, `1x` and `1[2]` are error 1. An empty stream, or one of white space only, gives END_OF_INPUT with no value. VALUE_END follows every top-level value; END_OF_INPUT follows `jsr_end` at depth 0 between values.

## 6. A worked loop: a file in 4,096-byte chunks

The example `examples/json_stream_sum.cm` writes 3,000 newline-delimited records, reads them in 4,096-byte chunks with a window of 4,096 bytes and `max_token` 256 in `multi` mode, and sums `amount` as a Float and `id` as an Int. The loop, as the example runs it:

```
// Reads the file in 4,096-byte chunks; err is 0 or the reader's error code, offset the reader's error offset.
fn sum_open(f: borrow File): Result[IoErr, Totals] with Disk {
    let size = file_size(f)?;
    var s = jsr_new(4096, 256, true);
    var chunk = bytes_with_cap(4096);
    var fpos = 0;
    var cpos = 0;
    var key = 0;
    var t = Totals { records: 0, id_sum: 0, tags: 0, amount: 0.0, err: 0, offset: 0 };
    var fin = false;
    while !fin {
        let ev = jsr_next(s);
        if ev == 0 {
            if cpos < bytes_len(chunk) {
                cpos = cpos + jsr_feed(s, chunk, cpos, bytes_len(chunk) - cpos);
            } else if fpos < size {
                bytes_clear(chunk);
                let r = file_read_at(f, fpos, chunk, 0, 4096)?;
                if r == 0 {
                    return Err(IoErr::Short);
                }
                fpos = fpos + r;
                cpos = 0;
            } else {
                jsr_end(s);
            }
        } else if ev == 5 {
            var k = bytes_with_cap(16);
            discard jsr_str_into(s, k);
            key = 0;
            if k == bytes_from_str("id") {
                key = 1;
            } else if k == bytes_from_str("tags") {
                key = 2;
            } else if k == bytes_from_str("amount") {
                key = 3;
            }
        } else if ev == 6 {
            if key == 2 {
                t.tags = t.tags + 1;
            }
        } else if ev == 7 {
            if key == 1 {
                t.id_sum = t.id_sum + opt_int(jsr_int(s));
            } else if key == 3 {
                t.amount = t.amount + opt_float(jsr_float(s));
            }
        } else if ev == 12 {
            t.records = t.records + 1;
        } else if ev == 11 {
            fin = true;
        } else if ev == -1 {
            t.err = jsr_err(s);
            t.offset = jsr_offset(s);
            fin = true;
        }
    }
    Ok(t)
}

fn sum_file(path: Str): Result[IoErr, Totals] with Disk {
    match file_open_read(path) {
        Ok(f) => {
            let r = sum_open(f);
            discard f.close();
            r
        },
        Err(_) => Err(IoErr::Failed),
    }
}
```

The example then writes a second file with one `:` replaced by `;` at a known offset and prints the reader's code and offset (code 1 at offset 85786); both engines print the same text (`examples/json_stream_sum.expected`).

## 7. Not in this lane

A typed JSON decode into a struct (B-977); a streaming writer with backpressure; STRING_PART events for a string above `max_token`; a stdin source in the interpreter (lane 303 keeps stdin C only). A token that arrives one byte at a time is scanned again from its start on each call (the work for one token is quadratic in its length, bounded by `max_token`).
