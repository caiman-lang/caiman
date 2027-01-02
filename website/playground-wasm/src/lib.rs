//! The Caiman playground core: the prototype compiler's pure-Rust pipeline (front end, checker, the `--seed`
//! interpreter, `--emit-c`, `--emit-allocs` and `--audit`) compiled into one library with an in-memory `std`, so a
//! browser page can compile and run a program with no backend.
//!
//! * [`run`] is the whole contract: a [`PlaygroundRequest`] in, a [`PlaygroundResponse`] out, never a panic.
//! * [`run_json`] is the same over a JSON frame, and the three `caiman_playground_*` exports are the `wasm32` ABI
//!   the page calls.
//! * [`presets`] lists the programs of `presets.json`, which the site build reads as data.
//!
//! The compiler modules are the prototype's own sources, included by path (`prototype/src/*.rs`, zero edits) and
//! compiled into this crate; `world.rs` is the in-memory loader and `vfs.rs` the embedded `std` snapshot.
//!
//! There is no step budget. The interpreter has no operation counter and no operation budget: `interp::run_unit_until`
//! takes a cooperative deadline, checked every 4096 operations, and `RunOutput.ops` is readable only after the run.
//! So `max_steps` is a wall-clock budget on a host (see [`step_budget`]) and nothing at all on
//! `wasm32-unknown-unknown`, where `std::time::Instant` does not exist: there the page's own run budget terminates
//! the worker. `steps` always reports the operations that really ran.

#![deny(unsafe_op_in_unsafe_fn)]

// The compiler modules are named with `crate::` paths, so this file compiles both as the crate root (the library)
// and as a module of a test crate that declares them at its own root.
use crate::interp::{RunOutput, SimConfig};
use crate::parser::Program;
use std::process::ExitCode;

mod json;
/// The embedded `std` snapshot: a public table, so a test can materialise it and compare the load paths.
pub mod vfs;
mod world;

/// The loader's platform decision, public so a host test can drive it (the wasm target is not testable here).
pub use world::{file_system_available, lock_io_error_line};

/// The deepest a request frame may nest (see [`json::MAX_DEPTH`]), public so a test can build a frame at the limit.
pub use json::MAX_DEPTH;

/// The compiler modules of the prototype, by path. They are always declared: this file compiles as the crate root
/// (the library, and its own test harness under `--all-targets`) and as a module of a test crate, and the compiler
/// sources name each other with `crate::` paths, which a test crate that includes this file binds at its own root
/// with `use playground::<module>;`. They are crate-private, so nothing outside the playground can reach the C
/// backend's knobs (the profiling runtime texts, for one, stay unreachable).
macro_rules! compiler_modules {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(
            #[allow(dead_code)]
            #[path = $file]
            pub(crate) mod $name;
        )*
    };
}

/// The command-line modules of the prototype, which only its own test modules name: they are declared under
/// `cfg(test)`, so the library, the wasm artifact and the playground's own test target never carry them.
macro_rules! command_line_modules {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(
            #[cfg(test)]
            #[allow(dead_code)]
            #[path = $file]
            pub(crate) mod $name;
        )*
    };
}

compiler_modules! {
    lexer => "../../../prototype/src/lexer.rs",
    parser => "../../../prototype/src/parser.rs",
    wirelower => "../../../prototype/src/wirelower.rs",
    patlower => "../../../prototype/src/patlower.rs",
    testlower => "../../../prototype/src/testlower.rs",
    each => "../../../prototype/src/each.rs",
    mono => "../../../prototype/src/mono.rs",
    types => "../../../prototype/src/types.rs",
    templower => "../../../prototype/src/templower.rs",
    tailcall => "../../../prototype/src/tailcall.rs",
    lower => "../../../prototype/src/lower.rs",
    allocs => "../../../prototype/src/allocs.rs",
    cgen => "../../../prototype/src/cgen.rs",
    layout => "../../../prototype/src/layout.rs",
    rodata_lib => "../../../prototype/src/rodata_lib.rs",
    interp => "../../../prototype/src/interp.rs",
    mir => "../../../prototype/src/mir.rs",
    mir_hir => "../../../prototype/src/mir_hir.rs",
    mir_lower => "../../../prototype/src/mir_lower.rs",
    mir_verify => "../../../prototype/src/mir_verify.rs",
    loader => "../../../prototype/src/loader.rs",
    pkg => "../../../prototype/src/pkg.rs",
    resolve => "../../../prototype/src/resolve.rs",
    sha256 => "../../../prototype/src/sha256.rs",
    checker => "../../../prototype/src/checker.rs",
    audit => "../../../prototype/src/audit.rs",
    diag => "../../../prototype/src/diag.rs",
    ide_ast => "../../../prototype/src/ide_ast.rs",
    ide_complete => "../../../prototype/src/ide_complete.rs",
    frame_live => "../../../prototype/src/frame_live.rs",
    lint_size => "../../../prototype/src/lint_size.rs",
}

command_line_modules! {
    mir_cli => "../../../prototype/src/mir_cli.rs",
    mir_opt => "../../../prototype/src/mir_opt.rs",
    mir_dump => "../../../prototype/src/mir_dump.rs",
}

// ---------------------------------------------------------------------------------------------- the front end
// The pipeline of `prototype/src/lib.rs`, in the same order, on a program that came from `world::load`.

/// The checks of the front end up to the type facts (the `run_pre_pkg_checks` of `lib.rs`).
fn run_pre_pkg_checks(
    prog: &mut Program,
) -> Result<(crate::checker::Report, Vec<String>, Vec<String>, Vec<(String, crate::parser::Type)>, crate::types::PkgFacts), Vec<String>> {
    crate::wirelower::run(prog)?;
    // Or-patterns and nested patterns become flat ones first, so every later stage sees only the old forms.
    crate::patlower::run(prog)?;
    // `T::A(1)` with an enum `T` beside a type parameter `T` and no bound declaring `A` is the enum's variant.
    crate::types::resolve_param_variants(prog);
    // The parameter modes are normalised first, by kind, so every check sees the internal modes.
    crate::types::normalise_modes(prog)?;
    // The `each` cells of examples rows: their types and `where` functions.
    let each_errs = crate::each::check(prog);
    if !each_errs.is_empty() {
        return Err(each_errs);
    }
    // A registry becomes a generated function before the checks.
    crate::mono::lower_registries(prog)?;
    // The implicit coercions to `dyn` are marked before the checks.
    crate::mono::insert_coercions(prog);
    let report = crate::checker::check(prog);
    if !report.errors.is_empty() {
        return Err(crate::patlower::explain(report.errors));
    }
    let (type_errs, lint, rets, facts) = crate::types::check_infer_facts(prog, &report.inferred);
    Ok((report, type_errs, lint, rets, facts))
}

/// The checks of the front end up to and with the typed package rules.
pub fn front_end_checks(
    prog: &mut Program,
    typed: Option<&crate::pkg::TypedCtx>,
) -> Result<(crate::checker::Report, Vec<String>, Vec<(String, crate::parser::Type)>, crate::types::TempFacts), Vec<String>> {
    let (report, type_errs, lint, rets, facts) = run_pre_pkg_checks(prog)?;
    // The package rules that need the types. Opaque-type E0706 is checked before the missing-field errors.
    if let Some(ctx) = typed.filter(|c| c.active()) {
        let errs = crate::pkg::typed_checks(ctx, &facts);
        if !type_errs.is_empty() {
            let opaque_errs: Vec<String> = errs.into_iter().filter(|e| e.starts_with("error[E0706]")).collect();
            if !opaque_errs.is_empty() {
                return Err(opaque_errs);
            }
            return Err(crate::patlower::explain(type_errs));
        }
        if !errs.is_empty() {
            return Err(errs);
        }
    } else if !type_errs.is_empty() {
        return Err(crate::patlower::explain(type_errs));
    }
    Ok((report, lint, rets, facts.temps))
}

/// The front end of a parsed program: the checks, the normal form of the temporaries, the monomorphization, the
/// re-check of the instances, `x is p` and the tail-call warnings (the notes of the run).
pub fn front_end_typed(
    mut prog: Program,
    typed: Option<&crate::pkg::TypedCtx>,
) -> Result<(Program, Vec<String>, crate::mono::MonoStats), Vec<String>> {
    let (report, lint, rets, temps) = front_end_checks(&mut prog, typed)?;
    // Every temporary becomes a hidden `let` (the normal form) before anything moves a node.
    crate::templower::normal_form(&mut prog, &temps, crate::templower::mode())?;
    // The checks passed: the reserved lines of the catch-all copies go back to the rows' real lines.
    crate::patlower::unmark(&mut prog);
    // `fn f(x: Int) = expr;` without a return type: write the inferred type where the backends read it.
    for (name, ty) in rets {
        if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
            f.ret = Some(ty);
        }
    }
    // Trait method calls become calls of their impl functions, and generic functions become instances.
    let stats = crate::mono::monomorphize(&mut prog);
    // The instances are checked again as concrete code.
    if stats.total > 0 {
        let inst = crate::checker::check(&prog);
        if !inst.errors.is_empty() {
            return Err(inst.errors);
        }
        let (inst_errs, _, _) = crate::types::check_infer(&prog, &inst.inferred);
        if !inst_errs.is_empty() {
            return Err(inst_errs);
        }
    }
    // `x is p` is checked as written and run as `match x { p => .. }`.
    crate::lower::lower_is(&mut prog);
    // A self call that looks like a tail call and is excluded is a warning, on every backend's path.
    let warns = crate::tailcall::warnings(&prog);
    let notes = report
        .inferred
        .iter()
        .map(|(name, effs)| format!("note: inferred effects of private `{}`: {:?}", name, effs))
        .chain(lint)
        .chain(warns.into_iter().map(|w| crate::loader::show_lines(&w)))
        .collect();
    Ok((prog, notes, stats))
}

/// `front_end_typed` for a loaded program, without the monomorphization stats.
pub fn front_end_loaded(prog: Program, typed: &crate::pkg::TypedCtx) -> Result<(Program, Vec<String>), Vec<String>> {
    front_end_typed(prog, Some(typed)).map(|(prog, notes, _)| (prog, notes))
}

/// `front_end_typed` for a program that is already parsed.
pub fn front_end_prog(prog: Program) -> Result<(Program, Vec<String>), Vec<String>> {
    front_end_typed(prog, None).map(|(prog, notes, _)| (prog, notes))
}

/// Parse and check a program: the program and its notes, or the diagnostics.
pub fn front_end(src: &str) -> Result<(Program, Vec<String>), Vec<String>> {
    front_end_prog(crate::parser::parse(src).map_err(|e| vec![e])?)
}

/// `front_end_prog` with the monomorphization stats.
pub fn front_end_mono(prog: Program) -> Result<(Program, Vec<String>, crate::mono::MonoStats), Vec<String>> {
    front_end_typed(prog, None)
}

/// Parse, check and run a program under the deterministic scheduler.
pub fn run_source(src: &str) -> Result<RunOutput, Vec<String>> {
    let (prog, _notes) = front_end(src)?;
    Ok(crate::interp::run(&prog))
}

/// Parse, check and run a program under the seeded simulator.
pub fn run_source_seeded(src: &str, cfg: SimConfig) -> Result<RunOutput, Vec<String>> {
    let (prog, _notes) = front_end(src)?;
    Ok(crate::interp::run_with(&prog, Some(cfg)))
}

/// FNV-1a 64 over the trace bytes: each line followed by a newline (an `eprint` entry is not part of the trace).
pub fn trace_hash(trace: &[String]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for line in trace.iter().filter(|l| !l.starts_with(crate::interp::EPRINT_MARK)) {
        for b in line.bytes().chain(std::iter::once(b'\n')) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// Sets the package names for which the opt-in lint W1612 is on.
pub fn set_w1612_pkgs(loaded: &crate::loader::Loaded) {
    let w1612_pkgs: std::collections::HashSet<String> = loaded
        .world
        .manifests
        .iter()
        .filter(|m| m.warn_non_tail_self_call)
        .map(|m| m.name.clone())
        .collect();
    crate::tailcall::set_non_tail_pkgs(w1612_pkgs);
}

/// Maps a `LoadError` to the exit code the command line gives it (kept for the modules that call it).
pub fn load_error_exit(err: crate::loader::LoadError, _path: &str) -> ExitCode {
    match err {
        crate::loader::LoadError::Fatal(_) | crate::loader::LoadError::Diags(_) => ExitCode::from(1),
    }
}

/// The command line's loader: the sandbox has no file system, so a path is never loaded here. The playground loads
/// with [`world::load`]; this exists because the audit module's command line names it.
pub fn load_or_exit(_path: &str) -> Result<crate::loader::Loaded, ExitCode> {
    Err(ExitCode::from(2))
}

// ---------------------------------------------------------------------------------------------- the command-line shapes
// The prototype's MIR command line names these (`crate::parse_cli`, `crate::print_trace`, `crate::report_todo`,
// `crate::TraceMode`), and its test modules compile it. The playground has no command line, so they exist only
// under `cfg(test)` and are the smallest shapes that compile it; nothing here runs in the library or in the wasm
// artifact.

/// The parsed command line of the prototype (`Cli` of `prototype/src/lib.rs`).
#[cfg(test)]
#[allow(dead_code)]
pub struct Cli {
    pub path: String,
    pub sim: Option<SimConfig>,
    pub prog_args: Vec<String>,
}

/// `parse_cli` of `prototype/src/lib.rs`, without the knobs the playground never sets.
#[cfg(test)]
#[allow(dead_code)]
pub fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut sim: Option<SimConfig> = None;
    let mut path = None;
    let mut prog_args = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        if path.is_some() {
            prog_args.push(a.clone());
            prog_args.extend(it.by_ref().cloned());
            break;
        }
        match a.as_str() {
            "--seed" => {
                let v = it.next().ok_or_else(|| "--seed needs a value".to_string())?;
                let seed: u64 = v.parse().map_err(|_| format!("--seed expects a number, got `{}`", v))?;
                sim = Some(SimConfig::new(seed));
            }
            s if s.starts_with("--") => return Err(format!("unknown option `{}`", s)),
            _ => path = Some(a.clone()),
        }
    }
    match path {
        Some(path) => Ok(Cli { path, sim, prog_args }),
        None => Err("no file".to_string()),
    }
}

/// Where the interpreter's trace goes (`TraceMode` of `prototype/src/lib.rs`).
#[cfg(test)]
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TraceMode {
    Quiet,
    On,
    Stderr,
    Off,
}

#[cfg(test)]
#[allow(dead_code)]
impl TraceMode {
    fn parse(v: Option<&str>) -> TraceMode {
        match v {
            Some("on") | Some("stdout") => TraceMode::On,
            Some("stderr") => TraceMode::Stderr,
            Some("off") => TraceMode::Off,
            _ => TraceMode::Quiet,
        }
    }

    pub fn from_env() -> TraceMode {
        TraceMode::parse(std::env::var("CAIMAN_TRACE").ok().as_deref())
    }
}

/// `print_trace` of `prototype/src/lib.rs`.
#[cfg(test)]
#[allow(dead_code)]
pub fn print_trace(trace: &[String], mode: TraceMode) {
    for line in trace {
        if let Some(text) = line.strip_prefix(crate::interp::EPRINT_MARK) {
            eprintln!("{}", text);
            continue;
        }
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

/// `report_todo` of `prototype/src/lib.rs`.
#[cfg(test)]
#[allow(dead_code)]
pub fn report_todo(out: &RunOutput) {
    for u in out.units.iter().filter(|u| u.kind == "todo" || u.kind == "foreign") {
        eprintln!("{}", u.name);
    }
}

// ---------------------------------------------------------------------------------------------- the request

/// The default and the hard cap of the run budget a request may ask for. It is not a step count the module
/// enforces: the interpreter has no operation counter (see [`step_budget`]).
pub const MAX_STEPS: u64 = 100_000;
/// The largest program the sandbox accepts, in bytes.
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// The largest frame the sandbox reads, in bytes: the frame is turned into a `Vec<char>` before it is parsed, so an
/// unbounded frame would cost four bytes per character before any limit applies.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// The emit flags a request may name.
pub const EMIT_FLAGS: [&str; 3] = ["c", "allocs", "audit"];

/// What the page asks for: a program, an optional seed, a run budget and the artifacts to emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaygroundRequest {
    pub source: String,
    pub seed: Option<u64>,
    /// The run budget: clamped to [`MAX_STEPS`] by [`run`], and turned into the wall-clock budget of
    /// [`step_budget`] where the target has a clock.
    pub max_steps: u64,
    /// A subset of [`EMIT_FLAGS`]; empty emits nothing.
    pub emit: Vec<String>,
}

impl PlaygroundRequest {
    /// A request with the defaults: no seed, [`MAX_STEPS`] steps and no artifact.
    pub fn new(source: impl Into<String>) -> PlaygroundRequest {
        PlaygroundRequest { source: source.into(), seed: None, max_steps: MAX_STEPS, emit: Vec::new() }
    }

    /// The request with the run budget clamped to [`MAX_STEPS`].
    pub fn clamped(mut self) -> PlaygroundRequest {
        self.max_steps = self.max_steps.clamp(1, MAX_STEPS);
        self
    }

    /// Whether the request asks for `flag`.
    pub fn emits(&self, flag: &str) -> bool {
        self.emit.iter().any(|e| e == flag)
    }
}

/// One diagnostic: an error code (empty when the text carries none), the message and the line it names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diagnostic {
    pub code: String,
    pub message: String,
    pub line: u32,
}

/// What the page shows: the outcome, the diagnostics, the program's output, the artifacts and the cost.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlaygroundResponse {
    pub ok: bool,
    /// The wall-clock time of the request; `0` where the target has no clock (`wasm32-unknown-unknown`).
    pub elapsed_ms: f64,
    pub diagnostics: Vec<Diagnostic>,
    pub stdout: String,
    pub emitted_c: Option<String>,
    pub allocs_summary: Option<String>,
    pub audit_summary: Option<String>,
    pub timed_out: bool,
    /// The operations the interpreter executed.
    pub steps: u64,
    /// `timeout`, `bad_request` or `internal`; `None` when the request was understood. `timeout` is answered only
    /// where the target has a clock: on `wasm32-unknown-unknown` a program that never ends gets no answer and the
    /// page terminates the worker.
    pub error: Option<String>,
}

/// Splits a diagnostic line into its code, its message and its line: `error[E0406]: ... at line 3`, `warning[W1503]:
/// ...`, `help: ...` or a plain `error: ...`. The text after the first line (the `help:` lines) stays in the message.
fn parse_diagnostic(text: &str) -> Diagnostic {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let (code, rest) = match first.split_once("]:") {
        Some((head, tail)) if head.starts_with("error[") || head.starts_with("warning[") || head.starts_with("hint[") => {
            let code = head.rsplit_once('[').map_or("", |(_, c)| c);
            (code.to_string(), tail.trim_start())
        }
        _ => (String::new(), first.trim_start_matches("error: ").trim_start()),
    };
    // `... at line N` or `... at line N of <path>`: the line number is the last one of the first line.
    let (message, line) = match rest.rfind(" at line ") {
        Some(at) => {
            let tail = &rest[at + " at line ".len()..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            match digits.parse::<u32>() {
                Ok(n) => (rest[..at].to_string(), n),
                Err(_) => (rest.to_string(), 0),
            }
        }
        None => (rest.to_string(), 0),
    };
    let mut message = message;
    for l in lines {
        message.push('\n');
        message.push_str(l);
    }
    Diagnostic { code, message, line }
}

/// The text a trace line carries when it is a `print`, or `None` for any other scheduler step (the `printed_text`
/// of `prototype/src/lib.rs`, which the prototype's own test modules name as `crate::printed_text`).
pub fn printed_text(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("step ")?;
    let (_, rest) = rest.split_once(": riverflow ")?;
    let (_, text) = rest.split_once(" prints: ")?;
    Some(text)
}

/// The run's output as the command line writes it to stdout: a seeded run shows every step and ends with the trace
/// hash, a plain run shows only what `print` wrote (an `eprint` line goes to stderr, which the response has no field
/// for, so it is left out).
fn trace_text(trace: &[String], seeded: bool) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in trace {
        if line.starts_with(crate::interp::EPRINT_MARK) {
            continue;
        }
        if seeded {
            lines.push(line);
        } else if !line.starts_with("step ") {
            lines.push(line);
        } else if let Some(text) = printed_text(line) {
            lines.push(text);
        }
    }
    let mut out = lines.join("\n");
    if seeded {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("trace-hash: {:016x}", trace_hash(trace)));
    }
    out
}

/// The wall-clock budget that stands in for the step budget.
///
/// The interpreter has no operation budget: `crate::interp::run_unit_until` takes a cooperative deadline, checked every
/// 4096 operations. A deadline needs `std::time::Instant`, which does not exist on `wasm32-unknown-unknown`, so the
/// budget is a time budget on a host and no budget at all in the browser build; `steps` always reports the
/// operations that really ran.
pub fn step_budget(max_steps: u64) -> std::time::Duration {
    // The interpreter's measured rate on a debug host build (about 11,000 operations per millisecond on an endless
    // loop), rounded down, and the bounds of the resulting budget: never under 5 ms (so a short program is not cut
    // by a scheduling hiccup) and never over 250 ms (so an endless loop always answers). The ask is clamped to the
    // hard cap first.
    const OPS_PER_MS: u64 = 10_000;
    let ms = (max_steps.min(MAX_STEPS) / OPS_PER_MS).clamp(5, 250);
    std::time::Duration::from_millis(ms)
}

/// The response of a request that was not understood.
fn bad_request(reason: &str) -> PlaygroundResponse {
    PlaygroundResponse {
        ok: false,
        diagnostics: vec![Diagnostic { code: String::new(), message: reason.to_string(), line: 0 }],
        error: Some("bad_request".to_string()),
        ..PlaygroundResponse::default()
    }
}

/// The response of a request that failed inside the sandbox. Only the host build catches a panic
/// (`guard`), so on `wasm32-unknown-unknown` this has no caller.
#[cfg(not(target_arch = "wasm32"))]
fn internal(reason: &str) -> PlaygroundResponse {
    PlaygroundResponse {
        ok: false,
        diagnostics: vec![Diagnostic { code: String::new(), message: reason.to_string(), line: 0 }],
        error: Some("internal".to_string()),
        ..PlaygroundResponse::default()
    }
}

/// Compiles and runs a request. A bad request, a compile error, a runtime error and a timeout are all answers, and a
/// hostile frame cannot exhaust the stack: [`run_frame`] rejects a frame over [`MAX_FRAME_BYTES`] and any JSON nested
/// deeper than [`MAX_DEPTH`] before it parses, so neither the parser nor the drop of the value it builds
/// recurses deeply. A panic inside the sandbox is caught on a host build and answered as `internal`; the wasm build
/// cannot unwind, so there the promise is the frame reader's plus the compiler's own nesting limit on the source, and
/// only with the 8 MiB stack the documented build command links (the default 1 MiB traps on deep nesting).
pub fn run(req: &PlaygroundRequest) -> PlaygroundResponse {
    run_inner(req, true)
}

/// The front end and the artifacts of a request, without running the program: what a "check" mode measures, and
/// what the `p95 <= 25 ms` criterion of the check plus C11 preview is measured on.
pub fn check_only(req: &PlaygroundRequest) -> PlaygroundResponse {
    run_inner(req, false)
}

/// [`run`] or [`check_only`], by `execute`.
fn run_inner(req: &PlaygroundRequest, execute: bool) -> PlaygroundResponse {
    #[cfg(not(target_arch = "wasm32"))]
    let started = Some(std::time::Instant::now());
    #[cfg(target_arch = "wasm32")]
    let started: Option<std::time::Instant> = None;
    let req = req.clone().clamped();
    if req.source.trim().is_empty() {
        return bad_request("the source is empty");
    }
    if req.source.len() > MAX_SOURCE_BYTES {
        return bad_request(&format!("the source is {} bytes; the sandbox takes at most {}", req.source.len(), MAX_SOURCE_BYTES));
    }
    if let Some(flag) = req.emit.iter().find(|e| !EMIT_FLAGS.contains(&e.as_str())) {
        return bad_request(&format!("unknown emit flag `{}`; the flags are c, allocs and audit", flag));
    }
    let mut out = PlaygroundResponse::default();
    let (loaded, warnings) = match world::load(&req.source) {
        Ok(x) => x,
        Err(e) => {
            for line in e.message().lines() {
                out.diagnostics.push(parse_diagnostic(line));
            }
            out.ok = false;
            return finish(out, started);
        }
    };
    for w in &warnings {
        out.diagnostics.push(parse_diagnostic(w));
    }
    set_w1612_pkgs(&loaded);
    let map = loaded.map.clone();
    let (prog, notes) = match front_end_loaded(loaded.prog.clone(), &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            for d in diags {
                for line in d.lines() {
                    out.diagnostics.push(parse_diagnostic(line));
                }
            }
            out.ok = false;
            return finish(out, started);
        }
    };
    // The front end's notes (the inferred effect sets of private functions, a shadowed built-in, an unbudgeted arena)
    // are not diagnostics: the command line prints them only in its verbose trace mode. The response carries the
    // errors and the warnings (lint and tail-call warnings keep their W codes).
    for n in notes.iter().filter(|n| !n.starts_with("note: ")) {
        out.diagnostics.push(parse_diagnostic(n));
    }
    if !execute {
        out.ok = true;
        emit_artifacts(&req, &prog, &map, &loaded, &mut out);
        return finish(out, started);
    }
    // The run: seeded when the request names a seed, with the wall-clock budget as a deadline where the target has a
    // clock (on wasm the deadline is None: the page stops a runaway program by terminating its worker).
    let sim = req.seed.map(SimConfig::new);
    #[cfg(not(target_arch = "wasm32"))]
    let deadline = Some(std::time::Instant::now() + step_budget(req.max_steps));
    #[cfg(target_arch = "wasm32")]
    let deadline: Option<std::time::Instant> = None;
    let run = crate::interp::run_unit_until(&prog, sim, Vec::new(), deadline);
    out.steps = run.ops;
    out.timed_out = run.timed_out;
    out.stdout = trace_text(&run.trace, sim.is_some());
    if run.timed_out {
        out.ok = false;
        out.error = Some("timeout".to_string());
        out.diagnostics.push(Diagnostic {
            code: String::new(),
            message: run.error.clone().unwrap_or_else(|| "the program ran past its run budget".to_string()),
            line: 0,
        });
    } else if let Some(err) = &run.error {
        out.ok = false;
        out.diagnostics.push(parse_diagnostic(err));
    } else if !run.failures.is_empty() {
        out.ok = false;
        for f in &run.failures {
            out.diagnostics.push(parse_diagnostic(f));
        }
    } else {
        out.ok = true;
    }
    // The artifacts come from the checked program, whether or not the run finished.
    emit_artifacts(&req, &prog, &map, &loaded, &mut out);
    finish(out, started)
}

/// The artifacts a request asks for, from the checked program.
fn emit_artifacts(req: &PlaygroundRequest, prog: &Program, map: &crate::allocs::LineMap, loaded: &crate::loader::Loaded, out: &mut PlaygroundResponse) {
    if req.emits("c") {
        match crate::cgen::emit(prog) {
            Ok(c) => out.emitted_c = Some(c),
            Err(msg) => out.diagnostics.push(parse_diagnostic(&msg)),
        }
    }
    if req.emits("allocs") {
        out.allocs_summary = Some(crate::allocs::analyze(prog, map).to_text());
    }
    if req.emits("audit") {
        // The `--foreign-audit` listing: one line per foreign declaration, then the count (the rows of
        // `crate::audit::foreign_rows` are `(package, name, text)`).
        let (rows, without) = crate::audit::foreign_rows(loaded);
        let mut text = String::new();
        for (_, _, line) in &rows {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(&format!("foreign: {} declarations, {} without stand-in\n", rows.len(), without));
        out.audit_summary = Some(text);
    }
}

/// Fills the elapsed time (a host has a clock; the browser build has none, so it reports `0`).
fn finish(mut out: PlaygroundResponse, started: Option<std::time::Instant>) -> PlaygroundResponse {
    if let Some(t) = started {
        out.elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
    }
    out
}

/// The response of a request frame: the JSON of [`run`]. A frame that is not a JSON object, or whose fields have
/// the wrong shape, answers `bad_request`.
pub fn run_json(frame: &str) -> String {
    let response = run_frame(frame);
    encode(&response)
}

/// The response of a request frame, without the JSON encoding.
pub fn run_frame(frame: &str) -> PlaygroundResponse {
    if frame.len() > MAX_FRAME_BYTES {
        return bad_request(&format!("the frame is {} bytes; the sandbox reads at most {}", frame.len(), MAX_FRAME_BYTES));
    }
    let value = match json::parse(frame) {
        Ok(v) => v,
        Err(e) => return bad_request(&format!("the request is not valid JSON: {}", e)),
    };
    if !matches!(value, json::Json::Obj(_)) {
        return bad_request("the request is not a JSON object");
    }
    let source = match value.get("source").and_then(json::Json::as_str) {
        Some(s) => s.to_string(),
        None => return bad_request("the request has no `source` string"),
    };
    let seed = match value.get("seed") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 0 => Some(n as u64),
            _ => return bad_request("`seed` is not a non-negative integer"),
        },
    };
    let max_steps = match value.get("max_steps") {
        None => MAX_STEPS,
        Some(v) if v.is_null() => MAX_STEPS,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 0 => (n as u64).min(MAX_STEPS),
            _ => return bad_request("`max_steps` is not a non-negative integer"),
        },
    };
    let emit = match value.get("emit") {
        None => EMIT_FLAGS.iter().map(|s| s.to_string()).collect(),
        Some(v) if v.is_null() => EMIT_FLAGS.iter().map(|s| s.to_string()).collect(),
        Some(v) => match v.as_arr() {
            Some(items) => {
                let mut flags = Vec::new();
                for item in items {
                    match item.as_str() {
                        Some(s) => flags.push(s.to_string()),
                        None => return bad_request("`emit` holds something that is not a string"),
                    }
                }
                flags
            }
            None => return bad_request("`emit` is not an array of strings"),
        },
    };
    let req = PlaygroundRequest { source, seed, max_steps, emit };
    guard(req)
}

/// Runs a request and turns a panic into an `internal` answer (a host build unwinds; the browser build aborts, so
/// the code paths above never panic on any input).
fn guard(req: PlaygroundRequest) -> PlaygroundResponse {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&req))) {
            Ok(r) => r,
            Err(_) => internal("the sandbox failed while running the program"),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        run(&req)
    }
}

/// The response as JSON, with exactly the keys of the contract.
pub fn encode(r: &PlaygroundResponse) -> String {
    let mut o = String::new();
    o.push('{');
    o.push_str(&format!("\"ok\":{},", r.ok));
    let ms = if r.elapsed_ms.is_finite() { r.elapsed_ms } else { 0.0 };
    o.push_str(&format!("\"elapsed_ms\":{},", ms));
    o.push_str("\"diagnostics\":[");
    for (i, d) in r.diagnostics.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push_str("{\"code\":");
        json::write_str(&mut o, &d.code);
        o.push_str(",\"message\":");
        json::write_str(&mut o, &d.message);
        o.push_str(&format!(",\"line\":{}}}", d.line));
    }
    o.push_str("],\"stdout\":");
    json::write_str(&mut o, &r.stdout);
    o.push_str(",\"emitted_c\":");
    json::write_opt_str(&mut o, r.emitted_c.as_deref());
    o.push_str(",\"allocs_summary\":");
    json::write_opt_str(&mut o, r.allocs_summary.as_deref());
    o.push_str(",\"audit_summary\":");
    json::write_opt_str(&mut o, r.audit_summary.as_deref());
    o.push_str(&format!(",\"timed_out\":{},", r.timed_out));
    o.push_str(&format!("\"steps\":{},", r.steps));
    o.push_str("\"error\":");
    json::write_opt_str(&mut o, r.error.as_deref());
    o.push('}');
    o
}

// ---------------------------------------------------------------------------------------------- the presets

/// One program of `presets.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub source: String,
    pub seed: Option<u64>,
    pub emit: Vec<String>,
    pub expect_ok: bool,
    pub expect_error_code: Option<String>,
    pub expect_timeout: bool,
}

impl Preset {
    /// The request that runs the preset.
    pub fn request(&self) -> PlaygroundRequest {
        PlaygroundRequest { source: self.source.clone(), seed: self.seed, max_steps: MAX_STEPS, emit: self.emit.clone() }
    }
}

/// The text of `presets.json`, which the site build reads as data.
pub fn presets_json() -> &'static str {
    include_str!("presets.json")
}

/// The presets of `presets.json`; empty when the file does not parse (the site build reads the file itself).
pub fn presets() -> Vec<Preset> {
    let Ok(doc) = json::parse(presets_json()) else {
        return Vec::new();
    };
    let Some(items) = doc.get("presets").and_then(json::Json::as_arr) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|p| {
            let text = |k: &str| p.get(k).and_then(json::Json::as_str).unwrap_or("").to_string();
            let strings = |k: &str| {
                p.get(k)
                    .and_then(json::Json::as_arr)
                    .map(|a| a.iter().filter_map(json::Json::as_str).map(str::to_string).collect())
                    .unwrap_or_default()
            };
            let expect = p.get("expect");
            Some(Preset {
                id: text("id"),
                title: text("title"),
                summary: text("summary"),
                tags: strings("tags"),
                source: text("source"),
                seed: p.get("seed").and_then(json::Json::as_i64).filter(|n| *n >= 0).map(|n| n as u64),
                emit: strings("emit"),
                expect_ok: expect.and_then(|e| e.get("ok")).is_some_and(|v| matches!(v, json::Json::Bool(true))),
                expect_error_code: expect.and_then(|e| e.get("error_code")).and_then(json::Json::as_str).map(str::to_string),
                expect_timeout: expect.and_then(|e| e.get("timeout")).is_some_and(|v| matches!(v, json::Json::Bool(true))),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------- the wasm ABI
// The page writes a UTF-8 JSON request into the module's memory, calls `caiman_playground_run`, reads
// `caiman_playground_result_len` bytes at the returned pointer, and frees the buffer with
// `caiman_playground_free(ptr, len)`.

static RESULT_LEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Compiles and runs the request at `ptr[..len]` and answers the pointer of a UTF-8 JSON response buffer; its
/// length is [`caiman_playground_result_len`]. A null pointer, an empty frame and a frame that is not UTF-8 are
/// answered, never trusted.
///
/// The pointer is the `u32` of the contract on `wasm32-unknown-unknown`, where `usize` is 32 bits and both are the
/// `i32` export type of the module; on a 64-bit host the same `usize` keeps the pointer whole, so the ABI can be
/// tested there too.
#[no_mangle]
pub extern "C" fn caiman_playground_run(ptr: *const u8, len: usize) -> usize {
    let frame: &str = if ptr.is_null() || len == 0 {
        ""
    } else {
        // SAFETY: the caller owns `len` readable bytes at `ptr` (the page's own memory); they are copied into a
        // `String` before anything else touches them, and a frame that is not UTF-8 becomes the empty request.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        std::str::from_utf8(bytes).unwrap_or("")
    };
    let response = run_json(frame);
    let bytes = response.into_bytes().into_boxed_slice();
    RESULT_LEN.store(bytes.len() as u32, std::sync::atomic::Ordering::SeqCst);
    Box::into_raw(bytes) as *mut u8 as usize
}

/// The length in bytes of the buffer [`caiman_playground_run`] answered.
#[no_mangle]
pub extern "C" fn caiman_playground_result_len() -> u32 {
    RESULT_LEN.load(std::sync::atomic::Ordering::SeqCst)
}

/// Allocates `len` writable bytes for the caller to place a UTF-8 JSON request frame into before calling
/// [`caiman_playground_run`], to be freed afterwards with [`caiman_playground_free`]. Returns null when `len == 0`.
#[no_mangle]
pub extern "C" fn caiman_playground_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let buf = vec![0u8; len].into_boxed_slice();
    Box::into_raw(buf) as *mut u8
}

/// Frees a buffer [`caiman_playground_alloc`] or [`caiman_playground_run`] answered. A null pointer or a zero length frees nothing.
#[no_mangle]
pub extern "C" fn caiman_playground_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    // SAFETY: `ptr` and `len` are what `caiman_playground_alloc` or `caiman_playground_run` answered: a boxed slice of
    // exactly `len` bytes, so its capacity is `len` too. The buffer is freed once, here.
    unsafe {
        drop(Vec::from_raw_parts(ptr, len, len));
    }
}
