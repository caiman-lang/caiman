# std/iter and std/par: Zero-GC Fused Pipelines, Grouping, Sorting & Deterministic Parallelism

Status: current
Area: std
Covers: std/iter.cm, std/par/par.cm

One-line child sentence: `std/iter` fuses collection chains into one allocation-free loop, and `std/par` runs pure work across cores with bit-exact tree reductions or bounded `Context`-aware I/O.

`std/iter` provides compile-time stream fusion over collections and ranges, lowering multi-stage pipelines into a single flat C11 `while` loop with zero intermediate `Vec` allocations, zero vtables, and zero runtime closure objects. `std/par` (`package = "par"`, `layer = 3`, `depends = ["std", "ctx", "syncx"]`, `shared = ["std", "ctx", "syncx"]`) builds on defunctionalized escaping closures (`Fn$<hash>`), `std/ctx`, and `std/syncx` `ErrGroup` to provide deterministic data-parallel reductions and bounded effectful scatter-gather.

## 1. `std/iter`: Sources, `SizeHint` Algebra & Loop Fusion

`Iter[A]` and `Iter2[A, B]` are compile-time fused stream views rather than heap-allocated iterator objects. Every pipeline must end in a terminal consumer or a `for x in src` loop; leaving an iterator expression unconsumed fails compilation with `E1417`.

### 1.1 Supported Sources and `SizeHint` Lattice

| Source | Element Type | Static `SizeHint` | Ownership & Borrowing |
|---|---|---|---|
| `Vec[T]` | `T` (copy or `borrow[src] T`) | `Exact(vec_len(src))` | Lends `src` across the fused loop (`E0118` if mutated or moved in body). |
| `Slice[T]` / `Slice` | `T` / `Int` (`UInt8` widened) | `Exact(slice_len(src))` | Second-class borrow rooted at slice owner (`E0104` / `E0202`). |
| `Bytes` | `Int` (`0..255`) | `Exact(bytes_len(src))` | Lends `src` across the loop (`E0118`); `RangeFact::LoopBound` eliminates inner `Check::Bounds`. |
| `a..b` | `Int` | `Exact(max(0, b - a))` | Half-open integer range `[a, b)`. |
| `Map[K, V]` | `.keys() -> K`, `.values() -> V`, `.entries() -> Pair[K, V]` | `Exact(map_len(m))` | Iterates SwissTable v2 dense entries in insertion order. |
| `Option[T]` | `T` | `AtMost(1)` | Yields `1` item on `Some(x)` and `0` on `None`. |
| `Result[ErrT, T]` | `T` | `AtMost(1)` | Yields `1` item on `Ok(x)` and `0` on `Err(_)`. |
| User `Seq` shape | Return type `T` of `.at(i)` | `Exact(src.len())` | Requires `len(borrow self): Int` and `at(borrow self, i: Int): T`. |

The `SizeHint` lattice orders `Exact(N) < AtMost(N) < Unknown`. Terminal consumers use `SizeHint` to size outputs once without geometric growth whenever `Exact(N)` holds.

### 1.2 All 17 Lazy Fused Stage Adapters

| Adapter | Effect Behavior | Lowered Loop Behavior | `SizeHint` |
|---|---|---|---|
| `map(f)` | Propagates `E` from `f` | Inlines `f(x)` into loop body | Preserved |
| `filter(pred)` | Propagates `E` from `pred` | Wraps downstream stage in `if pred(x) { ... }` | `Exact(n) -> AtMost(n)` |
| `filter_map(f)` | Propagates `E` from `f` | Matches `f(x)` on `Some(y)` inline | `Exact(n) -> AtMost(n)` |
| `flat_map(f)` | Propagates `E` from `f` | Splices inner source loop inside outer body | `Unknown` |
| `flatten()` | Pure | Equivalent to `.flat_map(x => x)` | `Unknown` |
| `scan(init, f)` | Propagates `E` from `f` | Hoists `var __st = init`; breaks on `None` | `Exact(n) -> AtMost(n)` |
| `take(n)` | Pure | Hoists remaining counter or clamps random-access bound | `Exact(min(m, max(0, n)))` |
| `take_while(pred)` | Propagates `E` from `pred` | Breaks out of fused loop when `!pred(x)` | `Exact(n) -> AtMost(n)` |
| `skip(n)` | Pure | Advances index in `O(1)` when stateless, else skips `n` | `Exact(max(0, m - max(0, n)))` |
| `skip_while(pred)` | Propagates `E` from `pred` | Hoists `var __drop = true` gate | `Exact(n) -> AtMost(n)` |
| `step_by(step)` | Runtime `E1410` if `step <= 0` | Advances by `step` (`O(1)` on random-access sources) | `Exact((m + step - 1) / step)` |
| `enumerate()` | Pure | Produces `Iter2[Int, A]` feeding `(i, x) => ...` with `0` tuple boxing | Preserved |
| `zip(other)` | Pure | Lockstep dual cursors producing `Iter2[A, B]` (`0` tuple boxing) | `min(hint_a, hint_b)` |
| `chain(other)` | Pure | Two sequential loops into one shared consumer sink | `checked_add(hint_a, hint_b)` |
| `chunks(size)` | Runtime `E1410` if `size <= 0` | Zero-copy `Slice[T]` windows of up to `size` elements | `Exact((n + size - 1) / size)` |
| `windows(size)` | Runtime `E1410` if `size <= 0` | Zero-copy sliding `Slice[T]` windows of `size` elements | `Exact(max(0, n - size + 1))` |
| `inspect(f)` | Propagates `E` from `f` | Invokes `f(x)` inline and forwards `x` unchanged | Preserved |

### 1.3 Scalar, Fallible & Short-Circuiting Consumers

- **Folds & iteration:** `fold(init, f)`, `reduce(f)`, `for_each(f)`.
- **Fallible early-exit folds:** `try_fold(init, f)`, `try_fold_ctx(ctx, init, f)`, `try_reduce(f)`, `try_for_each(f)`.
  - Inside a `Result`-returning lambda passed to `try_*`, `?` lowers through a lambda-scoped `TryBlock` so early errors exit only the current step and break cleanly out of the fused loop. Writing `?` inside a non-`Result` lambda fails compilation with `E0502`.
  - `try_fold_ctx` polls `ctx_check(ctx)` on every iteration before invoking `f`, converting `CtxErr` via `Convert[CtxErr, ErrT]` and unwinding immediately on cancellation or deadline expiry with zero leaked resources.
- **Aggregates & search:** `count()`, `sum()`, `product()`, `min()`, `max()`, `min_by_key(key_fn)`, `max_by_key(key_fn)`, `find(pred)`, `find_map(f)`, `any(pred)`, `all(pred)`, `position(pred)`.

### 1.4 SwissTable v2 Grouping, Stable Sorting, `to_vec` & `collect_in`

- **SwissTable v2 grouping (`partition`, `group_by`, `count_by`, `index_by`, `to_map`):**
  - Uses the SwissTable v2 layout in `std/data.cm` (`impl Encode for Str` enables `Str` keys alongside scalar `Hash + Eq + Encode` keys).
  - When `SizeHint` is `Exact(N)` or `AtMost(N)` (`N <= 4096`), tables pre-size to `next_pow2(max(8, 2 * min(N, 4096)))`.
  - `group_by` lowers `Map[K, Vec[A]]` to a flat CSR/linked-bucket carrier (`0` per-group `Vec` allocations during grouping) and materializes `Option[Vec[A]]` on `.get(k)`.
  - `Classified[T]` lacks `Hash`, `Eq`, `Ord`, and `Encode`, rejecting unhashed PII grouping or key sorting at compile time with `E0601` / `E1401`.
- **Stable sorting (`sort_by`, `sort_by_key`):**
  - Uses a stable `O(N log N)` mergesort preserving relative order of equal keys.
  - `sort_by_key` rejects `Float` and `Classified[T]` keys (`E0601` / `E1401`); `sort_by` accepts `cmp: fn(A, A): Ordering with E`.
- **Materialization (`to_vec`, `collect_in(arena)`):**
  - `to_vec()` with `SizeHint::Exact(N)` performs a single allocation (`alloc_grow == 0`, and `0` allocations when `N == 0`); `AtMost(N)` / `Unknown` grow dynamically without over-allocating sparse filters.
  - `collect_in(a)` requires an in-scope `arena` identifier (`E0201` otherwise), rejects `Resource` elements (`E0205`), and allocates backing storage from `rt_arena_alloc_raw` (`0` OS `malloc` calls, deterministic arena budget enforcement). Its `Vec[A]@a` region type prevents escaping the `arena` block (`E0202`).
- **Bounds check elimination & `E1417`:**
  - `mono::fuse_chains` emits canonical `while __i < len` loops carrying `RangeFact::LoopBound` so `mir_opt` eliminates inner `Check::Bounds` on `Vec`, `Slice`, and `Bytes` pipelines.
  - Any unconsumed `Iter[A]` or `Iter2[A, B]` value is rejected with `E1417` (`docs/spec/ERROR_CODES.md`).

---

## 2. `std/par`: Defunctionalized Closures & Deterministic Parallelism

### 2.1 Defunctionalized Escaping Closures (`Fn$<hash>`)

When a lambda or named function escapes into a variable, struct/enum field, `Vec`, `Channel`, `Registry`, or `spawn` worker (`std/par`):

- The compiler synthesizes a tagged `enum Fn$<hash>` (one variant per flowing lambda/function, zero C function pointers) and a direct `match`-dispatch helper `Fn$<hash>$call`.
- `Send` is derived structurally from every capture field across all variants; capturing a non-`Send` value (`Cell`, foreign `Handle`, `Raw`) fails with `E0403`.
- Escaping closures capturing `unique` values produce a `unique enum Fn$<hash>` once-closure where a second invocation fails with `E0102`; mutable `var` captures in escaping closures are rejected (`E0112` / `E0403`).

### 2.2 Package Layout & Public API (`std/par/par.cm`)

Manifest (`std/par/caiman.toml`): `package = "par"`, `layer = 3`, `depends = ["std", "ctx", "syncx"]`, `shared = ["std", "ctx", "syncx"]`, `exposes = ["*"]`.

```caiman
struct RetryPolicy {
    max_attempts: Int,
    initial_backoff_ms: Int,
    max_backoff_ms: Int,
}

pub fn par_map[A: Send, B: Send](xs: borrow Vec[A], f: fn(A): B): Vec[B] with Spawn, Suspend
pub fn par_filter[A: Send](xs: borrow Vec[A], pred: fn(A): Bool): Vec[A] with Spawn, Suspend
pub fn par_reduce[A: Send](xs: borrow Vec[A], f: fn(A, A): A): Option[A] with Spawn, Suspend
pub fn par_fold[A: Send, Acc: Send](
    xs: borrow Vec[A],
    identity: fn(): Acc,
    seq_fold: fn(own Acc, A): Acc,
    combine: fn(own Acc, own Acc): Acc
): Acc with Spawn, Suspend

pub fn par_map_io[A: Send, B: Send, ErrT: Send, E](
    ctx: borrow Context,
    max_concurrency: Int,
    items: borrow Vec[A],
    f: fn(Context, A): Result[ErrT, B] with E
): Result[ErrT, Vec[B]] with E, Spawn, Suspend, Clock

pub fn par_map_io_retry[A: Send, B: Send, ErrT: Send, E](
    ctx: borrow Context,
    max_concurrency: Int,
    policy: RetryPolicy,
    items: borrow Vec[A],
    f: idempotent fn(Context, A): Result[ErrT, B] with E
): Result[ErrT, Vec[B]] with E, Spawn, Suspend, Clock, Rand
```

### 2.3 Pure Data-Parallel Semantics & Canonical Tree Reduction

- **Compile-time purity & thread safety:** Callbacks on `par_map`, `par_filter`, `par_reduce`, and `par_fold` have an empty `with` effect set (`E0301` on any effectful callback) and require `Send` elements and captures (`E0403` on non-`Send` captures).
- **Canonical chunk size (`1024`) & inline fast path:**
  - `_par_threads()` reads `CAIMAN_PAR_THREADS` (default `1` in C when unset; `4` in the interpreter/MIR runner when unset).
  - When `N <= 1024 || _par_threads() <= 1`, `par_*` executes inline with zero `spawn` calls and zero `Channel` allocations.
  - When `N > 1024 && _par_threads() > 1`, input slices into `K = ceil(N / 1024)` owned `1024`-element chunks processed by at most `min(threads, K)` concurrent riverflows.
- **Bit-exact binary-tree reduction:**
  - Both the single-thread inline path (`N > 1024 && _par_threads() == 1`) and the multi-worker path (`_par_threads() > 1`) reduce chunk partials `0..K` in a fixed pairwise binary tree: `partials'[j] = combine(partials[2 * j], partials[2 * j + 1])`, carrying an odd tail element unchanged to the next level.
  - Under `-ffp-contract=off`, `Float` reductions produce identical `float_bits` across `CAIMAN_PAR_THREADS` in `{1, 2, 4, 8}` and across `--seed` schedules.

### 2.4 Bounded `Context`-Aware Scatter-Gather (`par_map_io`, `par_map_io_retry`)

- **Bounded concurrency:** `max_concurrency < 1` fails immediately with `Err(convert(SyncxErr::InvalidConfig))` (`Convert[SyncxErr, ErrT]`). Active workers are bounded by `errgroup_with_limit[ErrT](ctx, max_concurrency)` from `std/syncx`.
- **Input order & sibling cancellation:** Completed values are tagged with their original input index and assembled in exact `0..N` order. On the first worker `Err(e)` or parent `Context` deadline/cancel, `ErrGroup` fires the group `CancelToken` (`errgroup_ctx(eg)`), wakes siblings, joins all active workers (`errgroup_wait(eg)`), and returns the first `Err` with zero leaked linear resources.
- **Compile-time idempotency & retry (`par_map_io_retry`):** Requires `idempotent fn` on `f` (`E0408` if `f` performs `Clock`, `Rand`, or calls a non-idempotent function). Validates `RetryPolicy` (`max_attempts >= 1`, `initial_backoff_ms >= 0`, `max_backoff_ms >= 0`) and performs bounded exponential backoff (`initial_backoff_ms` doubled up to `max_backoff_ms`), polling `ctx_is_done(gctx)` on every yield so cancellation interrupts retry sleep promptly.

## 3. Related Specifications

- [ERROR_CODES.md](ERROR_CODES.md) (`E0102`, `E0201`, `E0202`, `E0205`, `E0301`, `E0303`, `E0403`, `E0408`, `E0502`, `E0601`, `E1401`, `E1417`)
- [STD_CTX.md](STD_CTX.md) (`Context`, `ctx_check`, `DeadlineScope`, `CancelScope`)
- [STD_SYNCX.md](STD_SYNCX.md) (`SyncxErr`, `ErrGroup`, `EgWorker`, `Convert[CtxErr, SyncxErr]`)
- [STD_MAP.md](STD_MAP.md) (SwissTable v2 layouts)
- [COLLECTION_OPS_CLOSURES_SDK_AND_GPU_SPEC.md](../design/COLLECTION_OPS_CLOSURES_SDK_AND_GPU_SPEC.md)
