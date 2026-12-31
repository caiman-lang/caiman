# stream_recover: the stream engine with snapshots, an effectively-once sink and replay recovery

Status: current
Area: examples
Covers: examples/apps/stream_recover/main.cm, std/streamstore.cm, docs/spec/STD_STREAMSTORE.md, prototype/tests/stream_347.rs

The engine of `std/stream.cm` (lane 346) reads `key,ts,amount` lines from a file and keeps its state in one `Bytes`. This program adds `std/streamstore.cm`: every `SNAP_EVERY` lines it publishes a snapshot of the state (an atomic replace of one of two slot files, then a directory sync) and it writes one record to an append-only sink for every line that is not a plain applied event (an alert, a late event, a refused event, a rejected line). After a kill it loads the newest valid snapshot that agrees with the sink, replays the input from the snapshot's resume point, skips the records the first run had already written and appends the rest. **The guarantee and its limits are in `docs/spec/STD_STREAMSTORE.md` section 1: crash-stop failures and honest `fsync`; a kill proves the replay, not a power loss; the log is not tamper-evident and not rolled. This is a showcase of the library; the input is synthetic and no speed claim is made.**

Commands were run from the repository root with `caiman-proto` = `prototype/target/release/caiman-proto`.

## Run the demonstration (both engines)

    caiman-proto examples/apps/stream_recover/main.cm
    caiman-proto --run-c examples/apps/stream_recover/main.cm        # the same text; prints `ok 3 of 3`

It generates 60 events, makes a reference run that is never stopped, then three runs that are stopped at stated lines and torn in a stated way (nothing, the sink tail cut by 33 bytes, the newest snapshot slot deleted), recovers each and compares the sink bytes, the state checksum and the resume point with the reference. The output is `main.expected`. In C it writes under `stream_recover_demo/` in the current directory.

## Run it on a file, kill it by hand, run it again (C only)

    python3 prototype/tests/stream_346/gen_events.py scratch/ev.txt --seed 1 --n 200000 --churn 0.01
    caiman-proto --emit-c examples/apps/stream_recover/main.cm -o scratch/sr.c && cc -O2 -o scratch/sr scratch/sr.c -lm
    mkdir -p scratch/state
    scratch/sr run scratch/ev.txt scratch/state 0 5000 65536       # kill it with Ctrl-C or kill -9 while it runs
    scratch/sr run scratch/ev.txt scratch/state 0 5000 65536

The arguments are `run INPUT STATE_DIR PARTITION SNAP_EVERY CHUNK [CAP]`. `CAP` is the optional sink record cap (1 to 2^40, default 8,388,608): when the sink holds `CAP` records with no pending record left and another complete line is due, the run stops **before** that line, takes a final snapshot, and exits **8**. **One partition per state directory:** one `STATE_DIR` holds state for a single `PARTITION` only. On recovery (`ss_recover` with cursor slot 7 at offset 56 set to `PARTITION + 1`), if either loaded snapshot slot or any valid record in `sink.log` belongs to a different partition, the run refuses before touching the sink or snapshots, prints `partition mismatch: ...`, and exits **10**. Start a separate `STATE_DIR` for each partition.

The program prints progress lines (`recover begin`, `recovered resume=R records=N`, `snap begin gen=G`, `snap done gen=G resume=R records=N`, `final begin ...`, `done`) and then `counters ...`, `resume R`, `records N skipped=S appended=A` and `state crc32c=C`. After a kill, the second run starts with `recovered resume=R records=N` (R is the resume point of the snapshot it loaded), and `skipped=` counts the records the killed run had written after that snapshot; `appended=` counts the ones it had not. The final `records`, `resume`, `state crc32c=` and the file `sink.log` are the same as those of a run that was never killed.

## Tick lines

A line `t,TS` in the input is a tick: a time the operator trusts, never one read from event data. It moves the watermark after a silence (`se_advance` of `std/stream.cm`, docs/spec/STD_STREAM.md section 9), as in `examples/apps/stream_engine`. It writes no sink record, counts neither as read nor as bad, moves the resume point like any line, and a replay after a crash reproduces it. Without ticks, a silence longer than `max_ahead_ms` (3,600,000) makes every later event FUTURE (lane 379; B-1437 closed the gap in this example). When the sink is already full at `CAP` (with no pending record left), a due tick line `t,TS` still makes `stream_recover` stop **before** consuming the tick, take a final snapshot at the pre-tick resume point, and exit **8** (sink full), even though a tick writes no sink record; raising `CAP` and running again on the same state directory consumes the tick and continues.

The file of `prototype/tests/stream_379.rs` (five events, `t,8204000`, six events from 8,204,000: 12 lines, 175 bytes), run as `sr run tick.txt state 0 5 65536` on the C build (gcc -O0 with ASan and UBSan, compiler commit 13a8fb86, host: the shared Linux laptop): `counters read=11 applied=11 late=0 future=0 bad=0 refused=0 evicted=2 alerts=0`, `resume 175`, `records 0`; the same `state crc32c=` with a snapshot every 1, 3, 5 and 100,000 lines. The same file without the tick line (11 lines, 165 bytes): `applied=5 future=6`, `resume 165`, `records 6`. The tick line is a tick only for lines of at most 256 bytes; a longer line is a bad line, as before.

## Break it on purpose

- Flip a byte inside the sink: `printf '\xff' | dd of=scratch/state/sink.log bs=1 seek=100 conv=notrunc` then run again: it prints `recovery failed` and exits **4**; the file is not touched. (A flip in the last 80 bytes is a torn tail: it is truncated and the records come back by replay.)
- Edit the input near the end of the part already processed: the run exits **6** (input changed).
- Run a second copy while one runs: it exits **7** (the directory lock is taken).
- Pass a small `CAP` (`scratch/sr run scratch/ev.txt scratch/state 0 5000 65536 5`): once the sink reaches 5 records and another complete line (event, bad line, or tick) is due, it stops before that line, takes a final snapshot, prints `sink full: ...`, and exits **8**.
- Run another partition against an existing state directory (`scratch/sr run scratch/ev.txt scratch/state 1 5000 65536` after a partition-0 run): it prints `partition mismatch: ...` and exits **10**; the sink and snapshots are not touched.
- Exit codes: 0 done, 1 demo failure (no-argument mode only), 2 bad arguments or bad configuration, 3 more records after the snapshot than the pending list holds (16,384; snapshot more often), 4 sink corrupt, 5 conflict (a record differs from the one the first run wrote under the same key: the engine is not deterministic, or the rules changed under the same digest), 6 input changed, 7 I/O failure or lock held, 8 sink full (`SsErr::SinkFull`: `CAP` reached before a further line, including a tick line), 9 forged snapshot state (`SsErr::BadState`), 10 partition mismatch (loaded snapshot slot or sink record belongs to another partition).

## The kill trials

    bash examples/apps/stream_recover/kill_trials.sh [TRIALS] [EVENTS]     # defaults 100 and 200000

It builds the C binary the way `broker/build.sh` does, runs one uninterrupted reference over a generated input with periodic tick lines and a silence jump bridged by a tick (snapshot every 5,000 lines), then 100 trials with kill delays drawn from a generator seeded 347: each trial starts the program, `kill -9`s it after a delay (one to three times), reruns it to completion and checks that `sink.log` is byte-equal to the reference, that no key repeats, that `state crc32c` and the record count equal the reference's and that the last run exits 0. It classifies each kill by the last progress line the process printed and prints the count per phase, the provenance and `trials 100 ok 100`. Files go to `scratch/stream_recover_kt/` and are removed when all trials pass.

## Tests

`caiman-proto test prototype/tests/testing/std/streamstore_347_*.cm` (both engines: codecs, scan, slot rule, store operations, 200 simulated crash cases, and the ticked input of lane 558: the oracle, the hand-made file and five seeded crashes and two at the tick); `cd prototype && cargo test --test stream_347` (the `strace` order, sanitizers, repair and refusals, partition mismatch, tick at full sink, flat allocation counts); `cargo test --test examples_apps` (this demonstration against `main.expected`).
