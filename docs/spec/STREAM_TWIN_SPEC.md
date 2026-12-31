# STREAM_TWIN_SPEC: the keyed event-stream rules, specified so that a Rust or Java programmer can implement them without reading any other source (lane 384)

Status: current
Area: spec
Covers: bench/banking_evidence

A program that follows this page reads an event file, applies five classes of event handling, a bucketed sliding window per key, two idle-key sweeps and two fixed alert rules, and prints four kinds of output line. Two programs that follow it exactly print the same text for the same file. The page is written before the baseline programs of the pre-registration (`docs/measurements/BANKING_EVIDENCE_PREREGISTER.md`) so that they are not copies of the engine they are compared with. All integers below are mathematical integers; "/" is integer division of non-negative numbers, rounding down.

## 1. Program interface and configuration
The program takes the path of an event file and an optional `MAX_KEYS` (ASCII digits only, 1 to 1,048,576, default 4096). For any other `MAX_KEYS`, a missing argument or a file that cannot be read the behaviour is not specified by this page; the programs print a message on standard error and exit with status 2. It reads the file once, front to back, in file order, holding no more than a buffer of it at a time (and no queue of alerts that grows with the input), and when it ends standard output holds the text of section 9; it may write the alert lines before the end of the file. It reads no clock and no random source. The configuration is fixed except `MAX_KEYS`:

| name | value | meaning |
|---|---|---|
| `window_ms` | 60000 | width of the sliding window |
| `bucket_ms` | 10000 | width of one bucket; `window_ms` is a multiple of it |
| `lateness_ms` | 60000 | how far behind the newest time an event may be and still count |
| `idle_ms` | 600000 | how long a key may be silent before a sweep removes it |
| `max_ahead_ms` | 3600000 | how far ahead of the newest time an event may be |
| `max_keys` | `MAX_KEYS` | the most keys held at once |
| `sweep_every` | `max_keys` | events between two periodic sweeps |
| `vel_n` | 5 | velocity rule: window count needed |
| `out_min_events` | 5 | outlier rule: earlier events needed |
| `out_min_amount` | 20000 | outlier rule: smallest amount |
| `out_factor` | 5 | outlier rule: multiple of the earlier sum |
| `cooldown_ms` | 60000 | least time between two alerts of one key |

## 2. Input grammar
The file is a sequence of octets. A **line** ends at a line feed (LF, octet 10). A **terminated line** is a line that has its LF; the octets after the last LF of the file, if any, form an **incomplete line**: it is not processed, changes no counter and does not move the resume point.

For a terminated line, take the octets before the LF (the **body**). The **length rule**: if the body has more than 256 octets, counting a CR if there is one, the line is **unparsable** (a well formed line has at most 56 octets, 57 with its CR, so this rule changes no output; it lets a program drop the rest of a long line without keeping it). Otherwise, if the last octet of the body is a CR (octet 13), remove that one CR (only one; a second CR stays in the line). The remaining text is **well formed** when it is exactly three fields separated by two commas, each field being 1 to 18 ASCII digits and nothing else (no sign, no space, no other octet, leading zeros allowed). Anything else (an empty line, a lone CR, a letter, a missing or extra field, a field of 19 or more digits, a space, a NUL) is **unparsable**. The three fields are read as decimal numbers `key`, `ts` and `amount`; with 18 digits a field is below 10^18, which is below 2^62.

The **resume point** is the position, counted in octets from the start of the file, just after the LF of the last terminated line processed (0 when there is none).

## 3. Numeric limits
`key` must be 0 to 2^62 (4611686018427387904). `ts` is a time in milliseconds and must be 0 to 2^42 - 1 (4398046511103). `amount` must be 0 to 2^40 (1099511627776). Because a field has at most 18 digits, `key` is always within its limit; `ts` and `amount` may exceed theirs, and then the event is BAD (section 4). 2^62 and larger values cannot be written in 18 digits; such a line is unparsable.

## 4. State, the watermark and the order of the class tests
The program holds `max_ts` (none at the start), a table from `key` to a **key record** (at most `max_keys` records), the counters of section 9, and `events_since_sweep` (0 at the start). A **key record** holds the key's last event time `last_ts`, its last alert time `last_alert` (none at the start), its lifetime event count and lifetime amount sum (both 0), and its bucket history (section 5).

The **watermark** is `W = max_ts - lateness_ms` (it can be negative); there is none while `max_ts` is none. `max_ts` is the largest `ts` of an **applied** event, so `W` never decreases, and it changes only when an event is applied.

Every terminated line is handled in this order.
1. **Periodic sweep check**: if `events_since_sweep >= sweep_every`, run a sweep (section 6) now, with the watermark as it is before this line. Then add one to `events_since_sweep`. This happens for every terminated line, whatever its class below, the unparsable ones included.
2. Add one to `read`.
3. An unparsable line is BAD: `bad` goes up by one and nothing else changes. Otherwise the line is an event `(key, ts, amount)` and the first class that matches decides:
   1. **BAD**: `ts` above 2^42 - 1, or `amount` above 2^40 (or `key` above 2^62). Counter `bad`. No other change.
   2. **FUTURE**: `max_ts` is not none and `ts > max_ts + max_ahead_ms`. Counter `future`. No other change; `max_ts` is not moved.
   3. **LATE**: `W` exists and `ts < W`. Counter `late`. No other change (a program may keep a per-key late count; no output shows it). No record is created. An event exactly at the watermark (`ts == W`) is not late.
   4. **REFUSED** or **APPLIED**: if the key has no record and `max_keys` records exist, run a sweep (section 6), with the watermark as it is before this line; if the table is still full, the event is REFUSED: counter `refused`, no other change (`max_ts` is not moved, no record is created). Otherwise the event is APPLIED: counter `applied`, section 5 and section 7 describe what happens.
4. The resume point becomes the position after this line's LF, for every class including BAD and REFUSED.

So `read` always equals `applied + late + future + bad + refused`. The first applied event is never FUTURE or LATE, because `max_ts` is none until then.

## 5. Applied events: the window and the key record
Let `n = window_ms / bucket_ms` (6) and `b = ts / bucket_ms` (the **bucket id** of the event). Each key record keeps, for bucket ids, a count and an amount sum. If the key has no record, create one with `last_ts` equal to `ts`, `last_alert` none, lifetime count 0, lifetime sum 0 and no bucket history.

The **features** of the event are:
- `amount`;
- `wcount` and `wsum`: the count and the sum over the buckets with ids `b - n + 1` to `b` (ids below 0 do not exist), plus this event (so `wcount` counts it and `wsum` includes `amount`). A bucket with an id above `b` is not included even if it exists (an allowed late event sees no newer bucket). The edge is bucket-aligned, so an event counts in the window of a later one when its bucket id is at least `b - n + 1`;
- `pcount` and `psum`: the lifetime count and sum before this event;
- `since_a`: `ts - last_alert` when `last_alert` is not none (it is negative when the event is older than the last alert), else 2^60 (1152921504606846976).

In order: (1) the bucket `b` count goes up by one and its sum becomes `sat_add(sum, amount)`; (2) `wcount` and `wsum` are formed by adding the buckets `b - n + 1` to `b` in ascending order (`wsum` by `sat_add`); (3) the rules of section 7 are evaluated on the features, with the two products of the outlier rule formed for every applied event, using `pcount` and `psum` as they are before this event; (4) the lifetime count goes up by one and the lifetime sum becomes `sat_add(sum, amount)`; (5) `last_ts` becomes the larger of `last_ts` and `ts` (an allowed late event never moves a key's last time back); `max_ts` becomes the larger of `max_ts` and `ts`.

Memory for the bucket history is bounded. A ring of `ring_len = n + ceil(lateness_ms / bucket_ms) + 1` (13) entries per key, an entry holding a bucket id, a count and a sum, indexed by `id mod ring_len`, gives the same features as an unbounded map from bucket id to count and sum: an entry whose stored id is not the id asked for counts as zero, and the first addition to such an entry replaces it. (An accepted event is at most `lateness_ms` behind the newest time, so no bucket that a window query needs is replaced.) A program may use any structure that gives the same features; its size per key must not grow with the input.

## 6. Sweeps and eviction
A key is **idle** when `last_ts + idle_ms < W`. A **sweep** removes the record of every idle key (the key then has no record: if it returns it is a new key with zero totals), adds the number of records removed to the counter `evicted`, adds one to `sweeps`, and sets `events_since_sweep` to 0. A sweep that removes nothing still adds one to `sweeps`. If `W` does not exist the sweep removes nothing and still counts. There are two ways a sweep runs: the periodic check of section 4 step 1, and the table-full check of section 4 step 3.4. Both use the watermark as it is at that moment, which is the one before the event being handled. The removal does not depend on the order in which records are visited.

## 7. The two fixed alert rules
After the features are known (section 5), compute a **score** as the sum of the weights of the rules that hold:
- **velocity**: `wcount >= vel_n`: weight 60;
- **outlier**: `pcount >= out_min_events` and `amount >= out_min_amount` and `amount * pcount > out_factor * psum`: weight 50.

If both hold the score is 110; if neither holds it is 0. The event raises an **alert** when `score >= 50` and `since_a >= cooldown_ms`. An alert does the following: the counter `alerts` goes up by one, the key's `last_alert` becomes `ts` (the time of the event), and the line `alert key=K ts=T score=S` is written as output line 1 of section 9 (decimal numbers, `K` the key, `T` the event's `ts`, `S` the score). A key with `last_alert` equal to 0 has had an alert (none and 0 are different). With a negative `since_a` there is no alert, even if `cooldown_ms` were 0.

The rule-set text of the rules-as-data format and the parameters above are the same rules:

| rule-set text | parameter |
|---|---|
| `threshold=50` | alert needs `score >= 50` |
| `cooldown_ms=60000` | `cooldown_ms` 60000 |
| `velocity weight=60 when wcount >= 5` | weight 60, `vel_n` 5 |
| `outlier weight=50 when pcount >= 5 and ...` | weight 50, `out_min_events` 5 |
| `... and amount >= 20000 and ...` | `out_min_amount` 20000 |
| `... and amount * pcount > 5 * psum` | `out_factor` 5 |

A program may read this text later without changing the rules. A line of the form `t,TS` (a clock tick in some inputs) is not defined by this page: under section 2 it is an unparsable line; the differential files contain none.

## 8. Saturation
Sums and products saturate at 2^62 (4611686018427387904). `sat_add(a, b)` and `sat_mul(a, b)` first clamp each argument into 0 to 2^62 and then give the exact result, or 2^62 when the exact result is larger; each call whose exact result is larger than 2^62 adds one to the counter `saturated`. They apply to the operations of section 5 in the order listed there: the bucket sum update, the sums over buckets, `amount * pcount` and `out_factor * psum` (the two products are computed for every applied event, whether or not the other conditions of the outlier rule hold) and the lifetime sum update. Intermediate values need more than 64 bits (a product of two values up to 2^62, and even the sum of two values of 2^62 overflows a signed 64-bit integer). No differential file reaches 2^62 (it takes more than 838,860 events of the largest amount on one key for `out_factor * psum`, and more than 4,194,304 for the other operations), so the exact number of `saturated` counts per event is specified here but not exercised by the test set.

## 9. Output
After the last line, print these lines, each ending with LF, in this order:
1. one line `alert key=K ts=T score=S` for each alert, in the order the alerts happened;
2. `counters read=R applied=A late=L future=F bad=B refused=X evicted=E sweeps=S alerts=N saturated=Z`, the ten counters in this order, separated by single spaces, decimal numbers;
3. `resume P`, with `P` the resume point of section 2;
4. `keys N`, with `N` the number of key records held at the end.

Counters: `read` counts every terminated line processed, the unparsable ones too; `applied`, `late`, `future`, `bad` and `refused` count the lines that ended in that class (`bad` includes unparsable lines); `evicted` counts the records removed by sweeps; `sweeps` counts the sweeps that ran, periodic and table-full; `alerts` counts the alert lines; `saturated` counts the saturations of section 8. An incomplete last line adds to none of them. An empty file, and a file that holds only an incomplete line, print `counters` with every counter 0, `resume 0` and `keys 0`.

## Sources
This page was written from `docs/spec/STD_STREAM.md` sections 1 to 5 and 8, `docs/design/STREAM_CORE_DESIGN.md` sections 3 to 7, `docs/spec/STD_RULES.md` section 1 (the rule-set text and score), the output format of the example program of the engine described there, the generator's file format (`prototype/tests/stream_346/gen_events.py`, usage and shapes), and `prototype/tests/stream_346/model.py` (argv lines read to build the harness, then lines 73 to 142 after the first differential run). Three rules were corrected after the first differential run (commit `8fbbcd62`; lane 384 recorded the pre-fix diff in its scratch `diff1.log` as evidence of the order of work): `last_ts` is the maximum of `last_ts` and `ts`, unparsable lines also drive the periodic sweep counter, and both outlier products are formed for every applied event. The source code of the engine (`std/stream.cm`, `std/rules.cm`, `examples/apps/stream_engine/main.cm`) was not read.
