# Functional Collection Combinators, Unified Closures Sequencing, Standalone Project SDK, and Hardware GPU Backends

Status: draft
Area: language-tooling-gpu
Covers: prototype/src/main.rs, prototype/src/mono.rs, prototype/src/types.rs, std/data.cm, docs/design/P6B_CLOSURES_EFFECTS_DESIGN.md, docs/design/FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md, docs/design/FRONT_END_DESIGN.md, docs/design/SELF_DOCUMENTED_DX_AND_MCP_SPEC.md, docs/design/ML_TENSOR_AND_GPU_COMPUTE_SPEC.md

**Date:** 2026-12-30 (base 31a40ea2a). **Builds on:** [P6B_CLOSURES_EFFECTS_DESIGN.md](P6B_CLOSURES_EFFECTS_DESIGN.md), [FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md](FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md), [FRONT_END_DESIGN.md](FRONT_END_DESIGN.md), [SELF_DOCUMENTED_DX_AND_MCP_SPEC.md](SELF_DOCUMENTED_DX_AND_MCP_SPEC.md), [ML_TENSOR_AND_GPU_COMPUTE_SPEC.md](ML_TENSOR_AND_GPU_COMPUTE_SPEC.md), [STD_EXPORT_C_LIB.md](../spec/STD_EXPORT_C_LIB.md), and [STD_KMS.md](../spec/STD_KMS.md). **Every item here is a proposal**: nothing is decided until the owner confirms and records a decision in [DECISIONS.md](../../DECISIONS.md).

---

## 1. Executive Summary, Glossary, and Simplicity Doctrine Admission

This specification (**D5**) unifies three developer-facing capabilities on top of Caiman's zero-GC, zero-HKT core:

1. **Zero-Allocation Functional & Parallel Collection Pipelines (`std/iter`, `std/par`, `mono.rs`):** `17` lazy/fused stage adapters (`map`, `filter`, `flat_map`, `scan`, `enumerate`, `zip`, `chunks`, `windows`, ...) and `24` eager consumers (`fold`, `reduce`, `try_fold`, `group_by`, `to_vec`, `collect_in(arena)`, ...) lowered to a **single flat C11 `while` loop** with `0` intermediate `Vec` allocations, `0` vtables, and `0` runtime closure objects—plus deterministic pure data-parallel reductions (`par_map`, `par_fold`, `par_reduce`) and bounded effectful scatter-gather (`par_map_io`), sequenced cleanly with `B-614`, `FOR-0..6`, and `P6b` in `<= 31` reserved keywords.
2. **Standalone Project SDK Toolchain (`caiman` CLI + Native Builder + `caiman mcp` + `B-2439`):** upgrades [FRONT_END_DESIGN.md](FRONT_END_DESIGN.md) and [SELF_DOCUMENTED_DX_AND_MCP_SPEC.md](SELF_DOCUMENTED_DX_AND_MCP_SPEC.md) so teams create and ship out-of-tree repositories (`~/code/my-service`) via `caiman new`, `caiman build --release`, exe-relative `../share/caiman/{std,runtime}` discovery, `caiman mcp`, and thread-safe non-`exit(1)` `--c-lib` embedding inside Go, Swift, and JNI hosts.
3. **Stage-2 Hardware GPU Compute Backends & Multi-Cloud KMS (`std/tensor_metal`, `std/tensor_cuda`, `std/onnx` GPU EPs, `std/kms_aws`):** extends [ML_TENSOR_AND_GPU_COMPUTE_SPEC.md](ML_TENSOR_AND_GPU_COMPUTE_SPEC.md) (`DLPack` v1.0, Arrow C Device Data ABI, linear `DeviceStream`/`DeviceTensor`/`InFlightTicket` handles) with Apple Silicon unified-memory Metal/MPS kernels (`0` PCIe copy), NVIDIA `cuMemAllocAsync` + `cuBLASLt` + non-blocking reactor `cuEvent` fences, opt-in `std/onnx` `CoreML`/`CUDA`/`TensorRT` execution providers, and Layer-5 AWS KMS SigV4 over [STD_HTTPSCLIENT.md](../spec/STD_HTTPSCLIENT.md).

### 1.1 Glossary for Product & Web Architects

- **Stream fusion:** Rewriting a chain of collection calls (`xs.filter(...).map(...).sum()`) inside the compiler into one plain `while` loop so intermediate arrays are never allocated in RAM.
- **Lambda lifting vs. defunctionalization:** Two ways to compile anonymous functions (`x => x + k`) without garbage collection or C function pointers. *Lambda lifting* turns a non-escaping callback into a regular private C function taking `k` as an extra argument. *Defunctionalization* represents a stored ("escaping") callback as a tagged `enum` holding `k`, dispatched by a `switch`.
- **Effect variable (`with E`):** A generic placeholder on higher-order functions (`fn map[A, B, E](..., f: fn(A): B with E): ... with E`) meaning *"this pipeline performs whatever side effects `f` performs—and stays pure if `f` is pure."*
- **SwissTable v2:** The cache-friendly open-addressed hash table layout already implemented in `std/data.cm` (`B-2392`), using 1-byte `0x80 | (hash & 0x7F)` control metadata per slot and backward-shift deletion for `O(1)` grouping and indexing.
- **Arena collection (`collect_in(a)`):** Building a `Vec[T]@a` inside a bump-pointer scratch block (`arena a`, such as an HTTP request's `ReqScope`) so building the list makes `0` OS `malloc`/`free` calls and the compiler forbids returning a dangling reference (`E0202`).
- **Canonical tree reduction:** Summing or folding parallel chunks in a fixed binary-tree order independent of how many CPU cores run, guaranteeing IEEE-754 `Float` results never drift by rounding order across machines.
- **Unified memory (`MTLResourceStorageModeShared`) vs. discrete VRAM:** On Apple Silicon Macs, CPU and GPU share physical DRAM; page-aligned pinned buffers can be handed to Metal with `0` byte copies. Discrete NVIDIA GPUs have separate VRAM across PCIe, requiring asynchronous DMA streams (`cuMemcpyHtoDAsync`) and completion fences (`cuEvent`).
- **Execution Provider (EP):** An ONNX Runtime backend plugin (`CoreML`, `CUDA`, `TensorRT`) that offloads neural graph nodes onto hardware accelerators while keeping Caiman's `OrtSession` lifecycle and PII boundary intact.

### 1.2 Simplicity Doctrine & Complexity Ratchet Admission Table

Baseline recorded in `tools/layers/complexity_counts.tsv` and checked by `tools/complexity_ratchet.py`: `reserved_keywords = 30` (cap `35`), `contextual_words = 13` (cap `10`, frozen debt), `grammar_productions = 127`, `error_codes = 99` (cap `120`), `warning_codes = 15` (cap `40`), `directive_words = 1`.

| Pillar | Child Sentence (`<= 2` lines) & 3-Line `.cm` Example | Boilerplate Replaced & Non-Goals | Exact `complexity_ratchet.py` Delta | Removal Plan & Layer (`L0..L4`) |
|---|---|---|---|---|
| **1. Fused `std/iter` + `P6b` Lambdas & `with E`** | *"Chain steps over a list to filter, transform, and combine items in one pass without creating temporary lists."*<br>`let tot = prices.filter(p => p > 0)`<br>`    .map(p => p * tax_bps / 10000)`<br>`    .sum();` | Replaces manual index `while` loops + mutable `var acc` accumulators across `std/`, `broker/`, and apps.<br>**Non-goals:** No storable lazy iterator structs (`I2`), no HKT `Monad[F[_]]`, no currying, no implicit `.to_vec()`. | `reserved_keywords`: **`+0`** (`30/35`; `31/35` if `FOR-1` reserves `par`)<br>`contextual_words`: **`+0`** (`13/10` frozen)<br>`grammar_productions`: **`+3`** (`FnType`, `Lambda`, `LambdaParams`)<br>`error_codes`: **`+1`** (`E1417` lambda jump / unconsumed chain; `E0303` already in `99`)<br>`warning_codes`: **`+0`**; `directive_words`: **`+0`** | Mechanical AST tool rewrites chains to `while` loops and lifts lambdas to private `fn`s.<br>**Layer:** `L3` (`for x in xs`, pure `Vec`/`Map` chains); `L4` (`with E`, `try_fold`, `collect_in`). `L0..L2` vocabulary untouched. |
| **2. Structured Parallel Ops (`std/par`)** | *"`par_map` and `par_fold` split pure work across cores with the exact same answer every run; `par_map_io` runs bounded I/O calls together and cancels stragglers on error."*<br>`let hashes = par_map(chunks, c => sha256_pure(c));`<br>`let rows = par_map_io(ctx, 8, ids, (c, id) => fetch_row(c, db, id))?;` | Replaces ad-hoc `spawn` + `Channel` scatter-gather loops and non-deterministic float reductions.<br>**Non-goals:** No closures capturing mutable `var` across threads, no unbounded goroutine fan-out, no distributed closure shipping (use `std/cspark`). | **`+0`** across all 6 ratchet metrics (ordinary generic `std/par` library functions using `Send` + empty-effect function types + `D1` `Context`). | Inline into sequential `std/iter` calls (`par_map` -> `map.to_vec`) or explicit `ErrGroup` loops.<br>**Layer:** `L4` only. |
| **3. Standalone `caiman` SDK, `caiman mcp` & `B-2439`** | *"`caiman new` creates a service, `caiman build` compiles a native binary or C library, and `caiman mcp` gives your editor and AI assistant compiler-checked answers."*<br>`// shell: caiman new ledger --template ddd-service`<br>`// shell: caiman build --release -o bin/ledger app/main.cm` | Replaces `CAIMAN_STD_ROOT` env glue, two-step `--emit-c` + manual `cc` link scripts, and single-threaded `exit(1)` `--emit-c-lib` shims.<br>**Non-goals:** No third-party registry downloads, no unchecked build flag on `caiman`. | **`+0`** across all 6 ratchet metrics (CLI binary subcommands and C11 runtime TLS guards). | Fall back to `caiman-proto --emit-c` + `CAIMAN_STD_ROOT` shell build scripts.<br>**Layer:** Tooling (`L0` runs `caiman run`; `L4` uses `bind`/`--c-lib`). |
| **4. GPU Backends & `std/kms_aws`** | *"Run large matrix math on Apple Metal or NVIDIA CUDA through linear tickets that never block a riverflow, and wrap keys in AWS KMS."*<br>`with tk = metal_matmul(stream, w, x, out, false, false, 1.0, 0.0)? {`<br>`    let y = gpu_await_tensor(tk, 2000)?;` | Replaces CPU-bound large GEMM and unpooled per-call KMS TLS handshakes.<br>**Non-goals:** No `@gpu` shader syntax (`DECISIONS 119.1`), no host-mapped `Classified` VRAM, no mandatory GPU SDK on CI hosts. | **`+0`** across all 6 ratchet metrics (Layer 3–5 packages via `caiman bind`, Stage-F2 handles, and Stage-F3 `blocking: true`). | Remove optional `tensor_metal`, `tensor_cuda`, or `kms_aws` from `depends`; non-importers emit byte-identical C.<br>**Layer:** `L4` only. |

---

## 2. Complete Functional Collection Combinators (`std/iter` + `mono.rs` Zero-GC Stream Fusion)

All signatures below use the post-`B-614` (`DECISIONS 118.71`) parameter-mode surface: unmarked parameters default to **read** (`borrow`), `var` marks in-place mutation, `own` marks ownership consumption, and `Result[E, T]` places the error parameter first ([FAILURE_MODEL.md](FAILURE_MODEL.md) rule 1).

### 2.1 Supported Sources and Static Length-Bound Algebra

Under `P6B` option `I3`, `Iter[T]` is a compile-time fused stream view—not a heap object and not a storable struct in v1. A chain begins at any of seven source carriers (either directly via inherent method resolution or via `.iter()` / `.keys()` / `.values()` / `.entries()`):

| Source Carrier | Element Type `T` | Cursor Init & Step Lowering | Static Length Upper-Bound (`SizeHint`) | Lending / Ownership Rule |
|---|---|---|---|---|
| `Vec[T]` | `T` (plain copy) or `borrow[src] T` | `let __n = vec_len(src); var __i = 0;` (`src[__i]`) | `Exact(__n)` | Lends `src` across fused loop (`E0118` if `src` is mutated or moved in body). |
| `Slice[T]` / `Slice` | `T` / `Int` (`UInt8` widened) | `let __n = slice_len(src); var __i = 0;` | `Exact(__n)` | Second-class borrow rooted at slice owner (`B-147` `root_check`). |
| `Bytes` | `Int` (`0..255` via `widen(bytes_get(b, __i))`) | `let __n = bytes_len(src); var __i = 0;` | `Exact(__n)` | Lends `src` across loop (`E0118`); `RangeFact::LoopBound` elides `Check::Bounds`. |
| `a..b` (half-open range) | `Int` | `let __end = b; var __i = a;` (`while __i < __end`) | `Exact(max(0, b - a))` | Pure scalar bounds; `mir_opt.rs` elides `Check::Overflow` on `__i + 1`. |
| `Map[K, V]` (SwissTable v2) | `MapEntry[K, V]` (`.keys() -> K`, `.values() -> V`) | Walks dense `ENT[0..map_len(m))` entry array directly | `Exact(map_len(m))` | Deterministic insertion order (swap-remove order after `remove`; [STD_MAP.md](../spec/STD_MAP.md)). |
| `Option[T]` | `T` (`0` or `1` item) | `match opt { Some(x) => { <body(x)> }, None => {} }` | `AtMost(1)` | Moves unique payload if owned; borrows if read (`R-MAT-3`). |
| `Result[ErrT, T]` | `T` (`Ok(x)` as `1` item; `Err(_)` as `0`) | `match res { Ok(x) => { <body(x)> }, Err(_) => {} }` | `AtMost(1)` | Must-use `R-RES-4` satisfied by consuming chain; unclosed `Resource` in `Err` is `E0107`. |
| User `Seq` shape (`len`/`at`) | Return type `T` of `src.at(__i)` | `let __n = src.len(); var __i = 0;` | `Exact(__n)` | Checked by inherent method shape (`P6B` §8). |

**`SizeHint` Lattice:** `Exact(Expr)` $\sqsubset$ `AtMost(Expr)` $\sqsubset$ `Unknown`. Every fused stage updates `SizeHint` symbolically so terminal consumers (`to_vec`, `to_map`, `group_by`, `collect_in`) pre-allocate exact capacity in one shot whenever `Exact(N)` holds.

### 2.2 Complete Lazy / Fused Stage Adapters (`17` Combinators)

Every adapter below lowers inside `mono::fuse_chains` into loop-header variables and nested `if`/`match`/`while` statements inside **one flat C `while` loop** (`0` intermediate `Vec`s, `0` function pointers, `0` closure structs):

| Adapter Signature (`std/iter`, receiver `self: Iter[A]`) | Fused State Hoisted Before Loop | Per-Element Inlined Body Transformation | `SizeHint` Transform |
|---|---|---|---|
| `map[B, E](self, f: fn(A): B with E): Iter[B] with E` | None | `let __y = <inline f(x)>; <next(__y)>` | `Exact(n) -> Exact(n)`<br>`AtMost(n) -> AtMost(n)` |
| `filter[E](self, pred: fn(A): Bool with E): Iter[A] with E` | None | `if <inline pred(x)> { <next(x)> }` | `Exact(n) -> AtMost(n)` |
| `filter_map[B, E](self, f: fn(A): Option[B] with E): Iter[B] with E` | None | `match <inline f(x)> { Some(__y) => { <next(__y)> }, None => {} }` | `Exact(n) -> AtMost(n)` |
| `flat_map[B, E](self, f: fn(A): Iter[B] with E): Iter[B] with E` | None | Splices inner source's fused `while`/`match` directly inside outer loop body | `Unknown` (`AtMost(n)` if inner is `Option`) |
| `flatten(self)` *(where `A` is an `IterSource` or `Iter[B]`)* | None | Equivalent to `self.flat_map(x => x.iter())` | `Unknown` |
| `scan[S, B, E](self, init: own S, f: fn(var S, A): Option[B] with E): Iter[B] with E` | `var __st: S = init;` | `match <inline f(__st, x)> { Some(__y) => { <next(__y)> }, None => { break; } }` | `Exact(n) -> AtMost(n)` |
| `take(self, n: Int): Iter[A]` | `var __rem = if n > 0 { n } else { 0 };` *(or tightens random-access `__end` in `O(1)`)* | `if __rem == 0 { break; } __rem = __rem - 1; <next(x)>` | `Exact(m) -> Exact(min(m, max(0, n)))` |
| `take_while[E](self, pred: fn(A): Bool with E): Iter[A] with E` | None | `if !<inline pred(x)> { break; } <next(x)>` | `Exact(n) -> AtMost(n)` |
| `skip(self, n: Int): Iter[A]` | Random-access without upstream side effects: `var __i = clamp(n, 0, __n);` (**`O(1)`**). Filtered stream: `var __sk = max(0, n);` | Filtered stream only: `if __sk > 0 { __sk = __sk - 1; continue; } <next(x)>` | `Exact(m) -> Exact(max(0, m - max(0, n)))` |
| `skip_while[E](self, pred: fn(A): Bool with E): Iter[A] with E` | `var __drop = true;` | `if __drop { if <inline pred(x)> { continue; } __drop = false; } <next(x)>` | `Exact(n) -> AtMost(n)` |
| `step_by(self, step: Int): Iter[A]` | Checks `step >= 1` (`E1410` runtime range stop if `step <= 0`); random-access advances `__i` by `min(step, __n - __i)` in `O(1)` | Filtered stream: `var __st_k = 0;` emits when `__st_k == 0`, advances `(__st_k + 1) % step` | `Exact(m) -> Exact((m + step - 1) / step)` |
| `enumerate(self): Iter2[Int, A]` | `var __idx: Int = 0;` | `let __cur_i = __idx; __idx = __idx + 1; <next(__cur_i, x)>` *(2-arg lambda `(i, x) => ...`, `0` tuple boxing)* | Preserves `SizeHint` |
| `zip[B](self, other: Iter[B]): Iter2[A, B]` | Hoists both cursors `(__ia, __na)` and `(__ib, __nb)` | Single lockstep `while __ia < __na && __ib < __nb` feeding `(xa, xb) => ...` | `min(hint_a, hint_b)` |
| `chain(self, other: Iter[A]): Iter[A]` | Shared downstream consumer accumulator | Emits two sequential fused loops feeding the same consumer sink | `checked_add(hint_a, hint_b)` |
| `chunks(self, size: Int): Iter[borrow[src] Slice[T]]` *(over `Vec[T]`, `Slice[T]`, `Bytes`)* | Checks `size >= 1` (`E1410` if `<= 0`); `var __off = 0;` | `let __k = min(size, __n - __off); let __sl = slice(src, __off, __k); __off = __off + __k; <next(__sl)>` (`0` copies) | `Exact((__n + size - 1) / size)` |
| `windows(self, size: Int): Iter[borrow[src] Slice[T]]` *(over `Vec[T]`, `Slice[T]`, `Bytes`)* | Checks `size >= 1` (`E1410` if `<= 0`); `var __off = 0;` | `while __off + size <= __n`: `let __sl = slice(src, __off, size); __off = __off + 1; <next(__sl)>` (`0` copies) | `Exact(max(0, __n - size + 1))` |
| `inspect[E](self, f: fn(A): Unit with E): Iter[A] with E` | None | `<inline f(x)>; <next(x)>` | Preserves `SizeHint` |

### 2.3 Eager Reducers, Fallible `Context`-Aware Consumers, SwissTable v2 Grouping, and `collect_in(arena)`

Every chain MUST terminate in one of the consumers below (or drive an imperative `for x in chain { ... }` loop); an unconsumed adapter expression fails compilation with **`E1417`** and help line `"iterator pipeline does nothing until consumed; add .to_vec(), .collect_in(a), .fold(...), or a for loop"`.

#### A. Scalar, Fallible, and Short-Circuiting Reducers

```caiman
// 1. General folds & reductions
pub fn fold[A, Acc, E](self: Iter[A], init: own Acc, f: fn(own Acc, A): Acc with E): Acc with E
pub fn reduce[A, E](self: Iter[A], f: fn(A, A): A with E): Option[A] with E
pub fn for_each[A, E](self: Iter[A], f: fn(A): Unit with E): Unit with E

// 2. Fallible early-return folds (propagating Result[ErrT, Acc] + cooperative Context cancellation)
pub fn try_fold[A, Acc, ErrT: Error, E](
    self: Iter[A], init: own Acc, f: fn(own Acc, A): Result[ErrT, Acc] with E
): Result[ErrT, Acc] with E

pub fn try_fold_ctx[A, Acc, ErrT: Error, E](
    self: Iter[A], ctx: Context, init: own Acc,
    f: fn(Context, own Acc, A): Result[ErrT, Acc] with E
): Result[ErrT, Acc] with E, Clock
    where ErrT: Convert[CtxErr, ErrT]

pub fn try_reduce[A, ErrT: Error, E](
    self: Iter[A], f: fn(A, A): Result[ErrT, A] with E
): Result[ErrT, Option[A]] with E

pub fn try_for_each[A, ErrT: Error, E](
    self: Iter[A], f: fn(A): Result[ErrT, Unit] with E
): Result[ErrT, Unit] with E

// 3. Arithmetic, order, and predicate search
pub fn count[A](self: Iter[A]): Int
pub fn sum[A: Numeric](self: Iter[A]): A          // Int (checked +), Float (IEEE-754 left-to-right), Decimal64/128
pub fn product[A: Numeric](self: Iter[A]): A
pub fn min[A: Ord](self: Iter[A]): Option[A]      // Float & Classified[T] lack Ord -> E0601 / E1401
pub fn max[A: Ord](self: Iter[A]): Option[A]
pub fn min_by_key[A, K: Ord, E](self: Iter[A], key_fn: fn(A): K with E): Option[A] with E
pub fn max_by_key[A, K: Ord, E](self: Iter[A], key_fn: fn(A): K with E): Option[A] with E
pub fn find[A, E](self: Iter[A], pred: fn(A): Bool with E): Option[A] with E
pub fn find_map[A, B, E](self: Iter[A], f: fn(A): Option[B] with E): Option[B] with E
pub fn any[A, E](self: Iter[A], pred: fn(A): Bool with E): Bool with E
pub fn all[A, E](self: Iter[A], pred: fn(A): Bool with E): Bool with E
pub fn position[A, E](self: Iter[A], pred: fn(A): Bool with E): Option[Int] with E
```

**`try_fold` + `Context` Cancellation Semantics (`G4`, `G7`):**
- On each iteration before invoking `f`, `try_fold_ctx` polls `ctx_check(ctx)` (from `D1`'s structured `Context`, checking atomic cancel flag + monotonic deadline). If cancelled or expired, the loop breaks immediately with `Err(convert(ctx_err))` without visiting remaining items.
- Inside a lambda passed to `try_fold` / `try_reduce` / `try_for_each` (or `par_map_io`), the lambda's expected return type is `Result[ErrT, R]`. Wrapping that lambda body in an internal `ExprKind::TryBlock` lets authors write `let parsed = parse_row(x)?;` naturally inside the lambda: `?` exits **only the current lambda step** into the fused loop's `Err(e) => { /* drop __acc; break */ }` handler, never hijacking the enclosing function's return! Writing `?` inside a non-`Result`-returning lambda continues to emit **`E0502`**.

#### B. SwissTable v2 Grouping, Stable Sorting, `to_vec`, and Zero-Malloc `collect_in(arena)`

```caiman
// 4. Splitting, SwissTable v2 grouping, and sorting
pub fn partition[A, E](self: Iter[A], pred: fn(A): Bool with E): Pair[Vec[A], Vec[A]] with E
pub fn group_by[A, K: Hash + Eq + Encode, E](self: Iter[A], key_fn: fn(A): K with E): Map[K, Vec[A]] with E
pub fn count_by[A, K: Hash + Eq + Encode, E](self: Iter[A], key_fn: fn(A): K with E): Map[K, Int] with E
pub fn index_by[A, K: Hash + Eq + Encode, E](self: Iter[A], key_fn: fn(A): K with E): Map[K, A] with E
pub fn sort_by[A, E](self: Iter[A], cmp: fn(A, A): Ordering with E): Vec[A] with E
pub fn sort_by_key[A, K: Ord, E](self: Iter[A], key_fn: fn(A): K with E): Vec[A] with E

// 5. Heap and Arena Materialization
pub fn to_vec[A](self: Iter[A]): Vec[A]
pub fn collect_in[A](self: Iter[A], a: arena): Vec[A]@a
pub fn to_map[A, K: Hash + Eq + Encode, V, E](self: Iter[A], kv_fn: fn(A): Pair[K, V] with E): Map[K, V] with E
```

- **SwissTable v2 Backing (`group_by`, `count_by`, `index_by`, `to_map`):**
  Uses the `std/data.cm` (`B-2392`) SwissTable v2 layout: `CH64` 64-bit hash (`h >> 7` slot probe + `0x80 | (h & 0x7F)` 1-byte `CTRL` mirror + dense `ENT` array at load factor `<= 1/2`).
  - When `SizeHint` is `Exact(N)` or `AtMost(N)` (`N <= 4096`), initial slot capacity `S` is pre-sized to `next_pow2(max(8, 2 * min(N, 4096)))` so single-pass aggregation performs `0` rehashes on bounded batches.
  - `count_by` updates the 8-byte integer value slot in place (`mi_add` / `hk_upsert` fast path, `0` per-hit allocations). `index_by` overwrites on duplicate key (deterministic last-write-wins in stream order). `group_by` maps `K -> slot_idx` into a dense `Vec[Vec[A]]` bucket array (compatible with Stage-A/Stage-B `Map` layouts in [STD_MAP.md](../spec/STD_MAP.md)).
  - `Classified[T]` lacks `Hash` and `Eq` (`E1401` / `E0601`), making unhashed PII grouping a compile-time error.
- **Exact `vec_with_cap` Pre-Sizing in `to_vec()`:**
  - `SizeHint::Exact(N)` (e.g., `xs.map(f).enumerate().map(g).to_vec()`): lowers to `var __out: Vec[B] = vec_with_cap(__n);` — **exactly `1` heap allocation (`--emit-allocs` count `1`, `alloc_grow == 0`)**, or `0` allocations when `__n == 0`.
  - `SizeHint::AtMost(N)`: lowers to `vec_new()` (`0` allocs if filter rejects all elements; geometric `2x` growth on first match) unless `take(k)` caps `k <= 64`, avoiding memory amplification on sparse filters over multi-million-row slices.
- **Arena-Backed `0`-Malloc Collection (`collect_in(arena)` inside `ReqScope`):**
  - `collect_in(a)` is lowered as a compiler-known arena allocation form alongside `T.new_in(a, ...)` and `bytes_new_in(a, n)` (`E0201` if `a` is not a bare in-scope `arena` identifier; `E0205` if `A` is a `Resource`).
  - Backing buffer memory comes strictly from `rt_arena_alloc(&__ar_a, bytes, align)` inside the caller's lexical `arena a budget B { ... }` (or `D1`'s per-request HTTP/gRPC `ReqScope` arena):
    - When `SizeHint::Exact(N)` holds, bumps **`N * sizeof(A)`** once (`0` `malloc`, `0` `free`, `0` wasted arena bytes).
    - When `SizeHint` is `AtMost`/`Unknown`, grows geometrically inside `rt_arena` (charging the arena budget `R-REG-8`; exceeding `budget B` triggers the deterministic arena budget failure).
    - The result carries region type **`Vec[A]@a`**: attempting to return `Vec[A]@a` from the `arena` block, stash it in an outer `var`, or `send` it across a `Channel` fails at compile time with **`E0202`** (`R-REG-2`).

### 2.4 Exact C11 Lowering Proof (4-Stage Fused Pipeline $\to$ 1 Flat `while` Loop)

```caiman
// Source Caiman (inside an HTTP handler's lexical request arena):
arena req_mem budget 65536 {
    let valid_totals: Vec[Int]@req_mem = lines
        .filter(row => row.active && row.qty > 0)
        .enumerate()
        .map((idx, row) => idx * 1000000 + row.qty * row.unit_minor)
        .take(128)
        .collect_in(req_mem);
    encode_batch_json(valid_totals)
}
```

Emitted C11 from `cgen_mir.rs` after `mono::fuse_chains` + `mir_opt` (`-O2 -ffp-contract=off`):

```c
/* 0 closure structs, 0 function pointers, 0 intermediate Vecs, 0 malloc/free calls */
int64_t __n0 = lines.len;                          /* RangeFact::LoopBound */
int64_t __cap0 = (__n0 < 128 ? __n0 : 128);        /* AtMost(min(lines.len, 128)) */
cm_vec_i64 __out = cm_vec_new_in_i64(&__ar_req_mem, __cap0);
int64_t __idx = 0;                                 /* hoisted by .enumerate() */
int64_t __rem = 128;                               /* hoisted by .take(128) */
int64_t __i = 0;
while (__i < __n0) {
    const cm_LineRow row = lines.data[__i];        /* Check::Bounds eliminated by mir_opt */
    __i += 1;                                      /* Check::Overflow eliminated by mir_opt */
    if (row.active && row.qty > 0) {               /* inlined .filter(...) */
        if (__rem == 0) { break; }                 /* inlined .take(128) */
        __rem -= 1;
        int64_t __cur_i = __idx;
        __idx = rt_add_chk(__idx, 1);
        int64_t __y = rt_add_chk(                  /* inlined .map(...) */
            rt_mul_chk(__cur_i, 1000000),
            rt_mul_chk(row.qty, row.unit_minor)
        );
        cm_vec_push_in_i64(&__ar_req_mem, &__out, __y);
    }
}
```

---

## 3. Structured Parallel Ops (`std/par`) and Unified Language Sequencing

### 3.1 Data-Parallel Pure Combinators (`par_map`, `par_filter`, `par_fold`, `par_reduce`)

```caiman
// std/par/par.cm (Layer 3; depends = ["std"])
pub fn par_map[A: Send, B: Send](xs: Slice[A], f: fn(A): B): Vec[B] with Spawn, Suspend
pub fn par_filter[A: Send](xs: Slice[A], pred: fn(A): Bool): Vec[A] with Spawn, Suspend
pub fn par_reduce[A: Send](xs: Slice[A], f: fn(A, A): A): Option[A] with Spawn, Suspend
pub fn par_fold[A: Send, Acc: Send](
    xs: Slice[A],
    identity: fn(): Acc,
    seq_fold: fn(own Acc, A): Acc,
    combine: fn(own Acc, own Acc): Acc
): Acc with Spawn, Suspend
```

1. **Compile-Time Purity & Zero Data Races (`G2`, `G3`):**
   - Callback parameters `f`, `pred`, `identity`, `seq_fold`, and `combine` omit `with E`: their type requires the **empty effect set** (`0` `Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`). Passing a callback that performs I/O, reads `now()`, or calls FFI is rejected at compile time with **`E0301`**.
   - Every input `A`, output `B`/`Acc`, and captured environment binding of the lambda must satisfy `Send` (`R-SND-3`; capturing a `Cell` or foreign handle fails with **`E0401` / `E0403`**) and immutable capture (`var` capture fails with **`E0112`**).
   - Input slice `xs` is lent read-only across the synchronous `par_*` scope (`R-VAR-4`, **`E0118`** if aliased mutably); workers terminate and join strictly before `par_*` returns, so no borrow outlives the call (`G1`).
2. **100% Bit-Deterministic Tree Reduction (`-ffp-contract=off`):**
   - Naive work-stealing folds depend on OS thread count `W` and scheduling jitter, causing IEEE-754 `(a + b) + c` rounding drift.
   - `std/par` fixes a **canonical logical chunk size `C = 1024` elements** (configurable only via explicit `par_fold_chunked(..., chunk_size)`, never derived from `W`):
     - Slice `xs[0..N)` splits into `K = ceil(N / 1024)` logical chunks (`K == 0` returns `None` for `par_reduce` and `identity()` for `par_fold`).
     - Below `N <= 1024` (or when `CAIMAN_PAR_THREADS=1`, the single-vCPU pod default of `DECISIONS 120.1`), `par_*` executes inline with `0` thread dispatch tax.
     - On multi-core hosts (`W > 1`), worker riverflows / compute threads evaluate chunk `k in 0..K` sequentially left-to-right into slot `partials[k]`, then fold `partials[0..K)` in a **fixed pairwise binary reduction tree**: at level `L`, `partials'[j] = combine(partials[2*j], partials[2*j + 1])`, carrying any odd tail `partials[2*j]` unchanged to level `L + 1`.
     - Consequence: `par_reduce` and `par_fold` produce **bit-for-bit identical `Float` (`float_bits`), `Decimal128`, and `Vec[B]` outputs** across `W = 1, 2, 4, 16, 64` cores and `--seed` schedules.

### 3.2 Bounded Effectful Scatter-Gather (`par_map_io`) & `std/cspark` Graduation

```caiman
pub fn par_map_io[A: Send, B: Send, ErrT: Error + Send, E](
    ctx: Context,
    max_concurrency: Int,
    items: Slice[A],
    f: fn(Context, A): Result[ErrT, B] with E
): Result[ErrT, Vec[B]] with E, Spawn, Suspend, Clock
    where ErrT: Convert[CtxErr, ErrT]

pub fn par_map_io_retry[A: Send, B: Send, ErrT: Error + Send, E](
    ctx: Context,
    max_concurrency: Int,
    policy: RetryPolicy,
    items: Slice[A],
    f: idempotent fn(Context, A): Result[ErrT, B] with E
): Result[ErrT, Vec[B]] with E, Spawn, Suspend, Clock, Rand
    where ErrT: Convert[CtxErr, ErrT]
```

- **Structured `ErrGroup` + `Context` Execution (`D1` integration):**
  - `max_concurrency < 1` returns `Err` immediately (`InvalidParam` / `CtxErr` guard; unbounded concurrency is impossible by signature, enforcing [FAILURE_MODEL.md](FAILURE_MODEL.md) #17).
  - Creates a child `ErrGroup` bound to `ctx` and spawns `W = min(max_concurrency, slice_len(items))` worker riverflows pulling monotonic indices `idx in 0..slice_len(items)`. Worker `w` writes `Ok(val)` into pre-sized slot `results[idx]`, preserving exact input ordering regardless of network latency jitter.
  - **Fail-Fast Cancellation & Clean Unwind (`G1`, `G7`):** On the first `Err(e)` (with `e.retryable == false` or retry budget exhausted) or parent `ctx` deadline expiry, the `ErrGroup` cancels its child `Context`, wakes blocked socket/timer waiters (`TimedOut` / `Cancelled`), joins every spawned worker riverflow so all `with` handles (`TlsSession`, `PgTx`, `Dek`) run `on_unwind` (`R-OWN-9`), drops already-completed `results` slots cleanly, and returns the winning `Err(e)`.
  - **Compile-Time Idempotency on Retry (`G5`, `R-SND-8`):** `par_map_io_retry` requires `idempotent fn`; passing a callback that performs non-idempotent writes or unseeded `Clock`/`Rand` fails compilation with **`E0408`**.

| Dataset & Workload Tier | Memory Footprint | Side Effects | Canonical Caiman Mechanism | Why |
|---|---|---|---|---|
| Hot in-RAM request / batch (`N <= 10^5`) | `< 16 MiB` (or `ReqScope` arena) | Pure or local `E` | **`std/iter`** (`.filter().map().collect_in(a)`) | `0` dispatch overhead, `1` flat `while` loop, `0` `malloc` in arena. |
| CPU-bound multi-core (`10^5 < N <= 10^7`) | `16..256 MiB` (`<= RT_BYTES_MAX`) | Pure (`empty effects`, `Send`) | **`std/par`** (`par_map`, `par_fold`) | Race-free multi-core speedup + bit-exact canonical 1024-chunk tree. |
| Concurrent RPC / DB / KMS fan-out (`N <= 10^4`) | Bounded `max_concurrency <= 64` | `Net`, `Disk`, `Suspend`, `Foreign` | **`std/par::par_map_io`** (`ErrGroup` + `Context`) | Deadline propagation, bounded sockets, deterministic cancel unwind. |
| Out-of-core / multi-node analytics (`> 256 MiB`) | Exceeds RAM; spills to disk / S3 | `Disk`, `Net`, quorum leases | **`std/cspark`** ([STD_CSPARK.md](../spec/STD_CSPARK.md)) | `CMCB0001` columnar batches, `CMSNAP01` CRC-32C radix spill, 3-voter epoch fencing, `Registry[Int, F]` (`0` closure shipping). |

### 3.3 Unified Compiler Sequencing (`B-614` $\to$ `FOR-0..6` $\to$ `P6b` Closures & `with E`)

To avoid double-rewriting `std/` and keep total reserved keywords at **`30`** (`31` if `par` is reserved, strictly `<= 32` vs the `35` cap), `B-614`, [FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md](FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md), and [P6B_CLOSURES_EFFECTS_DESIGN.md](P6B_CLOSURES_EFFECTS_DESIGN.md) share **one front-end pass pipeline** in `prototype/src/main.rs`:

```
  parser::parse (30 keywords; `for { ... } yield` LL(2); `x => e` / `(i, x) => e` balanced-paren lookahead)
        │
        ▼
  patlower::run ──► types::resolve_param_variants ──► types::normalise_modes [B-614: unmarked = read, var, own]
        │                                             (normalises fn defs, trait methods, Registry & fn(A): B with E)
        ▼
  mono::lower_registries & insert_coercions
        │
        ▼
  checker::check [Reverse-SCC worklist (lane 449) + P6b-1 call-site set effect variables `with E` (E0301, E0303)]
        │
        ▼
  types::check_infer_facts [Types ForComp carriers + lambdas in place; infers copy/borrow/var/move captures + B-147 root_check]
        │
        ▼
  for_lower::lower [FOR-3/4/5: ForComp -> TryBlock+Try+With (Result), Match/Try (Option), While (Iter), Validated (par)]
        │          (Runs BEFORE templower so hoisted `user: true` step bindings pass R-TMP-4..6 and E0119!)
        ▼
  templower::normal_form ──► patlower::unmark
        │
        ▼
  mono::fuse_chains & mono::monomorphize
        │  1. Rewrites std/iter chains -> exact same 3-block While + RangeFact::LoopBound IR as FOR-4 Iter
        │  2. Lifts non-escaping lambdas -> private `f$lamN(..., captures)` + monomorphized HOF instances (0 fn ptrs)
        │  3. Defunctionalizes escaping closures -> `Fn$<hash>` enum + direct match `Fn$<hash>$call` (RN-7 <= 64 variants/64 B)
        ▼
  Mandatory 2nd-Pass Recheck [checker::check + types::check_infer whenever stats.total > 0 || lowered_for || lowered_closure]
        │
        ▼
  lower::lower_is ──► mir_lower ──► mir_verify ──► mir_opt ──► cgen_mir (`-O2 -ffp-contract=off`)
```

**Three Reconciliation Rules Locking `FOR` and `P6b` Together:**
1. **One comprehension spelling (`SIMPLICITY_DOCTRINE.md` §1):** `for { ... } yield ...` ([FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md](FOR_COMPREHENSION_AND_EFFECT_PIPELINES_SPEC.md) `O6`) supersedes `P6B` §8's `FC-b` (`for x in xs if p => e`). Imperative loops write `for x in xs { ... }`; monadic/applicative/comprehension blocks write `for { ... } yield ...`; functional transformations write `xs.filter(...).map(...).sum()`.
2. **`B-614` normalizes function types once:** `types::normalise_modes` (`main.rs:171`) normalizes `Type` nodes inside `fn(...)` parameter lists alongside `FnDef.params`, so `fn(LineRow): Bool` means `fn(borrow LineRow): Bool` everywhere without `borrow` noise.
3. **Shared `TryBlock` & Loop-Fusion Lowering:** Both `FOR-4` `Iter` comprehensions and `P6b-3` `std/iter` pipelines emit identical `While` + `RangeFact::LoopBound` nodes, and both `FOR-2` `Result` comprehensions and `try_fold` `Result`-returning lambdas reuse internal `ExprKind::TryBlock` (`R-OWN-12` first-error `WithClose` + `R-SND-8` `E0408` `Convert` audit).

---

## 4. Standalone Project SDK Toolchain (`caiman` Binary, Native Builder, `caiman mcp`, `B-2439`)

### 4.1 Zero-Config `std/` and `runtime/` Discovery (`loader.rs` + C Driver)

Today `loader::std_root()` (`prototype/src/loader.rs:93-103`) falls back to `env!("CARGO_MANIFEST_DIR")/../std`, tying the binary to the machine path where `cargo build` ran. The `caiman` SDK replaces that fallback with a deterministic 4-tier lookup (cached in `OnceLock`, canonicalized, and keeping `lane 351` `E1501` anti-shadowing intact):

1. **CLI flag `--std-root <dir>`** (explicit per-invocation override; `--runtime-root <dir>` for C headers).
2. **`CAIMAN_STD_ROOT` / `CAIMAN_RUNTIME_ROOT` environment variables** (CI and custom toolchain matrix override).
3. **Installed SDK relative layout** (resolved from `std::env::current_exe()` canonical path `<prefix>/bin/caiman`):
   - `<prefix>/share/caiman/std` and `<prefix>/share/caiman/runtime` (covers `~/.caiman/bin/caiman`, `/opt/caiman/bin/caiman`, Homebrew Cellar, and Linux tarballs with zero environment variables).
4. **Monorepo developer checkout fallback:** `<exe_dir>/../../../std` and `<exe_dir>/../../../runtime` when running `prototype/target/{release,debug}/caiman` in-tree, accepted only if `std/caiman.toml` declares `package = "std"`.

Because `loader::canonical_shown` (`loader.rs:179`, `B-2397`) strips `std_root()` to `"std/<rel>"`, emitted C `#line` directives, `--diagnostics=json`, `caiman index --json`, and `caiman report audit` are **100% path-independent and byte-identical** across machines.

### 4.2 Unified `caiman` Command Set (`COMPILER_ARCH` A1/A5 Split)

Per [FRONT_END_DESIGN.md](FRONT_END_DESIGN.md) §5's reversal trigger (exceeding 9 pure flag-renaming commands), `prototype/` exposes a shared internal `caiman_driver` library module consumed by both `caiman-proto` (unchanged for existing repo gates) and `caiman` (the developer SDK binary):

| Command | Action & Flags | Underlying Engine / Output |
|---|---|---|
| `caiman new <dir> [--template T]` | Scaffolds standalone workspace (`ddd-service` default, `grpc-service`, `cli`, `c-lib`) | Creates `caiman.toml` layers, composition root, PII firewall, `--seed` test, `Dockerfile` |
| `caiman build [opts] [<entry.cm>]` | Native binary/library driver (`--release`, `-o <path>`, `--lib`, `--c-lib`, `--target <triple>`) | Verified MIR $\to$ C11 (`#pragma STDC FP_CONTRACT OFF`) + transitive `c_sources` $\to$ native artifact |
| `caiman run [--c] [--release] [<entry.cm>] [-- args]` | Runs in interpreter (default) or native cached C binary (`--c`) | Quiet stdout (`R-OUT-3`); `CAIMAN_TRACE=on` enables riverflow step trace |
| `caiman sim --seed <N> [faults] [<entry.cm>]` | Deterministic fault-injection simulator (`--loss`, `--max-delay`, `--max-skew`, `--torn`) | Full trace + deterministic 64-bit FNV-1a `trace-hash:` |
| `caiman check [--lint-deny] [--advise] [<paths>]` | Front-end parse + effect + ownership/region/type check + optional pattern hints | Exit `0` / `1` / `2`; supports `--diagnostics=json` (`schema: 1`) |
| `caiman fmt [--check] [<paths>]` | Line-preserving trivia formatter (`lex_layout`, 4-space indent, idempotent, `0` token drift) | Preserves line numbers and `// allow:` / `// core:` comments ([FRONT_END_DESIGN.md](FRONT_END_DESIGN.md) §3) |
| `caiman test [opts] [<paths>]` | Dual-engine (`--engine both|interp|c`), `--sanitize` (ASan+UBSan+LSan), `--seed` test runner | Per-test resource & leak summary (`allocs`, `peak_live_bytes`) |
| `caiman bench [--profile] [--against <base>] [<paths>]` | Release-only benchmark & pprof/counter profiler | Enforces provenance header (`DECISIONS 73.1`) & ratchet |
| `caiman bind inspect\|generate\|test` | C11 header inspector, `.cbind.toml` Stage F1–F4 shim generator, sanitizer harness | `prototype/src/cbind.rs` (`DECISIONS 122.2`) |
| `caiman proto generate <file.proto> --out-dir <dir>` | Pure-Rust proto3 compiler emitting arena-backed `std/grpc_ipc` codecs & typed client/server traits | Zero external `protoc` / C++ dependency |
| `caiman index \| explain \| search \| doc \| report` | `caiman index --json`, `caiman explain <CODE>`, `caiman search <QUERY>`, `doc`, `report audit\|allocs\|contexts\|mono` | Embedded `caiman-index/1` catalog ([CAIMAN_INDEX_SCHEMA.md](../spec/CAIMAN_INDEX_SCHEMA.md)) |
| `caiman mcp [--root <dir>] [--std-root <dir>]` | Zero-dependency `stdio` JSON-RPC 2.0 MCP server (`protocolVersion: "2024-11-05"`) | Serves `caiman://skill/author` + `caiman_check`, `caiman_explain_error`, `caiman_search_std`, `caiman_type_at`, `caiman_test_sim`, `caiman_audit_diff` |

### 4.3 `caiman new` Templates and `caiman build` Native Driver

**`caiman new <dir> --template ddd-service` (Default 5-Layer Workspace, [STD_CQRS.md](../spec/STD_CQRS.md) §4):**
1. **Directory & Layer Graph (`E1504` enforced):**
   - `domain/caiman.toml` (`layer = 3`, `depends = ["std", "decimal"]`, `aggregates = ["Order"]`, `0` FFI)
   - `ports/caiman.toml` (`layer = 4`, `depends = ["std", "decimal", "domain"]`, repository/outbox traits, `0` FFI)
   - `application/caiman.toml` (`layer = 5`, `depends = ["std", "decimal", "domain", "ports", "cqrs"]`, `idempotent fn` command handlers & sagas, `0` FFI)
   - `adapters/caiman.toml` (`layer = 6`, `depends = ["std", "decimal", "domain", "ports", "application", "postgres", "cqrs_pg", "obs"]`)
   - `app/caiman.toml` (`layer = 7`, composition root `app/main.cm` with `@wire` / explicit constructor wiring, `SIGTERM` drain, `/health`, `/metrics`)
2. **Built-in `ErrorPiiFirewallMiddleware` (`G4`, `G5`, [FAILURE_MODEL.md](FAILURE_MODEL.md) #1 & #14):**
   Generated in `app/middleware.cm`: wraps every HTTP (`std/rest`) and gRPC (`std/grpc_ipc`) handler boundary. Signatures accept only sanitized DTOs (any `Classified[T]` response payload fails compilation with `E1401`/`E0406`), and when a handler returns `Err(e)`, the middleware inspects `Error::personal(e)` + `Error::code(e)`: errors with `personal == true` emit **only** the opaque `request_id` and stable `Error::code` (`HTTP 400/422/500`, zero payload text in wire body or `std/obs` JSON logs!).
3. **Seeded Simulation & Minimal `Dockerfile`:**
   - `tests/service_sim.cm`: runs 100 `--seed` schedules with `--loss 0.05 --max-delay 4` asserting idempotency and balance conservation.
   - `Dockerfile`: two-stage build (`FROM caiman-sdk:0.1 AS build` $\to$ `WORKDIR /work` $\to$ `RUN caiman check --lint-deny app/main.cm && caiman build --release -o /out/app app/main.cm` $\to$ minimal runtime stage with `WORKDIR /srv/app`, `USER 65532:65532`, copying only `/out/app` and CA roots).

**`caiman build` Compilation Pipeline:**
- Entry resolution: uses `<entry.cm>` if given, else `app/main.cm`, else `src/main.cm`.
- Supply-chain lock gate: runs `pkg::lock_check` across every loaded package with `[foreign.X]` (`E1502` on missing/mismatched `caiman.lock` SHA-256 or symlinked `c_sources`).
- Emission & caching: lowers verified MIR (`cgen_mir.rs`) to `.caiman-cache/gen/<pkg>.c` with `#pragma STDC FP_CONTRACT OFF` + `-I<runtime_root>`. Compiles each transitive `pkg::used_foreign_libs` `c_sources` entry into `.caiman-cache/obj/<sha256>.o` with `-fvisibility=hidden -ffp-contract=off` (`-O0 -g` dev; `-O2 -DNDEBUG` `--release`) and links `-lm` plus manifest `link` libraries into `-o <bin_path>`.
- Cross-compilation (`--target <triple>`): invokes `zig cc -target <triple>` when `--target` is passed (for example `x86_64-linux-gnu`, `aarch64-linux-gnu`, `x86_64-windows-gnu`), stamping build metadata as `cross-built` so cross-artifacts are never confused with native Tier-1 gate evidence (`DECISIONS 118.64`).

### 4.4 `B-2439` Freestanding Library Hardening (`--emit-c-lib` / `caiman build --c-lib`)

To embed Caiman `@export(symbol: "...")` libraries safely inside multi-threaded Go (`cgo`), Swift (Grand Central Dispatch / Swift Concurrency), and JVM (`JNI` / Panama) hosts without process hijacking or `exit(1)` aborts ([STD_EXPORT_C_LIB.md](../spec/STD_EXPORT_C_LIB.md), [ML_TENSOR_AND_GPU_COMPUTE_SPEC.md](ML_TENSOR_AND_GPU_COMPUTE_SPEC.md) §2.5), `RT_LIB_MODE` enforces four C11 runtime invariants:

```c
/* Emitted in <stem>.h for `--emit-c-lib` and `caiman build --c-lib` */
typedef enum cm_err_code {
    CM_OK           =  0,
    CM_ERR_PANIC    = -1, /* failed internal invariant */
    CM_ERR_BOUNDS   = -2, /* E1410 Bytes/Vec index or slice out of range */
    CM_ERR_OVERFLOW = -3, /* checked signed integer overflow / div-by-zero */
    CM_ERR_UTF8     = -4, /* non-UTF-8 borrow Str input */
    CM_ERR_STACK    = -5, /* per-thread stack limit guard triggered */
    CM_ERR_ARG      = -6, /* NULL pointer with len > 0, len > RT_BYTES_MAX, or SHUTDOWN state */
} cm_err_code_t;

typedef struct cm_error {
    int32_t code;
    uint32_t line;
    char message[248];
} cm_error_t;

CM_EXPORT_VIS int32_t cm_runtime_init(void);                        /* thread-safe, idempotent */
CM_EXPORT_VIS void    cm_runtime_shutdown(void);                    /* thread-safe, idempotent */
CM_EXPORT_VIS void    cm_runtime_set_thread_stack_bytes(size_t sz); /* optional override (min 512 KiB) */
CM_EXPORT_VIS int32_t cm_last_error(cm_error_t* out_err);           /* reads & clears calling thread's TLS error */
```

1. **Idempotent Atomic Lifecycle & Zero Host Hijacking:**
   `cm_runtime_init()` synchronizes via `pthread_once` (POSIX) / `InitOnceExecuteOnce` (Windows) + `_Atomic int32_t cm_rt_state` (`UNINIT -> INITING -> READY -> SHUTDOWN`, allowing clean re-init after shutdown). In `RT_LIB_MODE`, initialization **never** calls `setvbuf(stdout, ...)` and **never** installs or modifies `SIGTERM`, `SIGPIPE`, `SIGUSR1`, or `SIGPROF` signal handlers.
2. **Per-Thread Stack-Limit Guard (`_Thread_local char* rt_tls_stack_limit`):**
   Replaces the single process-global `static char* rt_stack_limit` (`runtime/rt_main.h:14`), which falsely aborts when called from a Go/Swift/JVM worker thread allocated below Thread 0's stack! On `@export` entry when `rt_tls_stack_limit == NULL`, `rt_probe_current_thread_stack()` queries the calling OS thread's true stack lower bound (`pthread_getattr_np` on Linux, `pthread_get_stackaddr_np` - `pthread_get_stacksize_np` on macOS, `GetCurrentThreadStackLimits` on Windows, or `(char*)__builtin_frame_address(0) - cm_thread_stack_bytes` fallback) plus `RT_STACK_RESERVE` (`256 KiB`).
3. **Non-`exit(1)` TLS Recoverable Trap Seam:**
   Each `@export(symbol: "foo")` function emits both `foo(...)` (setting `rt_tls_last_err` and returning `0`/`false`/`0.0` on trap) and `int32_t foo_checked(..., <ret_c_type>* out_ret, cm_error_t* out_err)`. Entry pushes a `_Thread_local cm_trap_frame` (`jmp_buf` + thread-local scratch arena mark); `rt_fail_b` / `rt_deep` in `RT_LIB_MODE` writes `(code, line, msg)`, frees any thread-local scratch allocations made since call entry (`0` leaks on trap!), and `longjmp`s to the `@export` boundary—**never calling `exit(1)` or `abort()` inside a host runtime**.
4. **Zero-Copy Non-Owning `rt_bytes` View & Thread-Local Scratch:**
   Fixed-capacity `borrow Bytes` and in-place `var Bytes` arguments pass stack-local non-owning `rt_bytes` descriptors (`{ .p = (uint8_t*)p, .len = p_n, .cap = p_n, .owned = 0 }`) with **`0` `malloc` and `0` `memcpy`**, rejecting any attempt to grow capacity (`owned == 0` resize traps cleanly with `CM_ERR_BOUNDS`). Internal scratch `Bytes`/`Str` allocations in `RT_LIB_MODE` use `malloc`/`free` tracked on `cm_trap_frame` instead of unsynchronized global `rt_pool[]`.

---

## 5. Hardware GPU Compute Backends & Multi-Cloud KMS (`std/tensor_metal`, `std/tensor_cuda`, `std/onnx`, `std/kms_aws`)

All GPU packages build on Stage-1 (`tw38`, [ML_TENSOR_AND_GPU_COMPUTE_SPEC.md](ML_TENSOR_AND_GPU_COMPUTE_SPEC.md) Parts 3–4): `std/dlpack` (`DLManagedTensorVersioned` v1.0), `std/arrow` (`ArrowDeviceArray` 128 B LP64), and `std/gpu`'s linear Stage-F2 `@foreign resource type` handles (`DeviceContext`, `DeviceStream`, `DeviceTensor`, `ReadOnlyTensor`, `PinnedHostBuffer`, `InFlightTicket`, `CommandBatch`, `ClassifiedDeviceTensor`) with **`O(1)` non-blocking `close()` / `on_unwind`** and C11 deferred-reclaim queues. Every package loads vendor libraries via `dlopen`/`dlsym` (`0` mandatory GPU SDKs on CI hosts) and ships a sanitized C11 mock driver for Tier-1 CI.

### 5.1 `std/tensor_metal`: Apple Silicon Unified-Memory Zero-Copy & MPS Kernels

Manifest: `std/tensor_metal/caiman.toml` (`package = "tensor_metal"`, `layer = 3`, `depends = ["std", "dlpack", "arrow", "gpu"]`, `shared = ["std", "dlpack", "arrow", "gpu"]`; `[foreign.Metal]` with `header = "dlfcn.h"`, `c_sources = ["cm_tensor_metal.c"]`). `cm_tensor_metal.c` dynamically resolves `MTLCreateSystemDefaultDevice`, `MPSMatrixMultiplication`, and `MPSGraph` selectors through `libobjc.A.dylib` (`objc_msgSend` function-pointer casts in strict C11, `0` Objective-C `.m` flags; non-Apple platforms return `Err(GpuError::BackendUnavailable)` per `DECISIONS 118.64`).

```caiman
// Zero-copy unified-memory promotion (16 KiB page-aligned PinnedHostBuffer -> MTLResourceStorageModeShared)
pub fn metal_tensor_from_pinned_shared(
    ctx: borrow DeviceContext,
    host: own PinnedHostBuffer,
    shape: Slice[Int],
    dtype: DLDataType
): Result[GpuError, DeviceTensor] with Foreign[Metal]

pub fn metal_reclaim_pinned_shared(
    ctx: borrow DeviceContext,
    tensor: own DeviceTensor
): Result[GpuError, PinnedHostBuffer] with Foreign[Metal]

// Concrete MPSMatrixMultiplication & MPSGraph kernels (all non-blocking enqueue -> linear InFlightTicket)
pub fn metal_matmul(
    stream: borrow DeviceStream, a: borrow ReadOnlyTensor, b: own DeviceTensor,
    out: own DeviceTensor, trans_a: Bool, trans_b: Bool
): Result[GpuError, InFlightTicket] with Foreign[Metal]

pub fn metal_gemm_int8(
    stream: borrow DeviceStream, a_i8: borrow ReadOnlyTensor, b_i8: own DeviceTensor,
    dequant_scale: Float, out_f32: own DeviceTensor
): Result[GpuError, InFlightTicket] with Foreign[Metal]

pub fn metal_softmax(
    stream: borrow DeviceStream, x: own DeviceTensor, axis: Int
): Result[GpuError, InFlightTicket] with Foreign[Metal]

pub fn metal_layernorm(
    stream: borrow DeviceStream, x: own DeviceTensor,
    gamma: borrow ReadOnlyTensor, beta: borrow ReadOnlyTensor, eps: Float
): Result[GpuError, InFlightTicket] with Foreign[Metal]

pub fn metal_conv1d(
    stream: borrow DeviceStream, x: own DeviceTensor,
    weight: borrow ReadOnlyTensor, bias: borrow ReadOnlyTensor, stride: Int, pad: Int
): Result[GpuError, InFlightTicket] with Foreign[Metal]
```

- **Zero-Copy Unified Memory Invariant (`0` PCIe / DRAM Copies):**
  - On `aarch64-macos`, `PinnedHostBuffer` allocates `16,384`-byte page-aligned memory (`posix_memalign(&p, 16384, round_up_16k(bytes))`). `metal_tensor_from_pinned_shared` calls `newBufferWithBytesNoCopy:length:options:deallocator:` (`MTLResourceStorageModeShared`, custom atomic-RC `cm_gpu_buf` deallocator) and consumes `own PinnedHostBuffer` via the handle shell-detach rule (`E0102` prevents any CPU read/write while `DeviceTensor` or `InFlightTicket` owns the buffer!).
  - **`ClassifiedDeviceTensor` Separation:** `metal_tensor_from_pinned_shared` returns `DeviceTensor`, never `ClassifiedDeviceTensor`. Classified tensors strictly enforce `MTLResourceStorageModePrivate` + `MTLBlitCommandEncoder` `fillBuffer(..., 0)` scrub-before-free so sensitive activations never reside in host-mappable unified pages.
- **Graph & Fence Execution:** `cm_tensor_metal.c` caches compiled `MPSGraphExecutable` instances in a bounded 64-entry `(op_kind, dtype, rank, dims_hash)` LRU table per `DeviceContext`. `[cmdBuf addCompletedHandler:]` marks the `cm_gpu_ticket` atomic state `SIGNALED` and writes 1 byte to the completion pipe/wakeup fd (or unblocks Stage-F3 `cm_mtl_wait_ticket_id`), so cooperative riverflows suspend without blocking the shard thread.

### 5.2 `std/tensor_cuda`: Stream-Ordered `cuMemAllocAsync`, `cuBLASLt`, and Reactor `cuEvent` Fences

Manifest: `std/tensor_cuda/caiman.toml` (`package = "tensor_cuda"`, `layer = 3`, `depends = ["std", "dlpack", "arrow", "gpu"]`, `shared = ["std", "dlpack", "arrow", "gpu"]`; `[foreign.Cuda]` with `link = "dl"`, `header = "dlfcn.h"`, `c_sources = ["cm_tensor_cuda.c"]`).

```caiman
pub enum CudaComputeMode { Fp32Pedantic, Tf32Fast, Fp16AccumFp32, Bf16AccumFp32, Int8AccumInt32 }

pub fn cuda_alloc_async(
    stream: borrow DeviceStream, shape: Slice[Int], dtype: DLDataType
): Result[GpuError, DeviceTensor] with Foreign[Cuda]

pub fn cuda_upload_async(
    stream: borrow DeviceStream, src: own PinnedHostBuffer, dst: own DeviceTensor
): Result[GpuError, InFlightTicket] with Foreign[Cuda]

pub fn cuda_download_async(
    stream: borrow DeviceStream, src: own DeviceTensor, dst: own PinnedHostBuffer
): Result[GpuError, InFlightTicket] with Foreign[Cuda]

pub fn cuda_cublaslt_gemm(
    stream: borrow DeviceStream, mode: CudaComputeMode,
    a: borrow ReadOnlyTensor, b: own DeviceTensor, out: own DeviceTensor, epilogue_bias: Option[borrow ReadOnlyTensor]
): Result[GpuError, InFlightTicket] with Foreign[Cuda]

pub fn cuda_softmax(stream: borrow DeviceStream, x: own DeviceTensor, axis: Int): Result[GpuError, InFlightTicket] with Foreign[Cuda]
pub fn cuda_layernorm(stream: borrow DeviceStream, x: own DeviceTensor, gamma: borrow ReadOnlyTensor, beta: borrow ReadOnlyTensor, eps: Float): Result[GpuError, InFlightTicket] with Foreign[Cuda]
pub fn cuda_conv1d(stream: borrow DeviceStream, x: own DeviceTensor, weight: borrow ReadOnlyTensor, bias: borrow ReadOnlyTensor, stride: Int, pad: Int): Result[GpuError, InFlightTicket] with Foreign[Cuda]
```

1. **Stream-Ordered Memory & Bounded `cuBLASLt` Workspace:**
   - `cuda_alloc_async` invokes `cuMemAllocAsync(&dptr, nbytes, cu_stream)` against the device's `CUmemoryPool`, pairing `cuMemFreeAsync` on close when fences are pending (`0` global device-wide `cudaMalloc` synchronization stalls!).
   - Each `DeviceStream` pre-allocates one bounded `cuBLASLt` workspace buffer (default `8 MiB`, cap `32 MiB`) at stream creation; `cublasLtMatmulAlgoGetHeuristic` filters strictly to `workspaceSize <= stream->ws_bytes`, guaranteeing **`0` hidden per-GEMM VRAM allocations**.
   - Non-GEMM ops (`softmax`, `layernorm`, `conv1d`) load deterministic PTX kernels pinned in `std/tensor_cuda/caiman.lock` (`E1502` SHA-256 verified) via `cuModuleLoadDataEx`—requiring **`0` `nvcc` compiler binaries** on build or deployment hosts.
2. **Non-Blocking `cuEvent` Fence Integration with Caiman Riverflow Reactor:**
   - Every submitted ticket records `cuEventRecord(ticket->ev, cu_stream)` (`CU_EVENT_DISABLE_TIMING`).
   - Why not `cuLaunchHostFunc` directly? CUDA's driver specification blocks later stream work behind a host callback and forbids calling CUDA APIs inside it. Instead, `cm_tensor_cuda.c` runs **one lightweight per-process C11 event-watcher thread** (started lazily via `pthread_once` on first CUDA context open, or falls back to Stage-F3 `blocking: true, deadline: ms` `cm_cuda_event_wait_id` with `cuCtxSetCurrent(job->cu_ctx)`):
     - Enqueueing `gpu_await_*` first polls `cuEventQuery(ticket->ev)` (`O(1)` non-blocking): if `CUDA_SUCCESS`, the riverflow continues immediately with `0` context switches.
     - If `CUDA_ERROR_NOT_READY`, the riverflow registers the ticket with the watcher queue and suspends on its reactor wakeup descriptor (`eventfd` on Linux `epoll`/`io_uring`, pipe/`kqueue` on portable). Once `cuEventQuery` / `cuEventSynchronize` completes (or `deadline_ms` expires), the watcher signals the reactor fd, waking the riverflow while **zero OS scheduler shard threads ever block**.
     - On riverflow cancellation or timeout (`R-CAN-3`), `ticket` transitions to `Orphaned`; the watcher holds `PinnedHostBuffer` and `DeviceTensor` slabs alive until `ticket->ev` physically signals before running `cuMemFreeAsync` (or `cuMemsetD8Async(..., 0)` for `ClassifiedDeviceTensor`), preventing DMA use-after-free.

### 5.3 `std/onnx` Opt-In GPU Execution Providers (`CoreML`, `CUDA`, `TensorRT`)

Extends `std/onnx` ([STD_ONNX.md](../spec/STD_ONNX.md), `DECISIONS 119.2`) with explicit accelerator selection, thread-safe `OrtEnv` caching, and `Classified` PII guardrails:

```caiman
pub enum OnnxEp {
    CpuOnly,
    CoreMl { enable_on_subgraphs: Bool, require_ane: Bool },
    Cuda { device_id: Int, vram_limit_bytes: Int },
    TensorRt { device_id: Int, fp16: Bool },
}

pub fn onnx_session_open_ep(
    model_path: Str, ep: OnnxEp, intra_threads: Int
): Result[OnnxError, OrtSession] with Foreign[Onnx]

pub fn onnx_run_dlpack_async(
    sess: borrow OrtSession, input: own DlTensorHandle, out_buf: own DeviceTensor, deadline_ms: Int
): Result[OnnxError, Pair[DlTensorHandle, DeviceTensor]] with Foreign[Onnx], Suspend, Clock
```

- **Fail-Closed Explicit EP Selection ([FAILURE_MODEL.md](FAILURE_MODEL.md) #15):** `CpuOnly` remains the default of `onnx_session_open`. When a caller requests `CoreMl`, `Cuda`, or `TensorRt`, `cm_onnx.c` looks up `OrtSessionOptionsAppendExecutionProvider_CoreML` / `SessionOptionsAppendExecutionProvider_CUDA_V2` / `SessionOptionsAppendExecutionProvider_TensorRT_V2` via `dlsym` + `OrtApi`. If the EP plugin or GPU device is absent, session creation fails explicitly with `Err(OnnxError::LibraryNotFound)` / `Err(OnnxError::ModelLoad)`—**never silently degrading to slow CPU execution behind the caller's back**.
- **`OrtEnv` Process-Wide Mutex Cache:** `cm_onnx.c` protects the shared `(dlopen_handle, OrtApi*, OrtEnv*)` singleton with a `pthread_mutex_t` and `atomic_size_t live_sessions` counter, eliminating `CreateEnv` races when multiple shards or Stage-F3 workers open sessions concurrently.
- **`Classified` PII Refusal (`E1401` / `E0406`) & TensorRT Cache Ban:** Notice `OnnxEp::TensorRt` exposes **no `engine_cache_dir` disk persistence field** on classified-capable builds, and `onnx_run_dlpack_async` accepts only non-classified `DlTensorHandle` / `DeviceTensor` (`Classified[T]` and `ClassifiedDeviceTensor` fail type-checking with **`E1401`**!). Sensitive OCR workloads use `onnx_ocr_run_ep_u8(...) -> Result[OnnxError, Classified[Str]]` (keeping TensorRT disk serialization disabled, validating float finiteness `x - x == 0.0` before `to_int`, and requiring `onnx_redact_pii` over `Channel[RevealEntry]`).

### 5.4 `std/kms_aws`: Layer-5 AWS KMS SigV4 over `std/httpsclient` + `std/crypto`

Completes multi-cloud Layer-5 KMS parity alongside `std/kms` (Layer-4 core `CMKMS1` envelope + `LocalHsmMock` + `TestEnvelopeStore`, [STD_KMS.md](../spec/STD_KMS.md)) and `std/kms_gcp` (Layer-5 GCP Cloud KMS):

```toml
# std/kms_aws/caiman.toml
package = "kms_aws"
layer = 5
depends = ["std", "crypto", "httpsclient", "kms"]
shared = ["std", "crypto", "kms"]
exposes = ["*"]
opaque = ["KmsAwsClient", "AwsIamCredentials"]
```

```caiman
pub fn kms_aws_creds_new(
    access_key_id: Str, secret_access_key: var Bytes, session_token_opt: var Bytes
): Result[KmsError, AwsIamCredentials] with Foreign[Kms], Foreign[Crypto]

pub fn kms_aws_client_open(
    region: Str, kek_arn: Str, alg: KmsAlg, ca_cert_path: Str, deadline_ms: Int
): Result[KmsError, KmsAwsClient] with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn

pub fn kms_aws_client_close(client: own KmsAwsClient) with Foreign[Tls], Net, Suspend

pub fn kms_aws_generate_data_key(
    client: borrow KmsAwsClient, creds: borrow AwsIamCredentials, subject_key_id: borrow Bytes
): Result[KmsError, Pair[Dek, WrappedDek]]
    with Foreign[Kms], Foreign[Crypto], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock

pub fn kms_aws_decrypt(
    client: borrow KmsAwsClient, creds: borrow AwsIamCredentials,
    wrapped: borrow WrappedDek, expected_subject_key_id: borrow Bytes
): Result[KmsError, Dek]
    with Foreign[Kms], Foreign[Crypto], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock
```

- **Pooled Keep-Alive Transport (`std/httpsclient`):** Replaces single-shot per-call TCP+TLS handshakes with `HttpsClient` (`max_per_host = 4`, `idle_ttl_ms = 60000`, `follow_redirects = false`, mandatory X.509 + SNI verification, `https_split_deadline(deadline_ms)` enforcing 15% DNS / 20% connect / 25% TLS / 40% response budgets).
- **Zero-Leak AWS SigV4 (`AWS4-HMAC-SHA256`) + STS Session Tokens:**
  - `kms_aws_creds_new` moves `secret_access_key` and optional `session_token_opt` (for EKS IRSA / ECS workload roles) into Stage-F2 `KmsSecret` handles and unconditionally runs `wipe()` (`OPENSSL_cleanse`) on both caller `var Bytes` buffers on `Ok` and `Err`.
  - Canonical request signs `content-type:application/x-amz-json-1.1`, `host:kms.<region>.amazonaws.com`, `x-amz-date`, optional `x-amz-security-token`, and `x-amz-target` (`TrentService.GenerateDataKey` or `TrentService.Decrypt`), plus SHA-256 of the JSON body containing `"EncryptionContext":{"subject_key_id":"<hex32>"}`.
  - All four intermediate 32-byte SigV4 HMAC keys (`kDate`, `kRegion`, `kService`, `kSigning`), the Authorization header buffer, and the JSON response `Plaintext` base64 buffer are allocated via `secret_new` and cleansed via `wipe()` before returning Stage-F2 `Dek`.
- **Deterministic Fault Mapping:** HTTP `429` / `ThrottlingException` $\to$ `KmsError::RateLimited`; `400` `KMSInvalidStateException` / `NotFoundException` $\to$ `KmsError::KeyShredded` (preserving GDPR Art. 17 crypto-shredding parity with `broker/s1` and `CMSNAP01`); `InvalidCiphertextException` or `subject_key_id` mismatch (`!ct_equal`) $\to$ `KmsError::IntegrityFailed`; `401`/`403` / `ExpiredTokenException` $\to$ `KmsError::AuthFailed`; `HttpsError::*Timeout` / `5xx` $\to$ `KmsError::BackendUnavailable`.

---

## 6. Guarantees (`G1..G8`), Failure Model, `--seed` Simulation, and Pre-Registered Triggers

### 6.1 Mapping to [ARCHITECTURE.md](ARCHITECTURE.md) Guarantees `G1..G8` and [FAILURE_MODEL.md](FAILURE_MODEL.md)

| Guarantee | Enforcement Across D5 Subsystems | Failure Model Categories Covered |
|---|---|---|
| **G1 (Memory safety)** | `std/iter` lends source roots (`E0118`); `collect_in(a)` stamps `Vec[A]@a` (`E0202`); `B-147` `root_check` blocks slice borrow escape; `DeviceTensor` $\to$ `InFlightTicket` linear `own` moves (`E0102`, `E0107`) + orphaned-ticket fence retention eliminate CPU/GPU DMA UAF. | `#5` Cancellation unwind, `#6` Arena/VRAM bounds, `#8` `B-2439` TLS trap recovery. |
| **G2 (No data races)** | `std/par` `par_map`/`par_fold` require `Send` (`E0401`/`E0403`) + pure callbacks + read-only slice lending; `B-2439` eliminates unsynchronized `rt_pool`/`rt_stack_limit` globals in `--c-lib`; `OrtEnv` mutex cache prevents `dlopen` init races. | `#8` Thread-safe `--c-lib` embedding, `#16` Foreign boundary isolation. |
| **G3 (Effect honesty)** | `P6b-1` set effect variables `with E` (`E0301`, `E0303`) propagate exact effects through `std/iter` and `par_map_io` while keeping pure `map`/`par_map` effect-free; GPU & KMS declare `Foreign[Metal\|Cuda\|Onnx\|Kms]`, `Net`, `Suspend`, `Clock`. | `#18` Compile-time `E0301`/`E0303` diagnostics + `caiman report audit`. |
| **G4 (Failure discipline)** | All fallible APIs return `Result[E, T]` error-first (`E0504` must-use); `reduce`/`min`/`max` return `Option[T]`; `ErrorPiiFirewallMiddleware` redacts `personal: true` errors; `B-2439` traps invariant stops into `cm_error_t` instead of `exit(1)`. | `#1` Domain errors, `#2` Transient (`RateLimited`), `#3` Permanent (`IntegrityFailed`), `#13` `try_fold` partial failure. |
| **G5 (Type & PII discipline)** | `Classified[T]` lacks `Ord`/`Hash`/`Eq` (`E1401` in `group_by`/`sort_by`), is rejected by `OnnxEp` raw DLPack (`E1401`), uses private scrubbed VRAM (`ClassifiedDeviceTensor`), and enforces `E0408` `idempotent fn` on `par_map_io_retry`. | `#2` Idempotent retry only, `#14` Fail-closed PII/KMS audit & key shredding. |
| **G6 (Boundaries)** | 5-layer `caiman new` DDD template (`E1504`, `E0706` `opaque`/`aggregates`); `lane 351` `E1501` blocks fake `std` manifests in exe-relative discovery; `caiman.lock` pins C/PTX SHA-256 (`E1502`). | `#18` Build/package boundary errors (`E1501..E1507`). |
| **G7 (Cancellation & deadlines)** | `try_fold_ctx` and `par_map_io` propagate `D1` `Context` deadlines; `cm_gpu_*_close` is `O(1)` non-blocking on shard threads; Stage-F3 GPU/ONNX waits require `deadline:` (`E0803`); `std/kms_aws` uses `https_split_deadline`. | `#4` Deadline exceeded, `#5` Cooperative cancellation, `#17` `max_concurrency` load bound. |
| **G8 (Execution target)** | Core IR seam remains reserved post-v1 (`DECISIONS 119.1`); `std/tensor_metal` and `std/tensor_cuda` deliver hardware GPU compute today via audited Stage-F2/F3/F4 packages without widening core calculus. | `#15` Explicit `BackendUnavailable` / `LibraryNotFound` (never silent fallback). |

### 6.2 `--seed` Deterministic Simulation Strategy

1. **`std/iter` & `std/par` Schedule-Invariance Suite:** Runs every `std/iter` and `std/par` combinator across `interp`, `--run-mir`, and `--run-c` (`ASan+UBSan+LSan`) over `200` seeds (`--seed 1..200 --loss 0.1 --max-delay 8 --max-skew 5`). Verifies `float_bits` bit-identity of `par_fold`/`par_reduce` across worker counts `W in {1, 2, 4, 8}` and confirms `par_map_io` leaves `0` unclosed resources or unjoined riverflows when any arm fails or `ctx` expires.
2. **Hardware-Free Sanitized Mock GPU Harnesses (`mock_metal.c`, `mock_cuda.c`, `mock_ort_ep.c`):** Built by `caiman bind test --sanitize` on every Tier-1 CI platform (`aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu` when `P4` lands). Injects out-of-order fence completions, `OutOfVram`, `DeviceLost`, and mid-flight riverflow cancellation to prove `0` leaks, `0` UAFs, and `0` blocking calls inside `cm_gpu_*_close`.
3. **`std/kms_aws` Fault & Vector Harness:** Validates SigV4 against official NIST/AWS canonical request vectors (using synthetic non-pattern key IDs such as `"TEST_KEY_ID_01"`) and runs `200` seeded loopback fault runs (`429` retry, truncated TLS body, `KMSInvalidStateException` crypto-shredding, `OPENSSL_cleanse` counter verification).

### 6.3 Pre-Registered Benchmark & Reversal Triggers (Set Before Start)

Per `DECISIONS 62.3`, `73.1`, `87.2`, and `118.65` ruling 4, instruction counts (`instructions:u` / `callgrind` Ir) and runtime allocation counters ([STATS_JSON.md](../spec/STATS_JSON.md)) are registered before implementation and never loosened after measurement:

| ID | Pre-Registered Measure & Provenance Command | Pass Bar | Reversal Action if Bar Fails After 1 Fix Round |
|---|---|---|---|
| **RN-D5-1** | 4-stage fused `std/iter` chain (`filter -> enumerate -> map -> fold`) vs hand-written `while` loop (`C via gcc -O2 -ffp-contract=off`, $M=10^6, R=10$) | **`<= 1.02x`** instructions (`K6-1`) and **`0`** heap allocs (`--emit-allocs`) | Block `std/iter` merge; inspect `mono::fuse_chains` residual temporaries before shipping. |
| **RN-D5-2** | `xs.map(f).enumerate().map(g).to_vec()` ($N=10^4$) and `.collect_in(req_arena)` under `CAIMAN_STATS_JSON=1` | `to_vec`: `allocs_delta == 1`, `alloc_grow == 0`; `collect_in`: **`0` heap allocs** | Reject dynamic push fallback for `Exact(N)` sources; fix `SizeHint` propagation. |
| **RN-D5-3** | `par_fold` / `par_reduce` over $10^6$ IEEE-754 `Float`s across `W in {1, 2, 4, 8}` workers (`-ffp-contract=off`) | **`0` bit difference** (`float_bits` identical across all `W` and engines) | Forbid `Float` in `par_reduce` until tree index schedule bug is eliminated. |
| **RN-D5-4** | `caiman check` & `caiman mcp` (`caiman_check` warm JSON-RPC) on 5-layer `ddd-service` (`2,500` LOC); `caiman` binary size vs `caiman-proto` | Median **`< 50 ms`** on Apple Silicon dev host; binary size **`<= 1.15x`** | Split `caiman-mcp` into a sibling workspace binary (`SELF_DOCUMENTED_DX_AND_MCP_SPEC.md` §6 trigger). |
| **RN-D5-5** | `B-2439` `--c-lib` 16-pthread C harness (`10^5` calls/thread, `1 MiB` `var Bytes` slab + 1% injected OOB/UTF-8 traps) under TSan + ASan + LSan | **`0` sanitizer errors**, **`0` `exit(1)`**, **`0` slab `memcpy`**, wrapper tax **`<= 50` instructions** | Keep multi-threaded `--c-lib` behind explicit experimental gate (`ML_TENSOR_AND_GPU_COMPUTE_SPEC.md` `O12`). |
| **RN-D5-6** | `std/tensor_metal` `metal_tensor_from_pinned_shared` (`16 MiB` buffer) & `cm_gpu_*_close` on shard thread | **`bytes_copied == 0`**; `cm_gpu_*_close` **`< 500` instructions** (`0` blocking waits) | Reject any closer calling `waitUntilCompleted` / `cuEventSynchronize` on shard thread. |

---

## 7. Open Owner Decisions (`O1..O8`) and Implementation Backlog

### 7.1 Open Owner Decisions (`O1..O8`)

| ID | Decision Question | Options & Concrete Trade-Offs | Clear Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **O1** | Unconsumed `std/iter` adapter chains (`xs.map(f)` without terminal consumer) | **A:** Compile-time error `E1417` naming `.to_vec()` / `.collect_in(a)` / `.fold(...)` (`P6B` `I3`).<br>**B:** Implicitly materialize into heap `Vec[B]`.<br>**C:** Build generic lazy iterator structs (`I2`) in v1. | **Option A (`E1417` until consumed).** Prevents hidden heap allocations (Option B violates "a line means what it says") and avoids delaying v1 on generic structs + associated types (Option C). | `RN-8`: if `>= 3` real std/broker sites need storable unconsumed iterators, schedule `I2` post-v1 (surface syntax stays 100% compatible). |
| **O2** | `?` operator inside `try_fold` / `par_map_io` `Result`-returning lambdas | **A:** Allow `?` inside lambdas whose expected return type is `Result[ErrT, R]` (scoped to the lambda via internal `TryBlock`); reject `?` with `E0502` in non-`Result` lambdas.<br>**B:** Forbid `?` in all lambdas (`P6B` §5 draft). | **Option A (lambda-scoped `TryBlock` `?`).** Eliminates verbose `match step(x) { Ok(v) => ..., Err(e) => Err(e) }` boilerplate inside `try_fold` and `par_map_io` with zero ambiguity about return target. | If blind-author tests show confusion expecting `?` inside a lambda to exit the outer function rather than the `try_fold` pipeline. |
| **O3** | Unifying `for { ... } yield` (`FOR-4`) and `std/iter` chains vs `P6B` `FC-b` (`for x in xs => e`) | **A:** One comprehension form (`for { ... } yield` / `FOR-0` `O1` ruling) + `.filter().map()` method chains; retire `FC-b`.<br>**B:** Ship both `for { ... } yield` and `for x in xs => e`. | **Option A (retire `FC-b`).** Upholds [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §1 ("one obvious way, no second spelling") and shares one loop-fusion pass. | If owner prefers one-line `for x in xs => e` over `xs.map(x => e)` in blind-author readability trials. |
| **O4** | `std/par` CPU execution substrate vs `DECISIONS 120.1` 1-vCPU pod model | **A:** Bounded pure-compute worker pool (`CAIMAN_PAR_THREADS`, defaulting to `1` in 1-vCPU service pods and `N_cores` in CLI/batch/workstation runs) with inline `0`-overhead fast path when `threads == 1` or `N <= 1024`.<br>**B:** Wait for full multi-shard riverflow scheduler before shipping `std/par`. | **Option A.** Respects `120.1` (`0` extra threads in 1-vCPU microservice pods) while immediately unlocking deterministic multi-core `par_map`/`par_fold` for `caiman` CLI, batch ETL, and workstation workloads. | Once multi-shard work-stealing riverflows land, route `std/par` chunks over shard workers with zero API change. |
| **O5** | `caiman` SDK binary layout & `std/` discovery | **A:** Extract internal `caiman_driver` lib inside `prototype/`, ship `caiman` `[[bin]]` alongside `caiman-proto`, resolve `../share/caiman/{std,runtime}` relative to `current_exe()` (`CAIMAN_STD_ROOT` override).<br>**B:** Embed `std/*.cm` and `runtime/*.h` as `include_str!` inside the `caiman` binary. | **Option A (exe-relative `share/caiman/`).** Keeps standard library `.cm` and `.h` files inspectable in editors/debuggers and supports `[foreign.X]` `c_sources` paths cleanly without temp-dir extraction on every build. | If single-file zero-tarball distribution is requested for `v0.1.0`, add an embedded-bundle extraction cache in `~/.caiman/cache/<commit>/` as tier 3b. |
| **O6** | `B-2439` `--c-lib` recoverable error C ABI | **A:** Emit both `sym(...)` (sets TLS `cm_last_error`, returns zeroed sentinel on trap) and `int32_t sym_checked(..., <ret>* out, cm_error_t* err)` in `<stem>.h`.<br>**B:** Change `sym(...)` signature itself to take `cm_error_t*`. | **Option A (dual `sym` + `sym_checked`).** Preserves 100% source compatibility with existing `@export` callers ([STD_EXPORT_C_LIB.md](../spec/STD_EXPORT_C_LIB.md)) while giving Go/Swift/JNI hosts an explicit thread-safe status+error return. | If breaking pre-v1 `@export` C callers is preferred over emitting two symbols per `@export`, collapse to `sym_checked` before `v0.1.0`. |
| **O7** | `std/tensor_cuda` async `cuEvent` completion wakeup | **A:** `cuEventQuery` fast path + lazy per-process C11 event-watcher thread signaling shard reactor `eventfd`/pipe.<br>**B:** Stage-F3 `blocking: true` OS pool worker per `gpu_await` (`cm_cuda_event_wait_id`).<br>**C:** `cuLaunchHostFunc` driver callback. | **Option A (with Option B fallback).** Supports thousands of concurrent in-flight GPU tickets using `1` watcher thread (vs tying up an F3 worker per ticket in B) and avoids CUDA's `cuLaunchHostFunc` stream-blocking hazards (C). | If a cloud container sandbox restricts background helper threads, fall back to Option B (`Stage F3` waiter) via `CAIMAN_CUDA_WAIT=f3`. |
| **O8** | AWS KMS package layering (`std/kms_aws` vs `std/kms`) | **A:** Add Layer-5 `std/kms_aws` over `std/httpsclient` (keep-alive H1/H2, split deadlines, STS session tokens) and deprecate single-shot AWS HTTP code inside Layer-4 `std/kms`.<br>**B:** Keep AWS HTTP transport inside Layer-4 `std/kms`. | **Option A (dedicated Layer-5 `std/kms_aws`).** Mirrors `std/kms_gcp` (`layer = 5`), keeps Layer-4 `std/kms` minimal, and gains connection pooling + HTTP/2 + split deadlines from `std/httpsclient`. | If `depends = ["kms_aws"]` migration churn in existing tests outweighs pooling gains, retain thin forwarding aliases in `std/kms` until `v0.2`. |

### 7.2 Volley Relay Implementation Backlog Breakdown (`D5-01 .. D5-12`)

Every work item enforces `<= 5` testable blocking criteria, size `S` or `M`, dual-engine + sanitizer verification, and strict file scope:

| Item ID | Size | Title & Exact File Scope | `depends_on` | Testable Blocking Criteria (`<= 5`) |
|---|---|---|---|---|
| **D5-01** | `M` | **`P6b-1` Function Types & Set Effect Variables (`with E`)**<br>`prototype/src/{parser,checker,types,mono,main}.rs`, `GRAMMAR.ebnf`, `docs/spec/ERROR_CODES.md` | `B-614`, `FOR-0` | 1. `fn(A): B with E` normalizes under `B-614` and substitutes call-site effect sets (`E0301`, `E0303`).<br>2. `RN-1` (`<= 1.03x` front-end on 100k LOC) & `RN-2` (`<= 1.5x` depth-2000 fixpoint) met.<br>3. `RN-3` (`<= 2.0x`) & `RN-4` (`<= 1.5x` gcc) met at $K=800$.<br>4. Emitted C has `0` function pointers; `--emit-mono-stats` exact.<br>5. `complexity_ratchet.py` keywords `<= 31`, contextual `13`, codes `<= 100`. |
| **D5-02** | `M` | **`P6b-2` Non-Escaping Lambdas, Capture Inference & `TryBlock` `?`**<br>`prototype/src/{parser,types,mono,main}.rs`, `prototype/tests/closures_core.rs` | `D5-01`, `FOR-3` | 1. Scala-form lambdas (`x => e`, `(i, x) => e`, block body) parse & run on `interp`, `mir`, `cgen_mir`.<br>2. Capture modes (`copy`, `borrow`, `var`, refused `Resource`, `E0118` double-`var`) + `--emit-captures` verified.<br>3. `B-147` `root_check` refuses escaping slice captures.<br>4. `?` inside `Result`-returning lambda exits lambda only (`E0502` on non-`Result`); 2nd-pass recheck mandatory.<br>5. Mac & Linux VM gates pass under ASan+UBSan+LSan. |
| **D5-03** | `M` | **`std/iter` Fused Stage Adapters & Scalar/Fallible Consumers**<br>`prototype/src/mono.rs`, `std/iter.cm`, `prototype/tests/iter_fusion.rs` | `D5-02`, `FOR-4` | 1. All `17` adapters + `fold`/`reduce`/`try_fold`/`try_fold_ctx`/`sum`/`min`/`max`/`find`/`any`/`all` pass edge cases on all engines.<br>2. `RN-D5-1` met (`<= 1.02x` loop instructions, `0` allocs in `--emit-allocs`).<br>3. Unconsumed adapter chain emits `E1417` with actionable help.<br>4. `try_fold_ctx` cancels deterministically on `D1` `Context` deadline with `0` resource leaks.<br>5. `RangeFact::LoopBound` eliminates `Check::Bounds` on fused `Vec`/`Bytes`/`a..b` chains. |
| **D5-04** | `M` | **SwissTable v2 Grouping, Sorting, `to_vec` Pre-Sizing & `collect_in(arena)`**<br>`prototype/src/{types,mir_lower,cgen_mir,mono}.rs`, `std/iter.cm`, `std/data.cm` | `D5-03` | 1. `group_by`, `count_by`, `index_by`, `to_map` backed by SwissTable v2 pass collision/empty/10k-key parity tests.<br>2. `sort_by` / `sort_by_key` are stable `O(N log N)` and reject `Float`/`Classified` keys (`E0601`/`E1401`).<br>3. `RN-D5-2` met (`to_vec` on `Exact(N)`: `1` alloc, `alloc_grow == 0`; `collect_in(a)`: `0` heap allocs).<br>4. Returning or sending `Vec[A]@a` from `collect_in(a)` fails with `E0202`; arena budget overflow caught.<br>5. ASan+UBSan+LSan clean across `interp`, `mir`, `cgen_mir`. |
| **D5-05** | `M` | **`P6b-4` Escaping Closures (Defunctionalization) & `std/par` Combinators**<br>`prototype/src/{types,mono}.rs`, `std/par/`, `prototype/tests/par_pkg.rs` | `D5-03`, `D1` | 1. Escaping closures lower to `Fn$<hash>` enums (`0` C fn pointers, `Send` from captures, once-closures `E0102`).<br>2. `par_map`, `par_filter`, `par_fold`, `par_reduce` reject impure or non-`Send` callbacks (`E0301`, `E0403`).<br>3. `RN-D5-3` met (`0` `float_bits` diff across `W in {1, 2, 4, 8}` and `200` `--seed` schedules).<br>4. `par_map_io` enforces `max_concurrency`, preserves index order, cancels siblings on first `Err`, and enforces `E0408` on `par_map_io_retry`.<br>5. `RN-6` (`<= 1.20x`) and `RN-7` (`<= 64` variants / `64 B`) audited across corpus. |
| **D5-06** | `M` | **`B-2439` Freestanding `--emit-c-lib` Thread-Safety & Non-`exit(1)` Trap Hardening**<br>`runtime/{rt_main,rt_trace,rt_bytes,rt_alloc}.h`, `prototype/src/{cgen_mir,cgen}.rs`, `prototype/tests/export_c_lib_mt.rs` | None | 1. `cm_runtime_init` uses `pthread_once`/atomic state; `RT_LIB_MODE` touches `0` host signals and `0` `setvbuf`.<br>2. `_Thread_local rt_tls_stack_limit` probes per-thread OS stack bounds without false `rt_deep` aborts on foreign worker threads.<br>3. OOB, overflow, invalid UTF-8, and stack traps unwind via TLS `cm_trap_frame` into `cm_error_t` (`0` `exit(1)`, `0` LSan leaks).<br>4. Fixed-cap `borrow`/`var Bytes` pass zero-copy `{ .owned = 0 }` views (`0` `malloc`, `0` `memcpy`).<br>5. `RN-D5-5` 16-pthread TSan+ASan+LSan stress harness passes. |
| **D5-07** | `M` | **`caiman` SDK Binary, Exe-Relative `std/` Discovery & Native `caiman build` Driver**<br>`prototype/Cargo.toml`, `prototype/src/{lib,main,loader,sdk_build,fmt}.rs`, `prototype/src/bin/caiman.rs` | `D5-06` | 1. 4-tier `std_root` / `runtime_root` resolves `../share/caiman/` without `CAIMAN_STD_ROOT`; `lane 351` `E1501` anti-shadowing preserved.<br>2. `caiman build [--release] [--lib \| --c-lib]` compiles verified MIR + transitive `c_sources` + `caiman.lock` check into native binary/lib.<br>3. `caiman check`, `run [--c]`, `sim`, `test`, `bench`, `bind` match `caiman-proto` exit codes & outputs.<br>4. `caiman fmt [--check]` passes idempotence and token-equality gate across all tracked `.cm` files.<br>5. `--target <triple>` `zig cc` cross-build hook emits working Linux/Windows artifacts stamped `cross-built`. |
| **D5-08** | `M` | **`caiman new` Templates (`ddd-service`, `grpc-service`, `cli`, `c-lib`), `caiman proto` & `caiman mcp`**<br>`prototype/src/{sdk_new,proto_gen,index,mcp}.rs`, `prototype/tests/sdk_out_of_tree.rs` | `D5-07` | 1. `caiman new` scaffolds out-of-tree workspace in `/tmp` (no monorepo env), passes `caiman check --lint-deny`, `caiman test --seed 42`, and `caiman build --release`.<br>2. `ErrorPiiFirewallMiddleware` strips `personal: true` payloads and rejects `Classified[T]` responses (`E1401`/`E0406`).<br>3. `caiman proto generate` emits pure-Caiman arena proto3 + `std/grpc_ipc` stubs with `0` `protoc` binary.<br>4. `caiman mcp` passes JSON-RPC 2.0 `stdio` conformance for `caiman://skill/author` and all 6 tools (`RN-D5-4` `< 50 ms`).<br>5. `tools/publish_audit.sh` passes with `TOTAL=0` on generated template trees. |
| **D5-09** | `M` | **`std/tensor_metal`: Unified-Memory Zero-Copy & MPS Compute Kernels**<br>`std/tensor_metal/`, `prototype/tests/tensor_metal_ffi.rs` | `B-974`, `B-2375` | 1. `caiman bind test --sanitize` passes against `mock_metal.c` on macOS & Linux (`BackendUnavailable` on Linux).<br>2. `RN-D5-6` met: `metal_tensor_from_pinned_shared` (`16 KiB` aligned) performs `0` byte copies; `E0102` blocks CPU aliasing while in flight.<br>3. `ClassifiedDeviceTensor` forces `MTLResourceStorageModePrivate` + zero-fill scrub before free.<br>4. `matmul`, `gemm_int8`, `softmax`, `layernorm`, `conv1d` match pure-Caiman reference within `1e-4` (`FP32`) / `1e-2` (`FP16`/`INT8`) on Apple Silicon.<br>5. Mid-flight riverflow cancellation runs `cm_gpu_*_close` in `O(1)` with `0` leaks under LSan. |
| **D5-10** | `M` | **`std/tensor_cuda`: `cuMemAllocAsync`, `cuBLASLt` & Non-Blocking Reactor `cuEvent` Fences**<br>`std/tensor_cuda/`, `prototype/tests/tensor_cuda_ffi.rs` | `B-974`, `B-2375` | 1. `caiman bind test --sanitize` passes against `mock_cuda.c` on all Tier-1 platforms (`0` NVIDIA SDK required to build/test).<br>2. `cuda_cublaslt_gemm` (`FP32`/`FP16`/`BF16`/`INT8`) uses pre-allocated stream workspace (`0` per-call VRAM allocs).<br>3. Event-watcher / reactor `eventfd` wakeup suspends riverflows with `0` blocked shard scheduler threads.<br>4. Cancelled/timed-out `InFlightTicket` retains pinned DMA + VRAM slabs until `cuEvent` signals (`0` DMA UAF).<br>5. PTX kernels verify against `caiman.lock` SHA-256 (`E1502` on tamper). |
| **D5-11** | `S` | **`std/onnx` GPU Execution Providers (`CoreML`, `CUDA`, `TensorRT`) & `OrtEnv` Mutex Cache**<br>`std/onnx/{caiman.toml,onnx.cm,cm_onnx.c}`, `prototype/tests/onnx_ffi.rs` | `B-974`, `D5-09`, `D5-10` | 1. `onnx_session_open_ep` fails closed (`LibraryNotFound`/`ModelLoad`) when requested EP is unavailable (zero silent CPU fallback).<br>2. Concurrent 8-thread session open/run/close passes TSan+ASan+LSan via mutex-guarded `OrtEnv` refcount cache.<br>3. `onnx_run_dlpack_async` runs `RunWithBinding` on Stage-F3 (`blocking: true, deadline: ms`) with `0` host bounce copies.<br>4. Passing `Classified[T]` or `ClassifiedDeviceTensor` to raw DLPack EP run fails with `E1401`; OCR PII gate (`AuditRefused`) preserved. |
| **D5-12** | `M` | **`std/kms_aws`: Layer-5 AWS KMS SigV4 over `std/httpsclient` + `std/crypto`**<br>`std/kms_aws/`, `docs/spec/STD_KMS.md`, `prototype/tests/kms_aws_pkg.rs` | None (`std/kms` & `std/httpsclient` merged) | 1. AWS SigV4 canonical request & HMAC chain match published SigV4 vectors (including STS `X-Amz-Security-Token`).<br>2. Every secret input, intermediate HMAC key, header, and base64 `Plaintext` buffer is wiped via `OPENSSL_cleanse` on `Ok` and `Err`.<br>3. `GenerateDataKey` and `Decrypt` reuse pooled `std/httpsclient` keep-alive connections (`resp.reused == true`) with split deadlines.<br>4. `429` $\to$ `RateLimited`, `KMSInvalidStateException` $\to$ `KeyShredded`, bad context/tag $\to$ `IntegrityFailed` verified across `200` `--seed` runs.<br>5. ASan+UBSan+LSan clean (`live_handles == 0` on close and riverflow cancel). |
