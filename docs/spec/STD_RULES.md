# STD_RULES: fraud rules as data in std/rules.cm (lane 348, B-988)

Status: current
Area: spec
Covers: std/rules.cm, examples/rules_lifecycle.cm, prototype/tests/rules_348.rs, prototype/tests/testing/std/rules_348_eval.cm, prototype/tests/testing/std/rules_348_life_a.cm, prototype/tests/testing/std/rules_348_life_b.cm, prototype/tests/testing/std/rules_348_shadow.cm

Decision: DECISIONS 117.348 (lane 348). Design: `docs/design/STREAM_CORE_DESIGN.md` sections 10 and 11 (the note wins on intent; the differences are in section 8). `std/rules.cm` is pure Caiman, run by both engines, with no builtin, keyword, effect or error code and no edit to another file of `std/`. Rules are data because Caiman has no closures (B-361): a rule that changes without a rebuild is a table read by compiled code. The library is for one process; the wiring into the stream engine's recovery, the audit entry before an alert and the broker input are wave 2.

**Limits and v1 vs v2 modes, stated first.** (1) In v1 compatibility mode, `rl_digest` is a CRC-32C of the canonical table (kept for interpreter tests and existing v1 logs) and is not collision resistant against an adversary. In v2 mode (B-1232), rule sets use 32-byte digests (`RL_ALGO_SHA256 = 2` via `sha256(table)` in `std/crypto`, or `RL_ALGO_CRC32C = 1` via `rl_digest32_crc(table)` for pure interpreter/CRC-32C compatibility). (2) v1 `frc_` logs (`rl_log_*`) carry no hash chain; v2 `frc2_` logs (`rl_log2_*`) are hash-chained across records (`chain_hash32 = H(chain_prev32 || payload)`), compatible with `std/audit.cm` (`au_digest_input` / `au_entry_seal` split). (3) A bad text, a bad table, a bad log and a bad offset never stop the program; they are answers. (4) No performance claim is made.

## 1. The text form and its errors

```
ruleset version=1 name=baseline threshold=50 cooldown_ms=60000
rule velocity weight=60 when wcount >= 5
rule outlier weight=50 when pcount >= 5 and amount >= 20000 and amount * pcount > 5 * psum
end
```

(the baseline set of `rules_348_eval.cm` and of the example, with comments left out). A text is at most 16,384 bytes; names, keywords, numbers and operators are ASCII and any other byte is accepted only inside a comment; lines end at LF (a CR is white space, so CR LF works); a `#` starts a comment; blank and comment-only lines are ignored but counted in line numbers. Tokens are separated by space, tab or CR; `<`, `>`, `=` and `!` form operator runs and `*` is a token on its own, so `wcount>=5` and `amount*pcount>5*psum` parse. Keywords (`ruleset`, `rule`, `end`, `when`, `and`, `weight`, `version`, `name`, `threshold`, `cooldown_ms`) ignore case; features, rule names and the set name are lower case.

- **Header** `ruleset` with the fields `version` (1 to 2^31 - 1), `name` (the set name), `threshold` (1 to 32,000) and `cooldown_ms` (0 to 86,400,000), each exactly once, in any order, as `key=value` (spaces around `=` are fine). It must be the first statement. The set name is a label: it is not part of the table, so it does not change the digest (`rl_w_text` prints `name=set`).
- **Rule** `rule NAME weight=W when COND [and COND ...]`: a name of 1 to 24 characters of `a-z0-9_`, unique in the set; a weight of 1 to 1,000; one to four conditions; at most 32 rules.
- **Condition** `term op term`; `op` is one of `<`, `<=`, `>`, `>=`, `==`, `!=`. A term is a feature, an integer, `feature * feature` or `integer * feature` (`feature * integer` is a syntax error). Integers are 1 to 18 decimal digits, no sign. Features: `amount`, `wcount`, `wsum`, `pcount`, `psum` (the fields of `SeFeat` of `std/stream.cm`) and `since` (milliseconds since the last alert of the rule set being evaluated, slot A for the active set and slot S for a shadow set).
- **End** `end` alone on its line. After it only blank and comment lines are allowed.

`rl_parse(b, off, n, out)` parses `b[off, off + n)` into the canonical table appended to `out` (which must be empty) and answers `0`, or `line * 64 + code`; `rl_err_code` and `rl_err_line` split it, `rl_err_text` names a code. On an error `out` is untouched. The error is the first one in text order:

| Code | Name | When |
|---|---|---|
| 1 | unknown feature | a word in a term that is none of the six features (also a capital letter: `Amount`) |
| 2 | bad operator | `=`, `<>`, `=>`, `!` or no operator where one belongs; also a third factor (`a * b * c`) |
| 3 | bad number | a word starting with a digit or `-` that is not 1 to 18 digits (a 19- or 20-digit number, `12ab`, `-5`) |
| 4 | too many conditions | a fifth `and` in one rule |
| 5 | too many rules | the 33rd `rule` line |
| 6 | bad weight | `weight` missing, not `=`, not a number or outside 1 to 1,000 |
| 7 | bad name | a rule name or set name that is empty, over 24 characters or has a character outside `a-z0-9_` |
| 8 | duplicate name | a rule name used twice |
| 9 | bad header field | an unknown, repeated or missing field, a value that is not a number, or out of range |
| 10 | missing end | no `end` line; the line is one past the last line of the text |
| 11 | text after end | any statement after `end` |
| 12 | text too long | more than 16,384 bytes; the line is 1 |
| 13 | bad argument | an offset or length outside the buffer, or an `out` that is not empty; the line is 0 |
| 14 | syntax error | anything else: no header (also an empty text, line 1), a rule before the header, a second header, a rule without `when`, a dangling `and`, junk after a condition, an unknown statement, extra tokens after `end` |

`prototype/tests/rules_348.rs` (`parse_eval`) runs 57 malformed texts with a hand-worked code and line, 12 spellings of one set (spacing, comments, blank lines, keyword case, CR LF, tabs, operators without spaces, field order, leading zeros, a missing final line feed), and 2,000 generated sets against the Python reference.

## 2. The canonical table and the digest

`rl_parse` writes a table that does not depend on spacing, comments, line ends or the case of keywords; the order of the rules is part of it. It is one `Bytes` of 8-byte big-endian slots: a header of 8 slots (magic and format `0x524C5301`, version, threshold, cooldown, rule count, three zero slots) and 272 bytes per rule (weight, condition count, name length, four conditions of 7 slots each, the name in 24 bytes). A condition is the operator (1 `<`, 2 `<=`, 3 `>`, 4 `>=`, 5 `==`, 6 `!=`) and two terms of three slots (kind and two values: kind 0 integer `n 0`, kind 1 feature `f 0`, kind 2 `f g` for `feature * feature`, kind 3 `n f` for `integer * feature`; features are numbered amount 0, wcount 1, wsum 2, pcount 3, psum 4, since 5). Unused conditions and name bytes are zero. The table of `ruleset version=7 name=x threshold=50 cooldown_ms=60000` with the one rule `rule velocity weight=60 when wcount >= 5` is 336 bytes (checked slot by slot in `rules_348_eval.cm`):

```
0000  00 00 00 00 52 4c 53 01  00 00 00 00 00 00 00 07   magic, version 7
0010  00 00 00 00 00 00 00 32  00 00 00 00 00 00 ea 60   threshold 50, cooldown 60000
0020  00 00 00 00 00 00 00 01  00 00 00 00 00 00 00 00   one rule
0040  00 00 00 00 00 00 00 3c  00 00 00 00 00 00 00 01   rule 0: weight 60, one condition
0050  00 00 00 00 00 00 00 08  00 00 00 00 00 00 00 04   name length 8, operator >=
0060  00 00 00 00 00 00 00 01  00 00 00 00 00 00 00 01   left term: feature, wcount
0078  00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 05   right term: integer 5
```

`rl_digest(table)` is the CRC-32C of these bytes widened to an Int (`2614161924` for this table). `rl_valid(table)` checks every field (magic, ranges, operators, terms, names, zero padding); `rl_count`, `rl_version`, `rl_threshold` and `rl_cooldown` read the header and answer 0 for bytes that are not a table. `rl_w_text(w, table)` appends a text that parses back to the same table (LF line ends, `name=set`) and writes nothing for a table that is not valid.

## 3. The lifecycle and the log

```
PROPOSE --> SHADOW_START --> SHADOW_STOP --> APPROVE --> ACTIVATE --> (ROLLBACK)
 author       author          author       a SECOND      releaser       night operator
 (digest)  (open offset)  (events, diffs)  principal   (effective offset)  (effective offset)
```

A rule set moves only forward and the log is the truth. Each transition re-derives the state from the log and checks, in this order: the permission of the principal (`std/acl`: `NoSuchRole`, `NoPermission`, `BadPolicy`, `BadPrincipal`), the log (`BadLog`: a torn tail or a damaged record), the offset (`BadOffset`: negative or below the offset of the last record), then the rule of the transition. A refusal appends nothing; an accepted transition appends one record and answers its seq (`Result[RlErr, Int]`).

| Transition | Needs the permission | Refused with |
|---|---|---|
| `rl_propose(policy, who, perms, table, offset, log)` | propose | `BadTable` (not a valid table, or a digest of 0, which the log uses for "none") |
| `rl_shadow_start(.., digest, offset, log)` | propose | `NotProposed`; `ShadowRunning` (one shadow at a time) |
| `rl_shadow_stop(.., digest, offset, events, diffs, log)` | propose | `NoShadow` (none running, or another digest); `BadCount` (negative, or more differences than events) |
| `rl_approve(policy, who, perms, digest, offset, min_shadow_events, log)` | approve | `NotProposed`; `SameDuty` (the approver proposed it: `acl_approve` of lane 341 decides); `NoShadow` (no shadow run stopped); `ShadowTooShort` (fewer than `min_shadow_events` events) |
| `rl_activate(.., digest, offset, log)` | activate | `NotApproved` (the digest has no approval); `AlreadyActive` (it is the active set: activating it again would make it its own previous set and break the rollback) |
| `rl_rollback(policy, who, perms, offset, log)` | rollback | `NothingToRollBack` (no previous digest) |

`perms = rl_perms(a, b, c, d)` takes four variants of the application's own `Permission` enum (`ProposeRule`, `ApproveRule`, `ActivateRule`, `RollbackRule` in the example). A rollback activates the digest that was active before the last activation (or rollback), needs its own permission and no new approval; after it the digest it replaced is the previous one, so two rollbacks in a row toggle between two sets. `RlErr` has 16 unit variants (`impl Error`): `NoPermission`, `NoSuchRole`, `BadPolicy`, `SameDuty`, `BadPrincipal`, `BadTable`, `BadLog`, `BadOffset`, `BadCount`, `NotProposed`, `ShadowRunning`, `NoShadow`, `ShadowTooShort`, `NotApproved`, `NothingToRollBack`, `AlreadyActive`. An approval is not consumed: an approved digest can be activated again after it was replaced (see section 9).

**The record.** One record is an `frc_` frame of `std/frame.cm` (u32 size, u32 CRC-32C of the body, body) around a body of nine 8-byte big-endian slots, 80 bytes in all: seq (1, 2, 3, ...), kind (1 PROPOSE, 2 SHADOW_START, 3 SHADOW_STOP, 4 APPROVE, 5 ACTIVATE, 6 ROLLBACK), principal id, digest, version, offset, events seen (SHADOW_STOP), differing decisions (SHADOW_STOP), previous active digest. `offset` is the input offset the record applies from; for ACTIVATE and ROLLBACK it is the **effective offset**: events from that offset on use the new set. A record `rl_log_put(log, 1, 1, 11, 3735928559, 7, 100, 0, 0, 0)` (a PROPOSE by principal 11 of digest `0xDEADBEEF`, version 7, at offset 100) is (checked in `rules_348_life_a.cm`):

```
0000  00 00 00 48 1c 0b 8b 2a  00 00 00 00 00 00 00 01   size 72, CRC-32C, seq 1
0010  00 00 00 00 00 00 00 01  00 00 00 00 00 00 00 0b   kind 1, principal 11
0020  00 00 00 00 de ad be ef  00 00 00 00 00 00 00 07   digest, version 7
0030  00 00 00 00 00 00 00 64  00 00 00 00 00 00 00 00   offset 100, events 0
0040  00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00   diffs 0, previous 0
```

**Reading the log.** `rl_log_scan` answers 0 (clean), 1 (a torn tail: the last record is incomplete) or 2 (corruption: a CRC mismatch, a complete 8-byte header whose size field is not 72, or a body that is not nine slots); `rl_log_valid_len` is the boundary to cut back to; `rl_log_count` and `rl_log_rec(log, i, field)` read records (`rl_log_rec` scans the log on every call: it is for tools and tests). A flipped byte anywhere in a record, size field included, is corruption (status 2). The frame CRC covers the body and not the size, so `rl_log_scan` checks the size itself: every record is 72 bytes of body, and a complete header with another size is damage and not a torn tail, because a cut keeps the bytes it wrote and does not change them (a cut inside the header or the record, with the size field intact, stays status 1). `rl_log_check` answers -2 and the transitions refuse such a log with `BadLog`; `rl_log_valid_len` is the boundary to cut back to. The same defect in `std/frame` stays open for logs whose records vary in size (lane 347). `rl_log_state(log)` answers `RlState { active, shadow, previous, active_off, shadow_off, records, status }` from the whole records before any damage. `rl_active_at(log, offset)` is the digest active for an event at that input offset (0 when none): the last ACTIVATE or ROLLBACK whose effective offset is at most `offset`; recovery replays the input with it, so an event is judged by the set that was active for it and not by the one active at recovery time (`STREAM_CORE_DESIGN` section 11; the example prints it).

**The v2 32-byte digest and hash-chained rule-change log (B-1232).** Because `std/rules.cm` is pure Caiman (run on both interpreter and C) and `std/crypto` is a foreign package with no interpreter stand-in, v2 follows the same split-digest design as `std/audit.cm`:

- **32-byte digests.** `rl_digest32_zero()` returns 32 zero bytes (sentinel for "none" and genesis `chain_prev32`). `rl_digest32_ok`, `rl_digest_eq`, and `rl_digest32_tag` validate, compare, and extract a 56-bit `std/acl` subject tag. Under algorithm 1 (`RL_ALGO_CRC32C = 1`), `rl_digest32_crc(table)` zero-extends `rl_digest(table)` to 32 bytes (24 zero bytes + 8-byte BE CRC-32C, matching `au_hash32`). Under algorithm 2 (`RL_ALGO_SHA256 = 2`), the caller computes `sha256(table)` via `std.crypto.crypto`.
- **v2 record format (204 bytes).** Each v2 record is an `frc2_` frame (`std/frame.cm`: 4-byte size `192`, 4-byte size CRC-32C, 4-byte body CRC-32C, 192-byte body):
  - `[0..64)`: 8 x 8-byte BE slots (`seq`, `kind`, `principal`, `version`, `offset`, `events`, `diffs`, `algo`).
  - `[64..96)`: `digest32` (32B rule-set digest).
  - `[96..128)`: `prev_active32` (32B previous active rule-set digest, `0^32` when none).
  - `[128..160)`: `chain_prev32` (32B `chain_hash32` of record `seq - 1`, `0^32` for `seq == 1`).
  - `[160..192)`: `chain_hash32` (32B digest of `rl_log2_digest_input(chain_prev32, payload)` = `chain_prev32 (32B) || body[0..128) (128B)`).
- **Two-phase transitions and verification.** `rl_propose2_payload`, `rl_shadow_start2_payload`, `rl_shadow_stop2_payload`, `rl_approve2_payload`, `rl_activate2_payload`, and `rl_rollback2_payload` validate permissions, separation of duties, offsets, and lifecycle rules, returning the 128-byte payload without mutating `log`. The caller computes `chain_hash32` over `rl_log2_digest_input(rl_log2_head_hash(log), payload)` using `sha256(...)` (algorithm 2) or `rl_log2_chain_crc(...)` (algorithm 1) and appends via `rl_log2_commit` (or `rl_log2_commit_crc`). `rl_log2_scan`, `rl_log2_valid_len`, `rl_log2_count`, `rl_log2_rec_slot`, `rl_log2_rec_hash`, `rl_log2_head_hash`, `rl_log2_active`, `rl_log2_shadow`, `rl_log2_previous`, and `rl_log2_active_at` inspect v2 logs; `rl_log2_check` validates lifecycle rules and `chain_prev32` continuity (plus CRC-32C chain hashes for algorithm 1), and `rl_log2_verify_hash_at(log, i, sha256(rl_log2_digest_input_at(log, i)))` verifies each SHA-256 chain link.

**The rules of the log.** `rl_log_check(log, min_shadow_events)` answers the 1-based position of the first record that breaks a rule (its seq in any log whose seq runs 1, 2, 3, ...; a forged seq of -1 on the first record answers 1), `-1` for none, `-2` for a damaged record: seq is the 1-based index; kind is 1 to 6; offsets never decrease; SHADOW_START needs a PROPOSE of the digest and no shadow running; SHADOW_STOP needs that shadow running and no more differences than events; APPROVE needs a PROPOSE of the digest by **another** principal and a SHADOW_STOP of the digest with at least `min_shadow_events` events; ACTIVATE needs an APPROVE of the digest and the digest must not be the active one; ROLLBACK needs a previous digest and names it. A torn tail is not a violation. `rl_log_to_acl(log, out)` appends the log as the 40-byte records of `std/acl` (PROPOSE is author, APPROVE is approve, ACTIVATE and ROLLBACK are act, the digest is the subject, the permission 0; the shadow records have no counterpart) so that `acl_sod_check` runs over it; on the logs of the tests whose seq runs 1, 2, 3, ... the two checkers agree on the separation-of-duties violations (`rules_348_life_b.cm`); `acl_sod_check` answers a record's own seq (and -2 for a negative one), `rl_log_check` the position.

## 4. Evaluation

`rl_eval(table, f, slot_since): RlOut { score, mask, alert, ovf }` takes the features `f` (a `SeFeat`) and the milliseconds since the last alert of THIS rule set. The score is the sum of the weights of the rules whose conditions all hold; bit i of `mask` is rule i; the set alerts when the score reaches the threshold and `slot_since` is at least the cooldown (a negative `slot_since`, an event older than the last alert, never alerts). Every condition of every rule is evaluated, in order. A product that would pass 2^62 in size makes its condition false (also for `!=`) and adds one to `ovf`; the two factors of a product are clamped into -2^62 to 2^62 first and a feature compared on its own is compared as it is, so no `Int` overflows and nothing stops the program. Bytes that are not a table decide nothing (score 0, no alert). There is no allocation and no write: the table is read only. After an alert the engine calls `se_mark_alert(st, key, 0, ts)`.

## 5. Shadow mode

`rl_shadow_step(active, shadow, f, since_a, since_s): RlDiff { differ, a, s }` evaluates both tables over the same features, each with its own cooldown slot (`SeFeat.since_a` and `since_s`). The step takes only read-only arguments and returns a value, so it has no parameter that can write a sink record, move the watermark or change cooldown slot A (`prototype/tests/rules_348.rs`, `shadow_signatures_are_read_only`, prints the signatures). `rl_w_diff(w, offset, key, d)` appends, for a decision that differs and for nothing else, one line:

```
diff offset=42 key=7 active=1 shadow=0 score_a=60 score_s=0 mask_a=1 mask_s=0
```

The caller wires the step: it marks slot S (`se_mark_alert(st, key, 1, ts)`) when `d.s.alert`, writes the diff line, counts it, and decides alerts from the active table alone, so the active output is the same with or without a shadow set. `shadow` in `rules_348.rs` compares the diff lines of three streams of 20,000 events (baseline against a stricter and against a looser set) with the Python model, the active alert lines and counter with and without the shadow set, and finds rows where the shadow alerts and the active does not and the reverse. `examples/rules_lifecycle.cm` walks one change through the whole lifecycle on both engines.

## 6. Public items

Types `RlOut`, `RlState`, `RlDiff`, `RlPerms`, `RlBit` and the enum `RlErr` (with `impl Error`). Functions: `rl_parse`, `rl_err_code`, `rl_err_line`, `rl_err_text`, `rl_valid`, `rl_count`, `rl_version`, `rl_threshold`, `rl_cooldown`, `rl_digest`, `rl_w_text`, `rl_eval`, `rl_log_put`, `rl_log_scan`, `rl_log_valid_len`, `rl_log_count`, `rl_log_rec`, `rl_log_state`, `rl_active_at`, `rl_log_check`, `rl_log_to_acl`, `rl_perms`, `rl_propose`, `rl_shadow_start`, `rl_shadow_stop`, `rl_approve`, `rl_activate`, `rl_rollback`, `rl_shadow_step`, `rl_w_diff`, plus v2 digest/chain items `RL_ALGO_CRC32C`, `RL_ALGO_SHA256`, `RL_REC2_BODY`, `RL_REC2`, `rl_digest32_zero`, `rl_digest32_ok`, `rl_digest_eq`, `rl_digest32_crc`, `rl_digest32_tag`, `rl_log2_payload`, `rl_log2_digest_input`, `rl_log2_chain_crc`, `rl_log2_put_sealed`, `rl_log2_put_crc`, `rl_log2_scan`, `rl_log2_valid_len`, `rl_log2_count`, `rl_log2_rec_slot`, `rl_log2_rec_hash`, `rl_log2_head_hash`, `rl_log2_digest_input_at`, `rl_log2_verify_hash_at`, `rl_log2_check`, `rl_log2_active`, `rl_log2_shadow`, `rl_log2_previous`, `rl_log2_active_at`, `rl_propose2_payload`, `rl_shadow_start2_payload`, `rl_shadow_stop2_payload`, `rl_approve2_payload`, `rl_activate2_payload`, `rl_rollback2_payload`, `rl_log2_commit`, `rl_log2_commit_crc`. Every public function has a `// core:` annotation. `std` exposes every item (`exposes = ["*"]` in `std/caiman.toml`), so the package-level `W1505` warning (`max_pkg_items = 400`) counts the private `_rl_` helpers as well; `W1501` uses `std`'s own `max_exposed = 1000` limit (`std/caiman.toml`, lane 340, ruling 118.7), so importing several `std` modules does not trip `W1501`.

## 7. How it is tested

`prototype/tests/testing/std/rules_348_eval.cm` (evaluation rows worked out on paper, saturation, the arguments of `rl_parse`, bytes that are not a table, a forged repeated name, the byte-level table), `rules_348_life_a.cm` (the valid chain, `rl_active_at` rows, every cut of the last record, flipped bytes, the byte-level record), `rules_348_life_b.cm` (28 refusals, 18 injected violations, agreement with `acl_sod_check`), `rules_348_shadow.cm`, and `prototype/tests/rules_348.rs` with `prototype/tests/rules_348/` (`model.py`, a Python reference written from the note and the decisions, including a model of the transitions that `life_model` replays on 3 x 600 random operations; `corpus.py`, the hand-worked corpora; three driver programs). The C build of the rust tests is gcc -O0 with `-fsanitize=undefined,address` and `detect_leaks=1`.

## 8. Differences from the note

(DECISIONS 117.348.) The log record has nine slots, not eight: the version of the rule set travels in the record. The set name of the `ruleset` line is validated and dropped. `feature * integer` is a syntax error (the note lists `integer * feature`). Keywords ignore case, features do not. Every condition is evaluated and `ovf` counts all of them. An approval is not consumed by an activation, but the active digest cannot be activated again (`AlreadyActive`). `rl_log_check` answers a position, not a seq. The transitions take a `RlPerms` made once from the application's enum, not one permission per call. Rollback by one principal with its own permission is the recommendation of owner question 5 of the note and is built so.

## 9. What is not built

Wiring into the stream engine's recovery (replaying effective offsets with the input), the audit entry before an alert and the broker input (wave 2); a rule editor or a check that a rule can ever fire; rules over more than the six features; per-rule cooldowns; rule sets that change a threshold by key; a JSON form of the table (lane 307 can add one without changing the table); consuming an approval when it is used. (32-byte SHA-256 digests and hash-chained v2 rule-change logs are implemented by B-1232 in section 3.)
