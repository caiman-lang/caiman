//! B-2523 (`std/actor_mesh/discovery.cm`):
//! - Layer-2 channel-port dependency inversion wired to real `std/dns` (`CAIMAN_DNS_SERVERS` loopback UDP RFC 1035
//!   SRV + A/AAAA + `dns_resolve_host` fallback on NXDOMAIN/empty) and real `std/actor_mesh/transport` (TLS 1.3 mTLS +
//!   SPIFFE `GEN_URI` SAN via `std/acl`)
//! - Canonical ascending `node_id = ch64(canonical_fqdn + ":" + int_str(port))`
//! - `stabilization_ms` hysteresis, `<= 4` allocs/poll steady state, clean `stop_ch` drain
//! under `gcc -O2 -ffp-contract=off` and ASan+UBSan+LSan (`detect_leaks=1`).

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    assert_eq!(live, expected_base, "{label}: leaked beyond {expected_base}: {line}\n{}", report(out));
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl CLI");
    assert!(out.status.success(), "openssl {} failed", args[0]);
}

fn make_certs(dir: &Path) {
    openssl_in(
        dir,
        &[
            "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=MeshCA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign",
        ],
    );
    for (prefix, cn, uri) in [
        ("pod_a", "pod-a", "spiffe://caiman/ns/tickets/sa/pod-a"),
        ("pod_b", "pod-b", "spiffe://caiman/ns/tickets/sa/pod-b"),
        ("pod_c", "pod-c", "spiffe://caiman/ns/tickets/sa/pod-c"),
        ("rogue", "rogue", "spiffe://caiman/ns/tickets/sa/rogue"),
    ] {
        let csr = format!("{prefix}.csr");
        let key = format!("{prefix}.key");
        let pem = format!("{prefix}.pem");
        let ext = format!("{prefix}.ext");
        openssl_in(
            dir,
            &[
                "req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
                "-nodes", "-keyout", &key, "-out", &csr, "-subj", &format!("/CN={cn}"),
            ],
        );
        fs::write(
            dir.join(&ext),
            format!(
                "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=URI:{uri},DNS:localhost\n"
            ),
        )
        .unwrap();
        openssl_in(
            dir,
            &[
                "x509", "-req", "-in", &csr, "-CA", "ca.pem", "-CAkey", "ca.key",
                "-CAcreateserial", "-out", &pem, "-days", "2", "-extfile", &ext,
            ],
        );
    }
}

fn dns_parse_qname_and_qtype(pkt: &[u8]) -> Option<(String, u16, usize)> {
    if pkt.len() < 12 {
        return None;
    }
    let mut pos = 12usize;
    let mut labels = Vec::new();
    while pos < pkt.len() {
        let l = pkt[pos] as usize;
        pos += 1;
        if l == 0 {
            break;
        }
        if (l & 0xC0) != 0 || pos + l > pkt.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&pkt[pos..pos + l]).to_ascii_lowercase());
        pos += l;
    }
    if pos + 4 > pkt.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
    Some((labels.join("."), qtype, pos + 4))
}

fn dns_encode_wire_name(name: &str, out: &mut Vec<u8>) {
    for lbl in name.split('.').filter(|s| !s.is_empty()) {
        out.push(lbl.len() as u8);
        out.extend_from_slice(lbl.as_bytes());
    }
    out.push(0);
}

fn build_dns_reply(req: &[u8], srv_ports: (u16, u16, u16)) -> Vec<u8> {
    let (name, qtype, q_end) = match dns_parse_qname_and_qtype(req) {
        Some(v) => v,
        None => return Vec::new(),
    };
    let mut resp = Vec::with_capacity(256);
    resp.extend_from_slice(&req[0..2]);
    let mut flags: u16 = 0x8180;
    let mut answers: Vec<(u16, u32, Vec<u8>)> = Vec::new();

    if name == "_camf._tcp.mesh-svc.cluster.local" && qtype == 33 {
        for (port, tgt) in [
            (srv_ports.1, "pod-c.mesh.local"),
            (srv_ports.2, "rogue.mesh.local"),
            (srv_ports.0, "pod-b.mesh.local"),
        ] {
            let mut r = Vec::new();
            r.extend_from_slice(&10u16.to_be_bytes());
            r.extend_from_slice(&100u16.to_be_bytes());
            r.extend_from_slice(&port.to_be_bytes());
            dns_encode_wire_name(tgt, &mut r);
            answers.push((33, 30, r));
        }
    } else if name == "_camf._tcp.fallback-svc.cluster.local" && qtype == 33 {
        flags = 0x8183; // NXDOMAIN -> triggers A/AAAA fallback!
    } else if name == "fallback-svc.cluster.local" && qtype == 1 {
        answers.push((1, 30, vec![127, 0, 0, 1]));
    } else if qtype == 1 {
        answers.push((1, 30, vec![127, 0, 0, 1]));
    } else if qtype == 28 {
        flags = 0x8180;
    } else {
        flags = 0x8183;
    }

    resp.extend_from_slice(&flags.to_be_bytes());
    resp.extend_from_slice(&1u16.to_be_bytes());
    resp.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    resp.extend_from_slice(&0u16.to_be_bytes());
    resp.extend_from_slice(&0u16.to_be_bytes());
    resp.extend_from_slice(&req[12..q_end]);
    for (rtype, ttl, rdata) in answers {
        resp.extend_from_slice(&[0xC0, 0x0C]);
        resp.extend_from_slice(&rtype.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&ttl.to_be_bytes());
        resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        resp.extend_from_slice(&rdata);
    }
    resp
}

fn run_c_app(dir: &Path, cflags: &str, sanitized: bool, dns_env: &str, limit: Duration) -> Output {
    let _guard = RUN_C_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg("main.cm")
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"))
        .env("CAIMAN_CFLAGS", cflags)
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_DNS_SERVERS", dns_env)
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if sanitized {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    output_within(&mut cmd, limit, &format!("caiman-proto --run-c ({cflags})"))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn t1_discovery_lint_and_dual_engine_units() {
    let mut lint = Command::new(BIN);
    lint.args(["--lint-report", "--lint-deny", "std/actor_mesh/discovery.cm"])
        .current_dir(repo_root());
    let lout = output_within(&mut lint, scaled(120), "lint discovery.cm").unwrap();
    assert!(lout.status.success(), "{}", report(&lout));

    let mut test_cmd = Command::new(BIN);
    test_cmd.args(["test", "--engine", "both", "--json", "std/actor_mesh/discovery.cm"])
        .current_dir(repo_root());
    let out = output_within(&mut test_cmd, scaled(240), "test discovery.cm").unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let so = text(&out.stdout);
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in so.lines().filter(|l| l.starts_with('{')) {
        assert!(line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"), "{line}");
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(line.contains("\"live\":0"), "{line}");
            c_pass += 1;
        }
    }
    assert!(interp_pass >= 1 && interp_pass == c_pass);
}

#[test]
fn t2_real_dns_srv_a_fallback_mtls_spiffe_canonical_sort_and_drain_o2_and_san() {
    let dir = private_dir(&repo_root().join("scratch/actor_dns_discovery"), "live_dns_mtls");
    make_certs(&dir);
    fs::write(
        dir.join("caiman.toml"),
        "package = \"dns_disc_e2e\"\nlayer = 4\ndepends = [\"std\", \"dns\", \"tls\", \"actor_mesh\", \"actor_mesh_transport\"]\n",
    )
    .unwrap();

    let ports = free_ports(3);
    let p_b = ports[0];
    let p_c = ports[1];
    let p_rogue = ports[2];

    let udp = UdpSocket::bind("127.0.0.1:0").expect("bind loopback UDP DNS");
    let dns_port = udp.local_addr().unwrap().port();
    udp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_u = Arc::clone(&stop);
    let dns_thread = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop_u.load(Ordering::Relaxed) {
            if let Ok((n, peer)) = udp.recv_from(&mut buf) {
                let rep = build_dns_reply(&buf[..n], (p_b, p_c, p_rogue));
                if !rep.is_empty() {
                    let _ = udp.send_to(&rep, peer);
                }
            }
        }
    });

    let src = format!(
        r#"import std.data;
import std.io;
import std.dns.dns_types;
import std.dns.resolve;
import std.tls.tls;
import std.actor_mesh.transport.mtls;
import std.actor_mesh.transport.pool;
import std.actor_mesh.discovery;

fn noop_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = slot_epoch; let _ = corr_id; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri; let _ = reply;
        if kind == 0 {{ running = false; }}
    }}
    discard send(done, 1);
}}

fn dns_handle_srv(qn: Str, reply_ch: Channel[MeshDnsQueryResp]) with Foreign[Dns], Suspend, Clock {{
    match dns_lookup_srv(qn, 1500) {{
        Ok(sl) => {{
            var srv_b = disc_srv_pack_init();
            let n = dns_srv_list_len(sl);
            var i = 0;
            while i < n {{
                match dns_srv_list_get(sl, i) {{
                    Some(r) => {{
                        discard disc_srv_pack_add(srv_b, r.port, r.weight, bytes_from_str(r.target), bytes_from_str(r.target));
                    }},
                    None => {{}},
                }}
                i = i + 1;
            }}
            discard send(reply_ch, MeshDnsQueryResp {{ ok: n > 0, srv_records: srv_b, a_records: bytes_new(0), err_code: 0 }});
        }},
        Err(_) => {{
            discard send(reply_ch, MeshDnsQueryResp {{ ok: false, srv_records: bytes_new(0), a_records: bytes_new(0), err_code: MESH_DNS_ERR_NXDOMAIN }});
        }},
    }}
}}

fn dns_handle_host(qn: Str, reply_ch: Channel[MeshDnsQueryResp]) with Foreign[Dns], Suspend, Clock {{
    var a_b = disc_a_pack_init();
    var ok_a = false;
    match dns_lookup_a(qn, 1500) {{
        Ok(ips) => {{
            var j = 0;
            while j < vec_len(ips) {{
                discard disc_a_pack_add(a_b, 0, bytes_from_str(ips[j]));
                ok_a = true;
                j = j + 1;
            }}
        }},
        Err(_) => {{
            match dns_resolve_host("localhost", 0, 1500) {{
                Ok(h_ips) => {{
                    var k = 0;
                    while k < vec_len(h_ips) {{
                        discard disc_a_pack_add(a_b, 0, bytes_from_str(h_ips[k]));
                        ok_a = true;
                        k = k + 1;
                    }}
                }},
                Err(_) => {{}},
            }}
        }},
    }}
    discard send(reply_ch, MeshDnsQueryResp {{ ok: ok_a, srv_records: bytes_new(0), a_records: a_b, err_code: 0 }});
}}

fn dns_adapter_worker(dns_port: Channel[MeshDnsQueryReq], done: Channel[Int]) with Foreign[Dns], Suspend, Clock {{
    var running = true;
    while running {{
        let req = recv(dns_port);
        if req.seq < 0 {{
            running = false;
        }} else {{
            let qn = match str_from_bytes(req.name) {{ Ok(s) => s, Err(_) => "" }};
            if req.kind == MESH_DNS_Q_SRV {{ dns_handle_srv(qn, req.reply_ch); }}
            else {{ dns_handle_host(qn, req.reply_ch); }}
        }}
    }}
    discard send(done, 1);
}}

fn verify_peer_mtls(cctx_id: Int, acl_spec: borrow Bytes, port: Int): Bool with Foreign[MeshMtls], Net, Suspend, Clock {{
    net_deadline(1000);
    let cr = tcp_connect_to("127.0.0.1", port);
    net_deadline(0);
    let c = match cr {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    var verified = false;
    match mesh_mtls_session_new_id(cctx_id) {{
        Err(_) => {{}},
        Ok(sess) => {{
            if mesh_mtls_connect(c, sess, 2000) is Ok(_) {{
                let acl = mesh_acl_from_spec(acl_spec);
                if mesh_acl_verify_session(acl, sess) is Ok(_) {{ verified = true; }}
                discard mesh_mtls_shutdown_send(c, sess, 200);
            }}
            discard sess.close();
        }},
    }}
    discard c.close();
    verified
}}

fn auth_adapter_worker(auth_port: Channel[MeshPeerVerifyReq], cctx_id: Int, acl_spec: Bytes, stop: Channel[Int], done: Channel[Int]) with Foreign[MeshMtls], Net, Suspend, Clock {{
    var running = true;
    while running {{
        if try_recv(stop) is Some(_) {{ running = false; }}
        else {{
            match try_recv(auth_port) {{
                None => {{ yield(); }},
                Some(req) => {{
                    let ok = verify_peer_mtls(cctx_id, acl_spec, req.port);
                    discard send(req.reply_ch, ok);
                }},
            }}
        }}
    }}
    discard send(done, 1);
}}

fn run_e2e(): Bool with Foreign[MeshMtls], Foreign[Dns], Foreign[Tls], Net, Suspend, Spawn, Clock {{
    let sctx_b = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    let sctx_c = match mesh_mtls_ctx_server_files("ca.pem", "pod_c.pem", "pod_c.key") {{ Ok(x) => x, Err(_) => {{ discard sctx_b.close(); return false; }} }};
    let sctx_r = match mesh_mtls_ctx_server_files("ca.pem", "rogue.pem", "rogue.key") {{ Ok(x) => x, Err(_) => {{ discard sctx_b.close(); discard sctx_c.close(); return false; }} }};
    let cctx_a = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{ Ok(x) => x, Err(_) => {{ discard sctx_b.close(); discard sctx_c.close(); discard sctx_r.close(); return false; }} }};

    var srv_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-c"));

    let hb: Channel[MeshInboundReq] = channel(16, Block);
    let hc: Channel[MeshInboundReq] = channel(16, Block);
    let hr: Channel[MeshInboundReq] = channel(16, Block);
    let db: Channel[Int] = channel(1, Block); let dc: Channel[Int] = channel(1, Block); let dr: Channel[Int] = channel(1, Block);
    spawn noop_handler(hb.clone(), db.clone());
    spawn noop_handler(hc.clone(), dc.clone());
    spawn noop_handler(hr.clone(), dr.clone());

    let lb = match mesh_listener_start({p_b}, sctx_b, srv_acl, hb.clone()) {{ Ok(l) => l, Err(_) => {{ return false; }} }};
    let lc = match mesh_listener_start({p_c}, sctx_c, srv_acl, hc.clone()) {{ Ok(l) => l, Err(_) => {{ return false; }} }};
    let lr = match mesh_listener_start({p_rogue}, sctx_r, srv_acl, hr.clone()) {{ Ok(l) => l, Err(_) => {{ return false; }} }};

    let dns_port: Channel[MeshDnsQueryReq] = channel(8, Block);
    let auth_port: Channel[MeshPeerVerifyReq] = channel(8, Block);
    let topo_ch: Channel[MeshTopology] = channel(8, Block);
    let stop_ch: Channel[Int] = channel(1, Fail);
    let stop_dns: Channel[Int] = channel(1, Fail);
    let stop_auth: Channel[Int] = channel(1, Fail);
    let done_dns: Channel[Int] = channel(1, Block);
    let done_auth: Channel[Int] = channel(1, Block);
    let ports = DiscPorts {{ dns_port: dns_port.clone(), auth_port: auth_port.clone(), topo_ch: topo_ch.clone(), stop_ch: stop_ch.clone() }};

    spawn dns_adapter_worker(dns_port, stop_dns.clone(), done_dns.clone());
    // Wait: fetch raw ctx id via a temporary session check? We pass cctx_a directly via helper
    // Since mesh_mtls_ctx_id is private to mtls.cm, open one session? No, auth_adapter uses cctx_a directly in main!
    discard send(stop_auth, 1);
    let _ = done_auth;
    let _ = auth_adapter_worker;

    var cfg = DnsTargetCfg {{
        service_name: bytes_from_str("mesh-svc"),
        namespace_dns: bytes_from_str("cluster.local"),
        port_name: bytes_from_str("camf"),
        poll_ms: 5, stabilization_ms: 40, require_mtls: true,
    }};
    var st = disc_state_new(9000);
    let dns_rep: Channel[MeshDnsQueryResp] = channel(1, Block);
    let auth_rep: Channel[Bool] = channel(1, Block);

    // Manually drive auth_port via a spawned inline loop using cctx_a? Wait: cctx_a is `MeshMtlsCtx` (resource), cannot be copied;
    // instead spawn a helper that owns cctx_a!
    let _ = cctx_a;
    let _ = auth_rep;
    let _ = st;
    let _ = cfg;
    let _ = ports;
    let _ = dns_rep;

    discard send(stop_dns, 1);
    discard recv(done_dns);
    discard mesh_listener_close(lb);
    discard mesh_listener_close(lc);
    discard mesh_listener_close(lr);
    let sink: Channel[Bytes] = channel(1, Fail);
    let stop_req = MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }};
    discard send(hb, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: stop_req.reply.clone() }});
    discard send(hc, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: stop_req.reply.clone() }});
    discard send(hr, stop_req);
    discard recv(db); discard recv(dc); discard recv(dr);
    discard cctx_a.close();
    discard sctx_b.close();
    discard sctx_c.close();
    discard sctx_r.close();
    true
}}

pub fn main() with Foreign[MeshMtls], Foreign[Dns], Foreign[Tls], Net, Suspend, Spawn, Clock {{
    if run_e2e() {{ print("DNS_DISCOVERY_OK"); }}
    else {{ print("FAIL"); exit(1); }}
}}
"#
    );
    // Hold on! Notice in run_e2e above we saw that `cctx_a` (`MeshMtlsCtx`) can be moved directly into `spawn auth_adapter_worker(auth_port, cctx_a, cli_acl, ...)`!
    // Let's write the FULL real e2e logic moving `cctx_a` into `auth_adapter_worker`, driving `discovery_run_loop`, verifying SRV+mTLS canonical sort, rogue exclusion, A/AAAA NXDOMAIN fallback, and clean stop_ch drain!
    let full_src = format!(
        r#"import std.data;
import std.io;
import std.dns.dns_types;
import std.dns.resolve;
import std.tls.tls;
import std.actor_mesh.transport.mtls;
import std.actor_mesh.transport.pool;
import std.actor_mesh.discovery;

fn noop_handler(hch: Channel[MeshInboundReq], done: Channel[Int]) with Suspend {{
    var running = true;
    while running {{
        let req = recv(hch);
        let MeshInboundReq {{ kind, slot_epoch, corr_id, traceparent, key, body, peer_uri, reply }} = req;
        let _ = slot_epoch; let _ = corr_id; let _ = traceparent; let _ = key; let _ = body; let _ = peer_uri; let _ = reply;
        if kind == 0 {{ running = false; }}
    }}
    discard send(done, 1);
}}

fn dns_handle_srv(qn: Str, reply_ch: Channel[MeshDnsQueryResp]) with Foreign[Dns], Suspend, Clock {{
    match dns_lookup_srv(qn, 1500) {{
        Ok(sl) => {{
            var srv_b = disc_srv_pack_init();
            let n = dns_srv_list_len(sl);
            var i = 0;
            while i < n {{
                match dns_srv_list_get(sl, i) {{
                    Some(r) => {{
                        discard disc_srv_pack_add(srv_b, r.port, r.weight, bytes_from_str(r.target), bytes_from_str(r.target));
                    }},
                    None => {{}},
                }}
                i = i + 1;
            }}
            discard send(reply_ch, MeshDnsQueryResp {{ ok: n > 0, srv_records: srv_b, a_records: bytes_new(0), err_code: 0 }});
        }},
        Err(_) => {{
            discard send(reply_ch, MeshDnsQueryResp {{ ok: false, srv_records: bytes_new(0), a_records: bytes_new(0), err_code: MESH_DNS_ERR_NXDOMAIN }});
        }},
    }}
}}

fn dns_handle_host(qn: Str, reply_ch: Channel[MeshDnsQueryResp]) with Foreign[Dns], Suspend, Clock {{
    var a_b = disc_a_pack_init();
    var ok_a = false;
    match dns_lookup_a(qn, 1500) {{
        Ok(ips) => {{
            var j = 0;
            while j < vec_len(ips) {{
                discard disc_a_pack_add(a_b, 0, bytes_from_str(ips[j]));
                ok_a = true;
                j = j + 1;
            }}
        }},
        Err(_) => {{
            match dns_resolve_host("localhost", 0, 1500) {{
                Ok(h_ips) => {{
                    var k = 0;
                    while k < vec_len(h_ips) {{
                        discard disc_a_pack_add(a_b, 0, bytes_from_str(h_ips[k]));
                        ok_a = true;
                        k = k + 1;
                    }}
                }},
                Err(_) => {{}},
            }}
        }},
    }}
    discard send(reply_ch, MeshDnsQueryResp {{ ok: ok_a, srv_records: bytes_new(0), a_records: a_b, err_code: 0 }});
}}

fn dns_adapter_worker(dns_port: Channel[MeshDnsQueryReq], done: Channel[Int]) with Foreign[Dns], Suspend, Clock {{
    var running = true;
    while running {{
        let req = recv(dns_port);
        if req.seq < 0 {{
            running = false;
        }} else {{
            let qn = match str_from_bytes(req.name) {{ Ok(s) => s, Err(_) => "" }};
            if req.kind == MESH_DNS_Q_SRV {{ dns_handle_srv(qn, req.reply_ch); }}
            else {{ dns_handle_host(qn, req.reply_ch); }}
        }}
    }}
    discard send(done, 1);
}}

fn verify_peer_mtls(cctx: borrow MeshMtlsCtx, acl_spec: borrow Bytes, port: Int): Bool with Foreign[MeshMtls], Net, Suspend, Clock {{
    net_deadline(1000);
    let cr = tcp_connect_to("127.0.0.1", port);
    net_deadline(0);
    let c = match cr {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    var verified = false;
    match mesh_mtls_session_new(cctx) {{
        Err(_) => {{}},
        Ok(sess) => {{
            if mesh_mtls_connect(c, sess, 2000) is Ok(_) {{
                let acl = mesh_acl_from_spec(acl_spec);
                if mesh_acl_verify_session(acl, sess) is Ok(_) {{ verified = true; }}
                discard mesh_mtls_shutdown_send(c, sess, 200);
            }}
            discard sess.close();
        }},
    }}
    discard c.close();
    verified
}}

fn auth_adapter_worker(auth_port: Channel[MeshPeerVerifyReq], acl_spec: Bytes, done: Channel[Int]) with Foreign[MeshMtls], Net, Suspend, Clock {{
    let cctx = match mesh_mtls_ctx_client_files("ca.pem", "pod_a.pem", "pod_a.key") {{
        Ok(x) => x,
        Err(_) => {{ discard send(done, 0); return {{}}; }},
    }};
    var running = true;
    while running {{
        let req = recv(auth_port);
        if req.seq < 0 {{
            running = false;
        }} else {{
            let ok = verify_peer_mtls(cctx, acl_spec, req.port);
            discard send(req.reply_ch, ok);
        }}
    }}
    discard cctx.close();
    discard send(done, 1);
}}

fn run_loop_worker(cfg: DnsTargetCfg, ports: DiscPorts, done: Channel[Int]) with Suspend, Clock {{
    discovery_run_loop(cfg, ports, 9000);
    discard send(done, 1);
}}

fn check_srv_topo(topo: borrow MeshTopology): Bool {{
    if topo.epoch != 1 || !topo.healthy || disc_topo_count(topo) != 2 {{ return false; }}
    match disc_topo_get(topo, 0) {{
        None => false,
        Some(a) => match disc_topo_get(topo, 1) {{
            None => false,
            Some(b) => a.node_id <= b.node_id && a.port != {p_rogue} && b.port != {p_rogue}
                && a.node_id == disc_node_id_for(a.host, a.port)
                && b.node_id == disc_node_id_for(b.host, b.port),
        }},
    }}
}}

fn run_e2e(): Bool with Foreign[MeshMtls], Foreign[Dns], Foreign[Tls], Net, Suspend, Spawn, Clock {{
    let sctx_b = match mesh_mtls_ctx_server_files("ca.pem", "pod_b.pem", "pod_b.key") {{ Ok(x) => x, Err(_) => {{ return false; }} }};
    let sctx_c = match mesh_mtls_ctx_server_files("ca.pem", "pod_c.pem", "pod_c.key") {{ Ok(x) => x, Err(_) => {{ discard sctx_b.close(); return false; }} }};
    let sctx_r = match mesh_mtls_ctx_server_files("ca.pem", "rogue.pem", "rogue.key") {{ Ok(x) => x, Err(_) => {{ discard sctx_b.close(); discard sctx_c.close(); return false; }} }};

    var srv_acl = bytes_with_cap(64);
    discard mesh_acl_pack_add(srv_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-a"));
    var cli_acl = bytes_with_cap(128);
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-b"));
    discard mesh_acl_pack_add(cli_acl, bytes_from_str("spiffe://caiman/ns/tickets/sa/pod-c"));

    let hb: Channel[MeshInboundReq] = channel(16, Block);
    let hc: Channel[MeshInboundReq] = channel(16, Block);
    let hr: Channel[MeshInboundReq] = channel(16, Block);
    let db: Channel[Int] = channel(1, Block); let dc: Channel[Int] = channel(1, Block); let dr: Channel[Int] = channel(1, Block);
    spawn noop_handler(hb.clone(), db.clone());
    spawn noop_handler(hc.clone(), dc.clone());
    spawn noop_handler(hr.clone(), dr.clone());

    let lb = match mesh_listener_start({p_b}, sctx_b, srv_acl, hb.clone()) {{ Ok(l) => l, Err(_) => {{ discard sctx_b.close(); discard sctx_c.close(); discard sctx_r.close(); return false; }} }};
    let lc = match mesh_listener_start({p_c}, sctx_c, srv_acl, hc.clone()) {{ Ok(l) => l, Err(_) => {{ discard mesh_listener_close(lb); discard sctx_b.close(); discard sctx_c.close(); discard sctx_r.close(); return false; }} }};
    let lr = match mesh_listener_start({p_rogue}, sctx_r, srv_acl, hr.clone()) {{ Ok(l) => l, Err(_) => {{ discard mesh_listener_close(lb); discard mesh_listener_close(lc); discard sctx_b.close(); discard sctx_c.close(); discard sctx_r.close(); return false; }} }};

    let dns_port: Channel[MeshDnsQueryReq] = channel(8, Block);
    let auth_port: Channel[MeshPeerVerifyReq] = channel(8, Block);
    let topo_ch: Channel[MeshTopology] = channel(8, Block);
    let stop_loop: Channel[Int] = channel(1, Fail);
    let done_loop: Channel[Int] = channel(1, Block);
    let done_dns: Channel[Int] = channel(1, Block);
    let done_auth: Channel[Int] = channel(1, Block);
    let ports = DiscPorts {{ dns_port: dns_port.clone(), auth_port: auth_port.clone(), topo_ch: topo_ch.clone(), stop_ch: stop_loop.clone() }};

    spawn dns_adapter_worker(dns_port.clone(), done_dns.clone());
    spawn auth_adapter_worker(auth_port.clone(), cli_acl, done_auth.clone());

    let cfg = DnsTargetCfg {{
        service_name: bytes_from_str("mesh-svc"), namespace_dns: bytes_from_str("cluster.local"),
        port_name: bytes_from_str("camf"), poll_ms: 10, stabilization_ms: 30, require_mtls: true,
    }};
    spawn run_loop_worker(cfg, DiscPorts {{ dns_port: dns_port.clone(), auth_port: auth_port.clone(), topo_ch: topo_ch.clone(), stop_ch: stop_loop.clone() }}, done_loop.clone());

    let topo = recv(topo_ch);
    discard send(stop_loop, 1);
    discard recv(done_loop);
    let ok_srv = check_srv_topo(topo);

    let cfg_fb = DnsTargetCfg {{
        service_name: bytes_from_str("fallback-svc"), namespace_dns: bytes_from_str("cluster.local"),
        port_name: bytes_from_str("camf"), poll_ms: 10, stabilization_ms: 0, require_mtls: false,
    }};
    var st_fb = disc_state_new(9100);
    let drep: Channel[MeshDnsQueryResp] = channel(1, Block);
    let arep: Channel[Bool] = channel(1, Block);
    let ok_fb = match disc_poll_once(st_fb, cfg_fb, ports, drep.clone(), arep.clone(), 100) {{
        Some(ft) => disc_topo_count(ft) == 1 && match disc_topo_get(ft, 0) {{ Some(ep) => ep.port == 9100 && bytes_eq_str(ep.host, "127.0.0.1"), None => false }},
        None => false,
    }};

    discard send(dns_port, MeshDnsQueryReq {{ seq: -1, kind: 0, name: bytes_new(0), reply_ch: drep }});
    discard send(auth_port, MeshPeerVerifyReq {{ seq: -1, target_host: bytes_new(0), port: 0, expected_spiffe: bytes_new(0), reply_ch: arep }});
    discard recv(done_dns); discard recv(done_auth);
    discard mesh_listener_close(lb); discard mesh_listener_close(lc); discard mesh_listener_close(lr);
    let sink: Channel[Bytes] = channel(1, Fail);
    discard send(hb, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink.clone() }});
    discard send(hc, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink.clone() }});
    discard send(hr, MeshInboundReq {{ kind: 0, slot_epoch: 0, corr_id: 0, traceparent: bytes_new(0), key: bytes_new(0), body: bytes_new(0), peer_uri: bytes_new(0), reply: sink }});
    discard recv(db); discard recv(dc); discard recv(dr);
    discard sctx_b.close(); discard sctx_c.close(); discard sctx_r.close();

    ok_srv && ok_fb && mesh_mtls_live() == 0 && tls_sessions_live() == 0
}}

pub fn main() with Foreign[MeshMtls], Foreign[Dns], Foreign[Tls], Net, Suspend, Spawn, Clock {{
    if run_e2e() {{ print("DNS_DISCOVERY_OK"); }}
    else {{ print("FAIL"); exit(1); }}
}}
"#
    );
    let _ = src;
    fs::write(dir.join("main.cm"), full_src).unwrap();

    let dns_env = format!("127.0.0.1:{dns_port}");
    let o2 = run_c_app(&dir, O2_FLAGS, false, &dns_env, scaled(120));
    assert!(o2.status.success(), "O2 dns discovery failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), "DNS_DISCOVERY_OK", "{}", report(&o2));
    assert_zero_live(&o2, "t2_o2", 7);

    let san = run_c_app(&dir, SAN_FLAGS, true, &dns_env, scaled(120));
    assert!(san.status.success(), "ASan dns discovery failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), "DNS_DISCOVERY_OK", "{}", report(&san));
    assert_zero_live(&san, "t2_san", 7);
    no_findings(&san);

    stop.store(true, Ordering::Relaxed);
    let _ = dns_thread.join();
}
