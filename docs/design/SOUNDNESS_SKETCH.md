# SOUNDNESS_SKETCH: the first two theorems (SKELETON)

Status: current
Area: design
Covers: prototype/src/types.rs, prototype/src/mutation_tests.rs

**Status: skeleton, not a proof.** Written by lane 004 (docs/design/COMPILER_ARCH.md section 4, "Soundness plan" item 3; DECISIONS 39.1, 41.7). It states what is to be proved, the core fragment, the rules involved and what is out of scope. The proof bodies, the full small-step semantics and the Rocq/Lean decision are future work. Each rule that the proof cannot cover becomes a mutation test (`prototype/src/mutation_tests.rs`) and, if the checker accepts a counterexample, a finding in `prototype/RULE_FINDINGS.md`.

## 0. Core fragment (what the theorems talk about)

Syntax: `let x = e`, calls with the three parameter modes (`own`, `unique`, `borrow`), `own(x)`, `if`, `while`, `break`, `spawn f(args)`, `send(ch, x)`, `recv(ch)`, `join(h)`, `close` of a resource, `discard`, `return`. Types: counted immutable values, `unique` values (including `Bytes`), resources (`resource type X closes E`), channel ends (`Sender[T]`, one `Receiver[T]`), join handles.
Out of the first sketch: arenas (R-REG-*), effect variables (R-EFF-3), the shared bit and atomic counts (R-SND-2 runtime half), `Cell[T]` (R-OWN-8), traits, closures, FFI.

Semantics (to be written in full): a small-step machine with a heap of unique objects and counted objects, a frame stack per riverflow, a channel store (bounded FIFO queues), and a cancellation signal delivered at cancellation points (R-CAN-1, R-CAN-2). `Reach(s, o)` means object `o` is held by a live binding, a field of a live unique object, a queued channel slot or a spawned frame in state `s`.

## 1. Theorem 1: uniqueness and no use after move

**Statement.** Let `P` be a program accepted by the checker and `s` any state reachable from the initial state of `P`.
(a) *Uniqueness.* Every unique object is reachable from exactly one holder: a live binding, a field of exactly one unique parent, or one channel slot.
(b) *No use after move.* No step reads or writes a binding that the last step on its path moved; every evaluated binding is live.
(c) *Borrow extent.* The referent of a `borrow` parameter is live and unmoved for the whole call, and no borrow is held by a value that outlives the call (stored, sent, captured, returned without a named source).

**Proof plan.** Preservation of a static invariant `Inv(Gamma, s)` relating the checker's per-point environment (live, moved, borrow sources `Srcs`, the branch-merge snapshot) to the heap, by induction over the step relation, plus progress for the access steps. Loops need the fixpoint reading of R-LOP-3 (a binding from before the loop is moved in the body only if it is a `var` assigned on every path from the move to the back-edge or a `continue`; lane 002 relaxed the earlier "nothing is moved" form); branches need the merge rule (moved on any branch means maybe-moved after).

**Rules involved.**
| Part | Rules | Codes |
|---|---|---|
| Unique has one owner, moves | R-OWN-1, R-OWN-2, R-OWN-6 (`own(x)` is the only mode change), R-OWN-11 (field read never moves) | E0101, E0102, E0106, E0110 |
| Borrows are second class | R-OWN-3, R-OWN-4, R-OWN-5 | E0103, E0104, E0105 |
| Loops and branches | R-LOP-2, R-LOP-3, R-VAR-1 (a `var` holds no unique except `Bytes`; see open point 2) | E0114, E0111 |
| Crossing riverflows | R-SND-1, R-SND-2 (a send moves a unique), R-CHN-3 (one receiver, `unique`), R-SCP-1 (a handle is joined once) | E0401, E0402, E1301 |
| Type structure | R-OWN-10 (plain types have counted fields only), R-MAT-3 (a Result with unique payloads is matched by moving them; no match on a bare unique or resource), R-TYP rules for mode agreement | E0115, E1401 |

**Known gaps to settle before proving.**
1. `Bytes` in a `var` (27.1) is a unique inside a mutable local: state the invariant for assignment `x = e` (the old value is dropped, the new one moved in).
2. `spawn` copies a `var` (R-VAR-1) but moves a unique: the capture rule has two cases and the mutation suite probes both.
3. Destructuring consumes the owner (R-OWN-11); a partial pattern with `..` must still account for the unmatched unique fields (R-OWN-7 close order).

## 2. Theorem 2: linear resource closure

**Statement.** For an accepted program `P` and every maximal execution from the initial state, each resource value created is consumed exactly once: by `close` (or a method taking `unique self` that ends in `close`), or by its `on_unwind` run shielded on cancellation or panic. Never zero times, never twice, on every path: normal return, `?` early return, `return`, `break`, panic, and cancellation of the owning riverflow.

**Proof plan.** Extend the heap with a `Closed` mark. Invariant: every resource reachable from a live holder is `Open`; every `Closed` resource is unreachable. Static side: the checker's exit-path analysis (every scope exit, early exit and `break` has all owned resources moved or closed) proves the normal-path half. The cancellation half needs the `on_unwind` obligation: running `on_unwind` consumes `self` exactly as `close` does (R-OWN-9), and the shield (R-CAN-4) means it is not itself cancelled. Termination clause: a riverflow that never terminates is excluded (the theorem is about terminating paths and cancelled ones).

**Rules involved.**
| Part | Rules | Codes |
|---|---|---|
| Linearity | R-OWN-7 (consumed exactly once; field close order), R-OWN-9 (`on_unwind` required), R-OWN-10 (a resource field makes the owner a resource) | E0107, E0805, E0109 |
| Exits | R-LOP-2 (`break` with an open resource), R-RES-2 (`?` is an exit), R-RES-4 (a `Result` from `close` must be used) | E0107, E0502, E0504 |
| Cancellation | R-CAN-1, R-CAN-2 (points where cancellation lands), R-CAN-4 (shielded cleanup; prototype form is `on_unwind`) | E0801 to E0804 |
| Handles and channels | R-SCP-1 (join once), R-CHN-5 (closing consumes an end), R-SCP-2 (race cancels and awaits the others) | E1301, E1205 |
| No escape | R-VAR-1 (no resource in a `var`), R-MAT-3 (a resource inside a Result moves into the arm and is closed there, E0107), R-SND-1/2 (send moves the resource) | E0111, E0115 |

**Known gaps to settle before proving.**
1. Codes are taken from `docs/spec/ERROR_CODES.md`; re-check the mapping when the proof is written.
2. `race` and `timeout` cancel branches: show each branch's resources are consumed by their `on_unwind` (R-SCP-3 and R-SCP-4 are not implemented in the prototype).
3. R-CAN-3 (blocking foreign call) is not implemented: out of scope until the FFI exists.
4. The runtime half (the C backend frees on exactly the recorded drop points) is not covered by this theorem; the MIR drop checker (docs/design/COMPILER_ARCH.md section 1) and the fuzzer property (c) in `tools/fuzz_checker.py` are the net for it.

## 3. Next (not done here)
Theorem 3 (effect honesty, subject reduction over R-EFF-1/2) as the warm-up; write the semantics in full; decide the proof medium; a Sonnet draft of ten to fifteen pages and one review. Every rule the draft cannot discharge goes to RULE_FINDINGS.md and to a new mutation test.

## 6. Lane 002 additions (rules to add to the fragment)

`var` parameters (R-VAR-3) are a call-scoped mutable borrow: the proof of 1(c) must cover them (never stored, returned, sent, captured, let-bound, passed as `unique` or spawned; E0103) and 1(a) needs R-VAR-4 (E0118): a call that mutates, grows or moves a root has no other argument naming it and no in-scope `let` borrowing from it, which is the no-aliasing premise for in-place mutation. Growable `Bytes` (R-BYT-1, R-BYT-10) keeps the `[len, cap)` never-read invariant, a run-time property outside these two theorems. Mutation tests for all of these are in `prototype/src/mutation_tests.rs` (cases R-VAR-3, R-VAR-3b, R-VAR-4, R-VAR-4b, R-LOP-3b, R-BYT-1b, R-BYT-10). Still a skeleton.
