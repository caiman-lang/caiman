//! Lane 027: flow-sensitive E0118 (a `let` borrow blocks only until its last use) and the move state.
//!
//! Every `tests/programs/flow027_e*` program is valid and was rejected by the lexical E0118 rule; with
//! `CAIMAN_LEXICAL_E0118=1` the checker keeps the lexical rule, which gives the "before" count. The `flow027_m*`
//! programs are move/re-initialization programs that were already accepted: they guard the join and loop logic.
//! The interpreter-versus-C comparison of the same programs is `diff_c.rs`, which runs all of `tests/programs`.

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn programs(prefix: &str) -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
        .collect();
    v.sort();
    v
}

fn run(p: &PathBuf, lexical: bool) -> (bool, String) {
    let mut c = Command::new(BIN);
    c.env("CAIMAN_TRACE", "on");
    c.arg(p);
    if lexical {
        c.env("CAIMAN_LEXICAL_E0118", "1");
    }
    let o = c.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    (o.status.success(), text)
}

#[test]
fn the_borrow_corpus_is_rejected_lexically_and_accepted_by_last_use() {
    let all = programs("flow027_e");
    assert!(all.len() >= 25, "the corpus has {} programs", all.len());
    let (mut before, mut after) = (0, 0);
    for p in &all {
        let (ok_old, out_old) = run(p, true);
        if !ok_old && out_old.contains("error[E0118]") {
            before += 1;
        }
        let (ok_new, out_new) = run(p, false);
        assert!(ok_new, "{} must be accepted and run:\n{}", p.display(), out_new);
        after += 1;
    }
    eprintln!("false rejections of E0118: before {} of {}, after {} of {}", before, all.len(), all.len() - after, all.len());
    assert_eq!(before, all.len(), "every corpus program is a lexical false rejection");
}

#[test]
fn the_move_programs_run() {
    let all = programs("flow027_m");
    assert!(all.len() >= 8);
    for p in &all {
        for lexical in [true, false] {
            let (ok, out) = run(p, lexical);
            assert!(ok, "{} must be accepted and run:\n{}", p.display(), out);
        }
    }
}
