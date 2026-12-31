# loadgen2: multi-threaded, pipelined load generator

Status: current
Area: user-facing
Covers: bench/loadgen2, bench/loadgen

A harder, faster successor to `bench/loadgen` for the Kafka-subset brokers (DECISIONS 62.4 and 63.3 E1).
Std only, Linux only (it uses `epoll` through `extern "C"`). `bench/loadgen` is unchanged, so the
DECISIONS 31.2 results reproduce with it.

## Build

    cargo build --release --manifest-path bench/loadgen2/Cargo.toml

The binary is `bench/loadgen2/target/release/loadgen2` (the target directory is git-ignored).

## Validity rule

**A result is valid only if `loadgen_cpu_fraction` is below 0.70.** The load generator must not be the
bottleneck. `loadgen_cpu_fraction = loadgen_cpu_s / (wall_s * threads)`, where the CPU time is the
process's user plus system time during the measured window only. The output carries `valid_by_cpu`
(true when the fraction is below 0.70). The tool also prints a warning to stderr when it is not, but
the exit status does not depend on it.

## Flags

| Flag | Default | Meaning |
|---|---|---|
| `--port P` | required | Broker port. |
| `--host H` | 127.0.0.1 | Broker host. |
| `--threads T` | 1 | Worker threads. The number used is `min(T, conns)`. |
| `--conns C` | 1 | Total connections, spread over the threads (the first `C mod T` threads get one more). |
| `--pipeline D` | 1 | Outstanding requests per connection (closed loop: a new request is sent when one completes). |
| `--requests N` | 20000 | Measured requests, total over connections (a remainder goes to the first connections). |
| `--warmup W` | 1000 | Warm-up requests, total. Each connection drains its warm-up, then all threads pass a barrier and the measured window starts. |
| `--records R` | 100 | Records per Produce batch (up to 1,000 is the target range). |
| `--size B` | 100 | Bytes per record value. |
| `--mode M` | produce | `produce`: every request is a Produce of R records. `fetch`: first produces `--fetch-batches` batches sequentially (deterministic data), then every request is a Fetch v4 at a random valid offset. `mixed`: as fetch, but each request is a Produce or a Fetch with equal chance. |
| `--fetch-batches K` | 100 | Batches produced before the measured window in fetch and mixed modes. |
| `--fetch-max-bytes M` | 1048576 | `max_bytes` of each Fetch request (request and partition level). |
| `--sample-every S` | 10 | Fetch responses fully checked (CRC, offsets, values, checksum) at every S-th response per connection. Use 1 to check all. |
| `--seed S` | 1 | Seed for the random fetch offsets. Same seed, same offsets. |
| `--verify N` | 0 | Verify mode: one connection produces N requests of R records, fetches the whole partition back, and compares every offset, value and checksum. Runs in place of a benchmark. |
| `--partitions N` | 1 | (1 to 65535) Spread Produce over partitions 0..N-1 of topic `events` (test client only; lane 260). Without `--keys`, request k goes to partition k mod N. With `--keys`, each record goes to `toPositive(murmur2(key)) mod N`. With `--verify`, see "Partitions and keys". `--mode produce` and `--verify` only. |
| `--keys K` | 0 (null keys) | Every record carries a key `key-<j>` (ASCII), j drawn in 0..K-1 from the seeded xorshift (`--seed`), so the same flags give the same keys and partitions. A request carries one batch per partition it has records for, in partition order. `--mode produce` and `--verify` only. |
| `--duration S` | (off) | Timed mode: measured window of S seconds instead of `--requests`. Cannot be combined with `--requests` or `--warmup`. |
| `--warmup-seconds W` | 0 | Timed mode only (needs `--duration`): warm-up of W seconds before the measured window. |
| `--rate R` | (off) | Open loop (needs `--duration`): requests are scheduled at R requests/s across all connections (request k is intended at anchor + k/R and goes to connection k mod C). A request is sent when its connection has pipeline room; a request whose slot arrives while the connection is busy waits in a backlog, it is not skipped. |
| `--cpu-pid PID` | (off) | Samples the broker's CPU at the start and end of the measured window: the sum of `/proc/PID/task/*/schedstat` (ns on CPU), or utime+stime ticks when no task can be read. Reported as `broker_cpu_ns`. The connections stay open until the sample is taken. |

Timed windows and the open loop (DECISIONS 72.2): the anchor is set 200 ms after all connections are up,
the measured window is `[anchor + W, anchor + W + D)`, and it is the same for every thread. After the
window end, pending requests get 5 s to complete; those still pending are `dropped`. CPU is sampled at the
window start and end, so `loadgen_cpu_fraction` covers the window only.

Open loop latency is measured from the intended send time, so queueing in the generator (a late slot, a
busy connection) is included. The timer wakes with millisecond granularity (epoll_wait), so a slot can be
sent up to about 1 ms late; that lateness is part of the latency, not hidden from it.

Flags and defaults of `bench/loadgen` (`--port`, `--host`, `--conns`, `--requests`, `--warmup`,
`--records`, `--size`, `--verify`) keep their meaning. One difference: `loadgen2` distributes a
remainder instead of rejecting `--requests` or `--warmup` that are not multiples of `--conns`.

## Partitions and keys

Lane 260; DECISIONS 116.250; design `docs/design/BROKER_PARTITIONS_GROUPS.md` R8. With neither `--partitions`
nor `--keys` the tool is unchanged (a golden test holds the request bytes; the `--verify` line is byte for
byte the same). The partition of a keyed record is `toPositive(murmur2(key)) mod N`, where murmur2 is the
algorithm of Kafka's `Utils.murmur2` (unit-tested against six fixed vectors and the spread of `key-0` to
`key-999` over 8 partitions). **Unverified:** that this equals the Java client's default partitioner, and
that a broker answers a Produce or Fetch on a partition other than 0. The Caiman broker built from main
(2026-10-28) answers error code 3 for partition 1; the end-to-end run waits for lanes 258 and 259. No
Kafka compatibility is claimed; lane 266 is the Java client acceptance.

In timed produce mode a connection sends pre-encoded requests. With `--partitions` alone it holds ONE frame
(about 11 KB at the defaults, 100 records of 100 bytes) and patches the 4-byte partition index and the
correlation id before each send: send k of connection c goes to partition (c + k) mod N, so connection c
starts on partition c mod N, and the memory of a connection does not depend on N (an earlier version held N
frames: about 696 MB at `--partitions 65535`, B-958). With `--keys` it sends a fixed ring of 16 frames drawn
from the connection's key stream (the keys repeat every 16 requests, a load shape and not a distribution
test); one frame is about 12 KB at the defaults over 8 partitions (measured, lane 410: 12186 bytes), so about
200 KB per connection. The output line gains `"partitions"` and `"keys"` after `"size"` only when a flag is
given; `bytes` is the mean frame size of the ring. A produce error on any partition of a reply counts as an
error. A Fetch reply must carry exactly one partition entry and it must name the partition that was asked
(`--verify` asks for each partition in turn); otherwise the run reports a fetch error.

## Workload

- Produce: Produce v3, partition 0 of topic `events` (more with `--partitions`), acks = all. Each connection sends the same
  pre-encoded batch (values are deterministic per connection and record index).
- Fetch: Fetch v4, one partition, `max_bytes` as above.
- Data: record values are a deterministic function of the global record index (`value(g, size)`).
  In fetch mode the prepopulated log is therefore the same on every broker. The sampled fetch checksum
  (FNV-1a over offset and value of every returned record in sampled responses, XOR-combined over
  connections) must be equal across brokers for the same flags.
- Mixed mode has no checksum (`fetch_checksum` is null), because appended records make the fetched
  set timing-dependent. It still checks every sampled record below the prepopulated count.

## Output

One JSON line on stdout (`"mode":"bench2"`; verify mode prints `"mode":"verify"`).

- `mode` (`closed` or `open`), `kind` (`bench2`; this field was the record tag `"mode":"bench2"` before
  round 72.3, and nothing in the repository parsed it).
- `ok`, `errors`, `unfinished` (requests that did not complete), `valid_by_cpu`.
- `requests` (measured requests: the count in count mode, the offered measured requests in timed mode),
  `dropped` (the same as `unfinished`: measured requests not completed by the end of the drain),
  `offered_rps` (open loop: `requests / duration`; null in closed loop), `achieved_rps` (completions inside
  the measured window divided by `wall_s`; in count mode equal to `requests_per_s`),
  `ok_window`, `records_window` (completions and records inside the window; the rate fields use these),
  `latency_from_intended` (true in open loop: latency runs from the intended send time, otherwise from the
  send), `duration_s`, `warmup_seconds` (null in count mode).
- `broker_cpu_ns`, `broker_cpu_method` (`schedstat-tasks` or `ticks`; null without `--cpu-pid`).
- `requests_per_s`, `records_per_s`, `mb_per_s` (MB = 10^6 bytes; produce: batch bytes sent; fetch: record-set bytes returned).
- `p50_us`, `p99_us`, `p999_us`, `max_us`. Closed loop: latency runs from queueing the request to reading its
  response, so with `--pipeline` above 1 it includes client-side queueing. Open loop (`--rate`): from the
  intended send time. Only completed requests are in the percentiles; with `dropped` above 0 the tail is
  censored and the percentiles are a lower bound.
- `wall_s` (measured window), `loadgen_cpu_s`, `loadgen_cpu_fraction`, `threads`, `clk_tck`.
- `fetch_checked`, `fetch_mismatches`, `fetch_checksum` (fetch mode only).

Exit status is 0 only when there were no errors, no unfinished requests and no fetch mismatches. Exit 1
with a JSON line is a normal result for an invalid or dropped run; the JSON is still printed.

Known limits: a worker that panics before the final barrier would leave the main thread waiting. Setup is
not wrapped against this. Broker CPU from schedstat misses tasks that exit before the sample.

## Smoke test

Correctness only, never a performance claim. Start a broker on an empty data directory, run the tool,
stop the broker. Verify mode needs an empty partition. Example against the Caiman broker:

    broker/caiman-broker --data-dir D --port 19193 --policy none --window-ms 5
    bench/loadgen2/target/release/loadgen2 --port 19193 --conns 16 --threads 4 --requests 2000 --warmup 200

Fetch-mode checksums must match between the Rust reference broker (`kafka-subset/target/release/kafka-subset`)
and the Caiman broker for the same flags.
