# Audit log example: write a log, verify it, break it, kill the writer, reconcile and export it

Status: draft
Area: examples
Covers: examples/apps/audit_log, std/audit.cm, docs/design/AUDIT_LOG_DESIGN.md

A write-ahead audit log with a hash chain, written in Caiman (lane 311, SHA-256 and operations in lane 383). The design, the byte layout and the crash table are in `docs/design/AUDIT_LOG_DESIGN.md`. **The hash is SHA-256 (algorithm id 2, 32 bytes) from `std/crypto`, computed in `sha/audit_sha.cm`; the old CRC-32C placeholder (algorithm id 1) is still readable behind `--allow-placeholder` and forgeable by anyone who can write the file.** SHA-256 alone is not tamper evidence against a root attacker either: that needs a checkpoint anchored outside the host (section 5) and, later, a keyed checkpoint, which is not built. The writer, the verifier and the viewer read real files and call libcrypto, so they run with `--run-c` (the interpreter sees only files it wrote itself and has no SHA-256). Commands below were run from the repository root on 2026-11-04 (lane 383); the hashes of a log written by the commands are the same on every run, the ones of a killed writer are not.

Files, in `examples/apps/audit_log/`: `audit_tests.cm` (24 tests of `std/audit.cm`, both engines), `audit_sha_tests.cm` (29 tests of the algorithm 2 core, both engines), `build.sh`, `kill_trials.sh` and `kill_trials.out` (the recorded run of lane 311). In `sha/` (a package of its own with `depends = ["std", "crypto"]`; a manifest beside the two test files would break them, so the programs that call the crypto package live here): `main.cm` (writer, and the `reconcile` mode), `verify.cm` (offline verifier), `audit_view.cm` (viewer and CSV export), `audit_files.cm` (the file driver they share), `audit_sha.cm` (the one place that calls `sha256`).

## 1. Write a log

```
mkdir -p scratch/demo
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/main.cm scratch/demo 40 600
```

```
resume segments=0 next_seq=1 last_hash=0 torn_tail=0 in_doubt=0
done ops=40
```

40 operations: each is an Intent entry (synced to disk before the writer answers), the effect (an 8-byte record appended to `scratch/demo/effects.bin`) and an Outcome entry; every 7th is a plain Read entry. The third argument is the segment size limit in bytes (600 is tiny, to force rolls): `ls scratch/demo` shows `audit-000001.log` and so on. Every segment is written with algorithm 2: its header is 93 bytes and an entry is `68 + label + 64` bytes (design section 3).

The optional fourth argument is the number of concurrent callers (default 1; `main DIR OPS [ROLL_BYTES] [CALLERS]`). Each caller runs `OPS` operations on its own range of operation numbers and prints its own `done` line. Each caller has its own reply channel (`channel(2, Block)`): before a request it registers that channel with the audit task on a channel of channels, and the task answers on the channel it read, so a reply cannot reach another caller (design section 1). **Reply-channel capacity rule:** callers must drain each reply (`recv(rep)`) before sending the next request and must never pipeline 3 or more requests without reading replies; sending 3+ uncollected requests fills the capacity-2 reply channel, blocks the single audit task on `send(rep, seq)`, starves every other caller, and ends with `deadlock: every unfinished riverflow is blocked` (exit status 1). The proof is the log: a caller whose reply was crossed would leave an Intent in doubt.

```
mkdir -p scratch/demo3
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/main.cm scratch/demo3 25 600 4
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm scratch/demo3 --effects scratch/demo3/effects.bin
```

```
done ops=25                                                   (four lines)
log dir=scratch/demo3 segments=47 files=47 entries=186 last_seq=186 last_hash=673cfef9... intents=86 outcomes=86 in_doubt=0 placeholder_segments=0
result OK
```

Two more arguments exist for tests and are not part of the interface: the fifth, `1`, forces the placeholder for every new segment (a legacy log for the migration tests and `kill_trials.sh`), and the sixth, `P`, makes the last `P` operations of each caller stop after their Intent and effect record (in-doubt Intents for the reconcile tests).

## 2. Verify it

```
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm scratch/demo --effects scratch/demo/effects.bin
```

```
log dir=scratch/demo segments=19 files=19 entries=74 last_seq=74 last_hash=1c2601f1359ec14b4acd2ab1fa7f21ca42232f0dcff2aea06c185bc19293db8f torn_tail=0 intents=34 outcomes=34 in_doubt=0 placeholder_segments=0
checkpoint seq=74 hash=1c2601f1359ec14b4acd2ab1fa7f21ca42232f0dcff2aea06c185bc19293db8f
result OK
```

`--effects FILE` also checks that no effect exists without a durable Intent. The `checkpoint` line is the (seq, hash) pair an anchor would copy to another machine or a printed page (design section 8); for algorithm 2 the hash is 64 lowercase hex characters, for algorithm 1 a decimal number.

**Exit status.** `0` the log was verified and at least one entry was verified (a torn tail is reported, not an error); `1` the log is damaged (`result BAD ...`); `2` refused or unusable (`result REFUSED ...`, `result UNUSABLE io_error`, a bad argument). A log in which no entry was verified is refused, so a mistyped directory does not look like a clean empty log:

```
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm scratch/nonexistent
```

```
log dir=scratch/nonexistent segments=0 files=0 entries=0 ...
result REFUSED empty_log (no entry was verified: the directory is missing, empty, or its segments hold none; pass --allow-empty to accept an empty log)      (exit status 2)
```

The same verdict covers an empty directory, a zero-byte `audit-000001.log` and a segment with only its header (`main.cm DIR 0` writes one). `--allow-empty` accepts such a log (`result OK`, `entries=0`, exit 0). With `--checkpoint SEQ HASH` an empty log is `result BAD truncated_against_checkpoint` first. A log with entries followed by a segment file without a complete header (a crash state) is still `result OK`.

A segment file that exists but cannot be opened (permission denied on the first, a middle or the last segment, a directory without the execute bit, or a denied file on the name after the last segment or within the 8 names after that, the same window as the gap rule) is never the end of the log: the verifier prints `result UNUSABLE io_error` and exits 2, and the viewer stops with the same line; only a missing file (not found) ends the log (lane 476, B-1504).

**Memory.** The verifier reads one frame at a time, so `peak_live_bytes` does not grow with the log. The count of live blocks at exit (`CAIMAN_STATS_JSON`) grows by one per segment file, because the C backend does not free a `Str` that a function returns (B-1114, B-700; the measured bound is in design section 7).

**Old logs (migration).** A log written by lane 311 (algorithm 1) is refused without the flag and read with it:

```
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm DIR                       # result REFUSED placeholder_hash_refused   (exit 2)
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm DIR --allow-placeholder   # placeholder_segments=K
```

When the writer starts on such a directory it continues the last segment in its own algorithm and writes algorithm 2 from the next roll on; the first algorithm 2 segment links to the old chain by the old head zero-extended to 32 bytes. The verifier accepts such a mixed log only with `--allow-placeholder` and prints `placeholder_segments=K` (the number of algorithm 1 segments). A segment of algorithm 1 after one of algorithm 2 is `bad_segment`. **Limit:** the migration does not strengthen the old entries: whoever can rewrite the algorithm 1 part recomputes its CRCs and the zero-extended link still matches. It makes what is written after it tamper evident against anyone without a copy of an anchor; take a checkpoint after the migration.

## 3. Flip a byte and see the first bad seq

```
cp -r scratch/demo scratch/demo_bad
printf '\xff' | dd of=scratch/demo_bad/audit-000002.log bs=1 seek=120 conv=notrunc
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm scratch/demo_bad
```

```
log dir=scratch/demo_bad segments=2 files=2 entries=4 ...
result BAD bad_hash first_bad_seq=5                                     (exit status 1)
```

The counts before `result` are what was verified up to the failure (4 good entries, so entry 5 is the first bad one). Names you can see: `bad_hash`, `bad_frame`, `gap`, `seq_back`, `bad_prev`, `bad_segment`, `unknown_action`, `outcome_without_intent`, `truncated_against_checkpoint`, `checkpoint_mismatch` (`std/audit.cm`, `au_err_name`).

## 4. Kill the writer and see the in-doubt list

`kill -9` needs a process to kill, so build the three programs once (`build.sh` writes `scratch/audit_log/writer-bin`, `verify-bin` and `view-bin`, using `tools/default_cflags.txt`, the shim of `std/crypto` and `-lcrypto`):

```
examples/apps/audit_log/build.sh
mkdir -p scratch/demo2
scratch/audit_log/writer-bin scratch/demo2 1000000 600 >/dev/null & pid=$!; sleep 0.25; kill -9 $pid
scratch/audit_log/verify-bin scratch/demo2 --effects scratch/demo2/effects.bin
```

```
log dir=scratch/demo2 segments=9 files=9 entries=34 last_seq=34 last_hash=87f5e43b... torn_tail=0 intents=16 outcomes=15 in_doubt=1 placeholder_segments=0
in_doubt seq=34
checkpoint seq=34 hash=87f5e43b...
result OK
```

(Your numbers differ: the kill lands where it lands.) The log verifies up to its last complete entry; the Intent with seq 34 was synced but its Outcome never written, so it is **in doubt**: the action may or may not have happened. If the kill had cut a record in half, the line would say `torn_tail=1` and the result would still be OK: a torn tail is the normal result of a crash, not tampering. Restart the writer on the same directory; it verifies, cuts a torn tail if there is one, prints the in-doubt list and continues the chain:

```
scratch/audit_log/writer-bin scratch/demo2 5 600
```

```
resume segments=9 next_seq=35 last_hash=87f5e43b... torn_tail=0 in_doubt=1
in_doubt seq=34
done ops=5
```

The run of 100 such kills is `kill_trials.sh` (`examples/apps/audit_log/kill_trials.sh 100 311 [ALGO]`; recorded for the placeholder in `kill_trials.out`: `trials 100 ok 100`; lane 383 ran 12 trials with algorithm 2 and with algorithm 1 forced, both `ok 12`). It injects two crash states a kill does not produce, and labels them (see the script header); its first output line names the algorithm.

### Reconcile the in-doubt Intents

`main DIR reconcile EFFECTS PRINCIPAL [ROLL_BYTES]` finishes or cancels every Intent that has no Outcome by appending an **ordinary Outcome entry** (action 9, `link` = the Intent's seq, `principal` = PRINCIPAL), through the same audit task, chain and segment rolls as the writer. The decision is mechanical and comes from the effects file (the stand-in for the system that performed the action): a seq in the file means the effect was performed, so the Outcome is `outcome` 1 (done), `reason` 4, label `reconciled`; a seq not in the file means it was not, so `outcome` 3 (cancelled), `reason` 5, label `cancelled`. The codes 3, 4 and 5 are conventions of this example (design section 5), not new format. It prints one line per Intent and a count, and a second run finds none and writes nothing.

```
mkdir -p scratch/demo6
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/main.cm scratch/demo6 10 100000 1 2 3     # test-only: the last 3 operations stay in doubt
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/main.cm scratch/demo6 reconcile scratch/demo6/effects.bin 77
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/verify.cm scratch/demo6
```

```
reconciled seq=14 outcome=done
reconciled seq=15 outcome=done
reconciled seq=16 outcome=done
reconciled 3
... in_doubt=0 ...
result OK
```

It refuses (exit 3, nothing written) a log that does not verify, and exit 2 for a missing effects file or a PRINCIPAL below 1 (the log shows who reconciled). The time of the Outcome is 0: the example has no clock. More than 1,024 in-doubt Intents is the existing `in_doubt_table_full` refusal. What this does not do: finish an action (re-perform it), ask a person, or require a second approver or a ticket; those are the questions of design section 9.

## 5. Checkpoint, truncation and what the hash protects against

- **Forgery.** With algorithm 2 an attacker who can write the files cannot change an entry and fix the chain without recomputing SHA-256 over every later entry, which is easy: SHA-256 is public and there is no key. What stops a rewrite of the whole chain is a copy of the head held by someone the attacker does not control (design section 8), and a keyed checkpoint (an HMAC or signature with a key an operator holds) would stop the rewrite even without a copy; that is **not built**. With the placeholder (algorithm 1) the forgery is a CRC and trivial: test "forgeable, a rewritten chain from entry 3 on verifies" in `audit_tests.cm`.
- **Truncation.** Cut the tail on a frame boundary and the log still verifies. Only a checkpoint copied elsewhere notices; `--checkpoint SEQ HASH` takes a decimal number for an algorithm 1 head and 64 hex characters for an algorithm 2 head (the other shape at the checkpoint's seq is a usage error, exit 2):

```
rm -rf scratch/demo2; mkdir scratch/demo2; scratch/audit_log/writer-bin scratch/demo2 20 600 >/dev/null
scratch/audit_log/verify-bin scratch/demo2 | grep ^checkpoint
LAST=$(ls scratch/demo2/audit-*.log | sort | tail -1)
truncate -s $(( $(stat -c %s $LAST) - 144 )) $LAST     # the last frame is an Outcome labelled "done": 8 + 68 + 4 + 64 = 144 bytes
scratch/audit_log/verify-bin scratch/demo2 | tail -1
scratch/audit_log/verify-bin scratch/demo2 --checkpoint 37 52630d37f2d339a3810f271a9c4fbcb0a55fc382808b4b9dd7e8bf82a06b2adf | tail -1
```

```
checkpoint seq=37 hash=52630d37f2d339a3810f271a9c4fbcb0a55fc382808b4b9dd7e8bf82a06b2adf
result OK
result BAD truncated_against_checkpoint first_bad_seq=37                 (exit status 1)
```

(The log is deterministic, so these numbers are the ones your run prints; the test `sha_checkpoint_of_each_shape` finds the last frame boundary itself.)
- **A deleted last segment, a rewritten whole chain, a lost directory entry after power loss:** the same limit; see design sections 2, 5 and 8.
- **Missing events.** The log holds what the engine wrote; an action that bypassed the audit task leaves no entry.

## 6. View and export

`audit_view DIR [--allow-placeholder] [--allow-empty] [--from SEQ] [--count N] [--csv OUT]` runs the verifier's scan first (constant memory) and refuses with the verifier's verdict and exit code when the log is not OK: nothing is shown and no CSV is created for a log that does not verify. Then it prints one line per entry from SEQ for N entries (default all), a label byte outside 32 to 126 shown as `.`:

```
prototype/target/release/caiman-proto --run-c examples/apps/audit_log/sha/audit_view.cm scratch/demo --from 5 --count 3 --csv scratch/demo.csv
```

```
seq=5 time=1700000003 principal=4 action=Read object=2003 link=0 outcome=0 reason=1 label=read
seq=6 time=1700000004 principal=5 action=Intent object=1004 link=3 outcome=0 reason=1 label=withdraw
seq=7 time=1700000004 principal=5 action=Outcome object=1004 link=6 outcome=1 reason=1 label=done
result OK viewed=3
```

With `--csv OUT` it also writes OUT (created or emptied, written, synced, closed; a log that does not verify never touches OUT, so an OUT file from an earlier run stays as it was): a header line `seq,time_utc,principal,action,object,link,outcome,reason,input_digest,label_hex,hash`, then one row per entry shown, LF line ends, no quoting because every field is a number or hex: `action` is its code (1 Login, 2 Read, 3 Write, 4 Approve, 5 Deny, 6 RuleChange, 7 Call, 8 Intent, 9 Outcome), `label_hex` the label in hex, `hash` the stored hash (decimal for algorithm 1, 64 hex characters for algorithm 2).

```
5,1700000003,4,2,2003,0,0,1,62093,72656164,f7dbba18c6658ebf7914d4e506ddc43fc0a1128535d8dc338d06ef1801f6f721
```

Memory is the verifier's buffers, two frame buffers and two line buffers: `peak_live_bytes` was 39,305 for a log of 1,003 entries and 39,303 for 100,286 (C via gcc -O2). Not built: the export to the broker and a trim mode (B-1112).

## Run the tests

```
prototype/target/release/caiman-proto test examples/apps/audit_log/audit_tests.cm
prototype/target/release/caiman-proto test examples/apps/audit_log/audit_sha_tests.cm
cd prototype && cargo test --release --test audit_383 && cargo test --release --test audit_382
```

`24 passed` and `29 passed`, `0 engine diffs` (interpreter and C) for the two `.cm` files; `audit_383.rs` and `audit_382.rs` build the programs through `build.sh` and use `sha256sum` as the independent oracle for every digest.
