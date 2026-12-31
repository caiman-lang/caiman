# Cross-Platform Gate & Verification Speed Architecture

Status: current
Area: tooling
Covers: runtime/tests/run.sh, tools/macos_check.py, tools/container/pre_push.sh, tools/container/valgrind_sample.sh, .claude/skills/verify/verify.py, .claude/skills/verify/rules.json, tools/gate.sh

Written: 2026-12-10. Supersedes nothing. Aligns with `docs/plans/VERIFICATION_PLAN.md` (§2.3, §4, §6, §7), `docs/plans/ENGINEERING_SYSTEM.md`, and `DECISIONS.md` 118.70 (owner approval of `CI-03` Option A).

---

## 1. Problem & Measured Baselines (2026-12-10)

All measurements taken on the Apple M5 Pro development host (18 cores, 48 GiB RAM, Colima Linux arm64 VM with 8 vCPUs / 16 GiB RAM) at `main` `9036f8f67`:

| Gate | Baseline (`9036f8f67`) | Historical Median (9 runs) | Primary Bottlenecks |
|---|---:|---:|---|
| **macOS (`tools/macos_check.sh`)** | **3,197 s (53.3 min)** | 3,098 s (51.6 min) | `integration` (~50 min, 90%): compiled in debug mode, alphabetical order, 4 heavy binaries (`fuzz_tail` 1,630 s, `diff_c_mir` 1,206 s, `mir_diff` 384 s, `regex_424` 379 s) = 40.8% of CPU time; `runtime_c` 107 s serial; `BDLDaemon`/`syspolicyd` scanning thousands of fresh unsigned Mach-O binaries under high concurrency. |
| **Linux VM (`tools/container/pre_push.sh`)** | **2,834 s (47.2 min, FAIL budget)** | 910 s (15.2 min) | Cold `cargo build --all-targets` compiling 204 unused test binaries + network `rustup` sync; serial `runtime_c_tests` (185–299 s), serial `differential_sample` + `portable` (276–540 s), serial `valgrind_sample` (59–85 s), serial 15 integration tests. |
| **Per-lane `verify` (`.claude/skills/verify/`)** | N/A | N/A | 23 of 25 checks in `rules.json` have `"runner": null`; lanes lack a fast 1–3 min diff-scoped gate and fall back to full 50+ min runs. |

### Phase 1 Proven Gains (commit `d3e22fafb`, zero coverage loss)

- **Linux VM `pre_push.sh`:** **2,834 s → 365 s (6.1 min, `PRE-PUSH: PASS`)** — **2.5x faster than historical median, 7.8x faster than baseline**, peak cgroup RAM **-44%** (6.1 GiB → 3.41 GiB):
  - `runtime_c_tests`: 299 s → **73 s** (parallel compile + parallel non-timing run + serial timing tail)
  - `valgrind_sample`: 85 s → **8 s** (8 workers)
  - `differential_sample` + `differential_sample_portable`: 540 s → **133 s** (concurrent on pre-built `--release` binary)
  - `test_emit_c_identity`: 297 s → **20 s**
  - `cargo_test_unit`: 28 s → **3 s**
  - `RUSTUP_TOOLCHAIN=1.95.0` eliminates per-container network sync.
- **macOS `runtime_c`:** **107 s → 54 s (2.0x)**, 48/48 PASS.
- **macOS `--release` integration:** 0 regressions across 2,985 passing tests; Rust/MIR-bound binaries accelerated **1.5x–2.4x** (`mir_diff` 384 s → 188 s, `acl_428` 242 s → <100 s). However, launching `fuzz_tail` and `diff_c_mir` simultaneously at `t=0` saturated macOS `BDLDaemon`/`syspolicyd` (load average 127–203), proving that concurrency caps + diff-triggered heavy suites are both required.

---

## 2. Target Cross-Platform Architecture (macOS, Linux, Windows/`zig cc`)

The design applies uniformly across **macOS arm64**, **Linux arm64/x86_64 (VM & CI)**, and prepares **Windows x86_64 via `zig cc`** (per `docs/plans/VERIFICATION_PLAN.md` §2.3 and `docs/plans/ZIG_TOOLCHAIN_PROBE.md`):

### Tier 0 — Per-Lane `verify` (1–3 min, Mac & Linux, no global merge lock)
- Complete `.claude/skills/verify/verify.py` so every rule `R01`–`R10` in `rules.json` executes a real, fast, platform-aware runner:
  - `R01` (`always`): `tools/cheap_steps.sh` (~10–15 s)
  - `R02`/`R03`/`R06` (`runtime/**`): parallel `runtime/tests/run.sh` (~54 s Mac / ~73 s Linux) + targeted live-count tests
  - `R07` (`prototype/src/cgen*.rs`): `emit_c_identity` (~20 s), `CAIMAN_DIFF_C_ONLY=c58` sample (~60–90 s), optional `zig cc` cross-build check
  - `R08` (`mir*.rs`, `lower.rs`, `templower.rs`, `types.rs`, `checker.rs`): `cargo test --release --bins` (~3 s) + targeted MIR/checker tests + sampled `mir_verify_sweep.py`
  - `R09` (added `**/*.cm`): `--mir-stats` and `CAIMAN_MIR_OPT=1 --emit-mir` on the added files
  - `R10` (`std/**`): `core_map`, `matrix_gen.py --check`, affected runner units
- Always loads `rules.json` from `<base>` via `git show` (G3: checks come from base).

### Tier 1 — PR / Stream Merge Gate (target ≤6 min Linux, ≤8 min macOS)
- **Linux (`tools/container/pre_push.sh` + CI `build-test`/`train-gate`):**
  - Already at **6.1 min** (`PRE-PUSH: PASS`) with zero coverage loss.
  - Same parallelization (`runtime/tests/run.sh`, `valgrind_sample.sh`, concurrent `diff_c` + `diff_c_portable`, `cargo check --all-targets` + targeted `--release` test builds) works identically on `aarch64-linux` VM and `x86_64-linux` GitHub Actions runners.
- **macOS (`tools/macos_check.py`):**
  - Keep `--release` integration, `kafka-subset --release` build, parallel `runtime/tests/run.sh`, and isolated serial execution for timing-sensitive binaries (`host_c`, `bench_399`).
  - **Concurrency discipline:** cap default `--jobs 3` and keep heavy C-compiling binaries (`fuzz_tail`, `diff_c_mir`) serialized relative to each other so macOS `syspolicyd`/AV scanning never thrashes.
  - **Diff-triggered heavy suites (gated on owner decision `CI-03`):**
    - `fuzz_tail`, `diff_c_mir`, `mir_diff`, `regex_424` run automatically when the diff from `origin/main` touches their area (`cgen*.rs`, `mir*.rs`/`lower.rs`/`templower.rs`, `std/regex.cm`), or unconditionally with `--full` (and in nightly).
    - Mirrors the existing `--corpus` opt-in for `diff_c`, cutting typical PR `macos_check` from ~45–53 min to **~5–8 min** without dropping regression coverage on touched areas.

### Tier 2 — General Linux Nightly (`tools/gate.sh`) & Multi-Platform `zig cc`
- **Linux `tools/gate.sh`:** apply the same cross-platform gains (parallel `runtime/tests/run.sh`, `--release` compiler binary, concurrent `differential_corpus` + `differential_corpus_portable` per V4 with isolated ledgers and scratch dirs).
- **Windows / `zig cc` cross-build readiness (`CI-06`):**
  - Add a fast (~5 s) `tools/zig_cross_check.sh` runner wired into `verify.py` (`R07: zig_cross_builds`):
    - Verifies `zig cc` (`0.17.1`) cross-compiles a `musttail` emitted program for `x86_64-linux-gnu` and `aarch64-linux-gnu` (blocking when `zig` is installed).
    - Runs the reduced `musttail` probe for `x86_64-windows-gnu` (upgrades to full emitted program once the Windows OS layer P6 lands; cross-builds remain Tier 2 evidence per G1/D2).

---

## 3. Relay Stream Plan (`ci-gate-optimization`)

| Item | Kind | Pri | Depends | Summary |
|---|---|---|---|---|
| `CI-01` | feature | P1 | — | Parallel Linux VM `pre_push`, `valgrind_sample`, and cross-platform `runtime/tests/run.sh` (built & VM-validated at 365 s) |
| `CI-02` | fix | P1 | `CI-01` | Stabilize `macos_check.py` concurrency & heavy-binary scheduling (`MACOS: PASS` without load thrash) |
| `CI-03` | decision | P1 | `CI-02` | Owner decision: diff-triggered heavy suites (`fuzz_tail`, `diff_c_mir`, `mir_diff`, `regex_424`) in PR `macos_check` + `--full`/nightly |
| `CI-04` | feature | P1 | `CI-02` | Implement cross-platform `verify.py` runners (macOS & Linux) for 1–3 min diff-scoped lane validation |
| `CI-05` | feature | P2 | `CI-03`, `CI-04` | Diff-triggered heavy-suite mode in `macos_check.py` (`--full`/`--diff-base`) & general Linux `tools/gate.sh` speedups |
| `CI-06` | chore | P2 | `CI-04` | Optional `zig cc` multi-target cross-build check (`linux-x86_64`, `linux-arm64`, `windows-x86_64` probe) |

---

## 4. Non-Negotiable Safety Invariants

1. **No weakened checks:** leak checks (ASan/LSan + `CAIMAN_STATS=1` live counts), valgrind, and timing bounds remain untouched.
2. **No flake retries:** `tools/gate_flakes.txt` stays empty (G5).
3. **Checks come from base:** `verify.py` always reads `rules.json` from `<base>` via `git show` (G3).
4. **Honest platform evidence:** cross-builds via `zig cc` are never reported as Tier 1 native execution evidence (G1).
5. **Timing isolation:** load-sensitive tests (`test_sched`, `test_sigterm_lsan`, `test_reactor`, `host_c`, `bench_399`) always run serially on a quiet host/VM.
