//! Run the public commands from an empty directory and check the examples as printed.
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PROTO: &str = env!("CARGO_BIN_EXE_caiman-proto");
const DOCS: &[&str] = &[
    "bench/repro/README.md",
    "docs/research/ARTICLE_ZERO_GC_C11_AND_PII_FIREWALLS.md",
    "docs/research/ARTICLE_DIFFERENTIAL_VERIFICATION_AND_SEED_SIM.md",
    "docs/research/ARTICLE_COMPILER_NATIVE_LSP_MCP_AND_AUDIT.md",
];
const SCRIPTS: &[(&str, &str, &str)] = &[
    ("run_dijkstra_repro.sh", "dijkstra", "188947725"),
    ("run_1brc_repro.sh", "1brc", "902773368"),
    ("run_clib_footprint.sh", "clib", "15000550000"),
];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("repro {name} {}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn invoke(cmd: &mut Command, label: &str) -> Output {
    common::output_within(cmd, common::scaled(180), label)
        .unwrap_or_else(|e| panic!("{label}: {e}"))
}

fn success(cmd: &mut Command, label: &str) -> Vec<u8> {
    let out = invoke(cmd, label);
    assert!(out.status.success(), "{label}: {out:?}");
    out.stdout
}

// Use the same standard-library JSON parser available to the scripts.
const VERIFY: &str = r#"
import json, pathlib, re, statistics, sys
path, name, expected, head = sys.argv[1:]
d = json.loads(pathlib.Path(path).read_text())
table = pathlib.Path("report.md").read_text().splitlines()
for k, v in d.items():
    assert f'| {k} | {json.dumps(v).replace("|", "&#124;")} |' in table, k
assert d["benchmark"] == name and d["quick"] is True and d["checksum"] == expected
assert d["compiler_commit"] == head
for k in ("compiler_sha256", "source_sha256", "broker_sha256", "binary_sha256"):
    assert re.fullmatch("[0-9a-f]{64}", d[k]), k
for k in ("cc", "cc_version", "host", "host_os_arch", "host_cpu", "build_utc", "runtime_flags"):
    assert d[k], k
assert {"-O2", "-ffp-contract=off", "-std=c11"} <= set(d["cflags"].split())
samples = sorted(d["samples_ms"])
assert len(samples) == d["runs"] == 9 and samples[0] > 0
assert d["median_ms"] == statistics.median(samples)
assert d["ci95_ms"] == [samples[1], samples[-2]]
assert d["alloc_grow"] == 0 and d["peak_rss_kb"] > 0
if name == "clib":
    assert d["archive_bytes"] > 0 and d["binary_bytes"] > 0
    assert d["exports"] == ["cm_runtime_init", "cm_runtime_shutdown", "cm_score"]
    assert d["leak_check"] == "passed"
else:
    assert d["interpreter_checksum"] == expected
if name == "dijkstra":
    assert d["dense_rss_kb"] - d["sparse_rss_kb"] == d["rss_saved_kb"] >= 32768
if name == "1brc":
    assert d["rows"] == 50000 and d["rows_per_second"] > 0
    assert d["dataset_sha256"] == "4faa7ed0a78c14922f6922b945ac9a44a0a69db15ec2a95d106ba78813723fe3"
"#;

#[test]
fn quick_reports() {
    let dir = Scratch::new("reports");
    let head = success(
        Command::new("git")
            .current_dir(root())
            .args(["rev-parse", "HEAD"]),
        "git",
    );
    for &(file, name, expected) in SCRIPTS {
        let script = root().join("bench/repro").join(file);
        let report = format!("{name}.json");
        let md = success(
            Command::new(script)
                .current_dir(&dir.0)
                .env("CAIMAN_PROTO", PROTO)
                .env("TMPDIR", &dir.0)
                .args(["--quick", "--json", &report]),
            file,
        );
        fs::write(dir.0.join("report.md"), md).unwrap();
        success(
            Command::new("python3")
                .current_dir(&dir.0)
                .env_remove("PYTHONOPTIMIZE")
                .args([
                    "-c",
                    VERIFY,
                    &report,
                    name,
                    expected,
                    std::str::from_utf8(&head).unwrap().trim(),
                ]),
            file,
        );
        for entry in fs::read_dir(&dir.0).unwrap() {
            assert!(entry.unwrap().file_type().unwrap().is_file());
        }
    }
}

#[test]
fn claims_and_examples() {
    let dir = Scratch::new("examples");
    let mut claims = Command::new("python3");
    claims
        .current_dir(root())
        .arg("-c")
        .arg(
            r#"
import pathlib, re, sys
bad = re.compile(r'\b(?:(?:faster\s+than|beats?|outperforms?)\s+rust|fastest|unbeatable)\b', re.I)
for path in sys.argv[1:]:
    if bad.search(pathlib.Path(path).read_text()):
        sys.exit("unsupported comparison in " + path)
"#,
        )
        .args(DOCS);
    for &(file, _, _) in SCRIPTS {
        claims.arg(format!("bench/repro/{file}"));
    }
    success(&mut claims, "claims");
    let path = dir.0.join("example.cm");
    for doc in DOCS {
        let text = fs::read_to_string(root().join(doc)).unwrap();
        let mut lines = text.lines();
        let mut example_number = 0;
        while let Some(line) = lines.next() {
            let Some(info) = line.trim().strip_prefix("```") else {
                continue;
            };
            let mut code = String::new();
            loop {
                let next = lines
                    .next()
                    .unwrap_or_else(|| panic!("unclosed fence in {doc}"));
                if next.trim() == "```" {
                    break;
                }
                code.push_str(next);
                code.push('\n');
            }
            let fields: Vec<_> = info.split_whitespace().collect();
            if !matches!(fields.first(), Some(&"cm" | &"caiman" | &".cm")) {
                continue;
            }
            example_number += 1;
            fs::write(&path, code).unwrap();
            let label = format!("{doc} example {example_number}");
            let mut cmd = Command::new(PROTO);
            cmd.current_dir(&dir.0)
                .env("CAIMAN_STD_ROOT", root().join("std"));
            match fields.as_slice() {
                [_] => {
                    let native = success(cmd.arg("--run-c").arg(&path), &label);
                    let reference = success(
                        Command::new(PROTO)
                            .current_dir(&dir.0)
                            .env("CAIMAN_STD_ROOT", root().join("std"))
                            .arg(&path),
                        &label,
                    );
                    assert_eq!(native, reference, "{label}");
                }
                [_, "compile_fail", error] => {
                    let out = invoke(cmd.arg("--emit-c").arg(&path), &label);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(
                        !out.status.success()
                            && stderr
                                .split(|c: char| !c.is_ascii_alphanumeric())
                                .collect::<Vec<_>>()
                                .contains(error),
                        "{label}: expected {error}, got {stderr}"
                    );
                }
                _ => panic!("unknown example directive in {doc}: {info}"),
            }
        }
        assert!(example_number > 0, "missing examples in {doc}");
    }
}
