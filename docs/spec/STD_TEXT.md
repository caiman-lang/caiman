# std/text: text helpers over Bytes and Str

Status: current
Area: std
Covers: std/text.cm, std/data.cm, std/io.cm, prototype/tests/testing/std/text_304_search_trim_t.cm, prototype/tests/testing/std/text_304_split_join_t.cm, prototype/tests/testing/std/text_304_utf8_t.cm, prototype/tests/testing/std/text_304_str_t.cm, prototype/tests/testing/std/text_304_numbers_t.cm, prototype/tests/testing/std/text_304_dates_t.cm, prototype/tests/testing/std/text_304_nostop_t.cm, prototype/tests/testing/std/text_1097_casefold_t.cm, examples/text_report.cm

`std/text.cm` (lane 304, B-964, DECISIONS 117.304) adds the text operations that every parser re-writes: searching from the end and for any of several bytes, trimming, splitting on a separator of any length, joining, replacing, ASCII case-insensitive compare, UTF-8 scalar helpers, `Str` wrappers, integer parsing in any radix, fixed-decimal `Float` text, and ISO 8601 date and timestamp text. It is written in Caiman, runs on both engines, adds no builtin, keyword, effect or error code, and edits no other std file. `import std.text;` gives all of it. No performance claim is made.

## 1. The one rule: bytes, not characters

Every offset, length and index in `std/text.cm` is a **byte offset**, as `len(Str)`, `bytes_len` and `slice` are. Searching, splitting, trimming and replacing compare bytes. UTF-8 is self-synchronising, so a valid UTF-8 needle found in valid UTF-8 text starts and ends on scalar boundaries: byte search is correct for valid text. On ill-formed bytes the functions still work on bytes and never claim scalars. Anything that needs scalars is a separate function named `text_u8_*` (or `text_str_chars`) and takes or answers byte offsets of scalar starts: `text_u8_nth(b, n)` is the byte offset of the n-th scalar and `text_u8_count` is the number of scalars. `text_eq_ignore_case` keeps ASCII-only folding (A to Z); Unicode 1-to-1 simple case folding is provided separately by `text_u8_fold`, `text_u8_fold_table`, `text_u8_fold_in`, and `text_u8_eq_ignore_case` (B-1097). Normalisation and display width are not built (backlog).

Example (`text_304_str_t.cm`): `len("héllo, wörld")` is 14 bytes and `text_str_chars` counts 12 scalars.

```
check text_str_chars("héllo, wörld") == 12;
```

**No stop on a bad argument.** A `text_` function given an offset or length that is negative or outside the buffer never stops the program. It answers -1 for a position, `None` for an `Option`, `false` for a `Bool` or an empty result (the way `bytes_parse_float` does, R-FLT-8). The only stops are the ones inside builtins that act on the caller's own buffer (capacity of `bytes_push_*`, E1410 at 2^28 bytes). `text_304_nostop_t.cm` calls every function with -1, length plus 1, the `Int` extremes, a negative length and an empty buffer.

## 2. Which name to use

The old `tx_` and `bd_` names in `std/data.cm` stay as they are. Use them where the table says so.

| Need | Old name | New name | When to use which |
|---|---|---|---|
| Search forward | `bd_find(b, needle, from)` | (none) | `bd_find` is the forward search; a negative `from` is treated as 0 there |
| Search backward | none | `text_find_last` | last occurrence ending at or before a limit |
| First of several bytes | `bd_find_byte` (one byte) | `text_find_any` | a set of bytes; a negative `from` answers -1 |
| Contains, count | none | `text_contains`, `text_count` | `text_count` does not overlap matches |
| Compare ignoring case | `tx_to_lower` then `==` (copies) | `text_eq_ignore_case` | no copy; ASCII only |
| Trim | `tx_skip_space`, `tx_trim_end` (bytes 9, 10, 13, 32) | `text_trim_lo`, `text_trim_hi`, `text_trim` | the new ones also trim 11 and 12 (bytes 9 to 13 and 32) and check the range |
| Split on one byte | `tx_field_end`, `tx_field_count` | `text_split_next` | works for a separator of any length |
| Split into fields | none | `text_split_all`, `text_join` | fields are a `vb_` vector |
| Replace | none | `text_replace_all` | left to right, no overlap |
| Decimal `Int` from text | `tx_parse_int` (strict, no `+`) | `text_parse_int_radix` | any radix 2 to 36, `-` or `+` sign |
| `Float` from text | `parse_float`, `bytes_parse_float` | (none) | builtins, unchanged |
| `Float` to text | `print` only | `text_w_float_fixed` | exactly 0 to 9 decimals |
| UTF-8 checks | `js_str_end` (inside a JSON string only) | `text_u8_*` | public, on any buffer |
| Write numbers | `io_w_int`, `io_w_int_zpad` | (none) | used by the new writers |
| Dates | none | `text_date_parse`, `text_w_date`, `text_ts_parse`, `text_w_ts` | integer days and milliseconds; no clock is read |

## 3. Search

- `text_find_last(b, needle, before): Int` is the start of the last occurrence of `needle` that ends at or before `before` (a `before` above the length counts as the length); -1 when there is none or `before` is negative. An empty needle is found at the clamped limit.
- `text_find_any(b, set, from): Int` is the first position at or after `from` of any byte of `set`; -1 when none, when `set` is empty, or when `from` is negative or not below the length.
- `text_contains(b, needle): Bool` (an empty needle is contained everywhere) and `text_count(b, needle): Int` (non-overlapping, left to right; 0 for an empty needle).
- `text_eq_ignore_case(a, b): Bool` folds A to Z only. `É` and `é` differ.

Examples (`text_304_search_trim_t.cm`):

```
check text_find_last(aaa, aa, 3) == 1;
check text_find_any(a, bs("lo"), 3) == 3;
check text_count(bs("aaa"), bs("aa")) == 1;
check text_eq_ignore_case(bs("Hello"), bs("hELLO"));
```

## 4. Trim

- `text_trim_lo(b, lo, hi): Int` is the first position in `[lo, hi)` that is not whitespace (bytes 9 to 13 and 32); `hi` when all of it is whitespace; -1 when the range is not inside the buffer. No copy.
- `text_trim_hi(b, lo, hi): Int` is one past the last non-whitespace byte; `lo` when all is whitespace; -1 for a bad range.
- `text_trim(b): Bytes` is the copy without both ends.

```
check text_trim(bs("  hi  ")) == bs("hi");
```

## 5. Split, join, replace

- `text_split_next(b, pos, sep): Int` is the end of the field that starts at `pos`: the position of the next `sep` at or after `pos`, or the length of `b` for the last field. The next field starts at the result plus the length of `sep`. -1 when `pos` is outside `[0, len]`. An empty `sep` never matches. This is the zero-copy iterator.
- `text_split_all(b, sep, limit): Bytes` is a `vb_` vector (`vb_len`, `vb_get`) with one more field than separators, so `"a,b,"` gives `a`, `b` and an empty field. A `limit` above 0 stops after that many fields and the last holds the rest; 0 means no limit. **An empty `sep` or a negative `limit` gives a `Bytes` of length 0, which is not a `vb_` vector: test `bytes_len` before `vb_len`.** The vector is sized for the text, so it never reports full.
- `text_join(v, sep): Bytes` joins the items of a `vb_` vector; an empty vector, a damaged one, or the length-0 answer above gives an empty `Bytes`. For a non-empty `sep`, `text_join(text_split_all(t, sep, 0), sep)` equals `t` (200 generated texts, three separators, in `text_304_split_join_t.cm`).
- `text_replace_all(b, from, to): Bytes` replaces non-overlapping occurrences left to right and does not scan the replacement again; an empty `from` gives a copy.

```
check parts("aaa", "aa", 0) == bs("|a|");
check parts("a,b,c", ",", 2) == bs("a|b,c|");
check text_join(v, bs("::")) == bs("a::bb::c");
check text_replace_all(bs("aaa"), bs("aa"), bs("b")) == bs("ba");
```

(`parts` is the test's helper that writes each field followed by a bar.)

## 6. UTF-8 scalars (RFC 3629)

A scalar is well-formed when it is one of: `00-7F`; `C2-DF 80-BF`; `E0 A0-BF 80-BF`; `E1-EC 80-BF 80-BF`; `ED 80-9F 80-BF`; `EE-EF 80-BF 80-BF`; `F0 90-BF 80-BF 80-BF`; `F1-F3 80-BF 80-BF 80-BF`; `F4 80-8F 80-BF 80-BF`. That excludes overlong forms, the surrogates U+D800 to U+DFFF and everything above U+10FFFF. `text_304_utf8_t.cm` classifies 68 byte sequences (29 valid, 39 invalid) against this table.

- `text_u8_valid(b): Bool`.
- `text_u8_valid_prefix(b, lo, hi): Int` is the length of the longest prefix of `[lo, hi)` that is valid and ends on a scalar boundary; -1 for a range outside the buffer. A chunk reader keeps the bytes after the prefix (an incomplete tail of up to 3 bytes) for the next chunk. A longer rest, or one that starts with a byte that cannot start a scalar, is ill-formed.
- `text_u8_count(b): Int` is the number of scalars; -1 when `b` is not valid.
- `text_u8_nth(b, k): Int` is the byte offset where scalar `k` (from 0) starts; the length of `b` when `k` is the count; -1 when `k` is negative, past the count, or the bytes there are ill-formed.
- `text_u8_next(b, pos)` is the offset after the scalar at `pos`; `text_u8_prev(b, pos)` is the start of the scalar that ends at `pos`; both are -1 for a position that is not a scalar boundary, outside the buffer, or (for `next`) at the length.
- `text_u8_at(b, pos): Int` is the scalar value at `pos`, or -1.
- `text_u8_put(w, cp): Bool` appends the UTF-8 bytes of `cp`; false, with nothing written, for a surrogate, a negative value or a value above U+10FFFF.
- `text_u8_fold_table(): Bytes` builds the packed Unicode 1-to-1 simple case-folding table (**202** 8-byte run entries = **1,616 bytes**, covering all **1,481** Unicode `CaseFolding.txt` `C`+`S` pairs across `U+0000..U+10FFFF`, including ASCII, Latin-1, Latin Extended, Greek, Cyrillic, and special singletons such as `U+017F -> s`, `U+212A -> k`, `U+00B5 -> U+03BC`, and `U+03C2 -> U+03C3`; multi-scalar full-casefold expansions such as `U+00DF ß -> "ss"` and `U+0390`/`U+03B0` stay unchanged under 1-to-1 simple folding).
- `text_u8_fold_in(tbl, cp): Int` folds scalar `cp` by O(log N) binary search over a prebuilt `text_u8_fold_table()` with no allocation (`cp` unchanged if unmapped or out of range).
- `text_u8_fold(cp): Int` returns the Unicode simple case fold of scalar `cp` using a zero-allocation fast path for ASCII, Latin-1 (`0x80..0xFF`), Greek (`0x370..0x3FF`), and Cyrillic (`0x400..0x52F`), and `text_u8_fold_table()` for other blocks (`text_1097_casefold_t.cm` verifies a 500+ char Latin-1, Greek, and Cyrillic sample plus full table coverage against Python `str.casefold`).
- `text_u8_eq_ignore_case(a, b): Bool` compares two well-formed UTF-8 buffers scalar-by-scalar under `text_u8_fold`, allocating the fold table at most once when scalars outside the fast-path blocks appear (`false` on ill-formed UTF-8).

```
check text_u8_valid_prefix(hx("41c3"), 0, 2) == 1;
check text_u8_at(hx("e282ac"), 0) == 8364;
check text_u8_nth(t, 3) == 6;
```

(`hx` decodes a hex text with `tx_hex_decode`; `t` is the 6-byte text `41c3a9e282ac`.)

## 7. Str wrappers

`Str` has no slicing or indexing (R-TXT-1), so these copy.

- `text_str_slice(s, off, n): Option[Str]` is `None` when the range is outside the text or the cut falls inside a scalar. It agrees with `str_from_bytes` on all 120 cuts of `"héllo, wörld"` (93 `Some`, 27 `None`).
- `text_str_slice` and `text_str_trim` build their `Str` with `str_from_bytes`, whose result the C backend never frees (B-928): each call leaves one allocation live under `--leaks`, like a `Str` made by `+` (B-700). The tests of these two carry `// expect: leaks`.
- `text_str_find(s, needle, from): Int` (byte offset; -1 for a negative or too large `from`), `text_str_trim(s): Str`, `text_str_starts_with`, `text_str_ends_with`, `text_str_chars(s): Int`.

```
check is_some(text_str_slice(s, 0, 3), "hé");
check is_none(text_str_slice(s, 0, 2));
```

## 8. Numbers

- `text_parse_int_radix(b, off, n, radix): Option[Int]` reads an optional `-` or `+`, then digits of the radix (2 to 36, either letter case). The whole range must be digits: a space, a lone sign, an empty range, a digit not below the radix and any overflow give `None`. The smallest `Int` parses.
- `text_w_float_fixed(w, x, decimals): Bool` appends `x` with exactly `decimals` digits after the point (0 to 9, no point when 0). The value `x` times 10 to the power `decimals` is computed in `Float` arithmetic and rounded half away from zero (`round`, R-FLT-1). Because the product is a `Float`, a value within one unit in the last place of a tie can round the other way than its exact decimal expansion would (`0.045` with 2 decimals gives `0.05`, where C's printf gives `0.04`); exact ties that survive the multiplication round away from zero (`2.5` with 0 decimals gives `3`, `0.125` with 2 gives `0.13`); above about 2^52 the scaled product has a granularity of 0.5 or more and the same caveat applies (`73392897617150.125` with 2 decimals gives `73392897617150.12`). No sign is written when the rounded value is zero, so `-0.0` and `-0.4` with 0 decimals give `0`. False, with nothing written, for decimals outside 0 to 9, NaN, an infinity, or a scaled magnitude at or above 2^53.

```
check pi("1y2p0ij32e8e7", 36) == Some(9223372036854775807);
check fx(2.5, 0) == bs("3");
check fx(-0.0, 3) == bs("0.000");
```

The 46-row float table is written by hand from the rule; its 30 non-tie rows also equal a Python `'%.*f'` listing kept as a comment in `text_304_numbers_t.cm`.

## 9. Dates and timestamps

The calendar is the proleptic Gregorian one, years 0001 to 9999. A day number counts from 1970-01-01 (day 0, negative before); the supported range is -719162 (0001-01-01) to 2932896 (9999-12-31). A timestamp counts milliseconds since 1970-01-01T00:00:00Z. No clock is read; wall-clock time is a separate lane.

- `text_date_parse(b, off, n): Option[Int]` reads exactly `YYYY-MM-DD` (10 bytes), validates month and day with leap years, and answers the day number.
- `text_w_date(w, days): Bool` appends `YYYY-MM-DD`; false, with nothing written, outside the range.
- `text_ts_parse(b, off, n): Option[Int]` reads RFC 3339 `YYYY-MM-DDThh:mm:ss`, an optional fraction of 1 to 9 digits truncated to milliseconds, then `Z`, `+hh:mm` or `-hh:mm`. `T` and `Z` are upper case. Second 60 (a leap second), a missing zone and trailing bytes are `None`. The zone is subtracted: the answer is UTC.
- `text_w_ts(w, ms): Bool` appends `YYYY-MM-DDThh:mm:ss.mmmZ` (always `Z`, three fraction digits); a negative count floors to the day before; false outside years 0001 to 9999.

```
check dp("1900-02-29") is None;
check tp("1970-01-01T05:30:00+05:30") == Some(0);
check tp("1970-01-01T00:00:00.123456789Z") == Some(123);
check wd(19782) == bs("2024-02-29");
check wt(-1) == bs("1969-12-31T23:59:59.999Z");
```

(`dp`, `tp`, `wd` and `wt` are the test's helpers around the four functions.)

## 10. Limits and notes

- The package `std` exposes more than 200 items (lane 304 added 32 functions; the count in the handoff) and is held to its own `max_exposed = 1000` in `std/caiman.toml` (lane 340), so importing several std files does not trip W1501. `caiman-lint.toml` was not edited.
- Every function is O(n) in the bytes it reads; `text_find_any` and the splitter are per-byte loops (reason code `not-hot`; a bench row is filed only if a later lane finds them hot).
- `text_split_all` sizes its `vb_` vector as the text length plus 4 bytes per field and plus 8, so it reaches the E1410 limit of `bytes_with_cap` (2^28, a builtin stop) at about 54 million bytes of text with a one-byte separator on every byte, and nearer 2^28 bytes with sparse separators. `text_ts_parse` applies the zone offset after reading, so `0001-01-01T00:00:00+00:01` answers an instant before year 1 that `text_w_ts` then refuses.
- The full range of day numbers was also run once on the C engine by a scratch program (see the handoff); the gate runs a 4996-day stride sample and the first and last day of every month of years 1 to 9999 on both engines.
- `examples/text_report.cm` uses the split, trim, timestamp, radix, UTF-8 count, replace, join and fixed-decimal functions together; its output is `examples/text_report.expected`.
