# Value layout review (D-C)

Status: unclear
Area: design
Covers: runtime, prototype/src/cgen.rs, prototype/src/layout.rs

**Status:** proposal for owner confirmation, 2026-10-10. For DECISIONS.md round 4 item 9 and round 11 (D-C, 13.7). **Supersedes:** nothing.
**Authority:** DECISIONS.md wins any conflict. Inputs: round 4 item 9; round 5 items 2, 3, 16; D30; docs/design/DATA_INFRA_VISION.md section 4; docs/spec/CORE_CALCULUS.md.

**Conventions.** No benchmark figures. Performance claims are labelled *hypothesis*. Unchecked facts are marked (unverified). Sizes assume 64-bit targets. Each decision lists question, alternatives, choice, reasoning, reversal trigger, test. Tests marked **B** are blocking (five at most); the rest are notes. Nothing here has been run.

---

## L1. Object header shape

- **Question:** what starts every counted heap object?
- **Alternatives:** (a) 8-byte count word only; (b) 16 bytes: count word plus type-descriptor pointer; (c) 12 bytes with a 32-bit descriptor id.
- **Choice:** (b). Word 0 = 32-bit count + 32-bit flags. Word 1 = pointer to a per-type descriptor (size, field offsets, drop glue, schema id, stability class). Heap objects are 16-byte aligned.
- **Reasoning:** round 4 drafted this. A descriptor lets drop, debugging, and `Encode` work without per-type copies, and lets simulator traces name types.
- **Reversal trigger:** header overhead is a top cost in the Phase 3 allocations-per-request comparison (hypothesis: small objects dominate); then try (c).
- **Test (B):** golden layout test: `size_of`, `align_of`, and field offsets for a fixed type set match a checked-in table.

## L2. Count word and the shared bit

- **Question:** what selects atomic counting?
- **Alternatives:** (a) always atomic; (b) separate local and shared types; (c) one header, one flag bit.
- **Choice:** (c), per round 4. Flag bit 0 `shared`, set when a counted immutable value is first sent, or captured by a spawn (R-SND-2, round 14.2 and 17.1). Clear: plain increments. Set: atomic. Bit 1 `immortal` for static data. Count overflow panics the shard, never wraps.
- **Reasoning:** a `unique` send moves its sole handle, and a counted value sent across shards turns atomic at that moment, so a plain count is never touched by two threads. Cost is a branch per retain and release; hypothesis: cheaper than atomics everywhere.
- **Reversal trigger:** the branch costs more than type-directed code (b) on hot paths, or a path lets a count with the shared bit clear reach two shards.
- **Test (B):** under the simulator and a thread sanitizer, 8 shards retain and release one shared-bit value: no race, final count 1. A compile-fail test covers sending a counted value into a `Channel[unique T]` (E0402).

## L3. Field order and padding

- **Question:** are fields in declaration order?
- **Alternatives:** (a) always; (b) compiler may reorder, except pinned types; (c) always reorder.
- **Choice:** (b). Default layout is unspecified and may sort by decreasing alignment. `repr(c)` types (L7) keep declaration order and C padding. Padding is always zeroed.
- **Reasoning:** reordering is invisible to safe code and saves space (hypothesis). Zeroed padding keeps hashes and trace hashes deterministic.
- **Reversal trigger:** reordering makes `Encode` or debug output vary by compiler version beyond what the golden table holds.
- **Test:** two builds of the same inputs give byte-identical object dumps; a poison-fill test shows zero padding.

## L4. Enum tags and niches

- **Question:** how are enums and `Option` stored?
- **Alternatives:** (a) tag word always; (b) smallest integer tag; (c) (b) plus niches (null reference means `None`).
- **Choice:** (c). Tag is u8, u16, or u32, first in the object, numbered from 0 in declaration order. `Option[T]` over a non-null reference or a type with spare bit patterns adds no byte. Variants of any serialized or C-visible enum are append-only, so non-exhaustive error enums (round 4 item 5) never renumber.
- **Reasoning:** `Option` and `Result` are everywhere; size matters (hypothesis). Append-only ties to D-D.
- **Reversal trigger:** a niche soundness bug, or two niche sources conflict.
- **Test:** `size_of(Option[Ref]) == size_of(Ref)`; add a variant, decode old bytes unchanged. Note, not blocking (covered by L1).

## L5. Strings and byte buffers

- **Question:** representation of `Bytes`, `String`, `unique Buf`, `view`?
- **Alternatives:** (a) header plus inline data; (b) header plus pointer to a separate buffer.
- **Choice:** immutable `Bytes` and `String` use (a): header, 8-byte length, data, one allocation. `String` is UTF-8, validated at construction. Growable `unique Buf` uses (b) (pointer, length, capacity). A `view` (round 4 item 1b, C) is a counted slice: owner pointer, offset, length. A `borrow` is a bare pointer and length with no count, valid for the call.
- **Reasoning:** one allocation helps locality and free cost (hypothesis); the counted owner lets broker fetch responses outlive the call.
- **Reversal trigger:** substring-heavy code needs frequent copies.
- **Test:** under an address sanitizer, slicing, concatenation, and `view` never read freed memory; invalid UTF-8 returns an error.

## L6. Arrow-compatible column buffers

- **Question:** do column types use the Arrow layout in memory?
- **Alternatives:** (a) private layout, copy to Arrow at the edge; (b) Arrow layout in memory; (c) own format.
- **Choice:** (b), for column types in the data library only. Validity bitmap, offsets, values, 64-byte aligned, in one counted object. Arrow C Data Interface export passes pointers plus a release callback, no copy (round 4 item 7). Ordinary structs are not columnar.
- **Reasoning:** D-C: column layout is a data format, and changing it breaks stored segments and tool exchange. The release callback decrements the count on the owning shard (L10).
- **Reversal trigger:** an Arrow spec change breaks a type we need (unverified: spec stability policy), or a kernel needs a layout Arrow lacks.
- **Test (B):** interop with a reference Arrow implementation (version pinned) in both directions through the C Data Interface; validity and offset bytes compare equal.

## L7. Stability across the C ABI

- **Question:** which layouts may foreign code rely on?
- **Alternatives:** (a) everything; (b) nothing, handles only; (c) a marked subset.
- **Choice:** (c). **Stable:** integers and floats; `repr(c)` structs; fieldless enums with explicit integer tags; Arrow C Data Interface structs; pointer plus length pairs. **Not stable:** the header, default-layout structs and enums, niche-encoded `Option`, `String`, `Bytes`, `view`, closures, channels, and linear resources. These cross only as opaque handles or by copy into a stable type. `lang audit` lists `repr(c)` uses; `api-diff` flags changes.
- **Reasoning:** a small stable set can be kept for years; the rest stays free to change.
- **Reversal trigger:** a real foreign library needs a layout outside the set.
- **Test (B):** a C program built against a generated header exchanges each stable type; the compiler rejects a non-stable type in a foreign signature.

## L8. Linear resources

- **Question:** header and count for files, sockets, leases?
- **Alternatives:** (a) counted; (b) single owner, no count.
- **Choice:** (b), per round 5 item 2 and R-OWN-7. A plain struct with the OS handle and a state byte; no count, no shared bit. Cannot be sent as a counted value. The shard keeps a per-scope list so cancellation or panic closes them (unverified: exact path belongs to the cancellation design).
- **Reasoning:** a count would allow shared ownership of a descriptor, which round 5 rejected.
- **Reversal trigger:** a case needs sharing; the answer is a manager object, not a count.
- **Test:** compile-fail for E0107 and for copying or sharing a resource; a runtime test closes exactly once under injected cancellation.

## L9. Arena objects

- **Question:** does an arena object carry a header?
- **Alternatives:** (a) full header, count unused; (b) no header; (c) descriptor word only.
- **Choice:** (c). `T@a` objects carry the descriptor word, no count, no flags. They are not `Send` and cannot be retained (R-REG-2), so no count is needed. Arena columns are not exported to C; export copies into a counted buffer.
- **Reasoning:** saves a word per object (hypothesis); (b) would hurt debugging and generic code.
- **Reversal trigger:** generic code over `T` and `T@a` costs more code size than the saved words are worth.
- **Test:** compile-fail for E0202; with a poisoning allocator, all pages return at block exit on return, `?`, cancellation, and panic.

## L10. Moves across shards

- **Question:** whose memory is freed, and where?
- **Alternatives:** (a) copy to the receiver's heap; (b) transfer pointer, free on the owning shard; (c) free on the receiver.
- **Choice:** (b), per round 5 item 3. The allocation records its owning shard; a release from another shard enqueues the block on a per-shard return queue. A shared-bit value is freed by whichever shard drops the last atomic count, through the same queue (unverified: the allocator is not designed yet).
- **Reasoning:** matches the decision and avoids copying; the return queue is one more mechanism to test.
- **Reversal trigger:** the queue dominates cost or grows without bound in the Phase 3 comparison (hypothesis).
- **Test (B):** a simulator test sends many objects between shards and drops them far side; every block returns to its owner and live bytes return to baseline.

## L11. Schema version tagging (D-D)

- **Question:** where does the version live?
- **Alternatives:** (a) in the in-memory header; (b) in serialized form only; (c) self-describing formats.
- **Choice:** (b). Heap objects carry no version. `Encode` writes the explicit `@schema(n)` version (R-DER-4), plus a shape hash as an integrity check (unverified), once per message or segment; interface files record both. Derived `Decode` accepts only the declared version; older versions decode only through an `Upcast` impl (R-DER-6), and an unknown id returns a typed error. `api-diff` fails a non-append-only schema change unless a migration is declared. Classification is part of the schema.
- **Reasoning:** the cost lands only on stored and wire data.
- **Reversal trigger:** per-message ids are too large for small messages (hypothesis); move to a per-stream id.
- **Test:** keep encoded fixtures from version N; the N+1 build decodes them all; a deliberately breaking change fails `api-diff`.

---

## L12. Arena size model (R-REG-6 to R-REG-8)

- **Question:** what does an arena's byte budget charge for one allocation?
- **Choice:** a fixed table, the same in both engines (`prototype/src/layout.rs`). It is an accounting model, not the C layout: a struct value in the C backend is a copy, and the 16-byte header below is charged but not stored. Every allocation is rounded up to a multiple of 8.

| Item | Charge (bytes) |
|---|---|
| Struct header (`T.new_in`) | 16 |
| Int, Int64, UInt64 / Int32, UInt32 / Int16, UInt16 / Int8, UInt8 | 8 / 4 / 2 / 1 |
| Bool / Unit | 1 / 0 |
| Str or Bytes field, written directly in `new_in` | 16 plus its length |
| Str or Bytes inside an enum, Result or Cell | 16 (header only) |
| Arena field (`T@`, `T@a`, `arena`), a struct or enum held by name, Channel, riverflow handle | 8 |
| `Cell[T]` field | 8 plus the charge of T |
| Enum or Result field | 8 plus the largest payload |
| `bytes_new_in(a, n)` | 16 plus n |
| `Classified[T]` anywhere above (lane 351, DECISIONS 117.351 D3) | the charge of `T`: the wrapper is erased at run time, so a `Classified[Str]` field is 16 plus its length |

- **Reasoning:** a fixed table is deterministic and both engines can check it. Only direct Str and Bytes fields need their length read at run time.
- **Reversal trigger:** a measured run shows the table misses a cost by more than 2 times (channel buffers are not counted yet; they are out of scope).
- **Test:** interpreter unit tests (`arena_budget_tests`), rule tests reg_6 to reg_9, and the differential programs `arena_budget_1` to `6`.

## Summary

Decisions: L1 to L12 as above. Blocking tests (five): L1, L2, L6, L7, L10. Open and unverified: allocator design (L10), resource cleanup path (L8), Arrow spec stability (L6).
