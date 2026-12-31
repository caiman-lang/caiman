# STD_STREAMSTORE: snapshots, an effectively-once sink and replay recovery for the stream core (std/streamstore.cm)

Status: current
Area: spec
Covers: std/streamstore.cm, examples/apps/stream_recover, prototype/tests/stream_347.rs

Decision: DECISIONS 117.347 (lane 347, B-987 second part). Design: `docs/design/STREAM_CORE_DESIGN.md` sections 8 and 9 (the note wins where this page and it differ on intent; the differences are in section 8 below). `std/streamstore.cm` is pure Caiman, run by both engines (the interpreter on its in-memory files, C on real files), with no builtin, keyword, effect or error code of its own and no edit to another file of `std/`. It uses the file builtins (`file_open_append`, `file_read_at`, `file_truncate`, `file_sync`, `file_replace`) and `dir_create`, `dir_sync` and `dir_lock` (lanes 074 and 075). It is a library for one process, one partition and one input; broker input, several partitions and rule changes (goal 348) are not built.

## 1. The guarantee, and its limits

**Promised** under crash-stop failures (the process is killed or stops) and honest `fsync`: every sink key `(partition, offset, rule-set digest)` appears at most once in `sink.log`; every record the deterministic engine makes for the input it read before the crash appears at least once after recovery has finished the same input; and the final engine state equals that of a run that was never stopped (same bytes, same resume point). This is "effectively once" in the sense of DATA_INFRA_VISION D-H (idempotent writes, a durable log, a checkpointed offset), not a property of the language. The kill trials (`examples/apps/stream_recover/kill_trials.sh`, 100 of 100) and the 200 simulated crash cases (`prototype/tests/testing/std/streamstore_347_sim.cm`) test it.

**Not promised.** (1) Power loss: a `kill -9` ends the process and the kernel keeps every completed `write` and `rename`, so a kill proves the replay logic, the atomic publication of a snapshot, the torn-tail handling and the dedupe; it does not prove that data survives a power cut. That rests on the order `file_sync`, `rename`, directory sync, which a test checks with `strace` (section 3), and on the disk telling the truth about flushes. A fault-injecting file layer (lane 079, B-600) would test each step; it is not built. (2) Tamper evidence: the log is not hash-chained (that is the audit log, lane 311, B-981); a person who can write the file can rewrite it. The CRC-32C finds accidents, not an attacker. (3) Growth: `sink.log` never rolls and has no retention; the cursor caps it at 8,388,608 records by default and `ss_emit` then refuses (section 8, lane 381); there are no segments. (4) The digests are CRC-32C placeholders until SHA-256 exists (lane 317). (5) One writer: `file_replace` uses the fixed temporary name `<slot>.tmp`, so two replacers on one directory can tear a file (lane 075 validation, 1 of 20 trials); the example holds `dir_lock` for the whole run, and a second process gets exit code 7. (6) The input check is a window, not a hash of the input: an edit more than 256 bytes before the resume point is not seen. (7) No performance claim is made.

## 2. Files and formats

Files in the state directory: `snapshot.0` and `snapshot.1` (two generation slots, written alternately by generation parity), `snapshot.0.tmp` and `snapshot.1.tmp` (the temporary names `file_replace` uses; recovery never reads them, the next replace overwrites a stale one), `sink.log`. All integers are 8-byte big-endian (`Int`), frames are `std/frame.cm` `frc_` frames (u32 size, u32 CRC-32C of the body, body).

**Sink record** (80 bytes = size 72, CRC, nine slots): kind (1 alert, 2 late, 3 refused, 4 rejected), partition, offset (byte position of the first byte of the line), rule-set digest, key, event time, amount, score or reason (the alert score; for late the milliseconds behind the watermark; for rejected the class 3 future or 4 bad, or 9 for a line that does not parse), fired mask (1 for rule set A). The key is (partition, offset, rule-set digest). Example (`ss_rec_put(w, 1, 0, 1018, 590783468, 7, 1700000000000, 25000, 60, 1)`; the CRC was recomputed by an independent Python CRC-32C):

    00000048 01972fa2                        size 72, CRC-32C
    0000000000000001 0000000000000000        kind 1, partition 0
    00000000000003fa 000000002336a3ec        offset 1018, digest 590783468
    0000000000000007 0000018bcfe56800        key 7, time 1700000000000
    00000000000061a8 000000000000003c        amount 25000, score 60
    0000000000000001                         mask 1

**Snapshot** (96 bytes in the example: 88 bytes of header, then the state): size = 80 + state length, CRC, then ten slots: magic `CMSNAP01` (4849623969316220977), format 1, generation, partition, resume point (the input offset after the last event in the state), input check (the CRC-32C of the up to 256 input bytes before the resume point), configuration digest (CRC-32C of the configuration echo, header slots 1 to 10 of the engine state), rule-set digest (CRC-32C of the five rule fields), the number of sink records produced when the snapshot was taken, the state length; then the state bytes, copied once. Example with a 8-byte state (`ss_snap_encode(w, st, 0, 3, 1018, 2308123031, 1270334144, 590783468, 5)`):

    00000058 5c5b8fb8                        size 88 = 80 + 8, CRC-32C
    434d534e41503031 0000000000000001        magic CMSNAP01, format 1
    0000000000000003 0000000000000000        generation 3, partition 0
    00000000000003fa 0000000089932997        resume 1018, input check 2308123031
    000000004bb7c2c0 000000002336a3ec        configuration digest, rule digest
    0000000000000005 0000000000000008        5 sink records, state length 8
    0000000053450001                         the state (one 8-byte slot)

`ss_snap_decode(b, cfg_digest)` answers nothing for a short or cut frame, a CRC mismatch, a wrong magic or format, a state length that disagrees with the size, a negative count, or a different configuration digest. A flip of any one byte of the frame is refused (test `streamstore_347_codec_a.cm`).

**Sink scan.** `ss_rec_scan` walks 80-byte frames. A frame that is short, has a body size other than 72, or fails its CRC is bad. A bad frame at the last frame position (`pos + 80 >= length`) is a **torn tail** (status 1): the good prefix is kept and recovery truncates the file to it. A bad frame with anything after it is **corruption** (status 2): recovery stops with exit code 4 and touches nothing.

**Slot rule** (`ss_pick`): a slot is a candidate when it decodes (with this run's configuration digest), its record count is at most the number of valid sink records and its rule-set digest is the current one. The candidate with the larger generation wins; equal generations go to the larger record count, then to slot 0. No candidate: a cold start. The generation of the next snapshot is the largest generation decoded from either slot, plus one (so an ignored but newer slot cannot win later).

## 3. The write order and the recovery order

**Write order** at a snapshot (every `SNAP_EVERY` lines and once at a clean end; `ss_snapshot`): (1) `file_sync` the sink: every record for events before the resume point is durable; (2) build the frame in memory (the state is copied once, so a snapshot needs the state size plus 88 bytes; `ss_snapshot` takes the frame buffer from the caller so no allocation happens per snapshot); (3) `file_replace` of `snapshot.(generation mod 2)`: write `<slot>.tmp`, `fdatasync` it, `rename` onto the slot, `fsync` the directory; (4) the generation goes up. The test `order_*` in `prototype/tests/stream_347.rs` runs the application under `strace -f -e trace=openat,write,fdatasync,fsync,rename,renameat,renameat2,ftruncate` and checks, for each of 6 snapshots: one sink sync, a write and a sync of the temporary file, the rename onto the slot, then an `openat` and `fsync` of the state directory before the next snapshot's temporary file; and a directory sync after `sink.log` is created, before the first snapshot.

**Recovery order** (`ss_recover`, after `ss_sink_open`): (1) walk the sink in chunks of 51 records, truncating a torn tail and syncing; a corrupt sink stops with `SinkCorrupt`; (2) read the header of both slots; (3) `ss_pick`; (4) check the input: the CRC-32C of the 256 input bytes before the snapshot's resume point must equal the stored one, else `InputChanged`; (5) load the state into the caller's fresh state of the same configuration (`BadConfig` when it does not fit) and read the records after the snapshot's count into the pending list (`TailTooLarge` when they do not fit its capacity, `MAX_TAIL` = 16,384 records in the example). The engine then replays the input from the resume point.

**The cursor** (`ss_emit`): the engine is deterministic, so the records written after the newest snapshot are exactly the prefix of what replay makes again. Each record the engine is about to write is compared with the next pending record of the same rule-set digest: equal means skip, different is a `Conflict` (exit code 5: the engine is not deterministic, or the code or the rules changed under the same digest), and with nothing pending the record is appended. Pending records of another digest are passed over and never changed. A snapshot stores the cursor's count (snapshot base + pending matched + appended).

## 4. Crash table

| Crash point | On disk | Recovery | Evidence |
|---|---|---|---|
| During event processing | state lost; sink has records up to the last append; newest slot old | slot loaded, replay; records already in the sink are skipped | 200 simulated cases; kill trials (phase "between snapshots") |
| After a sink append, before the sink sync | the record is in the file (process death) or maybe not (power loss) | present: skipped on replay; absent: appended again, same key and content | simulated, tear mode "sink cut" |
| Torn sink record | a partial frame at the end | truncated at recovery | `streamstore_347_codec_b.cm` (every cut of the last frame); `repair_*` (33 bytes cut) |
| After the sink sync, before the temporary file | old slots only | as the first row | strace order; kill trials (phase "during a snapshot") |
| While the temporary file is written, or before the rename | slots untouched; a stale temporary | the temporary is never read | the `.tmp` is overwritten by the next replace (lane 075) |
| After the rename, before the directory sync | process death: the new slot is complete and visible; power loss: old or new, both complete | both are valid; the sink was synced first | kill trials; not testable by `kill` for power loss |
| After the directory sync | new slot durable | normal | strace order |
| First run | `sink.log` just created | the directory is synced after the create, before any snapshot refers to the log | strace order |
| Newest slot lost or corrupted; both lost | older slot, or a cold start | pick falls back; replay against the whole sink | simulated tear modes; `repair_*` |
| During recovery | possibly a truncated tail | truncation and sync are idempotent | `streamstore_347_sim.cm` "can be repeated"; kill trials (phase "during recovery") |

## 5. Public items and exit codes

Types `SsSnap`, `SsScan`, `SsErr` (with `impl Error`), `SsDir`, `SsRec`. Functions: `ss_rec_put`, `ss_rec_ok`, `ss_rec_field`, `ss_rec_scan`, `ss_input_check`, `ss_input_check_file`, `ss_cfg_digest`, `ss_rule_digest`, `ss_next_gen`, `ss_slot`, `ss_snap_magic`, `ss_snap_encode`, `ss_snap_decode`, `ss_snap_state`, `ss_snap_load`, `ss_pick`, `ss_err_code`, `ss_dir`, `ss_lock`, `ss_sink_open`, `ss_sink_sync`, `ss_ctl_new`, `ss_ctl_set_cap`, `ss_ctl_get`, `ss_count`, `ss_emit`, `ss_snapshot`, `ss_recover`. Errors are values of `SsErr`; no function stops the program on a bad file. The example maps them to exit codes: bad arguments or configuration 2, tail above the bound 3, sink corrupt 4, conflict 5, input changed 6, I/O failure or lock held 7, sink full 8 (`SsErr::SinkFull`), forged snapshot 9 (`SsErr::BadState`).

## 6. How to run it

`examples/apps/stream_recover/README.md` has the recipe. A tick line `t,TS` (docs/spec/STD_STREAM.md section 9) is not an event and has no sink record and no new kind: the glue of the example (`eng_loop`) calls `se_advance` and the line is passed over like any other, so a replay reproduces it (lane 558, DECISIONS 117.558). `caiman-proto test prototype/tests/testing/std/streamstore_347_*.cm` (both engines), `cd prototype && cargo test --test stream_347` (C), `bash examples/apps/stream_recover/kill_trials.sh` (C, 100 kill trials).

## 7. Differences from the note, and what is not built

Differences (DECISIONS 117.347): the temporary name is `<slot>.tmp` (what `file_replace` uses), not one `snapshot.tmp`; a snapshot takes the input check from the input file (`ss_input_check_file`) and the frame buffer from the caller; the next generation is the largest decoded generation plus one; a sink record is classified alert, late, refused or rejected by the example's glue, not by the library; `ss_pick` breaks a tie of generations by record count. Not built: segment rolling or retention of the sink; broker input; several partitions; rule changes (goal 348); incremental snapshots (the snapshot is a full copy of the state, so memory doubles at the moment of a snapshot unless the caller reuses its frame buffer, as the example does); a tamper-evident log; a claim about power loss beyond the order of operations.

## 8. The sink cap and the refused load (lane 381, B-1054, B-1091)

**The sink cap.** `sink.log` never rolls or trims, so the cursor carries a cap on its records. Slot 6 of the cursor holds it: `ss_ctl_new()` writes the default 8,388,608 records (640 MiB at 80 bytes); `ss_ctl_set_cap(ctl, records)` accepts 1 to 2^40 and answers false, changing nothing, for another value or a cursor shorter than 64 bytes; `ss_ctl_get(ctl, 6)` reads it; a hand-made `bytes_new(64)` has 0 there, which `ss_emit` reads as the default, never as "no cap". The cap is the operator's setting of the run: it is not in the snapshot, and `ss_recover` leaves it as the caller set it. `ss_emit` checks, after it has decided that the record is not a pending duplicate and before it appends, whether the file already holds `base + pending + appended >= cap` records; then it appends nothing, changes no counter and answers **-3**. A skipped duplicate never counts against the cap, so a recovery that replays a full log still works and only the first new record is refused. `SsErr::SinkFull` (exit code 8) names the condition.

**What happens at the cap, and the way forward.** The log is refused, not rolled: the snapshot stores an absolute record count and recovery compares the records after it, so a roll needs a base offset in the snapshot format (a version bump), a crash-table row for the rename and its directory sync, and new kill trials (the segment lifecycle, B-525, is not built). Trimming the oldest records was rejected: the snapshot's count would point past the end of the file and `ss_pick` would call the log corrupt. `examples/apps/stream_recover` (`run ... CHUNK CAP`) stops **before** the next line once the sink holds the cap of records and no pending record is left (even when that line would write no record: the check runs before `se_apply`, so the state of its last snapshot and the sink agree), takes that last snapshot and exits 8; if `ss_emit` answers -3 anyway (a pending record of another rule-set digest was passed over) it exits 8 without a last snapshot and the last periodic one stands (a caller must not take a snapshot after -3: while a pending record of another digest is left, `ss_count` can be below the records in the file). The operator's way forward: copy the state directory to the archive and start a new state directory for a new run (or raise the cap and run again from the same directory, which recovers from the last snapshot); there is no trim that keeps a snapshot valid.

**The refused load.** `ss_recover` runs `se_state_check` (`std/stream.cm`, lane 379) on the state it has just loaded from the chosen snapshot. Because `ss_recover` copies the snapshot's state bytes into the caller's `st` buffer before validating them with `se_state_check(st)`, an `Err(SsErr::BadState)` return leaves `st` overwritten with the rejected snapshot bytes (callers must discard or re-initialize `st` after `Err(BadState)`). A snapshot whose frame passes the CRC but whose state is forged (a `max_ts` out of range, a table entry outside the rows, a half-written key) gives `Err(SsErr::BadState)` (exit code 9, `recovery failed`); the sink is not touched beyond the scan recovery always does. A frame that fails its CRC is not a forged one and keeps its old path (the slot is not valid and the other slot is tried). `se_state_check` does not check the ring contents or the lifetime totals of a row (section 10 of `STD_STREAM.md`), and it is called once per load, never per event.

**Tests.** `prototype/tests/testing/std/streamstore_381_cap.cm` (both engines, in-memory files): the cap at 1 and 5, with a base, with pending duplicates, the default of a hand-made cursor, the error codes, and the two forged frames with a good CRC.
