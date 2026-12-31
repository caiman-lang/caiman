//! Lane 120 (CD3): recursive types in the C backend as counted heap nodes (docs/design/CORE_DATA_FEATURES_DESIGN.md section 5).
//!
//! * C1: g10, the lists with `Option` tails, shared subtrees, the unique-payload program and bench/algos/tierB/bintrees.cm run in C
//!   (ASan, UBSan, LSan) with the interpreter's output;
//! * C2: a list of 10^6 nodes and a tree of depth 10^5 are released on a 1 MiB stack (a mutant with a recursive drop dies);
//! * C3: an `Option` of a node is the node pointer, and a nullary variant allocates nothing;
//! * C4: `cd3_shared_tree` (one tree sent to three riverflows) is clean under ThreadSanitizer and leaves no node behind;
//! * C5: a program with no recursive type carries no node code.
//!
//! Generated files go to `scratch/rec_c/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    common::private_dir(&root().join("scratch/rec_c"), "run")
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

fn emit_text(cm: &PathBuf) -> String {
    let o = Command::new(BIN).arg("--emit-c").arg(cm).output().unwrap();
    assert!(o.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn build(cm: &PathBuf, tag: &str, flags: &[&str]) -> PathBuf {
    let s = scratch();
    let stem = cm.file_stem().unwrap().to_string_lossy().to_string();
    let c = s.join(format!("{stem}_{tag}.c"));
    fs::write(&c, emit_text(cm)).unwrap();
    let bin = s.join(format!("{stem}_{tag}"));
    let o = Command::new("gcc").args(["-std=gnu11", "-w"]).args(flags).arg("-o").arg(&bin).arg(&c).args(["-lm", "-pthread"]).output().unwrap();
    assert!(o.status.success(), "gcc failed: {}", String::from_utf8_lossy(&o.stderr));
    bin
}

const ASAN: &[&str] = &["-O1", "-g", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"];

fn run(bin: &PathBuf, env: &[(&str, &str)]) -> Output {
    Command::new(bin).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap()
}

fn interp(cm: &PathBuf) -> String {
    let o = Command::new(BIN).arg(cm).output().unwrap();
    assert!(o.status.success(), "the interpreter failed on {}: {}", cm.display(), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn write(name: &str, src: &str) -> PathBuf {
    let p = scratch().join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    p
}

fn stat(o: &Output, key: &str) -> u64 {
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(&format!(" {key}=")).nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()
}

#[test]
fn c1_recursive_programs_run_in_c_like_the_interpreter_under_asan_and_lsan() {
    let g10 = root().join("bench/algos/gaps/g10_recursive_enum.cm");
    let mut all = vec![g10];
    for n in [
        "rec_1_run_list_with_option_tails",
        "rec_2_run_shared_subtrees",
        "rec_3_run_unique_bytes_moved_out_of_a_node",
        "rec_5_run_other_forms",
        "rec_6_run_option_typed_late",
        "rec_7_run_send_of_an_option_typed_late",
        "rec_8_run_result_bytes_field_taken_out_of_a_node",
        "cd3_shared_tree",
    ] {
        all.push(program(n));
    }
    for cm in all {
        let want = interp(&cm);
        assert!(!want.is_empty(), "{}: the interpreter printed nothing", cm.display());
        let bin = build(&cm, "asan", ASAN);
        let got = run(&bin, &[("CAIMAN_STATS", "1")]);
        let err = String::from_utf8_lossy(&got.stderr).to_string();
        assert!(got.status.success() && !err.contains("Sanitizer"), "{}: exit {:?}: {err}", cm.display(), got.status.code());
        assert_eq!(String::from_utf8_lossy(&got.stdout), want, "{}", cm.display());
    }
}

#[test]
fn c1_binary_trees_run_in_c_with_the_checksum_the_interpreter_prints() {
    // The interpreter printed this line for the file as committed (lane 120 run, host: the laptop).
    let cm = root().join("bench/algos/tierB/bintrees.cm");
    let bin = build(&cm, "asan", ASAN);
    let got = run(&bin, &[("CAIMAN_STATS", "1")]);
    let err = String::from_utf8_lossy(&got.stderr).to_string();
    assert!(got.status.success() && !err.contains("Sanitizer"), "exit {:?}: {err}", got.status.code());
    assert_eq!(String::from_utf8_lossy(&got.stdout).trim(), "chk 1 00000000000003123888");
}

/// A list built by a loop and dropped at the end: live blocks at exit must not depend on the number of nodes.
const LIST_TEMPLATE: &str = "struct List { head: Int, tail: Option[List] }\n\
enum Tree { Node(Tree, Tree), Leaf }\n\
fn make(d: Int): Tree { if d == 0 { Tree::Leaf } else { Tree::Node(make(d - 1), make(d - 1)) } }\n\
pub fn main() {\n    var l = None;\n    var i = 0;\n    while i < @N@ {\n        l = Some(List { head: i, tail: l });\n        i = i + 1;\n    }\n    let t = make(@D@);\n    print(i);\n}\n";

fn stats_of(name: &str, src: &str, flags: &[&str], env: &[(&str, &str)]) -> Output {
    let cm = write(name, src);
    let bin = build(&cm, "run", flags);
    let got = run(&bin, env);
    let err = String::from_utf8_lossy(&got.stderr).to_string();
    assert!(got.status.success() && !err.contains("Sanitizer"), "{name}: exit {:?}: {err}", got.status.code());
    got
}

#[test]
fn c1_live_blocks_at_exit_do_not_grow_with_the_number_of_nodes() {
    let a = stats_of("live_small", &LIST_TEMPLATE.replace("@N@", "10").replace("@D@", "2"), ASAN, &[("CAIMAN_STATS", "1")]);
    let b = stats_of("live_big", &LIST_TEMPLATE.replace("@N@", "5000").replace("@D@", "10"), ASAN, &[("CAIMAN_STATS", "1")]);
    assert!(stat(&b, "allocs") > stat(&a, "allocs") + 5000, "the big run allocated no more nodes");
    assert_eq!(stat(&a, "live"), stat(&b, "live"), "live blocks at exit grow with the number of nodes");
    assert_eq!(stat(&a, "allocs") - stat(&a, "frees"), stat(&b, "allocs") - stat(&b, "frees"));
}

/// The deep program of C2: built by loops, no recursion in the program itself.
const DEEP: &str = "struct List { head: Int, tail: Option[List] }\n\
enum Tree { Node(Tree, Tree), Leaf }\n\
fn walk(o: Option[List]): Int {\n    var cur = o;\n    var n = 0;\n    var go = true;\n    while go {\n        match cur {\n            Some(l) => {\n                n = n + 1;\n                cur = l.tail;\n            },\n            None => { go = false; },\n        }\n    }\n    n\n}\n\
pub fn main() {\n    var l = None;\n    var i = 0;\n    while i < 1000000 {\n        l = Some(List { head: i, tail: l });\n        i = i + 1;\n    }\n    var t = Tree::Leaf;\n    var d = 0;\n    while d < 100000 {\n        t = Tree::Node(t, Tree::Leaf);\n        d = d + 1;\n    }\n    print(walk(l), d);\n}\n";

#[test]
fn c2_a_million_node_list_and_a_depth_hundred_thousand_tree_are_released_on_a_one_mib_stack() {
    let cm = write("deep", DEEP);
    let bin = build(&cm, "o2", &["-O2"]);
    let got = run(&bin, &[("CAIMAN_STACK_MB", "1"), ("CAIMAN_STATS", "1")]);
    assert!(got.status.success(), "exit {:?}: {}", got.status.code(), String::from_utf8_lossy(&got.stderr));
    assert_eq!(String::from_utf8_lossy(&got.stdout).trim(), "1000000 100000");
    assert!(stat(&got, "allocs") >= 1_100_000);
    // Mutant: the drop of a list node releases its tail by recursion (rt_release inside the glue). It must die on this stack.
    let c = fs::read_to_string(scratch().join("deep_o2.c")).unwrap();
    let mutant = c.replace("rt_dec_push((void*)(n->f_tail), wl);", "rt_release((void*)(n->f_tail));");
    assert_ne!(mutant, c, "the mutant changed nothing");
    let mc = scratch().join("deep_mut.c");
    fs::write(&mc, mutant).unwrap();
    let mb = scratch().join("deep_mut");
    let o = Command::new("gcc").args(["-std=gnu11", "-w", "-O2", "-o"]).arg(&mb).arg(&mc).args(["-lm", "-pthread"]).output().unwrap();
    assert!(o.status.success());
    let died = Command::new(&mb).env("CAIMAN_STACK_MB", "1").output().unwrap();
    assert!(!died.status.success(), "the recursive drop survived a 1 MiB stack: the test does not exercise the worklist");
}

const NULLARY: &str = "enum Tree { Node(Tree, Tree), Leaf }\n\
pub fn main() {\n    var t = Tree::Leaf;\n    var i = 0;\n    while i < @N@ {\n        t = Tree::Leaf;\n        i = i + 1;\n    }\n    print(i);\n}\n";

#[test]
fn c3_an_option_of_a_node_is_the_pointer_and_a_nullary_variant_allocates_nothing() {
    let text = emit_text(&program("rec_1_run_list_with_option_tails"));
    // `length(o: Option[List])` and `sum(l: List)` take the same C type: the node pointer. No option struct names it.
    let def = |name: &str| text.lines().find(|l| l.contains(name) && l.ends_with('{')).unwrap_or_default().to_string();
    assert!(def("__length").ends_with("(S_List* v1) {"), "Option[List] is not the node pointer: {}", def("__length"));
    assert!(def("__sum").ends_with("(S_List* v1) {"), "{}", def("__sum"));
    assert!(!text.contains("S_List* some"), "an option struct holds the node");
    // Nullary variants are static: the allocation count does not depend on how many are made.
    let a = stats_of("nullary_1", &NULLARY.replace("@N@", "1"), &["-O1"], &[("CAIMAN_STATS", "1")]);
    let b = stats_of("nullary_5000", &NULLARY.replace("@N@", "5000"), &["-O1"], &[("CAIMAN_STATS", "1")]);
    assert_eq!(stat(&a, "allocs"), stat(&b, "allocs"), "a nullary variant allocated");
    assert_eq!(stat(&a, "alloc_block"), stat(&b, "alloc_block"));
    assert!(emit_text(&write("nullary_text", &NULLARY.replace("@N@", "3"))).contains("rtn_S_Tree_1"), "no static node for the nullary variant");
}

fn tsan_skip_reason(src: &str) -> Option<&'static str> {
    // Strip // comments, /* */ comments, and "..." string literals, then match `on_unwind(...) deadline`.
    let mut cleaned = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            cleaned.push(' ');
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            cleaned.push(' ');
        } else if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if i < b.len() {
                i += 1;
            }
            cleaned.push(' ');
        } else {
            cleaned.push(b[i] as char);
            i += 1;
        }
    }
    let mut rest = cleaned.as_str();
    while let Some(pos) = rest.find("on_unwind") {
        let before_ok = pos == 0 || !(rest.as_bytes()[pos - 1].is_ascii_alphanumeric() || rest.as_bytes()[pos - 1] == b'_');
        let after = &rest[pos + "on_unwind".len()..];
        let after_ok = after.starts_with(|c: char| c.is_ascii_whitespace() || c == '(');
        if before_ok && after_ok {
            let trimmed = after.trim_start();
            if let Some(in_parens) = trimmed.strip_prefix('(') {
                if let Some(close) = in_parens.find(')') {
                    let tail = in_parens[close + 1..].trim_start();
                    if tail.starts_with("deadline") && tail["deadline".len()..].starts_with(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                        return Some("ThreadSanitizer cannot find longjmp buf on on_unwind deadline abandon (B-1708)");
                    }
                }
            }
        }
        rest = after;
    }
    None
}

#[test]
fn c4_a_tree_sent_to_three_riverflows_is_clean_under_tsan_and_leaves_no_node() {
    let cm = program("cd3_shared_tree");
    let src = fs::read_to_string(&cm).unwrap();
    assert_eq!(tsan_skip_reason(&src), None, "cd3_shared_tree must not be skipped under TSan");
    let want = interp(&cm);
    let tsan = build(&cm, "tsan", &["-O1", "-g", "-fsanitize=thread"]);
    let got = run(&tsan, &[("CAIMAN_STATS", "1")]);
    let err = String::from_utf8_lossy(&got.stderr).to_string();
    assert!(got.status.success() && !err.contains("ThreadSanitizer"), "exit {:?}: {err}", got.status.code());
    assert_eq!(String::from_utf8_lossy(&got.stdout), want);
    // The twin sends an Int where the probe sends the tree: the same blocks (frames, channels) and no node left over.
    let twin = src
        .replace("Channel[Tree]", "Channel[Int]")
        .replace("let t = make(6);", "let t = 127;")
        .replace("count(t)", "t");
    let twin = twin.lines().filter(|l| !l.starts_with("enum Tree") && !l.starts_with("fn make") && !l.starts_with("fn count")).collect::<Vec<_>>().join("\n");
    let t = stats_of("shared_twin", &twin, ASAN, &[("CAIMAN_STATS", "1")]);
    let s = stats_of("shared_tree", &src, ASAN, &[("CAIMAN_STATS", "1")]);
    assert_eq!(stat(&s, "live"), stat(&t, "live"), "the tree left blocks behind");
    assert_eq!(stat(&s, "allocs") - stat(&t, "allocs"), stat(&s, "frees") - stat(&t, "frees"), "a node was allocated and not freed");
    assert!(stat(&s, "allocs") - stat(&t, "allocs") >= 63);
}

/// B-1708: TSan runs skip `on_unwind` deadline programs with an explicit stated reason, skip zero other programs
/// (including `on_unwind` without `deadline` or comments mentioning `deadline`), and keep non-TSan runs identical.
#[test]
fn c4_tsan_skips_on_unwind_deadline_programs_with_explicit_reason() {
    let dl = write(
        "tsan_dl",
        "enum AppError { Refused }\n\
         impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\n\
         resource type Link closes AppError {\n\
             fd: Int,\n\
             on_unwind(self) deadline 6 {\n\
                 var i = 0;\n\
                 while i < 100 { i = i + 1; }\n\
                 discard self.close();\n\
             }\n\
         }\n\
         fn work(k: Int): Int with Suspend { let l = Link { fd: k }; yield(); discard l.close(); 1 }\n\
         pub fn main() with Spawn, Suspend { let h = spawn work(1); yield(); cancel(h); yield(); yield(); print(\"done\"); }\n",
    );
    let nodl = write(
        "tsan_nodl",
        "// on_unwind(self) deadline 5 in a comment must not trigger a skip\n\
         enum AppError { Refused }\n\
         impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\n\
         resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n\
         fn run(): Result[AppError, Int] { with d = Ok(Doc { fd: 1 })? { return Err(AppError::Refused); } Ok(0) }\n\
         pub fn main() { match run() { Ok(v) => print(v), Err(_) => print(\"err\") } }\n",
    );
    let plain = write("tsan_plain", "pub fn main() { print(42); }\n");

    assert!(tsan_skip_reason(&fs::read_to_string(&dl).unwrap()).is_some());
    assert_eq!(tsan_skip_reason(&fs::read_to_string(&nodl).unwrap()), None);
    assert_eq!(tsan_skip_reason(&fs::read_to_string(&plain).unwrap()), None);

    let tool = root().join("tools/engines_agree.py");
    let tsan_out = Command::new("python3")
        .arg(&tool)
        .arg(BIN)
        .arg(&dl)
        .arg(&nodl)
        .arg(&plain)
        .env("CAIMAN_CFLAGS", "-O1 -g -fsanitize=thread")
        .output()
        .expect("run engines_agree.py under TSan");
    let tsan_stdout = String::from_utf8_lossy(&tsan_out.stdout);
    let tsan_stderr = String::from_utf8_lossy(&tsan_out.stderr);
    assert!(tsan_out.status.success(), "TSan engines_agree failed: {tsan_stdout}{tsan_stderr}");
    assert!(
        tsan_stdout.contains("SKIP ") && tsan_stdout.contains("on_unwind deadline") && tsan_stdout.contains("longjmp"),
        "expected explicit skip reason for on_unwind deadline under TSan: {tsan_stdout}"
    );
    assert!(tsan_stdout.contains("AGREE ") && tsan_stdout.contains("tsan_nodl.cm"), "tsan_nodl must not be skipped: {tsan_stdout}");
    assert!(tsan_stdout.contains("tsan_plain.cm") && tsan_stdout.contains("2 of 2 agree; 1 skipped under TSan (on_unwind deadline)"), "{tsan_stdout}");

    let asan_out = Command::new("python3")
        .arg(&tool)
        .arg(BIN)
        .arg(&dl)
        .arg(&nodl)
        .arg(&plain)
        .env_remove("CAIMAN_CFLAGS")
        .output()
        .expect("run engines_agree.py without TSan");
    let asan_stdout = String::from_utf8_lossy(&asan_out.stdout);
    let asan_stderr = String::from_utf8_lossy(&asan_out.stderr);
    assert!(asan_out.status.success(), "non-TSan engines_agree failed: {asan_stdout}{asan_stderr}");
    assert!(!asan_stdout.contains("SKIP") && !asan_stdout.contains("skipped under TSan"), "non-TSan run must not skip: {asan_stdout}");
    assert!(asan_stdout.contains("; 3 of 3 agree") && !asan_stdout.contains("TSan"), "{asan_stdout}");
}

#[test]
fn c5_a_program_with_no_recursive_type_carries_no_node_code() {
    for n in ["bytes_1_ok_mutation_in_place", "opt_1_run_basic", "opt_2_run_nested_and_fields", "reg_5_ok_cell_set_then_get_at_run_time"] {
        let p = program(n);
        if !p.exists() {
            continue;
        }
        let text = emit_text(&p);
        // DECISIONS 118.1: lane 350's runtime/rt_hdr.h (the header type rt_hdr and rt_retain) is in every program since T36,
        // so those names no longer mark node code. The node-only names do.
        for needle in ["rt_node_new", "RT_RELEASE_SLOT", "rtd_S_"] {
            assert!(!text.contains(needle), "{n}: `{needle}` in the C of a program with no recursive type");
        }
    }
}
