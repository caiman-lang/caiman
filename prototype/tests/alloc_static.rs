//! Lane 019: the static allocation-site report (`caiman-proto --emit-allocs`, allocs.rs) and its Python tool.
//!
//! Checks: every kind appears in a pinned corpus program; the output is deterministic and the ids are stable;
//! the flag does not change `--emit-c` and the C text carries no site ids; the report's frame classification
//! equals the state machines `cgen.rs` generates, on every corpus program that emits; the broker's per-request
//! frame sites match PROFILE_B4 and PROFILE_B5a; lever and hot-path flags on small programs (each with a
//! negative case); include expansion maps back to the included file; `tools/test_alloc_report.py` passes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn run(args: &[&str]) -> (bool, String, String) {
    run_env(args, &[])
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> (bool, String, String) {
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").envs(env.iter().copied()).args(args).current_dir(root()).output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string())
}

fn allocs_json(path: &str) -> String {
    let (ok, out, err) = run(&["--emit-allocs", "--json", path]);
    assert!(ok, "{}: {}", path, err);
    out
}

/// The site lines of the JSON output (one site per line).
fn site_lines(json: &str) -> Vec<String> {
    json.lines().filter(|l| l.trim_start().starts_with("{\"id\"")).map(|l| l.to_string()).collect()
}

fn has(line: &str, field: &str) -> bool {
    line.contains(field)
}

fn corpus() -> Vec<PathBuf> {
    let mut v = Vec::new();
    for d in ["prototype/tests/programs", "prototype/tests/std", "prototype/examples", "broker", "bench/kernels/k1", "bench/kernels/k2", "bench/kernels/k3", "bench/kernels/k4"] {
        let mut files: Vec<PathBuf> = fs::read_dir(root().join(d))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map_or(false, |x| x == "cm"))
            .collect();
        files.sort();
        v.extend(files);
    }
    v
}

fn tmp_program(name: &str, src: &str) -> String {
    let dir = std::env::temp_dir().join(format!("caiman_alloc_static_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}.cm", name));
    fs::write(&p, src).unwrap();
    p.to_string_lossy().to_string()
}

#[test]
fn every_kind_has_a_pinned_test_program() {
    let pinned = [
        ("bytes_new", "bench/kernels/k1/kernel.cm"),
        ("bytes_with_cap", "bench/kernels/k1/kernel_std.cm"),
        ("bytes_from_str", "bench/kernels/k1/kernel_std.cm"),
        ("bytes_grow", "prototype/tests/programs/growbytes_2_ok_grows_past_cap.cm"),
        ("bytes_copy", "prototype/tests/programs/bytes_3_ok_copy_and_eq.cm"),
        ("host_read", "broker/broker.cm"),
        ("host_write", "broker/broker.cm"),
        ("arena", "prototype/tests/programs/arena_budget_1_ok_under_budget.cm"),
        ("arena_bytes", "prototype/tests/programs/arena_budget_5_run_bytes_in_loop.cm"),
        ("arena_value", "prototype/tests/programs/arena_budget_1_ok_under_budget.cm"),
        ("frame", "prototype/tests/programs/cgen_s17_spawn_chain.cm"),
        ("task", "prototype/tests/programs/cgen_s17_spawn_chain.cm"),
        ("box", "prototype/tests/programs/cell_display.cm"),
        ("chan", "prototype/tests/programs/rule_tests_chn_3_ok_channel_pair_binds_both_ends.cm"),
        ("int_str", "prototype/tests/programs/conv_1_ok_parse_int_and_int_str.cm"),
        ("str_cat", "prototype/tests/programs/strcat193_1_shapes.cm"),
        ("own", "prototype/tests/programs/cgen_s8_misc.cm"),
        ("convert", "prototype/tests/programs/types_decl_tests_res_3_convert_method_runs_at_question_mark.cm"),
        ("decode", "prototype/tests/programs/decode_edges.cm"),
    ];
    for (kind, prog) in pinned {
        let json = allocs_json(prog);
        let needle = format!("\"kind\": \"{}\"", kind);
        assert!(site_lines(&json).iter().any(|l| has(l, &needle)), "{} has no {} site", prog, kind);
    }
    // The pinned list names every kind of the schema.
    let spec = fs::read_to_string(root().join("docs/spec/ALLOC_REPORT_SPEC.md")).unwrap();
    for (kind, _) in pinned {
        assert!(spec.contains(&format!("`{}`", kind)), "spec lacks kind {}", kind);
    }
}

#[test]
fn output_is_deterministic_and_ids_stable_on_the_whole_corpus() {
    let mut ok = 0;
    for p in corpus() {
        let path = p.to_string_lossy().to_string();
        let (emits, _, _) = run(&["--emit-c", &path, "-o", "/dev/null"]);
        let (a_ok, a, _) = run(&["--emit-allocs", &path]);
        // The report works exactly where the front end passes (the same programs emit C, bar backend limits).
        if !a_ok {
            assert!(!emits, "{}: emit-c works but emit-allocs fails", path);
            continue;
        }
        let (_, b, _) = run(&["--emit-allocs", &path]);
        assert_eq!(a, b, "{}: not deterministic", path);
        let (_, j1, _) = run(&["--emit-allocs", "--json", &path]);
        let (_, j2, _) = run(&["--emit-allocs", "--json", &path]);
        assert_eq!(j1, j2);
        // ids are unique inside a program
        let mut ids: Vec<String> = site_lines(&j1).iter().map(|l| l.split('"').nth(3).unwrap().to_string()).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(n, ids.len(), "{}: duplicate site ids", path);
        ok += 1;
    }
    assert!(ok >= 280, "only {} corpus programs reported", ok);
}

#[test]
fn emit_c_is_unchanged_and_carries_no_site_ids() {
    for prog in ["broker/broker.cm", "bench/kernels/k3/kernel.cm", "prototype/tests/programs/arena_budget_1_ok_under_budget.cm"] {
        let (ok1, c1, e1) = run(&["--emit-c", prog]);
        assert!(ok1, "{}", e1);
        let _ = allocs_json(prog);
        let (_, c2, _) = run(&["--emit-c", prog]);
        assert_eq!(c1, c2);
        assert!(!c1.contains("CAIMAN_SITE"), "site ids must not reach the C text yet");
    }
}

/// The frames the report predicts are the state machines cgen.rs generates: a function has `<module>__<fn>_new` in
/// the C text (lane 051 names) if and only if the report says `"frame": true` for that function.
#[test]
fn frame_classification_equals_cgen() {
    let mut checked = 0;
    for p in corpus() {
        let path = p.to_string_lossy().to_string();
        // Lane 192 (A5): the report lists every function, so the C is emitted with tree shaking off (an unreached imported
        // function is not emitted by default and would have no frame to compare).
        let (emits, c, _) = run_env(&["--emit-c", &path], &[("CAIMAN_TREE_SHAKE", "0")]);
        if !emits {
            continue;
        }
        let json = allocs_json(&path);
        // The ids of the state-machine frames: `<id>_frame* <id>_new(` at the start of a line.
        let frames: Vec<String> = c.lines().filter_map(|l| l.split_once("_frame* ").and_then(|(id, rest)| rest.starts_with(id).then(|| id.to_string()))).collect();
        let fn_lines: Vec<&str> = json.lines().filter(|l| l.trim_start().starts_with("{\"name\"")).collect();
        for (i, l) in fn_lines.iter().enumerate() {
            let report_says = l.contains("\"frame\": true");
            let name = l.split("\"name\": \"").nth(1).and_then(|r| r.split('"').next()).expect("function name");
            // cgen names a function `on_unwind[Link]` as `on_unwind_Link`: other characters become one `_`.
            let name: String = name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("_");
            let name = name.as_str();
            let cgen_says = frames.iter().any(|id| id.split_once("__").map_or(false, |(_, f)| f == name || (f.len() == name.len() + 8 && f.starts_with(name) && f[name.len()..].starts_with("__i"))));
            assert_eq!(report_says, cgen_says, "{}: function {} ({})", path, i, l);
        }
        checked += 1;
    }
    assert!(checked >= 250, "only {} programs compared", checked);
}

/// C3: the broker's Produce path has the four frame sites that PROFILE_B4 counts (frames by call 4.0) and the
/// one `bytes_new(0)` that is its fifth allocation in PROFILE_B5a; the index growth `bytes_new` in `owner` is a
/// rare branch, not a per-request site.
#[test]
fn broker_produce_path_matches_the_profile() {
    let json = allocs_json("broker/broker.cm");
    let sites = site_lines(&json);
    let frame = |func: &str, callee: &str| sites.iter().any(|l| has(l, "\"kind\": \"frame\"") && has(l, &format!("\"function\": \"{}\"", func)) && has(l, &format!("\"callee\": \"{}\"", callee)));
    assert!(frame("serve", "handle"));
    assert!(frame("handle", "produce_body"));
    assert!(frame("produce_body", "call"));
    assert!(frame("serve", "write_all"));
    // Fetch (PROFILE_B4: 5.0 frames by call): handle, fetch_body, two calls to the owner, send_segs.
    assert!(frame("handle", "fetch_body"));
    assert!(frame("serve", "send_segs"));
    assert_eq!(sites.iter().filter(|l| has(l, "\"function\": \"fetch_body\"") && has(l, "\"callee\": \"call\"")).count(), 2);
    // The Bytes of a Produce: the empty buffer handed to the owner.
    assert!(sites.iter().any(|l| has(l, "\"kind\": \"bytes_new\"") && has(l, "\"function\": \"produce_body\"") && has(l, "\"size\": 0")));
}

#[test]
fn include_expansion_maps_back_to_the_included_file() {
    let json = allocs_json("broker/broker_std.cm");
    let sites = site_lines(&json);
    assert!(sites.iter().any(|l| has(l, "\"file\": \"std/")), "no site attributed to a std/ file");
    assert!(sites.iter().any(|l| has(l, "\"package\": \"std\"")));
    assert!(sites.iter().any(|l| has(l, "\"file\": \"broker/broker_std.cm\"")));
    // The line is a line of that file.
    for l in sites.iter().filter(|l| has(l, "\"file\": \"std/data.cm\"")) {
        let line: usize = l.split("\"line\": ").nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
        let n = fs::read_to_string(root().join("std/data.cm")).unwrap().lines().count();
        assert!(line >= 1 && line <= n);
    }
}

fn kinds_with<'a>(sites: &'a [String], kind: &str) -> Vec<&'a String> {
    sites.iter().filter(|l| has(l, &format!("\"kind\": \"{}\"", kind))).collect()
}

#[test]
fn hoist_reuse_lever_positive_and_negative() {
    let pos = tmp_program(
        "hoist_pos",
        "pub fn main() {\n    var i = 0;\n    while i < 3 {\n        var b = bytes_new(64);\n        bytes_put_be(b, 0, 1, i);\n        print(bytes_get_be(b, 0, 1));\n        i = i + 1;\n    }\n}\n",
    );
    let s = site_lines(&allocs_json(&pos));
    let b = kinds_with(&s, "bytes_new");
    assert_eq!(b.len(), 1);
    assert!(has(b[0], "\"loop_depth\": 1") && has(b[0], "\"size\": 64") && has(b[0], "hoist_reuse") && has(b[0], "with_cap"), "{}", b[0]);

    let neg = tmp_program(
        "hoist_neg",
        "pub fn main() {\n    var i = 0;\n    while i < 3 {\n        var b = bytes_new(i + 1);\n        bytes_put_be(b, 0, 1, i);\n        print(bytes_get_be(b, 0, 1));\n        i = i + 1;\n    }\n}\n",
    );
    let s = site_lines(&allocs_json(&neg));
    let b = kinds_with(&s, "bytes_new");
    assert!(!has(b[0], "hoist_reuse"), "size depends on the loop variable: {}", b[0]);

    let cold = tmp_program("hoist_cold", "pub fn main() {\n    var b = bytes_new(64);\n    bytes_put_be(b, 0, 1, 1);\n    print(bytes_get_be(b, 0, 1));\n}\n");
    let s = site_lines(&allocs_json(&cold));
    let b = kinds_with(&s, "bytes_new");
    assert!(!has(b[0], "hoist_reuse") && has(b[0], "\"hot\": false"), "{}", b[0]);
}

#[test]
fn slice_lever_positive_and_negative() {
    let pos = tmp_program(
        "slice_pos",
        "pub fn main() {\n    var src = bytes_new(8);\n    bytes_put_be(src, 0, 4, 7);\n    var b = bytes_new(4);\n    bytes_copy(b, 0, src, 0, 4);\n    print(bytes_get_be(b, 0, 4));\n}\n",
    );
    let s = site_lines(&allocs_json(&pos));
    let b: Vec<_> = kinds_with(&s, "bytes_new").into_iter().filter(|l| has(l, "\"size\": 4")).collect();
    assert_eq!(b.len(), 1);
    assert!(has(b[0], "\"slice\""), "{}", b[0]);

    // Written again after the copy: not a pure copy-then-read, so no slice lever.
    let neg = tmp_program(
        "slice_neg",
        "pub fn main() {\n    var src = bytes_new(8);\n    var b = bytes_new(4);\n    bytes_copy(b, 0, src, 0, 4);\n    bytes_put_be(b, 0, 1, 9);\n    print(bytes_get_be(b, 0, 4));\n}\n",
    );
    let s = site_lines(&allocs_json(&neg));
    let b: Vec<_> = kinds_with(&s, "bytes_new").into_iter().filter(|l| has(l, "\"size\": 4")).collect();
    assert!(!has(b[0], "\"slice\""), "{}", b[0]);
}

#[test]
fn with_cap_lever_suppresses_scattered_offsets_and_keeps_sequential() {
    // Non-sequential / scattered offsets would hit R-BYT-1's hole error (growbytes_5) under bytes_with_cap(n).
    for (name, src) in [
        ("with_cap_set_hole", "pub fn main() {\n    var b = bytes_new(16);\n    bytes_set(b, 4, 1);\n    print(bytes_get(b, 0));\n}\n"),
        ("with_cap_put_be_hole", "pub fn main() {\n    var b = bytes_new(16);\n    bytes_put_be(b, 4, 4, 1);\n    bytes_put_be(b, 0, 4, 2);\n    print(bytes_get_be(b, 0, 4));\n}\n"),
        ("with_cap_put_i32_gap", "pub fn main() {\n    var b = bytes_new(16);\n    bytes_put_be(b, 0, 2, 1);\n    bytes_put_i32(b, 4, 2);\n    print(bytes_get_be(b, 0, 4));\n}\n"),
        ("with_cap_copy_hole", "pub fn main() {\n    var src = bytes_new(8);\n    var b = bytes_new(16);\n    bytes_copy(b, 4, src, 0, 4);\n    print(bytes_get(b, 0));\n}\n"),
        ("with_cap_dyn_off", "pub fn main() {\n    var b = bytes_new(16);\n    var i = 0;\n    while i < 4 {\n        bytes_set(b, i * 2, 1);\n        i = i + 1;\n    }\n    print(bytes_get(b, 0));\n}\n"),
    ] {
        let p = tmp_program(name, src);
        let s = site_lines(&allocs_json(&p));
        let b: Vec<_> = kinds_with(&s, "bytes_new").into_iter().filter(|l| has(l, "\"size\": 16")).collect();
        assert_eq!(b.len(), 1, "{}: {:?}", name, s);
        assert!(!has(b[0], "\"with_cap\""), "{}: false positive with_cap in {}", name, b[0]);
    }

    // Sequential writes from offset 0 and pushes never leave a hole, so with_cap stays valid.
    for (name, src) in [
        ("with_cap_seq", "pub fn main() {\n    var b = bytes_new(16);\n    bytes_put_be(b, 0, 4, 1);\n    bytes_put_be(b, 4, 4, 2);\n    bytes_set(b, 8, 3);\n    print(bytes_get_be(b, 0, 4));\n}\n"),
        ("with_cap_push", "pub fn main() {\n    var b = bytes_new(16);\n    bytes_push_be(b, 4, 1);\n    bytes_put_be(b, 4, 4, 2);\n    print(bytes_get_be(b, 0, 4));\n}\n"),
    ] {
        let p = tmp_program(name, src);
        let s = site_lines(&allocs_json(&p));
        let b = kinds_with(&s, "bytes_new");
        assert_eq!(b.len(), 1, "{}: {:?}", name, s);
        assert!(has(b[0], "\"with_cap\""), "{}: missing with_cap in {}", name, b[0]);
    }
}

#[test]
fn slice_lever_negative_when_the_copy_is_moved_into_another_name() {
    // The index-growth idiom: copy into a bigger buffer, then keep the new one. A view would be wrong.
    let src = "pub fn main() {\n    var old = bytes_new(8);\n    var nb = bytes_new(16);\n    bytes_copy(nb, 0, old, 0, 8);\n    old = nb;\n    print(bytes_len(old))\n}\n";
    let p = tmp_program("slice_moved", src);
    let s = site_lines(&allocs_json(&p));
    let b: Vec<_> = kinds_with(&s, "bytes_new").into_iter().filter(|l| has(l, "\"size\": 16")).collect();
    assert_eq!(b.len(), 1);
    assert!(!has(b[0], "\"slice\""), "{}", b[0]);
}

#[test]
fn hot_path_flags_loop_call_and_spawn() {
    let src = "\
fn in_loop(): Int {\n    let b = bytes_new(8);\n    bytes_len(b)\n}\n\
fn once(): Int {\n    let b = bytes_new(16);\n    bytes_len(b)\n}\n\
fn worker(): Int {\n    let b = bytes_new(32);\n    bytes_len(b)\n}\n\
pub fn main() with Spawn, Suspend {\n    let a = once();\n    var i = 0;\n    while i < 2 {\n        let n = in_loop();\n        i = i + 1;\n    }\n    let h = spawn worker();\n    let r = h.join();\n    print(a)\n}\n";
    let p = tmp_program("hot_flags", src);
    let s = site_lines(&allocs_json(&p));
    let by_size = |n: u32| -> String { kinds_with(&s, "bytes_new").into_iter().find(|l| has(l, &format!("\"size\": {}", n))).unwrap().clone() };
    assert!(has(&by_size(8), "\"called_in_loop\": true") && has(&by_size(8), "\"hot\": true"));
    assert!(has(&by_size(16), "\"called_in_loop\": false") && has(&by_size(16), "\"riverflow\": false") && has(&by_size(16), "\"hot\": false"));
    assert!(has(&by_size(32), "\"riverflow\": true") && has(&by_size(32), "\"hot\": true"));
}

#[test]
fn ordinal_separates_two_sites_of_one_line() {
    let src = "pub fn main() {\n    let a = bytes_new(1); let b = bytes_new(2);\n    print(bytes_len(a) + bytes_len(b))\n}\n";
    let p = tmp_program("ordinal", src);
    let s = site_lines(&allocs_json(&p));
    let b = kinds_with(&s, "bytes_new");
    assert_eq!(b.len(), 2);
    assert!(has(b[0], "\"ordinal\": 0") && has(b[1], "\"ordinal\": 1"));
    assert_ne!(b[0].split('"').nth(3), b[1].split('"').nth(3));
}

#[test]
fn ids_survive_an_edit_above_the_function() {
    // DECISIONS 103.9: id = hash(package.function:kind:ordinal_in_function), not file:line.
    let body = "pub fn helper() {\n    let a = bytes_new(8);\n    print(bytes_len(a))\n}\n\npub fn main() {\n    let b = bytes_new(1); let c = bytes_new(2);\n    helper();\n    print(bytes_len(b) + bytes_len(c))\n}\n";
    let ids = |name: &str, src: &str| -> Vec<(String, String)> {
        let p = tmp_program(name, src);
        site_lines(&allocs_json(&p))
            .iter()
            .map(|l| (l.split('"').nth(3).unwrap().to_string(), l.split("\"function\": \"").nth(1).unwrap().split('"').next().unwrap().to_string()))
            .collect()
    };
    let a = ids("stab_a", body);
    let moved = format!("// one\n// two\n// three\n\n{}", body);
    let b = ids("stab_b", &moved);
    assert!(a.len() >= 3);
    assert_eq!(a, b, "adding lines above the functions must not change any site id");
    // Swapping the order of the two functions (a move) keeps the ids too.
    let swapped = "pub fn main() {\n    let b = bytes_new(1); let c = bytes_new(2);\n    helper();\n    print(bytes_len(b) + bytes_len(c))\n}\n\npub fn helper() {\n    let a = bytes_new(8);\n    print(bytes_len(a))\n}\n";
    let mut c = ids("stab_c", swapped);
    let mut a2 = a.clone();
    a2.sort();
    c.sort();
    assert_eq!(a2, c);
    // A new site of the same kind above one in the same function does shift the later ordinal's id.
    let added = body.replace("let b = bytes_new(1);", "let z = bytes_new(9); let b = bytes_new(1);");
    let d = ids("stab_d", &added);
    assert_eq!(d.len(), a.len() + 1);
}

#[test]
fn text_output_lists_counts_and_every_site() {
    let (ok, out, _) = run(&["--emit-allocs", "broker/broker.cm"]);
    assert!(ok);
    assert!(out.starts_with("# alloc sites: "));
    let n: usize = out.lines().next().unwrap().split(": ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
    assert_eq!(out.lines().filter(|l| !l.starts_with('#')).count(), n);
}

#[test]
fn bad_input_is_an_error() {
    let (ok, _, err) = run(&["--emit-allocs"]);
    assert!(!ok && err.contains("usage"));
    let (ok, _, _) = run(&["--emit-allocs", "/nonexistent.cm"]);
    assert!(!ok);
}

#[test]
fn python_tool_tests_pass() {
    let t = root().join("tools/test_alloc_report.py");
    assert!(Path::new(&t).exists());
    let o = Command::new("python3").arg("-I").arg(&t).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn python_tool_reads_the_rust_output() {
    let dir = std::env::temp_dir().join(format!("caiman_alloc_static_py_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let j = dir.join("broker.json");
    fs::write(&j, allocs_json("broker/broker.cm")).unwrap();
    let tool = root().join("tools/alloc_report.py");
    for args in [vec!["static"], vec!["suspicious"]] {
        let o = Command::new("python3").arg("-I").arg(&tool).args(&args).arg(&j).output().unwrap();
        assert!(o.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&o.stderr));
        assert!(!o.stdout.is_empty());
    }
}

#[test]
fn core_map_check_runs_on_real_static_output() {
    let dir = std::env::temp_dir().join(format!("caiman_alloc_static_cm_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let j = dir.join("broker.json");
    fs::write(&j, allocs_json("broker/broker.cm")).unwrap();
    let tool = root().join("tools/alloc_report.py");
    let check = |text: &str| -> bool {
        let f = dir.join("pieces.cm");
        fs::write(&f, text).unwrap();
        Command::new("python3").arg("-I").arg(&tool).arg("core-map").arg(&f).arg("--static").arg(&j).output().unwrap().status.success()
    };
    // `ge` allocates nothing; `cat` makes a Bytes (and reaches `bytes_copy` sites); `serve` reaches frames.
    assert!(check("// core: id=t.ge alloc=no\nfn ge(a: Int, b: Int): Bool {}\n"));
    assert!(!check("// core: id=t.cat alloc=no\nfn cat(a: borrow Bytes, b: borrow Bytes): Bytes {}\n"));
    assert!(check("// core: id=t.cat alloc=yes\nfn cat(a: borrow Bytes, b: borrow Bytes): Bytes {}\n"));
    assert!(!check("// core: id=t.serve alloc=bounded\nfn serve() {}\n"));
}

#[test]
fn b1005_str_cat_lists_one_site_per_concatenation_with_file_and_line() {
    let json = allocs_json("prototype/tests/programs/strcat193_1_shapes.cm");
    let sites = site_lines(&json);
    let cats: Vec<&String> = sites.iter().filter(|l| has(l, "\"kind\": \"str_cat\"")).collect();
    assert_eq!(cats.len(), 5, "expected 5 str_cat sites, got {}: {:?}", cats.len(), cats);
    assert!(cats.iter().all(|l| has(l, "strcat193_1_shapes.cm")), "{:?}", cats);
    // Exact lines of the five Str + Str concatenations in strcat193_1_shapes.cm (lines 10, 12, 16 in loop, 20, 21).
    let expected_lines = [10usize, 12, 16, 20, 21];
    for (site, want_line) in cats.iter().zip(expected_lines) {
        assert!(has(site, &format!("\"line\": {}", want_line)), "missing line {}: {}", want_line, site);
    }
    assert!(has(cats[2], "\"loop_depth\": 1") && has(cats[2], "\"hot\": true"), "loop concat not marked hot: {}", cats[2]);

    // Chained Str + Str emits one str_cat per +, borrow Str + Str emits one, and Int + Int / Float + Float emit zero.
    let src = "fn join_b(a: borrow Str, b: Str): Str { a + b }\npub fn main() {\n    let s = \"a\" + \"b\" + \"c\";\n    let t = join_b(\"x\", \"y\");\n    let n = 1 + 2;\n    let f = 1.0 + 2.0;\n    print(s + t);\n    print(n);\n    print(f);\n}\n";
    let p = tmp_program("b1005_mixed", src);
    let mixed_json = allocs_json(&p);
    let mixed_cats: Vec<String> = site_lines(&mixed_json).into_iter().filter(|l| has(l, "\"kind\": \"str_cat\"")).collect();
    assert_eq!(mixed_cats.len(), 4, "1 in join_b + 2 in s + 1 in print(s + t), got {:?}", mixed_cats);
    assert!(has(&mixed_json, "\"str_cat\": 4"), "counts missing str_cat: {}", mixed_json);

    // `--emit-c --alloc-profile` still succeeds cleanly without emitting Prof miss/unused errors.
    let (ok, _, err) = run(&["--emit-c", "--alloc-profile", "prototype/tests/programs/strcat193_1_shapes.cm"]);
    assert!(ok, "--alloc-profile failed: {}", err);
}

#[test]
fn b240_alloc_report_uses_manifest_package_not_top_directory() {
    // examples/ has no manifest -> default package `main`, not `"examples"`.
    let ex_json = allocs_json("examples/channel_pipeline.cm");
    assert!(ex_json.contains("\"package\": \"main\""), "{ex_json}");
    assert!(!ex_json.contains("\"package\": \"examples\""), "examples/ must report main, not examples:\n{ex_json}");

    // std/tls/ declares `package = "tls"` -> functions/sites in std/tls/tls.cm report `tls`, not `std`.
    let src = "import std.tls.tls;\npub fn main() { print(1); }\n";
    let p = tmp_program("b240_tls", src);
    let tls_json = allocs_json(&p);
    let tls_rows: Vec<&str> = tls_json.lines().filter(|l| l.contains("std/tls/tls.cm\"")).collect();
    assert!(!tls_rows.is_empty(), "expected std/tls/tls.cm rows:\n{tls_json}");
    assert!(tls_rows.iter().all(|l| l.contains("\"package\": \"tls\"")), "std/tls must report pkg=tls:\n{:?}", tls_rows);
}
