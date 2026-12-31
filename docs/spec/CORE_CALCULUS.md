# Core calculus (v1, accepted)

Status: current
Area: spec
Covers: prototype/src/types.rs, prototype/src/checker.rs, prototype/src/interp.rs

**Status:** accepted in round 13 (DECISIONS.md 13.1 to 13.6), 2026-10-10. Deliverable D2. **Supersedes:** nothing. The owner can reverse any item; reversal triggers are in DECISIONS.md.
**Authority:** DECISIONS.md wins any conflict. This file states rules for guarantees G1 to G8 (docs/design/ARCHITECTURE.md section 4); it decides no new guarantee.

## 0. Conventions

- **Syntax is illustrative, not final.** Functions are `fn f(p: T): R with Eff`. Generics use `[T]`. Comments start with `//`. Examples use the prototype's parseable forms where they exist (`send(ch, x)`, `spawn f(x)`, `print(x)`).
- **Parameter modes.** An unmarked parameter is `own`: an immutable, reference-counted value (R-OWN-1). `unique` and `borrow` are always written.
- **Terms.** A *shard* is one OS thread with its own scheduler. A *riverflow* is the stackless lightweight unit of execution. A *scope* owns riverflows. A *channel* is a typed bounded queue. An *arena* is a batch region freed as one.
- **Rule format.** Each rule has an id, one sentence, one accepted example (`ok`), and one rejected example (`fail`) with a stable error code. Each rule is stated once; other sections cross-reference by id. Codes are collected in section 15. Codes E0707 (R-META-1, section 10) and E0805 (R-OWN-9, section 1) keep the numbers assigned in docs/design/EXTENSION_TEST.md, so they sit outside their section's range. A `deadline` is a duration literal (`2s`, `250ms`); the prototype counts logical steps instead, a stand-in with no wall time.
- **Declarations.** `type` declares a counted record, `unique type` a unique one, `resource type X closes E` a resource (R-OWN-10).
- **Not covered.** Value layout (header, field order, enum tags, Arrow columns) is in docs/design/DATA_INFRA_VISION.md D-C, not here. They assume only a header count and a shared-across-shards bit (DECISIONS.md, round 4, item 9).
- **Costs.** No performance figure appears here. Any cost remark is a hypothesis to be measured.

## 1. Values and ownership modes (G1) — E01xx

**R-OWN-1** Values are immutable and reference-counted unless declared `unique`; nothing mutates a shared value; `x.a.b = v` is allowed only when `x` and each intermediate field (`a`) are `unique`, or when `x` is a `var` or `var` parameter and each intermediate field is a non-recursive struct (the write replaces part of the var's own value); the assigned field `b` may have any mode. A written arena value is E0202.
```
ok:   u.a.n = 2                             // u and u.a unique; n any
fail: p.x = 2                               // E0101 assignment through immutable value
```

**R-OWN-2** A `unique` value (`Bytes`, `Vec[T]`) has one owner; binding it, passing it to a `unique` parameter (passing it to an `own` parameter is written `own(x)`, R-OWN-6), sending it, spawning with it, or returning it moves it and the source is dead afterwards; passing it to a `borrow` parameter (including builtins such as `print`, except that a `Vec[T]` is never printed or compared with `==` or `!=`: E1401, print `vec_len(v)` or compare the elements) reads without moving.
```
ok:   let c = b; print(c)                   // b: unique Buf, moved
fail: let c = b; print(b)                   // E0102 use after move
```

**R-OWN-3** A `borrow` parameter reads without taking a count and lives only for the call: it may be read and `let`-bound inside the call (the alias borrows from the same source), but it cannot be stored in a value, captured by a riverflow, sent on a channel, or returned (except by R-OWN-4); a function with a `borrow` parameter cannot be spawned. E0103 is reported at the escaping expression.

**R-OWN-4** A function may return a borrow only if its signature names the parameter it borrows from, and the returned value must derive from that parameter; E0104 is reported at the signature, or at a return that does not derive from the named parameter.
```
ok:   fn head(b: borrow Bytes): borrow[b] Byte
fail: fn pick(a: borrow Bytes, b: borrow Bytes): borrow Byte   // E0104 source not named
```

**R-OWN-5** Borrows are second-class: never a type argument and never a field type.
```
ok:   fn total(xs: borrow List[Int]): Int
fail: fn f(r: Result[Str, borrow Bytes])  // E0105 borrow as type argument (a field type is rejected the same way)
```

**R-OWN-6** A signature writes every non-default mode (`unique`, `borrow`); there is no per-expression override; changing mode is written `own(x)` and listed by `lang audit`: on a `borrow` it takes a count, on a `unique` it moves and yields a counted value; a struct literal takes its binding's mode, so only an existing value needs `own(x)`. Surface (116.118; old spellings stay until PM-3): `own x: T` is `unique` for a `T` unique itself, else plain (also a `Result` or `Option` of a unique payload); `var x: T` is `x: var T`; under a leading `// modes: new`, an unmarked unique-kind parameter or `self` is `borrow`. Kind alone decides.

**R-OWN-7** A resource type (file, socket, lease) is `unique` and linear: it names its close error type (`resource type File closes IoError`, with `IoError` an `Error` per R-RES-1) and must be consumed exactly once by `close`, a method taking `unique self` and returning `Result[IoError, Unit]` (its result falls under R-RES-4); every path out of the owning scope, including `return`, `?` and a `try` exit, must have closed or moved it, and E0107 is reported at that exit; a resource type with resource fields closes each of them in declared order inside its own `close` and `on_unwind` (taking the field out by R-OWN-11), and a field left open at that exit, or closed out of order, is also E0107; reference counting never owns an OS resource.

**R-OWN-8** A counted type that can reach itself through a path containing a mutable cell (`Cell[T]`, after instantiating type arguments) is rejected, so counted values form no heap cycle (arena values carry no counts: R-REG-5); recursion through immutable counted fields or `unique` fields (list, tree) is allowed. In C such a type is a pointer to a counted heap node, and is not allocated in an arena (E0205).

**R-OWN-9** A resource type declares `on_unwind(self)`, which the runtime runs shielded (R-CAN-4) when the owning riverflow is cancelled or panics; an `on_unwind` that suspends needs a deadline, and a resource type with no `on_unwind` is rejected.
```
ok:   resource type Tx closes DbError { on_unwind(self) deadline 1s { self.rollback() } }
fail: resource type Tx closes DbError { on_unwind(self) { self.rollback() } }   // E0805 unwind missing or suspending without deadline
```

**R-OWN-10** A plain `type` has only counted fields (a `Cell` of `unique` data is not counted); a `unique type` or `unique enum` (moved, never copied) may have `unique` fields; a type with a resource field is a `resource type X closes E` with `on_unwind` (R-OWN-7, R-OWN-9); a `Vec[T]` field makes the type `unique`; otherwise E0109.

**R-OWN-11** A field read never moves: `x.a` reads `a` as a borrow, so a `unique` field cannot be passed to a `unique` parameter that way; it is taken out only by destructuring its owner, which consumes the owner (destructuring a borrow is E0106).
```
ok:   let Conn{file, ..} = c; take(file)    // take(f: unique File); c is consumed
fail: take(c.file)                          // E0110 unique field read is a borrow, not a move
```

**R-OWN-12** `with x = e { b }` binds the resource that `e` yields (else E1401) to `x` inside `b` only (E1402 after it) and runs `x.close()` at every exit of `b` where `x` is still open; a close error leaves as by `?` (E0502, E0503), except at an exit that already carries an `Err`, which is kept; cancellation or panic runs `on_unwind` instead (R-OWN-9).

    ok:   with f = file_open_read(p)? { Ok(file_size(f)?) }
    fail: with b = bytes_new(4) { Ok(1) }   // E1401

## 1a. Temporaries (G1) — E0104, E0107 (DECISIONS.md 118.38)

A *place* is a name or a field path of a name; every other expression is a *value expression*. A value expression is *read* as the base of a field or index read, a `borrow` argument, an operand of `==` or `!=`, the scrutinee of `is`, or the receiver of `borrow self`; any other position consumes it (R-OWN-2). Rules 4 to 6 refuse only from lane 580 (TMP-B2); rules 1 to 3 hold from lane 576 (TMP-B1, `templower`).

**R-TMP-1** A read value expression is first evaluated into a *temporary*, a nameless binding that owns the value. A program means its normal form: each temporary written as a `let` of a name no source can write, placed per R-TMP-2 and R-TMP-3. Operands reading names hoisted operands or temporaries move are bound first.

    ok:   print(peek(mk(7).buf))      // is: print({ let t = mk(7); peek(t.buf) })

**R-TMP-2** A temporary is dropped at the end of the smallest enclosing expression whose value does not borrow from it, at the latest at its scope's end: the statement, an `if` or `while` condition, the right operand of `&&` or `||`, a `match` arm, or the block whose tail holds it.

**R-TMP-3** `let x = e;` with `e` a field path of a temporary that yields a borrow adopts the temporary: it is dropped with `x`; nothing else is adopted.

    ok:   let t = mk(7).buf; let c = t; print(peek(c))
    fail: let k = head(mk(7).buf);    // E0104

**R-TMP-4** A value that borrows from a temporary is not the value of the block or arm that drops it (E0104).

    fail: let c = { let t = mk(7).buf; t };

**R-TMP-5** A temporary that holds a resource can be neither closed nor moved: refused (E0107; R-OWN-7).

    fail: let n = open_doc(p)?.fd;

**R-TMP-6** A temporary is dropped exactly once on every way out of its scope made after it exists (`return`, `?`, `break`, `continue`, cancel, panic); dropping runs no program code.

Lane 578's E0110 (an owning `Option` or `Result` field of a block-local owner, read as the block's value, is a take-out of that owner) makes check 2 of the normal form restore such a program as written: `if { mkh(i).o } is Some(_)` gets no hidden `let` in the block (ruling 118.47).

## 2. Regions and arena (G1) — E02xx

**R-REG-1** `arena a { }` creates a region; values allocated `in a` have type `T@a` and are freed together on every exit path of the block (return, `?`, cancellation, panic). `a` is only the first argument of `new_in` or `bytes_new_in`.
```
ok:   arena a { let t = Tree.new_in(a); sum(t) }
fail: let t = Tree.new_in(a)                // E0201 arena a not in scope
```

**R-REG-2** A type mentioning `a` stays inside the block: no outer value, result, send, or capture holds it; an explicit type argument naming an in-scope region (`id[Rec@a](n)`) is accepted (checked in scope, else E0201, and dropped; 118.19).
```
ok:   arena a { sum(Tree.new_in(a)) }       // only an Int leaves
fail: let t = arena a { Tree.new_in(a) }    // E0202 region value escapes
```

**R-REG-3** No signature names an arena; a `T@a` value is passed as `borrow` or `var`, or copied when `T` holds no arena memory.
```
ok:   fn sum(t: borrow Tree): Int
fail: fn build(a: arena): Tree@a           // E0203 arena in a signature
```

**R-REG-4** A value in an outer region cannot refer to one in a nested region; a `Cell` takes only its holder's region.
```
ok:   arena a { arena b { Leaf.new_in(b, parent: a_node) } }
fail: arena a { arena b { Node.new_in(a, kid: b_leaf) } }   // E0204 outer refers to inner
```

**R-REG-5** Arena values carry no counts and may form cycles (R-REG-1 frees them together); mutating an arena field needs `Cell@a`; resources cannot be arena-allocated; plain field write is E0101 (R-OWN-1); `new_in` sets every non-Cell field (E1401) and `Cell` starts empty. `get` of a `Cell` holding an owned value lends a borrow (E0110). A `set` through a `borrow` parameter updates the caller's holder (117.515): pass a bare name, never a field path, block, call result, or twice in one call (E0118). A holder nested inside another holder is lent whole: passing `w.c` or `o.i` to a setting helper is E0118, and the inner cell is set only via the outer holder; a holder copy (`let x = o.i;`) keeps its own cell (117.445).
```
ok:   arena a { let o = Order.new_in(a); let i = OrderItem.new_in(a, order: o); o.items.set(i) }   // o.items: Cell@a, bidirectional
fail: arena a { File.new_in(a) }            // E0205 resource in arena
```

**R-REG-6** `arena a budget N { }` caps the bytes allocated in `a`. `N` is a non-negative Int constant (a literal, a constant name, or a parenthesized expression), else E0206. `arena a { }` stays unbudgeted and is allowed, with a lint note.
```
ok:   arena a budget (32 * 2) { print(bytes_len(bytes_new_in(a, 8))) }
fail: arena a budget n { }                  // E0206 budget not a constant
```

**R-REG-7** An allocation in `a` is charged its size in the docs/design/VALUE_LAYOUT.md table (L12), rounded up to 8: `T.new_in` is 16 plus its fields, `bytes_new_in(a, n)` is 16 plus `n`.
```
ok:   arena a budget 32 { print(bytes_len(bytes_new_in(a, 10))) }   // 16 + 10 = 26, charged 32
fail: arena a budget 31 { print(bytes_len(bytes_new_in(a, 10))) }   // run time: over the cap (R-REG-8)
```

**R-REG-8** The allocation that crosses the cap is a run-time error (R-BYT-4): `arena budget exceeded (budget B bytes, used U, attempted S bytes)`, the same in both engines.

**R-REG-9** `bytes_new_in(a, n)` has type `Bytes@a` (R-REG-1).
```
ok:   arena a budget 24 { print(bytes_len(bytes_new_in(a, 4))) }   // only the Int leaves
fail: let b = arena a budget 8 { bytes_new_in(a, 4) }             // E0202 region value escapes
```

For an `on_unwind` deadline in the prototype, one tick is one interpreter `Op` across all engines (`arena` charges 2 on entry and 1 on normal exit, `T.new_in` charges 3, `bytes_new_in` charges 1 for its call, `Cell.set` charges 2, `Cell.get` charges 1, and each `while` turn charges its loop-control and local-cleanup `Op`s).

## 3. Effects, capabilities, and Spawn (G3) — E03xx

Built-in effects: `Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`.

**R-EFF-1** A body may perform only the effects its function declares; a call performs the callee's effects; waiting (channel receive, timer, I/O) is `Suspend`. Starting a riverflow (`spawn f(..)`, and each branch of `race(f, g, ..)`) performs the started function's effects except `Suspend`, which stays with the riverflow (the starter waits only at `join` or `race`, which are `Suspend` sites themselves; B-999, lane 536): the effects of a started `Clock`, `Disk`, `Net`, `Rand` or `Foreign[X]` function reach the signature of the function that starts it, as a call's do. Closing a resource or foreign handle (`h.close()`) performs no `Disk`, `Net` or `Foreign[X]` effect.
```
ok:   fn next(rx: borrow Receiver[Job]): Job with Suspend { recv(rx) }
fail: fn peek(rx: borrow Receiver[Job]): Job { recv(rx) }   // E0301 effect Suspend not declared
ok:   fn tick(): Int with Clock { now() }  pub fn go() with Spawn, Clock { spawn tick(); }
fail: pub fn go() with Spawn { spawn tick(); }   // E0301 effect Clock not declared (via spawn of tick)
```

**R-EFF-2** Public functions write their effects (none written means none); private functions infer theirs, and the inferred set is never exported.
```
ok:   fn helper() { fetch_all() }           // private, inferred
fail: pub fn run(): Int with _              // E0301 public effects must be written
```

**R-EFF-3** An effect variable stands for a set of effects, not a row; a higher-order function declares it and repeats it on the parameter and the result.
```
ok:   fn map[A, B, E](xs: List[A], f: fn(A): B with E): List[B] with E
fail: fn run(f: fn(): Int with E): Int      // E0303 effect variable E not declared
```

**R-EFF-4** `capability` declares a user effect with an interface; code performs it only when it is in the signature (R-EFF-1); the handler comes from the enclosing scope's context, so tests can replace it.
```
ok:   capability Db { fn get(k: Key): Result[DbError, Row] }
      fn load(k: Key): Row with Db, Suspend
fail: with_handler(Db, FakeClock{}) { load(k) }   // E0304 handler does not implement Db
```

**R-EFF-5** A handler resumes the suspended computation at most once (one-shot continuations).
```
ok:   handle Clock { now(k) => k.resume(t0) }
fail: handle Clock { now(k) => { k.resume(a); k.resume(b) } }   // E0305 resumed twice
```

**R-EFF-6** `Spawn[s]` is the effect of starting a riverflow in scope `s`; `s.spawn` is the only way to start one, apart from the runtime root.
```
ok:   fn fan(s: Scope) with Spawn[s] { s.spawn { work() } }
fail: fn bad() { spawn_detached { work() } }      // E0306 no scope for Spawn
```

**R-EFF-7** A scope ends only after every riverflow spawned in it has ended, and a join handle is indexed by its scope and cannot outlive it; values left in a channel buffer at scope end are dropped in FIFO order and their `on_unwind` runs.
```
ok:   scope s { let h = s.spawn { 1 }; h.join()? }
fail: let h = scope s { s.spawn { 1 } }           // E0307 handle escapes scope
```

**R-EFF-8** `Clock.now()` returns a wall timestamp with no ordering; ordering events requires a declared clock source (docs/design/DATA_INFRA_VISION.md D-E).
```
ok:   let t = clock_source(Hlc).now(); a.t < b.t
fail: now() < other_now                           // E0308 wall time has no ordering
```

**R-EFF-9** `Instant` is a monotonic time with `Ord` and no `Encode`, valid only on the node that read it; elapsed time uses `Instant`, never wall time.
```
ok:   let t0 = Clock.instant(); wait(); t0.elapsed() > 5ms
fail: ch.send(Wire{at: Clock.instant()})          // E0309 Instant is not Encode
```

## 4. Send and marker traits (G2, G5) — E04xx

A *marker trait* has no methods; it records a property. Markers: `Send`, `Idempotent`, `Loggable`.

**R-SND-1** A value crosses a shard only if its type is `Send`; every channel send and every spawn counts as a crossing, since placement is not known to the checker. `Cell[T]` is never `Send`.
```
ok:   send(ch, Order{id: 1})
fail: send(ch, local_cell)                  // E0401 Cell[Int] is not Send
```

**R-SND-2** A send moves a `unique` value (freed on its owning shard); a send, or a spawn capture, of a counted immutable value shares it and sets its shared bit so counts are atomic from then on (docs/design/VALUE_LAYOUT.md L2); a counted value cannot be sent where a `unique` element is expected.
```
ok:   send(ch, unique_buf); send(ch, table)      // ch: Channel[unique Buf], then Channel[Table]
fail: send(ch, table)                       // E0402 counted value sent as unique; ch: Channel[unique Table]
```

**R-SND-3** `Send` is derived structurally from fields; a type with a non-`Send` field is not `Send`; `!Send` may be declared.
```
ok:   type Job = { id: Int, body: Bytes }   // Send
fail: spawn_on(s2, Holder{c: cell})         // E0403 Holder not Send: field c
```

**R-SND-4** A manual marker claim carries a reason string and is allowed only at trust levels L0 to L3 (docs/design/AUTOMATED_DECISIONS.md Part A); L4 code cannot claim.
```
ok:   unsafe impl Send for Buf reason "single owner, raw pointer"   // project code
fail: same line in an unlisted dependency   // E0404 claim from untrusted code
```

**R-SND-5** Retry combinators bound the operation by `Idempotent`; an operation gets the marker only by a claim (R-SND-4) or by `idempotent` on its declaration.
```
ok:   idempotent fn put(k: Key, v: Val): Result[StoreError, Unit]; retry(put)
fail: retry(charge_card)                    // E0405 charge_card is not Idempotent
```

**R-SND-6** Log and trace sinks require `Loggable`; classification wrapper types and `Raw[Bytes]` (R-DER-7) do not implement it.
```
ok:   log(order_id)
fail: log(Classified[Email])                // E0406 not Loggable
```
`Loggable` is derived structurally: scalars and types whose fields are all `Loggable`.

**R-SND-7** There is no mutable global state; a global is immutable, `Send`, and initialised by a constant expression.
```
ok:   static LIMIT: Int = 100
fail: static mut COUNT: Int = 0             // E0407 mutable global
```

**R-SND-8** An `idempotent fn` body may call only `Idempotent` or pure functions and may not declare `Rand` or `Clock`; the retry key comes in as a parameter.
```
ok:   idempotent fn charge(c: Card, key: Key): Result[PayError, Receipt] with Net
fail: idempotent fn charge(c: Card) with Net, Rand       // E0408 idempotent body uses Rand
```

## 5. Result, `?`, and must-use (G4) — E05xx

**R-RES-1** Recoverable failure is `Result[E, T]`, error type first; `E` must implement `Error` by an explicit `impl` (R-TRT-1) that supplies a stable code, a retryable flag, and a personal-data flag (docs/design/FAILURE_MODEL.md rule 3).
```
ok:   impl Error for ParseError { code: "E_PARSE", retryable: false, personal: false }
      fn parse(b: borrow Bytes): Result[ParseError, Record]
fail: fn bad(): Result[Int, Record]         // E0501 Int is not an Error
```

**R-RES-2** `?` returns early with the error and is valid only inside a function or `try` block whose result is a `Result`; a `try { }` block is an expression of `Result` type and `?` inside it exits the block, not the function, while `return` always exits the function.
```
ok:   fn load(): Result[BrokerError, Row] { let r = read()?; Ok(r) }
fail: fn n(): Int { read()? }               // E0502 ? outside a Result context
```

**R-RES-3** `?` converts the error by calling `convert` of the standard `Convert[E1, E2]` trait (`fn convert(self): E2`, with `self` in mode `own`, no effects, and a required body); the conversion must exist, except that equal error types need no impl.
```
ok:   impl Convert[ParseError, BrokerError] for ParseError { fn convert(self): BrokerError { BrokerError.Parse(self) } }
fail: read()?   // in fn returning Result[BrokerError, _]   // E0503 no Convert[IoError, BrokerError]
```

**R-RES-4** A `Result` value must be used; discarding one is written `discard r` and listed by `lang audit`; an unused `let` of a `Result` is also discarding, and `let _ =` gets no exemption.
```
ok:   discard flush()
fail: flush()                               // E0504 unused Result
```

**R-RES-5** Integer types are `Int` (64-bit signed) and the fixed-width `Int8` to `Int64` and `UInt8` to `UInt64`; arithmetic is checked and overflow panics (a bug path); `wrapping_*`, `saturating_*`, and `checked_*` are the explicit variants; overflow of an expression built from literals only is a compile error; through a name it is the run-time stop (103.61).
```
ok:   let y = x.wrapping_add(1)
fail: let k = 255; let x: UInt8 = k + 1     // E0505 constant overflow
```

**R-RES-6** Error enums are non-exhaustive: a `match` over an enum from another package needs a wildcard arm.
```
ok:   match e { Timeout => retry(), _ => fail(e) }
fail: match e { Timeout => retry(), Auth => deny() }   // E0506 non-exhaustive foreign enum
```

## 6. Traits, coherence, and the kind seam (G5) — E06xx

**R-TRT-1** Traits are nominal: a type implements a trait only by an explicit `impl`.
```
ok:   impl Ord for Version { }; sort(vs)
fail: sort(vs)   // Version has a cmp method but no impl   // E0601 Version does not implement Ord
```

**R-TRT-2** The orphan rule: an `impl` is allowed only in the package that defines the trait or the type.
```
ok:   impl Display for MyType { }           // MyType is local
fail: impl Display for Int { }              // E0602 orphan impl
```

**R-TRT-3** No two implementations may overlap anywhere in the dependency graph; the check runs over interface files when packages combine.
```
ok:   impl Show for List[Int] { }; impl Show for List[Bool] { }
fail: impl Show for List[T] { }; impl Show for List[Int] { }   // E0603 overlapping impls
```

**R-TRT-4** There are no local instances: an `impl` sits at package level and is chosen by type alone, never passed or scoped.
```
ok:   impl Ord for Version { }              // package level
fail: fn f() { impl Ord for Version { } }   // parse error: impl in body
```

**R-TRT-5** Generics are bounded by traits and monomorphized by default, with generic bodies in interface files; generic code may use only operations its bounds promise.

Examples: `rule_tests.rs` tests `trt_5_*`.

**R-TRT-6** `dyn Trait` is written only for a sealed trait that is object-safe: no generic method, and `Self` only as the receiver.

**R-TRT-9** A value coerces to `dyn Trait` only if its type implements a sealed trait, keeping its mode; a resource, `Cell`, arena value, or unique value made counted is E0601. A `unique dyn` lent to a `borrow dyn` parameter is not moved (R-OWN-2). A `unique self` method on a counted `dyn` is E0101.

**R-TRT-10** A sealed trait is implemented only by a nominal type of its own package (E0608), so a `match` on its `dyn` lists the implementors or ends with `_`.

**R-TRT-7** Kinds are part of type representation from day one; v1 accepts only kind `*` parameters, though partial application such as `Result[E]` is represented internally. (Limited higher-kinded types arrive after v1; full ones in v2.)
```
ok:   fn id[T](x: T): T
fail: fn lift[F[_], T](x: T): F[T]          // E0607 higher-kinded parameter not yet available
```

**R-TRT-8** An `impl` matches its trait: the same methods, receiver modes, parameter and result types, and effects no wider than the trait's (DECISIONS.md 103.28).

## 7. Visibility and packages (G6; DECISIONS.md 116.157) — E15xx, E0706

Two levels, both from the manifest (DECISIONS.md 116.157): *private* (visible inside the declaring package) and *exposed* (listed in the package's `exposes`). `pub` on a function only says that its effects are declared and checked. Bounded contexts and residency are package attributes carried in the interface file; checking them is a tool job over the edges in R-VIS-3 and adds no core rule.

**R-VIS-1** Another package may use only the items its manifest lists in `exposes` (`"*"` = all).
```
ok:   store exposes ["encode"]; store.encode(r)
fail: store.index_of(k)                     // E1501 index_of is not exposed
```

**R-VIS-2** An exposed item's signature names only exposed types of its package, or types of a package in `shared`.
```
ok:   exposes ["open", "Handle"]; fn open(): Handle
fail: exposes ["open"]; fn open(): Inner    // E1505 Inner is not exposed
```

**R-VIS-3** A package may import only packages its manifest declares, and the manifest declares test-only dependencies separately.
```
ok:   manifest: depends [json]; import json.parse;
fail: import http.get;   // not in manifest         // E1502 undeclared dependency
```

**R-VIS-4** Package dependencies form no cycle.
```
ok:   a -> b -> c
fail: a -> b -> a                           // E1503 dependency cycle
```

**R-VIS-6** A type in a manifest's `opaque` or `aggregates` list is a name only outside its package, the default one too: no literal, `decode`, field or variant pattern; an aggregate holds no aggregate by value.
```
ok:   fn open(): Account { Account{n: 0} }   // owner
fail: let a = Account{n: 0}   // E0706 outside its package
```

## 8. Cancellation points (G7) — E08xx

**R-CAN-1** Cancellation is a signal delivered at cancellation points, not an error value; no error enum has a `Cancelled` case. (A missed deadline is instead a `Timeout` error, docs/design/FAILURE_MODEL.md row 4.)
```
ok:   fn work(): Result[IoError, Unit] with Suspend { loop_step()? }
fail: match r { Err(Cancelled) => stop() }  // E0801 no such error case
```

**R-CAN-2** The compiler inserts a cancellation check at function entry, on a slow path inside every loop, and at every `Suspend` operation; user code cannot remove it.
```
ok:   fn spin(n: Int) { for i in 0..n { step(i) } }   // checks inserted
fail: nocancel fn spin(n: Int) { }                    // E0802 checks cannot be suppressed
```

**R-CAN-3** A `blocking` foreign call is not a cancellation point and must declare a deadline.
```
ok:   blocking(deadline: 2s) { c_compress(buf) }
fail: blocking { c_compress(buf) }          // E0803 blocking call without deadline
```

**R-CAN-4** Cleanup runs on cancellation; cleanup that suspends (for example a closing `fsync`) must be shielded with a deadline.
```
ok:   shield(deadline: 1s) { f.close()? }
fail: cleanup { f.close()? }                // E0805 suspending cleanup not shielded
```

## 9. The execution-target seam (G8) — E09xx

No v1 feature. Every function and IR node carries a target attribute so a later target adds no core change.

**R-TGT-1** Every function carries an execution target, default `host`; v1 accepts only `host`.
```
ok:   fn sum(xs: borrow List[Int]): Int     // target host
fail: target(gpu) fn sum(xs: borrow List[Int]): Int   // E0901 target not available
```

**R-TGT-2** The target is an interface and IR attribute, never part of a type (the backlog item `cpu`/`gpu` in types stays cut).
```
ok:   fn f(x: Int)
fail: fn f(x: Int@gpu)                      // E0902 target in a type
```

## 10. Structural derivation (fixed core facility) — E10xx

The compiler derives exactly `Eq`, `Hash`, `Encode`, `Decode` (docs/design/AUTOMATED_DECISIONS.md C5). A derived impl is an ordinary impl and obeys R-TRT-2 to R-TRT-4. Records derive field by field in order; sums derive tag then payload.

**R-DER-1** Only the four built-in names may be derived; there is no user-defined derivation.
```
ok:   derive Eq, Hash, Encode, Decode for Order
fail: derive Display for Order              // E1001 not a derivable trait
```

**R-DER-2** Derivation requires every field type to implement the trait; the error names the field.

**R-DER-3** `Hash` is derived only together with `Eq`, over the same fields.
```
ok:   derive Eq, Hash for Key
fail: derive Hash for Key                   // E1003 Hash without Eq
```

**R-DER-4** `Encode` and `Decode` on a `wire` type require an explicit schema version, which interface files record (docs/design/DATA_INFRA_VISION.md D-D); `Decode` returns `Result` (R-RES-1).

**R-DER-5** Derived `Encode` and `Decode` pass each field's name and its registered attributes, opaque, to the format's encoder trait; `Eq` and `Hash` ignore them, and a format may read only attributes registered for it.
```
ok:   @rename("id") order_id: Int       // format reads "rename", registered for field
fail: encoder reads attribute "since" not registered for the format   // E1005 unregistered attribute read
```

**R-DER-6** Derived `Decode` reads exactly the declared schema version; reading an older version requires an explicit `Upcast[Old, New]` impl in the library.
```
ok:   impl Upcast[Msg1, Msg2] for Msg1 { }; decode_any[Msg2](b)
fail: decode_any[Msg2](b)   // Msg1 data accepted, no Upcast   // E1006 no upcaster for older version
```

**R-DER-7** There is no `Any`: untyped input is `Raw[Bytes]`, which is not `Loggable` (R-SND-6), cannot be sent on a channel, and may be passed only to `decode`, which returns a `Result` of a typed value whose classified fields are wrapper types; `let r2 = raw` moves it and is not a use; `Full` and `DecodeError` are built-in field-less Error types.
```
ok:   let o: Result[DecodeError, Order] = decode[Order](raw)
fail: log(raw)                              // E1007 Raw used other than by decode
```

**R-META-1** A package may register an attribute schema (name, target kind, value type); an attribute on a declaration must match a registered schema, is recorded in the interface file and listed by `lang audit`, and never changes typing, except an L0 toolchain attribute: `@foreign` makes a body-less `fn` legal and adds the C ABI stability check (E1505; 116.183). This is tool-checked (docs/archive/BACKBONE_AXIS.md fact kind 8).
```
ok:   attribute rename(target: field, value: Text); @rename("id") id: Int
fail: @renmae("id") id: Int                       // E0707 unregistered attribute
```

## 11. The riverflow model, stackless only (G7, G2) — E11xx

A riverflow compiles to a state machine holding only the variables live at each `Suspend` point (DECISIONS.md, round 5, item 1). Scheduling is per shard; riverflows are started only through a scope (R-EFF-6) and checked for cancellation by R-CAN-2.

**R-RVR-1** A function that can suspend may not call itself, directly or through other functions, because its state machine would have unbounded size; the only indirection is `spawn`, which starts a new riverflow with its own state.
```
ok:   fn count(n: Int) with Suspend, Spawn { spawn count(n - 1) }
fail: fn count(n: Int) with Suspend { count(n - 1) }   // E1101 recursive suspension, unbounded state
```

**R-TCE-1** A last-step self call jumps back unless an argument points into the caller's frame or something is released after it; else it warns (W1610). A last-step call within a call cycle jumps too between plain scalar functions; else W1611.

**R-RVR-2** A started riverflow stays on its shard; placement is chosen at spawn.
```
ok:   s.spawn_on(shard_for(key)) { handle(key) }
fail: h.move_to(other_shard)                // E1102 riverflow already started
```

**R-RVR-3** A `blocking` region runs on an OS thread with an ordinary stack; it may not perform `Suspend` or `Spawn`, and its captures must be `Send` (R-SND-1).
```
ok:   blocking(deadline: 2s) { c_parse(buf) }
fail: blocking(deadline: 2s) { recv(ch) }   // E1103 Suspend inside blocking
```

**R-RVR-4** A `blocking` region declares the effects it performs, which the simulator intercepts; an undeclared effect is rejected.
```
ok:   blocking(deadline: 2s) with Disk { c_read(fd) }
fail: blocking(deadline: 2s) { c_read(fd) }       // E1104 blocking region performs undeclared Disk
```

## 12. Channels (G2, G7) — E12xx

Library API is not core; these rules fix the contract (DECISIONS.md 13.5).

**R-CHN-1** A channel has a capacity given at creation; there is no unbounded channel.
```
ok:   let (tx, rx) = channel[Job](capacity: 64, on_full: Block)
fail: let (tx, rx) = channel[Job]()               // E1201 channel without capacity
```

**R-CHN-2** A channel is FIFO: items leave in the order they entered, and no operation selects or reorders items. The order in which blocked senders resume is not specified; each sender's values arrive in the order it sent them.
```
ok:   let j = rx.recv()?
fail: rx.recv_where(|j| j.urgent)                 // E1202 channel receive out of order
```

**R-CHN-3** A channel has any number of sender ends (`Sender[T]`, cloneable) and exactly one receiver end (`Receiver[T]`), which is `unique` (R-OWN-2); fan-out to several consumers uses one channel per consumer.
```
ok:   let tx2 = tx.clone(); consume(rx)
fail: let rx2 = rx.clone()                        // E1203 receiver end is not cloneable
```

**R-CHN-4** The overflow policy (`Block`, `DropNewest`, `DropOldest`, `Fail`) is a constructor argument with no default; on a full channel `Fail` makes `send` return `Err(Full)`.
```
ok:   channel[Span](capacity: 1024, on_full: DropNewest)
fail: channel[Span](capacity: 1024)               // E1204 overflow policy missing
```

**R-CHN-5** Closing consumes an end; after the receiver closes or all senders close, `send` and (once drained) `recv` return `Err(Closed)`, and the closed state is observed only through that error.
```
ok:   match rx.recv() { Ok(j) => run(j), Err(Closed) => stop() }
fail: if rx.is_closed() { stop() }                // E1205 closed state is not queryable
```

## 13. Scope operations (G7) — E13xx

**R-SCP-1** `join` consumes a join handle (`Handle[R]`) and returns the riverflow's `Result`; a handle is joined once.
```
ok:   let r = h.join()?
fail: h.join()?; h.join()?                        // E1301 handle already joined
```

**R-SCP-2** `race` runs branches of one result type, returns the first to finish (a tie goes to the first listed), and cancels and awaits the others before returning.
```
ok:   let v: Int = s.race([a, b])?
fail: s.race([ret_int, ret_text])                 // E1302 race branches differ in type
```

**R-SCP-3** `all` runs branches of one `Result[E, T]` type, returns every value in order, and on the first `Err` cancels and awaits the rest and returns that error.
```
ok:   let xs: List[Row] = s.all([q1, q2])?
fail: s.all([q1, parse_only])                     // E1303 all branches differ in error type
```

**R-SCP-4** `timeout(d)` runs its body with a positive deadline, cancels it at the deadline (R-CAN-1), and returns `Err(Timeout)`; it performs `Clock` and `Suspend`.
```
ok:   fn get(): Result[Timeout, Row] with Clock, Suspend { timeout(2s) { fetch() } }
fail: timeout(0s) { fetch() }                     // E1304 timeout deadline not positive
```

## 14. Basic typing — E14xx

**R-TYP-1** An expression has the type its context requires; a mismatch is rejected, and no implicit conversion exists (modes: R-OWN-6).
```
ok:   let n: Int = 1 + 2
fail: let n: Int = true                     // E1401 type mismatch
```

**R-TYP-2** Every function, variable, and type name must resolve in scope.
```
ok:   let a = 1; a + 1
fail: a + missing                           // E1402 unresolved name
```

**R-TYP-3** A call passes exactly as many arguments as the callee declares.
```
ok:   fn add(a: Int, b: Int): Int; add(1, 2)
fail: add(1)                                // E1403 wrong number of arguments
```

**R-TYP-4** Two or more results travel as one struct: a function returns `S { a: x, b: y }` and the caller binds `let S { a, b } = f();`, which names every field of `S` unless `..` is written (E1403), names no field twice (E1403), names no field `S` lacks (E1402), needs a value of type `S` (E1401) and consumes it as R-OWN-11 says (a borrow is E0106). `let (a, b) = e` binds only a channel pair (E1401); the tuple forms of the grammar are deferred (DECISIONS 116.162).
```
ok:   let Span { lo, hi } = bounds(1)          // fn bounds(n: Int): Span
fail: let Span { lo } = bounds(1)              // E1403 missing field `hi`
```

## 14b. Mutable locals, loops and match (round 25, DECISIONS.md 25.3)

Examples: `rule_tests.rs` tests `var_*`, `lop_*`, `mat_*`; `is_c.rs`. Examples of R-OWN-10, R-TCE-1, R-REG-8, R-DER-2, R-DER-4: docs/spec/STD_BUILTINS.md.

**R-VAR-1** A `var` binding or `var` parameter is a mutable local of a plain type, `Bytes`, `Vec[T]` (27.1; `T` plain or Str) or a `unique type` of such fields (299), not a resource, channel end, join handle, other unique, borrow or Cell value (E0111). It is never constant-folded, and a var passed to `spawn` is copied.

**R-VAR-2** `x = e;` assigns a var by its plain name; `x` must be a var or a plain `var` parameter (not a `let` or other parameter), and `e` has the var's type (R-TYP-1).

**R-VAR-3** A `var` parameter is a call-scoped mutable borrow of a caller `var` binding or `var` parameter, passed by bare name (else E0113); its type holds no arena memory unless `Bytes` or a record (else E0113, 106.3); the callee may mutate, grow or pass it on as `var` or `borrow`; storing, returning, sending, capturing, `let`-binding, `unique` passing or spawning is E0103; assigning a `Bytes` or record one is E0112. A field or element is not a `var` argument (E0113). Writes reach the caller's binding at once and survive a cancel unwind.

**R-VAR-4** A call, assignment, destructuring or move (a `unique` argument is one) that mutates, grows, assigns or moves a root, or a path prefix of it, has no other argument naming it, directly or nested, and no other argument or `let` borrowing from it and read later (R-OWN-4), else E0118; a read in another arm of an `if` or `match` holding the change does not count. An argument that a call lends for the whole call (a `borrow` parameter, a buffer a builtin reads, the handle of a host builtin, a value `print` or `eprint` shows) lends the root it names: a bare name, or a block, `if` or `match` that yields one; a field path (`r.h`, `w.hd.h`, a field of a name an `Option` arm binds, or a field of a borrow a call or a `dyn` method returns) lends the root record whose field it reads, the handle of a host builtin included (lane 472); and an `if` or `match` whose branches can yield different roots lends every root any branch can yield (the checker cannot tell which branch runs), so a later argument of the same call that grows, assigns or moves any of them is E0118 (lanes 129, 294, 446, 466; to pick a lent buffer at run time and grow another in the same call, grow before the call or call once in each branch). One exception: a mutating call (not a move) may take another argument that is a pure scalar read (`bytes_len`, `bytes_get`, operators), evaluated first.
A `Vec` index write `v[i] = e` (or `s.slots[i] = e` on a `var` / `unique` record field path `s.f1.f2` through owned unique structs, not arena-region values, `let`, `read`, or `borrow`) and `vec_*` mutators (`vec_push(s.slots, x)`, `vec_pop`, `vec_swap`, `vec_clear`) mutate the root `v` or `s` (`B-992`). A `let` borrow blocks only until its last use; a read inside a call's arguments counts at the end of the outermost call. Comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`) lend the left operand while the right one runs.

**R-SLC-1** `slice(b, off, n)` is `borrow[b] Slice`, a fixed-length view of `[off, off+n)` inside `[0, len)` of a `Bytes` or `Slice` root (else the run-time error "bytes index out of range", E1410, at creation only); a slice of a slice borrows the original root; `Slice` is a parameter mode (R-OWN-3/4/5), never stored, sent, captured or spawned (E0103, E0105). A borrow whose root is a temporary (`slice(bytes_new(8), ..)`, `keep(bytes_new(8))` with `keep: borrow[b] ..`) or is declared inside a block that yields the borrow as its value (block, `if`, `match`, `arena` tail) is E0104: the root dies first (R-OWN-3).

**R-SLC-2** A `borrow Bytes` parameter accepts a `borrow Slice`; every read builtin does except `bytes_cap`, which takes an owned name (a borrow or slice has a length, not a capacity: E0113). A `Vec` root freezes alike. A slice is read-only: `var Slice` and `slice_mut` are deferred with `lend` (not in B5a). A slice freezes its root as any borrow does (R-VAR-4).

**R-LOP-1** `while c { b }`: `c` is Bool and `b` has unit value; the body may suspend, and its effects count for the enclosing function.

**R-LOP-2** `break;` leaves the innermost `while`; a `break` outside a loop is rejected.

**R-LOP-3** A binding from before a loop may be moved in it only if it is a `var` that every path from the move to the back-edge or a `continue` assigns first (otherwise E0114); a path leaving the loop may skip this. The loop exits in the state after the condition, joined with each `break`'s (E0102).

**R-MAT-1** `match e { pat => expr, ... }` takes patterns of the scrutinee's enum, `Ok(x)` and `Err(e)` for a Result, or `Some(x)` and `None` for an `Option[T]` (docs/spec/STD_BUILTINS.md); `_` and names bind payloads, a slot holds a full pattern; `p | q` joins alternatives that bind the same names (E1406); a pattern of another type is E1406, an unknown variant E1402, a wrong payload count E1403.

**R-MAT-2** A match is exhaustive: every variant has an arm, or there is a `_`; a match with no arms is also E1407.

**R-MAT-3** A match on a `Result`, `Option` or `unique enum` that holds unique payloads (a `Result` or `Option` also a channel end) moves them: each arm binds its payload, the matched name is dead (E0102), a `_` dropping a resource or channel end is E0107, a nested one E0120. A bare resource, unique record, handle, channel or borrow, or a `Result` or `Option` holding a handle, `Cell` or borrow, gives E0115.

**R-MAT-4** Each variant is matched by at most one arm, and no arm follows `_`; any other arm is unreachable (E1408).

**R-MAT-5** A lowercase pattern name is a binding. An uppercase name `V` with no `Enum::`, in a slot too, is a variant of the scrutinee's enum, whose type must be known first (E1412); no such variant is E1413.

**R-MAT-6** `x is p` and `x is not p` are Bool. `x is p` binds as the arm `p =>` of `match x` does (R-MAT-1, R-MAT-3) and consumes `x`; with no binder it moves nothing.

**R-MAT-7** The binders of `x is p` are in scope in the then-block and the conjuncts to its right in a `&&` chain; those of `x is not p` in the `else` block, or after a statement `if` whose then-block diverges (`return`, `break`, `continue`). Elsewhere a binder is E1414.

## 14c. Bytes (round 26, DECISIONS.md 25.3)

Examples: `rule_tests.rs` tests `byt_*`, `slc_*`.

**R-BYT-1** `Bytes` is a unique buffer with filled length `len` and capacity `cap`, `len<=cap<=2^28`; `[len,cap)` is never read. A mutating builtin changes a bare `var`, `var`-parameter (R-VAR-3) or `unique`-parameter name in place (27.1), else E0113. A write of `w` bytes at `off` needs `off<=len`, `off+w<=cap`, then sets `len=max(len,off+w)`; a read needs `off+w<=len`; a violation is E1410 before any byte moves.

**R-BYT-2** Moved to docs/spec/STD_BUILTINS.md (33.10).

**R-BYT-3** `bytes_copy(dst, doff, src, soff, n)` copies `n` bytes from a borrowed `src` into the unique parameter `dst`; the two must be different bindings (E1409).

**R-BYT-4** Every offset, length and size is checked before access. A range outside the buffer, a negative size, or a size above 2^28 bytes (27.3) is a run-time error, never undefined behaviour; a size the allocator cannot provide is the same kind of run-time error. E1410 names this run-time failure. Any run-time error ends its riverflow (unwound as if cancelled; joining it fails), or in `main` the program with exit status 1.

**R-BYT-5** A Bytes value is not Loggable (R-SND-6), so it cannot reach a log sink; `print` shows it as `Bytes(n)`, its length.

**R-BYT-6** A Bytes value is Send and crosses a channel by a move (R-SND-2); the sender may not use it after the send.

**R-BYT-7** Moved to docs/spec/STD_BUILTINS.md (33.10).

**R-BYT-8** Moved to docs/spec/STD_BUILTINS.md (33.10).

**R-OUT-1** Moved to docs/spec/STD_BUILTINS.md (33.10).

**R-OUT-2** Moved to docs/spec/STD_BUILTINS.md (33.10).

## 14d. Host I/O (round 27, DECISIONS.md 25.4)

Examples: `rule_tests.rs` tests `io_*`.

**R-IO-1** The file openers return `Result[IoError, File]`, and every file call performs Disk (their behaviour is listed in docs/spec/STD_BUILTINS.md, 67.3). A disk call is a plain call that never suspends.

**R-IO-2** The listing of the socket builtins is in docs/spec/STD_BUILTINS.md. The waiting calls `tcp_accept`, `tcp_read` and `tcp_write` perform Net and Suspend: when the descriptor is not ready, the riverflow waits and the others run.

**R-IO-3** `File`, `Conn` and `Listener` are built-in resource types (R-OWN-7): unwinding closes the descriptor. A program that declares a type with one of these names, or with the name `IoError`, is E0116.

**R-IO-4** `IoError` is a built-in error type (its value is listed in docs/spec/STD_BUILTINS.md).

**R-IO-5** A host resource argument is a borrow: the call neither moves nor closes it. A buffer that `file_read_at` or `tcp_read` fills is changed in place, so it is a `var` or a `unique` parameter (R-BYT-1).

**R-IO-6** Moved to docs/spec/STD_BUILTINS.md (33.10).

**R-IO-7** Every host call except `arg` is not Idempotent (R-SND-8).

## 14e. Operators, loops and conversions (round 67, DECISIONS.md 67.1 to 67.3)

**R-OPS-1 to R-OPS-5** Operator typing, short-circuit, shifts and precedence: docs/spec/STD_BUILTINS.md (33.10).

**R-LOP-4** `for i in a..b { body }` runs `body` for each integer `i` with `a <= i < b`. The bounds are evaluated once, and `i` is immutable. `continue;` starts the next iteration of the innermost `while` or `for`; outside a loop it is E1411.
```
ok:   for i in 0..3 { if i == 1 { continue; } }
fail: continue;                             // E1411 continue outside a loop
```

**R-CNV-1, R-CNV-2** `parse_int` and `int_str`: docs/spec/STD_BUILTINS.md.

**R-FLT-1 to R-FLT-3, R-TXT-1, R-MAT-8, R-MAT-9, R-FNX-1, R-STM-1, R-OUT-3** (lane 044: `Float`, `Str` `+`, literal patterns, the equation form, quiet output): docs/spec/STD_BUILTINS.md; codes in docs/spec/ERROR_CODES.md.

**R-BYT-9** `bytes_put_text_int(b: unique Bytes, off: Int, n: Int): Int` writes the digits of `n` into `b` at `off` (R-BYT-1) and returns the offset after them; R-BYT-4 checks the range.

**R-BYT-10** `bytes_with_cap(n)` is `len 0`, `cap n`, unzeroed, only past `len`: a read there is the R-BYT-4 failure, and a write or host read raises `len` over the bytes it wrote. A push past `cap` sets `cap=min(2^28,max(2cap,need))`, moving the data; `need>2^28`, or an arena buffer, is E1410. Host reads and `clear`: docs/spec/STD_BUILTINS.md.

## 15. Error-code table

The error codes and the rule each one checks are listed in `docs/spec/ERROR_CODES.md`, which is authoritative for the code list.

## Contradictions found

The round 13 fixes (items 1 to 9) are recorded in DECISIONS.md 13.3, 13.6 and 13.7. Their list moved out of this file for the word cap (DECISIONS.md 30.4).
