//! Lane 492 (B-473 first slice): the C runtime frees a channel when its last holder is gone, for the two holds a loop of channels
//! has everywhere: the `let` binding of the channel and the argument of a `spawn`. A channel held in any other way (a field, an
//! `Option`, a returned value, a send payload, a block tail) is not counted and stays allocated until exit, as before.
//!
//! * `live_*`  (C1): the live blocks at exit at n=200 and n=400 of a loop that makes a channel per turn equal each other and the
//!   channel-free twin's.
//! * `pin_*`   (C1): the positions that are not counted keep the live blocks the base measured (labelled; they pass on the base).
//! * `san_*`   (C2): every c492 program prints the same lines on the interpreter, the MIR executor and C (-O0 and -O2 under
//!   AddressSanitizer and UndefinedBehaviorSanitizer, no report, no leak), and its scheduler trace is the trace of the same
//!   compiler with the counts switched off (`CAIMAN_CHAN_COUNT=0`), line for line but for the `stats:` line.
//!
//! Generated files go to `scratch/leak_492/` at the repository root (git-ignored).

// diff-model: rt_chan_hold rt_chan_release rt_chan_free_counted rt_task_hold rt_release_held
// (the c492 programs run on the interpreter, the MIR executor and C under both sanitizers: the hold and release the compiler emits at a
// `let` and at a spawn, and the runtime's free, are exactly what those runs exercise)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    common::private_dir(&root().join("../scratch/leak_492"), "run")
}

fn programs() -> PathBuf {
    root().join("tests/programs")
}

/// The c492 programs, by file name, in order.
fn c492() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(programs()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("c492_") && p.extension().map_or(false, |e| e == "cm")).collect();
    v.sort();
    v
}

/// Emits the C of `cm` (with `env` set) into `<stem>.c`.
fn emit(stem: &str, cm: &Path, env: &[(&str, &str)]) -> PathBuf {
    let c = scratch().join(format!("{stem}.c"));
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").envs(env.iter().copied()).arg("--emit-c").arg(cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(o.status.success(), "{stem}: --emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
    c
}

fn gcc(stem: &str, c: &Path, flags: &[&str]) -> PathBuf {
    let bin = scratch().join(stem);
    let o = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("run gcc");
    assert!(o.status.success(), "{stem}: gcc failed: {}", String::from_utf8_lossy(&o.stderr));
    bin
}

/// The value of `key` on the `stats:` line.
fn stat(stderr: &str, key: &str) -> u64 {
    let line = stderr.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("no stats line in: {stderr}"));
    let pat = format!(" {key}=");
    line.split(&pat).nth(1).and_then(|r| r.split(' ').next()).unwrap_or_else(|| panic!("no key {key} in: {line}")).parse().unwrap()
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Live blocks at exit of a program text (with `let n = 200;` replaced by `n`), C via gcc -O2, CAIMAN_TRACE=on CAIMAN_STATS=1; also
/// the stdout and the number of channels freed.
fn measure(name: &str, n: u32) -> (u64, u64, String) {
    let text = fs::read_to_string(programs().join(format!("{name}.cm"))).unwrap().replace("let n = 200;", &format!("let n = {n};"));
    // Every call writes files of its own (two tests measure the same twin at the same time: a shared path is ETXTBSY, lane 503).
    let stem = format!("{name}_{n}_{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let cm = scratch().join(format!("{stem}.cm"));
    fs::write(&cm, text).unwrap();
    let c = emit(&stem, &cm, &[]);
    let bin = gcc(&stem, &c, &["-O2", "-Wall", "-Werror"]);
    let out: Output = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name}: the program failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    for f in [&cm, &c, &bin] {
        let _ = fs::remove_file(f);
    }
    (stat(&err, "live"), stat(&err, "chans_freed"), String::from_utf8_lossy(&out.stdout).to_string())
}

/// C1: the loop's live blocks at n=200 and n=400 are equal to each other and to the twin's (and the twin's own two are equal).
fn flat(name: &str, twin: &str) {
    let (a200, f200, o200) = measure(name, 200);
    let (a400, f400, o400) = measure(name, 400);
    let (t200, _, tout200) = measure(twin, 200);
    let (t400, _, _) = measure(twin, 400);
    assert_eq!(t200, t400, "the twin {twin} is not flat: {t200} at 200, {t400} at 400");
    assert_eq!(a200, t200, "{name}: live {a200} at n=200 (chans_freed {f200}), the twin {twin} reads {t200}");
    assert_eq!(a400, t400, "{name}: live {a400} at n=400 (chans_freed {f400}), the twin {twin} reads {t400}");
    assert!(o200.contains("done") && o400.contains("done"), "{name}: no done line: {o200} / {o400}");
    assert!(tout200.contains("done"), "{twin}: no done line: {tout200}");
}

#[test]
fn live_01_spawn_cancel_main() {
    flat("leak492_01_spawn_cancel_main", "leak492_t01_spawn_cancel_twin");
}

#[test]
fn live_02_alone_main() {
    flat("leak492_02_alone_main", "leak492_t02_yield_twin");
}

#[test]
fn live_03_send_main() {
    flat("leak492_03_send_main", "leak492_t02_yield_twin");
}

#[test]
fn live_04_driver_spawn_cancel() {
    flat("leak492_04_driver_spawn_cancel", "leak492_t04_driver_twin");
}

#[test]
fn live_05_send_join() {
    flat("leak492_05_send_join", "leak492_t05_join_twin");
}

#[test]
fn live_06_copy() {
    flat("leak492_06_copy", "leak492_t01_spawn_cancel_twin");
}

#[test]
fn live_07_try_exit() {
    flat("leak492_07_try_exit", "leak492_t07_try_twin");
}

#[test]
fn live_08_break_exit() {
    flat("leak492_08_break_exit", "leak492_t08_break_twin");
}

#[test]
fn live_09_blocked_sender() {
    flat("leak492_09_blocked_sender", "leak492_t09_blocked_sender_twin");
}

#[test]
fn live_10_bytes_buffered() {
    flat("leak492_10_bytes_buffered", "leak492_t02_yield_twin");
}

/// B-473: the formerly-pinned positions now refcount channels uniformly and free every channel once its last holder drops,
/// keeping live blocks flat at n=200 and n=400 across both AST-C (`--emit-c`) and MIR-C (`--emit-c --from-mir`).
fn emit_mode(stem: &str, cm: &Path, from_mir: bool, env: &[(&str, &str)]) -> PathBuf {
    let c = scratch().join(format!("{stem}.c"));
    let mut args = vec!["--emit-c"];
    if from_mir {
        args.push("--from-mir");
    }
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").envs(env.iter().copied()).args(&args).arg(cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(o.status.success(), "{stem}: --emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
    c
}

fn measure_mode(name: &str, n: u32, from_mir: bool) -> (u64, u64, String) {
    let text = fs::read_to_string(programs().join(format!("{name}.cm"))).unwrap().replace("let n = 200;", &format!("let n = {n};"));
    let stem = format!("{name}_{n}_{}_{}", if from_mir { "mir" } else { "ast" }, NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let cm = scratch().join(format!("{stem}.cm"));
    fs::write(&cm, text).unwrap();
    let c = emit_mode(&stem, &cm, from_mir, &[]);
    let bin = gcc(&stem, &c, &["-O2", "-Wall", "-Werror"]);
    let out: Output = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name}: the program failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    for f in [&cm, &c, &bin] {
        let _ = fs::remove_file(f);
    }
    (stat(&err, "live"), stat(&err, "chans_freed"), String::from_utf8_lossy(&out.stdout).to_string())
}

fn counted_pin(name: &str, freed200: u64, freed400: u64) {
    let mut outs = Vec::new();
    for from_mir in [false, true] {
        let label = if from_mir { "MIR-C" } else { "AST-C" };
        let (a200, f200, o200) = measure_mode(name, 200, from_mir);
        let (a400, f400, o400) = measure_mode(name, 400, from_mir);
        assert_eq!(a200, a400, "{name} ({label}): live grew from {a200} at n=200 to {a400} at n=400");
        assert_eq!(a200, 6, "{name} ({label}): expected flat baseline 6 live blocks, got {a200}");
        assert_eq!((f200, f400), (freed200, freed400), "{name} ({label}): freed channels ({f200}, {f400}) != ({freed200}, {freed400})");
        assert!(o200.contains("step ") && o400.contains("step "), "{name} ({label}): missing trace output");
        outs.push((o200, o400));
    }
    assert_eq!(outs[0], outs[1], "{name}: AST-C and MIR-C trace output differ");
}

#[test]
fn pin_01_struct_field() {
    counted_pin("c492_pin_01_struct_field", 200, 400);
}

#[test]
fn pin_02_option() {
    counted_pin("c492_pin_02_option", 200, 400);
}

#[test]
fn pin_03_returned_by_helper() {
    counted_pin("c492_pin_03_returned_by_helper", 200, 400);
}

#[test]
fn pin_04_sent_as_payload() {
    counted_pin("c492_pin_04_sent_as_payload", 400, 800);
}

#[test]
fn pin_05_block_tail() {
    counted_pin("c492_pin_05_block_tail", 200, 400);
}

#[test]
fn pin_06_returned_to_a_worker_that_outlives_the_scope() {
    counted_pin("c492_pin_06_worker_outlives", 3, 3);
}

#[test]
fn pin_07_conditional_creation() {
    counted_pin("c492_pin_07_conditional_creation", 200, 400);
}

fn check_b473_program(stem: &str, src_fn: impl Fn(u32) -> String, freed200: u64, freed400: u64, expected_200: &str) {
    let mut results = Vec::new();
    for from_mir in [false, true] {
        let label = if from_mir { "MIR-C" } else { "AST-C" };
        let run_n = |n: u32| -> (u64, u64, String) {
            let tag = format!("{stem}_{n}_{}_{}", if from_mir { "mir" } else { "ast" }, NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
            let cm = scratch().join(format!("{tag}.cm"));
            fs::write(&cm, src_fn(n)).unwrap();
            let c = emit_mode(&tag, &cm, from_mir, &[]);
            let bin = gcc(&tag, &c, &["-O2", "-Wall", "-Werror"]);
            let out = Command::new(&bin).env_remove("CAIMAN_TRACE").env("CAIMAN_STATS", "1").output().expect("run");
            assert!(out.status.success(), "{stem} ({label}): failed: {}", String::from_utf8_lossy(&out.stderr));
            let err = String::from_utf8_lossy(&out.stderr).to_string();
            let mut san_flags = vec!["-O0"];
            san_flags.extend_from_slice(SAN);
            let sbin = gcc(&format!("{tag}_san"), &c, &san_flags);
            let srun = run_c(&sbin, &[]);
            assert_clean(stem, label, &srun);
            assert!(srun.status.success(), "{stem} ({label} ASan): exit {:?}", srun.status.code());
            assert_eq!(txt(&srun), txt(&out), "{stem} ({label}): sanitized stdout mismatch");
            for f in [&cm, &c, &bin, &sbin] {
                let _ = fs::remove_file(f);
            }
            (stat(&err, "live"), stat(&err, "chans_freed"), txt(&out))
        };
        let (a200, f200, o200) = run_n(200);
        let (a400, f400, o400) = run_n(400);
        assert_eq!(a200, 6, "{stem} ({label}): expected live=6 at n=200, got {a200}");
        assert_eq!(a400, 6, "{stem} ({label}): expected live=6 at n=400, got {a400}");
        assert_eq!((f200, f400), (freed200, freed400), "{stem} ({label}): freed ({f200}, {f400}) != ({freed200}, {freed400})");
        assert_eq!(o200.trim(), expected_200, "{stem} ({label}): stdout");
        results.push((o200, o400));
    }
    let cm = scratch().join(format!("{stem}_interp.cm"));
    fs::write(&cm, src_fn(200)).unwrap();
    let interp = Command::new(BIN).arg(&cm).output().unwrap();
    let mir = Command::new(BIN).arg("--run-mir").arg(&cm).output().unwrap();
    let _ = fs::remove_file(&cm);
    assert_eq!(txt(&interp).trim(), expected_200);
    assert_eq!(txt(&mir).trim(), expected_200);
    assert_eq!(results[0].0.trim(), expected_200);
    assert_eq!(results[1].0.trim(), expected_200);
}

#[test]
fn b473_enum_result_vec_pair_and_cell_channels_free_on_both_c_backends() {
    check_b473_program(
        "b473_enum_result",
        |n| format!(r#"
enum AppError {{ Bad }}
impl Error for AppError {{ code: "E_APP", retryable: false, personal: false }}
enum ChanChoice {{ One(Channel[Int]), Pair(Channel[Int], Channel[Int]), Empty }}
fn mk_choice(flag: Bool): Result[AppError, ChanChoice] with Suspend {{
    if flag {{ Ok(ChanChoice::One(channel(1, Block))) }} else {{ Ok(ChanChoice::Pair(channel(1, Block), channel(1, Block))) }}
}}
pub fn main() with Suspend {{
    var sum = 0;
    var i = 0;
    while i < {n} {{
        match mk_choice(true) {{
            Ok(ch) => {{
                match ch {{
                    ChanChoice::One(c) => {{ discard send(c, i); sum = sum + recv(c); }},
                    _ => {{}},
                }}
            }},
            Err(_) => {{}},
        }}
        i = i + 1;
    }}
    print(sum);
}}
"#),
        200,
        400,
        "19900",
    );

    check_b473_program(
        "b473_let_pair",
        |n| format!(r#"
pub fn main() with Suspend {{
    var sum = 0;
    var i = 0;
    while i < {n} {{
        let (tx, rx) = channel(1, Block);
        discard send(tx, 3);
        sum = sum + recv(rx);
        i = i + 1;
    }}
    print(sum);
}}
"#),
        200,
        400,
        "600",
    );

    check_b473_program(
        "b473_cell_arena",
        |n| format!(r#"
struct Holder {{ c: Cell[Channel[Int]] }}
pub fn main() with Suspend {{
    var sum = 0;
    var i = 0;
    while i < {n} {{
        arena a {{
            let h = Holder.new_in(a, c: channel(1, Block));
            let c2 = channel(1, Block);
            h.c.set(c2);
            discard send(h.c.get(), 1);
            sum = sum + recv(c2);
        }}
        i = i + 1;
    }}
    print(sum);
}}
"#),
        400,
        800,
        "200",
    );
}

#[test]
fn b473_cyclic_chan_box_is_safe_under_sanitizers_on_both_c_backends() {
    let src = r#"
struct ChanBox { next: Option[Channel[ChanBox]] }
pub fn main() with Suspend {
    var i = 0;
    while i < 20 {
        let ch = channel(1, Block);
        discard send(ch, ChanBox { next: Some(ch) });
        i = i + 1;
    }
    print(i);
}
"#;
    let cm = scratch().join("b473_cycle.cm");
    fs::write(&cm, src).unwrap();
    for from_mir in [false, true] {
        let label = if from_mir { "MIR-C" } else { "AST-C" };
        let c = emit_mode(if from_mir { "b473_cycle_mir" } else { "b473_cycle_ast" }, &cm, from_mir, &[]);
        let mut flags = vec!["-O2"];
        flags.extend_from_slice(SAN);
        let bin = gcc(if from_mir { "b473_cycle_mir" } else { "b473_cycle_ast" }, &c, &flags);
        let run = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
        assert_clean("b473_cycle", label, &run);
        assert!(run.status.success(), "b473_cycle ({label}): {:?}", run.status.code());
        assert_eq!(txt(&run).trim(), "20");
        let _ = fs::remove_file(&c);
        let _ = fs::remove_file(&bin);
    }
    let _ = fs::remove_file(&cm);
}

#[test]
fn b2225_enum_and_vec_str_channel_positions_are_flat() {
    check_b473_program(
        "b2225_enum_payload_chan",
        |n| format!(r#"
enum Wrap {{ Hold(Channel[Int]), Empty }}
fn worker(w: Wrap): Int with Suspend {{
    match w {{ Wrap::Hold(c) => recv(c), Wrap::Empty => 0 }}
}}
pub fn main() with Spawn, Suspend {{
    var i = 0;
    var s = 0;
    while i < {n} {{
        let c = channel(1, Block);
        let h = spawn worker(Wrap::Hold(c.clone()));
        discard send(c, i);
        s = s + h.join();
        i = i + 1;
    }}
    print("s", s)
}}
"#),
        200,
        400,
        "s 19900",
    );

    check_b473_program(
        "b2225_channel_vec_str_per_iter",
        |n| format!(r#"
pub fn main() with Suspend {{
    var i = 0;
    while i < {n} {{
        let ch = channel(2, Block);
        let v: Vec[Str] = [int_str(i), "b"];
        discard send(ch, v);
        let got = recv(ch);
        i = i + vec_len(got) - 1;
    }}
    print("done", i)
}}
"#),
        200,
        400,
        "done 200",
    );

    for mir_opt in ["0", "1"] {
        let src_fn = |n: u32| format!(r#"
pub fn main() with Suspend {{
    var i = 0;
    var acc = 0;
    while i < {n} {{
        var vs: Vec[Str] = vec_fill(2, int_str(i));
        let keep = int_str(i + 3);
        vec_push(vs, int_str(i + 1));
        vec_push(vs, keep);
        vs[0] = int_str(i + 2);
        vs[1] = keep;
        let l_sl = {{ let sl = slice(vs, 1, 2); len(sl[0]) }};
        let _p = vec_pop(vs);
        acc = acc + l_sl + len(keep);
        vec_clear(vs);
        i = i + 1;
    }}
    print("ok", i, acc > 0)
}}
"#);
        let cm = scratch().join(format!("b2225_vec_str_mut_{mir_opt}.cm"));
        fs::write(&cm, src_fn(200)).unwrap();
        let c = scratch().join(format!("b2225_vec_str_mut_{mir_opt}.c"));
        let emit = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", mir_opt)
            .args(["--emit-c", "--from-mir"])
            .arg(&cm)
            .arg("-o")
            .arg(&c)
            .output()
            .expect("emit");
        assert!(emit.status.success(), "b2225_vec_str_mut MIR-O{mir_opt}: {}", String::from_utf8_lossy(&emit.stderr));
        for opt in ["-O0", "-O2"] {
            let mut flags = vec![opt];
            flags.extend_from_slice(SAN);
            let bin = gcc(&format!("b2225_vec_str_mut_{mir_opt}_{opt}"), &c, &flags);
            let srun = run_c(&bin, &[]);
            assert_clean("b2225_vec_str_mut", &format!("MIR-O{mir_opt} {opt}"), &srun);
            assert!(srun.status.success());
            assert_eq!(txt(&srun).trim(), "ok 200 true");
            let _ = fs::remove_file(&bin);
        }
        let _ = fs::remove_file(&c);
        let _ = fs::remove_file(&cm);
    }

    check_b473_program(
        "b2225_vec_str_mutators_and_slice",
        |n| format!(r#"
pub fn main() with Suspend {{
    var i = 0;
    var acc = 0;
    while i < {n} {{
        var vs: Vec[Str] = vec_fill(2, int_str(i));
        let keep = int_str(i + 3);
        vec_push(vs, int_str(i + 1));
        vec_push(vs, keep);
        vs[0] = int_str(i + 2);
        vs[1] = keep;
        let l_sl = {{ let sl = slice(vs, 1, 2); len(sl[0]) }};
        let _p = vec_pop(vs);
        acc = acc + l_sl + len(keep);
        vec_clear(vs);
        i = i + 1;
    }}
    print("ok", i, acc > 0)
}}
"#),
        0,
        0,
        "ok 200 true",
    );
}

const SAN: &[&str] = &["-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-Wall", "-Werror"];

fn run_c(bin: &Path, env: &[(&str, &str)]) -> Output {
    Command::new(bin).env_remove("CAIMAN_TRACE").env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STACK_MB", "1024").envs(env.iter().copied()).output().expect("run the program")
}

/// The stdout of a run as text.
fn txt(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// Everything a run wrote under CAIMAN_TRACE=on (the trace lines go to stdout, the `abandoned at exit` and deadlock lines with them),
/// without the `stats:` line of stderr.
fn trace(o: &Output) -> String {
    let err = String::from_utf8_lossy(&o.stderr);
    format!("{}\n--stderr--\n{}", txt(o), err.lines().filter(|l| !l.starts_with("stats:")).collect::<Vec<_>>().join("\n"))
}

fn assert_clean(name: &str, what: &str, o: &Output) {
    let e = String::from_utf8_lossy(&o.stderr);
    assert!(!e.contains("runtime error: ") && !e.contains("AddressSanitizer") && !e.contains("LeakSanitizer"), "{name} {what}: sanitizer report: {}", e.lines().take(8).collect::<Vec<_>>().join("\n"));
}

/// C2: the three engines print the same, and C is clean at `opt`.
fn san_at(opt: &str) {
    for p in c492() {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let interp = Command::new(BIN).arg(&p).output().unwrap();
        let mir = Command::new(BIN).arg("--run-mir").arg(&p).output().unwrap();
        assert_eq!((txt(&interp), interp.status.code()), (txt(&mir), mir.status.code()), "{name}: the MIR executor differs from the interpreter");
        let stem = format!("{name}_san{opt}");
        let c = emit(&stem, &p, &[]);
        let mut flags = vec![opt];
        flags.extend_from_slice(SAN);
        let bin = gcc(&stem, &c, &flags);
        let run = run_c(&bin, &[]);
        assert_clean(&name, opt, &run);
        assert_eq!((txt(&run), run.status.code()), (txt(&interp), interp.status.code()), "{name} {opt}: C differs from the interpreter");
        let _ = fs::remove_file(&c);
        let _ = fs::remove_file(&bin);
    }
}

#[test]
fn san_o0_three_engines_and_sanitizers() {
    san_at("-O0");
}

#[test]
fn san_o2_three_engines_and_sanitizers() {
    san_at("-O2");
}

/// C2: the scheduler trace (and the `abandoned at exit` and deadlock lines) of every c492 program is that of the same compiler with
/// the counts switched off, which is the trace the runtime wrote before the lane (`CAIMAN_CHAN_COUNT=0` makes every site uncounted).
#[test]
fn san_trace_equals_the_uncounted_trace() {
    for p in c492() {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let on = emit(&format!("{name}_on"), &p, &[]);
        let off = emit(&format!("{name}_off"), &p, &[("CAIMAN_CHAN_COUNT", "0")]);
        let bon = gcc(&format!("{name}_on"), &on, &["-O2", "-Wall", "-Werror"]);
        let boff = gcc(&format!("{name}_off"), &off, &["-O2", "-Wall", "-Werror"]);
        let a = Command::new(&bon).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().unwrap();
        let b = Command::new(&boff).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().unwrap();
        assert_eq!(trace(&a), trace(&b), "{name}: the trace differs when the channels are counted");
        assert_eq!(a.status.code(), b.status.code(), "{name}: exit status differs when the channels are counted");
        for f in [&on, &off, &bon, &boff] {
            let _ = fs::remove_file(f);
        }
    }
}

/// C2 (seeded runs): the seeded C schedule prints what the interpreter prints for the same seed, with the counts on.
#[test]
fn san_seeded_runs() {
    for p in c492() {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let stem = format!("{name}_seed");
        let c = emit(&stem, &p, &[]);
        let mut flags = vec!["-O2"];
        flags.extend_from_slice(SAN);
        let bin = gcc(&stem, &c, &flags);
        for seed in ["1", "2", "3", "4"] {
            // A seeded interpreter run prints the whole trace, then a `trace-hash:` line; the C run prints the trace with CAIMAN_TRACE=on.
            let interp = Command::new(BIN).args(["--seed", seed]).arg(&p).output().unwrap();
            let run = run_c(&bin, &[("CAIMAN_SEED", seed), ("CAIMAN_TRACE", "on")]);
            assert_clean(&name, &format!("seed {seed}"), &run);
            let want: String = txt(&interp).lines().filter(|l| !l.starts_with("trace-hash:")).collect::<Vec<_>>().join("\n");
            let got: String = txt(&run).lines().collect::<Vec<_>>().join("\n");
            assert_eq!((got, run.status.code()), (want, interp.status.code()), "{name} seed {seed}: C differs from the interpreter");
        }
        let _ = fs::remove_file(&c);
        let _ = fs::remove_file(&bin);
    }
}

/// F-1 regression: unused `rc_own` params (never read in `FnGen::lty`) must still release on `Return`,
/// control-flow `rc_edge_drops` (tail recursion / early exit), and cancelled worker `_drop`.
#[test]
fn unused_rc_own_params_release_on_return_edge_and_cancel() {
    check_b473_program(
        "unused_param_fn",
        |n| format!(r#"
fn unused_param_fn(ch: Channel[Int], s: Str, opt: Option[Channel[Int]], x: Int): Int {{ x + 1 }}
pub fn main() {{
    var i = 0;
    var acc = 0;
    while i < {n} {{
        let c1: Channel[Int] = channel(1, Block);
        let c2: Channel[Int] = channel(1, Block);
        acc = acc + unused_param_fn(c1, int_str(i) + "_u", Some(c2), i);
        i = i + 1;
    }}
    print("unused", acc)
}}
"#),
        400,
        800,
        "unused 20100",
    );

    check_b473_program(
        "tail_unused",
        |n| format!(r#"
fn tail_unused(ch: Channel[Int], k: Int): Int {{
    if k == 0 {{ 0 }} else {{ tail_unused(ch, k - 1) }}
}}
pub fn main() {{
    var i = 0;
    var acc = 0;
    while i < {n} {{
        let c: Channel[Int] = channel(1, Block);
        acc = acc + tail_unused(c, 3);
        i = i + 1;
    }}
    print("tail", acc)
}}
"#),
        200,
        400,
        "tail 0",
    );

    check_b473_program(
        "unused_worker_cancel",
        |n| format!(r#"
fn unused_worker(ch: Channel[Int], opt: Option[Channel[Int]], ready: Channel[Int]): Int with Suspend {{
    discard send(ready, 1);
    yield();
    yield();
    7
}}
pub fn main() with Spawn, Suspend {{
    var i = 0;
    var acc = 0;
    while i < {n} {{
        let c1: Channel[Int] = channel(1, Block);
        let c2: Channel[Int] = channel(1, Block);
        let ready: Channel[Int] = channel(1, Block);
        let h = spawn unused_worker(c1, Some(c2), ready);
        acc = acc + recv(ready);
        cancel(h);
        yield();
        i = i + 1;
    }}
    print("cancel", acc)
}}
"#),
        600,
        1200,
        "cancel 200",
    );

    // Also verify MIR-C frees an unused `Str` parameter on a cancelled worker (`live=6` at n=200).
    let cm = scratch().join("unused_worker_str_mir.cm");
    fs::write(&cm, r#"
fn unused_worker_s(s: Str, ready: Channel[Int]): Int with Suspend {
    discard send(ready, 1);
    yield();
    yield();
    7
}
pub fn main() with Spawn, Suspend {
    var i = 0;
    var acc = 0;
    while i < 200 {
        let ready: Channel[Int] = channel(1, Block);
        let h = spawn unused_worker_s(int_str(i) + "_w", ready);
        acc = acc + recv(ready);
        cancel(h);
        yield();
        i = i + 1;
    }
    print("cancel_s", acc)
}
"#).unwrap();
    let c = emit_mode("unused_worker_str_mir", &cm, true, &[]);
    let bin = gcc("unused_worker_str_mir", &c, &["-O2", "-Wall", "-Werror"]);
    let out = Command::new(&bin).env_remove("CAIMAN_TRACE").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "unused_worker_str_mir failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    let (live, freed) = (stat(&err, "live"), stat(&err, "chans_freed"));
    assert_eq!(live, 6, "unused_worker_str_mir (MIR-C): expected live=6, got {live}");
    assert_eq!(freed, 200, "unused_worker_str_mir (MIR-C): expected freed=200, got {freed}");
    assert_eq!(txt(&out).trim(), "cancel_s 200");
    let _ = fs::remove_file(&c);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&cm);
}
