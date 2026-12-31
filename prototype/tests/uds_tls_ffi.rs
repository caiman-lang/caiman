//! B-2387 (`std/uds_tls/`): Zero-port `AF_UNIX` (`0600` + `0700` dir + `LOCAL_PEERCRED` / `SO_PEERCRED`) and `socketpair` /
//! pipe IPC with mandatory mutual TLS 1.3 (`SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT`), ALPN `h2`, and
//! `AES-256-GCM` authenticated frame encryption.
//!
//! All ephemeral certificates, keys, and Unix domain sockets are created fresh under `scratch/uds_tls_ffi/` and never
//! committed. Programs run with `--run-c` under `-O0 -g -fsanitize=undefined,address` + `ASAN_OPTIONS=detect_leaks=1`.

mod common;

use common::{output_within, private_dir, scaled};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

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
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn fresh_dir(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo().join("scratch/uds_tls_ffi"), "run"));
    let dir = root.join(label);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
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
        "openssl {} failed with {:?}",
        args[0],
        out.status.code()
    );
}

/// Generates ephemeral mTLS certificates in `dir`:
/// - `ca.pem`/`ca.key`, `srv.pem`/`srv.key`, `cli.pem`/`cli.key` (both signed by `ca.pem`, SAN `DNS:localhost`)
/// - `ca2.pem`/`ca2.key`, `wrong_srv.pem`/`wrong_srv.key`, `wrong_cli.pem`/`wrong_cli.key` (untrusted second CA)
fn make_mtls_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    std::fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");

    for (ca, ca_key, srv, srv_key, cli, cli_key) in [
        ("ca.pem", "ca.key", "srv.pem", "srv.key", "cli.pem", "cli.key"),
        (
            "ca2.pem",
            "ca2.key",
            "wrong_srv.pem",
            "wrong_srv.key",
            "wrong_cli.pem",
            "wrong_cli.key",
        ),
    ] {
        let mut ca_args = vec!["req", "-x509"];
        ca_args.extend(ec);
        ca_args.extend([
            "-keyout",
            ca_key,
            "-out",
            ca,
            "-days",
            "2",
            "-subj",
            "/CN=UdsTls Test CA",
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

        for (cert, key, cn) in [(srv, srv_key, "/CN=localhost"), (cli, cli_key, "/CN=client")] {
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
                    ca,
                    "-CAkey",
                    ca_key,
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

fn caiman_cmd(dir: &Path, args: &[&str], san: bool) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    if san {
        cmd.env("PATH", cc_path())
            .env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    }
    cmd
}

fn write_app(dir: &Path, main_cm: &str) {
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"uds_tls_app\"\nlayer = 3\ndepends = [\"std\", \"uds_tls\"]\n",
    )
    .expect("write caiman.toml");
    std::fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_sanitized_app(label: &str, main_cm: &str, extra_args: &[&str]) -> (PathBuf, Output) {
    let dir = fresh_dir(label);
    make_mtls_certs(&dir);
    write_app(&dir, main_cm);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut args = vec!["--run-c", "main.cm"];
    args.extend_from_slice(extra_args);
    let mut cmd = caiman_cmd(&dir, &args, true);
    let out = output_within(&mut cmd, scaled(300), "caiman-proto --run-c main.cm (uds_tls)")
        .unwrap_or_else(|e| panic!("{e}"));
    (dir, out)
}

fn compile_c_peer(dir: &Path, name: &str, src: &str) -> PathBuf {
    let c_path = dir.join(format!("{name}.c"));
    let bin_path = dir.join(name);
    std::fs::write(&c_path, src).expect("write C peer source");
    let cc_bin = if cfg!(target_os = "macos") && repo().join("tools/macos/bin/cc").is_file() {
        repo().join("tools/macos/bin/cc").display().to_string()
    } else {
        "cc".to_string()
    };
    let mut cmd = Command::new(&cc_bin);
    cmd.args([
        "-O0",
        "-g",
        "-fsanitize=undefined,address",
        "-fno-omit-frame-pointer",
        "-Wall",
        "-Werror",
        "-o",
    ])
    .arg(&bin_path)
    .arg(&c_path)
    .args(["-lssl", "-lcrypto"]);
    let out = output_within(&mut cmd, scaled(120), "compile C peer").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "compile C peer failed:\n{}", report(&out));
    bin_path
}

fn lines(out: &Output) -> Vec<String> {
    text(&out.stdout).lines().map(|l| l.to_string()).collect()
}

fn has_line(out: &Output, want: &str) -> bool {
    lines(out).iter().any(|l| l == want)
}

fn count_inet_sockets_for_pid(pid: u32) -> usize {
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("/usr/sbin/lsof")
            .args(["-n", "-P", "-a", "-p", &pid.to_string(), "-i"])
            .output()
            .expect("run lsof");
        let s = text(&out.stdout);
        // Header line + socket lines when present; empty output means 0 open inet sockets.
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
// 1. Refuse AF_UNIX socket file or parent dir wider than 0600 / 0700 or symlink
// =============================================================================

#[test]
fn red_refuses_af_unix_socket_or_parent_dir_wider_than_0600_0700_or_symlink() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = fresh_dir("perms");
    make_mtls_certs(&dir);

    let wide_dir = dir.join("wide_dir");
    std::fs::create_dir_all(&wide_dir).unwrap();
    std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let safe_dir = dir.join("safe_dir");
    std::fs::create_dir_all(&safe_dir).unwrap();
    std::fs::set_permissions(&safe_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    let link_dir = dir.join("link_dir");
    symlink(&safe_dir, &link_dir).unwrap();

    let sock_symlink = safe_dir.join("sym.sock");
    let sock_target = safe_dir.join("real.sock");

    // Pre-create a symlink at sock_symlink pointing to sock_target
    symlink(&sock_target, &sock_symlink).unwrap();

    let rel_program = r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {
    match e {
        UdsTlsError::Perms => "Perms",
        UdsTlsError::Io => "Io",
        UdsTlsError::PeerCred => "PeerCred",
        UdsTlsError::Verify => "Verify",
        UdsTlsError::Alpn => "Alpn",
        UdsTlsError::Protocol => "Protocol",
        UdsTlsError::Crypto => "Crypto",
        UdsTlsError::Closed => "Closed",
        UdsTlsError::Truncated => "Truncated",
        _ => "Other",
    }
}

fn main() with Foreign[UdsTls], Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {
        Ok(id) => id,
        Err(_) => -1,
    };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") {
        Ok(id) => id,
        Err(_) => -1,
    };
    if sctx < 0 || cctx < 0 {
        print("ctx_fail");
    } else {
        match uds_listen_0600("wide_dir/s.sock", 8) {
            Ok(l) => { discard l.close(); print("wide_dir UNEXPECTED_OK"); },
            Err(e) => print("wide_dir", err_tag(e)),
        }
        match uds_listen_0600("link_dir/s.sock", 8) {
            Ok(l) => { discard l.close(); print("link_dir UNEXPECTED_OK"); },
            Err(e) => print("link_dir", err_tag(e)),
        }
        match uds_listen_0600("safe_dir/sym.sock", 8) {
            Ok(l) => { discard l.close(); print("sym_sock UNEXPECTED_OK"); },
            Err(e) => print("sym_sock", err_tag(e)),
        }
        match uds_connect_mtls_h2(cctx, "safe_dir/sym.sock", "localhost", -1, 1000) {
            Ok(c) => { discard c.close(); print("conn_sym UNEXPECTED_OK"); },
            Err(e) => print("conn_sym", err_tag(e)),
        }
        match uds_connect_mtls_h2(cctx, "wide_dir/s.sock", "localhost", -1, 1000) {
            Ok(c) => { discard c.close(); print("conn_wide_dir UNEXPECTED_OK"); },
            Err(e) => print("conn_wide_dir", err_tag(e)),
        }
        match uds_connect_mtls_h2(cctx, "safe_dir/mode0644.sock", "localhost", -1, 1000) {
            Ok(c) => { discard c.close(); print("conn_0644 UNEXPECTED_OK"); },
            Err(e) => print("conn_0644", err_tag(e)),
        }
    }
    print("live", uds_tls_live());
}
"#;
    // Bind a Unix socket at `safe_dir/mode0644.sock` (using relative path in `dir` to stay under SUN_LEN) and chmod 0644.
    let binder = compile_c_peer(
        &dir,
        "bind_0644",
        r#"
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#include <string.h>
int main(void) {
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return 1;
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, "safe_dir/mode0644.sock");
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) { close(fd); return 2; }
    if (listen(fd, 4) != 0) { close(fd); return 3; }
    if (chmod("safe_dir/mode0644.sock", 0644) != 0) { close(fd); return 4; }
    close(fd);
    return 0;
}
"#,
    );
    let b_out = Command::new(&binder).current_dir(&dir).output().expect("run bind_0644");
    assert!(b_out.status.success(), "bind_0644 failed: {}", report(&b_out));

    write_app(&dir, rel_program);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = caiman_cmd(&dir, &["--run-c", "main.cm"], true);
    let out = output_within(&mut cmd, scaled(300), "perms check").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    for want in [
        "wide_dir Perms",
        "link_dir Perms",
        "sym_sock Perms",
        "conn_sym Perms",
        "conn_wide_dir Perms",
        "conn_0644 Perms",
        "live 0",
    ] {
        assert!(has_line(&out, want), "missing `{want}`\n{}", report(&out));
    }
}

// =============================================================================
// 2. Refuse mismatched peer UID via LOCAL_PEERCRED (macOS) / SO_PEERCRED (Linux)
// =============================================================================

#[test]
fn red_refuses_mismatched_peer_uid_via_peercred() {
    let program = r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {
    match e {
        UdsTlsError::Perms => "Perms",
        UdsTlsError::Io => "Io",
        UdsTlsError::PeerCred => "PeerCred",
        UdsTlsError::Verify => "Verify",
        UdsTlsError::Alpn => "Alpn",
        UdsTlsError::Protocol => "Protocol",
        UdsTlsError::Crypto => "Crypto",
        UdsTlsError::Closed => "Closed",
        UdsTlsError::Truncated => "Truncated",
        _ => "Other",
    }
}

fn srv_task(sctx: Int, sock: Str, wrong_uid: Int, ch: Channel[Str], done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_listen_0600(sock, 8) {
        Ok(l) => {
            discard send(ch, "listening");
            match uds_accept_mtls_h2(sctx, l, wrong_uid, 5000) {
                Ok(c) => {
                    discard c.close();
                    discard send(ch, "accept UNEXPECTED_OK");
                },
                Err(e) => {
                    discard send(ch, "accept " + err_tag(e));
                },
            }
            discard l.close();
        },
        Err(e) => {
            discard send(ch, "listen_err " + err_tag(e));
        },
    }
    discard send(done, 1);
}

fn main() with Foreign[UdsTls], Spawn, Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    if sctx < 0 || cctx < 0 {
        print("ctx_fail");
    } else {
        let me = uds_current_uid();
        let wrong_uid = me + 1;
        let ch = channel(4, Block);
        let done = channel(2, Block);
        spawn srv_task(sctx, "peercred.sock", wrong_uid, ch.clone(), done.clone());
        let ready = recv(ch);
        print("srv_state", ready);

        match uds_connect_mtls_h2(cctx, "peercred.sock", "localhost", wrong_uid, 5000) {
            Ok(c) => { discard c.close(); print("client UNEXPECTED_OK"); },
            Err(e) => print("client", err_tag(e)),
        }
        let srv_res = recv(ch);
        print("srv_res", srv_res);
        discard recv(done);

        var fds = bytes_new(16);
        match uds_socketpair_fds(fds) {
            Ok(_) => {
                let fd0 = uds_fd_at(fds, 0);
                let fd1 = uds_fd_at(fds, 1);
                match uds_pipe_mtls_h2(sctx, fd0, fd0, "", wrong_uid, 2000) {
                    Ok(c) => { discard c.close(); print("pair UNEXPECTED_OK"); },
                    Err(e) => print("pair", err_tag(e)),
                }
                discard uds_fd_close(fd1);
            },
            Err(e) => print("pair_err", err_tag(e)),
        }
    }
    print("live", uds_tls_live());
}
"#;
    let (_dir, out) = run_sanitized_app("peercred", program, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    assert!(has_line(&out, "client PeerCred"), "{}", report(&out));
    assert!(has_line(&out, "srv_res accept PeerCred"), "{}", report(&out));
    assert!(has_line(&out, "pair PeerCred"), "{}", report(&out));
    assert!(has_line(&out, "live 0"), "{}", report(&out));
}

// =============================================================================
// 3. Refuse client without certificate or signed by wrong CA (mTLS)
// =============================================================================

#[test]
fn red_refuses_missing_or_untrusted_client_certificate_mtls() {
    // 3a: Caiman client context refuses empty cert/key; client signed by wrong CA (ca2) is refused by server.
    let program = r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {
    match e {
        UdsTlsError::Perms => "Perms",
        UdsTlsError::Io => "Io",
        UdsTlsError::PeerCred => "PeerCred",
        UdsTlsError::Verify => "Verify",
        UdsTlsError::Alpn => "Alpn",
        UdsTlsError::Protocol => "Protocol",
        UdsTlsError::Crypto => "Crypto",
        UdsTlsError::Closed => "Closed",
        UdsTlsError::Truncated => "Truncated",
        _ => "Other",
    }
}

fn srv_once(sctx: Int, sock: Str, ch: Channel[Str], done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_listen_0600(sock, 8) {
        Ok(l) => {
            discard send(ch, "listening");
            match uds_accept_mtls_h2(sctx, l, -1, 5000) {
                Ok(c) => { discard c.close(); discard send(ch, "UNEXPECTED_OK"); },
                Err(e) => { discard send(ch, err_tag(e)); },
            }
            discard l.close();
        },
        Err(e) => { discard send(ch, err_tag(e)); },
    }
    discard send(done, 1);
}

fn main() with Foreign[UdsTls], Spawn, Suspend, Clock {
    // Empty client cert/key must be refused at ctx creation
    match uds_tls_ctx_client("ca.pem", "", "") {
        Ok(_) => print("empty_cert UNEXPECTED_OK"),
        Err(e) => print("empty_cert", err_tag(e)),
    }

    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    // Client trusts ca.pem (so it trusts server), but presents wrong_cli.pem signed by ca2.pem!
    let cctx_wrong = match uds_tls_ctx_client("ca.pem", "wrong_cli.pem", "wrong_cli.key") { Ok(i) => i, Err(_) => -1 };
    if sctx < 0 || cctx_wrong < 0 {
        print("ctx_fail");
    } else {
        let ch = channel(4, Block);
        let done = channel(2, Block);
        spawn srv_once(sctx, "mtls_wrong_ca.sock", ch.clone(), done.clone());
        discard recv(ch);

        match uds_connect_mtls_h2(cctx_wrong, "mtls_wrong_ca.sock", "localhost", -1, 5000) {
            Ok(c) => { discard c.close(); print("wrong_cli_conn UNEXPECTED_OK"); },
            Err(e) => print("wrong_cli_conn", err_tag(e)),
        }
        print("wrong_cli_srv", recv(ch));
        discard recv(done);
    }
    print("live", uds_tls_live());
}
"#;
    let (_dir, out) = run_sanitized_app("mtls_wrong_ca", program, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    assert!(has_line(&out, "empty_cert Io"), "{}", report(&out));
    assert!(has_line(&out, "wrong_cli_srv Verify"), "{}", report(&out));
    assert!(has_line(&out, "live 0"), "{}", report(&out));

    // 3b: Raw OpenSSL peer connects WITHOUT a client certificate -> Caiman server MUST refuse!
    let dir = fresh_dir("mtls_nocert");
    make_mtls_certs(&dir);
    let nocert_peer = compile_c_peer(
        &dir,
        "nocert_peer",
        r#"
#include <openssl/ssl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <string.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (argc < 2) return 2;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", argv[1]);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) { close(fd); return 3; }
    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    SSL_CTX_set_min_proto_version(ctx, TLS1_3_VERSION);
    const unsigned char alpn[] = "\x02h2";
    SSL_CTX_set_alpn_protos(ctx, alpn, sizeof(alpn) - 1);
    SSL_CTX_load_verify_locations(ctx, "ca.pem", NULL);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    SSL *ssl = SSL_new(ctx);
    SSL_set_fd(ssl, fd);
    int r = SSL_connect(ssl);
    char buf[16];
    int rd = (r == 1) ? SSL_read(ssl, buf, sizeof(buf)) : -1;
    SSL_free(ssl);
    SSL_CTX_free(ctx);
    close(fd);
    return (r == 1 && rd > 0) ? 10 : 0;
}
"#,
    );

    let srv_prog = r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {
    match e {
        UdsTlsError::Verify => "Verify",
        UdsTlsError::Protocol => "Protocol",
        UdsTlsError::Alpn => "Alpn",
        _ => "Other",
    }
}

fn main() with Foreign[UdsTls], Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    match uds_listen_0600("nocert.sock", 8) {
        Ok(l) => {
            print("READY");
            match uds_accept_mtls_h2(sctx, l, -1, 5000) {
                Ok(c) => { discard c.close(); print("srv UNEXPECTED_OK"); },
                Err(e) => print("srv_refused", err_tag(e)),
            }
            discard l.close();
        },
        Err(e) => print("listen_err", err_tag(e)),
    }
    print("live", uds_tls_live());
}
"#;
    write_app(&dir, srv_prog);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut srv = caiman_cmd(&dir, &["--run-c", "main.cm"], true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server");
    let mut rd = BufReader::new(srv.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        let n = rd.read_line(&mut line).expect("read server stdout");
        assert!(n > 0, "server exited before READY");
        if line.trim() == "READY" {
            break;
        }
    }
    let mut cli_cmd = Command::new(&nocert_peer);
    cli_cmd.arg("nocert.sock").current_dir(&dir).env("ASAN_OPTIONS", "detect_leaks=1");
    let cli_out = output_within(&mut cli_cmd, scaled(60), "nocert_peer").unwrap();
    assert_eq!(cli_out.status.code(), Some(0), "{}", report(&cli_out));
    no_findings(&cli_out);

    let mut rest = String::new();
    std::io::Read::read_to_string(&mut rd, &mut rest).unwrap();
    let status = srv.wait().unwrap();
    assert_eq!(status.code(), Some(0), "server rest: {rest}");
    assert!(rest.lines().any(|l| l == "srv_refused Verify"), "server output:\n{rest}");
    assert!(rest.lines().any(|l| l == "live 0"), "server output:\n{rest}");
}

// =============================================================================
// 4. Refuse TLS session without ALPN `h2` (no ALPN or `http/1.1`)
// =============================================================================

#[test]
fn red_refuses_tls_session_without_alpn_h2() {
    let dir = fresh_dir("alpn");
    make_mtls_certs(&dir);
    let alpn_peer = compile_c_peer(
        &dir,
        "alpn_peer",
        r#"
#include <openssl/ssl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <string.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (argc < 3) return 2;
    const char *mode = argv[1]; // "none" or "http11"
    const char *sock = argv[2];
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", sock);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) { close(fd); return 3; }
    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    SSL_CTX_set_min_proto_version(ctx, TLS1_3_VERSION);
    if (strcmp(mode, "http11") == 0) {
        const unsigned char alpn[] = "\x08http/1.1";
        SSL_CTX_set_alpn_protos(ctx, alpn, sizeof(alpn) - 1);
    }
    SSL_CTX_load_verify_locations(ctx, "ca.pem", NULL);
    SSL_CTX_use_certificate_chain_file(ctx, "cli.pem");
    SSL_CTX_use_PrivateKey_file(ctx, "cli.key", SSL_FILETYPE_PEM);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    SSL *ssl = SSL_new(ctx);
    SSL_set_fd(ssl, fd);
    int r = SSL_connect(ssl);
    SSL_free(ssl);
    SSL_CTX_free(ctx);
    close(fd);
    return (r == 1) ? 10 : 0;
}
"#,
    );

    for mode in ["none", "http11"] {
        let srv_prog = format!(
            r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {{
    match e {{
        UdsTlsError::Alpn => "Alpn",
        UdsTlsError::Verify => "Verify",
        UdsTlsError::Protocol => "Protocol",
        _ => "Other",
    }}
}}

fn main() with Foreign[UdsTls], Suspend, Clock {{
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {{ Ok(i) => i, Err(_) => -1 }};
    match uds_listen_0600("alpn_{mode}.sock", 8) {{
        Ok(l) => {{
            print("READY");
            match uds_accept_mtls_h2(sctx, l, -1, 5000) {{
                Ok(c) => {{ discard c.close(); print("srv UNEXPECTED_OK"); }},
                Err(e) => print("srv_refused", err_tag(e)),
            }}
            discard l.close();
        }},
        Err(e) => print("listen_err", err_tag(e)),
    }}
    print("live", uds_tls_live());
}}
"#
        );
        write_app(&dir, &srv_prog);
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut srv = caiman_cmd(&dir, &["--run-c", "main.cm"], true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let mut rd = BufReader::new(srv.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            let n = rd.read_line(&mut line).expect("read stdout");
            assert!(n > 0, "server exited before READY");
            if line.trim() == "READY" {
                break;
            }
        }
        let mut cli_cmd = Command::new(&alpn_peer);
        cli_cmd
            .args([mode, &format!("alpn_{mode}.sock")])
            .current_dir(&dir)
            .env("ASAN_OPTIONS", "detect_leaks=1");
        let cli_out = output_within(&mut cli_cmd, scaled(60), "alpn_peer").unwrap();
        assert_eq!(cli_out.status.code(), Some(0), "mode={mode}\n{}", report(&cli_out));
        no_findings(&cli_out);

        let mut rest = String::new();
        std::io::Read::read_to_string(&mut rd, &mut rest).unwrap();
        let status = srv.wait().unwrap();
        assert_eq!(status.code(), Some(0), "mode={mode}: {rest}");
        assert!(
            rest.lines().any(|l| l == "srv_refused Alpn"),
            "mode={mode} output:\n{rest}"
        );
        assert!(rest.lines().any(|l| l == "live 0"), "mode={mode} output:\n{rest}");
    }

    // Also verify Caiman client refuses a peer server that does not negotiate ALPN h2
    let alpn_srv = compile_c_peer(
        &dir,
        "alpn_srv",
        r#"
#include <openssl/ssl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#include <string.h>
#include <stdio.h>
static int sel_http11(SSL *s, const unsigned char **out, unsigned char *olen, const unsigned char *in, unsigned int ilen, void *arg) {
    (void)s; (void)out; (void)olen; (void)in; (void)ilen; (void)arg;
    return SSL_TLSEXT_ERR_NOACK;
}
int main(void) {
    unlink("no_h2_srv.sock");
    int lfd = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, "no_h2_srv.sock");
    if (bind(lfd, (struct sockaddr *)&addr, sizeof(addr)) != 0) return 2;
    chmod("no_h2_srv.sock", 0600);
    if (listen(lfd, 4) != 0) return 3;
    printf("READY\n");
    fflush(stdout);
    int cfd = accept(lfd, NULL, NULL);
    if (cfd < 0) return 4;
    SSL_CTX *ctx = SSL_CTX_new(TLS_server_method());
    SSL_CTX_set_min_proto_version(ctx, TLS1_3_VERSION);
    SSL_CTX_use_certificate_chain_file(ctx, "srv.pem");
    SSL_CTX_use_PrivateKey_file(ctx, "srv.key", SSL_FILETYPE_PEM);
    SSL_CTX_load_verify_locations(ctx, "ca.pem", NULL);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
    SSL_CTX_set_alpn_select_cb(ctx, sel_http11, NULL);
    SSL *ssl = SSL_new(ctx);
    SSL_set_fd(ssl, cfd);
    int r = SSL_accept(ssl);
    SSL_free(ssl);
    SSL_CTX_free(ctx);
    close(cfd);
    close(lfd);
    unlink("no_h2_srv.sock");
    return (r < 0 || r == 1) ? 0 : 0;
}
"#,
    );
    let cli_prog = r#"import std.uds_tls.uds_tls;
fn err_tag(e: UdsTlsError): Str {
    match e { UdsTlsError::Alpn => "Alpn", UdsTlsError::Protocol => "Protocol", _ => "Other" }
}
fn main() with Foreign[UdsTls], Suspend, Clock {
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    match uds_connect_mtls_h2(cctx, "no_h2_srv.sock", "localhost", -1, 5000) {
        Ok(c) => { discard c.close(); print("cli UNEXPECTED_OK"); },
        Err(e) => print("cli_refused", err_tag(e)),
    }
    print("live", uds_tls_live());
}
"#;
    write_app(&dir, cli_prog);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut s_child = Command::new(&alpn_srv)
        .current_dir(&dir)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn alpn_srv");
    let mut srd = BufReader::new(s_child.stdout.take().unwrap());
    let mut sline = String::new();
    srd.read_line(&mut sline).expect("read alpn_srv READY");
    assert_eq!(sline.trim(), "READY");
    let mut c_cmd = caiman_cmd(&dir, &["--run-c", "main.cm"], true);
    let c_out = output_within(&mut c_cmd, scaled(300), "caiman client vs no-h2 server").unwrap();
    let _ = s_child.wait();
    assert_eq!(c_out.status.code(), Some(0), "{}", report(&c_out));
    no_findings(&c_out);
    assert!(has_line(&c_out, "cli_refused Alpn"), "{}", report(&c_out));
    assert!(has_line(&c_out, "live 0"), "{}", report(&c_out));
}

// =============================================================================
// 5. Refuse AES-256-GCM frame with 1 bit flipped in ciphertext or 16-byte tag
// =============================================================================

#[test]
fn red_refuses_aes256_gcm_tampered_ciphertext_or_tag() {
    let program = r#"import std.uds_tls.uds_tls;

fn err_tag(e: UdsTlsError): Str {
    match e {
        UdsTlsError::Crypto => "Crypto",
        _ => "Other",
    }
}

fn fill_seq(n: Int, base: Int): Bytes {
    var b = bytes_new(n);
    var i = 0;
    while i < n {
        bytes_put_be(b, i, 1, (base + i * 7) % 256);
        i = i + 1;
    }
    b
}

fn flip_bit(src: borrow Bytes, idx: Int, bit_mask: Int): Bytes {
    var out = bytes_new(bytes_len(src));
    bytes_copy(out, 0, src, 0, bytes_len(src));
    let cur = widen(bytes_get(out, idx));
    let flipped = if (cur / bit_mask) % 2 == 1 { cur - bit_mask } else { cur + bit_mask };
    bytes_put_be(out, idx, 1, flipped);
    out
}

fn main() with Foreign[UdsTls] {
    let key = fill_seq(32, 0x10);
    let nonce = fill_seq(12, 0x50);
    let aad = bytes_from_str("grpc-uds-frame-v1");
    let pt = bytes_from_str("hello-encrypted-apm-grpc-payload");

    match aes256_gcm_seal(key, nonce, aad, pt) {
        Err(e) => print("seal_err", err_tag(e)),
        Ok(ct_tag) => {
            print("sealed_len", bytes_len(ct_tag), "expected_len", bytes_len(pt) + 16);

            // Good decrypt
            match aes256_gcm_open(key, nonce, aad, ct_tag) {
                Ok(dec) => print("open_ok", dec == pt),
                Err(e) => print("open_ok_err", err_tag(e)),
            }

            // Flip 1 bit in ciphertext (byte 0, bit 0)
            let bad_ct = flip_bit(ct_tag, 0, 1);
            match aes256_gcm_open(key, nonce, aad, bad_ct) {
                Ok(_) => print("tamper_ct UNEXPECTED_OK"),
                Err(e) => print("tamper_ct", err_tag(e)),
            }

            // Flip 1 bit in 16-byte GCM tag (last byte, bit 7)
            let bad_tag = flip_bit(ct_tag, bytes_len(ct_tag) - 1, 128);
            match aes256_gcm_open(key, nonce, aad, bad_tag) {
                Ok(_) => print("tamper_tag UNEXPECTED_OK"),
                Err(e) => print("tamper_tag", err_tag(e)),
            }

            // Wrong AAD
            let bad_aad = bytes_from_str("grpc-uds-frame-v2");
            match aes256_gcm_open(key, nonce, bad_aad, ct_tag) {
                Ok(_) => print("tamper_aad UNEXPECTED_OK"),
                Err(e) => print("tamper_aad", err_tag(e)),
            }

            // Truncated (< 16 bytes)
            let short_buf = bytes_new(15);
            match aes256_gcm_open(key, nonce, aad, short_buf) {
                Ok(_) => print("short UNEXPECTED_OK"),
                Err(e) => print("short", err_tag(e)),
            }
        },
    }
}
"#;
    let (_dir, out) = run_sanitized_app("aes_gcm_tamper", program, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    for want in [
        "sealed_len 48 expected_len 48",
        "open_ok true",
        "tamper_ct Crypto",
        "tamper_tag Crypto",
        "tamper_aad Crypto",
        "short Crypto",
    ] {
        assert!(has_line(&out, want), "missing `{want}`\n{}", report(&out));
    }
}

// =============================================================================
// 6. Zero AF_INET/AF_INET6 sockets opened, uds_tls_live() == 0, E0107 close check,
//    plus bidirectional AF_UNIX mTLS 1.3 ALPN h2 & socketpair/pipe round-trip
// =============================================================================

#[test]
fn red_zero_af_inet_ports_live_zero_and_e0107_mandatory_close() {
    // 6a: Active AF_UNIX mTLS 1.3 ALPN h2 + socketpair + pipe round-trip; check 0 AF_INET/AF_INET6 sockets via OS inspection while live.
    let program = r#"import std.uds_tls.uds_tls;

fn take_sub(src: borrow Bytes, off: Int, n: Int): Bytes {
    var out = bytes_new(n);
    bytes_copy(out, 0, src, off, n);
    out
}

fn srv_task(sctx: Int, ch: Channel[Str], done: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_listen_0600("zero_port.sock", 8) {
        Ok(l) => {
            discard send(ch, "LISTENING");
            match uds_accept_mtls_h2(sctx, l, -1, 5000) {
                Ok(c) => {
                    var buf = bytes_new(256);
                    match uds_tls_recv(c, buf, 5000) {
                        Ok(n) => {
                            let msg = take_sub(buf, 0, n);
                            let key = bytes_from_str("0123456789abcdef0123456789abcdef");
                            let nonce = bytes_from_str("0123456789ab");
                            let aad = bytes_from_str("h2-uds");
                            match aes256_gcm_seal(key, nonce, aad, msg) {
                                Ok(ct_tag) => {
                                    discard uds_tls_send(c, ct_tag, 0, bytes_len(ct_tag), 5000);
                                },
                                Err(_) => {},
                            }
                        },
                        Err(_) => {},
                    }
                    discard uds_tls_shutdown(c, 5000);
                    discard c.close();
                },
                Err(_) => { discard send(ch, "ACCEPT_ERR"); },
            }
            discard l.close();
        },
        Err(_) => { discard send(ch, "LISTEN_ERR"); },
    }
    discard send(done, 1);
}

fn pipe_srv(sctx: Int, rfd: Int, wfd: Int, ch: Channel[Int]) with Foreign[UdsTls], Suspend, Clock {
    match uds_pipe_mtls_h2(sctx, rfd, wfd, "", -1, 5000) {
        Ok(c) => {
            var buf = bytes_new(64);
            match uds_tls_recv(c, buf, 5000) {
                Ok(n) => {
                    discard uds_tls_send(c, buf, 0, n, 5000);
                    discard send(ch, n);
                },
                Err(_) => { discard send(ch, -1); },
            }
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => { discard send(ch, -2); },
    }
}

fn unwrap_str(b: borrow Bytes): Str {
    match str_from_bytes(b) {
        Ok(s) => s,
        Err(_) => "bad_utf8",
    }
}

fn run_uds_check(sctx: Int, cctx: Int) with Foreign[UdsTls], Spawn, Suspend, Clock, Disk {
    let ch = channel(4, Block);
    let done = channel(2, Block);
    spawn srv_task(sctx, ch.clone(), done.clone());
    discard recv(ch);

    match uds_connect_mtls_h2(cctx, "zero_port.sock", "localhost", -1, 5000) {
        Ok(c) => {
            var alpn = bytes_new(16);
            let alpn_len = uds_tls_alpn(c, alpn);
            print("version", uds_tls_version(c), "verify", uds_tls_verify_code(c), "alpn", unwrap_str(take_sub(alpn, 0, alpn_len)), "uid_match", uds_tls_peer_uid(c) == uds_current_uid());
            print("OPEN_HOLD");
            var inb = bytes_new(8);
            discard stdin_read(inb, 0, 8);

            let req = bytes_from_str("ping-uds-mtls");
            discard uds_tls_send(c, req, 0, bytes_len(req), 5000);
            var rbuf = bytes_new(256);
            match uds_tls_recv(c, rbuf, 5000) {
                Ok(n) => {
                    let ct_tag = take_sub(rbuf, 0, n);
                    let key = bytes_from_str("0123456789abcdef0123456789abcdef");
                    let nonce = bytes_from_str("0123456789ab");
                    let aad = bytes_from_str("h2-uds");
                    match aes256_gcm_open(key, nonce, aad, ct_tag) {
                        Ok(plain) => print("uds_roundtrip", unwrap_str(plain)),
                        Err(_) => print("uds_roundtrip_gcm_err"),
                    }
                },
                Err(_) => print("uds_recv_err"),
            }
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => print("connect_err"),
    }
    discard recv(done);
}

fn run_pipe_check(sctx: Int, cctx: Int) with Foreign[UdsTls], Spawn, Suspend, Clock {
    var pfds = bytes_new(32);
    match uds_pipe_fds(pfds) {
        Ok(_) => {
            let sr = uds_fd_at(pfds, 0);
            let sw = uds_fd_at(pfds, 1);
            let cr = uds_fd_at(pfds, 2);
            let cw = uds_fd_at(pfds, 3);
            let pch = channel(2, Block);
            spawn pipe_srv(sctx, sr, sw, pch.clone());
            match uds_pipe_mtls_h2(cctx, cr, cw, "localhost", -1, 5000) {
                Ok(pc) => {
                    let msg = bytes_from_str("pipe-h2");
                    discard uds_tls_send(pc, msg, 0, bytes_len(msg), 5000);
                    var pbuf = bytes_new(64);
                    match uds_tls_recv(pc, pbuf, 5000) {
                        Ok(n) => print("pipe_roundtrip", unwrap_str(take_sub(pbuf, 0, n))),
                        Err(_) => print("pipe_recv_err"),
                    }
                    discard uds_tls_shutdown(pc, 5000);
                    discard pc.close();
                },
                Err(_) => print("pipe_conn_err"),
            }
            discard recv(pch);
        },
        Err(_) => print("pipe_fds_err"),
    }
}

fn main() with Foreign[UdsTls], Spawn, Suspend, Clock, Disk {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    if sctx < 0 || cctx < 0 {
        print("ctx_fail");
    } else {
        run_uds_check(sctx, cctx);
        run_pipe_check(sctx, cctx);
    }
    print("live", uds_tls_live());
}
"#;
    let dir = fresh_dir("zero_port_e2e");
    make_mtls_certs(&dir);
    write_app(&dir, program);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut child = caiman_cmd(&dir, &["--run-c", "main.cm"], true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn caiman-proto");
    let mut rd = BufReader::new(child.stdout.take().unwrap());
    let mut err_pipe = child.stderr.take().unwrap();
    let mut line = String::new();
    let mut seen_lines = Vec::new();
    loop {
        line.clear();
        let n = rd.read_line(&mut line).expect("read child stdout");
        if n == 0 {
            let mut err_str = String::new();
            std::io::Read::read_to_string(&mut err_pipe, &mut err_str).ok();
            panic!("child exited early: {seen_lines:?}\nstderr:\n{err_str}");
        }
        let trimmed = line.trim().to_string();
        if trimmed == "OPEN_HOLD" {
            break;
        }
        seen_lines.push(trimmed);
    }

    // While UdsListener + UdsTlsConn are actively open, verify 0 AF_INET/AF_INET6 sockets!
    let inet_count = count_inet_sockets_for_pid(child.id());
    assert_eq!(inet_count, 0, "expected 0 AF_INET/AF_INET6 sockets, found {inet_count}");

    // Unblock child stdin so it finishes round-trip and closes handles
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(b"\n");
    }
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut rd, &mut rest).unwrap();
    let mut err = String::new();
    std::io::Read::read_to_string(&mut err_pipe, &mut err).unwrap();
    let status = child.wait().unwrap();
    let out = Output {
        status,
        stdout: format!("{}\n{rest}", seen_lines.join("\n")).into_bytes(),
        stderr: err.into_bytes(),
    };
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    for want in [
        "version 772 verify 0 alpn h2 uid_match true",
        "uds_roundtrip ping-uds-mtls",
        "pipe_roundtrip pipe-h2",
        "live 0",
    ] {
        assert!(has_line(&out, want), "missing `{want}`\n{}", report(&out));
    }

    // 6b: Compile-fail E0107 for unclosed UdsListener and unclosed UdsTlsConn
    for (case_name, body) in [
        (
            "unclosed_listener",
            r#"import std.uds_tls.uds_tls;
fn main() with Foreign[UdsTls] {
    match uds_listen_0600("unclosed.sock", 4) {
        Ok(l) => { print("forgot close"); },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "unclosed_conn",
            r#"import std.uds_tls.uds_tls;
fn main() with Foreign[UdsTls], Suspend, Clock {
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    match uds_connect_mtls_h2(cctx, "missing.sock", "localhost", -1, 100) {
        Ok(c) => { print("forgot close"); },
        Err(_) => {},
    }
}
"#,
        ),
    ] {
        let e_dir = fresh_dir(case_name);
        write_app(&e_dir, body);
        let mut cmd = caiman_cmd(&e_dir, &["main.cm"], false);
        let e_out = output_within(&mut cmd, scaled(120), case_name).unwrap();
        assert_eq!(e_out.status.code(), Some(1), "{case_name}: {}", report(&e_out));
        assert!(
            text(&e_out.stderr).contains("error[E0107]"),
            "{case_name}: expected E0107\n{}",
            report(&e_out)
        );
    }
}

#[test]
fn red_scope_manifest_security_invariants_and_spec_doc() {
    let pkg_dir = repo().join("std/uds_tls");
    assert!(pkg_dir.join("caiman.toml").is_file(), "missing std/uds_tls/caiman.toml");
    assert!(pkg_dir.join("cm_uds_tls.c").is_file(), "missing std/uds_tls/cm_uds_tls.c");
    assert!(pkg_dir.join("uds_tls.cm").is_file(), "missing std/uds_tls/uds_tls.cm");

    let manifest = std::fs::read_to_string(pkg_dir.join("caiman.toml")).unwrap();
    assert!(manifest.contains("package = \"uds_tls\""), "{manifest}");
    assert!(manifest.contains("layer = 2"), "{manifest}");
    assert!(manifest.contains("link = [\"ssl\", \"crypto\"]"), "{manifest}");
    assert!(manifest.contains("header = \"openssl/ssl.h\""), "{manifest}");
    assert!(manifest.contains("c_sources = [\"cm_uds_tls.c\"]"), "{manifest}");

    for fname in ["caiman.toml", "cm_uds_tls.c", "uds_tls.cm"] {
        let lower = std::fs::read_to_string(pkg_dir.join(fname))
            .unwrap()
            .to_lowercase();
        for forbidden in [
            "ssl_verify_none",
            "insecure",
            "no_verify",
            "skip_verify",
            "accept_any",
            "af_inet",
            "pf_inet",
            "tls1_2_version",
            "tls1_1_version",
            "tls1_version",
        ] {
            assert!(
                !lower.contains(forbidden),
                "std/uds_tls/{fname} contains forbidden `{forbidden}`"
            );
        }
    }

    // Also verify `// core:` is omitted so CORE_MAP.json stays untouched.
    let cm_src = std::fs::read_to_string(pkg_dir.join("uds_tls.cm")).unwrap();
    assert!(
        !cm_src.contains("// core:"),
        "std/uds_tls/uds_tls.cm must omit `// core:` comments"
    );

    let spec = std::fs::read_to_string(repo().join("docs/spec/STD_UDS_TLS.md"))
        .expect("missing docs/spec/STD_UDS_TLS.md");
    assert!(spec.contains("Status: current"), "STD_UDS_TLS.md missing Status: current");
    assert!(spec.contains("Area: stdlib"), "STD_UDS_TLS.md missing Area: stdlib");
    assert!(spec.contains("Covers:"), "STD_UDS_TLS.md missing Covers:");
}
