# STD_JSONDECODE: the typed JSON decoder of std/jsondecode.cm (lane 332)

Status: current
Area: std library
Covers: std/jsondecode.cm, examples/json_typed.cm, prototype/tests/jsondecode_332.rs, prototype/tests/testing/std/jsondecode_418_objs.cm, prototype/tests/testing/std/jsondecode_419_edges.cm, prototype/tests/testing/std/jsondecode_481_cap.cm

Decision: DECISIONS 117.332 (lane 332; backlog B-977); the array of objects (kind 10) and the unknown-key name rule are DECISIONS 117.418 (lane 418; B-1142 first half, B-1143); the 16 MiB ceiling on the slots of an array of objects is DECISIONS 117.481 (lane 481; B-1596); the in-place growth of a big Bytes buffer that bounds the decode's peak at one capacity is DECISIONS 118.23 (lane 488; B-1596, ruling 118.16 P2 and P3); the resumable multi-window decoder over `std/jsonstream.cm` events (`jd_stream_new`, `jd_stream_next`) completes B-1142 second half. Design note: docs/design/JSON_DECODE_DESIGN.md. Tests: `prototype/tests/testing/std/jsondecode_332_valid.cm` (valid documents, key orders, a generated corpus of 5,000 documents with its model, in four units of 1,250 with the LCG seeds 332, 1332, 2332 and 3332: lane 419, B-1146), `jsondecode_332_errors.cm` (errors, limits, bad arguments, getters that never stop), `jsondecode_332_rows.cm` (rows mode and multi-window >3 MiB streaming), `prototype/tests/jsondecode_332.rs` (C engine, memory), `jsondecode_419_edges.cm` (a key of 64 bytes, a byte order mark, a blank body and every status of the table in section 5; lane 419), and the example `examples/json_typed.cm`.

The builtin `decode[T]` is not JSON: it reads the stand-in text `name=value;` (R-DER-7, R-FLT-10) and this library does not change it. `jsondecode` is the typed read of a JSON document: the caller builds a schema (one `Bytes`) once, one function applies every rule over the events of std/jsonstream.cm and fills a slots buffer (one `Bytes`), and the caller builds its struct from typed getters. No builtin, keyword, effect or error code is added; an error is a status in the slots and never stops the program.

## 1. The rules of jd_decode

`jd_decode(sc, body, flags)` reads exactly one JSON object that spans the whole body (only white space may follow it) and always returns the slots buffer. Flag bit 0 refuses an unknown key (else it is skipped by depth, whatever it holds). Each rule has a test row.

1. Keys come in any order. A duplicate key is `Duplicate` even when the values are equal. A key matches the schema by its unescaped bytes (`"a"` is `"a"`), case-sensitively, under the object the key is in.
2. An Int field takes an integer token that fits Int: `2.0` and `1e2` are `Type`, `99999999999999999999` is `Range`. A ranged Int field (the fixed widths) also checks lo..hi, else `Range`. A Float field takes any valid number that is finite: `2`, `-0`, `1E2` are accepted, `1e999` is `Range`.
3. A Str field takes a JSON string that unescapes (a lone surrogate escape is `Syntax`, reported by the reader at the first byte that cannot be part of a valid pair, B-1016) and has at most `max_len` bytes after unescaping, else `Limit`.
4. `null` is accepted for a nullable or optional field (the slot says null), else `Type`. A field that is not optional and was not seen is `Missing`, reported when its object closes, with the first missing id in declaration order; an inner object closes (and reports) before the object around it.
5. A Bool field takes `true` or `false`, an Obj field takes an object, an array field takes an array; anything else is `Type`. An array element of the wrong kind is `Type` (a `null` element too); the element after the `max_count`-th is `Limit`, checked before its kind.
6. Limits: a body over 1,048,576 bytes is `Limit` with no read; a string or number token over 4,096 raw bytes (quotes included) and a nesting over 64 containers (the root object counts) are `Limit` (the reader's errors 7 and 6).
7. An error never stops the program. After it every getter answers its zero value.
8. An array of objects (kind 10, section 3) applies rules 1 to 5 to each element object: keys in any order, a duplicate key under one element is `Duplicate` (the same key in two different elements is not), `Missing` is reported at the element's `}` with the first missing id in declaration order, an unknown key follows flag bit 0 (code 6, the key as `jd_err_name_into`; a key of the root or of another object is unknown inside an element, and a key of the element is unknown outside it). The field reported for an error inside an element is the element field's own schema id and the offset is absolute in the body. An element that is not an object (a `null` element and an array element included) is `Type` with the array's id at the element's first token; the element after the `max_count`-th is `Limit`, checked before its kind, and so is an element that would take the slots buffer past 16,777,216 bytes (section 2), at the element's first token; an empty array is present with 0 elements; `null` for the array follows rule 4.

The first error found is the one reported, so a document with two defects reports the one the reader meets first. A UTF-8 byte order mark is `Syntax` at offset 0. A lone surrogate escape is `Syntax` everywhere a string is read—in a key, in a `Str` field, and in a value that is skipped—because the reader (`std/jsonstream.cm`) refuses it (B-1016, DECISIONS 117.355): a skipped value fails with `Syntax` instead of being skipped, and in a `Str` field it reports `Syntax` with `jd_err_field` equal to `-1` at the reader's offset inside the string (the first byte that cannot be part of a valid pair; before lane 355 the reader accepted lone surrogates, a skipped value succeeded, and a `Str` field reported its own field id at the string start). A top-level value that is not an object is `Type` at its first token (before the rest is read); an empty or blank body is `Syntax` at the end of the white space.

| Code | Name | Meaning | Field | Offset |
|---|---|---|---|---|
| 0 | none | `jd_ok` is true | -1 | -1 |
| 1 | Syntax | bad JSON, bytes after the object, a lone surrogate | -1 | the first byte that made the stream invalid; the length for an unexpected end |
| 2 | Type | wrong kind, `2.0` or `1e2` for an Int, `null` for a plain field | the field (-1 for the top level) | where the value token starts |
| 3 | Missing | a required field was not seen | the first missing id | the `}` that closed the object |
| 4 | Duplicate | a key seen twice under one object | the field | where the second key starts |
| 5 | Range | Int overflow, outside lo..hi, a non-finite Float | the field | where the number starts |
| 6 | Unknown key | flag bit 0 and a key the schema does not hold | -1 (the key is `jd_err_name_into`) | where the key starts |
| 7 | Limit | `max_len`, `max_count`, the 16 MiB slots ceiling of an array of objects, body, token or nesting limit | the field, or -1 | the string or element start; the byte past the token limit; the 65th opener; 1,048,576 for the body |
| 8 | bad argument | a schema that is not a schema, flags other than 0 or 1 | -1 | 0 |

`jd_err_name_into(sc, o, out)` appends the key of the field the error is about (the unknown key for code 6) and answers false when there is none. The unknown key is part of the status only while the status is code 6: every other error, one that follows an Unknown-key rejection in the same `jd_rows_next` call included (the rest of the rejected object is skipped and the reader then fails), clears it (B-1143; before lane 418 `jd_err_name_into` answered the stale key).

## 2. The memory rule

Allocation is the reader (a window of the body length, at least 64 and at most 1,048,576 bytes, with a token limit of 4,096), the slots (32 status bytes, 24 per schema field, then the text of Str and Float fields and the counted array elements), and a small key buffer. An array of objects (kind 10) keeps per element a header word, 24 bytes for each of the m fields of that array and the element's own text bytes, so at most 8 + 24 * m bytes plus its texts per element and never more than `max_count` elements; a decode that fails at element k keeps nothing of the later ones, because they are not read. `jsondecode_418_objs.cm` checks it for 1,000 elements of three fields (the slots of its schema of 4 fields are 128 bytes, each element 80 bytes plus 5 text bytes: 85,128 bytes in all). Nothing grows with the document's structure: an object of any depth only moves a field id, an unknown value is skipped without being kept, and an array stops at its schema `max_count`. A hostile body can make the decoder stop early with an error. What it can make the decoder keep is bounded twice: by `max_count` elements per array, and by the 16 MiB ceiling of the slots buffer. An element of a kind 10 array reserves its 8 + 24 * m bytes whatever its text is (a body of `{},` elements costs memory by the schema, not by the body: `max_count` * (8 + 24 * m) alone is about 25.8 GB for the largest schema), so before the reserve the decoder checks `bytes_len(slots) + 8 + 24 * m > 16,777,216` and answers `Limit` (code 7, the field of the array, the offset of the element that would not fit) with nothing of that element written (DECISIONS 117.481, lane 481, B-1596). An array of objects therefore never takes the slots past 16,777,216 bytes plus the texts of the elements already kept, and those texts are bounded by the body (1,048,576 bytes; the rows mode calls the same array reader, and its window is the input, so a row is bounded the same way). Fields of other kinds that follow in the document are not checked against the ceiling and keep only what the body holds: a Float array after the objects array keeps 9 slot bytes for every 2 body bytes, so the slots stay under about 16 MiB plus 4.5 times the body (measured: 683 `{}` elements at 1,023 fields and then a Float array in a 1,042,062 byte body, 21,429,912 slot bytes). A document whose elements are written out in full keeps about 4 times its own size in slots (`{"a":1},` elements at m = 1: 32 slot bytes for 8 body bytes, 640,080 against 160,007 measured), so a body at the 1 MiB limit needs about 4 MiB and the ceiling is 4 times the densest honest body (the arrays of Int, Float and Str keep fewer than 5 slot bytes per body byte and are not part of this ceiling). The slots buffer grows by doubling (runtime/rt_bytes.h), and a buffer of 1 MiB or more grows in place, its old block counted freed before the new capacity is counted (lane 488, DECISIONS 118.23), so the peak live bytes of a decode is the capacity of the slots buffer at its last growth (at most twice the kept bytes, and about the kept bytes when the length ends near the capacity) plus the body and the reader windows. Measured (`peak_live_bytes`, C engine, gcc -O0 with ASan and UBSan, `prototype/tests/jsondecode_332.rs`): the 1,023 field case of 2,000 `{}` elements keeps 16,774,528 bytes at capacity 16,777,216 and peaks at 16,947,880 (bound 20,971,520; 25,336,424 while a growth copied, 100,833,896 before the ceiling); a 5,060-byte body whose last kept element has a 3,000-byte text keeps 16,777,528 bytes at capacity 33,554,432 and peaks at 33,727,151 (bound 37,748,736; 50,504,367 while a growth copied). The figure is the runtime's counter: under AddressSanitizer `realloc` copies inside the sanitizer, so the real peak there is unchanged. The rows mode (section 5) keeps one reader and one reused slots buffer however many rows it decodes; `prototype/tests/jsondecode_332.rs` measures `peak_live_bytes` at 1,000 and at 10,000 rows (C engine, gcc -O0 with ASan and UBSan): it grows by the extra input bytes and nothing else. No time is claimed.

## 3. Field kinds and the schema

| Adder | Kind | Slot holds | Getter |
|---|---|---|---|
| `jd_add_int` | 1 | the Int | `jd_get_int` |
| `jd_add_int_range(lo, hi)` | 9 | the Int, checked against lo..hi | `jd_get_int` |
| `jd_add_float` | 2 | the number's text (no builtin stores Float bits, B-1013); parsed on read | `jd_get_float` |
| `jd_add_bool` | 3 | 0 or 1 | `jd_get_bool` |
| `jd_add_str(max_len)` | 4 | the unescaped bytes | `jd_get_str_into`, `jd_get_str` |
| `jd_add_obj` | 5 | presence only; fields added with its id as parent belong to it | `jd_has` |
| `jd_add_ints(max_count)` | 6 | 8 bytes per element | `jd_arr_len`, `jd_arr_int`, `jd_arr_first`, `jd_arr_next`, `jd_arr_cursor_int` |
| `jd_add_floats(max_count)` | 7 | the text of each element | `jd_arr_len`, `jd_arr_float`, `jd_arr_first`, `jd_arr_next`, `jd_arr_cursor_float` |
| `jd_add_strs(max_count, max_len)` | 8 | each element's length and bytes | `jd_arr_len`, `jd_arr_str_into`, `jd_arr_first`, `jd_arr_next`, `jd_arr_cursor_str_into` |
| `jd_add_objs(max_count)` | 10 | each element as a header word, one slot per element field and the element's texts | `jd_arr_len`, `jd_arr_obj_into`, `jd_arr_first`, `jd_arr_next`, `jd_arr_cursor_obj_into` |

`jd_schema(max_fields)` makes the schema (1 to 1024 fields). Each adder takes the schema, a parent id (-1 for the root), the JSON key, and flags (bit 0 optional, bit 1 nullable; both together are optional and nullable), and answers the field id in declaration order, or -1 for a full schema, a parent that is not an object, a key used twice under one parent, a key of 0 or more than 64 bytes, bad flags, a negative or oversize limit, an inverted range, or an object deeper than 8 levels (an element object of a kind 10 field counts as one level). A failed add changes nothing. An optional field may be absent or null; a nullable field must be present but may be null.

The getters (`jd_get_int`, `jd_get_float`, `jd_get_bool`, `jd_get_str_into`, `jd_get_str`, `jd_has` (present and not null), `jd_is_null`, `jd_arr_len`, `jd_arr_int`, `jd_arr_float`, `jd_arr_str_into`) answer 0, 0.0, false or "" (and false from the `_into` forms, leaving the output unchanged) for an error status, an absent or null field, a field of another kind, a field id out of range and an index out of range. The status is `jd_ok`, `jd_err`, `jd_err_field`, `jd_err_offset`. A `Bytes` that is not a slots buffer (`bytes_new(0)`, a text) answers `jd_ok` false, `jd_err` 8, field and offset -1 and zero values from every getter. A schema with no fields (`jd_schema(1)` and no adder) is valid: `{}` decodes, every key is unknown.

### Array cursor

For sequential reads over any array field (kinds 6, 7, 8 and 10), an integer cursor visits every element in O(1) per step with no allocation:

- `jd_arr_first(o, f)` returns a cursor at the first element of array field `f`, or -1 when `o` is in error or not a slots buffer, or `f` is absent, null, empty, out of range, or not an array field.
- `jd_arr_next(o, f, cur)` advances `cur` to the next element of array field `f` in O(1), or returns -1 at the end of the array or when `o`, `f`, or `cur` is invalid.
- `jd_arr_cursor_int(o, f, cur)` returns the `Int` at `cur` (0 when invalid or not kind 6).
- `jd_arr_cursor_float(o, f, cur)` parses and returns the `Float` at `cur` (0.0 when invalid or not kind 7).
- `jd_arr_cursor_str_into(o, f, cur, out)` appends the bytes of the `Str` at `cur` to `out` (false and `out` unchanged when invalid or not kind 8).
- `jd_arr_cursor_obj_into(o, f, cur, e)` clears `e` and fills it with the element object at `cur` as a slots buffer with schema ids (false and `e` empty when invalid or not kind 10).

A worked schema and constructor (the schema of `examples/json_typed.cm`, which a test runs on both engines):

```
fn schema(): Bytes {
    var sc = jd_schema(8);
    discard jd_add_int(sc, -1, "account", 0);
    discard jd_add_str(sc, -1, "ts", 0, 24);
    discard jd_add_int(sc, -1, "amount", 0);
    discard jd_add_str(sc, -1, "country", 0, 2);
    discard jd_add_str(sc, -1, "note", 1, 16);
    let meta = jd_add_obj(sc, -1, "meta", 0);
    discard jd_add_str(sc, meta, "channel", 0, 8);
    discard jd_add_ints(sc, meta, "tags", 0, 4);
    sc
}
```

The ids are 0 to 7 in that order. The caller builds its struct from the slots after `jd_ok(o)` (the same example):

```
struct Txn { account: Int, amount: Int, country: Str, note: Str, channel: Str }

fn txn_of(o: borrow Bytes): Txn {
    Txn { account: jd_get_int(o, 0), amount: jd_get_int(o, 2), country: jd_get_str(o, 3), note: jd_get_str(o, 4), channel: jd_get_str(o, 6) }
}
```

### Array of objects

`jd_add_objs(sc, parent, key, flags, max_count)` adds a field of kind 10 (parent -1 or an Obj field; `max_count` 0 to 1,048,576; the same flags and refusals as the other array adders; the elements kept never take the slots buffer past 16,777,216 bytes, whatever `max_count` is, else `Limit` at the element that would not fit, section 2). The element fields are added with the kind 10 field as their parent and are scalar fields only: Int, ranged Int, Float, Bool and Str. Under a kind 10 parent the adders answer -1 for an Obj, for an array of any kind and for another kind 10 field. `jd_arr_len(o, f)` answers the element count as for kinds 6 to 8. `jd_arr_obj_into(o, f, i, e)` clears `e` and fills it with element i as a slots buffer in which every element field has its own schema id, so the getters read it with the ids the adders returned: `jd_get_int`, `jd_get_float`, `jd_get_bool`, `jd_get_str_into`, `jd_get_str`, `jd_has`, `jd_is_null`, `jd_ok` (and `jd_err` answers 0). It answers false and leaves `e` empty for a field that is not a present array of objects (a scalar, an element field, an absent or null array, an id out of range, a `Bytes` that is not a slots buffer, a status that is an error) and for an index out of range or negative. Finding element i by index (`jd_arr_obj_into`) reads i header words, so random-index access is O(i) as for Float and Str arrays; sequential access through `jd_arr_first`, `jd_arr_next` and `jd_arr_cursor_obj_into` advances in O(1) per element (B-1597). During decoding, element packing (`_jd_pack`) walks only the fields present in the current element rather than all schema fields. The fields of the element are in the slots of `e` at 32 + 24 * id, the same layout as the document, with `e` sized for all the fields of the schema. Rows mode needs no change: a row may hold an array of objects.

```
let it = jd_add_objs(sc, -1, "items", 0, 100);
let sku = jd_add_str(sc, it, "sku", 0, 12);
let qty = jd_add_int(sc, it, "qty", 0);
...
var e = bytes_new(0);
var cur = jd_arr_first(o, it);
while cur >= 0 {
    if jd_arr_cursor_obj_into(o, it, cur, e) {
        total = total + jd_get_int(e, qty);
    }
    cur = jd_arr_next(o, it, cur);
}
```

A mismatch between the struct and the schema is found by a test, not by the compiler, until a derive exists.

## 4. Decoding one document

`let o = jd_decode(sc, body, 0);` then `jd_ok(o)` and the getters. The status words are the first 32 bytes of `o`. `jd_decode` copies the body into a reader window (so a body is at most 1,048,576 bytes); for a larger document, feed chunks into a `std/jsonstream.cm` reader (`jsr_new` / `jd_rows_new`) and step `jd_stream_new(false)` with `jd_stream_next` (section 5).

## 5. Rows mode and multi-window streaming

`jd_rows_open(body, multi)` makes a rows reader over a body that is a top-level array of objects, or with `multi` true several top-level objects (concatenated or one per line). `jd_rows_next(r, sc, o, flags)` decodes the next element into the reused slots `o` and answers 1 (a row), 2 (a row rejected by a rule of section 1: `o` carries the code, field and offset, the rest of that object is skipped by depth and the next call goes on), 0 (the end, and again on every later call), or -1 (the reader failed: bad JSON syntax, a body that is not an array, bytes after the array, a bad schema; the error is sticky, `o` carries it). An element that is not an object is a rejected row (`Type`, field -1). Offsets are absolute in the body. Only a syntax error ends the stream, so an ETL loop counts rejected rows and keeps reading.

Two additions to the design note: `jd_rows_new(window, multi)`, `jd_rows_feed(r, chunk, off, n)` and `jd_rows_end(r)` build the reader from pieces, so a program that generates or reads its input in chunks need not hold the whole body besides the reader (for `jd_rows_next`, the whole body must still fit the window, because `jd_rows_next` does not pause mid-row). A token over 4,096 bytes or a nesting over the limit (the top-level array counts as a container) ends the stream with -1, it is not a rejected row.

### Resumable multi-window decoder (`jd_stream_new`, `jd_stream_next`)

For bodies or row streams larger than the 1,048,576-byte window (B-1142 second half), `jd_stream_new(rows)` allocates a resumable decoder state `st` (160 bytes, growing at most once up to `160 + n * 4` <= 4,256 bytes when a kind-10 array of objects is decoded) and `jd_stream_next(r, st, sc, o, flags)` drives decoding over any `std/jsonstream.cm` reader `r` (`jsr_new` or `jd_rows_new`) into the single reused slots buffer `o`:

- `3` (`NEED_MORE`): `jsr_next(r)` returned `0` mid-stream or mid-token. All decoder state stays in `st` and partial slots in `o` are preserved without reset. The caller feeds more bytes with `jsr_feed`/`jd_rows_feed` (or calls `jsr_end`/`jd_rows_end` at EOF) and calls `jd_stream_next` again with the same `r`, `st`, `sc`, `o`, and `flags`. Window refill boundaries that split inside a string token (including `\"`, `\uXXXX`, and UTF-16 surrogate escapes), inside a number token (sign, digits, fraction, exponent, or before its trailing delimiter), inside nested objects/arrays, or inside a skipped unknown value or rejected row resume without `Syntax` errors or data loss.
- `1`: a valid object (`rows == false`) or row (`rows == true`) is decoded into `o` (`jd_ok(o)` is true).
- `2`: an object or row was rejected by a schema rule (`o` holds the error code, field, offset, and unknown-key name for code 6; in `rows` mode the rest of the row is skipped by depth, pausing with `3` if needed, and the next call continues with the next row).
- `0`: end of stream (sticky).
- `-1`: fatal stream, syntax, non-array top-level (array rows mode), trailing bytes, or bad-argument error (sticky; `o` holds the error status).

Peak memory while streaming >1 MiB / >3 MiB rows stays bounded at the single `std/jsonstream.cm` window (`224 + window + 1` bytes) plus the one reused slots buffer `o` and the fixed `st` state, independent of total stream length. `prototype/tests/testing/std/jsondecode_332_rows.cm` verifies split string escapes and numbers across a 64-byte window, a >1 MiB single document, and a >3 MiB rows stream across multiple 65,536-byte windows identically on interpreter and C.

The statuses after a reader failure (code, field, offset as in the table of section 1; the field is -1 in every row), checked row by row by `prototype/tests/testing/std/jsondecode_419_edges.cm` (unit "the later-call statuses of rows mode and the over-window statuses"; B-1670 fixed non-array bodies to repeat their Type status and offset instead of changing to status 8). The answer of every call in the table is -1 unless it says otherwise.

| Case | Body | First call: code, offset | Later calls: code, offset |
|---|---|---|---|
| not an array | `5` | 2 (Type), 0 | 2, 0 (the same) |
| not an array | `{"id":1}` | 2 (Type), 0 | 2, 0 (the same) |
| bytes after the array | `[]x` | 1 (Syntax), 2 | 1, 2 (the same) |
| bytes after the array | `[] []` | 1 (Syntax), 3 | 1, 3 (the same) |
| bytes after the array, after a row | `[{"id":1}]x` | the answer is 1 (the row); the next call is -1 with 1 (Syntax), 10 | 1, 10 (the same) |
| empty body | (0 bytes) | 1 (Syntax), 0 | 1, 0 (the same) |
| blank body | a space and a line feed (2 bytes) | 1 (Syntax), 2 (the end of the white space) | 1, 2 (the same) |
| body over the window | 1,048,577 bytes | 8, 0 (the reader is in error from `jd_rows_open`) | 8, 0 (the same) |

Reading the table: every sticky reader failure—a body that is not an array (Type at the first token), bytes after the array, an empty or blank body, a byte order mark, and a body over the window—keeps the status code and offset of the first call on every later call. A body over 1,048,576 bytes is status 8 at offset 0 in rows mode, while `jd_decode` answers Limit (code 7) at offset 1,048,576 for the same body (row "decode over the window" of the test); a body of exactly 1,048,576 bytes is inside the window. A byte order mark before the array is Syntax at offset 0 on the first call and on every later call, as it is for `jd_decode`.

Reading element i by index of a Float array or of a Str array (`jd_arr_float`, `jd_arr_str_into`), and finding element i of an array of objects (`jd_arr_obj_into`), is O(i): it walks the i length words before it. An Int array (`jd_arr_int`) is O(1). A plain indexed loop over all elements of a Float or Str array is therefore quadratic (29,994 Float elements took 2.5 s on C, -O1, ASan; lane 332a, N8, lanes/done/332a-VALIDATION.md; and on the lane 419 base 20,000 and 40,000 Float elements took about 0.7 s and 2.1 s via `--run-c`). For sequential loops over Float, Str, and object arrays, use the cursor (`jd_arr_first`, `jd_arr_next`, `jd_arr_cursor_float`, `jd_arr_cursor_str_into`, `jd_arr_cursor_obj_into`), which advances in O(1) per element so a full pass is linear (B-1597; `prototype/tests/testing/std/jsondecode_418_objs.cm` verifies deterministic 2,000-element cursor traversal on Float, Str, and kind-10 object arrays).

## 6. What is not built

- An element that holds an object or an array (an array of arrays, an object inside an element), a map with keys the schema does not name, a union (`oneOf`). The array of objects is built (kind 10, section 3) for scalar element fields only; DECISIONS 117.418 gives the reversal trigger.
- Classified-field wrapping (the wrapper types of R-DER-7 for decoded values): the library returns plain slots.
- A derive (`derive JsonDecode for T`): it would expand into the `jd_add_*` calls and the constructor above (docs/design/JSON_DECODE_DESIGN.md section 5).
- A JSON encoder over the same schema (the writer side is the `js_w_*` functions of std/json.cm).
- A `Float` getter that does not parse again, and non-finite numbers (B-1013).
