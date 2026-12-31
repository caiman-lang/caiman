# stream_engine: a bounded keyed stream over a file, on std/stream.cm

Status: current
Area: examples
Covers: examples/apps/stream_engine/main.cm, std/stream.cm, prototype/tests/stream_346.rs, prototype/tests/stream_379.rs

Events `key,ts,amount` (one per line) go through the engine of `std/stream.cm`: event-time windows with a watermark, a stated late-event policy, eviction of idle keys by event time, and one flat state with a memory ceiling. The two fixed rules of the fraud example (`examples/apps/fraud_detect`) decide the alerts: velocity (5 events in the window, score 60) and outlier (an amount of at least 20000 and above 5 times the key's mean over at least 5 earlier events, score 50), an alert at score 50 or more after a cooldown of 60 seconds. **This is a showcase of the library and of its rules. It makes no claim about detection quality, speed or memory beyond the numbers the tests print, and the input is synthetic.** The reference is `docs/spec/STD_STREAM.md`.

Commands below were run from the repository root on the compiler of the lane 346 base (no compiler change in this lane); `caiman-proto` is `prototype/target/release/caiman-proto`.

## Run

Memory mode (both engines, the output is `main.expected`): the program generates 4,000 events with an LCG (seed 346): out-of-order jitter, late and far-future events, malformed lines, churning keys, a table of 64 keys.

    caiman-proto examples/apps/stream_engine/main.cm
    caiman-proto --run-c examples/apps/stream_engine/main.cm mem 4000 7     # same text with 7-byte chunks

File mode (C backend only: the interpreter keeps files in memory and cannot read a real file):

    caiman-proto --run-c examples/apps/stream_engine/main.cm file events.txt 4096 [MAX_KEYS]

The output is the alert lines `alert key=K ts=T score=S`, then `counters read=.. applied=.. late=.. future=.. bad=.. refused=.. evicted=.. sweeps=.. alerts=.. saturated=..`, `resume N` (the byte position after the last complete line), `keys N`, `ceiling N` (the memory ceiling in bytes) and `state crc32c=` (a checksum of the whole state). The output does not depend on the chunk size (1 and up). An incomplete last line is not processed and `resume` stops before it. `events read` always equals `applied + late + future + bad + refused`.

## Feed it a late event

    printf '1,1000000,5000\n2,1000100,7000\n1,1000200,5100\n' > events.txt
    caiman-proto --run-c examples/apps/stream_engine/main.cm file events.txt 4096     # read=3 applied=3 late=0, resume 45
    printf '1,10,5\n' >> events.txt
    caiman-proto --run-c examples/apps/stream_engine/main.cm file events.txt 4096     # read=4 applied=3 late=1, resume 52

The last event has time 10 and the watermark is 940,200 (`max_ts - 60000`), so it is LATE (940,190 ms behind): counted, not applied, and it creates no key (`keys` stays 2). Five events of one key a second apart raise the velocity alert:

    for i in 1 2 3 4 5; do printf '7,%d,5000\n' $((2000000 + i*1000)); done >> events.txt
    caiman-proto --run-c examples/apps/stream_engine/main.cm file events.txt 4096     # alert key=7 ts=2005000 score=60

## Move the watermark after a silence (a tick line)

Only an applied event moves the watermark, and an event more than `max_ahead_ms` (one hour here) beyond it is FUTURE, so after a silence longer than one hour every following event is FUTURE. A line `t,TS` (a lower-case t, a comma, 1 to 18 digits) is a tick: a time the operator trusts, never one taken from event data. It moves the watermark to `TS - lateness` (when `TS` is above the largest applied event time and below 2^42), runs one sweep, and counts neither as read nor as bad:

    printf '1,1000000,5000\n2,1001000,5000\nt,8204000\n1,8204000,5000\n' > ticks.txt
    caiman-proto --run-c examples/apps/stream_engine/main.cm file ticks.txt 4096     # read=3 applied=3 future=0 evicted=2 sweeps=1
    printf '1,1000000,5000\n2,1001000,5000\n1,8204000,5000\n' > silence.txt
    caiman-proto --run-c examples/apps/stream_engine/main.cm file silence.txt 4096   # read=3 applied=2 future=1

The tick is part of the input, so a replay reproduces it. `std/streamstore.cm` and `examples/apps/stream_recover` do not know tick lines yet and count them as bad. The reference is `docs/spec/STD_STREAM.md` section 9.

## Change a threshold or the window

The configuration is `app_cfg` in `main.cm` (a `SeCfg`): `window_ms` and `bucket_ms` (the window must be a multiple of the bucket), `lateness_ms`, `idle_ms`, `max_ahead_ms`, `max_keys`, `sweep_every`, and the rule fields `vel_n`, `out_min_events`, `out_min_amount`, `out_factor`, `cooldown_ms`. `se_cfg_check` refuses a bad one (the program then refuses every event instead of stopping). The third argument of file mode sets `max_keys` (and `sweep_every`).

## Limits

The window is bucket-aligned (a stated precision of one bucket). A late event is counted and logged, never applied. Evicting a key loses its lifetime totals. The line format is three decimal fields; amounts are `Int` minor units. No snapshot, sink or recovery (goal 347), no rules as data (goal 348), no broker input. A run that is killed starts again from byte 0.
