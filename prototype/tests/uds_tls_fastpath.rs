//! B-2490 (`std/uds_tls/` fast path):
//! 1. Event-driven sub-millisecond readiness polling (`ppoll` on Linux, `poll` on macOS/POSIX) eliminating the 1 ms
//!    `nanosleep` timer-slack bottleneck: cross-process `AF_UNIX` (`0600` + `PEERCRED`) + TLS 1.3 mTLS (`ALPN "h2"`)
//!    650-byte unary round-trips achieve `p50 < 150 us` and `p95 < 300 us`.
//! 2. Zero-allocation `uds_tls_send_all` and `uds_tls_recv_into` over caller-owned reusable `Bytes` slabs across
//!    40,000-byte multi-TLS-record transfers at non-zero offsets and 200 steady-state 650-byte round-trips with
//!    0 per-iteration allocations, `alloc_grow=0`, `live=0` / `live_delta=0`, `uds_tls_live() == 0`, 0 IPv4/IPv6 sockets,
//!    and 0 ASan/UBSan/LSan findings.
//! 3. Bounds validation (`Err(Protocol)`), `n == 0` (`Ok(0)`), clean `close_notify` (`Err(Closed)`), abrupt EOF without
//!    `close_notify` (`Err(Truncated)`), and idle-peer deadline expiry (`Err(Timeout)`), with `uds_tls_live() == 0`.

mod common;

use common::{output_within, private_dir, scaled};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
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

static BUILD_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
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

fn parse_stats(stderr: &str, label: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("{label}: missing `stats: ` line in stderr:\n{stderr}"));
    line["stats: ".len()..]
        .split_whitespace()
        .map(|kv| {
            let (k, v) = kv
                .split_once('=')
                .unwrap_or_else(|| panic!("{label}: malformed stat `{kv}` in `{line}`"));
            let parsed = v
                .parse::<u64>()
                .unwrap_or_else(|_| panic!("{label}: non-integer stat `{kv}` in `{line}`"));
            (k.to_string(), parsed)
        })
        .collect()
}

fn fresh_dir(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo().join("scratch/uds_tls_fastpath"), "run"));
    let dir = root.join(label);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 test scratch dir");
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
    std::fs::write(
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
        "/CN=UdsTls Fastpath Test CA",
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

    for (cert, key, cn) in [("srv.pem", "srv.key", "/CN=localhost"), ("cli.pem", "cli.key", "/CN=client")] {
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

fn cc_bin() -> String {
    let macos_cc = repo().join("tools/macos/bin/cc");
    if cfg!(target_os = "macos") && macos_cc.is_file() {
        macos_cc.display().to_string()
    } else {
        "cc".to_string()
    }
}

fn cc_path() -> String {
    let macos_wrapper = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_wrapper.join("cc").is_file() {
        let cur = std::env::var("PATH").unwrap_or_default();
        format!("{}:{cur}", macos_wrapper.display())
    } else {
        std::env::var("PATH").unwrap_or_default()
    }
}

fn build_caiman_bin(dir: &Path, cm_name: &str, bin_name: &str, cflags: &str, use_apm: bool) -> PathBuf {
    let _g = BUILD_C.lock().unwrap_or_else(|e| e.into_inner());
    let c_path = dir.join(format!("{bin_name}.c"));
    let bin_path = dir.join(bin_name);

    let mut emit_cmd = Command::new(BIN);
    emit_cmd
        .args(["--emit-c", cm_name, "-o"])
        .arg(&c_path)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    let emit_out = output_within(&mut emit_cmd, scaled(120), &format!("emit-c {cm_name}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        emit_out.status.success(),
        "--emit-c {cm_name} failed:\n{}",
        report(&emit_out)
    );

    let mut cc_cmd = Command::new(cc_bin());
    cc_cmd
        .args(cflags.split_whitespace())
        .arg("-o")
        .arg(&bin_path)
        .arg(&c_path)
        .arg(repo().join("std/uds_tls/cm_uds_tls.c"));
    if use_apm {
        cc_cmd.arg(repo().join("std/apm/cm_apm_clock.c"));
    }
    cc_cmd.args(["-lssl", "-lcrypto", "-lm"]);
    let cc_out = output_within(&mut cc_cmd, scaled(120), &format!("cc {bin_name}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        cc_out.status.success(),
        "cc {bin_name} failed:\n{}",
        report(&cc_out)
    );
    bin_path
}

fn has_line(out: &Output, want: &str) -> bool {
    text(&out.stdout).lines().any(|l| l == want)
}

fn count_inet_sockets_for_pid(pid: u32) -> usize {
    #[cfg(target_os = "macos")]
    {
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
        if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
            for entry in rd.flatten() {
                if let Ok(link) = std::fs::read_link(entry.path()) {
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
            if let Ok(content) = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")) {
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

// =============================================================================
// 1. Cross-process AF_UNIX (0600 + PEERCRED) + TLS 1.3 mTLS (ALPN "h2") 650B
//    unary round-trip latency: 30 warmup + 300 measured, p50 < 150 us, p95 < 300 us
// =============================================================================

#[test]
fn uds_tls_cross_process_mtls_unary_p50_under_150us() {
    let dir = fresh_dir("cross_proc_p50");
    make_mtls_certs(&dir);

    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"uds_fp_bench\"\nlayer = 3\ndepends = [\"std\", \"uds_tls\", \"apm\"]\n",
    )
    .expect("write caiman.toml");

    let srv_cm = r#"import std.uds_tls.uds_tls;

fn recv_exact(conn: borrow UdsTlsConn, slab: var Bytes, base: Int, total: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var got = 0;
    while got < total {
        match uds_tls_recv_into(conn, slab, base + got, total - got, 10000) {
            Ok(n) => { got = got + n; },
            Err(_) => { return false; },
        }
    }
    true
}

fn serve_all(conn: borrow UdsTlsConn, rounds: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var slab = bytes_new(4096);
    var i = 0;
    while i < rounds {
        if !recv_exact(conn, slab, 0, 650) {
            return false;
        }
        let b0 = widen(bytes_get(slab, 0));
        bytes_put_be(slab, 0, 1, (b0 + 1) % 256);
        match uds_tls_send_all(conn, slab, 0, 650, 10000) {
            Ok(n) => {
                if n != 650 { return false; }
            },
            Err(_) => { return false; },
        }
        i = i + 1;
    }
    true
}

fn main() with Foreign[UdsTls], Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {
        Ok(id) => id,
        Err(_) => -1,
    };
    var ok = false;
    match uds_listen_0600("fast.sock", 8) {
        Ok(l) => {
            print("READY");
            match uds_accept_mtls_h2(sctx, l, -1, 10000) {
                Ok(c) => {
                    ok = serve_all(c, 330);
                    discard uds_tls_shutdown(c, 5000);
                    discard c.close();
                },
                Err(_) => {},
            }
            discard l.close();
        },
        Err(_) => {},
    }
    print("SRV_DONE", ok, uds_tls_live());
}
"#;

    let cli_cm = r#"import std.uds_tls.uds_tls;
import std.apm.apm;

fn recv_exact(conn: borrow UdsTlsConn, slab: var Bytes, base: Int, total: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var got = 0;
    while got < total {
        match uds_tls_recv_into(conn, slab, base + got, total - got, 10000) {
            Ok(n) => { got = got + n; },
            Err(_) => { return false; },
        }
    }
    true
}

fn run_bench(conn: borrow UdsTlsConn, samples_ns: var Bytes): Bool with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    if uds_tls_version(conn) != 772 || uds_tls_verify_code(conn) != 0 {
        return false;
    }
    if uds_tls_peer_uid(conn) != uds_current_uid() {
        return false;
    }
    var alpn = bytes_new(8);
    if uds_tls_alpn(conn, alpn) != 2 || widen(bytes_get(alpn, 0)) != 104 || widen(bytes_get(alpn, 1)) != 50 {
        return false;
    }
    var slab = bytes_new(4096);
    var k = 0;
    while k < 650 {
        bytes_put_be(slab, k, 1, (k * 37 + 11) % 256);
        k = k + 1;
    }
    let tail_want = widen(bytes_get(slab, 649));
    var i = 0;
    while i < 330 {
        let tag = i % 251;
        bytes_put_be(slab, 0, 1, tag);
        let t0 = apm_now_ns();
        let sent_ok = match uds_tls_send_all(conn, slab, 0, 650, 10000) {
            Ok(n) => n == 650,
            Err(_) => false,
        };
        if !sent_ok {
            return false;
        }
        if !recv_exact(conn, slab, 1024, 650) {
            return false;
        }
        let dt = apm_now_ns() - t0;
        if widen(bytes_get(slab, 1024)) != (tag + 1) % 256 || widen(bytes_get(slab, 1024 + 649)) != tail_want {
            return false;
        }
        if i >= 30 {
            bytes_put_be(samples_ns, (i - 30) * 8, 8, dt);
        }
        i = i + 1;
    }
    true
}

fn main() with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") {
        Ok(id) => id,
        Err(_) => -1,
    };
    var samples_ns = bytes_new(300 * 8);
    var ok = false;
    match uds_connect_mtls_h2(cctx, "fast.sock", "localhost", -1, 10000) {
        Ok(c) => {
            ok = run_bench(c, samples_ns);
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    if ok {
        var idx = 0;
        while idx < 300 {
            print("SAMPLE_NS", bytes_get_be(samples_ns, idx * 8, 8));
            idx = idx + 1;
        }
    }
    print("CLI_DONE", ok, uds_tls_live());
}
"#;

    std::fs::write(dir.join("server.cm"), srv_cm).expect("write server.cm");
    std::fs::write(dir.join("client.cm"), cli_cm).expect("write client.cm");

    let srv_bin = build_caiman_bin(&dir, "server.cm", "srv_o2", O2_FLAGS, false);
    let cli_bin = build_caiman_bin(&dir, "client.cm", "cli_o2", O2_FLAGS, true);

    let mut srv_cmd = Command::new(&srv_bin);
    srv_cmd
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut srv_child = common::spawn_locked(&mut srv_cmd).expect("spawn srv_o2");
    let mut srv_rd = BufReader::new(srv_child.stdout.take().expect("srv stdout"));
    let mut ready_line = String::new();
    let n = srv_rd.read_line(&mut ready_line).expect("read srv READY");
    assert!(n > 0 && ready_line.trim() == "READY", "unexpected server startup line: {ready_line:?}");

    let mut cli_cmd = Command::new(&cli_bin);
    cli_cmd.current_dir(&dir);
    let cli_out = output_within(&mut cli_cmd, scaled(60), "cli_o2 330 unary mTLS round-trips")
        .unwrap_or_else(|e| panic!("{e}"));

    let mut srv_rest = String::new();
    srv_rd.read_to_string(&mut srv_rest).expect("read srv remaining stdout");
    let mut srv_err = String::new();
    srv_child
        .stderr
        .take()
        .expect("srv stderr")
        .read_to_string(&mut srv_err)
        .expect("read srv stderr");
    let srv_status = srv_child.wait().expect("wait srv_o2");

    assert_eq!(cli_out.status.code(), Some(0), "client failed:\n{}", report(&cli_out));
    assert_eq!(
        srv_status.code(),
        Some(0),
        "server failed: stdout={srv_rest}\nstderr={srv_err}"
    );
    assert!(has_line(&cli_out, "CLI_DONE true 0"), "{}", report(&cli_out));
    assert!(
        srv_rest.lines().any(|l| l == "SRV_DONE true 0"),
        "server stdout:\n{srv_rest}\nstderr:\n{srv_err}"
    );

    let mut samples_ns: Vec<u64> = text(&cli_out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("SAMPLE_NS "))
        .map(|s| s.trim().parse::<u64>().expect("parse SAMPLE_NS"))
        .collect();
    assert_eq!(samples_ns.len(), 300, "expected 300 latency samples");
    samples_ns.sort_unstable();

    let min_us = samples_ns[0] as f64 / 1000.0;
    let p50_us = samples_ns[150] as f64 / 1000.0;
    let p95_us = samples_ns[285] as f64 / 1000.0;
    let p99_us = samples_ns[297] as f64 / 1000.0;
    eprintln!(
        "uds_tls cross-process mTLS 650B unary RTT (300 samples, -O2): min={min_us:.2} us, p50={p50_us:.2} us, p95={p95_us:.2} us, p99={p99_us:.2} us"
    );
    assert!(
        p50_us < 150.0,
        "expected cross-process mTLS 650B unary p50 < 150 us, got {p50_us:.2} us (p95={p95_us:.2} us)"
    );
    assert!(
        p95_us < 300.0,
        "expected cross-process mTLS 650B unary p95 < 300 us, got {p95_us:.2} us (p50={p50_us:.2} us)"
    );
}

// =============================================================================
// 2. Zero-alloc slab multi-TLS-record (40,000B at non-zero offsets) + 200 x 650B
//    steady-state round-trips under ASan+UBSan+LSan + CAIMAN_STATS=1
// =============================================================================

#[test]
fn uds_tls_zero_alloc_slab_multi_record_and_stats_clean() {
    let dir = fresh_dir("zero_alloc_slab");
    make_mtls_certs(&dir);

    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"uds_fp_slab\"\nlayer = 3\ndepends = [\"std\", \"uds_tls\"]\n",
    )
    .expect("write caiman.toml");

    let srv_cm = r#"import std.uds_tls.uds_tls;

fn recv_exact(conn: borrow UdsTlsConn, slab: var Bytes, base: Int, total: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var got = 0;
    while got < total {
        match uds_tls_recv_into(conn, slab, base + got, total - got, 15000) {
            Ok(n) => { got = got + n; },
            Err(_) => { return false; },
        }
    }
    true
}

fn verify_and_transform_40k(slab: var Bytes, base: Int): Bool {
    var i = 0;
    while i < 40000 {
        let got = widen(bytes_get(slab, base + i));
        let want = (i * 131 + 17) % 256;
        if got != want {
            return false;
        }
        bytes_put_be(slab, base + i, 1, (got + 9) % 256);
        i = i + 1;
    }
    true
}

fn heap_allocs(): Int with Clock {
    runtime_stat(12) + runtime_stat(13) + runtime_stat(14) + runtime_stat(15)
}

fn run_server(): Bool with Foreign[UdsTls], Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {
        Ok(id) => id,
        Err(_) => { return false; },
    };
    var slab = bytes_new(65536);
    var ok = false;
    match uds_listen_0600("slab.sock", 8) {
        Ok(l) => {
            print("READY");
            match uds_accept_mtls_h2(sctx, l, -1, 15000) {
                Ok(c) => {
                    let multi_ok = recv_exact(c, slab, 2048, 40000)
                        && verify_and_transform_40k(slab, 2048)
                        && (match uds_tls_send_all(c, slab, 2048, 40000, 15000) {
                            Ok(n) => n == 40000,
                            Err(_) => false,
                        });
                    let heap0 = heap_allocs();
                    let slive0 = runtime_stat(2);
                    var steady_ok = multi_ok;
                    var iter = 0;
                    while steady_ok && iter < 200 {
                        if !recv_exact(c, slab, 4096, 650) {
                            steady_ok = false;
                        } else {
                            let tag = widen(bytes_get(slab, 4096));
                            bytes_put_be(slab, 4096, 1, (tag + 3) % 256);
                            steady_ok = match uds_tls_send_all(c, slab, 4096, 650, 15000) {
                                Ok(n) => n == 650,
                                Err(_) => false,
                            };
                        }
                        iter = iter + 1;
                    }
                    let heap_delta = heap_allocs() - heap0;
                    let slive_delta = runtime_stat(2) - slive0;
                    ok = steady_ok && heap_delta == 0 && slive_delta == 0;
                    discard uds_tls_shutdown(c, 5000);
                    discard c.close();
                },
                Err(_) => {},
            }
            discard l.close();
        },
        Err(_) => {},
    }
    ok
}

fn main() with Foreign[UdsTls], Suspend, Clock {
    let ok = run_server();
    print("SRV_SLAB", ok, "uds_live", uds_tls_live());
}
"#;

    let cli_cm = r#"import std.uds_tls.uds_tls;

fn recv_exact(conn: borrow UdsTlsConn, slab: var Bytes, base: Int, total: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var got = 0;
    while got < total {
        match uds_tls_recv_into(conn, slab, base + got, total - got, 15000) {
            Ok(n) => { got = got + n; },
            Err(_) => { return false; },
        }
    }
    true
}

fn heap_allocs(): Int with Clock {
    runtime_stat(12) + runtime_stat(13) + runtime_stat(14) + runtime_stat(15)
}

fn fill_and_check_40k(conn: borrow UdsTlsConn, slab: var Bytes): Bool with Foreign[UdsTls], Suspend, Clock {
    var i = 0;
    while i < 40000 {
        bytes_put_be(slab, 1024 + i, 1, (i * 131 + 17) % 256);
        i = i + 1;
    }
    let sent_ok = match uds_tls_send_all(conn, slab, 1024, 40000, 15000) {
        Ok(n) => n == 40000,
        Err(_) => false,
    };
    if !sent_ok || !recv_exact(conn, slab, 24576, 40000) {
        return false;
    }
    var j = 0;
    while j < 40000 {
        let want = (((j * 131 + 17) % 256) + 9) % 256;
        if widen(bytes_get(slab, 24576 + j)) != want {
            return false;
        }
        j = j + 1;
    }
    true
}

fn run_client(): Bool with Foreign[UdsTls], Suspend, Clock, Disk {
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") {
        Ok(id) => id,
        Err(_) => { return false; },
    };
    var slab = bytes_new(65536);
    var k = 0;
    while k < 650 {
        bytes_put_be(slab, 512 + k, 1, (k * 29 + 5) % 256);
        k = k + 1;
    }
    var ok = false;
    match uds_connect_mtls_h2(cctx, "slab.sock", "localhost", -1, 15000) {
        Ok(c) => {
            let multi_ok = fill_and_check_40k(c, slab);
            print("OPEN_HOLD");
            discard stdin_read(slab, 0, 8);

            let heap0 = heap_allocs();
            let slive0 = runtime_stat(2);
            var steady_ok = multi_ok;
            var iter = 0;
            while steady_ok && iter < 200 {
                let tag = iter % 251;
                bytes_put_be(slab, 512, 1, tag);
                let s_ok = match uds_tls_send_all(c, slab, 512, 650, 15000) {
                    Ok(n) => n == 650,
                    Err(_) => false,
                };
                if !s_ok || !recv_exact(c, slab, 8192, 650) {
                    steady_ok = false;
                } else if widen(bytes_get(slab, 8192)) != (tag + 3) % 256
                    || widen(bytes_get(slab, 8192 + 649)) != widen(bytes_get(slab, 512 + 649))
                {
                    steady_ok = false;
                }
                iter = iter + 1;
            }
            let heap_delta = heap_allocs() - heap0;
            let slive_delta = runtime_stat(2) - slive0;
            ok = steady_ok && heap_delta == 0 && slive_delta == 0;
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    ok
}

fn main() with Foreign[UdsTls], Suspend, Clock, Disk {
    let ok = run_client();
    print("CLI_SLAB", ok, "uds_live", uds_tls_live());
}
"#;

    std::fs::write(dir.join("srv_slab.cm"), srv_cm).expect("write srv_slab.cm");
    std::fs::write(dir.join("cli_slab.cm"), cli_cm).expect("write cli_slab.cm");

    let srv_bin = build_caiman_bin(&dir, "srv_slab.cm", "srv_san", SAN_FLAGS, false);
    let cli_bin = build_caiman_bin(&dir, "cli_slab.cm", "cli_san", SAN_FLAGS, false);

    let mut srv_cmd = Command::new(&srv_bin);
    srv_cmd
        .current_dir(&dir)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut srv_child = common::spawn_locked(&mut srv_cmd).expect("spawn srv_san");
    let mut srv_rd = BufReader::new(srv_child.stdout.take().expect("srv stdout"));
    let mut srv_line = String::new();
    let n = srv_rd.read_line(&mut srv_line).expect("read srv READY");
    assert!(n > 0 && srv_line.trim() == "READY", "unexpected srv line: {srv_line:?}");

    let mut cli_cmd = Command::new(&cli_bin);
    cli_cmd
        .current_dir(&dir)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cli_child = common::spawn_locked(&mut cli_cmd).expect("spawn cli_san");
    let mut cli_rd = BufReader::new(cli_child.stdout.take().expect("cli stdout"));
    let mut cli_err_pipe = cli_child.stderr.take().expect("cli stderr");

    let mut seen_cli = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let cn = cli_rd.read_line(&mut line).expect("read cli stdout");
        if cn == 0 {
            let mut err_s = String::new();
            let _ = cli_err_pipe.read_to_string(&mut err_s);
            panic!("cli_san exited before OPEN_HOLD: {seen_cli:?}\nstderr:\n{err_s}");
        }
        let trimmed = line.trim().to_string();
        if trimmed == "OPEN_HOLD" {
            break;
        }
        seen_cli.push(trimmed);
    }

    // Verify 0 IPv4/IPv6 sockets while both AF_UNIX mTLS processes hold live handles!
    assert_eq!(
        count_inet_sockets_for_pid(srv_child.id()),
        0,
        "srv_san opened unexpected IPv4/IPv6 socket"
    );
    assert_eq!(
        count_inet_sockets_for_pid(cli_child.id()),
        0,
        "cli_san opened unexpected IPv4/IPv6 socket"
    );

    {
        let mut stdin = cli_child.stdin.take().expect("cli stdin");
        let _ = stdin.write_all(b"\n");
    }

    let mut cli_rest = String::new();
    cli_rd.read_to_string(&mut cli_rest).expect("read cli rest");
    let mut cli_err = String::new();
    cli_err_pipe.read_to_string(&mut cli_err).expect("read cli stderr");
    let cli_status = cli_child.wait().expect("wait cli_san");
    let cli_out = Output {
        status: cli_status,
        stdout: format!("{}\n{cli_rest}", seen_cli.join("\n")).into_bytes(),
        stderr: cli_err.into_bytes(),
    };

    let mut srv_rest = String::new();
    srv_rd.read_to_string(&mut srv_rest).expect("read srv rest");
    let mut srv_err = String::new();
    srv_child
        .stderr
        .take()
        .expect("srv stderr")
        .read_to_string(&mut srv_err)
        .expect("read srv stderr");
    let srv_status = srv_child.wait().expect("wait srv_san");
    let srv_out = Output {
        status: srv_status,
        stdout: srv_rest.into_bytes(),
        stderr: srv_err.into_bytes(),
    };

    assert_eq!(cli_out.status.code(), Some(0), "{}", report(&cli_out));
    assert_eq!(srv_out.status.code(), Some(0), "{}", report(&srv_out));
    no_findings(&cli_out);
    no_findings(&srv_out);

    assert!(
        has_line(&cli_out, "CLI_SLAB true uds_live 0"),
        "{}",
        report(&cli_out)
    );
    assert!(
        has_line(&srv_out, "SRV_SLAB true uds_live 0"),
        "{}",
        report(&srv_out)
    );

    let cli_stats = parse_stats(&text(&cli_out.stderr), "cli_san");
    let srv_stats = parse_stats(&text(&srv_out.stderr), "srv_san");
    assert_eq!(cli_stats["alloc_grow"], 0, "cli_san alloc_grow != 0: {cli_stats:?}");
    assert_eq!(srv_stats["alloc_grow"], 0, "srv_san alloc_grow != 0: {srv_stats:?}");
    // Exactly 1 Bytes allocation in each process (the reusable 65,536-byte slab) across 40KB + 200x650B transfers!
    assert_eq!(cli_stats["bytes_new"], 1, "cli_san allocated extra Bytes: {cli_stats:?}");
    assert_eq!(srv_stats["bytes_new"], 1, "srv_san allocated extra Bytes: {srv_stats:?}");
    assert_eq!(cli_stats["alloc_bytes"], 1, "cli_san alloc_bytes != 1: {cli_stats:?}");
    assert_eq!(srv_stats["alloc_bytes"], 1, "srv_san alloc_bytes != 1: {srv_stats:?}");
    assert_eq!(cli_stats["alloc_bytescap"], 0, "cli_san alloc_bytescap != 0: {cli_stats:?}");
    assert_eq!(srv_stats["alloc_bytescap"], 0, "srv_san alloc_bytescap != 0: {srv_stats:?}");
    // Standalone Caiman binaries retain the 6 fixed process-init tables until rt_release_all() after rt_stats_report.
    assert_eq!(cli_stats["live"], 6, "cli_san leaked user blocks: {cli_stats:?}");
    assert_eq!(srv_stats["live"], 6, "srv_san leaked user blocks: {srv_stats:?}");

    // Also run under `caiman-proto test --engine c --sanitize --json` where UNIT_COUNTERS directly verifies `"live":0`
    // across both 40,000B multi-record and 200 steady-state 650B slab round-trips.
    let srv_pem = dir.join("srv.pem").display().to_string();
    let srv_key = dir.join("srv.key").display().to_string();
    let cli_pem = dir.join("cli.pem").display().to_string();
    let cli_key = dir.join("cli.key").display().to_string();
    let ca_pem = dir.join("ca.pem").display().to_string();

    let unit_cm = format!(
        r#"import std.uds_tls.uds_tls;

fn recv_exact_u(conn: borrow UdsTlsConn, slab: var Bytes, base: Int, total: Int): Bool with Foreign[UdsTls], Suspend, Clock {{
    var got = 0;
    while got < total {{
        match uds_tls_recv_into(conn, slab, base + got, total - got, 10000) {{
            Ok(n) => {{ got = got + n; }},
            Err(_) => {{ return false; }},
        }}
    }}
    true
}}

fn sp_echo_srv(sctx: Int, fd: Int, done: Channel[Bool]) with Foreign[UdsTls], Suspend, Clock {{
    var slab = bytes_new(65536);
    var ok = false;
    match uds_pipe_mtls_h2(sctx, fd, fd, "", -1, 10000) {{
        Ok(c) => {{
            if recv_exact_u(c, slab, 1024, 40000) {{
                ok = match uds_tls_send_all(c, slab, 1024, 40000, 10000) {{
                    Ok(n) => n == 40000,
                    Err(_) => false,
                }};
            }}
            var k = 0;
            while ok && k < 200 {{
                if !recv_exact_u(c, slab, 4096, 650) {{
                    ok = false;
                }} else {{
                    ok = match uds_tls_send_all(c, slab, 4096, 650, 10000) {{
                        Ok(n) => n == 650,
                        Err(_) => false,
                    }};
                }}
                k = k + 1;
            }}
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard send(done, ok);
}}

test "in-process socketpair 40k multi-record and 200x650B slab zero-leak unit" {{
    let sctx = match uds_tls_ctx_server("{srv_pem}", "{srv_key}", "{ca_pem}") {{ Ok(i) => i, Err(_) => -1 }};
    let cctx = match uds_tls_ctx_client("{ca_pem}", "{cli_pem}", "{cli_key}") {{ Ok(i) => i, Err(_) => -1 }};
    check sctx >= 0 && cctx >= 0;
    var fds = bytes_new(16);
    check uds_socketpair_fds(fds) is Ok(_);
    let fd0 = uds_fd_at(fds, 0);
    let fd1 = uds_fd_at(fds, 1);
    let done = channel(2, Block);
    spawn sp_echo_srv(sctx, fd0, done.clone());
    var slab = bytes_new(65536);
    var i = 0;
    while i < 40000 {{
        bytes_put_be(slab, 512 + i, 1, (i * 73 + 19) % 256);
        i = i + 1;
    }}
    match uds_pipe_mtls_h2(cctx, fd1, fd1, "localhost", -1, 10000) {{
        Ok(c) => {{
            check match uds_tls_send_all(c, slab, 512, 40000, 10000) {{ Ok(n) => n == 40000, Err(_) => false }};
            check recv_exact_u(c, slab, 22000, 40000);
            check widen(bytes_get(slab, 22000)) == 19;
            check widen(bytes_get(slab, 22000 + 39999)) == (39999 * 73 + 19) % 256;
            var k = 0;
            while k < 200 {{
                bytes_put_be(slab, 256, 1, k % 251);
                check match uds_tls_send_all(c, slab, 256, 650, 10000) {{ Ok(n) => n == 650, Err(_) => false }};
                check recv_exact_u(c, slab, 8192, 650);
                check widen(bytes_get(slab, 8192)) == k % 251;
                k = k + 1;
            }}
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        }},
        Err(_) => {{ check false; }},
    }}
    check recv(done);
    check uds_tls_live() == 0;
}}
"#
    );
    std::fs::write(dir.join("unit_slab.cm"), &unit_cm).expect("write unit_slab.cm");
    let _g = BUILD_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut unit_cmd = Command::new(BIN);
    unit_cmd
        .args(["test", "unit_slab.cm", "--engine", "c", "--sanitize", "--json"])
        .current_dir(&dir)
        .env("PATH", cc_path())
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    let unit_out = output_within(&mut unit_cmd, scaled(180), "caiman-proto test unit_slab.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unit_out.status.code(), Some(0), "{}", report(&unit_out));
    no_findings(&unit_out);
    assert!(
        text(&unit_out.stdout).contains("\"live\":0"),
        "expected unit test JSON report to verify `\"live\":0`\n{}",
        report(&unit_out)
    );
}

// =============================================================================
// 3. Bounds validation (Err(Protocol)), n == 0 (Ok(0)), clean close_notify
//    (Err(Closed)), abrupt fd close without close_notify (Err(Truncated)),
//    and idle-peer deadline expiry (Err(Timeout)) under ASan+UBSan+LSan
// =============================================================================

#[test]
fn uds_tls_recv_into_and_send_all_bounds_eof_and_timeout() {
    let dir = fresh_dir("bounds_eof_timeout");
    make_mtls_certs(&dir);

    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"uds_fp_bounds\"\nlayer = 3\ndepends = [\"std\", \"uds_tls\"]\n",
    )
    .expect("write caiman.toml");

    let prog = r#"import std.uds_tls.uds_tls;

fn is_proto(r: Result[UdsTlsError, Int]): Bool {
    match r {
        Err(e) => match e { UdsTlsError::Protocol => true, _ => false },
        Ok(_) => false,
    }
}

fn is_timeout(r: Result[UdsTlsError, Int]): Bool {
    match r {
        Err(e) => match e { UdsTlsError::Timeout => true, _ => false },
        Ok(_) => false,
    }
}

fn is_closed(r: Result[UdsTlsError, Int]): Bool {
    match r {
        Err(e) => match e { UdsTlsError::Closed => true, _ => false },
        Ok(_) => false,
    }
}

fn is_truncated(r: Result[UdsTlsError, Int]): Bool {
    match r {
        Err(e) => match e { UdsTlsError::Truncated => true, _ => false },
        Ok(_) => false,
    }
}

fn peer_clean_close(sctx: Int, fd: Int, done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_pipe_mtls_h2(sctx, fd, fd, "", -1, 5000) {
        Ok(c) => {
            var buf = bytes_new(16);
            discard uds_tls_recv_into(c, buf, 0, 16, 9223372036854775807);
            var y = 0;
            while y < 12 {
                yield();
                y = y + 1;
            }
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    discard send(done, 1);
}

fn peer_abrupt_close(sctx: Int, fd: Int, gate: Channel[Int], done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_pipe_mtls_h2(sctx, fd, fd, "", -1, 5000) {
        Ok(c) => {
            let msg = bytes_from_str("hi");
            discard uds_tls_send_all(c, msg, 0, 2, 5000);
            discard recv(gate);
            // Close underlying SSL + fd WITHOUT sending close_notify!
            discard c.close();
        },
        Err(_) => {},
    }
    discard send(done, 1);
}

fn peer_idle_hold(sctx: Int, fd: Int, gate: Channel[Int], done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_pipe_mtls_h2(sctx, fd, fd, "", -1, 5000) {
        Ok(c) => {
            discard recv(gate);
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    discard send(done, 1);
}

fn check_bounds_and_clean_close(sctx: Int, cctx: Int): Bool with Foreign[UdsTls], Spawn, Suspend, Clock {
    var fds = bytes_new(16);
    if !(uds_socketpair_fds(fds) is Ok(_)) { return false; }
    let fd0 = uds_fd_at(fds, 0);
    let fd1 = uds_fd_at(fds, 1);
    let done = channel(2, Block);
    spawn peer_clean_close(sctx, fd0, done.clone());

    var ok = false;
    match uds_pipe_mtls_h2(cctx, fd1, fd1, "localhost", -1, 5000) {
        Ok(c) => {
            var buf = bytes_new(64);
            let big = 4611686018427387904;

            let send_bounds = is_timeout(uds_tls_send_all(c, buf, 0, 4, 0))
                && is_timeout(uds_tls_send_all(c, buf, 0, 4, -5))
                && is_proto(uds_tls_send_all(c, buf, -1, 4, 1000))
                && is_proto(uds_tls_send_all(c, buf, 0, -1, 1000))
                && is_proto(uds_tls_send_all(c, buf, 65, 0, 1000))
                && is_proto(uds_tls_send_all(c, buf, 60, 5, 1000))
                && is_proto(uds_tls_send_all(c, buf, big, big, 1000));

            let zero_ok = (match uds_tls_send_all(c, buf, 0, 0, 1000) { Ok(n) => n == 0, Err(_) => false })
                && (match uds_tls_send_all(c, buf, 64, 0, 1000) { Ok(n) => n == 0, Err(_) => false });

            let recv_bounds = is_timeout(uds_tls_recv_into(c, buf, 0, 8, 0))
                && is_timeout(uds_tls_recv_into(c, buf, 0, 8, -1))
                && is_proto(uds_tls_recv_into(c, buf, -1, 8, 1000))
                && is_proto(uds_tls_recv_into(c, buf, 0, 0, 1000))
                && is_proto(uds_tls_recv_into(c, buf, 0, -4, 1000))
                && is_proto(uds_tls_recv_into(c, buf, 65, 1, 1000))
                && is_proto(uds_tls_recv_into(c, buf, 60, 5, 1000))
                && is_proto(uds_tls_recv_into(c, buf, big, big, 1000));

            // Trigger peer to send clean close_notify (with Int::MAX deadline_ms across >8 spins!)
            let fd_wrap_ok = uds_fd_at(fds, -1) == -1
                && uds_fd_at(fds, 2) == -1
                && uds_fd_at(fds, 2305843009213693951) == -1
                && uds_fd_at(fds, 2305843009213693952) == -1;
            let ping = bytes_from_str("ok");
            let ping_ok = match uds_tls_send_all(c, ping, 0, 2, 9223372036854775807) { Ok(n) => n == 2, Err(_) => false };
            let closed_ok = is_closed(uds_tls_recv_into(c, buf, 8, 32, 9223372036854775807));
            print("send_bounds", send_bounds, "zero_ok", zero_ok, "recv_bounds", recv_bounds, "closed_ok", fd_wrap_ok && ping_ok && closed_ok);
            ok = send_bounds && zero_ok && recv_bounds && fd_wrap_ok && ping_ok && closed_ok;
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    discard recv(done);
    ok
}

fn check_truncated_eof(sctx: Int, cctx: Int): Bool with Foreign[UdsTls], Spawn, Suspend, Clock {
    var fds = bytes_new(16);
    if !(uds_socketpair_fds(fds) is Ok(_)) { return false; }
    let fd0 = uds_fd_at(fds, 0);
    let fd1 = uds_fd_at(fds, 1);
    let gate = channel(2, Block);
    let done = channel(2, Block);
    spawn peer_abrupt_close(sctx, fd0, gate.clone(), done.clone());

    var ok = false;
    match uds_pipe_mtls_h2(cctx, fd1, fd1, "localhost", -1, 5000) {
        Ok(c) => {
            var buf = bytes_new(32);
            let first_ok = match uds_tls_recv_into(c, buf, 4, 16, 5000) {
                Ok(n) => n == 2 && widen(bytes_get(buf, 4)) == 104 && widen(bytes_get(buf, 5)) == 105,
                Err(_) => false,
            };
            discard send(gate, 1);
            let trunc_ok = is_truncated(uds_tls_recv_into(c, buf, 0, 16, 5000));
            print("truncated_ok", first_ok && trunc_ok);
            ok = first_ok && trunc_ok;
            discard c.close();
        },
        Err(_) => { discard send(gate, 1); },
    }
    discard recv(done);
    ok
}

fn check_idle_timeout(sctx: Int, cctx: Int): Bool with Foreign[UdsTls], Spawn, Suspend, Clock {
    var fds = bytes_new(16);
    if !(uds_socketpair_fds(fds) is Ok(_)) { return false; }
    let fd0 = uds_fd_at(fds, 0);
    let fd1 = uds_fd_at(fds, 1);
    let gate = channel(2, Block);
    let done = channel(2, Block);
    spawn peer_idle_hold(sctx, fd0, gate.clone(), done.clone());

    var ok = false;
    match uds_pipe_mtls_h2(cctx, fd1, fd1, "localhost", -1, 5000) {
        Ok(c) => {
            var buf = bytes_new(32);
            let t0 = monotonic_ms();
            let to_ok = is_timeout(uds_tls_recv_into(c, buf, 0, 16, 45));
            let elapsed = monotonic_ms() - t0;
            let bounded = elapsed >= 40 && elapsed < 2000;
            print("timeout_ok", to_ok && bounded);
            ok = to_ok && bounded;
            discard send(gate, 1);
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => { discard send(gate, 1); },
    }
    discard recv(done);
    ok
}

fn main() with Foreign[UdsTls], Spawn, Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    let b1 = sctx >= 0 && cctx >= 0 && check_bounds_and_clean_close(sctx, cctx);
    let b2 = sctx >= 0 && cctx >= 0 && check_truncated_eof(sctx, cctx);
    let b3 = sctx >= 0 && cctx >= 0 && check_idle_timeout(sctx, cctx);
    print("ALL_OK", b1 && b2 && b3, "uds_live", uds_tls_live());
}
"#;

    std::fs::write(dir.join("main.cm"), prog).expect("write main.cm");
    let bin = build_caiman_bin(&dir, "main.cm", "bounds_san", SAN_FLAGS, false);

    let mut cmd = Command::new(&bin);
    cmd.current_dir(&dir)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS", "1");
    let out = output_within(&mut cmd, scaled(120), "bounds_san")
        .unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    for want in [
        "send_bounds true zero_ok true recv_bounds true closed_ok true",
        "truncated_ok true",
        "timeout_ok true",
        "ALL_OK true uds_live 0",
    ] {
        assert!(has_line(&out, want), "missing `{want}`\n{}", report(&out));
    }
}
