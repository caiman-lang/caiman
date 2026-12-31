# Contributing (: policy to be confirmed by the owner before the repository is public)

Status: current
Area: user-facing
Covers: broker/run_all.sh, prototype/src/rule_tests.rs, prototype/tests/programs, prototype/tests/diff_c.rs, tools/publish_audit.sh, tools/gate.sh, bench/primitives/predictions.json, LICENSE

Caiman is a prototype and a working name. Expect breaking changes everywhere; there is no stability promise.

## Before you start
- Set up the machine with `docs/SETUP.md` (tools and versions).
- Read `README.md` (status and limits) and `START_HERE.md` (which documents are authoritative). `DECISIONS.md` is the decision log; if another file disagrees with it, `DECISIONS.md` wins. Use `DECISIONS_INDEX.md` to find a decision, then grep `DECISIONS.md` by its id.
- Open an issue before a large change. Language changes need a decision entry (rule id, test, error code) before code.

## Rules that are checked
- The gate must pass: `cd prototype && cargo test --release` (unit tests plus the C-backend differential corpus under sanitizers), and `bash broker/run_all.sh` for the broker.
- A new language rule needs a test in `prototype/src/rule_tests.rs` or a program in `prototype/tests/programs/` (name pattern: `<topic>_<n>_ok_...` runs and succeeds, `..._run_...` fails at run time, `..._fail_...` is rejected by the checker).
- Claims discipline (DECISIONS 62.3): no "faster than Rust". Say "C via gcc -O2" for what the backend uses. Every number in a document links to the committed results file it came from, with compiler commit, flags and host.
- Performance changes: register the prediction first (DECISIONS 87.2, `bench/primitives/predictions.json`), then measure with paired within-run ratios; do not change a threshold after the results exist.
- Run `tools/publish_audit.sh` before sending changes; it must not introduce emails, addresses, host names or keys.

## Style
Rust: `cargo fmt`, no new dependencies without discussion (the project currently has none). Documents: plain, factual, short sentences; label unverified facts as unverified.

## Licensing
Contributions are accepted under the project license (Apache-2.0; see `LICENSE`). Sign off commits with `git commit -s` (Developer Certificate of Origin) once the owner confirms this policy.
