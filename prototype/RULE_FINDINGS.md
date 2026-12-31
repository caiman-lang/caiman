# RULE_FINDINGS: type and ownership checker against docs/spec/CORE_CALCULUS.md

Status: current
Area: design
Covers: prototype/src/types.rs, prototype/src/checker.rs, docs/spec/CORE_CALCULUS.md

See docs/design/LANGUAGE_GAPS.md for the index of all five language-gap lists.

Scope: `src/types.rs` (run after the effect checker), `src/checker.rs` (name codes) and the parser
additions. Each finding names the rule id, what was unclear, contradictory or unimplementable, and
its status after round 14 (DECISIONS.md, "Architect decisions, round 14"). Status is one of:
**resolved** (calculus fixed and prototype follows it), **resolved in calculus, not implemented**
(the prototype does not cover it yet), **rejected** (round 14 rejected the finding), or **open**.

Round 17 (DECISIONS.md, "Architect decisions, round 17") changes the rules for field reads, destructuring, resource field close order, and declarations (findings 32 to 37 applied), and adds rules the subset can host (N3). Its tests are in `src/rule_tests.rs`, with the coverage table at the end of this file. Test count after round 17: 169.

Round 14 applied the calculus fixes. This revision makes the prototype follow them: E1401, E1402 and
E1403 codes, R-SND-2 sends, `impl Error`, fixed-width integers with constant propagation, spawn-only
indirection, and E0103 and E0104 at the calculus's sites. Round 15 (DECISIONS.md, "Architect decisions,
round 15") applies the nine findings 23 to 31 to the calculus; this revision follows them. Test count:
132 (`cargo test`).

## Rules implemented

| Rule | Code | Implementation | Test pair |
|---|---|---|---|
| R-OWN-2 | E0102 | `unique` moved by `let`, by-value call argument, `spawn`, `send`, `Ok`/`Err`, `return`; `print` and `borrow` parameters read without moving | `own_2_*` |
| R-OWN-3 | E0103 | borrow sent, returned, captured by `spawn`; spawning a function with any `borrow` parameter; reported at the escaping argument | `own_3_*` |
| R-OWN-4 | E0104 | `borrow[p] T` names a borrow parameter; returned value must derive from it; reported at the signature or the return | `own_4_*` |
| R-OWN-5 | E0105 | `borrow` as a type argument, including `Ok`/`Err` payloads (field form: rejected, see finding 20) | `own_5_*` |
| R-OWN-6 | E0106 | borrow or unique where owned is expected; unique sent where a counted element is expected; `own(x)` converts; unmarked parameters are `own` and never trigger it | `own_6_*`, `snd_2_*` |
| R-SND-1 | E0401 | `Cell[T]` (non-Send) sent or spawned | `snd_1_*` |
| R-SND-2 | E0402 | counted value sent into `Channel[unique T]`; counted sends into counted channels are legal | `snd_2_*` |
| R-RES-1 | E0501 | `Result` error type needs `impl Error for X { code, retryable, personal }`; missing or unknown impl fields are E0501 | `res_1_*` |
| R-RES-2 | E0502 | `?` in a non-Result function | `res_2_*` |
| R-RES-3 | E0503 | `?` with different error types (no `Convert` impls) | `res_3_*` |
| R-RES-4 | E0504 | `Result` expression statement, unused `let` of `Result` (`let _ =` included); `discard e;` accepted | `res_4_*` |
| R-RES-5 | E0505 | constant `+ - *` and unary `-` out of range for the resolved width (`Int`, `Int8`..`Int64`, `UInt8`..`UInt64`); constants from literals and immutable `let`s of the same function | `r5_*` |
| R-VAR-1 | E0111 | `var` holds a resource, channel, channel end, handle, unique (other than Bytes, round 27), borrow or Cell value; a var is never constant-folded; a var passed to `spawn` is copied | `var_1_*`, `rule_tests_var_1_*` |
| R-VAR-2 | E0112 | `x = e;` where `x` is not a var (E1401 for a type mismatch) | `var_2_*` |
| R-LOP-1 | E1404 | `while` condition not Bool, or body with a value | `lop_1_*` |
| R-LOP-2 | E1405 | `break` outside a `while`; a resource open at `break` is E0107 | `lop_2_*` |
| R-LOP-3 | E0114 | binding from before a `while` moved in its body | `lop_3_*` |
| R-MAT-1 | E1406 | pattern of another type than the scrutinee (unknown variant E1402, payload count E1403) | `mat_1_*` |
| R-MAT-2 | E1407 | a variant has no arm and there is no `_` | `mat_2_*` |
| R-MAT-3 | E0115, E0102, E0107, E0120 | match on a bare resource, unique, handle, channel or borrowed value (E0115); a `Result` holding unique payloads is matched by moving them (lane 038) | `mat_3_*`, `move_tests::*` |
| R-MAT-4 | E1408 | a variant matched twice, or an arm after `_` | `mat_4_*` |
| R-RVR-1 | E1101 | direct or mutual call cycle through a function whose effects include `Suspend`; `spawn` is not an edge | `rvr_1_*` |
| R-TYP-1 | E1401 | type mismatch, `?` on a non-Result value (was codeless) | `r14_1401_*`, `basic_types_*` |
| R-TYP-2 | E1402 | unresolved name, unknown function, unknown spawn target (was codeless; in `checker.rs`) | `unresolved_*` (checker.rs) |
| R-TYP-3 | E1403 | wrong argument count to a user function, a spawn, or a builtin (was codeless) | `r14_1403_*` |
| R-OWN-1 | E0101 | `x.a.b = v`: the variable and every field before the last must be `unique` (round 15) | `own_1_*` |
| R-OWN-7 | E0107 | resource: dropped unclosed (scope end, statement, `discard`, `return`, `?`, `try` exit, one `if` branch), used after close or move, `own(x)`, close of a type with a resource field; E0501 when the close error type has no `Error` impl | `own_7_*` |
| R-OWN-8 | tested | own_8_cycle_through_counted_fields_is_accepted | own_8_cycle_through_a_cell_is_rejected | round 19: counted types only; same-arena cells are not cycles (own_8_ok_same_arena_cycle_is_not_a_counted_cycle) |
| R-OWN-9 | tested | own_9_suspending_on_unwind_with_a_deadline_is_accepted | own_9_resource_type_without_on_unwind_is_rejected | on_unwind runs on cancellation (can_2_on_unwind_runs_...); round 19: a moved resource is not unwound by its sender (own_9_ok_moved_...) |
| R-OWN-10 | E0109 | counted type with a unique or resource field; a unique type with a resource field not declared `resource type` (round 15) | `own_10_*` |
| R-SND-3 | E0403 | struct, enum or Result with a `Cell` field sent or spawned | `snd_3_*` |
| R-RES-3 | E0503, E1401 | `?` with a conversion: `impl Convert[A, B] for A` with `fn convert(self): B` (missing method E0503; body checked against B; called at run time) | `res_3_*` |
| R-RES-2 | E0502 | `try { }` blocks: `?` inside exits the block at run time; a non-Result block is E1401; `return` inside exits the function (round 15) | `res_2_try_*`, `res_2_return_*` |

Each has a passing and a failing test (132 tests in total across both checkers). The failing examples
are the calculus fail examples where they parse; where they do not, the test states the substitution.

## Rules not implemented (before round 17; see the round 17 coverage table for the current state)

- R-OWN-9 (E0805): partly done (round 15). The clause and the deadline rule are checked; `on_unwind` never runs, since the runtime has no cancellation (finding 34).
- R-SND-4 to R-SND-8 (E0404 to E0408): need `unsafe impl`, `retry`, `Loggable`, `static`, `idempotent fn`.
- R-SND-3 `!Send` declaration: not parsed (the derivation itself is done).
- R-REG-*, R-TRT-*, R-VIS-*, R-CAN-*, R-TGT-*, R-DER-*: out of scope for this task (no syntax).
- R-RES-6 (E0506): no `match`, so enum payloads are never inspected.
- R-RVR-2 to R-RVR-4 (E1102 to E1104): no shards, no `blocking`.
- R-CHN-3 (receiver `unique`, no `clone`): no channel-end types.
- `Convert` conversion body: only presence is checked (finding 29).

## Findings

Each item is labelled with the rule id it concerns.

1. **R-OWN-6 vs the examples (contradiction).** *Resolved (14.1).* Section 0 and R-OWN-6 now say an unmarked parameter is `own`, and the examples write `unique File`. The prototype already treated unmarked parameters as owned; E0106 now fires only for `unique` or `borrow` where another mode is expected. Tests: `own_6_unmarked_parameter_*`, `own_6_unique_value_to_unmarked_*`.

2. **R-OWN-3 "stored in a let that outlives the call" (unclear).** *Resolved (14.3).* A borrow lives for the call and may be `let`-bound inside it; "stored" means put into a value, captured, sent, or returned. The prototype follows that. Containers do not exist in the subset, so "stored into a value" is not testable here (see NOT_IMPLEMENTED.md).

3. **R-OWN-3 fail example needs a container.** *Resolved (14.4).* The example is now `spawn use(b)`. Test `own_3_borrow_captured_by_spawn_is_rejected` uses that form, with E0103 on the argument.

4. **R-OWN-3 vs R-OWN-4 vs E0104 code choice (overlap).** *Resolved (14.5).* E0103 is reported at the escaping expression (the argument of `send` or `spawn`, or the returned expression). E0104 is reported at the signature, or at a return not derived from the named parameter. `own_4_*` and `own_3_*` tests cover both.

5. **R-OWN-2 "passing it moves it" vs borrow parameters (ambiguous).** *Resolved (14.6).* Passing to a `borrow` parameter, including `print`, does not move; `send` and `spawn` do. The fail example is `print(b)` after a move, and `own_2_use_after_move_is_rejected` uses that form.

6. **R-OWN-1 (E0101) has no testable fail example.** *Rejected (14.7).* The rule stays in the calculus, and the prototype does not implement it because there is no assignment in the subset. Reversal trigger: assignment is added.

7. **R-SND-2 vs R-OWN-1 (contradiction; E0402 not implemented).** *Resolved (14.2).* A send moves a `unique` value and shares a counted one; E0402 means a counted value sent where a `unique` element is expected. `Shared[T]` is dropped: the prototype has no `Shared` handling. Tests: `snd_2_*`.

8. **R-SND-1 scope (unclear).** *Resolved (14.8).* Every channel send and every spawn is a crossing. The prototype already applies E0401 to all of them.

9. **R-SND-1 example uses `Cell[Int]` without a definition.** *Resolved (14.9).* `Cell[T]` is never `Send`, stated in R-SND-1 and R-OWN-8. The prototype's `Cell[T]` is non-Send.

10. **R-RES-1 requires an `Error` trait with no declaration syntax.** *Resolved (calculus R-RES-1, 14.10); implemented.* The prototype parses `impl Error for X { code: "...", retryable: bool, personal: bool }` (a required field missing or unknown is E0501 at the impl). `Error` is no longer a stand-in: `String`, `Int` and named types count only when an impl exists (`Int` included). Tests: `res_1_*`, `parses_error_impl_with_its_fields`.

11. **R-RES-3 fail example depends on an `impl` the subset cannot write.** *Resolved (round 15): the `impl Convert[A, B] for A` form is parsed, and the conversion body is the `convert` method (finding 29); `?` between A and B is legal when it exists, else E0503.*

12. **R-RES-4 unused `let` of a Result (unspecified).** *Resolved (14.12).* An unused `let` of a `Result` is E0504, and `let _ =` gets no exemption. Test: `res_4_let_underscore_gets_no_exemption`.

13. **R-RES-5 example uses `UInt8`, which the calculus does not define.** *Resolved (14.13); implemented.* `Int` is 64-bit signed, and `Int8`..`Int64`, `UInt8`..`UInt64` are types with their own ranges. An integer literal has a type variable that takes the width the context requires, so `let k = 255; let x: UInt8 = k + 1` is typed `UInt8` and rejected by E0505. Constant propagation covers immutable `let`s of the same function only (the calculus's reversal trigger for cross-function propagation is not triggered). Tests: `r5_*`. Note: a literal out of range for its own width (`let x: UInt8 = 256`) is E0505 as well, and `-128` is checked as one literal.

14. **R-RES-2 `try` blocks (undefined syntax).** *Resolved (round 15): the `try` block form is implemented; `return` inside one exits the function (finding 30).* Checker: the block is a Result expression, `?` targets it, and a non-Result block is E1401. Interpreter: `?` unwinds the operand stack and environment to the block's end.

15. **R-RVR-1 "without indirection" (unclear).** *Resolved (14.15).* `spawn` is the only indirection; mutual recursion counts; `boxed` is removed; channel sends are not indirection. Test: `rvr_1_spawn_is_not_a_call_edge_for_mutual_recursion`.

16. **R-RVR-1 fail example uses field access (`n.next`).** *Resolved (14.16).* The examples now use `count(n - 1)`, which the prototype tests as the ok/fail pair.

17. **No code for ordinary type errors or name errors.** *Resolved (14.17 and this round).* R-TYP-1 is E1401 (mismatch, `?` on a non-Result), R-TYP-2 is E1402 (unresolved name, unknown function, spawn target), R-TYP-3 is E1403 (argument count). Still codeless, with no calculus rule: an unknown effect name in a `with` clause, and a built-in type given the wrong number of type arguments. Open; see NOT_IMPLEMENTED.md.

18. **R-OWN-6 `own(x)` semantics (unclear).** *Resolved (14.18).* `own` of a `borrow` takes a count (no data copy); `own` of a `unique` moves and yields a counted value. The prototype types both and does not model counts (no runtime counts exist), so the cost claim is unverified.

19. **Spawn of a borrow parameter (silent).** *Resolved (14.19).* Spawning a function with any borrow parameter is always E0103, at the argument, whatever the argument is. Tests: `own_3_spawning_a_borrow_parameter_*`.

20. **R-OWN-5 field form (no syntax).** *Rejected (14.20).* The calculus example uses the type-argument form. The prototype has no type declarations, so the field form is not parsed. Reversal trigger: type declarations are added.

21. **R-OWN-7 linearity (no operational definition).** *Resolved (round 15): implemented with findings 24 to 26.* `close` is a method taking `unique self`, and its `Result` falls under R-RES-4. A `resource type` value is unique; moves transfer the obligation to the receiver; drops, `return`, `?`, `try` exits and one-branch closes are E0107. Its close error type is declared (finding 25).

23. **R-OWN-8 cycle rule vs the brief's wording (ambiguous).** The calculus text rejects a type that reaches itself through a `Cell`, and its ok example (`Node { next: Option[Node] }`) has no `Cell` and is accepted. A task brief summarized the rule as rejecting a cycle "through immutable counted fields without indirection", which would reject that ok example. The prototype follows the calculus text. Suggested fix: state the rule in the calculus as "a cycle is rejected only if it passes through `Cell`; a counted cycle is safe because the values are immutable and counted". Status: resolved in round 15 (15.1). The calculus now gives the ok example (`List` with an `Option[List]` tail) and the fail example (`Cell`), and the prototype follows them. The check is per group of mutually referring types.
24. **R-OWN-9 has no subset form (vacuous).** The `on_unwind` syntax and deadline are not in the subset, and the runtime halts on error without running any close. So the "no close path and no on_unwind" rejection cannot trigger: the builtin `close` is always there. Suggested fix: say whether the checker must require `on_unwind` for resources whose close may suspend, and what the runtime does with an open resource on cancel (R-CAN-4 is not in the subset). Status: resolved in round 15 (15.2). `resource type` needs an `on_unwind(self)` clause (E0805 if missing); a suspending one needs `deadline N`. The deadline is a count of logical steps, and the runtime does not run `on_unwind`: finding 34.
25. **R-OWN-7 `close` signature (unspecified).** The calculus says `close` returns `Result` but does not say its error type. The prototype fixes it to `Result[IoError, Unit]`, which needs an `impl Error for IoError`. Suggested fix: the resource type declares its close error type, e.g. `resource struct File { fd: Int } closes IoError`, or `fn close(unique self): Result[E, Unit]` inside the type. Status: resolved in round 15 (15.3). `resource type File closes IoError`; `close` returns `Result[IoError, Unit]`; E0501 if the close error type has no `Error` impl.
26. **R-OWN-7 early exits (silent).** The calculus does not say whether `return` or `?` may leave while a resource is open. The prototype treats each such exit as a drop and reports E0107 at the exit. Suggested fix: the calculus should state this (drop at exit, or an error at exit, as here). Status: resolved in round 15 (15.4). `return`, `?` and a `try` exit with an open resource are E0107 at the exit, with a test per exit kind.
27. **R-OWN-5 and R-OWN-7 field modes (silent).** The calculus says borrows are not fields (R-OWN-5), but not whether a struct field may be `unique` or a resource. The prototype rejects both with a codeless error, because a counted value with an owned part would need its own drop rule. Suggested fix: decide in the calculus. A resource-holding struct needs to be `unique` too. Status: resolved in round 15 (15.5, R-OWN-10). A counted type has only counted fields (E0109). A unique type may hold unique fields; a unique type with a resource field must be declared `resource type` (E0109). The declaration syntax is finding 32.
28. **R-OWN-6 fresh literals (silent).** The calculus does not say whether a struct literal, which creates a new value, can be bound `unique` without `own(x)`. The prototype lets a literal be bound or passed as `unique` (it is fresh), and `own(x)` is still needed for an existing counted value. Suggested fix: the calculus should say a newly constructed value takes the mode of its binding. Status: resolved in round 15 (15.6). A struct literal takes the mode of its binding: `let p: unique Point = Point{..}` and a literal passed to a `unique` parameter are accepted; `let q = Point{..}` then `f(q)` is E0106. Tests: `own_6_literal_*`.
29. **R-RES-3 conversion (unspecified).** `impl Convert[A, B] for A { }` has an empty body, and the subset has no conversion function, so the prototype checks only that the impl exists and passes the error value unchanged at run time. Suggested fix: the calculus should name the conversion method (e.g. `fn convert(self): B`) and the empty body should then have a default. Status: resolved in round 15 (15.7). `fn convert(self): B` has a required body, which is checked against B (E1401); a missing method is E0503 at the impl; `?` calls it at run time. Its effects and mode are finding 35.
30. **R-RES-2 `return` inside `try` (unspecified).** The calculus says `?` exits the `try` block, not the function, but does not say what `return` does inside one. The prototype makes `return` exit the function, checked against the function's return type. Suggested fix: state it in the calculus (exit the function, or be rejected inside `try`). Status: resolved in round 15 (15.8). `return` exits the function, and `?` exits only the block. Test: `res_2_return_inside_try_*`.
31. **R-OWN-1 nested field assignment (silent).** The calculus does not say whether `x.a.b = v` is allowed when `x` is `unique` and `a` is a counted struct. The prototype rejects it with E0101, because a counted field is shared and mutating it would change every sharer. Suggested fix: the calculus should say, and whether a `unique` struct may own a `unique` field (see finding 27). Status: resolved in round 15 (15.9). `x.a.b = v` is allowed when `x` and each field before the last are `unique`; otherwise E0101. Open sub-point: finding 36.

32. **R-OWN-10 unique type declaration (silent).** The calculus says "a `unique` type" and writes `unique type Conn = { ... }`, but gives no rule for which types are unique or how a type is declared so. The subset has `struct` (counted), `unique type Name { ... }` and `resource type Name closes E { ... }`, with no `=` and no record form. Suggested fix: the calculus states the declaration form for unique types and the default for a plain `type`. Status: open.
33. **R-OWN-7 close of a type with a resource field (silent).** The calculus does not say whether `close` on a resource that holds another resource also closes that field. The prototype rejects the close (E0107 at the close), so the field cannot leak, but then such a type can only be moved, never closed. Suggested fix: the calculus says whether the outer close runs the field's close (and in what order), or that the type cannot hold a resource. Status: open.
34. **R-OWN-9 deadline and unwind (unspecified).** The calculus writes `deadline 1s`, but the subset has no duration literal, so `deadline N` counts logical steps. The runtime never runs `on_unwind` (no cancellation in the subset), so only the presence and the deadline rule are checked. Suggested fix: state the deadline unit and what the runtime does with open resources on cancel (R-CAN-4). Status: open.
35. **R-RES-3 `convert` effects and mode (unspecified).** The calculus gives `fn convert(self): E2` but not its mode or effects. The prototype takes `self` as an owned (counted) value and makes `convert` pure (`with` empty), since `?` calls it without a call site that could check effects. Suggested fix: state both in R-RES-3. Status: open.
36. **R-OWN-1 path rule (ambiguous).** "`x` and every field on the path are unique" can be read as including the assigned field. The prototype requires the variable and each intermediate field to be unique, and not the assigned field, as the single-level rule already did. Suggested fix: say so in R-OWN-1. Status: open.
37. **R-OWN-2 reading a unique field (silent).** The calculus does not say whether `let y = x.a` moves a `unique` field out of `x`. The prototype reads it as a borrow, so the field is not moved and cannot be passed to a `unique` parameter. Suggested fix: state that a field read never moves; the rule must say how a unique field is taken out, if it is at all. Status: open.

22. **Borrow aliasing with `let` (silent).** *Resolved (14.22).* `let x = b` makes `x` a borrow of the same source, and returns are checked through the alias. The prototype already did this.

38. **R-CHN-4 spelling of the channel constructor (silent).** The calculus gives `channel[Job](capacity: 64, on_full: Block)` and says the overflow policy has no default. The subset writes `channel(n, policy)`, with the policy as a name. Existing `channel(1)` uses became `channel(1, Block)`, and `channel(1, 2)` became `channel(1, Block, 2)` (E1403). Suggested fix: the calculus's section 0 states the positional spelling, so the prototype and calculus agree. Status: open (syntax only; no rule change). *Round 19 status: Rejected as a calculus change (19.3); the subset spelling `channel(n, policy)` stays.*
39. **R-SND-5 retry has nothing to retry (unspecified).** The calculus does not say what `retry(op)` does on failure (repeat while `Err`, up to a bound, with what backoff). The subset has no failure to inspect (no `match`), so `retry(f)` runs `f` once, after the Idempotent check. Suggested fix: state the retry loop and its bound in R-SND-5, so the subset can host a bounded loop once `match` exists. *Round 19 status: Deferred (19.4): the bound and backoff are library, not calculus; reversal trigger: `match` enters the subset.*
40. **R-CHN-3 channel ends (silent).** The calculus has one `channel()` call that yields both ends. The subset has one channel value, typed `Channel[T]`; it is accepted where `Sender[T]` or `Receiver[T]` is declared, and the mode of a `Receiver` is not checked on a channel value. Suggested fix: add the pair form `let (tx, rx) = channel(n, policy)` (R-CHN-3's wording needs two values), then the unique receiver is checked on the value that holds it. *Round 19 status: Resolved (19.5): `let (tx, rx) = channel(n, policy)` is parsed and checked (test `chn_3_ok_channel_pair_binds_both_ends`).*
41. **R-CHN-5 closed state (blocked by syntax).** The rule needs `match` on the result of `send` and `recv`, and both return Unit in the subset. Rule skipped. Suggested fix: decide whether `send` and `recv` always return a Result, then host R-CHN-5 with the `match` form. *Round 19 status: Partly resolved (19.6): `send` returns `Result[Full, Unit]`; `recv` still returns the element, so R-CHN-5 stays open until `match` exists.*
42. **R-CHN-4 `Fail` policy (unspecified).** The calculus does not say what a send does on a full channel with `Fail`: an error value, or a run-time failure. The prototype makes it a run-time failure that halts the run, like overflow (a bug path). Suggested fix: state it in R-CHN-4. *Round 19 status: Resolved (19.7): under `Fail`, `send` returns `Err(Full)` (test `chn_4_ok_fail_policy_returns_err_full_as_a_value`).*
43. **R-SCP-1 handle type (unspecified).** The calculus says `join` consumes a handle and returns the riverflow's Result, but does not name the handle type. The prototype types `spawn f()` as `Handle[R]`, where `R` is `f`'s result. A handle dropped without a join (a statement, or a tail `spawn`) is abandoned, as R-EFF-7 implies. Suggested fix: name the handle type in R-SCP-1 and state the abandonment. *Round 19 status: Resolved (19.8): `Handle[R]` is the handle type; an unjoined handle is abandoned (R-EFF-7).*
44. **R-CAN-1 join of a cancelled riverflow (unspecified).** The calculus says cancellation is not an error value, but does not say what `join` returns for a riverflow that was cancelled. The prototype halts the run with a run-time error. Suggested fix: decide whether joining a cancelled child cancels the joiner (structured), or is an error the joiner must handle. *Round 19 status: Rejected as a calculus change (19.9); the prototype's halt stays as a bug path until a cancel-by-handle form exists.*
45. **R-SCP-2 branches and ties (unspecified).** The calculus says `race` returns the first branch to finish but does not say how a tie is broken. The subset takes function names (no closures), and when two branches are done at the same check, the first in argument order wins (deterministic). Suggested fix: state the tie-break rule in R-SCP-2. *Round 19 status: Resolved (19.10): the first listed branch wins a tie (test `scp_2_ok_race_tie_goes_to_the_first_listed_branch`).*
46. **R-CAN-2 checkpoints (incomplete).** The calculus puts checks at function entry, on a slow path in every loop, and at each `Suspend` operation. The subset has no loops. A cancelled riverflow that is running (not suspended) is stopped at its next call (function entry) or when it resumes after a suspend. Suggested fix: name the resumption point explicitly in R-CAN-2 as a checkpoint, which the calculus implies. *Round 19 status: Rejected (19.11): resumption after a `Suspend` is already a checkpoint (R-CAN-2); prototype only.*
47. **R-OWN-9 unwinding a moved resource (silent; a known gap).** The run time does not track moves. A cancelled riverflow runs `on_unwind` for each resource value still in one of its frames, innermost first, once per resource (a hidden serial identifies it). A resource moved into a channel stays in the sender's frame, so a cancelled sender would unwind a value the receiver now owns. Suggested fix: the compiler marks moves from the checker's mode information, and unwinding skips moved bindings. Status: open (the subset's tests do not move a resource into a channel). *Round 19 status: Resolved in the prototype (19.12): moves are tracked at run time and a moved binding is skipped by unwinding (test `own_9_ok_moved_resource_is_not_unwound_by_its_sender`).*
48. **R-OWN-7 close of a type with resource fields (unspecified).** The calculus says a resource with resource fields closes them in its own `close` and `on_unwind`. The subset's `close()` is a builtin with no body, so the declared-order rule is checked in `on_unwind` (which must destructure and close each field), and the outer `close()` is allowed. Suggested fix: decide whether `close` is a user body (then the same check applies to it) or whether `on_unwind` is the only close. Reversal trigger: `close` bodies become necessary. *Round 19 status: Decided (19.13): the builtin `close` stays until a library resource type has a resource field.*
49. **R-OWN-11 destructuring a borrow (silent).** The calculus does not say whether `let T{a, ..} = b` may destructure a borrowed value. The subset reports E0106 (destructuring consumes its owner, and a borrow has none). Suggested fix: state it in R-OWN-11. *Round 19 status: Resolved (19.14): destructuring a borrow is E0106 (test `own_11_fail_destructuring_a_borrow_is_e0106`).*
50. **R-OWN-7 `..` over a resource field (silent).** The calculus does not say whether a destructuring with `..` may leave a resource field out. The subset reports E0107 at the destructuring (a field left open at exit, as R-OWN-7 requires). Suggested fix: state it in R-OWN-7 or R-OWN-11. *Round 19 status: Resolved (19.15): no change; R-OWN-7 already makes an open resource field E0107.*
51. **R-SND-6 Loggable derivation (unspecified).** The calculus names the marker `Loggable` but does not say which types have it. The subset derives it structurally, as R-SND-3 derives `Send`: scalars and structs whose fields are Loggable; a `Classified[T]` wrapper never is (lane 342: nor is a value that holds one, and `print`, `__unit` and `__bench` refuse it too). Suggested fix: state the default in R-SND-6 (or say that every type needs a claim). *Round 19 status: Resolved (19.16): `Loggable` is structural; the prototype already derives it that way (`snd_6_*`).*
52. **R-SND-7 static initialiser (unspecified).** The calculus gives `static LIMIT: Int = 100` but does not say what an initialiser may be. The subset accepts a literal only. Suggested fix: state whether a `static` may hold a constant expression. *Round 19 status: Resolved in the calculus (19.17): a constant expression; the prototype still accepts literals only (partly).*
53. **R-VIS-1 and R-VIS-6 need a second package (blocked by scope).** One file is one package in the subset, so the private-item and opaque-constructor checks have no second package to test from. Only R-VIS-2 (a `pub` signature may mention only `pub` types) is hosted. Suggested fix: add a `mod` block form to the extension test, so one file can hold two packages, or state that a file is a package. *Round 19 status: Deferred (19.18): the extension test covers R-VIS-1 and R-VIS-6; the subset has one package.*
54. **R-SND-8 builtins in an idempotent body (unclear).** The calculus says the body may call only Idempotent or pure functions. The subset allows builtins (`print`, `log`, `net_call`) and rejects only declared `Clock` or `Rand`, and calls to non-idempotent user functions. Suggested fix: say whether a builtin with an effect (`net_call` with Net) counts as pure, and whether `log` (a sink) is allowed. *Round 19 status: Resolved (19.19): `print` and `log` are Idempotent, `net_call` is not, so E0408 (test `snd_8_fail_idempotent_body_calls_net_call`).*
55. **R-SND-2 spawn capture of a counted value (record only).** Part of round 17 asked for the shared bit to be set when a counted value is captured by spawn, if the prototype has one. It does not: values have no counts at run time. The static rule (E0401, E0403) still applies to spawn captures. Recorded in NOT_IMPLEMENTED.md. Suggested fix: when a run-time model of counts exists, set the bit at the capture (docs/design/VALUE_LAYOUT.md L2). *Round 19 status: Deferred (19.20): reversal trigger, run-time counts (VALUE_LAYOUT L2).*
56. **Power cut at the end of a run (unclear).** BUILD_PLAN 1f needs a crash point chosen by the seed, but the brief does not say what a clean exit does with unsynced writes. The seeded simulator cuts power at the end of the run when the seed's crash point was not reached, so an unsynced write can be lost after `main` returns. Suggested fix: decide whether a clean exit flushes the disk, and say so in the calculus or the runtime spec. Status: open (N4 choice: the cut happens at the end). *Round 19 status: Resolved as a runtime spec (19.21): the simulator already loses unsynced writes at a clean exit.*
57. **Message delay and capacity (unspecified).** The spec says a send is visible after k ticks but not what a tick is, whether an in-flight message fills a bounded channel, or whether a later message may overtake an earlier one. The simulator takes a tick to be one scheduling decision or one disk operation, counts in-flight messages toward capacity, and keeps FIFO order. Suggested fix: fix the unit of time and the capacity rule in the runtime spec. *Round 19 status: Resolved as a runtime spec (19.22): a tick is a scheduling decision or a disk operation; in-flight messages count toward capacity; delivery is FIFO.*
58. **Disk write value type (unspecified).** The calculus does not say which values `disk_write` may take. The type checker accepts any type and applies no sendability or ownership rule (a resource value written to disk is not rejected). Suggested fix: decide whether disk writes are Loggable-like (plain data only) or sendable-like, and add a rule. *Round 19 status: Resolved (19.23): disk values must be plain data; resources, handles, channels and Raw are rejected (tests `f58_fail_disk_write_of_a_resource`, `der_7_*`).*
59. **R-SND-8 callee code (conflict).** The calculus table (E0408) gives a non-idempotent callee E0408, but round 19 item 8 asks for E0408 on `net_call`. The prototype reports builtins with E0408 and user callees with E0408. Suggested fix: pick one code for both. *Status: open.* (Resolved: 19.24, E0408.)
60. **Arena values have no run-time identity (unspecified).** `Value::Record` owns its fields, so an arena cycle (Order and OrderItem) is accepted by the checker but is a copy at run time, and the arena frees nothing at block exit (R-REG-1 says it does). Suggested fix: state the run-time layout of arena values (VALUE_LAYOUT L9) or accept the stand-in. *Status: decided, DECISIONS.md 21.2.*
61. **R-REG-5 mutation code (silent).** R-REG-5 says mutation of an in-arena field needs `Cell@a` but names no error code. The prototype reports a plain field write of an arena value as E0101 (R-OWN-1). Suggested fix: name the code in R-REG-5. *Status: decided, DECISIONS.md 21.3.*
62. **Raw aliasing (unclear).** R-DER-7 says Raw may be passed only to `decode`, but not whether `let r2 = raw` is a use. The prototype treats a `let` as no use and reports every other consumer (print, log, send, Ok, Err, spawn, disk_write, return, a call argument) as E1007. Suggested fix: state the rule in R-DER-7. *Status: decided, DECISIONS.md 21.4.*
63. **Source of Raw (unspecified).** R-DER-7 names `Raw[Bytes]` but not how untyped input enters a program. The prototype adds `raw_input(Str)` with no effect, as the boundary. Suggested fix: name the boundary (a builtin or a library source). *Status: decided, DECISIONS.md 21.5.*
64. **decode's typed value (partly checked).** R-DER-7 requires the decoded type's classified fields to be wrapper types; the prototype checks it only through a manifest list of field names (`classified_fields`, lane 342, DECISIONS 117.342): a struct field of a listed name must have type `Classified[...]`, and `decode` fills a `Classified[Int]` or `Classified[Str]` field. A package without the key has no registry. The wire format is a stand-in (`name=value;` pairs, Int, Bool and Str fields, no nesting). *Status: decided, DECISIONS.md 21.6; partly checked since lane 342.*
65. **Resource left in a channel at exit (silent).** A resource sent and never received stays in the channel buffer. No riverflow holds it, so no `on_unwind` runs, and R-OWN-7 linearity is not met at exit. Suggested fix: state whether channel buffers are unwound at scope end (R-EFF-7 and R-OWN-9). *Status: decided, DECISIONS.md 21.7.*
66. **`send` as a Result (ergonomics).** Because `send` returns a Result (19.6), every bare `send(...)` statement is E0504 under R-RES-4 and must be written `discard send(...)`. The examples and tests were rewritten. *Status: decided, DECISIONS.md 21.8.; reversal trigger: `match` enters the subset, so the Result can be matched.*
67. **Full and DecodeError are undeclared (silent).** R-CHN-4 writes `Err(Full)` and R-DER-7 writes `DecodeError`, but the calculus declares neither type. The prototype treats both as built-in Error types with no fields. Suggested fix: declare them in the calculus. *Status: decided, DECISIONS.md 21.9.*
68. **Allocation without every field (unspecified).** `Order.new_in(a)` leaves a `Cell` field unset, and the calculus does not say what an unset cell holds (the prototype stores Unit). A `new_in` with a missing non-Cell field is E1401; the calculus gives no code. *Status: decided, DECISIONS.md 21.10.*
69. **Borrowed resources (defect, fixed in round 19).** `borrow Conn` for a resource is `Borrow(Unique(Conn))`, since a resource is already unique (R-OWN-7). Field reads and the coercion to a borrow compared the inner `Unique` and rejected a correct program (`let x = b; x.fd` on a borrow parameter). The checker now strips it on both sides (test `own_2_ok_borrow_alias_leaves_the_borrowed_resource_in_place`). *Status: resolved in the prototype (round 19).*

## Coverage table (rounds 17 and 19)

Rule ids in docs/spec/CORE_CALCULUS.md: 80. A rule counts as tested only when its OK and FAIL tests both exist; the
script that checks the table is described in NOT_IMPLEMENTED.md, section "Coverage". Round 19 changed the rows of
R-REG-1..5, R-DER-7, R-OWN-8, R-OWN-9, R-OWN-11, R-SND-8, R-CHN-3, R-CHN-4 and R-SCP-2 (notes say how).
Round 17 changed R-CHN-4, R-OWN-7 and R-OWN-10 tests as noted in the rows and findings.

| Rule | Status | OK test | FAIL test | Note |
|---|---|---|---|---|
| R-BYT-9 | tested | bytes_9_ok_put_text_int_into_a_var | bytes_9_fail_put_text_int_into_a_let_buffer | E0113 (round 67 row, added round 70) |
| R-OPS-1 | tested | ops_1_ok_remainder_and_comparisons_on_one_integer_type | ops_1_fail_remainder_of_a_bool | E1401 |
| R-OPS-2 | tested | ops_2_ok_logical_operators_on_bool | ops_2_fail_logical_operator_on_an_integer | E1401 |
| R-OPS-3 | tested | ops_3_ok_bitwise_and_complement_on_one_type | ops_3_fail_bitwise_operands_of_two_widths | E1401 |
| R-OPS-4 | tested | ops_4_ok_shift_count_of_any_integer_type | ops_4_fail_shift_count_that_is_a_bool | E1401 |
| R-OPS-5 | tested | ops_5_ok_bit_operator_binds_tighter_than_comparison | ops_5_fail_comparisons_do_not_chain | parse error (no code); both engines: ops_1, ops_11 |
| R-OWN-1 | tested | own_1_assignment_through_unique_value_is_accepted | own_1_assignment_through_counted_value_is_rejected | E0101; field assignment only |
| R-OWN-2 | tested | own_2_unique_moved_then_used_in_let_is_accepted_when_not_reused | own_2_use_after_move_is_rejected |  |
| R-OWN-3 | tested | own_3_borrow_read_and_passed_to_borrow_parameter_is_accepted | own_3_borrow_sent_on_channel_is_rejected |  |
| R-OWN-4 | tested | own_4_return_naming_its_source_is_accepted | own_4_return_without_named_source_is_rejected |  |
| R-OWN-5 | tested | own_5_borrow_as_argument_of_owned_type_is_accepted | own_5_borrow_as_type_argument_is_rejected |  |
| R-OWN-6 | tested | own_6_explicit_own_converts_borrow_to_owned | own_6_implicit_borrow_to_owned_is_rejected |  |
| R-OWN-7 | tested | own_7_resource_closed_once_and_returned_is_accepted | own_7_unclosed_resource_parameter_is_rejected | round 17: field close order (rule_tests) |
| R-OWN-8 | tested | own_8_cycle_through_counted_fields_is_accepted | own_8_cycle_through_a_cell_is_rejected | round 19: counted types only; same-arena cells are not cycles (own_8_ok_same_arena_cycle_is_not_a_counted_cycle) |
| R-OWN-9 | tested | own_9_suspending_on_unwind_with_a_deadline_is_accepted | own_9_resource_type_without_on_unwind_is_rejected | on_unwind runs on cancellation (can_2_on_unwind_runs_...); round 19: a moved resource is not unwound by its sender (own_9_ok_moved_...) |
| R-OWN-10 | tested | own_10_unique_type_with_a_unique_field_is_accepted | own_10_counted_struct_with_a_unique_field_is_rejected | both E0109 cases in decl_tests |
| R-OWN-11 | tested | own_11_ok_destructuring_consumes_the_owner_and_takes_the_field | own_11_fail_unique_field_read_passed_to_unique_parameter | round 17; round 19: destructuring a borrow is E0106 (own_11_fail_destructuring_a_borrow_is_e0106) |
| R-REG-1 | tested | reg_1_ok_arena_value_used_inside_its_block | reg_1_fail_arena_not_in_scope | round 19; values are copies, no free at exit (finding 60) |
| R-REG-2 | tested | reg_2_ok_only_an_int_leaves_the_arena | reg_2_fail_arena_value_escapes_as_a_block_result | round 19; return, send, spawn, struct literal and Cell set also checked |
| R-REG-3 | tested | reg_3_ok_result_in_the_callers_arena | reg_3_fail_result_names_no_arena_parameter | round 19 |
| R-REG-4 | tested | reg_4_ok_inner_arena_refers_to_outer_value | reg_4_fail_outer_value_refers_to_inner_arena | round 19; holder fields and Cell sets |
| R-EFF-1 | tested | declared_effect_is_accepted | undeclared_suspend_in_private_fn_with_annotation_is_rejected | checker.rs tests |
| R-EFF-2 | not implemented | | | partial: E0301 covers the case; E0302 is never emitted |
| R-EFF-3 | not implemented | | | not implemented: no effect variables, no higher-order functions |
| R-EFF-4 | not implemented | | | not implemented: no capability declarations or handlers |
| R-EFF-5 | not implemented | | | not implemented: no handlers, no continuations |
| R-EFF-6 | not implemented | | | not implemented: no scope; spawn needs only Spawn |
| R-EFF-7 | not implemented | | | not implemented: no scope; handles are not scope-indexed |
| R-EFF-8 | not implemented | | | not implemented: no clock source type |
| R-EFF-9 | not implemented | | | not implemented: no Instant type |
| R-SND-1 | tested | snd_1_sending_an_owned_value_is_accepted | snd_1_sending_a_cell_on_a_channel_is_rejected |  |
| R-SND-2 | tested | snd_2_counted_value_into_counted_channel_is_accepted | snd_2_counted_value_sent_as_unique_is_rejected | shared bit not modelled (finding 55) |
| R-SND-3 | tested | snd_3_struct_with_a_plain_field_is_sent | snd_3_struct_with_a_cell_field_is_not_sent |  |
| R-SND-4 | skipped: trust levels and packages (AUTOMATED_DECISIONS Part A); one file has neither | | | |
| R-SND-5 | tested | snd_5_ok_retry_of_an_idempotent_operation_is_accepted | snd_5_fail_retry_of_a_non_idempotent_operation | retry runs once (finding 39) |
| R-SND-6 | tested | snd_6_ok_loggable_value_reaches_a_log_sink | snd_6_fail_classified_value_reaches_a_log_sink | structural Loggable (finding 51) |
| R-SND-7 | tested | snd_7_ok_immutable_static | snd_7_fail_mutable_static | literal statics (finding 52) |
| R-SND-8 | tested | snd_8_ok_idempotent_body_with_net | snd_8_fail_idempotent_body_declares_rand | finding 54; round 19: builtins carry markers, net_call is E0405 (snd_8_fail_idempotent_body_calls_net_call); see finding 59 |
| R-RES-1 | tested | res_1_error_type_that_is_an_error_is_accepted | res_1_error_type_without_an_impl_is_rejected |  |
| R-RES-2 | tested | res_2_question_mark_in_result_function_is_accepted | res_2_question_mark_in_int_function_is_rejected |  |
| R-RES-3 | tested | res_3_convert_impl_makes_question_mark_accepted | res_3_without_convert_impl_question_mark_is_rejected |  |
| R-RES-4 | tested | res_4_discard_is_accepted | res_4_unused_result_statement_is_rejected |  |
| R-RES-5 | tested | res_5_in_range_constant_arithmetic_is_accepted | res_5_constant_overflow_is_rejected |  |
| R-RES-6 | not implemented | | | not implemented: no `match`, enum payloads are never read |
| R-TRT-1 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-2 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-3 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-4 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-5 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-6 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-TRT-7 | not implemented | | | not implemented: no traits, impls only for Error and Convert |
| R-VIS-1 | skipped: needs a second package; one file is one package | | | |
| R-VIS-2 | tested | vis_2_ok_pub_signature_uses_pub_types | vis_2_fail_pub_signature_uses_a_private_type |  |
| R-VIS-3 | skipped: no manifest or imports | | | |
| R-VIS-4 | skipped: no packages, so no dependency graph | | | |
| R-VIS-5 | skipped: no `pub use` | | | |
| R-VIS-6 | skipped: needs a second package for the opaque-constructor check | | | |
| R-CAN-1 | tested | can_1_ok_cancelled_riverflow_is_a_signal_not_an_error_value | can_1_fail_cancelled_case_in_an_error_enum | finding 44 |
| R-CAN-2 | tested | can_2_ok_cancel_takes_effect_at_the_next_checkpoint | can_2_fail_nocancel_suppresses_checks | checkpoints (finding 46) |
| R-CAN-3 | skipped: no blocking foreign region in the subset | | | |
| R-CAN-4 | skipped: no cleanup or shield block; on_unwind is the cleanup form (R-OWN-9) | | | |
| R-TGT-1 | not implemented | | | not implemented: no target attribute |
| R-TGT-2 | not implemented | | | not implemented: no target attribute |
| R-REG-5 | tested | reg_5_ok_bidirectional_order_and_items_with_a_cell | reg_5_fail_resource_allocated_in_an_arena | round 19; plain field write is E0101 (reg_5_fail_plain_field_of_an_arena_value_is_not_mutated); set and get run (reg_5_ok_cell_set_then_get_at_run_time) |
| R-DER-1 | not implemented | | | not implemented: no derivation, no wire types |
| R-DER-2 | not implemented | | | not implemented: no derivation |
| R-DER-3 | not implemented | | | not implemented: no derivation |
| R-DER-4 | not implemented | | | not implemented: no wire types or schema versions |
| R-DER-5 | not implemented | | | not implemented: no attributes |
| R-DER-6 | not implemented | | | not implemented: no wire types or upcasts |
| R-DER-7 | tested | der_7_ok_raw_input_is_decoded_to_a_typed_value | der_7_fail_raw_used_other_than_by_decode | round 19; Raw used by log, send, a call argument, Ok, print (finding 62, 63) |
| R-META-1 | not implemented | | | not implemented: no attribute schemas |
| R-RVR-1 | tested | rvr_1_spawning_itself_is_accepted | rvr_1_direct_recursion_while_suspending_is_rejected |  |
| R-RVR-2 | not implemented | | | not implemented: one shard, no spawn_on |
| R-RVR-3 | not implemented | | | not implemented: no blocking region |
| R-RVR-4 | not implemented | | | not implemented: no blocking region |
| R-CHN-1 | tested | chn_1_ok_bounded_channel_with_capacity | chn_1_fail_channel_without_capacity |  |
| R-CHN-2 | tested | chn_2_ok_fifo_order_at_run_time | chn_2_fail_receive_selects_out_of_order | FIFO at run time |
| R-CHN-3 | tested | chn_3_ok_sender_clones_and_receiver_moves | chn_3_fail_receiver_end_cloned | single-value channel model (finding 40); round 19: pair form (chn_3_ok_channel_pair_binds_both_ends) |
| R-CHN-4 | tested | chn_4_ok_overflow_policy_drop_newest | chn_4_fail_overflow_policy_missing | spelling `channel(n, policy)` (finding 38); round 19: Fail gives Err(Full) (chn_4_ok_fail_policy_returns_err_full_as_a_value) |
| R-CHN-5 | skipped: the closed state needs `match` and Result-typed send and recv (finding 41) | | | |
| R-SCP-1 | tested | scp_1_ok_join_returns_the_riverflow_result | scp_1_fail_handle_joined_twice | finding 43 |
| R-SCP-2 | tested | scp_2_ok_race_takes_the_first_and_cancels_the_rest | scp_2_fail_race_branches_differ_in_type | function-name branches (finding 45); round 19: a tie goes to the first listed branch (scp_2_ok_race_tie_...) |
| R-SCP-3 | skipped: `all` returns a list, and the subset has no list type or literal | | | |
| R-SCP-4 | skipped: `timeout` takes a block and returns Timeout; no block arguments in the subset | | | |
| R-TYP-1 | tested | basic_types_infer_lets_calls_and_if_branches | r14_1401_return_type_mismatch |  |
| R-TYP-2 | tested | basic_types_infer_lets_calls_and_if_branches | unresolved_name_is_e1402 | checker.rs tests |
| R-TYP-3 | tested | basic_types_infer_lets_calls_and_if_branches | r14_1403_wrong_argument_count_to_user_function |  |
| R-BYT-1 | tested | a_shared_buffer_is_copied_before_it_changes | a_let_bound_buffer_cannot_be_changed_in_place | round 26; the ok side also runs in tests/programs/bytes_1 |
| R-BYT-2 | tested | crc32c_matches_the_standard_check_value | bytes_rules_reject_with_their_codes | round 26 |
| R-BYT-3 | tested | copy_takes_the_source_before_writing_and_checks_both_ranges | bytes_rules_reject_with_their_codes | round 26 |
| R-BYT-4 | tested | a_negative_or_huge_size_is_a_run_time_error | an_index_past_the_end_is_a_run_time_error | round 26; E1410 is run time |
| R-BYT-5 | tested | bytes_display_as_their_length | bytes_rules_reject_with_their_codes | round 26 |
| R-BYT-6 | skipped: the send ok case is tests/programs/bytes_9 (a diff program, not a unit test) | | | round 26 |
| R-IO-1 | tested | io_1_ok_file_open_with_disk_is_accepted | io_1_fail_file_open_without_disk_is_e0301 | round 27; runtime in tests/host_c.rs and host_tests |
| R-IO-2 | tested | io_2_ok_tcp_accept_with_net_and_suspend_is_accepted | io_2_fail_tcp_accept_without_suspend_is_e0301 | round 27; the wait is tests/host_c.rs (echo, nonblock) |
| R-IO-3 | tested | io_3_ok_file_closed_on_every_path_is_accepted | io_3_fail_file_not_closed_is_e0107 | round 27; E0116 for a declared host type is io_3_fail_declaring_a_host_type_is_e0116 |
| R-IO-4 | tested | io_4_ok_io_error_is_an_error_type | io_4_fail_declaring_io_error_is_e0116 | round 27 |
| R-IO-5 | tested | io_5_ok_read_at_into_a_unique_parameter_is_accepted | io_5_fail_read_at_into_a_let_buffer_is_e0113 | round 27 |
| R-IO-6 | tested | io_6_ok_arg_and_exit_are_accepted | io_6_fail_exit_with_a_string_is_e1401 | round 27 |
| R-IO-7 | tested | io_7_ok_idempotent_arg_is_accepted | io_7_fail_idempotent_file_size_is_e0408 | round 27 |

## Totals
Round 70 (DECISIONS.md 70.5, 70.9, 70.13): operator precedence is Rust's and comparisons do not chain (R-OPS-5); the error-code table moved to `docs/spec/ERROR_CODES.md`; `file_open_read` is read-only in both engines; a user function named like a builtin shadows it, with the lint note `shadows a built-in`. Unit tests 357, host tests 9, differential programs +2. Round 67 (DECISIONS.md 67.1 to 67.3, operators, `for`, conversions, file openers): findings 115 to 127 added. Operators, `for`/`continue`, `parse_int`, `int_str`, `bytes_put_text_int`, the file-opener split and the borrow help line are implemented in both engines. Unit tests 346 (9 new `interp::op_tests`, 23 new rule tests); integration: 8 host tests (1 new), 2 differential tests (17 new programs, 131 total, COVERED_MIN 130). Calculus at 9,441 words, over the cap (finding 123). The broker K and D pass with the rebuilt release binary. Round 107 (DECISIONS.md 46.3(a), arena memory budget): findings 107 to 114 added. Budget syntax, size model, overflow error, and bytes escape (R-REG-6 to R-REG-9, VALUE_LAYOUT L12). Fixed while testing: outer-var escape (110), name walker (111), leaked arena object (112). Open: cancellation frees no arena (113). Tests: 305 unit tests (12 new: rule tests reg_6 to reg_9, `interp::arena_budget_tests`), 2 differential tests (1 new: `arena_blocks_are_freed_at_block_exit`), differential programs 114 with 113 covered (7 new: `arena_budget_1` to `7`), COVERED_MIN 113. The broker K and D pass. The calculus and docs/spec/CONCEPTS.md are at 8995 words; the Bytes and host listings moved to docs/spec/STD_BUILTINS.md (DECISIONS 33.10).

Round 27 (DECISIONS.md 27.1 to 27.5 and 25.4): findings 96 to 106 added. Part A: a `var` may hold Bytes and the mutators take a var (27.1); the limit is 2^28 bytes in both engines, with a failed allocation a run-time error (27.3); `==` on whole Bytes is in R-BYT-2 (27.4). Part B: host file and socket builtins, `arg`, `exit`, and the built-in `IoError`, `File`, `Conn` and `Listener` (R-IO-1 to R-IO-7, docs/spec/CORE_CALCULUS.md 14d; E0116 is new). Unit tests: 286 (265 before this round's additions, plus 15 rule tests `io_*` and 6 interpreter tests in `interp::host_tests`). Integration: `tests/host_c.rs` (7 tests, C with the sanitizers; files under `scratch/host_c/`). Differential: two Bytes programs added (tests/programs/bytes_11, bytes_12); the C backend covers 106, `COVERED_MIN` 106. Twelve test programs and the unit tests that declared `File`, `Conn`, `Listener` or `IoError` were renamed (`Doc`, `Link`, `Hub`, `AppError`), since those names are now built in.

Round 26 (DECISIONS.md 25.3, Bytes): findings 88 to 95 added (88 to 95 open unless marked). Unit tests 264 (254 before, 10 new in `interp::bytes_tests`); differential programs 105 (tests/programs/bytes_1 to bytes_10); the C backend covers 104, `COVERED_MIN` 104. Rules R-BYT-1 to R-BYT-6 added to docs/spec/CORE_CALCULUS.md (14c). Changed behaviour: the builtin `raw_input` now types its payload as `Bytes` (no run-time change).

Round 19 (DECISIONS.md, "Architect decisions, round 19"): findings 38 to 58 have a status line (decisions 19.3 to 19.23). New findings 59 to 69 (11): 59 to 68 open, 69 resolved in the prototype. Tests after round 19: 212. Rule changes to old tests: `send` returns a Result, so statement sends became `discard send(...)` (examples/producer_consumer.cm, rule_tests.rs, types.rs tests); no test asserted a send result otherwise.

Round 17: findings 32 to 37 applied to the calculus and implemented (32 and 33 resolved; 34 to 37 remain open). New findings 38 to 55 (open unless marked). Rule changes to old tests: `channel(n)` became `channel(n, Block)` (five uses in tests and `examples/producer_consumer.cm`, R-CHN-4); the `channel(1, 2)` test became `channel(1, Block, 2)` (still E1403); `own_10_closing_a_resource_that_holds_a_resource_is_rejected` became two tests (R-OWN-7, round 17: accepted when `on_unwind` closes the fields in order, rejected otherwise). The 132 original tests otherwise pass unchanged.

Round 15 (earlier revision): findings 23 to 31 applied to the calculus and implemented, with the rule changes below. New rule R-OWN-10 (E0109) and R-OWN-9 (E0805) implemented in part. New findings 32 to 37 (six), all open.

- Rules implemented: see the table above. R-OWN-9 is partly implemented: `on_unwind` never runs (finding 34).
- Findings: 37. Resolved before round 15: 1-5, 7-10, 12, 13, 15-19, 22. Resolved in round 15: 11, 14, 21, 23-31. Rejected by the architect: 6, 20. Open: 32 to 37. Finding 17 is resolved for the three rule codes; its residual codeless cases are open in NOT_IMPLEMENTED.md.
- Rule changes to the old tests in round 15: the resource tests use `resource type File closes IoError { ... on_unwind(self) ... }` (the old `resource struct` form is gone); the `Convert` tests give the impl a `convert` method (R-RES-3); the cycle test with `Cell[Node]` is kept, and the calculus fail example `Cell[Option[Node]]` is added; the `Try` pattern in the parser test takes two fields.
69. **Struct display and equality followed the literal's field order (unspecified).** Found by the C backend. *Status: decided, DECISIONS.md 22.1.*
70. **Fixed-width integers are never narrowed by the interpreter (silent).** *Status: decided, DECISIONS.md 22.2; enforcement deferred.*
71. **Plain recursion depth (unspecified).** The C stack overflowed where the interpreter did not. *Status: decided, DECISIONS.md 22.3.*
72. **Memory freed at exit only in the C backend (stand-in).** *Status: decided, DECISIONS.md 22.4.*
73. **Resources, arenas, Cell, decode and the simulator have no C lowering (not done).** *Status: decided, DECISIONS.md 22.5.*

74. **Unset `Cell` read (silent).** The interpreter yielded Unit. *Status: decided, DECISIONS.md 24.1.*
75. **`decode` into fixed-width fields unchecked (inconsistent).** *Status: decided, DECISIONS.md 24.2.*
76. **Integer literals are i64 (limit).** *Status: decided, DECISIONS.md 24.3.*
77. **Self-containing struct through `@` in C (limit).** *Status: decided, DECISIONS.md 24.4.*
78. **`var` may hold only plain values (unspecified).** R-VAR names resources, channel ends and join handles. The prototype also forbids unique, borrow, Cell and `Channel` values in a `var` (E0111), since a moved var would need re-initialisation tracking. Suggested fix: decide per type; allowing unique values is possible because a unique non-resource value holds no resource. *Status: open (owner).*
79. **Match on a resource (not implemented).** A match on a resource would move it into the binding. The subset rejects a match on a resource, unique, handle or channel scrutinee (E0115). Suggested fix: state the move rule for `match` in R-MAT. *Status: open.*
80. **Loop bodies are checked once (conservative).** A binding from before a `while` that the body moves is E0114, even when the body then always breaks out, where the second iteration cannot happen. Suggested fix: state whether that case is allowed. *Status: open.*
81. **A diverging branch carried its moves past the `if` (defect, fixed in round 25).** `if c { discard r.close(); return x; }` marked `r` as closed after the `if`, so a later close of `r` was E0107. `break` in the same place hit it. The checker now keeps the moves of a branch only when that branch completes. Test: `own_7_ok_resource_closed_on_every_path_out_of_the_loop`; program `rule_tests_own_7_ok_resource_closed_before_break.cm`. *Status: fixed.*
82. **`break` is a statement only (syntax).** `=> break` in a match arm is a parse error; write `=> { break; }`. Making `break` an expression needs the interpreter to reset the operand stack, which it already does at the loop boundary, so this is a choice, not a limit. *Status: open.*
83. **Unreachable arms (unspecified).** The calculus says nothing about a variant matched twice or an arm after `_`. R-MAT-4 (E1408) rejects both, as a choice of this round. *Status: decided in round 25 by the architect's choice, owner to confirm.*
84. **Scalar scrutinee gives two errors (cosmetic).** `match 3 { Shape::Dot => ... }` reports E1401 (the integer literal unifies with the enum) and E1406. *Status: open, low priority.*
85. **Finding 66 reversal trigger fired.** `match` on Result is in the subset, so the Result of `send` can be matched. Per the instruction, bare `send(...)` statements stay E0504 and the decision reversal is for the owner. Test: `res_4_bare_send_statement_stays_e0504_with_match_available`. *Status: open (owner decides the reversal of 21.8).*
86. **C backend: `Sender` and `Receiver` parameter types (pre-existing).** Found while testing: `cgen: unsupported: type Sender`. The examples pass `Channel[T]`. *Status: open.*
87. **Deadline counts in loops (unverified).** The C backend ticks once per loop test and once per iteration, the interpreter once per operation. They are not matched op for op, and no test covers a deadline inside a loop. *Status: open, not checked.*
88. **Bytes mutation binding (conflicts with 26.1).** The brief allows in-place mutation of a `var` or a `unique` parameter, but 26.1 keeps unique values out of `var` (E0111). The prototype allows only a unique parameter (E0113): a `let` buffer and a `borrow` parameter are rejected. Suggested fix: the owner decides whether `var` may hold Bytes (the reversal trigger of 26.1). *Status: decided in round 26 (R-BYT-1); round 27 (27.1) lets a var hold Bytes, owner to confirm.*
89. **Bytes is not Loggable (choice).** R-SND-6 names `Raw`; a Bytes buffer can carry personal data, so `log` rejects it (E0406, R-BYT-5). *Status: decided in round 26.*
90. **Buffer size limit (unspecified).** The brief says a huge size is a run-time error. Both engines use 2^24 bytes (R-BYT-4). *Status: decided in round 26; round 27 (27.3) raised the number to 2^28; owner to confirm.*
91. **Run-time code in the error table (format).** E1410 is a run-time failure, not a checker rule, so its fail example is a run-time program. *Status: decided in round 26 (R-BYT-4).*
92. **Run-time message text (defect, fixed).** The trace prints the failure text, so the first draft (interpreter texts with the numbers, C texts without) diverged in the differential test. Both engines now print `bytes index out of range` and `bytes size out of range`. *Status: fixed in round 26.*
93. **Interpreter copy cost (limit, not measured).** A Bytes value is a shared pointer in the interpreter: reads clone the pointer, and a write copies the data only when it is shared. Cost per operation was not measured (no benchmarks this round). *Status: open.*
94. **`bytes_copy` with one binding (choice).** Rejected even when the two ranges do not overlap (E1409, R-BYT-3). *Status: decided in round 26.*
95. **Bytes equality (unspecified).** `bytes_eq` compares ranges. A `==` between two whole Bytes values is accepted by the checker and compares the contents in both engines (checked by hand, not in a test); the calculus does not state it. *Status: decided in round 27 (27.4, R-BYT-2); the test is `bytes_var_1` (differential).*
96. **Host I/O is real only in the C backend (decided, DECISIONS.md 25.4).** The interpreter keeps files in memory for the run; a socket call returns `Err(IoError::Failed)` and a trace line says `host I/O needs the C backend`. Files written by one C run are read by the next (restart test), but an interpreter run starts empty. *Status: decided in round 27.*
97. **`tcp_connect` was added to the brief (choice).** A client riverflow in the same program needs a connect, and the brief's socket list has none. It is `Net` and `Suspend`, and its two steps are kept in the riverflow. *Status: open, owner to confirm the builtin.*
98. **`IoError` has no detail (choice).** The brief makes it field-less, so the errno of a failed call is lost. A diagnostic would need a field or a separate error. *Status: open, owner decides.*
99. **Trace of host I/O (choice).** The C backend prints no line for a file or socket event and for the wake-up of a riverflow waiting on a descriptor, so its step numbers differ from the interpreter's on programs that use host I/O. The integration tests check the printed values, not the step lines. *Status: decided in round 27.*
100. **Wake-up order (unspecified).** When two descriptors are ready in one `poll(2)`, the riverflows run in task order; the kernel's readiness order is not used. Programs whose output depends on which connection is first are not deterministic. *Status: open.*
101. **No deadline on a socket wait (open).** A riverflow waiting for a peer that never sends waits forever, and the program hangs. The calculus has no deadline for host I/O. The tests run under `timeout 60`. *Status: open.*
102. **`match` cannot take a `Result` that holds a resource (idiom, R-MAT-3).** A file or socket operation is written with `?` in a helper that borrows the handle, and the owner closes it after the helper returns. An early `?` with a handle still open is E0107. *Status: resolved by lane 038: `match` and `is` move the payload of a `Result` that holds a resource, a Bytes or a unique record into the arm binding (the arm closes it); the helper idiom is no longer needed.*
103. **A private function without `with` is not effect-checked (pre-existing, R-EFF-1 and R-EFF-2).** The calculus example `fn peek(...) { recv(rx) }   // E0301` is accepted by the prototype, because private functions infer their effects. The host I/O example in R-IO-1 therefore declares `with Net`. *Status: open; the example and the prototype disagree.*
104. **Built-in names reserved (decided).** `File`, `Conn`, `Listener` and `IoError` are built in, so a program that declares one is E0116. Twelve test programs and their unit tests used these names; they were renamed to `Doc`, `Link`, `Hub` and `AppError`. *Status: decided in round 27, owner to confirm the names.*
105. **Bytes size limit and allocation (decided, 27.3).** The limit is 2^28 bytes. The interpreter reserves the buffer with `try_reserve_exact`, and the C runtime checks its `calloc`, so a failed allocation is a run-time error in both. Only the size check is tested: a buffer of exactly 2^28 bytes is not allocated in a unit test (256 MiB on a shared machine). *Status: decided in round 27; the boundary is unverified.*
106. **`var` of Bytes moves like the unique value it is (verified).** `let c = b;` empties the var `b`, so a later use of `b` is E0102. Mutating builtins take a var without moving it. The interpreter and the C backend agree on the differential programs bytes_11 and bytes_12. *Status: decided in round 27.*
107. **Arena budget syntax (decided, 46.3(a)).** `arena a budget N { }` takes an Int literal, a constant name, or a parenthesized constant expression; a bare name is read alone, so that `{` starts the block. A non-constant or negative budget is E0206. *Status: decided in round 107.*
108. **Arena size model (decided, VALUE_LAYOUT L12).** Charges: a 16-byte struct header, scalar widths, 16 plus length for a direct Str or Bytes field, 8 for a reference, enums and Result as 8 plus the largest payload with Str and Bytes at header size. Every allocation rounds up to 8. The C layout is not the model. *Status: decided in round 107; the table is a choice, not measured.*
109. **Unbudgeted arena (decided).** `arena a { }` stays allowed, with a `note:` lint line. The calculus has no code for it. *Status: decided in round 107 (owner to confirm that the cap is optional).*
110. **Bytes escape by assignment (found and fixed).** `outer = bytes_new_in(a, n)` into a `var` bound outside `a` was accepted; it is now E0202 (R-REG-2), as a struct stored in an outer var is. *Status: fixed in round 107.*
111. **Arena name in `bytes_new_in` (found and fixed).** An arena name that is out of scope was reported as E1402 by the name walker before types.rs could report E0201. The walker now skips the region argument, as it does for `new_in`. *Status: fixed in round 107.*
112. **Arena object leaked at a failed exit (found and fixed).** The C arena object was allocated with `calloc` outside the runtime's block list, so LeakSanitizer reported it after a run-time error. It is now a runtime block, freed at exit or by `rt_arena_free`. *Status: fixed in round 107.*
113. **Cancellation and arenas (open).** A riverflow cancelled inside an arena block does not reach the block's exit in the C backend, so its buffers stay until the process ends (read from cgen.rs; no test yet). R-REG-1 says every exit path frees them. Suggested fix: add the arena to the unwind path, as the resource `on_unwind` is. *Status: open.*
114. **Budget counts model bytes, not C bytes (open, by design).** The cap is a deterministic count, so a program's budget does not change with the C compiler. The count can differ from the real footprint. *Status: open; reversal if a measured footprint is off by more than 2 times.*
115. **Operator precedence (decided, 67.1).** C and Rust order: `* / %`, `+ -`, `<< >>`, `< <= > >=`, `== !=`, `&`, `^`, `|`, `&&`, `||`, all left-associative. `!`, `~` and `-` bind tightest. *Status: decided and implemented in round 67.*
116. **`%` overflow (decided, 67.1).** `MIN % -1` fails with `division by zero or overflow`, as `/` does, in the interpreter, in the C backend and in constant folding (the quotient is checked). *Status: decided in round 67.*
117. **Shifts (decided, 67.1).** A count below 0 or not below the width is a run-time error, `shift out of range`. `<<` wraps to the width with no trap; `>>` is arithmetic for signed and logical for unsigned. Shifts are not constant-folded. *Status: decided in round 67.*
118. **User `parse_int` (found and fixed).** The broker defines `fn parse_int(s: Str): Int`, which the new builtin of 67.1 shadowed, so the broker build failed. A program's own `parse_int` or `int_str` now replaces the builtin, in the checker, the effect checker, the idempotence check, the interpreter and the C backend. A user function with that name takes no builtin idempotence marker either, so an idempotent caller is checked against the user function. *Status: fixed in round 67; the owner may prefer a rename rule instead.*
119. **Rest pattern token (found and fixed).** Once `..` became one token (for `for`), the `Link{file, ..}` pattern of R-OWN-11 failed to parse. The rest pattern now reads `..` as one token. *Status: fixed in round 67.*
120. **`for` lowered to `while` (decided).** The loop index and bound are hidden `var`s named `for#idx<N>` and `for#hi<N>`; the index moves on before the body. `continue` is then a jump to the test, and no separate increment target is needed. *Status: decided in round 67; no calculus change needed (R-LOP-4 says the same thing).*
121. **`file_create` and `file_open_append` (decision needed).** The decision says both create. This round makes `file_create` empty an existing file and `file_open_append` keep it, which is the only split that gives the two names a meaning. *Status: open; owner to confirm, since `file_create` now discards data.*
122. **`parse_int("")` is `Short` (decision needed).** The rule gives `Short` for input that ends early; empty text is read as that. The alternative is `Format`. *Status: open; owner to confirm.*
123. **Calculus over the word cap (open).** After round 67, `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md | wc -w` is 9,441, over the 9,000 cap by 441. The builtin listings of 14c and 14d were already moved (33.10), and the rest that could move are checker rules, which must stay. The error-code table is 1,032 words of the total. Options: move the table to its own file (about 8,400 words left), raise the cap, or move the library contracts of sections 12 and 13. *Status: resolved in round 70 (DECISIONS.md 70.9): the table moved to `docs/spec/ERROR_CODES.md`; calculus and concepts are 8,548 words (9,441 before the table moved out; R-OPS-5 added about 120).*
124. **`file_open_read` opens read-write (open).** The name says read, but the file is opened read-write, so a write through the handle is not refused, and no rule forbids it. *Status: open; a read-only mode is the fix if the owner wants the name to hold.*
125. **The interpreter has no disk (known, open).** `file_open_read` of an existing host file fails in the interpreter, since its files start empty each run; the C backend reads the real file. Differential programs therefore use a missing path. *Status: open, as for finding 101 and the earlier file rules.*
126. **Right operand of `&&` and `||` moves (conservative).** The checker counts a move in the right operand as a move on every path, which may reject a valid program but cannot accept an invalid one. *Status: open; no test.*
127. **C conversions in the emitted code (note).** `~` on a narrow unsigned type and `>>` of a negative signed value rely on gcc's defined conversions and arithmetic shift, which C leaves implementation-defined but does not make undefined. UBSan reports none. *Status: noted; no change.*
