//! The runner's side of `each` rows (lane 131, DECISIONS 116.131): after the concrete rows ran, each written `each` row
//! is reported once (coverage, guard skips, failures), its first failing row is shrunk in each engine on its own, the
//! shrunk row is printed with the seed and a replay line, and `--promote` writes it into the file under the `each` row.
//! A child module of testrun.rs: it uses the runner's own unit runs and judge.

use super::*;
use crate::each::{self, Group, Val};

/// What the report of the `each` rows changes in the run's output.
#[derive(Default)]
pub(super) struct EachReport {
    /// Failing concrete rows not shown on their own (the first failing row of the group carries the group's report).
    pub suppress: BTreeSet<String>,
    /// Text shown after the failure of a group's first failing row: the shrunk row, the seed, the replay line.
    pub extra: BTreeMap<String, String>,
    /// Units whose group shrank to different rows in the two engines: an engine diff.
    pub diff: BTreeSet<String>,
    /// One `EACH` line per written row: what ran and what failed.
    pub lines: String,
    /// `--promote`: (file, line of the `each` row, concrete row text).
    pub promote: Vec<(PathBuf, usize, String)>,
}

/// The `each` row's text as written: `each n in 0..1000 where is_even => true`.
pub(super) fn template_text(t: &parser::ExRow) -> String {
    let cells: Vec<String> = t
        .cells
        .iter()
        .enumerate()
        .map(|(i, c)| match t.each.iter().find(|(p, _)| *p == i) {
            Some((_, e)) => {
                let set = match &e.set {
                    parser::EachSet::Range(lo, hi) => format!("{}..{}", lo, hi),
                    parser::EachSet::List(v) => format!("[{}]", v.iter().map(testlower::expr_text).collect::<Vec<_>>().join(", ")),
                };
                format!("each {} in {}{}", e.var, set, e.guard.as_ref().map_or(String::new(), |g| format!(" where {}", g)))
            }
            None => testlower::expr_text(c),
        })
        .collect();
    let mut row = t.clone();
    row.cells = vec![];
    row.each.clear();
    let want = testlower::row_text(&row);
    let cells = if cells.len() == 1 { cells[0].clone() } else { format!("({})", cells.join(", ")) };
    match want.strip_prefix("() => ") {
        Some(w) => format!("{} => {}", cells, w),
        None => cells,
    }
}

fn row_info(file: &str, line: usize, d: &parser::ExamplesDef, row: &parser::ExRow, at: (usize, usize)) -> UnitInfo {
    UnitInfo {
        kind: Kind::Examples,
        file: file.to_string(),
        line,
        group_line: line,
        end_line: line,
        name: testlower::row_text(row),
        subject: Some(d.func.clone()),
        at,
        reached: vec![d.func.clone()],
        want_panics: match &row.want {
            parser::Want::Panics(t) => Some(t.clone()),
            _ => None,
        },
        slot: None,
        expect: vec![],
        leaks_ok: false,
        engine_pref: None,
    }
}

/// Runs concrete rows of examples item `ei` in one engine (a shrink round): one program, one C binary.
fn run_rows(o: &Opts, prog: &Program, typed: &crate::pkg::TypedCtx, ei: usize, rows: &[parser::ExRow], c: bool, dir: &Path, link: &[String], map: &crate::allocs::LineMap, me: &Rc<str>) -> Result<Vec<Outcome>, String> {
    let d = &prog.examples[ei];
    let specs: Vec<UnitSpec> = rows.iter().enumerate().map(|(id, r)| UnitSpec { id, src: Source::Row(d, r) }).collect();
    let checked = testlower::build(prog, &specs).and_then(|p| crate::front_end_loaded(p, typed).map(|(p, _)| p).map_err(|d| d.join("\n")))?;
    let infos: Vec<UnitInfo> = rows.iter().enumerate().map(|(i, r)| row_info("", r.line, d, r, (ei, i))).collect();
    if !c {
        return Ok(infos.iter().enumerate().map(|(id, u)| remap(judge("interp", u, run_interp(&checked, id, o.seed, o.timeout_ms)), map, me)).collect());
    }
    let text = crate::cgen::emit_for_runner(&checked)?;
    let bin = compile_c(&text, dir, "shrink", o.sanitize, link)?;
    let ids: Vec<usize> = (0..rows.len()).collect();
    run_c_units_seeded(&bin, &ids, o.jobs, false, o.seed, o.timeout_ms, dir).into_iter().zip(&infos).map(|(r, u)| r.map(|raw| remap(judge("c", u, raw), map, me))).collect()
}

/// Shrinks a failing row of `g` in one engine: each cell in turn toward its low end, the other cells fixed. Returns the
/// shrunk values and the outcome of the shrunk row when a round found it (None: the starting row is the smallest).
#[allow(clippy::too_many_arguments)]
fn shrink(o: &Opts, prog: &Program, typed: &crate::pkg::TypedCtx, g: &Group, start: &[Val], c: bool, dir: &Path, link: &[String], map: &crate::allocs::LineMap, me: &Rc<str>) -> Result<(Vec<Val>, Option<Outcome>), String> {
    let mut cur = start.to_vec();
    let mut last = None;
    if g.exhaustive {
        // every value ran: the first failing row in value order is the smallest
        return Ok((cur, last));
    }
    for i in 0..g.cells.len() {
        let mut floor: Option<i64> = None;
        for _ in 0..40 {
            let cands = each::shrink_candidates(prog, g, i, &cur[i], floor)?;
            if cands.is_empty() {
                break;
            }
            let rows: Vec<parser::ExRow> = cands
                .iter()
                .map(|v| {
                    let mut vals = cur.clone();
                    vals[i] = v.clone();
                    each::concrete(&g.template, &g.cells, &vals)
                })
                .collect();
            let outs = run_rows(o, prog, typed, g.ex, &rows, c, dir, link, map, me)?;
            match outs.iter().position(|x| x.verdict == Verdict::Fail) {
                Some(k) => {
                    if let (true, Some(Val::Int(f))) = (k > 0, cands.get(k.wrapping_sub(1))) {
                        floor = Some(*f);
                    }
                    cur[i] = cands[k].clone();
                    last = Some(outs[k].clone());
                    if g.cells[i].list.is_some() {
                        break;
                    }
                }
                None => break,
            }
        }
    }
    Ok((cur, last))
}

/// The report of every `each` row of one file run.
#[allow(clippy::too_many_arguments)]
pub(super) fn report(o: &Opts, file: &Path, prog: &Program, typed: &crate::pkg::TypedCtx, groups: &[Group], units: &[(UnitInfo, Vec<Outcome>)], map: &crate::allocs::LineMap, me: &Rc<str>, dir: &Path, link: &[String], rep: &mut EachReport) {
    let orig = |l: usize| map.get(l.saturating_sub(1)).map_or(l, |(_, x)| *x);
    for (gi, g) in groups.iter().enumerate() {
        let mine: Vec<&(UnitInfo, Vec<Outcome>)> = units.iter().filter(|(u, _)| u.at.0 == g.ex && g.rows.contains(&u.at.1)).collect();
        let Some((first, _)) = mine.first() else { continue };
        let failing: Vec<&(UnitInfo, Vec<Outcome>)> = mine.iter().copied().filter(|(_, outs)| outs.iter().any(|x| !x.verdict.ok())).collect();
        let line = orig(g.template.line);
        let sel = format!("{}:{}", first.file, line);
        rep.lines.push_str(&format!(
            "EACH {}  {}  {}: {}; {} of {} rows failed\n",
            sel,
            first.subject.clone().unwrap_or_default(),
            template_text(&g.template),
            g.coverage,
            failing.len(),
            mine.len()
        ));
        let Some((rep_u, rep_outs)) = failing.first() else { continue };
        for (u, _) in failing.iter().skip(1) {
            rep.suppress.insert(u.key());
        }
        // each engine shrinks from its own first failing row
        let mut shrunk: Vec<(&'static str, Result<(Vec<Val>, Outcome), String>)> = Vec::new();
        for (k, eng) in rep_outs.iter().enumerate() {
            if eng.verdict == Verdict::Error {
                continue;
            }
            let start = mine.iter().find(|(_, outs)| outs.get(k).is_some_and(|x| x.verdict == Verdict::Fail));
            let Some((su, souts)) = start else { continue };
            let vals = &g.values[su.at.1 - g.rows.start];
            let edir = dir.join(format!("each{}_{}", gi, eng.engine));
            let r = shrink(o, prog, typed, g, vals, eng.engine == "c", &edir, link, map, me).map(|(v, out)| (v, out.unwrap_or_else(|| souts[k].clone())));
            shrunk.push((eng.engine, r));
        }
        let mut text = format!("    each: {} of {} rows failed ({})\n", failing.len(), mine.len(), g.coverage);
        let rows: Vec<(&str, String)> = shrunk.iter().filter_map(|(e, r)| r.as_ref().ok().map(|(v, _)| (*e, testlower::row_text(&each::concrete(&g.template, &g.cells, v))))).collect();
        for (e, r) in &shrunk {
            if let Err(m) = r {
                text.push_str(&format!("    shrinking in {} stopped: {}\n", e, m));
            }
        }
        let agree = rows.windows(2).all(|w| w[0].1 == w[1].1);
        let first_ok = shrunk.iter().find_map(|(_, r)| r.as_ref().ok());
        if let (Some((_, row)), Some((_, out))) = (rows.first(), first_ok) {
            if agree {
                text.push_str(&format!("    shrunk: {}   ({})\n", row, rows.iter().map(|(e, _)| *e).collect::<Vec<_>>().join(" and ")));
            } else {
                text.push_str(&format!("    the engines shrink to different rows: {}\n", rows.iter().map(|(e, r)| format!("{} `{}`", e, r)).collect::<Vec<_>>().join(", ")));
                rep.diff.insert(rep_u.key());
            }
            for f in &out.failures {
                for (l, v) in &f.values {
                    text.push_str(&format!("      {} = {}\n", escape_controls(l), escape_controls(v)));
                }
            }
            if let Some(r) = &out.reason {
                text.push_str(&format!("      {}\n", escape_controls(r)));
            }
            let seed = o.seed.unwrap_or(0);
            text.push_str(&format!("    seed: {}\n    replay: caiman test {} --seed {}\n", seed, sel, seed));
            if agree {
                text.push_str(&format!("    promote: caiman test {} --seed {} --promote   (adds `{};` under line {})\n", sel, seed, row, line));
                if o.promote {
                    rep.promote.push((file.to_path_buf(), line, row.clone()));
                }
            }
        }
        rep.extra.insert(rep_u.key(), text);
    }
}

/// `--promote`: each shrunk row goes on its own line under its `each` row, with the same indent; a row already in the
/// file is not added again. Returns the lines to print.
pub(super) fn promote(items: &[(PathBuf, usize, String)]) -> Result<String, String> {
    let mut by_file: BTreeMap<&PathBuf, Vec<(usize, &String)>> = BTreeMap::new();
    for (f, l, r) in items {
        by_file.entry(f).or_default().push((*l, r));
    }
    let mut out = String::new();
    for (f, mut rows) in by_file {
        let text = std::fs::read_to_string(f).map_err(|e| format!("cannot read {}: {}", f.display(), e))?;
        let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        for (l, r) in rows {
            let new = format!("{};", r);
            if lines.iter().any(|x| x.trim() == new) || l == 0 || l > lines.len() {
                out.push_str(&format!("promote: {} already holds `{}` (not added)\n", shown(f), new));
                continue;
            }
            let indent: String = lines[l - 1].chars().take_while(|c| c.is_whitespace()).collect();
            lines.insert(l, format!("{}{}", indent, new));
            out.push_str(&format!("promoted: {}:{}  {}\n", shown(f), l + 1, new));
        }
        let mut t = lines.join("\n");
        if text.ends_with('\n') {
            t.push('\n');
        }
        std::fs::write(f, t).map_err(|e| format!("cannot write {}: {}", f.display(), e))?;
    }
    Ok(out)
}

/// The interpreter prepares every function of its program on each run, so a file whose `each` rows made hundreds of
/// units would cost the square of its size: such a file runs each unit in its own program, the checked program without
/// the other units, with `main` keeping only that unit's dispatch arm (the same statements, so the same behaviour).
pub(super) struct Slim {
    base: Program,
    main: parser::FnDef,
}

fn unit_of(name: &str) -> Option<usize> {
    name.strip_prefix("__unit_")?.parse().ok()
}

impl Slim {
    pub(super) fn new(checked: &Program) -> Slim {
        let mut base = checked.clone();
        let main = base.fns.iter().find(|f| f.name == "main").cloned().expect("a unit program has a main");
        base.fns.retain(|f| f.name != "main" && unit_of(&f.name).is_none());
        Slim { base, main }
    }

    pub(super) fn unit(&self, checked: &Program, id: usize) -> Program {
        let calls_other = |st: &parser::Stmt| match st {
            parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::If { then, .. }, .. }) => then.stmts.iter().any(|s| {
                matches!(s, parser::Stmt::Expr(parser::Expr { kind: parser::ExprKind::Call { name, .. }, .. }) if unit_of(name).is_some_and(|k| k != id))
            }),
            _ => false,
        };
        let mut p = self.base.clone();
        let mut main = self.main.clone();
        main.body.stmts.retain(|s| !calls_other(s));
        p.fns.extend(checked.fns.iter().filter(|f| unit_of(&f.name) == Some(id)).cloned());
        p.fns.push(main);
        p
    }
}
