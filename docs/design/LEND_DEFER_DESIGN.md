# Lend, slice_mut and scoped resources: one design each (lane 155)

Status: current
Area: design
Covers: docs/spec/CORE_CALCULUS.md, lanes/done/008-DESIGN.md, lanes/done/008-RULES.md, GRAMMAR.ebnf, prototype/src/parser.rs, prototype/src/types.rs

Date: 2026-10-21. Base: main 64a9df04 (prototype code identical to 7ba50946). Probes: the main release binary `caiman-proto` built at 7ba50946, on small programs under the lane's git-ignored `scratch/p155/`, 10 s timeouts. Docs only: nothing under prototype/, runtime/, std/, broker/ or tools/ changes, and no arena rule of lanes 111 and 112 is reopened. Decision: DECISIONS 116.155.

## 1. Answer in brief

| Id | Choice | Built in lane 156 |
|---|---|---|
| B-114 | Keep `Port`/`PortMut`/`Lease` (lane 008, with the F2 conditions L1 to L4) as the design of record, with one amendment: the lent slice is a positional argument of `call_lend`, not a `lend s` marker (the marker would be a contextual word the budget forbids). Build nothing. | no (parked with a trigger) |
| B-145 | Fix the sound minimal form as the design of record: `slice_mut(b, off, n)` only as an argument to a `var Slice` parameter or to an in-place write builtin. The form the research recommended (a `var Bytes` parameter) is unsound (section 5). Build nothing: no program in std/ or broker/ needs it. | no (parked with a trigger) |
| B-207 | A scoped resource block `with x = e { b }` that reuses the keyword `with` in statement position and closes `x` at every exit of `b`. +0 keywords, +0 contextual words. | yes |
| B-147 | Guard tests for every storing route (all closed on main, section 2) | yes, first |
| B-134 | Closed as stale: slice_23 to slice_26 exist as rule tests that use `slice` | no (closed here) |

## 2. Facts re-checked

Commands run in the worktree on 2026-10-21; `B` is the main release binary; programs are in `scratch/p155/` (git-ignored).

| Fact | Command | Result | Status |
|---|---|---|---|
| F-a `slice` exists | `B examples/guide/03_text_bytes.cm` | prints `slice 5 2` and `quick` | verified |
| F-a slice_23..26 use `slice` | `grep -c 'slice(' prototype/tests/testing/compile/rules/slice_2[3-6]_*.cm`; run each with `B` | 1 hit each; each reports E0118 as its `// expect:` line says | verified |
| F-b `slice_mut` absent | `grep -c slice_mut prototype/src/types.rs` | 0; `slice_mut(b, 2, 4)` is E1402 unknown function (probe m1) | verified |
| F-b no `defer`, no `lend` | `grep -n -w 'defer\|lend' prototype/src/parser.rs prototype/src/lexer.rs` | no hit; `let defer = 3;` compiles and prints 3 (probe d1) | verified |
| F-b ports and leases on paper only | `grep -rn 'call_lend\|PortMut\|lease_slice' prototype/src \| wc -l` | 0, 0, 0; rules R-LND-1, R-LND-2 only in lanes/done/008-RULES.md and the F2 revision | verified |
| F-c F2 on Port/Lease | lanes/done/008-FABLE-REVIEW.md line 53 (Q9) and line 55 (Q10) | Q9 "right shape, with L4"; Q10 rewording of R-LND-1 | verified |
| F-c R-SLC-2 defers `var Slice` | docs/spec/CORE_CALCULUS.md line 597 | "`var Slice` and `slice_mut` are deferred with `lend` (not in B5a)" | verified |
| F-d `closes`, `on_unwind` contextual | `cat tools/layers/contextual_words.txt` | 12 words, both present; R-OWN-7 line 58, R-OWN-9 line 62 | verified |
| F-d the B-207 case | probe fd: `let fl = file_open_read(p)?; let n = file_size(fl)?; discard fl.close(); Ok(n)` | E0107 "resource `fl` ... is not closed before this exit", help "call `fl.close()` before this exit, or move it" | verified |
| F-d also in `try` | probe t1: the same body inside `try { }` | E0107 | verified |
| F-e `struct H { v: Slice }` | probe e1 | E0105 | verified |
| F-e `struct H { v: borrow Bytes }` | probe e2 | E0105 ("`borrow` used as a type argument") | verified |
| F-e returning a slice of a local | probes e3, e3b, e3c | E0104 twice (unnamed source; block-local root). The research said "E0104 plus E0103": E0103 was not seen in these three forms | corrected |
| F-e slice straight to a `borrow Bytes` parameter | probe e4 | accepted, prints 2 | verified |
| F-e no closures | LANGUAGE_GUIDE.md line 23; probe fv: `fn apply(f: fn(Int): Int, x: Int)` | parse error "expected type name, found `fn`" (no function-typed parameter either) | verified |
| F-e storing routes closed (B-147) | probes s1u, s2, s3, s2u, s4, s5, s6, s7 | struct literal of a `unique type` E0106; enum payload E0106; `Result` payload E0105; `Option` payload E0105; `send` E0103; `own(slice(..))` E0106; field assignment E0106; `var` reassignment E0106 | verified |
| F-f `try { }` exists | LANGUAGE_GUIDE.md section 6 line 427; parser.rs:1861 | present | verified |
| F-f `with` is reserved, used for effect lists only | parser.rs:447 (KEYWORDS), :679, :1233; probe d2 `let with = 3` | parse error; `with` statement today: "expected an expression, found `with`" (probe w1), so the statement position is free | verified |
| F-f counts | `python3 tools/complexity_ratchet.py` | keywords 30 (cap 35), contextual 12 (cap 10, debt recorded), productions 127, error codes 106 (cap 120) | verified |
| F-f calculus plus concepts | `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md \| wc -w` | 8309 (7035 + 1274) | verified |
| F-f planned grammar lists `defer` | GRAMMAR.ebnf (root, not docs/spec) lines 64 to 68 | `defer` and `with` both in `Keyword`; 103.32 says that list is over budget | verified |
| A `var Bytes` callee may grow | probe g1: `fn grow(s: var Bytes) { bytes_push_be(s, 1, 9); }` called three times on `bytes_with_cap(2)` | accepted, prints 3 (R-VAR-3: "may mutate, grow") | verified |
| `var Slice` parameter today | probe m2: `fn fill(s: var Slice)` | E0111 and E0113 | verified |
| Lane 011 removed the Produce copy lend aimed at | lanes/done/011-HANDOFF.md, numbers section | user copy 11,030 B to 33 B by a move | from the handoff, not re-measured |

## 3. Budget

| Count | Base (64a9df04) | After lane 155 | After lane 156 (projected) |
|---|---|---|---|
| Reserved keywords | 30 | 30 | 30 (`with` gets a second position, no new word) |
| Contextual words | 12 | 12 | 12 |
| Error codes | 106 | 106 | 106 (reused: E1401, E1402, E0502, E0503, E0107, E0103, E0104, E0105, E0106) |
| Grammar productions | 127 | 127 | 128 (`WithBlock`, named in 116.155 as the budget line it spends) |
| Calculus plus concepts words | 8309 | 8309 (this lane edits neither file) | about 8,368: + the R-OWN-12 block (83) and 2 CONCEPTS words, minus the 26 words of offsets (section 8) |

D4 proof for +1 keyword: not needed; the chosen `with` block is +0.

## 4. B-114: ports and leases, plain-channel lend, or neither

| Option | Keywords | Contextual words | Calculus words | Codes | Notes |
|---|---|---|---|---|---|
| A. Port/PortMut/Lease as in lane 008 with F2 L1 to L4 and a positional lent argument (chosen, not built) | 0 | 0 | about 100 when built (the F2 revised R-LND-1 and R-LND-2, counted with `grep '^Deferred with lend' lanes/done/008-FABLE-REVIEW.md \| wc -w`) | +1 (E0117) when built | F2 Q9: "right shape"; the port's mode is a type property the callee cannot choose |
| A as written in lane 008 (`call_lend(tx, q, lend s)`) | 0 | +1 (`lend`) | about 100 | +1 | the marker word breaks the "contextual words may not grow" debt rule (12 against 10) |
| B. SQUEEZE_LANGUAGE 2.4: `call(ch, rep, .., lend s)` on a plain channel | 0 | +1 (`lend`) | about 110 (judgement: an escape rule per channel item plus the reply channel) | +1 | F2 Q9 preferred A: with a plain channel the lend mode is chosen at the lend site, so `lease_slice_mut` on a read lend is possible |
| C. Drop lend entirely (no design of record) | 0 | 0 | 0 | 0 | loses the reviewed design; the R-SLC-2 "deferred with lend" note would need rewording |

Choice: A, built by no lane until the trigger fires. Reason: the measured motive is gone (lane 011 removed the 11 KB Produce copy by a move; from the handoff, not re-measured), and A is the reviewed shape. The amendment (positional lent slice: `call_lend(tx, q, s)` on a `Port`, `call_lend_mut(tx, q, w)` with `w` a `slice_mut` on a `PortMut`) costs no word.

Reversal trigger: a broker or std path, measured with the PROFILE_B4 method on the laptop, that copies at least 1,000 user bytes per request (the lane 008 bar) and that a move cannot remove.

## 5. B-145: slice_mut and `var Slice`

The research recommended `slice_mut(b, off, n)` "usable only as an argument to a `var Bytes` parameter". That form is unsound: a `var Bytes` callee may grow its argument (R-VAR-3; probe g1 is accepted), so a callee given a window could push past `off + n` into the root's other bytes, or, in C, reallocate a pointer into the middle of the root's block. The callee is checked without knowing its caller, so no call-site rule can stop it. The sound minimal form needs the callee to say `var Slice`.

| Option | Keywords | Contextual words | Calculus words | Codes | Notes |
|---|---|---|---|---|---|
| A. `slice_mut(b, off, n)` only as an argument to a `var Slice` parameter or to an in-place write builtin (`bytes_set`, `bytes_put_be`, the `dst` of `bytes_copy`, the buffer of `file_read_at`); a `var Slice` is never `let`-bound, stored, returned or grown (chosen as design of record, not built) | 0 | 0 | about +35 net when built (R-SLC-2's deferral sentence of 15 words replaced by about 50) | 0 (E0103, E0113, E0118 reused) | needs a new parameter mode in the checker (today E0111, probe m2) and write-back in the interpreter (lane 011 slices are read-only copies there) |
| B. The research's form: `slice_mut` into a `var Bytes` parameter | 0 | 0 | about +30 | 0 | unsound (above); rejected |
| C. Full `var Slice` with lend (lane 008 R-SLC-2 plus R-LND) | 0 | 0 (positional) | about +135 | +1 | waits for B-114 |
| D. Status quo: write in place through a `var Bytes` plus an offset | 0 | 0 | 0 | 0 | what std/ and broker/ do today |

Choice: A as the design of record, built by no lane until the trigger fires. Reason: the admission test (SIMPLICITY_DOCTRINE section 6) asks what idiom disappears, with a count: of the 27 std/ and broker/ functions that take a `var Bytes` and an `Int`, none writes a caller window of fixed length; the three that write at an offset (`frame_close`, `io_w_frame_end`, `bd_put_le`) are single puts (bodies read; judgement that a window would not help them). Building A adds a mutable aliasing form with no user.

Reversal trigger: two or more std/ or broker/ functions that fill a fixed-length window of a caller buffer (more than one put through computed offsets), or one out-of-window write bug found in such code.

## 6. B-207: closing a resource on every exit

| Option | Keywords | Contextual words | Calculus words | Codes | Notes |
|---|---|---|---|---|---|
| A. `with x = e { b }` scoped block (chosen) | 0 (reuses `with`) | 0 | +83 (R-OWN-12, section 8), offsets 26 | 0 | one keyword gets a second meaning (effect list after a signature; scoped binding at a statement) |
| B. `defer stmt;` | +1 (31 of 35) | 0 | about +60, plus a rule for the dropped `Result` of a deferred close | 0 | any statement can be deferred, so the reader must track a run-later list; the close error has nowhere to go unless the rule adds one |
| C. Implicit close at every exit of the owning scope | 0 | 0 | about +40 (R-OWN-7 rewritten) | 0 | hidden work and a hidden close error; every E0107 test changes meaning; resources stop being linear in the text |
| D. A library combinator `file_using(p, body)` | 0 | 0 | 0 | 0 | impossible today: no function-typed parameters, no closures (probe fv); the body could not use the caller's locals |
| E. Status quo: the closer and body split (lane 016 G12; probe g12 runs) | 0 | 0 | 0 | 0 | one extra function per open; the guide tells users to keep `?` away from an open file |

Choice: A. It meets every example program at +0 keywords, so `defer` (+1) is not admissible under D4.

Reversal trigger: lane 156's child-sentence test or a guide reader confuses the two meanings of `with` (one recorded misreading, as 103.39 recorded for `where`), or a second construct wants `with` in statement position.

### 6.1 The construct

Syntax: `with x = e { b }`, at the start of a statement or as a block's tail expression; its value is the value of `b`. The binding expression `e` must yield a resource type (R-OWN-7), usually through `?` on an opener. `x` is in scope only inside `b`. A struct literal in `e` does not swallow the block: the parser reads `Name {` as a literal only when an `ident :` follows the brace (prototype/src/parser.rs:1955, the lookahead that keeps `if x {` apart), and a block never starts that way.

Exits of `b` and what runs (the close-error rule):

| Exit of `b` | `x` still open | What runs | Result |
|---|---|---|---|
| falls off the end with value `v` | yes | `x.close()` | close `Ok`: the `with` has value `v`; close `Err(ce)`: leaves the function, or the innermost `try`, with `Err(ce)` converted as `?` converts (E0503 when no conversion exists) |
| `?` on `Err(e)` | yes | `x.close()`, its result dropped | leaves with `Err(e)`: the first error is kept |
| `return r` | yes | `r` is evaluated, then `x.close()` | `r` an `Err`: `r` kept, close result dropped; otherwise a close error replaces `r` as `Err(ce)` |
| `break` or `continue` of an enclosing loop | yes | `x.close()` | close `Err(ce)` leaves as `?` does |
| any exit | no (moved or closed inside `b`) | nothing | as without `with` |
| cancellation or panic | yes | no `close`; the runtime runs `on_unwind` (R-OWN-9), shielded with its deadline (R-CAN-4) | unwinding continues |

Because a close error may leave the function, `with` is allowed only where `?` is: in a function returning `Result`, or inside `try { }` (else E0502, reused). A `?` inside a `try` nested in `b` leaves only the `try`, so it is not an exit of `b`.

Cancellation and `on_unwind`: exactly one of `close` and `on_unwind` runs for `x`. The implicit close is an ordinary call at the exit, so a cancellation delivered while it is suspended (a closing `fsync` of a user resource) behaves as for an explicit `x.close()` today: the resource is then `self` of the running `close` and unwinds with that frame. No new runtime state (judgement; lane 156 tests it, section 9).

Linearity: the checker treats each exit of `b` where `x` is open as if `x.close()` were written there, so R-OWN-7 needs no change and other resources in `b` still give E0107 at their exits.

## 7. Example programs

Every program below is **not yet compiled**. Lane 156 turns each program of 7.1 and 7.2 into a rule test (ok programs also as run programs in both engines). The programs of 7.3 and 7.4 are for the lane that fires the matching trigger; lane 156 does not compile them.

### 7.1 The F-d probe rewritten with `with` (ok)

```
fn go(p: Str): Result[IoError, Int] with Disk {
    with fl = file_open_read(p)? {
        let n = file_size(fl)?;
        Ok(n)
    }
}
```

### 7.2 `with` (4 ok, 5 fail)

```
// with_ok_1: nested blocks close dst, then src, on every exit
fn copy_all(a: Str, b: Str): Result[IoError, Int] with Disk {
    with src = file_open_read(a)? {
        with dst = file_create(b)? {
            let n = file_size(src)?;
            var buf = bytes_new(n);
            discard file_read_at(src, 0, buf, 0, n)?;
            discard file_append(dst, buf, 0, n)?;
            Ok(n)
        }
    }
}

// with_ok_2: closing explicitly inside the block is allowed; no second close runs
fn write_one(p: Str, d: borrow Bytes): Result[IoError, Unit] with Disk {
    with f = file_create(p)? {
        discard file_append(f, d, 0, bytes_len(d))?;
        f.close()
    }
}

// with_ok_3: a `with` inside a loop; `break` closes the file
fn first_big(n: Int): Result[IoError, Int] with Disk {
    var i = 0;
    var found = 0 - 1;
    while i < n {
        with f = file_open_read("part.dat")? {
            if file_size(f)? > 100 { found = i; break; }
        }
        i = i + 1;
    }
    Ok(found)
}

// with_ok_4: inside `try`, a close error becomes the try block's value
fn size_or_zero(p: Str): Int with Disk {
    let r = try { with f = file_open_read(p)? { Ok(file_size(f)?) } };
    match r { Ok(n) => n, Err(e) => 0 }
}

// with_fail_1: E0502, no Result context for the close error (the opener has no `?`, so only `with` needs one)
pub fn main() with Disk {
    match file_open_read("a.dat") {
        Ok(f0) => { with f = f0 { print(1); } },
        Err(e) => print(e),
    }
}

// with_fail_2: E1401, the binding is not a resource
fn not_res(): Result[IoError, Int] { with b = bytes_new(4) { Ok(1) } }

// with_fail_3: E1402, `f` is not in scope after the block
fn after(p: Str): Result[IoError, Int] with Disk {
    with f = file_open_read(p)? { Ok(1) };
    file_size(f)
}

// with_fail_4: E0107, `with` covers only its own binding
fn other(p: Str, q: Str): Result[IoError, Int] with Disk {
    with f = file_open_read(p)? {
        let g = file_open_read(q)?;
        Ok(file_size(f)?)
    }
}

// with_fail_5: E0503, the close error IoError has no conversion to AppErr
enum AppErr { Bad }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }
fn open_or_app(p: Str): Result[AppErr, File] with Disk {
    match file_open_read(p) { Ok(f) => Ok(f), Err(e) => Err(AppErr::Bad) }
}
fn conv(p: Str): Result[AppErr, Int] with Disk { with f = open_or_app(p)? { Ok(1) } }
```

### 7.3 `slice_mut` design of record (B-145; 2 ok, 3 fail; not for lane 156)

```
// slice_mut_ok_1: a window passed to a `var Slice` parameter; offsets relative to the window
fn fill(s: var Slice) { bytes_put_be(s, 0, 4, 7); }
pub fn main() { var b = bytes_new(16); fill(slice_mut(b, 4, 8)); print(bytes_get(b, 7)); }

// slice_mut_ok_2: an in-place write builtin takes a window as its destination
pub fn main() { var d = bytes_new(16); let s = bytes_from_str("abcd"); bytes_copy(slice_mut(d, 8, 4), 0, s, 0, 4); print(bytes_get(d, 8)); }

// slice_mut_fail_1: E0113, a window passed to a `var Bytes` parameter (the callee may grow it)
fn grow(s: var Bytes) { bytes_push_be(s, 1, 9); }
pub fn main() { var b = bytes_new(8); grow(slice_mut(b, 0, 4)); }

// slice_mut_fail_2: E0103, a window is never let-bound
pub fn main() { var b = bytes_new(8); let w = slice_mut(b, 0, 4); print(1); }

// slice_mut_fail_3: E0118, the root is also read in the same call
fn two(w: var Slice, r: borrow Slice) { bytes_set(w, 0, bytes_get(r, 0)); }
pub fn main() { var b = bytes_new(8); two(slice_mut(b, 0, 4), slice(b, 4, 4)); }
```

### 7.4 Port and Lease design of record (B-114; 2 ok, 2 fail; not for lane 156)

```
// lend_ok_1: the lender lends a read window positionally and parks until the reply
fn produce(tx: Port[Req, Int], m: borrow Bytes, n: Int): Result[LendError, Int] with Suspend {
    call_lend(tx, Req { n: n }, slice(m, 8, n))
}

// lend_ok_2: the callee reads the lease, ends the borrow, then replies (consumes the lease)
fn serve(rx: Port[Req, Int]) with Suspend {
    let l = recv_lease(rx);
    let c = { let d = lease_slice(l); crc32c(d, 0, bytes_len(d)) };
    lease_reply(l, c);
}

// lend_fail_1: E0118, a slice of the lease is in scope at the reply
fn bad_reply(rx: Port[Req, Int]) with Suspend { let l = recv_lease(rx); let d = lease_slice(l); lease_reply(l, 0); print(bytes_len(d)); }

// lend_fail_2: E0109, a lease is never a field (F2 L4)
unique type Keep { l: Lease[Req, Int] }
```

## 8. Rule text lane 156 adds, and its offsets

<!-- R156-BEGIN -->
**R-OWN-12** `with x = e { b }` binds the resource that `e` yields (else E1401) to `x` inside `b` only (E1402 after it) and runs `x.close()` at every exit of `b` where `x` is still open; a close error leaves as by `?` (E0502, E0503), except at an exit that already carries an `Err`, which is kept; cancellation or panic runs `on_unwind` instead (R-OWN-9).
ok: `with f = file_open_read(p)? { Ok(file_size(f)?) }`
fail: `with b = bytes_new(4) { Ok(1) }` // E1401
<!-- R156-END -->

Word count: `awk '/^<!-- R156-BEGIN/{f=1;next} /^<!-- R156-END/{f=0} f' docs/design/LEND_DEFER_DESIGN.md | wc -w` gives 83 (2026-10-21, examples included).

Offsets lane 156 takes in docs/spec/CORE_CALCULUS.md (both restate R-OWN-7):
- R-LOP-2: drop ", and a resource opened in the loop and still open at `break` is E0107 (R-OWN-7)" (16 words by `wc -w`); `break` is a path out of the owning scope, which R-OWN-7 already covers. The rule test of R-LOP-2 stays.
- R-IO-3: drop "unique, closed once by `close()`, which returns `Result[IoError, Unit]`, and" (10 words), keeping "`File`, `Conn` and `Listener` are built-in resource types (R-OWN-7): unwinding closes the descriptor."

Projected: 8309 + 83 + 2 (CONCEPTS) - 26 = 8,368 of 9,000 (lane 156 reports the measured count). Also in lane 156: the CONCEPTS row "Linear resources" cites R-OWN-12 (2 words), the ERROR_CODES rule column of E1401, E0502 and E0503 names R-OWN-12, the guide section 14 sentence "so `?` between open and close is rejected" gains its child sentence ("`with f = open? { .. }` closes `f` whichever way you leave the block"), and GRAMMAR.ebnf gains `WithBlock = "with" , Ident , "=" , Expr , Block ;`.

## 9. Lane 156 scope

In, in this order:
1. **B-147 guard tests first.** Rule tests for every storing route of section 2, each with its code on main: `unique type` struct literal holding a slice (E0106), enum payload (E0106), `Result` payload (E0105), `Option` payload (E0105), `send` of a slice (E0103), `own(slice(..))` (E0106), field assignment of a slice (E0106), `var` reassignment from a slice (E0106), `Slice` and `borrow Bytes` field types (E0105). No live route exists today (F-e); the tests guard any future storing construct. B-147 is then parked with "reopen: closures or function-typed values land".
2. **B-207 the `with` block** (section 6.1): parser (statement start and block tail, `with` followed by a name and `=`), checker (an implicit close on every exit edge where `x` is open; E1401, E1402, E0502, E0503 reused), interpreter and C (the close on the same edges, the dropped close result on error exits), rule R-OWN-12 and its offsets (section 8), guide, ERROR_CODES rows, GRAMMAR.ebnf.
3. Tests: every program of 7.1 and 7.2 as a rule test; 7.1, `with_ok_1` and `with_ok_3` also as run programs in both engines (a file closed once per exit: a leak or descriptor test); a cancellation test (a spawned riverflow cancelled inside a `with` block runs `on_unwind` once and `close` zero times); a close-error test (a resource whose close fails on a normal exit and on a `?` exit: the first gives the close error, the second keeps the body's error); mutation cases that drop the implicit close on one exit kind each.
4. The lane 016 workaround test (std16_io_06) stays as it is.

Out:
- B-114 (lend, ports, leases): not built; parked with the trigger of section 4 (116.155).
- B-145 (`slice_mut`, `var Slice`): not built; parked with the trigger of section 5 (116.155).
- B-134: closed as stale by 116.155 (F-a: slice_23 to slice_26 exist and use `slice`); no remaining case.
- `defer`, implicit close at scope end, and a library combinator: rejected (116.155, section 6).
- The `with` keyword list in GRAMMAR.ebnf for other uses, and any arena rule of lanes 111 and 112.

## 10. Findings

- The research's B-145 form (`slice_mut` into a `var Bytes` parameter) is unsound (section 5); recorded so no lane builds it.
- The lane 008 lend marker `lend s` costs a contextual word; the design of record is amended to a positional argument (section 4).
- F-e said "E0104 plus E0103" for returning a slice of a local; three forms give E0104 twice and no E0103 (corrected above).
- Not in scope, new backlog item B-730: `bytes_len(r.buf)` on a `unique type` field read gives E1401 "expected unique Bytes, found Bytes" (probe u3), while passing `r.buf` to a user `borrow Bytes` function works (probe u5); rule tests slice_23 and slice_25 carry that E1401 next to the E0118 they expect. Fixed in lane 324 (B-730): the read-only builtins (`BArg::Read`) accept the field read. On the T32 base, slice_23 and slice_25 carry a different E1401 (`slice` of a field path, unchanged by B-730) next to their E0118.
- Not in scope, new backlog item B-731: `tools/decisions_index.py` drops a decision whose bold title is over 140 characters (its regex, line 22), so 115.148 has no line in DECISIONS_INDEX.md; this lane shortened its own title to be indexed.

Prior art (all from memory, **unverified**, DECISIONS 103.29): Python's `with` statement and C#'s `using` bind a resource for a block and release it on every exit; Java's try-with-resources keeps the body's exception and attaches a failing close as a suppressed one (the "first error is kept" rule of 6.1 is the same choice); Go, Zig and Swift use `defer`, and Go code commonly drops the error of a deferred `Close`, the hidden close error option C would bring.
