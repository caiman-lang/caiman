//! Lane 343 (`caiman-proto --audit`, B-985; checks C1 to C4): the compliance evidence listing. Every test runs the real binary
//! over the fixtures in `tests/audit_343/`; the expected files there were written by hand before the code. Generated files go to
//! `scratch/audit_343/` at the repository root (git-ignored).

mod common;

use common::{output_within, scaled};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run_in(dir: &Path, args: &[&str], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

/// Runs the binary with the crate directory (`prototype/`) as the working directory, so every path in a row is relative.
fn run(args: &[&str]) -> Output {
    run_in(Path::new(env!("CARGO_MANIFEST_DIR")), args, scaled(120))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn fixture(name: &str) -> String {
    format!("tests/audit_343/{name}")
}

fn expected(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture(name));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The stdout of a run that must exit with `code`.
fn stdout_of(args: &[&str], code: i32) -> String {
    let out = run(args);
    assert_eq!(out.status.code(), Some(code), "{}", report(&out));
    text(&out.stdout)
}

fn lines_with<'a>(out: &'a str, prefixes: &[&str]) -> Vec<&'a str> {
    out.lines().filter(|l| prefixes.iter().any(|p| l.starts_with(p))).collect()
}

fn join(lines: &[&str]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// The `key=value` pairs of the `audit: summary` line.
fn summary(out: &str) -> BTreeMap<String, usize> {
    let line = out.lines().find(|l| l.starts_with("audit: summary ")).unwrap_or_else(|| panic!("no summary line in:\n{out}"));
    line["audit: summary ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad summary field `{kv}`"));
            (k.to_string(), v.parse().unwrap_or_else(|_| panic!("bad summary count `{kv}`")))
        })
        .collect()
}

/// The row count of each kind, in the keys of the summary line. `functions` counts the `fn` rows and the `count=` of each
/// `fns` line (a package whose functions are summarized).
fn counted(out: &str) -> BTreeMap<String, usize> {
    let n = |p: &str| out.lines().filter(|l| l.starts_with(p)).count();
    let folded: usize = out
        .lines()
        .filter(|l| l.starts_with("audit: fns "))
        .map(|l| l.rsplit_once("count=").expect("a count").1.parse::<usize>().expect("a number"))
        .sum();
    [
        ("functions", n("audit: fn ") + folded),
        ("sites", n("audit: site ")),
        ("peers", n("audit: peer ")),
        ("foreign", n("audit: foreign: ")),
        ("markers", n("audit: marker ")),
        ("discards", n("audit: discard ")),
        ("reveals", n("audit: reveal ")),
        ("compares", n("audit: compare ")),
        ("auditchans", n("audit: auditchan ")),
        ("claim-std", n("audit: claim-std ")),
        ("classified-fields", n("audit: classified-fields ")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

/// The summary counts equal the rows printed (checked here, not by an expected file only).
fn assert_summary_matches_rows(out: &str) {
    let s = summary(out);
    for (k, v) in counted(out) {
        assert_eq!(s.get(&k), Some(&v), "summary `{k}` differs from the rows printed:\n{out}");
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("audit_343").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

// ---------- C1: functions, effects and sites ----------

#[test]
fn c1_effects_fixture_rows_equal_the_hand_written_file() {
    let out = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    assert_eq!(out, expected("effects.expected"));
    assert_summary_matches_rows(&out);
    let s = summary(&out);
    assert!(s["sites"] >= 12, "at least 12 sites: {s:?}");
    for effect in ["Disk", "Net", "Clock", "Rand", "Foreign[Libm]"] {
        assert!(out.contains(&format!(" effect={effect} ")), "no site over {effect}:\n{out}");
    }
}

#[test]
fn c1_declared_and_inferred_sources_follow_the_checker() {
    let out = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    // A public function shows what it declares, `none` when it has no clause; a private one without a clause shows the inferred set.
    assert!(out.contains("audit: fn main double_it pub=yes effects=none source=declared\n"));
    assert!(out.contains("audit: fn main stamp_and_tag pub=no effects=Clock,Rand source=inferred\n"));
    assert!(out.contains("audit: fn main pure_add pub=no effects=none source=inferred\n"));
    // A call of a user function that carries Disk names that function.
    assert!(out.contains("audit: site main save line=70 effect=Disk via=log_and_flush\n"));
}

#[test]
fn c1_std_package_is_one_count_line_and_a_flag_prints_its_functions() {
    let app = fixture("pkgtree/app/main.cm");
    let short = stdout_of(&["--audit", &app], 0);
    let long = stdout_of(&["--audit", "--include-std-fns", &app], 0);
    assert_summary_matches_rows(&short);
    assert_summary_matches_rows(&long);
    assert_eq!(summary(&short), summary(&long), "the flag changes the rows, not the counts");
    let count_line = short.lines().find(|l| l.starts_with("audit: fns std count=")).expect("a std count line");
    let count: usize = count_line.rsplit_once('=').unwrap().1.parse().unwrap();
    assert!(count > 10, "std has functions: {count_line}");
    assert!(!short.contains("audit: fn std "), "short form lists a std function");
    assert!(!long.contains("audit: fns std"), "long form still folds std");
    assert_eq!(long.lines().filter(|l| l.starts_with("audit: fn std ")).count(), count);
    // Sites inside std are listed in both forms.
    let site = "audit: site std io_file_write_new ";
    assert!(short.contains(site) && long.contains(site), "no std site row:\n{short}");
    // The rows of the two user packages are the hand-written ones.
    assert_eq!(join(&lines_with(&short, &["audit: fn app ", "audit: site app ", "audit: discard app ", "audit: fn lib ", "audit: site lib ", "audit: discard lib "])), expected("pkgtree.expected"));
}

#[test]
fn c1_trait_method_calls_name_the_impl_or_carry_the_union_of_the_impls() {
    let out = stdout_of(&["--audit", &fixture("traits.cm")], 0);
    assert_eq!(join(&lines_with(&out, &["audit: site ", "audit: summary "])), expected("traits.expected"));
    assert_summary_matches_rows(&out);
}

// ---------- C2: the no-outbound check ----------

const PEERS: &str = "tests/audit_343/peers.txt";

#[test]
fn c2_peer_check_marks_each_connect_site_and_exits_1() {
    let out = run(&["--audit", "--check-peers", PEERS, &fixture("peers.cm")]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    let so = text(&out.stdout);
    assert_eq!(join(&lines_with(&so, &["audit: peer "])), expected("peers.expected"));
    assert!(lines_with(&so, &["audit: peer "]).iter().filter(|l| l.contains("kind=connect")).count() >= 8);
    assert!(so.contains("audit: peer main to_loopback line=38 kind=connect host=127.0.0.1 port=9092 peer-check=ok"));
    assert_summary_matches_rows(&so);
}

#[test]
fn c2_a_peers_file_that_lists_every_literal_peer_exits_0() {
    let out = run(&["--audit", "--check-peers", PEERS, &fixture("peers_ok.cm")]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    assert!(so.contains("kind=connect host=10.0.0.5 port=9092 peer-check=ok"), "{so}");
    assert!(so.contains("kind=listen host=0.0.0.0 port=8080 peer-check=n/a"), "{so}");
    assert!(!so.contains("peer-check=FAIL"), "{so}");
}

#[test]
fn c2_without_check_peers_the_exit_is_0_and_every_peer_check_is_na() {
    let so = stdout_of(&["--audit", &fixture("peers.cm")], 0);
    let rows = lines_with(&so, &["audit: peer "]);
    assert_eq!(rows.len(), 13);
    assert!(rows.iter().all(|l| l.ends_with("peer-check=n/a")), "{so}");
    // The fields before the check are the same as in the checked run.
    let checked: Vec<String> = expected("peers.expected").lines().map(|l| l.rsplit_once(" peer-check=").unwrap().0.to_string()).collect();
    let plain: Vec<String> = rows.iter().map(|l| l.rsplit_once(" peer-check=").unwrap().0.to_string()).collect();
    assert_eq!(plain, checked);
}

#[test]
fn c2_a_malformed_peers_line_exits_2_and_names_the_line() {
    let out = run(&["--audit", "--check-peers", "tests/audit_343/peers_bad.txt", &fixture("peers_ok.cm")]);
    assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    assert!(text(&out.stderr).contains("peers_bad.txt:2"), "{}", report(&out));
    let missing = run(&["--audit", "--check-peers", "tests/audit_343/no_such_peers.txt", &fixture("peers_ok.cm")]);
    assert_eq!(missing.status.code(), Some(2), "{}", report(&missing));
}

#[test]
fn c2_a_local_that_has_the_name_of_a_static_hides_it() {
    let out = run(&["--audit", "--check-peers", PEERS, &fixture("shadow.cm")]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    let rows = join(&lines_with(&text(&out.stdout), &["audit: peer "]));
    assert_eq!(
        rows,
        "audit: peer main plain line=6 kind=connect host=10.0.0.5 port=9092 peer-check=ok\n\
         audit: peer main shadow_let line=15 kind=connect host=10.0.0.5 port=dynamic peer-check=FAIL\n\
         audit: peer main shadow_param line=10 kind=connect host=dynamic port=9092 peer-check=FAIL\n"
    );
}

#[test]
fn c2_a_peers_line_with_two_colons_exits_2() {
    let dir = scratch("peers_colons");
    let file = dir.join("peers.txt");
    std::fs::write(&file, "10.0.0.5:9092:1\n").unwrap();
    let out = run(&["--audit", "--check-peers", file.to_str().unwrap(), &fixture("peers_ok.cm")]);
    assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    assert!(text(&out.stderr).contains("peers.txt:1"), "{}", report(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Net builtins named by the arms of `builtin_effects` in checker.rs (the arms whose effect list has `"Net"`).
fn net_builtins_in_checker() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/checker.rs")).expect("checker.rs");
    let start = src.find("pub fn builtin_effects").expect("builtin_effects");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").expect("end of builtin_effects")];
    let mut names = Vec::new();
    for line in body.lines().filter(|l| l.contains("=> Some(&[") && l.contains("\"Net\"")) {
        let pattern = line.split("=>").next().unwrap();
        names.extend(pattern.split('"').skip(1).step_by(2).map(str::to_string));
    }
    names.sort();
    names
}

/// The names without a class in `caiman-proto --audit --classes` (`class: <name> <class>` lines).
fn unclassified(names: &[String], table: &str) -> Vec<String> {
    let classes: BTreeMap<&str, &str> = table.lines().filter_map(|l| l.strip_prefix("class: ")).filter_map(|l| l.split_once(' ')).collect();
    names.iter().filter(|n| !matches!(classes.get(n.as_str()), Some(&("connect" | "listen" | "io" | "setting" | "other")))).cloned().collect()
}

#[test]
fn c2_every_net_builtin_has_a_class() {
    let names = net_builtins_in_checker();
    assert!(names.len() >= 10, "found the Net builtins of checker.rs: {names:?}");
    let table = stdout_of(&["--audit", "--classes"], 0);
    assert_eq!(unclassified(&names, &table), Vec::<String>::new(), "a Net builtin has no class in audit.rs; add a row to the table");
    for (name, class) in [("tcp_connect_to", "connect"), ("tcp_connect", "connect"), ("tcp_listen", "listen"), ("tcp_listen_at", "listen"), ("tcp_read", "io"), ("net_deadline", "setting"), ("net_call", "other")] {
        assert!(table.contains(&format!("class: {name} {class}\n")), "{table}");
    }
}

#[test]
fn c2_the_class_check_fails_on_a_name_with_no_class() {
    let table = stdout_of(&["--audit", "--classes"], 0);
    let mut names = net_builtins_in_checker();
    names.push("udp_send_to".to_string());
    assert_eq!(unclassified(&names, &table), vec!["udp_send_to".to_string()]);
}

// ---------- C3: foreign, markers, discards, reveals ----------

#[test]
fn c3_foreign_rows_are_the_rows_of_foreign_audit() {
    let ffi = "tests/ffi/ffi.cm";
    let audit = stdout_of(&["--audit", ffi], 0);
    let old = stdout_of(&["--foreign-audit", ffi], 0);
    let rows: Vec<String> = lines_with(&audit, &["audit: foreign: "]).iter().map(|l| l["audit: ".len()..].to_string()).collect();
    let old_rows: Vec<String> = old.lines().filter(|l| !l.contains(" declarations, ")).map(str::to_string).collect();
    assert_eq!(rows, old_rows);
    assert_eq!(join(&lines_with(&audit, &["audit: foreign: "])), expected("foreign.expected"));
    // The `--foreign-audit` output is the one it printed before the lane (saved from the base binary).
    assert_eq!(old, format!("{}foreign: 3 declarations, 1 without stand-in\n", rows.iter().map(|r| format!("{r}\n")).collect::<String>()));
    assert_eq!(summary(&audit)["foreign"], 3);
    assert!(audit.contains("audit: fn ffi getrandom pub=no effects=Foreign[Libc] source=declared"), "{audit}");
}

/// Train T33 (lane 342 with lane 343): the audit lists the reveal and compare calls of the real `std/classified.cm`,
/// including the restricted unwrap inside package std, on the example of lane 342.
#[test]
fn c3_the_342_reveal_calls_are_listed_on_the_classified_example() {
    let out = stdout_of(&["--audit", "../examples/classified_payments.cm"], 0);
    assert!(out.contains("audit: reveal main settle line=22 via=cls_reveal_str\n"), "{out}");
    assert!(out.contains("audit: compare main main line=47 via=cls_same_str\n"), "{out}");
    for f in ["cls_reveal_str", "cls_reveal_int", "cls_same_str", "cls_same_int", "cls_mask_last"] {
        assert!(out.contains(&format!("audit: reveal std {f} line=")) && out.contains("via=__cls_unwrap\n"), "{f}:\n{out}");
    }
    assert_summary_matches_rows(&out);
}

#[test]
fn c3_markers_discards_reveals_compares_and_audit_channels_equal_the_hand_written_file() {
    let out = stdout_of(&["--audit", &fixture("misc.cm")], 0);
    let rows = lines_with(&out, &["audit: marker ", "audit: discard ", "audit: reveal ", "audit: compare ", "audit: auditchan ", "audit: foreign: ", "audit: claim-std ", "audit: summary "]);
    assert_eq!(join(&rows), expected("misc.expected"));
    assert_summary_matches_rows(&out);
    assert!(!out.contains("via=cls_reveal_note"), "a function with a similar name is not a reveal:\n{out}");
    assert!(!out.contains("make_audit_blocking line") && !out.contains("make_plain_drop line"), "{out}");
}

/// Lane 351 (DECISIONS 117.351 D1 b) changes this row: a manifest outside the toolchain's std root that says `package = "std"` no
/// longer loads (E1501, every command), so the audit refuses the program instead of listing a claim-std row.
#[test]
fn c3_a_manifest_outside_std_that_says_package_std_is_a_claim() {
    // The claim is built at run time under scratch/, so no tracked tree claims the name std.
    let dir = scratch("claimstd");
    std::fs::write(dir.join("caiman.toml"), "package = \"std\"\nlayer = 3\nexposes = [\"*\"]\n").expect("write the manifest");
    std::fs::write(dir.join("main.cm"), "pub fn main() {\n    print(\"i say i am std\");\n}\n").expect("write the program");
    let o = run(&["--audit", dir.join("main.cm").to_str().unwrap()]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stderr).contains("error[E1501]") && text(&o.stderr).contains("claimstd/caiman.toml") && text(&o.stderr).contains("package std is the toolchain's"), "{}", report(&o));
    assert!(!text(&o.stdout).contains("audit:"), "no listing for a refused program:\n{}", report(&o));
    // The tracked fixture names its own package and is listed with no claim.
    let tracked = stdout_of(&["--audit", &fixture("claimstd/main.cm")], 0);
    assert!(tracked.contains("claim-std=0"), "{tracked}");
    // The real std folder is no claim.
    let real = stdout_of(&["--audit", &fixture("pkgtree/app/main.cm")], 0);
    assert!(real.contains("claim-std=0"), "{real}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- C4: determinism, JSON, coverage ----------

#[test]
fn c4_output_is_identical_across_runs_and_across_a_copy_at_another_path() {
    let a = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    let b = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    assert_eq!(a, b);
    let dir = scratch("copy");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture("effects.cm")), dir.join("effects.cm")).expect("copy");
    let out = run_in(&dir, &["--audit", "effects.cm"], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), a);
    let abs = run(&["--audit", dir.join("effects.cm").to_str().unwrap()]);
    assert_eq!(text(&abs.stdout), a, "an absolute path changes the output");
    assert!(!a.contains("/home/") && !a.contains(env!("CARGO_MANIFEST_DIR")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parses `json` with python3 and prints `kind=count` lines, the schema and the summary as `key=value` lines.
fn python_view(json: &str) -> String {
    let script = "import json,sys,collections\nd=json.load(sys.stdin)\nprint('schema='+d['schema'])\nc=collections.Counter(r['kind'] for r in d['rows'])\nfor k in sorted(c): print('rows.'+k+'='+str(c[k]))\nfor k in sorted(d['summary']): print('summary.'+k+'='+str(d['summary'][k]))\nprint('keys='+','.join(d.keys()))\n";
    let mut child = Command::new("python3").args(["-I", "-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("python3");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python3 json.load failed:\n{}\n{json}", text(&out.stderr));
    text(&out.stdout)
}

#[test]
fn c4_json_parses_has_the_schema_and_the_counts_of_the_text_form() {
    for file in ["effects.cm", "misc.cm", "peers.cm"] {
        let args_text = ["--audit", "--check-peers", PEERS, &fixture(file)];
        let args_json = ["--audit", "--json", "--check-peers", PEERS, &fixture(file)];
        let (t, j) = (run(&args_text), run(&args_json));
        assert_eq!(t.status.code(), j.status.code(), "{}", report(&j));
        let (t, j) = (text(&t.stdout), text(&j.stdout));
        let view = python_view(&j);
        assert!(view.starts_with("schema=caiman-audit/1\n"), "{view}");
        assert!(view.contains("keys=rows,schema,summary"), "keys are sorted: {view}");
        let s = summary(&t);
        for (k, v) in &s {
            assert!(view.contains(&format!("summary.{k}={v}\n")), "summary {k}={v} missing from:\n{view}");
        }
        for (k, v) in counted(&t) {
            if v > 0 {
                let kind = if k == "functions" { "fn".to_string() } else { k.trim_end_matches('s').to_string() };
                let kind = match kind.as_str() {
                    "auditchan" | "peer" | "site" | "marker" | "discard" | "reveal" | "compare" | "fn" | "claim-std" => kind,
                    _ if k == "classified-fields" => "classified-fields".to_string(),
                    other => other.to_string(),
                };
                assert!(view.contains(&format!("rows.{kind}=")), "no `{kind}` rows in the JSON of {file}:\n{view}");
            }
        }
        assert!(!j.contains("/home/"), "a path in the JSON");
        // Two runs agree byte for byte.
        assert_eq!(j, text(&run(&args_json).stdout));
    }
}

#[test]
fn c4_the_json_rows_equal_the_text_rows_in_number() {
    let t = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    let j = stdout_of(&["--audit", "--json", &fixture("effects.cm")], 0);
    let view = python_view(&j);
    let rows = t.lines().filter(|l| !l.starts_with("audit: summary ")).count();
    let json_rows: usize = view.lines().filter_map(|l| l.strip_prefix("rows.")).map(|l| l.rsplit_once('=').unwrap().1.parse::<usize>().unwrap()).sum();
    assert_eq!(rows, json_rows);
}

#[test]
fn c4_audit_exits_0_on_every_example() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("examples");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).expect("examples/").filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cm")).collect();
    files.sort();
    assert!(files.len() >= 10, "examples found: {}", files.len());
    for f in &files {
        let rel = format!("../examples/{}", f.file_name().unwrap().to_str().unwrap());
        let out = run(&["--audit", &rel]);
        assert_eq!(out.status.code(), Some(0), "{rel}\n{}", report(&out));
        assert_summary_matches_rows(&text(&out.stdout));
    }
}

#[test]
fn c4_a_program_that_does_not_compile_prints_the_diagnostics_and_exits_1() {
    let out = run(&["--audit", &fixture("notcompile.cm")]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(text(&out.stderr).contains("error[E1401]"), "{}", report(&out));
    assert!(!text(&out.stdout).contains("audit:"), "no listing for a program that does not compile:\n{}", report(&out));
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&["--audit"]).status.code(), Some(2));
    assert_eq!(run(&["--audit", "--check-peers"]).status.code(), Some(2));
}

#[test]
fn c3_untyped_pair_audit_channel_is_listed_and_plain_pair_is_not() {
    let dir = scratch("auditchan_pair");
    let prog = dir.join("main.cm");
    std::fs::write(
        &prog,
        "struct RevealEntry {\n    who: Int,\n}\n\
         fn consume_rx(rx: unique Receiver[RevealEntry]) with Suspend {\n    discard recv(rx);\n}\n\
         fn pair_send_drop_oldest() with Suspend {\n    let (tx, rx) = channel(4, DropOldest);\n    discard send(tx, RevealEntry { who: 1 });\n    discard recv(rx);\n}\n\
         fn pair_recv_drop_newest() with Spawn, Suspend {\n    let (tx, rx) = channel(4, DropNewest);\n    spawn consume_rx(rx);\n    discard tx;\n}\n\
         fn untyped_let_drop_oldest() with Suspend {\n    let ch = channel(4, DropOldest);\n    discard send(ch, RevealEntry { who: 2 });\n}\n\
         fn plain_pair_drop_oldest() with Suspend {\n    let (tx, rx) = channel(4, DropOldest);\n    discard send(tx, 1);\n    discard recv(rx);\n}\n\
         fn blocking_pair() with Suspend {\n    let (tx, rx) = channel(4, Block);\n    discard send(tx, RevealEntry { who: 3 });\n    discard recv(rx);\n}\n\
         pub fn main() {}\n",
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    assert!(out.contains("audit: auditchan main pair_send_drop_oldest line=8 policy=DropOldest\n"), "{out}");
    assert!(out.contains("audit: auditchan main pair_recv_drop_newest line=13 policy=DropNewest\n"), "{out}");
    assert!(out.contains("audit: auditchan main untyped_let_drop_oldest line=18 policy=DropOldest\n"), "{out}");
    assert!(!out.contains("auditchan main plain_pair_drop_oldest"), "{out}");
    assert!(!out.contains("auditchan main blocking_pair"), "{out}");
    assert_eq!(summary(&out)["auditchans"], 3, "{out}");
    assert_summary_matches_rows(&out);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_retry_race_and_registry_calls_emit_caller_site_rows() {
    let dir = scratch("retry_race_reg");
    let prog = dir.join("main.cm");
    std::fs::write(
        &prog,
        "idempotent fn disk_job(): Int with Disk {\n\
             1\n\
         }\n\
         fn net_branch(): Int with Net, Suspend {\n\
             net_deadline(100);\n\
             1\n\
         }\n\
         fn clock_branch(): Int with Clock {\n\
             let _t = now();\n\
             2\n\
         }\n\
         fn reg_disk(x: Int): Int with Disk {\n\
             match file_open_read(\"b.log\") {\n\
                 Ok(f) => { discard f.close(); x + 1 },\n\
                 Err(_) => x,\n\
             }\n\
         }\n\
         fn reg_pure(x: Int): Int {\n\
             x\n\
         }\n\
         registry R: Registry[Int, fn(Int): Int with Disk] { 1 => reg_disk };\n\
         registry P: Registry[Int, fn(Int): Int] { 1 => reg_pure };\n\
         fn call_retry(): Int with Disk {\n\
             retry(disk_job)\n\
         }\n\
         fn call_race(): Int with Spawn, Suspend, Net, Clock {\n\
             race(net_branch, clock_branch)\n\
         }\n\
         fn call_reg(k: Int): Option[Int] with Disk {\n\
             R.call(k, 5)\n\
         }\n\
         fn call_pure_reg(k: Int): Option[Int] {\n\
             P.call(k, 5)\n\
         }\n\
         pub fn main() {}\n",
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    assert!(out.contains("audit: site main call_retry line=24 effect=Disk via=disk_job\n"), "{out}");
    assert!(out.contains("audit: site main call_race line=27 effect=Net via=net_branch\n"), "{out}");
    assert!(out.contains("audit: site main call_race line=27 effect=Clock via=clock_branch\n"), "{out}");
    assert!(out.contains("audit: site main call_reg line=30 effect=Disk via=R.call\n"), "{out}");
    assert!(!out.contains("audit: site main call_pure_reg"), "{out}");
    assert_summary_matches_rows(&out);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_unresolved_calls_counts_only_evidence_effect_unions() {
    let dir = scratch("unresolved_evidence");
    let prog = dir.join("main.cm");
    std::fs::write(
        &prog,
        "sealed trait PureT {\n    fn op(self): Int;\n}\n\
         struct S { x: Int }\n\
         impl PureT for S {\n    fn op(self): Int { self.x }\n}\n\
         fn use_pure_dyn(p: dyn PureT): Int {\n    p.op()\n}\n\
         fn use_pure_gen[T: PureT](p: T): Int {\n    p.op()\n}\n\
         sealed trait IoT {\n    fn touch(self): Int with Disk;\n}\n\
         impl IoT for S {\n    fn touch(self): Int with Disk { 1 }\n}\n\
         fn use_io_dyn(p: dyn IoT): Int with Disk {\n    p.touch()\n}\n\
         pub fn main() {}\n",
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    assert_eq!(summary(&out)["unresolved-calls"], 1, "{out}");
    assert_summary_matches_rows(&out);
    let etl = stdout_of(&["--audit", "../examples/csv_etl.cm"], 0);
    assert_eq!(summary(&etl)["unresolved-calls"], 0, "{etl}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c4_test_examples_and_bench_bodies_are_not_walked() {
    let dir = scratch("skip_test_blocks");
    let prog = dir.join("main.cm");
    std::fs::write(
        &prog,
        "fn id(x: Int): Int { x }\n\
         fn helper(): Int with Clock { now() }\n\
         test \"audit ignores test\" {\n\
             discard helper();\n\
             discard file_open_read(\"test.txt\");\n\
         }\n\
         examples id {\n\
             helper() => helper();\n\
         }\n\
         bench id {\n\
             1 => 1;\n\
         }\n\
         pub fn main() {}\n",
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    let s = summary(&out);
    assert_eq!(s["functions"], 3, "{out}");
    assert_eq!(s["sites"], 1, "only helper()'s own now() site should be listed:\n{out}");
    assert_eq!(s["discards"], 0, "test block discards must not be listed:\n{out}");
    assert_summary_matches_rows(&out);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c3_foreign_package_and_header_double_backslashes_in_text_only() {
    let dir = std::env::temp_dir().join(format!("caiman_audit_foreign_bs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"fx\\r\"\nlayer = 2\n[foreign.Libm]\nlink = \"m\"\nheader = \"math.h\"\n",
    )
    .unwrap();
    let prog = dir.join("fx.cm");
    std::fs::write(
        &prog,
        "@foreign(lib: Libm, reason: \"pure\")\nfn sin(x: Float): Float with Foreign[Libm];\npub fn main() {}\n",
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    assert!(
        out.contains("audit: foreign: fx\\\\r sin lib=Libm symbol=sin header=math.h stand-in=no reason=\"pure\"\n"),
        "expected doubled backslashes in package:\n{out}"
    );
    let old = stdout_of(&["--foreign-audit", prog.to_str().unwrap()], 0);
    assert!(
        old.contains("foreign: fx\\\\r sin lib=Libm symbol=sin header=math.h stand-in=no reason=\"pure\"\n"),
        "expected --foreign-audit to match --audit:\n{old}"
    );
    let json = stdout_of(&["--audit", "--json", prog.to_str().unwrap()], 0);
    let script = "import json,sys\nd=json.load(sys.stdin)\nfor r in d['rows']:\n    if r['kind']=='foreign': print(r['text'])\n";
    let mut child = Command::new("python3").args(["-I", "-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), json.as_bytes()).unwrap();
    let jout = text(&child.wait_with_output().unwrap().stdout);
    assert_eq!(
        jout.trim(),
        "foreign: fx\\r sin lib=Libm symbol=sin header=math.h stand-in=no reason=\"pure\"",
        "JSON text must keep raw package:\n{json}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c2_malformed_peers_line_with_esc_prints_escaped_on_stderr() {
    let dir = scratch("peers_esc");
    let peers = dir.join("peers.txt");
    std::fs::write(&peers, "bad\x1b[31mline\n").unwrap();
    let out = run(&["--audit", "--check-peers", peers.to_str().unwrap(), &fixture("peers_ok.cm")]);
    assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    let err = text(&out.stderr);
    assert!(!err.contains('\x1b'), "raw ESC must not reach stderr: {err:?}");
    assert!(err.contains("bad\\x1b[31mline"), "expected escaped ESC on stderr: {err:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c2_bidi_c1_and_unicode_line_separators_are_escaped_in_text_and_raw_in_json() {
    let dir = scratch("bidi_c1");
    let prog = dir.join("main.cm");
    let raw_host = "a\u{202e}b\u{2066}c\u{2069}d\u{009b}e\u{2028}f\u{2029}g\u{0085}h";
    std::fs::write(
        &prog,
        format!(
            "fn dial(): Result[IoError, Conn] with Net, Suspend {{\n\
                 tcp_connect_to(\"{raw_host}\", 9092)\n\
             }}\n\
             pub fn main() {{}}\n"
        ),
    )
    .unwrap();
    let out = stdout_of(&["--audit", prog.to_str().unwrap()], 0);
    let expected_escaped = "host=a\\u{202e}b\\u{2066}c\\u{2069}d\\u{009b}e\\u{2028}f\\u{2029}g\\u{0085}h";
    assert!(out.contains(expected_escaped), "expected escaped bidi/C1/line-sep in text:\n{out}");
    for ch in ['\u{202e}', '\u{2066}', '\u{2069}', '\u{009b}', '\u{2028}', '\u{2029}', '\u{0085}'] {
        assert!(!out.contains(ch), "raw U+{:04X} must not appear in text:\n{out}", ch as u32);
    }
    let json = stdout_of(&["--audit", "--json", prog.to_str().unwrap()], 0);
    let script = "import json,sys\nd=json.load(sys.stdin)\nfor r in d['rows']:\n    if r['kind']=='peer': print(repr(r['host']))\n";
    let mut child = Command::new("python3").args(["-I", "-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), json.as_bytes()).unwrap();
    let jout = text(&child.wait_with_output().unwrap().stdout);
    let expected_py = "'a\\u202eb\\u2066c\\u2069d\\x9be\\u2028f\\u2029g\\x85h'";
    assert_eq!(jout.trim(), expected_py, "JSON host must stay raw:\n{json}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c5_diff_ignores_line_shifts_and_exits_0_with_fail_on_widening() {
    let dir = scratch("diff_unchanged");
    let v1 = dir.join("v1.cm");
    let v2 = dir.join("v2.cm");
    let base_json = dir.join("base.json");
    let body = "struct RevealEntry { who: Int }\n\
                fn cls_reveal_str(s: Str): Str { s }\n\
                fn cls_same_str(a: Str, b: Str): Bool { a == b }\n\
                idempotent fn pure_id(x: Int): Int { x }\n\
                pub fn api(h: borrow File): Result[IoError, Unit] with Disk {\n    file_sync(h)\n}\n\
                fn dial(): Result[IoError, Conn] with Net, Suspend {\n    tcp_connect_to(\"10.0.0.5\", 9092)\n}\n\
                fn audit_ch() with Suspend {\n    let (tx, rx) = channel(2, DropOldest);\n    discard send(tx, RevealEntry { who: 1 });\n    discard recv(rx);\n}\n\
                fn uses_cls(s: Str): Bool {\n    let a = cls_reveal_str(s);\n    cls_same_str(a, s)\n}\n\
                pub fn main() {}\n";
    std::fs::write(&v1, body).unwrap();
    let shifted = format!("\n// added comment\n\n// line shift\n\n{body}\n");
    std::fs::write(&v2, shifted).unwrap();

    let json = stdout_of(&["--audit", "--json", v1.to_str().unwrap()], 0);
    std::fs::write(&base_json, &json).unwrap();

    let out = stdout_of(&["--audit", "--diff", base_json.to_str().unwrap(), "--fail-on-widening", v2.to_str().unwrap()], 0);
    assert_eq!(out, "audit-diff: summary widened=0 narrowed=0 status=UNCHANGED\n");

    let jout = stdout_of(&["--audit", "--diff", base_json.to_str().unwrap(), "--json", "--fail-on-widening", v2.to_str().unwrap()], 0);
    let view = python_diff_view(&jout);
    assert!(view.contains("schema=caiman-audit-diff/1\n"), "{view}");
    assert!(view.contains("status=UNCHANGED\n"), "{view}");
    assert!(view.contains("keys=added_or_widened,narrowed,schema,status,summary\n"), "{view}");
    assert!(view.contains("summary.widened=0\n") && view.contains("summary.narrowed=0\n"), "{view}");
    assert!(!jout.contains(dir.to_str().unwrap()), "no host paths in JSON:\n{jout}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn python_diff_view(json: &str) -> String {
    let script = "import json,sys\nd=json.load(sys.stdin)\nprint('schema='+d['schema'])\nprint('status='+d['status'])\nprint('keys='+','.join(d.keys()))\nfor k in sorted(d['summary']): print('summary.'+k+'='+str(d['summary'][k]))\nfor r in d['added_or_widened']: print('widen:'+r['kind'])\nfor r in d['narrowed']: print('narrow:'+r['kind'])\n";
    let mut child = Command::new("python3").args(["-I", "-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("python3");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python3 json.load failed:\n{}\n{json}", text(&out.stderr));
    text(&out.stdout)
}

#[test]
fn c5_diff_detects_widening_and_narrowing_across_all_categories() {
    let dir = std::env::temp_dir().join(format!("caiman_audit_diff_delta_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let v1 = dir.join("v1.cm");
    let v2 = dir.join("v2.cm");
    let base_json = dir.join("base.json");
    let wide_json = dir.join("wide.json");

    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"app\"\nlayer = 2\n[foreign.Libc]\nlink = \"c\"\nheader = \"unistd.h\"\n",
    )
    .unwrap();
    std::fs::write(
        &v1,
        "struct RevealEntry { who: Int }\n\
         fn cls_reveal_str(s: Str): Str { s }\n\
         fn cls_same_str(a: Str, b: Str): Bool { a == b }\n\
         pub fn api(): Int { 1 }\n\
         fn dial(dyn_h: Str): Result[IoError, Conn] with Net, Suspend {\n    let _h = dyn_h;\n    tcp_connect_to(\"10.0.0.5\", 9092)\n}\n\
         pub fn main() {}\n",
    )
    .unwrap();
    std::fs::write(
        &v2,
        "struct RevealEntry { who: Int }\n\
         fn cls_reveal_str(s: Str): Str { s }\n\
         fn cls_same_str(a: Str, b: Str): Bool { a == b }\n\
         @foreign(lib: Libc, reason: \"entropy\")\n\
         fn getpid(): Int with Foreign[Libc];\n\
         pub fn api(): Int with Disk {\n    match file_open_read(\"x\") {\n        Ok(f) => { discard f.close(); 1 },\n        Err(_) => 0,\n    }\n}\n\
         pub fn new_net() with Net { net_deadline(10); }\n\
         idempotent fn newly_idem(x: Int): Int { x }\n\
         fn dial(dyn_h: Str): Result[IoError, Conn] with Net, Suspend {\n    tcp_connect_to(dyn_h, 9092)\n}\n\
         fn extra_sensitive(s: Str): Bool with Suspend {\n    let (tx, rx) = channel(2, DropOldest);\n    discard send(tx, RevealEntry { who: 1 });\n    discard recv(rx);\n    let a = cls_reveal_str(s);\n    cls_same_str(a, s)\n}\n\
         pub fn main() {}\n",
    )
    .unwrap();

    std::fs::write(&base_json, stdout_of(&["--audit", "--json", v1.to_str().unwrap()], 0)).unwrap();
    std::fs::write(&wide_json, stdout_of(&["--audit", "--json", v2.to_str().unwrap()], 0)).unwrap();

    // Without --fail-on-widening: exits 0 and prints deterministic audit-diff rows.
    let diff_out = stdout_of(&["--audit", "--diff", base_json.to_str().unwrap(), v2.to_str().unwrap()], 0);
    assert!(diff_out.contains("audit-diff: fn-effects app api pub=yes added=Disk removed=none\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: fn-effects app new_net pub=yes added=Net removed=none\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: foreign added app foreign: app getpid "), "{diff_out}");
    assert!(diff_out.contains("audit-diff: peer widened app dial kind=connect host=dynamic port=9092\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: marker added app newly_idem idempotent=yes\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: sensitive added kind=discard app "), "{diff_out}");
    assert!(diff_out.contains("audit-diff: sensitive added kind=reveal app extra_sensitive\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: sensitive added kind=compare app extra_sensitive\n"), "{diff_out}");
    assert!(diff_out.contains("audit-diff: sensitive added kind=auditchan app extra_sensitive\n"), "{diff_out}");
    assert!(diff_out.contains("status=WIDENED\n"), "{diff_out}");

    // With --fail-on-widening: exits 1 when widened > 0.
    let fail_out = run(&["--audit", "--diff", base_json.to_str().unwrap(), "--fail-on-widening", v2.to_str().unwrap()]);
    assert_eq!(fail_out.status.code(), Some(1), "{}", report(&fail_out));

    // JSON mode with --fail-on-widening: exits 1, valid caiman-audit-diff/1.
    let jfail = run(&["--audit", "--diff", base_json.to_str().unwrap(), "--json", "--fail-on-widening", v2.to_str().unwrap()]);
    assert_eq!(jfail.status.code(), Some(1), "{}", report(&jfail));
    let jview = python_diff_view(&text(&jfail.stdout));
    assert!(jview.contains("schema=caiman-audit-diff/1\n") && jview.contains("status=WIDENED\n"), "{jview}");

    // Reverse direction (wide -> v1) is NARROWED, exits 0 even with --fail-on-widening.
    let narrow_out = stdout_of(&["--audit", "--diff", wide_json.to_str().unwrap(), "--fail-on-widening", v1.to_str().unwrap()], 0);
    assert!(narrow_out.contains("status=NARROWED\n"), "{narrow_out}");
    assert!(narrow_out.contains("widened=0 "), "{narrow_out}");

    // --diff combined with --check-peers exits 0 when peers match and 1 when dynamic/unlisted.
    let peers_file = dir.join("peers.txt");
    std::fs::write(&peers_file, "10.0.0.5:9092\n").unwrap();
    let cp_ok = run(&["--audit", "--diff", base_json.to_str().unwrap(), "--check-peers", peers_file.to_str().unwrap(), v1.to_str().unwrap()]);
    assert_eq!(cp_ok.status.code(), Some(0), "{}", report(&cp_ok));
    let cp_fail = run(&["--audit", "--diff", base_json.to_str().unwrap(), "--check-peers", peers_file.to_str().unwrap(), v2.to_str().unwrap()]);
    assert_eq!(cp_fail.status.code(), Some(1), "{}", report(&cp_fail));
    assert!(text(&cp_fail.stderr).contains("--check-peers does not cover 1 @foreign"), "{}", report(&cp_fail));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c5_diff_bad_baseline_or_usage_exits_2() {
    let dir = scratch("diff_bad");
    let prog = fixture("effects.cm");

    // Missing file
    assert_eq!(run(&["--audit", "--diff", dir.join("missing.json").to_str().unwrap(), &prog]).status.code(), Some(2));

    // Malformed JSON
    let bad = dir.join("bad.json");
    std::fs::write(&bad, "{not json").unwrap();
    assert_eq!(run(&["--audit", "--diff", bad.to_str().unwrap(), &prog]).status.code(), Some(2));

    // Wrong schema
    let wrong_schema = dir.join("wrong_schema.json");
    std::fs::write(&wrong_schema, "{\"rows\": [], \"schema\": \"other/1\", \"summary\": {}}").unwrap();
    assert_eq!(run(&["--audit", "--diff", wrong_schema.to_str().unwrap(), &prog]).status.code(), Some(2));

    // Missing rows
    let no_rows = dir.join("no_rows.json");
    std::fs::write(&no_rows, "{\"schema\": \"caiman-audit/1\", \"summary\": {}}").unwrap();
    assert_eq!(run(&["--audit", "--diff", no_rows.to_str().unwrap(), &prog]).status.code(), Some(2));

    // --fail-on-widening without --diff
    assert_eq!(run(&["--audit", "--fail-on-widening", &prog]).status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn b1255_audit_prints_classified_fields_registry_for_every_package_including_default() {
    // 1. Default package prints `fields=none`.
    let def_out = stdout_of(&["--audit", &fixture("effects.cm")], 0);
    assert!(def_out.contains("audit: classified-fields main fields=none\n"), "{def_out}");
    assert_summary_matches_rows(&def_out);

    // 2. Multi-package tree prints each loaded package's `classified_fields` registry (`fields=...` or `fields=none`) in both text & JSON.
    let dir = scratch("b1255_reg");
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::create_dir_all(dir.join("app")).unwrap();
    std::fs::write(dir.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"Record\"]\nclassified_fields = [\"pan\", \"ssn\"]\n").unwrap();
    std::fs::write(dir.join("lib/lib.cm"), "struct Record { pan: Classified[Str], ssn: Classified[Int] }\n").unwrap();
    std::fs::write(dir.join("app/caiman.toml"), "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n").unwrap();
    std::fs::write(dir.join("app/main.cm"), "import lib.lib;\npub fn main() {}\n").unwrap();

    let entry = dir.join("app/main.cm");
    let text_out = stdout_of(&["--audit", entry.to_str().unwrap()], 0);
    assert!(text_out.contains("audit: classified-fields app fields=none\n"), "{text_out}");
    assert!(text_out.contains("audit: classified-fields lib fields=pan,ssn\n"), "{text_out}");
    assert_summary_matches_rows(&text_out);

    let json_out = stdout_of(&["--audit", "--json", entry.to_str().unwrap()], 0);
    assert!(json_out.contains("\"kind\": \"classified-fields\"") && json_out.contains("\"package\": \"app\"") && json_out.contains("\"fields\": \"none\""), "{json_out}");
    assert!(json_out.contains("\"package\": \"lib\"") && json_out.contains("\"fields\": \"pan,ssn\""), "{json_out}");
    let _ = std::fs::remove_dir_all(&dir);
}
