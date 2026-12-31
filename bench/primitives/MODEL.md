# MODEL: a measured cost model for the Produce path (DECISIONS 87.2)

Status: current
Area: measurement
Covers: bench/primitives/prim.c, bench/primitives/run_all.py, bench/primitives/report.py, bench/primitives/results.txt, bench/primitives/results.json, bench/primitives/xcheck.py, bench/primitives/model.py, bench/primitives/model_output.txt, bench/primitives/score_predictions.py, bench/primitives/predictions.json

Host: i7-10750H, governor `powersave`, one core pinned (cpu 10), load average 15 to 19, `gcc -O2`. Counters are `cycles:u` and `instructions:u`; each figure is the minimum over 400 repetitions (10 passes of 40). Files: `prim.c`, `run_all.py`, `report.py` (`results.txt`), `results.json`, `xcheck.py`, `model.py` (`model_output.txt`), `score_predictions.py`, `predictions.json`.

## 1. Primitive costs (user space)

The in-process counters were checked against `perf stat` on the whole process (difference of two run lengths): instructions agree within 1 to 6 percent, cycles within 1 to 25 percent on the cheap cells (`results.txt`, last section).

| Primitive | Size | Cycles (min) | Instructions | Note |
|---|---|---|---|---|
| CRC-32C table, 1 byte per step | 10 KB, 100 KB | 8.1 per byte | 8.0 per byte | serial chain; matches the 8.5 in PROFILE_B1 |
| CRC-32C `crc32q`, runtime's `rt_crc_hw` | 10 KB, 100 KB | 0.36 to 0.37 per byte | 0.31 per byte | 3-cycle latency per 8 bytes |
| CRC three chains (bound, not combined) | 10 KB | 0.126 per byte | 0.25 per byte | |
| memcpy hot / cold | 11 KB | 397 / 4,094 | 40 | 27.7 vs 2.7 bytes per cycle |
| memset hot / cold | 11 KB | 370 / 1,850 | 27 | |
| memcpy / memset hot | 100 KB | 7,636 / 6,743 | 41 | 1 MB hot: 127k / 77k; cold: 351k / 138k |
| malloc+free pair | 48 B / 4 KB / 100 KB | 21 / 60 / 65 | 73 / 245 / 263 | tcache, steady state |
| calloc+free pair | 48 B / 4 KB / 11 KB / 100 KB | 23 / 320 / 686 / 7,689 | 92 / 305 / 310 / 324 | the zeroing is the cost |
| runtime pool (`rt_blk_get`, copied) | 48 B / 11 KB | 26 / 407 | 81 / 130 | |
| 35-block request pattern | 2 x 11 KB + 33 small | glibc 2,087 / pool 2,550 | 4,617 / 4,052 | the pool saves 12 percent of instructions, costs 22 percent more cycles hot |
| direct call / indirect call | | 3.5 / 4.8 | 5.5 / 8.0 | net of the loop |
| state-machine step, sequential / random state | | 10.7 / 31 | 17 / 27 | a mispredicted switch costs about 20 cycles |
| byte loop 10 KB, hash recurrence, checked / unchecked | | 3.0 / 3.0 per byte | 11.0 / 8.0 per byte | latency hides the check; medians 4.2 vs 3.4 |
| byte loop 10 KB, sum, checked / unchecked | | 2.0 / 0.88 per byte | 8.0 / 2.1 per byte | the unchecked loop vectorises |
| syscall user stub (read, poll, lseek, pread) | | 45 to 80 | 13 to 50 | kernel work excluded |

Syscall wall time, minimum over repetitions, nanoseconds (kernel counting is refused, `perf_event_paranoid=2`, so these are TSC wall times on a loaded host, not cycle counts): getppid 118; failed read (EAGAIN) 209; poll with one fd ready 230; epoll_wait 260; fcntl 123; lseek 116; pread 50 B 299 and 11 KB 612; pwrite 11 KB overwrite 3,431 (ext4) against 860 (tmpfs); `O_APPEND` write 11 KB 5,220 (ext4) against 2,184 (tmpfs); pwrite at the growing end 4,019; loopback TCP write 5,818 (50 B) and 6,589 (11 KB), including the receive path; accept4 plus connect set-up 1,757. Medians run 1.3 to 20 times the minimum, so the minimum is a floor.

Caveats: below about 3 KB the CRC cells overlap consecutive calls (0.23 per byte at 100 B), so only 10 KB and larger are used. Cold cells rotate over 32 MB. Run-to-run spread of the minimum is under 5 percent for CRC and under 25 percent for memory cells.

## 2. The model

cycles (or instructions) per Produce request = sum over events of count x primitive cost + one constant `other`. Events: bytes under table CRC, bytes under hardware CRC, alloc+free pairs by size and by allocator (glibc or pool), memcpy calls by size, syscall stubs by kind. Dispatch counts are not known per request, so the scheduler, parsing and builders sit in `other`. Counts come from PROFILE_B1, PROFILE_B2 (shim, strace, stats) and, for B3, from the 86.1 counters taken before PROFILE_B3 existed. The cold variant prices blocks of 4 KB or more with the cold-cache memset.

| Build | CRC | Pairs (big / small, allocator) | memcpy | Syscalls |
|---|---|---|---|---|
| B1 | table, 11,005 B | 4 + 32, glibc | 3 x 11 KB + 26 small | 6.83 |
| B2 | hw, 11,000 B | 2 + 33, glibc | 1 x 11 KB + 26 small | 6.92 |
| B3 (frozen) | hw | 1 + 30, 25 via pool | as B2 | 5.0 |

## 3. Fit

The primitives alone (no fitted term), against PROFILE_B1 and B2:

| | measured | primitives only | error |
|---|---|---|---|
| B1 instructions | 101,818 | 93,545 | -8.1% |
| B2 instructions | 17,427 | 8,359 | -52.0% |
| B1 cycles (cold pricing) | 133,100 | 111,889 | -15.9% |
| B2 cycles (cold pricing) | 38,093 | 14,075 | -63.1% |

For B2 the primitives explain half the instructions and a third of the cycles; the rest is code that is not a primitive. One constant `other` (the mean of the two residuals) is justified for instructions because PROFILE_B2 measured the non-CRC work as 13,980 against 13,778 in B1. Fitted `other`: 8,670 instructions; 22,615 cycles (cold) or 34,448 (hot).

| In-sample error with `other` | B1 | B2 |
|---|---|---|
| instructions | +0.4% | -2.3% |
| cycles, cold pricing | +1.1% | -3.7% |
| cycles, hot pricing | -2.8% | +9.9% |

This is one parameter on two builds, so it has one degree of freedom; the residuals of the two builds differ by 795 instructions and 2,807 cycles (cold). A second fitted parameter would fit exactly and say nothing, so none was fitted. Check inside one build (B2 with the table CRC against the hardware CRC, no fitted term): the model gives 84,552 instructions and 85,285 cycles saved, measured 84,359 and 87,096 (+0.2 and -2.1 percent).

## 4. Held-out test: B3

Predictions frozen before `docs/measurements/PROFILE_B3.md` existed (model.py reproduces them and warns if they change). Measured: 14,341 instructions, 18,751 cycles, 266 cache misses, 4.15 syscalls.

| | predicted | measured | error |
|---|---|---|---|
| instructions (hot and cold pricing agree) | 15,601 / 15,592 | 14,341 | **+8.8% / +8.7%** |
| cycles, cold pricing (declared primary) | 34,229 | 18,751 | **+82.5%** |
| cycles, hot pricing | 40,886 | 18,751 | +118% |

Instructions: the model got the direction and most of the size (-1,800 predicted for the allocator and stubs against -3,086 measured). The error is code filed under `other` (builders -309, scheduler -199, connection frames -207) and allocation falling more than the pool primitive says (-2,107 against about -1,350). Rerunning with PROFILE_B3's own counts (post hoc) still gives +7.8 percent, so wrong event counts are not the cause. The interval to quote for later instruction predictions is therefore about plus or minus 10 percent, with B2-to-B3 as the only held-out case.

Cycles: the model failed. The residual is not constant: 21,211 (B1), 24,018 (B2), 7,200 (B3, cold pricing). It tracks cache misses (971, 677, 266). A term mu x misses, fitted on B1 and B2 afterwards (mu = 26 cycles per miss, cold pricing), gives 18,612 for B3 (-0.7 percent) with the true misses and 17,533 (-6.5 percent) with the R1 midpoint of 225. That was specified after seeing the failure, so it is a hypothesis for B4, not a result. It fails on the twin (-33 to -48 percent), so it applies inside the Caiman family only.

## 5. Not captured

Cache misses and IPC (above); kernel time, which is the other half of a request (about 30 us of 40 us per request in the B2 `/proc` ticks) and which user counters cannot see; page faults and fresh-memory effects (B2's leak); branch mispredictions beyond what primitives imply; dispatch counts; host W (this table must be re-measured there). The model is claimed only inside the range of B1 to B3 at about 11 KB batches. Fetch is not in the fit: its cost is dominated by clearing 540 KB buffers.

## 6. Worked examples

**CRC saving (B1 to B2).** Model: 84,592 instructions and 85,326 cycles saved. Measured: 84,359 (+0.3 percent) and 87,096 (-2.0 percent). Using the assumed constant of 79.2 (table CRC at 1 to 1.5 cycles per byte) the saving would have been 7,005 to 12,507 cycles, an error of -92 to -86 percent.

**Fetch pread change (B2 to B3), counters of 86.1.** Model: 49.9 fewer preads at 42 stub instructions is -2,117 instructions; 559 KB more zeroing at 0.067 (hot) to 0.138 (cold) cycles per byte is +34k to +73k cycles net. Measured (PROFILE_B3): -1,775 instructions (model high by 19 percent) and +60,377 cycles (B2's own range makes it +34k to +89k): hot pricing -43 percent, cold +21 percent. The register's -5.4k to -7.4k instructions was off by a factor 3 to 4 and implied no cycle rise; the model called the rise. One error of mine: the first version of the script priced 86.1's "+560 KB copied" as user memcpy (the kernel does that copy; user-copied bytes are 470 B), giving +77k to +270k; corrected after PROFILE_B3.

## 7. Scoring (score_predictions.py)

132 items: 13 hit, 18 miss, 94 pending, 7 untestable. Items with a stated probability and a verdict (n = 13): Brier 0.314 (always-0.5: 0.250; base rate 0.46: 0.249), mean stated probability 0.58 against hit rate 0.46. By bucket: below 0.3: 0 of 1; 0.3 to 0.5: 1 of 1; 0.5 to 0.7: 3 of 6; 0.7 and above: 2 of 5. Constants assumed without measurement (n = 5): hit rate 0.20, Brier 0.418. The items share causes, so n = 13 is a record, not a calibration estimate. The model's own two registered predictions: instructions hit (placeholder band), cycles miss.

## 8. Counter sites (lane 209, measured)

The model of section 2 prices a runtime counter as "guard out (`movl rt_stats_on(%rip)`, `test`, `jcc`: 3 instructions), one `addq` to memory in". Lane 209 measured what the sites really cost and the model missed twice (predictions L209-2 and L209-4; the full account is in `docs/measurements/STATS_COUNTERS_L209.md`, section C2). Provenance of every figure below: laptop i7-10750H, `instructions:u`, C via gcc -O2, gcc 16.2.1; builds 063e2ffa (copy counters without the zero check) and 9dbeae43 (final, with `if (n == 0) return;` in `rt_stat_copy_user`).

| Site kind | Model said | Measured | Build | Source |
|---|---|---|---|---|
| K2 `bytes_copy`, two copy counters between two `memmove` calls | -1 to 0 per call | +5.1 per call (14 instructions for the two sites where the guards were 6: gcc spilled both counters around each call) | 063e2ffa | STATS_COUNTERS_L209 C2, "Why the cost model missed" |
| the same K2 copy sites after the zero check | -1 to 0 per call | -2.9 per call | 9dbeae43 | same |
| K3 dispatch count, loaded, incremented and stored on each path of the scheduler's status branches | -2 to -1 per dispatch | +1.09 per dispatch (21,800 extra instructions over 20,002 dispatches, the K3 rise of the final run) | 9dbeae43 | same |

Whole-row results on the final build 9dbeae43 (rise of the median, paired rounds): K1 +0.018, K2 -0.162, K3 +0.306 (the largest), K4a +0.024 and Produce +0.02 percent. At 063e2ffa K2 was +0.282 percent.

**Rule for predicting a new counter site.** A counter between two calls or inside branch paths is not one instruction: gcc decides per code shape whether the counter stays in a register or is spilled and reloaded, so the cost follows the shape of the code around the site, not the number of counters. Predict a new site from the measured delta of a site of the same shape in the table (a counter between calls like K2, a counter on each path of a branch chain like K3) and state the interval as the spread of the measured deltas: -2.9 to +5.1 instructions per copy-like site, +1.09 per dispatch-like site. Label the prediction judgement (DECISIONS 87.2: the plus or minus 10 percent of the cost model does not apply to counter sites). Check the build after the change, not before: read the instructions of the site in the emitted binary and re-measure the kernel.

**Next sites.** Lane 285's `frames_alloc`, `frames_pooled` and `frames_inline` are the next counter sites to predict with this rule. This section makes no prediction itself.
