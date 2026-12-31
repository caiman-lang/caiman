//! Lane 354 (B-801): a call that the AST engine lowers to a tail call (R-TCE-1) replaces its frame under `--run-mir` too,
//! and pays the operations it skips as `Frame::owed` does. A 10,000,000-deep self chain and a chain of plain and tail calls
//! run under a 3 GiB address-space limit; at the small default depth the three engines agree on stdout, stderr, status and
//! the `ops:` line. The programs are in tests/mir_tail_801/; the depth is their first argument (DECISIONS 117.54).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_tail_801").join(name)
}

fn prlimit_available() -> bool {
    Command::new("prlimit").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Runs `file` with the AST engine ("ast"), `--run-mir` ("mir") or `--run-mir` with CAIMAN_MIR_OPT=1 ("mir-opt"). `capped`
/// puts a 3 GiB address-space limit on it; `env` are extra variables; `arg` is the depth, if any.
fn run(file: &PathBuf, engine: &str, capped: bool, env: &[(&str, &str)], arg: Option<&str>) -> Output {
    // Where prlimit is absent (macOS) the same probe runs without the cap.
    let mut c = if capped && prlimit_available() {
        let mut c = Command::new("prlimit");
        c.arg("--as=3221225472").arg(BIN);
        c
    } else {
        Command::new(BIN)
    };
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_STACK_MB").env_remove("CAIMAN_OPS").env_remove("CAIMAN_TRACE");
    match engine {
        "ast" => {}
        "mir" => {
            c.arg("--run-mir");
        }
        "mir-opt" => {
            c.arg("--run-mir").env("CAIMAN_MIR_OPT", "1");
        }
        other => panic!("engine {}", other),
    }
    c.arg(file);
    if let Some(a) = arg {
        c.arg(a);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// The AST engine prints `expected`; each of `engines` prints the same bytes, status 0, under the 3 GiB cap.
fn deep(name: &str, depth: &str, env: &[(&str, &str)], expected: &str, engines: &[&str]) {
    let file = program(name);
    for engine in engines {
        let r = run(&file, engine, true, env, Some(depth));
        let err = text(&r.stderr);
        assert!(r.status.success(), "{} {} [{}]: status {:?}, stderr: {}", name, depth, engine, r.status.code(), err);
        assert_eq!(text(&r.stdout), expected, "{} {} [{}]", name, depth, engine);
    }
}

#[test]
fn a_ten_million_deep_self_tail_chain_runs_under_the_cap_in_every_engine() {
    deep("self_chain.cm", "10000000", &[], "10000000\n", &["ast", "mir", "mir-opt"]);
}

#[test]
fn a_chain_of_plain_and_tail_calls_runs_under_the_cap_in_every_engine() {
    // Base: `--run-mir` holds about two frames per counted level; it finished 889,063 levels under the cap and ended by
    // an allocation failure at 893,750 (CAIMAN_STACK_MB=1024 lifts the depth rule above both, host linux, 2026-10-31).
    deep("mixed_chain.cm", "1000000", &[("CAIMAN_STACK_MB", "1024")], "1000000\n", &["ast", "mir", "mir-opt"]);
}

/// At the default depth the three engines agree on stdout, stderr (the trace and the `ops:` line included) and status.
fn same_at_the_default(name: &str, expected: &str) {
    let file = program(name);
    let plain = run(&file, "ast", false, &[], None);
    assert!(plain.status.success(), "{} [ast]: stderr: {}", name, text(&plain.stderr));
    assert_eq!(text(&plain.stdout), expected, "{} [ast]", name);
    // CAIMAN_TRACE=on writes the schedule to stdout, CAIMAN_OPS=1 the `ops:` line to stderr.
    let env = [("CAIMAN_OPS", "1"), ("CAIMAN_TRACE", "on")];
    let base = run(&file, "ast", false, &env, None);
    assert!(base.status.success(), "{} [ast, traced]: stderr: {}", name, text(&base.stderr));
    assert!(text(&base.stderr).contains("ops:"), "{}: no `ops:` line in {:?}", name, text(&base.stderr));
    for engine in ["mir", "mir-opt"] {
        let r = run(&file, engine, false, &env, None);
        assert_eq!(text(&r.stdout), text(&base.stdout), "{} [{}] stdout", name, engine);
        assert_eq!(text(&r.stderr), text(&base.stderr), "{} [{}] stderr", name, engine);
        assert_eq!(r.status.code(), base.status.code(), "{} [{}] status", name, engine);
    }
}

#[test]
fn the_small_default_has_equal_output_and_ops_in_the_three_engines() {
    same_at_the_default("self_chain.cm", "1000\n");
    same_at_the_default("mixed_chain.cm", "1000\n");
}

#[test]
fn the_ops_line_is_equal_for_a_deeper_chain_too() {
    // The skipped operations are paid when the replaced frame returns: the count does not depend on the depth.
    let env = [("CAIMAN_OPS", "1"), ("CAIMAN_STACK_MB", "64")];
    for name in ["self_chain.cm", "mixed_chain.cm"] {
        let file = program(name);
        let base = run(&file, "ast", false, &env, Some("20000"));
        assert!(base.status.success(), "{} [ast]: stderr: {}", name, text(&base.stderr));
        for engine in ["mir", "mir-opt"] {
            let r = run(&file, engine, false, &env, Some("20000"));
            assert_eq!(text(&r.stdout), text(&base.stdout), "{} [{}] stdout", name, engine);
            assert_eq!(text(&r.stderr), text(&base.stderr), "{} [{}] stderr", name, engine);
        }
    }
}

/// Calls that look like tail calls but that R-TCE-1 does not lower to a jump (a `var` argument, a `with` block) or that sit
/// where it does not look (a `try` block, an `arena` block): the frame stays, and the result is the AST engine's.
#[test]
fn calls_that_keep_their_frame_print_the_same_in_every_engine() {
    for (name, expected) in [("fallback_try.cm", "0\n"), ("fallback_with.cm", "0\n"), ("fallback_arena.cm", "8\n"), ("fallback_var_arg.cm", "101\n")] {
        same_at_the_default(name, expected);
    }
}
