//! caiman-proto: a thin vertical slice of the Caiman core calculus.
//!
//! Pipeline: lex and parse, then the effect checker, then the type and ownership checker,
//! then the deterministic interpreter.
//! Usage: `caiman-proto [--seed N] [--loss P] [--max-delay K] [--max-skew S] [--torn] <file.cm>`
//! prints the scheduler trace. With `--seed`, the run is the seeded simulator (N4): the trace gets
//! the fault events and a final `trace-hash:` line (FNV-1a 64 of the trace bytes).

mod advise;
mod allocs;
mod audit;
mod cbind;
mod diag;
mod doc;
pub mod doctor;
mod each;
mod fix_modes;
mod fix_snippets;
mod frame_live;
mod ide_ast;
mod ide_complete;
mod index;
mod cgen;
mod changed_reach;
mod checker;
mod interp;
mod lsp;
mod lsp_audit;
mod mcp;
mod sdk_new;
mod tailcall;
mod templower;
pub mod fmt;
mod layout;
pub mod lexer;
pub mod loader;
mod lower;
mod patlower;
mod wirelower;
mod mir;
mod mir_cli;
mod mir_dump;
mod mir_hir;
mod mir_lower;
mod mir_opt;
mod mir_verify;
mod mono;
mod parser;
mod lint_cli;
mod lint_size;
pub mod lint_style;
mod pkg;
mod proto_gen;
pub mod recipes_cli;
mod resolve;
mod rewrite_imports;
mod rodata_lib;
pub mod scip;
pub mod sdk_build;
mod sha256;
mod unqualify;
mod testlower;
mod testrun;
mod benchrun;
mod types;
#[cfg(test)]
mod loader_tests;
#[cfg(test)]
mod lint_size_tests;
#[cfg(test)]
mod pkg_tests;
#[cfg(test)]
mod mir_tests;
#[cfg(test)]
mod mir_check_tests;
#[cfg(test)]
mod mir_own_tests;
#[cfg(test)]
mod is_tests;
#[cfg(test)]
mod move_tests;
#[cfg(test)]
mod rule_tests;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod mutation_tests;
#[cfg(test)]
mod sim_tests;

use interp::{RunOutput, SimConfig};
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

/// Parse and check a program. Returns the program and notes (inferred effects of private
/// functions), or the diagnostics.
fn front_end(src: &str) -> Result<(parser::Program, Vec<String>), Vec<String>> {
    front_end_prog(parser::parse(src).map_err(|e| vec![e])?)
}

/// Maps a `LoadError` to its CLI stderr output and exit code (B-1344: E1501 from syntactic package rules emits the same
/// diagnostic lines and exit status `1` as E1501 from the typed pass).
pub(crate) fn load_error_exit(err: loader::LoadError, path: &str) -> ExitCode {
    match err {
        loader::LoadError::Fatal(msg) => {
            let lines: Vec<String> = msg.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect();
            if !lines.is_empty() && lines.iter().all(|l| l.starts_with("error[E1501]:")) {
                diag::emit(&lines, path);
                ExitCode::from(1)
            } else {
                diag::emit_fatal(&msg, path);
                ExitCode::from(2)
            }
        }
        loader::LoadError::Diags(diags) => {
            diag::emit(&diags, path);
            ExitCode::from(1)
        }
    }
}

/// Sets the package names for which the opt-in lint W1612 (`limits.warn_non_tail_self_call`, B-479, B-1449) is on.
pub(crate) fn set_w1612_pkgs(loaded: &loader::Loaded) {
    let w1612_pkgs: std::collections::HashSet<String> = loaded
        .world
        .manifests
        .iter()
        .filter(|m| m.warn_non_tail_self_call)
        .map(|m| m.name.clone())
        .collect();
    tailcall::set_non_tail_pkgs(w1612_pkgs);
}

/// Loads the program of a command-line file. A problem with the files exits 2 (`error: ...`); diagnostics are printed as
/// the front end prints them, and the exit status is 1.
fn load_or_exit(path: &str) -> Result<loader::Loaded, ExitCode> {
    let loaded = loader::load_program(path).map_err(|e| load_error_exit(e, path))?;
    // The entry package's `stack_mb` goes to cgen inside `loader::load_program` (lane 560, DECISIONS 117.560 D3; lane 393 set it here).
    // The opt-in lint W1612 (B-479, B-1449): on only for functions whose package manifest sets `warn_non_tail_self_call` under `[limits]`.
    set_w1612_pkgs(&loaded);
    Ok(loaded)
}

/// The checks and lowering of `front_end`, on a program that is already parsed (the test runner builds its own).
fn front_end_prog(prog: parser::Program) -> Result<(parser::Program, Vec<String>), Vec<String>> {
    front_end_mono(prog).map(|(prog, notes, _)| (prog, notes))
}

/// `front_end_prog` for a loaded program: the package rules that need the types run after the type check (lane 447).
fn front_end_loaded(prog: parser::Program, typed: &pkg::TypedCtx) -> Result<(parser::Program, Vec<String>), Vec<String>> {
    front_end_typed(prog, Some(typed)).map(|(prog, notes, _)| (prog, notes))
}

/// Lane 499: `test` and `bench` build a program whose `main` is their own dispatcher (`testlower::build` drops the written one), so the
/// package rules that need the types never see the written `main`. The program without its test, examples and bench items goes through
/// the front-end checks up to `types::check_infer_facts` once more (no lowering, no warnings), and only the errors from `pkg::typed_checks`
/// (E1501, E1502, E1407 for R-TRT-10, and lane 539's E0706) are returned: any other error in `main` (including plain non-exhaustive match
/// E1407 / R-MAT-2, B-1861) stays ignored by `test` and `bench`. The callers run it before they check the built program, so a rule
/// broken in `main` and in a helper is reported at the plain run's line. Nothing runs without a declared package or a `main`.
pub(crate) fn typed_rules_of_main(prog: &parser::Program, typed: &pkg::TypedCtx) -> Vec<String> {
    if !typed.active() || !prog.fns.iter().any(|f| f.name == "main") {
        return Vec::new();
    }
    let mut own = prog.clone();
    own.tests.clear();
    own.examples.clear();
    own.benches.clear();
    // Only the typed package checks run: nothing is lowered, non-package errors in `main` are ignored, and no warning is printed a second time.
    match run_pre_pkg_checks(&mut own) {
        Ok((_, _, _, _, facts)) => pkg::typed_checks(typed, &facts),
        Err(_) => Vec::new(),
    }
}

/// `front_end_prog`, and the monomorphization stats (lane 035 S1) for `--emit-mono-stats`.
fn front_end_mono(prog: parser::Program) -> Result<(parser::Program, Vec<String>, mono::MonoStats), Vec<String>> {
    front_end_typed(prog, None)
}

fn run_pre_pkg_checks(prog: &mut parser::Program) -> Result<(checker::Report, Vec<String>, Vec<String>, Vec<(String, parser::Type)>, types::PkgFacts), Vec<String>> {
    wirelower::run(prog)?;
    // Or-patterns and nested patterns become flat ones first, so every later stage sees only the old forms (lane 153).
    patlower::run(prog)?;
    // `T::A(1)` with an enum `T` beside a type parameter `T` and no bound declaring `A` is the enum's variant (lane 448, B-1087).
    types::resolve_param_variants(prog);
    // The parameter modes are normalised first, by kind, so every check sees the internal modes (D3).
    types::normalise_modes(prog)?;
    // The `each` cells of examples rows (lane 131): their types and `where` functions; the runner expands them.
    let each_errs = each::check(prog);
    if !each_errs.is_empty() {
        return Err(each_errs);
    }
    // A registry becomes a generated function before the checks (lane 035 S6, R-TRT-11).
    mono::lower_registries(prog)?;
    // The implicit coercions to `dyn` are marked before the checks (lane 035 S3, R-TRT-9).
    mono::insert_coercions(prog);
    let report = checker::check(prog);
    if !report.errors.is_empty() {
        return Err(patlower::explain(report.errors));
    }
    let (type_errs, lint, rets, facts) = types::check_infer_facts(prog, &report.inferred);
    Ok((report, type_errs, lint, rets, facts))
}

/// The checks of the front end up to and with the typed package rules (`pkg::typed_checks`, when the context of a loaded program is
/// given): what the plain run decides before it lowers anything. Returns the checker's report, the lint notes, the inferred return types and
/// the temporaries of the program as written (lane 576, for `templower`).
fn front_end_checks(prog: &mut parser::Program, typed: Option<&pkg::TypedCtx>) -> Result<(checker::Report, Vec<String>, Vec<(String, parser::Type)>, types::TempFacts), Vec<String>> {
    let (report, type_errs, lint, rets, facts) = run_pre_pkg_checks(prog)?;
    // Lane 447 (B-868, B-774): the package rules that need the types. Check opaque-type E0706 before returning
    // missing-field type errors so external packages never learn private field names of an opaque struct.
    if let Some(ctx) = typed.filter(|c| c.active()) {
        let errs = pkg::typed_checks(ctx, &facts);
        if !type_errs.is_empty() {
            let opaque_errs: Vec<String> = errs.into_iter().filter(|e| e.starts_with("error[E0706]")).collect();
            if !opaque_errs.is_empty() {
                return Err(opaque_errs);
            }
            return Err(patlower::explain(type_errs));
        }
        if !errs.is_empty() {
            return Err(errs);
        }
    } else if !type_errs.is_empty() {
        return Err(patlower::explain(type_errs));
    }
    Ok((report, lint, rets, facts.temps))
}

/// `front_end_mono`, and the typed package rules (`pkg::typed_checks`) when the context of a loaded program is given.
fn front_end_typed(mut prog: parser::Program, typed: Option<&pkg::TypedCtx>) -> Result<(parser::Program, Vec<String>, mono::MonoStats), Vec<String>> {
    let (report, lint, rets, temps) = front_end_checks(&mut prog, typed)?;
    // Lane 576 (ruling 118.38, DECISIONS 117.576 D3): every temporary becomes a hidden `let` (the normal form) before anything moves a
    // node, since the facts are node addresses; the program is checked again when the pass changed a function.
    templower::normal_form(&mut prog, &temps, templower::mode())?;
    // The checks passed: the reserved lines of the catch-all copies go back to the rows' real lines (lane 153).
    patlower::unmark(&mut prog);
    // `fn f(x: Int) = expr;` without a return type: write the inferred type where the backends read it.
    for (name, ty) in rets {
        if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
            f.ret = Some(ty);
        }
    }
    // Trait method calls become calls of their impl functions, and generic functions become instances (lane 035, mono.rs).
    let stats = mono::monomorphize(&mut prog);
    // lane 035 review (batch A): the instances are checked again as concrete code. A generic body cannot tell whether
    // its `T` is a resource or holds a `Cell`, so its linear (R-OWN-7) and Send (R-SND-3) rules apply at the instance.
    if stats.total > 0 {
        let inst = checker::check(&prog);
        if !inst.errors.is_empty() {
            return Err(inst.errors);
        }
        let (inst_errs, _, _) = types::check_infer(&prog, &inst.inferred);
        if !inst_errs.is_empty() {
            return Err(inst_errs);
        }
    }
    // `x is p` is checked as written and run as `match x { p => .. }` (lane 037).
    lower::lower_is(&mut prog);
    // R-TCE-1: a self call that looks like a tail call and is excluded is a warning, on every backend's path.
    // Text mode prints them now; with `--diagnostics=json` they are held for the run's JSON document (B-541).
    let warns = tailcall::warnings(&prog);
    if diag::json_on() {
        diag::defer_warnings(&warns);
    } else {
        for w in warns {
            eprintln!("{}", loader::show_lines(&w));
        }
    }
    let notes = report
        .inferred
        .iter()
        .map(|(name, effs)| format!("note: inferred effects of private `{}`: {:?}", name, effs))
        .chain(lint)
        .collect();
    Ok((prog, notes, stats))
}

/// `--emit-mono-stats <file.cm>` (lane 035 S1): the instance count of each generic function and the total.
fn emit_mono_stats_cli(args: &[String]) -> ExitCode {
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: caiman-proto --emit-mono-stats <file.cm>");
        return ExitCode::from(2);
    };
    let loaded = match loader::load_program(path) {
        Ok(l) => l,
        Err(e) => return load_error_exit(e, path),
    };
    set_w1612_pkgs(&loaded);
    match front_end_typed(loaded.prog, Some(&loaded.typed)) {
        Ok((_, _, stats)) => {
            print!("{}", mono::stats_text(&stats));
            ExitCode::SUCCESS
        }
        Err(errs) => {
            for e in errs {
                eprintln!("{}", loader::show_lines(&e));
            }
            ExitCode::from(1)
        }
    }
}

/// Parse, check, and run a program. Front-end problems come back as diagnostics.
/// Outside the test runner a reached `fn f(..) = todo;` says so (lane 186, B-749): its `__unit("todo", ...)` record
/// is printed to stderr as `not implemented: f`; the runner reads the record itself and gives verdict `todo`.
/// Lane 221: a reached body-less `@foreign` function prints its `__unit("foreign", ...)` text the same way.
pub(crate) fn report_todo(out: &RunOutput) {
    for u in out.units.iter().filter(|u| u.kind == "todo" || u.kind == "foreign") {
        eprintln!("{}", u.name);
    }
}

pub fn run_source(src: &str) -> Result<RunOutput, Vec<String>> {
    let (prog, _notes) = front_end(src)?;
    Ok(interp::run(&prog))
}

/// Like `run_source`, under the seeded simulator.
pub fn run_source_seeded(src: &str, cfg: SimConfig) -> Result<RunOutput, Vec<String>> {
    let (prog, _notes) = front_end(src)?;
    Ok(interp::run_with(&prog, Some(cfg)))
}

/// FNV-1a 64 over the trace bytes: each line followed by a newline.
pub fn trace_hash(trace: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // An `eprint` entry (lane 076) is not part of the trace: the hash is the same with or without eprint calls.
    for line in trace.iter().filter(|l| !l.starts_with(interp::EPRINT_MARK)) {
        for b in line.bytes().chain(std::iter::once(b'\n')) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

const USAGE: &str =
    "usage: caiman-proto [--seed N] [--loss P] [--max-delay K] [--max-skew S] [--torn] [--test-clock] <file.cm> [args...]\n       caiman-proto --run-c [--test-clock] <file.cm> [args...]\n       caiman-proto --unqualify [--check] <file|dir>...";

/// Parsed command line: the file, the seeded configuration if `--seed` was given, and the program's own
/// arguments (everything after the file, read by `arg(i)`, DECISIONS.md 25.4).
struct Cli {
    path: String,
    sim: Option<SimConfig>,
    prog_args: Vec<String>,
}

fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut sim: Option<SimConfig> = None;
    let mut knobs: Vec<(String, String)> = Vec::new();
    let mut torn = false;
    let mut path = None;
    let mut prog_args = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        if path.is_some() {
            // Everything after the file belongs to the program.
            prog_args.push(a.clone());
            prog_args.extend(it.by_ref().cloned());
            break;
        }
        match a.as_str() {
            "--torn" => torn = true,
            "--test-clock" => interp::set_test_clock(true),
            "--seed" | "--loss" | "--max-delay" | "--max-skew" => {
                let v = it.next().ok_or_else(|| format!("{} needs a value", a))?;
                knobs.push((a.clone(), v.clone()));
            }
            s if s.starts_with("--") => return Err(format!("unknown option `{}`", s)),
            _ => path = Some(a.clone()),
        }
    }
    for (k, v) in &knobs {
        if k == "--seed" {
            let seed: u64 = v.parse().map_err(|_| format!("--seed expects a number, got `{}`", v))?;
            sim = Some(SimConfig::new(seed));
        }
    }
    if let Some(cfg) = sim.as_mut() {
        cfg.torn = torn;
        for (k, v) in &knobs {
            match k.as_str() {
                "--loss" => {
                    cfg.loss_permille = v.parse().map_err(|_| format!("--loss expects per mille, got `{}`", v))?;
                    if cfg.loss_permille > 1000 {
                        return Err("--loss is per mille, at most 1000".to_string());
                    }
                }
                "--max-delay" => cfg.max_delay = v.parse().map_err(|_| format!("--max-delay expects a number, got `{}`", v))?,
                "--max-skew" => cfg.max_skew = v.parse().map_err(|_| format!("--max-skew expects a number, got `{}`", v))?,
                _ => {}
            }
        }
    } else if torn || knobs.iter().any(|(k, _)| k != "--seed") {
        return Err("--loss, --max-delay, --max-skew and --torn need --seed".to_string());
    }
    let path = path.ok_or_else(|| USAGE.to_string())?;
    Ok(Cli { path, sim, prog_args })
}

/// `caiman-proto --emit-contexts [--dot|--json] <file.cm>`: the package graph as text (default), DOT or JSON.
fn emit_contexts_cli(args: &[String]) -> ExitCode {
    let dot = args.iter().any(|a| a == "--dot");
    let json = args.iter().any(|a| a == "--json");
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: caiman-proto --emit-contexts [--dot|--json] <file.cm>");
        return ExitCode::from(2);
    };
    match pkg::load(path) {
        Ok((world, limits)) => {
            let a = pkg::analyze(&world, &limits);
            print!("{}", if json { pkg::emit_json(&a) } else if dot { pkg::emit_dot(&a) } else { pkg::emit_text(&a) });
            ExitCode::SUCCESS
        }
        Err(e) => {
            diag::emit_fatal(&e, path);
            ExitCode::from(2)
        }
    }
}

/// `caiman-proto --lock-write DIR` (lane 340, DECISIONS 117.340): writes `DIR/caiman.lock`, the SHA-256 of every `c_sources`
/// file and every file under `DIR/vendor/` in `sha256sum` format, and prints the lines written. Exit 0, or 1 with the reason.
fn lock_write_cli(args: &[String]) -> ExitCode {
    let [dir] = args else {
        eprintln!("usage: caiman-proto --lock-write DIR");
        return ExitCode::from(2);
    };
    match pkg::lock_write(dir) {
        Ok(lines) => {
            for l in &lines {
                println!("{}", l);
            }
            println!("lock: wrote {} files to {}/{}", lines.len() - 1, dir.trim_end_matches('/'), pkg::LOCK_FILE);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", e);
            ExitCode::from(1)
        }
    }
}

/// `caiman-proto --lock-check DIR` (lane 340): runs only the lock check of the package in DIR. Prints `lock: ok N files` and
/// exits 0, or prints each `error[E1502]` and exits 1.
fn lock_check_cli(args: &[String]) -> ExitCode {
    let [dir] = args else {
        eprintln!("usage: caiman-proto --lock-check DIR");
        return ExitCode::from(2);
    };
    match pkg::lock_check_dir(dir) {
        Ok(n) => {
            println!("lock: ok {} files", n);
            ExitCode::SUCCESS
        }
        Err(errors) => {
            for e in errors {
                eprintln!("{}", e);
            }
            ExitCode::from(1)
        }
    }
}

/// `caiman-proto --foreign-audit <file.cm>` (lane 302, B-851; FFI_DESIGN.md D4): one line for each `@foreign` declaration
/// of the program, sorted by package then name, then a summary line. Exit 0, also when there is none.
/// `foreign: <package> <function> lib=<X> symbol=<S> header=<H> stand-in=<yes|no> reason="<text>"`.
/// Lane 315 (FFI_DESIGN.md section 18) adds a `kind=` field right after the name, only where the line is not a plain F1
/// function, so a program without handles, `@repr(c)` structs or `Str` results prints the F1 text byte for byte:
/// - `kind=fn` on a function whose signature names a handle, a `@repr(c)` struct or a `Str` result;
/// - `foreign: <package> <H> kind=handle lib=<X> closes=<c_name> header=<H> reason="<text>"` for each handle type;
/// - `foreign: <package> <S> kind=struct ctype=<name|typedef> fields=<n>` for each `@repr(c)` struct.
/// The summary counts every line as a declaration; `without stand-in` counts functions only (a handle has no stand-in).
fn foreign_audit_cli(args: &[String]) -> ExitCode {
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: caiman-proto --foreign-audit <file.cm>");
        return ExitCode::from(2);
    };
    let loaded = match load_or_exit(path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let (rows, without) = audit::foreign_rows(&loaded);
    for (_, _, line) in &rows {
        println!("{}", line);
    }
    println!("foreign: {} declarations, {} without stand-in", rows.len(), without);
    ExitCode::SUCCESS
}

/// Hidden benchmark mode (`caiman-proto --time-front <file.cm>`, used by tools/bench_front.py).
/// Not in the usage text. Prints one line `lex_ns=<n> parse_ns=<n> check_ns=<n> lines=<n> temps_ns=<n>`:
/// - lex_ns: one call to `lexer::lex` on the source text.
/// - parse_ns: one call to `parser::parse`. It lexes internally, so this includes lex_ns.
/// - check_ns: `checker::check`, then `types::check_infer_facts` (the work of `types::check`, with the facts of the temporaries
///   coming out), each timed on its own and then summed.
/// - lines: the number of lines in the source.
/// - temps_ns: `templower::normal_form` (lane 576) on the checked program, with the mode `CAIMAN_TEMPS` names; it includes check 2
///   (and check 3) when the pass changed a function, and is near zero for a program with no temporary.
/// The result of each phase goes through `black_box`, so the optimizer keeps the work.
/// The program must pass the front end; diagnostics are returned as the error.
fn time_front(path: &str) -> Result<String, String> {
    let loaded = loader::load_program(path).map_err(|e| e.message())?;
    // Lexing and parsing are timed per file, as the loader runs them; the checks run on the joined program.
    let (mut lex_ns, mut parse_ns, mut lines) = (0u128, 0u128, 0usize);
    for f in &loaded.world.files {
        let t = Instant::now();
        black_box(lexer::lex_at(&f.text, f.base + 1).is_ok());
        lex_ns += t.elapsed().as_nanos();
        let t = Instant::now();
        black_box(parser::parse_at(&f.text, f.base + 1).is_ok());
        parse_ns += t.elapsed().as_nanos();
        lines += f.text.lines().count();
    }
    let mut prog = loaded.prog;

    let t = Instant::now();
    let report = black_box(checker::check(&prog));
    let checker_ns = t.elapsed().as_nanos();
    if !report.errors.is_empty() {
        return Err(report.errors.join("\n"));
    }

    let t = Instant::now();
    let (type_errs, _, _, facts) = black_box(types::check_infer_facts(&prog, &report.inferred));
    let types_ns = t.elapsed().as_nanos();
    if !type_errs.is_empty() {
        return Err(type_errs.join("\n"));
    }

    let check_ns = checker_ns + types_ns;
    let t = Instant::now();
    black_box(templower::normal_form(&mut prog, &facts.temps, templower::mode()).map_err(|e| e.join("\n"))?);
    let temps_ns = t.elapsed().as_nanos();
    Ok(format!("lex_ns={} parse_ns={} check_ns={} lines={} temps_ns={}", lex_ns, parse_ns, check_ns, lines, temps_ns))
}

/// `caiman-proto --run-c [--stats-json PATH] <file.cm> [args...]`: emits C, compiles it with `cc` and the default C flags
/// (`CAIMAN_CFLAGS`, else `tools/default_cflags.txt`, the one definition; lane 033) into a folder of the caller's tree,
/// `<cwd>/scratch/run_c/<pid>/` (B-734: one folder per run, never the compiler's own tree), or straight into
/// `$CAIMAN_SCRATCH` when that is set, and runs it with the arguments. The files are removed when the run ends unless
/// `CAIMAN_KEEP_C=1`. Its stdout, stderr and exit status pass through. Host I/O (files, sockets) is real only here (DECISIONS.md 25.4). Lane 221 (DECISIONS 116.183 D7;
/// FFI_DESIGN.md section 9): the `c_sources` and the `-l<link>` flags of the `[foreign.X]` sections of the program's
/// packages join the cc command after the generated file. Lane 501 (B-1012): `tools/fp_cflags.txt` (`-ffp-contract=off`) is
/// appended after default or `CAIMAN_CFLAGS` flags (unless an `-ffp-contract=` option is already present) and before
/// hardening flags. Lane 388 (B-708): without `CAIMAN_CFLAGS` the cc line also carries tools/hardening_cflags.txt
/// (`tools/macos/hardening_cflags.txt` on macOS) when a probe build accepts it; `CAIMAN_HARDEN=0` turns that off.
/// `--stats-json PATH` (lane 209) only
/// sets `CAIMAN_STATS_JSON=PATH` for the run: the program writes its stats record there at exit or on SIGTERM
/// (docs/spec/STATS_JSON.md); a built binary takes the same variable.
/// The files of one `--run-c` run (B-734): `$CAIMAN_SCRATCH` if set (the caller owns that folder: only the two files are
/// removed), else a folder of its own, `<cwd>/scratch/run_c/<pid>/`, removed whole, and the empty `scratch/run_c` (and a `scratch` this run made) with it. `CAIMAN_KEEP_C=1` keeps them and marks
/// the folder with a `.kept` file. A later run sweeps old folders of dead runs (`sweep_run_c`, lane 387).
struct RunCScratch {
    dir: std::path::PathBuf,
    own_dir: bool,
    /// `<cwd>/scratch` did not exist when this run started, so this run may remove it again, if it is empty (B-1074).
    made_scratch: bool,
    c_path: std::path::PathBuf,
    bin_path: std::path::PathBuf,
}

/// Lane 387 (B-1076, DECISIONS 117.387 D1): a run killed by a signal never reaches `Drop`, so its folder stays. The next
/// run sweeps `base` (`<cwd>/scratch/run_c`): each real directory named `<digits>` or `<digits>-<digits>`, with no `.kept`
/// file, not changed for an hour, and not the folder of a live process (Linux: no `/proc/<pid>`; where there is no `/proc`
/// the age limit is 7 days). It reads at most 1000 entries, never follows a symlink and ignores every error. When `base`
/// or its parent `scratch` is itself a symlink it sweeps nothing (387v: the target is outside the real scratch tree; the
/// run still writes through the link).
fn sweep_run_c(base: &std::path::Path) {
    const MAX_ENTRIES: usize = 1000;
    let is_link = |p: &std::path::Path| std::fs::symlink_metadata(p).map_or(true, |m| m.file_type().is_symlink());
    if is_link(base) || base.parent().map_or(true, is_link) {
        return;
    }
    let has_proc = std::path::Path::new("/proc/self").exists();
    let limit = std::time::Duration::from_secs(if has_proc { 3600 } else { 7 * 24 * 3600 });
    let Ok(rd) = std::fs::read_dir(base) else { return };
    for e in rd.flatten().take(MAX_ENTRIES) {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let mut parts = name.splitn(2, '-');
        let (pid, rest) = (parts.next().unwrap_or(""), parts.next());
        let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        if !digits(pid) || rest.map_or(false, |r| !digits(r)) {
            continue;
        }
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.file_type().is_dir() || path.join(".kept").symlink_metadata().is_ok() {
            continue;
        }
        let old = meta.modified().ok().and_then(|t| t.elapsed().ok()).map_or(false, |age| age > limit);
        if !old || (has_proc && std::path::Path::new("/proc").join(pid).exists()) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// Creates `base` (and its parents) safely against concurrent `RunCScratch::drop` calls removing empty `base` / `scratch`
/// directories (B-1074). `std::fs::create_dir_all` can fail with `AlreadyExists` when another process removes empty `base`
/// between `create_dir` and `is_dir()`, or `NotFound` when `scratch` vanishes concurrently.
fn ensure_run_c_base(base: &std::path::Path) -> std::io::Result<()> {
    const MAX_ATTEMPTS: u32 = 64;
    for attempt in 0..MAX_ATTEMPTS {
        match std::fs::create_dir_all(base) {
            Ok(()) => return Ok(()),
            Err(_) if base.is_dir() => return Ok(()),
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && std::fs::symlink_metadata(base).map_or(false, |m| !m.file_type().is_dir()) =>
            {
                return Err(e);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::AlreadyExists
                        | std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::InvalidInput
                ) && attempt + 1 < MAX_ATTEMPTS =>
            {
                if attempt < 16 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

impl RunCScratch {
    fn create(stem: &str) -> Result<RunCScratch, (std::path::PathBuf, std::io::Error)> {
        match std::env::var_os("CAIMAN_SCRATCH").filter(|v| !v.is_empty()) {
            Some(d) => {
                let dir = std::path::PathBuf::from(d);
                std::fs::create_dir_all(&dir).map_err(|e| (dir.clone(), e))?;
                let (c_path, bin_path) = (dir.join(format!("{}.c", stem)), dir.join(stem));
                Ok(RunCScratch { dir, own_dir: false, made_scratch: false, c_path, bin_path })
            }
            None => {
                let scratch_dir = std::env::current_dir().unwrap_or_default().join("scratch");
                Self::create_in(&scratch_dir, stem)
            }
        }
    }

    fn create_in(scratch_dir: &std::path::Path, stem: &str) -> Result<RunCScratch, (std::path::PathBuf, std::io::Error)> {
        // The run's own folder is made new (never reused): a folder left by a dead run with the same pid is skipped.
        let made_scratch = !scratch_dir.exists();
        let base = scratch_dir.join("run_c");
        ensure_run_c_base(&base).map_err(|e| (base.clone(), e))?;
        sweep_run_c(&base);
        let pid = std::process::id();
        let mut dir = base.join(pid.to_string());
        let (mut n, mut lost) = (0u32, 0u32);
        loop {
            match std::fs::create_dir(&dir) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => {
                    n += 1;
                    dir = base.join(format!("{}-{}", pid, n));
                }
                // A parallel run that ended removed (or is unlinking, which yields EINVAL on macOS APFS)
                // the empty `base` between our calls (`Drop`): make it again.
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
                    ) && lost < 64 =>
                {
                    lost += 1;
                    ensure_run_c_base(&base).map_err(|e| (base.clone(), e))?;
                }
                Err(e) => return Err((dir, e)),
            }
        }
        // `CAIMAN_KEEP_C=1`: the folder is the owner's; a later sweep must not remove it (D2).
        if std::env::var("CAIMAN_KEEP_C").map_or(false, |v| v == "1") {
            let _ = std::fs::write(dir.join(".kept"), "");
        }
        let (c_path, bin_path) = (dir.join(format!("{}.c", stem)), dir.join(stem));
        Ok(RunCScratch { dir, own_dir: true, made_scratch, c_path, bin_path })
    }
}

impl Drop for RunCScratch {
    fn drop(&mut self) {
        if std::env::var("CAIMAN_KEEP_C").map_or(false, |v| v == "1") {
            return;
        }
        if self.own_dir {
            let _ = std::fs::remove_dir_all(&self.dir);
            // `remove_dir` succeeds only on an empty folder, so a parallel run's folder is never lost (B-1074).
            if let Some(base) = self.dir.parent() {
                let _ = std::fs::remove_dir(base);
                if self.made_scratch {
                    if let Some(scratch_dir) = base.parent() {
                        let _ = std::fs::remove_dir(scratch_dir);
                    }
                }
            }
        } else {
            let _ = std::fs::remove_file(&self.c_path);
            let _ = std::fs::remove_file(&self.bin_path);
        }
    }
}

/// Lane 501 (B-1012): the flags of tools/fp_cflags.txt (`-ffp-contract=off`) after `cflags`, unless `cflags` already names an
/// `-ffp-contract=` option (the caller's own choice wins, `-ffp-contract=fast` for an experiment). gcc fuses `a * b + c` into one
/// instruction when the target has one (x86-64 with `-march=native` or `-mfma`; aarch64 by default), the interpreter rounds twice, so the
/// last bits of every Float program would differ. The pin changes no instruction on a target without FMA, so the default string, the label
/// "C via gcc -O2" and the bench flags stay as they are (tools/default_cflags.txt is not touched). The pin comes after the caller's flags, so
/// `-ffast-math` (which implies fused contraction) does not undo it.
/// POSIX shell word splitting for `CAIMAN_CFLAGS` (B-1829): whitespace outside quotes separates arguments;
/// `'...'` preserves everything literally; `"..."` supports `\"`, `\\`, `\$`, `` \` `` escapes; unquoted `\x`
/// appends `x` literally. Returns `Err` on unterminated quotes or trailing backslash.
pub(crate) fn split_cflags(raw: &str) -> Result<Vec<String>, String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Unquoted,
        Single,
        Double,
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut state = State::Unquoted;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match state {
            State::Unquoted => {
                if c.is_whitespace() {
                    if in_token {
                        out.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                } else if c == '\'' {
                    in_token = true;
                    state = State::Single;
                } else if c == '"' {
                    in_token = true;
                    state = State::Double;
                } else if c == '\\' {
                    in_token = true;
                    match chars.next() {
                        Some(next) => cur.push(next),
                        None => return Err("trailing backslash in CAIMAN_CFLAGS".to_string()),
                    }
                } else {
                    in_token = true;
                    cur.push(c);
                }
            }
            State::Single => {
                if c == '\'' {
                    state = State::Unquoted;
                } else {
                    cur.push(c);
                }
            }
            State::Double => {
                if c == '"' {
                    state = State::Unquoted;
                } else if c == '\\' {
                    match chars.peek().copied() {
                        Some(next @ ('"' | '\\' | '$' | '`')) => {
                            chars.next();
                            cur.push(next);
                        }
                        Some(_) | None => cur.push('\\'),
                    }
                } else {
                    cur.push(c);
                }
            }
        }
    }
    match state {
        State::Single => Err("unterminated single quote in CAIMAN_CFLAGS".to_string()),
        State::Double => Err("unterminated double quote in CAIMAN_CFLAGS".to_string()),
        State::Unquoted => {
            if in_token {
                out.push(cur);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
pub(crate) fn with_fp_pin(cflags: &str, pin: &str) -> String {
    if cflags.split_whitespace().any(|f| f.starts_with("-ffp-contract=")) {
        cflags.to_string()
    } else {
        format!("{} {}", cflags, pin)
    }
}

/// Appends `pin` flags (split via `split_cflags`) to `args` unless `args` already contains an `-ffp-contract=` flag (B-1012, B-1829).
pub(crate) fn with_fp_pin_args(args: &mut Vec<String>, pin: &str) {
    if !args.iter().any(|f| f.starts_with("-ffp-contract=")) {
        if let Ok(pin_args) = split_cflags(pin) {
            args.extend(pin_args);
        }
    }
}

/// Lane 388 (B-708, B-1544): whether `--run-c` adds the hardening flags of tools/hardening_cflags.txt. On by default;
/// `0`/`off`/`false`/`no` turn them off and `1`/`on`/`true`/`yes` keep them on; empty or unrecognized values fail.
const HARDEN_BY_DEFAULT: bool = true;

fn parse_harden(raw: Option<&str>) -> Result<bool, String> {
    let Some(raw) = raw else {
        return Ok(HARDEN_BY_DEFAULT);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(false),
        "1" | "on" | "true" | "yes" => Ok(true),
        _ => Err(format!(
            "invalid CAIMAN_HARDEN `{}`: expected 0/off/false/no or 1/on/true/yes",
            raw
        )),
    }
}

fn harden_enabled_from_env() -> Result<bool, String> {
    match std::env::var_os("CAIMAN_HARDEN") {
        None => parse_harden(None),
        Some(v) => match v.to_str() {
            Some(s) => parse_harden(Some(s)),
            None => parse_harden(Some(&v.to_string_lossy())),
        },
    }
}

/// Lane 388 (B-708): compiles and links a one-line program with the plain flags, the hardening flags and `-Werror` in `dir` (the
/// run's own scratch folder; both files are removed again). `-O2` comes with the plain flags because fortify warns at `-O0`.
/// A cc that cannot run, or that rejects a flag, answers false and says nothing.
fn cc_accepts_hardening(dir: &std::path::Path, cflags: &[String], hardening: &[String]) -> bool {
    let (src, bin) = (dir.join("harden_probe.c"), dir.join("harden_probe"));
    let ok = std::fs::write(&src, "int main(void) { return 0; }\n").is_ok()
        && std::process::Command::new("cc")
            .args(cflags)
            .args(hardening)
            .arg("-Werror")
            .arg("-o")
            .arg(&bin)
            .arg(&src)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_or(false, |st| st.success());
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    ok
}

/// The one-file C of `prog`: from the AST (the default) or, after the `--from-mir` modifier, from the verified MIR (lane 352).
fn emit_one(prog: &parser::Program) -> Result<String, ExitCode> {
    let r = if cgen::cgen_mir::from_mir() {
        match mir_cli::lower_checked(prog) {
            Ok(mir) => cgen::cgen_mir::emit(prog, &mir),
            Err(code) => return Err(code),
        }
    } else {
        cgen::emit(prog)
    };
    r.map_err(|msg| emit_failed(&msg))
}

/// Library C + header of `prog` (`--emit-lib` / `--emit-c-lib`, `B-2389`), from AST or verified MIR (`--from-mir`).
fn emit_lib_one(prog: &parser::Program, stem: &str, file_hint: &str) -> Result<(String, String), ExitCode> {
    let (prepared, plan) = rodata_lib::prepare_lib(prog);
    let _ro_guard = rodata_lib::install_plan(plan);
    let prog = prepared.as_ref().unwrap_or(prog);
    let r = if cgen::cgen_mir::from_mir() {
        match mir_cli::lower_checked(prog) {
            Ok(mir) => cgen::cgen_mir::emit_lib(prog, &mir, stem, file_hint),
            Err(code) => return Err(code),
        }
    } else {
        cgen::emit_lib(prog, stem, file_hint)
    };
    r.map_err(|msg| emit_failed(&msg))
}

/// A failed emission: a refusal of the MIR emitter (`mir-emit: unsupported: ..`, one per line) exits 2, any other cgen error 1.
fn emit_failed(msg: &str) -> ExitCode {
    eprintln!("{}", loader::show_lines(msg));
    ExitCode::from(if msg.starts_with("mir-emit:") { 2 } else { 1 })
}

fn run_c_cli(args: &[String]) -> ExitCode {
    const USAGE: &str = "usage: caiman-proto --run-c [--stats-json PATH] <file.cm> [args...]";
    let (stats_json, args) = match args.first().map(|a| a.as_str()) {
        Some("--stats-json") => match args.get(1) {
            Some(p) if !p.is_empty() => (Some(p.clone()), &args[2..]),
            _ => {
                eprintln!("error: --stats-json needs a path\n{}", USAGE);
                return ExitCode::from(2);
            }
        },
        _ => (None, args),
    };
    let path = match args.first() {
        Some(p) => p.clone(),
        None => {
            eprintln!("{}", USAGE);
            return ExitCode::from(2);
        }
    };
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    // The foreign libraries of the program's packages (lane 221): their C sources and link flags go to cc, their headers
    // to cgen (`loader::load_program`). A program with no manifest has none.
    let libs = pkg::foreign_libs(&loaded.world);
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    let text = match emit_one(&prog) {
        Ok(t) => t,
        Err(code) => return code,
    };
    let stem = std::path::Path::new(&path).file_stem().map_or("program".to_string(), |s| s.to_string_lossy().to_string());
    let scratch = match RunCScratch::create(&stem) {
        Ok(s) => s,
        Err((dir, e)) => {
            eprintln!("error: cannot create {}: {}", dir.display(), e);
            return ExitCode::from(2);
        }
    };
    let (c_path, bin_path) = (scratch.c_path.clone(), scratch.bin_path.clone());
    if let Err(e) = std::fs::write(&c_path, text) {
        eprintln!("error: cannot write {}: {}", c_path.display(), e);
        return ExitCode::from(2);
    }
    let harden = match harden_enabled_from_env() {
        Ok(h) => h,
        Err(msg) => {
            // authored text: never starts with error[ (B-1072)
            eprintln!("error: {}", msg);
            return ExitCode::from(2);
        }
    };
    let caller_flags = std::env::var("CAIMAN_CFLAGS").ok().filter(|v| !v.trim().is_empty());
    let base_flags = caller_flags
        .as_deref()
        .unwrap_or_else(|| include_str!("../../tools/default_cflags.txt").trim());
    // Lane 501 (B-1012, B-1829): the fp pin goes on the default flags and on a caller's flags alike (a caller who adds `-march=native` is the
    // exposed case); it is set before the hardening probe, so the probe builds the line the real build gets.
    let mut cflags = match split_cflags(base_flags) {
        Ok(v) => v,
        Err(msg) => {
            // authored text: never starts with error[ (B-1072)
            eprintln!("error: {}", msg);
            return ExitCode::from(2);
        }
    };
    with_fp_pin_args(&mut cflags, include_str!("../../tools/fp_cflags.txt").trim());
    if !cflags.iter().any(|a| a.starts_with("-fvisibility=")) {
        cflags.push("-fvisibility=hidden".to_string());
    }
    let plain_cflags = cflags.clone();
    let mut hardened = false;
    // Lane 388 (B-708): the default flags get the hardening flags too, when the host cc accepts them. A caller's `CAIMAN_CFLAGS`
    // (a sanitizer run) is used alone, and `CAIMAN_HARDEN=0`/`off`/`false`/`no` turns them off. A cc without them builds with the plain flags.
    if caller_flags.is_none() && harden {
        // ld64 is always PIE and has no -z relro/now, so macOS uses its own flag file; Linux keeps the shared one.
        #[cfg(target_os = "macos")]
        let hardening_raw = include_str!("../../tools/macos/hardening_cflags.txt").trim();
        #[cfg(not(target_os = "macos"))]
        let hardening_raw = include_str!("../../tools/hardening_cflags.txt").trim();
        let hardening = split_cflags(hardening_raw).expect("valid built-in hardening_cflags.txt");
        if cc_accepts_hardening(&scratch.dir, &plain_cflags, &hardening) {
            cflags.extend(hardening);
            hardened = true;
        } else if TraceMode::from_env() == TraceMode::On {
            eprintln!("note: cc rejects the hardening flags; building without them");
        }
    }
    // Lane 302 (B-856): the one link-flag helper that `caiman test` and `caiman bench` also use, filtered to surviving foreign libs.
    let pruned = cgen::prune_unreached(&prog);
    let used_libs = pkg::used_foreign_libs(&libs, pruned.as_ref().unwrap_or(&prog));
    let link = pkg::link_args(&used_libs);
    // B-1543: when hardening passed the probe, capture output on the real compile+link; if it fails (e.g. non-PIC `[foreign]` archive),
    // retry once with `plain_cflags` without leaking the failed hardened attempt's stderr.
    let cc_ok: std::io::Result<bool> = if hardened {
        match std::process::Command::new("cc")
            .args(&cflags)
            .arg("-o")
            .arg(&bin_path)
            .arg(&c_path)
            .args(&link)
            .output()
        {
            Ok(out) if out.status.success() => {
                use std::io::Write;
                if !out.stdout.is_empty() {
                    let _ = std::io::stdout().write_all(&out.stdout);
                }
                if !out.stderr.is_empty() {
                    let _ = std::io::stderr().write_all(&out.stderr);
                }
                Ok(true)
            }
            Ok(_) => {
                match std::process::Command::new("cc")
                    .args(&plain_cflags)
                    .arg("-o")
                    .arg(&bin_path)
                    .arg(&c_path)
                    .args(&link)
                    .status()
                {
                    Ok(st) if st.success() => {
                        if TraceMode::from_env() == TraceMode::On {
                            eprintln!("note: cc rejects the hardening flags; building without them");
                        }
                        Ok(true)
                    }
                    Ok(_) => Ok(false),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    } else {
        std::process::Command::new("cc")
            .args(&cflags)
            .arg("-o")
            .arg(&bin_path)
            .arg(&c_path)
            .args(&link)
            .status()
            .map(|st| st.success())
    };
    match cc_ok {
        Ok(true) => {}
        Ok(false) => {
            // The usual cause is a `@foreign` declaration that does not match its library's header: name each one (lane 221).
            let foreign: Vec<String> = prog
                .fns
                .iter()
                .filter(|f| f.foreign_attr().is_some())
                .map(|f| {
                    let lib = f.foreign_lib().unwrap_or("?");
                    let header = libs.iter().find(|l| l.name == lib).map_or("?", |l| l.header.as_str());
                    format!("`{}` (lib {}, header {})", f.name, lib, header)
                })
                .collect();
            // The file is removed when `run_c_cli` returns unless CAIMAN_KEEP_C=1 (B-1071): say how to keep it.
            let hint = if std::env::var("CAIMAN_KEEP_C").map_or(false, |v| v == "1") { "" } else { " (CAIMAN_KEEP_C=1 keeps it)" };
            if foreign.is_empty() {
                eprintln!("error: cc failed on {}{}", c_path.display(), hint);
            } else {
                eprintln!("error: cc failed on {}{}: check each `@foreign` declaration against its library's header: {}", c_path.display(), hint, foreign.join(", "));
            }
            return ExitCode::from(1);
        }
        Err(e) => {
            eprintln!("error: cannot run cc: {}", e);
            return ExitCode::from(2);
        }
    }
    let mut run = std::process::Command::new(&bin_path);
    run.args(&args[1..]);
    if let Some(p) = &stats_json {
        run.env("CAIMAN_STATS_JSON", p);
    }
    match run.status() {
        Ok(st) => ExitCode::from(st.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("error: cannot run {}: {}", bin_path.display(), e);
            ExitCode::from(2)
        }
    }
}

/// `caiman-proto --emit-allocs [--json] <file.cm>`: the static allocation-site report (allocs.rs, lane 019). It does
/// not emit C; the front end must pass.
fn emit_allocs_cli(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut path = None;
    for a in args {
        if a == "--json" {
            json = true;
        } else if path.replace(a.clone()).is_some() {
            eprintln!("error: more than one file given");
            return ExitCode::from(2);
        }
    }
    let path = match path {
        Some(p) => p,
        None => {
            eprintln!("usage: caiman-proto --emit-allocs [--json] <file.cm>");
            return ExitCode::from(2);
        }
    };
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let map = loaded.map;
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    let report = allocs::analyze(&prog, &map);
    if json {
        let shown = map.last().map_or(path.clone(), |_| {
            // the program's own name: the first mapped file is the first included or the program itself
            std::path::Path::new(&path).file_name().map_or(path.clone(), |s| s.to_string_lossy().to_string())
        });
        print!("{}", report.to_json(&shown));
    } else {
        print!("{}", report.to_text());
    }
    ExitCode::SUCCESS
}

/// `caiman-proto --emit-c [--alloc-profile] [--profile] <file.cm> [-o out.c]`: the C backend (cgen.rs). The front end must pass.
/// `--alloc-profile` (or CAIMAN_ALLOC=1 in the environment) builds the allocation profile (lane 020): every allocating
/// call carries its site and the program writes alloc_report.json. `--profile` (or CAIMAN_PROFILE=1) builds the profiler
/// (lane 024, docs/spec/PROFILING.md): the sampler and the function table, the program writes its profile when
/// CAIMAN_PROF is set. `--debug-heap` (lane 395, docs/spec/DEBUG_HEAP.md) builds the allocation profile's site numbering plus a
/// record for every block and frame and a heap dump; it cannot be combined with `--profile`. Without any of them the output is unchanged.
fn emit_c_cli(args: &[String]) -> ExitCode {
    let mut path = None;
    let mut out = None;
    let mut alloc = std::env::var("CAIMAN_ALLOC").map_or(false, |v| v == "1");
    let mut sampler = std::env::var("CAIMAN_PROFILE").map_or(false, |v| v == "1");
    let mut debug_heap = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--alloc-profile" {
            alloc = true;
        } else if a == "--debug-heap" {
            debug_heap = true;
        } else if a == "--profile" {
            sampler = true;
        } else if a == "-o" {
            match it.next() {
                Some(o) => out = Some(o.clone()),
                None => {
                    eprintln!("error: -o needs a path");
                    return ExitCode::from(2);
                }
            }
        } else if path.replace(a.clone()).is_some() {
            eprintln!("error: more than one file given");
            return ExitCode::from(2);
        }
    }
    let path = match path {
        Some(p) => p,
        None => {
            eprintln!("usage: caiman-proto --emit-c [--no-restrict] [--alloc-profile] [--profile] [--debug-heap] [--test-clock] <file.cm> [-o out.c]");
            return ExitCode::from(2);
        }
    };
    if debug_heap && sampler {
        eprintln!("error: --debug-heap and --profile cannot be combined");
        return ExitCode::from(2);
    }
    if debug_heap {
        alloc = true;
        cgen::set_debug_heap(true);
    }
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let map = loaded.map;
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    if cgen::cgen_mir::from_mir() && (alloc || sampler) {
        eprintln!("mir-emit: unsupported: mode:profile (--alloc-profile and --profile are emitted by the AST emitter only)");
        return ExitCode::from(2);
    }
    let emitted = if cgen::cgen_mir::from_mir() {
        match emit_one(&prog) {
            Ok(t) => Ok(t),
            Err(code) => return code,
        }
    } else if alloc || sampler {
        let name = std::path::Path::new(&path).file_name().map_or(path.clone(), |s| s.to_string_lossy().to_string());
        if alloc {
            let report = allocs::analyze(&prog, &map);
            cgen::emit_profile(&prog, Some(&report.sites), &name, sampler)
        } else {
            cgen::emit_profile(&prog, None, &name, sampler)
        }
    } else {
        cgen::emit(&prog)
    };
    match emitted {
        Ok(text) => match out {
            Some(o) => match std::fs::write(&o, text) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: cannot write {}: {}", o, e);
                    ExitCode::from(2)
                }
            },
            None => {
                print!("{}", text);
                ExitCode::SUCCESS
            }
        },
        Err(msg) => emit_failed(&msg),
    }
}

/// `caiman-proto --emit-c-split <file.cm> --out-dir <dir> --chunk-fns <K>`: the split C backend. Writes
/// `rt.h`, `m0.c, m1.c, ...` (K consecutive user functions each) and `main.c` into `<dir>`. The front end must pass.
fn emit_c_split_cli(args: &[String]) -> ExitCode {
    const SPLIT_USAGE: &str = "usage: caiman-proto --emit-c-split <file.cm> --out-dir <dir> --chunk-fns <K>";
    let mut path = None;
    let mut out_dir = None;
    let mut chunk_fns = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out-dir" | "--chunk-fns" => {
                let v = match it.next() {
                    Some(v) => v.clone(),
                    None => {
                        eprintln!("error: {} needs a value", a);
                        return ExitCode::from(2);
                    }
                };
                if a == "--out-dir" {
                    out_dir = Some(v);
                } else {
                    match v.parse::<usize>() {
                        Ok(k) if k >= 1 => chunk_fns = Some(k),
                        _ => {
                            eprintln!("error: --chunk-fns expects a number of at least 1, got `{}`", v);
                            return ExitCode::from(2);
                        }
                    }
                }
            }
            _ => {
                if path.replace(a.clone()).is_some() {
                    eprintln!("error: more than one file given");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let (path, out_dir, chunk_fns) = match (path, out_dir, chunk_fns) {
        (Some(p), Some(d), Some(k)) => (p, d, k),
        _ => {
            eprintln!("{}", SPLIT_USAGE);
            return ExitCode::from(2);
        }
    };
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    let split = if cgen::cgen_mir::from_mir() {
        match mir_cli::lower_checked(&prog) {
            Ok(mir) => cgen::cgen_mir::emit_split(&prog, &mir, chunk_fns),
            Err(code) => return code,
        }
    } else {
        cgen::emit_split(&prog, chunk_fns)
    };
    let files = match split {
        Ok(f) => f,
        Err(msg) => return emit_failed(&msg),
    };
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("error: cannot create {}: {}", out_dir, e);
        return ExitCode::from(2);
    }
    for (name, text) in files {
        let dest = std::path::Path::new(&out_dir).join(&name);
        if let Err(e) = std::fs::write(&dest, text) {
            eprintln!("error: cannot write {}: {}", dest.display(), e);
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

/// `caiman-proto [--from-mir] --emit-c-lib <out_dir> <file.cm>` (also accepts `<file.cm> --out-dir <out_dir>`):
/// emits freestanding C11 `<stem>.c` and `<stem>.h` without invoking `cc`.
fn emit_c_lib_cli(args: &[String]) -> ExitCode {
    const USAGE_LIB: &str = "usage: caiman-proto [--from-mir] --emit-c-lib <out_dir> <file.cm>";
    let mut out_dir: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from-mir" => cgen::cgen_mir::set_from_mir(true),
            "--out-dir" => match it.next() {
                Some(d) => out_dir = Some(d.clone()),
                None => {
                    eprintln!("{}", loader::fatal_line("--out-dir needs a directory"));
                    return ExitCode::from(2);
                }
            },
            _ => pos.push(a.clone()),
        }
    }
    let (path, out_dir) = if let Some(d) = out_dir {
        if pos.len() != 1 {
            eprintln!("{}", USAGE_LIB);
            return ExitCode::from(2);
        }
        (pos.remove(0), d)
    } else if pos.len() == 2 {
        let a_cm = pos[0].ends_with(".cm");
        let b_cm = pos[1].ends_with(".cm");
        match (a_cm, b_cm) {
            (true, false) => (pos[0].clone(), pos[1].clone()),
            (false, true) => (pos[1].clone(), pos[0].clone()),
            _ => {
                eprintln!("{}", USAGE_LIB);
                return ExitCode::from(2);
            }
        }
    } else {
        eprintln!("{}", USAGE_LIB);
        return ExitCode::from(2);
    };
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    let stem = std::path::Path::new(&path)
        .file_stem()
        .map_or("lib".to_string(), |s| s.to_string_lossy().to_string());
    let (c_text, h_text) = match emit_lib_one(&prog, &stem, &path) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let dir_path = std::path::Path::new(&out_dir);
    if let Err(e) = std::fs::create_dir_all(dir_path) {
        eprintln!("{}", loader::fatal_line(&format!("cannot create {}: {}", dir_path.display(), e)));
        return ExitCode::from(2);
    }
    let c_path = dir_path.join(format!("{}.c", stem));
    let h_path = dir_path.join(format!("{}.h", stem));
    if let Err(e) = std::fs::write(&c_path, c_text) {
        eprintln!("{}", loader::fatal_line(&format!("cannot write {}: {}", c_path.display(), e)));
        return ExitCode::from(2);
    }
    if let Err(e) = std::fs::write(&h_path, h_text) {
        eprintln!("{}", loader::fatal_line(&format!("cannot write {}: {}", h_path.display(), e)));
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}

/// `caiman-proto [--from-mir] --emit-lib <file.cm> [--out-dir DIR]`:
/// writes `<out_dir>/<stem>.c`, `<out_dir>/<stem>.h`, and compiles `<out_dir>/lib<stem>.so`.
fn emit_lib_cli(args: &[String]) -> ExitCode {
    const USAGE_LIB: &str = "usage: caiman-proto [--from-mir] --emit-lib <file.cm> [--out-dir DIR]";
    let mut path: Option<String> = None;
    let mut out_dir = ".".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from-mir" => cgen::cgen_mir::set_from_mir(true),
            "--out-dir" => match it.next() {
                Some(d) => out_dir = d.clone(),
                None => {
                    eprintln!("{}", loader::fatal_line("--out-dir needs a directory"));
                    return ExitCode::from(2);
                }
            },
            _ => {
                if path.replace(a.clone()).is_some() {
                    eprintln!("{}", loader::fatal_line("more than one file given"));
                    return ExitCode::from(2);
                }
            }
        }
    }
    let path = match path {
        Some(p) => p,
        None => {
            eprintln!("{}", USAGE_LIB);
            return ExitCode::from(2);
        }
    };
    let loaded = match load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let libs = pkg::foreign_libs(&loaded.world);
    let (prog, _notes) = match front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);
    let stem = std::path::Path::new(&path)
        .file_stem()
        .map_or("lib".to_string(), |s| s.to_string_lossy().to_string());
    let (c_text, h_text) = match emit_lib_one(&prog, &stem, &path) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let dir_path = std::path::Path::new(&out_dir);
    if let Err(e) = std::fs::create_dir_all(dir_path) {
        eprintln!("{}", loader::fatal_line(&format!("cannot create {}: {}", dir_path.display(), e)));
        return ExitCode::from(2);
    }
    let c_path = dir_path.join(format!("{}.c", stem));
    let h_path = dir_path.join(format!("{}.h", stem));
    let so_path = dir_path.join(format!("lib{}.so", stem));
    if let Err(e) = std::fs::write(&c_path, c_text) {
        eprintln!("{}", loader::fatal_line(&format!("cannot write {}: {}", c_path.display(), e)));
        return ExitCode::from(2);
    }
    if let Err(e) = std::fs::write(&h_path, h_text) {
        eprintln!("{}", loader::fatal_line(&format!("cannot write {}: {}", h_path.display(), e)));
        return ExitCode::from(2);
    }
    let caller_flags = std::env::var("CAIMAN_CFLAGS").ok().filter(|v| !v.trim().is_empty());
    let base_flags = caller_flags
        .as_deref()
        .unwrap_or_else(|| include_str!("../../tools/default_cflags.txt").trim());
    let mut cflags = match split_cflags(base_flags) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{}", loader::fatal_line(&msg));
            return ExitCode::from(2);
        }
    };
    with_fp_pin_args(&mut cflags, include_str!("../../tools/fp_cflags.txt").trim());
    let pruned = cgen::prune_unreached_lib(&prog);
    let used_libs = pkg::used_foreign_libs(&libs, pruned.as_ref().unwrap_or(&prog));
    let link = pkg::link_args(&used_libs);
    match std::process::Command::new("cc")
        .args(&cflags)
        .args(["-shared", "-fPIC", "-fvisibility=hidden", "-o"])
        .arg(&so_path)
        .arg(&c_path)
        .args(&link)
        .status()
    {
        Ok(st) if st.success() => ExitCode::SUCCESS,
        Ok(_) => {
            eprintln!("{}", loader::fatal_line(&format!("cc failed building {}", so_path.display())));
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("{}", loader::fatal_line(&format!("cannot run cc: {}", e)));
            ExitCode::from(2)
        }
    }
}

/// Where the interpreter's trace goes. The default shows only what `print` wrote, as plain lines; `CAIMAN_TRACE=on`
/// (or `stdout`) shows every scheduler step and the compile notes, `stderr` sends the trace to stderr, `off` prints nothing.
/// The C runtime reads the same variable.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum TraceMode {
    Quiet,
    On,
    Stderr,
    Off,
}

impl TraceMode {
    fn parse(v: Option<&str>) -> TraceMode {
        match v {
            Some("on") | Some("stdout") => TraceMode::On,
            Some("stderr") => TraceMode::Stderr,
            Some("off") => TraceMode::Off,
            _ => TraceMode::Quiet,
        }
    }

    pub(crate) fn from_env() -> TraceMode {
        TraceMode::parse(std::env::var("CAIMAN_TRACE").ok().as_deref())
    }
}

/// The text a trace line carries when it is a `print`, or None for any other scheduler step.
fn printed_text(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("step ")?;
    let (_, rest) = rest.split_once(": riverflow ")?;
    let (_, text) = rest.split_once(" prints: ")?;
    Some(text)
}

pub(crate) fn print_trace(trace: &[String], mode: TraceMode) {
    for line in trace {
        // An `eprint` (lane 076) is a plain stderr line in every mode, in program order with the stderr trace.
        if let Some(text) = line.strip_prefix(interp::EPRINT_MARK) {
            eprintln!("{}", text);
            continue;
        }
        // A `raw_line` is kept in the trace without a step prefix, and is a bare stdout line in every mode.
        let raw = !line.starts_with("step ");
        match mode {
            TraceMode::On => println!("{}", line),
            TraceMode::Stderr if !raw => eprintln!("{}", line),
            TraceMode::Quiet if !raw => {
                if let Some(t) = printed_text(line) {
                    println!("{}", t);
                }
            }
            _ if raw => println!("{}", line),
            _ => {}
        }
    }
}

/// The compiler's recursion (parser, checker, MIR, cgen) is bounded by the parser's nesting limit, not by the 8 MB main
/// thread: a debug build needs about 80 KB of stack per nesting level, so the work runs on a thread with a large stack
/// (address space only: the pages are touched on use). Lane 068, finding S1-1.
const COMPILER_STACK_BYTES: usize = 1 << 30;

/// Runs `f` on a dedicated 1 GiB stack thread so deeply nested AST/MIR passes never overflow the OS main thread stack.
pub fn run_with_compiler_stack<F>(f: F) -> ExitCode
where
    F: FnOnce() -> ExitCode + Send + 'static,
{
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(f)));
    let slot_thread = std::sync::Arc::clone(&slot);
    match std::thread::Builder::new()
        .name("caiman-driver".to_string())
        .stack_size(COMPILER_STACK_BYTES)
        .spawn(move || {
            let cb = slot_thread.lock().ok().and_then(|mut g| g.take());
            cb.map_or(ExitCode::from(101), |func| func())
        }) {
        Ok(h) => h.join().unwrap_or(ExitCode::from(101)),
        Err(_) => {
            let cb = slot.lock().ok().and_then(|mut g| g.take());
            cb.map_or(ExitCode::from(101), |func| func())
        }
    }
}

fn reset_driver_flags() {
    diag::set_json(false);
    lint_size::set_force_deny(false);
    interp::set_test_clock(false);
    cgen::cgen_mir::set_from_mir(false);
    cgen::set_no_restrict(false);
    cgen::set_test_clock(false);
    cgen::set_no_line(false);
    cgen::set_no_overflow_checks(false);
    cgen::set_no_bounds_checks(false);
    cgen::set_debug_heap(false);
}

/// Extracts `--std-root <dir>` / `--std-root=<dir>` and `--runtime-root <dir>` / `--runtime-root=<dir>`
/// from `args[1..]` (stopping at `--`, or after a `.cm` argument when `stop_at_cm` is true), validates
/// them immediately, and installs the process-wide overrides in `loader`.
pub fn apply_root_flags(args: &mut Vec<String>, stop_at_cm: bool) -> Result<(), String> {
    loader::set_std_root_override(None);
    loader::set_runtime_root_override(None);
    let mut std_ov: Option<std::path::PathBuf> = None;
    let mut rt_ov: Option<std::path::PathBuf> = None;

    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        if a == "--std-root" {
            if i + 1 >= args.len() {
                return Err("`--std-root` needs a directory path".to_string());
            }
            let val = args.remove(i + 1);
            args.remove(i);
            std_ov = Some(std::path::PathBuf::from(val));
            continue;
        }
        if let Some(val) = a.strip_prefix("--std-root=") {
            if val.is_empty() {
                return Err("`--std-root` needs a directory path".to_string());
            }
            let p = std::path::PathBuf::from(val);
            args.remove(i);
            std_ov = Some(p);
            continue;
        }
        if a == "--runtime-root" {
            if i + 1 >= args.len() {
                return Err("`--runtime-root` needs a directory path".to_string());
            }
            let val = args.remove(i + 1);
            args.remove(i);
            rt_ov = Some(std::path::PathBuf::from(val));
            continue;
        }
        if let Some(val) = a.strip_prefix("--runtime-root=") {
            if val.is_empty() {
                return Err("`--runtime-root` needs a directory path".to_string());
            }
            let p = std::path::PathBuf::from(val);
            args.remove(i);
            rt_ov = Some(p);
            continue;
        }
        if stop_at_cm && !a.starts_with('-') && a.ends_with(".cm") {
            break;
        }
        i += 1;
    }

    if let Some(p) = std_ov {
        let canon = loader::resolve_std_root(Some(&p))?;
        loader::set_std_root_override(Some(canon));
    }
    if let Some(p) = rt_ov {
        let canon = loader::resolve_runtime_root(Some(&p))?;
        loader::set_runtime_root_override(Some(canon));
    }
    Ok(())
}

/// Entrypoint for the `caiman-proto` binary (100% backwards-compatible across all existing flags and gates).
pub fn run_proto_cli(args: Vec<String>) -> ExitCode {
    run_with_compiler_stack(move || real_proto_main(args))
}

fn real_proto_main(mut args: Vec<String>) -> ExitCode {
    reset_driver_flags();
    if let Err(msg) = apply_root_flags(&mut args, true) {
        eprintln!("error: {}", msg);
        return ExitCode::from(2);
    }
    if args.len() >= 3
        && args[1] == "--from-mir"
        && matches!(args[2].as_str(), "--emit-c" | "--emit-c-split" | "--run-c" | "--emit-lib" | "--emit-c-lib")
    {
        cgen::cgen_mir::set_from_mir(true);
        args.remove(1);
    }
    // `--no-restrict` (lane 021): emit C without `restrict` on `var` parameters. It is read right after the mode
    // flag, so it never eats an argument of the program that `--run-c` runs.
    // `--test-clock` (lane 081): build the test clock into the C (see runtime/rt_testclock.h). Same place as the other mode flags.
    // `--no-line` (lane 051): emit C without `#line` directives (the names stay readable). Either order.
    // `--no-checks`, `--no-overflow-checks`, `--no-bounds-checks` (lane 062): the unchecked profile, for measuring the
    // ceiling of check elimination only. Never the default; the build prints a warning and says so in CAIMAN_STATS.
    let mut unchecked = Vec::new();
    while args.len() >= 3
        && matches!(args[1].as_str(), "--emit-c" | "--emit-c-split" | "--run-c" | "--emit-lib" | "--emit-c-lib")
        && matches!(args[2].as_str(), "--no-restrict" | "--no-line" | "--no-checks" | "--no-overflow-checks" | "--no-bounds-checks" | "--test-clock" | "--from-mir")
    {
        match args[2].as_str() {
            // Lane 352 (B-350): the function bodies are emitted from the verified MIR (cgen_mir.rs); the default path is unchanged.
            "--from-mir" => cgen::cgen_mir::set_from_mir(true),
            "--no-restrict" => cgen::set_no_restrict(true),
            // Lane 081: the test clock (DECISIONS 103.76 AD3); `--run-c` runs the program with the override built in.
            "--test-clock" => cgen::set_test_clock(true),
            "--no-line" => cgen::set_no_line(true),
            "--no-overflow-checks" => {
                cgen::set_no_overflow_checks(true);
                unchecked.push("overflow");
            }
            "--no-bounds-checks" => {
                cgen::set_no_bounds_checks(true);
                unchecked.push("bounds");
            }
            _ => {
                cgen::set_no_overflow_checks(true);
                cgen::set_no_bounds_checks(true);
                unchecked.push("overflow");
                unchecked.push("bounds");
            }
        }
        args.remove(2);
    }
    if !unchecked.is_empty() {
        unchecked.dedup();
        eprintln!(
            "WARNING: UNCHECKED BUILD ({} checks removed). For measurement only: never a release artifact, never a benchmark baseline.",
            unchecked.join(" and ")
        );
    }
    // Lane 352: the forms of the MIR with whether `--from-mir` emits each (read by tests/diff_c_mir.rs).
    if args.len() == 2 && args[1] == "--mir-emit-forms" {
        for (form, emitted) in cgen::cgen_mir::forms() {
            println!("{}\t{}", form, if emitted { "emitted" } else { "refused" });
        }
        return ExitCode::SUCCESS;
    }
    if args.len() >= 2 && args[1] == "test" {
        return testrun::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "bench" {
        return benchrun::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "doc" {
        return doc::main(&args[2..]);
    }
    // `--diagnostics=json` (lane 045): the diagnostics as one JSON document on stderr. First flag, or right after the mode flag.
    if let Some(p) = args.iter().take(3).skip(1).position(|a| a == "--diagnostics=json") {
        diag::set_json(true);
        args.remove(p + 1);
    }
    // `--lint-deny` (lane 047): release and CI builds force every size and complexity limit to deny. Read right
    // after the mode flag, like `--no-restrict`, so it never eats an argument of the program that `--run-c` runs.
    if args.len() >= 3 && args[2] == "--lint-deny" {
        lint_size::set_force_deny(true);
        args.remove(2);
    }
    if args.len() >= 3 && args[1] == "--lint-deny" && matches!(args[2].as_str(), "check" | "build") {
        lint_size::set_force_deny(true);
        args.remove(1);
    }
    if args.len() >= 2 && args[1] == "fmt" {
        return fmt::fmt_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "fix" {
        if args[2..].iter().any(|a| a == "--fill-match" || a == "--fill-struct") {
            return fix_snippets::fill_cli(&args[2..]);
        }
        return fix_modes::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "bind" {
        return cbind::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "proto" {
        return proto_gen::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "lsp" {
        return lsp::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "complete" {
        return ide_complete::complete_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "doctor" {
        return doctor::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "recipe" {
        return recipes_cli::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "new" {
        return sdk_new::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "index" {
        return index::index_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "explain" {
        return index::explain_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "search" {
        return index::search_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "mcp" {
        return mcp::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "scip" {
        return scip::scip_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-ast" {
        return scip::emit_ast_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "check" {
        return sdk_new::check_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "build" {
        return sdk_new::build_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--lint-report" {
        return lint_cli::report_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--lint-baseline" {
        return lint_cli::baseline_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--advise" {
        return advise::advise_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--rewrite-imports" {
        return rewrite_imports::run(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--unqualify" {
        return unqualify::run(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--foreign-audit" {
        return foreign_audit_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--audit" {
        return audit::main(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--lock-write" {
        return lock_write_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--lock-check" {
        return lock_check_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-contexts" {
        return emit_contexts_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-c" {
        return emit_c_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-allocs" {
        return emit_allocs_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-c-split" {
        return emit_c_split_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-lib" {
        return emit_lib_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-c-lib" {
        return emit_c_lib_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-mono-stats" {
        return emit_mono_stats_cli(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--emit-mir" {
        return mir_cli::emit_mir(&args[2..]);
    }
    if args.len() >= 2 && args[1] == "--run-mir" {
        return mir_cli::run_mir(&args[2..]);
    }
    if args.len() == 3 && args[1] == "--mir-stats" {
        return mir_cli::mir_stats(&args[2]);
    }
    if args.len() >= 2 && args[1] == "--run-c" {
        return run_c_cli(&args[2..]);
    }
    if args.len() == 3 && args[1] == "--time-front" {
        return match time_front(&args[2]) {
            Ok(line) => {
                println!("{}", line);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}", e);
                ExitCode::from(1)
            }
        };
    }
    let cli = match parse_cli(&args) {
        Ok(c) => c,
        Err(e) => {
            // authored text: never starts with error[ (B-1072): option message of parse_cli
            eprintln!("error: {}", e);
            eprintln!("{}", USAGE);
            return ExitCode::from(2);
        }
    };
    let loaded = match load_or_exit(&cli.path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    match front_end_loaded(loaded.prog, &loaded.typed) {
        Err(diags) => {
            diag::emit(&diags, &cli.path);
            ExitCode::from(1)
        }
        Ok((prog, notes)) => {
            // The warnings of the front end are their own document, out before the program starts (B-1077).
            diag::flush_warnings(&cli.path);

            let mode = TraceMode::from_env();
            // Notes are advisory: they print only when the trace is asked for (`CAIMAN_TRACE=on`).
            if mode == TraceMode::On {
                for n in notes {
                    eprintln!("{}", loader::show_lines(&n));
                }
            }
            let out = match cli.sim {
                // A seeded run gets the program's arguments too, as the MIR executor and a seeded C binary do (B-1258: spread.cm prints
                // its clock lines only with an argument, and tests/seeded_c_077.rs reads them in the seeded interpreter).
                Some(_) => interp::run_unit_until(&prog, cli.sim, cli.prog_args.clone(), None),
                None => interp::run_args(&prog, cli.prog_args.clone()),
            };
            if cli.sim.is_some() {
                // The seeded simulator is a trace tool: it always shows the whole trace.
                for line in &out.trace {
                    match line.strip_prefix(interp::EPRINT_MARK) {
                        Some(text) => eprintln!("{}", text),
                        None => println!("{}", line),
                    }
                }
            } else {
                print_trace(&out.trace, mode);
            }
            if std::env::var_os("CAIMAN_OPS").is_some() {
                eprintln!("ops: {}", out.ops);
            }
            if cli.sim.is_some() {
                println!("trace-hash: {:016x}", trace_hash(&out.trace));
            }
            report_todo(&out);
            // Lane 284: a riverflow other than main that failed did not stop the run; its error is still reported.
            for e in &out.failures {
                // authored text: never starts with error[ (B-1072): a run-time stop begins "runtime error in", "deadlock" or "no `main`"
                diag::emit_phase(&[format!("error: {}", e)], &cli.path, "run");
            }
            match (out.error, out.exit_status) {
                (Some(e), _) => {
                    // authored text: never starts with error[ (B-1072): a run-time stop begins "runtime error in", "deadlock" or "no `main`"
                    diag::emit_phase(&[format!("error: {}", e)], &cli.path, "run");
                    ExitCode::from(1)
                }
                // `exit(code)` ends the process with that status (the low eight bits, as a shell shows them).
                (None, Some(code)) => ExitCode::from(code as u8),
                (None, None) => ExitCode::SUCCESS,
            }
        }
    }
}

const SDK_USAGE: &str = "\
usage: caiman [--std-root <dir>] [--runtime-root <dir>] <command> [options]

commands:
  doctor   Check the SDK, C toolchain and editor services [--json] [--verbose]
  recipe   Browse offline examples (list | search <query> | show <id_or_slug>) [--json]
  new      Scaffold a new Caiman project (ddd-service, grpc-service, cli, c-lib)
  build    Compile verified MIR and foreign C sources to a native binary or C library
  run      Run a program in the interpreter (or native cached C binary with --c)
  sim      Run the deterministic fault-injection simulator (--seed <N>)
  check    Run front-end parse, effect, ownership, region, and package checks
  fmt      Format .cm files preserving line numbers, comments, and token streams
  test     Run inline tests and examples across engines
  bench    Run release benchmarks and profilers
  doc      Render package documentation and example tables
  lsp      Run the Language Server Protocol (LSP 3.17) server over stdio
  mcp      Run the zero-network Model Context Protocol (MCP) server over stdio
  scip     Emit zero-dependency SCIP code-intelligence JSON index
  index    Emit stdlib API and capability index
  explain  Explain compiler error codes (E####) and lints
  search   Search stdlib functions, types, and modules
  audit    Run effect and network capability audit
  report   Emit compiler reports (audit, foreign-audit, allocs, contexts, mono, lint, scip)
  bind     Inspect C headers and generate/test foreign bindings
  proto    Check and generate Caiman codecs and gRPC services from .proto schemas";

fn is_forbidden_unchecked_flag(arg: &str) -> bool {
    matches!(
        arg,
        "--no-check"
            | "--no-checks"
            | "--no-overflow-checks"
            | "--no-bounds-checks"
    )
}

fn run_loaded_interp(path: &str, sim: Option<SimConfig>, prog_args: Vec<String>) -> ExitCode {
    let loaded = match load_or_exit(path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    match front_end_loaded(loaded.prog, &loaded.typed) {
        Err(diags) => {
            diag::emit(&diags, path);
            ExitCode::from(1)
        }
        Ok((prog, notes)) => {
            diag::flush_warnings(path);
            let mode = TraceMode::from_env();
            if mode == TraceMode::On {
                for n in notes {
                    eprintln!("{}", loader::show_lines(&n));
                }
            }
            let is_sim = sim.is_some();
            let out = match sim {
                Some(cfg) => interp::run_unit_until(&prog, Some(cfg), prog_args, None),
                None => interp::run_args(&prog, prog_args),
            };
            if is_sim {
                for line in &out.trace {
                    match line.strip_prefix(interp::EPRINT_MARK) {
                        Some(text) => eprintln!("{}", text),
                        None => println!("{}", line),
                    }
                }
            } else {
                print_trace(&out.trace, mode);
            }
            if std::env::var_os("CAIMAN_OPS").is_some() {
                eprintln!("ops: {}", out.ops);
            }
            if is_sim {
                println!("trace-hash: {:016x}", trace_hash(&out.trace));
            }
            report_todo(&out);
            for e in &out.failures {
                diag::emit_phase(&[format!("error: {}", e)], path, "run");
            }
            match (out.error, out.exit_status) {
                (Some(e), _) => {
                    diag::emit_phase(&[format!("error: {}", e)], path, "run");
                    ExitCode::from(1)
                }
                (None, Some(code)) => ExitCode::from(code as u8),
                (None, None) => ExitCode::SUCCESS,
            }
        }
    }
}

fn sdk_check_cli(args: &[String]) -> ExitCode {
    const CHECK_USAGE: &str =
        "usage: caiman check [--lint-deny] [--advise] [--diagnostics=json] [<paths...>]";
    let mut run_advise = false;
    let mut paths: Vec<String> = Vec::new();
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", CHECK_USAGE);
                return ExitCode::SUCCESS;
            }
            "--lint-deny" => lint_size::set_force_deny(true),
            "--advise" => run_advise = true,
            "--diagnostics=json" => diag::set_json(true),
            s if s.starts_with('-') => {
                eprintln!("error: unknown `check` option `{}`\n{}", s, CHECK_USAGE);
                return ExitCode::from(2);
            }
            _ => paths.push(a.clone()),
        }
    }
    if paths.is_empty() {
        match sdk_build::resolve_default_entry() {
            Ok(p) => paths.push(p.to_string_lossy().into_owned()),
            Err(msg) => {
                eprintln!("error: {}\n{}", msg, CHECK_USAGE);
                return ExitCode::from(2);
            }
        }
    }

    let mut worst: u8 = 0;
    for path in &paths {
        if diag::json_on() {
            if let Ok(src) = std::fs::read_to_string(path) {
                diag::set_source_text(path, &src);
            }
        }
        let loaded = match loader::load_program(path) {
            Ok(l) => l,
            Err(err) => {
                let code = match &err {
                    loader::LoadError::Fatal(msg) => {
                        let lines: Vec<&str> = msg.lines().filter(|l| !l.trim().is_empty()).collect();
                        if !lines.is_empty() && lines.iter().all(|l| l.starts_with("error[E1501]:")) {
                            1u8
                        } else {
                            2u8
                        }
                    }
                    loader::LoadError::Diags(_) => 1u8,
                };
                let _ = load_error_exit(err, path);
                worst = worst.max(code);
                continue;
            }
        };
        if diag::json_on() {
            for f in &loaded.world.files {
                let raw = std::fs::read_to_string(&f.path).unwrap_or_else(|_| f.text.clone());
                diag::set_source_text(&f.shown, &raw);
                diag::set_source_text(&f.path, &raw);
            }
        }
        set_w1612_pkgs(&loaded);
        match front_end_loaded(loaded.prog, &loaded.typed) {
            Ok(_) => {
                diag::flush_warnings(path);
            }
            Err(diags) => {
                diag::emit(&diags, path);
                worst = worst.max(1);
            }
        }
    }

    if worst == 0 && run_advise {
        let _ = advise::advise_cli(&paths);
    }

    ExitCode::from(worst)
}

fn sdk_run_cli(args: &[String]) -> ExitCode {
    const RUN_USAGE: &str =
        "usage: caiman run [--c] [--release] [--lint-deny] [--diagnostics=json] [<entry.cm>] [-- <args...>]";
    let mut use_c = false;
    let mut release = false;
    let mut stats_json: Option<String> = None;
    let mut entry: Option<std::path::PathBuf> = None;
    let mut prog_args: Vec<String> = Vec::new();
    let mut collecting_prog_args = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        if collecting_prog_args {
            prog_args.push(a.clone());
            continue;
        }
        if a == "--" {
            collecting_prog_args = true;
            continue;
        }
        if entry.is_some() && !a.starts_with("--") {
            prog_args.push(a.clone());
            collecting_prog_args = true;
            continue;
        }
        match a.as_str() {
            "-h" | "--help" if entry.is_none() => {
                println!("{}", RUN_USAGE);
                return ExitCode::SUCCESS;
            }
            "--c" => use_c = true,
            "--release" => release = true,
            "--lint-deny" => lint_size::set_force_deny(true),
            "--diagnostics=json" => diag::set_json(true),
            "--test-clock" => {
                interp::set_test_clock(true);
                cgen::set_test_clock(true);
            }
            "--stats-json" => match it.next() {
                Some(p) if !p.is_empty() => stats_json = Some(p.clone()),
                _ => {
                    eprintln!("error: `--stats-json` needs a path\n{}", RUN_USAGE);
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with('-') => {
                if entry.is_some() {
                    prog_args.push(a.clone());
                    collecting_prog_args = true;
                } else {
                    eprintln!("error: unknown `run` option `{}`\n{}", s, RUN_USAGE);
                    return ExitCode::from(2);
                }
            }
            _ => entry = Some(std::path::PathBuf::from(a)),
        }
    }

    let entry = match entry {
        Some(e) => e,
        None => match sdk_build::resolve_default_entry() {
            Ok(e) => e,
            Err(msg) => {
                eprintln!("error: {}\n{}", msg, RUN_USAGE);
                return ExitCode::from(2);
            }
        },
    };

    if !use_c {
        let entry_str = entry.to_string_lossy().into_owned();
        return run_loaded_interp(&entry_str, None, prog_args);
    }

    let cache_base = match std::env::var_os("CAIMAN_CACHE_DIR").filter(|v| !v.is_empty()) {
        Some(d) => std::path::PathBuf::from(d),
        None => std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(".caiman-cache"),
    };
    let stem = entry
        .file_stem()
        .map_or_else(|| "main".to_string(), |s| s.to_string_lossy().into_owned());
    let canon_key = std::fs::canonicalize(&entry).unwrap_or_else(|_| entry.clone());
    let key_input = format!(
        "{}:{}:{}",
        canon_key.display(),
        release,
        std::process::id()
    );
    let short_hash = &sha256::sha256_hex(key_input.as_bytes())[..12];
    let bin_name = if cfg!(windows) {
        format!("{}-{}.exe", stem, short_hash)
    } else {
        format!("{}-{}", stem, short_hash)
    };
    let bin_path = cache_base.join("bin").join(bin_name);

    let opts = sdk_build::BuildOptions {
        entry,
        out: bin_path.clone(),
        release,
        mode: sdk_build::ArtifactMode::Executable,
        target: None,
    };
    if let Err(fail) = sdk_build::build_native_detailed(&opts) {
        return fail.emit_and_code();
    }

    let mut cmd = std::process::Command::new(&bin_path);
    cmd.args(&prog_args);
    if let Some(p) = &stats_json {
        cmd.env("CAIMAN_STATS_JSON", p);
    }
    match cmd.status() {
        Ok(st) => {
            if let Some(code) = st.code() {
                ExitCode::from(code as u8)
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if let Some(sig) = st.signal() {
                        return ExitCode::from((128 + sig) as u8);
                    }
                }
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("error: cannot run {}: {}", bin_path.display(), e);
            ExitCode::from(2)
        }
    }
}

fn sdk_sim_cli(args: &[String]) -> ExitCode {
    const SIM_USAGE: &str =
        "usage: caiman sim --seed <N> [--loss P] [--max-delay K] [--max-skew S] [--torn] [<entry.cm>] [-- <args...>]";
    let mut seed: Option<u64> = None;
    let mut loss: Option<u64> = None;
    let mut max_delay: Option<u64> = None;
    let mut max_skew: Option<i64> = None;
    let mut torn = false;
    let mut entry: Option<std::path::PathBuf> = None;
    let mut prog_args: Vec<String> = Vec::new();
    let mut collecting_prog_args = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        if collecting_prog_args {
            prog_args.push(a.clone());
            continue;
        }
        if a == "--" {
            collecting_prog_args = true;
            continue;
        }
        if entry.is_some() && !a.starts_with("--") {
            prog_args.push(a.clone());
            collecting_prog_args = true;
            continue;
        }
        match a.as_str() {
            "-h" | "--help" if entry.is_none() => {
                println!("{}", SIM_USAGE);
                return ExitCode::SUCCESS;
            }
            "--torn" => torn = true,
            "--test-clock" => interp::set_test_clock(true),
            "--diagnostics=json" => diag::set_json(true),
            "--lint-deny" => lint_size::set_force_deny(true),
            "--seed" => match it.next() {
                Some(v) => match v.parse::<u64>() {
                    Ok(n) => seed = Some(n),
                    Err(_) => {
                        eprintln!("error: --seed expects a number, got `{}`\n{}", v, SIM_USAGE);
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --seed needs a value\n{}", SIM_USAGE);
                    return ExitCode::from(2);
                }
            },
            "--loss" => match it.next() {
                Some(v) => match v.parse::<u64>() {
                    Ok(n) if n <= 1000 => loss = Some(n),
                    Ok(_) => {
                        eprintln!("error: --loss is per mille, at most 1000\n{}", SIM_USAGE);
                        return ExitCode::from(2);
                    }
                    Err(_) => {
                        eprintln!("error: --loss expects per mille, got `{}`\n{}", v, SIM_USAGE);
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --loss needs a value\n{}", SIM_USAGE);
                    return ExitCode::from(2);
                }
            },
            "--max-delay" => match it.next() {
                Some(v) => match v.parse::<u64>() {
                    Ok(n) => max_delay = Some(n),
                    Err(_) => {
                        eprintln!("error: --max-delay expects a number, got `{}`\n{}", v, SIM_USAGE);
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --max-delay needs a value\n{}", SIM_USAGE);
                    return ExitCode::from(2);
                }
            },
            "--max-skew" => match it.next() {
                Some(v) => match v.parse::<i64>() {
                    Ok(n) => max_skew = Some(n),
                    Err(_) => {
                        eprintln!("error: --max-skew expects a number, got `{}`\n{}", v, SIM_USAGE);
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --max-skew needs a value\n{}", SIM_USAGE);
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with('-') => {
                if entry.is_some() {
                    prog_args.push(a.clone());
                    collecting_prog_args = true;
                } else {
                    eprintln!("error: unknown `sim` option `{}`\n{}", s, SIM_USAGE);
                    return ExitCode::from(2);
                }
            }
            _ => entry = Some(std::path::PathBuf::from(a)),
        }
    }

    let Some(seed_val) = seed else {
        eprintln!("error: `caiman sim` requires `--seed <N>`\n{}", SIM_USAGE);
        return ExitCode::from(2);
    };
    let mut cfg = SimConfig::new(seed_val);
    cfg.torn = torn;
    if let Some(l) = loss {
        cfg.loss_permille = l;
    }
    if let Some(d) = max_delay {
        cfg.max_delay = d;
    }
    if let Some(s) = max_skew {
        cfg.max_skew = s;
    }

    let entry = match entry {
        Some(e) => e,
        None => match sdk_build::resolve_default_entry() {
            Ok(e) => e,
            Err(msg) => {
                eprintln!("error: {}\n{}", msg, SIM_USAGE);
                return ExitCode::from(2);
            }
        },
    };
    let entry_str = entry.to_string_lossy().into_owned();
    run_loaded_interp(&entry_str, Some(cfg), prog_args)
}

fn sdk_report_cli(args: &[String]) -> ExitCode {
    const REPORT_USAGE: &str =
        "usage: caiman report <audit|foreign-audit|allocs|contexts|mono|lint|scip> [args...]";
    let Some(kind) = args.first().map(String::as_str) else {
        eprintln!("{}", REPORT_USAGE);
        return ExitCode::from(2);
    };
    let rest = &args[1..];
    match kind {
        "-h" | "--help" | "help" => {
            println!("{}", REPORT_USAGE);
            ExitCode::SUCCESS
        }
        "audit" => audit::main(rest),
        "foreign-audit" => foreign_audit_cli(rest),
        "allocs" => emit_allocs_cli(rest),
        "contexts" => emit_contexts_cli(rest),
        "mono" => emit_mono_stats_cli(rest),
        "lint" => lint_cli::report_cli(rest),
        "scip" => scip::scip_cli(rest),
        other => {
            eprintln!("error: unknown `report` kind `{}`\n{}", other, REPORT_USAGE);
            ExitCode::from(2)
        }
    }
}

/// Entrypoint for the standalone `caiman` SDK CLI (`B-2531`).
pub fn run_sdk_cli(args: Vec<String>) -> ExitCode {
    run_with_compiler_stack(move || real_sdk_main(args))
}

fn real_sdk_main(mut args: Vec<String>) -> ExitCode {
    reset_driver_flags();

    // Reject any unchecked build bypass flag on `caiman` before `--`.
    for a in args.iter().skip(1) {
        if a == "--" {
            break;
        }
        if is_forbidden_unchecked_flag(a) {
            eprintln!("error: option `{}` is not supported by `caiman` (unchecked builds are forbidden)", a);
            return ExitCode::from(2);
        }
    }

    if let Err(msg) = apply_root_flags(&mut args, false) {
        eprintln!("error: {}", msg);
        return ExitCode::from(2);
    }

    let Some(cmd) = args.get(1).map(String::as_str) else {
        eprintln!("{}", SDK_USAGE);
        return ExitCode::from(2);
    };
    let sub_args = &args[2..];

    match cmd {
        "-h" | "--help" | "help" => {
            println!("{}", SDK_USAGE);
            ExitCode::SUCCESS
        }
        "-V" | "--version" | "version" => {
            println!("caiman 0.1.0");
            ExitCode::SUCCESS
        }
        "doctor" => doctor::main(sub_args),
        "recipe" => recipes_cli::main(sub_args),
        "new" => sdk_new::main(sub_args),
        "build" => sdk_build::build_cli(sub_args),
        "run" => sdk_run_cli(sub_args),
        "sim" => sdk_sim_cli(sub_args),
        "check" => sdk_check_cli(sub_args),
        "fmt" => fmt::fmt_cli(sub_args),
        "fix" => {
            if sub_args.iter().any(|a| a == "--fill-match" || a == "--fill-struct") {
                fix_snippets::fill_cli(sub_args)
            } else {
                fix_modes::main(sub_args)
            }
        }
        "test" => testrun::main(sub_args),
        "bench" => benchrun::main(sub_args),
        "doc" => doc::main(sub_args),
        "lsp" => lsp::main(sub_args),
        "complete" => ide_complete::complete_cli(sub_args),
        "index" => index::index_cli(sub_args),
        "explain" => index::explain_cli(sub_args),
        "search" => index::search_cli(sub_args),
        "mcp" => mcp::main(sub_args),
        "scip" => scip::scip_cli(sub_args),
        "--emit-ast" | "emit-ast" => scip::emit_ast_cli(sub_args),
        "audit" => audit::main(sub_args),
        "report" => sdk_report_cli(sub_args),
        "bind" => cbind::main(sub_args),
        "proto" => proto_gen::main(sub_args),
        "lock-write" => lock_write_cli(sub_args),
        "lock-check" => lock_check_cli(sub_args),
        other => {
            eprintln!("error: unknown command `{}`\n{}", other, SDK_USAGE);
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cflags_fp_pin_is_appended_unless_the_caller_names_one() {
        let pin = include_str!("../../tools/fp_cflags.txt").trim();
        assert_eq!(pin, "-ffp-contract=off");
        assert_eq!(with_fp_pin("-O2", pin), "-O2 -ffp-contract=off");
        assert_eq!(with_fp_pin("-O2 -march=native", pin), "-O2 -march=native -ffp-contract=off");
        assert_eq!(with_fp_pin("-O2  -ffast-math", pin), "-O2  -ffast-math -ffp-contract=off");
        // the caller's own choice wins, wherever it stands
        for f in ["-O2 -march=native -ffp-contract=fast", "-ffp-contract=on -O2", "-O2 -ffp-contract=off"] {
            assert_eq!(with_fp_pin(f, pin), f);
        }
        // a flag that only looks alike is not the option
        assert_eq!(with_fp_pin("-O2 -Wno-ffp-contract=x", pin), "-O2 -Wno-ffp-contract=x -ffp-contract=off");
    }

    #[test]
    fn b1544_parse_harden_accepts_synonyms_and_rejects_empty_or_invalid() {
        assert_eq!(parse_harden(None), Ok(true));
        for v in ["0", "off", "OFF", "Off", "false", "FALSE", "no", "NO", "  false  ", "\toff\n"] {
            assert_eq!(parse_harden(Some(v)), Ok(false), "expected false for {:?}", v);
        }
        for v in ["1", "on", "ON", "On", "true", "TRUE", "yes", "YES", "  yes  "] {
            assert_eq!(parse_harden(Some(v)), Ok(true), "expected true for {:?}", v);
        }
        for bad in ["", "   ", "\t", "maybe", "2", "offish"] {
            assert!(parse_harden(Some(bad)).is_err(), "expected Err for {:?}", bad);
        }
    }

    #[test]
    fn b1829_split_cflags_handles_quotes_escapes_and_errors() {
        assert_eq!(split_cflags(""), Ok(Vec::<String>::new()));
        assert_eq!(split_cflags("   \t\n "), Ok(Vec::<String>::new()));
        assert_eq!(split_cflags("-O2 \"-march=native\""), Ok(vec!["-O2".into(), "-march=native".into()]));
        assert_eq!(split_cflags("-DMSG='hello world'"), Ok(vec!["-DMSG=hello world".into()]));
        assert_eq!(split_cflags("-DMSG=\"a b\""), Ok(vec!["-DMSG=a b".into()]));
        assert_eq!(
            split_cflags(r#"-DMSG="a \"b\" \\c \$d \`e""#),
            Ok(vec![r#"-DMSG=a "b" \c $d `e"#.into()])
        );
        assert_eq!(split_cflags(r#"-DFOO=bar\ baz"#), Ok(vec!["-DFOO=bar baz".into()]));
        assert_eq!(split_cflags("'' \"\""), Ok(vec![String::new(), String::new()]));
        assert_eq!(split_cflags("-O2 \"-ffp-contract=fast\""), Ok(vec!["-O2".into(), "-ffp-contract=fast".into()]));

        assert!(split_cflags("-O2 'unterminated").is_err());
        assert!(split_cflags("-O2 \"unterminated").is_err());
        assert!(split_cflags("-O2 \"trailing\\").is_err());
        assert!(split_cflags("-O2 \\").is_err());

        let pin = include_str!("../../tools/fp_cflags.txt").trim();
        let mut args = split_cflags("-O2 \"-march=native\"").unwrap();
        with_fp_pin_args(&mut args, pin);
        assert_eq!(args, vec!["-O2", "-march=native", "-ffp-contract=off"]);

        let mut fast = split_cflags("-O2 \"-ffp-contract=fast\"").unwrap();
        with_fp_pin_args(&mut fast, pin);
        assert_eq!(fast, vec!["-O2", "-ffp-contract=fast"]);
    }

    const PRODUCER_CONSUMER: &str = include_str!("../examples/producer_consumer.cm");
    const UNDECLARED_NET: &str = include_str!("../examples/undeclared_net.cm");
    const RESULT_TRY: &str = include_str!("../examples/result_try.cm");

    #[test]
    fn two_riverflows_over_bounded_channel_give_identical_traces() {
        let first = run_source(PRODUCER_CONSUMER).expect("front end accepts the example");
        let second = run_source(PRODUCER_CONSUMER).expect("front end accepts the example");
        assert_eq!(first.error, None, "{:?}", first.trace);
        assert_eq!(first.trace, second.trace);

        // The bounded channel (capacity 1) forces both directions to block.
        assert!(first.trace.iter().any(|l| l.ends_with("riverflow 1 blocks on send to channel 0")));
        assert!(first.trace.iter().any(|l| l.ends_with("riverflow 2 blocks on recv from channel 0")));
        // All three values arrive, and the consumer's last value reaches main.
        for v in ["consumer got 1", "consumer got 2", "consumer got 3"] {
            assert!(first.trace.iter().any(|l| l.ends_with(v)), "missing {}", v);
        }
        assert!(first.trace.iter().any(|l| l.ends_with("main: consumer finished with 3")));
        assert!(first.trace.iter().any(|l| l.ends_with("riverflow 2 finishes")));
    }

    #[test]
    fn net_call_without_net_effect_is_rejected_with_e0301() {
        let errs = run_source(UNDECLARED_NET).expect_err("must not run");
        assert_eq!(errs.len(), 1, "{:?}", errs);
        assert!(errs[0].starts_with("error[E0301]:"), "{}", errs[0]);
        assert!(errs[0].contains("`Net`"), "{}", errs[0]);
        assert!(errs[0].lines().next().unwrap_or("").ends_with("at line 3"), "{}", errs[0]);
    }

    #[test]
    fn err_propagates_through_question_mark() {
        let out = run_source(RESULT_TRY).expect("front end accepts the example");
        assert_eq!(out.error, None, "{:?}", out.trace);
        // The first call hits Err, so `?` returns it and the success path never prints.
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: Err(bad port)")));
        assert!(!out.trace.iter().any(|l| l.contains("prints: parsed 9")));
        // The second call succeeds and runs the success path.
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: parsed 8080")));
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: Ok(8081)")));
    }

    #[test]
    fn run_c_scratch_concurrent_create_and_drop_has_no_toctou_failure() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("caiman_run_c_scratch_race_{}_{}", std::process::id(), nanos));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp test root");
        let scratch_dir = root.join("scratch");

        // Single create + drop removes empty `run_c` and the `scratch` directory it created.
        {
            let s = RunCScratch::create_in(&scratch_dir, "single").expect("single RunCScratch::create_in");
            assert!(s.dir.is_dir());
        }
        assert!(!scratch_dir.join("run_c").exists(), "empty run_c should be removed on drop");
        assert!(!scratch_dir.exists(), "empty made_scratch dir should be removed on drop");

        // Hammer create_in + drop across 12 threads concurrently to exercise the base/scratch TOCTOU window.
        let threads = 12usize;
        let iters = 40usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let scratch_dir = scratch_dir.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for i in 0..iters {
                    let s = RunCScratch::create_in(&scratch_dir, "prog")
                        .unwrap_or_else(|(p, e)| panic!("thread {} iter {} failed at {}: {}", t, i, p.display(), e));
                    assert!(s.dir.is_dir());
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread panicked");
        }
        assert!(!scratch_dir.join("run_c").exists(), "empty run_c should be removed after concurrent runs");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_run_c_base_fails_immediately_when_base_is_regular_file() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("caiman_run_c_scratch_file_{}_{}", std::process::id(), nanos));
        let _ = std::fs::remove_dir_all(&root);
        let scratch_dir = root.join("scratch");
        std::fs::create_dir_all(&scratch_dir).expect("create scratch parent");
        let base = scratch_dir.join("run_c");
        std::fs::write(&base, "not a dir").expect("write blocking regular file");

        let err = ensure_run_c_base(&base).expect_err("regular file at base must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);

        let (path, err2) = match RunCScratch::create_in(&scratch_dir, "prog") {
            Ok(_) => panic!("RunCScratch::create_in must fail when run_c is a regular file"),
            Err(e) => e,
        };
        assert_eq!(path, base);
        assert_eq!(err2.kind(), std::io::ErrorKind::AlreadyExists);

        let _ = std::fs::remove_dir_all(&root);
    }
}
