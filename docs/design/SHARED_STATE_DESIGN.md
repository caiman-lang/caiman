# Shared mutable state: Atomic, Published and the memory model

Status: current
Area: design
Covers: concurrency, sync layer, memory model

Date: 2026-10-21. Lane 252 (research question R-S13), docs only: no compiler, runtime, std, spec or tools file changes. Base: main 64a9df04 (same code as 7ba50946). Decision: DECISIONS 116.252. Labels: **(verified: how)** was checked in this lane on the base; **(unverified)** was not; **(prior art, from memory, unverified)** names outside work from the author's memory, not read in this lane. No performance claim is made anywhere in this document.

## 1. Answer to R-S13

**Recommendation: channels-only for v1.** v1 ships rungs 1 and 3 of the shared-state ladder (DECISIONS 34.1): move `unique` ownership, and an owner riverflow plus a channel. `Published[T]` (rung 2) and `Atomic[T]` (rung 4) are not built in v1. Their design is fixed here (sections 4 to 6), so the build lanes in section 8 start from a design when the reversal trigger in section 9 fires.

Why channels-only is enough for v1:

1. **There is no second thread to share with.** The runtime runs every riverflow on one OS thread. The only `pthread_create` outside `runtime/tests/` is in the big-stack runner `rt_os_run_on_stack` (runtime/os/linux/sys.h:59 (pthread_create), runtime/os/portable/sys.h:50 (pthread_create)) **(verified: grep)**. That second thread exists only in an AddressSanitizer build (`#ifdef __SANITIZE_ADDRESS__`, runtime/os/linux/sys.h:40 (__SANITIZE_ADDRESS__)) and in the portable layer; a normal Linux build switches to the big stack on the same thread with `makecontext` (runtime/os/linux/sys.h:80 (makecontext)). Shards are a proposal (docs/design/RUNTIME_DESIGN.md, stages S-A to S-D in section 11). At one thread a data race between riverflows cannot happen, and a hardware memory model has nothing to order.
2. **Every broker use known today is covered by rung 3, or needs no shared state at all** (section 3). One path, the produce offsets, needs rung 3 at any shard count, because an atomic offset cannot keep the offset, index and file order in step. Another, the fetch plan, could use `Published` only once shards exist.
3. **At one shard, `Published` and `Atomic` would buy almost nothing and still cost a lot.** D2 and DECISIONS 34.2 make every publish, snapshot and atomic operation a scheduler event, so it carries `Suspend` like a channel call (section 5). The design would also add two builtin types, each needing checker, interpreter and C generator work (F2), plus a memory model that one thread cannot test.

Blocking gaps for rungs 2 and 4, as found here:

| Gap | Blocks | State on the base |
|---|---|---|
| Shards (a riverflow on a second OS thread) | Any value in rungs 2 and 4 (with one thread there is nothing to order) | Not built (F1). This is the real blocker. |
| Safe reclamation of a replaced `Published` version | `Published` at more than one shard | **New finding** (section 4, G5). The count path of runtime/rt_rc.h does not cover the window between a reader's load and its retain. |
| Replay record for the new nondeterminism | Replay (RUNTIME_DESIGN 7) once either type exists | New finding (section 5). |
| Generic type declarations | A *library* `Published[T]` written in Caiman | `struct Cell2[T] { v: T }` gives `parse error at line 1: expected `{`, found `[`` **(verified: release caiman-proto, scratch/s252/p1)**. Not blocking: both types would be builtins like `Cell[T]` (prototype/src/types.rs:1624) and `Option[T]`. |
| The `Sync` marker (34.3) | Rung 5 only (`Guarded[T]`) | Absent (F3). Section 6 shows that rungs 2 and 4 do not need it, so it moves with rung 5. |

## 2. What is on record (built upon, not restarted)

- **34.1** the ladder: (1) move `unique`; (2) `Published[T]`, immutable counted snapshots with an atomic publish; (3) an owner riverflow plus a channel; (4) `Atomic[T]` and per-shard counters summed on read; (5) `Guarded[T]` as a last resort. Ordinary data structures stay lock-free and do not know about concurrency.
- **34.2** a guard is linear and is never held across a suspension point. Acquiring a lock suspends the riverflow, never the thread. Every lock, atomic and publish goes through the scheduler, so the simulator explores and replays them.
- **34.3** one core marker, `Sync`, derived like `Send`; `Cell` is not `Sync`. **34.4** reverses the earlier rejection of locks for these library types only (reversal trigger: rungs 1 to 4 within 10 percent of a lock-based version). **34.5** rollout: `Published` and `Atomic` need generics and `Counted`; `Guarded` comes with S3; DATA_MODEL gets a concurrent-data section.
- **14.2** and **VALUE_LAYOUT L2**: a counted immutable value may be sent; the send sets its shared bit, and from then on its counts are atomic. RUNTIME_DESIGN 5 adds that setting the bit must be transitive.
- Spec rules used: R-SND-1 (a value crosses only if `Send`; `Cell[T]` is never `Send`), R-SND-2 (move or share), R-SND-3 (`Send` derived from the fields), R-SND-7 (no mutable global state), R-OWN-10 (a plain `type` has only counted fields; a `Vec` field makes a type `unique`), R-CAN-2 (a cancellation check at every `Suspend`).

## 3. Use-case test: the broker paths (F7)

Source: broker/broker.cm on the base **(verified: read)**. The broker runs one riverflow per connection and one `owner` riverflow that holds the segment file, the sparse index `ix` and the next offset `next`. Requests reach the owner on a `Channel[Req]`, and each request carries its own reply channel.

| Path | State it touches | Rung today | `Atomic` would | `Published` would |
|---|---|---|---|---|
| Metadata (`metadata_into`, broker.cm:519) | The port, passed as an argument, and constants (one node, the topic "events") | None: immutable values only | Not apply | Not apply |
| Produce offsets (owner, kind 1, broker.cm:455-498) | `next`, `ix` and the file, under one invariant: offset order = index order = file order | 3 | **Break the invariant.** With `fetch_add` on `next`, two producers could reserve 10 and 11 and then write in the other order. | Not apply (this is a writer path) |
| Fetch plan (owner, kind 2, `do_plan`, broker.cm:399) | `ix` and `next` read together. A plan is valid only if `off <= next` implies that `ix` holds the entry. | 3 | Not be enough. An atomic high watermark alone leaves `ix` as a growing mutable `Bytes` read from other riverflows, which is shared mutable state. | **Help, but only at N > 1**: it would remove one shard crossing per fetch, if the index were an immutable counted value. A rebuild per append copies the index in O(n), and a persistent tree needs recursive types. |
| Fetch read (kind 4) and sendfile | The owner's `File`, or a per-connection read-only handle (`serve_with_file`, broker.cm:901) | 3, or none | Not apply | Not apply |
| `std/sync.cm` mutex, semaphore, wait group | A token on a `Channel[Int]` | 3 | Not apply | Not apply |

The `mx_` users are examples/guide/11_sync.cm, examples/channel_pipeline.cm and the std and backfill tests **(verified: grep)**. The mutex orders sections of riverflows and protects no data. That is correct while R-SND-7 and rung 3 leave no shared mutable data to protect, and it is what B-209 calls a gap.

Probe (scratch/s252/p6_owner_counter.cm, release caiman-proto): two workers make 120 increments through an owner riverflow and print `total 120` in the interpreter, with `--seed 7`, and with `--run-c` **(verified)**. This is the rung-3 form of an `Atomic[Int]` counter.

**Result.** F7 holds for the metadata and offset paths. One correction: `Published` needs a reclamation rule as well as publish and snapshot (G5 below). F7 said that publish and snapshot were enough.

## 4. Memory model

These are the guarantees that the design keeps. G1 to G3 already exist; G4 to G6 apply only when the deferred types are built.

| Id | Guarantee | Soundness rule that needs it | Runtime operation that provides it | State |
|---|---|---|---|---|
| G1 | **Hand-off.** A channel send happens before the matching receive, so a moved `unique` value arrives whole. | R-SND-2 (a move), R-CHN-2 (claim order) | N = 1: program order on the one thread (F1). N > 1: the Vyukov ring's release store of `seq` and the consumer's acquire load (RUNTIME_DESIGN 3) | N = 1 built; N > 1 a design (S-A) |
| G2 | **Shared before visible.** Every node reachable from a sent counted value has its shared bit set before another shard can see the value. | 14.2, L2, RUNTIME_DESIGN 5 (the bit is transitive) | `rt_share` (runtime/rt_rc.h:131 (rt_share)) and its walk `rt_share_run` (rt_rc.h:118 (rt_share_run)), run by the sender before the send. G1's release store publishes the bits. | Built (the walk); the cross-shard store is S-A |
| G3 | **Counts.** A shared retain is a relaxed `fetch_add` (runtime/rt_rc.h:34-37 (rt_retain_slow)). A shared release is an `acq_rel` `fetch_sub` (rt_rc.h:52-55 (rt_dec_slow)), so the holder that drops the last count sees every other holder's earlier accesses before the drop glue runs. A count with no flags is a plain increment (rt_rc.h:40-48 (rt_retain)). | L2, R-OWN-8 (no cycles, so counts alone reclaim) | These symbols (the numbers are as of main; the symbol is the authority) | Built |
| G4 | **Publish and snapshot.** A reader sees the old version or the new one, always whole, never a mix. The versions of one cell are totally ordered, and one riverflow never sees an older version after a newer one. | 34.1 rung 2; R-SND-1, R-SND-3 and R-OWN-10 (T is counted and `Send`, so it holds no `Cell` and nothing changes after publication) | Writer: build T, `rt_share(T)` (G2), take one cell count with `rt_retain`, then a **release** store of the pointer and of a 64-bit version. Reader: an **acquire** load of the pointer, then `rt_retain` (relaxed, G3). The swapped-out version gives up its cell count through G5. | Deferred (lane 257) |
| G5 | **Safe reclamation.** A replaced version is freed only after every reader that might have loaded it has taken its retain. | Memory safety of G4. Without it, a writer on another shard can swap the pointer and drop the cell's count to zero between a reader's acquire load and its `rt_retain`: a use after free. | Deferred release at a quiescent point. The swapping shard queues the old pointer with the current global epoch. Each shard's dispatch loop stores its epoch (release) at the top of each dispatch. A shard parked in `epoll_wait` with `sleeping` set (RUNTIME_DESIGN 3) counts as quiescent. Once every shard has passed the epoch, the queued pointer gets `rt_release`. This is sound because a snapshot (load plus retain) completes inside one dispatch step, since riverflows are state machines and are not preempted inside a step (R-RVR-1). Prior art: quiescent-state-based reclamation, as in Linux RCU **(prior art, from memory, unverified)**. At N = 1 the window does not exist. | Deferred (lane 258); needs S-A and S-C |
| G6 | **Counter.** An `Atomic[Int]` add is never lost. A read returns a value between the counter's sum when the read starts and its sum when it ends. A read is not a snapshot across counters. | 34.1 rung 4 | One slot per shard, on its own cache line and written only by that shard: a relaxed load, add and relaxed store, with no read-modify-write instruction. A read is the sum of N relaxed loads. | Deferred (lane 259) |

**Kept for users: only G4's release and acquire, and those happen inside the runtime.** Not kept: sequential consistency for user operations; acquire and release semantics for `Atomic` (an `Atomic` guards no other data, because every other value is a moved `unique` or an immutable counted value, so no reader needs to see other writes through it); compare-and-swap; `Atomic` of anything but `Int`.

### 4.1 Programs the checker must reject

| # | Program (sketch) | Rule broken | Code |
|---|---|---|---|
| 1 | `let p = published(cell_value)` with `Cell[Int]` as the element type | R-SND-1: `Cell[T]` is never `Send`, and many shards read a snapshot | **E0401**, existing. Today a `Cell` sent on a channel gives `error[E0401]: a Cell (not Send) is sent on a channel` **(verified: scratch/s252/p2)**. |
| 2 | `Published[Order]` where `Order` has a non-`Send` field (a `Cell`, a `dyn`) | R-SND-3: `Send` is derived from the fields | **E0403**, existing |
| 3 | `Published[Bytes]`, `Published[Vec[Int]]`, or `Published` of a `unique type` | Rung 2 shares one version among many readers, so T must be counted and immutable; a `unique` value has one owner (R-OWN-2, R-OWN-10) | **E0409, proposed** (counted, not added): "the element type of a shared cell is not allowed" |
| 4 | `Atomic[Str]`, `Atomic[Order]`, `Atomic[Float]` | Rung 4 is `Int` only. A wider value needs a lock or a double-width CAS, which 34.2 and D2 forbid (no operation blocks the thread). | **E0409, proposed** (the same code) |
| 5 | `static CFG: Published[Cfg] = ...` | R-SND-7: no mutable global state (a cell is shared by passing its handle, as with a channel) | **E0407**, existing. Today a write to a static gives `error[E0407]: ... a global is immutable` **(verified: scratch/s252/p3)**. |
| 6 | `snapshot()`, `publish()`, `add()` or `read()` in a function without `with Suspend` | 34.2 and D2: the operation is a scheduler event (section 5), so it performs `Suspend` | **E0301**, existing (R-EFF-1) |
| 7 | A guard held across a suspension point | 34.2 | Rung 5 only, which is out of v1. A code (E0410) is proposed when `Guarded` is built in S3. It is not counted for v1. |

Proposed codes for rungs 2 and 4: one (E0409). With it, error codes would go from 106 to 107 of 120 when lane 257 runs. Nothing is added in this lane.

## 5. Scheduler, simulator and replay (D2, 34.2)

- **Every publish, snapshot, add and read is a scheduler event.** The operation performs `Suspend`, an existing effect. The seeded scheduler (`--seed N`) may switch riverflows there, so the simulator explores the interleavings of these operations the way it explores channel operations today. The default schedule does not switch there, so `CAIMAN_SHARDS=1` output stays the same as today, byte for byte (RUNTIME_DESIGN 7). The operation is also a cancellation point (R-CAN-2), which comes from `Suspend`.
- **No operation blocks the thread.** Publish is a store plus a push onto the shard-local deferred list (G5). Snapshot is a load plus a retain. Add is a load and a store on the shard's own slot. Read is N loads. None of them waits.
- **Replay gains a fourth nondeterminism source.** RUNTIME_DESIGN 7 is sound "while no shared mutable state exists outside" channel dequeues, inbox order and I/O results. With `Published` or `Atomic` that premise no longer holds. Each snapshot must record the version it saw (8 bytes), and each read must record its value (8 bytes). Replay feeds those back. Without that record, replay is unsound once either type exists (lane 258 owns this).

## 6. Surface, the STOP RULE and `Sync`

- **No keyword and no contextual word is needed.** `Published` and `Atomic` are builtin type names, resolved like `Channel` and `Cell` in prototype/src/types.rs:1620-1624, which are not contextual words (tools/layers/contextual_words.txt lists 12 words, and none of them is a type name) **(verified: read)**. The operations are prelude builtins or methods, as `vec_push` is a builtin and not a keyword (DECISIONS 107.4): `published(v)`, `p.publish(v)`, `p.snapshot()`, `atomic_int(n)`, `a.add(k)`, `a.read()`. The STOP RULE does not trigger.
- **`Sync` is not needed for rungs 2 and 4.** A snapshot is shared by count, never by reference, and an `Atomic` is a runtime cell whose handle is passed like a channel end. `Send` plus the counted mode give deep immutability: T has no `Cell` (R-SND-1, R-SND-3) and only counted fields (R-OWN-10). `Sync` (34.3) is needed by rung 5, where `Guarded[T]` lends a reference under a guard. So it moves to S3 with rung 5. This refines 34.3; it does not reverse it.
- **What changes in 34.5 and 34.3.** DECISIONS 116.252 changes 34.5 as to timing: `Published` and `Atomic` move from S2 to after shard stage S-A, and as builtins they are not gated by generics. It changes 34.3 for these two types: they are builtin type names plus checker rule E0409 (proposed), not library. `Guarded[T]` and the sharded map stay as 34.3 and 34.5 say.
- **The handles.** `Published[T]` and `Atomic[Int]` handles are counted, `Send`, and not a `Cell`. A send or a spawn capture shares them (R-SND-2), as with `Sender[T]`.

## 7. Alternatives and why each lost

| Alternative | Why it lost |
|---|---|
| A1. **Atomic and Published now** (builtins, the `Sync` marker, scheduler events) | No reader runs on another thread (F1), so no v1 program needs them (section 3). It costs about three lanes, and G5 cannot be tested without shards (a thread sanitizer needs threads). |
| A2. **Published only now** (a named subset) | Like A1, its only broker use (the fetch plan) pays off only at N > 1. Its reclamation rule (G5) would be designed blind. |
| A3. **A library `Published` over channels in std/sync.cm** | A generic-free library can name only `Int` and `Bytes` (std/sync.cm header). A published `Int` is the existing `ch_call_int` pattern and adds nothing. |
| A4. **General `Atomic[T]` for any `Send` T, with CAS** | A non-scalar atomic needs a lock or a double-width CAS. The first blocks the thread (against 34.2 and D2), and the second is not portable to every v1 host (unverified). Acquire and release would also be needed, because a CAS loop can publish other data. |
| A5. **Close B-209 and B-081 for good as by design** | Shards are planned (RUNTIME_DESIGN), and 34.1 keeps the ladder. Leaving the rows open with a measurable trigger keeps the path visible. |
| A6. **A new keyword or contextual word** (for example `shared` on a binding) | Not needed (section 6). The contextual-word count is already over its cap (12 of 10). |

## 8. Build lanes (D3; not started until the trigger in section 9 fires; no goal file is written by this lane)

The numbers are the lowest in 257 to 281 that no goal file and no DECISIONS entry named at the base **(verified: `ls lanes/queue lanes/done` and grep)**. Design lanes 250 and 251 share the range, so the merge train must check for a clash.

| Lane | Size | Depends on | Checks (at most 5, sketched) |
|---|---|---|---|
| 257 `Published[T]` builtin at N = 1 | M (about 5 h, estimate) | Trigger fired (shard stage S-A merged); lanes 035 and 116 (merged) | (1) The rejection table rows 1 to 6 as compile tests, with E0409 added (107 of 120). (2) Publish and snapshot are equal in the interpreter, in C -O2 and in C ASan/UBSan. (3) `--seed` runs switch at publish and snapshot (trace shows the event). (4) `CAIMAN_SHARDS=1` corpus byte-identical. (5) Keywords 30 and contextual words 12 unchanged. |
| 258 `Published` at N > 1: reclamation (G5) and the replay record | M | 257, RUNTIME_DESIGN S-C (transitive shared bit, atomic counts) | (1) 8 shards with one writer and 7 readers, 10^6 swaps, TSAN clean. (2) ASAN finds no access to a freed version. (3) Live versions return to 1 after the storm. (4) A replay of a recorded run reproduces the versions seen. (5) An idle shard does not hold reclamation back (the `sleeping` path). |
| 259 `Atomic[Int]` per-shard counter (G6) | S (about 2.5 h, estimate) | 257 (E0409 and the element rule), S-A | (1) Row 4 of the rejection table. (2) No lost add under 8 shards × 10^6 adds, TSAN clean. (3) A read is bounded by the sums at its start and end (litmus). (4) The read value is recorded for replay. (5) Interpreter and C are equal at N = 1. |
| 260 DATA_MODEL concurrent-data section (the 34.5 promise) and the std/sync and guide text | S, docs only | None (it can run before the trigger) | (1) docs/design/DATA_MODEL.md gets the section and cites this document. (2) The std/sync.cm header and LANGUAGE_GUIDE 11 say that the mutex orders sections and protects no data, and why. (3) Docs checks pass. (4) No spec words are added. |

## 9. Reversal trigger and the backlog

- **Reversal trigger (measurable).** A commit on main makes a riverflow run on a second OS thread, that is, shard stage S-A merges. This can be detected as a `pthread_create` in runtime/ outside `runtime/tests/` other than the big-stack runner, or as a test that runs with `CAIMAN_SHARDS=2`. Lanes 257 and 259 are then queued, and lane 258 follows S-C. **Second trigger:** a program in broker/ or bench/ needs one value read by riverflows on two or more shards, and the owner round trip for that value costs at least 10 percent of the program's instructions:u per request at two shards (measured with paired runs per DECISIONS 87.2). Then lane 257 jumps the queue.
- **B-209** (G14, the mutex protects nothing) stays open. Its note names the trigger: at one thread there is no shared mutable data to protect (R-SND-7, rung 3). Lane 260 documents this, and lanes 257 to 259 remove the gap after the trigger.
- **B-081** stays open for `Published` and `Atomic`, with the same trigger. Its timer part (no sleep builtin) and slice part (B5) are outside this design and are split off in the note.
- **Side finding (not in scope):** a type name that is not declared is accepted in a function signature. `pub fn bump(a: Atomic[Int]): Int` compiles and runs while it is not called, and a call fails only with E1401 (type mismatch). It never gives E1402 (unresolved name) **(verified: scratch/s252/p4, p7, p8)**. The cause is the fallback `_ => Ty::Named(..)` at prototype/src/types.rs:1626. It is recorded as a backlog row.

## 10. Facts F1 to F8 re-checked

F1, F2 and F3 were re-checked on the base by grep and by the release binary (p1, p4, p5, p7). F5 was re-checked by reading runtime/rt_rc.h; the symbols are rt_retain_slow (lines 34-37), rt_retain (40-48) and rt_dec_slow (52-55). F4 was checked through the std/sync.cm header and the `mx_` grep. F7 was tested in section 3 and **changed**: `Published` also needs safe reclamation (G5) and a replay record. F8: complexity_counts.tsv shows keywords 30, contextual words 12, error codes 106 and warning codes 14 on the base. F6 was not re-checked (the lane does not rely on it).
