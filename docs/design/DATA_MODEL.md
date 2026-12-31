# Data model: numbers, conversions, collections, wire layout (proposal)

Status: unclear
Area: design
Covers: docs/design/VALUE_LAYOUT.md, docs/spec/CORE_CALCULUS.md, docs/spec/CONCEPTS.md, docs/design/STDLIB_LAYERS.md, prototype/src/types.rs, broker/FINDINGS.md, prototype/NOT_IMPLEMENTED.md, runtime/rt_rc.h, runtime/rt_chan.h, runtime/rt_main.h, runtime/os, prototype/src/cgen.rs, std/sync.cm

**Status:** design proposal for the architect, 2026-10-11. Nothing here is built or run. **Supersedes:** nothing. DECISIONS.md wins any conflict. Section 8 (concurrent data, lane 270, 2026-10-22) is the exception: it also cites runtime guarantees that are built.
**Inputs read:** docs/design/VALUE_LAYOUT.md, docs/spec/CORE_CALCULUS.md (R-RES, R-BYT, R-OWN, R-REG, R-SND, R-DER, R-TRT), docs/spec/CONCEPTS.md, docs/design/STDLIB_LAYERS.md, broker/FINDINGS.md, prototype/NOT_IMPLEMENTED.md, DECISIONS.md 14.13, 22.2, 24 to 31. Unchecked facts are marked (unverified).

## 0. The gap, and the rule that closes it

The prototype grew fixed-width integers, `Bytes` and a few builtins (`widen`, `bytes_get_be`) feature by feature. It has no user generics, no traits beyond `Error` and `Convert`, no list type, and no way to turn an `Int` into a `UInt8` (broker F1). One idea: **a value changes shape only through two library traits, `Convert[A,B]` (cannot fail) and `TryConvert[A,B]` (can fail), and nothing converts implicitly (R-TYP-1)**. Widening, narrowing, parsing, decoding a header and turning a wire record into a domain record are all instances of it.

**Core versus library (the calculus budget is 8,991 of 9,000 words).** The compiler needs a rule only where a check depends on it (docs/design/STDLIB_LAYERS.md). So:

| Piece | Where | Why |
|---|---|---|
| Integer types, operators, literal typing, `ext`/`trunc`/`fits` intrinsics, `wrapping_*`/`saturating_*`/`checked_*` | core (amend R-RES-5) | codegen and overflow checks |
| `Convert` as the `?` hook | core, already R-RES-3, **unchanged** | exists |
| `TryConvert`, `ConvertError`, the widening/narrowing tables | **library (`std`)** | ordinary impls; `std` defines the trait, so R-TRT-2 allows them |
| `Counted` marker (new) | core, one clause beside R-SND-3 | generic code needs to know a type can be copied by count |
| `Vec[T]` storage | core builtin, generalising R-BYT-1/4 | unsafe memory; same unique, checked, 2^28-byte rules as `Bytes` |
| `Slice`, `Option`, `Map`, `Set`, `StrBuf`, `View`, sort, search, `convert_all` | library | written in Caiman over `Vec`, no checker rule |
| `for i in a..b` | core sugar (one clause) | cancellation checkpoint and no manual counter |
| `Convert`/`TryConvert`/`Ord` derive | core (extend R-DER-1) | structural, needs the compiler |
| Wire layout (`@format(fixed, be)`) | library format over R-DER-5 | no new core rule |

**Budget.** The core additions come to about 300 words (five clauses with one ok and one fail example each, per 25.5). Pay for them by moving the builtin catalogue out of the calculus: sections 14c and 14d (lines 608 to 712 by `wc`, about 1,000 words, examples included) hold R-BYT-2, -3, -5, -7, -8, R-OUT and R-IO, which are API listings, not checks. Keep R-BYT-1, -4, -6 (ownership, limit, Send) in the calculus. The catalogue moves to a std reference. This is a proposal; Q10.

## 1. Numeric tower

**Types.** `Int8 Int16 Int32 Int64 UInt8 UInt16 UInt32 UInt64`, plus `Int` (14.13: 64-bit signed). Q1 asks whether `Int` is just `Int64`; if it is a distinct type, `Convert[Int, Int64]` and the reverse both exist and cost nothing.

**No implicit conversion, anywhere.** `a + b` needs equal types. Arithmetic is checked and overflow panics (R-RES-5, 22.2, enforced in both engines since round 24). Division truncates toward zero; `%` takes the sign of the dividend; `MIN / -1` and `/ 0` panic (already "division by zero or overflow" in the C backend).

**Literals.** Already right in the prototype: an integer literal is a type variable that becomes `Int` or a fixed width from context, defaults to `Int`, and a literal out of range for its type is E0505 (types.rs). Add only: `0x`/`0b` forms and `_` separators; widen the lexer to `u64` so `0xFFFF_FFFF_FFFF_FFFF: UInt64` works (this fires the reversal trigger of 24.3); and a suffix only if the syntax round (30.2) wants one.

**Conversion between widths (library):**

| Direction | Trait | Rule | On failure |
|---|---|---|---|
| Same sign, narrower to wider (`Int8`..`Int32` to wider signed; `UInt8`..`UInt32` to wider unsigned) | `Convert` | sign or zero extend (`ext`) | cannot fail |
| Unsigned to strictly wider signed (`UInt8` to `Int16`, `UInt32` to `Int64`/`Int`) | `Convert` | zero extend | cannot fail |
| Everything else between integers (wider to narrower, signed to unsigned, `UInt64` to `Int`) | `TryConvert` | `fits` then `trunc` | `Err(ConvertError::Range)` |

The impls are a table generated once in `std`. Identity conversions have no impl (no blanket `Convert[T,T]`; it would overlap every user impl under R-TRT-3).

**Explicit non-checked arithmetic (core intrinsics, named by R-RES-5 already):** `wrapping_add/sub/mul/neg`, `saturating_add/sub/mul`, `checked_add/sub/mul` returning `Result[ConvertError, T]`. Add the missing operators from F9: `<= >= && || ! %` and bitwise `& | ^ ~ << >>`. Shifts never panic on lost bits; a shift count at or above the width panics. `wrapping_*` is what CRC and hashing code needs (22.2 named this trigger).

**Byte-order accessors (library, on `Bytes`).** Replace `bytes_get_i16/i32/i64`, `bytes_get_be` and `widen` with generic forms keyed by the result type, so width and signedness cannot disagree (F1):
`get_be[T](borrow Bytes, off): T`, `get_le[T]`, `put_be[T](unique Bytes, off, v: T)`, `put_le[T]`, for `T` any fixed-width integer. `get_be[Int16]` sign-extends; the offset is checked (R-BYT-4) and a bad offset is a panic, not a Result. These sit on one core intrinsic, `bytes_get_raw(b, off, w): UInt64`, plus `trunc`. The current builtins stay until generics exist.

**Worked example.**

```
fn frame_len(b: borrow Bytes, p: Int): Result[ConvertError, UInt16] {
    let raw = get_be[UInt32](b, p);          // bad offset: panic (E1410)
    let n = try_convert[UInt16](raw)?;       // Err(Range) above 65535
    Ok(n)
}

fn total(a: UInt16, c: UInt16): Int {
    convert[Int](a) + convert[Int](c)        // each side widened; cannot fail
}
```

**Floats (lane 044 added `Float` to the prototype).** `Float` is the one 64-bit IEEE 754 type of layers 0 to 3 (`Float64` in the full language); docs/spec/STD_BUILTINS.md R-FLT-1 to R-FLT-10 are the rules. Decided there: `==`, `!=` and the orderings are IEEE (NaN is unordered); arithmetic never stops the program; `Int` and `Float` never mix without `float(n)` or `to_int(x)` (explicit, `to_int` is checked); printing is the shortest text that reads back, in the interpreter and in C alike (lane 161: an exact tie of the shortest digits rounds half to even in both). Lane 161 added `parse_float`, `bytes_parse_float`, `sqrt` and `abs` (`-lm` in the C link), `static NAME: Float`, Float fields in `decode` and `js_float_at`. Still open: fixed-width floats (`Float32`), `Decimal`, the transcendental functions (host libm parity, B-1xx), `-ffp-contract=off` (B-500), hashing. **The first decision was:** `Float64` has no `Eq`, `Hash` or `Ord` (so no `Map` key); `total_cmp` gives an order. `Int32 to Float64` is `Convert`; `Int to Float64` is `TryConvert` (exact only up to 2^53); `Float64 to Int` is `TryConvert` after an explicit `floor`/`round`, failing on NaN, infinity, out of range. IEEE arithmetic never panics.

**Cost.** Widening is a register extend; `try_convert` is one range compare and a branch; no allocation. Numeric types are plain, `Send`, `Counted`, and live in arenas freely.

## 2. Conversion traits

```
trait Convert[A, B]    { fn convert(self): B }                          // exists (R-RES-3)
trait TryConvert[A, B] { fn try_convert(self): Result[ConvertError, B] } // new, in std
enum ConvertError { Range, Format, Short }   // non-exhaustive (R-RES-6), an Error (R-RES-1)
```

`self` is `own`, no effects, a required body, as R-RES-3 fixes for `Convert`. Calls name the target the way `decode[T]` does: `convert[T](x)` and `try_convert[T](x)`; the compiler picks the impl by `(typeof x, T)` alone (R-TRT-4). The spelling belongs to the syntax round (30.2).

**`ConvertError` variants:** `Range` (value does not fit), `Format` (text or bytes malformed, e.g. bad UTF-8, non-digit), `Short` (input ended early). One error type keeps the trait at two parameters. A user who needs a richer error writes `impl Convert[ConvertError, MyErr]`, which `?` then uses (Q2 weighs a three-parameter form).

**How `?` uses them.** R-RES-3 stays as written: `?` calls `Convert` on the *error* only. `try_convert` is an ordinary call returning a `Result`; `try_convert[UInt8](x)?` then needs `Convert[ConvertError, E]` for the caller's error `E`, or `E == ConvertError`. The broker's `impl Convert[IoError, BErr]` is the pattern. No core change.

**Coherence.** R-TRT-2 (orphan): a user may write `Convert[Wire, Domain]` when either type is theirs; never `Convert[Int, UInt8]` (all three foreign). R-TRT-3 (no overlap) forbids a blanket `TryConvert` over every `Convert` pair, so a pair gets one impl of one trait; use `Ok(convert[B](x))` where a `Result` is needed. No chains: `A to C` through `B` is never searched (no implicit instance search, PRD).

**Collections.** No closures, so no `map`. `std` provides `convert_all[B](own Vec[A]): Vec[B]` and `try_convert_all[B]` (first error stops). Cost: one allocation, one pass.

**Derive (core, milestone 3).** Extend R-DER-1 with `Convert` and `TryConvert`: `derive Convert[Wire] for Domain` is accepted when `Domain` and `Wire` have the *same set of field names*, in any order, and each field pair is equal-typed or has a `Convert` impl; `derive TryConvert` accepts `TryConvert` field pairs too. It produces an ordinary impl (R-DER-1), so R-TRT-2 applies: the package must own one side. Different field sets are not derived; write the impl by hand. Sum types derive only between enums with identical variant names and payload shapes.

```
struct Wire   { id: Int32, name: Str }
struct Domain { id: Int64, name: Str }

impl Convert[Wire, Domain] for Wire {          // by hand today; derive later
    fn convert(self): Domain {
        Domain { id: convert[Int64](self.id), name: self.name }
    }
}
```

**Subsumption.** `widen(x)` is `convert[Int](x)` (R-BYT-8 is removed). The narrowing F1 asked for is `try_convert[UInt8](x)`. `parse_int` (F5) is `TryConvert[Str, Int]`. `str_from_utf8` (F4) is `TryConvert[Bytes, Str]`. Header decode (section 5) is a derived `TryConvert`-like `decode_at`. One mental model, no new builtin per pair.

**Ownership.** `self` is `own`; an impl on a `unique` source takes `unique self` and consumes it. Bytes to `Str` borrows and copies once, so it is the function `str_from_utf8(borrow Bytes)` rather than an impl.

## 3. Data structures

All library except `Vec` storage. "Counted" = immutable, shared by count; "unique" = one owner, mutated in place only through a `var` or `unique` parameter (R-BYT-1 generalised).

| Type | Kind | Ownership | Built how |
|---|---|---|---|
| `Bytes` | unique, fixed capacity | as today (R-BYT-1..6) | builtin, unchanged |
| `Vec[T]` | unique, growable (pointer, length, capacity; L5 (b)) | moves; `Send` iff `T: Send` | core builtin storage |
| `Slice[T]` | **mode, not a type**: `borrow Slice[T]` as a parameter only | R-OWN-5: borrows are never fields or type arguments | `vec_slice(borrow v, a, b)` returns `borrow[v] Slice[T]` (R-OWN-4); no copy |
| `Array[T]`, `View[T]` | counted immutable sequence and its counted slice (L5) | shared by count, shared bit on send | `freeze(own Vec[T])` moves the buffer, no copy |
| `[T; N]` | inline fixed array | value inside a record | later (section 7) |
| `Option[T]` | `enum Option[T] { None, Some(T) }` | as any enum | std, no core rule (Q8) |
| `Str` | counted immutable UTF-8, validated at construction (L5 calls it `String`) | counted | builtin, exists |
| `StrBuf` | unique builder over `Vec[UInt8]` | unique | std; `finish(own): Str` does no re-validation because only valid pieces were pushed |
| `Map[K,V]`, `Set[T]` | unique, library | `Send` iff parts are | std over `Vec` |

**No separate `Text` type.** `Str` is the validated text, `Bytes` the arbitrary buffer. `Str` offsets are byte offsets; `str_slice(s, a, b)` returns `Result` and fails with `Format` unless both lie on code point boundaries. No `Char` type until a milestone needs one.

**`Counted` marker.** Generic code cannot copy a `T` unless it is counted or plain. One clause: `Counted` is derived structurally from fields like `Send` (R-SND-3); `Vec[T]` is `Counted` never; `Array[T]` always; `Bytes`, resources, `Cell` never. `get` on a `Vec[T]` requires `T: Counted` and returns a retained copy; for unique `T`, `take`/`put` move the value out and back (this is also how a unique element is updated in place without closures, and why `Option` of a unique value needs the `match` move rule, F12, which 26.2 named as fired).

**Resources in containers.** `Vec[File]` and `Map[K, Conn]` are rejected in v1 (a new E0109-style error), because a container drop would have to close elements with failing `close` results (R-OWN-7). A pool is an actor owning each resource by name. Q4.

**Iteration: smallest story.** Today only `while`, `break` exist; no `continue`, no closures. Recommend: keep index loops (`while i < vec_len(v)`), and add exactly `for i in a..b { }` over `Int` (a..b exclusive; checked once, `a`/`b` evaluated once). It desugars to a `while`, keeps the loop-back-edge cancellation checkpoint, and removes the forgotten `i = i + 1` hang. Add `continue` in the same clause. No `for x in collection` until closures or an `Iter` trait exists; collections expose `len`, `at(i)`, and for `Map` `key_at(i)`, `value_at(i)`.

**Capacity and limits.** One rule for every buffer, matching `Bytes` (R-BYT-4, 27.3): an object larger than 2^28 bytes (256 MiB) is a run-time error, exit 1, E1410; `Vec` growth uses amortised doubling and hits the limit as a panic, not a `Result` (it is a program bug path like overflow). `Vec.with_capacity(n)` pre-sizes. A `Map` is two `Vec`s, so it carries the limit twice. Index out of range panics (E1410); never undefined behaviour.

**Map and Set: keys, hash, order.**
- Keys need `Eq` and `Hash` derived together over the same fields (R-DER-3). `Float64` has neither (section 1). `Bytes` and `Str` hash and compare by content. Keys are `Counted` or plain, since a map retains them.
- **Iteration is defined and deterministic: insertion order.** `Map` is a dense `Vec` of entries plus a hash index of positions. `remove` fills the hole with the *last* entry (so the order after a remove is a pure function of the operation sequence). Iteration is `key_at(i)`/`value_at(i)` for `i < len`. The simulator therefore sees the same order in every run. A `SortedMap[K,V]` needs `Ord` and is milestone 3.
- **Hash function and seed.** The default hasher is fixed and unkeyed so the same input hashes the same on every run and every shard (trace hashes stay stable, L3). A map fed attacker-chosen keys is built with `Map.seeded(seed)`, where the seed comes from the `Rand` effect, which the simulator makes deterministic. Trade-off: unkeyed hashing is exposed to collision attacks unless the user opts in.
- `get(borrow Map, borrow K): Option[V]` returns a retained copy of a counted `V` (one count bump, no data copy). Returning `Option[borrow V]` is impossible (R-OWN-5), which is why `get` is limited to `Counted` `V` and `take`/`put` serve the rest.

```
struct Span { off: Int, len: Int }

fn index_batches(b: borrow Bytes): Result[ConvertError, Vec[Span]] {
    var out: Vec[Span] = Vec.new();
    var p = 0;
    while p < bytes_len(b) {
        let n = convert[Int](get_be[UInt32](b, p + 8)) + 12;
        vec_push(out, Span { off: p, len: n });
        p = p + n;
    }
    Ok(out)                                  // moves the unique Vec out
}

fn count_by_topic(names: borrow Vec[Str]): Int {
    var m: Map[Str, Int] = Map.new();
    for i in 0..vec_len(names) {
        let k = vec_at(names, i);            // borrow[names] Str
        let c = match map_get(m, k) { Some(v) => v, None => 0 };
        map_put(m, k, c + 1);
    }
    map_len(m)
}
```

**Cost model.**

| Operation | Allocation | Copy | Check |
|---|---|---|---|
| `vec_push` | amortised doubling | existing elements on grow | length vs 2^28 bytes |
| `vec_at`, `vec_slice` | none | none (borrow) | index or range, panic |
| `freeze` | none | none (moves buffer) | none |
| `convert_all` | one `Vec` | one per element | per element |
| `Map.put/get` | grows entries and index | key and value move or count-bump | hash plus `Eq` on probe |
| `str_from_utf8` | one `Str` | one copy | full UTF-8 validation, O(n) |
| `StrBuf.finish` | none | none | none |

**Arena.** A `Vec[T]@a` buffer is bump-allocated in the arena (R-REG-1, L9); growth leaves the old buffer in the arena until block exit, so a push-heavy arena `Vec` can use up to twice its final size (hypothesis). Arena containers are not `Send`, cannot be retained, and cannot hold resources (R-REG-5). How `T@a` interacts with generic parameters is not decided in the calculus (unverified); stage 3 settles it. **Send:** `Vec`, `Map`, `Set`, `StrBuf` are `Send` iff their parts are, and move (R-SND-2); `Array`, `View`, `Str` share by count and set the shared bit; a `borrow Slice` is never Send (R-OWN-3).

**Errors.** Bad index, slice, offset, oversize buffer, overflow, divide by zero: panic, exit 1 (bug path). Narrowing, parse, bad UTF-8, short input, bad header: `Err(ConvertError)`. Missing key, empty `pop`: `None`.

## 4. Layout control for wire formats

Layout today: default struct layout is unspecified and may reorder (L3); declaration order is used for display and equality (22.1); `repr(c)` keeps declaration order and C padding for the C ABI (L7). That is memory layout and must not be confused with a wire format.

**Proposal: no second repr for memory; a `wire` type plus a registered format.** R-DER-4 and R-DER-5 already give `wire type` with a schema version, and pass each field's attributes, opaque, to the format's encoder. Add a std format `fixed` that registers the attributes `be`, `le`, and `len(n)` (a fixed count for `[UInt8; N]`):

```
wire type BatchHead @format(fixed, be) @schema(2) {
    base: Int64, length: Int32, epoch: Int32, magic: UInt8, crc: UInt32, attrs: Int16,
}                                            // 23 bytes, no padding, big-endian
fn read_head(b: borrow Bytes, p: Int): Result[ConvertError, BatchHead] {
    decode_at[BatchHead](b, p)               // Err(Short) if fewer than 23 bytes remain
}
```

Rules: fields in declaration order, no padding, only fixed-width integers, nested `fixed` wire types and `[UInt8; N]`; an explicit `le` on a field overrides the type default. `decode_at` and `encode_at` are generated by derive (R-DER-4); `Short` and `Range` come back as `ConvertError`. The 23 bytes above match the offsets the broker reads by hand (`p+16` magic, `p+17` crc, `p+21` attrs, broker.cm).

**Bytes views to records, without copying.** Honest answer: the header is *copied out* into a record (about 23 bytes, hypothesis: cheaper than building a pointer-plus-offset accessor object). Variable-length data is not copied: keep a `Span { off, len }` into the `Bytes`, or a `View` over a frozen buffer, and read it with `bytes_copy` only when it must leave the buffer. True zero-copy field accessors (derived `batch.base()` reading at a constant offset) are possible later as a derive; no benchmark yet says they matter. Writing is the reverse: `encode_at(unique Bytes, off, borrow T)` writes in place. The CRC stays a plain function over a range (`crc32c`).

**External formats and schema versions.** R-DER-4 requires `@schema(n)` and L11 says `Encode` writes the version on the wire. Kafka's format has no such prefix (its `magic` byte plays that role). The `fixed` format must therefore write *no* version and treat `@schema` as interface-file metadata only (unverified: L11 does not say; Q11).

## 5. Staged rollout

The order is set by what blocks the next piece. Unverified: the repo's milestone order beyond the first item; I read it from docs/plans/GOAL_STATUS.md "NEXT" and DECISIONS 28.3, 30.2.

| Stage | Milestone it serves | Contents | Needs generics? |
|---|---|---|---|
| **S0** now | G2/G3 reading of the broker (31.2) | Nothing in the language or in `broker.cm` changes before the pre-registered reading. This document only. | no |
| **S1** | Syntax round (30.2) and `.cai` rename | Operators `<= >= && || ! %` and bitwise; `exit: Never` (F11); hex and `_` literals; `convert[T]`/`try_convert[T]` as checker builtins for the integer table (retire `widen`, R-BYT-8); `wrapping_*/saturating_*/checked_*`; `ConvertError`; `get_be/put_be` per width as builtins; `str_from_utf8`, `parse_int`, `int_to_str`, `Str` concatenation (F4, F5); `for i in a..b` and `continue`. | no |
| **S2** | Memory gate (RC freeing, track 1b) and generics | User generics on functions and types (R-TRT-5); `Convert`/`TryConvert` become real traits with the std tables; drop of unique values at scope end (F10), which `Vec` needs; `Counted`; the `match` move rule (F12); `Vec[T]`, `Option[T]`, `StrBuf`; resources-in-containers error. Broker port v2 replaces its rescan with a `Vec[Span]` index (F6). | yes |
| **S3** | Backend (Cranelift/LLVM) comparison | `Map`/`Set` with defined order; `Array`/`View`; `convert_all`; derive `Convert`/`TryConvert`/`Ord`; `wire` type with the `fixed` format and `decode_at`; `[T; N]` inside wire types. | yes |
| **Later** | no milestone needs it | `Float64`, `decimal`, `SortedMap`, zero-copy field accessors, `for x in c` with an `Iter` trait, `Char`, arbitrary-precision integers (PRD 6.1). | |

What the broker needs, in order: width conversion (F1, S1), string building and parsing (F4, F5, S1), operators (F9, S1), a growable index (F6, S2), freed buffers (F10, S2). It does not need `Map`, `Set`, floats, or derive.

Concurrent data is not staged here: DECISIONS 34.5 put `Published[T]` and `Atomic[T]` with S2, and DECISIONS 116.252 moved them to after shard stage S-A (section 8).

## 6. Open questions for the architect (at most 12)

| # | Question | Recommendation | Trade-off |
|---|---|---|---|
| Q1 | Is `Int` a distinct type or an alias for `Int64`? | Alias. Removes a type and a conversion pair. | 14.13 names them separately; any later "Int is pointer-sized" idea is lost. |
| Q2 | `TryConvert[A,B]` with a fixed `ConvertError`, or `TryConvert[A,B,E]`? And spelling `convert[T](x)` versus a method? | Two parameters, fixed error, `convert[T](x)` (matches `decode[T]`). | Domain errors need an extra `Convert[ConvertError, MyErr]` impl; the three-parameter form makes call-site inference of `E` ambiguous (unverified: depends on the checker). |
| Q3 | Add the `Counted` marker (new core clause)? | Yes, derived like `Send`. | One more marker to learn; the alternative is generic functions that fail at instantiation, which breaks R-TRT-5 ("only operations the bounds promise"). |
| Q4 | Reject `Vec`/`Map` of resources in v1? | Yes. | No connection pool in a `Vec`; reversal when a real program needs one (then a `close_all` that returns the first error). |
| Q5 | `Map` order and hash seed: insertion order with swap-remove, unkeyed default hash, opt-in seed? | Yes. | Swap-remove reorders on delete (still deterministic); unkeyed hashing is attackable unless seeded. |
| Q6 | Extend the derive list (R-DER-1 is exactly four) with `Convert`, `TryConvert`, `Ord`? | Yes, at S3, not before. | Compiler work against the solo budget; hand-written impls work until then. |
| Q7 | Loops: only `for i in a..b` plus `continue`? | Yes. | No `for x in v`; index loops stay for collections until closures or `Iter`. |
| Q8 | `Option[T]` as an ordinary std enum? | Yes (layout niche is already in L4). | One more way to say "missing" beside `Result`; mitigated by `ok_or(Option, e): Result`. Needs the `match` move rule for unique payloads. |
| Q9 | One text type `Str` (no `Text`), `String` in docs/design/VALUE_LAYOUT.md renamed? | Yes. | Docs disagree today (`Str` in the calculus, `String` in L5 and NOT_IMPLEMENTED.md); one edit pass. |
| Q10 | Move sections 14c and 14d (about 1,000 words) out of the calculus to fund about 300 words of core? | Yes. | Fewer rules visible in one file; the checker rules (R-BYT-1/4/6) stay. |
| Q11 | `fixed` wire format writes no schema version; `@schema` only in the interface file? | Yes. | L11's "version on the wire" no longer holds for external formats; a mismatch is found by `api-diff`, not at decode. |
| Q12 | Floats out of scope until a milestone needs them; first decision is "no `Eq`/`Hash`/`Ord`"? | Yes. | Any future numeric workload (analytics, ML) waits; PRD 6.1 lists floats and `decimal` as intended. |

## 7. Reversal triggers

- `convert[T]` noise dominates review of the broker after S1: add a lossless-only coercion, never narrowing.
- `Counted` cannot be derived for some generic container: make `Vec` and `Map` counted-element-only.
- Header copy-out is a top cost in the Phase 3 allocations-per-request comparison: add derived zero-copy accessors.
- `Map` swap-remove order surprises a replay test: use tombstones with compaction.
- Unkeyed hashing is exploited, or the simulator needs per-run variation: make the seed mandatory.
- Moving 14c/14d hides a rule a validator then misses: restore it and raise the cap (25.5).
- A format needs padding or bit fields: convert to a wire type from a `repr(c)` type; do not grow `fixed`.
- Generics (S2) cost more than the budget allows: ship `Vec[Int]` and `Vec[Span]` as compiler-known instances.

## 8. Concurrent data

Lane 270, 2026-10-22, docs only. This is the concurrent-data section that DECISIONS 34.5 promised, as DECISIONS 116.252 (S1, S2 and S4) and docs/design/SHARED_STATE_DESIGN.md (sections 1, 4 and 9) fix it. Unlike sections 0 to 7 it records what is built as well as what is designed: G1 to G3 hold today and cite the runtime; G4 to G6 are the design of record for the deferred types. Runtime lines are cited as `path:N (symbol)` and were checked with `sed -n` on base bcfc2e0d. DECISIONS.md wins any conflict.

### 8.1 What v1 keeps: rungs 1 and 3

| Rung (34.1) | Form | v1 |
|---|---|---|
| 1 | Move a `unique` value: it has one owner, and a send moves it (R-SND-2) | Built |
| 2 | `Published[T]`: immutable counted snapshots with an atomic publish | Deferred until shard stage S-A (8.3) |
| 3 | An owner riverflow plus a channel, for state with invariants | Built |
| 4 | `Atomic[T]`, narrowed by 116.252 to a per-shard `Atomic[Int]` counter summed on read | Deferred until shard stage S-A (8.3) |
| 5 | `Guarded[T]`, a reader-writer lock | Out of v1 (34.5: stage S3) |

**Why two rungs are enough in v1** (116.252 S1). The runtime runs every riverflow on one OS thread. The only `pthread_create` outside runtime/tests/ is in the big-stack runner `rt_os_run_on_stack`, called from runtime/rt_main.h:247 (rt_os_run_on_stack). The portable layer always starts one thread with a large stack, runtime/os/portable/sys.h:50 (pthread_create), and waits for it at once, runtime/os/portable/sys.h:53 (pthread_join). The Linux layer does the same only in an AddressSanitizer build, runtime/os/linux/sys.h:40 (__SANITIZE_ADDRESS__), with runtime/os/linux/sys.h:59 (pthread_create) and runtime/os/linux/sys.h:62 (pthread_join); a normal Linux build switches to the large stack on the same thread, runtime/os/linux/sys.h:80 (makecontext). So riverflows still run on one OS thread: no data race between riverflows can happen, and no hardware memory order has anything to order. The language rules already exclude shared mutable data: no mutable global state (R-SND-7), a value crosses only if it is `Send` and a `Cell` never is (R-SND-1), and a counted immutable value is shared by count (R-SND-2).

Two example shapes, both rung 3.

(a) The std/sync token mutex: `mx_new` (std/sync.cm:112) puts one token in a `Channel[Int]` of capacity 1, `mx_lock` (std/sync.cm:120) receives it, and `mx_unlock` (std/sync.cm:126) sends it back. It orders sections of riverflows and protects no data: at one thread there is no shared mutable data to protect (R-SND-7). This is backlog item B-209.

(b) The owner counter, the shape of the probe in SHARED_STATE_DESIGN section 3: the rung-3 form of an `Atomic[Int]` counter. Workers send increments; only the owner touches the total.

```
fn owner(inc: Channel[Int], done: Channel[Int], n: Int) with Suspend {
    var total = 0;
    var i = 0;
    while i < n {
        total = total + recv(inc);
        i = i + 1;
    }
    discard send(done, total);
}

fn worker(inc: Channel[Int], k: Int) with Suspend {
    var i = 0;
    while i < k {
        discard send(inc, 1);
        i = i + 1;
    }
}

pub fn main() with Spawn, Suspend {
    let inc = channel(4, Block);
    let done = channel(1, Block);
    spawn owner(inc.clone(), done.clone(), 120);
    spawn worker(inc.clone(), 60);
    spawn worker(inc, 60);
    print("total", recv(done));
}
```

The program prints `total 120` in the interpreter, with `--seed 7` and with `--run-c` (verified: the program above, run as scratch/s270/p1_owner_counter.cm with a release caiman-proto built from the code of bcfc2e0d; the seeded run's trace hash is af1cae78894385f2). State with an invariant needs this rung at any shard count: in the broker the offset order, the index order and the file order must stay in step, and an atomic `next` would split them (SHARED_STATE_DESIGN section 3).

### 8.2 Memory model: G1 to G6

These are the guarantees of 116.252 S2 (SHARED_STATE_DESIGN section 4). G1 to G3 hold today; G4 to G6 apply only when the deferred types are built.

| Id | Guarantee | Runtime operation | State |
|---|---|---|---|
| G1 | **Hand-off.** A channel send happens before the matching receive, so a moved `unique` value arrives whole. | N = 1: runtime/rt_chan.h:107 (rt_chan_send) copies the value into the channel ring with plain stores, through runtime/rt_chan.h:38 (rt_chan_push), and runtime/rt_chan.h:61 (rt_chan_pop) copies it out; program order on the one thread orders the two. N > 1: the release store of `seq` in the cross-shard ring and the consumer's acquire load (RUNTIME_DESIGN 3). | Built at N = 1; N > 1 is design (S-A) |
| G2 | **Shared before visible.** Every node reachable from a sent counted value has its shared bit set before another shard can see the value. | runtime/rt_rc.h:131 (rt_share) runs the walk runtime/rt_rc.h:118 (rt_share_run), which sets the bit at runtime/rt_rc.h:122 (RT_F_SHARED). The generated C calls the share glue before the send (prototype/src/cgen.rs:4707-4712) and for a counted spawn argument (prototype/src/cgen.rs:5178-5179). | Built (the walk); the cross-shard store is S-A |
| G3 | **Counts.** A shared retain is a relaxed `fetch_add`; a shared release is an `acq_rel` `fetch_sub`, so the holder that drops the last count sees every other holder's earlier accesses before the drop glue runs. A node with no flags counts with a plain increment and decrement. | runtime/rt_rc.h:34 (rt_retain_slow), with runtime/rt_rc.h:36 (__ATOMIC_RELAXED); runtime/rt_rc.h:52 (rt_dec_slow), with runtime/rt_rc.h:54 (__ATOMIC_ACQ_REL); plain counts in runtime/rt_rc.h:40 (rt_retain) at runtime/rt_rc.h:44 (++h->count) and in runtime/rt_rc.h:67 (rt_dec_push) at runtime/rt_rc.h:71 (--h->count). These two `__atomic` operations are the only ones in runtime/ outside runtime/tests/ (grep). | Built |
| G4 | **Publish and snapshot.** A reader sees the old version or the new one, always whole, never a mix; the versions of one cell are totally ordered, and one riverflow never sees an older version after a newer one. | Design: the writer builds T, shares it (G2), takes one cell count, then does a release store of the pointer and of a 64-bit version; the reader does an acquire load of the pointer, then a retain (G3). | Deferred: the `Published` at one shard build lane |
| G5 | **Safe reclamation.** A replaced version is freed only after every reader that may have loaded it has taken its retain. | Design: a deferred release at a quiescent point, the shard's dispatch boundary; an idle shard counts as quiescent. Without it, at more than one shard, a writer can drop the last count between a reader's load and its retain: a use after free. At N = 1 that window does not exist. | Deferred: the `Published` at more than one shard build lane (needs stages S-A and S-C) |
| G6 | **Counter.** An `Atomic[Int]` add is never lost; a read returns a value between the counter's sum when the read starts and its sum when it ends; a read is not a snapshot across counters. | Design: one slot per shard on its own cache line, written only by that shard (a relaxed load, an add and a relaxed store, no read-modify-write instruction); a read is the sum of N relaxed loads. | Deferred: the `Atomic[Int]` counter build lane |

Per DECISIONS 34.2 and 116.252 S2, every publish, snapshot, add and read is a scheduler event that performs `Suspend`: the seeded simulator may switch there (the default schedule does not), no operation blocks a thread, and the operation is recorded for replay, a fourth nondeterminism source for RUNTIME_DESIGN 7.

**Not kept** (116.252 S2 and SHARED_STATE_DESIGN section 4): sequential consistency for user operations; acquire and release semantics for `Atomic` (an `Atomic` guards no other data); compare-and-swap; `Atomic` of anything but `Int`. The only release and acquire that users rely on are G4's, and they happen inside the runtime.

The operation names in the design are `published(v)`, `p.publish(v)`, `p.snapshot()`, `atomic_int(n)`, `a.add(k)` and `a.read()` (SHARED_STATE_DESIGN section 6); they are design names, not built. The checker rejections for the deferred types are in SHARED_STATE_DESIGN section 4.1: the existing E0401, E0403, E0407 and E0301, and E0409, which is proposed for the first `Published` build lane and is not added (error codes would go from 106 to 107 of 120 when it is built).

### 8.3 Reversal trigger

The reversal trigger in 116.252 reads: "a commit on main runs a riverflow on a second OS thread (shard stage S-A merged: a `pthread_create` in runtime/ outside runtime/tests/ other than the big-stack runner, or a test run with `CAIMAN_SHARDS=2`)". Then the `Published` at one shard and the `Atomic[Int]` counter build lanes are queued, and `Published` at more than one shard follows stage S-C. The second trigger, also from 116.252, reads: "a program in broker/ or bench/ needs one value read by riverflows on two or more shards and its owner round trip costs at least 10 percent of instructions:u per request at two shards (paired runs, 87.2)"; then the `Published` at one shard lane goes first. This section names the build lanes of 116.252 S4 by content, not by number, because their numbers are also used by other lanes. Backlog items B-209 and B-081 stay open with this trigger in their notes.

### 8.4 Where the rest is

- docs/design/SHARED_STATE_DESIGN.md: the broker use-case test (section 3), the full memory model (section 4) and the rejection table (section 4.1), scheduler and replay (section 5), the surface (section 6), the alternatives (section 7), the build lanes (section 8) and the trigger (section 9). Its runtime line numbers are those of commit 7ba50946; the lines in this section were checked on bcfc2e0d.
- DECISIONS 34.1 to 34.5 (the ladder, its restrictions and the rollout) and DECISIONS 116.252, which changes the timing of 34.5: `Published` and `Atomic` move from S2 to after shard stage S-A and, as builtins, are not gated by generics.
