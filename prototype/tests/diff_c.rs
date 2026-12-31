//! B1 differential harness for the C backend (DECISIONS.md 20.1, prototype/src/cgen.rs).
//!
//! For each program in `tests/programs/` and `examples/` that the interpreter runs (exit 0, or a
//! runtime error after at least one trace line), the program is emitted as C, compiled with
//! `gcc -O0 -fsanitize=undefined,address -Wall -Werror`, and run with `ASAN_OPTIONS=detect_leaks=1`.
//! The C program must print the same stdout, exit with the same status, and write no sanitizer report
//! to stderr. Programs the backend reports as unsupported are counted and listed, and do not fail the
//! test. Programs the front end rejects are skipped.
//!
//! Generated files go to `scratch/diff_c/` at the repository root (git-ignored).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

mod common;
use common::ledger::{self, Ledger, UnitEnd};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// Lane 069: every child process of the corpus has a limit (seconds, times the load factor), so a hung program fails
/// its own entry with a TIMEOUT line instead of blocking the whole step until something outside kills it.
const FRONT_END_LIMIT_SECS: u64 = 120;
const GCC_LIMIT_SECS: u64 = 300;
const PROGRAM_LIMIT_SECS: u64 = 300;

/// The covered count the backend reached when this harness was last raised (135 of the 136 programs; the one not run
/// is rejected by the front end or does not run to completion). Round 27 was 106 (Bytes, host I/O). Round 107 added the
/// arena budget programs (arena_budget_1 to 7, R-REG-6 to R-REG-8), 113. Round 67 adds the operator, `for`/`continue`,
/// conversion, `bytes_put_text_int` and `file_open_read` programs (DECISIONS.md 67.1 to 67.3), 130. The F25 fix adds
/// f25_one_path and f25_reassign_after_move (per-binding Bytes ownership with clearing on move), 135. The growable Bytes
/// programs (growbytes_1 to 10 and the four growbytes_ok_*, R-BYT-10) add 14, 149. The var parameter programs
/// (var_param_1 to 3 and the var_param_ok_* programs, R-VAR-3) add 9, 158. The loop programs (reassign_1 to 3, the
/// reassign_ok_* programs and f25_outer_reassign, R-LOP-3) add 7, 165. It must not drop.
/// Lane 015 adds 26 rule programs (one ok program per rule that had no differential cell), 213.
/// Lane 044 adds nine programs (Float, Str `+` and `len`, literal patterns, the equation form, `-` after a block), 222.
/// Lane 038 adds 14 mv38 programs (match and `is` move unique and resource payloads) on top of lane 044, 236.
/// Lane 035 S1 (first slice) adds trt_1_run_static_show (user traits and static dispatch), 237.
/// Lane 035 S1 (second slice) adds trt_1_run_generic_max (`max[T: Ord]`, two instances), 238.
/// Lane 035 S3 (first slice) adds trt_3_run_sealed_shapes (sealed `dyn`, the type-arm match, a unique dyn), 239.
/// Lane 035b adds trt_8_run_arena_inside_dyn_if_match and trt_8_run_idempotent_trait_retry (review fixes B1 to B3), 241.
/// Lane 120 adds rec_1 to rec_3, rec_5 to rec_8 and cd3_shared_tree (recursive types as counted heap nodes), 249.
/// Lane 126 adds var4_ok_1 to var4_ok_4 (R-VAR-4: a pure scalar read of the root in another argument of a mutating call) and own_4_ok_block_yield_into_borrow, 254.
/// Lane 130 adds trt_130_run_eq_ord_hash (std Eq, Ord and Hash through `max`, `==` on an `Eq` bound and `hash` on Int, a struct, a `borrow Bytes`), 255.
/// Lane 123 adds four programs (sbl_1 to sbl_4: the `\r` escape, `str_from_bytes`, `bytes_eq_str`, a path from Bytes), 259.
/// Lane 065 (reduced by 065d) adds 19 tce programs (R-TCE-1: self and mutual tail shapes, excluded or ordinary shapes), 278 on top.
/// Lane 288 adds cell_get_owned_payload_borrow_288 (Cell.get of an owned payload as a borrow), 279.
/// Lane 282 adds enc_282_run_put_widths and hk_282_run_user_keys (std Encode, `put`, the hk_ table keyed by a user struct), 281.
/// Lane 125 adds mp125_1 to mp125_10 (match payload ownership replay: B-029, B-100, B-137, B-198), 291 (train T15: 281 + 10).
/// Lane 180 adds trt_650_run_var_method_through_dyn_and_bound (a `var` parameter through a dyn and a bound), 292 (train T16: 291 + 1).
/// Lane 290 adds b806_r01 to b806_r29, b806_g1 to b806_g5 and leak290_1 to leak290_7 (a let-bound field read is a borrow in C, B-806), 41 programs.
/// Lane 156 adds the eight own_12_run programs (the `with` block, R-OWN-12). Train T20 counts both raises: 341 (292 + 41 + 8).
/// Lane 293 adds b684_ok01 to b684_ok20 (B-684: the accepted twins of the take-out reproducers, destructuring and one take-out from a node), 20 programs.
/// Train T22 counts both: 361 (341 + 20).
/// Lane 294 adds var4_822_ok_t01 to t18 and k1 to k5 (B-822: the twins with the changing argument bound first, and five controls), 23 programs.
/// Train T22 adds lane 294: 384 (361 + 23).
/// Lane 213 adds cancel213_0, _a, _b1, _b2 and _c (Bytes held across three suspension points and cancelled), 5 programs.
/// Train T23 adds lane 213: 389 (384 + 5).
/// Lane 298 adds c298_* (31: the reproducers of G1, G4, G3 and G2 and four twins) and leak298_01 to leak298_19 (the loop forms
/// of check C3), 50 programs: 439 (389 + 50).
/// Lane 153 adds pat153_01 to pat153_15 (or-patterns, nested patterns, user `Ok` and `Err`; P1 to P3), 15 programs, and
/// join499_01 to join499_08 (the join point of `x is P && c {T} else {E}`, P5), 8 programs, and b449_153_01 and b449_153_02 (the annotated B-449 shapes, P4), 2 programs: 464 (439 + 15 + 8 + 2).
/// Lane 153 fix round adds join499_09 to join499_11 (a borrowed or slice then-value, a moved owner, a then-block that returns on
/// every path) and pat153_16 (a catch-all binder after a nested row, copyable payloads), 4 programs: 468.
/// Lane 248 adds ch248_1 to ch248_4 (a Result holding a channel end is matched; IoError::Failed in source) and ch248_adv_a2 to
/// ch248_adv_a12 (the adversarial probes of check C4; a1 is a negative rule test), 15 programs: 483 (468 + 15).
/// Lane 193 adds strcat193_1_shapes (Str `+` in four shapes: two literals, a literal and a variable, 100 loop iterations, passed to a function; B-232), 1 program: 484.
/// Lane 283 adds dec_283_run_static_decode (`T::decode(r, at)` through a `Decode` bound, six types, 1,000 values each), 1 program: 485.
/// Lane 074 adds fsd74_1 to fsd74_5 (the directory and path builtins: a seeded round trip, unlink with an open reader, failures as values, the list format and `path_from_bytes`), 5 programs (fsd74_5 replays the Opus review's path edges): 490 (485 + 5).
/// Lane 320 adds cancel320_* (19: the blocked and completed sends of B-863, the owning `Result` shapes of B-887 held across a
/// cancel and on the normal path, and their controls and twins) and leak700_* (10: the private and escaping `Str` shapes of B-700),
/// 29 programs: 519 (490 + 29).
/// Lane 318 adds c318_01 to c318_10 (the B-897 forms, the B-896 second form and the three block-local-node guards of the Opus review), tw318_01 and tw318_02 (the consuming twins) and leak318_01 to leak318_04 (the loop forms of check C3), 16 programs: 535 (519 + 16; train T35).
/// Lane 319 adds c319_* (B-847, B-818, B-925, B-906: the accepted twins of the four rejected shapes: a resource closed before or in the normal path of a try, one `?` and one join, a block yield alone and in a 200-iteration loop, a lent field path or view with a later argument that only reads the root, and a change before the lend and after the call), 9 programs: 544 (535 + 9; train T35).
/// Lane 322 adds pm3b_g1_dyn_param_in_a_trait_method_with_a_generic_call, pm3b_g1_dyn_reads, pm3b_g1_dyn_read_passed_on, pm3b_g2_unique_dyn_reads, pm3b_g3_bound_call, pm3b_g4_generic_reads, pm3b_g5_own_self_one_call, pm3b_g6_dyn_call_other_params, pm3b_g7_receiver_reads_through_dyn, pm3b_g7_counted_receiver_lent_dyn, pm3b_k4_borrow_named_counted_param and pm3b_reg_dyn_param (PM-3 G1 to G7 and K4, `// modes: new`), 12 programs: 502 (490 + 12).
/// Lane 350 adds str350_* (20: the probes s1 to s7 of the counted Str, their twins for a borrowed parameter, an Option, a second binding,
/// a struct field, a channel and a spawn, a Result and `?`, text_str_slice, `raw_input` with `decode`, a `var` parameter, the Ok payload of `?`
/// and a late-resolved Option, and the cancel and failure twins with their control), 20 programs.
/// Lane 445 adds leak445_cell_* and leak445_cells_many (5: the box of `Cell.set` in a loop, three cells, Bool and Float, a copy of the holder,
/// an arena opened in every round), leak445_h_* (13: a holder of a node tree and a Bytes dropped, moved, passed, returned, destructured, left by an
/// early return, sent over a channel and cancelled, with their controls) and c445_* (2: the budget probe and the lane 120 twin of the acceptance
/// program), 20 programs.
/// Lane 445 fix round 445b adds leak445_h_res_read and leak445_h_res_arms with their controls (a `Result` of a holder matched with a read-only
/// binder, and read, moved and missed), 4 programs (24 in all).
/// Train T35: lane 318 adds 16 and lane 319 adds 9 on the T34 head's 519; the 4 rf134 programs that lane 319 refuses (B-847) are
/// retired from tests/programs/ and no longer covered: 540 (519 + 16 + 9 - 4). Arithmetic from the lanes' own counts; the gate's
/// diff_c prints the true count ("covered and equal to the interpreter: N").
/// Lane 443 adds c443_01 to c443_11 (B-832: a let-bound field of a node is a borrow, the consuming twin, the `Result` field take-out guard, the block-tail forms of the Opus validations) and leak443_1 to leak443_9 (the loops of B-832 and B-835 with their controls), 20 programs: 560 (540 + 20), on the arithmetic of the T35 line below.
/// Lane 443 fix round 443b adds c443_12, c443_13 and leak443_10 (a block tail that reaches a lent node field through a `match`, an `if` or a nested block), 3 programs: 563 (560 + 3).
/// Lane 443 fix round 443d adds c443_14, c443_15, c443_16 and leak443_11 (a variant or enum `match` tail of a lent node field; a lent Vec copied into an inner block under an outer name), 4 programs: 567 (563 + 4).
/// Train T36: lane 322 adds 12 (pm3b_*), lane 350 adds 20 (str350_*) and lane 445 adds 24 (leak445_*, c445_*; its handoff's count) on the base's
/// 540: 596 (540 + 12 + 20 + 24). Arithmetic from the lanes' own counts; the gate's diff_c prints the true count. Lane 441's e0119_441_*
/// programs are not counted (a floor, unverified whether diff_c covers them).
/// Fix round 443f (merge of main b77e04a7 into lane 443): the lane's 27 programs (c443_01 to c443_16, leak443_1 to leak443_11) and the round's 6 (c443_17, c443_18, leak443_12 to leak443_15) on the base's 596: 629 (596 + 27 + 6), the arithmetic floor as in the T35 and T36 lines. The whole diff_c on the merged tree printed 832 covered and equal (786 unchecked, 47 skipped), 0 diverging.
/// Lane 452 adds vecstr452_* (19: a `Vec[Str]` pushed, popped, filled, swapped, cleared, written by index, passed as a `var` parameter, returned,
/// held by a unique type, sent over a channel, moved into a riverflow and cancelled with one, and the loop forms with their controls; B-888), 19 programs: 615 (596 + 19).
/// Train T39: on the base's 596, lane 443 adds 33 (c443_* 18, leak443_* 15), lane 452 adds 19 (vecstr452_*) and lane 442 adds 11 (cancel442_* 5, wrap442_* 6; its lane left the floor at 596): 659 (596 + 33 + 19 + 11). Each subset was run on the train with CAIMAN_DIFF_C_ONLY (442: 11, c443: 18, leak443: 15, vecstr452: 19 covered and equal, 0 diverging, in the four -O0, -O2 and default-flag runs); the whole diff_c prints the true count in the gate.
/// Train T40: on the base of train T39 (659), lane 453 adds chan453_sizes (1; its wake-one programs left with B-838, DECISIONS 117.453) and lane 435 adds bytes_wide_435_engines (1): 661 (659 + 1 + 1). Each was run on the train with CAIMAN_DIFF_C_ONLY (chan453: 1, bytes_wide_435: 1 covered and equal, 0 diverging); the whole diff_c prints the true count in the gate and the arithmetic is a floor.
/// Lane 444 adds c444_* (9: the consuming twins of a match and destructuring binder of a record, `Option`, unique enum and `Result`) and leak444_* (26: the loops of B-834 and B-924 with their controls, the pins, the nested, or and binderless forms and the cancel shapes), 35 programs (the train line below has the sum). CAIMAN_DIFF_C_ONLY=c444 covered 9 and leak444 covered 26 (0 diverging, 0 skipped); the whole diff_c prints the true count in the gate.
/// Lane 457 adds pat457_01 to pat457_04 (equal-type or-patterns over a plain and a unique enum, an or-pattern in a nested slot, an `is` chain whose binder is read to its right in a value position, a catch-all binder after nested rows over an Int payload; B-936, B-934, B-938), 4 programs.
/// Lane 464 (B-1601, B-1602) adds c464_01 to c464_11 and leak464_01 to leak464_12, 23 programs. Each subset was run with CAIMAN_DIFF_C_ONLY (c464: all covered and equal, leak464: all covered and equal, 0 diverging, in the five modes); the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 459 adds the nine accepted twins gen459_*.cm (explicit type arguments, the borrow-bound instance of a `unique type`, the generic copy): 9 programs. The whole diff_c prints the true count in the gate.
/// Train T41: on T40's 661, lane 444 adds 35 (c444_* 9, leak444_* 26), lane 457 adds 4 (pat457_*), lane 464 adds 23 (c464_* 11, leak464_* 12), lane 459 adds 9 (gen459_*) and lane 466 adds 2 (lend466_*): 734 (661 + 35 + 4 + 23 + 9 + 2). Each subset was run on the train with CAIMAN_DIFF_C_ONLY (c444 9, leak444 26, c464 11, leak464 12, gen459 9, lend466 2, pat457 4: all covered and equal, 0 diverging); the whole diff_c prints the true count in the gate and the arithmetic is a floor.
/// Train T42: on T41's 734, lane 470 adds 6 (chan470_*: the three hand-off cases bd1 to bd3, the cap-2 re-block, the stolen slot and the two receivers) and lane 460 adds 8 (msg460_b850_dyn_field_read.cm and the seven msg460_b859_* programs, which need the `Handle` arm of cgen.rs `conv_ty`, ruling 118.14): 748 (734 + 6 + 8). Each subset was run on the train with CAIMAN_DIFF_C_ONLY (chan470 6 and msg460 8: all covered and equal, 0 diverging, 0 skipped, release, all five runs); the whole diff_c prints the true count in the gate and the arithmetic is a floor.
/// Lane 465 (B-1601, second half) adds c465_01 to c465_09 and leak465_01 to leak465_13, 22 programs: 756 (734 + 22). CAIMAN_DIFF_C_ONLY=465 covered 22 and equal in the five modes (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 454 adds c454_* (16: the qualified sealed-trait arm and `is` on a counted and a `unique dyn`, with their unqualified twins, and two ordinary-enum programs beside them; B-870): 750 (734 + 16). CAIMAN_DIFF_C_ONLY=c454 covered 16, all equal, 0 diverging, in the five modes; the whole diff_c prints the true count in the gate.
/// Lane 451 (B-931, B-932) adds c451_01 to c451_07 and c451_L1 to c451_L4 (the late `var o = None;` payload and the late channel `try_recv`
/// with their annotated loop controls and the blocking `recv` control), 11 programs: 745 (734 + 11).
/// Lane 455 (B-898) adds c455_* (13: the F1 program and the twelve shapes of a lane 120 node held in a unique dyn) and leak455_* (24: the twelve loops and their controls), 37 programs: 785 (748 + 37). CAIMAN_DIFF_C_ONLY=c455 covered 13 and leak455 covered 24 (0 diverging, 0 skipped); the whole diff_c prints the true count in the gate.
/// Train T44: on T43's 748, lane 465 adds 22 (c465_* 9, leak465_* 13), lane 454 adds 16 (c454_*), lane 451 adds 11 (c451_*) and lane 455 adds 37 (c455_* 13, leak455_* 24): 834 (748 + 22 + 16 + 11 + 37), plus lane 472's 1. The lane floors above were each computed on a base of 734 or 748 and do not add; each lane's own subset was covered and equal with CAIMAN_DIFF_C_ONLY. Lane 472's one accepted twin (lend472_*) is covered too (CAIMAN_DIFF_C_ONLY=lend472: covered and equal 1, 0 diverging), so 835 (834 + 1). The whole diff_c prints the true count in the gate and the arithmetic is a floor.
/// Lane 458 (B-1124, B-1128, B-1129, B-1052, B-1045) adds the ten accepted twins ux458_*.cm: 845 (835 + 10). CAIMAN_DIFF_C_ONLY=ux458 covered 10, all equal, 0 diverging, 0 skipped, in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Train T45: on T44's 835, lane 473 adds reg473_region_in_scope and reg473_region_names_the_outer_arena (2 twins, `CAIMAN_DIFF_C_ONLY=reg473`: covered and equal 2, 0 diverging): 837.
/// Lane 485 (B-1601, 465a FINDING 2) adds c485_01 to c485_13 and leak485_01 to leak485_15, 28 programs: 865 (837 + 28). Each subset was run with CAIMAN_DIFF_C_ONLY (c485 and leak485, with c465 and leak465 beside them); the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 471 (B-1690, B-1601) adds c471_01 to c471_18 and leak471_01 to leak471_14 and leak471_20 to leak471_27, 40 programs: 875 (835 + 40). CAIMAN_DIFF_C_ONLY=c471 and =leak471 covered and equal (0 diverging, 0 skipped) in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 471 fix round (validator NOTES 1 and 2) adds c471_19 to c471_23 and leak471_15 to leak471_18, leak471_28 and leak471_29, 11 programs: 886 (875 + 11). CAIMAN_DIFF_C_ONLY=c471 and =leak471 covered and equal in the five modes; the whole diff_c prints the true count in the train gate and the arithmetic is a floor.
/// Lane 490 (lane 471 FINDING 3) adds c490_01 to c490_09, 9 programs: 895 (886 + 9). CAIMAN_DIFF_C_ONLY=c490 covered 9 and equal (0 diverging, 0 skipped) in every mode; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T47: on T46's 865, lane 471 adds 51 programs (c471_* 23, leak471_* 28; 40 + 11 above, on its own base of 835), lane 490 adds 9 (c490_*) and lane 458 adds 10 (ux458_*): 935 (865 + 51 + 9 + 10). The lane floors above were each computed on an older base and do not add. The whole diff_c prints the true count in the gate and the arithmetic is a floor.
/// Lane 498 (B-1700) adds c498_01 to c498_11, 11 programs: 946 (935 + 11). CAIMAN_DIFF_C_ONLY=c498 covered 11, all equal to the interpreter, 0 diverging, in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 486 (B-1749, 471a FINDINGS 2 and 3) adds c486_01 to c486_35 and leak486_01 to leak486_13, leak486_20 and leak486_21, 50 programs: 985 (935 + 50). CAIMAN_DIFF_C_ONLY=c486 covered 35 and =leak486 covered 15, equal in the five modes (0 diverging, 0 skipped), with c318, c471 and leak471 run beside them; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 502 (486v FINDING 1) adds c502_01 to c502_06, 6 programs: 991 (985 + 6). CAIMAN_DIFF_C_ONLY=c502 covered 6 and equal (0 diverging, 0 skipped, 0 unsupported); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 497 (B-1699) adds c497_01 to c497_11, 11 programs: 946 (935 + 11). CAIMAN_DIFF_C_ONLY=c497 covered 11 and equal (0 diverging) in every mode; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T49: lane 486 adds 50 programs, lane 502 adds 6 and lane 497 adds 11 on BASE 935 (the T47 floor): 1002 (935 + 50 + 6 + 11); the lane floors above were each computed on an older base and do not add. The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 500 (B-1688) adds c500_01 to c500_06 (an `IndexAssign` whose index or value holds a nested `is`, an or-pattern `match`, a field-path target, a block with a `let`, and a `test` block): 941 (935 + 6). CAIMAN_DIFF_C_ONLY=c500 covered 6 and equal (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T49 (update): lane 500 adds c500_01 to c500_06, 6 programs: 1008 (1002 + 6). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Train T50 (main merged into the train): lane 498 adds c498_01 to c498_11, 11 programs, on T49's 1008: 1019 (1008 + 11). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 494 (lane 490a FINDING 1) adds c494_01 to c494_12 and leak494_01 to leak494_07 and leak494_21 to leak494_27, 26 programs: 1034 (1008 + 26). CAIMAN_DIFF_C_ONLY=c494 covered 12 and =leak494 covered 14, equal in the five modes (0 diverging, 0 skipped), with c471, leak471 and c490 run beside them; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T50 (update): lane 494 adds c494_01 to c494_12 and leak494_01 to leak494_07 and leak494_21 to leak494_27, 26 programs, on 1019 (T49's 1008 + lane 498's 11): 1045 (1019 + 26). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Train T50 (measured on the merged train, `cargo test --release --test diff_c`, 11 passed, 8,748 s): 1,251 programs, 1,250 covered and equal in the four checked modes (1 skipped, 0 diverging) and 1,204 covered in the unchecked mode (47 skipped on purpose), against the arithmetic 1045. The unchecked mode's floor is COVERED_MIN - 25 (lane 062), so the highest value that holds in every mode is 1229; the floor is set to 1225 (checked 1250, unchecked 1204 against 1200) rather than to the checked count, which would fail the unchecked mode.
/// Lane 507 (B-1474, B-1475) adds c507_01 to c507_05, 5 programs: 940 (935 + 5). CAIMAN_DIFF_C_ONLY=c507 covered 5 and equal (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 524 (B-1755, B-1548) adds c451_08, c451_09, c451_10, c451_L5 and c451_L6 (the late channel read None after Some) and leak445_h_res_err_bytes, leak445_h_res_unmatched and their two controls (a `Result` freed by tag), 9 programs: 944 (935 + 9). CAIMAN_DIFF_C_ONLY=c451 and =leak445 covered them, all equal, 0 diverging; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T51 (lanes 507 and 524 on T49's 1008): lane 507 adds c507_01 to c507_05 (5 programs, `CAIMAN_DIFF_C_ONLY=c507` covered 5 and equal) and lane 524 adds c451_08, c451_09, c451_10, c451_L5, c451_L6 and the four leak445_h_res programs (9, `=c451` covered 16 and `=leak445_h_res` 8, equal): 1022 (1008 + 5 + 9); the lane floors above were each computed on an older base and do not add. The whole diff_c prints the true count in the gate and the floor is arithmetic unless the train section says it was measured.
/// Train T51 (main merged into the train): lanes 507 and 524 add 14 programs (c507_01 to c507_05; c451_08, c451_09, c451_10, c451_L5, c451_L6 and the four leak445_h_res programs) on train T50's measured floor 1225: 1239 (1225 + 14). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 537 (B-1292, F2) adds c537_01 to c537_07 and c537_s1 to c537_s5 (12) and leak537_01 to leak537_18, leak537_20 and leak537_c_* (31), 43 programs: 978 (935 + 43). CAIMAN_DIFF_C_ONLY=c537 covered 12 and =leak537 covered 31, all equal (0 diverging, 0 skipped, 0 unsupported); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 528 (B-473) adds leak528_01 to leak528_07 and c528_01 to c528_13, 20 programs, 17 of them covered in the default modes (the other three do not run to completion in the diff: `CAIMAN_DIFF_C_ONLY=leak528` covered 7, `=c528` covered 10 and skipped 3, 0 diverging in the five modes): 952 (935 + 17). The whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T52: on BASE 1008 (T49), lane 537 adds 43 programs (c537_* 12, leak537_* 31) and lane 528 adds 17 (c528_* 10 of its 13, leak528_* 7; three c528 programs do not run to completion in the diff): 1068 (1008 + 43 + 17). Each subset was run on the merged train with CAIMAN_DIFF_C_ONLY (c537 12, leak537 31, c528 10 with 3 skipped, leak528 7: covered and equal, 0 diverging); the lane floors above were computed on older bases and do not add. The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Train T52 (main merged into the train): lane 537 adds 43 programs (c537_* 12, leak537_* 31) and lane 528 adds 17 (c528_* 10 of its 13, leak528_* 7) on train T51's 1239: 1299 (1239 + 43 + 17). Each subset was run on the merged train with CAIMAN_DIFF_C_ONLY (counts in the T52 section of docs/plans/MERGE_TRAINS.md). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 510 (B-1346, B-1347, B-1350) adds c510_01 to c510_17 and leak510_01 to leak510_07, leak510_20 to leak510_26, 31 programs: 1039 (1008 + 31). CAIMAN_DIFF_C_ONLY=c510 covered 17 and leak510 covered 14 (0 diverging, 0 skipped, five modes); c318 10, c486 35, tw318 2, leak318 4 and leak486 15 stay covered and equal. The whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 493 (471a FINDING 4, 471 FINDING 2) adds c493_01 to c493_17, c493_20 to c493_27 and leak493_01 to leak493_17, leak493_20 to leak493_28 (c493 25 and leak493 27), 52 programs: 1060 (1008 + 52). CAIMAN_DIFF_C_ONLY=c493 covered 25 and =leak493 covered 27, with c471 (23) and c486 (35) beside them, all equal in the five modes (0 diverging, 0 skipped, 0 unsupported); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T53 (main merged into the train): lane 510 adds 31 programs (c510_* 17, leak510_* 14) and lane 493 adds 52 (c493_* 25, leak493_* 27) on train T52's 1299: 1382 (1299 + 31 + 52). Each subset was run on the merged train with CAIMAN_DIFF_C_ONLY (counts in the T53 section of docs/plans/MERGE_TRAINS.md). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 508 (B-1683, B-1551) adds c508_01 to c508_08 and leak508_00 to leak508_11 (with their controls and pins), 30 programs (on BASE 1225, the T50 floor): 1255 (1225 + 30). CAIMAN_DIFF_C_ONLY=c508 covered 8 and =leak508 covered 22, equal in the five modes (0 diverging, 0 skipped), with c444 (9) and c486 (35) beside them; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T54 (main merged into the train): lane 508 adds its 30 programs (c508_* 8, leak508_* 22) on train T52's 1299 (main after T49 to T52): 1329 (1299 + 30). Arithmetic: the whole diff_c was not run here (CAIMAN_DIFF_C_ONLY=c508 covered 8 and =leak508 22, equal in every mode, see the T54 section of docs/plans/MERGE_TRAINS.md); the gate prints the true count and the floor is a floor.
/// Train T53 (main merged into the train a second time): main holds train T54, so the floor is main's 1329 plus T53's 83 (lane 510's 31 and lane 493's 52): 1412 (1329 + 83). Arithmetic: the whole diff_c was not run here (CAIMAN_DIFF_C_ONLY=c510 and =c493 were run on the merged train, see the T53 section of docs/plans/MERGE_TRAINS.md).
/// Lane 522 (B-1209) adds cancel522_a01 to a08, c01, c02, c08 and p1 to p3, 14 programs: 1313 (1299 + 14). CAIMAN_DIFF_C_ONLY=cancel522 covered 14 and equal (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 541 (B-1004) adds c541_f01 to c541_f24 (the 24 shapes of the deadline sweep that differed, one program each, at a deadline inside the old window), c541_x03, c541_x05 and c541_x07 (27) and leak541_nloop_d75 and leak541_nloop_d1000 (2), 29 programs: 1328 (1299 + 29). CAIMAN_DIFF_C_ONLY=c541 covered 27 and =leak541 covered 2, all equal (0 diverging); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 540 (B-1528) adds rec540_* (18: r01 to r09 with their controls) and c540_* (17: value twins, controls, pins and the late-typed var parameter twins), 35 programs: 1364 (1329 + 35). CAIMAN_DIFF_C_ONLY=rec540 and =c540 are in the lane handoff; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 492 (B-473 first slice) adds c492_01 to c492_14, c492_16 to c492_19, c492_pin_01 to c492_pin_07 (25) and leak492_01 to leak492_10 and the seven twins leak492_t01, t02, t04, t05, t07, t08, t09 (17), 42 programs: 1341 (1299 + 42). CAIMAN_DIFF_C_ONLY=c492 covered 25 and =leak492 covered 17, all equal to the interpreter, 0 diverging, 0 skipped, in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T58: on main's 1412 (T49 to T54, set by T53) lanes 522 (cancel522_* 14), 541 (c541_* 27, leak541_* 2), 540 (rec540_* 18, c540_* 17) and 492 (c492_* 25, leak492_* 17) add 120 programs (`git diff --name-only --diff-filter=A` over prototype/tests/programs, counted by prefix): 1532 (1412 + 14 + 29 + 35 + 42). Each subset was run on the merged train with CAIMAN_DIFF_C_ONLY (cancel522 14, c541 27, leak541 2, c540 35 which also matches rec540, c492 25, leak492 17; all covered and equal, 0 diverging, 11 passed per run). Arithmetic: the whole diff_c was not run here, the gate prints the true count.
/// Lane 495 (lane 471 FINDING 7) adds c495_01 to c495_10 and leak495_01 to leak495_15 (with the pins) and leak495_20 to leak495_27, c495_11, the validator fix round's c495_30 to c495_33 and leak495_16 to leak495_19, leak495_29 to leak495_35, 50 programs: 1275 (1225 + 50 on its own base; on T51's 1239 it adds up to 1289, see the T56 line below). CAIMAN_DIFF_C_ONLY=c495 covers 15 and =leak495 35, equal in the five modes (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T56 (main merged into the train, T51 included): lane 495 adds c495_01 to c495_10, c495_11, c495_30 to c495_33 (15 `c495` programs) and leak495_01 to leak495_35 (35 `leak495` programs), 50 programs, on T51's 1239: 1289 (1239 + 50). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 515 (lane 504 FINDING 1) adds c515_d01 to c515_d10 (nine programs; d05 is a refusal) with c515_pin_* (3), and leak515_01 to leak515_06 (the loop forms and their controls), 18 programs: 1243 (1225 + 18 on its own base; on 1289 it adds up to 1307, see the T56 line below). CAIMAN_DIFF_C_ONLY=c515 covered 12 and =leak515 covered 6, equal in the modes the subset runs (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T56 (lane 515 merged after lane 495 on T51's 1239): lane 515 adds c515_d01 to c515_d10 (d05 is a refusal), c515_pin_* (3) and leak515_01 to leak515_06, 18 programs, on 1289 (1239 + lane 495's 50): 1307 (1289 + 18). The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Lane 516 (505x FINDING 1) adds c516_01 to c516_04 (4) and leak516_01 to leak516_12 with their controls and leak516_20 to leak516_22 with their controls (29), 33 programs: 1272 (1239 + 33). CAIMAN_DIFF_C_ONLY=c516 covered 4 and =leak516 covered 29, all equal to the interpreter, 0 diverging, 0 skipped, in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 509 (B-1684, B-1685) adds c509_01 to c509_12 and leak509_01 to leak509_10 and leak509_12 to leak509_17, 28 programs (an `Option` of a record that holds a node and a buffer, a node that holds one, and a recursive record with a `Result` field): 1267 (1239 + 28). CAIMAN_DIFF_C_ONLY=c509 covered 12 and =leak509 covered 16, equal in the five modes (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 511 (B-1611, B-1612) adds c511_01 to c511_05 (vec_len and join forms that all three engines run) and leak511_01 to leak511_08, leak511_20 to leak511_24, leak511_30 to leak511_34 and leak511_41 to leak511_45 (the index reads), 28 programs, on 1239 (train T51's floor): 1267 (1239 + 28). CAIMAN_DIFF_C_ONLY=c511 covered 5 and =leak511 covered 23, equal (0 diverging, 0 skipped), with c452 and c486 run beside them (0 diverging); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T57 (lanes 516, 509 and 511 on main 84f0bc6a, which holds T52's floor 1299): lane 516 adds c516_01 to c516_04 and leak516_* (33), lane 509 adds c509_01 to c509_12 and leak509_* (28) and lane 511 adds c511_01 to c511_05 and leak511_* (28), 89 programs (`ls prototype/tests/programs | grep -c '^c516_\|^leak516_\|^c509_\|^leak509_\|^c511_\|^leak511_'`): 1388 (1299 + 89). Each subset was run on the merged train with CAIMAN_DIFF_C_ONLY (c516 4, leak516 29, c509 12, leak509 16, c511 5, leak511 23: covered and equal to the interpreter, 0 diverging, 0 skipped); the lane floors above were computed on older bases (1272, 1267, 1267) and do not add. The whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Train T56 (main T55 and train T57 merged into the train): lanes 495 and 515 add 68 programs (c495 15, leak495 35, c515 12, leak515 6) and train T57's lanes 516, 509 and 511 add 89 (c516 4, leak516 29, c509 12, leak509 16, c511 5, leak511 23) on main's 1412: 1569 (1412 + 68 + 89). Arithmetic: `ls prototype/tests/programs | grep -c '^c495_\|^leak495_\|^c515_\|^leak515_'` is 68 and `grep -c '^c516_\|^leak516_\|^c509_\|^leak509_\|^c511_\|^leak511_'` is 89; the whole diff_c prints the true count in the gate and the floor is arithmetic.
/// Train T58 main merge (main aeefa3a6, which holds T55, T56 and T57, merged into the train): COVERED_MIN is main's 1569 plus the 120 programs lanes 522, 541, 540 and 492 add (cancel522 14, c541 27, leak541 2, rec540 18, c540 17, c492 25, leak492 17): 1689 (1569 + 120). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 543 (a whole binder of a match on a `borrow` value is a retained copy in the MIR; Shape R lifted) adds c543_01 to c543_24 (24) and leak543_00, leak543_01 (2). CAIMAN_DIFF_C_ONLY=c543 covered 24 and leak543 covered 2, all equal in the five modes, 0 diverging (release, gcc, 2026-11-18); the whole diff_c prints the true count in the gate.
/// Lane 518 (B-1353, lane 319v FINDING 2) adds c518_k01 to c518_k11, c518_k13 and c518_k14, 13 programs (a view argument's root pins: the bare name, a field path, a block, `if`, own copy, loops). CAIMAN_DIFF_C_ONLY=c518 covered 13 and equal (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T61 main merge (main fc447940, source equal to ffecb056, which holds T59): COVERED_MIN is main's 1702 (1689 + lane 518's 13 programs) plus lane 543's 26 programs (`ls prototype/tests/programs | grep -c '^c543_'` is 24, `grep -c '^leak543_'` is 2): 1728 (1702 + 26). Arithmetic.
/// Lane 532 (B-893) adds c532_01 to c532_06 and leak532_01 to leak532_05, 11 programs, and takes the B-893 warning exception away (every program builds with the same flags): 1580 (1569 + 11). CAIMAN_DIFF_C_ONLY=532 covers the 11 and =318 the lane 318 programs, all equal in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T60b (lane 532 on main 6691a4de, whose floor is T59's 1702): COVERED_MIN is main's 1702 plus the 11 programs lane 532 adds (`ls prototype/tests/programs | grep -c '^c532_\|^leak532_'` is 11): 1713 (1702 + 11). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 533 (B-1026): the lane adds 30 programs (`ls prototype/tests/programs | grep -c '^c533_\|^leak533_'` is 30: c533 26, leak533 4). Train T62 (lane 533 on main ffecb056, which holds T59's 1702): COVERED_MIN is main's 1702 plus the 30: 1732 (1702 + 30). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 545 (lane 518 goal writer FINDING 2) adds c545_* (10: the F2 pins k01, h01, h02, channel, spawn, record, unique, Cell and tail call, and the program of every F1 form) and leak545_* (24: the loops l01 to l09 with their controls), 34 programs: 1736 (1702 + 34). CAIMAN_DIFF_C_ONLY=c545 covered 10 and leak545 covered 24, all equal (0 diverging, 0 skipped, 0 unsupported); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Train T63 interaction fix (117.545, the T63 review's F1) adds c545_late_* (2: the review's m01 and m02) and leak545_late_* (8: the reader, print, `Result` and `match` loops, and the keeper and pure-statement pins with their controls), 10 programs: 1746 (1736 + 10). CAIMAN_DIFF_C_ONLY=c545 covered 12 and leak545 covered 32, all equal in the five modes (0 diverging, 0 skipped, 0 unsupported); the whole diff_c prints the true count in the train gate and the arithmetic is a floor.
/// Lane 565 (B-1969, lane 518 FINDING 2) adds c565_p01 to c565_p03, 3 programs (the pins of a view as the first argument of `slice`: a later argument that reads the root, a view of another root, a bare name): 1705 (1702 + 3). CAIMAN_DIFF_C_ONLY=c565 covered 3 and equal (0 diverging, 0 skipped) in the five modes; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Stacked train T66 (BASE main 68ae64fa, whose floor is T61's 1728): COVERED_MIN is 1728 plus the programs each train adds to prototype/tests/programs (`git diff --name-only --diff-filter=A 68ae64fa <train head> -- prototype/tests/programs`): T60b 11 (c532 6, leak532 5), T62 30 (c533 26, leak533 4), T63 44 (c545 12, leak545 32: lane 545's 34 and the interaction fix's 10) and T64 3 (c565 3), 88 programs (the same count on the merged tree, `git diff --name-only --diff-filter=A 68ae64fa HEAD -- prototype/tests/programs | wc -l`): 1816 (1728 + 88). Each train's own arithmetic holds on its base (T60b 1702 + 11, T62 1702 + 30, T63 1702 + 44, T64 1702 + 3). Lanes 577, 358 and 581 add none to tests/programs; lane 581's six recipe programs are in examples/recipes, and `programs_in(examples)` reads only the top of examples/, so diff_c does not cover them (nothing added). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 576 (B-1848, B-1856, B-1888; ruling 118.38) adds tmp576_* (the 33 programs of its C1, their 7 hand-named controls and the six cell programs of train T65 fix round 2), 46 programs. CAIMAN_DIFF_C_ONLY=tmp576 covered 46 and equal in four modes and 45 in the unchecked mode (1 skipped there, 0 diverging, 0 unsupported; release, gcc, 2026-11-22); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 585 (B-1908) adds c585_01 to c585_18 and leak585_01 to leak585_09 with leak585_ctl, 28 programs: 1844 (1816 + 28). CAIMAN_DIFF_C_ONLY=c585 covered 21 (the 18 c585 programs and the three leak585 loops whose names contain c585) and =leak585 covered 10, all equal (0 diverging, 0 skipped, 0 unsupported) in the five modes, so all 28 are covered; the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Train T65 re-assembly (rulings 118.47 and 118.49; BASE main 31bd751d, whose floor is T66's 1816): COVERED_MIN is 1816 plus the `.cm` programs the members add to prototype/tests/programs (`git diff --name-only --diff-filter=A main HEAD -- prototype/tests/programs | grep -c '\.cm$'` is 74): lane 576's tmp576_* 46 (the six `__`-named controls renamed to `hand_t1` and `hand_t2` still count) and lane 585's c585_* 18 and leak585_* 10; lanes 578 and 584 add none (584's recipe programs are in examples/recipes, which `programs_in(examples)` does not read): 1890 (1816 + 74). CAIMAN_DIFF_C_ONLY=tmp576 covered 46, =c585 21 and =leak585 10 (all equal in the checked modes, 0 diverging). Arithmetic; the whole diff_c prints the true count in the gate.
/// Ruling 118.51: tmp576_f1_04 is `.cm.in` (outside the walk), so the T65 floor is 1889 (1890 - 1). Arithmetic.
/// Lane 564 (B-1944): the lane adds 7 programs (`ls prototype/tests/programs | grep -c '^c564_'` is 7: c564_01_print_form, c564_02_match_form, c564_03_loop_form and the pins c564_p1_typed, c564_p2_result, c564_p3_option_int, c564_p4_option_tag; `CAIMAN_DIFF_C_ONLY=c564` covers 7): COVERED_MIN is the stacked train T66's 1816 plus the 7: 1823 (1816 + 7). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 579 (B-2003) adds c579_01 to c579_16, c579_p1, c579_p2 and c579_c1, 19 programs (a statement that drops a record field read through a node: BK1 as written, the named twins, the F4 siblings, the pins and the control; `ls prototype/tests/programs | grep -c '^c579_'` is 19): 1835 (1816 + 19). CAIMAN_DIFF_C_ONLY=c579 covered 19 and equal in the five modes (0 diverging or failing, 0 skipped). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 582 (B-2020): the lane adds 26 programs (`ls prototype/tests/programs | grep -c '^c582_\|^leak582_'` is 26: c582 19 with its three pins, leak582 7 with its control): COVERED_MIN 1816 + 26 = 1842. `CAIMAN_DIFF_C_ONLY=c582` covered 19 and `=leak582` covered 7, all equal to the interpreter, 0 diverging, 0 skipped, 0 unsupported, in the five modes. Arithmetic; the whole diff_c corpus runs in the train gate.
/// Lane 583 (B-2022, the rest of B-2021) adds c583_p1 to c583_p3 and c583_mix_heap (4: the pins whose C stays the base's and the two-record arena mix) and leak583_* (26: the arena loops a1 to a10, the discarded `own` loops d1 to d4, their two controls and the pins p01 to p10), 30 programs: 1846 (1816 + 30). CAIMAN_DIFF_C_ONLY=c583 covered 4 and leak583 covered 26, all equal in the five modes (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Train T67 (lanes 564, 579, 582 and 583 on main 45fbd00b, whose floor is T65's 1889): COVERED_MIN is 1889 plus the `.cm` programs the members add to prototype/tests/programs (`git diff --name-only --diff-filter=A 45fbd00ba HEAD -- prototype/tests/programs | grep -c '\.cm$'` is 82): lane 564's c564_* 7, lane 579's c579_* 19, lane 582's c582_* 19 and leak582_* 7 and lane 583's c583_* 4 and leak583_* 26. CAIMAN_DIFF_C_ONLY=c564, c579, c582, leak582, c583 and leak583 covered 7, 19, 19, 7, 4 and 26 (82), each equal in the five modes (0 diverging, 0 skipped, 0 unsupported): 1971 (1889 + 82). Arithmetic; the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 591 (B-2076) adds c591_* (31: c591_01 to c591_26 and the pins c591_p1 to c591_p5; `ls prototype/tests/programs | grep -c '^c591_'` is 31): 1920 (1889 + 31). CAIMAN_DIFF_C_ONLY=c591 covered 31 and equal in each of the five modes (0 diverging, 0 skipped); the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Train T68 (lanes 586, 590 and 591 on main cd6b86e9a, whose floor is T67's 1971): COVERED_MIN is 1971 plus the `.cm` programs the members add to prototype/tests/programs (`git diff --name-only --diff-filter=A cd6b86e9a HEAD -- prototype/tests/programs | grep -c '\.cm$'` is 31): lane 591's c591_* 31 (lane 586 adds no `.cm`; lane 590's 66 programs are in prototype/tests/unwind_590, outside the walk): 2002 (1971 + 31). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 587 (B-1928; ruling 118.38) adds tmp587_* (the 11 programs of its C1 and C2, their four controls ctl, ctl_01, ctl_08 and ctl_09), 15 programs (`ls prototype/tests/programs | grep -c '^tmp587_'` is 15): 1904 (1889 + 15). CAIMAN_DIFF_C_ONLY=tmp587 covered 15 and equal in the five modes (0 diverging, 0 skipped, 0 unsupported), and =tmp576 covered 45 (44 in the unchecked mode, 1 skipped there, as before), 0 diverging; the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 587 fix round 1 (587b, ruling 118.57) adds tmp587_12 to tmp587_14 (587x V2's p07_combined, p07_base_class and q06: an operand that reads a name a later temporary moves, beside lane 576's `r?.buf`), 3 programs (`ls prototype/tests/programs | grep -c '^tmp587_'` is 18): 1907 (1904 + 3). CAIMAN_DIFF_C_ONLY=tmp587 and =tmp576 were run in the five modes (counts in lanes/done/587-HANDOFF.md); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 592 (B-1928, ruling 118.59) adds tmp592_01 to tmp592_11 (the pins of lanes/queue/592-data: an inert operand that reads a name a bound operand or a temporary hoisted above it moves), all tracked `.cm`, 11 programs (`ls prototype/tests/programs | grep -c '^tmp592_'` is 11): 1918 (1907 + 11). CAIMAN_DIFF_C_ONLY=tmp592, =tmp587 and =tmp576 were run in the five modes (counts in lanes/done/592-HANDOFF.md); the whole diff_c prints the true count in the train gate (DECISIONS 117.7) and the arithmetic is a floor.
/// Lane 588 (B-2081): the lane adds 15 programs (`ls prototype/tests/programs | grep -c '^c588_'` is 15: c588_01 to c588_10, the pins c588_p1 to c588_p4 and the control c588_c1; `CAIMAN_DIFF_C_ONLY=c588` covered 15, each equal in the five modes, 0 diverging, 0 skipped, 0 unsupported): COVERED_MIN is train T67's 1971 plus the 15: 1986 (1971 + 15). Arithmetic; the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Lane 589 (B-2080, 564x-2) adds c589_01 to c589_08, the pins c589_p1 to c589_p4 and the control c589_c1, 13 programs (`ls prototype/tests/programs | grep -c '^c589_'` is 13): 1984 (1971 + 13). CAIMAN_DIFF_C_ONLY=c589 covered 13 and equal to the interpreter in the five modes (0 diverging or failing, 0 skipped). Arithmetic; the whole diff_c prints the true count in the train gate (DECISIONS 117.7).
/// Train T69 (lanes 592 with 587, 588 and 589 on main 52bbe4216, whose floor is T68's 2002): COVERED_MIN is 2002 plus the `.cm` programs the members add to prototype/tests/programs (`git diff --name-only --diff-filter=A 52bbe4216 HEAD -- prototype/tests/programs | grep -c '\.cm$'` is 57): lane 587's tmp587_* 18 (15 + 3 of fix round 587b), lane 592's tmp592_* 11, lane 588's c588_* 15 and lane 589's c589_* 13: 2059 (2002 + 57). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 883 (B-2101, B-1977): the lane adds 11 programs (`ls tests/programs | grep -c '^c883_'` is 11: c883_01 to c883_06 and the controls c883_c1 to c883_c5; `CAIMAN_DIFF_C_ONLY=c883` covers 11): COVERED_MIN 2059 + 11 = 2070. Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 884 (B-2104, B-1820): the lane adds 16 programs (`ls tests/programs | grep -c '^c884_'` is 16: c884_01 to c884_11 and the controls c884_c1 to c884_c5; `CAIMAN_DIFF_C_ONLY=c884` covers 16): COVERED_MIN is 2070 plus the 16: 2086 (2070 + 16). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 884 (review fix, B1): three more programs, c884_12 to c884_14 (a `r?.buf` arm beside a lent arm; `ls tests/programs | grep -c '^c884_'` is 19): 2086 + 3 = 2089. Arithmetic.
/// Lane 885 (B-1884, B-1859): the lane adds 14 programs (`ls tests/programs | grep -c '^c885_'` is 14: c885_01 to c885_06 and c885_10 to c885_14, and the controls c885_c1 to c885_c3): 2089 + 14 = 2103. Arithmetic.
/// Lane 886 (B-1974, B-1929, B-2046, B-1554): the lane adds 21 programs (`ls tests/programs | grep -c '^c886_'` is 21: c886_01 to c886_10, c886_20 to c886_26 and the controls c886_c1 to c886_c4): 2103 + 21 = 2124. Arithmetic.
/// Lane 887 (B-1915, B-1550): the lane adds 24 programs (`ls tests/programs | grep -c '^c887_'` is 24: c887_01 to c887_20 and the controls c887_c1 to c887_c4); the three e0118_887 refusals are refused by the front end and skipped. 2124 + 24 = 2148. Arithmetic.
/// Lane 901 (B-1816, B-1890, B-1919, B-1920): the lane adds 17 programs (`ls prototype/tests/programs | grep -c '^c901_'` is 17: c901_01 to c901_13 and the controls c901_c1 to c901_c4): 2148 + 17 = 2165. Arithmetic.
/// Lane 902 (B-2002, B-2064, B-2066): the lane adds 19 programs (`ls prototype/tests/programs | grep -c '^c902_'` is 19: c902_01 to c902_13 and the controls c902_c1 to c902_c6): 2165 + 19 = 2184. Arithmetic.
/// Lane 903 (B-2082, B-2077, B-2078, B-2092, B-2062): the lane adds 20 programs (`ls prototype/tests/programs | grep -c '^c903_'` is 20: c903_01 to c903_14 and the controls c903_c1 to c903_c6): 2184 + 20 = 2204. Arithmetic.
/// Lane 904 (B-1932, B-1934): the lane adds 19 programs (`ls prototype/tests/programs | grep -c '^c904_'` is 19: c904_01 to c904_12 and the controls c904_c1 to c904_c7): 2204 + 19 = 2223. Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 905 (B-2022, B-2011, B-1901; B-2010 closed flat): the lane adds 15 programs (`ls prototype/tests/programs | grep -c '^c905_'` is 15: c905_01 to c905_10 and the controls c905_c1 to c905_c5; `CAIMAN_DIFF_C_ONLY=c905` covers 15): COVERED_MIN is 2223 plus the 15: 2238 (2223 + 15). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 923 (B-2277, B-2284, B-1854, B-2283, B-1973): the lane adds 61 programs (`ls prototype/tests/programs | grep -c '^c911_'` is 61: c911_01 to c911_50 and the controls c911_c01 to c911_c11): COVERED_MIN is 2238 plus the 61: 2299 (2238 + 61). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 924 (B-2247): the lane adds nine sound pins of the lane 903 probes, c903_v00 (control) to c903_v08 (`ls prototype/tests/programs | grep -c '^c903_v'` is 9); the eighteen e_a2b2_* programs are refused by the checker and skipped. COVERED_MIN is 2299 + 9 = 2308. CAIMAN_DIFF_C_ONLY=c903_v covers 9 and equal (0 diverging). Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 925 (B-2158, B-2286, B-2285, B-2287, B-2246, B-2265) adds c913_01 to c913_20, the controls c913_c1 to c913_c4 and the pins c903_h01, h02, h03, h07 and c903_hc1_ctl, 29 programs (`ls prototype/tests/programs | grep -c '^c913_\|^c903_h0\|^c903_hc1_ctl'` is 29): 2308 + 29 = 2337. Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 926 (B-2278, B-2280, B-2279 a and b) adds c914_01 to c914_13 and the controls c914_c1 and c914_c2, 15 programs (`ls prototype/tests/programs | grep -c '^c914_'` is 15): 2337 + 15 = 2352. Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 927 (B-2209, B-2214, B-2212, B-2208, B-2215, B-2213) adds c915_01 to c915_15 and the controls c915_c1 to c915_c5, 20 programs (`ls prototype/tests/programs | grep -c '^c915_'` is 20): 2352 + 20 = 2372. Arithmetic; the whole diff_c prints the true count in the gate.
/// Lane 928 (B-2269, B-2270, B-2205, B-2206, B-2272) adds c916_01 to c916_16 and the controls c916_c1 to c916_c7, 23 programs (`ls prototype/tests/programs | grep -c '^c916_'` is 23): 2372 + 23 = 2395 (2372 is lane 927's documented floor; the constant on head still reads 2352). Arithmetic; the whole diff_c prints the true count in the gate./// Lane 931 (B-2248): adds c917_01 to c917_04 (the four N1 shapes of merge review finding N1) and the controls c917_c1 to c917_c4, 8 programs (`ls prototype/tests/programs | grep -c '^c917_'` is 8): 2395 + 8 = 2403. `CAIMAN_DIFF_C_ONLY=c917` covers them (equal in the checked modes). Arithmetic; the whole diff_c prints the true count in the gate.
/// B-2105 (lane 588x FINDING 3, probe q13): adds `c588_11_vec_field_tail.cm` (`discard { m.v }; m.v[0]`), 1 program (`ls prototype/tests/programs | grep -c '^c588_'` is 16): 2403 + 1 = 2404.
const COVERED_MIN: usize = 2404;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.cm` file in a directory, sorted by name.
fn programs_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .expect("program directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |x| x == "cm"))
        .collect();
    v.sort();
    v
}

/// The outcome of one program.
#[derive(Debug)]
enum Outcome {
    /// Not run to completion (front-end rejection, or an interpreter error with no trace): not compared.
    Skipped,
    /// The backend has no lowering for a feature of the program, with its message.
    Unsupported(String),
    /// Compared and equal.
    Same,
    /// Lane 577: ended equal in an earlier unit with the same key and tree (the ledger, D3); not rebuilt.
    Carried,
    /// Compared and different, or the C side failed to compile or sanitize.
    Failed(String),
}

/// True when the file system of `dir` treats `a` and `A` as one file (APFS and HFS+ by default on macOS).
fn host_fs_is_case_insensitive(dir: &Path) -> bool {
    let lower = dir.join("caiman_case_probe_x");
    if std::fs::write(&lower, b"").is_err() {
        return false;
    }
    let upper = dir.join("CAIMAN_CASE_PROBE_X").exists();
    let _ = std::fs::remove_file(&lower);
    upper
}

/// Programs that name two files differing only in case (b and B): skipped on a case-insensitive host (BACKLOG B-2128).
const CASE_SENSITIVE_PROGRAMS: &[&str] = &["fsd74_1_run_round_trip_100_seeded", "fsd74_4_run_list_format_and_path_conversion"];

fn check(src: &Path, scratch: &Path, emit_flags: &[&str], opt: &str, led: Option<&Ledger>) -> Outcome {
    let name = src.file_stem().expect("file name").to_string_lossy().to_string();
    // The interpreter's file system is case-sensitive; on a case-insensitive host the compiled program sees one file
    // where the interpreter sees two, so this program cannot be compared there. Linux is unaffected (the probe is false).
    if CASE_SENSITIVE_PROGRAMS.contains(&name.as_str()) && host_fs_is_case_insensitive(scratch) {
        eprintln!("{name}: skipped: program needs a case-sensitive file system (b and B are different files)");
        return Outcome::Skipped;
    }
    // The interpreter models Linux's PATH_MAX (4096); macOS's is 1024, so a 4095-byte path fails there (BACKLOG B-2128).
    if cfg!(target_os = "macos") && name == "fsd370_2_run_name_and_path_limits" {
        eprintln!("{name}: skipped: program uses a 4095-byte path; macOS PATH_MAX is 1024");
        return Outcome::Skipped;
    }
    // Lane 358 (B-1187, DECISIONS 117.358 D3): the interpreter is bounded by its own CPU time (FRONT_END_LIMIT_SECS of CPU
    // on any host) and by a stall rule (no CPU used for FRONT_END_LIMIT_SECS times the load factor), not by wall time: on a
    // loaded host a child that is still working only gets less of a CPU (hk_282_run_user_keys needs about 2.5 s of CPU and
    // was stopped at 120 s x 4 of wall time at load 42).
    let interp = match common::output_within_cpu(
        Command::new(BIN).env("CAIMAN_TRACE", "on").arg(src),
        Duration::from_secs(FRONT_END_LIMIT_SECS),
        common::scaled(FRONT_END_LIMIT_SECS),
        &format!("{name}: the interpreter"),
    ) {
        Ok(o) => o,
        Err(m) => return Outcome::Failed(m),
    };
    let trace_started = String::from_utf8_lossy(&interp.stdout).contains("step 1: ");
    let runs = interp.status.success() || (interp.status.code() == Some(1) && trace_started);
    // Lane 062: a program that stops on a check on purpose is not a valid program for the unchecked profile.
    let unchecked = emit_flags.iter().any(|f| f.ends_with("-checks"));
    if !runs || (unchecked && !interp.status.success()) {
        return Outcome::Skipped;
    }

    let c_path = scratch.join(format!("{}.c", name));
    let emit = match common::output_within(
        Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").args(emit_flags).arg(src).arg("-o").arg(&c_path),
        common::scaled(FRONT_END_LIMIT_SECS),
        &format!("{name}: --emit-c"),
    ) {
        Ok(o) => o,
        Err(m) => return Outcome::Failed(m),
    };
    if !emit.status.success() {
        let msg = String::from_utf8_lossy(&emit.stderr).to_string();
        if msg.contains("cgen: unsupported") {
            return Outcome::Unsupported(msg.trim().to_string());
        }
        return Outcome::Failed(format!("{}: --emit-c failed: {}", name, msg.trim()));
    }

    let bin_path = scratch.join(name.clone());
    // Lane 577: the argument list is built once, so the ledger key hashes the arguments gcc gets.
    let pinned_opt = with_fp_pin(opt, include_str!("../../tools/fp_cflags.txt").trim());
    let mut gcc_args: Vec<OsString> = pinned_opt.split_whitespace().map(OsString::from).collect();
    // -DRT_FRAME_POISON (lane 029): frames are not zeroed past their prefix, and this fills the rest with 0xA5, so a
    // local read before it is written changes the output and the corpus catches it.
    gcc_args.extend(["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"].map(OsString::from));
    gcc_args.push(bin_path.clone().into());
    gcc_args.push(c_path.clone().into());
    gcc_args.push("-lm".into());
    let mut gcc = Command::new("gcc");
    gcc.args(&gcc_args);
    // Lane 577 (D3): the unit is carried when an earlier unit of this tree ended equal with the same C text, gcc arguments
    // (without the two paths under the per-process directory) and interpreter output. Only a unit that ends `Same` is recorded.
    let mut key = None;
    if let Some(l) = led {
        match ledger::unit_key(&c_path, &gcc_args, &bin_path, &interp.stdout, interp.status.code()) {
            Ok(k) => {
                if l.carried(&k) {
                    return Outcome::Carried;
                }
                key = Some(k);
            }
            Err(e) => eprintln!("ledger: {name}: {e}; the unit runs and is not recorded"),
        }
    }
    let t0 = Instant::now();
    // B-2033: bound gcc and compiled C execution by CPU time and a load-scaled stall window (as the interpreter child uses),
    // so CPU-starved children on a loaded host do not time out purely from wall-time scaling.
    let cc = match common::output_within_cpu(
        &mut gcc,
        Duration::from_secs(GCC_LIMIT_SECS),
        common::scaled(GCC_LIMIT_SECS),
        &format!("{name}: gcc"),
    ) {
        Ok(o) => o,
        Err(m) => return Outcome::Failed(m),
    };
    if !cc.status.success() {
        return Outcome::Failed(format!("{}: gcc failed: {}", name, String::from_utf8_lossy(&cc.stderr).trim()));
    }

    // The program runs in the scratch directory, so a program that creates a file (growbytes_ok_short_read) leaves it there.
    let mut prog = Command::new(&bin_path);
    prog.env("CAIMAN_TRACE", "on")
        .current_dir(scratch)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STACK_MB", "1024"); // sanitizer frames are 10 to 30 times larger: 1,000,000 levels need more than the default 128 MB (lane 063)
    let run = match common::output_within_cpu(
        &mut prog,
        Duration::from_secs(PROGRAM_LIMIT_SECS),
        common::scaled(PROGRAM_LIMIT_SECS),
        &format!("{name}: the C program"),
    ) {
        Ok(o) => o,
        Err(m) => return Outcome::Failed(m),
    };
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    // Lane 924 (B-2245): Apple's sanitizer aborts on detect_leaks=1 before main; that is a setup failure, not a stdout difference.
    if let Some(msg) = common::sanitizer_setup_error(&stderr) {
        return Outcome::Failed(format!("{}: {}", name, msg));
    }
    if run.stdout != interp.stdout {
        return Outcome::Failed(format!("{}: stdout differs from the interpreter", name));
    }
    if run.status.code() != interp.status.code() {
        return Outcome::Failed(format!(
            "{}: exit status {:?}, interpreter {:?}",
            name,
            run.status.code(),
            interp.status.code()
        ));
    }
    if stderr.contains("runtime error: ") || stderr.contains("AddressSanitizer") || stderr.contains("LeakSanitizer") {
        return Outcome::Failed(format!("{}: sanitizer report: {}", name, stderr.lines().next().unwrap_or("")));
    }
    if let (Some(l), Some(k)) = (led, &key) {
        l.record(k, t0.elapsed().as_secs_f64());
    }
    Outcome::Same
}

#[test]
fn c_backend_matches_the_interpreter() {
    corpus("diff_c", &[], "-O0");
}

/// Lane 021: the same corpus at `-O2` under ASan and UBSan, with `restrict` on `var` parameters (the default) and
/// without it (`--no-restrict`). `-O2` is where a wrong `restrict` can change the code; both must equal the interpreter.
#[test]
fn c_backend_matches_the_interpreter_at_o2_with_restrict() {
    corpus("diff_c_o2_restrict", &[], "-O2");
}

#[test]
fn c_backend_matches_the_interpreter_at_o2_without_restrict() {
    corpus("diff_c_o2_norestrict", &["--no-restrict"], "-O2");
}

/// Lane 062: the unchecked profile (`--no-checks`) gives the same output as the interpreter on every valid corpus
/// program (the programs that run to completion; a program that fails a check on purpose is skipped).
#[test]
fn c_backend_unchecked_matches_the_interpreter_on_valid_programs() {
    corpus("diff_c_unchecked", &["--no-checks"], "-O2");
}

/// Lane 033: the corpus under ASan and UBSan with the default C flags (`CAIMAN_CFLAGS`, else `tools/default_cflags.txt`,
/// the one definition), so a flag such as `-fpeel-loops` cannot change the meaning of a program.
#[test]
fn c_backend_matches_the_interpreter_with_the_default_c_flags() {
    let raw = std::env::var("CAIMAN_CFLAGS").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| include_str!("../../tools/default_cflags.txt").trim().to_string());
    let flags = with_fp_pin(&raw, include_str!("../../tools/fp_cflags.txt").trim());
    corpus("diff_c_default_flags", &[], &flags);
}

fn with_fp_pin(cflags: &str, pin: &str) -> String {
    if cflags.split_whitespace().any(|f| f.starts_with("-ffp-contract=")) {
        cflags.to_string()
    } else {
        format!("{} {}", cflags, pin)
    }
}

/// `opt` is one or more whitespace-separated gcc flags (the optimisation level and any extras).
fn corpus(dir: &str, emit_flags: &[&str], opt: &str) {
    let scratch = common::private_dir(&manifest_dir().join("../scratch").join(dir), "run");

    let mut programs = programs_in(&manifest_dir().join("tests/programs"));
    programs.extend(programs_in(&manifest_dir().join("examples")));
    // Lane 121: `CAIMAN_DIFF_C_ONLY=vec` runs only the programs whose file name contains the text (a fast subset). The
    // covered floor is for the whole corpus, so it is not checked for a subset.
    let only = std::env::var("CAIMAN_DIFF_C_ONLY").ok().filter(|v| !v.trim().is_empty());
    if let Some(text) = &only {
        programs.retain(|p| p.file_stem().map_or(false, |n| n.to_string_lossy().contains(text.as_str())));
    }

    // Lane 577: with CAIMAN_LEDGER_DIR set, a unit that ended equal in this tree is carried and the loop stops starting units
    // at the deadline (D3, D6); without it `led` is None and nothing below changes.
    let led = common::ledger::global("diff_c");
    let mode = led.map(|l| l.mode(dir, programs.len()));
    let mut covered = Vec::new();
    let mut unsupported = Vec::new();
    let mut skipped = 0;
    let mut failed = Vec::new();
    for p in &programs {
        if led.map_or(false, |l| l.past_deadline()) {
            break;
        }
        let outcome = check(p, &scratch, emit_flags, opt, led);
        if let Some(m) = &mode {
            m.unit(match &outcome {
                Outcome::Skipped => UnitEnd::Skipped,
                Outcome::Unsupported(_) => UnitEnd::Unsupported,
                Outcome::Same => UnitEnd::Compiled,
                Outcome::Carried => UnitEnd::Carried,
                Outcome::Failed(_) => UnitEnd::Failed,
            });
        }
        match outcome {
            Outcome::Skipped => skipped += 1,
            Outcome::Unsupported(m) => {
                let name = p.file_stem().unwrap().to_string_lossy().to_string();
                unsupported.push(format!("{}: {}", name, m));
            }
            Outcome::Same | Outcome::Carried => covered.push(p.file_stem().unwrap().to_string_lossy().to_string()),
            Outcome::Failed(m) => failed.push(m),
        }
    }

    eprintln!("c backend differential: {} programs", programs.len());
    eprintln!("  covered and equal to the interpreter: {}", covered.len());
    eprintln!("  unsupported by the backend: {}", unsupported.len());
    for u in &unsupported {
        eprintln!("    {}", u);
    }
    eprintln!("  not run to completion (skipped): {}", skipped);
    eprintln!("  diverging or failing: {}", failed.len());
    for f in &failed {
        eprintln!("    {}", f);
    }
    let counts = mode.as_ref().map(|m| m.finish());
    if let Some(c) = &counts {
        eprintln!("{}", c.line(dir));
    }

    assert!(failed.is_empty(), "the C backend diverges or fails on {} program(s):\n{}", failed.len(), failed.join("\n"));
    // Lane 577 (D6): units left at the deadline fail with a BUDGET line, after the assertion on failures; the covered floor
    // below is checked only when no unit is left, on fresh plus carried units.
    if let Some(c) = &counts {
        assert!(c.left() == 0, "{}", c.budget_line());
    }
    // The unchecked run skips the programs that fail a check on purpose (22 at lane 062), so its floor is lower.
    if only.is_some() {
        return;
    }
    let min = if emit_flags.iter().any(|f| f.ends_with("-checks")) { COVERED_MIN - 25 } else { COVERED_MIN };
    assert!(covered.len() >= min, "covered count dropped to {} (minimum {})", covered.len(), min);
}

/// Compiles a program to C under ASan and UBSan, runs it with CAIMAN_STATS=1, and returns the live-block count the
/// run reports at exit.
fn live_blocks(name: &str, body: &str, scratch: &Path) -> u64 {
    live_blocks_at(name, body, scratch, "-O0")
}

/// `live_blocks` at gcc optimisation level `opt` (B-546 checks -O0 and -O2).
fn live_blocks_at(name: &str, body: &str, scratch: &Path, opt: &str) -> u64 {
    let src = scratch.join(format!("{}.cm", name));
    fs::write(&src, body).expect("write the program");
    let c_path = scratch.join(format!("{}.c", name));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c_path).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin_path = scratch.join(name);
    let cc = Command::new("gcc")
        .args([opt, "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let run = Command::new(&bin_path).current_dir(scratch).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    if let Some(msg) = common::sanitizer_setup_error(&stderr) {
        panic!("{msg}");
    }
    assert!(!stderr.contains("Sanitizer") && !stderr.contains("runtime error:"), "sanitizer report: {}", stderr);
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).expect("a live count").split(' ').next().expect("a number");
    live.parse().expect("live is a number")
}

/// R-REG-1: an arena frees its buffers, and its own block, when the block exits. The live-block count at exit is the
/// same as for the same program with a plain Bytes buffer in place of the arena's.
#[test]
fn arena_blocks_are_freed_at_block_exit() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let with_arena = "pub fn main() {\n    arena a budget 500 {\n        let b = bytes_new_in(a, 10);\n        print(bytes_len(b));\n    }\n    print(\"end\");\n}\n";
    let plain = "pub fn main() {\n    {\n        let b = bytes_new(10);\n        print(bytes_len(b));\n    }\n    print(\"end\");\n}\n";
    let a = live_blocks("arena_live_arena", with_arena, &scratch);
    let p = live_blocks("arena_live_plain", plain, &scratch);
    assert_eq!(a, p, "the arena leaves live blocks behind");
}

/// B-546: a field read of a temporary (a call result) frees the temporary's other owned Bytes fields, so the live-block
/// count does not grow with the rounds. Both programs are the corpus files `field_of_temp_*.cm`, with the round count
/// set on their `let n` line. The named-binding control (`let q = mkq(i)`) keeps 6 live blocks at exit; the reproducer
/// and the move-out variant (a `let` binds a Bytes field of the temporary, which the let frees) must match it at -O0 and
/// -O2, and the count at 10 rounds must equal the count at 1000.
#[test]
fn field_of_temp_frees_the_temporary() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let read_program = |file: &str| fs::read_to_string(manifest_dir().join("tests/programs").join(file)).expect("read the corpus program");
    let rounds = |text: &str, n: u32| {
        assert!(text.contains("let n = 1000;"), "the program has no `let n = 1000;` line to set the round count");
        text.replace("let n = 1000;", &format!("let n = {};", n))
    };
    let leak = read_program("field_of_temp_leak.cm");
    let moved = read_program("field_of_temp_move_out.cm");
    let control = "unique type Q { k: Int, b: Bytes, c: Bytes }\nfn mkq(v: Int): Q { Q { k: v, b: bytes_new(8), c: bytes_new(8) } }\npub fn main() {\n    let n = 1000;\n    var i = 0;\n    var total = 0;\n    while i < n {\n        let q = mkq(i);\n        total = total + q.k;\n        i = i + 1;\n    }\n    print(total);\n}\n";
    for opt in ["-O0", "-O2"] {
        let tag = opt.trim_start_matches('-');
        let control_live = live_blocks_at(&format!("field_of_temp_control_{}", tag), &rounds(control, 1000), &scratch, opt);
        for (name, text) in [("leak", &leak), ("move_out", &moved)] {
            let small = live_blocks_at(&format!("field_of_temp_{}_{}_10", name, tag), &rounds(text, 10), &scratch, opt);
            let large = live_blocks_at(&format!("field_of_temp_{}_{}_1000", name, tag), &rounds(text, 1000), &scratch, opt);
            assert_eq!(small, large, "{} at {}: live blocks grew with the rounds (10: {}, 1000: {})", name, opt, small, large);
            assert!(large <= control_live, "{} at {}: {} live blocks at 1000 rounds, the named-binding control has {}", name, opt, large, control_live);
        }
    }
}

/// A `unique Bytes` parameter is owned by its function, as a plain `Bytes` parameter is (cgen.rs gen_fn): the buffer
/// a caller moves in is freed when the callee returns, and a buffer the callee moves on is freed by the next owner.
/// Before this rule the unique parameter leaked, which is the Produce leak of broker/FINDINGS.md F10 (round 83).
#[test]
fn unique_bytes_parameter_is_freed_by_the_callee() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let body = |ty: &str| {
        format!(
            "fn take(b: {ty}): Int {{\n    bytes_len(b)\n}}\n\
             fn pass(b: {ty}): Int {{\n    take(b)\n}}\n\
             pub fn main() {{\n    print(take(bytes_new(10)));\n    print(pass(bytes_new(20)));\n    print(\"end\");\n}}\n",
            ty = ty
        )
    };
    // Both programs keep the same runtime baseline (5 blocks at exit); the unique one must not keep more.
    let plain = live_blocks("unique_param_plain", &body("Bytes"), &scratch);
    let unique = live_blocks("unique_param_unique", &body("unique Bytes"), &scratch);
    assert_eq!(unique, plain, "a unique Bytes parameter leaves live blocks behind");
}

/// Lane 121: a Vec buffer is freed when its owner returns, so a call that makes a Vec leaves no live block behind. The
/// program with the Vec has the live-block count of the same program without it.
#[test]
fn vec_buffers_are_freed_on_return() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let body = |mk: &str| {
        format!(
            "fn mk(n: Int): Int {{\n    {mk}\n}}\n\
             pub fn main() {{\n    var i = 0;\n    var s = 0;\n    while i < 100 {{\n        s = s + mk(i);\n        i = i + 1;\n    }}\n    print(s);\n}}\n",
            mk = mk
        )
    };
    let plain = live_blocks("vec_return_plain", &body("n + 2"), &scratch);
    let with_vec = live_blocks("vec_return_vec", &body("let v: Vec[Int] = [n, n];\n    vec_len(v)"), &scratch);
    assert_eq!(with_vec, plain, "a Vec leaves live blocks behind when its owner returns");
}

/// Lane 121: a cancelled riverflow frees the Vec it owns (its parameter and its local), as cancel_bytes_1 does for Bytes.
#[test]
fn vec_buffers_are_freed_when_a_task_is_cancelled() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let body = |own: &str, local: &str| {
        format!(
            "fn worker(c: Channel[Int], {own}) with Suspend {{\n    {local}\n    let v = recv(c);\n    print(\"unreachable\", v)\n}}\n\
             pub fn main() with Spawn, Suspend {{\n    let n = 200;\n    var i = 0;\n    while i < n {{\n        let c = channel(1, Block);\n        let h = spawn worker(c, {arg});\n        yield();\n        cancel(h);\n        yield();\n        i = i + 1;\n    }}\n    print(\"done\", i);\n}}\n",
            own = own,
            local = local,
            arg = if own.contains("Vec") { "[1, 2, 3]" } else { "0" }
        )
    };
    let plain = live_blocks("vec_cancel_plain", &body("own: Int", "var scratch = 32;"), &scratch);
    let with_vec = live_blocks("vec_cancel_vec", &body("own: Vec[Int]", "var scratch: Vec[Int] = vec_fill(32, 0);"), &scratch);
    assert_eq!(with_vec, plain, "a cancelled riverflow leaves its Vec buffers behind");
}

/// Lane 121 (review fix): a Vec made by `?`, by an if, a match or a block used as an operand, as a Result payload, as a slice
/// or as a destructured field is freed in each iteration. The live-block count after 200 iterations equals the count after 50.
#[test]
fn vec_buffers_do_not_grow_with_the_loop_count() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "run");
    let pe = "struct PE { line: Int }\nimpl Error for PE { code: \"E_P\", retryable: false, personal: false }\nfn mk(n: Int): Result[PE, Vec[Int]] {\n    if n < 0 { return Err(PE { line: n }); }\n    Ok(vec_fill(n, 7))\n}\n";
    let shapes: [(&str, &str); 10] = [
        ("try_call", "fn use_it(n: Int): Result[PE, Int] {\n    let k = vec_len(mk(n)?);\n    Ok(k)\n}\n"),
        ("try_stmt", "fn use_it(n: Int): Result[PE, Int] {\n    mk(n)?;\n    Ok(1)\n}\n"),
        ("if_operand", "fn use_it(n: Int): Result[PE, Int] {\n    let a: Vec[Int] = [1, 2];\n    let b: Vec[Int] = [3];\n    Ok(vec_len(if n > 0 { a } else { b }))\n}\n"),
        ("block_operand", "fn use_it(n: Int): Result[PE, Int] {\n    Ok(vec_len({ vec_fill(n, 3) }))\n}\n"),
        ("match_len", "fn use_it(n: Int): Result[PE, Int] {\n    let k = match mk(n) { Ok(v) => vec_len(v), Err(e) => 0 };\n    Ok(k)\n}\n"),
        ("is_test", "fn use_it(n: Int): Result[PE, Int] {\n    let r = mk(n);\n    if r is Ok(_) { return Ok(2); }\n    Ok(1)\n}\n"),
        ("discard", "fn use_it(n: Int): Result[PE, Int] {\n    discard mk(n);\n    Ok(1)\n}\n"),
        ("slice_borrow", "fn first2(v: borrow Vec[Int]): borrow[v] Vec[Int] { slice(v, 0, 2) }\nfn use_it(n: Int): Result[PE, Int] {\n    let a: Vec[Int] = [1, 2, 3];\n    Ok(vec_len(first2(a)) + n - n)\n}\n"),
        ("alias_borrow", "fn id(v: borrow Vec[Int]): borrow[v] Vec[Int] { v }\nfn use_it(n: Int): Result[PE, Int] {\n    let a: Vec[Int] = [1, 2, 3];\n    let x = id(a);\n    Ok(vec_len(x) + vec_len(id(a)) + n - n)\n}\n"),
        ("destructure", "unique type S { v: Vec[Int], k: Int }\nfn mk_s(n: Int): S { S { v: vec_fill(n, 1), k: n } }\nfn use_it(n: Int): Result[PE, Int] {\n    let s = mk_s(n);\n    let S { v, k } = s;\n    Ok(vec_len(v) + k)\n}\n"),
    ];
    for (shape, decls) in shapes {
        let body = |count: usize| {
            format!(
                "{pe}{decls}pub fn main() {{\n    var i = 0;\n    var s = 0;\n    while i < {count} {{\n        match use_it(3) {{ Ok(v) => {{ s = s + v; }}, Err(e) => {{}} }}\n        i = i + 1;\n    }}\n    print(s);\n}}\n",
                pe = pe,
                decls = decls,
                count = count
            )
        };
        let short = live_blocks(&format!("vec_grow_{}_50", shape), &body(50), &scratch);
        let long = live_blocks(&format!("vec_grow_{}_200", shape), &body(200), &scratch);
        assert_eq!(long, short, "shape `{}`: live blocks grow with the loop count (50: {}, 200: {})", shape, short, long);
    }
}

/// Lane 358 (B-1187, DECISIONS 117.358 D3): the interpreter child of `check` is bounded by its own CPU time and by a stall
/// rule (`common::output_within_cpu`), not by wall time. The children below are `sh` scripts that read their own CPU time
/// (utime plus stime, fields 14 and 15 of /proc/$$/stat, in ticks of 1/100 s), so each one also ends by itself: a rule
/// that fails to stop its child fails the test instead of hanging it. A host without /proc skips them.
const CPU_OF_SELF: &str = "read -r s < /proc/$$/stat; set -- $s; t=$(( ${14} + ${15} ))";

fn has_proc_stat() -> bool {
    let ok = Path::new("/proc/self/stat").exists();
    if !ok {
        eprintln!("SKIPPED output_within_cpu_*: no /proc/self/stat on this host");
    }
    ok
}

/// A child that spins (it would end by itself after 30 s of CPU) ends with `TIMEOUT: cpu` once it used 2 s of CPU.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "the child scripts read /proc/$$/stat (Linux only)")]
fn output_within_cpu_stops_a_busy_child_at_its_cpu_limit() {
    if !has_proc_stat() {
        return;
    }
    let script = format!("t=0; while [ \"$t\" -lt 3000 ]; do {CPU_OF_SELF}; done");
    let start = Instant::now();
    let r = common::output_within_cpu(Command::new("sh").args(["-c", &script]), Duration::from_secs(2), Duration::from_secs(30), "busy child");
    let wall = start.elapsed();
    eprintln!("busy child, CPU limit 2 s: stopped after {:.2} s of wall time: {:?}", wall.as_secs_f64(), r.as_ref().err());
    let e = r.expect_err("the CPU rule must stop the busy child");
    assert!(e.starts_with("TIMEOUT: cpu"), "{e}");
    assert!(wall >= Duration::from_secs(2), "stopped before it could use 2 s of CPU: {wall:?}");
    assert!(wall <= Duration::from_secs(6 * common::load_factor()), "not stopped within 6 s (times the load factor): {wall:?}");
}

/// A child that sleeps (30 s) uses no CPU and ends with `TIMEOUT: stalled` once its CPU time did not grow for the 3 s window.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "the child scripts read /proc/$$/stat (Linux only)")]
fn output_within_cpu_stops_a_child_that_uses_no_cpu_for_its_stall_window() {
    if !has_proc_stat() {
        return;
    }
    let start = Instant::now();
    let r = common::output_within_cpu(Command::new("sleep").arg("30"), Duration::from_secs(2), Duration::from_secs(3), "sleeping child");
    let wall = start.elapsed();
    eprintln!("sleeping child, stall window 3 s: stopped after {:.2} s of wall time: {:?}", wall.as_secs_f64(), r.as_ref().err());
    let e = r.expect_err("the stall rule must stop the sleeping child");
    assert!(e.starts_with("TIMEOUT: stalled"), "{e}");
    assert!(wall >= Duration::from_secs(3), "stopped before its stall window ended: {wall:?}");
    assert!(wall <= Duration::from_secs(8 * common::load_factor()), "not stopped within 8 s (times the load factor): {wall:?}");
}

/// A child that works 1 s of CPU in bursts of 0.1 s, each followed by a 0.4 s sleep (as a child that gets a fifth of a CPU on a
/// loaded host), takes about 5 s of wall time, longer than both of its limits (2 s of CPU; a stall window of 3 s, times the
/// load factor so that a starved host cannot fail the test), and ends ok. The wall-clock bound of `output_within` with 3 s
/// stops it: the failure of B-1187.
#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "the child scripts read /proc/$$/stat (Linux only)")]
fn output_within_cpu_lets_a_slow_child_that_keeps_working_end() {
    if !has_proc_stat() {
        return;
    }
    let script = format!("t=0; next=10; while [ \"$t\" -lt 100 ]; do {CPU_OF_SELF}; if [ \"$t\" -ge \"$next\" ]; then next=$(( t + 10 )); sleep 0.4; fi; done; echo worked");
    let start = Instant::now();
    let stall = Duration::from_secs(3 * common::load_factor());
    let r = common::output_within_cpu(Command::new("sh").args(["-c", &script]), Duration::from_secs(2), stall, "slow child");
    let wall = start.elapsed();
    eprintln!("slow child, CPU limit 2 s and stall window {} s: ended after {:.2} s of wall time: {:?}", stall.as_secs(), wall.as_secs_f64(), r.as_ref().map(|o| o.status));
    let o = r.expect("the slow child keeps using CPU, so neither rule may stop it");
    assert!(o.status.success(), "{o:?}");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "worked\n");
    assert!(wall > Duration::from_secs(3), "the child ended within 3 s of wall time, so the test shows nothing: {wall:?}");
    let old = common::output_within(Command::new("sh").args(["-c", &script]), Duration::from_secs(3), "slow child");
    assert!(old.as_ref().is_err_and(|e| e.starts_with("TIMEOUT: ")), "the wall-clock bound let the slow child end: {old:?}");
}

#[test]
fn b1828_with_fp_pin_preserves_caller_choice_and_pins_native() {
    let pin = include_str!("../../tools/fp_cflags.txt").trim();
    assert_eq!(with_fp_pin("-O2", pin), "-O2 -ffp-contract=off");
    assert_eq!(with_fp_pin("-O2 -march=native", pin), "-O2 -march=native -ffp-contract=off");
    assert_eq!(with_fp_pin("-O2 -ffp-contract=fast", pin), "-O2 -ffp-contract=fast");
}

/// B-754: running the file-creating corpus programs writes temporary data files in the private scratch directory
/// rather than `prototype/tests/programs/` or `prototype/`.
#[test]
fn b754_file_creating_programs_write_in_scratch_not_programs_dir() {
    let programs_dir = manifest_dir().join("tests/programs");
    let scratch = common::private_dir(&manifest_dir().join("../scratch/diff_c"), "b754");
    let cases = [
        ("growbytes_9_run_read_at_off_past_len.cm", "growbytes_9.txt"),
        ("growbytes_ok_short_read.cm", "growbytes_short.txt"),
        ("mv38_1_ok_f4_read_file_by_match.cm", "mv38_1.dat"),
        ("mv38_2_ok_file_payload_closed_in_arm.cm", "mv38_2.dat"),
        ("sbl_4_run_path_from_bytes.cm", "sbl4_path_from_bytes.tmp"),
    ];
    for (prog, data_file) in cases {
        let src = programs_dir.join(prog);
        let outcome = check(&src, &scratch, &[], "-O0", None);
        assert!(matches!(outcome, Outcome::Same), "{prog}: expected Outcome::Same, got {outcome:?}");
        assert!(scratch.join(data_file).exists(), "{prog}: expected {data_file} in scratch {}", scratch.display());
        assert!(!programs_dir.join(data_file).exists(), "{prog}: {data_file} leaked into tests/programs/");
        assert!(!manifest_dir().join(data_file).exists(), "{prog}: {data_file} leaked into prototype/");
    }
    let _ = fs::remove_dir_all(&scratch);
}
