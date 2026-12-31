# STD_OBS: a JSON-line logger, counters, gauges and fixed-bucket histograms, request ids, the owner riverflow and a metrics endpoint

Status: current
Area: std
Covers: std/obs.cm, prototype/tests/obs_349.rs, prototype/tests/obs_349, prototype/tests/host/obs_349_server.cm, prototype/tests/testing/std/obs_349_log_t.cm, prototype/tests/testing/std/obs_349_reg_t.cm, examples/obs_logging.cm

**The endpoint has no authentication and no TLS: it is for a private network (BANKING_FRAMEWORK 2.4), bound to the loopback address unless the operator binds elsewhere. Protecting it with mutual TLS is wave 2.**

Lane 349 (B-972, DECISIONS 117.349; design: docs/design/OBSERVABILITY_DESIGN.md). One pure-Caiman flat file of package `std`, `std/obs.cm`, run by both engines; prefix `obs_` for the 42 public functions and `_obs_` for the private ones; no builtin, keyword, effect or error code is added and no other std file is edited. The endpoint is an application of the server toolkit (docs/spec/STD_HTTP.md), not a library function. Built, not validated by its own lane: the validator result is in lanes/done/349-HANDOFF.md.

## 1. The guarantee and its limits

**What the type system gives.** The field functions of the logger (`obs_f_str`, `obs_f_int`, `obs_f_bool`) take a `Str`, an `Int` and a `Bool` and nothing else: there is no `Bytes` field (a `Bytes` is not `Loggable`) and no generic field. Since lane 342 a `Classified[Str]` is a different type from `Str`, so giving one to `obs_f_str` is `error[E1401]` at compile time (`prototype/tests/obs_349/classified_field.cm.txt`, run by `cargo test --test obs_349 logger`: the same program with a plain `Str` compiles and prints a line).

**What it does not stop.** A program that calls the audited reveal (`cls_reveal_str`) and logs the result is logging a value it chose to release, and the reveal wrote an audit entry. The logger does not scan strings for card numbers or any other pattern: scrubbing is a heuristic, not a guarantee, and is not built. A `Str` that was never classified is logged as it is. The guarantee is "a classified value cannot reach a log line by a mistake the compiler can see", and no more.

**Other limits stated here.** The metrics text and the health body hold only numbers the program keeps; the endpoint never copies a request header, a request body or a classified field (the endpoint test sends a marker in a header and in a body and finds it in no answer). Request ids are for correlation: they are neither random nor secret. Metrics may be lost under overload (section 6); the audit log is a different library with a blocking channel (std/audit.cm).

## 2. The log line

A line is built in a `var Bytes` the caller owns (`io_w_new(n)`; `obs_log_begin` clears it first, so one buffer holds one line and can be reused), written to stdout with `raw_line(w)` or appended to a file. The calls: `obs_log_begin(w, level, ts_ms, msg)`, then any of `obs_f_rid(w, rid)`, `obs_f_int(w, key, n)`, `obs_f_str(w, key, s)`, `obs_f_bool(w, key, b)`, then `obs_log_end(w)`. `obs_level_ok(min, level)` is the filter (debug 10, info 20, warn 30, error 40; a level of 10 or less prints `debug`, over 30 prints `error`). An example line of `examples/obs_logging.cm`:

```
{"ts":1700000000002,"level":"warn","msg":"slow \"upstream\"","who":"bob","n":1800,"ok":false}
```

- **Key order** is `ts`, `level`, `msg`, then `msg_truncated` (only when the message was cut), then `rid` (only if `obs_f_rid` was called right after the begin), then the fields in call order, then `truncated` (only when a field did not fit). `ts` is an integer of milliseconds (the library takes the time as an argument and reads no clock).
- **Strings** are escaped as JSON by `js_w_str` of std/json.cm: quote, backslash, `\n`, `\r`, `\t`, and `\u00xx` for any other byte below 0x20; other bytes, 0x7F included, are written as they are. A byte that is not part of a well-formed UTF-8 sequence (RFC 3629) is written as U+FFFD, one per byte: a `Str` is valid UTF-8 except when `arg()` made it in a C binary (the interpreter stops on such an argument), and a test feeds ill-formed bytes that way. Every line is valid JSON.
- **Keys** must match `[a-z][a-z0-9_]{0,31}`, must not be one of `ts`, `level`, `msg`, `rid`, `truncated`, `msg_truncated`, and must be unique within a line (the first accepted field wins). A field with a bad, reserved, or duplicate key writes nothing, does not cut the line, and its function answers `false`; the caller counts those, since the key is chosen by the program and never by input. Duplicate detection scans the already-written fields in the line buffer without allocating.
- **Limits.** A message is cut at 256 bytes, backing off over at most 3 continuation bytes so that valid text never ends inside a multi-byte sequence, and `,"msg_truncated":true` follows it. A complete line is pinned at most 4,079 bytes with its closing brace (`4,096 - 18 = 4,078` bytes before `}`): a field is written only when the line still leaves 18 bytes for `,"truncated":true}` after it (matching `obs_oracle.py` `LINE_MAX = 4096`, `RESERVE = 18`). The first field that would bring the line to 4,080..4,096 bytes or more (`4,079`+ bytes before `}`) is taken back, `,"truncated":true` is written, and every later field is refused, so a cut line is a prefix of the accepted fields plus `,"truncated":true}`, at most 4,096 bytes, and valid JSON. `obs_log_end(w)` answers `true` when neither cut happened; `obs_note_log(reg, complete)` adds a `false` to the registry's truncated-lines counter.
- **`obs_f_rid`** writes `,"rid":"<16 lower-case hex digits>"` and only right after the begin; after a field it writes nothing and answers `false`.
- **Cost and the prepared functions.** Every call appends to the caller's buffer. A `Str` can only be read through a temporary `Bytes`, so each `Str` argument (the message, a key, a string value) costs one allocation that is freed at once: `peak_live_bytes` does not grow with the number of lines, `allocs` does (5 per line of the memory test). For a hot path, `obs_key(name)` makes a key once (an empty `Bytes` when the name is refused), `obs_log_begin_b(w, level, ts, msg)` takes the message as `Bytes`, and `obs_f_int_b` and `obs_f_bool_b` take the prepared key; with `obs_f_rid` such a line allocates nothing (`allocs` 20 at 10^4 and at 10^6 lines in the memory test). Values stay `Str`, `Int` and `Bool`: only the message and the keys can be `Bytes`, and a `Classified` value cannot become `Bytes`.

## 3. The registry

`obs_reg_new(max_metrics)` allocates one `Bytes` for 1 to 64 metrics (a value outside the range is clamped): 64 header bytes and 384 bytes per metric. Updates never allocate.

- **Names** match `[a-zA-Z_:][a-zA-Z0-9_:]*`, at most 64 bytes, and may not start with `caiman_obs_`. `obs_counter`, `obs_gauge` and `obs_histogram` answer an id (0, 1, 2, ... in registration order) or -1 when the name is bad, the registry is full, or the name exists with another kind. Registering the same name and kind again answers the same id, also when the registry is full; a histogram with other bounds is -1.
- **Counters** (`obs_inc`, `obs_add`) take a whole number that is not negative and stop at 2^62. **Gauges** (`obs_set`) hold any whole number from minus 2^62 to 2^62 (a value outside is clamped). There is no `Float` anywhere.
- **Histograms** have 1 to 16 bounds, strictly ascending, none negative, in the unit the caller chooses (`obs_bounds_ms()` is `1 2 5 10 25 50 100 250 500 1000`), and an implicit `+Inf` bucket. `obs_observe(reg, id, v)` counts `v` (not negative) in the first bucket whose bound is at least `v` (a value equal to a bound is in that bucket), adds `v` to an integer sum and 1 to the count; sums, counts and bucket counts stop at 2^62. There are no quantiles: the scraper derives them.
- **Bad updates** are ignored and counted by `obs_bad(reg)`: an id out of range, a counter operation on a gauge or the reverse, a negative add or observation, a message with an unknown op.
- **Readers** for tests and programs: `obs_value`, `obs_kind` (1 counter, 2 gauge, 3 histogram, 0 none), `obs_count`, `obs_hist_count`, `obs_hist_sum`, `obs_hist_bucket(reg, id, i)` (not cumulative; i equal to the number of bounds is `+Inf`; -1 out of range), `obs_lost`, `obs_log_truncated`.

## 4. The text exposition

`obs_w_metrics(w, reg)` appends the Prometheus text exposition format, version 0.0.4 (`Content-Type: text/plain; version=0.0.4; charset=utf-8`), verified against the official Prometheus 0.0.4 specification (LF-terminated lines with a trailing `\n` and no `\r`, optional `# HELP` and at most one `# TYPE name counter|gauge|histogram` line preceding each family's samples, `[a-zA-Z_:][a-zA-Z0-9_:]*` metric names, cumulative `name_bucket{le="..."}` samples in ascending numeric order ending with `le="+Inf"` equal to `name_count`, `name_sum`, and `name_count`). For each metric in registration order: `# TYPE name counter|gauge|histogram`, then `name value`, or for a histogram `name_bucket{le="B"} N` per bound with cumulative counts, `name_bucket{le="+Inf"} N`, `name_sum S` and `name_count N`. `le` is the only label. Three self-metrics always follow: `caiman_obs_bad_updates_total`, `caiman_obs_log_truncated_total` and `caiman_obs_lost_updates_total`. The caller reserves room: `obs_metrics_room(reg)` is an upper bound of the bytes written (it grows with the metrics, 64 at most), and the function answers `false` and writes nothing when the capacity of `w` has less than that left. The full text of an example run is the second half of `examples/obs_logging.expected`.

## 5. Request ids

`obs_rid_new(seed)` makes the generator state (16 bytes) and `obs_rid_next(gen)` answers the next id: the counter plus the seed, taken through a bijection of the 62-bit numbers (four Feistel rounds). Ids are distinct for 2^62 calls (the test draws 10^6 and finds 10^6 distinct), nonnegative, below 2^62, and neither random nor unpredictable. `obs_rid_hex(w, rid)` appends the 16 hex digits. An id travels as an `Int` in the message a request already carries; the example passes one through two channels and three riverflows and finds it in the log line of each, in order.

## 6. The owner riverflow, the messages and lost updates

One riverflow owns the registry; the others send it packed `Int` messages on a `Fail` channel (`ch_int_try_new`).

| Field | Bits | Meaning |
|---|---|---|
| id | 16 (bits 44 to 59) | the metric id |
| op | 4 (bits 40 to 43) | 1 add, 2 set, 3 observe, 4 report lost updates, 14 stop, 15 snapshot request |
| value | 40 (bits 0 to 39) | unsigned 40-bit value; `obs_msg` clamps silently to `0 .. 2^40 - 1` (not counted in `obs_bad`) |

`obs_msg(id, op, v)` packs one message, clamping each field silently to its bit width before `obs_apply` sees it (`id` to `0 .. 65535`, `op` to `0 .. 15`, `v` to `0 .. 2^40 - 1`). Because `obs_msg` clamps the 40-bit value field before packing, any update with `v > 2^40 - 1` (such as a counter add above `2^40 - 1`) is silently lowered to `2^40 - 1` and any negative `v` is silently raised to `0`; neither is refused or counted in `obs_bad` (unlike direct `obs_add`/`obs_observe` calls with negative values, which increment `obs_bad`, or direct `obs_add` with values above `2^40 - 1`, which add the full value up to the `2^62` saturation limit). `obs_apply(reg, m)` unpacks the 40-bit value (`0 .. 2^40 - 1`) and applies one message, answering its op (pure, testable without channels; only a negative `m`, an unknown op, or an id/kind mismatch increments `obs_bad`). `obs_serve(inbox, reply, reg)` is the owner loop (it takes the registry, answers op 15 with the rendered text on the `Channel[Bytes]` `reply`, ends on op 14).

**The lost-update rule.** `obs_send(ch, m, lost)` sends an update. A full `Fail` channel makes it answer `false` and add 1 to the caller's `lost`; metrics may drop under overload and must never stall a request. After a send that succeeds, a non-zero `lost` is reported to the owner as one op 4 message (the next send does it again if the channel was full), and `obs_flush(ch, lost)` reports the rest, yielding to the other riverflows until the channel takes it. The owner adds it to `caiman_obs_lost_updates_total`, so loss is visible and exact: in the owner test three workers send 3,000 updates through a channel of capacity 8 and the owner's counter equals the sum of the accepted values while its lost count equals the number lost. `obs_snapshot(inbox, reply)` and `obs_stop(inbox)` are control messages and are never lost: they are sent until the channel takes them. The audit channel of BANKING_FRAMEWORK 2.3 is the opposite (it blocks) and is not this library.

**Snapshot reply ordering.** `obs_serve(inbox, reply, reg)` sends every op 15 snapshot answer onto its single `reply` channel (`Channel[Bytes]`), and `obs_snapshot(inbox, reply)` sends op 15 then calls `recv(reply)`. Because `reply` is shared across every request sent to that owner, concurrent `obs_snapshot` calls sharing one `reply` channel can swap replies (one riverflow's `recv(reply)` can take the snapshot rendered for another caller). Callers must therefore either use a single dedicated caller on `reply` (a dedicated reply channel per caller) or serialize `obs_snapshot` calls with a mutex—as the HTTP endpoint in `prototype/tests/host/obs_349_server.cm` does (`mx_lock(mx); out = obs_snapshot(upd, reply); mx_unlock(mx);`).

## 7. The endpoint

`prototype/tests/host/obs_349_server.cm` (C backend only) is the pattern: an acceptor under the permits rule of std/httpnet.cm, a riverflow per connection with `hn_read_request`, a `match` on `Route`, `hn_respond`, the owner above, and the drain. `GET /metrics` answers 200 with `Content-Type: text/plain; version=0.0.4; charset=utf-8`; `GET /health` answers 200 `{"status":"ok"}` as `application/json`; `HEAD` is answered like `GET` without a body; another method on these paths is 405 with `Allow: GET, HEAD`; another path is 404; a request line over the limit of lane 333 is refused by the toolkit (414 for 9,005 bytes). The test program adds `POST /stop` as its drain trigger; an endpoint in production does not have it. The program listens with `tcp_listen_at("127.0.0.1", port)`.

## 8. What is not built, and not claimed

Labels and per-label series, summaries and quantiles, exemplars, tracing spans, log shipping, rotation and retention, process and runtime metrics (the builtin `runtime_stat` of lane 373 exists, and no bridge to the registry is built: finding), pattern scrubbing of secrets, `Float` values, timers, authentication and TLS for the endpoint, a `Bytes` log field, any performance claim (the instruction counts of the test are a sanity line on one host).

## 9. Differences from the goal and the design note

1. `obs_log_end` answers whether the line is complete; a skipped field is reported by the `Bool` its `obs_f_*` call answers (the goal said "counted by `obs_log_end`'s result").
2. A cut message is marked `msg_truncated`, not `truncated` (two markers keep the line-cut state readable from the buffer alone).
3. The string escape is `js_w_str` (lane 420), which replaces ill-formed bytes with U+FFFD; the corpus of 200 lines is valid text, and the ill-formed cases come from `arg()` in a C binary (a `Str` made in the interpreter is always valid UTF-8).
4. A third self-metric, `caiman_obs_lost_updates_total`, carries the op 4 reports.
5. Only the message and the keys may be `Bytes` (the prepared functions of section 2, four extra public items), because the `Str` log functions allocate one temporary per `Str` argument and the goal's memory check needs a line that allocates nothing; a string value is still a `Str` and still costs one allocation.
