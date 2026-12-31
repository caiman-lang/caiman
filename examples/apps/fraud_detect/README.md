# fraud_detect: streaming fraud rules on channels and per-account state

Status: current
Area: examples
Covers: examples/apps/fraud_detect/main.cm, examples/apps/fraud_detect/events.cm, examples/apps/fraud_detect/rules.cm, prototype/tests/examples_apps.rs

A generator emits payment events, an engine keeps state per account and applies two rules, a sink prints the alerts and a summary. Three riverflows are joined by bounded channels. It runs with the same output in the interpreter and in C. Use case 1 of `docs/plans/USE_CASES.md`; lane 301.

**This is a showcase of the plumbing and of the rule semantics. It makes no claim about detection quality, precision, recall or speed.** The traffic is synthetic and scripted so that the alerts are known in advance.

Commands below were run from the repository root on the compiler code of commit 705c7484 (base d9c823c1 adds only docs; no compiler change in this lane); `caiman-proto` stands for `prototype/target/release/caiman-proto`. The program uses `Vec[Int]`, which the language guide does not describe yet (B-962); the files here are the reference.

## Files

| File | Holds |
|---|---|
| `main.cm` | wiring: the three riverflows, the channels, the output text |
| `events.cm` | `Event`, the deterministic generator and the scripted cases |
| `rules.cm` | state layout, the two rules, the score, the cooldown, and their tests |
| `main.expected` | the output of the default run (N = 2000) |

## Run it

```
caiman-proto examples/apps/fraud_detect/main.cm
caiman-proto --run-c examples/apps/fraud_detect/main.cm
```

Both print these bytes (`cmp` against `main.expected` is silent):

```
alert acct=91 ts=209 score=60 sev=medium rules=V
alert acct=92 ts=609 score=60 sev=medium rules=V
alert acct=81 ts=621 score=50 sev=medium rules=A
alert acct=82 ts=623 score=50 sev=medium rules=A
alert acct=83 ts=625 score=50 sev=medium rules=A
alert acct=94 ts=809 score=110 sev=high rules=VA
alert acct=93 ts=1009 score=60 sev=medium rules=V
events 2056 (56 scripted)
accounts 57
alerts 7
dropped 0
```

`caiman-proto examples/apps/fraud_detect/main.cm 100000` runs 100,000 normal events (plus the 56 scripted) and prints the same alerts; the summary line becomes `events 100056 (56 scripted)`. An argument below 1000 prints a usage line and exits 2, in both engines. The interpreter needed 4.8 s for 100,000 events on the loaded laptop of the lane.

The scheduler order does not change the alerts. For seeds 1, 2 and 3 this filter (guide section 0) gives the same bytes as `main.expected`:

```
CAIMAN_TRACE=on caiman-proto --seed 1 examples/apps/fraud_detect/main.cm 2>/dev/null | sed -n 's/^step [0-9]*: riverflow [0-9]* prints: //p' | cmp - examples/apps/fraud_detect/main.expected
```

## What it shows

```
generate --Channel[Event] (64, Block)--> engine --Channel[Out] (16, Block)--> sink
```

- **Event time is in the event.** `struct Event { account: Int, ts: Int, amount: Int }`: `ts` is seconds, `amount` is cents (no decimals exist). No rule reads a clock, so a run is the same every time. `now()` is a scheduler step count, not time (B-365).
- **Backpressure.** Both channels use `Block`: a full channel makes `send` wait, so a slow engine slows the generator and the queue never exceeds 64 events. In the C counters the scheduler switches 41 times for 1,056 events and 3,135 times for 100,056 events, about once per 32 events, which is what a generator that fills 64 slots and then waits would give (our reading of the counter, not a separate measurement).
- **One owner of the state.** `engine` owns all per-account state in two local values, `slots` and `idx`. No other riverflow can reach them, so there is nothing to lock. `engine` is declared `with Suspend` and nothing else: it cannot touch a disk or a network.
- **No close.** A channel has no close (B-360), so the generator ends the stream with an event whose account is `END_OF_STREAM` (-1), and the engine ends the alert stream with a `Summary`.
- **`match` over a closed set.** `step` returns `enum Verdict { Dropped, Quiet, Alert(Int, Bool, Bool) }`; the engine matches all three, and a fourth variant would not compile until it is handled.

## The rules (`rules.cm`)

State per account is one slot of `STRIDE` = 8 `Int`s in a single `Vec[Int]`: events seen, sum of amounts, ts of the last alert, then a ring of the last 5 timestamps. `idx`, an `mi_` map, turns an account id into a slot number.

- **Velocity (V).** A hit when the account has 5 events (`VELOCITY_EVENTS`) whose timestamps span at most 60 seconds (`VELOCITY_WINDOW`), counting the current one: `ts - oldest <= 60`.
- **Amount outlier (A).** A hit when the account already has at least 5 events, the amount is at least 20000 cents, and `amount * count > 5 * sum`, where `count` and `sum` describe the earlier events. Integers only.
- **Score.** 60 for a V hit plus 50 for an A hit. An alert needs a score of at least 50 and no alert from the same account in the last 60 seconds (`ts - last_alert >= 60`). Severity is `high` from 100, else `medium`.
- **Table full.** A new account when the 64 slots are taken is counted as `dropped` and not scored.

The traffic (`events.cm`): normal events cycle accounts 1 to 50 with `ts` rising 2 seconds per event, so an account repeats every 100 seconds and no rule can fire on it. Seven scripted cases ride on top at fixed positions: accounts 91, 92, 93 send 8 events 2 seconds apart (V); accounts 81, 82, 83 send 6 events 100 seconds apart and then one of 90000 cents (A); account 94 sends 6 events 100 seconds apart and a burst of 5 whose last is 90000 (V and A). The 56 scripted events come on top of N.

## Tests

```
caiman-proto test examples/apps/fraud_detect/rules.cm
cd prototype && cargo test --test examples_apps
```

The first runs 15 units on both engines: the table rows beside `velocity_hit`, `outlier_hit` and `may_alert` (the window edge, one second outside, 4 samples against 5, 20000 against 19999 cents, the `5 * sum` boundary, the 59 and 60 second cooldown) and three `test` blocks that drive `step` (cooldown over a stream, history needed, full table). The second runs every `examples/apps/*/main.cm` in the interpreter and in C under ASan and UBSan with `detect_leaks=1`, compares both outputs with `main.expected`, and runs the memory check below.

## Change a threshold

Every threshold is a `static` at the top of `rules.cm`. To see an effect, copy the three `.cm` files to a scratch directory and edit there (imports resolve from the directory of the importing file, then upward, so `std` is still found under the repository):

- `OUTLIER_FACTOR` 5 to 50 makes the 90000-cent events ordinary again. Accounts 81, 82, 83 stop alerting and account 94 drops to `score=60 sev=medium rules=V`: the summary reads `alerts 4`.
- `MAX_ACCOUNTS` 64 to 32 fills the table at the 32nd account. Accounts 81, 82, 83 and 94 appear earlier and still alert; accounts 91, 92, 93 first appear after the table is full and are dropped: `accounts 32`, `alerts 4`, `dropped 904`.

Both runs gave the same bytes in the interpreter and in C. `VELOCITY_EVENTS` is tied to `STRIDE` (3 fields plus the ring); raise `STRIDE` with it. Update the `examples` rows beside the rule when a threshold moves, and `main.expected` when the default traffic changes.

## Add a rule

Not run as a whole; these are the places a third rule touches, each of them visible in the files:

1. A pure function `name_hit(...)` in `rules.cm` over plain `Int`s, with an `examples name_hit { ... }` table for its edges.
2. A weight in `score_of` (and its arguments) and the call in `step`, with whatever state it needs in the slot: widen `STRIDE`.
3. A payload field in `Verdict::Alert` and `Out::Alert`; the compiler lists every `match` that must handle it.
4. A letter in `rules_text` in `main.cm`.

There is no list of rules and no function values (B-361), so a rule is code in `step`, not a table entry.

## Memory

The state is `MAX_ACCOUNTS * STRIDE` = 512 `Int`s plus an `mi_` map of 64 entries, both created once; the channels hold at most 64 events and 16 outputs. Nothing grows with the number of events. Measured on the C build ("C via gcc -O2", gcc 16.2.1, Linux 6.18 x86_64, compiler code of 705c7484), `CAIMAN_STATS_JSON` at exit:

| N | allocs | frees | live | peak_live_bytes |
|---|---|---|---|---|
| 1000 | 127 | 19 | 108 | 12024 |
| 100000 | 127 | 19 | 108 | 12024 |

The allocation count and the peak are identical for 1000 and 100,000 normal events; `live` is the count of blocks still held when `main` returns, the same at both sizes. `examples_apps.rs` asserts `live` within 4 blocks and the peak within 10 percent plus 4 KiB. The split of the 12,024 bytes between the table, the map and the channels was not measured.

## Limits

- **No eviction.** When the table is full a new account is dropped; nothing removes an idle account, and expiry by time needs a timer (B-094, B-993).
- **Fixed capacity, no typed map.** State is a `Vec[Int]` with a stride, indexed `slot * 8 + k`, because a map from account to a record does not exist (B-084, B-820, B-970) and a record that holds a `Vec` cannot be written element by element (B-992).
- **In-order events only.** Events of one account must arrive in `ts` order; late events are not handled (B-995).
- **No real input.** The generator is the source. The interpreter cannot read real files (B-503) and there is no Caiman Kafka consumer (B-994).
- **One scheduler thread.** One core per process; to scale, partition accounts across processes.
- **Synthetic, scripted traffic.** The rules are plain code, not a rule language, there is no learned scorer, and the example says nothing about how well such rules find fraud.
