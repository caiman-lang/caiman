//! Lane 537 (BACKLOG B-1292, the goal writer's F2): C frees the value a full `Fail` channel refuses and the value a full `DropNewest` or
//! `DropOldest` channel drops, and gives a counted element's channel share back once.
//!
//! * `live_`: the leak_471.rs method. Each loop program `tests/programs/leak537_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`,
//!   run with `CAIMAN_STATS=1` at n=200 and n=400; its live blocks at exit must be equal for the two counts and equal to its control's
//!   (the resource form has no control in C: its `close()` does not free its Bytes, B-1605, so it is checked flat). LeakSanitizer sees none
//!   of this family (`rt_exit` frees every block), so the live count is the evidence.
//! * `pin_`: shapes that were right on the base and stay right.
//! * `san_`: the C of every leak537 and c537 program (and the tracked channel-policy programs) under `-fsanitize=address,undefined` at -O0
//!   and -O2 with leak detection; stdout equals the interpreter's, no report.
//! * `seed_`: for seeds 1 to 4 the C trace under CAIMAN_SEED and CAIMAN_TRACE=on equals `caiman-proto --seed` without its last
//!   `trace-hash:` line.
//!
//! Generated files go to `scratch/leak_537/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_537");
    fs::create_dir_all(&dir).expect("create scratch/leak_537");
    dir
}

fn program(name: &str) -> PathBuf {
    let p = repo_prototype().join("tests/programs").join(format!("{name}.cm"));
    if p.exists() {
        return p;
    }
    repo_prototype().join("tests/std").join(format!("{name}.cm"))
}

fn within(cmd: &mut Command, what: &str) -> std::process::Output {
    common::output_within(cmd, common::scaled(300), what).unwrap_or_else(|e| panic!("{e}"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit. `tag` is the calling test's
/// name: every generated file name carries it, so two tests that run the same program never write or run the same file in parallel.
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = (fs::remove_file(&c), fs::remove_file(&bin), fs::remove_file(&prog));
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The interpreter's stdout for the program at `src` with its count set to `n` (the lines C must print, minus the trace).
fn interp_lines(src: &Path, tag: &str, name: &str, n: u32) -> String {
    let text = fs::read_to_string(src).expect("read the program");
    let prog = scratch().join(format!("{tag}__{name}_{n}_interp.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let o = within(Command::new(BIN).arg(&prog), "interpreter");
    let _ = fs::remove_file(&prog);
    assert!(o.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// The program lines of a traced C run (`CAIMAN_TRACE=on` prefixes every line with `step N: riverflow M `): what follows ` prints: `.
fn program_lines(traced: &str) -> Vec<String> {
    traced.lines().filter_map(|l| l.find(" prints: ").map(|i| l[i + " prints: ".len()..].to_string())).collect()
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    for (n, out) in [(200u32, &out_small), (400, &out_large)] {
        let want = interp_lines(&program(name), tag, name, n);
        let got = program_lines(out).join("\n");
        assert_eq!(got.trim(), want.trim(), "{name} at n={n}: C prints a different line from the interpreter's");
    }
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// The resource form: flat only (its control leaks the Bytes of a closed resource for B-1605, goal 523).
fn check_flat(tag: &str, name: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}");
    assert_ne!(out_small, out_large);
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    let src = program(name);
    let dir = scratch();
    let interp = Command::new(BIN).arg(&src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
    let _ = (fs::remove_file(&c), fs::remove_file(&bin));
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

// ---- live_ (C1): live blocks at n=200 and n=400, equal to each other and to the control ----

#[test]
fn live_bytes_fail_leaves_the_live_blocks_of_its_control() {
    check("live_bytes_fail", "leak537_01_bytes_fail", "leak537_c_bytes");
}

#[test]
fn live_bytes_dropnewest_leaves_the_live_blocks_of_its_control() {
    check("live_bytes_dropnewest", "leak537_02_bytes_dropnewest", "leak537_c_bytes");
}

#[test]
fn live_bytes_dropoldest_leaves_the_live_blocks_of_its_control() {
    check("live_bytes_dropoldest", "leak537_03_bytes_dropoldest", "leak537_c_bytes");
}

#[test]
fn live_rec_fail_leaves_the_live_blocks_of_its_control() {
    check("live_rec_fail", "leak537_04_rec_fail", "leak537_c_rec");
}

#[test]
fn live_rec_dropnewest_leaves_the_live_blocks_of_its_control() {
    check("live_rec_dropnewest", "leak537_05_rec_dropnewest", "leak537_c_rec");
}

#[test]
fn live_rec_dropoldest_leaves_the_live_blocks_of_its_control() {
    check("live_rec_dropoldest", "leak537_06_rec_dropoldest", "leak537_c_rec");
}

#[test]
fn live_node_dropnewest_leaves_the_live_blocks_of_its_control() {
    check("live_node_dropnewest", "leak537_07_node_dropnewest", "leak537_c_node");
}

#[test]
fn live_node_dropoldest_leaves_the_live_blocks_of_its_control() {
    check("live_node_dropoldest", "leak537_08_node_dropoldest", "leak537_c_node");
}

#[test]
fn live_three_bytes_leaves_the_live_blocks_of_its_control() {
    check("live_three_bytes", "leak537_09_three_bytes", "leak537_c_three_bytes");
}

#[test]
fn live_three_vec_leaves_the_live_blocks_of_its_control() {
    check("live_three_vec", "leak537_10_three_vec", "leak537_c_three_vec");
}

#[test]
fn live_three_option_bytes_leaves_the_live_blocks_of_its_control() {
    check("live_three_option_bytes", "leak537_11_three_opt", "leak537_c_three_opt");
}

#[test]
fn live_three_enum_leaves_the_live_blocks_of_its_control() {
    check("live_three_enum", "leak537_12_three_enum", "leak537_c_three_enum");
}

#[test]
fn live_three_record_holding_a_node_leaves_the_live_blocks_of_its_control() {
    check("live_three_record_holding_a_node", "leak537_13_three_w", "leak537_c_three_w");
}

#[test]
fn live_var_moved_by_each_send_leaves_the_live_blocks_of_its_control() {
    check("live_var_moved_by_each_send", "leak537_14_var", "leak537_c_var");
}

#[test]
fn live_driver_with_local_channels_leaves_the_live_blocks_of_its_control() {
    check("live_driver_with_local_channels", "leak537_15_driver", "leak537_c_driver");
}

#[test]
fn live_ring_of_capacity_3_leaves_the_live_blocks_of_its_control() {
    check("live_ring_of_capacity_3", "leak537_16_ring", "leak537_c_ring");
}

#[test]
fn live_question_mark_send_leaves_the_live_blocks_of_its_control() {
    check("live_question_mark_send", "leak537_17_try", "leak537_c_try");
}

/// The resource form (flat; no control in C, B-1605).
#[test]
fn live_resource_form_is_flat() {
    check_flat("live_resource_form_is_flat", "leak537_18_resource");
}

// ---- pin_ (C1): right on the base, right on the head ----

/// A counted node refused by a live `Fail` channel was given back once on the base (rc == 2): 10 and 10.
#[test]
fn pin_node_fail_loop_stays_at_its_controls_live_blocks() {
    check("pin_node_fail", "leak537_20_node_fail", "leak537_c_node");
}

/// Plain elements (no drop helper) under the three policies: the output equals the interpreter's through --emit-c and through
/// --emit-c --from-mir, and the live blocks are equal at n=200 and n=400.
#[test]
fn pin_plain_elements_are_flat_and_print_the_interpreters_lines_through_both_emitters() {
    let tag = "pin_plain_elements";
    let name = "c537_07_plain_elements";
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (_, live_large) = run(&program(name), tag, name, 400);
    assert_eq!(live_small, live_large, "{name}: live blocks grew");
    let want = interp_lines(&program(name), tag, name, 200);
    assert_eq!(program_lines(&out_small).join("\n").trim(), want.trim());
    // The MIR C emitter: the same program through --emit-c --from-mir, built and run; stdout equal and live blocks flat.
    let mut lives = Vec::new();
    for n in [200u32, 400] {
        let text = fs::read_to_string(program(name)).expect("read");
        let prog = scratch().join(format!("{tag}_mir_{n}.cm"));
        fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write");
        let c = scratch().join(format!("{tag}_mir_{n}.c"));
        let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg("--from-mir").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c --from-mir");
        assert!(emit.status.success(), "--emit-c --from-mir failed: {}", String::from_utf8_lossy(&emit.stderr));
        let bin = scratch().join(format!("{tag}_mir_{n}"));
        let cc = Command::new("gcc").args(["-O2", "-Wall", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
        assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let got = program_lines(&String::from_utf8_lossy(&out.stdout)).join("\n");
        let want = interp_lines(&program(name), tag, name, n);
        assert_eq!(got.trim(), want.trim(), "--from-mir at n={n} prints a different line from the interpreter's");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let live: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("number");
        lives.push(live);
        let _ = (fs::remove_file(&c), fs::remove_file(&bin), fs::remove_file(&prog));
    }
    eprintln!("{name}: --emit-c live {live_small}; --from-mir live {lives:?}");
    assert_eq!(lives[0], lives[1], "--from-mir: live blocks grew with the count");
}

/// The freed-channel shapes of F2 that were right on the base (a Bytes element under the three policies and a node element under
/// `DropNewest` and `DropOldest`): the interpreter's lines and the base's 11 live blocks.
#[test]
fn pin_freed_channel_shapes_print_the_interpreters_lines_and_keep_the_base_live_blocks() {
    let tag = "pin_freed_channel";
    for name in ["c537_02_dead_bytes_fail", "c537_03_dead_bytes_dropnewest", "c537_04_dead_bytes_dropoldest", "c537_05_dead_node_dropnewest", "c537_06_dead_node_dropoldest"] {
        let dir = scratch();
        let c = dir.join(format!("{tag}__{name}.c"));
        let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("emit");
        assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
        let bin = dir.join(format!("{tag}__{name}"));
        let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
        assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
        let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
        assert!(out.status.success());
        let got = program_lines(&String::from_utf8_lossy(&out.stdout)).join("\n");
        let want = String::from_utf8_lossy(&Command::new(BIN).arg(program(name)).output().expect("interp").stdout).to_string();
        assert_eq!(got.trim(), want.trim(), "{name}: C prints a different line from the interpreter's");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let live: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("number");
        // Lane 492 (fix round 492b, ruling 118.29 a): the counted channel is freed at its last hold, so 6 (was the base's 11); output unchanged.
        assert_eq!(live, 6, "{name}: live blocks differ from the measured 6 (lane 492)");
        let _ = (fs::remove_file(&c), fs::remove_file(&bin));
    }
}

// ---- san_ (C2): the sanitizers at -O0 and -O2 against the interpreter ----

/// F2: a counted element refused by a freed `Fail` channel was released twice (heap-use-after-free under ASan at -O0 and -O2).
#[test]
fn san_dead_node_fail_is_released_once() {
    sanitized_both("san_dead_node_fail", &["c537_01_dead_node_fail"]);
}

#[test]
fn san_freed_channel_pins() {
    sanitized_both(
        "san_freed_channel_pins",
        &["c537_02_dead_bytes_fail", "c537_03_dead_bytes_dropnewest", "c537_04_dead_bytes_dropoldest", "c537_05_dead_node_dropnewest", "c537_06_dead_node_dropoldest"],
    );
}

#[test]
fn san_single_policy_loops() {
    sanitized_both(
        "san_single_policy_loops",
        &[
            "leak537_01_bytes_fail",
            "leak537_02_bytes_dropnewest",
            "leak537_03_bytes_dropoldest",
            "leak537_04_rec_fail",
            "leak537_05_rec_dropnewest",
            "leak537_06_rec_dropoldest",
            "leak537_07_node_dropnewest",
            "leak537_08_node_dropoldest",
            "leak537_20_node_fail",
        ],
    );
}

/// A node `Fail` loop and a record holding a node (the mutant that keeps the `rc == 2` release reports a use after free).
#[test]
fn san_three_channel_loops() {
    sanitized_both(
        "san_three_channel_loops",
        &["leak537_09_three_bytes", "leak537_10_three_vec", "leak537_11_three_opt", "leak537_12_three_enum", "leak537_13_three_w"],
    );
}

#[test]
fn san_var_driver_ring_try_and_resource_forms() {
    sanitized_both("san_var_driver_ring_try_and_resource_forms", &["leak537_14_var", "leak537_15_driver", "leak537_16_ring", "leak537_17_try", "leak537_18_resource"]);
}

#[test]
fn san_controls() {
    sanitized_both(
        "san_controls",
        &[
            "leak537_c_bytes",
            "leak537_c_rec",
            "leak537_c_node",
            "leak537_c_three_bytes",
            "leak537_c_three_vec",
            "leak537_c_three_opt",
            "leak537_c_three_enum",
            "leak537_c_three_w",
            "leak537_c_var",
            "leak537_c_driver",
            "leak537_c_ring",
            "leak537_c_try",
        ],
    );
}

#[test]
fn san_plain_elements_and_the_tracked_channel_programs() {
    sanitized_both(
        "san_plain_elements_and_the_tracked_channel_programs",
        &["c537_07_plain_elements", "cgen_s5_policies", "chan29c_dead_send_fail", "std367_sync_01_ok_tokens_counts_forward"],
    );
}

#[test]
fn san_seeded_programs() {
    sanitized_both("san_seeded_programs", &["c537_s1_three_bytes", "c537_s2_var", "c537_s3_node_dropoldest", "c537_s4_record_node", "c537_s5_ring"]);
}

// ---- seed_ (C2): the C trace under a seed equals the interpreter's ----

fn seeded_trace_equal(name: &str) {
    let tag = format!("seed_{name}");
    let dir = scratch();
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("emit");
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(&tag);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    for seed in 1..=4u64 {
        let c_run = common::output_within(
            Command::new(&bin).env("CAIMAN_SEED", seed.to_string()).env("CAIMAN_TRACE", "on"),
            Duration::from_secs(120),
            "seeded C run",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(c_run.status.success(), "{name} seed {seed}: {}", String::from_utf8_lossy(&c_run.stderr));
        let i_run = within(Command::new(BIN).arg("--seed").arg(seed.to_string()).arg(program(name)), "caiman-proto --seed");
        assert!(i_run.status.success(), "{}", String::from_utf8_lossy(&i_run.stderr));
        let text = String::from_utf8_lossy(&i_run.stdout).to_string();
        let mut lines: Vec<&str> = text.lines().collect();
        let last = lines.pop().expect("a trace-hash line");
        assert!(last.starts_with("trace-hash: "), "the interpreter's last line is the hash, got {last:?}");
        let mut want = lines.join("\n");
        want.push('\n');
        assert_eq!(String::from_utf8_lossy(&c_run.stdout), want, "{name} seed {seed}: the C trace differs from the interpreter's");
    }
    let _ = (fs::remove_file(&c), fs::remove_file(&bin));
}

#[test]
fn seed_three_channel_bytes_traces_equal_the_interpreters() {
    seeded_trace_equal("c537_s1_three_bytes");
}

#[test]
fn seed_var_form_traces_equal_the_interpreters() {
    seeded_trace_equal("c537_s2_var");
}

#[test]
fn seed_node_dropoldest_traces_equal_the_interpreters() {
    seeded_trace_equal("c537_s3_node_dropoldest");
}

#[test]
fn seed_record_holding_a_node_traces_equal_the_interpreters() {
    seeded_trace_equal("c537_s4_record_node");
}

#[test]
fn seed_ring_of_capacity_3_traces_equal_the_interpreters() {
    seeded_trace_equal("c537_s5_ring");
}
