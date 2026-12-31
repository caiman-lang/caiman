# kafka-subset results (M2)

Status: current
Area: measurement
Covers: kafka-subset/src, kafka-subset/tests/client.py, kafka-subset/tests/run_all.sh

Std-only Rust broker for one topic, partition 0, plus a stdlib Python test client
(`tests/client.py`) written from the protocol layouts, not from the broker code.
Run with `bash kafka-subset/tests/run_all.sh` (builds release, runs K, D, then N).

## Versions implemented

| API | Key | Version | Request/response header | Flexible |
|---|---|---|---|---|
| ApiVersions | 18 | v0 | req header v1 / resp header v0 | no |
| Metadata | 3 | v1 | same | no |
| Produce | 0 | v3 (record batch magic 2) | same | no |
| Fetch | 1 | v4 | same | no |

ApiVersions advertises exactly these four (min = max). Any other api or version closes the connection.

## Verification status of the wire layouts

Source: https://kafka.apache.org/43/design/protocol (the URL https://kafka.apache.org/protocol is a redirect stub; the same document is at /43/design/protocol). Record batch: https://kafka.apache.org/43/implementation/message-format/. Six web fetches were used in total.

- Verified against the document: request header v1, response header v0, Produce v3 request and response, Fetch v4 request and response, Metadata v1 request and response, record batch v2 field list, CRC-32C coverage (attributes onward), compression bits 0-2, API keys 0/1/3/18, error codes 0 and 3 and 87.
- **(unverified)** ApiVersions v0 request and response layout. Not found in the fetched text (the page was read up to char 300000 of 614877; the section was not located). Taken from memory: empty request body; response `error_code` int16, `api_keys` array of {`api_key`, `min_version`, `max_version`} int16 each.
- **(unverified)** Error code 1 (OFFSET_OUT_OF_RANGE) used for fetch offsets past the log end or negative. Not checked against the document.
- **(unverified)** Record-level zigzag varints and null key encoded as length -1. The document says "varints use the Protobuf encoding" without naming zigzag; zigzag and -1 for null are from memory.
- **(unverified)** acks=0 produces get no response. From memory; not checked against the document.
- **(unverified)** Metadata v1 error for an unknown topic (error 3 with an empty partition list). Not checked.

## Storage and durability

- One segment file `00000000000000000000.log` in the data dir. Batches are stored as received, with baseOffset rewritten to the assigned offset. The CRC does not cover baseOffset, so it stays valid. Compressed batches are rejected (error 87).
- Recovery reads the whole segment, checks each batch (length, magic, CRC-32C, contiguous base offset) and truncates from the first bad or incomplete batch, then fsyncs the truncation. The whole file is read into memory, which is fine for the test sizes but not for large logs.
- Policies (`--policy`):
  - `fsync`: write, then `sync_data`, then ack. The lock is held across the sync.
  - `batch-fsync` (`--window-ms W`, default 5): a syncer thread syncs at most once per W ms; produce acks wait for the sync that covers them (group commit).
  - `none`: write, then ack with no sync. Data survives a process kill through the OS page cache only.
- Fetch serves only durable data: high watermark = the durable offset, so unsynced writes are never returned.
- Fetch returns whole batches from the batch containing the requested offset, up to `partition_max_bytes` (at least one batch). Batch granularity, as the task allowed.
- Simplifications: `min_bytes` is ignored; `max_wait_ms` is honored only when the offset is at the high watermark. Single segment, no retention, no compression, no transactions, no idempotence, no replication.
- SIGTERM is caught via `sigwait` on the main thread (SIGTERM blocked in all threads). The broker syncs any dirty data and exits 0. SIGKILL cannot be caught.

## Results (single run, this machine, Linux 6.18, NVMe, 12 cores)

- **K: PASS.** 10,000 records in 100 Produce requests of 100 records. Fetch-all returned 10,000 records, offsets 0..9999 in order, values equal to what was produced. After SIGTERM (exit 0) and restart on the same dir, the fetch is identical and the broker reports next_offset=10000. 10 more Produce requests of 100 gave offsets 10000..10999 and the full fetch is correct. A torn tail (half a batch appended to the segment) is truncated on restart (file size back to the pre-tear size), the fetch is unchanged, and the next produce gets offset 11000.
- **D (fsync): 100/100 PASS.** Each trial: 0-60 single-record produces (kill between writes) or 20-200 (kill by a timer at 0-50 ms during writes). Every acknowledged record is present after SIGKILL and restart, in order, with contiguous offsets, and no record was produced that the client did not send.
  - Note: none of the 100 D trials produced a torn tail (checked with broker logs: 0 trials logged a truncation). SIGKILL landed between single write() calls. Torn-tail recovery is covered only by the K test, which appends a partial batch by hand.
- **N (none policy), informational: 100/100 trials passed.** This is not a durability claim. Under SIGKILL the OS keeps page-cache writes, so none is expected to pass; the result says nothing about power loss.
- **Not tested: power loss.** SIGKILL does not drop the OS page cache, so the fsync result does not show that acknowledged data survives a power cut or a disk-cache flush failure. That needs a VM or a power-cut harness, which was out of scope.
- **Throughput: not measured.** No numbers are reported.
- **Real Kafka client: not run.** None of kcat, kafka-console-*, or a Python kafka module was on PATH or importable.

## Files

- `kafka-subset/Cargo.toml`, `kafka-subset/Cargo.lock` (no dependencies), `kafka-subset/src/main.rs`
- `kafka-subset/tests/client.py`, `kafka-subset/tests/run_all.sh`
- `.gitignore`: added `kafka-subset/target/`
- Scratch data was written under `scratch/kafka-subset/` and deleted; no broker processes remain.

## Security note (2026-10-10)
An automated commit review flagged resource exhaustion / a defeated cap in `src/main.rs` but gave no detail. Observed: frames are capped at 64 MB (`MAX_FRAME`), the listener binds 127.0.0.1 only, but Fetch `max_bytes` is ignored (`let _ = max_bytes`, line ~541) and `max_wait` is client-controlled, so a client can force large responses and long waits. This is a local reference implementation for the K and D checks, not for exposure; any production broker must enforce per-request and per-connection limits. Not fixed here.
A second automated review (no detail given) listed two more classes for `src/main.rs`: input-validation / log poisoning (client-supplied strings such as topic names written to logs unescaped) and length truncation in a size or length conversion. Both are unverified by us and unfixed; the same scope note applies (local reference only, not for exposure). To check before any reuse: escape client strings in logs, and use checked `usize`/`i32` conversions for all lengths.
