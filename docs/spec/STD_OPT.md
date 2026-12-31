# std/opt: Tier-1 pure Caiman simplex and Tier-2 HiGHS / OR-Tools bindings

Status: current
Area: spec
Covers: std/opt/caiman.toml, std/opt/status.cm, std/opt/model.cm, std/opt/micro_simplex.cm, std/opt/highs.cm, std/opt/ortools.cm, std/opt/cm_opt_highs.c, std/opt/cm_opt_ortools.c, prototype/tests/opt_pkg.rs

`std/opt/` provides linear and mixed-integer linear optimization across two deployment tiers:

- **Tier 1 (pure Caiman, embedded/`--emit-c-lib`):** `std.opt.status`, `std.opt.model`, and `std.opt.micro_simplex` require zero foreign libraries. When an application imports only Tier-1 modules, `pkg::used_foreign_libs` and `cgen` prune `[foreign.Highs]` and `[foreign.Ortools]`, emitting no `<dlfcn.h>`, no `cm_opt_*.c`, and linking only `-lm`.
- **Tier 2 (industrial solvers on server):** `std.opt.highs` and `std.opt.ortools` bind dynamically (`dlopen`) to HiGHS (MIT) and an OR-Tools `MPModelRequest`/`MPSolutionResponse` proto3 C shim (Apache-2.0) over the Stage F3 blocking thread pool (`blocking: true, deadline: N`), with optional `worker` crash/timeout isolation.

Decision record / PRD: `docs/spec/STD_OPT.md` (`B-2390`).

## 1. Shared model and result types (Tier 1 and Tier 2)

- `std/opt/status.cm`:
  - `enum Sense { Minimize, Maximize }`
  - `enum Tier { MicroSimplex, Highs, Ortools }`
  - `unique type Solution { objective: Float, objective_scaled: Int, values: Vec[Float], duals: Vec[Float] }`
  - `unique type Proof { ray_or_farkas: Vec[Float] }`
  - `enum AbortReason { Deadline, IterationLimit, NumericalTrouble, ModelTooLarge, SolverMissing }`
  - `unique enum SolveStatus { Optimal(Solution), Feasible(Solution, Int), Infeasible(Proof), Unbounded(Proof), Aborted(AbortReason) }`
- `std/opt/model.cm`:
  - Serializes LP/MILP models into an immutable `Bytes` buffer (`"CMOP"` magic header `0x434D4F50` / `1129140048`, 80-byte big-endian `i64`/`f64` header with capacities, counts, sense, and scale digits, followed by 32-byte variable records, 16-byte constraint records, and dense constraint matrix entries) with checked accessors (`opt_model_valid`, `opt_var_count`, `opt_con_count`, etc.).

## 2. Dynamic solver lookup

Both C wrappers resolve symbols dynamically via `dlopen`/`dlsym` inside a `pthread_mutex_t`-guarded env-change cache (`hoisted_dlopen`, reloading only if `CAIMAN_HIGHS_LIB` / `CAIMAN_ORTOOLS_LIB` changes across calls and leaking zero handles per solve):

1. **HiGHS (`cm_opt_highs.c`):**
   - If `CAIMAN_HIGHS_LIB` is set and non-empty, only that path is opened. If missing or lacking required symbols (`Highs_create`, `Highs_destroy`, `Highs_setDoubleOptionValue`, `Highs_passLp`, `Highs_passMip`, `Highs_run`, `Highs_getModelStatus`, `Highs_getSolution`; optional: `Highs_setBoolOptionValue`, `Highs_getDoubleInfoValue`), returns `AbortReason::SolverMissing`.
   - Otherwise probes standard host library paths:
     - macOS: `/opt/homebrew/lib/libhighs.dylib`, `/usr/local/lib/libhighs.dylib`, `libhighs.dylib`
     - Linux: `libhighs.so`, `libhighs.so.1`, `/usr/local/lib/libhighs.so`, `/usr/lib/libhighs.so`, `/usr/lib/x86_64-linux-gnu/libhighs.so`, `/usr/lib/aarch64-linux-gnu/libhighs.so`
2. **OR-Tools (`cm_opt_ortools.c`):**
   - If `CAIMAN_ORTOOLS_LIB` is set and non-empty, only that path is opened. Missing library or missing `ortools_solve_proto3` / `ortools_free_proto3` symbols returns `AbortReason::SolverMissing`.
   - Otherwise probes standard host library paths:
     - macOS: `/opt/homebrew/lib/libortools.dylib`, `/usr/local/lib/libortools.dylib`, `libortools.dylib`
     - Linux: `libortools.so`, `libortools.so.9`, `/usr/local/lib/libortools.so`, `/usr/lib/libortools.so`, `/usr/lib/x86_64-linux-gnu/libortools.so`, `/usr/lib/aarch64-linux-gnu/libortools.so`

## 3. F3 pool scheduling and worker isolation

- Tier-2 entry points dispatch across F3 blocking deadline tiers (`150 ms`, `350 ms`, `1200 ms`, `5500 ms`, `60000 ms`, `600000 ms`) with `blocking: true, deadline: N`, `with Suspend, Foreign[Highs]` or `with Suspend, Foreign[Ortools]`, so slow solves run off scheduler worker threads and respect riverflow deadlines without stalling sibling riverflows.
- Wire status contract shared between `cm_opt_*.c` and Caiman wrappers uses `status` outcomes `0 = Ok`, `1 = SolverMissing`, `2 = NumericalTrouble`, `3 = ForeignCrashed`, `4 = ForeignTimeout`, `5 = BufferTooSmall` (with required byte length written at `buf[0..4]` for automatic retry allocation), avoiding any sentinel collision.
- **Worker isolation (`*_isolated` variants):** spawns a worker process (`posix_spawn` when `CM_OPT_HIGHS_WORKER` / `CM_OPT_ORTOOLS_WORKER` / `CAIMAN_OPT_WORKER` is set, otherwise `fork()` with `SIG_SETMASK` reset to an empty mask and default `SIGSEGV`/`SIGABRT`/`SIGBUS`/`SIGFPE` handlers because F3 pool threads mask signals). Parent polls response pipe with bounded `deadline_ms`, sends `SIGKILL` and calls `waitpid` on timeout or error, and maps child crashes (`WIFSIGNALED` or unexpected exit) to `SolveStatus::Aborted(AbortReason::NumericalTrouble)` and child timeouts to `SolveStatus::Aborted(AbortReason::Deadline)` without crashing or leaking in the parent.

## 4. Public Tier-2 APIs

- `std/opt/highs.cm`:
  - `pub fn highs_solve(m: borrow Bytes, deadline_ms: Int): SolveStatus with Suspend, Foreign[Highs]`
  - `pub fn highs_solve_isolated(m: borrow Bytes, deadline_ms: Int): SolveStatus with Suspend, Foreign[Highs]`
- `std/opt/ortools.cm`:
  - `enum OrtoolsEngine { Glop, Pdlp, CpSat }`
  - Encodes `MPModelProto` and `MPModelRequest` and decodes `MPSolutionResponse` using pure Caiman `std.grpc_ipc.protobuf` wire helpers (`proto_encode_tag`, `proto_encode_varint64`, `proto_encode_fixed64`, `proto_encode_bytes`, `proto_decode_tag`, etc.).
  - `pub fn ortools_solve(m: borrow Bytes, deadline_ms: Int): SolveStatus with Suspend, Foreign[Ortools]` (selects `CpSat` when any variable is integer, otherwise `Glop`)
  - `pub fn ortools_solve_isolated(m: borrow Bytes, deadline_ms: Int): SolveStatus with Suspend, Foreign[Ortools]`
  - `pub fn ortools_solve_with(m: borrow Bytes, engine: OrtoolsEngine, deadline_ms: Int): SolveStatus with Suspend, Foreign[Ortools]`
  - `pub fn ortools_solve_with_isolated(m: borrow Bytes, engine: OrtoolsEngine, deadline_ms: Int): SolveStatus with Suspend, Foreign[Ortools]`

## 5. Verification

- `examples/ffi_cbind_ortools/` validates the `caiman bind generate` / `caiman bind test --sanitize` contracts (`highs_lp.cbind.toml`, `ortools_lp.cbind.toml`) and `caiman.lock` supply-chain manifest.
- `prototype/tests/opt_pkg.rs` builds a self-contained C11 mock/reference LP/MILP shared library in `scratch/opt_pkg/` exporting the full HiGHS C ABI and OR-Tools proto3 C ABI and verifies under plain `-O2 -ffp-contract=off` and `-fsanitize=address,undefined` (`ASAN_OPTIONS=detect_leaks=1`):
  - Tier-1 `micro_solve` == Tier-2 `highs_solve` == Tier-2 `ortools_solve` agreement on feasible/infeasible/unbounded/degenerate/cycling/MILP corpus and 3 duals models;
  - Stage F3 deadline cancellation without stalling sibling riverflows;
  - Worker crash (`SIGABRT`, `SIGSEGV`) and timeout isolation with zero parent leaks;
  - Missing library returning `AbortReason::SolverMissing`;
  - Pruned Tier-1 `std/opt` emission containing zero `<dlfcn.h>` includes and linking only `-lm`;
  - Opportunistic probe when system `libhighs` / `libortools` is installed.
