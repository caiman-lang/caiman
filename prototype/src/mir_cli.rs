//! Command line of the MIR layer (lane 017): `--emit-mir`, `--run-mir` and `--mir-stats`. Kept out of `main.rs`, which
//! only dispatches here.

use std::process::ExitCode;
use std::time::Instant;

/// Front end plus the inferred effect sets, which the HIR facts record, and the source lines of the program.
fn load(path: &str) -> Result<(crate::parser::Program, std::collections::BTreeMap<String, Vec<String>>, usize, Vec<String>), ExitCode> {
    let loaded = match crate::loader::load_program(path) {
        Ok(l) => l,
        Err(e) => return Err(crate::load_error_exit(e, path)),
    };
    crate::set_w1612_pkgs(&loaded);
    // The source lines of the program are those of its files, minus the directive lines (lane 158): the count the
    // joined text had before the loader, where the directives were expanded away.
    let src_lines: usize = loaded.world.files.iter().map(|f| f.text.lines().count().saturating_sub(f.imports.len())).sum();
    match crate::front_end_loaded(loaded.prog, &loaded.typed) {
        Ok((prog, notes)) => {
            crate::diag::flush_warnings(path);
            let inferred = crate::checker::check(&prog).inferred;
            Ok((prog, inferred, src_lines, notes))
        }
        Err(diags) => {
            crate::diag::emit(&diags, path);
            Err(ExitCode::from(1))
        }
    }
}

/// `CAIMAN_MIR_OPT`: unset or `0` is off, `1` runs the MIR passes (copy propagation, dead blocks, check elimination); any
/// other value is an error (DECISIONS 106.139).
fn opt_level() -> Result<u8, ExitCode> {
    match std::env::var("CAIMAN_MIR_OPT") {
        Err(std::env::VarError::NotPresent) => Ok(0),
        Ok(v) if v == "0" => Ok(0),
        Ok(v) if v == "1" => Ok(1),
        Ok(v) => {
            eprintln!("error: CAIMAN_MIR_OPT must be 0 or 1, got `{}`", v);
            Err(ExitCode::from(2))
        }
        Err(_) => {
            eprintln!("error: CAIMAN_MIR_OPT must be 0 or 1");
            Err(ExitCode::from(2))
        }
    }
}

fn lowered(path: &str) -> Result<(crate::parser::Program, crate::mir::MirProgram, Vec<String>), ExitCode> {
    let (prog, inferred, _src_lines, notes) = load(path)?;
    let mir = lower_verified(&prog, &inferred)?;
    Ok((prog, mir, notes))
}

/// Lane 352 (`--from-mir`): the verified MIR of a program the front end already accepted, at `CAIMAN_MIR_OPT`.
pub fn lower_checked(prog: &crate::parser::Program) -> Result<crate::mir::MirProgram, ExitCode> {
    let inferred = crate::checker::check(prog).inferred;
    lower_verified(prog, &inferred)
}

fn lower_verified(prog: &crate::parser::Program, inferred: &std::collections::BTreeMap<String, Vec<String>>) -> Result<crate::mir::MirProgram, ExitCode> {
    let (mut mir, stats) = crate::mir_lower::lower(prog, inferred);
    if !stats.unsupported.is_empty() {
        for u in &stats.unsupported {
            eprintln!("error: mir: unsupported: {}", u);
        }
        return Err(ExitCode::from(2));
    }
    // Lane 517 (DECISIONS 117.517 D2): the lowered MIR is verified at every level (as `--mir-stats` does), so the verdict does not
    // depend on `CAIMAN_MIR_OPT`; at level 1 the optimised MIR is verified again, so a pass that breaks what the verifier proved is a
    // visible exit 3. The first list that has an error is printed.
    let level = opt_level()?;
    verified(&mir)?;
    if level > 0 {
        crate::mir_opt::optimize(&mut mir);
        verified(&mir)?;
    }
    Ok(mir)
}

/// The verifier's errors, one `mir verify:` line each, as exit 3.
fn verified(mir: &crate::mir::MirProgram) -> Result<(), ExitCode> {
    let errs = crate::mir_verify::verify(mir);
    if errs.is_empty() {
        return Ok(());
    }
    for e in errs {
        eprintln!("mir verify: {}", e);
    }
    Err(ExitCode::from(3))
}

pub fn emit_mir(args: &[String]) -> ExitCode {
    let mut path = None;
    let mut out = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-o" {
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
            eprintln!("usage: caiman-proto --emit-mir <file.cm> [-o out.mir]");
            return ExitCode::from(2);
        }
    };
    let (_prog, mir, _notes) = match lowered(&path) {
        Ok(x) => x,
        Err(c) => return c,
    };
    let text = crate::mir_dump::dump(&mir);
    match out {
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
    }
}

/// `--run-mir <file.cm> [--seed N ...] [args...]`: the same output and exit status as running the file, executed from
/// the MIR.
pub fn run_mir(args: &[String]) -> ExitCode {
    // `--timeout-ms N` before the file (lane 186, B-753): the run stops at the interpreter's cooperative check once
    // N milliseconds have passed, with an error that names the timeout.
    let mut deadline = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--timeout-ms" && !args[..i].iter().any(|a| a.ends_with(".cm")) {
            match args.get(i + 1).and_then(|v| v.parse::<u64>().ok()) {
                Some(ms) => deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(ms)),
                None => {
                    eprintln!("error: --timeout-ms needs a number of milliseconds");
                    return ExitCode::from(2);
                }
            }
            i += 2;
            continue;
        }
        rest.push(args[i].clone());
        i += 1;
    }
    let mut full = vec!["caiman-proto".to_string()];
    full.extend(rest);
    let cli = match crate::parse_cli(&full) {
        Ok(c) => c,
        Err(e) => {
            // authored text: never starts with error[ (B-1072): option message of parse_cli
            eprintln!("error: {}", e);
            return ExitCode::from(2);
        }
    };
    let (prog, mir, notes) = match lowered(&cli.path) {
        Ok(x) => x,
        Err(c) => return c,
    };
    let mode = crate::TraceMode::from_env();
    if mode == crate::TraceMode::On {
        // The interpreter path shows the display names (`io.put`, not the internal `io$put`; B-1259).
        for n in notes {
            eprintln!("{}", crate::loader::show_lines(&n));
        }
    }
    let out = crate::interp::run_mir_until(&prog, &mir, cli.sim, cli.prog_args.clone(), deadline);
    if cli.sim.is_some() {
        // B-1271: the seeded simulator shows the whole trace, and an `eprint` entry goes to stderr as the bare text, as in main.rs.
        for line in &out.trace {
            match line.strip_prefix(crate::interp::EPRINT_MARK) {
                Some(text) => eprintln!("{}", text),
                None => println!("{}", line),
            }
        }
    } else {
        crate::print_trace(&out.trace, mode);
    }
    if std::env::var_os("CAIMAN_OPS").is_some() {
        eprintln!("ops: {}", out.ops);
    }
    if cli.sim.is_some() {
        println!("trace-hash: {:016x}", crate::trace_hash(&out.trace));
    }
    crate::report_todo(&out);
    // Lane 284: a riverflow other than main that failed did not stop the run; its error is still reported.
    for e in &out.failures {
        // authored text: never starts with error[ (B-1072): run-time stop of a riverflow other than main ("runtime error in ..")
        crate::diag::emit_phase(&[format!("error: {}", e)], &cli.path, "run");
    }
    match (out.error, out.exit_status) {
        (Some(e), _) => {
            // authored text: never starts with error[ (B-1072): run-time stop of main ("runtime error in .." or "deadlock: .." or "no `main` function")
            crate::diag::emit_phase(&[format!("error: {}", e)], &cli.path, "run");
            ExitCode::from(1)
        }
        (None, Some(code)) => ExitCode::from(code as u8),
        (None, None) => ExitCode::SUCCESS,
    }
}

/// `--mir-stats <file.cm>`: one line of sizes and timings. Lowering and verification are timed on their own, and
/// `emit_c_ns` is the C backend on the same program, so the two can be compared.
pub fn mir_stats(path: &str) -> ExitCode {
    let (prog, inferred, src_lines, _notes) = match load(path) {
        Ok(x) => x,
        Err(c) => return c,
    };
    // CAIMAN_MIR_REPS=N lowers N times and keeps the fastest (for profiling and for a quiet reading on a loaded host).
    let reps: usize = std::env::var("CAIMAN_MIR_REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    let mut best: Option<(u128, crate::mir::MirProgram, crate::mir_lower::LowerStats)> = None;
    for _ in 0..reps {
        let t = Instant::now();
        let (m, st) = crate::mir_lower::lower(&prog, &inferred);
        let ns = t.elapsed().as_nanos();
        if best.as_ref().map_or(true, |b| ns < b.0) {
            best = Some((ns, m, st));
        }
    }
    let (lower_ns, mir, stats) = best.expect("at least one repetition");
    // Lane 139: the checks the lowering emitted, and those the range pass deletes at CAIMAN_MIR_OPT=1.
    let level = match opt_level() {
        Ok(l) => l,
        Err(c) => return c,
    };
    let (checks_bounds, checks_overflow) = crate::mir_opt::count_checks(&mir);
    let removed = if level > 0 { crate::mir_opt::optimize(&mut mir.clone()) } else { Default::default() };
    let t = Instant::now();
    let errs = crate::mir_verify::verify(&mir);
    let verify_ns = t.elapsed().as_nanos();
    let mut emit_c_ns = u128::MAX;
    let mut c = None;
    for _ in 0..reps.min(5) {
        let t = Instant::now();
        let r = std::hint::black_box(crate::cgen::emit(&prog));
        emit_c_ns = emit_c_ns.min(t.elapsed().as_nanos());
        c = Some(r);
    }
    let c = c.expect("at least one emit");
    // Lane 352: the MIR emitter on the same program (`cgen_mir::emit`, the `--from-mir` phase alone); 0 when it refuses a form of the program.
    let mut emit_c_mir_ns = u128::MAX;
    let mut mir_c_ok = false;
    for _ in 0..reps.min(5) {
        let t = Instant::now();
        let r = std::hint::black_box(crate::cgen::cgen_mir::emit(&prog, &mir));
        emit_c_mir_ns = emit_c_mir_ns.min(t.elapsed().as_nanos());
        mir_c_ok = r.is_ok();
    }
    let emit_c_mir_ns = if mir_c_ok { emit_c_mir_ns } else { 0 };
    let (fns, blocks, stmts) = mir.counts();
    let o = opportunities(&mir);
    let text = crate::mir_dump::dump(&mir);
    let (typed, untyped) = mir.fns.iter().fold((0, 0), |a, f| (a.0 + f.facts.typed, a.1 + f.facts.untyped));
    if std::env::var("CAIMAN_UNTYPED").is_ok() {
        // Lane 026: the untyped expressions by cause, one `untyped_by <label> <count>` line each, largest first.
        let mut by: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for f in &mir.fns {
            for (k, v) in &f.facts.untyped_by {
                *by.entry(k.clone()).or_insert(0) += v;
            }
        }
        let mut v: Vec<_> = by.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (k, n) in v {
            println!("untyped_by {} {}", k, n);
        }
    }
    println!(
        "lower_ns={} setup_ns={} body_ns={} verify_ns={} emit_c_ns={} fns={} blocks={} stmts={} mir_lines={} src_lines={} verify_errors={} typed={} untyped={} c_ok={} inline_cands={} int_ops={} int_ops_const={} byte_index={} small_allocs={} checks_bounds={} checks_overflow={} removed_bounds={} removed_overflow={} emit_c_mir_ns={}",
        lower_ns,
        stats.setup_ns,
        stats.body_ns,
        verify_ns,
        emit_c_ns,
        fns,
        blocks,
        stmts,
        text.lines().count(),
        src_lines,
        errs.len(),
        typed,
        untyped,
        c.is_ok(),
        o.inline_candidates,
        o.int_ops,
        o.int_ops_const,
        o.byte_index,
        o.small_allocs,
        checks_bounds,
        checks_overflow,
        removed.bounds_removed,
        removed.overflow_removed,
        emit_c_mir_ns
    );
    ExitCode::SUCCESS
}

/// What the first three optimizations of docs/plans/SQUEEZE_COMPILER.md section 3 would find in a program, counted from the MIR and its
/// facts (before any escape or range analysis, so these are upper bounds on the sites, not predictions of gain).
#[derive(Debug, Default, Clone, Copy)]
pub struct Opportunities {
    /// Rank 3, the inliner: functions with an empty effect row, no suspend point, at most 24 MIR instructions and no
    /// call to themselves.
    pub inline_candidates: usize,
    /// Rank 5, check elimination: integer operations (each carries an overflow check), those with a literal operand, and
    /// byte accesses indexed by a variable a `while` bounds (each carries a bounds check).
    pub int_ops: usize,
    pub int_ops_const: usize,
    pub byte_index: usize,
    /// Rank 4, allocation elimination: `bytes_new(n)` with a literal `n` of at most 64 bound to a `unique` local.
    pub small_allocs: usize,
}

pub fn opportunities(p: &crate::mir::MirProgram) -> Opportunities {
    use crate::mir::{Operand, Rvalue, StmtKind, Terminator};
    use crate::mir_hir::RangeFact;
    let mut o = Opportunities::default();
    for (fi, f) in p.fns.iter().enumerate() {
        let size: usize = f.blocks.iter().map(|b| b.stmts.len() + 1).sum();
        let suspends = f.blocks.iter().any(|b| matches!(b.term, Terminator::Suspend { .. }));
        if f.facts.effects.is_empty() && !f.facts.may_suspend && !suspends && size <= 24 && !f.facts.callees.contains(&(fi as u32)) {
            o.inline_candidates += 1;
        }
        for r in &f.facts.ranges {
            match r {
                RangeFact::IntOp { lhs, rhs, .. } => {
                    o.int_ops += 1;
                    if lhs.is_some() || rhs.is_some() {
                        o.int_ops_const += 1;
                    }
                }
                RangeFact::ByteIndex { .. } => o.byte_index += 1,
                RangeFact::LoopBound { .. } => {}
            }
        }
        for b in &f.blocks {
            for s in &b.stmts {
                if let StmtKind::Assign(d, Rvalue::Builtin { name, args, .. }) = &s.kind {
                    if name == "bytes_new" && f.locals[*d].class.owned() {
                        if let Some(Operand::Const(crate::mir::Const::Int(n))) = args.first() {
                            if (0..=64).contains(n) {
                                o.small_allocs += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    o
}
