# Lane 014 pre-registration: Caiman B5b against Apache Kafka 4.3.1 (single broker, KRaft)

**Committed before the first run (smoke runs included). Never edited after results exist.** Date: 2026-10-12.
If a design detail below turns out to be impossible, the change is recorded in REPORT.md as a deviation; this file stays as written.

## Systems and host
- Caiman: build B5b, the images in `lanes/done/012-IMAGES-b5b-PROVENANCE.txt` (git ff9cd9f, broker.cm sha256 9756298700b5), C via gcc -O2, sendfile and epoll on (defaults).
- Kafka: Apache Kafka 4.3.1 (`kafka_2.13-4.3.1.tgz` from archive.apache.org, SHA-512 verified, hash recorded in REPORT.md), KRaft combined mode (one process, roles broker+controller), on `eclipse-temurin:21-jre-alpine` (digest recorded). JVM: `-Xms1g -Xmx1g`, default collector (G1), GC log to a file in the container. Kafka settings besides the defaults: replication factor 1 for every internal topic, `min.insync.replicas=1`, `log.segment.bytes=256 MiB`, `log.retention.bytes=1 GiB`, `log.retention.check.interval.ms=1000` (bounds the data written; Caiman has no retention, so its volume is bounded by the window length instead), `num.partitions=1` (6 for K1KB-6p), topic `events` created at start, `num.network.threads` and `num.io.threads` at their defaults.
- Host: W (Windows 11, WSLC), broker container `--cpus 4 --memory 8G`, load generator container `--cpus 4`, no pinning. Same profile for both brokers.
- Client: `bench/loadgen2` (the same binary for both), `--threads 4 --pipeline 1`, Produce v3 acks=all (one replica, so the response follows the append), Fetch v4. The real Java producer tools are NOT used (they negotiate newer versions and would fail against our broker).

## Workload
- K1KB-1p: 1 KB values, 8 records per Produce request (about 8 KB), partition 0 of topic `events`, 1, 4 and 16 connections, closed loop. Sweep: 100 B values (80 records per request), 1 KB, 10 KB values (1 record per request), at 1 and 4 connections. K1KB-6p: Kafka only, 6 partitions, marked not comparable (needs a loadgen2 `--partitions` flag; if it is not added, it is reported as not run).
- Durability: (a) policy none (Kafka default flush policy, Caiman `--policy none`), (b) fsync per request (Kafka `log.flush.interval.messages=1`, Caiman `--policy fsync`).
- Series: **cpu** = data dir on tmpfs (policy none only; fsync on tmpfs is meaningless); **disk** = data dir on disk, policies none and fsync (DECISIONS 99.3). Never merged.
- Fetch: random-offset read over a preloaded log (loadgen2 `--mode fetch`, 100 preloaded batches, `max_bytes` 1 MiB) at 100 B, 1 KB, 10 KB values. The page cache is warm; a cold read and a tail read are NOT measured (no tail mode in loadgen2; dropping caches on W is out of bounds). Reported as the preloaded-log read, secondary.
- Open loop: 4 connections, 1 KB, cpu series, at 50% of each broker's own median peak rate measured in the same series (also reported at 50% of the slower broker's peak).
- Windows: 15 s measured. Warm-up before the window: Kafka 60 s (JVM warm-up, discarded), Caiman 3 s. A fresh container per run. Rounds: **9 for the core matrix (K1KB-1p at 1/4/16 connections, both series, plus the open loop)**; 5 for the payload sweep and Fetch rows (labelled secondary). Order: paired, interleaved, alternating the broker order by round.
- Validity (DECISIONS 72.2 saturation rule): loadgen CPU fraction below 0.70, no errors, nothing dropped (open loop). A closed-loop run whose broker used under 0.80 of its allotted work is still reported for efficiency but flagged; invalid runs are listed apart and excluded from statistics.
- Metrics per run: MB/s (value bytes), records/s, requests/s, p50/p99/p999 (open-loop: from the intended send time; closed-loop p99 is a labelled secondary), broker container CPU-seconds per GB (cgroup `usage_usec`), peak RSS (VmHWM), Kafka heap from the GC log. Statistics: paired per-round ratios, bootstrap 95% interval (10,000 resamples), and an effect is called only when the interval excludes the threshold.
- Scoring rule: a threshold is **met** when the median paired ratio and the whole 95% interval satisfy it, **not met** when the median does not, **undecided** otherwise.

## Thresholds (five; everything else is a note)
| Id | Question | Threshold | Series, row |
|---|---|---|---|
| T1 | Does Caiman reach at least half of Kafka's throughput? | Caiman MB/s / Kafka MB/s >= 0.50 | cpu, K1KB-1p, 4 connections |
| T2 | Is Caiman's broker CPU per MB at most Kafka's? | Caiman CPU-s per GB / Kafka <= 1.0 | cpu, K1KB-1p, 4 connections |
| T3 | Is Caiman's p99 at 50% load within twice Kafka's? | Caiman p99 / Kafka p99 <= 2.0 | cpu, open loop, 4 connections, each at 50% of its own peak |
| T4 | Is Caiman's peak RSS at most a quarter of Kafka's? | Caiman VmHWM / Kafka VmHWM <= 0.25 | cpu, K1KB-1p, 4 connections |
| T5 | With fsync per request, does Caiman reach at least 0.80 of Kafka's throughput? | Caiman MB/s / Kafka MB/s >= 0.80 | disk, fsync, K1KB-1p, 4 connections |

Credences (judgement, DECISIONS 87.2, shrunk toward 0.5; registered in `bench/primitives/predictions.json` as L14-T1..T5): T1 0.60, T2 0.55, T3 0.45, T4 0.90, T5 0.50.

## Not claimed
No replication, consumer groups, compaction, TLS or authentication on either side; one broker each; the comparison is of the Produce and Fetch hot paths only. No statement of the form "faster than Kafka". The published figures (Confluent 3-broker i3en.2xlarge ZooKeeper-era; the April 2026 single-node Kafka 4.2.0 post) are listed apart, labelled vendor or third-party, hardware not comparable.

## Addendum A (2026-10-12, written after the smoke runs on W and BEFORE any series run; thresholds T1 to T5, rounds, windows and statistics unchanged)
The smoke runs (1 round, 3 s windows; not results) showed Caiman writing about 550 MB/s at 16 connections with 8 KB requests, which would put more than 11 GB on a tmpfs inside the 8 GB profile over a 20 s run. To keep the cpu series inside memory, the request size is reduced: **1 KB values use 2 records per Produce request (about 2 KB)**, 100 B values 20 records (about 2 KB), 10 KB values 1 record. The 10 KB sweep runs at 1 connection on the cpu series and at 4 connections on the disk series only (tmpfs cannot hold it). The Kafka producer default batch is larger; the comparison is therefore of small requests, which favours per-request overhead, and the report says so. Run order: cpu core, disk core, cpu open loop, cpu sweep, cpu fetch, disk sweep. K1KB-6p is not run (loadgen2 has no partition flag and the client must stay identical); it is reported as not run.

## Addendum B (2026-10-13, after a first complete pass of the series; thresholds, rounds, windows and statistics unchanged)
The first pass produced Kafka fetch errors (OFFSET_OUT_OF_RANGE) after long warm-ups. Cause, found with the broker log: loadgen2 stamps every record with the fixed timestamp 1,700,000,000,000 (2023), so Kafka's time-based retention (7 days; its task starts 30 s after broker start and ran every 1 s because of `log.retention.check.interval.ms=1000`) judged every segment expired and rolled and deleted segments continuously. That cost Kafka extra work in the produce runs of the first pass too. **The first pass is superseded and not used for any result**; its records are kept in `bench/kafka_compare/superseded_pass1/` as evidence of the artifact. Fix: `log.retention.ms=-1` (size retention of 1 GiB stays, it never deletes the active segment). The whole series is rerun with the corrected Kafka configuration. Also added: plan `openeq` (4 connections, both brokers at 50% of the slower broker's peak, an equal-rate p99 comparison next to the own-peak one of T3); T3 itself is scored on the own-peak row as registered.
