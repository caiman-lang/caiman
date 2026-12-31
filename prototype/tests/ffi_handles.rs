//! Lane 315 (FFI stage F2; DECISIONS 117.315): checks C1 and C3.
//!
//! C1: `examples/ffi_handles/` (a line-reader handle over a C `FILE *`, closed exactly once on every path). `--run-c`, run from
//! the example's directory, exits 0 with an empty stderr and prints `main.expected`; the same build under ASan and UBSan with
//! leak detection prints it again and reports nothing; the interpreter stops at the first handle call with the stand-in
//! message and exit 1.
//!
//! C3: `tests/ffi_abi/` (`ldiv` through `ctype:`, a `@repr(c)` struct through a shim, a `Str` result, an `Option[Str]` result)
//! prints `main.expected` on the interpreter (stand-ins) and under `--run-c` (also under ASan and UBSan); a wrong `ctype:`
//! layout is a cc error naming the type; a `Str` that is not UTF-8, a NULL `Str` and a NULL handle stop `--run-c` with a named
//! run-time error; and the C of `tests/ffi/ffi.cm` is byte-identical to the C of the base commit (length and FNV-1a 64).
//!
//! Every `--run-c` run writes `scratch/run_c/<pid>/` under its cwd (its own folder), and the runs here take one lock and go one after the other (the lock
//! also guards ports and files). Generated
//! packages for the failing cases go to `scratch/ffi_handles/` (git-ignored).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

/// `--emit-c tests/ffi/ffi.cm` of the base commit (cc8411c4, before lane 315): its length in bytes and FNV-1a 64. Train T30
/// (DECISIONS 117.37 A8) moved the pin from 170204 bytes and 0x733d_b23b_7d2d_2e0a to 173809 bytes and 0xc841_4bc9_6a42_c288:
/// lanes 078 and 284 grew the embedded runtime text by 854 and 2,751 bytes. Train T31 moved it to the values below: lane 256's
/// `rt_stack_note` (runtime/rt_main.h, 8558f53a, B-515) grew the embedded runtime text by 499 bytes, 173809 to 174308. Train T32
/// moved it again, to 184302 bytes and 0xd429_ab9f_587d_9d5f (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv): lane 074's
/// directory and path runtime and lane 328's SIGTERM leak check, the Bytes guard and the sampler key grew the embedded runtime text by
/// 9,994 bytes. Train T32 gate fix, second move: the LSan exit guard of lane 328 (B-472) left runtime/rt_main.h for `rt_os_arm_exit_guard`
/// in runtime/os/linux/sys.h (platform_boundary), so the embedded text grew by 546 bytes more: 184302 to 184848 bytes and
/// 0xd429_ab9f_587d_9d5f to 0x488e_a08b_8f29_d042, measured on the final binary. After each move the lines after the runtime (from the
/// first `#line` of the program, 12,481 bytes) are byte-identical to the base. Train T33 moved it a third time, to 199931 bytes and
/// 0xf997_e79b_4d73_e581, measured on the final train binary: lane 077's seeded schedules in the C runtime (runtime/rt_{chan,main,queue,
/// sched,sim,task}.h) grew the embedded runtime text by 15,083 bytes (184848 to 199931). The program part is unchanged. Train T33 pre-gate
/// fix (B-1262, the bench ratchet): the unseeded channel path was made cheap again (the seeded push out of line, the `seeded` byte of
/// `rt_chan`, the noinline/cold attributes of the seeded helpers), which grew the text by 2,667 bytes more: 199931 to 202598 bytes and
/// 0xf997_e79b_4d73_e581 to 0x0ed9_41ce_0730_a6a8, measured on the final train binary. Train T34 moved it a fourth time, to 208133
/// bytes and 0x1f6f_84db_762f_124c (202598 to 208133, +5,535 bytes), measured on the final train binary (the regenerated row of
/// tests/ffi/ffi.cm in emit_c_baseline.tsv): lane 075's directory lock, rename and replace runtime (runtime/rt_file.h, os/*/io.h) and lane 076's
/// `rt_crc32c_update` and `rt_eprint_text` grew the embedded runtime text; the lines from the first `#line` of the program (12,481 bytes) are
/// byte-identical to the base (B-1188 is the row that would end re-pinning by hand). Train T35 moved it a fifth time, to 216849 bytes and
/// 0xb837_70de_cd33_a2e6 (208133 to 216849, +8,716 bytes), measured on the final train binary (the regenerated row of tests/ffi/ffi.cm in
/// emit_c_baseline.tsv): the embedded runtime text grew with lane 369's TimedOut cause and deadline clamp, lane 370's path checks, lane 371's
/// `_eof` line readers, lane 372's peer address and port, lane 375's wipe, and lane 393's and 461's SIGTERM safe point (runtime/rt_file.h,
/// rt_net.h, rt_main.h, rt_sched.h, rt_task.h, os/*/io.h and os/*/sys.h); the lines from the first `#line` of the program (12,481 bytes) are
/// byte-identical to the base. Train T36 moved it a sixth time, to 222911 bytes and 0xbebb_1562_312c_b4b8 (216849 to 222911, +6,062
/// bytes), measured on the final train binary (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv): lanes 350 (the counted Str:
/// runtime/rt_hdr.h new, rt_types.h, rt_text.h, rt_file.h, rt_sim.h, rt_bytes.h, rt_rc.h), 373 (rt_stats.h) and 397 (rt_bytes.h) grew the
/// embedded runtime text; the lines from the first `#line` of the program (12,481 bytes) are byte-identical to the base (compared with a release build of the base, paths normalised).
/// Train T38 moved it a seventh time, to 224198 bytes and 0x2c4f_4817_2a14_530f (222911 to 224198, +1,287 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +1,287 on 2,415 rows): lane 396 (runtime/rt_sched.h, rt_chan.h, rt_reactor.h: the
/// out-of-line trace helpers and the yield poll) changed the embedded runtime text; its goal says the train re-pins.
/// Train T40 moved it an eighth time, to 225614 bytes and 0x6f78_e2a2_8c4d_c667 (224198 to 225614, +1,416 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +1,416 on 2,495 rows): lane 453's size-class copy of channel elements (runtime/rt_chan.h, the
/// new copy helper) grew the embedded runtime text; the lines from the first `#line` of the program are unchanged.
/// Train T42 moved it a ninth time, to 231690 bytes and 0xe44e_d467_84f7_2846 (225614 to 231690, +6,076 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +6,076 on 2,653 rows): lane 470's order-preserving wake-one (runtime/rt_queue.h, rt_sched.h,
/// rt_chan.h, rt_main.h) grew the embedded runtime text; the lines from the first `#line` of the program are unchanged.
/// Train T45 moved it a tenth time, to 234847 bytes and 0xa093_9689_74e0_7ab8 (231690 to 234847, +3,157 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +3,157 on 2,769 rows): lane 479's slicing-by-8 table path (runtime/rt_crc.h) grew the
/// embedded runtime text; no exit status changed.
/// Train T46 moved it an eleventh time, to 241957 bytes and 0x854e_5b33_ce9f_85cb (234847 to 241957, +7,110 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +7,110 on 2,770 rows with unchanged source): lane 488's in-place growth of a big Bytes buffer (runtime/rt_bytes.h, with the train's out-of-line Bytes growth)
/// and lane 487's host-handle generation (runtime/rt_file.h, rt_net.h, rt_queue.h, rt_reactor.h, os/linux/sys.h) grew the embedded runtime text; no exit status changed.
/// Train T48 moved it a twelfth time, to 245663 bytes and 0x9626_4ecb_f6a7_11e5 (241957 to 245663, +3,706 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +3,706 on 2,801 rows with unchanged source): lane 491's generation table for descriptors at or above RT_MAXFD
/// (runtime/rt_reactor.h, rt_file.h) grew the embedded runtime text; no exit status changed.
/// Train T52 moved it a thirteenth time, to 248725 bytes and 0xaf47_d34a_b63e_224b (245663 to 248725, +3,062 bytes), measured on the final train binary
/// (the regenerated row of tests/ffi/ffi.cm in emit_c_baseline.tsv, +3,062 on 2,944 rows with unchanged source): the channel send of lane 537 and
/// the release of the channel tables at exit of lane 528 grew the embedded runtime text; no exit status changed.
/// Lane 492 (fix round 492b) moved it a fourteenth time, to 253521 bytes and 0x667e_bf01_bc0b_fb30 (+4,796 bytes), measured on the lane head: the channel
/// hold count and its free (runtime/rt_chan.h, rt_task.h, rt_sched.h, rt_main.h) grew the embedded runtime text; ffi.cm makes no channel; no exit status changed.
/// Train T58 moved it a fifteenth time, to 254186 bytes and 0xfd4e_7492_8126_2c39 (253521 to 254186, +665 bytes on lane 492's value, +5,461 on the base's 248725), measured on the
/// final train binary: lane 522's unwind of a riverflow cancelled before its first run (runtime/rt_main.h, rt_types.h) joined lane 492's channel hold count in the embedded runtime text;
/// no exit status changed.
/// DECISIONS 118.69 (lane 887 fix round, option D) moved it a sixteenth time, to 255310 bytes and 0xcb83_6900_2f28_f7fa (+1,124 bytes): the arena drop list
/// (`rt_adrop`, `rt_arena_on_free` in runtime/rt_arena.h) grew the embedded runtime text; ffi.cm makes no Cell; no exit status changed.
/// Stream A2 block 2 (lanes 904 and 916, B-1934, B-2201, B-2202, B-2206) moved it a seventeenth time, to 257600 bytes and 0xf4a1_31df_e78b_20f3 (+2,290 bytes):
/// the spawned-riverflow result drop (`rdrop`, `rt_result_drop`, `rt_race_drop` in runtime/rt_queue.h, rt_sched.h, rt_task.h) grew the embedded runtime text;
/// ffi.cm spawns no riverflow; no exit status changed.
/// Stream TW2 (B-1431) moved it an eighteenth time, to 257698 bytes and 0x3120_3457_9951_8dfe (+98 bytes): clearing `[n, b->size)` on pool reuse in
/// runtime/rt_pool.h grew the embedded runtime text; no exit status changed.
/// Stream TW10 (runtime/ fixes: B-1312, B-2184, B-2217, B-2242, B-2243, B-2294, B-2295, B-2296, B-2306, B-2315) moved it a nineteenth time, to 262370 bytes and
/// 0x8544_6fe6_595b_3d83 (+4,672 bytes; the program part of ffi.cm from its first `#line`, 12,568 bytes, is unchanged; no exit status changed).
/// B-1188: pin only the emitted C starting at the first `#line` directive (excluding the embedded runtime text) so editing `runtime/`
/// without changing emitted user-program C never invalidates this pin.
/// Stream TW14 moved the program-part pin from 12568 bytes and 0xd5fe_70e3_2a1c_d7d4 to 12635 bytes and 0x91cb_bc84_1798_ba0d (+67 bytes):
/// B-2325 (`gen_foreign_body` / `foreign_block` non-NULL slice sentinel guards for `BorrowBytes` / `VarBytes` in `tests/ffi/ffi.cm`),
/// with B-2298 plain-frame cleanup gated off when no spawn/fail path exists.
/// Stream TW13 (B-2322, runtime/os/*/io.h `RT_OS_OPEN_CREATE_PRIVATE`) changed only embedded runtime text (+250 bytes); program part unchanged.
const FFI_C_BYTES: usize = 12635;
const FFI_C_FNV: u64 = 0x91cb_bc84_1798_ba0d;

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn run_in(dir: &Path, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn clean_of_sanitizer_reports(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(out));
    }
}

fn handles_dir() -> PathBuf {
    repo().join("examples/ffi_handles")
}

fn abi_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/ffi_abi")
}

// ---- C1 ----

/// C1: run from the example's directory (it opens `lines.txt` by a relative path), `--run-c` exits 0, writes nothing to stderr
/// and prints `main.expected`; the sanitized build prints it again with 0 reports (leak detection on).
#[test]
fn c1_handles_run_c_matches_expected_and_is_clean_under_asan_and_ubsan() {
    let expected = read(&handles_dir().join("main.expected"));
    let plain = run_in(&handles_dir(), &["--run-c", "main.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), expected, "{}", report(&plain));
    assert_eq!(text(&plain.stderr), "", "{}", report(&plain));

    let san = run_in(&handles_dir(), &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), expected, "{}", report(&san));
    clean_of_sanitizer_reports(&san);
}

/// C1: the interpreter has no representation for a handle, so the first call of a handle function stops with the F1 message.
#[test]
fn c1_handles_interpreter_stops_with_the_stand_in_message() {
    let out = run_in(&handles_dir(), &["main.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(text(&out.stderr).contains("foreign function `lines_open` has no stand-in body; run it with --run-c"), "{}", report(&out));
    assert_eq!(text(&out.stdout), "", "{}", report(&out));
}

/// The example's close counts come out as the expected file says: three lines of 5, 4 and 5 bytes, `None` for the missing
/// file, one close by the unwind of the cancelled holder, one (not two) for the handle closed before its cancel, and no
/// handle left open as the last line.
#[test]
fn c1_expected_file_shows_what_the_check_lists() {
    let expected = read(&handles_dir().join("main.expected"));
    let lines: Vec<&str> = expected.lines().collect();
    assert!(lines.contains(&"line 1 alpha 5") && lines.contains(&"line 2 beta 4") && lines.contains(&"line 3 gamma 5"));
    assert!(lines.contains(&"lines read 3") && lines.contains(&"missing.txt is None") && lines.contains(&"close returned Ok"));
    assert!(lines.contains(&"closes by the unwind of a cancelled riverflow 1") && lines.contains(&"closes by close() then a cancel 1"));
    assert_eq!(lines.last(), Some(&"handles still open 0"));
    assert_eq!(read(&handles_dir().join("lines.txt")), "alpha\nbeta\ngamma\n");
}

/// C1 (D1): a `@foreign` function that returns a handle stops the interpreter with the same message even when a body was
/// written; `--run-c` ignores the body and calls the symbol.
#[test]
fn c1_handle_function_with_a_body_still_stops_the_interpreter() {
    let program = "enum AppError { Closing }\nimpl Error for AppError { code: \"E_CLOSE\", retryable: false, personal: false }\n\n@foreign(lib: Shim, reason: \"frees the pointer\", closes: free)\nresource type Block closes AppError { }\n\n@foreign(lib: Shim, reason: \"returns NULL\", symbol: \"cm_case\")\nfn case(): Option[Block] with Foreign[Shim] {\n    None\n}\n\nfn main() with Foreign[Shim] {\n    print(\"before\");\n    match case() {\n        Some(b) => { discard b.close(); print(\"some\"); },\n        None => print(\"none\"),\n    }\n}\n";
    let dir = case("ffi_body_handle", LIBC_AND_SHIM, program, "void *cm_case(void) { return 0; }\n");
    let interp = run_in(&dir, &["main.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(1), "{}", report(&interp));
    assert!(text(&interp.stderr).contains("foreign function `case` has no stand-in body; run it with --run-c"), "{}", report(&interp));
    let c = run_in(&dir, &["--run-c", "main.cm"], &[], scaled(300));
    assert_eq!(c.status.code(), Some(0), "{}", report(&c));
    assert_eq!(text(&c.stdout), "before\nnone\n", "{}", report(&c));
}

// ---- C3 ----

/// C3: the interpreter (stand-ins) and `--run-c` print the same bytes, equal to the package's expected file.
#[test]
fn c3_abi_both_engines_print_the_expected_file() {
    let expected = read(&abi_dir().join("main.expected"));
    let interp = run_in(&abi_dir(), &["main.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "{}", report(&interp));
    let c = run_in(&abi_dir(), &["--run-c", "main.cm"], &[], scaled(300));
    assert_eq!(c.status.code(), Some(0), "{}", report(&c));
    assert_eq!(c.stdout, interp.stdout, "the engines differ\n{}", report(&c));
    assert_eq!(text(&c.stdout), expected, "{}", report(&c));
}

/// C3: the same package under ASan and UBSan with leak detection: the same bytes and 0 reports.
#[test]
fn c3_abi_is_clean_under_asan_and_ubsan() {
    let expected = read(&abi_dir().join("main.expected"));
    let san = run_in(&abi_dir(), &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), expected, "{}", report(&san));
    clean_of_sanitizer_reports(&san);
}

/// A scratch package `name` holding `caiman.toml`, `main.cm` (the program) and `cm_case.c` (the shim); returns its directory.
fn case(name: &str, toml_libs: &str, program: &str, shim: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| common::private_dir(&repo().join("scratch/ffi_handles"), "cases"));
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("create the case directory");
    std::fs::write(dir.join("caiman.toml"), format!("package = \"{name}\"\nlayer = 2\n{toml_libs}")).expect("write caiman.toml");
    std::fs::write(dir.join("main.cm"), program).expect("write main.cm");
    std::fs::write(dir.join("cm_case.c"), shim).expect("write cm_case.c");
    dir
}

const LIBC_AND_SHIM: &str = "[foreign.Libc]\nheader = \"stdlib.h\"\n[foreign.Shim]\nlink = \"c\"\nheader = \"stdlib.h\"\nc_sources = [\"cm_case.c\"]\n";

/// C3: `{quot: Int32, rem: Int}` against `ldiv_t` has the right size and offsets (padding hides the width of `quot`), and the
/// cc step still fails, naming the type.
#[test]
fn c3_wrong_ctype_layout_fails_the_cc_step_naming_the_type() {
    let program = "@repr(c, ctype: \"ldiv_t\")\nstruct LDiv { quot: Int32, rem: Int }\n\n@foreign(lib: Libc, reason: \"pure\", symbol: \"ldiv\")\nfn ldiv(num: Int, den: Int): LDiv with Foreign[Libc] {\n    LDiv { quot: 0, rem: 0 }\n}\n\nfn main() with Foreign[Libc] {\n    print(ldiv(7, 2).rem);\n}\n";
    let dir = case("ffi_wrong_ctype", LIBC_AND_SHIM, program, "int unused_ffi_case;\n");
    let out = run_in(&dir, &["--run-c", "main.cm"], &[], scaled(300));
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    let err = text(&out.stderr);
    assert!(err.contains("static assertion failed") && err.contains("@repr(c) struct LDiv") && err.contains("ldiv_t.quot"), "{}", report(&out));
    assert_eq!(text(&out.stdout), "", "{}", report(&out));
}

/// The package of a stop case: one shim function `cm_case`, one Caiman declaration `case` with the given result type, and a
/// `main` that calls it. Returns the finished `--run-c` output.
fn stop_case(name: &str, decl: &str, shim: &str, use_it: &str) -> Output {
    let program = format!("enum AppError {{ Closing }}\nimpl Error for AppError {{ code: \"E_CLOSE\", retryable: false, personal: false }}\n\n{decl}\n\nfn main() with Foreign[Shim] {{\n    print(\"before\");\n    let r = case();\n    {use_it}\n    print(\"after\");\n}}\n");
    let dir = case(name, LIBC_AND_SHIM, &program, shim);
    run_in(&dir, &["--run-c", "main.cm"], &[], scaled(300))
}

/// C3: a shim that returns bytes that are not UTF-8 as `Str` stops the program with a named run-time error and exit 1.
#[test]
fn c3_str_result_that_is_not_utf8_stops_the_program() {
    let decl = "@foreign(lib: Shim, reason: \"returns static text\", symbol: \"cm_case\")\nfn case(): Str with Foreign[Shim] {\n    \"x\"\n}";
    let out = stop_case("ffi_bad_utf8", decl, "const char *cm_case(void) { return \"ab\\xff\\xfe\"; }\n", "print(r);");
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert_eq!(text(&out.stdout), "before\n", "{}", report(&out));
    assert!(text(&out.stderr).contains("error: runtime error in `main`: foreign function `case` returned text that is not valid UTF-8; a Str holds UTF-8"), "{}", report(&out));
}

/// C3: NULL for a plain `Str` result is a named run-time stop, not a read of address 0.
#[test]
fn c3_null_str_result_stops_the_program() {
    let decl = "@foreign(lib: Shim, reason: \"returns static text\", symbol: \"cm_case\")\nfn case(): Str with Foreign[Shim] {\n    \"x\"\n}";
    let out = stop_case("ffi_null_str", decl, "const char *cm_case(void) { return 0; }\n", "print(r);");
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert_eq!(text(&out.stdout), "before\n", "{}", report(&out));
    assert!(text(&out.stderr).contains("foreign function `case` returned NULL for a Str result; declare the result as Option[Str] when C can return NULL"), "{}", report(&out));
}

/// C3 (D2): NULL for a plain handle result stops the program with a named run-time error before Caiman code holds it.
#[test]
fn c3_null_handle_result_stops_the_program() {
    let decl = "@foreign(lib: Shim, reason: \"frees the pointer\", closes: free)\nresource type Block closes AppError { }\n\n@foreign(lib: Shim, reason: \"returns NULL\", symbol: \"cm_case\")\nfn case(): Block with Foreign[Shim];";
    let out = stop_case("ffi_null_handle", decl, "void *cm_case(void) { return 0; }\n", "discard r.close();");
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert_eq!(text(&out.stdout), "before\n", "{}", report(&out));
    assert!(text(&out.stderr).contains("foreign function `case` returned NULL for the handle `Block`; declare the result as Option[Block] when C can return NULL"), "{}", report(&out));
}

fn program_c_from_first_line(bytes: &[u8]) -> &[u8] {
    let start = if bytes.starts_with(b"#line ") {
        0
    } else {
        bytes
            .windows(7)
            .position(|w| w == b"\n#line ")
            .map(|i| i + 1)
            .expect("emitted C has a `#line ` directive")
    };
    &bytes[start..]
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// C3: a program without `@repr`, handles or `Str` results emits the C it did at the base commit (cc8411c4): the length and the
/// FNV-1a 64 of `--emit-c tests/ffi/ffi.cm` from its first `#line` (excluding the embedded runtime text), pinned here. (Run from
/// `prototype/` with a relative path: `#line` carries it.)
#[test]
fn c3_emit_c_of_the_f1_program_is_byte_identical_to_the_base() {
    let mut cmd = Command::new(BIN);
    // The pinned hash is of the Linux adapter C; without RT_OS the macOS host would embed the macos adapter.
    cmd.args(["--emit-c", "tests/ffi/ffi.cm"]).env("RT_OS", "linux").current_dir(env!("CARGO_MANIFEST_DIR"));
    let out = output_within(&mut cmd, scaled(120), "caiman-proto --emit-c tests/ffi/ffi.cm").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let slice = program_c_from_first_line(&out.stdout);
    assert!(slice.len() < out.stdout.len(), "expected runtime preamble before first #line");
    assert_eq!((slice.len(), fnv1a_64(slice)), (FFI_C_BYTES, FFI_C_FNV), "the emitted user-program C of tests/ffi/ffi.cm changed");
    // Invariance under runtime/ edits before the first #line:
    let mut with_extra_runtime = b"/* simulated runtime/ edit */\n".to_vec();
    with_extra_runtime.extend_from_slice(&out.stdout);
    let slice2 = program_c_from_first_line(&with_extra_runtime);
    assert_eq!((slice2.len(), fnv1a_64(slice2)), (FFI_C_BYTES, FFI_C_FNV));
}

/// C4: `--foreign-audit` lists the handle type, the four functions of the example and a summary; a function that names a handle
/// or a `Str` result carries `kind=fn`, the handle line carries `kind=handle` and `closes=`, and a handle function reports
/// `stand-in=no` even when a body was written (D1).
#[test]
fn c4_audit_lists_the_handle_and_its_functions() {
    let out = run_in(&handles_dir(), &["--foreign-audit", "main.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let got = text(&out.stdout);
    let expected = [
        "foreign: ffi_handles Lines kind=handle lib=Handles closes=cm_lines_close header=stdio.h reason=\"frees the reader and closes its file; takes the one pointer the open function returned\"",
        "foreign: ffi_handles handles_closed lib=Handles symbol=cm_handles_closed header=stdio.h stand-in=no reason=\"reads a counter of the C file\"",
        "foreign: ffi_handles handles_live lib=Handles symbol=cm_handles_live header=stdio.h stand-in=no reason=\"reads two counters of the C file\"",
        "foreign: ffi_handles lines_next kind=fn lib=Handles symbol=cm_lines_next header=stdio.h stand-in=no reason=\"returns NULL at the end of the file; the text is valid until the next call on this handle\"",
        "foreign: ffi_handles lines_open kind=fn lib=Handles symbol=cm_lines_open header=stdio.h stand-in=no reason=\"returns NULL when the file cannot be opened; reads path inside its length only\"",
        "foreign: 5 declarations, 4 without stand-in",
        "",
    ]
    .join("\n");
    assert_eq!(got, expected, "{}", report(&out));
}

/// C4: the audit of `tests/ffi_abi/` lists each `@repr(c)` struct (`kind=struct`, `ctype=` the library type or `typedef`) and the
/// functions whose signature names a struct or a `Str` result (`kind=fn`).
#[test]
fn c4_audit_lists_repr_c_structs_and_str_results() {
    let out = run_in(&abi_dir(), &["--foreign-audit", "main.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let got = text(&out.stdout);
    for line in [
        "foreign: ffi_abi LDiv kind=struct ctype=ldiv_t fields=2\n",
        "foreign: ffi_abi Pt kind=struct ctype=typedef fields=3\n",
        "foreign: ffi_abi ldiv kind=fn lib=Libc symbol=ldiv header=stdlib.h stand-in=yes ",
        "foreign: ffi_abi name kind=fn lib=Shim symbol=cm_name ",
        "foreign: ffi_abi no_name kind=fn lib=Shim symbol=cm_no_name ",
        "foreign: ffi_abi pt_scale kind=fn lib=Shim symbol=cm_pt_scale ",
        "foreign: ffi_abi zlib_version kind=fn lib=Zlib symbol=zlibVersion header=zlib.h stand-in=yes ",
    ] {
        assert!(got.contains(line), "missing `{line}`\n{}", report(&out));
    }
    assert!(got.ends_with("foreign: 7 declarations, 0 without stand-in\n"), "{}", report(&out));
}

/// C4: a program without handles, `@repr(c)` structs or `Str` results prints the F1 audit text of the base commit, byte for byte
/// (`kind=` appears only on the F2 lines).
#[test]
fn c4_audit_of_the_f1_program_is_unchanged_from_the_base() {
    let out = run_in(&PathBuf::from(env!("CARGO_MANIFEST_DIR")), &["--foreign-audit", "tests/ffi/ffi.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let expected = [
        "foreign: ffi cos lib=Libm symbol=cos header=math.h stand-in=yes reason=\"pure; reads only its argument\"",
        "foreign: ffi crc32_z lib=Zlib symbol=crc32_z header=zlib.h stand-in=yes reason=\"reads buf inside its length only; keeps nothing; no threads, no longjmp\"",
        "foreign: ffi getrandom lib=Libc symbol=cm_getrandom header=sys/random.h stand-in=no reason=\"writes inside buf only; keeps nothing; flags 0 blocks only until the kernel pool is seeded\"",
        "foreign: 3 declarations, 1 without stand-in",
        "",
    ]
    .join("\n");
    assert_eq!(text(&out.stdout), expected, "{}", report(&out));
}

/// A package of one stand-in-less libm function `fabs` and three tests: one calls it, one reaches it through a Caiman helper,
/// one never does.
fn c_only_package() -> PathBuf {
    let program = "@foreign(lib: Libm, reason: \"pure; reads only its argument\")\nfn fabs(x: Float): Float with Foreign[Libm];\n\nfn magnitude(x: Float): Float with Foreign[Libm] {\n    fabs(x)\n}\n\nfn main() with Foreign[Libm] {\n    print(magnitude(-2.5));\n}\n\ntest \"direct call\" {\n    check fabs(-3.0) == 3.0;\n}\n\ntest \"call through a helper\" {\n    check magnitude(-1.5) == 1.5;\n}\n\ntest \"no foreign call\" {\n    check 1 + 1 == 2;\n}\n";
    let dir = case("ffi_c_only", "[foreign.Libm]\nlink = \"m\"\nheader = \"math.h\"\n", program, "int unused_ffi_case;\n");
    std::fs::remove_file(dir.join("cm_case.c")).expect("remove the unused C file");
    dir
}

/// D6 (B-998): in a default run a unit that reaches a `@foreign` function without a stand-in, directly or through its callers,
/// runs on the C engine alone and is reported `c-only`, not as an engine diff; a unit that does not reach one runs on both
/// engines; `--engine c` passes as before and `--engine interp` shows what the interpreter does with it.
#[test]
fn d6_unit_reaching_a_stand_in_less_function_runs_c_only() {
    let dir = c_only_package();
    let out = run_in(&dir, &["test", "main.cm"], &[], scaled(300));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("test result: ok. 3 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 2 c-only; 3 units, engines interp+c"), "{}", report(&out));
    assert!(so.contains("c-only: the unit reaches the foreign function `fabs`, which has no stand-in body, so it ran on the C engine alone"), "{}", report(&out));
    assert!(so.contains("direct call") && so.contains("call through a helper"), "{}", report(&out));
    assert_eq!(so.matches("c-only: the unit reaches").count(), 2, "only the two units that reach fabs are c-only\n{}", report(&out));

    // the documented route still works and reports no c-only note
    let c = run_in(&dir, &["test", "main.cm", "--engine", "c"], &[], scaled(300));
    assert_eq!(c.status.code(), Some(0), "{}", report(&c));
    assert!(text(&c.stdout).contains("test result: ok. 3 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 3 units, engines c"), "{}", report(&c));

    // the interpreter alone stops at the call: an explicit request is not rewritten
    let i = run_in(&dir, &["test", "main.cm", "--engine", "interp"], &[], scaled(300));
    assert_ne!(i.status.code(), Some(0), "{}", report(&i));
    assert!(text(&i.stdout).contains("2 failed") || text(&i.stdout).contains("FAILED"), "{}", report(&i));
}

/// C4: the guide's section 15c quotes `caiman.toml`, `main.cm` and `main.expected` of `examples/ffi_handles/` verbatim (the shape of
/// `ffi_example.rs`: the path in backticks, then a fence), and quotes the audit lines the binary prints.
#[test]
fn c4_guide_section_15c_quotes_the_example_verbatim() {
    let guide = read(&repo().join("docs/spec/LANGUAGE_GUIDE.md"));
    let start = guide.find("## 15c. Foreign handles").expect("LANGUAGE_GUIDE.md has a section 15c");
    let end = guide[start..].find("\n## 16.").map_or(guide.len(), |n| start + n);
    let section = &guide[start..end];
    assert!(guide.find("## 15b.").expect("section 15b") < start, "15c comes after 15b");
    for f in ["caiman.toml", "main.cm", "main.expected"] {
        let body = read(&handles_dir().join(f));
        let quote = format!("`examples/ffi_handles/{f}`\n\n```\n{body}```");
        assert!(section.contains(&quote), "section 15c does not quote examples/ffi_handles/{f} verbatim");
    }
    let out = run_in(&handles_dir(), &["--foreign-audit", "main.cm"], &[], scaled(60));
    let audit = text(&out.stdout);
    assert!(section.contains(&format!("```\n{audit}```")), "section 15c does not show the audit of the example as printed\n{}", report(&out));
}

// ---- fix B1 (Opus validation d01, d39): an `Option[H]` binding is unwound ----

const HANDLES_PRELUDE: &str = "enum AppError { Closing }\nimpl Error for AppError { code: \"E_CLOSE\", retryable: false, personal: false }\n@foreign(lib: Handles, reason: \"frees it\", closes: cm_lines_close)\nresource type Lines closes AppError { }\n@foreign(lib: Handles, reason: \"NULL when missing\", symbol: \"cm_lines_open\")\nfn lines_open(path: borrow Str): Option[Lines] with Foreign[Handles];\n@foreign(lib: Handles, reason: \"counter\", symbol: \"cm_handles_live\")\nfn handles_live(): Int with Foreign[Handles];\n@foreign(lib: Handles, reason: \"counter\", symbol: \"cm_handles_closed\")\nfn handles_closed(): Int with Foreign[Handles];\n";

/// A scratch package that reuses the shim of `examples/ffi_handles` (copied by path: `c_sources` must sit inside the package)
/// and runs `program` (the prelude, then the given text) under ASan and UBSan with leak detection on.
fn sanitized_handles_run(name: &str, body: &str) -> Output {
    let toml = "[foreign.Handles]\nlink = \"c\"\nheader = \"stdio.h\"\nc_sources = [\"cm_case.c\"]\n";
    let dir = case(name, toml, &format!("{HANDLES_PRELUDE}{body}"), &read(&handles_dir().join("cm_handles.c")));
    std::fs::write(dir.join("lines.txt"), read(&handles_dir().join("lines.txt"))).expect("write lines.txt");
    run_in(&dir, &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300))
}

/// B1: a riverflow that holds `let o = lines_open(..)` (an `Option[Lines]`) across a yield and is cancelled has its `Some` payload
/// closed once by the unwind (close counter +1, live 0, no LeakSanitizer report); when the riverflow already closed it through
/// a `match` arm, the cancel does not close it again (still +1).
#[test]
fn b1_option_handle_binding_is_closed_once_when_its_riverflow_is_cancelled() {
    let cancelled = "fn held(): Int with Foreign[Handles], Suspend {\n    let o = lines_open(\"lines.txt\");\n    yield();\n    match o { Some(r) => { discard r.close(); 1 }, None => 0 }\n}\nfn main() with Foreign[Handles], Spawn, Suspend {\n    let a = spawn held();\n    yield();\n    cancel(a);\n    yield();\n    print(\"live\", handles_live(), \"closed\", handles_closed())\n}\n";
    let out = sanitized_handles_run("ffi_b1_cancel", cancelled);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "live 0 closed 1\n", "{}", report(&out));
    clean_of_sanitizer_reports(&out);

    let closed_first = "fn held(): Int with Foreign[Handles], Suspend {\n    let o = lines_open(\"lines.txt\");\n    match o { Some(r) => { discard r.close(); }, None => {} }\n    yield();\n    1\n}\nfn main() with Foreign[Handles], Spawn, Suspend {\n    let a = spawn held();\n    yield();\n    cancel(a);\n    yield();\n    print(\"live\", handles_live(), \"closed\", handles_closed())\n}\n";
    let out = sanitized_handles_run("ffi_b1_close_then_cancel", closed_first);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "live 0 closed 1\n", "{}", report(&out));
    clean_of_sanitizer_reports(&out);
}

#[test]
fn b1028_ctype_rejects_padding_member_and_wrong_field_kind() {
    let header = "\
#include <stdint.h>\n\
#include <stdbool.h>\n\
typedef struct { int32_t a; int32_t b; int64_t c; } cm_pad_pair_t;\n\
typedef struct { int64_t f; int64_t tag; } cm_flt_pair_t;\n\
typedef struct { uint8_t flag; int64_t tag; } cm_bool_pair_t;\n\
typedef struct { double n; int64_t tag; } cm_int_pair_t;\n\
typedef struct { bool b; int64_t tag; } cm_byte_pair_t;\n\
typedef struct { int32_t a; int64_t c; double f; bool flag; } cm_good_t;\n\
cm_pad_pair_t cm_mk_pad(void);\n\
cm_flt_pair_t cm_mk_flt(void);\n\
cm_bool_pair_t cm_mk_bool(void);\n\
cm_int_pair_t cm_mk_int(void);\n\
cm_byte_pair_t cm_mk_byte(void);\n\
cm_good_t cm_mk_good(void);\n";
    let shim = "\
#include \"vendor/cm_case.h\"\n\
cm_pad_pair_t cm_mk_pad(void) { return (cm_pad_pair_t){ 1, 2, 3 }; }\n\
cm_flt_pair_t cm_mk_flt(void) { return (cm_flt_pair_t){ 1, 2 }; }\n\
cm_bool_pair_t cm_mk_bool(void) { return (cm_bool_pair_t){ 1, 2 }; }\n\
cm_int_pair_t cm_mk_int(void) { return (cm_int_pair_t){ 1.0, 2 }; }\n\
cm_byte_pair_t cm_mk_byte(void) { return (cm_byte_pair_t){ true, 2 }; }\n\
cm_good_t cm_mk_good(void) { return (cm_good_t){ 7, 42, 2.5, true }; }\n";
    let toml = "[foreign.Shim]\nlink = \"c\"\nheader = \"vendor/cm_case.h\"\nc_sources = [\"cm_case.c\"]\n";

    let bad_cases = [
        (
            "b1028_pad",
            "@repr(c, ctype: \"cm_pad_pair_t\")\nstruct PadPair { a: Int32, c: Int }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_pad\")\nfn mk(): PadPair with Foreign[Shim];\nfn main() with Foreign[Shim] { print(mk().c); }\n",
            &["PadPair", "missing-field-initializers"][..],
        ),
        (
            "b1028_float_vs_int64",
            "@repr(c, ctype: \"cm_flt_pair_t\")\nstruct FltPair { f: Float, tag: Int }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_flt\")\nfn mk(): FltPair with Foreign[Shim];\nfn main() with Foreign[Shim] { print(mk().tag); }\n",
            &["FltPair", "static assertion failed"][..],
        ),
        (
            "b1028_bool_vs_uint8",
            "@repr(c, ctype: \"cm_bool_pair_t\")\nstruct BoolPair { flag: Bool, tag: Int }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_bool\")\nfn mk(): BoolPair with Foreign[Shim];\nfn main() with Foreign[Shim] { print(mk().tag); }\n",
            &["BoolPair", "static assertion failed"][..],
        ),
        (
            "b1028_int_vs_double",
            "@repr(c, ctype: \"cm_int_pair_t\")\nstruct IntPair { n: Int, tag: Int }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_int\")\nfn mk(): IntPair with Foreign[Shim];\nfn main() with Foreign[Shim] { print(mk().n); }\n",
            &["IntPair", "static assertion failed"][..],
        ),
        (
            "b1028_int8_vs_bool",
            "@repr(c, ctype: \"cm_byte_pair_t\")\nstruct BytePair { b: Int8, tag: Int }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_byte\")\nfn mk(): BytePair with Foreign[Shim];\nfn main() with Foreign[Shim] { print(mk().tag); }\n",
            &["BytePair", "static assertion failed"][..],
        ),
    ];

    for (name, prog, needles) in bad_cases {
        let dir = case(name, toml, prog, shim);
        std::fs::create_dir_all(dir.join("vendor")).unwrap();
        std::fs::write(dir.join("vendor/cm_case.h"), header).unwrap();
        let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(60));
        assert_eq!(lw.status.code(), Some(0), "{name} lock-write:\n{}", report(&lw));
        let inc = format!("-I{}", dir.display());
        let out = run_in(&dir, &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", inc.as_str())], scaled(300));
        assert_ne!(out.status.code(), Some(0), "{name}: expected cc failure\n{}", report(&out));
        let err = text(&out.stderr);
        for n in needles {
            assert!(err.contains(n), "{name}: missing `{n}` in stderr:\n{}", report(&out));
        }
    }

    let good_prog = "@repr(c, ctype: \"cm_good_t\")\nstruct Good { a: Int32, c: Int, f: Float, flag: Bool }\n@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_mk_good\")\nfn mk(): Good with Foreign[Shim];\nfn main() with Foreign[Shim] { let g = mk(); print(g.c, g.f, g.flag); }\n";
    let dir = case("b1028_good", toml, good_prog, shim);
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(dir.join("vendor/cm_case.h"), header).unwrap();
    let lw = run_in(&dir, &["--lock-write", "."], &[], scaled(60));
    assert_eq!(lw.status.code(), Some(0), "b1028_good lock-write:\n{}", report(&lw));
    let inc = format!("-I{}", dir.display());
    let out = run_in(&dir, &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", inc.as_str())], scaled(300));
    assert_eq!(out.status.code(), Some(0), "b1028_good:\n{}", report(&out));
    assert_eq!(text(&out.stdout), "42 2.5 true\n", "{}", report(&out));
}

#[test]
fn b1033_close_on_temporary_resource_and_foreign_handle() {
    // 1. Foreign handle temporary (`discard mk_h().close()`) closes exactly once under ASan/UBSan/LSan.
    let program = "\
enum CloseErr { Failed }
impl Error for CloseErr { code: \"E_CLOSE\", retryable: false, personal: false }

@foreign(lib: Shim, reason: \"allocates\", closes: cm_close_h)
resource type H closes CloseErr { }

@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_open_count\")
fn open_count(): Int with Foreign[Shim];

@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_close_count\")
fn close_count(): Int with Foreign[Shim];

@foreign(lib: Shim, reason: \"allocates\", symbol: \"cm_open_h\")
fn mk_h(): H with Foreign[Shim];

fn test_host(path: Str): Result[IoError, Int] with Disk {
    discard file_create(path)?.close();
    Ok(7)
}

fn main() with Foreign[Shim], Disk {
    discard mk_h().close();
    let r = match test_host(\"b1033_tmp.bin\") { Ok(n) => n, Err(_) => -1 };
    print(open_count(), close_count(), r);
}
";
    let shim = "\
#include <stdlib.h>
#include <stdint.h>
static int64_t g_open = 0, g_close = 0;
void *cm_open_h(void) { g_open++; return malloc(8); }
void cm_close_h(void *p) { if (p) { g_close++; free(p); } }
int64_t cm_open_count(void) { return g_open; }
int64_t cm_close_count(void) { return g_close; }
";
    let dir = case("b1033_temp_close", LIBC_AND_SHIM, program, shim);
    let out = run_in(&dir, &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    let _ = std::fs::remove_file(dir.join("b1033_tmp.bin"));
    assert_eq!(out.status.code(), Some(0), "b1033:\n{}", report(&out));
    assert_eq!(text(&out.stdout), "1 1 7\n", "{}", report(&out));
    clean_of_sanitizer_reports(&out);
}

#[test]
fn b1034_repr_c_field_named_like_c_macro_linux_compiles() {
    let program = "\
@repr(c)
struct LinuxPair { linux: Int32, unix: Int }

@foreign(lib: Shim, reason: \"pure\", symbol: \"cm_bump_linux\")
fn bump(p: LinuxPair): LinuxPair with Foreign[Shim] {
    LinuxPair { linux: p.linux + 1, unix: p.unix + 2 }
}

fn main() with Foreign[Shim] {
    let p = LinuxPair { linux: 40, unix: 5 };
    let q = bump(p);
    print(q.linux, q.unix);
}
";
    let shim = "\
#include <stdint.h>
typedef struct { int32_t f_linux; int64_t f_unix; } cm_repr_LinuxPair;
cm_repr_LinuxPair cm_bump_linux(cm_repr_LinuxPair p) {
    return (cm_repr_LinuxPair){ .f_linux = p.f_linux + 1, .f_unix = p.f_unix + 2 };
}
";
    let dir = case("b1034_linux_macro", LIBC_AND_SHIM, program, shim);
    let interp = run_in(&dir, &["main.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "b1034 interp:\n{}", report(&interp));
    let cflags = format!("{SAN_FLAGS} -Dlinux=1 -Dunix=1 -Wall -Werror");
    let out = run_in(&dir, &["--run-c", "main.cm"], &[("CAIMAN_CFLAGS", cflags.as_str()), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(out.status.code(), Some(0), "b1034 --run-c:\n{}", report(&out));
    assert_eq!(text(&out.stdout), text(&interp.stdout), "{}", report(&out));
    assert_eq!(text(&out.stdout), "41 7\n", "{}", report(&out));
    clean_of_sanitizer_reports(&out);
}

/// B-2124: `ldiv` (stdlib.h) and `crc32_z` (zlib.h) bindings compile and run directly against the system/library headers
/// without any macOS-only wrapper header (`-I tools/macos/include` omitted).
#[test]
fn b2124_ldiv_and_crc32_z_compile_without_wrapper_headers() {
    let dir = repo().join("scratch").join("ffi_handles").join("b2124_no_wrappers");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let cc_bin = if cfg!(target_os = "macos") && Path::new("/opt/homebrew/opt/llvm/bin/clang").is_file() {
        "/opt/homebrew/opt/llvm/bin/clang"
    } else if cfg!(target_os = "macos") {
        "/usr/bin/cc"
    } else {
        "cc"
    };

    // 1. `ldiv` (`tests/ffi_abi/main.cm` + `cm_abi.c`, linked with `-lz`)
    let mut abi_emit = Command::new(BIN);
    abi_emit.args(["--emit-c", "main.cm"]).current_dir(abi_dir());
    let abi_c_out = output_within(&mut abi_emit, scaled(120), "emit-c ffi_abi").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(abi_c_out.status.code(), Some(0), "{}", report(&abi_c_out));
    let abi_c = dir.join("ffi_abi.c");
    let abi_bin = dir.join("ffi_abi");
    std::fs::write(&abi_c, &abi_c_out.stdout).expect("write ffi_abi.c");
    let mut abi_cc = Command::new(cc_bin);
    abi_cc
        .args(["-O1", "-g", "-Wall", "-Wextra", "-o"])
        .arg(&abi_bin)
        .arg(&abi_c)
        .arg(abi_dir().join("cm_abi.c"))
        .args(["-lz", "-lm"]);
    let abi_cc_out = output_within(&mut abi_cc, scaled(120), "cc ffi_abi without wrapper headers").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(abi_cc_out.status.code(), Some(0), "ffi_abi compile failed without wrappers:\n{}", report(&abi_cc_out));
    let abi_run = output_within(&mut Command::new(&abi_bin), scaled(60), "run ffi_abi").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(abi_run.status.code(), Some(0), "{}", report(&abi_run));
    let abi_expected = std::fs::read_to_string(abi_dir().join("main.expected")).expect("ffi_abi/main.expected");
    assert_eq!(text(&abi_run.stdout), abi_expected);

    // 2. `crc32_z` (`tests/ffi/ffi.cm` + `cm_getrandom.c`, linked with `-lz -lm`)
    let ffi_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/ffi");
    let mut ffi_emit = Command::new(BIN);
    ffi_emit.args(["--emit-c", "ffi.cm"]).current_dir(&ffi_dir);
    let ffi_c_out = output_within(&mut ffi_emit, scaled(120), "emit-c tests/ffi/ffi.cm").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ffi_c_out.status.code(), Some(0), "{}", report(&ffi_c_out));
    let ffi_c = dir.join("ffi.c");
    let ffi_bin = dir.join("ffi");
    std::fs::write(&ffi_c, &ffi_c_out.stdout).expect("write ffi.c");
    let mut ffi_cc = Command::new(cc_bin);
    ffi_cc
        .args(["-O1", "-g", "-Wall", "-Wextra", "-o"])
        .arg(&ffi_bin)
        .arg(&ffi_c)
        .arg(ffi_dir.join("cm_getrandom.c"))
        .args(["-lz", "-lm"]);
    let ffi_cc_out = output_within(&mut ffi_cc, scaled(120), "cc ffi without wrapper headers").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ffi_cc_out.status.code(), Some(0), "ffi compile failed without wrappers:\n{}", report(&ffi_cc_out));
    let ffi_run = output_within(&mut Command::new(&ffi_bin), scaled(60), "run ffi").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ffi_run.status.code(), Some(0), "{}", report(&ffi_run));
    assert_eq!(text(&ffi_run.stdout), "3421780262\ncos ok\n16\n");
}
