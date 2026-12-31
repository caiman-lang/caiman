# Lane 014 report: Caiman B5b against Apache Kafka 4.3.1, one broker each

Status: current
Area: measurement
Covers: bench/kafka_compare

Pass 2, scored 2026-10-13 by lane 014b. Pre-registration: [PREREGISTER.md](PREREGISTER.md) (unchanged since its commit 43e6b81; addenda A and B only add). Provenance: [PROVENANCE.txt](PROVENANCE.txt).

## Scope limits (read first)
- The Caiman broker is a subset: one partition, no replication, consumer groups, compaction, TLS or authentication. Kafka runs as one KRaft node (broker+controller), replication factor 1, no TLS. The comparison covers the Produce and Fetch hot paths only.
- Same client for both: `bench/loadgen2` (Produce v3, Fetch v4, Metadata v1, ApiVersions v0; Kafka 4.3.1 serves all of them, see `apiversions_kafka.txt`). The real Java producer is not used. Requests are small (about 2 KB, Addendum A), which favours per-request overhead; the Kafka producer default batch is larger.
- Same host and profile: W, broker container 4 vCPU 8 GB, loadgen container 4 vCPU, loopback network, no pinning. Kafka has a fixed 1 GB heap; the Caiman broker is a single thread (it used about 1.0 core at 4 and 16 connections).
- Caiman is C via gcc -O2. No statement of the form "faster than Kafka" is made. Results hold for this workload and host only.
- Not run: K1KB-6p (loadgen2 has no partition flag), cold-read and tail-read fetch (no mode; dropping caches on W is out of bounds), 10 KB sweep at 4 connections on the cpu series and at 1 connection on the disk series (Addendum A), most of the disk payload sweep (see Deviations).

## Verdict on the pre-registered thresholds
Scoring rule from PREREGISTER.md: met when the median paired ratio and the whole 95% bootstrap interval satisfy the threshold. Ratios are Caiman / Kafka, 9 paired rounds, all runs valid.

| Id | Threshold | Caiman | Kafka | Ratio [95% interval] | Result |
|---|---|---|---|---|---|
| T1 | MB/s ratio >= 0.50 (cpu, 4 conns) | 131.1 MB/s | 69.1 MB/s | 1.894 [1.883, 1.916] | MET |
| T2 | CPU-s/GB ratio <= 1.0 (cpu, 4 conns) | 7.61 | 38.62 | 0.197 [0.195, 0.200] | MET |
| T3 | open-loop p99 ratio <= 2.0 (each at 50% of own peak, 4 conns) | 1196 us at 31,531 req/s | 1274 us at 16,615 req/s | 0.941 [0.930, 0.954] | MET |
| T4 | peak RSS ratio <= 0.25 (cpu, 4 conns) | 33.5 MB | 985 MB | 0.034 [0.034, 0.034] | MET |
| T5 | MB/s ratio >= 0.80 (disk, fsync per request, 4 conns) | 0.5 MB/s | 0.2 MB/s | 1.663 [1.433, 4.168] | MET |

Read with these caveats:
- T3 offers Caiman about twice Kafka's request rate (each at 50% of its own peak). At the same rate (`openeq`, 16,615 req/s each; not the registered row) the p99 ratio is 0.930 [0.923, 0.941] (1194 vs 1293 us).
- T4 is mostly the fixed 1 GB Kafka heap (JVM RSS 975 to 990 MB in the produce cells); it says little about the broker's data structures.
- T5 is a weak result: with fsync per request both brokers are bound by the flush latency of W's virtual disk (Kafka 99 and 103 req/s, Caiman 168 and 243 req/s at 1 and 4 connections; the 4-connection rounds are noisy, interval 1.4 to 4.2). Caiman used 0.03 core. The row says Caiman's fsync path is not slower here; it does not say by how much it is faster.

## Comparison tables (medians with 95% bootstrap intervals; cpu series = data dir on tmpfs; full text in `results_cpu.txt`, `results_disk.txt`)
Produce, 1 KB values, 2 records per request, closed loop, policy none, cpu series (tmpfs):

| Connections | Metric | Kafka 4.3.1 | Caiman B5b | Ratio C/K |
|---|---|---|---|---|
| 1 | MB/s | 21.7 [21.4, 22.0] | 52.1 [51.7, 52.5] | 2.41 [2.35, 2.45] |
| 1 | records/s | 20,843 | 50,104 | 2.41 |
| 1 | p50 / p99 / p99.9 us | 83 / 224 / 377 | 35 / 102 / 211 | 0.42 / 0.46 / 0.57 |
| 1 | CPU-s/GB | 35.4 [35.0, 35.6] | 8.77 [8.72, 8.80] | 0.248 |
| 1 | peak RSS | 976 MB | 9.2 MB | 0.009 |
| 4 | MB/s | 69.1 [68.7, 69.5] | 131.1 [129.9, 132.4] | 1.89 |
| 4 | records/s | 66,460 | 126,124 | 1.89 |
| 4 | p50 / p99 / p99.9 us | 114 / 236 / 403 | 58 / 125 / 264 | 0.51 / 0.53 / 0.66 |
| 4 | CPU-s/GB | 38.6 | 7.61 | 0.197 |
| 4 | broker cores used | 2.68 | 1.01 | 0.38 |
| 16 | MB/s | 124.2 [121.3, 125.8] | 180.7 [178.3, 182.4] | 1.45 [1.43, 1.50] |
| 16 | records/s | 119,438 | 173,796 | 1.45 |
| 16 | p50 / p99 / p99.9 us | 187 / 741 / 14,692 | 164 / 386 / 578 | 0.88 / 0.51 / 0.04 |
| 16 | CPU-s/GB | 32.5 | 5.54 | 0.171 |
| 16 | broker cores used | 4.07 | 1.01 | 0.25 |

The disk series (policy none) matches the cpu series within a few percent (1 / 4 / 16 connections, Caiman/Kafka MB/s 2.40 / 1.85 / 1.40; CPU-s/GB ratios 0.248 / 0.192 / 0.165).

Open loop, 4 connections, 1 KB, cpu series: Kafka at 16,615 req/s (50% of its peak): p50 677, p99 1274, p99.9 2893 us; Caiman at 31,531 req/s (50% of its peak): p50 626, p99 1196, p99.9 1732 us; CPU-s/GB 39.5 vs 8.10; broker cores 1.37 vs 0.53.

Payload sweep (cpu series, 5 rounds, secondary): 100 B x 20 records per request: 1 connection 24.1 vs 58.7 MB/s (2.42x), 4 connections 73.7 vs 141.6 MB/s (1.92x); 10 KB x 1 record, 1 connection: 97.5 vs 229.4 MB/s (2.34x); CPU-s/GB ratios 0.19 to 0.28 in all three. Disk series, 10 KB at 4 connections: 209.7 vs 285.0 MB/s (1.39x, only 2 paired rounds, see Deviations).

Fsync per request (disk series, 9 rounds, secondary beyond T5): 1 connection 0.2 vs 0.3 MB/s (1.73x), 16 connections 1.4 vs 1.9 MB/s (1.41x [1.34, 1.51]); CPU-s/GB ratios 0.12 to 0.20; p99 ratios 0.38 to 0.72. All are flush-bound.

Fetch (secondary, loose validity, see Deviations): random-offset read over a preloaded log, warm page cache, 4 connections, 5 rounds. Caiman / Kafka MB/s: 1.10 (100 B), 1.10 (1 KB), 1.07 (10 KB), at about 6 to 7 GB/s each; CPU-s/GB 0.11 vs 0.24 (ratio about 0.47 to 0.50); p99 ratio 1.08 to 1.12 (Caiman slightly higher, 560 to 635 us vs 518 to 572 us). The loadgen used 0.77 to 0.83 of a core, above the 0.70 saturation limit, and Caiman used only 0.75 to 0.79 core, so this row is generator-limited: it supports "Caiman's fetch path costs about half the CPU per GB", not a throughput ranking.

## Published figures (vendor or third-party; hardware not comparable; copied from the lane file and docs/research/RESEARCH_SURVEY.md T6, not re-fetched in this lane: unverified)
| Source | Setup | Figure |
|---|---|---|
| Confluent, developer.confluent.io/learn/kafka-performance | 3 brokers, i3en.2xlarge, ZooKeeper era, with replication | 605 MB/s peak; p99 5 ms at 200 MB/s |
| April 2026 single-node post | Kafka 4.2.0, 4 vCPU 8 GB, 1 KB, 6 partitions, acks=1, real producer | about 206 MB/s, p99 41 ms |
| This lane, Kafka 4.3.1 | W, 4 vCPU 8 GB, 1 partition, 2 KB requests, loopback loadgen2, no replication | 124 MB/s at 16 connections (69 MB/s at 4), p99 0.74 ms |
These differ in client, batching, partitions, network and disk, so they are context only. Our Kafka figure is lower than the April post's, which used 6 partitions and the Java producer's larger batches.

## Deviations from the pre-registration
PREREGISTER.md was not edited; all changes are in its two addenda or below. No threshold changed.
1. Addendum A (before any series run): 1 KB values use 2 records per request (about 2 KB); 100 B uses 20 records; the 10 KB sweep runs at 1 connection on cpu and 4 on disk only; K1KB-6p not run. Affects all rows; no runs discarded.
2. Addendum B (after pass 1): loadgen2 stamps records with a fixed 2023 timestamp, so Kafka's time-based retention rolled and deleted segments continuously (OFFSET_OUT_OF_RANGE on fetch, extra Kafka work on produce). Fix `log.retention.ms=-1`, whole series rerun. Pass 1 (kc\series) is superseded and used for no result; its records stay in `superseded_pass1/` as evidence. All tables here are pass 2.
3. Fetch cells use one loadgen invocation (commit 26bb481): a second invocation re-preloaded the log. Pass-1 fetch records of the earlier shape (`records_failed_prewarm_invocation.jsonl`) are discarded with pass 1. Pass 2 fetch used the fixed shape throughout.
4. Plan `openeq` added (commit 6569e54, Addendum B): both brokers at 50% of the slower broker's peak. It is extra; T3 is scored on the registered own-peak row.
5. `summarize.py --loose` added (commit cebea7d): counts a run whose only fault is loadgen CPU fraction >= 0.70 as valid, labelled. Used for the fetch rows only (all 30 fetch runs are in that state: 0.77 to 0.83); under the strict rule the fetch rows have no valid run. All produce and open-loop runs (cpu and disk) passed the strict rule.
6. The disk payload sweep did not finish: after 5 runs (10 KB at 4 connections: Kafka rounds 0 to 2, Caiman rounds 0 to 1) `wslc stop cbench-broker` timed out after 60 s on the third Caiman run, the runner exited with rc 1 and the chain ended ("CHAIN step disk sweep rc 1"). That row has 2 paired rounds and is secondary; the planned 5 rounds were not completed (no new series in this lane). The stuck exited container and network were removed during 014b.
7. Sweep and fetch rows use 5 rounds, as pre-registered; core and open-loop rows 9.

## Invalid runs
Core (cpu and disk, all connection counts, both policies), open, openeq and cpu sweep: 0 invalid of 228 runs. Fetch: 30 of 30 invalid under the strict loadgen-fraction rule, reported under `--loose` as above. Disk sweep: 5 runs recorded, all valid, series incomplete. Failed runs: the one lost run (rounds 2 Caiman, disk sweep) has no record.

## What limits each broker (from cores used and latency)
- Caiman: one thread; at 4 and 16 connections it sits at about 1.0 core, so it is CPU-bound on one core. At 1 connection it used 0.46 core and was latency-bound by the loopback round trip.
- Kafka: 2.7 cores at 4 connections and 4.07 cores at 16 (the whole 4 vCPU profile); at 16 connections it hits the profile's CPU limit and its p99.9 rises to about 14.7 ms. Its CPU cost per GB (32 to 40 s) is about 5 times Caiman's across the produce cells.
- fsync cells: the disk flush, not the broker.

## What the comparison does not cover
Replication, consumer groups, compaction, TLS, many partitions, the Java producer and consumer, cold and tail reads, multi-broker clusters, larger producer batches, long soak, and any other host. Two further unverified points: the image tar hashes on W were not re-checked after loading, and the published figures were not re-fetched.
