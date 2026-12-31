//! Lane 065e (Opus review round 5, finding 1): gcc -O2 crashed with an internal compiler error on a function that held both
//! a self tail call (`goto tc_top`) and a mutual tail call (`musttail`). A function with a mutual musttail now lowers its
//! self tail calls as musttail too. This file runs the reproducer and the 43 generated programs of the review that crashed
//! (`tests/fuzz_tail/`, generator `gen.py`, seed 5): each builds at -O0 and -O2 and prints what the interpreter prints
//! and what main's build printed (`f<N>.expected`, recorded from a build of 2730a40).
//!
//! Lane 065f (Opus review round 6): gcc -O2 also crashed when it inlined a function holding a `goto` loop into one holding
//! a musttail, and refused a musttail inlined at a non-tail call site. Every emitted function that holds a musttail or a
//! lowered self tail call is now `noinline`. The generator `fuzz_tail/gen2.py` writes multi-function shapes; the gate runs
//! seeds 1 to 3 (1,000 programs each, 3,000 in all), `FUZZ_TAIL_NIGHTLY=1` runs seeds 1 to 30 (30,000). Each program must
//! build at -O0 and -O2 and print what the interpreter prints.
//!
//! Lane 065g (rule R, DECISIONS 103.68 update 7): `noinline` only on a self-loop function or a musttail function that a plain
//! call reaches. `gen2.py --shape=rpairs` writes the shape this leaves inlinable; the corpus test builds both shapes, takes
//! `FUZZ_TAIL_SEEDS` (a range such as 4-6) and `FUZZ_TAIL_OPTS`; the regression programs build at -O0, -O2, -O3 and
//! '-O2 -fpeel-loops'.
//!
//! Lane 065h (B1): a plain helper holding a loop, inlined into a musttail function (directly or through a loop-free helper),
//! crashed gcc -O2. Rule R now also marks such a loop holder `noinline` (only in programs with a musttail). The B1 repros
//! and variants (`repros_065/`) build at the four settings; `gen2.py --shape=lhelpers` is the third corpus shape.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod common;
use common::ledger::{self, UnitEnd};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// Lane 065g: the regression programs build at every one of these and equal the interpreter (the 065g reversal trigger
/// names -O3 and -O2 -fpeel-loops).
const ALL_OPTS: [&str; 4] = ["-O0", "-O2", "-O3", "-O2 -fpeel-loops"];
/// The whole corpus run must finish within this time (the laptop is loaded: it takes about two minutes).
const CAP: Duration = Duration::from_secs(900);

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let d = root().join("../scratch/fuzz_tail");
    fs::create_dir_all(&d).expect("scratch dir");
    d
}

fn emit(src: &Path, name: &str) -> PathBuf {
    let c = scratch().join(format!("{name}.c"));
    let e = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(e.status.success(), "--emit-c failed for {name}: {}", String::from_utf8_lossy(&e.stderr));
    c
}

/// Lane 577: the executable a `gcc` call of this program and flag set writes.
fn gcc_bin(name: &str, opt: &str) -> PathBuf {
    scratch().join(format!("{name}{}", opt.replace(' ', "")))
}

/// Lane 577: the gcc arguments of `gcc` below, as one list, so the ledger key hashes what gcc gets.
fn gcc_args(c: &Path, bin: &Path, opt: &str) -> Vec<OsString> {
    let mut a: Vec<OsString> = opt.split(' ').map(OsString::from).collect();
    a.extend(["-w", "-o"].map(OsString::from));
    a.push(bin.into());
    a.push(c.into());
    a.push("-lm".into());
    a
}

fn gcc(c: &Path, name: &str, opt: &str) -> PathBuf {
    let bin = gcc_bin(name, opt);
    let g = Command::new("gcc").args(gcc_args(c, &bin, opt)).output().expect("run gcc");
    assert!(g.status.success(), "gcc {opt} failed for {name}: {}", String::from_utf8_lossy(&g.stderr));
    bin
}

fn stdout(cmd: &mut Command) -> String {
    String::from_utf8_lossy(&cmd.output().expect("run").stdout).to_string()
}

#[test]
fn a_function_with_a_self_and_a_mutual_tail_call_builds_at_o0_and_o2() {
    let src = root().join("tests/repros_065/ice13_self_goto_and_mutual_musttail.cm");
    let c = emit(&src, "ice13");
    let text = fs::read_to_string(&c).expect("read the C");
    // The mixed function keeps no jump to its top: both of its tail calls are musttail.
    assert!(!text.contains("goto tc_top;"), "a function with a mutual musttail must not also jump to its top");
    assert!(text.matches("__attribute__((musttail))").count() >= 2, "the self tail call is musttail too");
    let want = stdout(Command::new(BIN).arg(&src));
    assert_eq!(want, "16\n");
    for opt in ALL_OPTS {
        assert_eq!(stdout(&mut Command::new(gcc(&c, "ice13", opt))), want, "ice13 at {opt}");
    }
}

#[test]
fn a_function_with_only_a_self_tail_call_still_jumps_to_its_top() {
    let src = scratch().join("only_self.cm");
    fs::write(&src, "fn cnt(n: Int, acc: Int): Int { if n == 0 { acc } else { cnt(n - 1, acc + 1) } }\npub fn main() { print(cnt(1000, 0)); }\n").expect("write");
    let text = fs::read_to_string(emit(&src, "only_self")).expect("read the C");
    assert!(text.contains("goto tc_top;") && !text.contains("musttail"), "R-TCE-1 stays a jump when no mutual call is present");
}

#[test]
fn the_generated_programs_build_at_o0_and_o2_and_equal_the_interpreter_and_mains_build() {
    let dir = root().join("tests/fuzz_tail");
    let ids: Vec<String> = fs::read_to_string(dir.join("ice_ids.txt")).expect("ice_ids").split_whitespace().map(String::from).collect();
    assert_eq!(ids.len(), 43, "the review's 43 programs");
    let start = Instant::now();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::SeqCst);
                let Some(id) = ids.get(k) else { break };
                assert!(start.elapsed() < CAP, "the fuzz corpus run exceeded its runtime cap of {CAP:?}");
                let name = format!("f{id}");
                let src = dir.join(format!("{name}.cm"));
                let want = fs::read_to_string(dir.join(format!("{name}.expected"))).expect("expected");
                assert_eq!(stdout(Command::new(BIN).arg(&src)), want, "{name}: the interpreter differs from main's build");
                let c = emit(&src, &name);
                for opt in ALL_OPTS {
                    assert_eq!(stdout(&mut Command::new(gcc(&c, &name, opt))), want, "{name} at {opt} differs from main's build");
                }
            });
        }
    });
}

/// Output equality for the generated corpus. Lines are equal as text, or both are a float that parses to the same f64: the
/// interpreter and C (main's build too) print an exact-tie float with a different last digit, `82.99905395507813`
/// against `82.99905395507812` (seed 19, program 138 of the nightly run; no tail call in that program).
fn same_output(a: &str, b: &str) -> bool {
    let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    la.len() == lb.len()
        && la.iter().zip(&lb).all(|(x, y)| {
            x == y
                || match (x.parse::<f64>(), y.parse::<f64>()) {
                    (Ok(p), Ok(q)) if x.contains('.') && y.contains('.') => p == q,
                    _ => false,
                }
        })
}

#[test]
fn the_committed_repros_build_at_every_opt_level_and_equal_the_interpreter() {
    for name in ["repro_w4_ice_inlined_goto", "repro_z2_unit_musttail", "dl_self_deadline_85"] {
        let src = root().join(format!("tests/repros_065/{name}.cm"));
        let want = stdout(Command::new(BIN).arg(&src));
        assert!(!want.is_empty(), "{name}: the interpreter printed nothing");
        let c = emit(&src, name);
        for opt in ALL_OPTS {
            assert_eq!(stdout(&mut Command::new(gcc(&c, name, opt))), want, "{name} at {opt}");
        }
    }
}

#[test]
fn the_b1_loop_helper_repros_build_at_every_opt_level_and_equal_the_interpreter() {
    let dir = root().join("tests/repros_065");
    let mut srcs: Vec<PathBuf> = vec![dir.join("repro_b1_loop_helper_ice.cm"), dir.join("repro_b1_transitive_loop_helper_ice.cm")];
    let mut vs: Vec<PathBuf> = fs::read_dir(dir.join("b1_variants")).expect("variants").map(|e| e.unwrap().path()).collect();
    vs.sort();
    assert_eq!(vs.len(), 36, "36 variants");
    srcs.extend(vs);
    for src in srcs {
        let name = format!("b1_{}", src.file_stem().unwrap().to_string_lossy());
        let want = stdout(Command::new(BIN).arg(&src));
        assert!(!want.is_empty(), "{name}: the interpreter printed nothing");
        let c = emit(&src, &name);
        for opt in ALL_OPTS {
            assert_eq!(stdout(&mut Command::new(gcc(&c, &name, opt))), want, "{name} at {opt}");
        }
    }
}

/// The `noinline` definitions of the C text, by function short name.
fn noinline_defs(text: &str, stem: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.ends_with(") {") && l.starts_with("__attribute__((noinline)) ") && l.contains(&format!("{stem}__")))
        .map(|l| l.split(&format!("{stem}__")).nth(1).unwrap().split('(').next().unwrap().to_string())
        .collect()
}

#[test]
fn rule_r_narrows_noinline_to_self_loops_and_functions_a_plain_call_reaches() {
    // lp holds a goto loop (noinline). ev is called by main with a plain call (noinline). od is only entered through the
    // lowered musttail of ev, so it stays inlinable. plain has no tail call.
    let src = scratch().join("noinline_shape.cm");
    fs::write(&src, "fn plain(n: Int): Int { n + 1 }\nfn lp(n: Int, a: Int): Int { if n == 0 { a } else { lp(n - 1, a + 1) } }\nfn ev(n: Int): Bool { if n == 0 { true } else { od(n - 1) } }\nfn od(n: Int): Bool { if n == 0 { false } else { ev(n - 1) } }\npub fn main() { print(plain(1)); print(lp(10, 0)); print(ev(10)); }\n").expect("write");
    let text = fs::read_to_string(emit(&src, "noinline_shape")).expect("read the C");
    let mut defs = noinline_defs(&text, "noinline_shape");
    defs.sort();
    assert_eq!(defs, ["ev", "lp"], "lp (goto) and ev (plain call from main) are noinline; od and plain are not");
    // A plain call to od from outside the cycle makes od noinline too.
    fs::write(&src, "fn ev(n: Int): Bool { if n == 0 { true } else { od(n - 1) } }\nfn od(n: Int): Bool { if n == 0 { false } else { ev(n - 1) } }\nfn cl(n: Int): Bool { od(n) == od(n + 1) }\npub fn main() { print(ev(10)); print(cl(4)); }\n").expect("write");
    let text = fs::read_to_string(emit(&src, "noinline_shape")).expect("read the C");
    let mut defs = noinline_defs(&text, "noinline_shape");
    defs.sort();
    assert_eq!(defs, ["ev", "od"], "both are reached by a plain call");
}

#[test]
fn the_multi_function_corpus_builds_at_o0_and_o2_and_equals_the_interpreter() {
    // Lane 577: opened first, so the default deadline counts from the start of the test and not from after the generation.
    let led = common::ledger::global("fuzz_tail");
    let nightly = std::env::var("FUZZ_TAIL_NIGHTLY").is_ok();
    // Lane 065g: FUZZ_TAIL_SEEDS=4-6 (or one seed, `7`) picks the seeds so the nightly can run in chunks; unset keeps
    // seeds 1 to 3 (1 to 30 in the nightly).
    let seeds: Vec<u32> = match std::env::var("FUZZ_TAIL_SEEDS") {
        Ok(r) => {
            let (a, b) = r.split_once('-').unwrap_or((r.as_str(), r.as_str()));
            (a.trim().parse().expect("FUZZ_TAIL_SEEDS first seed")..=b.trim().parse().expect("FUZZ_TAIL_SEEDS last seed")).collect()
        }
        Err(_) if nightly => (1..=30).collect(),
        Err(_) => vec![1, 2, 3],
    };
    // The gate builds at -O0 and -O2; the nightly adds -O3 and '-O2 -fpeel-loops' (the 065g reversal trigger). FUZZ_TAIL_OPTS
    // (comma-separated, for example `-O0,-O2,-O3,-O2 -fpeel-loops`) overrides both.
    let opts: Vec<String> = std::env::var("FUZZ_TAIL_OPTS")
        .unwrap_or_else(|_| if nightly { "-O0,-O2,-O3,-O2 -fpeel-loops".into() } else { "-O0,-O2".into() })
        .split(',')
        .map(|o| o.to_string())
        .collect();
    let gen = root().join("tests/fuzz_tail/gen2.py");
    let dir = scratch().join(if nightly { "gen2_nightly" } else { "gen2" });
    let _ = fs::remove_dir_all(&dir);
    let mut progs = Vec::new();
    // The default shape, the `rpairs` shape (lane 065g: mutual pairs and rings with a plain call site in the group) and the
    // `lhelpers` shape (lane 065h: loop helpers called from tail-call groups). FUZZ_TAIL_SHAPES (`default`, `rpairs`,
    // `lhelpers`, comma-separated, all three by default) selects shapes.
    let want = std::env::var("FUZZ_TAIL_SHAPES").unwrap_or_else(|_| "default,rpairs,lhelpers".into());
    for (shape, tag, key) in [("", "s", "default"), ("--shape=rpairs", "r", "rpairs"), ("--shape=lhelpers", "l", "lhelpers")] {
        if !want.split(',').any(|w| w == key) {
            continue;
        }
        for seed in &seeds {
            let d = dir.join(format!("{tag}{seed}"));
            let mut cmd = Command::new("python3");
            cmd.arg(&gen).arg(&d).arg("1000").arg(seed.to_string());
            if !shape.is_empty() {
                cmd.arg(shape);
            }
            assert!(cmd.status().expect("run gen2.py").success(), "gen2.py failed for seed {seed} {shape}");
            for t in 0..1000 {
                progs.push(d.join(format!("g{t}.cm")));
            }
        }
    }
    assert!(!progs.is_empty() && progs.len() % 1000 == 0, "1,000 generated programs per seed and shape");
    // About 0.45 s per program and build was measured on the loaded laptop (065f); the cap is 1.5 s, so a run of any size
    // (seeds, shapes, flags) gets a proportional limit. The nightly's per-chunk limit is the same rule.
    let cap = Duration::from_secs_f64((progs.len() * opts.len()) as f64 * 1.5).max(Duration::from_secs(7200));
    // Lane 577: with CAIMAN_LEDGER_DIR set, a unit (one program at one gcc flag set) that ended equal in this tree is carried, and no
    // unit starts after the deadline (D3, D6); without it `led` is None and nothing below changes.
    let mode = led.map(|l| l.mode("fuzz_tail", progs.len() * opts.len()));
    let fresh_times: Mutex<Vec<(f64, String)>> = Mutex::new(Vec::new());
    let start = Instant::now();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::SeqCst);
                let Some(src) = progs.get(k) else { break };
                assert!(start.elapsed() < cap, "the multi-function corpus run exceeded its cap of {cap:?}");
                if led.map_or(false, |l| l.past_deadline()) {
                    break;
                }
                // A failing assertion below counts one failed unit (the guard), and the program is not recorded.
                let guard = mode.as_ref().map(|m| m.guard());
                let name = format!("{}_{}", src.parent().unwrap().file_name().unwrap().to_string_lossy(), src.file_stem().unwrap().to_string_lossy());
                let run = Command::new(BIN).arg(src).output().expect("interpreter");
                assert!(run.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&run.stderr));
                let want = String::from_utf8_lossy(&run.stdout).to_string();
                let c = emit(src, &name);
                // The hashes of the C text and of the interpreter's output are taken once per program.
                let hashes = led.and_then(|_| {
                    let h = ledger::sha256_file(&c).and_then(|ch| Ok((ch, ledger::sha256_bytes(&ledger::expected_bytes(&run.stdout, run.status.code()))?)));
                    h.map_err(|e| eprintln!("ledger: {name}: {e}; the program runs and is not recorded")).ok()
                });
                for opt in &opts {
                    if led.map_or(false, |l| l.past_deadline()) {
                        break;
                    }
                    let mut key = None;
                    if let (Some(l), Some((ch, eh))) = (led, &hashes) {
                        let bin = gcc_bin(&name, opt);
                        match ledger::sha256_bytes(&ledger::args_bytes(&gcc_args(&c, &bin, opt), &bin, &c)) {
                            Ok(ah) => {
                                let k = ledger::key_from(ch, &ah, eh);
                                if l.carried(&k) {
                                    if let Some(m) = &mode {
                                        m.unit(UnitEnd::Carried);
                                    }
                                    continue;
                                }
                                key = Some(k);
                            }
                            Err(e) => eprintln!("ledger: {name}: {e}; the unit runs and is not recorded"),
                        }
                    }
                    let t0 = Instant::now();
                    let bin = gcc(&c, &name, opt);
                    let got = stdout(&mut Command::new(&bin));
                    assert!(same_output(&got, &want), "{name} at {opt} differs from the interpreter ({}): {got:?} against {want:?}", src.display());
                    if let (Some(l), Some(k)) = (led, &key) {
                        let secs = t0.elapsed().as_secs_f64();
                        l.record(k, secs);
                        fresh_times.lock().unwrap_or_else(|e| e.into_inner()).push((secs, format!("{name} {opt}")));
                    }
                    if let Some(m) = &mode {
                        m.unit(UnitEnd::Compiled);
                    }
                    let _ = fs::remove_file(&bin);
                }
                let _ = fs::remove_file(&c);
                guard.map(|g| g.disarm());
            });
        }
    });

    // Lane 577 (D6): the counts of this invocation, its slowest fresh units (the seconds column answers B-796), and the BUDGET
    // failure when units are left; a failing program already panicked inside its worker.
    if let Some(m) = &mode {
        let c = m.finish();
        eprintln!("{}", c.line("fuzz_tail"));
        let mut times = fresh_times.into_inner().unwrap_or_else(|e| e.into_inner());
        times.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let slow: Vec<String> = times.iter().take(10).map(|(t, n)| format!("{n} {t:.3} s")).collect();
        eprintln!("ledger fuzz_tail: slowest fresh units: {}", slow.join(", "));
        assert!(c.left() == 0, "{}", c.budget_line());
    }
}
