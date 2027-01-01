//! Command line of the size and complexity guards (lane 047): `--lint-report` and `--lint-baseline`.

use crate::lint_size::{self, Baseline, FileMetrics, Violation};
use crate::pkg::{self, Limits, World};
use std::process::ExitCode;

fn load_all(paths: &[&String]) -> Result<Vec<(World, Limits)>, String> {
    paths.iter().map(|p| pkg::load(p)).collect()
}

/// Metrics and violations over several entry files; a file reached from two entries is counted once.
fn collect(worlds: &[(World, Limits)], all: bool) -> (Vec<FileMetrics>, Vec<Violation>) {
    let mut files: Vec<FileMetrics> = Vec::new();
    let mut vs: Vec<Violation> = Vec::new();
    for (w, l) in worlds {
        let fs: Vec<FileMetrics> = pkg::measure_world(w, all).into_iter().filter(|f| !files.iter().any(|g| g.path == f.path)).collect();
        vs.extend(lint_size::violations(&fs, &|p| pkg::size_limits_of(w, l, p).for_report()));
        files.extend(fs);
    }
    (files, vs)
}

/// `caiman-proto --lint-report [--all] [--dist] [--list] <file.cm>...`: counts per package, the top offenders, the
/// exceptions; `--all` also measures the default package (calibration), `--dist` prints the distribution.
pub fn report_cli(args: &[String]) -> ExitCode {
    let all = args.iter().any(|a| a == "--all");
    let dist = args.iter().any(|a| a == "--dist");
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if paths.is_empty() {
        eprintln!("usage: caiman-proto --lint-report [--all] [--dist] <file.cm>...");
        return ExitCode::from(2);
    }
    match load_all(&paths) {
        Ok(worlds) => {
            let (files, mut vs) = collect(&worlds, all);
            let base = worlds.first().and_then(|w| w.1.baseline.clone());
            let limits_of = |p: &str| worlds.first().map(|(w, l)| pkg::size_limits_of(w, l, p)).unwrap_or_default().for_report();
            let _ = lint_size::diagnostics(&files, &mut vs, base.as_ref(), &limits_of);
            print!("{}", lint_size::report(&files, &vs, base.as_ref()));
            if args.iter().any(|a| a == "--list") {
                for v in vs.iter().filter(|v| v.reason.is_none() && !v.baselined) {
                    println!("{} {} {}={} (limit {}) {}:{}", v.rule.name(), v.pkg, v.item, v.value, v.limit, v.path, v.line);
                }
            }
            if args.iter().any(|a| a == "--style") {
                for p in &paths {
                    match crate::lint_style::check_file(std::path::Path::new(p)) {
                        Ok(svs) => {
                            for v in svs {
                                println!("style:{} {}:{} {}", v.rule, v.path, v.line, v.message);
                            }
                        }
                        Err(e) => eprintln!("warning: {}", e),
                    }
                }
            }
            if dist {
                print!("{}", lint_size::distribution(&files));
            }
            let mut deny_exit = false;
            for (idx, (w, _)) in worlds.iter().enumerate() {
                if !w.files.iter().any(|f| f.text.contains("ctx_background") || f.text.contains("ctx_detach") || f.text.contains("Context")) {
                    continue;
                }
                if let Ok(mut loaded) = crate::loader::load_program(paths[idx]) {
                    if crate::patlower::run(&mut loaded.prog).is_ok() {
                        crate::types::resolve_param_variants(&mut loaded.prog);
                        if crate::types::normalise_modes(&mut loaded.prog).is_ok()
                            && crate::mono::lower_registries(&mut loaded.prog).is_ok()
                        {
                            crate::mono::insert_coercions(&mut loaded.prog);
                            let report = crate::checker::check(&loaded.prog);
                            if report.errors.is_empty() {
                                let (_, _, _, facts) = crate::types::check_infer_facts(&loaded.prog, &report.inferred);
                                let mut p_errs = pkg::typed_checks(&loaded.typed, &facts);
                                let warns = pkg::take_w1613_warnings();
                                p_errs.retain(|e| e.contains("[W1613]"));
                                for wline in &warns {
                                    eprintln!("{}", wline);
                                }
                                for eline in &p_errs {
                                    eprintln!("{}", eline);
                                    deny_exit = true;
                                }
                            }
                        }
                    }
                }
            }
            if deny_exit {
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            // authored text: never starts with error[ (B-1072): load_world message (manifest, file, import)
            eprintln!("error: {}", e);
            ExitCode::from(2)
        }
    }
}

/// `caiman-proto --lint-baseline init|update [--force] <file.cm>`: writes the committed baseline. `init` records
/// the current violations (refuses to overwrite without `--force`); `update` only shrinks it and refuses when a
/// violation is new or larger than recorded.
pub(crate) fn run_baseline(args: &[String]) -> Result<String, String> {
    let force = args.iter().any(|a| a == "--force");
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let (Some(mode), Some(path)) = (pos.first(), pos.get(1)) else {
        return Err("usage: caiman-proto --lint-baseline init|update [--force] <file.cm>".to_string());
    };
    let (world, limits) = pkg::load(path)?;
    if !matches!(mode.as_str(), "init" | "update") {
        return Err("mode must be `init` or `update`".to_string());
    }
    if world.files.first().is_none_or(|f| f.dir.is_none() || !world.manifests.iter().any(|m| m.name == f.pkg)) {
        return Err(format!("`{}` has no `caiman.toml` manifest; `--lint-baseline` applies only to packages with a manifest", path));
    }
    let files = pkg::measure_world(&world, false);
    let vs = lint_size::violations(&files, &|p| pkg::size_limits_of(&world, &limits, p));
    let canon = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let (dir, old) = match &limits.baseline {
        Some(b) => (b.dir.clone(), Some(b.clone())),
        None => (pkg::lint_dir(&canon).unwrap_or_else(|| canon.parent().map(|p| p.display().to_string()).unwrap_or_default()), None),
    };
    let target = std::path::Path::new(&dir).join(lint_size::BASELINE_FILE).display().to_string();
    let next: Baseline = match (mode.as_str(), old) {
        ("init", Some(_)) if !force => return Err(format!("{} exists; `update` shrinks it, `init --force` rewrites it", target)),
        ("init", _) => lint_size::initial_baseline(&dir, &vs),
        ("update", Some(old)) => lint_size::shrink_baseline(&old, &vs, &|k| lint_size::entry_rule_off(&old, k, &files, &|p| pkg::size_limits_of(&world, &limits, p)))
            .map_err(|g| format!("the baseline can only shrink, but:\n  {}\nfix these or regenerate deliberately with `init --force`", g.join("\n  ")))?,
        ("update", None) => return Err("no baseline to update; run `init` first".to_string()),
        _ => unreachable!(),
    };
    std::fs::write(&target, next.render()).map_err(|e| format!("cannot write {}: {}", target, e))?;
    Ok(format!("wrote {} ({} entries)", target, next.entries.len()))
}

pub fn baseline_cli(args: &[String]) -> ExitCode {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if pos.len() < 2 {
        eprintln!("usage: caiman-proto --lint-baseline init|update [--force] <file.cm>");
        return ExitCode::from(2);
    }
    match run_baseline(args) {
        Ok(m) => {
            println!("{}", m);
            ExitCode::SUCCESS
        }
        Err(e) => {
            // authored text: never starts with error[ (B-1072): load_world, baseline file or mode message
            eprintln!("error: {}", e);
            ExitCode::from(1)
        }
    }
}
