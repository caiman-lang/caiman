//! B-2519 (`std/grpc_net/`):
//! - Opaque `GrpcSafeStatus` (`E0706` compile-fail outside `std/grpc_net`), `E0406` on `Classified[T]`,
//!   and `0` raw internal error strings or `Classified[T]` payloads in `grpc-message` trailers.
//! - 5-phase middleware across unary and streaming; pre-arena GCRA/Bulkhead shed -> status `8` (`RESOURCE_EXHAUSTED`)
//!   in `0` steady-state heap allocations (`allocs_delta == 0`, `bytes_new_delta == 0`, `alloc_grow == 0`).
//! - `grpc.health.v1.Health` (`Check` & `Watch`) flipping automatically to `NOT_SERVING` on `DrainState` entry.
//! - `grpc.reflection.v1.ServerReflection` defaulting to `false` (`Unimplemented`) and serving static build-time
//!   descriptor `Bytes` (`0` runtime reflection) gated by mTLS admin `AuthProof`.

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off -Wall -Werror";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer -Wall -Werror";
const MARKERS: [&str; 5] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
    "SUMMARY:",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| private_dir(&repo().join("scratch/grpc_net_middleware"), "run"))
        .clone()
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

fn with_macos_homebrew_path(cmd: &mut Command) {
    if cfg!(target_os = "macos") {
        let mac_bin = repo().join("tools/macos/bin");
        if mac_bin.join("cc").exists() {
            let cur = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{}:{}", mac_bin.display(), cur));
        }
    }
}

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {msg}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{ctx}: sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn skip_77(why: &str) -> ! {
    eprintln!("SKIP {why}");
    std::process::exit(77);
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|_| skip_77("openssl binary absent"));
    assert!(out.status.success(), "openssl {} failed: {:?}", args[0], out.status.code());
}

fn ensure_certs() -> PathBuf {
    static CERTS: OnceLock<PathBuf> = OnceLock::new();
    CERTS
        .get_or_init(|| {
            let dir = scratch().join("certs");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("mkdir certs");
            let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];

            fs::write(
                dir.join("srv.ext"),
                "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();
            fs::write(
                dir.join("cli_ok.ext"),
                "subjectAltName=URI:spiffe://caiman.mesh/ns/prod/sa/admin\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();

            let mut ca_args = vec!["req", "-x509"];
            ca_args.extend(ec);
            ca_args.extend([
                "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=GrpcMw Test CA",
                "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign",
                "-addext", "subjectKeyIdentifier=hash",
                "-addext", "authorityKeyIdentifier=keyid:always",
            ]);
            openssl_in(&dir, &ca_args);

            for (csr, key, cert, cn, ext) in [
                ("srv.csr", "srv.key", "srv.pem", "/CN=localhost", "srv.ext"),
                ("cli_ok.csr", "cli_ok.key", "cli_ok.pem", "/CN=admin", "cli_ok.ext"),
            ] {
                let mut req = vec!["req", "-new"];
                req.extend(ec);
                req.extend(["-keyout", key, "-out", csr, "-subj", cn]);
                openssl_in(&dir, &req);
                openssl_in(
                    &dir,
                    &[
                        "x509", "-req", "-in", csr, "-CA", "ca.pem", "-CAkey", "ca.key",
                        "-CAcreateserial", "-out", cert, "-days", "2", "-extfile", ext,
                    ],
                );
            }
            dir
        })
        .clone()
}

fn run_bin(args: &[&str], envs: &[(&str, &str)], timeout_secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(timeout_secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[cfg(unix)]
fn run_with_pg_timeout(cmd: &mut Command, limit: std::time::Duration, what: &str) -> Output {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    cmd.process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = common::spawn_locked(cmd).unwrap_or_else(|e| panic!("{what}: spawn: {e}"));
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || { let mut v = Vec::new(); let _ = out_pipe.read_to_end(&mut v); v });
    let t_err = std::thread::spawn(move || { let mut v = Vec::new(); let _ = err_pipe.read_to_end(&mut v); v });
    let pgid = child.id() as i32;
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if start.elapsed() >= limit {
                    unsafe { kill(-pgid, 9); }
                    let _ = child.wait();
                    let so = text(&t_out.join().unwrap_or_default());
                    let se = text(&t_err.join().unwrap_or_default());
                    panic!("TIMEOUT: {what} exceeded {}s\n--- stdout ---\n{so}\n--- stderr ---\n{se}", limit.as_secs());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => panic!("{what}: wait: {e}"),
        }
    };
    Output {
        status,
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
    }
}

fn run_c_prog(name: &str, src: &str, sanitize: bool, stats: bool, args: &[&str], timeout_secs: u64) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write .cm");

    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg(&cm)
        .args(args)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if sanitize { SAN_FLAGS } else { O2_FLAGS })
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    }
    if sanitize {
        with_macos_homebrew_path(&mut cmd);
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    #[cfg(unix)]
    let out = run_with_pg_timeout(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"));
    #[cfg(not(unix))]
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

fn parse_stat_u64(stderr: &str, key: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("missing stats line in stderr:\n{stderr}"));
    let pat = format!(" {key}=");
    line.split(&pat)
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("missing `{key}=` in stats line:\n{line}"))
}

#[test]
fn t1_opaque_safe_status_e0706_e0406_and_error_firewall_scrub() {
    let cases = [
        (
            "e0706_safe_status_ctor.cm",
            "import std.grpc_ipc.grpc_wire;\nimport std.grpc_net.status;\npub fn main() {\n    let s = GrpcSafeStatus { code: GrpcStatus::Internal, public_msg: \"raw secret\", retry_pushback_ms: 0 };\n    discard s;\n}\n",
            "E0706",
        ),
        (
            "e0706_safe_status_field.cm",
            "import std.grpc_net.status;\npub fn main() {\n    let s = grpc_safe_ok();\n    print(s.public_msg);\n}\n",
            "E0706",
        ),
        (
            "e0406_classified_to_safe_status.cm",
            "import std.classified;\nimport std.grpc_ipc.grpc_wire;\nimport std.grpc_net.status;\npub fn main() {\n    let pii = classify(\"alice@example.org\");\n    let s = grpc_safe_status(GrpcStatus::Internal, pii, 0);\n    discard s;\n}\n",
            "E1401",
        ),
        (
            "e0406_classified_log.cm",
            "import std.classified;\npub fn main() {\n    let pii = classify(\"alice@example.org\");\n    log(pii);\n}\n",
            "E0406",
        ),
        (
            "e0406_classified_to_obs.cm",
            "import std.data;\nimport std.obs;\nimport std.classified;\npub fn main() {\n    let pii = classify(\"secret-ssn\");\n    var w = bytes_with_cap(256);\n    obs_log_begin(w, 40, 0, \"err\");\n    discard obs_f_str(w, \"detail\", pii);\n    discard obs_log_end(w);\n}\n",
            "E1401",
        ),
    ];

    for (fname, src, code) in cases {
        let p = scratch().join(fname);
        fs::write(&p, src).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], 60);
        assert!(!out.status.success(), "{fname} should fail with {code}\n{}", report(&out));
        assert!(
            text(&out.stderr).contains(code),
            "{fname}: expected {code} in stderr\n{}",
            report(&out)
        );
    }

    // Dual-engine verification on middleware.cm and health_reflect.cm
    for rel in ["std/grpc_net/middleware.cm", "std/grpc_net/health_reflect.cm"] {
        let out = run_bin(&["test", "--engine", "both", rel], &[("CAIMAN_LINT", "deny")], 180);
        assert!(out.status.success(), "{rel}: test --engine both failed\n{}", report(&out));
        assert!(
            text(&out.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
            "{rel}: engine diff or failure\n{}",
            report(&out)
        );
    }

    // Runtime scrub verification: raw error text never reaches grpc-message trailers or obs_log
    let scrub_prog = r#"
import std.data;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;

fn check_one(err: GrpcNetError, log: var Bytes) {
    let safe = grpc_safe_from_net_err(err, log);
    var wire = bytes_with_cap(256);
    if !grpc_safe_encode_trailers_only(wire, 1, safe, "") { exit(1); }
    let dec = match grpc_ipc_decode_unary(wire, 0, 4096, 0) { Ok(d) => d, Err(_) => { exit(2); return {}; } };
    let mb = bytes_from_str(dec.grpc_message);
    if bd_find(mb, bytes_from_str("secret_table"), 0) >= 0 { exit(3); }
    if bd_find(mb, bytes_from_str("tenant-pii"), 0) >= 0 { exit(4); }
    if bd_find(log, bytes_from_str("secret_table"), 0) >= 0 { exit(5); }
    if bd_find(log, bytes_from_str("tenant-pii"), 0) >= 0 { exit(6); }
}

pub fn main() {
    var log = bytes_with_cap(256);
    check_one(GrpcNetError::Status(GrpcStatus::Internal, "SQL syntax near secret_table"), log);
    check_one(GrpcNetError::Status(GrpcStatus::PermissionDenied, "tenant-pii-token-xyz"), log);
    check_one(GrpcNetError::WireError(GrpcError::ProtocolError), log);
    check_one(GrpcNetError::TlsVerifyFailed, log);
    print("scrub_ok");
}
"#;
    let sc_path = scratch().join("scrub_both.cm");
    fs::write(&sc_path, scrub_prog).unwrap();
    let interp = run_bin(&[sc_path.to_str().unwrap()], &[], 60);
    assert!(interp.status.success() && text(&interp.stdout).contains("scrub_ok"), "{}", report(&interp));
    let c_o2 = run_c_prog("t1_scrub_o2", scrub_prog, false, true, &[], 60);
    assert!(text(&c_o2.stdout).contains("scrub_ok"), "{}", report(&c_o2));
    let c_san = run_c_prog("t1_scrub_san", scrub_prog, true, true, &[], 60);
    assert!(text(&c_san.stdout).contains("scrub_ok"), "{}", report(&c_san));
}

#[test]
fn t2_five_phase_pipeline_and_zero_alloc_prearena_shed() {
    let prog = r#"
import std.data;
import std.apm.apm;
import std.ctx.ctx;
import std.auth.auth;
import std.resilience.gcra;
import std.resilience.bulkhead;
import std.h2.hpack;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.context_wire;
import std.grpc_net.streaming;
import std.grpc_net.middleware;

struct EchoSvc { tag: Int }

impl GrpcByteHandler for EchoSvc {
    fn method_shape(borrow self, path: Str): Int {
        let _ = self.tag;
        if path == "/svc.Demo/Ping" { 0 } else { -1 }
    }
    fn handle_unary(borrow self, ctx: borrow Context, method: Str, req_proto: borrow Bytes): Result[GrpcSafeStatus, Bytes] with Suspend, Clock {
        let _ = self.tag; let _ = method;
        if ctx_check(ctx) is Ok(_) {
            var out = bytes_with_cap(bytes_len(req_proto) + 3);
            bytes_push_copy(out, req_proto, 0, bytes_len(req_proto));
            bytes_push_copy(out, bytes_from_str(":ok"), 0, 3);
            Ok(out)
        } else {
            Err(grpc_safe_status(GrpcStatus::DeadlineExceeded, "deadline exceeded", 0))
        }
    }
    fn handle_server_stream(borrow self, ctx: borrow Context, method: Str, req_proto: borrow Bytes, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {
        let _ = self.tag; let _ = ctx; let _ = method; let _ = req_proto; let _ = tx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }
    fn handle_client_stream(borrow self, ctx: borrow Context, method: Str, rx: borrow GrpcServerRecvStream): Result[GrpcSafeStatus, Bytes] with Suspend, Clock {
        let _ = self.tag; let _ = ctx; let _ = method; let _ = rx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }
    fn handle_bidi_stream(borrow self, ctx: borrow Context, method: Str, rx: borrow GrpcServerRecvStream, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {
        let _ = self.tag; let _ = ctx; let _ = method; let _ = rx; let _ = tx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }
}

fn hex_nib(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 }
    else if c >= 97 && c <= 102 { c - 87 }
    else if c >= 65 && c <= 70 { c - 55 }
    else { -1 }
}

fn hex_to_bytes(s: Str): Bytes {
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var out = bytes_with_cap(n / 2);
    var i = 0;
    while i + 1 < n {
        let hi = hex_nib(widen(bytes_get(b, i)));
        let lo = hex_nib(widen(bytes_get(b, i + 1)));
        bytes_push_be(out, 1, hi * 16 + lo);
        i = i + 2;
    }
    out
}

pub fn main() with Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Suspend, Clock {
    let pub_hex = arg(0);
    let tok_ok = arg(1);
    let tok_forged = arg(2);
    // 1. Zero-allocation GCRA pre-arena shed check over 10,000 iterations
    var lim = match gcra_new(16, 8, 10, 0, FullPolicy::Reject) { Ok(l) => l, Err(_) => { exit(1); return {}; } };
    let tkey = bytes_from_str("tenant01");
    // Prime first hit at t = 1s (consumes burst=0 allowance)
    if grpc_mw_phase1_shed_gcra(lim, tkey, 1000000000) is Err(_) { exit(2); }

    var rec = apm_recorder_new(4);
    let sp = apm_span_begin_str(rec, -1, "shed_10k");
    var i = 0;
    while i < 10000 {
        match grpc_mw_phase1_shed_gcra(lim, tkey, 1000000000) {
            Ok(_) => { exit(3); },
            Err(st) => {
                if grpc_status_code(grpc_safe_code(st)) != 8 { exit(4); }
            },
        }
        i = i + 1;
    }
    discard apm_span_end(rec, sp);
    let sum = match apm_span_summary(rec, sp) { Some(s) => s, None => { exit(5); return {}; } };
    if sum.allocs_delta != 0 || sum.bytes_new_delta != 0 || sum.live_delta != 0 {
        print("shed_alloc_leak", sum.allocs_delta, sum.bytes_new_delta, sum.live_delta);
        exit(6);
    }

    // 2. 5-phase middleware with real Ed25519 VerifyKey + ReplayRing + Bulkhead + GCRA
    let pol = match verify_policy_default("https://127.0.0.1", "api.caiman", 60) { Ok(p) => p, Err(_) => { exit(7); return {}; } };
    let vk = match verify_key_ed25519(hex_to_bytes(pub_hex)) { Ok(k) => k, Err(_) => { exit(8); return {}; } };
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 2, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 10 }) {
        Ok(b) => b, Err(_) => { exit(9); return {}; },
    };
    let mw0 = grpc_mw_cfg_default();
    let mw1 = grpc_mw_with_bulkhead(mw0, bh);
    let mw = grpc_mw_with_auth(mw1, vk, pol);

    var hv_bad = vb_new(256);
    discard vb_push(hv_bad, bytes_from_str(":method")); discard vb_push(hv_bad, bytes_from_str("POST"));
    discard vb_push(hv_bad, bytes_from_str(":path")); discard vb_push(hv_bad, bytes_from_str("/svc.Demo/Ping"));
    discard vb_push(hv_bad, bytes_from_str(":authority")); discard vb_push(hv_bad, bytes_from_str("127.0.0.1"));
    discard vb_push(hv_bad, bytes_from_str("content-type")); discard vb_push(hv_bad, bytes_from_str("application/grpc+proto"));
    let bg = ctx_background();
    let ib_bad = match grpc_ctx_from_headers(bg, hv_bad, bytes_new(0), false, 1000000000) { Ok(x) => x, Err(_) => { exit(10); return {}; } };
    var obs = bytes_with_cap(256);
    let svc = EchoSvc { tag: 1 };
    match grpc_mw_run_unary(mw, svc, ib_bad, hv_bad, bytes_from_str("hi"), obs) {
        Ok(_) => { exit(11); },
        Err(st) => { if grpc_status_code(grpc_safe_code(st)) != 16 { exit(12); } },
    }

    // Forged signature with valid JSON claims -> rejected with gRPC Unauthenticated (16)
    var hv_forged = vb_new(512);
    discard vb_push(hv_forged, bytes_from_str(":method")); discard vb_push(hv_forged, bytes_from_str("POST"));
    discard vb_push(hv_forged, bytes_from_str(":path")); discard vb_push(hv_forged, bytes_from_str("/svc.Demo/Ping"));
    discard vb_push(hv_forged, bytes_from_str(":authority")); discard vb_push(hv_forged, bytes_from_str("127.0.0.1"));
    discard vb_push(hv_forged, bytes_from_str("content-type")); discard vb_push(hv_forged, bytes_from_str("application/grpc+proto"));
    discard vb_push(hv_forged, bytes_from_str("authorization")); discard vb_push(hv_forged, bytes_from_str("Bearer " + tok_forged));
    let ib_forged = match grpc_ctx_from_headers(bg, hv_forged, bytes_new(0), false, 1000000000) { Ok(x) => x, Err(_) => { exit(13); return {}; } };
    match grpc_mw_run_unary(mw, svc, ib_forged, hv_forged, bytes_from_str("hi"), obs) {
        Ok(_) => { exit(14); },
        Err(st) => { if grpc_status_code(grpc_safe_code(st)) != 16 { exit(15); } },
    }

    // Valid OpenSSL-signed EdDSA JWT -> passes 5-phase pipeline
    var hv_ok = vb_new(512);
    discard vb_push(hv_ok, bytes_from_str(":method")); discard vb_push(hv_ok, bytes_from_str("POST"));
    discard vb_push(hv_ok, bytes_from_str(":path")); discard vb_push(hv_ok, bytes_from_str("/svc.Demo/Ping"));
    discard vb_push(hv_ok, bytes_from_str(":authority")); discard vb_push(hv_ok, bytes_from_str("127.0.0.1"));
    discard vb_push(hv_ok, bytes_from_str("content-type")); discard vb_push(hv_ok, bytes_from_str("application/grpc+proto"));
    discard vb_push(hv_ok, bytes_from_str("authorization")); discard vb_push(hv_ok, bytes_from_str("Bearer " + tok_ok));
    let ib_ok = match grpc_ctx_from_headers(bg, hv_ok, bytes_new(0), false, 1000000000) { Ok(x) => x, Err(_) => { exit(16); return {}; } };
    match grpc_mw_run_unary(mw, svc, ib_ok, hv_ok, bytes_from_str("hi"), obs) {
        Ok(rep) => { if !bytes_eq_str(rep, "hi:ok") { exit(17); } },
        Err(_) => { exit(18); },
    }

    // Replayed jti -> rejected with gRPC Unauthenticated (16)
    let ib_rep = match grpc_ctx_from_headers(bg, hv_ok, bytes_new(0), false, 1000000000) { Ok(x) => x, Err(_) => { exit(19); return {}; } };
    match grpc_mw_run_unary(mw, svc, ib_rep, hv_ok, bytes_from_str("hi"), obs) {
        Ok(_) => { exit(20); },
        Err(st) => { if grpc_status_code(grpc_safe_code(st)) != 16 { exit(21); } },
    }
    print("mw_5phase_zero_alloc_shed_ok");
}
"#;

    let b64url = |data: &[u8]| -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::new();
        for chunk in data.chunks(3) {
            let b0 = chunk[0] as usize;
            let b1 = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
            s.push(T[b0 >> 2] as char);
            s.push(T[((b0 & 3) << 4) | (b1 >> 4)] as char);
            if chunk.len() > 1 {
                s.push(T[((b1 & 15) << 2) | (b2 >> 6)] as char);
            }
            if chunk.len() > 2 {
                s.push(T[b2 & 63] as char);
            }
        }
        s
    };

    let ed_dir = scratch().join("ed25519");
    let _ = fs::create_dir_all(&ed_dir);
    openssl_in(&ed_dir, &["genpkey", "-algorithm", "Ed25519", "-out", "ed.key"]);
    openssl_in(&ed_dir, &["pkey", "-in", "ed.key", "-pubout", "-outform", "DER", "-out", "ed.pub.der"]);
    let der = fs::read(ed_dir.join("ed.pub.der")).expect("read ed.pub.der");
    assert_eq!(der.len(), 44);
    let pub_hex: String = der[12..44].iter().map(|b| format!("{b:02x}")).collect();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let hdr_b64 = b64url(br#"{"alg":"EdDSA","typ":"JWT"}"#);
    let claims_json = format!(
        r#"{{"iss":"https://127.0.0.1","aud":"api.caiman","sub":"u1","jti":"jti-mw-01","exp":{exp}}}"#
    );
    let signing_input = format!("{hdr_b64}.{}", b64url(claims_json.as_bytes()));
    fs::write(ed_dir.join("msg.bin"), signing_input.as_bytes()).unwrap();
    openssl_in(&ed_dir, &["pkeyutl", "-sign", "-inkey", "ed.key", "-rawin", "-in", "msg.bin", "-out", "sig.bin"]);
    let mut sig = fs::read(ed_dir.join("sig.bin")).expect("read sig.bin");
    assert_eq!(sig.len(), 64);
    let tok_ok = format!("{signing_input}.{}", b64url(&sig));
    sig[0] ^= 0xff;
    let tok_forged = format!("{signing_input}.{}", b64url(&sig));

    let out_o2 = run_c_prog("t2_mw_o2", prog, false, true, &[&pub_hex, &tok_ok, &tok_forged], 60);
    let se_o2 = text(&out_o2.stderr);
    assert!(text(&out_o2.stdout).contains("mw_5phase_zero_alloc_shed_ok"), "{}", report(&out_o2));
    assert!(parse_stat_u64(&se_o2, "live") <= 16, "unexpected live blocks:\n{se_o2}");

    let out_san = run_c_prog("t2_mw_san", prog, true, true, &[&pub_hex, &tok_ok, &tok_forged], 60);
    assert!(text(&out_san.stdout).contains("mw_5phase_zero_alloc_shed_ok"), "{}", report(&out_san));
}

#[test]
fn t3_health_check_and_watch_flip_to_not_serving_on_drain_and_reflection_mtls_gate() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");
    let cli_cert = certs.join("cli_ok.pem");
    let cli_key = certs.join("cli_ok.key");

    let ports = free_ports(2);
    let p_tls = ports[0].to_string();
    let p_mtls = ports[1].to_string();

    let common = r#"
import std.data;
import std.io;
import std.acl;
import std.authz.authz;
import std.ctx.ctx;
import std.ctx.drain;
import std.syncx.watch;
import std.tls.tls;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.h2_server;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.context_wire;
import std.grpc_net.streaming;
import std.grpc_net.middleware;
import std.grpc_net.health_reflect;

fn tls_write_all(c: borrow Conn, s: borrow TlsSession, b: borrow Bytes, dl: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    let n = bytes_len(b); var off = 0;
    while off < n {
        match tls_send(c, s, b, off, n - off, dl) {
            Ok(w) => { if w <= 0 { return false; } off = off + w; },
            Err(_) => { return false; },
        }
    }
    true
}

fn enc_req_hdrs(path: Str): Bytes {
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(128); var vs = vb_new(128);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":authority")); discard vb_push(vs, bytes_from_str("127.0.0.1"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    discard vb_push(ns, bytes_from_str("content-type")); discard vb_push(vs, bytes_from_str("application/grpc+proto"));
    var hb = bytes_with_cap(128);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn mk_grpc_frame(payload: borrow Bytes): Bytes {
    var f = bytes_with_cap(bytes_len(payload) + 5);
    discard grpc_frame_encode(f, false, payload, 65536);
    f
}

fn d32(seed: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (seed * 31 + i * 17 + 7) & 255); i = i + 1; }
    b
}

fn handle_hr_req(
    req: H2StreamReq,
    mw: GrpcMiddlewareHandle,
    cfg: GrpcServerCfg,
    health_rx: WatchRx[Int],
    dh: DrainHandle
) with Suspend, Clock {
    let bg = ctx_background();
    let acc = match grpc_server_accept_req(req, mw, cfg, bg) { Ok(a) => a, Err(_) => { return {}; } };
    let GrpcAcceptedStream { inbound, rx, tx, permit_id } = acc;
    let m = inbound.method_path;
    var st = grpc_safe_ok();
    if m == "/grpc.health.v1.Health/Check" {
        match grpc_server_recv_bytes(rx, inbound.ctx) {
            Ok(it) => match grpc_health_handle_check(health_rx, it.msg) {
                Ok(resp) => { discard grpc_server_send_bytes(tx, inbound.ctx, resp); },
                Err(s) => { st = s; },
            },
            Err(_) => { st = grpc_safe_status(GrpcStatus::Internal, "recv err", 0); },
        }
    } else if m == "/grpc.health.v1.Health/Watch" {
        discard grpc_server_recv_bytes(rx, inbound.ctx);
        match grpc_health_handle_watch(inbound.ctx, health_rx, dh, tx) {
            Ok(_) => {},
            Err(s) => { st = s; },
        }
    } else if m == "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo" {
        if !cfg.enable_reflection {
            let rcfg = grpc_reflect_cfg_disabled();
            match grpc_server_recv_bytes(rx, inbound.ctx) {
                Ok(it) => match grpc_reflect_handle(rcfg, inbound.is_mtls, None, it.msg) {
                    Ok(desc) => { discard grpc_server_send_bytes(tx, inbound.ctx, desc); },
                    Err(s) => { st = s; },
                },
                Err(_) => { st = grpc_safe_status(GrpcStatus::Internal, "recv err", 0); },
            }
        } else {
            var pol = match authz_pure_policy_new(1) { Ok(p) => p, Err(_) => { exit(20); return {}; } };
            var reg = match authz_pure_registry_new(1) { Ok(r) => r, Err(_) => { exit(21); return {}; } };
            let sa = d32(1); let sg = d32(2); let ta = d32(10); let sp = d32(20); let z = bytes_new(32);
            discard authz_pure_registry_upsert(reg, sa, ta, sp, 1, 5);
            discard authz_pure_registry_upsert(reg, sg, ta, sp, 2, 1);
            discard authz_pure_policy_allow_bit(pol, 0, 1);
            let rule = AbacRule {
                perm_bit: 1, require_same_tenant: false, allow_cross_tenant: false,
                min_clearance: 3, prod_only: true, require_spiffe_match: false,
                expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000,
            };
            discard authz_pure_policy_set_rule(pol, rule, z);
            let exp = wall_clock_ms() + 60000;
            let adm_p = match authz_pure_proof_bind(reg, "adm@mesh", "t", "spiffe://adm", sa, ta, sp, exp) { Ok(p) => p, Err(_) => { exit(22); return {}; } };
            let gst_p = match authz_pure_proof_bind(reg, "gst@mesh", "t", "spiffe://gst", sg, ta, sp, exp) { Ok(p) => p, Err(_) => { exit(23); return {}; } };
            let rcfg = grpc_reflect_cfg_static(bytes_from_str("CAIMAN_FDP_STATIC_V1"), pol, reg, 1);
            match grpc_server_recv_bytes(rx, inbound.ctx) {
                Ok(it) => {
                    let has_guest = bytes_eq_str(it.msg, "guest");
                    let has_none = bytes_eq_str(it.msg, "none");
                    let rr = if has_none {
                        grpc_reflect_handle(rcfg, inbound.is_mtls, None, it.msg)
                    } else if has_guest {
                        grpc_reflect_handle_with_proof(rcfg, inbound.is_mtls, gst_p, it.msg)
                    } else {
                        grpc_reflect_handle_with_proof(rcfg, inbound.is_mtls, adm_p, it.msg)
                    };
                    match rr {
                        Ok(desc) => { discard grpc_server_send_bytes(tx, inbound.ctx, desc); },
                        Err(s) => { st = s; },
                    }
                },
                Err(_) => { st = grpc_safe_status(GrpcStatus::Internal, "recv err", 0); },
            }
        }
    } else {
        st = grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0);
    }
    grpc_server_finish_stream(tx, st, "", mw, permit_id);
}

fn hr_accept_loop(
    req_ch: Channel[H2StreamReq],
    mw: GrpcMiddlewareHandle,
    cfg: GrpcServerCfg,
    health_rx: WatchRx[Int],
    dh: DrainHandle,
    done: Channel[Int]
) with Suspend, Spawn, Clock {
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        discard spawn handle_hr_req(req, mw, cfg, health_rx, dh);
    }
    discard send(done, 1);
}

fn srv_runner(srv: GrpcServer, req_ch: Channel[H2StreamReq], dh: DrainHandle, port: Int, rdy: Channel[Int], done: Channel[Int]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    discard grpc_server_listen_and_serve(srv, req_ch, dh, port, rdy);
    grpc_server_close(srv);
    discard send(done, 1);
}

fn decode_health_status(msg: borrow Bytes): Int {
    match proto_decode_tag(msg, 0) {
        Ok(t) => match proto_decode_varint64(msg, t.next_pos) { Ok(v) => v.lo, Err(_) => -1 },
        Err(_) => -1,
    }
}

fn rpc_once(c: borrow Conn, s: borrow TlsSession, sid: Int, path: Str, payload: borrow Bytes, out_body: var Bytes, out_status: var Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    var w = bytes_with_cap(256);
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, sid, enc_req_hdrs(path));
    discard h2_encode_frame(w, H2_DATA, H2_FLAG_END_STREAM, sid, mk_grpc_frame(payload));
    if !tls_write_all(c, s, w, 3000) { return false; }

    var rx = bytes_with_cap(4096); var tmp = bytes_new(16384);
    var gbuf = bytes_with_cap(4096); var dec = hpack_table_new(4096, 8192);
    var end_seen = false; var steps = 0;
    while !end_seen && steps < 50 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 80) { Ok(n) => { bytes_push_copy(rx, tmp, 0, n); }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.stream_id == sid && hdr.frame_type == H2_DATA {
                if hdr.length > 0 { bytes_push_copy(gbuf, rx, pos + 9, hdr.length); }
                match grpc_reassemble_next_frame(gbuf, 65536) {
                    Ok(it) => if it.has_msg { bytes_clear(out_body); bytes_push_copy(out_body, it.msg, 0, bytes_len(it.msg)); },
                    Err(_) => { return false; },
                }
            } else if hdr.stream_id == sid && hdr.frame_type == H2_HEADERS {
                var pairs = vb_new(256);
                if hpack_decode_block(dec, bd_sub(rx, pos + 9, hdr.length), pairs) is Ok(cnt) {
                    var i = 0;
                    while i < cnt {
                        if bytes_eq_str(vb_get(pairs, i * 2), "grpc-status") {
                            match str_from_bytes(vb_get(pairs, i * 2 + 1)) {
                                Ok(vs) => match parse_int(vs) { Ok(code) => { out_status = code; }, Err(_) => {} },
                                Err(_) => {},
                            }
                        }
                        i = i + 1;
                    }
                }
                if (hdr.flags & H2_FLAG_END_STREAM) != 0 { end_seen = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    end_seen
}
"#;

    let main_tls = r#"
pub fn main() with Foreign[Tls], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let sc = arg(1); let sk = arg(2);
    let p_tls = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };

    // 1. Default server: enable_reflection == false -> Health/Check SERVING, Watch flips on drain, Reflection -> Unimplemented(12)
    let ctx1 = match tls_ctx_server_opts(sc, sk, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(3); -1 },
    };
    let cfg1 = grpc_server_cfg_default(H2TransportMode::TlsAlpnH2);
    if cfg1.enable_reflection { exit(4); }
    let srv1 = match grpc_server_new(cfg1, ctx1, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(5); return {}; } };
    let hrx1 = grpc_server_health_rx(srv1);
    let dh1 = match drain_install(500) { Ok(d) => d, Err(_) => { exit(6); return {}; } };
    let mw1 = grpc_mw_actor_spawn(grpc_mw_cfg_default());
    let req1: Channel[H2StreamReq] = channel(16, Block);
    let rdy1: Channel[Int] = channel(1, Block); let sdone1: Channel[Int] = channel(1, Block); let adone1: Channel[Int] = channel(1, Block);
    discard spawn hr_accept_loop(req1.clone(), mw1, cfg1, hrx1, dh1, adone1.clone());
    discard spawn srv_runner(srv1, req1.clone(), dh1, p_tls, rdy1, sdone1);
    discard recv(rdy1);

    let cli_tls = match tls_ctx_client_opts(ca, TlsProfile::HighThroughput) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(7); -1 },
    };
    net_deadline(3000); let c1 = match tcp_connect_to("127.0.0.1", p_tls) { Ok(x) => x, Err(_) => { exit(8); return {}; } }; net_deadline(0);
    let s1 = match tls_session_new(cli_tls, "localhost") { Some(x) => x, None => { discard c1.close(); exit(9); return {}; } };
    if tls_connect(c1, s1, 3000) is Err(_) { exit(10); }
    var p1 = bytes_with_cap(128); discard h2_encode_preface(p1); discard h2_encode_frame(p1, H2_SETTINGS, 0, 0, bytes_new(0));
    discard tls_write_all(c1, s1, p1, 3000);

    var b_out = bytes_with_cap(256); var gs = -1;
    if !rpc_once(c1, s1, 1, "/grpc.health.v1.Health/Check", bytes_new(0), b_out, gs) || gs != 0 || decode_health_status(b_out) != 1 { exit(11); }
    gs = -1;
    if !rpc_once(c1, s1, 3, "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo", bytes_from_str("admin"), b_out, gs) || gs != 12 { exit(12); }

    // Open Watch (stream 5), read initial SERVING(1), then trigger drain -> Watch emits NOT_SERVING(2)!
    var ww = bytes_with_cap(256);
    discard h2_encode_frame(ww, H2_HEADERS, H2_FLAG_END_HEADERS, 5, enc_req_hdrs("/grpc.health.v1.Health/Watch"));
    discard h2_encode_frame(ww, H2_DATA, H2_FLAG_END_STREAM, 5, mk_grpc_frame(bytes_new(0)));
    discard tls_write_all(c1, s1, ww, 3000);

    var rx_w = bytes_with_cap(4096); var tmp_w = bytes_new(16384); var gbuf_w = bytes_with_cap(512);
    var saw_serv = false; var saw_not_serv = false; var triggered = false; var wsteps = 0;
    while !saw_not_serv && wsteps < 80 {
        wsteps = wsteps + 1;
        match tls_recv(c1, s1, tmp_w, 50) { Ok(n) => { bytes_push_copy(rx_w, tmp_w, 0, n); }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx_w) {
            let hdr = match h2_frame_decode_header(rx_w, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx_w) { break; }
            if hdr.stream_id == 5 && hdr.frame_type == H2_DATA {
                if hdr.length > 0 { bytes_push_copy(gbuf_w, rx_w, pos + 9, hdr.length); }
                while true {
                    match grpc_reassemble_next_frame(gbuf_w, 4096) {
                        Ok(it) => {
                            if !it.has_msg { break; }
                            let stv = decode_health_status(it.msg);
                            if stv == 1 {
                                saw_serv = true;
                                if !triggered { drain_trigger(dh1, 200); triggered = true; }
                            } else if stv == 2 {
                                saw_not_serv = true;
                            }
                        },
                        Err(_) => { break; },
                    }
                }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx_w, pos); }
    }
    if !saw_serv || !saw_not_serv || watch_get(hrx1) != 2 { exit(13); }
    discard tls_shutdown_send(c1, s1, 100); discard s1.close(); discard c1.close();
    discard recv(sdone1);
    let rx0a = h2_stream_rx_new(0, 1, 65535); let tx0a = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req1, H2StreamReq { stream_id: 0, headers_vb: bytes_new(0), rx: rx0a, tx: tx0a, is_sse: false, peer_spiffe_id: bytes_new(0) });
    discard recv(adone1);
    grpc_mw_actor_close(mw1);
    if tls_sessions_live() != 0 { exit(14); }
    print("health_watch_drain_and_default_reflect_ok");
}
"#;

    let main_mtls = r#"
pub fn main() with Foreign[Tls], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let sc = arg(1); let sk = arg(2);
    let cc = arg(3); let ck = arg(4);
    let p_mtls = match parse_int(arg(5)) { Ok(p) => p, Err(_) => { exit(2); 0 } };

    // 2. Opt-in static reflection over mTLS gated by admin AuthProof
    let ctx2 = match tls_ctx_server_mtls_opts(sc, sk, ca, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(14); -1 },
    };
    var acl2 = acl_tab_new();
    discard h2_server_acl_allow_spiffe(acl2, bytes_from_str("spiffe://caiman.mesh/ns/prod/sa/admin"), 1);
    let cfg_base = grpc_server_cfg_default(H2TransportMode::MtlsSpiffe);
    let cfg2 = GrpcServerCfg {
        h2_cfg: cfg_base.h2_cfg, max_recv_msg_bytes: cfg_base.max_recv_msg_bytes,
        max_send_msg_bytes: cfg_base.max_send_msg_bytes, max_rpc_timeout_ns: cfg_base.max_rpc_timeout_ns,
        per_msg_arena_budget: cfg_base.per_msg_arena_budget, enable_reflection: true,
    };
    let srv2 = match grpc_server_new(cfg2, ctx2, acl2) { Ok(s) => s, Err(_) => { exit(15); return {}; } };
    let hrx2 = grpc_server_health_rx(srv2);
    let dh2 = match drain_install(500) { Ok(d) => d, Err(_) => { exit(16); return {}; } };
    let mw2 = grpc_mw_actor_spawn(grpc_mw_cfg_default());
    let req2: Channel[H2StreamReq] = channel(16, Block);
    let rdy2: Channel[Int] = channel(1, Block); let sdone2: Channel[Int] = channel(1, Block); let adone2: Channel[Int] = channel(1, Block);
    discard spawn hr_accept_loop(req2.clone(), mw2, cfg2, hrx2, dh2, adone2.clone());
    discard spawn srv_runner(srv2, req2.clone(), dh2, p_mtls, rdy2, sdone2);
    discard recv(rdy2);

    let cli_mtls = match tls_ctx_client_mtls(ca, cc, ck) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(17); -1 },
    };
    net_deadline(3000); let c2 = match tcp_connect_to("127.0.0.1", p_mtls) { Ok(x) => x, Err(_) => { exit(18); return {}; } }; net_deadline(0);
    let s2 = match tls_session_new(cli_mtls, "localhost") { Some(x) => x, None => { discard c2.close(); exit(19); return {}; } };
    if tls_connect(c2, s2, 3000) is Err(_) { exit(24); }
    var p1 = bytes_with_cap(128); discard h2_encode_preface(p1); discard h2_encode_frame(p1, H2_SETTINGS, 0, 0, bytes_new(0));
    discard tls_write_all(c2, s2, p1, 3000);

    var b_out = bytes_with_cap(256); var gs = -1;
    if !rpc_once(c2, s2, 1, "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo", bytes_from_str("none"), b_out, gs) || gs != 16 { exit(25); }
    gs = -1;
    if !rpc_once(c2, s2, 3, "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo", bytes_from_str("guest"), b_out, gs) || gs != 7 { exit(26); }
    gs = -1;
    if !rpc_once(c2, s2, 5, "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo", bytes_from_str("admin"), b_out, gs) || gs != 0 || !bytes_eq_str(b_out, "CAIMAN_FDP_STATIC_V1") { exit(27); }

    discard tls_shutdown_send(c2, s2, 100); discard s2.close(); discard c2.close();
    drain_trigger(dh2, 200);
    discard recv(sdone2);
    let rx0b = h2_stream_rx_new(0, 1, 65535); let tx0b = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req2, H2StreamReq { stream_id: 0, headers_vb: bytes_new(0), rx: rx0b, tx: tx0b, is_sse: false, peer_spiffe_id: bytes_new(0) });
    discard recv(adone2);
    grpc_mw_actor_close(mw2);

    if tls_sessions_live() != 0 { exit(28); }
    print("reflect_mtls_authproof_ok", tls_sessions_live());
}
"#;

    let prog_tls = format!("{common}\n{main_tls}");
    let prog_mtls = format!("{common}\n{main_mtls}");

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();
    let cc_s = cli_cert.to_string_lossy().into_owned();
    let ck_s = cli_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out_tls = run_c_prog(
            "t3_health_tls",
            &prog_tls,
            sanitize,
            true,
            &[&ca_s, &sc_s, &sk_s, &p_tls],
            120,
        );
        assert!(text(&out_tls.stdout).contains("health_watch_drain_and_default_reflect_ok"), "{}", report(&out_tls));

        let out_mtls = run_c_prog(
            "t3_reflect_mtls",
            &prog_mtls,
            sanitize,
            true,
            &[&ca_s, &sc_s, &sk_s, &cc_s, &ck_s, &p_mtls],
            120,
        );
        assert!(text(&out_mtls.stdout).contains("reflect_mtls_authproof_ok 0"), "{}", report(&out_mtls));
    }
}
