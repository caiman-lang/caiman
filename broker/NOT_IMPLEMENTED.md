# NOT_IMPLEMENTED: Caiman Kafka-subset broker (broker/broker.cm)

Status: current
Area: plan
Covers: broker/broker.cm, broker/FINDINGS.md, kafka-subset/src/main.rs

What the Caiman broker does not do, or does differently from the Rust reference (`kafka-subset/src/main.rs`).
Language gaps behind these are in `broker/FINDINGS.md` (F-numbers below).

## Not implemented (rejected)

- **Policy `batch-fsync`** (and `--window-ms` has no effect). `broker/caiman-broker` exits 2 with a message
  for `batch-fsync` and exits 64 for any other unknown policy. The group-commit syncer (a thread that syncs at
  most once per window) needs a background riverflow that waits on a timer or a sync request; the port
  ran only `fsync` and `none`. Reason: the scope of this task.
- **Compression**: compressed batches are rejected (Produce error 87), as in the reference.
- Transactions, idempotence, replication, retention, multiple topics or partitions (only `events`/0 is served;
  other names get error 3 as in the reference).

## Different from the reference

- **Fetch long poll**: `max_wait_ms` is ignored. The reference waits when the offset is at the high watermark
  and `max_wait > 0`; the Caiman broker answers at once. The test client sends `max_wait = 0`, so no test
  depends on it.
- **Fetch reads and CRC**: Lane 012: the index is now dense (one entry per batch, 16 bytes) and a Fetch plan reads nothing from the file; the Fetch data then goes by `sendfile` (`CAIMAN_SENDFILE`, default 1) from a read-only handle each connection opens on the segment, or by one `pread` into the frame when it is 0. The next paragraph describes the earlier sparse form (kept for the record): a Fetch finds its start through the sparse index (one entry per about 4 KiB, built at
  recovery and extended on append; DECISIONS 75.3), then reads one window of the segment from that entry (at most
  the request's max bytes plus 4 KiB, capped at 4 MiB) and takes the batch headers it needs from it (a header
  outside the window is read alone), then reads the range into the response. Round 83: two `pread` calls per
  Fetch, down from about 52. The window is copied once more than the range (see broker/FINDINGS.md F22). It does not re-check the CRC of the batches it returns: every batch was checked
  when it was appended or recovered, and a torn tail is truncated at recovery, so the bytes on disk are the bytes
  that were checked. The reference re-reads the segment, so a byte changed on disk after that point is returned by
  this broker and not by the reference; not tested.
- **Fetch cost, measured** (correctness-grade counter, DECISIONS 52.3, not timing; round 83, one connection, fetch
  mode, 100 batches of 100 records): `bytes_copied` per Fetch is about 1.68 MB (round 82 build: 1.12 MB; the window
  read is the extra copy, FINDINGS F22). `bytes_zeroed` per Fetch about 1.13 MB (was 0.57 MB). `pread` calls per
  Fetch 2 (was 52). Per Produce (round 83, one connection): `bytes_copied` 33.4 KB (unchanged), `bytes_zeroed`
  16.9 KB (was 28.9 KB), 31 allocations (was 35), 5.0 syscalls (was 6.7). The counter runs are in FINDINGS F26.
- **Memory**: Bytes buffers are freed when their owner ends (C backend, DECISIONS.md 35.4; see
  prototype/NOT_IMPLEMENTED.md). Round 83: a Produce leaked its 11 KB batch and an empty buffer per request (FINDINGS
  F10), and a Fetch leaked two empty buffers; both are fixed. Live blocks are flat (28 with one connection, 80 with
  eight) for 500 and for 2,000 Produce requests, and for Fetch (`prototype/tests/leak_broker.rs` asserts the Produce
  case in `cargo test`). A name moved on only some paths is still freed by nobody (FINDINGS F25); the broker avoids
  it where it moves a buffer. Metadata and error paths are not covered by the check.
- **Connection buffers**: the request buffer and the frame header are allocated once per connection and reused while
  the request size is unchanged (a new buffer is made when it changes; FINDINGS F24b). Response buffers are made per
  response.
- **Directory sync**: the reference syncs the data directory after creating or recovering the segment. The
  Caiman broker cannot (no directory sync builtin, F8); the wrapper does `mkdir -p` only.
- **Directory and stderr messages**: no recovery message on stderr and no `stopped on signal` line (no stderr
  output in the language, F7). Exit statuses match: 0 on SIGTERM, 2 on I/O failure.
- **READY line**: `READY port=P policy=X next_offset=N`, the same format as the reference (built from Bytes, F4).
- **SIGTERM**: exits 0 at once through a handler (`_exit`). The reference syncs dirty data first; the Caiman
  broker syncs in the append path instead (`fsync` before each acknowledgement; under `none` there is no sync,
  as in the reference), so nothing is pending at exit.
- **Scheduler trace**: off in the wrapper (`CAIMAN_TRACE=off`). The reference prints nothing on stdout except
  READY; the Caiman broker matches that.
- **Errors**: any malformed frame, unknown API or version, or parse failure closes the connection, as the
  reference does. A run-time error inside the Caiman program (for example a Bytes index out of range) exits
  the whole broker with status 1; the parsing code checks every bound first so that does not happen on a
  malformed request, but this is not proven.
- **Power loss**: not tested (the same as the reference; SIGKILL only).
- **Connection limit of the fast scheduler**: the runtime keeps per-descriptor tables for 16,384 descriptors
  (`RT_MAXFD`; epoll registration and the read hint). Each connection holds two descriptors (the socket and a
  read-only File), so about 8,000 simultaneous connections stay on the fast path (tested: 2,200, bounded CPU per
  request, `bench/b5b_broker_test.py`). Above that every wait is a `poll(2)` over all waiters: still correct, about
  14x the system time per request (measured before the table was raised: 0.76 ms per request at 5,000
  connections). The limit is not reported at run time. The process file limit (`ulimit -n`) still applies.
- **`max_bytes = -1` in Fetch**: read unsigned, so the response carries everything that fits in 2^32-1 bytes; the Rust
  reference returns one batch. Pre-existing (9 differences in the F4 mixes, all with this value;
  `bench/b5b_diff.py` records them as known).
