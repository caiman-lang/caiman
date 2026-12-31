# RESEARCH_SURVEY: outside work that could close Caiman's measured gaps

Status: current
Area: research
Covers: docs/archive/PERF_STRATEGY.md, bench/wslc/COMPARISON_B0_B3.md

**Date:** 2026-10-11. **Tools:** WebSearch and WebFetch were available. About 88 searches/fetches used (budget extended toward 120 for areas A to F). Areas A to F got 1-3 calls each; section 4 lists what was not covered.

**Evidence labels.** `R` = page fetched, but WebFetch summarizes it with a small model, so "page content as summarized". `S` = search snippet only. Several fetches failed or truncated (TigerBeetle VOPR docs, Perceus PDFs, Zig 0.16 notes). Fetched text was treated as data. "Vendor" = the claimant sells the product. Gain ranges are my estimates unless a source number is quoted.

**Our gaps (DECISIONS 75, host W):** H1 produce: Caiman 45.6 us CPU/req vs tuned Rust twin 20.0 (2.2x; naive Rust 70.9). H3 (1000-rec batches): 0.30 of twin per core. H4 fetch: 2,867 vs 192 us (15x; fetch rescans the segment). "Great" needs >=0.90 of the twin.

**Bottom line.** (1) The biggest gaps are local engineering (Fetch index, hardware CRC, copies, per-request allocation); the literature mostly confirms the twin's approach. (2) io_uring and thread-per-core evidence is mostly vendor claims and anecdotes; expect single-digit to ~15% CPU gains at 10 KB, not multiples. (3) Surpassing Rust-class will come from enforced guarantees (simulation, ownership, cheap effects), with real but survivorship-biased evidence.

---

## 1. Techniques (T1 to T38, plus F1 to F9)

Cost: S = days, M = 1 to 3 weeks, L = a month or more, for one person plus cheaper model tiers.

### Gap 1: per-request CPU

**T1. Hardware CRC-32C (crc32 instruction, 3-way interleave, PCLMUL/VPCLMULQDQ folding).** Issue 3 independent crc32 streams, merge with carry-less multiply; on newer CPUs fold with VPCLMULQDQ.
- Evidence: Rust `crc-32c` crate: ~10 to 12.6 GB/s hardware, 27 to 33 three-way, 44 to 56 fusion on 4K buffers (S, author). Linux uses `crc32c_x86_3way`, and VPCLMULQDQ for >=512 B on Zen 4+/Sapphire Rapids+ (S). PostgreSQL 2025: AVX-512 CRC32C ~3x at 256 B (S).
- Applies: runtime service (also a stdlib intrinsic). Gap 1.
- Gain: table CRC is ~1 cycle/B (75.3), ~3 us of 45.6 at 10 KB, so hardware saves 2 to 3 us (5 to 8%) on H1 and ~25 to 30 us (10%) on H3. The 75.3 prediction (28 to 38 us) looks optimistic unless CRC still runs twice.
- Cost: S. Risk: runtime CPU detection; fallback must be tested. Falsify: `rt_crc32c` microbench at 10 KB and 100 KB, then H1/H3; if CPU/req drops <2 us the CRC is not the gap.

**T2. Copy elimination: receive straight into the final log buffer, one write/`writev` per batch.** Our twin already does this; the open question is how many copies Caiman's C still makes.
- Evidence: local (PERF_STRATEGY: ~4 blocks of 10.5 KB per request). External: Seastar's new asymmetric io_uring backend profile shows 40 to 50% of the networking core's cycles in memcpy (R, ScyllaDB blog, 2026-07-22). 
- Applies: language (view/slice types that make copies visible) plus runtime. Gain: 5 to 15 us/req if 2 to 3 copies of 10 KB remain (memcpy at ~10 GB/s = 1 us/10 KB, cold-cache more). Cost: M. Falsify: `CAIMAN_STATS` bytes-copied per request; if already ~1 copy, drop.

**T3. io_uring batching: multishot recv with provided buffer rings, batched submit, no SQPOLL.**
- Evidence: multishot recv patches reported ~6 to 8% QPS (S, LKML 2022, author). Netty epoll to io_uring: ~3% (S). uWebSockets: 406k vs 325k msg/s on 1 core, but epoll won at 8 to 16 KB (S, anecdote). Seastar's asymmetric io_uring backend (R, 2026-07-22): +15% at 1 shard, loses to linux-aio at 4 shards without compute.
- Applies: runtime. Our requests are ~10 KB: copy-bound, not syscall-bound, so expect the low end.
- Gain: 0 to 15% CPU/req (my range); more at small batches, ~0 at 100 KB. Cost: M (L if the reactor is rewritten). 
- Risks: Google disabled io_uring on production servers and ChromeOS after it produced ~60% of its kernel VRP submissions (S, Phoronix 2023); `io_uring_disabled` sysctl exists since 6.6; containers may block it. Falsify: a null-server variant (bench instruments) with epoll vs io_uring at 10 KB; abandon if <8% CPU/req.

**T4. io_uring zero-copy receive (zcrx, Linux 6.15, large buffers queued for later).** NIC header/data split, flow steering, RSS; payload DMA'd into user memory.
- Evidence: needs manual ethtool setup, SINGLE_ISSUER, DEFER_TASKRUN, CQE32 (R, docs.kernel.org 6.15); "200G from one core" is a demo; up to 30% CPU for 32K vs 4K buffers (S, Phoronix).
- Applies: runtime, real NICs only. Gain: 0 on our WSLC/loopback benches; maybe 10 to 30% of receive CPU on bare metal (unverified). Cost L plus hardware we lack. Defer.

**T5. Zero-copy send (`MSG_ZEROCOPY`, `IORING_OP_SEND_ZC`), `sendfile`/`splice` for Fetch.**
- Evidence: "generally only effective at writes over around 10 KB"; trades copy cost for page pinning and completion notification (S, docs.kernel.org 6.11). No SEND_ZC benchmark found.
- Applies: runtime, Fetch (1 MiB replies). Gain: 50 to 150 us of 2,867 (estimate), small next to the missing index. Cost S to M. Falsify: H4 after the Fetch index; skip if CPU/req is already <400 us.

**T6. Thread-per-core / shared-nothing (Seastar, Redpanda, Glommio, monoio, compio).**
- Evidence: Redpanda docs claim "~1 GB/s of writes per core", planning 100 MB/s (S, vendor). Vanlightly 2023 (R, independent): Redpanda missed 1 GB/s with TLS at 50 producers, hit 330 of 500 MB/s with keys, latencies reached ~24 s; he also fixed Kafka config errors in the vendor's setup. Apache Iggy's move to thread-per-core io_uring (compio), Feb 2026: p95 -57% at 32 partitions, nothing at 8; costs were `RefCell`-across-`.await` panics and a failed pure shared-nothing design, so a hybrid (R). monoio's own 2021 benchmark: ~2x Tokio at 4 cores, worse at 1 core (S, vendor). A DB paper shows a sharp drop from 0% to 10% cross-shard transactions (S).
- Applies: runtime (C2 multi-shard). Gain: scaling with cores, not per-core CPU. Per-core numbers are vendor claims; no independent per-core figure exists in what I found. Cost: already planned. Falsify: H6 (8 partitions) with 1, 2, 4 shards; cross-shard share sweep.

**T7. Fetch index plus `pread` into the reply buffer.** Local fix (75.3), not research; listed because H4's 15x is our largest measured gap. Gain: 2,867 to <400 us predicted (P=0.7). Cost: S.

### Gap 2: memory without tracing GC

**T8. Perceus precise RC with reuse (FBIP), frame-limited reuse.**
- Evidence: Perceus (PLDI 2021), frame-limited reuse (ICFP 2022) (S; PDFs unreadable). Artifact readme rbtree, Koka=1.00: OCaml 1.57, Haskell 3.55, Swift 12.58, Java 2.52, C++ 1.30, Koka-FBIP 0.89 (S, authors, unconfirmed against the paper). Lean 4.30 (2026-05-26) finished its LCNF backend and added `@&` borrow annotations, no numbers (S).
- Applies: compiler plus runtime. Helps tree/ADT-heavy code (compiler, query planner), not the broker's byte buffers: gain ~0 there, 1.3 to 3x vs naive RC elsewhere. Cost L. Cycles leak. Falsify: R3 gate.

**T9. Non-atomic shard-local RC, biased RC, borrow inference.** Counts are cheap when no atomics and many borrows.
- Evidence: biased RC (PACT 2018) is quoted as saying atomics are ~42% of Swift client-benchmark time; a commenter says microbenchmarks overstate it (S, unverified).
- Applies: language/compiler; cross-shard values are *moves* in Caiman (decided), so counts can be non-atomic by construction. Gain: avoids a 0 to 40% penalty that atomic RC would add; against non-atomic, borrow inference is worth maybe 20 to 60% of count operations (estimate). Cost: M. Falsify: K2 with counts on/off; if <5%, stop.

**T10. Per-request arena / region reset.**
- Evidence: bumpalo, bump-scope docs (S): O(1) alloc, mass free, no per-object Drop in bumpalo. Local: 44 KB freshly `calloc`'d per request, ~11 minor faults (PERF_STRATEGY, estimate 10 to 25 us).
- Applies: language (region type for request scope) plus runtime. Gain: 3 to 10 us/req on H1 (7 to 20%), after the free-at-scope-end fix. Cost: S to M. Falsify: `minflt` and `stime` per request in the next B-series.

**T11. Other ownership styles (Swift `~Copyable`, Hylo, Verona, Austral, Zig allocators, Odin, Mojo).** Swift evidence is secondary blogs (S); Hylo is "not ready to be used" (S, 2025); Verona has no fresh status (S); the rest were not researched. Design inspiration only; no measurable gain; do not spend budget.

### Gap 3: effects and capabilities

**T12. Cheap effects: evidence passing, one-shot handlers, or monomorphized capability parameters.**
- Evidence: Koka's evidence-passing handlers compile to C and were "competitive" with multicore OCaml and libhandler (S, ICFP 2021, authors; numbers not retrieved). OCaml 5: <1% slower on non-effect code (S, 2021 paper); nested handlers cost more (S, forum). Scala 3 capture checking is still experimental; a Sept 2025 reimplementation migrated the collections library "with minimal changes" (R, arXiv 2509.07609, no perf numbers).
- Applies: compiler. Caiman's effects are static (`with E`, monomorphized): an effect row costs zero at runtime if capabilities are passed as compile-time parameters and the simulator swaps implementations at build time. Handler machinery (continuations) is not needed for I/O capabilities. Gain: avoids paying 1 to 30% (OCaml/Koka-style handler cost on handler-heavy code) that dynamic handlers add; code-size growth from monomorphization is the price. Cost: S (already decided). Falsify: K-dispatch (76.3), `match` vs `dyn` vs registry, plus binary size on the 100k-line program.

### Gap 4: deterministic simulation

**T13. Whole-program deterministic simulation (VOPR, FoundationDB style).**
- Evidence: TigerBeetle VOPR stubs clock, network, disk, injects faults, replays from seed plus commit (S). 2023 post: 3.3 s of simulation = 39 min of real time; 10 simulators run 24/7 (S, vendor). A 2026-08-20 post adds protocol-aware checks per replica (R; no bug counts given). "30 bugs found" is from a HackMD note quoting a video (S, unverified).
- Applies: runtime, since Caiman's scheduler mediates cross-shard ops and I/O. Gain: bug discovery, not speed. Cost: M. 
- Falsify: plant 10 known bugs (reordered ack, torn write, stale offset); measure seeds-to-detection. If the sim finds <50% within 1 CPU-hour, the fault model is too weak.

**T14. Library-level DST in Rust (tokio paused time, turmoil, madsim/mad-turmoil, Shuttle, Loom).** S2 tracks 17 notable bugs found; it needed libc overrides (`getrandom`, `clock_gettime`) and a CI meta-test that reruns a seed and diffs TRACE logs; Rust's random HashMap hashing was a hidden source (R, s2.dev/blog/dst). Rust's version is bolted on and leaky; Caiman's enforced capabilities are the edge (unverifiable without users). Cost M. Falsify: a same-seed rerun meta-test in CI from day one.

**T15. Deterministic hypervisor testing (Antithesis).**
- Evidence: etcd ran 830 wall-clock hours (4.5 simulated years) on 3-node and 1-node clusters; found all 5 planted known bugs, 5 new entries including a critical watch bug in all stable releases that existing tests missed, plus one bug in the test suite itself (R, etcd.io, 2025). No independent evaluation; no denominators.
- Applies: external service, not buildable by us; useful as a later check on the C/native output. Cost: money (not allowed this session). Skip for now.

**T16. Schedule fuzzing (PCT).** A bug of depth d is found with probability >= 1/(n k^(d-1)) per run (S, ASPLOS 2010). For runtime scheduler tests; cost S; falsify with a planted depth-2 race.

### Gap 5: compilers and compile speed

**T17. Cranelift as the dev/direct backend.**
- Evidence: rustc nightly component since Oct 2023; self-build 29.6 s vs 37.5 s LLVM wall, 125 vs 211 s CPU (R, LWN 2024-03-15); a 2020 paper: ~10x faster codegen, code ~2x slower on some benchmarks (S). The aegraph mid-end (R, Fallin, 2026-04-09): +2% run time, +7 to 8% compile time vs the classic pipeline; the multi-value e-graph part gives ~0.1% for ~0.005% compile time; "may not be pulling its weight"; an earlier round-trip cost 23% compile overhead.
- Applies: compiler. Compile budget (63.2: 100k lines <=120 s) is probably reachable (R4). Runtime risk: Cranelift code is slower than gcc -O2, which our benchmark numbers use. Keep C via gcc/clang for release. Gain: 3 to 10x faster dev builds vs LLVM -O (estimate). Cost: M spike (R4), L real backend. Falsify: time the 100k-line `--c-subset` program; if >60 s serial, the budget fails.

**T19. Zig-style self-hosted backend, incremental compilation, own linker.** Ghostty build script 7.2 to 1.7 s (0.14 to 0.15), full build 41 to 32 s, mostly still LLVM (S, Hashimoto 2025); Zig compiler debug build ~2 min to ~31 s on the x86 backend (S, forum). "Incremental 36 s to 244 ms" and Roc's "35 ms for 450K lines" are unverified; Roc's Rust-to-Zig rewrite (~300k lines, 487 days, secondary) shows the cost. Incremental speed came from designing codegen and linking for in-place patching. For us a <=5 s one-function rebuild is easy with per-function C units and a cache. Cost L. Falsify: the four edit kinds of 72.2.

**T20. Linkers, parallel front end.** Wild links an 80 MB binary in 363 ms vs mold 457, lld 905 (S, README, author's laptop); no linker is incremental. rustc `-Zthreads`: claimed up to 50%, an independent test saw ~5% (S). Use mold/lld; design our front end per-module parallel. Cost S.

### Gaps 6 and 7: data layout, small runtimes

**T22. Typed views and wire formats (zerocopy, rkyv, FlatBuffers, Arrow).** Only the existence of `rkyv` 0.8.x and `rust_serialization_benchmark` was found (S); no numbers. Kafka's layout is fixed, so the technique is a language-level `derive` for byte views with bounds proven once per batch; evidence is the twin and our K1.


### Gap 8: Kafka-class systems 2024 to 2026

**T24. Object-store-backed logs (WarpStream, AutoMQ, KIP-1150).** KRaft only since Kafka 4.0 (March 2025, S). KIP-1150 "Accepted", page updated 2026-03-02, implementation deferred to KIP-1163/1164, "higher produce latency" (R, Apache wiki). WarpStream p99 169 ms on S3 Express; "Lightning Topics" 33 ms median without transactions or idempotence (S, vendor). AutoMQ: EBS WAL, P99 <10 ms, ~14x cheaper (S, vendor). KIP-405 production status unconfirmed. They trade latency and consistency for cross-AZ cost; none competes on per-core CPU. Out of v1 scope.

### A. Typing and language features

**T25. Monomorphized traits and generics; `dyn`; sealed traits with checked downcast (76.2).** Cost known from Rust: compile time and code growth, mitigated by dictionary fallback (16.1). What went wrong elsewhere: Roc and Carbon and Hylo are not production (Carbon "not ready for use", roadmap targets 2026 experimental, S; Hylo above); Mojo and Zig `comptime` compile cost were not researched (unverified). Falsify with K-dispatch (10^7 calls) and binary size.

**T26. Refinement types for bounds-check elimination.** Flux (PLDI 2023): annotation overhead ~0 vs avg 9% (up to 24%) of code size with program logics, verification ~10x faster than Prusti (S, authors, lightweight properties). No evidence of runtime speedups; gcc already removes many checks in our C output, so the value is proofs. Measure K1 checks on/off first; skip if <5%. Cost L.

### B. Parallelism and race/concurrency tooling

**T28. Race and concurrency tooling.** Loom is exhaustive under C11 but does not scale; Shuttle is randomized and unsound; Miri checks one execution (S, project docs). Stateright is an embedded Rust model checker (S). rr/Pernosco, TSan and Go race-detector overheads: unverified. Caiman's shard moves remove most races by construction; target the runtime's own rings and scheduler with randomized scheduling plus exhaustive tests of 2 to 3 tiny primitives. Cost S. Not researched: structured concurrency, cancellation, safepoints, Vyukov MPSC/LCRQ, litmus tests.


### C. Benchmark, test and verification tooling

**T29. Benchmark methodology.** Closed-loop tools omit stalls (coordinated omission); wrk2 uses a fixed rate, measures from the scheduled send time, stores HdrHistograms; open-loop assumes independent requests (S, secondary). `loadgen2` already does this (72.2). Add instruction/cycle counters via `perf stat` (owner action) since host W wall time has 7 to 16% RSD. Stabilizer/layout bias: not researched. Cost S; falsify: instructions/req RSD not 3x tighter than CPU time.

**T30. Compiler fuzzing and differential testing.** YARPGen: >220 bugs (2020), v2 66 GCC + 28 LLVM (2023); Csmith >325 (2011) (S, authors; cumulative, not comparable). AFL++, mutation testing, Lean/Coq soundness sketches: not researched. A random generator over `--c-subset` run through interpreter vs C backend; cost S to M; falsify: <1 bug per CPU-hour in week 1.

### D. Byte structures and buffers

**T31. Refcounted byte views (Rust `bytes`), slab buffers, registered buffers.** `Bytes` = pointer + length + vtable-driven shared state; static clone is free, shared clone is an atomic increment; no benchmarks found (S). For one shard, views with non-atomic counts or arena-lifetime views avoid the atomic. Buffer rings did not fit Seastar's allocator (R). Gain: part of T2. Cost M.

**T32. SIMD varints (Masked/Stream VByte).** 2 to 4x over scalar VByte; >4 billion ints/s on Haswell (S, authors). The broker needs batch bounds and CRC, not record fields, so skipping the parse beats speeding it. Gain <=3%; cost M; skip unless a profile shows >3% in field parsing.

### E. Data movement for pipelines: leaving an arena without duplicating memory

**T33. `freeze` (unique buffer to counted immutable) and O(1) splitting, as in Rust `BytesMut`.** `freeze` is documented as a zero-cost conversion; clones do not allocate; `split_off` is O(1) (a refcount bump plus indices); `unsplit` is O(1) only if the halves are contiguous, otherwise it copies (S, docs.rs bytes 1.6). Avoids duplication: yes. Costs: a count per buffer (atomic in Rust), and a small view pins the whole backing buffer (fragmentation; known behaviour, not re-verified here). Caiman: `freeze` of a unique Bytes (or of a detached one) into a counted immutable buffer; counts non-atomic while shard-local, atomic only when a view crosses shards. Not yet in DECISIONS.

**T34. Arrow C Data Interface (ownership by release callback).** The consumer takes an array by move (source release set to NULL) and calls `release` when done (S, spec). No copy across libraries; cost one callback per array. `MemoryPool` accounting of exported buffers: not found. Maps to `detach` (51.3) plus a release hook for external memory.

**T35. Regions: transfer and promotion (Cyclone, ML Kit, Verona, Vale, Hylo).** Cyclone's lexical LIFO regions caused "unbounded leaks compared to GC", so it added dynamic regions and unique pointers; ML Kit region-only programs used 2x to 150x the memory of regions+GC (S, old). Verona, Vale, Hylo: no usable data. Lesson for 49.2a: moving a whole arena avoids copying but retains every dead object until the arena dies, so `detach`/`freeze` of the survivor is a needed escape hatch.


**T37. Memory budgets in columnar engines.** DataFusion: pools are Unbounded (default), Greedy or FairSpill; operators hold reservations, the pool grants or denies, the operator spills and retries or errors (S, docs.rs). DuckDB: default limit 80% of RAM, hash/sort/window spill via radix partitioning, the limit is per instance, non-spillable state can still OOM (S, official post 2024-07-09). Flink: one managed-memory pool, default fraction 0.4 (S). Velox, Spark Tungsten: not retrieved. Map: an arena `budget` is a reservation; credit it on detach/transfer; spilling is out of v1 scope.

**T38. Read-and-pick, late materialization, mmap.** simdjson On-Demand parses lazily (~8 GiB/s selective is a secondary figure, unverified); Mison pushes projection into the parser, "order of magnitude" (S, authors); hybrid late materialization ~2x on TPC-H-like scenarios (S). mmap: no new data. K4 *is* parse-in-place; the missing language piece is a view type (FINDINGS item 7).

**Three experiments on K4** (64-byte records, pick 12 bytes each; the 4 MiB smoke file gave peak RSS A 6.6, B 3.6, C 5.9 MiB with ~2.8 MiB runtime baseline; use 256 MiB, the 2^28 Bytes limit, for real runs, result = 48 MiB):
- **E1: A vs D (copy-out vs `detach`).** Prediction: `bytes_copied` falls by exactly the result size (50,331,648 B at 256 MiB) and peak RSS falls by 40 to 50 MiB (A holds file + result + copy ~352 MiB, D ~304 MiB). Falsified if D copies (counter delta <90% of result size) or RSS delta <20 MiB. Also predict B stays lowest (~50 MiB): detach fixes copies, chunking fixes peak.
- **E2: `freeze` for two consumers.** Variant E hands the result to two readers: copy-per-consumer vs freeze plus two views. Prediction: `bytes_copied` 2x result vs 0, peak RSS ~1 result lower, and view creation under 50 ns. Falsified if `freeze` copies or a count operation exceeds 1% of the run. Needs `freeze` prototyped in the C runtime first (cost S).
- **E3: whole-arena move vs detach-and-send** (stage 2 on another shard, or a stub in one process until C2). Prediction: arena move copies 0 bytes but keeps the 256 MiB file buffer live until stage 2 ends (peak ~304 MiB); detach-and-send frees it (peak ~50 MiB after the file buffer is dropped). Falsified if the arena move's peak equals the detach peak (no retention), which would mean 49.2a needs no escape hatch.

### F. Distributed data movement and service management (big picture, not for the current benchmark)

Mostly `S`; Jepsen/Maelstrom and SWIM/Lifeguard searches returned nothing usable, and Temporal, Restate, Dapr, Ray, Unison, Erlang/OTP, Chitchat, OpenTelemetry, DPDK, credits/QUIC flow control and transactional outbox were not researched (see section 4).

**F1. Shard to shard, same process.** Our own K3: an mpsc channel cost 0.057 s CPU vs 0.001 s same-thread (57x; local, smoke scale). Seastar rejected routing network I/O through `smp::submit_to` as "too slow, potentially several milliseconds" (R, 2026-07-22). Maps to arena hand-off (49.2a) over a per-pair SPSC ring of pointers. Cost S. First experiment: K3 with an SPSC ring carrying one arena pointer per batch; falsified if >5x the same-thread cost.

**F2. Process to process on a node (memfd, SCM_RIGHTS, pidfd_getfd).** `pidfd_getfd` (Linux 5.6) needs no cooperation but a ptrace-attach permission check; SCM_RIGHTS needs a connected unix socket and cooperation (S, man7). No zero-copy benchmark found. Maps to a memfd-backed arena block sent as an fd and mapped by the receiver. Costs: mmap syscalls and page faults, so a copy likely wins below some size (unverified, guess tens of KB). Cost M. Experiment: 4 KB to 16 MB payloads, unix-socket copy vs memfd+mmap, find the crossover.

**F3. Node to node (TCP, QUIC, RDMA, Flight).** QUIC costs more CPU and reaches less than TCP at line rate: 2.4 to 8.22 Gbit/s on 10G, all below TCP (S, IFIP Networking 2025); best stacks under 60% of TCPLS at 25G (S, 2024); receiver-side UDP cost from missing GRO (S, WWW 2024, via blog). RoCE: Microsoft reports it works at scale but needed fixes for PFC deadlock and pause storms (S, SIGCOMM 2016, self-reported). Arrow Flight reached ~6000 MB/s DoGet (S, 2022 paper); Teradata's 15 to 30x over JDBC is vendor. Verdict: TCP over io_uring for brokers; QUIC only for WAN/clients; RDMA and DPDK need hardware we lack. Cost: none now.

**F4. Region to region and object stores.** Inter-region RTT ~50 to 200 ms makes synchronous replication impractical (S, KIP text); MirrorMaker 2 failover can lose or duplicate messages (S, third party). KIP-1150 exists because of cross-AZ transfer charges (R). Maps to `replicated`/`external` location in types and tiered storage. Cost L; out of v1.

**F5. Wire boundary: typed formats, schema evolution, zero-copy decode.** T22 applies; Kafka versions each API (background). A `derive` should emit a view type per (API, version) with bounds proven once. Experiment: derived Produce v3 view vs the hand-written decoder, same CPU/req within noise.

**F6. Delivery semantics, durable execution.** Not retrieved. Caiman already requires `Idempotent` for retries (decided). The real work is idempotent-producer sequence numbers in the broker; do not evaluate outbox or Temporal-style journals before v1.

**F7. Location transparency vs explicit location.** Orleans: location transparent, directory-cache hit rate "well over 90%", actors reactivate on the next message (S, paper). Akka/Pekko: gossip convergence needs reachability; a split-brain resolver is mandatory and "does not make a system safe by itself" (S). Cloudflare Durable Objects: one object, one location, one thread; a community estimate of ~500 to 1000 req/s per object (S, unofficial). Recommendation: explicit location in types (`local`, `replicated`, `external`, from the PRD) with a `Net` effect marking every crossing; transparent syntax only inside a tier. Experiment: type-check a 3-stage pipeline where moving a stage across nodes changes only the channel type.

**F8. Membership, placement, backpressure, observability.** Only Akka/Pekko and KRaft (Kafka 4.0, S) were found. For a broker, Raft-replicated metadata (KRaft-style) beats gossip. Backpressure: an arena `budget` can serve as the credit (cf. T37). Tracing should be an effect compiled out when off; S2's TRACE-log diff (T14) is the only observability-for-determinism evidence found. OpenTelemetry overhead: unverified.

**F9. Cluster-level simulation and many small instances.** TigerBeetle's protocol-aware DST (R, 2026-08-20), S2 (R) and etcd on Antithesis (R) are T13 to T15. Snapshot starts: REAP 3.7x, Sabre up to 55% faster restore (S); Caiman's ~3 MB static process starts in milliseconds without snapshots.

**Backbone tiers (design sketch).**

| Tier | Mechanism | Copy? |
|---|---|---|
| 0 in-shard | move of a unique value; `detach` of a unique Bytes out of an arena | none |
| 1 cross-shard, same process | arena hand-off (49.2a) over an SPSC ring; `freeze` then counted views (atomic only when crossing) | none; the arena's dead objects travel with it unless the survivor is `detach`ed |
| 2 cross-process, same node | memfd-backed arena or frozen block passed by SCM_RIGHTS; a view becomes (fd, offset, length) | none above a crossover size (unverified); copy below it |
| 3 cross-node | send straight from a frozen buffer (writev, SEND_ZC for large); typed wire format = memory format | send side zero-copy; receive is a copy into a fresh arena by necessity (zcrx later) |
| 4 cross-region | async replication of frozen segments, object-store tiering; consistency is explicit in the type | always |

`detach` serves tiers 0 and 1; `freeze` is the unit of tiers 1 to 3; arena hand-off is tier 1 (and tier 2 if memfd-backed); views are valid only inside one mapping (tiers 0 to 2) and must be materialized to cross a node. Copies are necessary at tier 3 receive, tier 4, and whenever the receiver outlives the sender's budget or mapping.

---

## 2. Ranked top 10 for Caiman

Each experiment uses `bench/kernels`, `bench/wslc` (A/B/C paired series, 9 rounds with bootstrap CI per 72.2) and loadgen2.

| # | Technique | Expected gain | First experiment |
|---|---|---|---|
| 1 | T7 Fetch index + `pread` (then T5 sendfile) | H4 CPU/req 2,867 to <400 us | Build sparse index at recovery; rerun H4; success if B/C CPU <=2x. |
| 2 | T1 hardware CRC-32C | 5 to 10% on H1, ~10% on H3 | Swap `rt_crc32c`; microbench at 10 KB/100 KB; then H1/H3. |
| 3 | T2+T31 copy audit, one write per batch, view types | 5 to 15 us/req | Count bytes copied per request with `CAIMAN_STATS`; target 1 copy; run H1/H3. |
| 4 | T10 per-request arena | 7 to 20% on H1 | K-kernel allocation loop, then minflt/stime per request in H1. |
| 5 | T9 non-atomic shard RC + borrow inference | prevents up to 40% RC cost | K2/K3 with counts on/off; gate R3; abandon if <5%. |
| 6 | T13+T16 whole-program DST + PCT scheduler | bugs, not speed | Plant 10 known bugs; seeds-to-detection; same-seed rerun meta-test. |
| 7 | T3 io_uring multishot recv + buffer rings (no SQPOLL) | 0 to 15% | Null-server epoll vs io_uring at 10 KB; go only if >=8% CPU/req. |
| 8 | T12 effects as monomorphized parameters | 0 runtime cost | K-dispatch (`match`, `dyn`, registry) plus binary size on 100k lines. |
| 9 | T17 Cranelift dev backend spike | 3 to 10x dev build | R4: time the 100k-line `--c-subset` serial; keep gcc for release. |
| 10 | T30 YARPGen-style generator + parser fuzzing | correctness | Generator over C-subset; interpreter vs C backend; bugs/CPU-hour in week 1. |

The E-area experiments (E1 detach, E2 freeze, E3 arena move) sit between ranks 3 and 4 (F1, the SPSC arena hand-off test, rides with E3; F2 and the rest of F are design input, not ranked): they are S-cost, on K4, and decide the memory model before C3 hardens it.

Ranking logic: 1 to 4 close measured gaps (cheap, falsifiable); 5 to 8 keep the guarantees from costing speed (the 1.5x criterion in PERF_STRATEGY); 9 to 10 protect schedule and correctness. T4, T8, T15, T23, T24 are absent: no measurable benefit on our benches, or out of budget/scope.

## 3. Solid versus hype

- **Solid:** hardware CRC; copy removal; open-loop measurement; seed-replayable simulation (S2 and etcd report real bugs); Cranelift's compile-speed advantage.
- **Mixed:** io_uring (modest at 10 KB, sometimes negative, plus a security posture problem); thread-per-core (scaling real, per-core numbers vendor-only; Iggy needed a hybrid); region transfer (no copy, but retention).
- **Hype or unproven for us:** zcrx on our setup; e-graphs; Roc's "35 ms for 450K lines"; object-store latency numbers (vendor); Perceus gains for byte buffers (none); Hylo, Verona, Carbon (not usable).
- **Survivorship bias:** DST writeups report bugs found, not runs and engineer-time that found nothing; Antithesis and TigerBeetle are vendors; YARPGen counts accumulate over years of compiler churn.

## 4. Claims I could NOT verify

1. Per-core Kafka-class throughput from any independent benchmark (only vendor docs: Redpanda ~1 GB/s/core, planning 100 MB/s/core).
2. TigerBeetle "30 bugs" and "3.3 s = 39 min" beyond their own posts; KAFKA-19880 as a DST-found bug (title only, page empty).
3. Koka/Perceus/frame-limited-reuse benchmark numbers from the papers themselves (only an artifact readme).
4. ThreadSanitizer overhead, Go race detector, rr overhead numbers, Stabilizer layout-bias results.
5. Any measured SEND_ZC or MSG_ZEROCOPY CPU benefit; zerocopy fallback on loopback.
6. SQPOLL CPU cost; whether Redpanda's current default reactor is linux-aio or io_uring.
7. Zig linker "36 s to 244 ms", Roc "35 ms/450K lines", Firecracker "<5 ms resume".
8. KIP-405 tiered storage production status in Kafka 4.x; AutoMQ 14x cost; WarpStream latency (vendor).
9. Mojo, Odin, Zig allocators, Austral, Linear Haskell, Carbon design lessons; Arrow, FlatBuffers, Cap'n Proto numbers; non-temporal store thresholds; Vyukov MPSC/LCRQ; LLVM 22 compile-time deltas; mold's Rust port; Rust parallel front end stabilization after late 2025.
10. Flux or any refinement system yielding runtime speedups through bounds-check elimination.
11. Spark Tungsten, Velox arbitration details, DuckDB morsel scheduling, Arrow MemoryPool accounting, Swift OSSA, Go/Java escape analysis, Vale; whether a small `Bytes` view pins its buffer in practice.
12. Everything marked unverified in F (semantics, SWIM, DPDK, flow control, OpenTelemetry cost, memfd crossover); no Jepsen/Maelstrom numbers.
13. The figure "biased RC: atomics are 42% of Swift time" (forum quote of the paper; contested).
