# STREAM_CORE_DESIGN: a bounded keyed stream core on a file input: event-time windows, a late-event policy, eviction, snapshot with directory fsync, replay recovery and an effectively-once sink

Status: draft
Area: stdlib and banking foundation
Covers: std/data.cm, std/frame.cm, std/io.cm, std/text.cm, std/stream.cm, examples/apps/fraud_detect, examples/apps/stream_engine, docs/plans/BANKING_FRAMEWORK.md

**Date:** 2026-10-30. **Supersedes:** none. Written by goal writer W8 (docs/plans/V1_GOAL_COVERAGE.md section 4.3, rows SC1 and SC2, backlog B-987) for goals 346 and 347, and read by goal 348 (rules as data). DECISIONS.md wins any conflict. Nothing here is a decision yet: lanes 346 and 347 record their choices as DECISIONS 117.346 and 117.347 after their checks. Unverified claims are marked. Probes are in `lanes/queue/w8-probes/` (names pNN below), run on 2026-10-30 with the release binary of main (`prototype/target/release/caiman-proto`, dated 2026-10-29) from inside the repository, because the loader finds `std/` by walking up from the program file.

**Status after lane 346 (built, not validated until its handoff says so).** Sections 3 to 7 are built in `std/stream.cm` and `examples/apps/stream_engine/` (spec: `docs/spec/STD_STREAM.md`; decision: DECISIONS 117.346). Differences from this text: a key above 2^62 is BAD; the periodic sweep runs at the start of an event with the watermark before it; `ring_len` rounds the lateness up to whole buckets; `SeOut` carries `behind_ms`; `se_note_bad` counts an unparsable line; a state made by another configuration refuses events; the layout accessors are public. Sections 8 to 13 (snapshot, sink, rules as data, test plan rows for recovery and kill trials) are not built here. The measured peak of the C build and the instruction line are in lanes/done/346-HANDOFF.md. **Lane 379** (DECISIONS 117.379) built the idle watermark advance as an explicit, replayable input (`se_advance`, the tick line `t,TS`) and the forged-state checks (`se_state_check`, bounded header numbers, saturating counters); spec sections 9 and 10 of `docs/spec/STD_STREAM.md`.

**Status after lane 348 (built, not validated until its handoff says so).** Section 10 (rule sets as data) and the library part of section 11 are built in `std/rules.cm` (spec: `docs/spec/STD_RULES.md`; decision: DECISIONS 117.348; example: `examples/rules_lifecycle.cm`). Differences from this text: the log record has nine slots (the version travels with the digest); keywords ignore case and features do not; `feature * integer` is a syntax error; the set name is not part of the table; a 14th parse error code `syntax error`; every condition is evaluated and `ovf` counts all overflows; an approval is not consumed by an activation; `rl_log_scan` answers status 2 (not 1) for a CRC mismatch in the last record and for a complete 8-byte header with size != 72 (whereas section 8 step 2 treats a failing CRC at the end of `sink.log` as a torn tail; reversal trigger: a log whose last record can be half-overwritten rather than cut). Wave 2 in `B-1233` wired effective rule-offset replay (`std/rules.cm`) during recovery and audit entry emission before alerts (`std/audit.cm`) into `examples/apps/stream_recover/main.cm`; broker input wiring (lane 345) remains explicitly deferred behind the P4/X3 broker freeze. Not built in `std/rules.cm` v1: SHA-256 for the digest and a hash chain over the log (v2 `rl_log2_*` in B-1232 covers SHA-256 / hash-chained logs).

**Status after lane 347 (built; validated only when its handoff says so).** Sections 8 and 9 are built in `std/streamstore.cm` and `examples/apps/stream_recover/` (spec: `docs/spec/STD_STREAMSTORE.md`; decision: DECISIONS 117.347). Differences from this text: the temporary file is `<slot>.tmp` (what `file_replace` of lane 075 uses), not one `snapshot.tmp`; the sink record is a fixed 80-byte frame, so a bad frame is a torn tail exactly when it is at the last frame position; the next generation is the largest decoded generation plus one; a tie of generations goes to the larger record count; the input check is read from the input file at snapshot time; the state directory is created and locked by the example (`dir_create`, `dir_lock`), and a second process gets exit code 7; kills prove the replay logic and atomic publication, `strace` proves the order, power loss is still not tested.

## 1. What exists on main, and what does not (verified by probe or by grep)

| Question | Answer | Evidence |
|---|---|---|
| Can the interpreter read a real file? | No. It keeps files in memory: a `file_create` and `file_append` in the interpreter write nothing to disk, and a `file_open_read` of an existing repository file answers an error (-3 in the probe); the C backend reads and writes real files. Same finding as BACKLOG B-503 and lane 301's handoff. | p01 |
| Is there a rename, a directory sync, a directory create or an unlink? | No. `file_rename`, `dir_sync`, `dir_create` and `file_unlink` are E1402 (unknown function). The file builtins are `file_create`, `file_open_read`, `file_open_append`, `file_append`, `file_read_at`, `file_size`, `file_sync`, `file_truncate`. Lane 074 (directory and path builtins: B-563 directory sync, B-564, B-565, B-566, B-570, B-610) and lane 075 (exclusive lock, atomic rename, atomic small-file replace: B-567, B-568, B-569) specify them; lane 074 is in the work queue (L074, ready), lane 075 is NOT in the queue (V1_GOAL_COVERAGE row S9 says it needs a freshness pass; the goal text is from 2026-10-13). | p05 |
| Can a foreign shim stand in for them today? | Yes, in the C engine. A package with `[foreign.Fs]` and `c_sources = ["cm_fs.c"]` that wraps `rename(2)` and `open(dir) + fsync` ran under `--run-c`: rename answered 0 and the file moved, a directory sync answered 0, a missing directory answered -2. A `borrow Str` cannot be passed to `file_open_read` or joined with `+` (E1401), so a stand-in cannot copy a file; it answers -9 and tests run with `--engine c`. | p02 |
| Is there a growable keyed map? | Yes, lane 305 (train T29): `mi_grown`, `hk_grown`, `hk_retain_ge`, `hk_key_at` and the rest of `docs/spec/STD_MAP.md`. A callee cannot assign a `var` parameter (E0112), so growth happens at the caller. | std/data.cm, STD_MAP.md |
| Can the engine state be one record of `Bytes` fields that functions change? | No. `mi_put(e.idx, ..)` on a field of a record is E1401 (expected `unique Bytes`, found `Bytes`), for a plain `struct` and for a `unique type`. This is B-992. The state is therefore either several `var Bytes` parameters (lane 301's choice) or ONE `Bytes` (the style of `std/csv`). | p03 |
| Does a framing with a checksum exist? | Yes. `std/frame.cm` `frc_put` writes a 4-byte size, a 4-byte CRC-32C of the body, and the body (`frc_size` answers -1 for incomplete and -2 for body CRC mismatch); `frc2_put` (B-1225) adds a 4-byte header CRC-32C over the size field (`u32 size, u32 size_crc32c, u32 body_crc32c, body`) so a flipped size byte running past EOF answers -2 instead of -1. The builtin is `crc32c(b, pos, n)`. | std/frame.cm |
| Is there an owner pattern for shared state and a way to emit a line? | Yes: one owner riverflow, requests on a `Channel[Int]`, replies on a `Channel[Bytes]` (the guide, section 11); `raw_line(Bytes)` writes a line to stdout. | p04 |
| What did lane 301 leave open that this design closes? | B-993 (no eviction), B-995 (out-of-order events, no watermark), the file source of B-994 (the broker consumer itself is lane 345), B-992 (worked around). | BACKLOG |
| Are there clocks? | Not on main (`wall_clock_ms` and `monotonic_ms` are E1402). They are lane 078 in train T30. The core needs none: event time travels in the event. | p06 |

## 2. Scope and non-goals

A library and an example application, not a language feature: no keyword, no effect, no error code, no compiler or runtime change (BANKING_FRAMEWORK 3.2; FULL_SCOPE section 5). One process, one partition, one input file, one state directory. Not built, and not claimed: broker input (lane 345 gives the client; wiring is wave 2), several processes partitioned by key (SC4), replication, processing-time timers (lane 083 waits for decision AD2), SQL, event patterns, savepoints, rescaling, any comparison with Flink or Spark.

Core identity features (AGENTS.md; DECISIONS 103.26) are untouched: the engine uses enums and exhaustive `match` for outcomes and record kinds, and removes or weakens none of the four features.

## 3. The model

- **Event.** `Ev { key: Int, ts: Int, amount: Int }`: `key` is an account id (0 up to 2^62), `ts` is the event time in milliseconds since the epoch (0 up to 2^42), `amount` is a count of minor units (0 up to 2^40). Money is an `Int` of minor units here; the `Money` type of lane 310 is not required and can replace the field later (B-980).
- **Input and offset.** The input is an append-only text file, one event per line: `key,ts,amount` in decimal, a LF or CR LF end. The **offset** of an event is the byte position of the first byte of its line. The **resume point** after an event is the byte position after its line terminator. A last line without a terminator is incomplete and is not processed.
- **Partition.** An `Int` chosen by the operator and stored in every sink record. One input file is one partition.
- **Determinism rule.** The engine is a pure function of (configuration, input bytes in file order). Nothing reads a clock, a random source, a file other than the input, or the order of a hash table walk. Same input, same configuration, same state bytes and the same sink records. This is what makes replay recovery sound, and it is tested by running twice and comparing bytes.
- **Event time and the watermark.** `max_ts` is the largest `ts` of an applied event. The watermark is `max_ts - lateness_ms` and never moves back. The watermark moves only when an event arrives (section 6).

## 4. State: one `Bytes`, allocated once

The state is one `Bytes` made by `se_new(cfg)`, in the style of `std/csv` (a header of 8-byte big-endian slots, then regions). After `se_new` no engine function allocates: the capacity is a configured ceiling and the memory is flat (checked by the allocation counter of a C run at 10^5 and 10^6 events). The layout is informative; the format version in the header changes when it does.

| Region | Content |
|---|---|
| Header, 32 slots | magic and format version; the configuration echo (`window_ms`, `bucket_ms`, `lateness_ms`, `idle_ms`, `max_ahead_ms`, `max_keys`, `ring_len`, `table_cap`, `row_bytes`, `sweep_every`); `max_ts` (-1 for none); the input resume point; rows high-water mark; free-row list head; keys live; events since the last sweep; counters (events read, applied, late, future, bad, refused, evicted, sweeps, alerts of rule set A, alerts of rule set S, saturated) |
| Table | `table_cap` slots (a power of two, at least `2 * max_keys`), each 0 for empty or a row index plus 1. Linear probing. Deletion is by backward shift, so there are no tombstones. The hash must not overflow an `Int` for any key up to 2^62 (an overflow stops the program), so it folds the key with xor and shift and uses a multiplier small enough to stay under 2^62. |
| Rows | `max_keys` rows of `8 * (8 + 3 * ring_len)` bytes: key; last event time; last alert time for rule set A; last alert time for rule set S (shadow, goal 348; unused in goal 346); lifetime event count; lifetime amount sum; late count; free-list link; then `ring_len` triples (bucket id, count, sum). |

Memory ceiling = 256 + `8 * table_cap` + `max_keys * row_bytes`. For 65,536 keys, a 60 s window, 10 s buckets and 60 s lateness (`ring_len` = 13) that is about 25.6 MB (computed from the layout, not measured; the lane prints the real figure).

**Sums are checked, not trusted.** `amount * count` and every sum are computed by helpers that saturate at 2^62 and count the saturation; no input can make an `Int` overflow and stop the program. The fuzz check feeds huge, negative and malformed numbers.

## 5. Event-time windows

A window is a sliding window of `window_ms` made of buckets of `bucket_ms` (`window_ms` is a multiple of `bucket_ms`). The bucket id of an event is `ts / bucket_ms`. Each key has a ring of `ring_len = window_ms/bucket_ms + lateness_ms/bucket_ms + 1` buckets, so an on-time event always finds its bucket (a late-but-allowed event is at most `lateness_ms` behind the newest bucket, because the watermark is `max_ts - lateness_ms`). A ring slot whose bucket id is not the one asked for is stale and counts as zero; the first write to a stale slot resets it.

For an applied event in bucket `b` the engine reports **features** (a struct `SeFeat`): `amount`; `wcount` and `wsum`, the count and sum over the buckets `b - window_ms/bucket_ms + 1` to `b` including this event; `pcount` and `psum`, the lifetime count and sum of the key BEFORE this event; `since_a` and `since_s`, milliseconds since the last alert of rule set A and S (a large constant when there was none). The window edge is bucket-aligned: an event counts in the window of a later event when its bucket is inside the last `window_ms/bucket_ms` buckets, so the effective window is between `window_ms - bucket_ms` and `window_ms`. This is a stated precision, not a bug; a finer bucket costs more ring slots.

Alerts are decided when the event arrives, not when a window closes (the fraud case: a velocity alert must not wait). So the window state is order-independent for counts and sums inside the allowed lateness, but the alert decision depends on arrival order; file order is the arrival order, which is why replay from a file offset reproduces the alerts.

## 6. The late-event policy

Compare the event time with the watermark `W = max_ts - lateness_ms` (no watermark before the first applied event). The first rule that matches decides:

| Class | Test | Effect on state | Record for the sink | Counter |
|---|---|---|---|---|
| BAD | `key < 0`, `ts < 0` or `ts >= 2^42`, `amount < 0` or `amount > 2^40`, or a line that does not parse (including a line longer than 256 bytes) | none | REJECTED, reason bad (for a parse failure the record carries the offset and key 0) | `bad` |
| FUTURE | `ts > max_ts + max_ahead_ms` (after the first applied event) | none; `max_ts` is NOT moved | REJECTED, reason future | `future` |
| LATE | `ts < W` | none; no new key is created; the late count of an existing key goes up by one | LATE, with how far behind the watermark it is | `late` |
| APPLIED | otherwise | the bucket is updated; `max_ts = max(max_ts, ts)`; features are reported | ALERT when a rule set fires | `applied` |

**Why the FUTURE class exists.** One event with a far-future time (a clock bug upstream, or an attacker) would otherwise move the watermark and make every following normal event late: a one-event denial of service of the fraud check. `max_ahead_ms` (default one hour in the example, configurable) bounds it. An operator who replays a file with large gaps raises it.

**Why a late event is not applied (recommendation, owner question 1).** A window that was already evaluated cannot be re-evaluated (alerts are final), and applying it would let an attacker rewrite recent history by sending old events. "Count and log, never silently drop" (BANKING_FRAMEWORK 3.2) is met by the LATE record in the sink and the counters. The alternative, applying a late event to the lifetime totals only, keeps the average honest but changes the state in a way replay must reproduce; it is a small change later (one branch) and is not built. Watermark advance on an idle input is not built (it needs a timer, lane 083, decision AD2).

## 7. Eviction

A key is idle when `last_ts + idle_ms < W`. `se_sweep` walks the rows once, in row order, and removes every idle key (backward-shift delete in the table, the row to the free list, `evicted` up by one). It runs when `events since the last sweep >= sweep_every`, and once more when a new key finds no free row (then, if still no row, the event is REFUSED: a record and the `refused` counter, nothing silent). The decision to sweep depends only on counters in the state, so replay sweeps at the same events. One sweep is O(`max_keys`); with `sweep_every` = `max_keys` the cost is O(1) per event on average. An evicted key that returns starts fresh (lifetime totals are lost, a stated limit: a bank that needs long history keeps it in a store, not in a bounded engine).

The eviction pattern of `docs/spec/STD_MAP.md` (pack the last-seen time with the slot in the map value and call `hk_retain_ge`) is the alternative for a program built on `hk_`; this core owns its table so that the whole state is one snapshot-able `Bytes` and no caller has to regrow anything.

## 8. The snapshot protocol

**Operations the protocol needs** (named by what they do, because lanes 074 and 075 choose the builtin names): (1) append to a file and `file_sync` it (exists); (2) create or truncate a temporary file in the state directory (exists); (3) **atomic rename** of the temporary file over a final name in the same directory (lane 075, B-567); (4) **directory sync** of the state directory (lane 074, B-563); (5) truncate a file to a length (exists). Lane 075's atomic small-file replace (B-568: write temp, sync, rename, sync directory) is exactly steps 2 to 4 in one call, and the protocol uses it for the snapshot file.

**Files in the state directory.** `snapshot.0` and `snapshot.1` (two generation slots, written alternately, so a snapshot that is later found damaged still leaves the previous one), `snapshot.tmp` (the replace's temporary name, never read by recovery), `sink.log` (section 9). The directory is created by the operator (no directory-create builtin exists until lane 074); its first sync happens when `sink.log` is first created.

**Snapshot file** (one `frc_` frame, so the size and the CRC-32C guard it): magic, format version, generation, partition, **resume point** (the input offset after the last event in the state), **input check** (the CRC-32C of the up to 256 input bytes just before the resume point, so a replaced or edited input file is detected), the configuration digest (CRC-32C of the configuration echo), the rule-set digest (section 11), the number of valid sink records at the moment of the snapshot, then the state bytes.

**Write order** at a snapshot (every `snap_every` events and at a clean end):
1. `file_sync` the sink. Every record for events before the resume point is now durable.
2. Build the snapshot frame in memory (the state is one `Bytes`; it is copied once).
3. Atomic replace of `snapshot.(generation mod 2)`: write `snapshot.tmp`, `file_sync` it, rename it over the slot, sync the directory.
4. Only now is generation `g` the newest durable snapshot. The generation counter goes up.

**Recovery order** at start:
1. Read both slots. A slot is valid when its frame is complete, its CRC matches, the magic and format match, and the configuration digest matches this run's. Sort valid slots by generation, newest first.
2. Walk `sink.log` frame by frame. A frame that is incomplete or whose CRC fails at the **end** of the file is a torn tail: truncate the file to the last good frame and sync it. A frame whose CRC fails with good frames after it is corruption: stop with an error and touch nothing (exit code 4 in the example).
3. Take the newest valid slot whose sink record count is at most the number of valid sink records and whose rule-set digest equals the current one. If none: cold start, the resume point is 0 and the state is new.
4. Verify the input check at the resume point. A mismatch means the input changed: stop with an error (exit code 6), do not guess.
5. Load the state, seek the input to the resume point, and replay.

**Crash table** (the kill test in section 12 hits these points at random; the table says what must hold at each):

| Crash point | On disk | Recovery |
|---|---|---|
| During event processing | state lost; sink has records up to the last append; newest slot is old | slot loaded, replay from its resume point; replayed alerts whose records already exist are skipped (section 9) |
| After a sink append, before the sink sync | the record is in the file (process death) or maybe not (power loss) | present: skipped on replay; absent: appended again, same key and content |
| Torn sink record | a partial frame at the end | truncated at recovery (step 2) |
| After the sink sync, before the temporary file | old slots only | as the first row |
| While `snapshot.tmp` is written, or after its sync and before the rename | slots untouched; a stale temporary | the temporary is never read; the next snapshot overwrites it |
| After the rename, before the directory sync | process death: the new slot is visible and complete; power loss: either the old or the new slot is visible, both complete | both are valid; the sink was synced first, so either is consistent with it |
| After the directory sync | new slot durable | normal |
| First run | `sink.log` just created | the directory was synced after the create, before any snapshot refers to the log |
| During recovery | possibly a truncated tail | truncation and sync are idempotent; recovery can be repeated |

**What a kill test does and does not prove.** `kill -9` ends the process; the kernel keeps every completed `write` and `rename`. A kill therefore proves the replay logic, the atomic publication (no reader ever sees a half snapshot), the torn-tail handling that a `write` cut by the kill produces, and the effectively-once sink. It does NOT prove that data survives a power loss: that rests on the order `file_sync`, rename, directory sync, which the lane checks with `strace` (the system call order of one snapshot) and states as an unproven-by-test claim about the kernel and the disk (a disk that lies about flushes is outside the claim). A fault-injecting file layer (lane 079, B-600) would test each step; it is not built.

## 9. The sink: effectively once

**The sink is a local append-only file**, `sink.log`, of `frc_` frames. One frame body is nine 8-byte slots: kind (1 ALERT, 2 LATE, 3 REFUSED, 4 REJECTED), partition, **offset**, **rule-set digest**, key, event time, amount, score or reason, fired-rules mask. The **sink key** is (partition, offset, rule-set digest), as BANKING_FRAMEWORK 3.2 says; one event yields at most one record per rule-set digest, so the key is unique in a correct log.

**Compatibility/version boundary for existing fixed-size logs (B-1225).** Both `std/streamstore.cm` (`sink.log`, 72-byte body / 80-byte `frc_` record) and `std/rules.cm` (lifecycle log, 72-byte body / 80-byte `frc_` record) use the v1 `frc_` format for on-disk compatibility with existing 72-byte logs; their scanners check `size != 72` on complete 8-byte headers to catch flipped size bytes without changing the 80-byte record layout. Variable-size logs (or a v2 format bump that drops the fixed-72 invariant) use `frc2_` (`std/frame.cm`), which places a 4-byte CRC-32C over the 4-byte size field before the body CRC so any flipped size byte running past EOF is reported as corrupt (`-2`) rather than a torn tail (`-1`).

**Dedupe by cursor, not by a set.** The engine is deterministic, so the records written after the newest snapshot are exactly the prefix of what replay will produce again. At recovery the engine reads the records after the snapshot's record count into a pending list (bounded by `max_tail_records`; more than that stops the start with an error, no data lost, because the operator should snapshot more often). While replaying, each record the engine is about to write is compared with the next pending one: equal means skip and advance, different means a **conflict** (stop with exit code 5: the engine is not deterministic, or the code or the rules changed under the same digest), and when the pending list is empty the record is appended. On a cold start the pending list is every record of the current rule-set digest; records of other digests belong to earlier rule sets and are neither matched nor changed.

**What is promised, and what is not.** Under crash-stop failures (process kill) and honest `fsync`: every key appears at most once in `sink.log`, every alert the deterministic engine produces for the input read before the crash appears at least once after recovery completes the same input, and the final state bytes equal those of a run without a crash. This is "effectively once" in the sense of DATA_INFRA_VISION D-H (idempotent writes, a durable log, checkpointed offsets), not a property of the language. A downstream consumer that reads the log sees each key once; a consumer that copies the log elsewhere must keep the key. The log is capped, not rolled: the cursor holds a record cap (default 8,388,608 records), `ss_emit` appends nothing and answers -3 at the cap and the example stops with a last snapshot and exit 8 (lane 381, B-1054; `docs/spec/STD_STREAMSTORE.md` section 8); rolling it into segments (a base offset in the snapshot) is not built (finding, B-525). The log is not tamper-evident (that is the audit log, lane 311 and B-981; the wiring "audit entry before the alert leaves" is wave 2).

## 10. Rule sets as data (goal 348, B-988)

**Why data.** Caiman has no closures (B-361) and user code ships compiled in (DATA_INFRA_VISION D-A), so a rule that changes without a rebuild cannot be code. It is a table, read by compiled code. Goal 346 ships the two fixed rules of lane 301 as `se_decide_v1` so that the core is testable first; goal 348 replaces them by a compiled rule table evaluated over the same `SeFeat`.

**Text form** (line oriented, ASCII, at most 16 KiB, `#` comments and blank lines ignored):

```
ruleset version=3 name=baseline threshold=50 cooldown_ms=60000
rule velocity weight=60 when wcount >= 5
rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum
end
```

A condition is `term op term`; a term is a feature, an integer, or a product of two of them (`feature * feature`, `integer * feature`); `op` is one of `<`, `<=`, `>`, `>=`, `==`, `!=`; the features are `amount`, `wcount`, `wsum`, `pcount`, `psum` and `since` (milliseconds since the last alert of the rule set that is being evaluated, so it reads cooldown slot A for the active set and slot S for the shadow set). A rule has up to four conditions joined by `and`, a weight from 1 to 1,000 and a name of 1 to 24 characters from `a-z0-9_`; a set has up to 32 rules, a threshold from 1 to 32,000, a cooldown from 0 to 86,400,000 ms and a version from 1 to 2^31 - 1. An evaluation sums the weights of the rules whose conditions all hold; the set alerts when the score reaches the threshold and `since` is at least the cooldown. A product that would pass 2^62 makes its condition false and is counted; nothing stops the program. The parser answers a table or an error code with a 1-based line number; it never stops the program on bad text.

**Canonical form and digest.** The parser compiles to a canonical `Bytes` (magic, format, version, threshold, cooldown, rule count, then each rule's weight, conditions and name) that does not depend on spacing, comments or case of keywords. The **rule-set digest** is a CRC-32C of the canonical bytes behind one function, a placeholder that is not collision resistant against an adversary (SHA-256 arrives with lane 317; the lifecycle log carries the version number as well, so an accidental collision between two different versions is visible). The digest is what a human approves, what the sink key carries (section 9) and what the snapshot records.

**Lifecycle** (a rule set moves only forward; the log is the truth): PROPOSE (a principal, the digest) then SHADOW_START (effective offset) then SHADOW_STOP (events seen, decisions that differ) then APPROVE (a second principal) then ACTIVATE (effective offset, the previous active digest). Rules of the log: an APPROVE needs a PROPOSE of the same digest by a different principal, and a SHADOW_STOP of the same digest with at least `min_shadow_events` events; an ACTIVATE needs an APPROVE of the same digest; a ROLLBACK is an ACTIVATE of the previous active digest and needs a principal who holds the rollback permission but not a second approval (recommendation, owner question 5: one person can stop a bad rule at night; the record shows who). The principals, the permissions and the two-person check come from `std/acl` (lane 341: `Principal`, `acl_approve`, `acl_sod_check`); the log records are also written in its 40-byte record shape (author, approve, act) so that `acl_sod_check` can run over them.

**Shadow mode.** The shadow rule set reads the same features as the active one and keeps its own cooldown slot (S), so it cannot change what the active set sees. A decision that differs (one alerts and the other does not) is written as a diff line `diff offset=O key=K active=A shadow=S score_a=.. score_s=.. mask_a=.. mask_s=..` and counted. A shadow set never writes a sink record, never moves the watermark and never touches slot A: the test runs the same stream with and without a shadow set and requires identical active output.

## 11. Rule-set changes inside replay

A change of the active rule set is part of the deterministic input. The change takes effect at an **effective offset**: the resume point at the moment the approval is applied; events from that offset on use the new rule set. The lifecycle log of goal 348 records (effective offset, new digest). Recovery replays the lifecycle log together with the input, so an event between the snapshot and the crash is evaluated with the rule set that was active for it, not the one that is active at recovery time. The snapshot holds the active and shadow digests; the sink key carries the digest, so alerts of two rule sets for the same offset are two different keys. The digest is a CRC-32C placeholder behind one function until SHA-256 exists (lane 317; the placeholder is not collision resistant against an adversary).

## 12. Test plan

- **Model check.** A plain reference in the test (arrays, a scan of all events per query) against the engine on a few thousand LCG events with out-of-order jitter, on both engines: features, outcome classes and counters equal.
- **Window, watermark and eviction rows** at their boundaries (an event exactly at the watermark is on time, one millisecond before is late; an idle key exactly at the limit stays, one millisecond more goes).
- **Determinism and memory.** The same input twice gives equal state bytes and equal sink bytes; allocation counters equal at 10^5 and 10^6 events with churning keys (C, sanitizers, `detect_leaks=1`).
- **File input.** Chunks of any size (one byte, 4,096, 1 MiB), a line split across chunks, CR LF, a last line without a terminator, malformed and over-long lines.
- **Recovery by simulation on both engines** (the interpreter's in-memory files): for seeded (cut point, snapshot interval) pairs, run, drop the engine, recover, finish; sink keys equal the reference with no duplicates; torn-tail cuts at every byte of the last frame; a flipped byte in the tail, in the middle, in each snapshot region.
- **Kill trials (C only).** 100 trials of `kill -9` at seeded random delays, restart until the input is done, then compare the sink key set, the sink bytes and the final state with an uninterrupted run. The line `trials 100 ok 100` is the evidence; one failing trial is a failure.
- **System call order (C only).** `strace` of one snapshot shows the sync of the temporary file, the rename and the sync of the directory, in that order, and the sink sync before them.

## 13. Goal split, dependencies and questions

- **Goal 346** (rows B-987 design review part, B-993, B-995): `std/stream.cm`, the example application on a file, the model and file tests. Pure Caiman, no compiler change, no T30 file: it does not wait for train T30.
- **Goal 347** (row B-987 snapshot and sink part): `std/streamstore.cm`, recovery, the sink, kill trials. Depends on goal 346 and on lane 075 (and through it lane 074).
- **Goal 348** (B-988) is sections 10 and 11. It depends on goal 346 (the features) and on lane 341 (principals and the two-person check). `B-1233` wired effective rule-offset replay inside `examples/apps/stream_recover/main.cm` recovery and wrote the `std/audit.cm` entry before each alert; broker input wiring (lane 345) stays explicitly deferred behind the P4/X3 broker freeze.

Owner questions: (1) the late-event policy of section 6 (not applied, recorded; recommended) against applying late events to lifetime totals; (2) whether lane 075 should be queued now, after a freshness pass, because goal 347 waits for it; the alternative that needs no compiler change is the foreign shim of probe p02 (rename and directory sync through `c_sources`, C engine only), which would be replaced when lane 075 merges, at the cost of a C file that duplicates a builtin; recommendation: queue 074 and 075 and wait, trade-off: the snapshot goal starts later; (3) the retention and rolling of `sink.log`, which a bank will ask for; (4) whether amounts should become the `Money` type once lane 310 merges; (5) whether a rollback needs one principal (recommended) or two.

## 14. What this note does not claim

No throughput, latency or footprint figure is claimed, and no comparison with a JVM engine: the lanes record instruction counts per event as a sanity line (host named). The power-loss durability claim is the order of operations plus the `strace` check, not a test of a power cut. The numbers in section 4 are computed from the layout. Everything about law, audit or regulation is out of scope and unverified.
