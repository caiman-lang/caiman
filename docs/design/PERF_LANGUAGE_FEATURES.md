# PERF_LANGUAGE_FEATURES: language features ranked by what they buy, with bounded contexts as the premise

Status: current
Area: design
Covers: broker/broker.cm, prototype/src/cgen.rs, runtime, docs/measurements/PROFILE_B4.md, docs/measurements/PROFILE_B5a.md, docs/measurements/PROFILE_B5b.md

**Status:** Fable design pass, 2026-10-12, asked by DECISIONS 103.4. Analysis only; nothing built, run or decided; DECISIONS.md wins any conflict. **Premise:** a context (lane 018) is a closed world: every non-exposed function has all its callers inside it, every private effect set is exact, every `sealed` implementor is known. **Labels:** *measured* = a number in a PROFILE or results file; *estimate* = my arithmetic with a range; *speculation* = no number behind it.

## 0. The numbers that bound every claim

- **Produce 100 at B5b (measured, local):** 10,320 user instructions against the twin's 3,234. Where they sit (PROFILE_B5a §2, B4 §3): CRC 3,279 (hardware, three chains: the floor), parsing/owner/call/handle 3,338 (`produce_body` 1,082, `owner` 1,137, `call` 192), allocation and free 1,611 (5 allocations, **4 of them state-machine frames, 6.3 KB of frame zeroing**: PROFILE_B5a finding 1), scheduler and channel 944, connection I/O 773, builders 607. Syscalls 3.01 against 3.01.
- **Where the wall clock goes (W v2, measured, B3):** H1 Produce is 85.6 percent system time for Caiman (user 3.92 us, system 23.2 us) and 93.4 percent for the twin (1.77 us, 23.6 us). H3 (110 KB): user 30.9 us, system 48.6 us. **Every user-space feature below is bounded by about 2.2 us of 27 on H1 (8 percent)** and by about 29 us of 79 on H3. Fetch: system time 243 to 38.8 us per request with `sendfile` and `epoll` (PROFILE_B5b §2); user 11,014 instructions against 7,955.
- **Kernels:** K1 and K2 have only a smoke run (noise, not a measurement); no checks-off build exists (`results.txt`: "SKIPPED, no flag"). The PERF_STRATEGY gate "language-attributable cost above 1.5x on K1 to K3 ends the language case" is unscored.
- **Already landed from SQUEEZE_LANGUAGE:** 1.2 `var` parameters, 1.3 unzeroed growable `Bytes` (B4: allocations 31 to 6, zeroed 16.9 KB to 5.4 KB, Fetch cycles 185k to 28k), 1.4a slices (B5a: 110 KB request cycles -39 percent, cache misses -42 percent, 11 KB request "unchanged within 1 percent").

So the language has already taken most of what user space offered on the flagship rows; what remains is frames and hops (compiler), CRC (floor) and the kernel. The features below are ranked for what still moves: **the direct backends** (Cranelift has no inliner: 3 to 8x on call-heavy code, spike, non-final), **the ETL kernels** (K1, K2, K5: unmeasured) and **stated memory**. Nothing here beats the twin on H1; the PLAN_PERF_V1 §6 ceiling stands.

## 1. Ranking

Key: gain is per Produce request unless said; cost S under a week, M two to three, L more, for Haiku building and Sonnet validating.

| # | Feature | Removes (measured where cited) | Risk | Cost | In SQUEEZE_LANGUAGE | Verdict |
|---|---|---|---|---|---|---|
| 1 | `restrict`/`noalias` from R-VAR-4 (E0118) on every `var`, `unique` and `borrow` parameter | reloads of pointer and length in loops; 0 to 10 percent on K1/K2 (estimate); 0 on the broker (hot loops are in the runtime) | none new: the rule is already enforced, including inside the callee | S (emitter, one line per mode) | 1.2 "facts gained", D4 | **do in v1, first** |
| 2 | Context closed-world facts: exact callers, exact effects, pure functions, known `sealed` implementors, feeding the MIR inliner (C4) and devirtualization (C8) | call overhead inside parsing 3,338 and builders 607 on direct backends; R-CL from about 3x to at most 2x of R-C (SQUEEZE_COMPILER rank 3); on R-C about 0 | none; D1/D2 checks never deleted | S for the facts; C4 itself M | 1.10, 1.15 partly; new as a context rule | **do in v1, with A4/MIR-O1a** |
| 3 | Constant expressions: `const` over `const`, sizes for `[T; N]`, budgets (67.4) | a static total that cannot be derived (kernels finding 10); 0 instructions | none (evaluated at check time) | S | new | **do in v1, small lane** |
| 4 | Inline `[UInt8; N]` locals and `var` parameters | the Fetch plan header and K2 `emit` buffers; under 200 instructions (1.8); Produce 0 after B4 | none, bounds static | S | 1.8 (L12 deferred) | **do in v1 with 3 if K2 shows per-record allocations; else later** |
| 5 | Context-level memory statement: sum of handler budgets = RSS per connection; `unbudgeted` opt-out (53.3a) | nothing on CPU; peak RSS per connection 0.79 to 0.81 of the twin today (W) stays stated as buffers grow | a too-small budget is a run-time stop by design | S, 0 words | 1.9 (L13 "keep as policy") | **do in v1 as policy; the context is where the number is declared** |
| 6 | Timers, `recv_many`, group commit | H5 and `Fetch max_wait` parity; owner hop amortised over N pipelined requests (`call` 192 + channel 228 + `rt_run_task` 255, measured) | timer order must be a scheduler event | M (runtime R21, R36) | not a language item | **do in v1 as runtime and library; no new effect kind** |
| 7 | Lend across `call` (`var Slice` to the owner) | the B5a move dance: `Done` built and destructured, `msg = take_data(r)`, +864 B frame (parsing +118 measured) | cancellation during a lend; parked-lender property | M + Fable F2 | 1.4b (L7) | **later: after F2, and only if 1 and 2 leave the move visible** |
| 8 | Typed wire views `view_at[T]` and `put_at[T]` | `produce_body` 1,082 against the twin's 820 for the same fields; K2 16 `bytes_get_be` per record to two checks (estimate -30 to -50 percent) | endianness and padding in derive | M (derive) | 1.5 (L8) | **later: K2 measurement first** |
| 9 | Per-context arenas with `reset` | the remaining 5 allocations, 4 are frames: a compiler item (C2 pooled frames), not an arena; Fetch `do_plan` 9 allocations | use after reset (E0207) | M | 1.1 (L1 contested) | **later: B6 decision on post-A4 data, unchanged** |
| 10 | Capabilities as monomorphised parameters (Koka evidence passing) | 0 today; keeps a `Db`/`Clock` capability call direct inside a context (handler statically known) | none | S at P4 | 1.15 (L19) | **design constraint now, build at P4** |
| 11 | Behaviour-oriented owner access (Verona `when`): a body queued on the owner, no reply channel | the two hops and the reply channel per request (600 to 900 instructions, estimate) | ordering and cancellation of queued behaviours | L | new | **reject for v1; note for P2** |
| 12 | SoA `@layout(columnar)` | K1 only, parity with a hand loop | none | L | 1.12 | **reject for v1 (decision 10)** |
| 13 | Perceus/FBIP reuse of dead unique blocks | 0 to 2 percent (T8) | none | M | 1.14 | **reject** |
| 14 | New effect kinds for timers and backpressure | nothing: `Suspend` already covers waiting (R-EFF-1), backpressure is R-CHN-4 | widens the calculus | S words, no gain | new | **reject** |

## 2. The candidates, one paragraph each

**2.1 `restrict` from E0118 (rank 1).** R-VAR-4 already guarantees that a call which mutates a root has no other argument naming or borrowing that root, "also inside the callee", and R-SLC-2 freezes a root while a slice of it lives. That is C's `restrict` contract for `var` and `unique` parameters, and `const T* restrict` for borrows (two borrows of one root in one call are read-only, which `restrict` permits). The compiler may assume: no store through a `var` parameter aliases another parameter; a `borrow` pointer and length are loop-invariant. It removes the reloads and failed-alias paths gcc keeps in `push_copy`-style and decode loops; on LLVM later, `noalias` plus `readonly` (D4) for free. Gain: 0 on the broker (its hot loops are runtime C), 0 to 10 percent on K1/K2 (estimate; Rust's `&mut` gives the same, so parity). Soundness: none new; builtins are not emitted with `restrict`. Cost: an afternoon. Falsifier: K2 instructions unchanged within 1 percent on and off.

**2.2 Context closed-world facts (rank 2).** This is what 103.4 bought, and it is a compiler fact set, not syntax. Per context, `FnFacts` gains: the complete caller set of every non-exposed function (inlining, constant-argument specialisation, unused-parameter removal and dead-code deletion become safe without an interface file), the exact effect set of private functions (the `Suspend`-free set becomes exact, which `suspend_lower` needs to keep a function off the state-machine path), and the full implementor list of a `sealed trait` (76.2), so `dyn` inside the context is a `switch`. What it removes: on the C route nothing visible (the broker is one TU and gcc inlines it; prediction: within 1 percent), on R-CL and R-LL O0 the call-heavy deficit (spike 3 to 8x, non-final), and after P1 the registry dispatch (C8: within 3 percent of `match`). Honest: the value is that these facts stay *stable under incremental builds* (one C unit per context, one object, one interface) without whole-program LTO; the context does not create instructions to remove that the inliner would not find in a single-file program. Soundness: none; checks are MIR instructions and never deleted (D1/D2). Cost: small on top of A3; the passes are C4 and C8 as planned.

**2.3 Constant expressions and inline arrays (ranks 3, 4).** `const` over `const` with integer arithmetic (no loops, no `const fn` in v1), usable as a budget (67.4), as `[T; N]` length and as a kernel size. Removes the kernel finding that a static total cannot be derived, and gives `[UInt8; N]` locals (1.8) their lengths. `[UInt8; N]` as a stack value read through a `borrow Slice` removes a header, an allocation and a free per use; after B4 Produce has none left to remove, so the gain is K2 `emit` and the Fetch plan header, under 200 instructions. One small lane, only if the K2 measurement shows per-record allocations; otherwise after the preview.

**2.4 Context-level memory statement (rank 5).** 53.3a makes a budget the default for request handlers; the context is where to declare it once (`context Broker { budget per handler 64KiB }` or in the manifest) so "RSS per connection" is a number the compiler prints and `lang audit` checks before any run. No calculus words (the fact lives on the arena, E0206). Memory per connection is the one row where Caiman leads the twin (W: 0.79 to 0.81); this keeps it stated rather than observed. No CPU gain, no risk beyond the designed stop.

**2.5 Timers, `recv_many`, group commit (rank 6).** The only lever that touches H1's 85 percent system time is fewer syscalls per request, and the twin already sits at 3.01. What remains is batching under pipelining: one `read` per frame burst (B5b already carries the excess to the next turn), N appends per owner wake (`recv_many(rx, out: var Vec[Req], max, within)`), one `fdatasync` per window (R36, H5 parity). Language surface: a builtin; timers are `Suspend` (R-EFF-1) and R21's per-shard heap makes them scheduler events for the simulator. New effect kinds (rank 14) are rejected: the checker gains nothing to verify, and the calculus is at 8,573 of 9,000 words.

**2.6 Lend, views, arenas (ranks 7 to 9).** All three keep their PLAN_PERF_V1 slots. Lend: B5a's move of the request buffer to the owner and back costs +118 parsing instructions and +864 B of frame; lend removes the `Done` struct and the reassign, but it is the one item with new soundness surface (cancellation during a lend; Fable F2). Views: `produce_body` is 1,082 against the twin's 820 for the same fields, so the broker gain is at most about 260; K2 is where views pay (estimate -30 to -50 percent) and K2 has no full-size measurement. Arenas with `reset`: 4 of the 5 Produce allocations are frames that A4's pooled frames (C2) remove with no language change; the Fetch plan's 9 allocations are the honest remaining target, so the B6 decision stays.

**2.7 What other languages have that the plan misses.** *Zig:* `comptime` is rank 3 narrowed; the allocator parameter is R-REG-3. *Odin:* `#soa` rejected; its implicit `context` is Caiman's capability set. *Koka:* evidence passing is rank 10; Perceus rejected (uniqueness is static here). *Roc:* the platform/application split is the closed-world context by construction; lambda-set specialisation is the P6b closure design (71.3). *Vale:* reading an immutable region without checks maps onto `freeze` of a whole arena (1.7), deferred with it. *Verona:* behaviours scheduled on a region (`when (log) { ... }`) replace the request-and-reply-channel shape of the owner hop; rank 11, a P2 note, since it changes cancellation and ordering semantics. *Pony:* `iso`/`val`/`box` are `unique`/counted/`borrow`; `trn` is `freeze`. *Rust:* `zerocopy` is rank 8, `MaybeUninit` is done (1.3), `&mut` noalias is rank 1, const generics are rank 3. *Hylo:* `yield` projections are lend. The one missing shape is Verona's; the rest is designed or deliberately rejected.

## 3. What to measure first

1. **Local user/system split per Produce and per Fetch** (M0 item): confirms the 8 percent ceiling on H1 before any lane is spent on user space.
2. **K1 checks-on/off and K2 at full size** with B4's `var` helpers: instructions per row and per record, allocations per record. Decides ranks 4, 8 and the 1.5x gate. No checks-off flag exists yet.
3. **`restrict` on/off on K1, K2 and the broker** (rank 1): one build flag, instructions:u. Prediction: broker within 1 percent, K2 -0 to -10 percent (P 0.5).
4. **Frames per Produce after A4** (count and zeroed bytes): decides whether arenas (rank 9) have anything left.
5. **Cross-context call count** from lane 018's `--emit-contexts` on the broker and std: the inliner's target set. Prediction: R-C instructions do not move when the broker is split into contexts (P 0.7).

## 4. Order

1. Rank 1 (`restrict`), one lane after 018 merges; measurement 3 inside it.
2. Rank 5 (context budget statement) in lane 018's follow-up, no words.
3. Ranks 3 and 4 as one small lane, gated on measurement 2.
4. Rank 2 as the fact set of A3/A4 feeding MIR-O1a (B6), as planned.
5. Rank 6 at B5/B6 as scheduled.
6. Ranks 7, 8, 9 at their PLAN_PERF_V1 gates (F2, K2, post-A4 data).
7. Rank 10 at P4; rank 11 a P2 note; 12 to 14 rejected.


## 5. Honest summary

Language features already took what user space offered on the flagship rows (zeroing, allocations, copies); what is left there is frames and hops (compiler), CRC (floor) and the kernel (85 percent of H1). The bounded-context rule earns its performance keep as the unit that makes inlining, devirtualization, exact effects and a stated memory number *stable and incremental* on the direct backends; on C via gcc it will show nothing, and this file predicts that. The cheapest real gain is `restrict` from a rule the checker already enforces. Everything else is scheduled, gated on a kernel measurement that does not exist yet, or rejected for the word cap. Every kernel figure above is unverified until K1 and K2 run at full size.
