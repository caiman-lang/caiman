# Pattern advisor spike (lane 389): pre-registration, then report

Status: current
Area: design
Covers: pattern advisor, caiman-proto --advise, manual_try, state_never_built, state_wildcard, type_code, pre-registration

This note has two parts. The block between the lines `BEGIN PREREG` and `END PREREG` is the pre-registration: it is committed together with the ten seeded ports, their labels and the scorer tests, before the first line of `prototype/src/advise.rs`, and it is never edited after a result exists. The report part comes after the block. Source of the design: `docs/design/PATTERN_DETECTION_ANALYSIS.md` (sections "Spike and lane shape", "Measurement plan", "Open problems from the challenge"); decisions: DECISIONS 103.74 (2) and 117.389.

BEGIN PREREG
Pre-registration of the pattern advisor spike, lane 389. Base commit 671254b4 (branch lane/389-389-pattern-advisor-spike-three-ast-hints, host: the Linux laptop of the owner, shared and loaded).

## P0 What is built

`caiman-proto --advise [--all] <file.cm>...` (flag as `args[1]`, code in `prototype/src/advise.rs`, main.rs gets one `mod advise;` line and one dispatch arm). It loads each file as an entry with `pkg::load`, parses every loaded file with `parser::parse` (before lower.rs and patlower.rs), runs four rules and prints. Without `--all` only files of a package that has a manifest are reported; with `--all` the default package too. A named file whose package has no manifest adds nothing to the counts, so the run writes one `advise: NOTE <path> is in no manifest package, so no hint is checked for it (use --all to include it)` line per such path on stderr (lane 563, B-1339; stdout, the summary line and the exit status are unchanged). Exit 0 whatever the hints, 2 on usage (`usage: ...` on stderr). It is not a default of any mode, adds no keyword, no E-code, no W-code and no grammar production.

Output, stdout. One line per hint, sorted by shown path, line, rule: `<shown path>:<line>: hint[<rule>] in <fn|enum|struct> <name>: <what> (fix: <text>)`. Then one line `advise: bad directive at <shown path>:<line>` per bad directive. Then exactly one summary line: `advise: <files> files, <lines> lines, <hints> hints (manual_try n, state_never_built n, state_wildcard n, type_code n), <allowed> allowed, <silent> silent, <skipped> skipped`. `files` and `lines` count the distinct reported files (lines are newline characters, as `wc -l`); a failed entry is counted too when `--all` is given. `skipped` counts entries that did not load and distinct files that did not parse (not analysed); it is not an error. A hint appears once even if several entries reach the same file. Every hint names a concrete fix; a rule whose fix would be "none today" is not emitted (B-560).

Suppression: `// allow-hint: <rule> reason="..."` directly above the `fn` (for `state_never_built` above the `enum`, for `type_code` above the `struct`). A missing or empty reason or an unknown rule prints the bad directive line and suppresses nothing. A suppressed hint counts under `allowed`. The `// allow:` directive of lint_size.rs is not used (it needs lint_size.rs, out of bounds, and its W1609 and ratchet rules).

## P1 The four rules (exact; fixed now)

Walk scope: the bodies of `Program.fns` only. `test`, `examples`, `bench` and `static` items are not walked: a variant built or matched only there does not count. One small walker inside advise.rs; no shared walker is added to parser.rs.

R1 `manual_try` (P59, detector S1). A `Match` expression, not inside a `TryBlock`, with exactly two arms: an arm `Pat::Variant{name: Ok, binds: [x]}` whose body is `Var(x)`, and an arm `Pat::Variant{name: Err, binds: [e]}` whose body is a block with no tail whose only statement is `Return(Call{name: Err, args: [Var(e)]})`. Arms in either order. Reported at the line of the match, `in fn <name>`. Fix text: write `<scrutinee>?` instead of the match. Exempt (by construction of the matcher): an Err arm that does anything else (a call around the error, a log, a `convert`), an Ok arm that does anything else with the value, a match inside `try { }`.

R2 `state_never_built` (P64 rule a, detector S2). An enum declared in a loaded file, inspected by some `Match` arm pattern or `Is` pattern (`Pat::Variant` or `Pat::Nest` with `ty` equal to the enum name, also inside `Or` and `Nest`) in a function body, with a variant V for which no `ExprKind::Variant{ty: enum, name: V}` occurs in any function body of the loaded files. One hint per such variant, at the line of the enum, `in enum <Name>`. Exempt: an enum named by the target type of a `decode[T]` or by the field and payload types of such a target, transitively; an enum named in the `exposes` list of its package manifest (`"*"` exposes every item). Fix text: build the variant where it is meant to be reached, or delete it and its arm.

R3 `state_wildcard` (P64 rule b, detector S2). A function with exactly two parameters whose declared types are both enums declared in the loaded files (the type name has no arguments), whose body holds a `Match` arm with `Pat::Wild` and body `Var(<first parameter>)`. Reported at the line of that arm, `in fn <name>`. Fix text: replace `_` by the explicit arms so a new variant is a compile error (E1407).

R4 `type_code` (P58, detector S3). A struct or `unique type` field named `kind`, `type`, `tag`, `variant` or `op` whose declared type is exactly `Int` or `Str`, compared inside one package with two or more distinct literals: `Binary{Eq|NotEq}` with the field read on one side (`Field{base, name}`) and an `Int` or `Str` literal on the other, or a `Match` whose scrutinee is the field read and whose arms are literals (`Pat::Lit`, also inside `Or`). The struct of the base expression is read from the declarations: a function parameter, a `let` or `var` with a declared type, a `let` of a struct literal or of a call of a function with a declared return type, or a nested field whose declared type is a struct. When it cannot be read, or two loaded structs share the name, the site is counted under `silent` and nothing is emitted. One hint per (package, struct, field), at the line of the struct, `in struct <Name>`. Fix text: replace the field by an enum with payloads and an exhaustive match.

## P2 The ten seeded ports (fixed by construction)

Ten programs `prototype/tests/advise_389/seed_01_*.cm` to `seed_10_*.cm`: four for R1, two for R2, one for R3, three for R4. Every seed is a rewrite of a named function or type of this repository's own code into the target shape, with host calls replaced by pure stand-ins. Selection (the first match in `git ls-files` order, at the base, listed in the header of each seed):
- seed_01 `grep -n 'let [a-z_]* = [a-z_]*(.*)?;' std/io.cm | head -1` (line 201, io_tcp_write_all)
- seed_02 the same grep on std/money.cm (line 119, money_mul_int)
- seed_03 the same grep on std/tls/tls.cm (line 295, tls_handshake_pump)
- seed_04 `grep -n 'let [a-z_]* = file_[a-z_]*(.*)?;' std/io.cm | head -1` (line 244, io_file_read_all)
- seed_05 `grep -n '^enum ' examples/apps/fraud_detect/rules.cm | head -1` (line 17, Verdict)
- seed_06 `grep -n '^enum ' examples/apps/fraud_detect/main.cm | head -1` (line 9, Out)
- seed_07 `grep -n '^fn step' examples/apps/fraud_detect/rules.cm | head -1` (line 44, step)
- seed_08 `grep -n '^unique type Req' broker/broker.cm | head -1` (line 23, Req with an Int kind)
- seed_09 `grep -n '^struct DirScan' examples/apps/audit_log/audit_files.cm | head -1` (line 6; status renamed to tag)
- seed_10 `grep -n '^struct SegEnd' examples/apps/audit_log/main.cm | head -1` (line 15; status renamed to op)
Each seed holds, as separate functions (R1, R3) or separate types (R2, R4) of one file: the positive, a negative twin (the original idiomatic code or a near miss), two positive mutants (a rename of every bound name; the arms or variants in the other order, or a wrapping block) and one negative mutant (one change that breaks the shape). Every function or type carries its label in `prototype/tests/advise_389/labels.tsv` (columns: file, function, rule, expect = hit or silent, kind = positive, twin, mutant_pos or mutant_neg; `function` is the fn, the enum or the struct that carries the hint). Each seed has `pub fn main()`, runs in well under 1 s with no arguments, prints a deterministic value and passes the front end. Outside code is never fetched or copied.

## P3 Bars (never changed after a result exists)

- Mechanics, per rule, on the seeded ports: recall of positives and positive mutants at least 0.9, and zero hints on every twin and every negative mutant; a hint on a function or type that no label names also fails the rule. Detector S2 passes mechanics only when both its rules pass.
- Alert fatigue (B-560), on the production slice: firings per 1,000 lines at most 1.0 per detector (S2 counts both its rules) and at most 2.0 for the three together. The slice is the 161 files under std/, broker/, examples/ and bench/ (`git ls-files std broker examples bench | grep '\.cm$'`), 27,398 lines on the base, concatenated; the line count that divides is the sum of the line counts of those files in corpus_files.txt. On the whole corpus the rates are reported with no bar.
- Precision (B-558), the deciding number: the human verdict (`accept` or `reject` in the `human` column of review_50.tsv) on natural firings. A detector PASSES only with at least 20 natural firings over the corpus, all judged by a human, and at least 0.8 accepted (the Wilson 95 percent lower bound is printed, not gated). It FAILS with at least 20 judged and fewer than 0.8 accepted of the judged. It is NOT MEASURED with fewer than 20 natural firings, or with any natural firing unjudged (the FAIL test is applied first). Seeded hits never count toward precision. A model is never the judge.
- Outcome per detector: PASS, FAIL or NOT MEASURED; FAIL and NOT MEASURED are valid outcomes. The lane cannot produce the precision number: the reviewer is a person, after the lane.

## P4 Evidence files and the exact commands

Corpus: the tracked `.cm` files of the base (3,668 files, 118,137 lines by `git ls-files '*.cm' | xargs cat | wc -l`), without the lane's own `prototype/tests/advise_389/` files. `corpus_files.txt` lists the path and the newline count of each (bytewise sorted). The slice is 161 of them, 27,398 lines.

Raw outputs, made from the repository root with the release build of the lane's head (`cd prototype && cargo build --release`), stdout only, stderr must be empty; rerunning a command reproduces its file byte for byte:
- `prototype/target/release/caiman-proto --advise --all prototype/tests/advise_389/seed_*.cm > prototype/tests/advise_389/raw_seeds.txt` (shell glob in the C locale)
- `prototype/target/release/caiman-proto --advise --all $(awk -F'\t' '$1 ~ /^(std|broker|examples|bench)\// {print $1}' prototype/tests/advise_389/corpus_files.txt) > prototype/tests/advise_389/raw_slice.txt`
- `prototype/target/release/caiman-proto --advise --all $(cut -f1 prototype/tests/advise_389/corpus_files.txt) > prototype/tests/advise_389/raw_corpus.txt`

Control files: `control_files.txt` holds 20 files chosen not for the shape: the corpus files sorted bytewise, indexes i times floor(3668 / 20) = 183 for i from 0 to 19. A hint on a control file is a natural false-positive candidate and is listed in the report.

Review file: `review_50.tsv`, a header and exactly 50 rows, columns id, kind, rule, path, line, hint, context, model_opinion, human. First the natural firings over the whole corpus (raw_corpus.txt), ordered by the hex sha256 of `<shown path>:<line>:<rule>` ascending and cut at 50; if there are fewer than 50, the rest are seeded hits (kind `seeded`). `context` is three lines of source around the hint. `model_opinion` is one read-only Sonnet pass, labelled opinion, never counted. `human` stays empty: the lane does not fill it.

Scorer: the Rust test file `prototype/tests/advise_389.rs` (tests `seeds`, `optin`, `score`), written before the detectors. The `score` test reads only the committed files (labels.tsv, raw_seeds.txt, raw_slice.txt, raw_corpus.txt, corpus_files.txt, control_files.txt, review_50.tsv), recomputes every number and prints per detector `S<n> <name>: mechanics PASS|FAIL; firing bar PASS|FAIL (<rate> per 1000 lines); precision PASS|FAIL|NOT MEASURED (<n> natural firings, <m> judged)`. It fails only when the committed files disagree with each other. No tools/ script is added.

## P5 Facts read before registration (step 1: AST dump of the parsed shapes, base 671254b4)

- `Ok(x)` and `Err(e)` as patterns are `Pat::Variant{ty: "", name: "Ok"|"Err", binds}` (the `ty` is empty, not "Result"). As expressions they are `ExprKind::Call{name: "Ok"|"Err", args}`.
- `Err(e) => { return Err(e); }` is an arm whose body is `ExprKind::Block(Block{stmts: [Return(Call Err [Var e], line)], tail: None})`. A bare `return` is not an arm body.
- An enum literal is `ExprKind::Variant{ty, name, args}`; an enum pattern is `Pat::Variant{ty: "Mode", name, binds}`; a field compare is `Binary{op: Eq|NotEq, lhs: Field{base: Var, name}, rhs: Int|Str}`; a literal-arm match is `Match` with `Pat::Lit` arms (parse, before lower.rs).
- A local's type is not recorded: only parameters and declared `let` types name a struct, so R4 can be silent. S1 is feasible on the parsed AST without type information; the STOP RULE for S1 is not triggered.

## P6 Reversal triggers (copied from the analysis, unchanged)

- S1 and S2 miss the bar, or stay NOT MEASURED after wave 2: the advisor becomes map-only.
- S3 passes: medium rows that run today enter one at a time.
- Brief test 1 fails: shrink the map to native form, status and example.
- Literal ports leave little residue: run hints in CI and agent loops only.
- One false deny on std or broker, or over 20 percent false positives in 50 hand-reviewed hits: that primitive goes to warn; if the E-code budget is refused, primitives ship as warnings.
- P33 corpus hits are mostly intentional: it stays a hint.
- Lane 035 validated: re-rank P01, P06, P09, P12, P21, P63 and measure in wave 2.
- MIR feeds code generation and A3 facts exist: P27, P40, P11, P60 become feasible.
- Owner keeps "not AST" wording: the spike first needs typed facts exported from types.rs.
- Kappa below 0.6 for a shape: its precision is untrusted until relabelled.
- Lane trigger (D5): the human review file comes back with under 20 judged natural firings for every detector: wave-2 ports are the only route and the advisor stays map-only.
END PREREG

## Report

Provenance: compiler commit e05d1bf4 (lane 389 branch, release build, `cargo build --release`), host the Linux laptop (shared and loaded), 2026-11-01; the raw files are in commit dd65863c. Every number below is printed by `cargo test --release --test advise_389 -- score --nocapture`, which reads only the committed files.

### Outcome per detector

| Detector | Mechanics (seeded ports) | Firing bar (production slice) | Precision (human) |
|---|---|---|---|
| S1 `manual_try` | PASS: recall 12 of 12, 0 hints on twins and negative mutants | PASS: 0 hints in 27,398 lines (0.000 per 1,000) | NOT MEASURED: 0 natural firings, 0 judged |
| S2 `state_machine` | PASS: `state_never_built` 6 of 6, `state_wildcard` 3 of 3, 0 false hints | PASS: 0 hints in 27,398 lines (0.000 per 1,000) | NOT MEASURED: 343 natural firings, 0 judged |
| S3 `type_code` | PASS: recall 9 of 9, 0 false hints | PASS: 0 hints in 27,398 lines (0.000 per 1,000) | NOT MEASURED: 0 natural firings, 0 judged |

All three together on the slice: 0.000 per 1,000 lines (bar 2.0). Whole corpus (3,668 files, 118,137 lines, no bar): S1 0 firings; S2 343 firings, 2.903 per 1,000 lines; S3 0 firings. The 343 are all `state_never_built`: 204 in `tools/arena_fuzz/corpus/probes`, 24 in `prototype/tests/arena_forms`, 23 in `prototype/tests/repros_035`, the rest spread over other test and fixture directories; none is in std, broker, examples or bench. `state_wildcard` fired nowhere outside the seeds. The 30 seeded hits are exactly the 30 positives and positive mutants; the silent count is 2 (the twin of seed 10, by construction).

No detector is PASS, FAIL or ready for a default: precision is the human number, and the review file (below) has no human verdict yet. That is the pre-registered outcome for a spike with no natural firings in production code, not a failure of the lane.

### What the numbers do and do not say

- The firing bar is met trivially: the production slice holds no manual `match` on a Result that re-returns the error (the code uses `?`; a grep of the corpus finds no `Err(e) => { return Err(e); }` arm either), no Int or Str code field compared through a readable base (the one candidate, `Req.kind` of broker/broker.cm, is read through `let Req { kind, .. } = req;` destructuring, so no field read exists), and no enum matched with an unbuilt variant. 0 of 27,398 lines is evidence that the repository's own code is already in the native form, not that the detectors are good. Only the human review of the 343 firings can say whether the S2 firings are useful, and they are fixtures, not production code.
- S3 silent rate: 0 silent sites in the slice and in the corpus (0 of 0 sites, because the corpus holds no compare of a field named kind, tag, op or variant with a literal; a grep of the corpus confirmed it). The seeds exercise the silent path once (seed 10 twin, 2 sites). The rate on real ports is therefore NOT MEASURED, and wave 2 is the only route to it.
- The model opinion pass (one Sonnet pass, read-only, labelled opinion, never counted) read the 50 sampled firings: 49 REJECT, 1 UNCLEAR, 0 ACCEPT. Most are probe fixtures of the arena fuzzer whose enum `H` is boilerplate. Eight say the variant is built inside a `test` block, which the pre-registered counting rule does not scan (P1: only function bodies). That counting rule is a likely source of false alarms in test-heavy code, and it was fixed before any result; it is not changed here. If the human reviewer agrees, the follow-up is a rule that also counts constructions in `test` and `examples` blocks, a new pre-registration.
- Control files: 2 hints on the 20 control files (both `state_never_built` at the same enum of `tools/arena_fuzz/corpus/probes/i_x01_newin_pseudo_field.cm:9`, two variants). Both are false-positive candidates for the reviewer.

### The review file and the human step

`prototype/tests/advise_389/review_50.tsv` has a header and exactly 50 rows: the first 50 of the 343 natural firings by sha256 of `<path>:<line>:<rule>`. The `human` column is empty and stays empty here. The reviewer (the owner, or whoever the owner names) writes `accept` or `reject` per row; the scorer then prints the judged count. Because there are 343 natural firings and the file holds 50, a detector can reach PASS only if all 343 are judged; with 50 judged it can reach FAIL (20 or more judged and under 0.8 accepted) or stay NOT MEASURED. The analysis' own plan of one Opus max-effort adversarial review of labels, rubric and report is replaced by this human file (D5).

### The AST dump answers (step 1, base 671254b4)

See P5 of the pre-registration. In short: `Ok(x)` and `Err(e)` patterns are `Pat::Variant` with an empty `ty`, the expressions are `Call` nodes, an early-returning Err arm is a one-statement block, so S1 is matchable on the parsed AST without type information (the "matcher feasibility unverified" note of the analysis is answered: feasible). A local's type is not recorded, so S3 reads parameters, declared `let` types, struct literals, calls of functions with a declared return type and nested field types, and counts the rest as silent.

### The open problems of the analysis

- B-556 (umbrella, advisor detectors over typed MIR/CFG, not AST; spike on 10 seeded ports before any pack): answered for the AST route. Ten seeded ports were built and pass; three detectors run on the AST with declared types and fire exactly on the 30 seeded positives. Not answered: the precision on real code, which needs the human sample. The wording amendment of the analysis (signatures over the parsed AST with declared types, checker facts and the package graph; MIR/CFG only for flow detectors once MIR feeds code generation) is made in docs/design/PATTERN_DETECTION_ANALYSIS.md; the matching text for the backlog row is in the lane handoff for the train.
- B-558 (human-reviewed 50-hit sample and control files as the deciding precision): built, not answered. `review_50.tsv` and `control_files.txt` exist; the deciding number needs a person.
- B-559 (pilot two ports, front-end pass rate, minimum surviving ports per shape): answered for the seeded route. The pilot is ten ports written by hand from this repository's own code: 10 of 10 pass the front end (nine on the first attempt, seed 10 on the second after a missing `borrow` mark); seeds 04 and 07 were corrected for their label design, not for the front end. The wave-2 literal ports of outside projects are not built (they need the network and licence steps that are the owner's); no minimum surviving ports per shape is set for them.
- B-560 (pre-registered firings-per-1,000-lines bar, no hint whose fix is "none today"): answered. The bar is pre-registered (1.0 per detector, 2.0 together) and applied to the slice; every emitted hint names a concrete fix, and no hint with fix "none today" exists. P61 and the struct-copy rules were not built.
- B-561 (ranking as work order only, core rows tied to their own dogfood tests): not built; the lane changes no ranking. The note keeps the analysis' position that the score orders work and justifies no tier.

### Recommendation

Under the pre-registered reversal triggers, one option: keep `--advise` as a hidden, opt-in mode of the prototype and do not promote any rule to a default lint. Trade-off: the advisor costs nothing when unused and the corpus holds almost nothing for it to find, so the map carries the long tail. Specific points: (1) S1 and S3 have no natural firings in this corpus, so only wave-2 ports of outside code can measure them (the owner's decision, the trigger "S1 and S2 miss the bar, or stay NOT MEASURED after wave 2" is not yet reached); (2) S2 `state_never_built` has 343 firings, enough to measure, but the model opinion says they are fixtures and the counting rule for test blocks needs the human's verdict; (3) `state_wildcard` found nothing in the corpus, so it stays a seeded-only rule. Nothing here weakens B-494 (core versus extension), which stays the owner's.

### Cost of the mode

Instruction counts (`perf stat -e instructions:u`, user mode, one process over the 161 slice files): `--advise --all` 0.68 G; `--lint-report --all` (the same load path, no parse) 0.90 G; `--emit-c` run 161 times over the same files (one process each, full front end plus code generation) 10.96 G. These are counts on this loaded laptop, not a claim of speed; the advisor is not on any build path.

### Notes on the lane itself

- After the first run of the detectors, `main` of seed 07 was corrected: its header said every variant is built in main, but `Event::Pay` was not, so `state_never_built` fired on the seed. Labels did not change, no threshold changed.
- The `optin` fixture of the exposes exemption was corrected to give each fixture package its own name (sibling manifests of a directory are all loaded). Test code only.
- `--advise` uses `parser::parse` per loaded file and a small walker local to `prototype/src/advise.rs`. Whether a shared walker is worth moving to parser.rs is a separate question (a finding in the handoff).
- Validation: built, not validated at the time of this text; the Sonnet validation pass is recorded in the handoff.
