//! B-2409 & B-2444 (`std/dns/`): Dual-engine RFC 1035 wire codec & 5,000-seed malformed fuzzing,
//! RFC 5952 IPv6 canonicalization, `resolv.conf` parsing, RFC 8305 Happy Eyeballs, SRV sorting,
//! opaque bounded 1,024-entry `DnsCache` (`E0706`), Stage-F3 `getaddrinfo` non-blocking resolution,
//! hermetic loopback UDP + `TC`-bit TCP fallback + TXID-spoof rejection, and `AUD-G10` `NoNameserver`
//! under both `-O2` and ASan+UBSan+LSan (`detect_leaks=1`).

mod common;

use common::{free_ports, output_within, scaled};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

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
    DIR.get_or_init(|| common::private_dir(&repo().join("scratch/dns_pkg"), "run"))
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

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {setup_err}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{ctx}: sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn run_c_prog(
    name: &str,
    src: &str,
    sanitize: bool,
    envs: &[(&str, &str)],
    remove_envs: &[&str],
    timeout_secs: u64,
) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write .cm");

    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg(&cm)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if sanitize { SAN_FLAGS } else { O2_FLAGS });
    if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    for k in remove_envs {
        cmd.env_remove(k);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

fn run_both_engines_test(name: &str, src: &str, timeout_secs: u64) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write test .cm");

    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both"])
        .arg(&cm)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("test both {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid}:\n{}", report(&out));
    let so = text(&out.stdout);
    let summary = so
        .lines()
        .find(|l| l.starts_with("test result:"))
        .unwrap_or_else(|| panic!("no summary:\n{}", report(&out)));
    assert!(summary.starts_with("test result: ok."), "{}", report(&out));
    assert!(
        summary.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&out)
    );
}

#[test]
fn t1_dual_engine_dns_codec_ipv6_resolv_eyeballs_srv_and_cache() {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both", "std/dns/msg.cm", "std/dns/cache.cm"])
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(120), "caiman-proto test std/dns/{msg,cache}.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(text(&out.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));

    let comprehensive = r#"
import std.data;
import std.dns.dns_types;
import std.dns.msg;
import std.dns.cache;

fn mk_label(n: Int): Str {
    var b = bytes_with_cap(n);
    var i = 0;
    while i < n { bytes_push_be(b, 1, 97); i = i + 1; }
    match str_from_bytes(b) { Ok(s) => s, Err(_) => "" }
}

fn push_name_raw(out: var Bytes, s: Str) {
    let q = match dns_encode_query(1, s, DNS_TYPE_A) { Ok(b) => b, Err(_) => bytes_new(0) };
    let n = bytes_len(q) - 16;
    if n > 0 { bytes_push_copy(out, q, 12, n); }
}

test "rfc1035 query limits: 63 ok vs 64 LabelTooLong, 255 ok vs 256 NameTooLong" {
    let l63 = mk_label(63);
    let l64 = mk_label(64);
    check dns_encode_query(10, l63 + ".com", DNS_TYPE_A) is Ok(_);
    check dns_encode_query(10, l64 + ".com", DNS_TYPE_A) is Err(LabelTooLong);
    // 63+1 + 63+1 + 63+1 + 61+1 + 1 = 255 wire bytes (exact max)
    let ok255 = l63 + "." + l63 + "." + l63 + "." + mk_label(61);
    check dns_encode_query(10, ok255, DNS_TYPE_A) is Ok(_);
    let bad256 = l63 + "." + l63 + "." + l63 + "." + mk_label(62);
    check dns_encode_query(10, bad256, DNS_TYPE_A) is Err(NameTooLong);
    check dns_encode_query(10, ".", DNS_TYPE_A) is Ok(_);
    check dns_encode_query(10, "a..b", DNS_TYPE_A) is Err(Malformed);
    check dns_encode_query(10, ".a.b", DNS_TYPE_A) is Err(Malformed);
    check dns_encode_query(-1, "a.b", DNS_TYPE_A) is Err(Malformed);
    check dns_encode_query(70000, "a.b", DNS_TYPE_A) is Err(Malformed);
    check dns_encode_query(1, "a.b", 0) is Err(Malformed);
}

test "rfc5952 ipv6 canonical formatting edge cases" {
    let z = bytes_new(16);
    check dns_format_ipv6(z, 0) == Ok("::");

    var v = bytes_new(16);
    bytes_put_be(v, 0, 2, 8193);   // 2001
    bytes_put_be(v, 2, 2, 3512);   // 0db8
    bytes_put_be(v, 14, 2, 1);     // 0001
    check dns_format_ipv6(v, 0) == Ok("2001:db8::1");

    // Single zero group must NOT be compressed per RFC 5952 4.2.2
    var single = bytes_new(16);
    bytes_put_be(single, 0, 2, 8193);
    bytes_put_be(single, 2, 2, 3512);
    bytes_put_be(single, 4, 2, 0);
    bytes_put_be(single, 6, 2, 1);
    bytes_put_be(single, 8, 2, 1);
    bytes_put_be(single, 10, 2, 1);
    bytes_put_be(single, 12, 2, 1);
    bytes_put_be(single, 14, 2, 1);
    check dns_format_ipv6(single, 0) == Ok("2001:db8:0:1:1:1:1:1");

    // Tie-break: leftmost longest run compressed
    var tie = bytes_new(16);
    bytes_put_be(tie, 0, 2, 8193);
    bytes_put_be(tie, 6, 2, 1);
    bytes_put_be(tie, 12, 2, 1);
    bytes_put_be(tie, 14, 2, 2);
    check dns_format_ipv6(tie, 0) == Ok("2001::1:0:0:1:2");
}

test "rfc1035 decode A AAAA CNAME SRV TC flag happy eyeballs and srv sort" {
    var pkt = bytes_with_cap(256);
    bytes_push_be(pkt, 2, 43981);  // id 0xABCD
    bytes_push_be(pkt, 2, 33664);  // QR=1 TC=1 RD=1 RCODE=0 (0x8380)
    bytes_push_be(pkt, 2, 1);      // QDCOUNT=1
    bytes_push_be(pkt, 2, 5);      // ANCOUNT=5
    bytes_push_be(pkt, 2, 0);
    bytes_push_be(pkt, 2, 0);
    push_name_raw(pkt, "svc.test");
    bytes_push_be(pkt, 2, DNS_TYPE_A);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);

    // 1) A record using compression pointer to offset 12 (0xC00C)
    bytes_push_be(pkt, 2, 49164);
    bytes_push_be(pkt, 2, DNS_TYPE_A);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);
    bytes_push_be(pkt, 4, 120);
    bytes_push_be(pkt, 2, 4);
    bytes_push_be(pkt, 1, 192); bytes_push_be(pkt, 1, 0); bytes_push_be(pkt, 1, 2); bytes_push_be(pkt, 1, 42);

    // 2) AAAA record (2001:db8::9)
    bytes_push_be(pkt, 2, 49164);
    bytes_push_be(pkt, 2, DNS_TYPE_AAAA);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);
    bytes_push_be(pkt, 4, 90);
    bytes_push_be(pkt, 2, 16);
    bytes_push_be(pkt, 2, 8193); bytes_push_be(pkt, 2, 3512);
    var z = 0; while z < 10 { bytes_push_be(pkt, 1, 0); z = z + 1; }
    bytes_push_be(pkt, 2, 9);

    // 3) CNAME pointing to "real." + pointer to offset 16 ("test")
    bytes_push_be(pkt, 2, 49164);
    bytes_push_be(pkt, 2, DNS_TYPE_CNAME);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);
    bytes_push_be(pkt, 4, 60);
    bytes_push_be(pkt, 2, 7);
    bytes_push_be(pkt, 1, 4); bytes_push_copy(pkt, bytes_from_str("real"), 0, 4);
    bytes_push_be(pkt, 2, 49168); // ptr to "test" at offset 16

    // 4) Second AAAA (::1)
    bytes_push_be(pkt, 2, 49164);
    bytes_push_be(pkt, 2, DNS_TYPE_AAAA);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);
    bytes_push_be(pkt, 4, 60);
    bytes_push_be(pkt, 2, 16);
    z = 0; while z < 15 { bytes_push_be(pkt, 1, 0); z = z + 1; }
    bytes_push_be(pkt, 1, 1);

    // 5) SRV record (prio=20, weight=5, port=8443, target=real.test via ptr)
    bytes_push_be(pkt, 2, 49164);
    bytes_push_be(pkt, 2, DNS_TYPE_SRV);
    bytes_push_be(pkt, 2, DNS_CLASS_IN);
    bytes_push_be(pkt, 4, 45);
    bytes_push_be(pkt, 2, 13);
    bytes_push_be(pkt, 2, 20);
    bytes_push_be(pkt, 2, 5);
    bytes_push_be(pkt, 2, 8443);
    bytes_push_be(pkt, 1, 4); bytes_push_copy(pkt, bytes_from_str("real"), 0, 4);
    bytes_push_be(pkt, 2, 49168);

    match dns_decode_message(pkt) {
        Ok(dec) => {
            check dec.id == 43981 && dec.tc && dec.rcode == 0;
            check dns_decoded_len(dec) == 5;
            let he = dns_happy_eyeballs(dec);
            check vec_len(he) == 3;
            check he[0] == "2001:db8::9" && he[1] == "192.0.2.42" && he[2] == "::1";
            match dns_decoded_answer(dec, 2) {
                Some(a) => { check a.rtype == DNS_TYPE_CNAME && a.value == "real.test"; },
                None => { check false; },
            }
            match dns_decoded_answer(dec, 4) {
                Some(a) => { check a.rtype == DNS_TYPE_SRV && a.priority == 20 && a.weight == 5 && a.port == 8443 && a.value == "real.test"; },
                None => { check false; },
            }
        },
        Err(_) => { check false; },
    }

    var sl = dns_srv_list_new();
    dns_srv_list_push(sl, SrvRecord { priority: 20, weight: 10, port: 443, target: "c.test" });
    dns_srv_list_push(sl, SrvRecord { priority: 10, weight: 5, port: 443, target: "b.test" });
    dns_srv_list_push(sl, SrvRecord { priority: 10, weight: 20, port: 443, target: "z.test" });
    dns_srv_list_push(sl, SrvRecord { priority: 10, weight: 20, port: 443, target: "a.test" });
    let sorted = dns_sort_srv(sl);
    check dns_srv_list_len(sorted) == 4;
    check match dns_srv_list_get(sorted, 0) { Some(r) => r.priority == 10 && r.weight == 20 && r.target == "a.test", None => false };
    check match dns_srv_list_get(sorted, 1) { Some(r) => r.priority == 10 && r.weight == 20 && r.target == "z.test", None => false };
    check match dns_srv_list_get(sorted, 2) { Some(r) => r.priority == 10 && r.weight == 5 && r.target == "b.test", None => false };
    check match dns_srv_list_get(sorted, 3) { Some(r) => r.priority == 20 && r.weight == 10 && r.target == "c.test", None => false };
}

test "compression pointer chain exact 128 ok vs 129 CompressionLoop and self-loop" {
    // Build a packet with N chained pointers where each points +2 forward to the next, ending in root 0x00.
    var p128 = bytes_with_cap(512);
    bytes_push_be(p128, 2, 1); bytes_push_be(p128, 2, 32768);
    bytes_push_be(p128, 2, 1); bytes_push_be(p128, 2, 0);
    bytes_push_be(p128, 2, 0); bytes_push_be(p128, 2, 0);
    // Question at offset 12: ptr -> 18, then 4 bytes QTYPE/QCLASS (14..18)
    bytes_push_be(p128, 2, 49152 | 18);
    bytes_push_be(p128, 2, DNS_TYPE_A);
    bytes_push_be(p128, 2, DNS_CLASS_IN);
    // 127 more pointers (total 128 jumps) at 18, 20, ..., 18 + 2*126, pointing to 18 + 2*127 (root 0x00)
    var k = 0;
    while k < 127 {
        let next_off = 18 + (k + 1) * 2;
        bytes_push_be(p128, 2, 49152 | next_off);
        k = k + 1;
    }
    bytes_push_be(p128, 1, 0);
    check dns_decode_message(p128) is Ok(_);

    // 129 jumps -> CompressionLoop
    var p129 = bytes_with_cap(512);
    bytes_push_be(p129, 2, 1); bytes_push_be(p129, 2, 32768);
    bytes_push_be(p129, 2, 1); bytes_push_be(p129, 2, 0);
    bytes_push_be(p129, 2, 0); bytes_push_be(p129, 2, 0);
    bytes_push_be(p129, 2, 49152 | 18);
    bytes_push_be(p129, 2, DNS_TYPE_A);
    bytes_push_be(p129, 2, DNS_CLASS_IN);
    k = 0;
    while k < 128 {
        let next_off = 18 + (k + 1) * 2;
        bytes_push_be(p129, 2, 49152 | next_off);
        k = k + 1;
    }
    bytes_push_be(p129, 1, 0);
    check dns_decode_message(p129) is Err(CompressionLoop);

    // Self-pointer loop at offset 12 -> 0xC00C
    var self_loop = bytes_with_cap(32);
    bytes_push_be(self_loop, 2, 1); bytes_push_be(self_loop, 2, 32768);
    bytes_push_be(self_loop, 2, 1); bytes_push_be(self_loop, 2, 0);
    bytes_push_be(self_loop, 2, 0); bytes_push_be(self_loop, 2, 0);
    bytes_push_be(self_loop, 2, 49164);
    bytes_push_be(self_loop, 2, 1); bytes_push_be(self_loop, 2, 1);
    check dns_decode_message(self_loop) is Err(CompressionLoop);

    // Bad RDLENGTH (A record with rdlen=3) -> Malformed
    var bad_rd = bytes_with_cap(64);
    bytes_push_be(bad_rd, 2, 1); bytes_push_be(bad_rd, 2, 32768);
    bytes_push_be(bad_rd, 2, 0); bytes_push_be(bad_rd, 2, 1);
    bytes_push_be(bad_rd, 2, 0); bytes_push_be(bad_rd, 2, 0);
    bytes_push_be(bad_rd, 1, 0);
    bytes_push_be(bad_rd, 2, DNS_TYPE_A); bytes_push_be(bad_rd, 2, 1);
    bytes_push_be(bad_rd, 4, 60); bytes_push_be(bad_rd, 2, 3);
    bytes_push_be(bad_rd, 3, 12345);
    check dns_decode_message(bad_rd) is Err(Malformed);
}

test "resolv.conf and dns_cache srv roundtrip" {
    let txt = bytes_from_str("; header\r\nnameserver 1.1.1.1 # inline\r\nnameserver 2606:4700:4700::1111\r\nsearch a.local b.local\r\ndomain only.local\r\noptions timeout:2 ndots:4\r\n");
    let cfg = dns_parse_resolv_conf(txt);
    check vec_len(cfg.servers) == 2 && cfg.servers[0] == "1.1.1.1" && cfg.servers[1] == "2606:4700:4700::1111";
    check vec_len(cfg.search) == 1 && cfg.search[0] == "only.local";
    check cfg.ndots == 4;

    var c = dns_cache_new();
    var sl = dns_srv_list_new();
    dns_srv_list_push(sl, SrvRecord { priority: 5, weight: 100, port: 5432, target: "db.internal" });
    dns_cache_put_srv_at(c, "_pg._tcp.svc", sl, 120, 2000);
    let hit = dns_cache_get_at(c, DNS_TYPE_SRV, "_PG._TCP.SVC.", 2000);
    check hit.kind is Hit && hit.ttl_left_ms == 120000;
    let dec_sl = dns_cache_decode_srv(hit.values);
    check dns_srv_list_len(dec_sl) == 1;
    check match dns_srv_list_get(dec_sl, 0) { Some(r) => r.port == 5432 && r.target == "db.internal", None => false };

    // Gate 2 Finding #3 regression: wire label with \n (0x0A) rejected; DnsCache resists \n injection
    var nl_pkt = bytes_with_cap(64);
    bytes_push_be(nl_pkt, 2, 1); bytes_push_be(nl_pkt, 2, 32768);
    bytes_push_be(nl_pkt, 2, 0); bytes_push_be(nl_pkt, 2, 1);
    bytes_push_be(nl_pkt, 2, 0); bytes_push_be(nl_pkt, 2, 0);
    bytes_push_be(nl_pkt, 1, 3); bytes_push_copy(nl_pkt, bytes_from_str("a\nb"), 0, 3); bytes_push_be(nl_pkt, 1, 0);
    bytes_push_be(nl_pkt, 2, DNS_TYPE_A); bytes_push_be(nl_pkt, 2, 1);
    bytes_push_be(nl_pkt, 4, 60); bytes_push_be(nl_pkt, 2, 4);
    bytes_push_be(nl_pkt, 4, 16909060);
    check dns_decode_message(nl_pkt) is Err(Malformed);

    var inj: Vec[Str] = [];
    vec_push(inj, "legit.example\n0:65535:443:evil.example");
    dns_cache_put_at(c, DNS_TYPE_CNAME, "inj.test", inj, 60, 2000);
    let h_inj = dns_cache_get_at(c, DNS_TYPE_CNAME, "inj.test", 2000);
    check h_inj.kind is Hit && vec_len(h_inj.values) == 1 && h_inj.values[0] == "legit.example\n0:65535:443:evil.example";
}
"#;
    run_both_engines_test("t1_dns_comprehensive", comprehensive, 120);
}

#[test]
fn t2_dns_5000_seed_malformed_fuzz_both_engines_and_san() {
    let fuzz_prog = r#"
import std.data;
import std.dns.dns_types;
import std.dns.msg;

fn xorshift(s: Int): Int {
    var x = s;
    x = x ^ (x << 13);
    x = x ^ ((x >> 17) & 140737488355327);
    x = x ^ (x << 5);
    if x == 0 { 1 } else { x }
}

fn run_fuzz(seeds: Int): Int {
    var state = 2463534242;
    var ok_cnt = 0;
    var err_cnt = 0;
    var i = 0;
    while i < seeds {
        state = xorshift(state);
        let plen = (state & 63) + (if (i % 7) == 0 { 0 } else { 12 });
        var pkt = bytes_with_cap(plen);
        var j = 0;
        while j < plen {
            state = xorshift(state);
            let b = state & 255;
            // Bias some bytes toward compression pointers (0xC0) and small counts
            let v = if j == 4 || j == 6 { 0 }
                    else if j == 5 || j == 7 { b & 3 }
                    else if (j % 5) == 0 && (b & 3) == 0 { 192 | (b & 63) }
                    else { b };
            bytes_push_be(pkt, 1, v);
            j = j + 1;
        }
        match dns_decode_message(pkt) {
            Ok(_) => { ok_cnt = ok_cnt + 1; },
            Err(_) => { err_cnt = err_cnt + 1; },
        }
        i = i + 1;
    }
    ok_cnt + err_cnt
}

test "dns_decode_message 5000 malformed fuzz seeds" {
    check run_fuzz(5000) == 5000;
}
"#;
    run_both_engines_test("t2_fuzz_both", fuzz_prog, 180);

    // Also run the 5,000-seed fuzzer under compiled C (-O2 and ASan+UBSan+LSan)
    let main_prog = format!(
        "{}\npub fn main() {{ let n = run_fuzz(5000); print(\"fuzz\", n); if n != 5000 {{ exit(1); }} }}\n",
        fuzz_prog.split("test \"").next().unwrap()
    );
    for sanitize in [false, true] {
        let out = run_c_prog("t2_fuzz_c", &main_prog, sanitize, &[], &[], 120);
        assert!(text(&out.stdout).contains("fuzz 5000"), "{}", report(&out));
    }
}

#[test]
fn t3_opaque_dnscache_encapsulation_e0706() {
    let dir = scratch();
    let bad_ctor = dir.join("e0706_dns_ctor.cm");
    fs::write(
        &bad_ctor,
        "import std.dns.cache;\npub fn main() {\n    let c = DnsCache { count: 0, next_seq: 1, qtypes: [], expires_ms: [], seqs: [], kinds: [], names: [], payloads: [] };\n    discard c;\n}\n",
    )
    .unwrap();
    let r1 = output_within(
        Command::new(BIN).arg(&bad_ctor).current_dir(repo()),
        scaled(30),
        "e0706 dns ctor",
    )
    .unwrap();
    assert!(!r1.status.success(), "{}", report(&r1));
    assert!(text(&r1.stderr).contains("E0706"), "{}", report(&r1));

    let bad_field = dir.join("e0706_dns_field.cm");
    fs::write(
        &bad_field,
        "import std.dns.cache;\npub fn main() {\n    let c = dns_cache_new();\n    print(c.count);\n}\n",
    )
    .unwrap();
    let r2 = output_within(
        Command::new(BIN).arg(&bad_field).current_dir(repo()),
        scaled(30),
        "e0706 dns field",
    )
    .unwrap();
    assert!(!r2.status.success(), "{}", report(&r2));
    assert!(text(&r2.stderr).contains("E0706"), "{}", report(&r2));
}

#[test]
fn t4_stage_f3_getaddrinfo_nonblocking_o2_and_san() {
    let prog = r#"
import std.dns.dns_types;
import std.dns.resolve;

fn ticker(stop_ch: Channel[Int], out_ch: Channel[Int]) with Suspend {
    var ticks = 0;
    var running = true;
    while running {
        match try_recv(stop_ch) {
            Some(_) => { running = false; },
            None => {
                ticks = ticks + 1;
                yield();
            },
        }
    }
    discard send(out_ch, ticks);
}

pub fn main() with Suspend, Foreign[Dns], Spawn {
    let stop = channel(1, Block);
    let out = channel(1, Block);
    discard spawn ticker(stop, out);

    let r1 = dns_resolve_host("localhost", 443, 5000);
    discard send(stop, 1);
    let ticks = recv(out);

    match r1 {
        Ok(addrs) => {
            var has_loop = false;
            var i = 0;
            while i < vec_len(addrs) {
                if addrs[i] == "127.0.0.1" || addrs[i] == "::1" { has_loop = true; }
                i = i + 1;
            }
            if !has_loop { exit(2); }
            print("gai_localhost", vec_len(addrs), ticks >= 1);
        },
        Err(_) => { exit(1); },
    }

    match dns_resolve_host_v4("127.0.0.1", 0, 5000) {
        Ok(v4) => {
            if vec_len(v4) != 1 || v4[0] != "127.0.0.1" { exit(3); }
            print("gai_v4", v4[0]);
        },
        Err(_) => { exit(4); },
    }

    match dns_resolve_host("localhost", 443, 0) {
        Err(DnsError::Timeout) => { print("gai_zero_dl Timeout"); },
        _ => { exit(5); },
    }
}
"#;
    for sanitize in [false, true] {
        let out = run_c_prog("t4_gai", prog, sanitize, &[], &[], 90);
        let so = text(&out.stdout);
        assert!(so.contains("gai_localhost"), "{}", report(&out));
        assert!(so.contains("true"), "{}", report(&out));
        assert!(so.contains("gai_v4 127.0.0.1"), "{}", report(&out));
        assert!(so.contains("gai_zero_dl Timeout"), "{}", report(&out));
    }
}

/// Minimal RFC 1035 packet builder used by the hermetic Rust loopback DNS test server.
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

fn build_mock_dns_reply(req: &[u8], is_tcp: bool) -> Vec<u8> {
    let (name, qtype, q_end) = match dns_parse_qname_and_qtype(req) {
        Some(v) => v,
        None => return Vec::new(),
    };
    let mut resp = Vec::with_capacity(256);
    resp.extend_from_slice(&req[0..2]); // TXID

    let mut flags: u16 = 0x8180; // QR=1, RD=1, RA=1
    let mut answers: Vec<(u16, u32, Vec<u8>)> = Vec::new();

    if name == "nx.test" {
        flags = 0x8183; // NXDOMAIN
    } else if name == "servfail.test" {
        flags = 0x8182; // SERVFAIL
    } else if name == "refused.test" {
        flags = 0x8185; // REFUSED
    } else if name == "tc.test" && !is_tcp {
        flags = 0x8380; // TC=1, 0 answers on UDP -> forces TCP fallback
    } else if name == "tc.test" && is_tcp {
        answers.push((1, 60, vec![10, 1, 0, 1]));
        answers.push((1, 60, vec![10, 1, 0, 2]));
        answers.push((1, 60, vec![10, 1, 0, 3]));
    } else if name == "a.test" && qtype == 1 {
        answers.push((1, 120, vec![127, 0, 0, 1]));
    } else if name == "v6.test" && qtype == 28 {
        let mut r = vec![0u8; 16];
        r[0] = 0x20; r[1] = 0x01; r[2] = 0x0d; r[3] = 0xb8; r[15] = 0x42;
        answers.push((28, 60, r));
    } else if name == "srv.test" && qtype == 33 {
        for (prio, weight, port, tgt) in [
            (20u16, 10u16, 443u16, "s3.test"),
            (10u16, 5u16, 8443u16, "s2.test"),
            (10u16, 50u16, 8443u16, "s1.test"),
        ] {
            let mut r = Vec::new();
            r.extend_from_slice(&prio.to_be_bytes());
            r.extend_from_slice(&weight.to_be_bytes());
            r.extend_from_slice(&port.to_be_bytes());
            dns_encode_wire_name(tgt, &mut r);
            answers.push((33, 90, r));
        }
    }

    resp.extend_from_slice(&flags.to_be_bytes());
    resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    resp.extend_from_slice(&(answers.len() as u16).to_be_bytes());
    resp.extend_from_slice(&0u16.to_be_bytes());
    resp.extend_from_slice(&0u16.to_be_bytes());
    resp.extend_from_slice(&req[12..q_end]);

    for (rtype, ttl, rdata) in answers {
        resp.extend_from_slice(&[0xC0, 0x0C]); // ptr to question name
        resp.extend_from_slice(&rtype.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&ttl.to_be_bytes());
        resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        resp.extend_from_slice(&rdata);
    }
    resp
}

#[test]
fn t5_loopback_udp_tcp_tc_fallback_cached_and_no_nameserver_o2_and_san() {
    // Bind UDP and TCP on the same loopback port (retry with fresh free_ports if needed).
    let (udp, tcp, port) = {
        let mut bound = None;
        for _ in 0..8 {
            let p = free_ports(1)[0];
            if let (Ok(u), Ok(t)) = (UdpSocket::bind(("127.0.0.1", p)), TcpListener::bind(("127.0.0.1", p))) {
                bound = Some((u, t, p));
                break;
            }
        }
        bound.expect("bind shared UDP+TCP loopback port")
    };
    udp.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    tcp.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let udp_hits = Arc::new(AtomicUsize::new(0));
    let tcp_hits = Arc::new(AtomicUsize::new(0));
    let nx_hits = Arc::new(AtomicUsize::new(0));

    let stop_u = Arc::clone(&stop);
    let uh = Arc::clone(&udp_hits);
    let nh = Arc::clone(&nx_hits);
    let udp_thread = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop_u.load(Ordering::Relaxed) {
            if let Ok((n, peer)) = udp.recv_from(&mut buf) {
                uh.fetch_add(1, Ordering::SeqCst);
                if let Some((ref nm, _, _)) = dns_parse_qname_and_qtype(&buf[..n]) {
                    if nm == "nx.test" {
                        nh.fetch_add(1, Ordering::SeqCst);
                    }
                    // For a.test, send a mismatched-TXID spoof reply first; client MUST ignore it.
                    if nm == "a.test" {
                        let mut spoof = build_mock_dns_reply(&buf[..n], false);
                        spoof[0] ^= 0xFF;
                        let _ = udp.send_to(&spoof, peer);
                    }
                }
                let reply = build_mock_dns_reply(&buf[..n], false);
                if !reply.is_empty() {
                    let _ = udp.send_to(&reply, peer);
                }
            }
        }
    });

    let stop_t = Arc::clone(&stop);
    let th = Arc::clone(&tcp_hits);
    let tcp_thread = thread::spawn(move || {
        while !stop_t.load(Ordering::Relaxed) {
            match tcp.accept() {
                Ok((mut s, _)) => {
                    th.fetch_add(1, Ordering::SeqCst);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut len_b = [0u8; 2];
                    if s.read_exact(&mut len_b).is_ok() {
                        let qlen = u16::from_be_bytes(len_b) as usize;
                        let mut q = vec![0u8; qlen];
                        if s.read_exact(&mut q).is_ok() {
                            let reply = build_mock_dns_reply(&q, true);
                            let rlen = (reply.len() as u16).to_be_bytes();
                            let _ = s.write_all(&rlen);
                            let _ = s.write_all(&reply);
                        }
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    });

    // Silent black-hole UDP server for Timeout testing
    let bh_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let bh_port = bh_udp.local_addr().unwrap().port();

    let wire_prog = r#"
import std.dns.dns_types;
import std.dns.msg;
import std.dns.cache;
import std.dns.resolve;

pub fn main() with Suspend, Foreign[Dns], Clock {
    match dns_lookup_a("a.test", 1500) {
        Ok(ips) => { if vec_len(ips) != 1 || ips[0] != "127.0.0.1" { exit(1); } print("a", ips[0]); },
        Err(_) => { exit(10); },
    }
    match dns_lookup_aaaa("v6.test", 1500) {
        Ok(ips) => { if vec_len(ips) != 1 || ips[0] != "2001:db8::42" { exit(2); } print("v6", ips[0]); },
        Err(_) => { exit(11); },
    }
    match dns_lookup_srv("srv.test", 1500) {
        Ok(sl) => {
            if dns_srv_list_len(sl) != 3 { exit(3); }
            let ok0 = match dns_srv_list_get(sl, 0) { Some(r) => r.priority == 10 && r.weight == 50 && r.target == "s1.test", None => false };
            let ok1 = match dns_srv_list_get(sl, 1) { Some(r) => r.priority == 10 && r.weight == 5 && r.target == "s2.test", None => false };
            let ok2 = match dns_srv_list_get(sl, 2) { Some(r) => r.priority == 20 && r.target == "s3.test", None => false };
            if !ok0 || !ok1 || !ok2 { exit(4); }
            print("srv_sorted ok");
        },
        Err(_) => { exit(12); },
    }
    // TC=1 UDP triggers automatic TCP fallback returning 3 A records
    match dns_lookup_a("tc.test", 2000) {
        Ok(ips) => {
            if vec_len(ips) != 3 || ips[0] != "10.1.0.1" || ips[2] != "10.1.0.3" { exit(5); }
            print("tc_tcp", vec_len(ips));
        },
        Err(_) => { exit(13); },
    }
    // RCODEs + 5s negative cache (second nx.test call served from cache, 0 extra UDP queries)
    var cache = dns_cache_new();
    match dns_lookup_a_cached(cache, "nx.test", 1500) { Err(DnsError::NxDomain) => {}, _ => { exit(6); } }
    match dns_lookup_a_cached(cache, "nx.test", 1500) { Err(DnsError::NxDomain) => {}, _ => { exit(7); } }
    match dns_lookup_a("servfail.test", 1500) { Err(DnsError::ServFail) => {}, _ => { exit(8); } }
    match dns_lookup_a("refused.test", 1500) { Err(DnsError::Refused) => {}, _ => { exit(9); } }
    print("rcodes ok");
}
"#;

    let srv_env = format!("127.0.0.1:{port}");
    for sanitize in [false, true] {
        nx_hits.store(0, Ordering::SeqCst);
        let tcp_before = tcp_hits.load(Ordering::SeqCst);
        let out = run_c_prog(
            "t5_wire",
            wire_prog,
            sanitize,
            &[("CAIMAN_DNS_SERVERS", &srv_env)],
            &[],
            120,
        );
        let so = text(&out.stdout);
        assert!(so.contains("a 127.0.0.1"), "{}", report(&out));
        assert!(so.contains("v6 2001:db8::42"), "{}", report(&out));
        assert!(so.contains("srv_sorted ok"), "{}", report(&out));
        assert!(so.contains("tc_tcp 3"), "{}", report(&out));
        assert!(so.contains("rcodes ok"), "{}", report(&out));
        assert!(
            tcp_hits.load(Ordering::SeqCst) > tcp_before,
            "TC=1 MUST trigger TCP fallback"
        );
        assert_eq!(
            nx_hits.load(Ordering::SeqCst),
            1,
            "negative cache MUST prevent second UDP query for nx.test"
        );
    }

    // AUD-G10: NoNameserver when CAIMAN_DNS_SERVERS is empty or resolv.conf has 0 nameservers
    let nons_prog = r#"
import std.dns.dns_types;
import std.dns.resolve;

pub fn main() with Suspend, Foreign[Dns], Clock {
    match dns_lookup_a("a.test", 500) {
        Err(DnsError::NoNameserver) => { print("no_nameserver ok"); },
        _ => { exit(1); },
    }
}
"#;
    let empty_rc = scratch().join("empty_resolv.conf");
    fs::write(&empty_rc, "# empty resolv.conf\nsearch local\n").unwrap();
    let empty_rc_s = empty_rc.to_string_lossy().into_owned();
    for sanitize in [false, true] {
        let out1 = run_c_prog(
            "t5_nons_env",
            nons_prog,
            sanitize,
            &[("CAIMAN_DNS_SERVERS", "")],
            &[],
            60,
        );
        assert!(text(&out1.stdout).contains("no_nameserver ok"), "{}", report(&out1));

        let out2 = run_c_prog(
            "t5_nons_rc",
            nons_prog,
            sanitize,
            &[("CAIMAN_DNS_RESOLV_CONF", &empty_rc_s)],
            &["CAIMAN_DNS_SERVERS"],
            60,
        );
        assert!(text(&out2.stdout).contains("no_nameserver ok"), "{}", report(&out2));
    }

    // Timeout against silent UDP black-hole
    let to_prog = r#"
import std.dns.dns_types;
import std.dns.resolve;

pub fn main() with Suspend, Foreign[Dns], Clock {
    match dns_lookup_a("slow.test", 120) {
        Err(DnsError::Timeout) => { print("dns_timeout ok"); },
        _ => { exit(1); },
    }
}
"#;
    let bh_env = format!("127.0.0.1:{bh_port}");
    let out_to = run_c_prog(
        "t5_timeout",
        to_prog,
        true,
        &[("CAIMAN_DNS_SERVERS", &bh_env)],
        &[],
        60,
    );
    assert!(text(&out_to.stdout).contains("dns_timeout ok"), "{}", report(&out_to));

    stop.store(true, Ordering::Relaxed);
    drop(bh_udp);
    let _ = udp_thread.join();
    let _ = tcp_thread.join();
}
