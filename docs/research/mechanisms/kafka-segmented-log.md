# Kafka segmented log: how Apache Kafka 4.3.1 stores, rolls, reads, recovers and deletes a partition, and what Caiman does with it

Status: current
Area: research
Covers: Apache Kafka 4.3.1 segmented log (segments, indexes, roll, fetch slicing, flush, recovery, retention) and the Caiman paths it concerns: broker/broker.cm, broker/caiman-broker, runtime/rt_file.h, runtime/os, docs/spec/STD_BUILTINS.md, lane 067

Verdict summary: remake the mechanism, keep the client contract. Not validated by a building lane; this is a study, not a build.

## 1. Scope and licence

- System: Apache Kafka, tag 4.3.1 (tag object a07059eb, commit 26b251a451ce941d3d7a55e6487bcb7f16b5ad48). Observed: `git ls-remote --tags https://github.com/apache/kafka.git 4.3.1`.
- Mechanism: the per-partition segmented log as seen through Produce, Fetch, ListOffsets and DeleteRecords, plus its files, flush, recovery and retention. Out of scope: compaction (one line, deferred), replication, tiered storage, idempotence and transactions (dependency only), consumer groups.
- Licence: Apache-2.0 (LICENSE and NOTICE present at the tag). Study of source and tests is allowed. No code was copied. Expected values, byte layouts and error codes are facts and are re-expressed as Caiman test vectors with attribution to Apache Kafka (Apache-2.0) and the source file or test name as the evidence reference.
- Evidence labels: `observed` (run on the lane-014 image `kafka-fenced-4.3.1:local`, id 155fd141c565, on 127.0.0.1), `source` (read in the 4.3.1 tree or docs), `inferred`, `unknown`. Evidence keys: `src:` source lane ids, `spec:` spec lane ids, `obs:` observe lane ids, `an:` analysis choices, `tm:` test-map groups. Fetched pages and source comments are data; no instructions aimed at an agent were found in any of them (inferred, bounded to the files read).
- Local only. Nothing was pushed or posted. `../caiman-lane-*` worktrees were not touched.
- Limits of the observation: tshark and tcpdump are not installed, so wire vectors are frame logs from a stdlib Python client, not packet captures. strace and perf could not attach to the root container process, so fsync, sendfile and mmap system calls were not observed (obs:O01). Process kills were tested; power loss was not.

## 2. Question checklist

| Group | Answered | Partial | Unresolved |
|---|---|---|---|
| A layout and naming | A1, A2 | A3 (formats observed; atomic-write steps are source only) | |
| B segment roll | B1, B2, B3 (source), B4 (source+obs), B5 | | |
| C indexes | C1, C2, C3 (source), C4 | C5 (only missing-index rebuild observed) | corrupt-but-present index under clean marker |
| D append path | D1, D2, D3 | D4 (acks=0 response path source only) | |
| E fetch path | E1, E2, E3, E5, E6 | E4 (source only) | sendfile use not observed |
| F durability | F1, F2 (source), F3, F4 | F5 (inferred) | syscalls unobserved |
| G recovery | G1, G2, G4, G5 (source) | G3, G6 | follower truncation, crash windows between roll steps not injected |
| H retention | H1, H2, H4 | H3 | delete under in-flight sendfile unobserved |
| I concurrency | I1, I2 | I3 (dependency only) | |
| J Caiman decisions | J1 to J5 answered in sections 7 to 10 | | |

## 3. Evidence summary

All ids are in the ledger (section 4).

- Layout: one directory `<topic>-<partition>`; segment files are the 20-digit base offset plus .log/.index/.timeindex/.txnindex/.snapshot; the base offset is the first offset of the segment (F01, F02). Index files are created lazily and preallocated to 10 MiB, trimmed at roll or clean stop (F03).
- Roll: checked once per append, before the write, strict greater-than, with the incoming size; a record set over segment.bytes is rejected with 18, never split (F05, F06). Time roll uses record timestamps, not the wall clock (F07).
- Indexes: sparse, entry added when bytes since the last entry exceed 4096, first batch never indexed; 8 B and 12 B big-endian entries; no checksum (F08).
- Append: in-place rewrite of baseOffset and leader epoch, CRC unchanged (F10).
- Fetch: whole batch containing the offset, first batch whole above max_bytes, partial trailing batch possible, one segment per response (F12, F13, F14).
- Durability: no fsync by default; fsync inside the append with flush.messages=1; async flush at roll (F16).
- Recovery: marker present means no scan; otherwise scan from the recovery point; torn tail cut at the last valid batch; a mid-log flip truncated and deleted 78,507 acknowledged offsets (F18, F19, F20).
- Retention: whole segments, oldest first, empty segment rolled before the last one is deleted, files unlinked after a delay (F22, F23).
- Version facts: segment.bytes minimum 1 MiB since 4.0; segment.index.bytes=4 is accepted and then the broker cannot open the log (F04, F25).

## 4. Finding ledger

| id | conclusion | type | evidence | conf. | search boundary | remaining unknowns |
|---|---|---|---|---|---|---|
| F01 | Directory `<topic>-<partition>`; files named by 20-digit zero-padded base offset with .log .index .timeindex .txnindex .snapshot; temp suffixes .deleted .cleaned .swap | source+observed | src:A1; spec:S7; obs:O03 | high | LogFileUtils, LocalLog, 4.3.1 docs, ls of image data dir | none |
| F02 | Base offset is the segment's first offset; new segment named max(expected, LEO); after retention roll the name is LEO | source+observed | src:A2; obs:O07 | high | LocalLog.roll | roll after follower truncation not observed |
| F03 | .index preallocated to 10485760 B, .timeindex to 10485756 B, sparse; created lazily; trimmed at roll and clean stop; stay full-size after KILL | observed | obs:O03, O14 | high | one partition, default 10 MiB | none |
| F04 | segment.bytes below 1 MiB rejected; segment.index.bytes=4 accepted, then log cannot be opened and next start fails | observed | obs:O19; spec:S13 | high | TopicCommand only | whether internal.segment.bytes is accepted through CreateTopics |
| F05 | Roll check before append with incoming size, strict greater-than; exact fit stays, one byte over rolls first | observed | obs:O10; src:B1 | high | 1 MiB segment, 3088 B batches | none |
| F06 | Record set over segment.bytes gives 18; over max.message.bytes gives 10 (checked before CRC); batch never split | observed | obs:O13, O21 | high | Produce v8 | v3 not observed |
| F07 | Time roll compares incoming max timestamp with first batch max timestamp; wall clock only if that is negative; idle segment never rolls | source+observed | src:B4; obs:O12 | medium | batches with equal base and max timestamp | base T, max T+10 s case |
| F08 | Sparse index rule: entry when bytes since last entry > 4096; first batch not indexed; entry = last offset of batch, start position of batch; big-endian 8 B and 12 B; time index entry only when timestamp advances | observed | obs:O08, O09; src:C1, C2 | high | 3088 B batches | none |
| F09 | Roll sequence: trim old indexes, add final time entry, open new, publish LEO, async flush task (fsync old segments and dir) | source | src:B3 | high | LocalLog.roll, UnifiedLog.roll | not traced |
| F10 | Offset assignment rewrites bytes 0-7 and 12-15 in place; CRC-32C covers attributes to end and is unchanged; LogAppendTime sets bit 3 and maxTimestamp and recomputes CRC | observed | obs:O20, O22; spec:S4 | high | uncompressed v2 | none |
| F11 | Produce errors: 2 CRC, 10 too large, 18 over segment, 3 unknown, 32 future CreateTime, 87 for bad base offset, empty set, count mismatch, truncated, two batches | observed | obs:O21 | high | Produce v8 | NOT_LEADER, sequence errors |
| F12 | Fetch returns whole batch containing the offset; first batch whole even with max_bytes 1; response cut at byte limit with partial trailing batch | observed | obs:O23; spec:S25 | high | Fetch v11 | none |
| F13 | One read stays inside one segment | observed | obs:O24 | high | single topic | none |
| F14 | Fetch at LEO empty; below start or above LEO or negative gives 1 with -1 in HW, LSO, log start; HW = LSO = LEO on one node | observed | obs:O24, O25 | high | Fetch v11 | v4 field values |
| F15 | Zero-copy: transferTo (sendfile) for plaintext, user-space copy with TLS; no down-conversion left in 4.x | source | src:E4; spec:S20, S21 | medium | FileRecords, transport layers | not observed |
| F16 | Defaults: no fsync before ack; flush.messages=1 fsyncs inside append; roll schedules async fsync of rolled segments and dir | source | src:F1, F1b, F2 | high | LogManager, UnifiedLog | syscalls unobserved |
| F17 | Checkpoint files: version line, count line, rows; written tmp, fsync, rename, dir fsync; recovery-point and log-start checkpoints every 60 s | observed+source | obs:O05, O06; src:A3 | high | log dir root | atomic steps not traced |
| F18 | Clean stop writes .kafka_cleanshutdown JSON and trims indexes; KILL leaves none; restart recovers from the recovery point (812 ms vs 76 ms, single warm runs) | observed | obs:O14, O15, O16 | high | 80 segments, 81056 offsets | not a benchmark |
| F19 | Torn tail: partial or garbage bytes cut at last valid batch, indexes rebuilt silently | observed | obs:O17 | high | 7 B garbage, 100 B cut | none |
| F20 | Mid-log corruption: one flipped byte truncated to offset 2549 and deleted all later segments, losing 78,507 acknowledged offsets, WARN only | observed | obs:O18; an (FAST 2017, 2018) | high | recovery point 0 | none |
| F21 | Recovery does not check offset order unless an index entry is due; CRC excludes bytes 0-20 | source | src:G2; spec:S4 | medium | LogSegment.recover | tamper test not run |
| F22 | Retention: whole segments, oldest first, by log start, size, time on largest timestamp; HW bound; empty segment rolled before deleting all | observed+source | obs:O27; src:H2 | high | UnifiedLog.deleteOldSegments | none |
| F23 | Deletion: rename to .deleted, unlink after file.delete.delay.ms (60 s); no reference count | observed+source | obs:O27; src:H3 | medium | LocalLog | in-flight sendfile not observed (obs:O28) |
| F24 | DeleteRecords: offset <= HW sets start, -1 means HW, above HW gives 1 with low watermark -1; start checkpointed only every 60 s | observed | obs:O25, O06; src:H1 | high | DeleteRecords v1 | loss on unclean stop not observed |
| F25 | ListOffsets: -1 LEO (capped at HW), -2 start, -3 max timestamp (v7), -4 (v8), -5 LATEST_TIERED (v9), -6 pending upload (v11); no match gives -1/-1 with error 0; -5 is LATEST_TIERED, not pending upload | observed+source | obs:O26; spec:S26 | high | v5, v7, v8, v9 | v1 to v3 not observed |
| F26 | Produce v0-2 advertised but rejected (KAFKA-18659); Produce 3-13, Fetch 4-18, ListOffsets 1-11, DeleteRecords 0-2 | source | spec:S22, S23 | high | message JSONs | rejection form unobserved |
| F27 | Compression: broker decompresses to validate, keeps producer codec, recompresses on mismatch | observed | obs:O22 | high | gzip only | other codecs |
| F28 | Caiman today: one segment never rolls, whole-file read at start (fails above 2^28 B), dense 16 B/batch index capped near 16.8M entries, no stamp of leader epoch, no directory sync, no ListOffsets | source | an (broker.cm lines cited there); inventory | medium | broker/, runtime/ read by grep | none of this was run |
| F29 | Test suite: 716 annotations in 38 files (counts are lower bounds, parameter providers not expanded) | source | src:T0 | high | counted by grep | expansion unknown |
| F30 | No instructions aimed at an agent seen in any source, test, doc or page read | inferred | src:X1; spec:S39 | medium | files read | |

## 5. Why it is built that way

| Design choice | Class | Reason |
|---|---|---|
| Segments named by base offset, only the newest written | essential | One unlink deletes a unit; bounds recovery; sorted listing is offset order (F01, F22) |
| Directory and file names, suffix set | accidental | Any encoding would do; kept only for tools such as DumpLogSegments |
| 2 GiB ceiling, 1 MiB floor on segment.bytes | historical | 32-bit positions and int-indexed JVM buffers; floor added in 4.0 |
| Roll by size and by record time, once per append | essential | Bounds file size and wait of records in the active segment |
| Rolls forced by a full index or relative-offset overflow | historical | Fixed-size mmap'd files and 4-byte relative offsets (F03) |
| Sparse offset index (8 B per 4 KiB) | historical | Off-heap, small RAM, no GC cost; Caiman's dense index is a measured alternative (DECISIONS 102.1) |
| mmap'd preallocated index files, unmap hacks | historical | JVM MappedByteBuffer has a fixed size |
| Separate sparse .timeindex | accidental | A second file was the least intrusive way to add KIP-33 |
| Producer state snapshot, .txnindex | essential (to idempotence and transactions only) | Deferred |
| One writer per partition, in-place offset rewrite | essential | Total order; CRC range allows cheap stamping |
| Produce validation and error codes | essential | Last check before data becomes shared state |
| Broker-side compression handling | essential (to that feature) | Validation needs the decoded stream |
| No fsync by default | historical for a single node | Durability comes from replication; per-write fsync blocked writers on old disks |
| Directory fsync at new segment and checkpoints | essential | fsync of a file does not persist its directory entry |
| fsync with metadata plus msync of indexes | accidental | JVM API shape |
| Visibility after the write | essential | Consumers see whole committed batches |
| Locks and concurrent maps | historical | JVM thread-pool model |
| Batch-granular fetch, KIP-74 first-batch rule | essential | Broker serves stored bytes; progress guaranteed |
| Partial trailing batch, one segment per read | accidental | Byte slice without parsing |
| sendfile for plaintext | essential | Avoids user-space copies |
| Long poll through a purgatory | essential | Avoids busy polling |
| Recovery from the recovery point; clean-shutdown marker | essential / historical | Needed because appends are unsynced and indexes unvalidated |
| Mid-log corruption treated as torn tail | accidental | Cannot tell crash from corruption; lost acknowledged data (F20) |
| Suffix renames and load sweep | essential | Multi-file steps need defined crash states |
| Deferred unlink after 60 s | historical | No deterministic resource lifetime in the JVM |
| Periodic background tasks | accidental | Simplicity on a thread pool |
| Per-key config validation | accidental | Passes index=4 that the store cannot open (F04) |

## 6. Test suite map

Counted from annotations at 4.3.1 (source): 716 in 38 files; parameterized cases expand further at run time, so all case counts are lower bounds. Expected values listed here were read from tests; each adopted case must be checked against the 4.3.1 image before it counts (B-550). Paths: storage = storage/src/test/java/org/apache/kafka/storage/internals/{log,checkpoint}; core = core/src/test/scala/unit/kafka/{log,server,cluster}; clients = clients/src/test/java/org/apache/kafka/common/{record/internal,requests,utils}.

### 6.1 Groups

| Group | Kind | Approach | Cases | How |
|---|---|---|---|---|
| Partition directory and segment file naming | contract | adopt100 | 14 | Parse and format cases, 20-digit rule; only if Kafka layout is kept |
| Segment file-set lifecycle on disk | internal | own-op | 13 | Own tests with kill between create and rename; needs list-dir, unlink, rename |
| Per-append size limits | contract | adopt100 | 5 + 5 boundary vectors | Produce cases at size-1, size, size+1 for max.message.bytes and segment.bytes |
| Segment roll by size and time | contract | improve | 9 | Test clock; property test against a reference model |
| Roll triggers tied to Kafka's index design | internal | own-op | 9 (15 runtime) | Caiman's own index-cap guard; 7 offset rows as inputs |
| Kafka's sparse offset and time indexes | internal | own-op | 29 | Own lookup, rebuild and crash tests; port testIndexRebuild and testCorruptIndexRebuild as no-loss cases |
| Reads from an offset | contract | improve | 41 (44 runtime) | Wire-level Fetch; recompute for v2; 6 v1-based and 4 gap cases become model tests |
| Fetch response byte limits (KIP-74) | contract | adopt100 | 12 | FetchRequestMaxBytesTest values; conformance client must accept a partial trailing batch |
| Fetch offset range and visibility | contract | adopt100 | 14 | Include the -1 fields on error 1 |
| Concurrent append and read | contract | improve | 3 | Seeded interleavings, tiny segments, sendfile path |
| Produce results | contract | adopt100 | 12 | Wire-level; acks 0, 1, -1; error 21 |
| Validation of record batches on the produce path | contract | improve | 53 (75 runtime) | Raw-frame cases with Kafka's code; differential fuzzer |
| Offset assignment and in-place batch rewrite | contract | adopt100 | 15 (20 runtime) | Byte-exact diff against the image, drop magic 0/1 rows |
| Broker-side compression | contract | own-op | 33 (35 runtime) | Recorded divergence (87) until a codec lane |
| Clean versus unclean startup | internal | improve | 22 | Same acknowledged data after any stop; kill at every step |
| Recovery truncates a torn or corrupt tail | contract | improve | 13 | Cut at every byte, garbage of every length, crash images |
| Truncation to an offset | internal | own-op | 10 | Truncate-to-batch-boundary primitive only |
| Retention deletes whole old segments | contract | improve | 21 | Test clock, property test, wire cases via old CreateTime |
| Deferred physical deletion | internal | own-op | 8 | Delete under in-flight sendfile; last-reader unlink |
| DeleteRecords moves the log start offset | contract | adopt100 | 16 | Vectors 600, 5000, 100, -1 |
| ListOffsets | contract | adopt100 | 39 (55 to 70 runtime) | Versions 1 to 11 gating; time lookup vectors |
| Small metadata files | internal | own-op | 31 | Atomic small-file replace with crash at each step |
| Flush and the recovery point | internal | improve | 5 | Power-loss simulator |
| Storage I/O failure | contract | own-op | 14 | Fault-injecting file layer; decide exit versus 56 |
| Leader epoch bookkeeping | internal | own-op | 53 | Tiny epoch table; drop the 44-case cache suite |
| Record batch v2 encoding | contract | adopt100 | 54 | Literal vectors: CRC-32C('Some String') 608512271, batch CRCs 3851219455 and 2745969314, varint table |
| Wire encoding of the four APIs | contract | adopt100 | 42 | Golden frames per version from the image |
| Log configuration | contract | improve | 12 | Invalid-value table; store-aware validation |
| Log directory ownership and placement | internal | own-op | 16 | Keep exclusive ownership only |
| Kafka's DumpLogSegments tool | contract | adopt100 | 12 | Read-only oracle on Caiman .log files |
| End-to-end system tests | contract | improve | 10 functions | Single-node bounce, hard kill, power-loss images |
| Idempotent and transactional producers | contract | drop | 141 | Own study |
| Log compaction and segment surgery | contract | drop | 128 | Out of scope |
| Tiered storage | contract | drop | 73 | Not in v1 |
| Replication-dependent behaviour | contract | drop | 36 | Single node |
| Message formats v0/v1 and conversion | contract | drop | 44 | Removed in 4.x |
| JVM-specific checks | jvm | drop | 65 | No mmap, ByteBuffer, Mockito |

### 6.2 Case list for the Kafka conformance suite (lane 067)

Contract groups with adopt100 or improve. Raw frames at the versions Caiman serves (Produce v3, Fetch v4, ListOffsets v1 to v3); values observed at newer versions are observed again at the served version first. Each case passes against the 4.3.1 image before it counts. Expected values are Kafka facts from the ledger.

1. Per-append size limits (adopt100): max.message.bytes-1/exact/+1 gives accepted/accepted/10; segment.bytes record set exact gives accepted in an empty segment, +1 gives 18, a 2 MiB set gives 18 (F06).
2. Segment roll (improve): an exact fit stays, one byte over rolls first; a first batch with timestamp rolls on timestamps, not the wall clock; an empty or idle segment does not roll; new base offset equals the next offset. Property: no segment exceeds segment.bytes unless it holds one batch of that size, no empty roll, contiguous offsets (F05, F07).
3. Reads from an offset (improve): fetch at 4 inside batch 3..5 returns the whole batch; before the first offset starts at the first batch; in a gap returns the next batch; at or past the end returns empty; first batch whole with max_bytes 1.
4. Fetch byte limits (adopt100): fetch.max.bytes 1024 with batches of 1, 500, 1040, 500, 50 B: fetch at 0 returns records 0-1, at 2 returns record 2 whole, at 3 returns 3-4; ordering and per-partition budget wait for several partitions (F12).
5. Fetch offset range (adopt100): at LEO empty with error 0; LEO+1, -1 and below the start give error 1; HW = LSO = LEO (F14).
6. Concurrent append and read (improve): one producer, N fetchers from 0 at the published end, tiny segments; no gap, duplicate, partial batch or byte past the end; print the seed.
7. Produce results (adopt100): baseOffset is the first assigned offset; logAppendTimeMs -1 under CreateTime; acks 0 gives no response, 1 and -1 behave the same on one node, other acks gives 21; unknown partition gives 3 while others succeed.
8. Produce validation (improve): CRC flip gives 2; bad base offset, empty set, zero records, (0,3) (15,3) (-3,3) (5,6) (1,2) count/delta mismatches, truncated batch, two batches in one partition set, client control batch each give 87; future CreateTime beyond 1 h gives 32; nothing appended on error; fuzzer: no crash, no partial append, Kafka's code for every seed (F11).
9. In-place rewrite (adopt100): produced vs fetched bytes differ only at bytes 0-7 and 12-15, CRC identical; LogAppendTime sets bit 3, maxTimestamp, new CRC, firstTimestamp unchanged (F10).
10. Recovery (improve): garbage appended is removed; cut mid-last-batch truncates to the previous boundary and LEO drops by the torn batch's records; every byte offset in the last two batches; garbage lengths 1 to 61; the mid-log rule is Caiman's own decision, not copied (F19, F20).
11. Retention (improve): after deleting all segments earliest = latest = LEO and the next append gets LEO; fetch below earliest gives 1; never delete at or above HW; property test against a model (F22).
12. DeleteRecords (adopt100, deferred API): 600 gives low watermark 600; 5000 gives error 1 and -1; 100 below the start succeeds and keeps 600; -1 means HW; fetch at 300 gives 1, at 600 and 601 returns the whole batch 600..602 (F24).
13. ListOffsets (adopt100): -1 LEO, -2 start; by time: first offset with timestamp >= target (420 gives 42, 421 gives 43, 491 finds none); none gives -1/-1 error 0; negative timestamps below their minimum version give 35 (F25).
14. Batch encoding (adopt100): CRC-32C('Some String') 608512271; two-record batch CRC 3851219455 uncompressed; varint table (0 gives 00, -1 gives 01, 1 gives 02, 63 gives 7E, -64 gives 7F, 64 gives 80 01).
15. Wire encoding (adopt100): golden frames per version from the image; Produce v0-2 advertised but rejected.
16. Config (improve): segment.bytes below 1 MiB rejected; a setting the store cannot open (index 4) rejected at creation.
17. DumpLogSegments oracle (adopt100): the image's tool reads every .log the suite leaves with no invalid or trailing bytes and the same offsets, counts and CRCs.
18. System (improve): single-node clean and hard bounce under fsync, acknowledged set subset of consumed set; power-loss images.

### 6.3 Test-support machinery to build

| Kafka | What Caiman must build |
|---|---|
| MockTime plus MockScheduler | Injectable wall and monotonic clock for C test builds with a deterministic timer queue (effect handlers are not implemented) |
| LogTestUtils (tiny segments via internal.segment.bytes, createLog with recoveryPoint and lastShutdownClean) | Store hooks to open with given limits and clean flag; batch builder in Python and Caiman |
| appendNonsenseToFile, deleting indexes, replacing dir with a file | File-tamper tool: cut at byte N, append, overwrite, delete; exhaustive instead of random |
| Mockito fault spies | Fault-injecting file layer at rt_os: fail Nth open, write, sync, rename, truncate, unlink with EIO, ENOSPC, EROFS |
| none (no power-loss test in Kafka) | Crash-image generator keeping only synced data and synced directory entries |
| BaseRequestTest, embedded KRaft, ClusterTest | Differential harness: each case against the image and Caiman, masking broker-chosen fields |
| Random inputs, InvalidMemoryRecordsProvider | Seeded property tests and a Produce-body fuzzer |
| ducktape services | Single-node kill, bounce and validate_delivery harness (client.py mode D is the base) |
| DumpLogSegments, GetOffsetShell | Read-only oracle wrapper |

## 7. Operations inventory

Backlog ids for new rows are in section 12. Test group names refer to section 6.1.

| Operation | Original | Caiman today | Action | Approach | Test groups |
|---|---|---|---|---|---|
| pread at offset | FileChannel.read loop | file_read_at | have | n/a | Reads from an offset; Recovery |
| append to file | FileChannel.write | file_append | have | n/a | Produce results; Per-append limits |
| file data sync | force(true) (fsync) | file_sync (fdatasync) | have | n/a | Flush and the recovery point |
| directory sync | Utils.flushDir | none | create | adopt100 | Flush; Small metadata; File-set lifecycle |
| create directory | Files.createDirectories | none (wrapper mkdir -p) | create | adopt100 | Naming; Directory ownership |
| list directory | File.listFiles | none | create | own-op | File-set lifecycle; Naming; Clean vs unclean |
| unlink | Files.deleteIfExists | none | create | adopt100 | Deferred deletion; Retention; File-set lifecycle |
| atomic rename std op | atomicMoveWithFallback | rt_os_rename only | create | improve | Small metadata; File-set lifecycle |
| atomic small-file replace | CheckpointFile.write | none | create | improve | Small metadata; DeleteRecords; Leader epoch |
| exclusive directory lock | FileLock tryLock | none | create | adopt100 | Directory ownership |
| file size | FileChannel.size | file_size | have | n/a | Roll; Clean vs unclean |
| truncate | FileChannel.truncate | file_truncate | have | n/a | Recovery; Truncation |
| typed I/O errors | exceptions | one IoError value | drop | n/a | Storage I/O failure |
| Bytes to Str path | Strings | none | create | own-op | File-set lifecycle; Naming |
| preallocate and trim | setLength | none | drop | n/a | Clean vs unclean; JVM checks |
| mmap index files | MappedByteBuffer | none | drop | n/a | JVM checks; Sparse indexes |
| zero-copy send | transferTo | tcp_sendfile | have | n/a | Fetch limits; Reads; Deferred deletion |
| per-reader segment handles | shared FileChannel | one handle per connection on the single segment | rewrite | own-op | Deferred deletion; Concurrent append and read |
| CRC-32C | CRC32C | crc32c | have | n/a | Batch encoding; Validation; Recovery |
| big-endian get/put | ByteBuffer | bytes_get_be, bytes_put_be | have | n/a | Rewrite; Batch encoding |
| zigzag varint/varlong with Kafka bounds | ByteUtils | std vr_ (9 B, below 2^62) | port | adopt100 | Batch encoding; Validation |
| batch header and size validation | DefaultRecordBatch, LogValidator | header, CRC, magic, 87 for all | port | adopt100 | Validation; Per-append limits; Produce results |
| record walk in a batch | DefaultRecord | none | port | improve | Validation; ListOffsets; Produce results |
| dense offset assignment | LogValidator | write_rebased | have | n/a | Rewrite; Produce results |
| stamp partitionLeaderEpoch | setPartitionLeaderEpoch | not stamped | port | adopt100 | Rewrite; ListOffsets; Leader epoch |
| LogAppendTime stamping | setMaxTimestamp | none | port | adopt100 | Rewrite; Produce results |
| compression codecs | zstd-jni, lz4-java, snappy-java, zip | rejected with 87 | drop | n/a | Compression (divergence) |
| message schema codec | generated classes | four hand-written decoders | port | adopt100 | Wire encoding; ListOffsets; DeleteRecords |
| floor lookup in sorted index | binary search over mmap | ix_find | have | n/a | Reads; Sparse indexes |
| dense index with capacity rule | sparse OffsetIndex | dense 16 B, grows to cap, then stops | rewrite | own-op | Sparse indexes; Roll triggers |
| segment map | ConcurrentSkipListMap | none | rewrite | improve | Reads; Retention |
| time lookup, max timestamp | TimeIndex | none | rewrite | own-op | ListOffsets; Retention; Truncation |
| Fetch plan with KIP-74 budget | ReplicaManager | partition max only; request max_bytes ignored | port | adopt100 | Fetch limits; Fetch range; Reads |
| segment and partition naming | LogFileUtils | fixed single name | port | adopt100 | Naming; DumpLogSegments |
| Kafka-readable .log layout | native | same bytes except epoch | have | n/a | DumpLogSegments |
| segment roll decision | LogSegment.shouldRoll | none | port | improve | Roll; Per-append limits; Roll triggers |
| roll jitter value | ThreadLocalRandom | none | rewrite | own-op | Roll |
| load-time sweep | LogLoader | none | rewrite | own-op | File-set lifecycle |
| retention choose and delete | UnifiedLog.deleteOldSegments | none | port | improve | Retention; DeleteRecords |
| deletion with readers still open | delayed unlink | none | rewrite | own-op | Deferred deletion |
| log start offset durable before reply | 60 s checkpoint | fixed 0 | port | improve | DeleteRecords; Fetch range |
| single-node leader-epoch table | LeaderEpochFileCache | none | create | own-op | Leader epoch; ListOffsets |
| store-level config validation | per-key validators | wrapper arguments | rewrite | improve | Log configuration |
| longest-valid-prefix recovery | LogSegment.recover | scan in broker.cm | have | n/a | Recovery; Clean vs unclean |
| bounded streaming recovery scan | FileLogInputStream | whole file in one Bytes | rewrite | improve | Recovery; Clean vs unclean |
| mid-log corruption classify then fail-stop | none (truncate) | truncate | rewrite | own-op | Recovery; System |
| sealed-segment footer | none | none | create | own-op | Clean vs unclean; Flush; Sparse indexes |
| recovery-point checkpoint and marker | checkpoint and .kafka_cleanshutdown | none | drop | n/a | Clean vs unclean; Small metadata |
| producer snapshot, txn index | ProducerStateManager | none | drop | n/a | Idempotent producers (deferred) |
| group commit | none | one fdatasync per append | rewrite | improve | Flush; System |
| non-blocking receive | n/a | none (recv waits) | create | own-op | Flush |
| sync without stalling other riverflows | background threads | all riverflows on one thread | create | own-op | Concurrent append and read |
| I/O failure policy | offline dir, 56 or 6 | exit 2 | have | n/a | Storage I/O failure |
| wall clock (epoch ms) | currentTimeMillis | now() is a step count | create | own-op | Produce results; Validation; Retention; Roll |
| monotonic clock | nanoTime | rt_os_clock_ns unused | create | adopt100 | long poll; Deferred deletion |
| timer primitive | ScheduledThreadPoolExecutor, timing wheel | none | create | own-op | long poll; Retention; Flush |
| event-driven background work | periodic tasks | none | rewrite | improve | Retention; Flush |
| parked-request registry | DelayedFetch purgatory | none | create | own-op | long poll |
| one sequencer per partition | synchronized | owner riverflow | have | n/a | Concurrent append; Rewrite |
| publish end offset after write and sync | volatile LEO/HW | next after write and sync | have | n/a | Concurrent append; Fetch range |
| bounded request channel | request queues | channel capacity 64 | have | n/a | Concurrent append |
| explicit buffers and arenas | BufferSupplier | Bytes, arenas | have | n/a | JVM checks |
| test clock | MockTime | none | create | own-op | Roll; Retention; Deferred deletion; Produce results |
| seeded schedules in C runtime | randomized tests | interpreter only | create | own-op | Concurrent append |
| fault-injecting file layer | Mockito | none | create | own-op | Storage I/O; File-set lifecycle; Small metadata |
| crash-image generator | none | rt_sim for disk_write only | create | own-op | Flush; Recovery; Small metadata; System |
| file tamper tool | TestUtils nonsense helpers | client.py mode K half-batch | create | improve | Recovery |
| kill and restart harness | ducktape | client.py modes K, D, N | have | n/a | System; Clean vs unclean |
| conformance client and oracles | Java client, BaseRequestTest | client.py (Produce v3, Fetch v4) | create | own-op | all contract groups |

### 7.1 Assumptions removed (no JVM)

| Assumption | Replacement | What can be better |
|---|---|---|
| Heap and GC pauses | Unique ownership, arenas freed per request | Index in process memory with no pause risk; memory is countable. New ceiling: one Bytes is at most 2^28 B |
| Off-heap mmap tricks | Dense in-memory index in the owner riverflow, rebuilt by scan or loaded from footers | No SIGBUS path, no preallocate-and-trim, no reopen-as-full rule |
| 32-bit positions | 64-bit offsets and positions in index entries | No overflow roll or split |
| Thread pools, synchronized, concurrent maps | One owner riverflow per partition over a bounded channel | No locks; deterministic order |
| Background I/O on other threads | Inline sync in the owner | Fixed acknowledgement order; risk: a sync pauses every riverflow (unmeasured) |
| ByteBuffer pools | Explicit Bytes reused per connection | Copies counted |
| JIT warm-up | Ahead-of-time C | Cold and warm comparable (unmeasured) |
| Page-cache sizing reliance | Page cache for log bytes, explicit bounded memory for indexes | Index lookups never fault (cold reads unbenchmarked) |
| File-handle caching with timed delete | Per-reader descriptors; unlink at once | No delete timer; disk space returns when the last reader closes |
| Periodic polling | Event-driven deadlines | No work on idle partitions |
| Unvalidatable indexes forcing a marker | Rebuild or footer with CRC | Start-up never depends on how the last stop went |
| Silent portability fallbacks | Defined error | Atomicity never degrades silently |
| ThreadLocalRandom jitter | Deterministic per segment | Reproducible rolls |
| JDK user-space TLS | Kernel TLS later | Zero copy could survive TLS (Linux only) |
| Exceptions as failure channel | Result values, fail-stop exit 2 | Every failure path visible |
| Mock test doubles | Test clock, fault layer, crash images at rt_os | Real system-call paths tested |

## 8. Verdict per piece

| Piece | Verdict | Note |
|---|---|---|
| Whole mechanism | remake | Keep the client contract and the .log bytes; replace Kafka internals |
| Segments named by base offset, segment table | port | Table is one Bytes of fixed rows in the owner |
| Layout `<topic>-<partition>/` with Kafka .log names and bytes | port | Needs a DECISIONS row; legacy root segment refused |
| .index, .timeindex, .txnindex, .snapshot, checkpoints, marker | drop | Internal; DumpLogSegments index checks lost |
| Size roll | port | Strict greater-than, incoming size |
| Time roll | port | First-batch max timestamp anchor; wall clock for the negative case |
| Roll jitter | defer | Default 0, one partition |
| Index-tied roll guards | remake | Roll before the dense index cap |
| Batch index | remake | Dense active entries, one sparse summary for sealed segments, footers on disk |
| Time lookups | remake | Running max timestamp in entries |
| ListOffsets v1 to v3 | port | New API for Caiman |
| Flush policy | remake | fdatasync of .log per append under fsync; footer and directory syncs at roll under every policy |
| Visibility after write and sync | port | Already built |
| Directory sync | port | New rt_os op |
| Streaming recovery scan | remake | Bounded window; fixes the 256 MiB restart ceiling |
| Recovery scope | remake | Active segment plus segments without a valid footer |
| Sealed-segment footer | remake | Write-once, CRC-checked, separate file |
| Torn-tail rule | port | Already built; contiguity check kept |
| Mid-log corruption | remake | Refuse to start under fsync when damage cannot come from a crash; operator flags |
| File-set crash safety | remake | Two steps, each ended by a directory sync; no renames |
| Directory ownership | port | Kernel lock |
| Small metadata files, atomic replace | defer | Built with first user |
| Retention rules | port | With timer, wall clock, idle close |
| When retention runs | remake | Event-driven deadline |
| Physical deletion | remake | Unlink at once; descriptors keep data |
| Reader file handles | remake | At most one segment handle per connection |
| Idle-connection close | port | Needed to bound held deleted segments |
| DeleteRecords | defer | Persist start before reply when built |
| One sequencer per partition | remake | Owner riverflow |
| Offset assignment in place | port | Already built |
| Stamp leader epoch | port | Constant until the table exists |
| Leader-epoch table, 74 and 75 | defer | |
| Batch v2 format, bounded varints | port | |
| Produce validation and codes (v3) | port | One batch per partition rule first |
| Newer API versions, schema codec | defer | Client matrix B-530 |
| Compression | drop | Divergence: 87 |
| Idempotence and transactions | defer | Own study |
| LogAppendTime | defer | |
| KIP-74 byte budget | port | Request max_bytes must be read |
| Whole-batch Fetch cut | remake | No bytes the client must discard |
| Fetch range answers | port | |
| Zero-copy Fetch | port | Already built |
| Page cache | port | |
| Long-poll Fetch | defer | Needs timer |
| Group commit | defer | |
| Sync without stalling | defer | Measure first |
| I/O failure | remake | Fail-stop |
| Store settings validation | remake | Check against what the store can open |
| Compaction | defer | |
| Replication, tiered storage | drop | |
| Protocol version debt, old formats | drop | |

## 9. Language gaps

| Gap | Backlog |
|---|---|
| Directory and file-metadata builtins (list, unlink, mkdir, directory sync, mtime) | see section 12 |
| Exclusive lock call (could be a std builtin on a held File) | see section 12 |
| No wall clock; now() is the scheduler step count | see section 12 |
| No timed wait (sleep until deadline, read with deadline) | B-094, B-314, B-524 and new row |
| No test clock; effect handlers not implemented | see section 12 |
| One Bytes is at most 2^28 bytes; no generics or list type, so one buffer per container | see section 12 |
| A var cannot hold a File; changing handles need an outer loop | see section 12 |
| No non-blocking receive | B-203 |
| crc32c takes no running value | see section 12 |
| No stderr for programs | see section 12 |
| No Bytes to Str conversion | see section 12 |
| Disk calls block every riverflow | see section 12 |
| Seeds only in the interpreter | see section 12 |
| No fault-injecting file layer or crash-image generator | B-528, B-386 and new rows |
| No read-only shared buffer between riverflows | see section 12 |

## 10. Bars for the building lane (at most 5 blocking per lane)

Each lane picks at most 5 gating thresholds from these; the rest are notes.

1. Conformance with raw frames. Case list 6.2 groups 1 to 5, 7 to 9, 11, 13, 14 at Produce v3, Fetch v4, ListOffsets v1 to v3. A case counts after it passes on the 4.3.1 image at the same version. Threshold: 100 percent pass, except pre-listed divergences (whole-batch Fetch cut, compressed produce gives 87, index-cap roll, fields of newer versions, wall-clock cases until the clock lane). The image's DumpLogSegments reads every resulting .log with 0 invalid or trailing bytes.
2. Crash durability across roll and deletion. At least 100 kill -9 trials under fsync with at least 3 rolls and one retention pass, plus every crash point enumerated by a crash-image generator (all subsets of pending writes and directory operations; at least 1,000 seeded images per point under none). Thresholds: under fsync 0 acknowledged offsets lost, 0 refused restarts, earliest offset never moves back; under none 0 refused restarts and every recovered log is a valid prefix. Negative controls: removing the directory sync at segment creation loses data; removing it after unlink refuses a restart.
3. Recovery and restart. (a) Restart over 1 GiB of 16 KiB batches, one segment and 16 or more segments: next offset equals the LEO before the stop, peak_live_bytes at most 72 MiB plus footer and index bytes. (b) Corruption under fsync refuses the start with a reserved exit status and changes no file; truncate and drop-older flags behave as specified; under none the longest valid prefix is kept. (c) Index cap: 10,000 appends with a 1,000-entry cap roll before each cap and none fails. (d) Start work on 10 GiB in 20 sealed plus one active segment: bytes read at most active size plus footers plus 1 MiB; time to READY at most 1 s and at most 5 s above the active-segment-only reference, cold and warm, 5 runs each, prediction registered first.
4. Retention and deletion. (a) 1,000 property cases against a reference model, 0 violations; (b) delete under an in-flight sendfile, 100 of 100 byte-identical; (c) held space: with the test clock past the idle timeout, no deleted segment is held and idle connections are closed; (d) an idle broker with nothing due wakes the owner 0 times per simulated day.
5. Hot path unchanged. Produce and active-segment Fetch syscalls per request within 0.05 of the pre-lane broker; Fetch user instructions within 3 percent, paired on the laptop, prediction registered first. Sealed-segment Fetch, roll and deletion costs are reported, not gated. No speed claim.

## 11. Open refutations

Blocking (remaining):

- R1 (blocking). Bar 1 cannot pass in the roll lane: the time-roll branch for batches without a timestamp and the error 32 timestamp window both need a wall clock that programs lack (now() is the scheduler step count). Fix: make the wall-clock decision a prerequisite of the roll lane, or list those cases as divergences until the clock lane (the bar text above already lists them as such, but the lane order must carry the prerequisite).

Notes:

- R2. O19 was a config-validation failure (segment.index.bytes=4 throws when a new index is created), not proof that Kafka's sweep mishandles leftover files; the zero-length-index wording should not be used as evidence against Kafka's sweep.
- R3. Roll crash state: footer entry durable but next .log not. Add a start rule: the newest .log is always active and any footer next to it is removed with a directory sync; include in bar 2.
- R4. A sparse sealed summary plus a whole-batch Fetch cut needs a second window read or ends up to S bytes short of the budget; state the window bound and report the cost.
- R5. Bar 2 does not check that data a consumer fetched before the crash survives; the visibility claim under fsync stays inferred.
- R6. Bars 3 and 4 bundle four thresholds each; a lane must pick at most 5 blocking thresholds in total.
- R7. Bar 3(a) input differs by layout (root file versus events-0/) and a single 1 GiB segment needs segment.bytes above the default.
- R8. FetchRequestMaxBytesTest needs a fetch.max.bytes setting (default 55 MiB per source reading) that the store settings do not list.
- R9. The lock surface could be one builtin on a held File instead of a new resource type.
- R10. Recovery scope: every Caiman start reads the active segment (up to 1 GiB at the default), which Kafka skips after a clean stop; report time to READY for a full active segment. An option is CRC-checking only the last batch under fsync.
- R11. Index-cap arithmetic: with the current growth rule the largest reachable capacity under 2^28 is 8,388,352 entries, so a guard at 11.18M never fires; clamp growth or define the cap as the largest reachable capacity.
- R12. The claim that a failed fsync is never retried is shared with Kafka and is not a gain; the real gain is one failure path at the cost of client-visible error precision.
- Unknowns carried from the recovery stages: syscalls (fsync, sendfile, mmap) unobserved; delete under in-flight sendfile unobserved; corrupt-but-present index under a clean marker; DeleteRecords loss on unclean stop; internal.segment.bytes via CreateTopics; Produce v0-2 rejection form; negative CreateTime storage; DelayedFetch rules; Caiman behaviours in F28 are from source and were not run.

## 12. Backlog rows

Forty-nine rows, B-562 to B-610 (see `python3 tools/backlog.py report`), source "study kafka-segmented-log". Highest priority: B-562 (restart above 2^28 bytes), B-563 (directory sync), B-575 (Produce error codes at v3), B-583 (mid-log recovery rule). Existing related rows: B-094, B-203, B-204, B-314, B-381, B-382, B-386, B-390, B-524, B-525, B-528, B-530, B-550.
