# G5 diagnosis: Caiman broker memory at 64m (summary)

Status: current
Area: measurement
Covers: broker/broker.cm, kafka-subset, bench/results_lane007_saturation.txt

Details and every number: `scratch/g5_diag.txt`. Raw: `scratch/g5/official_raw.txt`, `scratch/g5/diag_raw.txt`.

## Task 1: G5 official series (37.1, unfenced, 3 runs each, interleaved)

| Broker | VmHWM median 20k | VmHWM median 80k | ratio 80k/20k |
|---|---|---|---|
| Caiman | 2072 kB (2.02 MiB) | 2068 kB (2.02 MiB) | 0.998 |
| Rust reference | 3724 kB (3.64 MiB) | 5600 kB (5.47 MiB) | 1.504 (reported only) |

G5 for Caiman: ratio 0.998 <= 1.25 and 20k peak 2072 kB <= 64 MB. **Pass.** The first measurement (934 MB at 20k) is no longer reproduced.
CAIMAN_STATS at exit: live=87 blocks in all runs; peak_live_bytes 295,951 to 333,337 at both 20k and 80k.

## Task 2: where the 64m OOM comes from

- 1g, 80k, Caiman, bind mount: anon 0.39 MB, file 891 MB (the whole log is page cache), file_dirty 156 MB mid-run, no OOM.
- 64m, bind mount: 5k and 10k pass (10k: memory.events max=615). 20k, 40k and 80k are killed by the cgroup OOM killer (CONSTRAINT_MEMCG). The kill point varies between runs (about 6k to 16k requests).
- Kernel report at each kill: anon 0.37 to 0.40 MB (broker process anon-rss 256 to 384 KB); file about 64 MB, of which file_writeback 59 to 64 MB.
- Rust reference at 64m, 80k: passes (no OOM, 890 MB written, memory.events max=8620).
- tmpfs data at 64m: killed at about 5k measured requests. Data kept in memory is charged to the cgroup and cannot be reclaimed without swap (active_anon 66 MB at the kill).

**Conclusion:** the OOM is not caused by anonymous memory of the Caiman broker. Anonymous memory stays under 0.4 MB at every kill and the live-block count does not grow. The 64m kill is page cache of the log file, almost all under writeback, charged to the cgroup and not reclaimed in time. The same limit does not kill the Rust reference, so the cause is on the write path under this limit, not in the bounded heap. Why the Caiman write path leaves more pages under writeback is unverified (not checked in this run).

## Decision for the owner

The 45.1 FM row (64m, 80k) fails as pre-registered (an OOM kill is a fail). G5 as set in 37.1 (anonymous/RSS growth) is not affected. Option: keep FM as a fail with this explanation, and do not change its threshold after results exist. The alternative (redefining FM to measure anon only) would need a new pre-registration.
