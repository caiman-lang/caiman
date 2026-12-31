# LLVM and Cranelift as direct backends for Caiman: what each needs from the MIR, what it costs, and the route and release policy that follow

Status: current
Area: research
Covers: prototype/src/mir.rs, prototype/src/cgen.rs, prototype/src/main.rs, runtime/rt_main.h, runtime/rt_sched.h, runtime/rt_task.h, tools/default_cflags.txt, docs/archive/SQUEEZE_COMPILER.md, spike/RESULTS.md, lane 211, B-551, B-356, B-357, B-521

Verdict summary: C over MIR (B-350, lane 212) comes first; Cranelift 0.135.5 is the only direct-backend candidate, as the dev backend, built only when the flip trigger of section 9 fires; LLVM is not built in v1; release stays C via gcc -O2; LTO is not in the release default. Recorded as DECISIONS 116.211. This is a study, not a build, and it is not validated by a building lane.

Single-agent run of the mechanism-study skill (the skill allows it for small questions; no lane builds a direct backend from this study before B-350 merges). The first direct-backend lane re-runs the study through the four-stage pipeline for its backend before it builds (116.211 R2).

## 1. Scope and licence

- Systems: LLVM 23.1.1 as installed on the laptop (`llc`, `opt`, `llvm-link`, `llvm-lto`, `llvm-lto2`, `llvm-as`, `llvm-profdata`, `llvm-config`, `llvm-objdump`, `llvm-dwarfdump` and the `llvm-c` headers; no `clang`, no `ld.lld`) (F01) and Cranelift 0.135.5 from the local cargo registry (14 crates `cranelift-*-0.135.5`; `cranelift-native` is not among them) (F03).
- Licences: LLVM is "Apache License v2.0 with LLVM Exceptions" (F02); the Cranelift crates declare `Apache-2.0 WITH LLVM-exception` (F03). Studying the sources and linking their output is allowed. No code was copied into the repository; the two probe programs in appendix A are our own.
- Mechanism: a backend that takes Caiman MIR (prototype/src/mir.rs, lane 017 on, check primitives of lane 139) to an object file that gcc links with the runtime. Out of scope: Windows (host W), the generics path (A7), the MIR optimizer itself (MIR-O1a), PGO (PLAN_PERF_V1 C27, 88.3).
- Evidence (B1): local only. Labels: `observed` (a run on this laptop, command recorded), `source` (file and line of a local source or repository document), `inferred` (reasoned, from what is said), `unknown` (with its search boundary). No web access was used; every prior-art claim that would need it is `unknown`.
- Probe programs ran under the git-ignored `scratch/l211/` and were deleted at the end (disk rule). Compiler binary: main release `caiman-proto` built at main 7ba50946 (same code as the lane base 64a9df04). gcc 16.2.1 20260810, GNU ld 2.47, rustc 1.95.0, cargo 1.95.0. Host: the laptop (i7-10750H, 12 threads), load average 38 to 50 during every run: wall figures are indicative, never thresholds; instruction counts are the measure.

## 2. Question checklist (B2)

| Id | Question | State | Ledger |
|---|---|---|---|
| Q1 | Does either backend need SSA or block parameters from the MIR? | answered: no; both build SSA from mutable locals | F18 |
| Q2 | What do they need for types? | answered: a machine type for every local; MIR has `ty: Option<Ty>` | F19 |
| Q3 | ABI and calling convention (fat values, structs, runtime calls) | partial: LLVM matched C on the 16-byte fat value; larger structs and Cranelift struct passing not run | F21 |
| Q4 | The setjmp and longjmp abandon path of runtime/rt_task.h | partial: setjmp is in the runtime only; a longjmp across LLVM frames observed; across Cranelift frames not observed | F12, F13, F14 |
| Q5 | Checked-arithmetic overflow | answered: both have overflow-flag operations; LLVM lowers to `jo`, Cranelift to `seto; test; jne` | F15, F16 |
| Q6 | The inline runtime headers | answered: 228 `static inline` functions that neither backend can inline (no C front end for LLVM) | F08, F11 |
| Q7 | Debug info and the source map | answered: LLVM emits line tables from `!dbg`; Cranelift gives source locations only, DWARF is ours; today's map is C `#line` | F22 |
| Q8 | Object emission and the gcc link | answered: both observed | F23 |
| Q9 | Compile time per route against the SQUEEZE_COMPILER table | partial: the table is the only route data; no MIR emitter exists for a direct route, so nothing new was timed | F24, F26, F27 |
| Q10 | Code-quality risk against gcc -O2 on K1 to K4 | unresolved: judgement only; no route runs K1 to K4 | F15, F16, F29 |
| Q11 | Crate churn and pinning | partial: 0.135.5 builds offline with rustc 1.95.0; the 0.136 Rust requirement is a repository claim | F03, F04, F24 |
| Q12 | What LTO gives and costs on each route | answered for this machine: LLVM LTO links only with an explicit plugin and only over LLVM bitcode; gcc -flto on K1 is +1.42 percent instructions | F05 to F10 |
| Q13 | Is "Cranelift has no inliner" still true? | answered: 0.135.5 has an embedder-directed inliner | F17 |

## 3. What each backend needs from Caiman's MIR

- **Form.** MIR is one CFG per function over numbered mutable locals, without SSA or block parameters (F18, source). Cranelift's `FunctionBuilder` turns mutable variables into SSA (`declare_var`, `def_var`, `use_var`); LLVM front ends conventionally emit one `alloca` per local and let `mem2reg` and `sroa` build SSA (both passes present, F18). So no SSA pass is needed in the MIR for either backend (inferred from F18).
- **Types.** A backend needs a machine type for every local. MIR's `Local.ty` is `None` "when it could not tell" (F19, source). This is a gap for every direct backend; C over MIR may hide it by emitting a C type from the AST, so lane 212 must say whether its emitter makes the type total (B-758).
- **ABI.** Values are integers, `Bool`, the fat pointer `{ptr, i64}`, structs by pointer, tagged enums, handles (SQUEEZE_COMPILER 1.2, source). LLVM passes a first-class `{ptr, i64}` in two registers, which matched gcc's 16-byte struct-by-value in the probe (F21, observed for that size only); LLVM does not classify C structs for the front end, so larger structs need `byval` or `sret` written by us (inferred; which sizes diverge is unknown, not run). Cranelift has no aggregate types; it offers `StructArgument(size)` and `StructReturn` argument purposes and the SystemV, Tail, Fast, WindowsFastcall and PreserveAll conventions (F21, source).
- **Abandon path.** `setjmp(rt_abandon_jb)` is in `rt_run_task` (runtime/rt_main.h:32), `longjmp` in `rt_tick` (runtime/rt_sched.h:170), and generated code calls `rt_tick`; generated code holds no `setjmp` (F12, source). A direct backend therefore needs no `returns_twice` support, only that a `longjmp` may cross its frames. LLVM frames: observed working (F13). Cranelift: its sources have no setjmp handling at all (F14, source, bounded grep) and the crossing was not run (unknown; inferred safe because glibc `longjmp` restores registers and the stack pointer without unwinding). Bar 3 of section 10 tests it.
- **Checked arithmetic.** MIR has `Check(Overflow)` and `Check(Bounds)` statements (lane 139, source). LLVM: `llvm.sadd.with.overflow` plus a branch to a cold `noreturn` block becomes one `jo` (F15, observed). Cranelift: `sadd_overflow` plus `brif` becomes `add; seto; test; jne`, two instructions more per checked operation than `jo` (F16, observed). gcc's K1 binary uses `jo`/`jno` and no `seto` (F15, observed). K1 holds 32 to 37 static overflow checks (lanes/done/139-HANDOFF.md, source), so R-CL pays for each executed check (inferred; the per-kernel cost is unknown until measured: B-759).
- **Inline runtime headers.** The runtime is 228 `static inline` and 15 plain `static` functions in runtime/*.h, compiled into the one C file gcc sees (F11, observed count; F10). No backend here can inline C: LLVM has no C front end on this machine (no `clang`) and LLVM bitcode cannot be mixed with gcc's LTO objects (F08, observed); Cranelift has no C input at all. So every direct backend calls the runtime out of line from `librt.a` (B-354) or re-emits a small hot set (`rt_tick`, the bounds and overflow failure calls, the byte accessors) as its own IR (inferred from F08, F11). This is a cost gcc does not pay today and is the main reason LLVM loses as the release backend (section 9). Row B-760.
- **Debug info and the source map.** LLVM turns `!dbg` locations into `.debug_line` (F22, observed). Cranelift records a `SourceLoc` per instruction; its object writer emitted no `.debug_*` and no `.eh_frame` section in the probe, so line tables would be written by us with `gimli` (0.33.0 is in the registry) (F22). Today the C emitter writes `#line` directives and gcc makes DWARF; the `rt_fn_names` source map that SQUEEZE_COMPILER 5.6 names does not exist in runtime/ or prototype/src (F22, bounded grep). Row B-761.
- **Objects and link.** `llc -filetype=obj` and `cranelift-object`'s `ObjectModule` both produced objects that `gcc` linked and ran (F23, observed). Cranelift with `is_pic=false` emits absolute `R_X86_64_64` relocations, so the link needs `-no-pie`, which matches 69.3c's static non-PIC link (F23).

## 4. Compile time per route

No direct route has a MIR emitter, so no route was timed here; the SQUEEZE_COMPILER table (lines 33 to 36) is the evidence: R-C 229.9 s serial at 100k (measured), R-CL 2.0 s on the spike subset (measured), R-LL O0 6.2 s against 2.0 s, R-LL O2 18.5 s on the subset (F26, source). Two new observations bound what a direct backend could save: the front end at 100k took 1.07, 2.44 and 2.66 s (parse plus check, three runs at load 38 to 47; 0.36 s quiet per SQUEEZE_COMPILER 5.2) (F27, observed), and building the Cranelift crates once takes 163 s (debug, `-j 4`, load about 40), a one-off toolchain cost, not a per-build one (F24, observed). Reading (inferred from F26, unverified): R-CL is the only route whose codegen is clearly cheaper than gcc on the dev loop; R-LL O0 is about 3x R-CL and R-LL O2 about 9x, so LLVM does not serve the dev loop, which is the only job a direct backend has (SQUEEZE_COMPILER section 0).

## 5. Code-quality risk against gcc -O2 on K1 to K4

Unresolved by measurement (F29): no route runs K1 to K4. Judgement, labelled: R-LL O2 0.85 to 1.15x of C via gcc -O2 (SQUEEZE_COMPILER 2.5 R2, a registered prediction), minus the out-of-line runtime calls of section 3 (inferred, unverified); R-CL 1.2 to 2.0x at MIR-O1 (prediction R1), with two extra instructions per executed overflow check (F16) and an inliner whose heuristic is ours (F17). The spike's "3 to 8x" was measured with no inlining on tiny integer functions (spike/RESULTS.md:131, source) and is not a K1 to K4 figure.

## 6. Crate churn and pinning

The 14 Cranelift crates at 0.135.5 declare `rust-version = "1.95.0"`, equal to the installed rustc 1.95.0, and a crate using codegen, frontend, module and object built offline with the spike's lock file (F03, F24, observed). The claim that 0.136 needs Rust 1.96 is in spike/RESULTS.md:16 (source); it cannot be checked offline (no 0.136 in the registry, no web) (F04, unknown). Pin: exact `=0.135.5` requirements and a copied lock file. No Rust binding to LLVM (`llvm-sys`, `inkwell`) is in the registry (F30, observed), so R-LL would stay the spike's textual IR through `opt` and `llc` processes; the `llvm-c` headers are present for a later binding (F30).

## 7. LTO on each route

- **LLVM.** The gold plugin is present (`/usr/lib/LLVMgold.so`, also in `/usr/lib/bfd-plugins/`) (F05). A bitcode object linked with a C driver and ran when the plugin was named explicitly, with `-fuse-ld=gold` and with `-fuse-ld=bfd`, and `llvm-lto2 run` produced an object (F06, observed). Without `-Wl,-plugin,...` the gcc driver passes only gcc's `liblto_plugin.so` and ld rejects the bitcode; IR without `target datalayout` is rejected by the plugin (F07, observed). A gcc `-flto` object and an LLVM bitcode object cannot share one LTO link (F08, observed). So SQUEEZE_COMPILER 5.5's "a linker plugin this machine lacks" is stale; but LLVM LTO only optimizes LLVM bitcode, which Caiman does not emit, and it cannot see the C runtime (F08).
- **gcc.** On K1 today, `-O2 -flto` executes 980,589,204 instructions:u against 966,839,451 at `-O2` (+1.42 percent, worse), with identical output, 610 bytes less text and 5.57 s against 4.40 s of compile wall at load 44 (F09, observed). Today's emitted C is one self-contained translation unit (runtime included), so LTO has no cross-file fact to add (F10); it can only matter when B-350 emits per-module C plus `librt.a` (inferred).
- **Cranelift.** No LTO form exists; cross-module inlining must be the MIR inliner (inferred from F17: Cranelift's inliner works per function on bodies the embedder supplies).

## 8. Operations inventory

| # | Operation | LLVM 23.1.1 provides | Cranelift 0.135.5 provides | Caiman has today | Action |
|---|---|---|---|---|---|
| 1 | SSA from mutable locals | `mem2reg`, `sroa` (F18) | `FunctionBuilder` variables (F18) | non-SSA MIR locals (F18) | have: no MIR SSA pass |
| 2 | Machine type per local | required | required | `ty: Option<Ty>` (F19) | create: total types (B-758, lane 212) |
| 3 | Checked add, sub, mul | `llvm.s*.with.overflow` to `jo` (F15) | `s*_overflow` to `seto; test; jne` (F16) | `Check(Overflow)` in MIR; `__builtin_*_overflow` in C | have; R-CL cost measured at its gate (B-759) |
| 4 | Bounds check, cold panic | `br` to `cold noreturn` + `unreachable` | `brif` + `set_cold_block` + `trap` (appendix A) | `Check(Bounds)`; `rt_fail_s` | have |
| 5 | Runtime call ABI table | `declare` lines | `Signature` per import | runtime as included text; no `abi.rs` | create: B-354 (lane 212) |
| 6 | Hot runtime helpers inlined | none from C (no clang; F08) | none | 228 `static inline` (F11) | rewrite: per-backend intrinsic set or out-of-line `librt.a` calls (B-760) |
| 7 | Abandon path (`setjmp`/`longjmp`) | crossing observed (F13) | no setjmp support; crossing unobserved (F14) | `setjmp` only in the runtime (F12) | have: keep `setjmp` in `librt.a`; R-CL bar 3 |
| 8 | Fat value and struct ABI | first-class aggregates; `byval`/`sret` ours (F21) | no aggregates; `StructArgument`, `StructReturn` (F21) | C structs through gcc | port: the D7 layout of SQUEEZE_COMPILER 1.2 |
| 9 | State dispatch | `switch` | `br_table` | C `switch` | have |
| 10 | Inlining small functions | `inline` pass | `Context::inline`, heuristic ours (F17) | MIR inliner planned (MIR-O1a) | create: one MIR inliner rule set; Cranelift's mechanism usable (B-762) |
| 11 | Line tables, source map | `!dbg` to `.debug_line` (F22) | `SourceLoc`; DWARF ours via `gimli` (F22) | C `#line`; no `rt_fn_names` (F22) | create at the R-CL lane; doc fix B-761 |
| 12 | Object emission | `llc -filetype=obj` (F23) | `ObjectModule` (F23) | `gcc -c` | have |
| 13 | Link | gcc driver (F23) | gcc `-no-pie` (F23) | gcc | have |
| 14 | LTO | `LLVMgold.so` with explicit `-plugin` (F06, F07) | none | gcc `-flto`, +1.42 percent on K1 (F09) | drop for v1; re-measure after B-350 (116.211 R5) |
| 15 | Per-function compile cache | unknown (not searched in the tools) | `incremental-cache` feature, experimental (F25) | none | defer to A5b |
| 16 | Profile-guided build | `pgo-instr-gen`/`-use`, `llvm-profdata` (F28) | none | none (PGO parked, 88.3) | defer |
| 17 | Sanitizers on generated code | unknown (no clang runtime checked) | none | gcc ASan, UBSan, LSan on R-C | have on the R-C oracle only |

**Assumptions removed when leaving C.** (1) gcc sees the program and the runtime in one translation unit and inlines across them (F10): gone on every direct route (row 6). (2) `#line` gives DWARF for free: gone on R-CL (row 11). (3) Undefined behaviour is avoided by construction in emitted C (20.1): a direct backend has no C UB to avoid, only its own IR rules (`poison` in LLVM, inferred). (4) The setjmp site is compiled by gcc, which handles `returns_twice`: kept by leaving `setjmp` in the runtime (row 7).

## 9. Verdict per route

- **R-C over MIR (B-350, lane 212): port, first.** It is the oracle and the release route (116.211 R4). Rests on F10, F09 (observed) and SQUEEZE_COMPILER section 6 (source).
- **R-CL (Cranelift 0.135.5): defer, the one direct-backend candidate, dev only.** Start it only when the flip trigger fires: after B-350 and MIR-O1a merge, the R-C over MIR clean serial build of `prototype/tools/gen.py --lines 100000 --c-subset` exceeds 120 s, or the signature edit (I2) or the new-field edit (I3) exceeds 5 s at `-j12` (SQUEEZE_COMPILER 2.6, thresholds unchanged). Rests on F17, F23, F24 (observed), F26 (source).
- **R-LL (LLVM): drop for v1** (release stays R-C; supersedes the "LLVM for release" half of 20.1). Rests on F08 and F11 (observed: no way to inline the C runtime into LLVM code here), F26 (source: compile time), F06 (observed: LTO works only over LLVM bitcode). The claim that LLVM O2 would gain little over gcc -O2 on K1 to K4 rests on the prediction R2 and inference: unverified, hence the reopen trigger in 116.211 R3.
- **LTO: not in the release default.** Rests on F09 (observed on K1) and F10; re-measured once after B-350 (116.211 R5).
- **Decisions this verdict changes (116.211 R1, the part named changes; the rest of each entry stands).** Superseded in part: 20.1, 41.4, 41.8, 62.1, 69.3(a), 84.2, 88.3, 94.2, 94.8 (owner ruling 2026-10-21 (option A): its V1 item "direct backends" becomes "v1 releases with C via gcc -O2; direct backends come after v1 unless trigger R3 fires"; the preview shape, libraries, Windows native, the stability promise, closures last and self-hosting gated stand), 103.15, 103.16 (3). Amended: 28.3, 61.2 ("Cranelift, then LLVM" planned), 62.2, 69.1, 63.3 (campaign stage E3, the direct backend, runs only on the R3 trigger), and by R6 41.3, 103.21 (6) and (7), 103.22 (3). Checked and unchanged: the v1 scope cuts, 25.1, 28.1, 40.3, 43.2, 66.3, 69.2, 84.4, 88.2, 103.5, 103.23, 103.25, and 63.2 (its Excellent tier is measured on the direct backend, so it cannot be declared while R3 has not fired; the tier is not edited).

## 10. Bars for the first direct-backend lane (at most 5 blocking)

1. Corpus: stdout and exit code on R-CL equal the interpreter and R-C on every corpus program the C backend accepts (MIR-O0 and MIR-O1).
2. Kernels: K1 to K4 checksums equal on R-C and R-CL; instructions:u ratios recorded against a prediction registered first (87.2).
3. Abandon: a riverflow whose `on_unwind` budget runs out is abandoned through `longjmp` across R-CL frames with the same output as R-C (closes F14).
4. Compile: gen 100k clean build timed serial and `-j12` with loadavg (SQUEEZE_COMPILER 2.2 rules).
5. Pin: `=0.135.5` with a committed lock file, built `--offline` with the installed rustc.

## 11. Test-suite map

The backends' own suites (LLVM lit tests, Cranelift filetests) are `internal` to them and are not adopted. The contract a Caiman backend must keep is ours: the differential corpus (prototype/tests, `adopt100`), kernel checksums and K/D broker runs (`adopt100`), `prototype/tools/mir_diff.sh` (`adopt100`), plus the abandon test of bar 3 (`own-op`). No new test-support machinery is needed beyond the route kit of SQUEEZE_COMPILER 1.3.

## 12. Open refutations and unresolved items

- U1 Longjmp across Cranelift frames: not run (F14). Searched: the 14 `cranelift-*-0.135.5` crates for `setjmp` and `returns_twice` (0 files).
- U2 K1 to K4 on any direct route: no emitter, not measured (F29).
- U3 0.136's Rust requirement (F04): no 0.136 sources locally; no web.
- U4 TPDE-LLVM, Rustlantis and Salsa: no local sources; what they do is the repository's description in DECISIONS 103.21 and 103.22 (F31, unknown outside the repository).
- U5 LLVM struct ABI beyond 16 bytes (F21): not run.
- R1 (refutation of a repository claim) "Cranelift does not inline" (SQUEEZE_COMPILER section 0, spike/RESULTS.md:131 and :135) is wrong for 0.135.5: the mechanism exists, the heuristic does not (F17). B-762.
- R2 "per-function codegen caching unsupported" (SQUEEZE_COMPILER 5.1, labelled unverified there) is partly wrong: codegen has an experimental per-function cache (F25); whether `cranelift-object` can assemble a module from cached code is unknown.

## 13. Backlog rows

New: B-758 (total MIR local types before a direct backend), B-759 (R-CL overflow-check lowering cost), B-760 (runtime hot set for direct backends), B-761 (`rt_fn_names` named but absent; doc fix), B-762 (stale "Cranelift has no inliner" lines). Changed: B-551 done, B-356 done (narrowed), B-357 done (narrowed), B-521 parked with four triggers (116.211).

## 14. Finding ledger

| Id | Conclusion | Evidence | Command or reference | Confidence | Search boundary | Remaining unknowns |
|---|---|---|---|---|---|---|
| F01 | LLVM 23.1.1; llc, opt, llvm-link, llvm-lto, llvm-lto2, llvm-as, llvm-profdata, llvm-config, llvm-objdump, llvm-dwarfdump on PATH; clang, ld.lld, lld absent | observed | `llc --version`; `which <tool>` for each | high | PATH only | a clang outside PATH |
| F02 | LLVM licence Apache-2.0 with LLVM Exceptions | observed | `head -5 /usr/share/licenses/llvm/LICENSE` | high | installed licence file | none |
| F03 | 14 Cranelift crates 0.135.5, `Apache-2.0 WITH LLVM-exception`, `rust-version = "1.95.0"`; rustc 1.95.0; no cranelift-native | observed | `ls ~/.cargo/registry/src/*/ \| grep cranelift`; `grep '^license\|^rust-version' .../cranelift-{codegen,frontend,object}-0.135.5/Cargo.toml`; `rustc --version` | high | local registry | none |
| F04 | 0.136 needs Rust 1.96 | source (repository); unknown locally | spike/RESULTS.md:16 | low | registry has no 0.136; no web | the real requirement |
| F05 | LLVMgold.so in /usr/lib and /usr/lib/bfd-plugins next to liblto_plugin.so; gcc `--enable-lto`; GNU ld 2.47 | observed | `ls /usr/lib/LLVMgold.so /usr/lib/bfd-plugins/`; `gcc -v 2>&1 \| grep -o enable-lto`; `ld --version` | high | those directories | none |
| F06 | LLVM LTO links and runs a bitcode object with a C driver (gold and bfd), exit 0 and 3 as expected; `llvm-lto2 run` writes an ELF object | observed | `llvm-as probe_dl.ll -o probe_bc.o`; `gcc -O2 -fuse-ld=gold -Wl,-plugin,/usr/lib/LLVMgold.so -Wl,-plugin-opt=O2 main.c probe_bc.o -o lto_gold`; same with `-fuse-ld=bfd`; `./lto_gold x` | high | one probe module | multi-module bitcode, timing |
| F07 | Without `-Wl,-plugin` the link fails ("file format not recognized"; gcc passes only liblto_plugin.so); IR without `target datalayout` fails ("input module has no datalayout") | observed | `gcc -O2 main.c probe_bc.o -o lto_exe`; `gcc -v ... \| grep -o '\-plugin [^ ]*'`; gold link of the datalayout-free module | high | gcc 16.2.1 driver | none |
| F08 | A gcc `-flto` object and an LLVM bitcode object cannot share one link; with no clang the C runtime cannot become LLVM bitcode | observed (link); inferred (no C to bitcode, from F01) | `gcc -O2 -flto -c main.c -o main_gimple.o && gcc -O2 -flto main_gimple.o probe_bc.o -o mixed_exe` | high | gcc and LLVM tools on PATH | a C front end elsewhere |
| F09 | K1 at `-O2 -flto`: 980,589,204 and 980,589,672 instructions:u against 966,839,451 and 966,839,522 at `-O2` (+1.42 percent); stdout identical; text 35,719 against 36,329 bytes; compile wall 5.57 s against 4.40 s at load 44 | observed | `caiman-proto --emit-c bench/kernels/k1/kernel.cm > k1.c`; `gcc -O2 [-flto] -o k1_X k1.c -lm`; `perf stat -x, -e instructions:u ./k1_X` (two runs each); `size`; bash `time` | high (counts); low (wall) | K1 at N = 10,000,000, C via gcc 16.2.1 | K2 to K4, broker, per-module C |
| F10 | Emitted K1 C is one translation unit with the runtime inside; it includes only system headers (libc plus `valgrind/callgrind.h`, `linux/perf_event.h`, `nmmintrin.h`), no Caiman runtime file | observed | `grep -n '#include' k1.c` | high | K1 | none |
| F11 | runtime/*.h hold 228 `static inline` and 15 plain `static` function definitions | observed | `grep -h 'static inline' runtime/*.h \| wc -l`; `grep -hE '^static [a-z_0-9*]+ [a-z_0-9*]+\(' runtime/*.h \| wc -l` | medium (regex count) | runtime/*.h, not runtime/os | multi-line declarations |
| F12 | `setjmp` only in `rt_run_task` (runtime/rt_main.h:32); `longjmp` in `rt_tick` (runtime/rt_sched.h:170); generated code calls `rt_tick` | source | `grep -n 'setjmp\|longjmp\|jmp_buf' runtime/*.h` | high | runtime/*.h | none |
| F13 | A `longjmp` from a C function through an `opt -O2`/`llc -O2` frame back to a gcc `setjmp` works | observed | `opt -passes='default<O2>' probe.ll -S -o probe.O2.ll`; `llc -O2 -filetype=obj probe.O2.ll -o probe.o`; `gcc -O2 main.c probe.o -o probe_exe`; `./probe_exe` prints "abandoned after budget" | high | one frame shape | frames with spills |
| F14 | Cranelift sources have no setjmp or returns_twice handling; a crossing was not run | source (bounded); unknown (run) | `grep -rli 'returns_twice\|setjmp' ~/.cargo/registry/src/*/cranelift-*-0.135.5` (0 files) | medium | 14 crates | real behaviour (bar 3) |
| F15 | `llvm.sadd.with.overflow` plus a cold branch lowers to `jo`; the panic path runs (exit 3); gcc's K1 binary has 11 `jo`, 1 `jno`, 0 `seto` | observed | `llvm-objdump -d --no-show-raw-insn probe.o \| grep -E '\sjo\s'`; `./probe_exe x`; `objdump -d k1_O2 \| grep -cE '\sjo\s'` (and `seto`, `jno`) | high | probe, K1 | none |
| F16 | Cranelift `sadd_overflow` plus `brif` lowers to `add; seto; test; jne` at `opt_level=speed` | observed | `target/debug/l211-clif-probe noinline`; `objdump -d --no-show-raw-insn l211_noinline.o`; inlined form in `objdump -d l211.o` | high | x64, 0.135.5, one shape | ISLE rules for other shapes |
| F17 | Cranelift 0.135.5 has an embedder-directed inliner (`Context::inline`, trait `Inline`, no heuristics); the probe inlined both calls (only the two panic calls remain) | source + observed | cranelift-codegen-0.135.5/src/inline.rs:1-20, context.rs:204; `target/debug/l211-clif-probe` prints `inlined=true`; `objdump -d l211.o` (cm_sum3 has no call to cm_add_chk) | high | one call shape | compile-time cost of inlining |
| F18 | MIR locals are mutable, no SSA or block params; Cranelift builds SSA from variables; LLVM has `mem2reg` and `sroa` | source + observed | prototype/src/mir.rs:208-225; cranelift-frontend-0.135.5/src/frontend.rs:422, 481, 508, 774; `opt --print-passes \| grep -E '^  (mem2reg\|sroa)'` | high | those files | none |
| F19 | `Local.ty` is `Option<Ty>`, `None` when the facts pass cannot tell | source | prototype/src/mir.rs:211-212 | high | mir.rs | how often it is `None` on the corpus |
| F20 | The C backend reads the AST, not MIR | source | prototype/src/cgen.rs:15; prototype/src/main.rs:418 and :556 (goal facts, re-read at :418) | high | those lines | none |
| F21 | LLVM `{ptr, i64}` by value matched C's 16-byte struct (sum 804); Cranelift has `StructArgument`, `StructReturn` and conventions SystemV, Tail, Fast, WindowsFastcall, PreserveAll | observed + source | `./probe_exe`; cranelift-codegen-0.135.5/src/ir/extfunc.rs:239-252, src/isa/call_conv.rs | medium | one size | larger structs, Cranelift struct passing |
| F22 | LLVM `!dbg` gives `.debug_line` naming probe.cm (lines 1, 2, 3, 5); the Cranelift object has no `.debug_*` and no `.eh_frame`; `SourceLoc` per instruction; C uses `#line`; `rt_fn_names` absent | observed + source | `llvm-dwarfdump --debug-line probe.o`; `readelf -S l211.o`; cranelift-codegen-0.135.5/src/ir/function.rs:453; `grep -n '#line' k1.c`; `grep -rn rt_fn_names runtime prototype/src` (0 hits) | high | those trees | DWARF writer cost |
| F23 | Both objects link with gcc and run; Cranelift non-PIC uses 3 `R_X86_64_64` relocations and needs `-no-pie` | observed | `gcc -O2 -no-pie drv.c l211.o -o l211.exe && ./l211.exe x` (prints sum3 6, then panic, exit 3); `readelf -r l211.o`; `gcc -O2 main.c probe.o` | high | x86-64 Linux | Windows |
| F24 | The Cranelift probe crate built offline in 163 s wall (debug, `-j 4`, load about 40), target 415 MB | observed | `CARGO_TARGET_DIR=scratch/l211/clif/target cargo build --offline -j 4` in scratch/l211/clif | medium (load) | one build | release-profile time |
| F25 | cranelift-codegen has an experimental per-function compile cache behind the `incremental-cache` feature | source | cranelift-codegen-0.135.5/src/incremental_cache.rs:1-25, src/lib.rs:108 | high | codegen crate | object assembly from cached code |
| F26 | Route table: R-C 229.9 s serial 100k; R-CL 2.0 s subset; R-LL O0 6.2 s against 2.0 s; R-LL O2 18.5 s subset | source | docs/archive/SQUEEZE_COMPILER.md:33-36 | medium (non-final, loaded) | repository | plan-sized counts |
| F27 | Front end at 100k: 1.07, 2.44, 2.66 s (parse plus check, load 38 to 47) | observed | `python3 prototype/tools/gen.py --lines 100000 --c-subset > scratch/l211/g100k.cm`; `caiman-proto --time-front scratch/l211/g100k.cm` three times | low (load) | one program | quiet figure (0.36 s per SQUEEZE_COMPILER 5.2) |
| F28 | `pgo-instr-gen`, `pgo-instr-use` passes and `llvm-profdata` 23.1.1 are installed | observed | `opt --print-passes \| grep pgo`; `llvm-profdata --version` | high | PATH | none |
| F29 | No measurement of K1 to K4 exists on R-CL or R-LL | unknown | searched spike/RESULTS.md, docs/archive/SQUEEZE_COMPILER.md, bench/kernels results files by name | medium | those files | the ratios |
| F30 | `llvm-c` headers present (Core.h, Target.h, TargetMachine.h, lto.h, Orc.h, ...); no `llvm-sys` or `inkwell` crate in the registry | observed | `ls $(llvm-config --includedir)/llvm-c`; `ls ~/.cargo/registry/src/*/ \| grep -iE 'llvm\|inkwell'` (0 hits) | high | registry | none |
| F31 | TPDE-LLVM, Rustlantis and Salsa are known only through DECISIONS 103.21 (6), (7) and 103.22 (3) | source (repository); unknown outside | `grep -n 'TPDE\|Rustlantis\|Salsa' DECISIONS.md BACKLOG.md` | low | repository; no web | what they support today |
| F32 | std.data.vi_range runs 38,139 instructions with `-fpeel-loops` and 77,141 without | source | DECISIONS 103.79b | medium | one benchmark | other constant-trip loops |

Confidence is about the conclusion as stated, not about its consequences for Caiman. Every verdict line in section 9 cites at least one `observed` or `source` row; the one inferred conclusion (LLVM's small release gain) is marked unverified and carries a trigger.

## Appendix A: probe programs (run under scratch/l211, deleted after the lane)

LLVM probe `probe.ll` (the LTO runs used the same text with `target datalayout = "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128"` added before the triple):

```llvm
target triple = "x86_64-pc-linux-gnu"
%fat = type { ptr, i64 }
declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)
declare void @rt_panic_overflow(i64) noreturn cold
declare void @rt_tick(i64)
define internal i64 @add_chk(i64 %a, i64 %b, i64 %line) alwaysinline {
entry:
  %r = call { i64, i1 } @llvm.sadd.with.overflow.i64(i64 %a, i64 %b)
  %v = extractvalue { i64, i1 } %r, 0
  %o = extractvalue { i64, i1 } %r, 1
  br i1 %o, label %fail, label %ok, !prof !20
ok:
  ret i64 %v
fail:
  call void @rt_panic_overflow(i64 %line)
  unreachable
}
define i64 @cm_sum(%fat %s) !dbg !10 {
entry:
  %p = extractvalue %fat %s, 0
  %n = extractvalue %fat %s, 1
  br label %head
head:
  %i = phi i64 [ 0, %entry ], [ %i1, %body ]
  %acc = phi i64 [ 0, %entry ], [ %acc1, %body ]
  %c = icmp slt i64 %i, %n, !dbg !12
  br i1 %c, label %body, label %done
body:
  %q = getelementptr i8, ptr %p, i64 %i
  %b = load i8, ptr %q
  %bz = zext i8 %b to i64
  %acc1 = call i64 @add_chk(i64 %acc, i64 %bz, i64 3), !dbg !13
  call void @rt_tick(i64 1)
  %i1 = add nsw i64 %i, 1
  br label %head
done:
  ret i64 %acc, !dbg !14
}
define i64 @cm_add(i64 %a, i64 %b) {
  %r = call i64 @add_chk(i64 %a, i64 %b, i64 9)
  ret i64 %r
}
!llvm.dbg.cu = !{!0}
!llvm.module.flags = !{!2, !3}
!0 = distinct !DICompileUnit(language: DW_LANG_C, file: !1, producer: "caiman lane 211 probe", isOptimized: true, runtimeVersion: 0, emissionKind: LineTablesOnly)
!1 = !DIFile(filename: "probe.cm", directory: "/lane211")
!2 = !{i32 2, !"Debug Info Version", i32 3}
!3 = !{i32 7, !"Dwarf Version", i32 5}
!10 = distinct !DISubprogram(name: "sum", scope: !1, file: !1, line: 1, type: !11, scopeLine: 1, spFlags: DISPFlagDefinition | DISPFlagOptimized, unit: !0)
!11 = !DISubroutineType(types: !{})
!12 = !DILocation(line: 2, column: 5, scope: !10)
!13 = !DILocation(line: 3, column: 9, scope: !10)
!14 = !DILocation(line: 5, column: 1, scope: !10)
!20 = !{!"branch_weights", i32 1, i32 2000}
```

C driver `main.c` for the LLVM probe: `rt_tick(k)` decrements a budget and `longjmp`s to a `setjmp` in `main` when it goes negative; `rt_panic_overflow(line)` prints and exits 3; `main` sums "abcdefgh" (804) once without a budget, once with budget 3 (expects "abandoned after budget"), and with an argument calls `cm_add(INT64_MAX, 1)`.

Cranelift probe `scratch/l211/clif` (Cargo.toml: `cranelift-codegen`, `-frontend`, `-module`, `-object` at `=0.135.5`, `target-lexicon = "=0.13.5"`, `[workspace]`, the spike's Cargo.lock with the package renamed). `main.rs` builds, with `opt_level=speed`, `is_pic=false`, `enable_verifier=true`, an `ObjectModule` holding `cm_add_chk(a, b)` (`sadd_overflow`, `brif` to a cold block that calls the imported `rt_panic_overflow(9)` then `trap`) and `cm_sum3(a, b, c)` that calls `cm_add_chk` twice; unless run with `noinline`, it calls `ctx.inline(...)` with an `Inline` implementation that returns `InlineCommand::Inline { callee: Cow::Borrowed(&add_body), visit_callee: false }` when the callee's user name index equals `cm_add_chk`'s `FuncId`, else `KeepCall`; it writes `l211.o` or `l211_noinline.o`. The C driver prints `cm_sum3(1, 2, 3)` and, with an argument, calls `cm_sum3(INT64_MAX, 1, 0)`.
