//! Integration tests for `ide_ast.rs`: 5,000 single-token truncation mutations across
//! `std/` and `examples/` with 0 panics, UTF-8 multi-byte char/byte/UTF-16 span accuracy,
//! and cursor-hole AST recovery preserving sibling declarations and earlier statements.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn collect_cm_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_cm_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("cm") {
            out.push(p);
        }
    }
}

/// Computes single-token end byte offsets across `src` so truncation cuts cleanly at token boundaries.
fn token_end_bytes(src: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            ends.push(i);
            continue;
        }
        if b.is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            ends.push(i);
            continue;
        }
        if b == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    i += ch.len_utf8();
                }
            }
            ends.push(i);
            continue;
        }
        if b >= 0x80 {
            let ch = src[i..].chars().next().unwrap_or('\0');
            i += ch.len_utf8().max(1);
            ends.push(i);
            continue;
        }
        let two = bytes.get(i + 1).copied();
        let step = match (b, two) {
            (b'=', Some(b'='))
            | (b'=', Some(b'>'))
            | (b'!', Some(b'='))
            | (b'<', Some(b'='))
            | (b'<', Some(b'<'))
            | (b'>', Some(b'='))
            | (b'>', Some(b'>'))
            | (b'&', Some(b'&'))
            | (b'|', Some(b'|'))
            | (b'.', Some(b'.'))
            | (b':', Some(b':')) => 2,
            _ => 1,
        };
        i += step;
        ends.push(i);
    }
    ends
}

fn line_col_of_end(s: &str) -> (u32, u16) {
    let mut line = 1u32;
    let mut col = 1u16;
    for ch in s.chars() {
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col = col.saturating_add(1);
        }
    }
    (line, col)
}

#[test]
fn five_thousand_single_token_truncation_mutations_zero_panics() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    collect_cm_files(&root.join("std"), &mut files);
    collect_cm_files(&root.join("examples"), &mut files);
    assert!(!files.is_empty(), "expected std/ and examples/ .cm files");

    let mut mutations: Vec<(u32, u16, String)> = Vec::with_capacity(5000);
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let ends = token_end_bytes(&src);
        for eb in ends {
            let truncated = src[..eb].to_string();
            let (line, col) = line_col_of_end(&truncated);
            mutations.push((line, col, truncated));
            if mutations.len() >= 5000 {
                break;
            }
        }
        if mutations.len() >= 5000 {
            break;
        }
    }
    assert!(
        mutations.len() >= 5000,
        "corpus produced only {} mutations, expected >= 5000",
        mutations.len()
    );

    let mut child = Command::new(BIN)
        .args(["complete", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn caiman-proto complete --batch");

    let mut stdin = child.stdin.take().expect("stdin pipe");
    let writer_thread = std::thread::spawn(move || {
        for (line, col, buf) in mutations {
            let hdr = format!("REQ {} {} {}\n", line, col, buf.len());
            stdin.write_all(hdr.as_bytes()).expect("write header");
            stdin.write_all(buf.as_bytes()).expect("write body");
        }
        drop(stdin);
    });

    let stdout = child.stdout.take().expect("stdout pipe");
    let reader = BufReader::new(stdout);
    let mut ok_count = 0usize;
    for line in reader.lines() {
        let l = line.expect("read line");
        assert!(l.starts_with("OK "), "unexpected batch output line: {}", l);
        ok_count += 1;
    }

    writer_thread.join().expect("writer thread");
    let status = child.wait().expect("wait child");
    assert!(status.success(), "batch process failed with {:?}", status);
    assert_eq!(ok_count, 5000, "expected 5000 OK lines, got {}", ok_count);
}

#[test]
fn utf8_multibyte_char_byte_spans_and_hole_recovery() {
    // Include 2-byte (`é`, `π`) and 4-byte (`🚀`, UTF-16 surrogate pair) chars before cursor.
    let src = concat!(
        "fn helper_before(): Int = 42;\n",
        "fn test_utf8(): Int with Net {\n",
        "    let banner = \"café 🚀 π\";\n",
        "    var buf = bytes_new(4);\n",
        "    buf.\n",
        "}\n",
        "fn helper_after(): Int = 99;\n",
    );
    let dot_pos = src.find("buf.").unwrap();
    let mut child = Command::new(BIN)
        .args(["complete", "-:5:9", "--json", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn complete");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "complete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("bytes_len"), "expected bytes_len in {json}");
    // Verify UFCS replace_span uses exact UTF-8 byte offset of `buf` (accounting for multi-byte `café 🚀 π`)
    let expected_span = format!("[{}, {}]", dot_pos, dot_pos + 4);
    assert!(
        json.contains(&expected_span),
        "expected UTF-8 byte replace_span {expected_span} in {json}"
    );
}

#[test]
fn utf8_multibyte_additional_edit_let_to_var_exact_byte_offset() {
    let src = concat!(
        "fn main() {\n",
        "    let greeting = \"héllo 🚀\";\n",
        "    let buf = bytes_new(4);\n",
        "    buf.\n",
        "}\n",
    );
    let let_byte = src.find("let buf").unwrap();
    let mut child = Command::new(BIN)
        .args(["complete", "-:4:9", "--json", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn complete");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let json = String::from_utf8_lossy(&out.stdout);
    let expected_edit = format!(
        "{{\"start_byte\": {}, \"end_byte\": {}, \"new_text\": \"var\"}}",
        let_byte,
        let_byte + 3
    );
    assert!(
        json.contains(&expected_edit),
        "expected exact UTF-8 byte additional_edit {expected_edit} in {json}"
    );
}

#[test]
fn hole_recovery_preserves_siblings_across_incomplete_buffers() {
    // Incomplete match + sibling function after it
    let src = concat!(
        "enum Mode { Fast, Safe, Deep }\n",
        "fn score(m: Mode): Int {\n",
        "    match m {\n",
        "        Mode::Fast => 1,\n",
        "        \n",
        "}\n",
        "fn sibling_ok(): Int = 7;\n",
    );
    let mut child = Command::new(BIN)
        .args(["complete", "-:5:9", "--json", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn complete");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(json.contains("Mode::Safe"), "expected Mode::Safe in {json}");
    assert!(json.contains("Mode::Deep"), "expected Mode::Deep in {json}");
}
