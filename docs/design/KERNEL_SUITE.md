# Kernel suite: dispatch and expressiveness cost kernels (K-dispatch, K6, K7, K8)

Status: current
Area: design
Covers: bench/kernels/k5, bench/kernels/k6, bench/kernels/k7, bench/kernels/k8, B-455, B-456, B-523

Date: 2026-10-21. Lane 207 (docs only). This document specifies the cost-kernel suite that lane 208 builds and measures. Its numeric bars are registered in DECISIONS 116.207 before any number of the new kernels exists. Sources: DECISIONS 103.24 (K6, K7, K8 with Rust and Go twins and a JVM reference, bars set in advance), 103.25 (the K-dispatch kernel), 103.41 (K6 against Rust iterators and a hand-written Go loop, the pipeline within noise of the hand-written loop), 94.1 (no thread-per-core Rust twin now), `bench/kernels/k5/RESULTS.md` (the K5 prior). No benchmark was run for this document. The probes in section 7 only show whether a variant compiles and runs. They are not measurements.

## 1. Scope and what lane 208 builds

Lane 208 builds four kernels. Each has Caiman variants, a Rust twin, a Go twin and a Java twin. The Java twin is labelled "JVM reference (Java), measurement label only".

| kernel | question | directory | backlog |
|---|---|---|---|
| K-dispatch | What does each dispatch form cost per call under a varying selector: match, static generic, sealed dyn, registry, a registry lowered to a table, vtable dyn? | `bench/kernels/k5/` (K5 extended, not rebuilt) | B-455 |
| K6 | Do closures and iterator chains cost nothing over a hand-written loop? | `bench/kernels/k6/` | B-456 |
| K7 | What do ADT matching and persistent-collection updates cost? | `bench/kernels/k7/` | B-456 |
| K8 | What does a trait call cost when it is static, and when it goes through sealed dyn, on one trait with two implementors? | `bench/kernels/k8/` | B-456 |

Out of lane 208's scope: the thread-per-core Rust twin (B-523). It stays parked by 94.1 and 116.207. Reopen trigger: "first multi-shard or scaling claim, or the R24 gate fires". Effort bound: the same as the Caiman side's (63.4). Lane 208 changes no compiler, runtime or std code. A variant that does not build on its base is recorded as "not built", with the probe line, and lane 208 moves on.

Scala is not on this laptop (`which scala scalac` finds nothing; verified 2026-10-21) and installs are not allowed. The JVM row of 103.24 is therefore a Java twin (openjdk 21.0.12.1, verified with `java -version`). No bar is ever set on it.

## 2. Common protocol (all four kernels; architect decision K5d)

- **Primary metric:** `perf stat -e instructions:u` on the laptop, one run per round. The per-operation figure is (I(N) - I(0)) / ops. I(0) is the same binary built with the size constant set to 0 and run in the same round, which subtracts start-up as in K5. `ops` is the kernel's operation count (section 3 gives it per kernel).
- **Rounds:** 5 paired, interleaved rounds at least, the same as K5. One round runs every variant of the kernel once. The variant order rotates by one place per round. A ratio between two variants is computed within each round, and the median of the 5 per-round ratios is reported with its min..max. Wall and CPU time come from the K1 to K4 launcher and are secondary, because the laptop is shared and loaded.
- **Checksum rule:** every program prints `chk 1 <20 digits>` (the accumulator, zero-padded, with the `emit` routine of `bench/kernels/k5/kernel_match.cm`). A program may add `chk 2 <20 digits>` (the operation count) where `ops` depends on the data. Every variant in one checksum group prints byte-identical lines at a given scale and order: Caiman, Rust, Go and Java alike. The runner fails the kernel (exit 2) on a mismatch, as `run_k5` does today. Arithmetic is reduced modulo 1000003 or 2000003 wherever a product could pass 2^62. No variant wraps and none traps, so Caiman's checked arithmetic and the twins' plain `i64` agree. Lane 208 records the full-scale lines in each kernel's RESULTS.md. This lane fixes the rule, not the digits.
- **Caiman build:** `caiman-proto --emit-c`, then `gcc` with tools/default_cflags.txt (`-O2`), checks on. `unchecked_guard.refuse` applies as in `build_caiman`. Label: "C via gcc -O2".
- **Rust twin:** `rustc --edition 2021 -C opt-level=3 -C target-cpu=x86-64` (RUST_FLAGS in run_kernels.py). rustc 1.95.0 on the base.
- **Go twin:** `go build` with default flags, no GOGC or GOMAXPROCS tuning. go1.27.2 on the base.
- **Java twin (JVM reference, measurement label only):** `javac -d <build> Twin.java`, then `java -XX:+UseSerialGC -Xss64m -cp <build> Twin <order> <N>`. The N = 0 subtraction removes JVM start-up but not JIT compilation, so the row includes warm-up. It is reported, never compared against a bar, and never used for a claim.
- **Provenance (73.1):** compiler commit, gcc, rustc, go and java versions, flags, host and load average at start and end go in each RESULTS.md. Every per-call figure in a claim is an instruction count.
- **Runner:** `bench/kernels/run_kernels.py` gets `--only k5|k6|k7|k8|suite`. Lane 208 may split the code into a `bench/kernels/run_suite.py` module if run_kernels.py passes the complexity caps. The SCALES table gets k6, k7 and k8 entries. Reports go to `scratch/bench_kernels/<kernel>_report_<scale>.txt`, as K5's do.
- **Scales:** each kernel has `small` (seconds; the check run) and `full` (the measured run). Both are listed below.

## 3. The kernels

### 3.1 K-dispatch (K5 extended; architect decision K1d)

Inputs are unchanged from K5. There are N calls, two orders (sorted: selector i / ((N+2)/3); shuffled: ((i*2654435761+7) mod 2000003) mod 3), and three operations: acc+1, acc+2x and acc+3x. Small N = 10^5, full N = 10^7. ops = N. Checksum group: every variant of one order. The full-scale lines are already known: shuffled `chk 1 00000083333334006958`, sorted `chk 1 00000116666648333334` (RESULTS.md).

| variant | file (planned) | state |
|---|---|---|
| kd-match: enum + match | `bench/kernels/k5/kernel_match.cm` | exists |
| kd-generic: static generic, monomorphized | `bench/kernels/k5/kernel_generic.cm` | exists |
| kd-dyn: sealed dyn, devirtualized to a tag switch | `bench/kernels/k5/kernel_dyn.cm` | exists |
| kd-registry: const dense `Registry[Int, fn(Int, Int): Int]` | `bench/kernels/k5/kernel_registry.cm` | exists |
| kd-registry-sparse: const registry with keys 0, 1000, 1000000 | `bench/kernels/k5/kernel_registry_sparse.cm` | new, buildable |
| kd-registry-table: the dense registry lowered to a static table of direct-call targets | same source as kd-registry, needs a compiler lowering | not buildable |
| kd-dyn-vtable: unsealed trait, `dyn` through a vtable | `bench/kernels/k5/kernel_dyn_vtable.cm` | not buildable (E0601) |

**What the generated C does today:** `--emit-c` of kernel_registry.cm (probe R1, section 7) emits a function `OPS_call(key, x, acc)` that returns `Option` (C type `O1`). Its body is an if-chain of key compares (`eq0(key, 0)`, then 1, then 2), and each arm calls `op_a`, `op_b` or `op_c` directly. The generated part of the file (after the runtime text) declares no function pointer and no table of functions. Its only `switch` statements are the runtime frame dispatchers (`rt_step_dispatch`, `rt_frame_drop`, `rt_uw_new`), and the function pointers in the file all belong to the runtime text (signal, stack and channel-drop helpers). So the registry is already devirtualized, as direct calls behind a compare chain, but it is not lowered to a static table. kd-registry measures "registry devirtualized to direct calls". kd-registry-table is the B-455 lowering (a const array indexed by a dense key, or a jump table) and stays "not built" until a lane builds it. Whether gcc -O2 turns the compare chain into a jump table on its own was not read from the assembly (unverified).

Twins: `twin.rs` (existing: enum match, `Box<dyn>` in a Vec, a dense fn-pointer table; new: a `match` on the sparse keys to fn pointers), `twin.go` (existing: interface slice, `map[int]func`, a dense `[3]func`), and `Twin.java` (new: `switch` on an int, an interface array, an `IntBinaryOperator[]` table; label only).

### 3.2 K6 closures and iterator chains (architect decision K2d)

Data: a `Vec[Int]` of M elements, x_j = j*7 + 1, traversed R = 10 times. Chain A: filter (x mod 3 != 0), map (x*x mod 1000003), sum. Chain B: the same chain with a captured local `k` (map x -> (x*x + k) mod 1000003, where k is read at run time from the pass number). K1-pipe: K1's filter-and-sum (`bench/kernels/k1/kernel.cm`) written as a pipeline over the same column and bitmap. Small M = 10^4, full M = 10^6 (both R = 10). ops = M*R element visits. Checksum group: all K6 variants for chains A and B (one line each, `chk 1` and `chk 2`). K1-pipe shares K1's own lines (`chk 1` sum, `chk 2` count).

| variant | file (planned) | state |
|---|---|---|
| k6-loop: hand-written Caiman `while` loop, chains A and B | `bench/kernels/k6/kernel_loop.cm` | buildable |
| k6-pipeline: method chain with closures (`v.filter(...).map(...).sum()`) | `bench/kernels/k6/kernel_pipeline.cm` | not buildable |
| k6-capture: chain B with a closure that captures `k` | `bench/kernels/k6/kernel_capture.cm` | not buildable |
| k6-fnvalue: a higher-order `fn map_sum(f: fn(Int): Int, ...)` with named functions | `bench/kernels/k6/kernel_fnvalue.cm` | not buildable |
| k6-k1-pipe: K1 as a pipeline | `bench/kernels/k6/kernel_k1_pipe.cm` | not buildable |
| k1 hand loop (the existing K1, the reference for k6-k1-pipe) | `bench/kernels/k1/kernel.cm` | exists |

The surface syntax of the pipeline is open (103.41, B-496). The planned files use the method-chain form as a placeholder. Lane 208, or the closures lane, rewrites them in whatever form P6b decides, and the bars below do not depend on that form.

Twins: `twin.rs` (an iterator chain `v.iter().filter(..).map(..).sum()` for A, B and K1, plus a hand loop), `twin.go` (a hand-written loop, the 103.41 twin; an `iter.Seq` closure form is optional and report only), and `Twin.java` (an `IntStream` chain and a hand loop; label only).

K6 is fully specified and **not buildable on main**: closures and function values do not exist (section 7, probes C1 to C4). Trigger: "a closures (P6b) lane merged on main". No goal in lanes/queue builds P6b (orchestrator fact, 2026-10-21). Until the trigger fires, lane 208 builds `kernel_loop.cm` and the twins, measures them, and records the other variants as "not built".

### 3.3 K7 ADT matching plus persistent-collection updates (architect decision K3d)

There is no persistent `List` type on main (no `List[` in std/ or prototype/tests/programs; probe L1). K7 therefore writes its collections as recursive enums, which run in both engines. It has three checksum groups.

- **K7a, build-match-free:** T expression trees of depth D = 10 (`enum Expr { Lit(Int), Add(Expr, Expr), Mul(Expr, Expr), Neg(Expr) }`), each built from a seed and evaluated by a consuming `match`. Small T = 100, full T = 10^4. ops = nodes (printed as `chk 2`). A tree is built and consumed per iteration because a `match` on a `borrow Expr` is rejected (probe A2, E0115), so "evaluate one tree many times" is not buildable. The kernel therefore measures build, match and free together, and the twins do the same work (build, walk, drop).
- **K7b, persistent update by spine rebuild:** a cons list `enum List { Nil, Cons(Int, List) }` of length L = 64. Update U replaces element (u mod L) by rebuilding the spine up to it and moving the tail (Caiman's `set` consumes the old version). Small U = 10^4, full U = 10^6. ops = U. The mutable baseline does the same updates on a `Vec[Int]` in place. Both print the same checksum (probe: 17120 at U = 300, L = 64, in C and in the interpreter).
- **K7c, persistent BST insert with path copying:** `enum T { Leaf, Node(T, Int, T) }`, with keys from the shuffled formula mod 100003 (small) or mod 2000003 (full). Small 10^4 inserts, full 10^6. ops = inserts. Checksum: the sum of keys plus the node count.

| variant | file (planned) | state |
|---|---|---|
| k7-eval (K7a) | `bench/kernels/k7/kernel_eval.cm` | buildable |
| k7-eval-borrow: evaluate one tree R times through `borrow Expr` | `bench/kernels/k7/kernel_eval_borrow.cm` | not buildable (E0115) |
| k7-cons (K7b) | `bench/kernels/k7/kernel_cons.cm` | buildable |
| k7-vec, the mutable baseline (K7b group) | `bench/kernels/k7/kernel_vec.cm` | buildable |
| k7-tree (K7c) | `bench/kernels/k7/kernel_tree.cm` | buildable |
| k7-stdlist: K7b on a std persistent `List[Int]` | `bench/kernels/k7/kernel_stdlist.cm` | not buildable (no List) |

Twins: `twin.rs` (`Box` enums with move semantics, the same ownership as Caiman; plus an `Rc` persistent cons list that keeps the old version, report only), `twin.go` (pointer structs, garbage collected), and `Twin.java` (records; label only).

**A-R-R pick (plan 2A research for lane 182, "what is the first collection kernel to measure?"):** if a lane 182 goal file exists in lanes/queue when lane 208 starts, K7 uses that goal's kernel pick and records the switch. Otherwise this design's pick stands: **K7b** (cons-list spine rebuild). It is the smallest kernel in which Perceus-style reuse (FBIP) would turn every allocation of the rebuilt spine into an in-place write. The ratio k7-cons / k7-vec is the number lane 182 needs. No lane 182 goal exists on the base (orchestrator fact).

### 3.4 K8 trait dispatch, static against sealed dyn (architect decision K4d)

There is one trait with two implementors: `sealed trait Shape { fn area(borrow self): Int; fn grow(borrow self, k: Int): Int; }`, implemented by `Sq { s }` and `Rect { w, h }`. Each loop runs N times per implementor and builds the value from i (Sq: s = i mod 97; Rect: w = i mod 89, h = i mod 13). Each step is acc + area() + grow(acc mod 7). Small N = 10^5, full N = 10^7 per implementor. ops = 2N. Checksum groups: {k8-static, k8-dyn} (probe: 3364164 at N = 1000 in both engines) and {k8-dyn-mixed} (3364482 at N = 1000).

| variant | file (planned) | state |
|---|---|---|
| k8-static: generic `step[T: Shape](x: borrow T, acc)`, monomorphized | `bench/kernels/k8/kernel_static.cm` | buildable |
| k8-dyn: each value made a `dyn Shape` (`mk_sq`, `mk_rect`) and passed to `step(x: borrow dyn Shape, acc)`; one implementor per loop (a monomorphic site) | `bench/kernels/k8/kernel_dyn.cm` | buildable |
| k8-dyn-mixed: one loop of 2N alternating implementors through the same `step` | `bench/kernels/k8/kernel_dyn_mixed.cm` | buildable |
| k8-vtable: k8-dyn with an unsealed trait | `bench/kernels/k8/kernel_vtable.cm` | not buildable (E0601) |
| k8-vec-generic: `sum_area[T: Shape](v: borrow Vec[T])` | none (shape recorded here) | not buildable (E0111) |
| k8-vec-dyn: a `Vec[dyn Shape]` of mixed values | none | not buildable (E0111) |
| k8-borrow-as-dyn: pass `v[i]` of a `Vec[Sq]` as `borrow dyn Shape` | none | not buildable (E0601) |

**Why K8 is separate from K-dispatch (no shared files):** K-dispatch asks what each dispatch mechanism costs when a three-way selector changes per call. K8 asks what the trait abstraction itself costs (static generic against dyn) on a monomorphic site, with a two-implementor mixed site as a side row. The two use different traits, arities and checksums, so sharing files would couple two runs that answer different questions. K8 builds one value per element for the same reason K5 does: the Vec forms are not buildable (rows k8-vec-*).

Twins: `twin.rs` (a generic `fn step<T: Shape>` and `fn step(x: &dyn Shape, ..)` marked `#[inline(never)]`, so the indirect call stays in the binary; the mixed loop on `&dyn`), `twin.go` (a concrete-type call against an interface parameter with `//go:noinline`), and `Twin.java` (an interface; the JIT will likely devirtualize monomorphic and bimorphic sites, which is prior art and unverified here; label only).

## 4. Bars (registered in DECISIONS 116.207; summary)

Each bar is a median per-operation instructions:u ratio from paired rounds, at full scale. A bar on a variant that is not buildable on lane 208's base is reported as "not built: bar not applied" and stays registered for the lane that builds the variant.

| id | kernel | bar | prior (known, not new) |
|---|---|---|---|
| KD-0 | K-dispatch | lane 208's K5 rerun within 10 percent of RESULTS.md for every Caiman variant, else the KD bars are re-derived from the rerun before the new variants are measured | RESULTS.md (2026-10-13) |
| KD-1 | K-dispatch | Caiman registry at most 1.25x Caiman enum match, both orders | 1.12x shuffled, 1.15x sorted |
| KD-2 | K-dispatch | Caiman sparse registry at most 1.10x Caiman dense registry, both orders | none (new variant) |
| KD-3 | K-dispatch | Caiman sealed dyn at most 1.25x Caiman enum match, both orders | 1.14x shuffled, 1.18x sorted |
| KD-4 | K-dispatch | every buildable Caiman form at most 3.25x its Rust twin form, both orders | 1.53x to 2.92x shuffled, up to 3.11x sorted |
| KD-5 | K-dispatch | when built: registry table at most 1.05x enum match; vtable dyn at most 1.25x sealed dyn (shuffled) | none |
| K6-1 | K6 | Caiman pipeline at most 1.02x the hand-written Caiman loop (chains A and B, and K1-pipe against K1) | none |
| K6-2 | K6 | hand-written Caiman loop at most 3.0x the Rust iterator chain | none (nearest: K5 match 2.38x) |
| K7-1 | K7 | Caiman at most 3.0x the Rust `Box` twin for K7a, K7b and K7c each | none (nearest: K5 match 2.38x) |
| K7-2 | K7 | k7-cons / k7-vec: no bar, report only | none |
| K8-1 | K8 | Caiman static at most 2.0x the Rust generic twin | nearest: K5 generic / Rust enum 1.53x shuffled, 1.03x sorted |
| K8-2 | K8 | Caiman sealed dyn at most 3.0x Caiman static | nearest: K5 dyn / generic 1.77x shuffled, 2.64x sorted |
| K8-3 | K8 | Caiman sealed dyn at most 3.0x the Rust `&dyn` twin | nearest: K5 dyn / Box<dyn> 2.51x shuffled, 2.54x sorted |
| K8-4 | K8 | k8-dyn-mixed: no bar, report only | none |
| J-0 | all | Java rows: never a bar (measurement label only) | none |

The full text of each bar, with the alternatives considered and the reversal triggers, is in DECISIONS 116.207. These are bars, not performance predictions. Lane 208 registers its predictions under DECISIONS 87.2 in `bench/primitives/predictions.json` before it measures. This lane registers none.

## 5. Order and dependencies for lane 208

1. Rerun K5 at the base (`python3 bench/kernels/run_kernels.py --only k5 --scale full`) and apply KD-0.
2. Add kd-registry-sparse and the Java twin. Record kd-registry-table and kd-dyn-vtable as not built, with the probe lines of section 7 rerun on the base.
3. Build K8, then K7 (pick per section 3.3), then the buildable part of K6 (k6-loop and the twins).
4. Rerun each "no" probe of section 7 on the base. A "no" that has become "yes" is built and measured under its registered bar.

## 6. Risks

- The bars on Caiman against Rust (KD-4, K6-2, K7-1, K8-1, K8-3) sit close to the K5 prior on purpose. Lane 208 changes no lowering, so these are regression guards plus a stated gap, not targets. A lowering lane that wants a tighter claim registers a tighter bar in its own decision.
- K7 allocation cost depends on the C runtime allocator against the Rust system allocator and Go's GC. Instruction counts include allocator work, and the cause of a K7 ratio is not attributed without a profile (unverified).
- K6 can only be measured after P6b. Until then, 103.41's bar is registered but untested.

## 7. Buildable today: one row per variant (probes on main 64a9df04, release caiman-proto built at 7ba50946)

Probes were run in the git-ignored `scratch/l207/` and deleted at the end of the lane. B is `prototype/target/release/caiman-proto` of the main checkout. "yes" rows give the checksum line printed at the probe size, in C and in the interpreter (equal unless stated). "no" rows give the first diagnostic line, which C and the interpreter print identically.

| # | variant | buildable | probe command | evidence (first line) | trigger that makes a "no" buildable |
|---|---|---|---|---|---|
| 1 | kd-match | yes | `B --run-c kd_match.cm` (kernel_match.cm, N = 3000) | `chk 1 00000000000007502055` | - |
| 2 | kd-generic | yes | `B --run-c kd_generic.cm` | `chk 1 00000000000007502055` | - |
| 3 | kd-dyn (sealed) | yes | `B --run-c kd_dyn.cm` | `chk 1 00000000000007502055` | - |
| 4 | kd-registry (dense) | yes | `B --run-c kd_registry.cm` | `chk 1 00000000000007502055` | - |
| 5 | kd-registry-sparse | yes | `B --run-c kd_registry_sparse.cm` (keys 0, 1000, 1000000) | `chk 1 00000000000007502055` (C and interpreter) | - |
| 6 | kd-registry-table | no | R1: `B --emit-c kd_registry.cm -o kd_registry.c && grep -n "op_a(\|op_b(\|op_c(" kd_registry.c` | direct calls only, inside `O1 ..._OPS_call(...)` at an if-chain of `eq0` compares; no function-pointer table | a lane that implements B-455's table lowering for a dense const registry is merged |
| 7 | kd-dyn-vtable | no | `B --run-c kd_dyn_vtable.cm` (kernel_dyn.cm with `sealed` removed) | `error[E0601]: \`dyn Op\`: unsealed dyn not supported yet at line 30` | lane 035 S5 (vtables) merged |
| 8 | k6-loop | yes | `B --run-c k6_loop.cm` (M = 3000, one pass, chain A) | `986144717` (print, C and interpreter) | - |
| 9 | k6-pipeline | no | C1: `B --run-c k6_pipeline.cm` | `error: parse error at line 3: expected an expression, found \`\|\`` | a closures (P6b) lane merged on main |
| 10 | k6-capture | no | C2: `B --run-c k6_closure.cm` | `error: parse error at line 2: expected an expression, found \`\|\`` | a closures (P6b) lane merged on main |
| 11 | k6-fnvalue | no | C3: `B --run-c k6_fnparam.cm` | `error: parse error at line 2: expected type name, found \`fn\`` | function types and values as parameters and in `let` (P6b, the var-mode fn type of lane 035 C4) merged |
| 12 | k6-k1-pipe | no | C4: `B --run-c k6_fnlet.cm` (`let f: fn(Int): Int = sq;`); a pipeline needs closures as in C1 | `error: parse error at line 2: expected type name, found \`fn\`` | a closures (P6b) lane merged on main |
| 13 | k7-eval | yes | `B --run-c k7_eval.cm` (200 trees, depth 6) | `-1415` (print, C and interpreter) | - |
| 14 | k7-eval-borrow | no | A2: `B --run-c k7_eval_borrow.cm` (`fn eval(e: borrow Expr)` with `match e`) | `error[E0115]: \`match\` on a value of type \`borrow Expr\`: only a \`Result\` that holds unique payloads can be matched; ...` | `match` on a borrowed recursive enum accepted (new finding B-737) |
| 15 | k7-cons | yes | `B --run-c k7_cons.cm` (L = 64, U = 300) | `17120` (print, C and interpreter) | - |
| 16 | k7-vec | yes | `B --run-c k7_vec.cm` (same updates) | `17120` (equal to k7-cons) | - |
| 17 | k7-tree | yes | `B --run-c k7_tree.cm` (500 inserts) | `24961681` (print, C and interpreter) | - |
| 18 | k7-stdlist | no | L1: `B --run-c k7_stdlist.cm` (`let l: List[Int] = list_new();`) | `error[E1402]: unknown function \`list_new\` at line 1` | a std persistent List[T] merged (lane 182 or its prerequisite) |
| 19 | k8-static | yes | `B --run-c k8_static2.cm` (N = 1000) | `3364164` (print, C and interpreter) | - |
| 20 | k8-dyn | yes | `B --run-c k8_dyn2.cm` | `3364164` (equal to k8-static) | - |
| 21 | k8-dyn-mixed | yes | `B --run-c k8_mixed2.cm` | `3364482` (print, C and interpreter) | - |
| 22 | k8-vtable | no | `B --run-c k8_vtable.cm` (an earlier k8 probe with `sealed` removed) | `error[E0601]: \`dyn Shape\`: unsealed dyn not supported yet at line 8` | lane 035 S5 (vtables) merged |
| 23 | k8-vec-generic | no | `B --run-c k8_static.cm` (`sum_area[T: Shape](v: borrow Vec[T])`) | `error[E0111]: \`Vec[T]\`: a var or Vec element holds only Int, Float, fixed widths, Bool, and structs or enums built from those; \`T\` is not plain at line 8` | a Vec of a type parameter accepted (new finding B-738) |
| 24 | k8-vec-dyn | no | `B --run-c k8_mixed.cm` (`var v: Vec[dyn Shape] = [];`) | `error[E0111]: \`Vec[dyn Shape]\`: ... \`dyn Shape\` is not plain at line 7` | a Vec of dyn values accepted (B-738) |
| 25 | k8-borrow-as-dyn | no | `B --run-c k8_dyn.cm` (`area_dyn(v[i])` with `v: borrow Vec[Sq]`) | `error[E0601]: a value is borrowed as a \`dyn\` in this slice; only a \`dyn\` value of the same trait can be passed at line 12` | borrow-to-dyn coercion of a plain struct accepted (B-738) |

Probe sources for the "no" rows that are not a one-line edit of a kernel:

```
// C1 k6_pipeline.cm
pub fn main() { let v: Vec[Int] = [1, 2, 3, 4]; let s = v.filter(|x| x > 1).map(|x| x * x).sum(); print(s); }
// C2 k6_closure.cm
pub fn main() { let sq = |x: Int| x * x; print(sq(3)); }
// C3 k6_fnparam.cm
fn sq(x: Int): Int { x * x }
fn apply(f: fn(Int): Int, x: Int): Int { f(x) }
pub fn main() { print(apply(sq, 3)); }
// L1 k7_stdlist.cm
pub fn main() { let l: List[Int] = list_new(); print(list_len(l)); }
```

(The probe files spread these bodies over several lines. The line numbers in the evidence column refer to those files.)
