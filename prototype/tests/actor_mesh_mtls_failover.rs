//! B-2420, B-2431, B-2445 (`std/actor_mesh/transport/` + `std/actor_mesh/failover.cm`):
//! - OpenSSL TLS 1.3 mTLS over `BIO_s_mem()` memory BIOs + `std/acl` URI SAN policy
//! - Peer link pool (`<= 4` links/peer, 64 KiB coalescing write slab, out-of-order `corr_id`,
//!   immediate `Unreachable` fail-fast on link drop, jittered 50..2000 ms reconnect reusing 16B `idem_key`,
//!   `std/apm` W3C `traceparent` propagation, `NotOwner` redirect, `Cancel` unwind, `Overloaded`)
//! - Compile-fail resource / opaque (`E0706`) / classified (`E0406`) checks
//! - Loopback 3-pod mTLS `100,000`-ask benchmark (`P-A5`) with `live_allocs == 0` (`CAIMAN_STATS=1`)
//! - Failover recovery (`< 30 ms` CMSNAP01 + tail replay + eager `FenceBarrier`), graceful drain (`< 50 ms`),
//!   3 independent fences (self-fence, broker error 47, Postgres `Fenced`), and 200-seed CAP simulation (`P-A4`).

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C_LOCK: Mutex<()> = Mutex::new(());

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
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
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

fn assert_zero_live(out: &Output, label: &str, expected_base: u64) {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing CAIMAN_STATS line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    // Process-init runtime tables allocate 6 fixed blocks (7 when the net reactor is initialized).
    assert_eq!(
        live,
        expected_base,
        "{label}: leaked user blocks beyond {expected_base} process-init blocks: {line}\n{}",
        report(out)
    );
}

fn git_head_short() -> String {
    Command::new("git")
        .current_dir(repo_root())
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .map(|o| text(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl CLI must be installed for mTLS tests");
    assert!(
        out.status.success(),
        "openssl {} failed with {:?}",
        args[0],
        out.status.code()
    );
}

fn gen_ca(dir: &Path, ca_pem: &str, ca_key: &str, cn: &str) {
    openssl_in(
        dir,
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            ca_key,
            "-out",
            ca_pem,
            "-days",
            "2",
            "-subj",
            &format!("/CN={cn}"),
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
            "-addext",
            "subjectKeyIdentifier=hash",
            "-addext",
            "authorityKeyIdentifier=keyid:always",
        ],
    );
}

fn gen_leaf(dir: &Path, ca_pem: &str, ca_key: &str, prefix: &str, cn: &str, uri_san: Option<&str>) {
    let csr = format!("{prefix}.csr");
    let key = format!("{prefix}.key");
    let cert = format!("{prefix}.pem");
    let ext = format!("{prefix}.ext");
    openssl_in(
        dir,
        &[
            "req",
            "-new",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            &key,
            "-out",
            &csr,
            "-subj",
            &format!("/CN={cn}"),
        ],
    );
    let mut ext_body = String::from(
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    );
    if let Some(uri) = uri_san {
        ext_body.push_str(&format!("subjectAltName=URI:{uri},DNS:localhost\n"));
    } else {
        ext_body.push_str("subjectAltName=DNS:localhost\n");
    }
    fs::write(dir.join(&ext), ext_body).expect("write leaf ext");
    openssl_in(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            ca_pem,
            "-CAkey",
            ca_key,
            "-CAcreateserial",
            "-out",
            &cert,
            "-days",
            "2",
            "-extfile",
            &ext,
        ],
    );
}

fn gen_leaf_nul_uri(dir: &Path, ca_pem: &str, ca_key: &str, prefix: &str, cn: &str, uri_bytes: &[u8]) {
    let csr = format!("{prefix}.csr");
    let key = format!("{prefix}.key");
    let cert = format!("{prefix}.pem");
    let ext = format!("{prefix}.ext");
    openssl_in(
        dir,
        &[
            "req",
            "-new",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-keyout",
            &key,
            "-out",
            &csr,
            "-subj",
            &format!("/CN={cn}"),
        ],
    );
    assert!(uri_bytes.len() < 120);
    let mut der = Vec::with_capacity(uri_bytes.len() + 4);
    der.push(0x30);
    der.push((uri_bytes.len() + 2) as u8);
    der.push(0x86);
    der.push(uri_bytes.len() as u8);
    der.extend_from_slice(uri_bytes);
    let hex_der: Vec<String> = der.iter().map(|b| format!("{b:02X}")).collect();
    let ext_body = format!(
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\nsubjectAltName=DER:{}\n",
        hex_der.join(":")
    );
    fs::write(dir.join(&ext), ext_body).expect("write nul uri ext");
    openssl_in(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            ca_pem,
            "-CAkey",
            ca_key,
            "-CAcreateserial",
            "-out",
            &cert,
            "-days",
            "2",
            "-extfile",
            &ext,
        ],
    );
}

fn make_mesh_certs(dir: &Path) {
    gen_ca(dir, "ca.pem", "ca.key", "Mesh Test CA");
    gen_ca(dir, "rogue_ca.pem", "rogue_ca.key", "Rogue Test CA");
    gen_leaf(dir, "ca.pem", "ca.key", "pod_a", "pod-a", Some("spiffe://caiman/ns/tickets/sa/pod-a"));
    gen_leaf(dir, "ca.pem", "ca.key", "pod_b", "pod-b", Some("spiffe://caiman/ns/tickets/sa/pod-b"));
    gen_leaf(dir, "ca.pem", "ca.key", "pod_c", "pod-c", Some("spiffe://caiman/ns/tickets/sa/pod-c"));
    gen_leaf(dir, "ca.pem", "ca.key", "unauth", "rogue-svc", Some("spiffe://caiman/ns/tickets/sa/rogue-svc"));
    gen_leaf(dir, "rogue_ca.pem", "rogue_ca.key", "untrusted", "pod-a", Some("spiffe://caiman/ns/tickets/sa/pod-a"));
    gen_leaf(dir, "ca.pem", "ca.key", "nosan", "no-uri-san", None);
    gen_leaf_nul_uri(dir, "ca.pem", "ca.key", "nulsan", "nul-uri-san", b"spiffe://caiman/ns/tickets/sa/pod-a\0evil");
}

fn run_c_app(dir: &Path, cflags: &str, sanitized: bool, limit: Duration) -> Output {
    let _guard = RUN_C_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg("main.cm")
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_CFLAGS", cflags)
        .env("CAIMAN_STATS", "1")
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if sanitized {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    output_within(&mut cmd, limit, &format!("caiman-proto --run-c ({cflags})"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn write_transport_manifest(dir: &Path, pkg: &str) {
    fs::write(
        dir.join("caiman.toml"),
        format!(
            "package = \"{pkg}\"\nlayer = 4\ndepends = [\"std\", \"tls\", \"apm\", \"actor_mesh\", \"actor_mesh_transport\"]\n"
        ),
    )
    .expect("write caiman.toml");
}

#[test]
fn t1_mtls_tls13_handshake_uri_san_acl_missing_and_untrusted_cert_refusal() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "handshake_acl");
    make_mesh_certs(&dir);
    write_transport_manifest(&dir, "mtls_acl_test");
    let ports = free_ports(2);
    let p_srv = ports[0];
    let p_pem = ports[1];

    let src = format!(
        r#"import std.data;
import std.io;
import std.tls.tls;
import std.actor_mesh.camf;
import std.actor_mesh.transport.mtls;
import std.actor_mesh.transport.pool;

fn echo_worker(hch: Channel[MeshInboundReq], stop_echo: Channel[Int], seen_uri: Channel[Bytes]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        if req.kind == 0 {{
            running = false;
        }} else {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = traceparent; let _ = key;
            discard send(seen_uri, peer_uri);
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body));
        }}
    }}
    discard send(stop_echo, 1);
}}

fn try_raw_client(port: Int, ca: Str, cert: Str, key: Str, expect_ok: Bool, expected_peer_uri: borrow Bytes): Bool with Foreign[MeshMtls], Net, Suspend, Clock {{
    let cctx = match mesh_mtls_ctx_client_files(ca, cert, key) {{
        Ok(x) => x,
        Err(_) => {{ return false; }},
    }};
    let c = match tcp_connect_to("127.0.0.1", port) {{
        Ok(x) => x,
        Err(_) => {{ discard cctx.close(); return false; }},
    }};
    var ok = false;
    match mesh_mtls_session_new(cctx) {{
        Err(_) => {{}},
        Ok(sess) => {{
            let hs = mesh_mtls_connect(c, sess, 4000);
            if expect_ok {{
                if hs is Ok(_) {{
                    let ver = mesh_mtls_version(sess);
                    match mesh_mtls_peer_uri_san(sess) {{
                        Ok(uri) => {{
                            if ver == MESH_MTLS_TLS13_VER && bytes_len(uri) == bytes_len(expected_peer_uri) && bytes_eq(uri, 0, expected_peer_uri, 0, bytes_len(uri)) {{
                                // Send one CAMF ASK and expect valid reply
                                let f = camf_frame_new(CAMF_KIND_ASK, 1, 77, bytes_new(0), bytes_from_str("k1"), bytes_from_str("hello-mtls"));
                                var wire = bytes_with_cap(128);
                                if camf_encode(wire, f) is Ok(_) && mesh_mtls_send_all(c, sess, wire, 0, bytes_len(wire), 2000) is Ok(_) {{
                                    var rbuf = bytes_new(256);
                                    match mesh_mtls_recv_some(c, sess, rbuf, 2000) {{
                                        Ok(n) => {{
                                            bytes_truncate(rbuf, n);
                                            if camf_decode_checked(rbuf, 0) is Ok(_) {{ ok = true; }}
                                        }},
                                        Err(_) => {{}},
                                    }}
                                }}
                            }}
                        }},
                        Err(_) => {{}},
                    }}
                }}
            }} else {{
                // Expect either TLS handshake refusal OR server-side ACL close before any CAMF reply
                if hs is Err(_) {{
                    ok = true;
                }} else {{
                    let f = camf_frame_new(CAMF_KIND_ASK, 1, 78, bytes_new(0), bytes_from_str("k2"), bytes_from_str("denied"));
                    var wire = bytes_with_cap(128);
                    discard camf_encode(wire, f);
                    discard mesh_mtls_send_all(c, sess, wire, 0, bytes_len(wire), 500);
                    var rbuf = bytes_new(256);
                    match mesh_mtls_recv_some(c, sess, rbuf, 500) {{
                        Ok(_) => {{ ok = false; }},
                        Err(_) => {{ ok = true; }},
                    }}
                }}
            }}
            discard mesh_mtls_shutdown_send(c, sess, 200);
            discard sess.close();
        }},
    }}
    discard c.close();
    discard cctx.close();
    ok
}}

fn try_no_client_cert_refused(port: Int): Bool with Foreign[Tls], Net, Suspend, Clock {{
    let ctx_id = match tls_ctx_client("ca.pem") {{
        Ok(id) => id,
        Err(_) => {{ return false; }},
    }};
    let c = match tcp_connect_to("127.0.0.1", port) {{
        Ok(x) => x,
        Err(_) => {{ return false; }},
    }};
    var refused = false;
    match tls_session_new(ctx_id, "localhost") {{
        None => {{}},
        Some(ts) => {{
            let hr = tls_connect(c, ts, 2000);
            if hr is Err(_) {{
                refused = true;
            }} else {{
                // In TLS 1.3, server alert (certificate_required) may arrive on first post-handshake read!
                var rb = bytes_new(64);
                discard tls_send(c, ts, bytes_from_str("ping"), 0, 4, 500);
                if tls_recv(c, ts, rb, 500) is Err(_) {{ refused = true; }}
            }}
            discard ts.close();
        }},
    }}
    discard c.close();
    refused
}}

fn test_in_memory_pem_roundtrip(port: Int): Bool with Foreign[MeshMtls], Disk, Net, Suspend, Spawn, Clock {{
    let ca_b = match io_file_read_path("ca.pem", 65536) {{ Ok(b) => b, Err(_) => {{ return false; }} }};
    let sb = match io_file_read_path("pod_b.pem", 65536) {{ Ok(b) => b, Err(_) => {{ return false; }} }};
    let sk = match io_file_read_path("pod_b.key", 65536) {{ Ok(b) => b, Err(_) => {{ return false; }} }};
    let cb = match io_file_read_path("pod_a.pem", 65536) {{ Ok(b) => b, Err(_) => {{ return false; }} }};
    let ck = match io_file_read_path("pod_a.key", 65536) {{ Ok(b) => b, Err(_) => {{ return false; }} }};
    let sctx = match mesh_mtls_ctx_server_pem(ca_b, sb, sk) {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    let cctx = match mesh_mtls_ctx_client_pem(ca_b, cb, ck) {{ Ok(x) => x, Err(_) => {{ discard sctx.close(); return false; }} }};
    var acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    let hch: Channel[MeshInboundReq] = channel(16, Block);
    let stop_e: Channel[Int] = channel(1, Block);
    let seen: Channel[Bytes] = channel(16, Block);
    spawn echo_worker(hch.clone(), stop_e.clone(), seen.clone());
    let lst = match mesh_listener_start(port, sctx, acl, hch.clone()) {{
        Ok(l) => l,
        Err(_) => {{ discard cctx.close(); discard sctx.close(); return false; }},
    }};
    var ok = false;
    match tcp_connect_to("127.0.0.1", port) {{
        Err(_) => {{}},
        Ok(c) => {{
            match mesh_mtls_session_new(cctx) {{
                Err(_) => {{}},
                Ok(s) => {{
                    if mesh_mtls_connect(c, s, 3000) is Ok(_) && mesh_mtls_version(s) == MESH_MTLS_TLS13_VER {{
                        ok = true;
                    }}
                    discard mesh_mtls_shutdown_send(c, s, 200);
                    discard s.close();
                }},
            }}
            discard c.close();
        }},
    }}
    discard mesh_listener_close(lst);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(hch, MeshInboundReq {{
        kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0),
        key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink,
    }});
    discard recv(stop_e);
    while try_recv(seen) is Some(_) {{}}
    discard cctx.close();
    discard sctx.close();
    ok
}}

fn test_embedded_nul_san_rejected(): Bool with Foreign[MeshMtls] {{
    let sctx = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    let cctx = match mesh_mtls_ctx_client_files("ca.pem", "nulsan.pem", "nulsan.key") {{ Ok(x) => x, Err(_) => {{ discard sctx.close(); return false; }} }};
    var ok = false;
    match mesh_mtls_session_new(sctx) {{
        Err(_) => {{}},
        Ok(ss) => {{
            match mesh_mtls_session_new(cctx) {{
                Err(_) => {{}},
                Ok(cs) => {{
                    var c_done = false;
                    var s_done = false;
                    var buf = bytes_new(16384);
                    var iter = 0;
                    while (!c_done || !s_done) && iter < 32 {{
                        if !c_done {{
                            match mesh_mtls_mem_handshake(cs, false, 1) {{ Ok(d) => {{ c_done = d; }}, Err(_) => {{ iter = 99; }} }}
                        }}
                        var n1 = mesh_mtls_mem_out(cs, buf, 16384);
                        while n1 > 0 {{
                            discard mesh_mtls_mem_feed(ss, buf, 0, n1);
                            n1 = mesh_mtls_mem_out(cs, buf, 16384);
                        }}
                        if !s_done {{
                            match mesh_mtls_mem_handshake(ss, false, 2) {{ Ok(d) => {{ s_done = d; }}, Err(_) => {{ iter = 99; }} }}
                        }}
                        var n2 = mesh_mtls_mem_out(ss, buf, 16384);
                        while n2 > 0 {{
                            discard mesh_mtls_mem_feed(cs, buf, 0, n2);
                            n2 = mesh_mtls_mem_out(ss, buf, 16384);
                        }}
                        iter = iter + 1;
                    }}
                    if c_done && s_done {{
                        // CA verification passed, now peer_uri_san MUST reject embedded NUL with Verify!
                        ok = mesh_mtls_peer_uri_san(ss) is Err(Verify);
                    }}
                    discard cs.close();
                }},
            }}
            discard ss.close();
        }},
    }}
    discard cctx.close();
    discard sctx.close();
    ok
}}

fn run_t1(): Bool with Foreign[MeshMtls], Foreign[Tls], Disk, Net, Suspend, Spawn, Clock {{
    let sctx = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{
        Ok(x) => x,
        Err(_) => {{ print("BAD_SCTX"); return false; }},
    }};
    var acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    let hch: Channel[MeshInboundReq] = channel(32, Block);
    let stop_e: Channel[Int] = channel(1, Block);
    let seen: Channel[Bytes] = channel(32, Block);
    spawn echo_worker(hch.clone(), stop_e.clone(), seen.clone());
    let lst = match mesh_listener_start({p_srv}, sctx, acl, hch.clone()) {{
        Ok(l) => l,
        Err(_) => {{ discard sctx.close(); print("BAD_LISTEN"); return false; }},
    }};

    let uri_b = bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b");
    let ok_allow = try_raw_client({p_srv}, "ca.pem", "pod_a.pem", "pod_a.key", true, uri_b);
    let ok_unauth = try_raw_client({p_srv}, "ca.pem", "unauth.pem", "unauth.key", false, uri_b);
    let ok_untrusted = try_raw_client({p_srv}, "ca.pem", "untrusted.pem", "untrusted.key", false, uri_b);
    let ok_nosan = try_raw_client({p_srv}, "ca.pem", "nosan.pem", "nosan.key", false, uri_b);
    let ok_nulsan = try_raw_client({p_srv}, "ca.pem", "nulsan.pem", "nulsan.key", false, uri_b);
    let ok_nocert = try_no_client_cert_refused({p_srv});
    let rejs = mesh_listener_rejected_count(lst);

    // Server must have seen ONLY the authorized pod-a URI SAN (never unauth/untrusted/nosan/nulsan/nocert!)
    var seen_cnt = 0;
    var seen_ok = true;
    var more_seen = true;
    let uri_a = bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a");
    while more_seen {{
        match try_recv(seen) {{
            None => {{ more_seen = false; }},
            Some(u) => {{
                seen_cnt = seen_cnt + 1;
                if bytes_len(u) != bytes_len(uri_a) || !bytes_eq(u, 0, uri_a, 0, bytes_len(uri_a)) {{ seen_ok = false; }}
            }},
        }}
    }}

    discard mesh_listener_close(lst);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(hch, MeshInboundReq {{
        kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0),
        key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink,
    }});
    discard recv(stop_e);
    discard sctx.close();

    let ok_pem = test_in_memory_pem_roundtrip({p_pem});
    let ok_nul_direct = test_embedded_nul_san_rejected();
    let ok_forged_0 = match mesh_mtls_session_new_id(0) {{ Ok(s) => {{ discard s.close(); false }}, Err(MeshMtlsError::BadConfig) => true, Err(_) => false }};
    let ok_forged_256 = match mesh_mtls_session_new_id(256) {{ Ok(s) => {{ discard s.close(); false }}, Err(MeshMtlsError::BadConfig) => true, Err(_) => false }};
    let ok_forged_id = ok_forged_0 && ok_forged_256;
    let live_mtls = mesh_mtls_live();
    let live_tls = tls_sessions_live();
    ok_allow && ok_unauth && ok_untrusted && ok_nosan && ok_nulsan && ok_nul_direct && ok_forged_id && ok_nocert && seen_cnt == 1 && seen_ok && rejs >= 5 && ok_pem && live_mtls == 0 && live_tls == 0
}}

pub fn main() with Foreign[MeshMtls], Foreign[Tls], Disk, Net, Suspend, Spawn, Clock {{
    if run_t1() {{ print("MTLS_HANDSHAKE_ACL_OK"); }}
    else {{ print("FAIL"); exit(1); }}
}}
"#
    );
    fs::write(dir.join("main.cm"), src).expect("write main.cm");

    let o2 = run_c_app(&dir, O2_FLAGS, false, scaled(180));
    assert!(o2.status.success(), "O2 mTLS ACL test failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), "MTLS_HANDSHAKE_ACL_OK", "{}", report(&o2));
    assert_zero_live(&o2, "t1_o2", 7);

    let san = run_c_app(&dir, SAN_FLAGS, true, scaled(180));
    assert!(san.status.success(), "ASan mTLS ACL test failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), "MTLS_HANDSHAKE_ACL_OK", "{}", report(&san));
    assert_zero_live(&san, "t1_san", 7);
    no_findings(&san);
}

#[test]
fn t2_pool_coalescing_out_of_order_corr_id_drop_reconnect_idem_trace_redirect_cancel() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "pool_features");
    make_mesh_certs(&dir);
    write_transport_manifest(&dir, "mtls_pool_features");
    let ports = free_ports(4);
    let p_b = ports[0];
    let p_c = ports[1];
    let p_uw = ports[2];
    let p_sat = ports[3];

    let src = format!(
        r#"import std.data;
import std.apm.apm;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;
import std.actor_mesh.transport.mtls;
import std.actor_mesh.transport.pool;

fn key_has_prefix(k: borrow Bytes, pref: Str): Bool {{
    let pb = bytes_from_str(pref);
    let pn = bytes_len(pb);
    bytes_len(k) >= pn && bytes_eq(k, 0, pb, 0, pn)
}}

fn pod_b_handler(hch: Channel[MeshInboundReq], cancel_seen: Channel[Int], stall_seen: Channel[Int], done: Channel[Int]) with Suspend {{
    let held_q: Channel[MeshInboundReq] = channel(4, Block);
    var has_held = false;
    var others_replied = 0;
    var running = true;
    while running {{
        let req = recv(hch);
        if req.kind == 0 {{
            running = false;
        }} else if req.kind == CAMF_KIND_CANCEL {{
            discard send(cancel_seen, req.corr_id);
        }} else if key_has_prefix(req.key, "hold/0") {{
            if others_replied >= 7 {{
                let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
                let _ = kind; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri;
                discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, bytes_from_str("HELD_LAST")));
            }} else {{
                discard send(held_q, req);
                has_held = true;
            }}
        }} else if key_has_prefix(req.key, "ooo/") {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = traceparent; let _ = key; let _ = peer_uri;
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body));
            others_replied = others_replied + 1;
            if others_replied >= 7 && has_held {{
                let hreq = recv(held_q);
                let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = hreq;
                let _ = kind; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri;
                discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, bytes_from_str("HELD_LAST")));
                has_held = false;
            }}
        }} else if key_has_prefix(req.key, "trace/1") {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = key; let _ = body; let _ = peer_uri;
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, traceparent));
        }} else if key_has_prefix(req.key, "redir/k") {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = slot_epoch; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri;
            discard send(reply, mesh_srv_encode_not_owner(corr_id, 3, 2));
        }} else if key_has_prefix(req.key, "stall/") {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = slot_epoch; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri; let _ = reply;
            discard send(stall_seen, corr_id);
        }} else {{
            let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
            let _ = kind; let _ = traceparent; let _ = key; let _ = peer_uri;
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body));
        }}
    }}
    while try_recv(held_q) is Some(_) {{}}
    discard send(done, 1);
}}

fn pod_c_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = traceparent; let _ = key; let _ = peer_uri;
        if kind == 0 {{
            running = false;
        }} else {{
            // Echo back 16B idem_key + payload received after NotOwner redirect
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body));
        }}
    }}
    discard send(done, 1);
}}

fn ask_worker(cl: MeshClient, peer_id: Int, key: Bytes, body: Bytes, out: Channel[Int]) with Suspend {{
    match mesh_client_ask(cl, peer_id, 1, key, body, bytes_new(0)) {{
        Ok(rep) => {{
            if bytes_len(rep) == bytes_len(body) && bytes_eq(rep, 0, body, 0, bytes_len(body)) {{
                discard send(out, 1);
            }} else if bytes_len(rep) == 9 && bytes_eq(rep, 0, bytes_from_str("HELD_LAST"), 0, 9) {{
                discard send(out, 2);
            }} else {{
                discard send(out, -1);
            }}
        }},
        Err(MeshError::Unreachable) => {{ discard send(out, 3); }},
        Err(_) => {{ discard send(out, -2); }},
    }}
}}

fn cancel_unwind_worker(cl: MeshClient, key: Bytes): Int with Suspend {{
    discard mesh_client_ask(cl, 2, 1, key, bytes_from_str("will-cancel"), bytes_new(0));
    1
}}

fn trigger_cancel(cl: borrow MeshClient, key: borrow Bytes, stall_seen: Channel[Int]) with Spawn, Suspend, Clock {{
    let h = spawn cancel_unwind_worker(mesh_client_clone(cl), bd_sub(key, 0, bytes_len(key)));
    discard recv(stall_seen);
    cancel(h);
    yield();
}}

resource type _UnwindDoneSig closes MeshMtlsError {{
    ch: Channel[Int],
    on_unwind(self) deadline 100 {{
        let _UnwindDoneSig {{ ch }} = self;
        discard send(ch, 1);
    }}
}}

fn unwind_echo_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = traceparent; let _ = key; let _ = peer_uri;
        if kind == 0 {{ running = false; }}
        else {{ discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body)); }}
    }}
    discard send(done, 1);
}}

fn unwind_live_owner(port: Int, hch: Channel[MeshInboundReq], ready_ch: Channel[Int], hold_ch: Channel[Int], sig_ch: Channel[Int]): Int with Foreign[MeshMtls], Net, Suspend, Spawn, Clock {{
    let sig = _UnwindDoneSig {{ ch: sig_ch }};
    let sctx = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{
        Ok(x) => x,
        Err(_) => {{ discard sig.close(); discard send(ready_ch, 0); return 0; }},
    }};
    let cctx = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{
        Ok(x) => x,
        Err(_) => {{ discard sctx.close(); discard sig.close(); discard send(ready_ch, 0); return 0; }},
    }};
    var srv_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    let lst = match mesh_listener_start(port, sctx, srv_acl, hch) {{
        Ok(l) => l,
        Err(_) => {{ discard cctx.close(); discard sctx.close(); discard sig.close(); discard send(ready_ch, 0); return 0; }},
    }};
    var specs = bytes_with_cap(32);
    discard mesh_peer_spec_add(specs, 2, port, 1);
    let pool = match mesh_pool_open(cctx, cli_acl, specs) {{
        Ok(p) => p,
        Err(_) => {{ discard mesh_listener_close(lst); discard cctx.close(); discard sctx.close(); discard sig.close(); discard send(ready_ch, 0); return 0; }},
    }};
    let cl = mesh_pool_client(pool);
    let ok = match mesh_client_ask(cl, 2, 1, bytes_from_str("uw/1"), bytes_from_str("hi"), bytes_new(0)) {{
        Ok(r) => bytes_len(r) == 2 && bytes_eq(r, 0, bytes_from_str("hi"), 0, 2),
        Err(_) => false,
    }};
    discard send(ready_ch, if ok && mesh_mtls_live() > 0 {{ 1 }} else {{ 0 }});
    // Park here until parent cancels this riverflow, forcing on_unwind of pool, lst, cctx, sctx, sig!
    discard recv(hold_ch);
    discard mesh_pool_close(pool);
    discard mesh_listener_close(lst);
    discard cctx.close();
    discard sctx.close();
    discard sig.close();
    1
}}

fn test_live_pool_listener_unwind(port: Int): Bool with Foreign[MeshMtls], Net, Suspend, Spawn, Clock {{
    let hch: Channel[MeshInboundReq] = channel(32, Block);
    let h_done: Channel[Int] = channel(1, Block);
    let ready_ch: Channel[Int] = channel(1, Block);
    let hold_ch: Channel[Int] = channel(1, Block);
    let sig_ch: Channel[Int] = channel(1, Block);
    spawn unwind_echo_handler(hch.clone(), h_done.clone());
    let h = spawn unwind_live_owner(port, hch.clone(), ready_ch.clone(), hold_ch.clone(), sig_ch.clone());
    let rdy = recv(ready_ch);
    cancel(h);
    discard recv(sig_ch);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(hch, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }});
    discard recv(h_done);
    rdy == 1 && mesh_mtls_live() == 0
}}

fn sat_stall_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = slot_epoch; let _ = corr_id; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri; let _ = reply;
        if kind == 0 {{ running = false; }}
    }}
    discard send(done, 1);
}}

fn sat_ask_worker(cl: MeshClient, out: Channel[Int]) with Suspend {{
    match mesh_client_ask(cl, 2, 1, bytes_from_str("sat/k"), bytes_from_str("x"), bytes_new(0)) {{
        Err(MeshError::Overloaded) => {{ discard send(out, 1); }},
        Err(MeshError::Unreachable) => {{ discard send(out, 2); }},
        _ => {{ discard send(out, 3); }},
    }}
}}

fn test_saturated_out_ch_close(port: Int): Bool with Foreign[MeshMtls], Net, Suspend, Spawn, Clock {{
    let sctx = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    let cctx = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{ Ok(x) => x, Err(_) => {{ discard sctx.close(); return false; }} }};
    var srv_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    let hch: Channel[MeshInboundReq] = channel(1024, Fail);
    let h_done: Channel[Int] = channel(1, Block);
    spawn sat_stall_handler(hch.clone(), h_done.clone());
    let lst = match mesh_listener_start(port, sctx, srv_acl, hch.clone()) {{
        Ok(l) => l,
        Err(_) => {{ discard cctx.close(); discard sctx.close(); return false; }},
    }};
    var specs = bytes_with_cap(32);
    discard mesh_peer_spec_add(specs, 2, port, 1);
    let pool = match mesh_pool_open(cctx, cli_acl, specs) {{
        Ok(p) => p,
        Err(_) => {{ discard mesh_listener_close(lst); discard cctx.close(); discard sctx.close(); return false; }},
    }};
    let cl = mesh_pool_client(pool);
    // Spawn 1300 concurrent asks on 1 link: fills iq (>=384), wait_reg_ch (512), and saturates out_ch (256) until Overloaded fires!
    let total = 1300;
    let res_ch: Channel[Int] = channel(1400, Block);
    var i = 0;
    while i < total {{
        spawn sat_ask_worker(mesh_client_clone(cl), res_ch.clone());
        i = i + 1;
    }}
    var got_overloaded = 0;
    var got_unreach = 0;
    var collected = 0;
    // Wait until at least one Overloaded arrives (proving out_ch hit full 256/256 capacity!)
    while got_overloaded == 0 && collected < total {{
        let code = recv(res_ch);
        collected = collected + 1;
        if code == 1 {{ got_overloaded = got_overloaded + 1; }}
        else if code == 2 {{ got_unreach = got_unreach + 1; }}
    }}
    // Close pool WHILE out_ch is completely saturated at 256/256 -> MUST NOT DEADLOCK!
    discard mesh_pool_close(pool);
    while collected < total {{
        let code = recv(res_ch);
        collected = collected + 1;
        if code == 1 {{ got_overloaded = got_overloaded + 1; }}
        else if code == 2 {{ got_unreach = got_unreach + 1; }}
    }}
    discard mesh_listener_close(lst);
    while try_recv(hch) is Some(_) {{}}
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(hch, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }});
    discard recv(h_done);
    discard cctx.close();
    discard sctx.close();
    got_overloaded > 0 && (got_overloaded + got_unreach == total) && mesh_mtls_live() == 0
}}

fn run_t2(): Result[MeshMtlsError, Bool] with Foreign[MeshMtls], Foreign[ApmClock], Net, Suspend, Spawn, Clock {{
    let sctx_b = mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key")?;
    let sctx_c = match mesh_mtls_ctx_server_files("ca.pem", "pod_c.pem", "pod_c.key") {{
        Ok(x) => x,
        Err(e) => {{ discard sctx_b.close(); return Err(e); }},
    }};
    let cctx_a = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{
        Ok(x) => x,
        Err(e) => {{ discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};

    var srv_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-c"));

    let h_b: Channel[MeshInboundReq] = channel(256, Block);
    let h_c: Channel[MeshInboundReq] = channel(256, Block);
    let cancel_seen: Channel[Int] = channel(16, Fail);
    let stall_seen: Channel[Int] = channel(16, Block);
    let done_b: Channel[Int] = channel(1, Block);
    let done_c: Channel[Int] = channel(1, Block);
    spawn pod_b_handler(h_b.clone(), cancel_seen.clone(), stall_seen.clone(), done_b.clone());
    spawn pod_c_handler(h_c.clone(), done_c.clone());

    let lst_b = match mesh_listener_start({p_b}, sctx_b, srv_acl, h_b.clone()) {{
        Ok(l) => l,
        Err(e) => {{ discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};
    let lst_c = match mesh_listener_start({p_c}, sctx_c, srv_acl, h_c.clone()) {{
        Ok(l) => l,
        Err(e) => {{ discard mesh_listener_close(lst_b); discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};

    var specs = bytes_with_cap(64);
    discard mesh_peer_spec_add(specs, 2, {p_b}, 1); // 1 link to pod-b to force multiplexing + coalescing!
    discard mesh_peer_spec_add(specs, 3, {p_c}, 2); // 2 links to pod-c (<= 4)
    let pool = match mesh_pool_open(cctx_a, cli_acl, specs) {{
        Ok(p) => p,
        Err(e) => {{ discard mesh_listener_close(lst_b); discard mesh_listener_close(lst_c); discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};
    let cl = mesh_pool_client(pool);

    // 1. Out-of-order corr_id multiplexing + 64 KiB write-slab coalescing
    let ooo_res: Channel[Int] = channel(16, Block);
    spawn ask_worker(mesh_client_clone(cl), 2, bytes_from_str("hold/0"), bytes_from_str("wait"), ooo_res.clone());
    var i = 0;
    while i < 7 {{
        let k = bytes_from_str("ooo/" + int_str(i));
        let b = bytes_from_str("pay-" + int_str(i));
        spawn ask_worker(mesh_client_clone(cl), 2, k, b, ooo_res.clone());
        i = i + 1;
    }}
    var got_held = 0;
    var got_ok = 0;
    var k = 0;
    while k < 8 {{
        let v = recv(ooo_res);
        if v == 2 {{ got_held = got_held + 1; }}
        else if v == 1 {{ got_ok = got_ok + 1; }}
        k = k + 1;
    }}
    let st_coal = mesh_pool_drain_stats(pool);
    let ok_ooo = got_held == 1 && got_ok == 7 && st_coal.frames_coalesced >= 8 && st_coal.slabs_written < st_coal.frames_coalesced;

    // 2. std/apm W3C traceparent end-to-end propagation across mTLS CAMF
    var apm = apm_recorder_new(8);
    let sp = apm_span_begin_str(apm, -1, "mesh.ask");
    let tp = mesh_traceparent_from_apm(apm, sp);
    let ok_trace = match mesh_client_ask(cl, 2, 1, bytes_from_str("trace/1"), bytes_from_str("t"), tp) {{
        Ok(echo_tp) => bytes_len(echo_tp) == 55 && bytes_eq(echo_tp, 0, tp, 0, 55),
        Err(_) => false,
    }};
    discard apm_span_end(apm, sp);

    // 3. NotOwner(3, 2) redirect from pod-b -> updates MeshDirectory -> retries to pod-c reusing exact 16B idem_key!
    var dir = mesh_dir_new(1);
    let rkey = bytes_from_str("redir/k");
    let rslot = mesh_slot_for_key(rkey);
    discard mesh_dir_on_not_owner(dir, rslot, 2, 1); // stale cache points to pod-b
    let ik16 = bytes_from_str("IDEMKEY-16BYTES!");
    let ok_redir = match mesh_client_ask_retry(cl, dir, rkey, ik16, bytes_from_str("val"), tp, 4) {{
        Ok(rep) => bytes_len(rep) == 19 && bytes_eq(rep, 0, ik16, 0, 16) && bytes_eq(rep, 16, bytes_from_str("val"), 0, 3) && mesh_dir_route_key(dir, rkey).owner_id == 3 && mesh_dir_route_key(dir, rkey).epoch == 2,
        Err(_) => false,
    }};

    // 4. Link drop -> immediate MeshError::Unreachable for ALL 4 in-flight waiters + jittered reconnect reusing exact 16B idem_key!
    let drop_res: Channel[Int] = channel(8, Block);
    var d = 0;
    while d < 4 {{
        spawn ask_worker(mesh_client_clone(cl), 2, bytes_from_str("stall/" + int_str(d)), bytes_from_str("x"), drop_res.clone());
        d = d + 1;
    }}
    var s_in = 0;
    while s_in < 4 {{ discard recv(stall_seen); s_in = s_in + 1; }}
    mesh_pool_drop_peer(pool, 2);
    var got_unreach = 0;
    var j = 0;
    while j < 4 {{
        if recv(drop_res) == 3 {{ got_unreach = got_unreach + 1; }}
        j = j + 1;
    }}
    let reconn_key = bytes_from_str("reconn/k");
    let reconn_slot = mesh_slot_for_key(reconn_key);
    discard mesh_dir_on_not_owner(dir, reconn_slot, 2, 1);
    let ik_rec = bytes_from_str("RECONN-IDEM-KEY!");
    let ok_reconn = match mesh_client_ask_retry(cl, dir, reconn_key, ik_rec, bytes_from_str("after"), bytes_new(0), 6) {{
        Ok(rep) => bytes_len(rep) == 21 && bytes_eq(rep, 0, ik_rec, 0, 16) && bytes_eq(rep, 16, bytes_from_str("after"), 0, 5),
        Err(_) => false,
    }};

    // 5. Cancel propagation on MeshPendingAsk unwind -> server MUST receive CAMF_KIND_CANCEL
    trigger_cancel(cl, bytes_from_str("stall/cancel"), stall_seen.clone());
    let tc = monotonic_ms();
    var ok_cancel = false;
    while !ok_cancel && monotonic_ms() - tc < 1000 {{
        if try_recv(cancel_seen) is Some(_) {{ ok_cancel = true; }}
        yield();
    }}

    discard mesh_pool_close(pool);
    discard mesh_listener_close(lst_b);
    discard mesh_listener_close(lst_c);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(h_b, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink.clone() }});
    discard send(h_c, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }});
    discard recv(done_b);
    discard recv(done_c);
    while try_recv(stall_seen) is Some(_) {{}}
    while try_recv(cancel_seen) is Some(_) {{}}
    discard cctx_a.close();
    discard sctx_b.close();
    discard sctx_c.close();

    // 6. Adversarial: cancellation/on_unwind of live pool + listener AND closing pool with saturated 256/256 out_ch!
    let ok_unwind = test_live_pool_listener_unwind({p_uw});
    let ok_sat = test_saturated_out_ch_close({p_sat});
    let live_mtls = mesh_mtls_live();
    if ok_ooo && ok_trace && ok_redir && got_unreach == 4 && ok_reconn && ok_cancel && ok_unwind && ok_sat && live_mtls == 0 {{
        Ok(true)
    }} else {{
        print("FAIL ooo="); print(ok_ooo); print(" trace="); print(ok_trace); print(" redir="); print(ok_redir);
        print(" unreach="); print(got_unreach); print(" reconn="); print(ok_reconn); print(" cancel="); print(ok_cancel);
        print(" unwind="); print(ok_unwind); print(" sat="); print(ok_sat); print(" live="); print(live_mtls);
        Ok(false)
    }}
}}

pub fn main() with Foreign[MeshMtls], Foreign[ApmClock], Net, Suspend, Spawn, Clock {{
    match run_t2() {{
        Ok(true) => {{ print("POOL_FEATURES_OK"); }},
        _ => {{ exit(1); }},
    }}
}}
"#
    );
    fs::write(dir.join("main.cm"), src).expect("write main.cm");

    let o2 = run_c_app(&dir, O2_FLAGS, false, scaled(180));
    assert!(o2.status.success(), "O2 pool features failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), "POOL_FEATURES_OK", "{}", report(&o2));
    assert_zero_live(&o2, "t2_o2", 7);

    let san = run_c_app(&dir, SAN_FLAGS, true, scaled(180));
    assert!(san.status.success(), "ASan pool features failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), "POOL_FEATURES_OK", "{}", report(&san));
    assert_zero_live(&san, "t2_san", 7);
    no_findings(&san);
}

#[test]
fn t3_compile_fail_resource_opaque_and_classified_checks() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "compile_fail");
    write_transport_manifest(&dir, "mtls_compile_fail");

    // 1. E0706: opaque MeshPeerPool field access rejected outside actor_mesh_transport
    let bad_opaque = dir.join("bad_opaque.cm");
    fs::write(
        &bad_opaque,
        "import std.actor_mesh.transport.pool;\npub fn inspect(p: borrow MeshPeerPool) { print(p.peer_count); }\npub fn main() {}\n",
    )
    .unwrap();
    let out_opaque = Command::new(BIN)
        .arg(&bad_opaque)
        .current_dir(&dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .output()
        .expect("run opaque check");
    assert!(!out_opaque.status.success(), "expected E0706 opaque failure");
    assert!(
        text(&out_opaque.stderr).contains("E0706"),
        "expected E0706:\n{}",
        report(&out_opaque)
    );

    // 2. E0107 / E0108: unclosed resource handle MeshMtlsCtx rejected by checker
    let bad_res = dir.join("bad_res.cm");
    fs::write(
        &bad_res,
        "import std.actor_mesh.transport.mtls;\npub fn main() with Foreign[MeshMtls] {\n    match mesh_mtls_ctx_client_files(\"a\", \"b\", \"c\") {\n        Ok(ctx) => { let _ = mesh_mtls_live(); },\n        Err(_) => {},\n    }\n}\n",
    )
    .unwrap();
    let out_res = Command::new(BIN)
        .arg(&bad_res)
        .current_dir(&dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .output()
        .expect("run resource check");
    assert!(!out_res.status.success(), "expected resource leak compile-fail");
    assert!(
        text(&out_res.stderr).contains("error[E01"),
        "expected E01xx resource error:\n{}",
        report(&out_res)
    );

    // 3. E0406: Classified private-key material cannot flow to print/log sink
    let cls_dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "compile_fail_cls");
    let bad_cls = cls_dir.join("bad_cls.cm");
    fs::write(
        &bad_cls,
        "pub fn leak_key(pem: Classified[Str]) {\n    print(pem);\n}\npub fn main() {}\n",
    )
    .unwrap();
    let out_cls = Command::new(BIN)
        .arg(&bad_cls)
        .current_dir(&cls_dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .output()
        .expect("run E0406 check");
    assert!(!out_cls.status.success(), "expected E0406 classified sink failure");
    assert!(
        text(&out_cls.stderr).contains("E0406"),
        "expected E0406:\n{}",
        report(&out_cls)
    );
}

#[test]
fn t4_loopback_3pod_mtls_100k_asks_p_a5_latency_and_zero_leaks() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "bench_100k");
    make_mesh_certs(&dir);
    write_transport_manifest(&dir, "mtls_100k");
    let ports = free_ports(2);
    let p_b = ports[0];
    let p_c = ports[1];
    let commit = git_head_short();

    // 64 concurrent worker riverflows * 1562 asks + 1 extra on first 32 workers = exactly 100,000 asks across 3 pods (pod-a -> pod-b & pod-c, 4 links/peer)!
    let src = format!(
        r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.transport.mtls;
import std.actor_mesh.transport.pool;

fn fast_pod_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = traceparent; let _ = key; let _ = peer_uri;
        if kind == 0 {{
            running = false;
        }} else {{
            discard send(reply, mesh_srv_encode_reply(corr_id, slot_epoch, body));
        }}
    }}
    discard send(done, 1);
}}

fn bench_worker(cl: MeshClient, wid: Int, count: Int, res_ch: Channel[Bytes]) with Suspend, Clock {{
    var hist = bytes_new(512 * 8);
    let key = bytes_from_str("s/" + int_str(wid));
    var body = bytes_new(8);
    var ok = 0;
    var mx = 0;
    var i = 0;
    while i < count {{
        let peer_id = if ((wid + i) & 1) == 0 {{ 2 }} else {{ 3 }};
        let tag = wid * 100000 + i;
        bytes_put_be(body, 0, 8, tag);
        let t0 = monotonic_ms();
        match mesh_client_ask(cl, peer_id, 1, key, body, bytes_new(0)) {{
            Ok(rep) => {{
                let dt = monotonic_ms() - t0;
                let d = if dt < 0 {{ 0 }} else {{ dt }};
                if d > mx {{ mx = d; }}
                let bkt = if d >= 510 {{ 510 }} else {{ d }};
                let prev = widen(bytes_get_i64(hist, bkt * 8));
                bytes_put_be(hist, bkt * 8, 8, prev + 1);
                if bytes_len(rep) == 8 && widen(bytes_get_i64(rep, 0)) == tag {{
                    ok = ok + 1;
                }}
            }},
            Err(_) => {{}},
        }}
        i = i + 1;
    }}
    bytes_put_be(hist, 511 * 8, 8, (ok << 16) | (mx & 65535));
    discard send(res_ch, hist);
}}

fn hist_pct(hist: borrow Bytes, total: Int, num: Int, den: Int): Int {{
    let target = (total * num) / den;
    var acc = 0;
    var b = 0;
    while b <= 510 {{
        acc = acc + widen(bytes_get_i64(hist, b * 8));
        if acc > target {{ return b; }}
        b = b + 1;
    }}
    510
}}

fn run_t4(): Result[MeshMtlsError, Bool] with Foreign[MeshMtls], Net, Suspend, Spawn, Clock {{
    let sctx_b = mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key")?;
    let sctx_c = match mesh_mtls_ctx_server_files("ca.pem", "pod_c.pem", "pod_c.key") {{
        Ok(x) => x,
        Err(e) => {{ discard sctx_b.close(); return Err(e); }},
    }};
    let cctx_a = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{
        Ok(x) => x,
        Err(e) => {{ discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};

    var srv_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-c"));

    let h_b: Channel[MeshInboundReq] = channel(1024, Block);
    let h_c: Channel[MeshInboundReq] = channel(1024, Block);
    let done_b: Channel[Int] = channel(1, Block);
    let done_c: Channel[Int] = channel(1, Block);
    spawn fast_pod_handler(h_b.clone(), done_b.clone());
    spawn fast_pod_handler(h_c.clone(), done_c.clone());

    let lst_b = match mesh_listener_start({p_b}, sctx_b, srv_acl, h_b.clone()) {{
        Ok(l) => l,
        Err(e) => {{ discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};
    let lst_c = match mesh_listener_start({p_c}, sctx_c, srv_acl, h_c.clone()) {{
        Ok(l) => l,
        Err(e) => {{ discard mesh_listener_close(lst_b); discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};

    var specs = bytes_with_cap(64);
    discard mesh_peer_spec_add(specs, 2, {p_b}, 4); // 4 links to pod-b
    discard mesh_peer_spec_add(specs, 3, {p_c}, 4); // 4 links to pod-c
    let pool = match mesh_pool_open(cctx_a, cli_acl, specs) {{
        Ok(p) => p,
        Err(e) => {{ discard mesh_listener_close(lst_b); discard mesh_listener_close(lst_c); discard cctx_a.close(); discard sctx_b.close(); discard sctx_c.close(); return Err(e); }},
    }};
    let cl = mesh_pool_client(pool);

    let res_ch: Channel[Bytes] = channel(64, Block);
    let t_start = monotonic_ms();
    var w = 0;
    while w < 64 {{
        let cnt = if w < 32 {{ 1563 }} else {{ 1562 }};
        spawn bench_worker(mesh_client_clone(cl), w, cnt, res_ch.clone());
        w = w + 1;
    }}

    var agg = bytes_new(512 * 8);
    var total_ok = 0;
    var max_ms = 0;
    w = 0;
    while w < 64 {{
        let h = recv(res_ch);
        let packed = widen(bytes_get_i64(h, 511 * 8));
        total_ok = total_ok + u64_shr(packed, 16);
        let wmx = packed & 65535;
        if wmx > max_ms {{ max_ms = wmx; }}
        var b = 0;
        while b <= 510 {{
            let prev = widen(bytes_get_i64(agg, b * 8));
            bytes_put_be(agg, b * 8, 8, prev + widen(bytes_get_i64(h, b * 8)));
            b = b + 1;
        }}
        w = w + 1;
    }}
    let elapsed_ms = monotonic_ms() - t_start;
    let st = mesh_pool_drain_stats(pool);

    let p50 = hist_pct(agg, total_ok, 50, 100);
    let p99 = hist_pct(agg, total_ok, 99, 100);
    let p999 = hist_pct(agg, total_ok, 999, 1000);

    discard mesh_pool_close(pool);
    discard mesh_listener_close(lst_b);
    discard mesh_listener_close(lst_c);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(h_b, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink.clone() }});
    discard send(h_c, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }});
    discard recv(done_b);
    discard recv(done_c);
    discard cctx_a.close();
    discard sctx_b.close();
    discard sctx_c.close();

    let live_mtls = mesh_mtls_live();
    print(
        "P-A5_RESULT ok=" + int_str(total_ok)
        + " elapsed_ms=" + int_str(elapsed_ms)
        + " p50_ms=" + int_str(p50)
        + " p99_ms=" + int_str(p99)
        + " p999_ms=" + int_str(p999)
        + " max_ms=" + int_str(max_ms)
        + " slabs=" + int_str(st.slabs_written)
        + " frames=" + int_str(st.frames_coalesced)
        + " live_mtls=" + int_str(live_mtls)
    );
    Ok(total_ok == 100000 && live_mtls == 0)
}}

pub fn main() with Foreign[MeshMtls], Net, Suspend, Spawn, Clock {{
    match run_t4() {{
        Ok(true) => {{}},
        _ => {{ exit(1); }},
    }}
}}
"#
    );
    fs::write(dir.join("main.cm"), src).expect("write main.cm");

    let t_wall = Instant::now();
    let out = run_c_app(&dir, O2_FLAGS, false, scaled(300));
    let wall_s = t_wall.elapsed().as_secs_f64();
    assert!(out.status.success(), "100k mTLS loopback test failed\n{}", report(&out));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("P-A5_RESULT ok=100000") && stdout.contains("live_mtls=0"), "{}", report(&out));
    assert_zero_live(&out, "t4_100k_o2", 7);
    eprintln!(
        "PROVENANCE commit={commit} flags=\"gcc {O2_FLAGS}\" os={} arch={} wall_s={wall_s:.2}s :: {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        stdout.trim()
    );
}

#[test]
fn t5_failover_replay_drain_3fences_and_200seed_cap_sim_p_a4() {
    let dir = private_dir(&repo_root().join("scratch/actor_mesh_mtls"), "failover_sim");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"mesh_failover_e2e\"\nlayer = 3\ndepends = [\"std\", \"actor_mesh\"]\n",
    )
    .expect("write caiman.toml");
    let commit = git_head_short();

    let src = r#"import std.data;
import std.actor_mesh.camf;
import std.actor_mesh.lease_port;
import std.actor_mesh.directory;
import std.actor_mesh.host;
import std.actor_mesh.failover;

pub fn main() with Clock {
    // 1. Measure real CMSNAP01 (4,096-entry idempotency table) + tail replay + eager FenceBarrier (< 30 ms)
    var lp = lease_port_new();
    var dir_a = mesh_dir_new(1);
    var dir_b = mesh_dir_new(2);
    var lg = failover_ledger_new();

    // Acquire 85 slots on pod A (one third of 256 slots) and populate slot 42 with 4,096 idem entries + 32 tail events
    var s = 0;
    while s < 85 {
        let g = match lease_acquire(lp, lease_slot_key(s), 1, LEASE_TTL_MS, LEASE_DELTA_MS) {
            Ok(x) => x, Err(_) => { exit(1); LeaseGrant { epoch: 0, valid_until_ms: 0 } },
        };
        discard mesh_dir_claim_local(dir_a, s, g);
        s = s + 1;
    }
    let slot = 42;
    let g1 = match mesh_dir_get(dir_a, slot) {
        Some(e) => LeaseGrant { epoch: e.epoch, valid_until_ms: e.valid_until_ms },
        None => { exit(1); LeaseGrant { epoch: 0, valid_until_ms: 0 } },
    };
    var idem_a = actor_idem_new(4096);
    var k = 0;
    while k < 4096 {
        var ik = bytes_new(16); bytes_put_be(ik, 0, 8, 1000); bytes_put_be(ik, 8, 8, k);
        var rv = bytes_new(8); bytes_put_be(rv, 0, 8, k * 7);
        discard actor_idem_insert(idem_a, ik, rv);
        k = k + 1;
    }
    var snap = bytes_with_cap(131072);
    let smeta = ActorSnapMeta {
        gen: 1, slot_id: slot, epoch: g1.epoch, input_chk: 0, cfg_digest: 0, rule_digest: 0,
        idem_count: 4096, actor_state_off: 0, actor_state_len: 0,
    };
    if !(actor_idem_snapshot_encode(snap, idem_a, smeta, bytes_from_str("STATE")) is Ok(_)) { exit(2); }

    // Append 32 tail events to ledger.ev1[42]
    var t = 0;
    while t < 32 {
        if !(failover_ledger_produce(lg, slot, g1.epoch, 2000, t + 1, t * 11) is FenceOutcome::Ok(_)) { exit(3); }
        t = t + 1;
    }
    if !(failover_ledger_pg_write(lg, slot, g1.epoch, 100) is FenceOutcome::Ok(_)) { exit(4); }

    // 2. Measure graceful drain (< 50 ms): pod A releases all 85 owned slot leases -> pod B immediately acquires slot 42 at epoch 2
    let t_drain0 = monotonic_ms();
    let released = failover_graceful_drain(lp, dir_a, 1);
    let g2 = match lease_acquire(lp, lease_slot_key(slot), 2, LEASE_TTL_MS, LEASE_DELTA_MS) {
        Ok(x) => x, Err(_) => { exit(5); LeaseGrant { epoch: 0, valid_until_ms: 0 } },
    };
    var idem_b = actor_idem_new(4096);
    let tr = match failover_takeover_slot(dir_b, lg, slot, g2, snap, idem_b) {
        Ok(r) => r, Err(_) => { exit(6); TakeoverResult { slot_id: 0, epoch: 0, replayed_events: 0, barrier_offset: 0, replay_ms: 0 } },
    };
    let drain_takeover_ms = monotonic_ms() - t_drain0;

    if released != 85 || g2.epoch != 2 || tr.replayed_events != 32 || tr.barrier_offset != 32 { exit(7); }
    if tr.replay_ms >= FAILOVER_REPLAY_BUDGET_MS || drain_takeover_ms >= FAILOVER_DRAIN_BUDGET_MS { exit(8); }

    // 3. Verify all 3 independent fences against stale pod A (epoch 1) + Postgres write at epoch 2
    if !(failover_ledger_pg_write(lg, slot, g2.epoch, 200) is FenceOutcome::Ok(_)) { exit(9); }
    let f1 = failover_ledger_check_self_fence(g1, g1.valid_until_ms) is FenceOutcome::SelfFenced;
    let f2 = failover_ledger_produce(lg, slot, g1.epoch, 9999, 1, 1) is FenceOutcome::BrokerFenced;
    let f3 = failover_ledger_pg_write(lg, slot, g1.epoch, 999) is FenceOutcome::PostgresFenced;
    // Also verify unified producer identity wrap across 32767 -> 32768
    let wrap_ok = mesh_producer_id(slot, 32767) == (slot << 20)
        && mesh_producer_epoch(32767) == 32767
        && mesh_producer_id(slot, 32768) == ((slot << 20) | 1)
        && mesh_producer_epoch(32768) == 0
        && mesh_producer_family(mesh_producer_id(slot, 32768)) == slot;
    if !f1 || !f2 || !f3 || !wrap_ok { exit(10); }

    // 4. Run 200-seed CAP simulation (pod death, graceful drains, 2-vs-1 partitions)
    let r = failover_cap_sim_run(200);
    if r.seeds_run != 200 || r.double_writes != 0 || r.unavail_p99_ms > FAILOVER_UNAVAIL_P99_BUDGET_MS || r.max_drain_ms >= FAILOVER_DRAIN_BUDGET_MS {
        exit(11);
    }
    if r.self_fences <= 0 || r.broker_fences <= 0 || r.pg_fences <= 0 || r.ambiguous_reconciled != r.total_writes {
        exit(12);
    }

    print(
        "FAILOVER_OK replay_ms=" + int_str(tr.replay_ms)
        + " slot_drain_ms=" + int_str(drain_takeover_ms)
        + " seeds=" + int_str(r.seeds_run)
        + " writes=" + int_str(r.total_writes)
        + " double_writes=" + int_str(r.double_writes)
        + " p50_ms=" + int_str(r.unavail_p50_ms)
        + " p99_ms=" + int_str(r.unavail_p99_ms)
        + " max_unavail_ms=" + int_str(r.max_unavail_ms)
        + " max_sim_drain_ms=" + int_str(r.max_drain_ms)
        + " fences=" + int_str(r.self_fences) + "/" + int_str(r.broker_fences) + "/" + int_str(r.pg_fences)
    );
}
"#;
    fs::write(dir.join("main.cm"), src).expect("write main.cm");

    let o2 = run_c_app(&dir, O2_FLAGS, false, scaled(180));
    assert!(o2.status.success(), "O2 failover test failed\n{}", report(&o2));
    let stdout = text(&o2.stdout);
    assert!(stdout.contains("FAILOVER_OK") && stdout.contains("double_writes=0"), "{}", report(&o2));
    assert_zero_live(&o2, "t5_o2", 6);

    let san = run_c_app(&dir, SAN_FLAGS, true, scaled(180));
    assert!(san.status.success(), "ASan failover test failed\n{}", report(&san));
    assert!(text(&san.stdout).contains("FAILOVER_OK"), "{}", report(&san));
    assert_zero_live(&san, "t5_san", 6);
    no_findings(&san);

    eprintln!(
        "PROVENANCE commit={commit} flags=\"gcc {O2_FLAGS}\" os={} arch={} :: {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        stdout.trim()
    );
}
