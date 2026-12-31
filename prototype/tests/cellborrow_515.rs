//! Lane 515 checks (lane 504 FINDING 1, lane 504x FINDING 3; DECISIONS 117.515): a `set` of a `Cell` field through a `borrow`
//! parameter of an arena holder is the caller's, on every engine.
//!
//! `apply_` tests run the programs `tests/programs/c515_d*.cm` on the interpreter, on `--run-mir` at CAIMAN_MIR_OPT=0 and 1, and as
//! C under `-fsanitize=address,undefined -fno-sanitize-recover=all` at -O0 and -O2 (leak detection on), and require the same right
//! stdout, exit 0 and no report from each. `loop_` tests run the loop programs `leak515_*.cm` at n=200 and n=400 on every engine
//! (the value must equal the control's and the closed form) and take the live blocks of the C (gcc -O2 -Wall -Werror,
//! CAIMAN_TRACE=on, CAIMAN_STATS=1): equal to the control's at both sizes, and equal between the sizes for the Int forms. `pin_`
//! tests pass on the base and on the head: they print what the base printed, or are refused with the base's text.
//!
//! Generated files go to `scratch/cellborrow_515/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/cellborrow_515");
    fs::create_dir_all(&dir).expect("create scratch/cellborrow_515");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// What one engine printed: its label, stdout, and exit status; `bad` holds the sanitizer reports of a C run.
struct Run {
    label: String,
    out: String,
    code: Option<i32>,
    bad: Vec<&'static str>,
    stderr: String,
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn interp(src: &Path) -> Run {
    let o = Command::new(BIN).arg(src).output().expect("run the interpreter");
    Run { label: "interpreter".into(), out: text(&o.stdout), code: o.status.code(), bad: Vec::new(), stderr: text(&o.stderr) }
}

fn mir(src: &Path, opt: &str) -> Run {
    let o = Command::new(BIN).env("CAIMAN_MIR_OPT", opt).arg("--run-mir").arg(src).output().expect("run --run-mir");
    Run { label: format!("--run-mir OPT {opt}"), out: text(&o.stdout), code: o.status.code(), bad: Vec::new(), stderr: text(&o.stderr) }
}

/// The C of `src` built with the sanitizers at `opt` (`-O0` or `-O2`), run with leak detection. `tag` keeps the file names of two
/// tests that run the same program apart.
fn c_san(tag: &str, src: &Path, opt: &str) -> Run {
    let dir = scratch();
    let stem = format!("{tag}__{}_{}", src.file_stem().and_then(|s| s.to_str()).expect("a file name"), opt.trim_start_matches('-'));
    let c = dir.join(format!("{stem}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let bin = dir.join(&stem);
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let o = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = text(&o.stderr);
    let bad = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&c);
    Run { label: format!("C {opt} + ASan + UBSan"), out: text(&o.stdout), code: o.status.code(), bad, stderr }
}

/// The five runs of a program: the interpreter, `--run-mir` at OPT 0 and 1, C at -O0 and -O2 under the sanitizers.
fn engines(tag: &str, src: &Path) -> Vec<Run> {
    vec![interp(src), mir(src, "0"), mir(src, "1"), c_san(tag, src, "-O0"), c_san(tag, src, "-O2")]
}

fn show(runs: &[Run]) -> String {
    runs.iter().map(|r| format!("  {}: {:?} (exit {:?}){}", r.label, r.out, r.code, if r.bad.is_empty() { String::new() } else { format!(" REPORT {:?}", r.bad) })).collect::<Vec<_>>().join("\n")
}

/// Every engine printed `want`, exit 0, and the C runs have no report.
fn agree_on(tag: &str, src: &Path, want: &str) {
    let runs = engines(tag, src);
    let ok = runs.iter().all(|r| r.out == want && r.code == Some(0) && r.bad.is_empty());
    assert!(ok, "{}: the right output is {want:?}; the engines printed\n{}\n{}", src.display(), show(&runs), runs.iter().find(|r| !r.bad.is_empty()).map(|r| r.stderr.chars().take(800).collect::<String>()).unwrap_or_default());
}

/// `--mir-stats` reports no verify error for the program.
fn mir_verifies(src: &Path) {
    let o = Command::new(BIN).arg("--mir-stats").arg(src).output().expect("run --mir-stats");
    let s = text(&o.stdout) + &text(&o.stderr);
    assert!(s.contains("verify_errors=0"), "{}: --mir-stats: {s}", src.display());
}

fn apply(name: &str, want: &str) {
    let src = program(name);
    agree_on("apply", &src, want);
    mir_verifies(&src);
}

#[test]
fn apply_d01_a_set_through_a_borrow_parameter_is_the_callers() {
    apply("c515_d01_borrow_set_applied", "5\n7\n");
}

#[test]
fn apply_d02_a_bytes_cell_reset_through_a_borrow_parameter() {
    apply("c515_d02_bytes_cell_reset", "4\n7\n9\n");
}

#[test]
fn apply_d03_a_holder_forwarded_through_two_functions() {
    apply("c515_d03_forwarded_holder", "6\n");
}

#[test]
fn apply_d04_a_cell_in_a_nested_holder_field() {
    apply("c515_d04_nested_field", "5\n");
}

#[test]
fn apply_d06_two_holders_one_set_from_the_other() {
    apply("c515_d06_two_holders", "41\n40\n");
}

#[test]
fn apply_d07_the_callee_reads_its_own_set_and_so_does_the_caller() {
    apply("c515_d07_callee_reads_its_set", "5\n5\n");
}

#[test]
fn apply_d08_a_callee_with_its_own_arena_block() {
    apply("c515_d08_callee_own_arena", "5\n6\n");
}

#[test]
fn apply_d09_a_set_held_across_yield_in_a_spawned_riverflow() {
    apply("c515_d09_set_across_yield", "3\n");
}

#[test]
fn apply_d10_the_setter_first_and_a_read_later_in_one_call() {
    apply("c515_d10_setter_first_then_read", "2\n");
}

/// The text a refused program prints on stderr (exit status 1), run on the front end only.
fn refusal(tag: &str, src: &str) -> String {
    let p = scratch().join(format!("{tag}.cm"));
    fs::write(&p, src).expect("write the program");
    let o = Command::new(BIN).arg(&p).output().expect("run the front end");
    assert_eq!(o.status.code(), Some(1), "{tag}: the front end must refuse the program; stdout {:?} stderr {:?}", text(&o.stdout), text(&o.stderr));
    text(&o.stderr)
}

const FIELD_PATH: &str = "struct In { v: Cell[Int] }\nstruct Out { i: In, n: Int }\nfn bump_in(i: borrow In) { i.v.set(8); }\n";

/// D3: a holder given as a field path (`bump_in(o.i)`) cannot be passed as the caller's slot; accepted with the old value `1`
/// is the failure this lane closes.
#[test]
fn apply_d05_a_field_path_argument_is_refused_not_dropped() {
    let src = format!("{FIELD_PATH}pub fn main() {{\n    arena a {{\n        let o = Out.new_in(a, i: In.new_in(a, v: 1), n: 1);\n        bump_in(o.i);\n        print(o.i.v.get());\n    }}\n}}\n");
    let err = refusal("apply_d05", &src);
    assert!(err.contains("error[E0118]") && err.contains("`o.i` is passed to `bump_in`, which sets a cell through its parameter"), "{err}");
}

// ---------- loops ----------

/// The program with its loop count set to `n`, written to scratch; returns the path.
fn at_count(tag: &str, name: &str, n: u32) -> PathBuf {
    let text = fs::read_to_string(program(name)).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line");
    let p = scratch().join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&p, text.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    p
}

/// Live blocks at exit of the C of `src` (gcc -O2 -Wall -Werror, CAIMAN_TRACE=on, CAIMAN_STATS=1) and its stdout.
fn live_blocks(tag: &str, src: &Path) -> (String, u64) {
    let dir = scratch();
    let stem = format!("{tag}__{}_live", src.file_stem().and_then(|s| s.to_str()).expect("a file name"));
    let c = dir.join(format!("{stem}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let bin = dir.join(&stem);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let o = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(o.status.success(), "{}: {}", src.display(), text(&o.stderr));
    let stderr = text(&o.stderr);
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&c);
    (text(&o.stdout), live.parse().expect("live is a number"))
}

/// A loop program and its control at n=200 and n=400: the right value on every engine, and the live blocks of the borrow form equal
/// to the control's at both sizes (and equal between the sizes when `flat`).
fn looped(tag: &str, name: &str, control: &str, want: [&str; 2], flat: bool) {
    let mut live = Vec::new();
    for (k, n) in [200u32, 400].into_iter().enumerate() {
        let src = at_count(tag, name, n);
        agree_on(tag, &src, want[k]);
        let ctl = at_count(tag, control, n);
        agree_on(tag, &ctl, want[k]);
        let (out, l) = live_blocks(tag, &src);
        let (cout, cl) = live_blocks(tag, &ctl);
        // CAIMAN_TRACE=on prints the trace lines the value is in.
        let shown = format!("prints: {}", want[k].trim());
        assert!(out.contains(&shown) && cout.contains(&shown), "the optimised C at n={n}: wanted `{shown}`, got {out:?} and {cout:?}");
        live.push((l, cl));
    }
    eprintln!("{name}: live n=200 {} n=400 {}; control {control}: n=200 {} n=400 {}", live[0].0, live[1].0, live[0].1, live[1].1);
    assert_eq!((live[0].0, live[1].0), (live[0].1, live[1].1), "{name}: live blocks differ from the control {control}");
    if flat {
        assert_eq!(live[0].0, live[1].0, "{name}: live blocks grew with the count");
    }
}

#[test]
fn loop_add_through_a_borrow_parameter_in_a_loop() {
    looped("loop_add", "leak515_01_add_loop", "leak515_02_add_ctl", ["19900\n", "79800\n"], true);
}

#[test]
fn loop_the_wrapper_that_adds_twice() {
    looped("loop_twice", "leak515_03_twice_loop", "leak515_04_twice_ctl", ["39800\n", "159600\n"], true);
}

#[test]
fn loop_the_bytes_cell_reset_in_a_loop() {
    // Lane 887 (B-1915): the C `set` now frees the buffer it replaces, so the live blocks stay flat (6 at n=200 and n=400, as the control's).
    // Read, not run: this test hardcodes ASAN_OPTIONS detect_leaks=1 (line 75), which Apple's AddressSanitizer rejects on this host.
    looped("loop_bytes", "leak515_05_bytes_loop", "leak515_06_bytes_ctl", ["20100\n", "80200\n"], true);
}

// ---------- pins (pass on the base and on the head) ----------

#[test]
fn pin_a_copy_of_a_holder_keeps_its_own_cell() {
    agree_on("pin", &program("c515_pin_copy_keeps_its_cell"), "1\n7\n");
}

#[test]
fn pin_a_read_only_callee_reads_the_set() {
    agree_on("pin", &program("c515_pin_read_only_callee"), "31\n");
}

#[test]
fn pin_a_set_in_the_block_that_made_the_holder() {
    agree_on("pin", &program("c515_pin_set_in_the_making_block"), "7\n");
}

const SLOT: &str = "unique type Slot { b: Cell[Bytes], n: Int }\nfn reset(s: borrow Slot) { s.b.set(bytes_new(2)); }\n";

#[test]
fn pin_the_get_view_under_a_callee_set_is_e0118_with_lane_504s_text() {
    let src = format!("{SLOT}pub fn main() {{\n    arena a {{\n        let s = Slot.new_in(a, n: 1);\n        s.b.set(bytes_new(4));\n        let z: borrow Bytes = s.b.get();\n        reset(s);\n        print(bytes_len(z));\n    }}\n}}\n");
    let err = refusal("pin_view", &src);
    assert!(err.contains("error[E0118]: `s` is set through its cell by `reset` while the borrow `z` of it is in scope"), "{err}");
}

#[test]
fn pin_a_holder_passed_by_value_is_e0202() {
    let src = "unique type Slot { b: Cell[Bytes], n: Int }\nfn f(s: Slot) { s.b.set(bytes_new(2)); }\npub fn main() {\n    arena a {\n        let s = Slot.new_in(a, n: 1);\n        f(s);\n    }\n}\n";
    let err = refusal("pin_value", src);
    assert!(err.contains("error[E0202]: a value of arena `a` is passed by value to parameter 1 of `f`"), "{err}");
}

#[test]
fn pin_a_var_holder_is_e0111() {
    let src = "unique type Slot { b: Cell[Bytes], n: Int }\nfn f(s: var Slot) { s.b.set(bytes_new(2)); }\npub fn main() {\n    arena a {\n        var s = Slot.new_in(a, n: 1);\n        f(s);\n    }\n}\n";
    let err = refusal("pin_var", src);
    assert!(err.contains("error[E0111]: `var` parameter `s` has type `unique Slot`, which a `var` cannot hold"), "{err}");
}

#[test]
fn pin_a_holder_given_to_a_trait_or_dyn_method_is_refused() {
    let src = fs::read_to_string(repo_prototype().join("tests/repros_035/j05_arena_cell_dyn_sent.cm")).expect("read j05");
    let err = refusal("pin_dyn", &src);
    assert!(err.contains("error[E0202]"), "{err}");
}

/// B-1923: passing the same Cell-holding holder to two `borrow` parameters in one call is accepted under borrow semantics
/// (and rejected as aliasing if mutant (b) converts every Cell-holding `borrow` parameter into `var`).
#[test]
fn pin_two_borrow_parameters_may_alias_the_same_cell_holder() {
    let src = "unique type Slot { c: Cell[Int], n: Int }\n\
fn read_pair(a: borrow Slot, b: borrow Slot): Int { a.c.get() + b.c.get() }\n\
pub fn main() {\n\
    arena a {\n\
        let s = Slot.new_in(a, n: 1);\n\
        s.c.set(7);\n\
        print(read_pair(s, s));\n\
    }\n\
}\n";
    let p = scratch().join("c515_pin_two_borrows_alias.cm");
    fs::write(&p, src).expect("write pin_two_borrows_alias");
    agree_on("pin_alias", &p, "14\n");
    let _ = fs::remove_file(&p);
}
