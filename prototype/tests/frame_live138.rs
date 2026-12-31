//! Lane 138 (DECISIONS 103.80): frames hold only the values that are live across a resume or read by `fN_drop`.
//!
//! * C3: a fixed set of programs (the R-OWN-9 cancellation programs among them) is emitted with `CAIMAN_FRAME_REPORT=1`; the report
//!   lists every frame field with its reason. Each field must be a parameter, `crossing` or `drop`; an `escape` field fails the test.
//!   An independent check on the emitted text repeats the crossing argument, and the struct in the C file must hold exactly the
//!   reported fields (risk e: a report and a frame that disagree fail the test).
//! * Risks a, b: the same programs, and a generated cancel-at-every-poll sweep, run as C with every demoted local overwritten at each
//!   resume (`CAIMAN_FRAME_POISON=1`) under ASan and UBSan with leak detection; the output must equal the interpreter's.
//!
//! Generated files go to `scratch/frame_live138/` at the repository root (git-ignored).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/frame_live138"), "run")
}

fn corpus(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

fn emit(cm: &PathBuf, c: &PathBuf, env: &[(&str, &str)]) {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_TRACE", "on").arg("--emit-c").arg(cm).arg("-o").arg(c);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let o = cmd.output().unwrap();
    assert!(o.status.success(), "--emit-c failed for {}: {}", cm.display(), String::from_utf8_lossy(&o.stderr));
}

fn printed(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once("prints: ").map(|x| x.1.to_string())).collect()
}

/// The programs of C3: the cancellation programs (R-OWN-9 and the unwind tests), frame tests, and a few state machines with
/// loops, channels, joins and a race.
const SET: &[&str] = &[
    "own_9_ok_moved_resource_is_not_unwound_by_its_sender",
    "rule_tests_can_2_on_unwind_runs_when_a_holding_riverflow_is_cancelled",
    "rule_tests_own_9_fail_unsent_resource_is_still_unwound_by_its_holder",
    "cancel_bytes_1_ok_unwind_frees_owned",
    "cancel_bytes_2_ok_race_loser_holds_bytes",
    "flow027_x01_ok_cancel_bytes_bound_before_suspension",
    "mv38_11_ok_cancel_named_result_across_a_suspension",
    "mv38_6_ok_cancel_unwinds_a_resource_bound_in_an_arm",
    "frame29_cancel_before_binding",
    "frame29_reuse_after_error",
    "frame29_chan_receiver_moves",
    "cgen_s15_cancel_blocked",
    "cgen_s4_cancel_race",
    "cgen_s9_join_cancelled",
    "scp_2_ok_race_takes_the_first_and_cancels_the_rest",
    "vec_9_ok_cancel_frees",
];

struct Fields {
    /// field name -> reason ("param" included)
    reasons: BTreeMap<String, String>,
}

/// `/* frame NAME: f=reason ... */` comments of an emitted file.
fn reports(c: &str) -> BTreeMap<String, Fields> {
    let mut out = BTreeMap::new();
    for line in c.lines() {
        let Some(rest) = line.strip_prefix("/* frame ") else { continue };
        let rest = rest.trim_end_matches("*/").trim();
        let (name, list) = rest.split_once(':').unwrap();
        let mut reasons = BTreeMap::new();
        for item in list.split_whitespace() {
            let (f, r) = item.split_once('=').unwrap();
            reasons.insert(f.to_string(), r.to_string());
        }
        out.insert(name.to_string(), Fields { reasons });
    }
    out
}

/// The text from `start` to the first occurrence of `end` after it (the emitted bodies have unindented `}` lines, so the end of a
/// step function is the start of the next definition).
fn function_text<'a>(c: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = c.find(start)?;
    let rest = &c[i..];
    let e = rest.find(end)?;
    Some(&rest[..e])
}

/// The member names of `typedef struct NAME_frame {...}`.
fn struct_members(c: &str, name: &str) -> BTreeSet<String> {
    let head = format!("typedef struct {name}_frame {{\n");
    let i = c.find(&head).unwrap_or_else(|| panic!("no frame struct for {name}"));
    let rest = &c[i + head.len()..];
    let e = rest.find("}").unwrap();
    rest[..e]
        .lines()
        .filter_map(|l| {
            let l = l.trim().trim_end_matches(';');
            let last = l.rsplit(|ch: char| ch == ' ' || ch == '*').next()?;
            if last.is_empty() {
                None
            } else {
                Some(last.to_string())
            }
        })
        .collect()
}

fn occurrences(text: &str, field: &str) -> Vec<usize> {
    let pat = format!("f->{field}");
    let b = text.as_bytes();
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(k) = text[i..].find(&pat) {
        let at = i + k;
        i = at + pat.len();
        let before_ok = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_');
        let after_ok = i >= b.len() || !(b[i].is_ascii_alphanumeric() || b[i] == b'_');
        if before_ok && after_ok {
            v.push(at);
        }
    }
    v
}

fn check_report(label: &str, cm: &PathBuf, s: &PathBuf) -> usize {
    let c = s.join(format!("{label}.c"));
    emit(cm, &c, &[("CAIMAN_FRAME_REPORT", "1")]);
    let text = fs::read_to_string(&c).unwrap();
    let reps = reports(&text);
    for (name, f) in &reps {
        let step = function_text(&text, &format!("int {name}_step(rt_fhdr* hh) {{"), &format!("void {name}_drop(rt_fhdr* hh) {{")).unwrap_or_else(|| panic!("{label}: no step for {name}"));
        let drop = function_text(&text, &format!("void {name}_drop(rt_fhdr* hh) {{"), "\n}\n").unwrap_or("");
        let labels: Vec<usize> = step.match_indices("\nR").filter(|(i, _)| step[i + 2..].split(':').next().map_or(false, |d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))).map(|(i, _)| i).collect();
        // A back edge: a goto to a label that was defined earlier.
        let has_loop = step.lines().enumerate().any(|(n, l)| {
            l.trim().strip_prefix("goto ").map_or(false, |g| {
                let lab = g.trim_end_matches(';');
                step.lines().take(n).any(|p| p.trim() == format!("{lab}: ;"))
            })
        });
        let members = struct_members(&text, name);
        let reported: BTreeSet<String> = f.reasons.keys().cloned().collect();
        let header: BTreeSet<String> = ["h", "ret", "smark"].iter().map(|s| s.to_string()).collect();
        let expected: BTreeSet<String> = reported.union(&header).cloned().collect();
        assert_eq!(members, expected, "{label}: {name}: the frame struct and the report disagree (risk e)");
        for (field, why) in &f.reasons {
            match why.as_str() {
                "param" => {}
                "crossing" => {
                    let o = occurrences(step, field);
                    assert!(!o.is_empty(), "{label}: {name}: crossing field {field} is never used");
                    let (first, last) = (o[0], *o.last().unwrap());
                    let between = labels.iter().any(|&l| first < l && l < last);
                    assert!(between || has_loop, "{label}: {name}: field {field} is in the frame but no resume label lies in its range and the function has no loop");
                }
                "drop" => {
                    let in_drop = !occurrences(drop, field).is_empty();
                    let slot = step.contains(&format!("rt_slot_push(&f->{field}"));
                    assert!(in_drop || slot, "{label}: {name}: field {field} is marked drop but neither fN_drop nor a resource slot reads it");
                }
                other => panic!("{label}: {name}: field {field} has the reason `{other}` (C3: only param, crossing and drop are allowed)"),
            }
        }
    }
    reps.len()
}

#[test]
fn every_frame_field_of_the_set_is_a_parameter_a_crossing_value_or_read_by_drop() {
    let s = scratch();
    let mut machines = 0;
    for name in SET {
        machines += check_report(name, &corpus(name), &s);
    }
    machines += check_report("sweep", &sweep_program(&s, 4), &s);
    machines += check_report("collatz_yield", &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bench/algos/tierS/collatz_yield.cm"), &s);
    machines += check_report("broker", &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../broker/broker.cm"), &s);
    assert!(SET.len() + 3 >= 10 && machines >= 20, "the set must hold at least 10 programs and many state machines, got {machines} machines");
}

#[test]
fn the_switch_off_keeps_every_temporary_in_the_frame_and_the_default_has_fewer_fields() {
    let s = scratch();
    let cm = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bench/algos/tierS/collatz_yield.cm");
    let (a, b) = (s.join("on.c"), s.join("off.c"));
    emit(&cm, &a, &[("CAIMAN_FRAME_REPORT", "1")]);
    emit(&cm, &b, &[("CAIMAN_FRAME_REPORT", "1"), ("CAIMAN_FRAME_LOCALS", "0")]);
    let (ta, tb) = (fs::read_to_string(&a).unwrap(), fs::read_to_string(&b).unwrap());
    let (ra, rb) = (reports(&ta), reports(&tb));
    let (na, nb): (usize, usize) = (ra.values().map(|f| f.reasons.len()).sum(), rb.values().map(|f| f.reasons.len()).sum());
    assert!(na < nb, "default {na} fields, switched off {nb}");
}

/// A cancel sweep: the worker polls at its function entries, its loop and its suspensions; `main` lets it run `k` rounds
/// before it cancels, for every `k` from 0 to `n`. Every poll position of the worker is hit by some `k`.
fn sweep_program(dir: &PathBuf, n: usize) -> PathBuf {
    let src = format!(
        r#"// Lane 138: cancel at every poll position of a worker that holds Bytes across suspensions and keeps loop values in locals.
fn tick(x: Int): Int with Suspend {{
    yield();
    x + 1
}}
fn worker(c: Channel[Int], own: unique Bytes): Int with Suspend {{
    var a = bytes_new(8);
    var s = 0;
    var i = 0;
    while i < 3 {{
        s = s + tick(i);
        i = i + 1;
    }}
    var b = bytes_new(16);
    bytes_set(b, 0, 7);
    let v = recv(c);
    var j = 0;
    var acc = 0;
    while j < 50 {{
        acc = acc + (j * 3) % 7;
        j = j + 1;
    }}
    let t = s + v + acc + bytes_len(a) + bytes_len(b);
    yield();
    t + bytes_len(own)
}}
pub fn main() with Spawn, Suspend {{
    var k = 0;
    while k <= {n} {{
        let c = channel(1, Block);
        let h = spawn worker(c, bytes_new(4));
        var r = 0;
        while r < k {{
            yield();
            r = r + 1;
        }}
        cancel(h);
        yield();
        print("cancelled at", k);
        k = k + 1;
    }}
    var m = 0;
    while m <= {n} {{
        let c2 = channel(1, Block);
        let h2 = spawn worker(c2, bytes_new(4));
        discard send(c2, m);
        var q = 0;
        while q < m {{
            yield();
            q = q + 1;
        }}
        print("joined after", m);
        yield();
        cancel(h2);
        yield();
        m = m + 1;
    }}
    print("done", k)
}}
"#,
        n = n
    );
    let p = dir.join(format!("sweep{n}.cm"));
    fs::write(&p, src).unwrap();
    p
}

fn run_poisoned(label: &str, cm: &PathBuf, s: &PathBuf) {
    let (want, want_code) = {
        let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(cm).output().unwrap();
        (printed(&o), o.status.code())
    };
    let c = s.join(format!("{label}_poison.c"));
    emit(cm, &c, &[("CAIMAN_FRAME_POISON", "1")]);
    let bin = s.join(format!("{label}_poison"));
    let o = Command::new("gcc")
        .args(["-O1", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .unwrap();
    assert!(o.status.success(), "{label}: gcc failed: {}", String::from_utf8_lossy(&o.stderr));
    let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
    assert_eq!(run.status.code(), want_code, "{label}: exit status differs from the interpreter: {}", String::from_utf8_lossy(&run.stderr));
    assert!(!String::from_utf8_lossy(&run.stderr).contains("Sanitizer"), "{label}: sanitizer report: {}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(printed(&run), want, "{label}: C with poisoned locals differs from the interpreter");
}

#[test]
fn poisoned_locals_at_every_resume_match_the_interpreter_under_asan_with_leak_detection() {
    let s = scratch();
    for name in SET {
        run_poisoned(name, &corpus(name), &s);
    }
    // Risks a and b: the sweep cancels at every poll position and reads loop values and temporaries after resumes.
    run_poisoned("sweep", &sweep_program(&s, 12), &s);
}

/// Risks c and d, as guards for any later promotion of frame values into registers (lane 138 builds no promotion, DECISIONS 103.80):
/// loops that hold values across a suspension and leave by `break`, `return` and `?`, with a `try` block and a cancel in between. The
/// values read after each exit must be the ones the interpreter computes, under poisoned locals.
fn exits_source() -> String {
    r#"// Lane 138: loop exits with values live across suspensions.
impl Error for Str { code: "E_STR", retryable: false, personal: false }
fn tick(x: Int): Int with Suspend { yield(); x + 1 }
fn scan(limit: Int): Int with Suspend {
    var i = 0;
    var acc = 0;
    while i < limit {
        let t = tick(i);
        if t % 7 == 0 { break; }
        acc = acc + t;
        if acc > 1000 { return acc * 2; }
        i = i + 1;
    }
    acc + i
}
fn step(x: Int): Result[Str, Int] with Suspend {
    if x > 4 { return Err("big"); }
    Ok(tick(x))
}
fn walk(n: Int): Result[Str, Int] with Suspend {
    var total = 0;
    var i = 0;
    while i < n {
        total = total + step(i)?;
        i = i + 1;
    }
    Ok(total)
}
fn guarded(n: Int): Result[Str, Int] with Suspend {
    let r = try {
        let w = walk(n)?;
        Ok(w + 100)
    };
    r
}
pub fn main() with Suspend {
    print(scan(5));
    print(scan(100));
    print(scan(1000));
    print(walk(3), walk(9));
    print(guarded(2), guarded(8));
}
"#
    .to_string()
}

/// How often `exits.cm` was written in this process (B-1849: once).
static EXITS_WRITES: AtomicUsize = AtomicUsize::new(0);

/// The path of `exits.cm`, written once per process (B-1849, DECISIONS 117.561): the tests of this file run on parallel threads and
/// share one scratch directory, and `fs::write` truncates before it writes, so a second writer showed a reader an empty or half-written
/// file. `get_or_init` makes a later caller wait for the first writer, and nobody writes the file again.
fn exits_program(dir: &PathBuf) -> PathBuf {
    static EXITS: OnceLock<PathBuf> = OnceLock::new();
    EXITS
        .get_or_init(|| {
            let p = dir.join("exits.cm");
            EXITS_WRITES.fetch_add(1, Ordering::SeqCst);
            fs::write(&p, exits_source()).unwrap();
            p
        })
        .clone()
}

#[test]
fn concurrent_callers_of_exits_program_read_the_whole_file_and_it_is_written_once() {
    let want = exits_source();
    let s = scratch();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (s, want) = (s.clone(), want.clone());
            std::thread::spawn(move || {
                for _ in 0..25 {
                    let p = exits_program(&s);
                    let got = fs::read_to_string(&p).unwrap();
                    assert_eq!(got, want, "a caller of exits_program read a file that is not the whole program");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(EXITS_WRITES.load(Ordering::SeqCst), 1, "exits.cm is written more than once in one process");
}

#[test]
fn loop_exits_read_the_values_the_interpreter_computes_with_poisoned_locals() {
    let s = scratch();
    run_poisoned("exits", &exits_program(&s), &s);
}

#[test]
fn a_block_that_pushes_no_slot_has_no_mark_and_a_resource_block_keeps_it() {
    let s = scratch();
    let count = |cm: &PathBuf, tag: &str, env: &[(&str, &str)]| {
        let c = s.join(format!("{tag}.c"));
        emit(cm, &c, env);
        let t = fs::read_to_string(&c).unwrap();
        (t.matches("rt_slot_mark()").count(), t.matches("rt_slot_push(&").count())
    };
    let plain = exits_program(&s);
    let (marks, pushes) = count(&plain, "exits_on", &[]);
    assert_eq!((marks, pushes), (0, 0), "a program with no resource binding keeps a slot mark");
    let (marks_off, _) = count(&plain, "exits_off", &[("CAIMAN_FRAME_LOCALS", "0")]);
    assert!(marks_off > 0, "the switch off must keep the marks");
    // A resource that is bound across a suspension is registered: its marks and pops stay.
    let res = corpus("rule_tests_can_2_on_unwind_runs_when_a_holding_riverflow_is_cancelled");
    let (marks, pushes) = count(&res, "res_on", &[]);
    assert!(pushes > 0 && marks > 0, "a function that binds a resource must keep its mark ({marks} marks, {pushes} pushes)");
}

/// Opus review finding (lane 138): the rewrites must not touch the bytes of a Caiman string literal, which the emitted C holds inline
/// with its length (`(rt_str){ "...", N }`). The literals spell frame fields, a slot pop and a string match on them.
fn literals_program(dir: &PathBuf) -> PathBuf {
    let src = r#"fn tick(x: Int): Int with Suspend { yield(); x + 1 }
fn w(n: Int): Int with Suspend {
    let a = n + 1;
    let b = a * 2;
    print("f->v1 f->v2 f->t1 f->t2 f->t3 f->v3 &f->t4 rt_slot_pop(f->smark); rt_slot_push(");
    let c = tick(b);
    print("f->v1 f->t2", c);
    c
}
fn name_of(s: Str): Int with Suspend {
    yield();
    match s {
        "f->t1" => 1,
        "rt_slot_pop(f->smark);" => 2,
        _ => 3,
    }
}
pub fn main() with Suspend {
    print(w(3));
    print(name_of("f->t1"), name_of("rt_slot_pop(f->smark);"), name_of("x"));
}
"#;
    let p = dir.join("literals.cm");
    fs::write(&p, src).unwrap();
    p
}

#[test]
fn string_literals_that_spell_frame_text_are_not_rewritten() {
    let s = scratch();
    run_poisoned("literals", &literals_program(&s), &s);
    // The same bytes in the emitted C, with and without the change.
    let (a, b) = (s.join("lit_on.c"), s.join("lit_off.c"));
    emit(&literals_program(&s), &a, &[]);
    emit(&literals_program(&s), &b, &[("CAIMAN_FRAME_LOCALS", "0")]);
    let (ta, tb) = (fs::read_to_string(&a).unwrap(), fs::read_to_string(&b).unwrap());
    for lit in ["f->v1 f->v2 f->t1 f->t2 f->t3 f->v3 &f->t4 rt_slot_pop(f->smark); rt_slot_push(", "rt_slot_pop(f->smark);", "f->t1"] {
        assert!(ta.contains(&format!("\"{lit}\"")) && tb.contains(&format!("\"{lit}\"")), "the literal `{lit}` changed in the emitted C");
    }
}
