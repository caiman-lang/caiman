//! B-2490 (`std/grpc_ipc/batch_wire.cm`):
//! 1. Dual-engine (`interp` & `c`) unit parity and `live == 0` on `std/grpc_ipc/batch_wire.cm`.
//! 2. 20-message repeated-tag-1 batch round-trip, unary `*_into` round-trip, malformed/truncated/overlong/overflow
//!    varint rejection, truncated 5-byte gRPC frame rejection, and oversize `ResourceExhausted` (status 8) parity
//!    across `interp`, `--run-c --from-mir`, and sanitized `--run-c`.
//! 3. 500-iteration steady-state 20-message batch + unary H2/gRPC `*_into` pack/encode/decode/unpack under
//!    `CAIMAN_STATS=1`, `std.apm.apm` span counter deltas, and ASan/UBSan/LSan (`alloc_grow == 0`,
//!    `allocs_delta == 0`, `bytes_new_delta == 0`, `live_delta == 0`).
//! 4. Two-process E2E `AF_UNIX` (`0600` socket in `0700` dir + `PEERCRED` UID check) + TLS 1.3 mTLS (`ALPN "h2"`)
//!    using `uds_tls_send_all` and `uds_tls_recv_into`:
//!    - Part A (`-O2`): 30 warmup + 300 measured ~650-byte `proto3` unary gRPC RPCs (`p50 < 150 us`, `p95 < 300 us`).
//!    - Part B (ASan/UBSan/LSan + `CAIMAN_STATS=1`): 50 steady-state 20-message batch RPCs with `0` `AF_INET`/`AF_INET6`
//!      sockets, `alloc_grow == 0`, `0` leaked user blocks, `uds_tls_live() == 0`, and `0` fd leaks.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2";
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reported `{marker}`\n{}",
            report(out)
        );
    }
}

fn cc_path() -> String {
    let macos_wrapper = repo_root().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_wrapper.join("cc").is_file() {
        let cur = std::env::var("PATH").unwrap_or_default();
        format!("{}:{cur}", macos_wrapper.display())
    } else {
        std::env::var("PATH").unwrap_or_default()
    }
}

fn parse_stat(out: &Output, key: &str, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .rev()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let needle = format!(" {key}=");
    line.split(&needle)
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: missing `{key}` in stats line: {line}"))
}

fn assert_zero_user_live(out: &Output, label: &str) {
    let live = parse_stat(out, "live", label);
    let init_blocks = parse_stat(out, "alloc_block", label);
    // Process-init runtime tables allocate 6 fixed blocks (rt_init); zero user blocks remain live at exit.
    assert_eq!(
        live,
        6,
        "{label}: leaked user blocks beyond 6 process-init blocks (alloc_block={init_blocks})\n{}",
        report(out)
    );
}

fn fresh_case_dir(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/grpc_ipc_batch"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 scratch dir");
    }
    dir
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl command must be installed");
    assert!(
        out.status.success(),
        "openssl {} failed with {:?}: {}",
        args[0],
        out.status.code(),
        text(&out.stderr)
    );
}

fn make_mtls_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");

    let mut ca_args = vec!["req", "-x509"];
    ca_args.extend(ec);
    ca_args.extend([
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-days",
        "2",
        "-subj",
        "/CN=GrpcIpcBatch Test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign",
        "-addext",
        "subjectKeyIdentifier=hash",
        "-addext",
        "authorityKeyIdentifier=keyid:always",
    ]);
    openssl_in(dir, &ca_args);

    for (cert, key, cn) in [
        ("srv.pem", "srv.key", "/CN=localhost"),
        ("cli.pem", "cli.key", "/CN=client"),
    ] {
        let mut req_args = vec!["req", "-new"];
        req_args.extend(ec);
        req_args.extend(["-keyout", key, "-out", "leaf.csr", "-subj", cn]);
        openssl_in(dir, &req_args);
        openssl_in(
            dir,
            &[
                "x509",
                "-req",
                "-in",
                "leaf.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-out",
                cert,
                "-days",
                "2",
                "-extfile",
                "leaf.ext",
            ],
        );
    }
}

fn count_inet_sockets_for_pid(pid: u32) -> usize {
    #[cfg(target_os = "macos")]
    {
        if !Path::new("/usr/sbin/lsof").exists() {
            return 0;
        }
        let out = Command::new("/usr/sbin/lsof")
            .args(["-n", "-P", "-a", "-p", &pid.to_string(), "-i"])
            .output()
            .expect("run lsof");
        let s = text(&out.stdout);
        s.lines().skip(1).filter(|l| !l.trim().is_empty()).count()
    }
    #[cfg(target_os = "linux")]
    {
        let mut inodes = Vec::new();
        if let Ok(rd) = fs::read_dir(format!("/proc/{pid}/fd")) {
            for entry in rd.flatten() {
                if let Ok(link) = fs::read_link(entry.path()) {
                    let s = link.to_string_lossy();
                    if let Some(rest) = s.strip_prefix("socket:[") {
                        if let Some(ino) = rest.strip_suffix(']') {
                            inodes.push(ino.to_string());
                        }
                    }
                }
            }
        }
        let mut hits = 0usize;
        for table in ["tcp", "tcp6", "udp", "udp6"] {
            if let Ok(content) = fs::read_to_string(format!("/proc/{pid}/net/{table}")) {
                for line in content.lines().skip(1) {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    if let Some(ino) = cols.get(9) {
                        if inodes.iter().any(|i| i == ino) {
                            hits += 1;
                        }
                    }
                }
            }
        }
        hits
    }
}

fn count_open_fds_for_pid(pid: u32) -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        fs::read_dir(format!("/proc/{pid}/fd"))
            .ok()
            .map(|rd| rd.flatten().count())
    }
    #[cfg(target_os = "macos")]
    {
        if !Path::new("/usr/sbin/lsof").exists() {
            return None;
        }
        let out = Command::new("/usr/sbin/lsof")
            .args(["-n", "-P", "-a", "-p", &pid.to_string(), "-d", "0-4096"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(
            text(&out.stdout)
                .lines()
                .skip(1)
                .filter(|l| !l.trim().is_empty())
                .count(),
        )
    }
}

#[test]
fn batch_wire_units_pass_both_engines() {
    let rel_path = "std/grpc_ipc/batch_wire.cm";
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--json", rel_path])
        .current_dir(repo_root())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(300), "caiman-proto test --json batch_wire.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert!(
        out.status.success(),
        "{rel_path}: caiman-proto test --json failed (exit {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(
            line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
            "{rel_path}: unit did not pass or engines disagreed:\n{line}"
        );
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(
                line.contains("\"live\":0"),
                "{rel_path}: C unit leaked live blocks:\n{line}"
            );
            c_pass += 1;
        }
    }
    assert!(
        interp_pass >= 9 && interp_pass == c_pass,
        "{rel_path}: expected >= 9 passing units on both engines, got interp={interp_pass} c={c_pass}\nstdout:\n{stdout}"
    );
}

#[test]
fn batch_wire_20_msg_and_malformed_rejection_interp_vs_mir_c() {
    let dir = fresh_case_dir("mir_parity");
    let prog = dir.join("driver.cm");
    let src = r#"import std.data;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.batch_wire;

fn push_msg(out: var Bytes, seq: Int): Int {
    let off = bytes_len(out);
    discard proto_encode_tag(out, 1, PROTO_WIRE_VARINT);
    discard proto_encode_varint64(out, 0, 10000 + seq);
    discard proto_encode_tag(out, 2, PROTO_WIRE_I64);
    discard proto_encode_fixed64(out, 42, 9000 + seq);
    bytes_len(out) - off
}

fn read_seq(buf: borrow Bytes, off: Int, end: Int): Int {
    let sub = slice(buf, 0, end);
    match proto_decode_tag(sub, off) {
        Ok(tg) => match proto_decode_varint_i64(sub, tg.next_pos) {
            Ok(vr) => vr.val,
            Err(_) => -1,
        },
        Err(_) => -1,
    }
}

pub fn main() {
    var req_h = bytes_with_cap(256);
    var resp_h = bytes_with_cap(128);
    var trl_h = bytes_with_cap(64);
    let prep_ok = grpc_h2_prepare_req_headers_into(req_h, bytes_from_str("localhost"), bytes_from_str("/ipc.BatchSvc/Apply"), bytes_from_str("250m"))
        && grpc_h2_prepare_resp_headers_into(resp_h)
        && grpc_h2_prepare_trailers_into(trl_h, GrpcStatus::Ok);

    // 1. 20-message batch round-trip (request + response + cross-decode with grpc_wire)
    var items = bytes_with_cap(2048);
    var ws = grpc_batch_workspace_new(20, 8192);
    var i = 0;
    while i < 20 {
        let off = bytes_len(items);
        let mlen = push_msg(items, i);
        discard grpc_batch_ws_add(ws, off, mlen);
        i = i + 1;
    }
    var req_wire = bytes_with_cap(4096);
    let cpref = grpc_h2_client_preface_into(req_wire);
    let benc = grpc_batch_encode_into(req_wire, 1, req_h, items, ws) is Ok(_);
    let rdy = grpc_h2_wire_ready(req_wire, 0, bytes_len(req_wire), true) == Ok(true);
    let req_v = grpc_h2_decode_request_into(req_wire, 0, bytes_len(req_wire), 8192);
    let cross_req = grpc_ipc_decode_request(req_wire, 0, 8192, 1000) is Ok(_);

    var srv_ws = grpc_batch_workspace_new(20, 8192);
    var sum_req = 0;
    var req_cnt = -1;
    match req_v {
        Ok(v) => {
            req_cnt = match grpc_batch_unpack_into(req_wire, v.msg_off, v.msg_len, srv_ws) { Ok(n) => n, Err(_) => -2 };
            var k = 0;
            while k < req_cnt {
                if grpc_batch_ws_span(srv_ws, k) is Ok(sp) {
                    sum_req = sum_req + read_seq(req_wire, sp.off, sp.next_pos);
                }
                k = k + 1;
            }
        },
        Err(_) => {},
    }

    var resp_wire = bytes_with_cap(4096);
    let spref = grpc_h2_server_preface_into(resp_wire);
    let bresp = grpc_batch_response_into(resp_wire, 1, resp_h, trl_h, req_wire, srv_ws) is Ok(_);
    let cross_resp = grpc_ipc_decode_unary(resp_wire, 0, 8192, 0) is Ok(_);
    let resp_v = grpc_h2_decode_response_into(resp_wire, 0, bytes_len(resp_wire), 8192);
    var cli_ws = grpc_batch_workspace_new(20, 8192);
    var sum_resp = 0;
    var resp_cnt = -1;
    match resp_v {
        Ok(v) => {
            resp_cnt = match grpc_batch_unpack_into(resp_wire, v.msg_off, v.msg_len, cli_ws) { Ok(n) => n, Err(_) => -2 };
            var m = 0;
            while m < resp_cnt {
                if grpc_batch_ws_span(cli_ws, m) is Ok(sp) {
                    sum_resp = sum_resp + read_seq(resp_wire, sp.off, sp.next_pos);
                }
                m = m + 1;
            }
        },
        Err(_) => {},
    }

    // 2. Unary *_into round-trip
    var upay = bytes_with_cap(128);
    discard push_msg(upay, 77);
    var ureq = bytes_with_cap(1024);
    let uenc_ok = grpc_unary_encode_into(ureq, 3, req_h, upay, 1024) is Ok(_);
    let udec_req = match grpc_h2_decode_request_into(ureq, 0, bytes_len(ureq), 1024) {
        Ok(v) => read_seq(ureq, v.msg_off, v.msg_off + v.msg_len),
        Err(_) => -1,
    };
    var uresp = bytes_with_cap(1024);
    let ursp_ok = grpc_unary_response_into(uresp, 3, resp_h, trl_h, upay, 1024) is Ok(_);
    let udec_rsp = match grpc_h2_decode_response_into(uresp, 0, bytes_len(uresp), 1024) {
        Ok(v) => read_seq(uresp, v.msg_off, v.msg_off + v.msg_len),
        Err(_) => -1,
    };

    // 3. Truncated / overlong (>10B) / overflow varint rejection
    var bad = bytes_new(16);
    bytes_put_be(bad, 0, 1, 0x0a);
    bytes_put_be(bad, 1, 1, 0x80);
    let e_trunc = grpc_batch_count(bad, 0, 2) is Err(Truncated);
    var b1 = 0;
    while b1 < 10 { bytes_put_be(bad, 1 + b1, 1, 0x80); b1 = b1 + 1; }
    bytes_put_be(bad, 11, 1, 1);
    let e_overlong = grpc_batch_count(bad, 0, 12) is Err(OverlongVarint);
    var b2 = 0;
    while b2 < 9 { bytes_put_be(bad, 1 + b2, 1, 0xff); b2 = b2 + 1; }
    bytes_put_be(bad, 10, 1, 2);
    let e_overflow = grpc_batch_count(bad, 0, 11) is Err(Overflow);

    // 4. Truncated 5-byte gRPC header rejection (only 4 bytes in H2 DATA frame)
    var trunc_g = bytes_with_cap(256);
    bytes_push_be(trunc_g, 3, bytes_len(req_h));
    bytes_push_be(trunc_g, 1, 1);
    bytes_push_be(trunc_g, 1, 4);
    bytes_push_be(trunc_g, 4, 5);
    bytes_push_copy(trunc_g, req_h, 0, bytes_len(req_h));
    bytes_push_be(trunc_g, 3, 4);
    bytes_push_be(trunc_g, 1, 0);
    bytes_push_be(trunc_g, 1, 1);
    bytes_push_be(trunc_g, 4, 5);
    bytes_push_be(trunc_g, 4, 0);
    let e_trunc_hdr = match grpc_h2_decode_request_into(trunc_g, 0, bytes_len(trunc_g), 1024) {
        Err(s) => grpc_status_code(s),
        Ok(_) => -1,
    };

    // 5. Oversize ResourceExhausted (code 8) on encode & decode + overflow/stream_id/multi-frame 20k/Huffman/compressed guards
    var small_ws = grpc_batch_workspace_new(4, 8);
    discard grpc_batch_ws_add(small_ws, 0, bytes_len(upay));
    var tmp_out = bytes_with_cap(256);
    let ex_benc = match grpc_batch_encode_into(tmp_out, 5, req_h, upay, small_ws) { Err(s) => grpc_status_code(s), Ok(_) => -1 };
    let ex_uenc = match grpc_unary_encode_into(tmp_out, 5, req_h, upay, 4) { Err(s) => grpc_status_code(s), Ok(_) => -1 };
    let ex_udec = match grpc_h2_decode_request_into(ureq, 0, bytes_len(ureq), 4) { Err(s) => grpc_status_code(s), Ok(_) => -1 };
    let ex_rdec = match grpc_h2_decode_response_into(uresp, 0, bytes_len(uresp), 4) { Err(s) => grpc_status_code(s), Ok(_) => -1 };

    let ov_guards = (grpc_batch_count(bad, 9223372036854775800, 100) is Err(Truncated))
        && (grpc_batch_item_span(bad, 9223372036854775800, 100, 0) is Err(Truncated))
        && (grpc_batch_unpack_into(bad, 9223372036854775800, 100, small_ws) is Err(Truncated))
        && (grpc_batch_ws_add(small_ws, 9223372036854775800, 100) is Err(LengthMismatch))
        && (grpc_unary_encode_into(tmp_out, 2147483649, req_h, upay, 1024) is Err(InvalidArgument));

    var w20k = bytes_with_cap(24576);
    var p20k = bytes_new(20000);
    bytes_put_be(p20k, 0, 1, 77);
    bytes_put_be(p20k, 19999, 1, 99);
    var b20k = bytes_with_cap(20000);
    let mf_req_ok = (grpc_unary_encode_into(w20k, 7, req_h, p20k, 65536) is Ok(_))
        && (match grpc_h2_decode_request_body_into(w20k, 0, bytes_len(w20k), 65536, b20k) {
            Ok(v) => v.msg_len == 20000 && widen(bytes_get(b20k, 0)) == 77 && widen(bytes_get(b20k, 19999)) == 99,
            Err(_) => false,
        });
    bytes_clear(w20k);
    let mf_rsp_ok = (grpc_unary_response_into(w20k, 7, resp_h, trl_h, p20k, 65536) is Ok(_))
        && (match grpc_h2_decode_response_body_into(w20k, 0, bytes_len(w20k), 65536, b20k) {
            Ok(v) => v.msg_len == 20000 && widen(bytes_get(b20k, 0)) == 77 && widen(bytes_get(b20k, 19999)) == 99,
            Err(_) => false,
        });
    var huff_to = bytes_with_cap(256);
    let huff_to_ok = grpc_ipc_encode_trailers_only(huff_to, 9, GrpcStatus::ResourceExhausted, "cap", "")
        && (match grpc_h2_decode_response_into(huff_to, 0, bytes_len(huff_to), 1024) {
            Ok(v) => grpc_status_code(v.grpc_status) == 8 && v.msg_len == 0,
            Err(_) => false,
        });

    print(
        prep_ok, cpref, benc, rdy, cross_req, req_cnt, sum_req,
        spref, bresp, cross_resp, resp_cnt, sum_resp,
        uenc_ok, udec_req, ursp_ok, udec_rsp,
        e_trunc, e_overlong, e_overflow, e_trunc_hdr,
        ex_benc, ex_uenc, ex_udec, ex_rdec,
        ov_guards, mf_req_ok, mf_rsp_ok, huff_to_ok
    );
}
"#;
    fs::write(&prog, src).expect("write driver.cm");

    let mut interp_cmd = Command::new(BIN);
    interp_cmd
        .arg(&prog)
        .current_dir(repo_root())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    let interp = output_within(&mut interp_cmd, scaled(120), "caiman-proto interp driver.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(interp.status.success(), "interp failed:\n{}", report(&interp));
    let interp_out = text(&interp.stdout).trim().to_string();
    assert_eq!(
        interp_out,
        "true true true true true 20 200190 true true true 20 200190 true 10077 true 10077 true true true 13 8 8 8 8 true true true true"
    );

    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut mir_cmd = Command::new(BIN);
    mir_cmd
        .args(["--run-c", "--from-mir"])
        .arg(&prog)
        .current_dir(repo_root())
        .env("PATH", cc_path())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    let mir = output_within(
        &mut mir_cmd,
        scaled(180),
        "caiman-proto --run-c --from-mir driver.cm",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(mir.status.success(), "--run-c --from-mir failed:\n{}", report(&mir));
    assert_eq!(
        text(&mir.stdout).trim(),
        interp_out,
        "--run-c --from-mir vs interp mismatch"
    );

    let mut san_cmd = Command::new(BIN);
    san_cmd
        .arg("--run-c")
        .arg(&prog)
        .current_dir(repo_root())
        .env("PATH", cc_path())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_CFLAGS", SAN_FLAGS)
        .env("ASAN_OPTIONS", "detect_leaks=1");
    let san = output_within(&mut san_cmd, scaled(180), "caiman-proto --run-c sanitized driver.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(san.status.success(), "sanitized --run-c failed:\n{}", report(&san));
    no_findings(&san);
    assert_eq!(
        text(&san.stdout).trim(),
        interp_out,
        "sanitized --run-c vs interp mismatch"
    );
}

#[test]
fn batch_wire_steady_state_zero_alloc_grow_under_caiman_stats() {
    let dir = fresh_case_dir("steady_stats");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"batch_stats_app\"\nlayer = 4\ndepends = [\"std\", \"apm\", \"grpc_ipc\"]\n",
    )
    .expect("write caiman.toml");
    let prog = r#"import std.data;
import std.apm.apm;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.batch_wire;

fn build_item(out: var Bytes, idx: Int): Int {
    let off = bytes_len(out);
    discard proto_encode_tag(out, 1, PROTO_WIRE_VARINT);
    discard proto_encode_varint64(out, 0, 5000 + idx);
    discard proto_encode_tag(out, 2, PROTO_WIRE_I64);
    discard proto_encode_fixed64(out, 7, 100 + idx);
    discard proto_encode_tag(out, 3, PROTO_WIRE_LEN);
    discard proto_encode_varint64(out, 0, 32);
    var w = 0;
    while w < 4 {
        bytes_push_be(out, 8, 0x4341494d414e3030 + idx + w);
        w = w + 1;
    }
    bytes_len(out) - off
}

fn check_batch_resp(iter: Int, resp_h: borrow Bytes, trl_h: borrow Bytes, wire_req: borrow Bytes, srv_ws: borrow GrpcBatchWorkspace, wire_resp: var Bytes): Bool {
    let sid = iter * 2 + 1;
    bytes_clear(wire_resp);
    if iter == 0 && !grpc_h2_server_preface_into(wire_resp) { return false; }
    if !(grpc_batch_response_into(wire_resp, sid, resp_h, trl_h, wire_req, srv_ws) is Ok(_)) { return false; }
    match grpc_h2_decode_response_into(wire_resp, 0, bytes_len(wire_resp), 16384) {
        Ok(sv) => grpc_batch_count(wire_resp, sv.msg_off, sv.msg_len) == Ok(20),
        Err(_) => false,
    }
}

fn check_unary_iter(sid: Int, unary_pay: borrow Bytes, req_h: borrow Bytes, resp_h: borrow Bytes, trl_h: borrow Bytes, wire: var Bytes): Bool {
    bytes_clear(wire);
    if !(grpc_unary_encode_into(wire, sid, req_h, unary_pay, 16384) is Ok(_)) { return false; }
    if !(grpc_h2_decode_request_into(wire, 0, bytes_len(wire), 16384) is Ok(_)) { return false; }
    bytes_clear(wire);
    if !(grpc_unary_response_into(wire, sid, resp_h, trl_h, unary_pay, 16384) is Ok(_)) { return false; }
    grpc_h2_decode_response_into(wire, 0, bytes_len(wire), 16384) is Ok(_)
}

fn run_steady(): Bool with Foreign[ApmClock], Clock {
    var rec = apm_recorder_new(4);
    let span_name = bytes_from_str("batch_steady_500");
    var items = bytes_with_cap(4096);
    var item_offs = vec_fill(20, 0);
    var item_lens = vec_fill(20, 0);
    var i = 0;
    while i < 20 {
        let off = bytes_len(items);
        item_offs[i] = off;
        item_lens[i] = build_item(items, i);
        i = i + 1;
    }
    var unary_pay = bytes_with_cap(128);
    discard build_item(unary_pay, 99);
    var req_h = bytes_with_cap(256);
    var resp_h = bytes_with_cap(128);
    var trl_h = bytes_with_cap(64);
    if !grpc_h2_prepare_req_headers_into(req_h, bytes_from_str("localhost"), bytes_from_str("/ipc.Svc/Batch"), bytes_from_str("500m")) { return false; }
    if !grpc_h2_prepare_resp_headers_into(resp_h) || !grpc_h2_prepare_trailers_into(trl_h, GrpcStatus::Ok) { return false; }
    var ws = grpc_batch_workspace_new(24, 16384);
    var srv_ws = grpc_batch_workspace_new(24, 16384);
    var pack_buf = bytes_with_cap(4096);
    var wire_req = bytes_with_cap(8192);
    var wire_resp = bytes_with_cap(8192);

    let sh = apm_span_begin(rec, -1, span_name);
    var iter = 0;
    while iter < 500 {
        grpc_batch_ws_clear(ws);
        var k = 0;
        while k < 20 {
            if !(grpc_batch_ws_add(ws, item_offs[k], item_lens[k]) is Ok(_)) { return false; }
            k = k + 1;
        }
        bytes_clear(pack_buf);
        if !(grpc_batch_pack_into(items, ws, pack_buf) is Ok(_)) { return false; }
        let sid = iter * 2 + 1;
        bytes_clear(wire_req);
        if iter == 0 && !grpc_h2_client_preface_into(wire_req) { return false; }
        if !(grpc_batch_encode_into(wire_req, sid, req_h, items, ws) is Ok(_)) { return false; }
        if grpc_h2_wire_ready(wire_req, 0, bytes_len(wire_req), iter == 0) != Ok(true) { return false; }
        let rv = match grpc_h2_decode_request_into(wire_req, 0, bytes_len(wire_req), 16384) {
            Ok(v) => v,
            Err(_) => { return false; },
        };
        if grpc_batch_unpack_into(wire_req, rv.msg_off, rv.msg_len, srv_ws) != Ok(20) { return false; }
        if !check_batch_resp(iter, resp_h, trl_h, wire_req, srv_ws, wire_resp) { return false; }
        if !check_unary_iter(sid, unary_pay, req_h, resp_h, trl_h, wire_resp) { return false; }
        iter = iter + 1;
    }
    if !apm_span_end(rec, sh) { return false; }
    match apm_span_summary(rec, sh) {
        Some(sum) => {
            print("steady_500 ok true allocs_delta", sum.allocs_delta, "bytes_new_delta", sum.bytes_new_delta, "live_delta", sum.live_delta);
            sum.allocs_delta == 0 && sum.bytes_new_delta == 0 && sum.live_delta == 0
        },
        None => false,
    }
}

pub fn main() with Foreign[ApmClock], Clock {
    let ok = run_steady();
    print("all_ok", ok);
}
"#;
    fs::write(dir.join("main.cm"), prog).expect("write main.cm");

    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", "main.cm"])
        .current_dir(&dir)
        .env("PATH", cc_path())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_CFLAGS", SAN_FLAGS)
        .env("CAIMAN_STATS", "1")
        .env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(240), "steady_500 sanitized stats")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    assert_eq!(
        parse_stat(&out, "alloc_grow", "steady_500"),
        0,
        "expected alloc_grow=0\n{}",
        report(&out)
    );
    assert_zero_user_live(&out, "steady_500");

    let stdout = text(&out.stdout);
    assert!(
        stdout
            .lines()
            .any(|l| l == "steady_500 ok true allocs_delta 0 bytes_new_delta 0 live_delta 0"),
        "expected zero steady-state allocations:\n{}",
        report(&out)
    );
    assert!(
        stdout.lines().any(|l| l == "all_ok true"),
        "expected all_ok true:\n{}",
        report(&out)
    );
}

fn compile_two_proc_binary(app_dir: &Path, bin_dir: &Path, stem: &str, cflags: &str) -> PathBuf {
    let cm_file = format!("{stem}.cm");
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", &cm_file, "--build-only"])
        .current_dir(app_dir)
        .env("PATH", cc_path())
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_CFLAGS", cflags)
        .env("CAIMAN_KEEP_C", "1")
        .env("CAIMAN_SCRATCH", bin_dir);
    let out = output_within(&mut cmd, scaled(240), &format!("build {stem} ({cflags})"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "build {stem} failed:\n{}", report(&out));
    let bin = bin_dir.join(stem);
    assert!(bin.is_file(), "expected compiled binary at {}", bin.display());
    bin
}

fn wait_for_marker(rd: &mut BufReader<std::process::ChildStdout>, want: &str, lines: &mut Vec<String>, who: &str) {
    let mut buf = String::new();
    loop {
        buf.clear();
        let n = rd.read_line(&mut buf).unwrap_or_else(|e| panic!("{who}: read stdout failed: {e}"));
        assert!(n > 0, "{who} exited before `{want}`; lines so far: {lines:?}");
        let trimmed = buf.trim().to_string();
        let done = trimmed == want;
        lines.push(trimmed);
        if done {
            return;
        }
    }
}

fn finish_child(
    mut child: Child,
    mut rd: BufReader<std::process::ChildStdout>,
    mut seen: Vec<String>,
) -> Output {
    let mut rest = String::new();
    rd.read_to_string(&mut rest).expect("read remaining stdout");
    for l in rest.lines() {
        seen.push(l.to_string());
    }
    let mut err = String::new();
    if let Some(mut ep) = child.stderr.take() {
        ep.read_to_string(&mut err).expect("read stderr");
    }
    let status = child.wait().expect("wait child");
    Output {
        status,
        stdout: seen.join("\n").into_bytes(),
        stderr: err.into_bytes(),
    }
}

fn e2e_server_cm() -> &'static str {
    r#"import std.data;
import std.apm.apm;
import std.uds_tls.uds_tls;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.batch_wire;

fn recv_h2_into(conn: borrow UdsTlsConn, rx_slab: var Bytes, allow_preface: Bool): Int with Foreign[UdsTls], Suspend, Clock {
    var filled = 0;
    let cap = bytes_len(rx_slab);
    while filled < cap {
        match uds_tls_recv_into(conn, rx_slab, filled, cap - filled, 5000) {
            Ok(n) => {
                if n <= 0 { return -1; }
                filled = filled + n;
                match grpc_h2_wire_ready(rx_slab, 0, filled, allow_preface) {
                    Ok(ready) => { if ready { return filled; } },
                    Err(_) => { return -1; },
                }
            },
            Err(_) => { return -1; },
        }
    }
    -1
}

fn run_unary_bench_srv(conn: borrow UdsTlsConn): Bool with Foreign[UdsTls], Suspend, Clock {
    var rx_slab = bytes_new(32768);
    var tx_slab = bytes_with_cap(32768);
    var resp_h = bytes_with_cap(128);
    var trl_h = bytes_with_cap(64);
    if !grpc_h2_prepare_resp_headers_into(resp_h) || !grpc_h2_prepare_trailers_into(trl_h, GrpcStatus::Ok) { return false; }
    var i = 0;
    while i < 330 {
        let filled = recv_h2_into(conn, rx_slab, i == 0);
        if filled <= 0 { return false; }
        match grpc_h2_decode_request_into(rx_slab, 0, filled, 32768) {
            Ok(req) => {
                bytes_clear(tx_slab);
                if i == 0 && !grpc_h2_server_preface_into(tx_slab) { return false; }
                let pay = slice(rx_slab, req.msg_off, req.msg_len);
                if !(grpc_unary_response_into(tx_slab, req.stream_id, resp_h, trl_h, pay, 32768) is Ok(_)) { return false; }
                if !(uds_tls_send_all(conn, tx_slab, 0, bytes_len(tx_slab), 5000) is Ok(_)) { return false; }
            },
            Err(_) => { return false; },
        }
        i = i + 1;
    }
    true
}

fn heap_data_allocs(): Int with Clock {
    runtime_stat(12) + runtime_stat(13) + runtime_stat(14) + runtime_stat(15)
}

fn run_batch_hygiene_srv(conn: borrow UdsTlsConn): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    var rx_slab = bytes_new(32768);
    var tx_slab = bytes_with_cap(32768);
    var resp_h = bytes_with_cap(128);
    var trl_h = bytes_with_cap(64);
    if !grpc_h2_prepare_resp_headers_into(resp_h) || !grpc_h2_prepare_trailers_into(trl_h, GrpcStatus::Ok) { return false; }
    var ws = grpc_batch_workspace_new(32, 32768);
    var rec = apm_recorder_new(4);
    let sname = bytes_from_str("srv_batch_50");
    var sh = -1;
    var heap0 = 0;
    var frame0 = 0;
    var i = 0;
    while i < 52 {
        if i == 2 {
            heap0 = heap_data_allocs();
            frame0 = runtime_stat(16);
            sh = apm_span_begin(rec, -1, sname);
        }
        let filled = recv_h2_into(conn, rx_slab, i == 0);
        if filled <= 0 { return false; }
        match grpc_h2_decode_request_into(rx_slab, 0, filled, 32768) {
            Ok(req) => {
                if grpc_batch_unpack_into(rx_slab, req.msg_off, req.msg_len, ws) != Ok(20) { return false; }
                bytes_clear(tx_slab);
                if i == 0 && !grpc_h2_server_preface_into(tx_slab) { return false; }
                if !(grpc_batch_response_into(tx_slab, req.stream_id, resp_h, trl_h, rx_slab, ws) is Ok(_)) { return false; }
                if !(uds_tls_send_all(conn, tx_slab, 0, bytes_len(tx_slab), 5000) is Ok(_)) { return false; }
            },
            Err(_) => { return false; },
        }
        i = i + 1;
    }
    let frame_delta = runtime_stat(16) - frame0;
    let heap_delta = heap_data_allocs() - heap0;
    discard apm_span_end(rec, sh);
    match apm_span_summary(rec, sh) {
        Some(sum) => {
            let non_frame_allocs = sum.allocs_delta - frame_delta;
            print("srv_batch_span heap_delta", heap_delta, "non_frame_allocs", non_frame_allocs, "bytes_new_delta", sum.bytes_new_delta, "live_delta", sum.live_delta);
            heap_delta == 0 && non_frame_allocs == 0 && sum.bytes_new_delta == 0 && sum.live_delta == 0
        },
        None => false,
    }
}

fn run_srv(mode: Str): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock, Disk {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => { return false; } };
    let hold_gates = mode == "batch";
    var hold = bytes_new(1);
    if hold_gates {
        print("SRV_PRE_FD");
        discard stdin_read(hold, 0, 1);
    }
    let my_uid = uds_current_uid();
    var ok = false;
    match uds_listen_0600("safe/batch.sock", 8) {
        Ok(l) => {
            print("SRV_LISTENING");
            match uds_accept_mtls_h2(sctx, l, my_uid, 15000) {
                Ok(c) => {
                    ok = if hold_gates { run_batch_hygiene_srv(c) } else { run_unary_bench_srv(c) };
                    discard uds_tls_shutdown(c, 5000);
                    discard c.close();
                },
                Err(_) => {},
            }
            discard l.close();
        },
        Err(_) => {},
    }
    if hold_gates {
        print("SRV_POST_FD");
        discard stdin_read(hold, 0, 1);
    }
    ok
}

pub fn main() with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock, Disk {
    let m = arg(0);
    if m == "--build-only" { return {}; }
    let ok = run_srv(m);
    print("srv_ok", ok, "uds_live", uds_tls_live());
}
"#
}

fn e2e_client_cm() -> &'static str {
    r#"import std.data;
import std.apm.apm;
import std.uds_tls.uds_tls;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.batch_wire;

fn build_proto3_650(out: var Bytes, seq: Int): Int {
    let start = bytes_len(out);
    discard proto_encode_tag(out, 1, PROTO_WIRE_VARINT);
    discard proto_encode_varint64(out, 0, 100000 + seq);
    discard proto_encode_tag(out, 2, PROTO_WIRE_I64);
    discard proto_encode_fixed64(out, 0x4bf92f35, 0x77b30000 + seq);
    discard proto_encode_tag(out, 3, PROTO_WIRE_I32);
    discard proto_encode_fixed32(out, 50000 + seq);
    discard proto_encode_tag(out, 4, PROTO_WIRE_LEN);
    discard proto_encode_varint64(out, 0, 624);
    var w = 0;
    while w < 78 {
        bytes_push_be(out, 8, 0x4341494d414e5250 + seq * 131 + w);
        w = w + 1;
    }
    bytes_len(out) - start
}

fn check_proto3_seq(buf: borrow Bytes, off: Int, len: Int, want_seq: Int): Bool {
    if len < 640 { return false; }
    let sub = slice(buf, 0, off + len);
    match proto_decode_tag(sub, off) {
        Ok(tg) => match proto_decode_varint_i64(sub, tg.next_pos) {
            Ok(vr) => vr.val == 100000 + want_seq,
            Err(_) => false,
        },
        Err(_) => false,
    }
}

fn recv_h2_into(conn: borrow UdsTlsConn, rx_slab: var Bytes): Int with Foreign[UdsTls], Suspend, Clock {
    var filled = 0;
    let cap = bytes_len(rx_slab);
    while filled < cap {
        match uds_tls_recv_into(conn, rx_slab, filled, cap - filled, 5000) {
            Ok(n) => {
                if n <= 0 { return -1; }
                filled = filled + n;
                match grpc_h2_wire_ready(rx_slab, 0, filled, false) {
                    Ok(ready) => { if ready { return filled; } },
                    Err(_) => { return -1; },
                }
            },
            Err(_) => { return -1; },
        }
    }
    -1
}

fn sort_samples(v: var Vec[Int], n: Int) {
    var i = 1;
    while i < n {
        let key = v[i];
        var j = i;
        while j > 0 && v[j - 1] > key {
            v[j] = v[j - 1];
            j = j - 1;
        }
        v[j] = key;
        i = i + 1;
    }
}

fn run_unary_bench_cli(conn: borrow UdsTlsConn): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    var rx_slab = bytes_new(32768);
    var tx_slab = bytes_with_cap(32768);
    var pay = bytes_with_cap(1024);
    var req_h = bytes_with_cap(256);
    if !grpc_h2_prepare_req_headers_into(req_h, bytes_from_str("localhost"), bytes_from_str("/ipc.Bench/Unary650"), bytes_from_str("5S")) { return false; }
    var samples = vec_fill(300, 0);
    var i = 0;
    while i < 330 {
        bytes_clear(pay);
        let plen = build_proto3_650(pay, i);
        let sid = i * 2 + 1;
        let t0 = apm_now_ns();
        bytes_clear(tx_slab);
        if i == 0 && !grpc_h2_client_preface_into(tx_slab) { return false; }
        if !(grpc_unary_encode_into(tx_slab, sid, req_h, pay, 32768) is Ok(_)) { return false; }
        if !(uds_tls_send_all(conn, tx_slab, 0, bytes_len(tx_slab), 5000) is Ok(_)) { return false; }
        let filled = recv_h2_into(conn, rx_slab);
        if filled <= 0 { return false; }
        let t1 = apm_now_ns();
        match grpc_h2_decode_response_into(rx_slab, 0, filled, 32768) {
            Ok(rv) => {
                if rv.http_status != 200 || !(rv.grpc_status is Ok) || rv.msg_len != plen { return false; }
                if !check_proto3_seq(rx_slab, rv.msg_off, rv.msg_len, i) { return false; }
            },
            Err(_) => { return false; },
        }
        if i >= 30 { samples[i - 30] = t1 - t0; }
        i = i + 1;
    }
    sort_samples(samples, 300);
    print("UNARY_LATENCY_NS p50", samples[150], "p95", samples[285], "min", samples[0], "max", samples[299]);
    true
}

fn heap_data_allocs(): Int with Clock {
    runtime_stat(12) + runtime_stat(13) + runtime_stat(14) + runtime_stat(15)
}

fn run_batch_hygiene_cli(conn: borrow UdsTlsConn): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    var rx_slab = bytes_new(32768);
    var tx_slab = bytes_with_cap(32768);
    var items = bytes_with_cap(16384);
    var req_h = bytes_with_cap(256);
    if !grpc_h2_prepare_req_headers_into(req_h, bytes_from_str("localhost"), bytes_from_str("/ipc.Bench/Batch20"), bytes_from_str("5S")) { return false; }
    var req_ws = grpc_batch_workspace_new(32, 32768);
    var resp_ws = grpc_batch_workspace_new(32, 32768);
    var rec = apm_recorder_new(4);
    let sname = bytes_from_str("cli_batch_50");
    var sh = -1;
    var heap0 = 0;
    var frame0 = 0;
    var i = 0;
    while i < 52 {
        if i == 2 {
            heap0 = heap_data_allocs();
            frame0 = runtime_stat(16);
            sh = apm_span_begin(rec, -1, sname);
        }
        bytes_clear(items);
        grpc_batch_ws_clear(req_ws);
        var k = 0;
        while k < 20 {
            let off = bytes_len(items);
            let ml = build_proto3_650(items, i * 100 + k);
            if !(grpc_batch_ws_add(req_ws, off, ml) is Ok(_)) { return false; }
            k = k + 1;
        }
        let sid = i * 2 + 1;
        bytes_clear(tx_slab);
        if i == 0 && !grpc_h2_client_preface_into(tx_slab) { return false; }
        if !(grpc_batch_encode_into(tx_slab, sid, req_h, items, req_ws) is Ok(_)) { return false; }
        if !(uds_tls_send_all(conn, tx_slab, 0, bytes_len(tx_slab), 5000) is Ok(_)) { return false; }
        let filled = recv_h2_into(conn, rx_slab);
        if filled <= 0 { return false; }
        match grpc_h2_decode_response_into(rx_slab, 0, filled, 32768) {
            Ok(rv) => {
                if rv.http_status != 200 || !(rv.grpc_status is Ok) { return false; }
                if grpc_batch_unpack_into(rx_slab, rv.msg_off, rv.msg_len, resp_ws) != Ok(20) { return false; }
                var m = 0;
                while m < 20 {
                    match grpc_batch_ws_span(resp_ws, m) {
                        Ok(sp) => { if !check_proto3_seq(rx_slab, sp.off, sp.len, i * 100 + m) { return false; } },
                        Err(_) => { return false; },
                    }
                    m = m + 1;
                }
            },
            Err(_) => { return false; },
        }
        i = i + 1;
    }
    let frame_delta = runtime_stat(16) - frame0;
    let heap_delta = heap_data_allocs() - heap0;
    discard apm_span_end(rec, sh);
    match apm_span_summary(rec, sh) {
        Some(sum) => {
            let non_frame_allocs = sum.allocs_delta - frame_delta;
            print("cli_batch_span heap_delta", heap_delta, "non_frame_allocs", non_frame_allocs, "bytes_new_delta", sum.bytes_new_delta, "live_delta", sum.live_delta);
            heap_delta == 0 && non_frame_allocs == 0 && sum.bytes_new_delta == 0 && sum.live_delta == 0
        },
        None => false,
    }
}

fn run_cli(mode: Str): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock, Disk {
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => { return false; } };
    let hold_gates = mode == "batch";
    var hold = bytes_new(1);
    if hold_gates {
        print("CLI_PRE_FD");
        discard stdin_read(hold, 0, 1);
    }
    let my_uid = uds_current_uid();
    var ok = false;
    match uds_connect_mtls_h2(cctx, "safe/batch.sock", "localhost", my_uid, 15000) {
        Ok(c) => {
            if hold_gates {
                print("CLI_CONNECTED");
                discard stdin_read(hold, 0, 1);
            }
            ok = if hold_gates { run_batch_hygiene_cli(c) } else { run_unary_bench_cli(c) };
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    if hold_gates {
        print("CLI_POST_FD");
        discard stdin_read(hold, 0, 1);
    }
    ok
}

pub fn main() with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock, Disk {
    let m = arg(0);
    if m == "--build-only" { return {}; }
    let ok = run_cli(m);
    print("cli_ok", ok, "uds_live", uds_tls_live());
}
"#
}

#[test]
fn e2e_af_unix_mtls_unary_sub_150us_and_20_msg_batch_rpc() {
    let dir = fresh_case_dir("e2e_two_proc");
    make_mtls_certs(&dir);
    let safe_dir = dir.join("safe");
    fs::create_dir_all(&safe_dir).expect("mkdir safe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 safe");
    }
    fs::write(
        dir.join("caiman.toml"),
        "package = \"grpc_batch_e2e\"\nlayer = 4\ndepends = [\"std\", \"apm\", \"uds_tls\", \"grpc_ipc\"]\n",
    )
    .expect("write caiman.toml");
    fs::write(dir.join("server.cm"), e2e_server_cm()).expect("write server.cm");
    fs::write(dir.join("client.cm"), e2e_client_cm()).expect("write client.cm");

    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());

    // -------------------------------------------------------------------------
    // Part A: Two-process -O2 unary latency benchmark (~650B proto3 over AF_UNIX mTLS h2)
    // -------------------------------------------------------------------------
    let bin_o2 = dir.join("bin_o2");
    fs::create_dir_all(&bin_o2).expect("mkdir bin_o2");
    let srv_o2 = compile_two_proc_binary(&dir, &bin_o2, "server", O2_FLAGS);
    let cli_o2 = compile_two_proc_binary(&dir, &bin_o2, "client", O2_FLAGS);

    let mut srv_a = Command::new(&srv_o2)
        .arg("unary")
        .current_dir(&dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn -O2 server");
    let mut srv_a_rd = BufReader::new(srv_a.stdout.take().unwrap());
    let mut srv_a_lines = Vec::new();
    wait_for_marker(&mut srv_a_rd, "SRV_LISTENING", &mut srv_a_lines, "srv_o2");

    let mut cli_a_cmd = Command::new(&cli_o2);
    cli_a_cmd.arg("unary").current_dir(&dir);
    let cli_a_out = output_within(&mut cli_a_cmd, scaled(120), "client -O2 unary latency")
        .unwrap_or_else(|e| panic!("{e}"));
    let srv_a_out = finish_child(srv_a, srv_a_rd, srv_a_lines);

    assert_eq!(cli_a_out.status.code(), Some(0), "cli_o2:\n{}", report(&cli_a_out));
    assert_eq!(srv_a_out.status.code(), Some(0), "srv_o2:\n{}", report(&srv_a_out));

    let cli_a_stdout = text(&cli_a_out.stdout);
    assert!(
        cli_a_stdout.lines().any(|l| l == "cli_ok true uds_live 0"),
        "cli_o2 failed:\n{}",
        report(&cli_a_out)
    );
    assert!(
        text(&srv_a_out.stdout)
            .lines()
            .any(|l| l == "srv_ok true uds_live 0"),
        "srv_o2 failed:\n{}",
        report(&srv_a_out)
    );

    let lat_line = cli_a_stdout
        .lines()
        .find(|l| l.starts_with("UNARY_LATENCY_NS "))
        .unwrap_or_else(|| panic!("missing UNARY_LATENCY_NS line:\n{}", report(&cli_a_out)));
    let toks: Vec<&str> = lat_line.split_whitespace().collect();
    let p50_ns: u64 = toks[2].parse().expect("parse p50_ns");
    let p95_ns: u64 = toks[4].parse().expect("parse p95_ns");
    eprintln!("grpc_ipc_batch E2E AF_UNIX mTLS h2 ~650B unary RTT (300 samples, -O2): {lat_line}");
    assert!(
        p50_ns < 150_000,
        "expected unary AF_UNIX mTLS p50 < 150_000 ns (150 us), got {p50_ns} ns ({lat_line})"
    );
    assert!(
        p95_ns < 300_000,
        "expected unary AF_UNIX mTLS p95 < 300_000 ns (300 us), got {p95_ns} ns ({lat_line})"
    );

    // -------------------------------------------------------------------------
    // Part B: Two-process sanitized (ASan+UBSan+LSan + CAIMAN_STATS=1) 50 x 20-msg batch RPC + hygiene
    // -------------------------------------------------------------------------
    let _ = fs::remove_file(safe_dir.join("batch.sock"));
    let bin_san = dir.join("bin_san");
    fs::create_dir_all(&bin_san).expect("mkdir bin_san");
    let srv_san = compile_two_proc_binary(&dir, &bin_san, "server", SAN_FLAGS);
    let cli_san = compile_two_proc_binary(&dir, &bin_san, "client", SAN_FLAGS);

    let mut srv_b = Command::new(&srv_san)
        .arg("batch")
        .current_dir(&dir)
        .env("CAIMAN_STATS", "1")
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sanitized server");
    let mut srv_b_stdin = srv_b.stdin.take().unwrap();
    let mut srv_b_rd = BufReader::new(srv_b.stdout.take().unwrap());
    let mut srv_b_lines = Vec::new();

    wait_for_marker(&mut srv_b_rd, "SRV_PRE_FD", &mut srv_b_lines, "srv_san");
    let srv_fds_before = count_open_fds_for_pid(srv_b.id());
    srv_b_stdin.write_all(b"G").unwrap();
    srv_b_stdin.flush().unwrap();

    wait_for_marker(&mut srv_b_rd, "SRV_LISTENING", &mut srv_b_lines, "srv_san");

    let mut cli_b = Command::new(&cli_san)
        .arg("batch")
        .current_dir(&dir)
        .env("CAIMAN_STATS", "1")
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sanitized client");
    let mut cli_b_stdin = cli_b.stdin.take().unwrap();
    let mut cli_b_rd = BufReader::new(cli_b.stdout.take().unwrap());
    let mut cli_b_lines = Vec::new();

    wait_for_marker(&mut cli_b_rd, "CLI_PRE_FD", &mut cli_b_lines, "cli_san");
    let cli_fds_before = count_open_fds_for_pid(cli_b.id());
    cli_b_stdin.write_all(b"G").unwrap();
    cli_b_stdin.flush().unwrap();

    wait_for_marker(&mut cli_b_rd, "CLI_CONNECTED", &mut cli_b_lines, "cli_san");
    assert_eq!(
        count_inet_sockets_for_pid(srv_b.id()),
        0,
        "server opened unexpected AF_INET/AF_INET6 socket"
    );
    assert_eq!(
        count_inet_sockets_for_pid(cli_b.id()),
        0,
        "client opened unexpected AF_INET/AF_INET6 socket"
    );
    cli_b_stdin.write_all(b"G").unwrap();
    cli_b_stdin.flush().unwrap();

    wait_for_marker(&mut srv_b_rd, "SRV_POST_FD", &mut srv_b_lines, "srv_san");
    wait_for_marker(&mut cli_b_rd, "CLI_POST_FD", &mut cli_b_lines, "cli_san");
    if let (Some(before), Some(after)) = (srv_fds_before, count_open_fds_for_pid(srv_b.id())) {
        assert_eq!(after, before, "server leaked open fds: before={before}, after={after}");
    }
    if let (Some(before), Some(after)) = (cli_fds_before, count_open_fds_for_pid(cli_b.id())) {
        assert_eq!(after, before, "client leaked open fds: before={before}, after={after}");
    }

    srv_b_stdin.write_all(b"G").unwrap();
    drop(srv_b_stdin);
    cli_b_stdin.write_all(b"G").unwrap();
    drop(cli_b_stdin);

    let srv_b_out = finish_child(srv_b, srv_b_rd, srv_b_lines);
    let cli_b_out = finish_child(cli_b, cli_b_rd, cli_b_lines);

    assert_eq!(srv_b_out.status.code(), Some(0), "srv_san:\n{}", report(&srv_b_out));
    assert_eq!(cli_b_out.status.code(), Some(0), "cli_san:\n{}", report(&cli_b_out));
    no_findings(&srv_b_out);
    no_findings(&cli_b_out);

    assert_eq!(
        parse_stat(&srv_b_out, "alloc_grow", "srv_san"),
        0,
        "srv_san alloc_grow != 0\n{}",
        report(&srv_b_out)
    );
    assert_eq!(
        parse_stat(&cli_b_out, "alloc_grow", "cli_san"),
        0,
        "cli_san alloc_grow != 0\n{}",
        report(&cli_b_out)
    );
    assert_zero_user_live(&srv_b_out, "srv_san");
    assert_zero_user_live(&cli_b_out, "cli_san");

    let srv_b_stdout = text(&srv_b_out.stdout);
    let cli_b_stdout = text(&cli_b_out.stdout);
    assert!(
        srv_b_stdout
            .lines()
            .any(|l| l == "srv_batch_span heap_delta 0 non_frame_allocs 0 bytes_new_delta 0 live_delta 0"),
        "srv_san steady-state allocated:\n{}",
        report(&srv_b_out)
    );
    assert!(
        cli_b_stdout
            .lines()
            .any(|l| l == "cli_batch_span heap_delta 0 non_frame_allocs 0 bytes_new_delta 0 live_delta 0"),
        "cli_san steady-state allocated:\n{}",
        report(&cli_b_out)
    );
    assert!(
        srv_b_stdout.lines().any(|l| l == "srv_ok true uds_live 0"),
        "srv_san uds_live failed:\n{}",
        report(&srv_b_out)
    );
    assert!(
        cli_b_stdout.lines().any(|l| l == "cli_ok true uds_live 0"),
        "cli_san uds_live failed:\n{}",
        report(&cli_b_out)
    );
}
