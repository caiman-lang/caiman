# Channel end counts: reference counts on channel ends with drop elaboration

Status: draft
Area: runtime
Covers: prototype/src/cgen.rs, prototype/src/interp.rs, prototype/src/mir_exec.rs, prototype/src/mir.rs, runtime/rt_chan.h, runtime/rt_sched.h, runtime/rt_task.h, runtime/rt_queue.h, runtime/rt_main.h

Source: lane 214 (design only, B-473), decision 116.214. Date: 2026-10-21, base main 64a9df04 (same code as 7ba50946). Lane 215 builds from this document after lane 134 has merged. Nothing under `prototype/`, `runtime/`, `broker/`, `tools/` or `docs/spec/` is changed by lane 214. Line numbers are those of the base and move; locate code by name.

## 1. The decision in short

1. Every value that holds a channel end is counted. A channel keeps two counts: `tx`, the holds that can send, and `rx`, the holds that can receive. A whole `Channel[T]` value is one hold of each kind; a `Sender[T]` is a `tx` hold; a `Receiver[T]` is an `rx` hold (R-CHN-3 kept as written). An owned parameter declared `Channel[T]` that its function only sends on (a **send-only parameter**, section 4.5) is weakened to a `tx` hold at its binding.
2. When both counts reach 0, nobody can name the channel: its buffer, its messages (decision 21.7 drop order) and its record are freed and its slot is reusable. This needs no semantics change and is how a channel that moves between riverflows is freed before exit.
3. When `rx` reaches 0 while `tx` is above 0, the channel becomes **receiverless** at the next of two decision points that every engine shares: a `Block` send without room on that channel, or the top of the next dispatch (section 4.1). One run-time rule changes, in all three engines: a `Block` send that finds no room on a receiverless channel does not wait; it drops the value exactly as `DropNewest` does (same trace line, returns `Ok(())`). A sender that was already blocked on it is woken and its send completes the same way. `Fail`, `DropNewest` and `DropOldest` keep today's behaviour (the free room first, then the policy; decision 103.63 F2).
4. The last sender end going away changes nothing observable: a receiver drains the buffer, then waits as today (deadlock report or `abandoned at exit`). R-CHN-5 (`Err(Closed)`) is mapped **later**, by a language lane that gives `recv` a `Result`; section 4.4.
5. The static `chan_local` proof stays as a fast path for element types that hold no channel end: it frees the ring and the messages when the creator finishes, as now, but the record stays until both counts are 0, so the tombstone table `rt_dead_info` and the shared sentinel `rt_dead_chan` go away.
6. No keyword, contextual word, warning code, error code or syntax is added (counters stay 30, 12, 14, 106 of 120). Lane 215 may add one sentence to R-CHN-4 (section 8.3, 21 words, to be offset to net zero).
7. Expected change to existing corpus output: none (section 9.2). The literal `hi_*` shape (a spammer `spam(c: Channel[Int])` that only sends) becomes flat: its parameter is send-only, so the channel is receiverless once its creator finishes, and the spammer finishes (section 4.5, T2).
8. This amends, for receiverless channels only, the `Block` part of decision 103.63 F2 ("Block waits for ever") and of 103.56 F2 (the dead sentinel "behaves like a permanently full channel with no receiver"), and the acceptance of the hi_* spammers as permanently blocked (103.63, lanes/done/029c-HANDOFF.md C5); a dead channel with `rx > 0` keeps 103.63 F2. It also amends 103.63 F3 and 103.56 F3 (a local channel's buffer dropped at its creator's finish) for element types that hold a channel end, and the time, not the FIFO order, of decision 21.7 (section 4.3).

## 2. Facts this design relies on (re-checked on the base)

- Verified: today's reclaim is the whole-program proof `chan_local` (prototype/src/cgen.rs:5652, comment 5644-5651), its flag is `RT_CHLOC_<n>_` (`#define` lines built in `assemble`, cgen.rs:5754-5758), emitted at the `rt_chan_new(` call (cgen.rs:4439). `rt_reclaim_chans` (runtime/rt_sched.h:290) frees a finishing riverflow's local channels unless a receiver waits, writes `rt_dead_info{room, policy, drop}` (runtime/rt_task.h:84) and points the slot at `rt_dead_chan` (rt_task.h:96); a later send goes through `rt_send_dead` (runtime/rt_chan.h:69).
- Verified: senders blocked on any freed channel are chained on the one list of the static `rt_dead_chan` (`rt_suspend_on` (runtime/rt_sched.h) calls `rt_wl_add(rt_chans[arg], 1, me)`). Nobody ever wakes that list today; `rt_wl_wake` (runtime/rt_queue.h) empties the whole list and enqueues only the waiters whose `wait_arg` equals `c->id`, which is -1 for `rt_dead_chan`; it would drop every waiter of another channel from it without waking one, so a design that wakes such senders needs one list per channel.
- Verified: the interpreter never frees a channel. `Value::Chan(usize)` (prototype/src/interp.rs:71) indexes the growing `chans` table (interp.rs:1021, pushed at 1600); `struct Chan { cap, buf, policy }` (interp.rs:917). The MIR executor is a child module that shares the scheduler, the channels and `Value` (prototype/src/mir_exec.rs:1-8).
- Verified: `let (tx, rx) = channel(..)` types `tx` as `Sender[T]` and `rx` as `unique Receiver[T]` (prototype/src/types.rs:2443-2450); `clone` of a `Channel` is a `Channel`, of a `Sender` a `Sender`, of a `Receiver` E1203 (types.rs `clone_end`); a whole `Channel[T]` may be given where `Sender[T]` or `Receiver[T]` is declared, shallowly (`coerce`, types.rs:1915-1937, "single-value model, RULE_FINDINGS finding 38"); a `Sender` given where a `Channel` is declared is E1401 (probe `scratch/pair_spawn.cm`, all three engines).
- Verified: at run time both ends are the same value. The interpreter's `Op::BindPair` pushes one value twice (interp.rs:1919-1924); cgen's `LetPair` copies one id into two places (cgen.rs:2459-2469); `clone()` of a channel is the same value in both (cgen.rs:3885-3890, interp.rs comment near 640).
- Verified by probe: cgen rejects an annotated end type: `cgen: unsupported: type `Sender` at line 2` (`scratch/hi_tx.cm`, `--run-c`; B-744). The interpreter and the MIR executor run it.
- Verified: `Op::Move` empties a binding only for a resource (`holds_serial`, interp.rs:1092 and 1936-1950); the MIR `read` of `Operand::Move` has the same rule (mir_exec.rs:175-190); MIR `StmtKind::Drop(l)` sets the local to `Unit` at scope end (mir_exec.rs:453); the AST executor truncates its environment at block end (`Op::PopEnv`, interp.rs:1978-1982).
- Verified: no engine runs `on_unwind` for a buffered message (prototype/NOT_IMPLEMENTED.md:243, decision 21.7 deferred); main's finish marks every unfinished riverflow `abandoned at exit` with no unwinding (interp.rs:2412-2431, runtime/rt_main.h:71-95).
- Verified by probe (release binary built at 7ba50946, `--run-c`, `CAIMAN_STATS=1`): the reviewer's `hi_*` short/spam shape recreated as `scratch/hi_ch_50.cm` and `hi_ch_400.cm` (a `short` riverflow makes a capacity-1 `Block` channel, spawns a detached `spam(c.clone())` that sends three values, yields and returns; main joins 50 or 400 `short`s) gives **live 157 and 1,207, chans_freed 50 and 400**, the numbers of lanes/done/029c-HANDOFF.md C5. The same shape with `spam(tx: Sender[Int])` and `let (tx, rx)` (`scratch/hi_tx.cm`) runs in the interpreter and the MIR executor with the same trace (spammers `abandoned at exit`) and is rejected by cgen.
- Verified (git ls-files, 2,948 tracked `.cm` files): 28 bind split ends with `let (tx, rx) = channel(..)` (22 generated `tests/arena_forms`, 2 `chn_3` programs, 3 `repros_035`, 1 rule test); every one sends and receives in the same block of the same riverflow while `rx` is live. Two name `Sender[`/`Receiver[` in a signature (`repros_035/r1_j02_cell_dyn_send.cm`, expect=parse; `testing/compile/rules/chn_3_fail_receiver_end_cloned.cm`, a compile failure). The broker uses whole `Channel[T]` values only (broker/broker.cm: `Req.reply: Channel[Reply]`, parameters `ch: Channel[Req]`, `rep: Channel[Reply]`; of these only `call`'s `ch` is send-only).
- Verified by probe (main's interpreter, `CAIMAN_TRACE=on`, 5 s timeout per program, sweep script in the lane's scratch directory, not committed): of the 242 tracked `.cm` files that contain `send(`, 4 have a send that blocks and never completes. `chan29c_dead_send_block.cm` (the sender waits until exit) and `chan29c_blocked_sender_at_free.cm` (cancelled while blocked) send on `r.reply`, a field of the server's local `r`, a `Both` hold; `examples/guide/10_channels_cancel.cm` and `examples/guide/21_idioms.cm` cancel a send-only `endless(out)` / `ticker(out)` while main still holds the whole channel (`feed`, `c`). So in all 4 a `Both` hold that is not a send-only parameter is live while the sender waits. Three benchmarks ran past the timeout and were read instead (bench/algos/tierD/pingpong.cm, threadring.cm, bench/kernels/k3/kernel.cm): their sends are completed by receives, and threadring's leftover riverflows wait on `recv`. Not swept (unverified): programs embedded in Rust tests, seeded runs and programs that need arguments; T13 is the guard.

## 3. What is counted and when a count moves

### 3.1 Ends and counts

An **end kind** is `Both` (a whole `Channel[T]`), `Tx` (`Sender[T]`) or `Rx` (`Receiver[T]`). A **hold** is one storage place that contains an end of channel `c`. `tx(c)` is the number of holds of kind `Both` or `Tx`; `rx(c)` the number of kind `Both` or `Rx`. Holds inside a value count once per end they contain, at any depth (struct and enum fields, `Option`, `Result`, `Vec` elements, nested channels' element values while buffered).

Counted storage, the same list in every engine:

- frame places: bindings and parameters until their block ends, `var` slots, temporaries until their statement ends (a statement that suspends keeps its temporaries, including the operands of the blocked operation);
- fields and payloads of any value in counted storage;
- buffered messages, until received, or until their channel is freed or becomes receiverless (then dropped FIFO, 21.7);
- spawn arguments, from the spawn until the callee's parameter binding ends (in the interpreter the `start` arguments of a riverflow that has not run yet);
- a riverflow's result, until it is joined or its record is freed (a detached riverflow at its finish; any other at the end of its handle's scope, lane 134 R3);
- values held by pending `on_unwind` calls of an unwinding riverflow.

Nothing else holds an end: trace text, the deadlock report and printed `<channel N>` text are not holds.

### 3.2 Count events

| Event | Count change | C (cgen and runtime) | Interpreter / MIR storage event |
|---|---|---|---|
| `channel(cap, P)` | new channel, `tx=1, rx=1` (one `Both` temporary) | `rt_chan_new` sets both | `Chan` pushed, `Value::Chan(c, Both)` on the stack / in the destination local |
| `let (tx, rx) = channel(..)` | the `Both` hold becomes one `Tx` and one `Rx` hold (no count changes) | `LetPair` stores the id in two places with kinds | `Op::BindPair` binds `Chan(c, Tx)` and `Chan(c, Rx)` |
| declared end type receives a whole channel (parameter, field, return, annotated `let`), or a send-only `Channel[T]` parameter is bound (section 4.5; for a spawned riverflow when it first runs) | `Both` to `Tx`: `rx - 1`; `Both` to `Rx`: `tx - 1` | `rt_end_weaken(id, kind)` at the declared-type site | `Op::Weaken(kind)` / MIR `Rvalue::Weaken` retags the value |
| `x.clone()` | `Both`: `tx + 1, rx + 1`; `Tx`: `tx + 1` (`Rx` is E1203) | retain into the clone's temporary | a copy lands in storage |
| copy of a counted hold (`Both`, `Tx`) into a store: `let`, assignment, field, constructor argument, `Some`/`Ok`/`Err`, pattern binding, block, `if`, `match` result, call or spawn argument, send payload | `+1` of each kind it holds | lane 120 plain rule: every store takes a count | the value is cloned into the new place; the old place keeps its copy |
| move of a `unique` holder (a `Receiver`, a `unique` struct or enum holding ends) | none: the hold moves | the source place's drop flag is cleared (lane 133 by-tag form) | the source slot is emptied (new: today only resources are, section 7.3) |
| drop at block or scope end, `?` exit, `break`, `continue`, `match` arm exit, statement end of a temporary | `-1` of each kind the dropped value holds, in reverse order of creation | owned-stack entries released on every exit path | `Op::PopEnv`, loop and `try` truncation, `Op::Pop`; MIR `Drop(l)` |
| overwrite (assignment, `SetPath`) | old value: `-1`; new value: `+1` (or a move) | release after the store | the old value leaves the slot |
| `send(c, v)` | the holds in `v` move into the buffer | payload copied into the ring (counted: retain, temporary released at statement end) | the value moves into `Chan.buf` |
| `recv(c)` / `try_recv(c)` | the holds move from the buffer into the result temporary | the popped bytes are the result | the value moves onto the stack |
| `return e` | the result's holds go to the caller's temporary | the frame's entries are released, the result keeps its count | frame discarded, result pushed |
| cancel unwind | the cancelled riverflow's holds are released when its frames are dropped | `fN_drop` releases the frame's entries | frames discarded at its finish after cancellation |
| a channel is freed or becomes receiverless with messages buffered | each buffered message's holds `-1`, FIFO | the element drop `cdropN` releases the ends inside | the channel's buffer stops being counted storage |
| riverflow record freed (detached finish, handle scope end, join) | the result's holds `-1` | a result drop pointer on `rt_task` | the result stops being counted storage |
| process exit | nothing observable | everything freed as today | nothing |

Monotonicity: once `rx(c)` is 0 it stays 0 (an `Rx` end cannot be cloned or made, and a `Both` end comes only from an existing `Both` hold). The same holds for `tx`. So "receiverless" and "freed" are one-way states.

## 4. Run-time semantics

### 4.1 The receiverless rule

This is the one rule for when a channel becomes receiverless; sections 6.2 (C), 7.1 and 7.2 (interpreter and MIR) implement it and add nothing to it. The state is permanent. `rx(c) = 0` alone changes nothing: a channel becomes receiverless only at one of two decision points, S and D, the same in every engine, and until then every send on it behaves as today (buffered if there is room, else the policy; a `Block` send without room meets point S).

- **Live counts.** `tx(c)` and `rx(c)` at a decision point are the counts C keeps at that moment: the holds in counted storage (section 3.1), where the buffer of a receiverless or freed channel is not counted storage. A channel is freed at the release that brings both of its counts to 0 (section 6.2), so its buffer stops counting at that release, and the releases this causes are applied at once, in the same way.
- **Making `c` receiverless** (the one step both points run): set the flag; record `room` = capacity minus the messages buffered; drop the buffered messages FIFO (their holds are released, section 3.2; such a release may free another channel at once, or bring another channel's `rx` to 0, which then waits for its own point S or for point D like any other); append `c`'s blocked senders to the ready queue in the order they blocked.
- **Point S, a would-block `Block` send.** A `Block` send on a channel `c` that is not receiverless and has no room reads the live `rx(c)`; if it is 0, `c`, and only `c`, is made receiverless there, and the send takes the receiverless path below; otherwise it waits as today. No other send reads a count, and point S never looks at another channel.
- **Point D, the top of dispatch.** At the top of the scheduler's dispatch (interp.rs:1153 `dispatch`, rt_sched.h:6 `rt_dispatch`), before the ready queue is popped, every channel that is neither freed nor receiverless and has live `rx` 0 is made receiverless, smallest channel number first, repeating until none is left (a buffer dropped by one may bring the `rx` of another to 0; that one is then taken in number order with the rest). Dispatch runs after the running riverflow's own state change: after it is queued by `yield`, blocked by a wait, or finished (frames dropped, joiners already woken by `wake_done` / `rt_wake_done`), so the woken senders are queued behind those.
- **The receiverless send path.** A send on a receiverless channel follows today's freed-channel rule (`rt_send_dead`, rt_chan.h:69): while `room > 0` the value is dropped silently and `Ok(())` returned; after that the policy decides, except that `Block` acts as `DropNewest`: the trace line `riverflow S drops the new value on full channel C` and `Ok(())`. `Fail` gives `riverflow S gets Err(Full) from full channel C` and `Err(Full)`; `DropOldest` gives `riverflow S drops the oldest value on full channel C` and `Ok(())`.
- A woken sender retries its send, which takes the receiverless path. In the seeded simulator (`dispatch_seeded`) and in `runnable`/`rt_runnable`, a sender waiting on a receiverless channel is runnable.
- Main's finish ends the program before any dispatch: nothing is processed, as today.

Worked case (row B1). `S1` is blocked on a full `Block` channel `Y`. In one slice riverflow `R` drops the last `rx` hold of `Y`, then sends on a full `Block` channel `Z` whose `rx` is above 0: point S reads `rx(Z)` only, so `R` blocks on `Z`; `Y` is not yet receiverless in either engine. At the next dispatch, point D makes `Y` receiverless and queues `S1`; `S1` runs, its retry drops (`drops the new value on full channel Y`, `Ok(())`). If `R`'s send is instead on `Y` itself, point S makes `Y` receiverless at that send: `S1` is queued at once, `R`'s send drops and `R` continues its slice.

Channel numbers in trace text stay the interpreter's creation order: if C reuses slots (section 6.3), each channel keeps a monotonic trace number, as lane 134 R2 does for riverflows.

### 4.2 Why the change is only for `Block`

A blocked `Block` sender on a channel nobody can drain is the only case in which today's semantics keep a riverflow alive for ever (lanes/done/029c-HANDOFF.md C5, three C-only attempts reverted). `Fail` and the drop policies never wait, and decision 103.56 fixed their freed-channel behaviour as "a permanently full channel with no receiver"; that stays. Dropping like `DropNewest` reuses an existing trace line and an existing result, so the change adds no value, word or code.

### 4.3 The fast path and the dead state

A channel the `chan_local` proof marks local (only its creator can receive) and whose element type holds no channel end is still emptied when its creator finishes: messages dropped FIFO, ring freed, `room` recorded, a `dead` flag set. Because the proof says nobody receives, a receive on a dead channel still fails loudly (`receive on a freed channel: internal error`, lane 029c F4). A dead channel with `rx > 0` (a non-receiving riverflow still holds a whole `Channel` in a place that is not a send-only parameter) keeps today's semantics, a `Block` send waits for ever, because `rx > 0` means a receive-capable end exists; this is unchanged from F2. If its `rx` later reaches 0, it becomes receiverless like any other channel. The record (with its own send wait list) is freed when both counts are 0. A local channel whose element type holds a channel end is not emptied at its creator's finish: dropping its buffer there would release holds at a time the interpreter, which has no `chan_local` proof, does not model, and the walk of section 7.1 would still count them (row D4). Its buffer is dropped when it is made receiverless or freed, as for any channel; this changes memory timing only, never output.

### 4.4 The last sender end, and R-CHN-5

`tx(c) = 0` changes nothing observable now: the receiver takes the buffered messages in order, then a `recv` waits (deadlock report when every unfinished riverflow is blocked, `abandoned at exit` otherwise), exactly as today. R-CHN-5 says `recv` returns `Err(Closed)` once drained after all senders close, but in the executable subset `recv` returns the element, not a `Result` (fact checked in the goal; no `Closed` in interp.rs), so mapping it now would change the type of every `recv` call. Mapping: **later**, by a language lane that gives `recv` (and `send`) the `Closed` error of R-CHN-5; the `tx` count this design adds is what that lane needs. The receiverless rule is the drop-without-close case of the receiving side; when that lane lands, a `Block` and `Fail` send on a receiverless channel would return `Err(Closed)` instead, which is a recorded future change (decision 116.214). R-CHN-3 and R-CHN-5 text is not edited.

### 4.5 Whole-channel holders and send-only parameters

A `Both` hold is a receive-capable end, with one exception that can never receive. An owned (not `borrow`) parameter `p` declared `Channel[T]` is **send-only** when every occurrence of `p` in its function's body, after name resolution, is the first argument of a `send(p, e)` call. Any other occurrence (`recv`, `try_recv`, `clone`, an argument of another call or spawn, a field or constructor argument, a send payload, a return, an assignment, a capture by a nested function or closure) makes `p` not send-only. A send-only parameter is weakened at its binding exactly as a declared `Sender[T]` parameter is (`Both` to `Tx`, `rx - 1`, section 3.2); for a spawned riverflow the binding is made when it first runs, so its start argument is a `Both` hold until then. The flag is computed once per function by the checker (prototype/src/types.rs) and stored with the function; the interpreter's `enter`, the MIR lowering's prologue and cgen's prologue read the same flag, so the engines cannot disagree. It adds no syntax and no word, and `p`'s type stays `Channel[T]` for callers and for the checker.

The rule is exact, not a heuristic: a send-only parameter can never receive and never hands its end to anything that could, so `rx(c) = 0` still means that no receive on `c` can ever happen, and the receiverless rule changes only a `Block` send that would otherwise wait for ever.

The literal `hi_*` spammer (`spam(c: Channel[Int])` given `c.clone()`, three sends) is send-only. Once its `short` finishes, `rx` is 0; its blocked send and its last send drop, it prints `spam done`, finishes, and its channel and riverflow are freed (T2, flat at n = 50 and 400). A whole channel held anywhere else (a local, a field such as the 029c `Req.reply`, a parameter used in any other way) stays receive-capable, and a sender blocked on it waits as today (T19, the control); declaring the end (`Sender[T]`) is the program-level fix there, and lane 215 makes it compile in C (B-744, B-745). Not chosen: the whole-program proof in the semantics (reviewer option (a) of lanes/done/029b-FABLE-IMPL-REVIEW.md F2: a distant `recv` elsewhere in the program would change what a send does here), and a wider inference across calls, fields or locals; the send-only flag reads only the function's own body.

## 5. The semantics table

The only table of observable behaviour. "Unchanged" means today's behaviour stays and cites where it is. Every row is one semantics in the three engines; there is no differing cell.

| Case | Interpreter (interp.rs) | MIR executor (mir_exec.rs) | C (cgen.rs, runtime/) | Trace text | Deadlock report | on_unwind |
|---|---|---|---|---|---|---|
| A1 last `rx` hold dropped, senders live, `Block` | changed: sends are buffered as today while there is room until the channel is made receiverless (section 4.1: point D of the next dispatch, or point S at the first send without room); after that the recorded room, then each send drops and returns `Ok(())` | same as interpreter (shared scheduler and builtins) | same: receiverless record, `room` then `DropNewest` path | `drops the new value on full channel C` per dropped send (existing text) | not reported for these sends (they never wait) | none for the dropped value; buffered values dropped without unwinding, unchanged (NOT_IMPLEMENTED.md:243) |
| A2 same, `Fail` | unchanged: room, then `Err(Full)` (interp.rs:1634-1637) | unchanged (shared) | unchanged: `rt_send_dead` default (rt_chan.h:69) | unchanged `gets Err(Full) from full channel C` | none | none |
| A3 same, `DropNewest` | unchanged (interp.rs:1622-1625) | unchanged | unchanged `rt_send_dead` | unchanged `drops the new value on full channel C` | none | none |
| A4 same, `DropOldest` | unchanged: oldest popped, new pushed (interp.rs:1626-1633) | unchanged | unchanged: dropped by `rt_send_dead` after the room | unchanged `drops the oldest value on full channel C` | none | none |
| B1 sender already blocked on a full `Block` channel when `rx` reaches 0 | changed: queued when the channel is made receiverless (section 4.1): at point D of the next dispatch, or earlier at point S if a `Block` send without room on that same channel comes first; a would-block send on another channel does not mark it (worked case, section 4.1); retry drops, `Ok(())` | same (the same functions, section 7.2) | same points: point D in `rt_dispatch`, point S in `rt_chan_send` (section 6.2); woken from the channel's own send list | earlier `blocks on send to channel C`; then `riverflow S runs` and `drops the new value on full channel C` | no longer reported for this sender; reported as today if others stay blocked | none for the dropped value |
| C1 last `tx` hold dropped, buffer empty | unchanged: `recv` waits (interp.rs:1641-1650) | unchanged | unchanged: `rt_chan_recv` suspends (rt_chan.h:162) | unchanged `blocks on recv from channel C` | unchanged: reported when every unfinished riverflow is blocked (interp.rs:1173, rt_sched.h:52-66) | unchanged |
| C2 last `tx` hold dropped, buffer non-empty | unchanged: the buffered messages are received FIFO, then as C1 | unchanged | unchanged | unchanged | unchanged | unchanged |
| D1 end sent inside a message | unchanged observable; the buffered message is a hold; freed by counts | unchanged | unchanged observable; freed when counts are 0 | unchanged | unchanged | unchanged |
| D2 end inside a `unique` struct (moved, sent, matched) | unchanged observable; a move empties the source (internal) | unchanged | unchanged observable; moves transfer the hold | unchanged | unchanged | unchanged |
| D3 end cloned into a spawned riverflow | unchanged observable while any `rx` hold lives; then A1 and B1 | unchanged | unchanged; the spawn argument is a hold | unchanged | unchanged | unchanged |
| D4 the only `rx` hold of channel `d` is in a buffered message of channel `c`, and `c` is made receiverless or freed | changed: the drop of `c`'s buffer brings `rx(d)` to 0 at once (a freed `c` at its last release; a receiverless `c` at its point S or D); `d` itself becomes receiverless at the first decision point that follows: point D of the same dispatch when `c` was made receiverless there (number order), else point D of the next dispatch, or earlier a point S on `d` (section 4.1) | same (the walk excludes the buffers of receiverless and freed channels, section 7.1) | same: `cdropN` releases the hold, `d` joins the pending set that point D processes; a point S on `d` reads its live `rx` | as A1 and B1 | as B1 | none |
| E1 riverflow cancelled while it holds an end | unchanged trace and unwinding (interp.rs `cancel` 1670; `finishes after cancellation`, interp.rs:2414-2418); its holds end at its finish, then A1 and B1 apply | unchanged | unchanged; `fN_drop` releases its holds | unchanged | unchanged | unchanged: the riverflow's resources unwind as today; no unwinding for channel ends |
| E2 a riverflow blocked on its own whole channel (holds `Both` in a place that is not a send-only parameter) | unchanged: `rx > 0`, waits for ever | unchanged | unchanged (dead state keeps `Block` waiting while `rx > 0`) | unchanged | unchanged (a self-deadlock is still reported) | unchanged |
| F1 exit with ends still live | unchanged: `abandoned at exit` for each unfinished riverflow (interp.rs:2420-2427) | unchanged | unchanged: rt_main.h:81-95, memory freed at exit | unchanged | unchanged | unchanged: none for abandoned riverflows |

## 6. Drop elaboration in cgen and the runtime

### 6.1 Elaboration points (each reuses or extends an existing mechanism)

- **E1 Bindings and temporaries.** A value whose type holds a channel end is a counted value under the lane 120 owned stack (`own_rc`, `reg_temp`, `flush_temps`, `release`, cgen.rs:1418-1445 and 172-215; decision 107.3): new entry prefixes `ch:<kinds>:<place>` (binding) and `cht:<kinds>:<place>` (temporary), released by `rt_end_release`. Unlike lane 120 entries, these are active in every program that has a channel, not only in programs with a recursive group (`flush_temps` returns early when `self.group` is empty today; that guard must let `cht:` entries through).
- **E2 Every exit path.** Return, `?`, `break`, `continue` and `match` arm exits already release `fx.owned` entries in reverse (cgen.rs around 4766-4906); the new entries ride the same path. Overwrite of a counted place releases the old value after the store, as lane 120 does.
- **E3 Cancelled frames.** `fN_drop` (`{c}_drop`, built from `o.drops` in `assemble`, cgen.rs:5938-5948; lane 010 frame drop) releases the frame's channel entries. The places come from `fx.all_owned`, as for Bytes.
- **E4 Aggregates.** A `unique` struct or enum that holds an end is moved whole and dropped by tag through the `dyn:` helper form of lane 129, which lane 133 extended to plain `unique` types holding Bytes (`gen_dyn_drop`, cgen.rs:5268-5305): extended to release ends. A counted aggregate (a non-unique struct with a `Sender` field) is released by a generated helper like the lane 120 `L` helpers.
- **E5 Messages.** The element drop `cdropN` (`gen_drop`, kind `X`, cgen.rs:5308; today only for element types owning Bytes, lane 029c F3) is generated for every element type holding an end and releases them; `rt_chan_new` keeps taking it.
- **E6 Spawn and results.** Spawn arguments are counted parameters of the target frame (lane 120: the caller gives a count, the callee releases it). The riverflow's result gets a drop pointer on `rt_task` set at the spawn, called when the record is freed: `rt_reclaim_all` for a detached riverflow (rt_sched.h:277), after a join, and at the scope-end `rt_detach` of lane 134 R3 (today emitted only for a spawn statement, cgen.rs:2535).
- **E7 Weakening.** `LetPair` (cgen.rs:2459) records the kinds of its two places; each declared-type site that receives a whole channel (parameter prologue, field store, return, annotated `let`) and the prologue of each send-only `Channel[T]` parameter (the checker's flag, section 4.5) emits `rt_end_weaken`. cgen learns the end types it now rejects (`Sender`, `Receiver` lower to the same `int` as `Channel`).
- **E8 The `chan_local` fast path stays,** demoted, and only for element types that hold no channel end (section 4.3; cgen emits `RT_CHLOC_<n>_ 0` for the others): `RT_CHLOC_<n>_` and `rt_reclaim_chans` keep freeing the ring and the messages of a local channel at the creator's finish, then set `dead` and `room` in the record instead of replacing it by `rt_dead_chan`. It saves memory where a non-receiving riverflow keeps a whole channel for a long time; the counts free the record.

### 6.2 Runtime changes (what lane 215 writes)

- `rt_chan` (rt_task.h:61) gains `int32_t tx, rx`, `uint8_t dead, rxgone`, `int64_t room`, a trace number, and keeps its send and receive wait lists; `rt_dead_info`, `rt_dead_tab`, `rt_dead_cap` and `rt_dead_chan` are removed. A blocked sender on a dead or receiverless channel waits on that channel's own list.
- `rt_end_retain(id, kinds)`, `rt_end_release(id, kinds)`, `rt_end_weaken(id, kind)`: plain integer updates (one scheduler thread per runtime; no atomics). A release that takes `rx` to 0 with `tx` above 0 pushes the channel on a pending set ordered by channel number; it does not make the channel receiverless (section 4.1). A release that takes both to 0 frees the channel at once (drop messages FIFO through `cdropN`, whose releases are applied in the same way, ring, record; the channel leaves the pending set) and returns the slot to a FIFO free list.
- `rt_chan_make_rxgone(c)` is the "making `c` receiverless" step of section 4.1 (flag, `room`, buffer dropped FIFO, its send wait list moved to the ready queue in order), and the only code that sets `rxgone`. On a channel already `dead` it keeps the `room` the fast path recorded (as decremented by later sends), which equals the interpreter's `cap - buf.len()` because nobody receives from a dead channel. Point D: `rt_dispatch` first pops the pending set, smallest number first, skipping a channel already receiverless, and calls it for each; channels pushed meanwhile join the set in number order. Point S: `rt_chan_send` takes the receiverless path when `rxgone` is set; a `Block` send without room on a channel without `rxgone` reads that channel's live `rx` and at 0 calls `rt_chan_make_rxgone` on it (and on no other channel) before taking that path; no other send reads `rx`. The `dead` flag replaces the `c == &rt_dead_chan` compare. `rt_runnable` treats `ST_WSEND` on a receiverless channel as runnable.
- `CAIMAN_STATS`: `chans_freed` keeps counting fast-path frees; a new key counts frees by counts (an additive change of the stats line; lane 209 owns the stats format).

### 6.3 The tombstone table and channel ids

The tombstone table (24 bytes per channel id ever created) is removed: the dead state lives in the record until no value names the channel. Because a slot is reused only when both counts are 0, no value can hold a stale channel id, so channel ids need no generation (unlike task handles, lane 134 R1). Trace numbers must stay the interpreter's creation order, so a reused slot gets a new trace number from a monotonic counter (the lane 134 R2 pattern). This also closes the channel half of B-474's id growth; lane 134 R5's note "non-local channel ids keep growing" is superseded by the counts.

## 7. How the interpreter and the MIR executor model the counts

### 7.1 Data

- `Value::Chan(usize)` becomes `Value::Chan(usize, End)` with `End` one of `Both`, `Tx`, `Rx` (four `Value::Chan` sites in interp.rs today, none in mir_exec.rs). Printing stays `<channel N>`. `enter` (and the MIR prologue) retags a send-only parameter's `Chan(c, Both)` to `Chan(c, Tx)` from the checker's flag.
- `struct Chan` gains `rxgone: bool`, `freed: bool` and `room: usize`. Its buffer is never cleared (the values are inert); once `rxgone` or `freed` is set the buffer is not counted storage.
- No count is stored. `fn end_counts(&mut self) -> Vec<(u32, u32)>` computes the live counts of section 4.1 for every channel by walking the counted storage of section 3.1: for each riverflow that is not done, every frame's `env` values and operand `stack` (which include the operands of a blocked builtin), its `start` arguments and its `unwinding` values; every message in every channel buffer whose channel is neither `rxgone` nor `freed`; and the `result` of a finished riverflow that is not joined while some `Value::Handle` of it is in counted storage (the lane 134 R3 rule; if 134 does not deliver R3, "until joined or exit", section 10). The walk descends `Record`, `Variant`, `Ok`, `Err`, `Vec` and `VarArg`. Then, while some channel that is not `freed` has both counts 0, it sets `freed` on it and walks again (C frees such a channel at its last release and its buffer's releases follow at once, section 6.2). It never sets `rxgone`: a channel with `rx` 0 and `tx` above 0 keeps its buffer counted until a decision point makes it receiverless, as in C, where it is only on the pending set. A cycle (a buffer that holds an end of its own channel) keeps its counts above 0 in both engines.
- `fn make_receiverless(&mut self, c)`: the "making `c` receiverless" step of section 4.1: set `rxgone`, `room = cap - buf.len()`, and queue `c`'s waiting senders in `wait_seq` order (the `wake_chan(c, false)` order). It is the only code that sets `rxgone`.
- `fn receiverless_fixpoint(&mut self) -> Vec<usize>` is point D: repeatedly compute `end_counts`, take the smallest channel that is neither `rxgone` nor `freed` and has `rx = 0`, and call `make_receiverless` on it (its buffer no longer counts), until none is left; return the order. It marks the same channels in the same order as C's pending set: a channel enters that set exactly when its `rx` reaches 0 with `tx` above 0, and both engines exclude the same buffers at each step.

### 7.2 Where it runs

The two decision points of section 4.1, and no others:

- Point S, at a `Block` send that finds no room (interp.rs `send`, 1603-1640) on a channel `c` without `rxgone`: compute `end_counts`; if `rx(c)` is 0, call `make_receiverless(c)` (on `c` only, never the fixpoint, so no other channel is marked here, as in C) and take the receiverless path; otherwise suspend as today. A send on a channel with `rxgone` takes the receiverless path without a walk.
- Point D, at the top of every `dispatch` while some channel is neither `rxgone` nor `freed`: run `receiverless_fixpoint`. It is not skipped when no sender waits: C processes its pending set at every dispatch, and a buffer it drops there can bring another channel's `rx` to 0 (row D4), which a later point S must read the same way in both engines.
- `runnable` and `dispatch_seeded`: `Waiting(Send(c))` with `c` receiverless is runnable.

The MIR executor uses the same functions: its frames are the same `Frame` (env indexed by `LocalId`, `stack`).

### 7.3 Storage lifetimes that must match C

The decision only asks whether a count is 0, so an extra copy changes it only when no true hold is left. Three such copies exist today and lane 215 removes them:

1. A move of a `unique` value leaves a copy in its binding (only resources are emptied: `Op::Move`, interp.rs:1936-1950; MIR `read`, mir_exec.rs:181-190). Both must empty the source when the value is `unique` (a `Receiver`, or a struct or enum of a `unique` type) and holds an end; the checker already forbids a use after such a move, so emptying is otherwise unobservable.
2. MIR temporaries are function-wide locals and are not dropped at statement end (only owned locals get `Drop`, mir.rs:86-88). The lowering must emit `Drop(t)` at the end of each source statement for every temporary it made for that statement.
3. MIR passes at O0 must not delete a local, copy or `clone()` that holds an end (a deleted unused `let keep = c.clone()` would end a hold early). Lane 215 lists the O0 passes and checks each against the count oracle (T12).

Borrowed parameters are copies in the interpreter but not holds in C; this never changes a decision, because a borrow implies a live owner hold.

### 7.4 The count oracle

With `CAIMAN_CHAN_COUNTS=1`, every engine prints one line at each dispatch, right after point D: `counts: c0 tx1 rx0 g, c1 tx2 rx1, ...` (`g` for receiverless), for the channels that are not freed. The C runtime prints its counters; the interpreter prints `end_counts` (computed at every dispatch in this mode). Equal lines across the AST executor, the MIR executor, MIR after O0 and C are the three-way test of the counts themselves, not only of their effect (T12). The line is debug output, off by default, and is not part of the trace.

## 8. Cost and ratchets

### 8.1 Run-time cost (estimates, judgement per DECISIONS 87.2 (e), not from the cost model; lane 215 registers model predictions in bench/primitives/predictions.json before it measures)

| Operation | Added instructions (estimate) |
|---|---|
| send, recv on the fast path | 0 to 2 (the `dead`/`rxgone` flag test replaces today's sentinel compare; the live `rx` test is only on the would-block path) |
| clone, or a store of a counted end | 3 to 6 per end (load the record, one or two increments) |
| drop of an end | 4 to 8 per end (load, decrement, zero test; the zero path is rare) |
| weaken | 3 to 5, once per declared-type site and per binding of a send-only parameter |
| dispatch | 2 (pending set empty test) |
| per broker request (Produce or Fetch) | 60 to 160: `ch` and `rep` pass through `handle`, `produce_body`/`fetch_body`, `call` as counted parameters (lane 120 plain rule: a count per call level) plus `rep.clone()` into `Req`, the owner's drop and one weaken of `call`'s send-only `ch`; 0.7 to 1.8 percent of Produce 8,729 Ir (lanes/done/029-HANDOFF.md Findings 1) |
| K1 to K4 | 0 to 1 percent (only K3 is known to use channels, decision 103.56) |
| interpreter | a walk of all live values at each dispatch while some channel is neither receiverless nor freed, and at each `Block` send without room; the interpreter is the reference engine, not a fast one |

Memory: a channel record (about 100 bytes, estimate) lives while any hold lives, where today a freed local channel left 24 bytes in the tombstone table; where a sender stays blocked on a channel with a live `Both` hold (T19) this is one more block per stuck sender. Everything else, the literal `hi_*` shape included (T2), frees earlier than today.

### 8.2 Ratchets

Error codes 106 of 120 (+0), warning codes 14 (+0), reserved keywords 30 (+0), contextual words 12 (+0; the list is over its cap and may not grow), no new syntax. `Sender[T]` and `Receiver[T]` already exist in the checker.

### 8.3 Spec sentence for lane 215 (optional, to offset to net zero)

Appended to R-CHN-4 in docs/spec/CORE_CALCULUS.md: "When no receiver end of a channel remains, a `Block` send does not wait: it drops the value as `DropNewest` does." Cost: 21 words (wc -w) against CORE_CALCULUS.md plus CONCEPTS.md 8,309 words of the 9,000 gate cap; lane 215 offsets them in the same commit. R-CHN-3 and R-CHN-5 are not edited.

## 9. Pre-registered tests for lane 215

### 9.1 Tests

Engines: AST (interpreter), MIR, MIR O0 (through prototype/tests/mir_diff.rs), C (prototype/tests/diff_c.rs; leak tests with `-O0 -fsanitize=address,undefined` and `ASAN_OPTIONS=detect_leaks=1`, plus `-O2`). "Live" is the `live=` field of `CAIMAN_STATS=1` at exit, as prototype/tests/frames29.rs `live()` reads it. Corpus programs go to prototype/tests/programs/; the leak and count tests to a new prototype/tests/leak_chan473.rs.

| Id | File | Engines | Pass threshold |
|---|---|---|---|
| T1 | `chan473_hi_tx_50.cm`, `chan473_hi_tx_400.cm`: the `hi_*` short/spam shape with `spam(tx: Sender[Int])`, `let (tx, rx) = channel(1, Block)`, three sends, n = 50 and 400 | AST, MIR, MIR O0, C | LeakSanitizer reports 0 leaks; live at exit equal within 4 between n = 50 and n = 400; stdout and trace equal in the four engines; stdout ends with one `spam done` per `short` (50 and 400) |
| T2 | `chan473_hi_ch_50.cm`, `chan473_hi_ch_400.cm`: the literal shape of lanes/done/029c-HANDOFF.md C5 (`spam(c: Channel[Int])` given `c.clone()`, capacity-1 `Block`, three sends; a send-only parameter, section 4.5), n = 50 and 400 | AST, MIR, MIR O0, C | LeakSanitizer reports 0 leaks; live at exit equal within 4 between n = 50 and n = 400 (main today: 157 and 1,207); stdout and trace equal in the four engines; stdout ends with one `spam done` per `short` (50 and 400); 0 lines `abandoned at exit` |
| T3 | `chan473_rx_gone_block.cm`: row A1, an owner riverflow makes split ends, gives `tx.clone()` to a detached pump that sends 3 values after a yield, and finishes | AST, MIR, MIR O0, C | stdout exactly as registered by lane 215 before the build (`pump done` printed); trace has 2 lines `drops the new value on full channel 0` (capacity 1, so 1 value takes the room); four engines equal |
| T4 | `chan473_rx_gone_policies.cm`: rows A2, A3, A4, one split-end channel per policy, capacity 1, 3 sends after the owner is gone (the `scratch/fail_split.cm` shape) | AST, MIR, MIR O0, C | stdout and trace byte-identical to the output of main's interpreter on the same file (for `Fail`: `Ok(())`, `Err(Full::Full)`, `Err(Full::Full)`, as the base prints today); four engines equal |
| T5 | `chan473_blocked_sender_woken.cm`: row B1, the `scratch/woken.cm` shape (owner makes split ends, detached spam blocks on its second send, owner finishes, main joins the owner and yields twice) | AST, MIR, MIR O0, C | stdout exactly `7`, `spam done`, `main done` in that order; 1 trace line `riverflow 2 drops the new value on full channel 0`; 0 lines `abandoned at exit`; four engines equal |
| T6 | `chan473_tx_gone_empty.cm`, `chan473_tx_gone_nonempty.cm`: rows C1, C2 (the receiver keeps `rx`, the sender's riverflow finishes; non-empty: 2 messages buffered) | AST, MIR, MIR O0, C | stdout, trace, exit status and the deadlock line byte-identical to main's interpreter; four engines equal |
| T7 | `chan473_end_in_message.cm`: rows D1 and D4 (the only `Rx` of channel 1 is buffered in channel 0; channel 0's receiver goes; a sender is blocked on channel 1) | AST, MIR, MIR O0, C | four engines equal; the blocked sender on channel 1 completes (its next `print` appears once); LeakSanitizer 0 leaks |
| T8 | `chan473_end_in_unique.cm`: row D2 (`unique type Req { reply: Sender[Int] }` and a `Receiver` moved through a `unique` struct and a `match`) | AST, MIR, MIR O0, C | four engines equal; LeakSanitizer 0 leaks; live at exit equal within 4 at n = 100 and n = 1,000 iterations |
| T9 | `chan473_moved_reply_100.cm`, `chan473_moved_reply_1000.cm`: B-473 itself, request/reply where each reply channel is created by one riverflow and received by another (non-local by `chan_local`) | C (leak), AST, MIR, MIR O0 (trace) | live at exit equal within 4 at n = 100 and n = 1,000; frees by counts at least n; LeakSanitizer 0 leaks; four engines equal |
| T10 | `chan473_cancel_holder.cm`: row E1 (a riverflow holding the only `Rx` and a resource is cancelled while blocked; a sender is blocked on that channel) | AST, MIR, MIR O0, C | four engines equal; the resource's `on_unwind` line appears exactly once; the blocked sender completes after `finishes after cancellation` |
| T11 | `chan473_self_block.cm` and `chan473_exit_live.cm`: rows E2 and F1 | AST, MIR, MIR O0, C | deadlock line and `abandoned at exit` lines byte-identical to main's interpreter; LeakSanitizer 0 leaks |
| T12 | count oracle (`CAIMAN_CHAN_COUNTS=1`) over every `chan473_*` and `chan29c_*` program | AST, MIR, MIR O0, C | 0 differing `counts:` lines between the four engines |
| T13 | the whole corpus through tests/mir_diff.rs and tests/diff_c.rs | AST, MIR, MIR O0, C | both pass; 0 existing corpus programs change stdout or trace against main (section 9.2) |
| T14 | tools/fuzz request/reply scenario (`CAIMAN_FUZZ_REQREP=0.3`, seeds 50000..51999, as lane 029c C4) | AST, MIR, MIR O0, C | 2,000 of 2,000 programs agree |
| T15 | prototype/tests/leak_broker.rs and the broker under ASan at 400 and 2,200 connections (lane 029c C5) | C | pass; live at exit within 4 between the two sizes |
| T16 | instructions:u of broker Produce and Fetch and K1 to K4, lane build against its base, laptop, minimum of 5 runs | C via gcc -O2 | within the reversal trigger of decision 116.214 (at most +2.0 percent on Produce and on Fetch, at most +1.0 percent on each of K1 to K4) |
| T17 | channel slot reuse: 100,000 channels moved between riverflows with at most 16 live at once (the shape of lane 134 C1) | C | channel table capacity at most 64 and equal at N = 1,000 and N = 100,000 |
| T18 | existing prototype/tests/frames29.rs, leak_f25.rs and the five `chan29c_*` programs | AST, MIR, MIR O0, C | pass with outputs byte-identical to main |
| T19 | `chan473_hi_keep_50.cm`, `chan473_hi_keep_400.cm`: the T2 shape where `spam` also does `let keep = c.clone();` before its sends (not send-only, section 4.5), the control | AST, MIR, MIR O0, C | trace byte-identical to main's interpreter trace (no `spam done`, spammers `abandoned at exit`); LeakSanitizer 0 leaks; live(400) minus live(50) at most 1,404 (4 blocks per stuck spammer plus 4; the literal shape on main today: 1,050) |
| T20 | `chan473_blocked_other_send.cm`, `chan473_blocked_same_send.cm`: the worked case of section 4.1 (`S1` blocked on full `Block` channel `Y`; in one slice `R` drops the last `rx` hold of `Y`, then makes a `Block` send without room on `Z` with `rx(Z)` above 0, or, in the second file, on `Y`) | AST, MIR, MIR O0, C | stdout, trace and `counts:` lines equal in the four engines; first file: `R`'s `blocks on send to channel Z` line precedes `S1`'s `drops the new value on full channel Y` line; second file: `R`'s own `drops the new value on full channel Y` line precedes `S1`'s |

### 9.2 Existing corpus programs expected to change

None. Evidence (section 2): the observable change needs a `Block` send that would wait for ever today, after the last `Rx` hold and the last `Both` hold outside a send-only parameter are gone. The 28 tracked programs with split ends send and receive in one block of one riverflow while `rx` is live; the two with end types in a signature do not run; the trace sweep of the 242 programs that contain `send(` finds 4 with a send that never completes, and each keeps a live `Both` hold that is not a send-only parameter (the server's `r` in the two `chan29c_*` programs, main's `feed` and `c` in the two guides); the broker's sends go to `ch`, which `owner` holds as a parameter it receives on, and to `r.reply`, a field whose channel the caller of `call` also holds as `rep` and receives on (both `Both` holds; read, not probed). If T13 finds a changed program, lane 215 stops and reports it (stop rule of lane 214's goal applied to 215).

## 10. Interaction with lane 134

Lane 134 (lanes/queue/134-riverflow-reclaim.md) merges first; lane 215 starts from main after that merge. Its goal names runtime/rt_chan.h, rt_sched.h, rt_queue.h, rt_main.h, rt_task.h and the `rt_detach(` emission in prototype/src/cgen.rs; lane 215 changes the same five runtime files and cgen.rs (plus interp.rs, mir_exec.rs, mir.rs, types.rs or the lowering for the end kinds, and tests).

| 134 decision | Assumed by 215 | If 134's handoff reverses or changes it |
|---|---|---|
| R1 generation ids, FIFO free list for task slots | not needed for channels (a slot is reused only at zero counts); the free-list code is reused for channel slots | none for semantics; 215 writes its own channel free list |
| R2 a monotonic trace number per riverflow | assumed as the pattern for channel trace numbers (section 6.3) | if 134 cannot keep trace numbers apart from slots, 215 keeps channel ids growing (no slot reuse) and drops T17; the tombstone table still goes |
| R3 a slot is reused only after its record is freed; `rt_detach` at handle scope end | assumed: a result's holds end when the record is freed (E6, section 7.1) | without scope-end detach, a non-detached riverflow's result holds its ends until join or exit; the interpreter rule becomes "until joined or exit" and T5, T8, T9 keep their thresholds (their results hold no ends) |
| R4 joiner list replaces the `rt_wake_done` scan | assumed only for order: joiners are woken before the dispatch that processes receiverless channels | none (the order holds with the scan too) |
| R5 local channel slots reused once no sender can exist; non-local ids keep growing | superseded for channels by counts: any slot with both counts 0 is reusable | if 134 already reuses local slots, 215 replaces that rule by the count rule and keeps 134's test |
| R6 no language change, no interpreter output change | applies to 134 only; 215 changes interpreter output only for receiverless channels, which no corpus program reaches | if 134 changes a corpus trace, 215 rebases its expectations on the merged corpus before T13 |

## 11. Alternatives (full record in decision 116.214)

- **A. Static ownership proof only (today, or a stronger `chan_local`).** 0 instructions per send, recv, clone or drop. No observable change. A channel that moves between riverflows stays until exit and a blocked spammer keeps its riverflow; a stronger proof stays whole-program and per type.
- **B. Counts on channel ends (chosen).** Costs in section 8.1. Observable change: rows A1, B1 and D4, reached only through split ends, declared end types or send-only parameters.
- **C. Exit-time free (no change).** 0 cost, no observable change, memory grows with every moved channel.
- **D. Tracing at dispatch in C as well.** No count traffic, but a walk of all live values at every dispatch while a sender waits: rejected on cost for the broker.
- **E. `Err(Closed)` now.** Matches R-CHN-5 for the receiver side, but changes the error type of `send` and every `match` on it, and leaves `recv` inconsistent; deferred to the R-CHN-5 lane.
- **F. Send-only parameter inference** (a `Channel` parameter only sent on counts as a `Sender`). Adopted in its narrow form (section 4.5: the function's own body, direct `send` operands only), which flattens the literal `hi_*` shape and is exact (such a hold can never receive). A wider form that follows the end through calls, fields or locals is not chosen: it needs an inference across function bodies.
- **G. Cancel the blocked sender** (lane 029c attempt 2). Unwinding inside a send surprises the program and runs `on_unwind` where nothing failed.
- **H. "Every `rx` holder is blocked sending on this channel" counts as receiverless.** Typing-free, but a riverflow blocked on its own full channel would stop deadlocking: it hides a real program bug (row E2).
- Interpreter model: stored counts kept by Rust `Rc` tokens inside `Value::Chan` were considered; rejected because every forgotten place of the interpreter (a finished riverflow's result, a cleared buffer) would silently keep a count, where the walk names its roots in one function.

Prior art (from memory, not checked in this lane, unverified): Rust's `std::sync::mpsc` and crossbeam return an error from `send` once every receiver is dropped; Go blocks a sender for ever when nobody receives (the goroutine leak this lane removes); Erlang drops a message sent to a dead process silently. The chosen rule is closest to Erlang for `Block` and keeps the Caiman policies for the rest.

## 12. Risks and open points

- The interpreter walk and the C counters can disagree on a lifetime this design did not list; T12 is the guard, and each disagreement is a lane 215 fix, not a new semantics.
- The lane 120 plain counting rule costs a count per call level for pass-through parameters (the broker passes `ch` and `rep` three levels down); the reversal trigger names the consume (last-use) analysis as the first remedy.
- Counted channel entries change the C of every program with a channel (lane 120 kept programs without a recursive group byte-identical); tests that compare emitted C text and prototype/tests/emit_scaling.rs must be rerun.
- The receiverless rule makes behaviour depend on the declared end type of a parameter (`Sender[T]` against `Channel[T]`); this is R-CHN-3's model; send-only `Channel[T]` parameters get it without a change, but whole channels held in locals, fields or other parameters do not benefit until they declare their ends. The send-only flag also makes behaviour depend on the parameter's uses in its own body: adding a `clone` or a `recv` of it turns a dropped send back into a wait for ever (T19 pins that boundary).
