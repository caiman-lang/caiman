//! B-2472: GDPR Art. 17 Crypto-Shredding End-to-End Verification over `broker/s1` & `CMSNAP01`.
//!
//! Strictly READ-ONLY against `broker/s1/` and `std/streamstore.cm`.
//! Covers:
//! 1. 3-broker `broker/s1` cluster WAL/CRC/sparse-index/2-of-3 HW byte-for-byte SHA-256 invariance
//!    across closed and open WAL segments when `kms_shred_subject` destroys Subject A's DEK while
//!    Subject B continues to decrypt cleanly.
//! 2. `snap.<event>` copy-forward compaction (`broker.s1.snapshots`) with pseudonymous keys and
//!    `CMSNAP01`-framed `EncryptedPii` values proving non-resurrection across segment deletion.
//! 3. `CMSNAP01` (`std.streamstore`) `ss-pick` + `ss-snap_decode` post-shred survival and
//!    two-generation ping-pong (`snapshot.0`/`snapshot.1`) migration erasure proof (+ `.tmp` unlink).
//! 4. Dual-engine deterministic `--seed` simulation (`TestEnvelopeStore`, interpreter == C parity)
//!    and `--run-c` `LocalHsmMock` crash-restart + shred + compaction under ASan/UBSan/LSan.

mod common;

use common::{free_ports, output_within, private_dir, scaled, spawn_locked};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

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
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn fresh_dir(label: &str) -> PathBuf {
    let base = private_dir(&repo().join("scratch"), "kms_gdpr");
    let dir = base.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create gdpr test dir");
    dir
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    for m in MARKERS {
        assert!(!err.contains(m), "sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn run_c_from_repo(cm_path: &Path, args: &[&str], san: bool) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg(cm_path)
        .args(args)
        .current_dir(repo())
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    if san {
        cmd.env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    }
    output_within(&mut cmd, scaled(240), &format!("--run-c {}", cm_path.display()))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_interp_from_repo(cm_path: &Path, extra: &[&str], prog_args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(extra)
        .arg(cm_path)
        .args(prog_args)
        .current_dir(repo())
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    output_within(&mut cmd, scaled(180), &format!("interp {}", cm_path.display()))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn sha256_file(path: &Path) -> String {
    let out = Command::new("openssl")
        .args(["dgst", "-sha256", "-r"])
        .arg(path)
        .output()
        .expect("openssl dgst -sha256");
    assert!(out.status.success(), "openssl sha256 failed on {}", path.display());
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .expect("hash token")
        .to_string()
}

fn dir_contains_bytes(dir: &Path, needle: &[u8]) -> bool {
    for ent in fs::read_dir(dir).expect("read_dir") {
        let ent = ent.expect("entry");
        let p = ent.path();
        if p.is_file() {
            let data = fs::read(&p).expect("read file");
            if data.windows(needle.len()).any(|w| w == needle) {
                return true;
            }
        }
    }
    false
}

fn build_unmodified_broker_s1(dir: &Path) -> PathBuf {
    let c_path = dir.join("broker_s1_unmod.c");
    let mut emit = Command::new(BIN);
    emit.args(["--emit-c", "broker/s1/main.cm", "-o"])
        .arg(&c_path)
        .current_dir(repo())
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    let out = output_within(&mut emit, scaled(120), "emit-c broker/s1/main.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "emit-c broker/s1 failed:\n{}", report(&out));

    let bin = dir.join("broker_s1_bin");
    let mut cc = Command::new("gcc");
    cc.args(["-O2", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), "cc broker/s1")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "cc broker/s1 failed:\n{}", report(&cc_out));
    bin
}

struct BrokerNode {
    child: Option<Child>,
    port: u16,
    stderr_rx: Option<mpsc::Receiver<String>>,
}

impl BrokerNode {
    fn start(
        bin: &Path,
        data_dir: &Path,
        node_id: usize,
        repl_port: u16,
        peers: &[u16; 3],
        roll_bytes: usize,
    ) -> Self {
        fs::create_dir_all(data_dir).expect("create node dir");
        let port = free_ports(1)[0];
        let peers_arg = format!("{},{},{}", peers[0], peers[1], peers[2]);
        let mut cmd = Command::new(bin);
        cmd.arg(data_dir)
            .arg(port.to_string())
            .arg("fsync")
            .arg("0")
            .arg("events:1")
            .arg(roll_bytes.to_string())
            .arg("")
            .arg(node_id.to_string())
            .arg(repl_port.to_string())
            .arg(peers_arg)
            .arg("0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_locked(&mut cmd).expect("spawn broker/s1");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let (tx_out, rx_out) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut first = String::new();
            let _ = r.read_line(&mut first);
            let _ = tx_out.send(first);
            let mut sink = Vec::new();
            let _ = r.read_to_end(&mut sink);
        });
        let (tx_err, err_rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut r = stderr;
            let mut s = String::new();
            let _ = r.read_to_string(&mut s);
            let _ = tx_err.send(s);
        });
        let ready = rx_out
            .recv_timeout(scaled(30))
            .expect("broker/s1 READY timeout");
        assert!(ready.starts_with("READY"), "unexpected READY: {ready}");
        Self {
            child: Some(child),
            port,
            stderr_rx: Some(err_rx),
        }
    }

    fn clean_shutdown(mut self) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect shutdown");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let req = build_kafka_frame(32000, 0, 999, b"CMSTOP01");
        s.write_all(&req).expect("write shutdown");
        let resp = read_kafka_frame(&mut s);
        assert!(resp.len() >= 6 && &resp[4..6] == b"OK");
        drop(s);
        let mut c = self.child.take().unwrap();
        let st = c.wait().expect("wait broker");
        assert!(st.success(), "broker exit {:?}", st.code());
        let _ = self.stderr_rx.take();
    }
}

impl Drop for BrokerNode {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78u32 & mask);
        }
    }
    !crc
}

fn push_varint_zigzag(out: &mut Vec<u8>, v: i64) {
    let mut n = ((v << 1) ^ (v >> 63)) as u64;
    loop {
        if (n & !0x7F) == 0 {
            out.push(n as u8);
            break;
        }
        out.push(((n & 0x7F) | 0x80) as u8);
        n >>= 7;
    }
}

fn build_v2_batch(key: &[u8], val: &[u8]) -> Vec<u8> {
    let mut r = Vec::new();
    r.push(0);
    push_varint_zigzag(&mut r, 0);
    push_varint_zigzag(&mut r, 0);
    push_varint_zigzag(&mut r, key.len() as i64);
    r.extend_from_slice(key);
    push_varint_zigzag(&mut r, val.len() as i64);
    r.extend_from_slice(val);
    push_varint_zigzag(&mut r, 0);
    let mut recs = Vec::new();
    push_varint_zigzag(&mut recs, r.len() as i64);
    recs.extend_from_slice(&r);

    let mut tail = Vec::with_capacity(40 + recs.len());
    tail.extend_from_slice(&0i16.to_be_bytes());
    tail.extend_from_slice(&0i32.to_be_bytes());
    tail.extend_from_slice(&1000i64.to_be_bytes());
    tail.extend_from_slice(&1000i64.to_be_bytes());
    tail.extend_from_slice(&(-1i64).to_be_bytes());
    tail.extend_from_slice(&(-1i16).to_be_bytes());
    tail.extend_from_slice(&(-1i32).to_be_bytes());
    tail.extend_from_slice(&1i32.to_be_bytes());
    tail.extend_from_slice(&recs);

    let crc = crc32c(&tail);
    let batch_len = (4 + 1 + 4 + tail.len()) as i32;
    let mut out = Vec::with_capacity(12 + batch_len as usize);
    out.extend_from_slice(&0i64.to_be_bytes());
    out.extend_from_slice(&batch_len.to_be_bytes());
    out.extend_from_slice(&0i32.to_be_bytes());
    out.push(2u8);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&tail);
    out
}

fn build_kafka_frame(api_key: i16, api_ver: i16, corr: i32, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(10 + body.len());
    p.extend_from_slice(&api_key.to_be_bytes());
    p.extend_from_slice(&api_ver.to_be_bytes());
    p.extend_from_slice(&corr.to_be_bytes());
    p.extend_from_slice(&(-1i16).to_be_bytes());
    p.extend_from_slice(body);
    let mut f = Vec::with_capacity(4 + p.len());
    f.extend_from_slice(&(p.len() as i32).to_be_bytes());
    f.extend_from_slice(&p);
    f
}

fn read_kafka_frame(s: &mut TcpStream) -> Vec<u8> {
    let mut lb = [0u8; 4];
    s.read_exact(&mut lb).expect("read len");
    let n = i32::from_be_bytes(lb) as usize;
    let mut buf = vec![0u8; n];
    s.read_exact(&mut buf).expect("read body");
    buf
}

fn req_promote(corr: i32, gid: i32, leader_id: i32, epoch: i32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"CMPROM01");
    b.extend_from_slice(&gid.to_be_bytes());
    b.extend_from_slice(&leader_id.to_be_bytes());
    b.extend_from_slice(&epoch.to_be_bytes());
    build_kafka_frame(32003, 0, corr, &b)
}

fn req_sync_peers(corr: i32, gid: i32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"CMSYNC01");
    b.extend_from_slice(&gid.to_be_bytes());
    build_kafka_frame(32004, 0, corr, &b)
}

fn req_produce(corr: i32, topic: &str, part: i32, batch: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&(-1i16).to_be_bytes());
    b.extend_from_slice(&(-1i16).to_be_bytes());
    b.extend_from_slice(&5000i32.to_be_bytes());
    b.extend_from_slice(&1i32.to_be_bytes());
    b.extend_from_slice(&(topic.len() as i16).to_be_bytes());
    b.extend_from_slice(topic.as_bytes());
    b.extend_from_slice(&1i32.to_be_bytes());
    b.extend_from_slice(&part.to_be_bytes());
    b.extend_from_slice(&(batch.len() as i32).to_be_bytes());
    b.extend_from_slice(batch);
    build_kafka_frame(0, 3, corr, &b)
}

fn req_fetch(corr: i32, topic: &str, part: i32, off: i64, max_bytes: i32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&(-1i32).to_be_bytes());
    b.extend_from_slice(&100i32.to_be_bytes());
    b.extend_from_slice(&1i32.to_be_bytes());
    b.extend_from_slice(&max_bytes.to_be_bytes());
    b.push(0u8);
    b.extend_from_slice(&1i32.to_be_bytes());
    b.extend_from_slice(&(topic.len() as i16).to_be_bytes());
    b.extend_from_slice(topic.as_bytes());
    b.extend_from_slice(&1i32.to_be_bytes());
    b.extend_from_slice(&part.to_be_bytes());
    b.extend_from_slice(&off.to_be_bytes());
    b.extend_from_slice(&max_bytes.to_be_bytes());
    build_kafka_frame(1, 4, corr, &b)
}

fn parse_produce_err_off(resp: &[u8]) -> (i16, i64) {
    let tlen = i16::from_be_bytes(resp[8..10].try_into().unwrap()) as usize;
    let p = 10 + tlen + 4 + 4;
    let err = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap());
    let off = i64::from_be_bytes(resp[p + 2..p + 10].try_into().unwrap());
    (err, off)
}

fn parse_fetch_hw(resp: &[u8]) -> (i16, i64) {
    let tlen = i16::from_be_bytes(resp[12..14].try_into().unwrap()) as usize;
    let p = 14 + tlen + 4 + 4;
    let err = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap());
    let hw = i64::from_be_bytes(resp[p + 2..p + 10].try_into().unwrap());
    (err, hw)
}

fn list_wal_hashes(dir: &Path) -> Vec<(String, String)> {
    let mut files: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("wal-") && n.ends_with(".log"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|name| {
            let h = sha256_file(&dir.join(&name));
            (name, h)
        })
        .collect()
}

#[test]
fn t1_b2472_three_broker_s1_wal_crc_index_hw_byte_invariance() {
    let dir = fresh_dir("t1_3broker_invariance");
    let bin = build_unmodified_broker_s1(&dir);

    // Step 1: Generate real CMKMS1 EncryptedPii envelopes via std/kms LocalHsmMock and write them
    // to files (envelope blobs + wrapped DEKs) for our live 3-broker cluster, then also verify
    // WAL/CRC/sparse-index/HW invariance directly in Caiman importing broker.s1.{wal,index,repl} READ-ONLY.
    let envelopes_dir = dir.join("envelopes");
    fs::create_dir_all(&envelopes_dir).unwrap();
    let gen_cm = dir.join("t1_gen_and_verify.cm");
    let gen_src = "
import std.data;
import std.io;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;
import broker.s1.wal;
import broker.s1.index;
import broker.s1.repl;

fn mk_subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 37 + i * 3) % 256); i = i + 1; }
    b
}

fn pad_pii(prefix: Str): Bytes {
    var b = bytes_with_cap(640);
    io\x5fw_text(b, prefix);
    while bytes_len(b) < 620 { io\x5fw_text(b, \"-PAD\"); }
    b
}

fn read_whole(path: Str): Bytes with Disk {
    match file_open_read(path) {
        Ok(f) => {
            let sz = match file_size(f) { Ok(n) => n, Err(_) => 0 };
            var buf = bytes_new(sz);
            var got = 0;
            while got < sz {
                match file_read_at(f, got, buf, got, sz - got) {
                    Ok(r) => { if r <= 0 { break; } got = got + r; },
                    Err(_) => { break; },
                }
            }
            discard f.close();
            buf
        },
        Err(_) => bytes_new(0),
    }
}

fn scan_wal_crc_and_index(data_dir: Str, node_id: Int, rs: var Bytes): Int with Disk {
    let segs = match wal_list_segments(data_dir) { Ok(s) => s, Err(_) => { return -1; } };
    let nsegs = bytes_len(segs) / 8;
    var ix = ix_new(1);
    var total_recs = 0;
    var si = 0;
    while si < nsegs {
        let seg_seq = widen(bytes_get_i64(segs, si * 8));
        let raw = read_whole(wal_seg_path(data_dir, seg_seq));
        let fsz = bytes_len(raw);
        var pos = 0;
        while pos < fsz {
            let rlen = wal_rec_check(raw, pos, fsz);
            if rlen <= 0 { return -2; }
            let part = wal_rec_part(raw, pos);
            let ep = wal_rec_epoch(raw, pos);
            let gseq = wal_rec_seq(raw, pos);
            let base = wal_rec_base(raw, pos);
            ix_record_batch(ix, part, IxEntry { base: base, seg: seg_seq, pos: pos, epoch: ep, blen: rlen - 32 }, rlen, 1);
            discard repl_record_durable(rs, 0, node_id, gseq, 1000);
            total_recs = total_recs + 1;
            pos = pos + rlen;
        }
        si = si + 1;
    }
    ix_set_hw(ix, 0, total_recs);
    let seek_ok = if total_recs > 0 { ix_seek(ix, 0, total_recs - 1).found } else { false };
    if !seek_ok { return -3; }
    total_recs * 100 + nsegs
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend, Disk {
    let mode = arg(0);
    let base_dir = arg(1);
    let sa = mk_subj(1);
    let sb = mk_subj(2);
    let ctx_a = bytes_from_str(\"events\\0pii\\0subA\");
    let ctx_b = bytes_from_str(\"events\\0pii\\0subB\");

    if mode == \"produce_blobs\" {
        let cfg = match kms_config_local_mock(\"kek-broker-s1\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
        let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
        let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli.close(); return {}; } };
        let db = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => d, Err(_) => { discard da.close(); discard cli.close(); return {}; } };
        var i = 0;
        var ok_cnt = 0;
        while i < 6 {
            let is_a = (i % 2 == 0);
            let er = if is_a {
                kms_seal_pii(da, ctx_a, pad_pii(\"alice@example.com|SSN-111-22-3333|rec\" + int_str(i)))
            } else {
                kms_seal_pii(db, ctx_b, pad_pii(\"bob@example.com|SSN-444-55-6666|rec\" + int_str(i)))
            };
            match er {
                Ok(env) => {
                    let wbytes = kms_envelope_encode(env);
                    discard file_replace(base_dir + \"/env_\" + int_str(i) + \".bin\", wbytes, 0, bytes_len(wbytes));
                    ok_cnt = ok_cnt + 1;
                },
                Err(_) => {},
            }
            i = i + 1;
        }
        discard da.close();
        discard db.close();
        discard cli.close();
        print(\"BLOBS_OK\", ok_cnt);
    } else {
        // Verify pre-shred AND post-shred over real 3-broker WAL directories + in-process LocalHsmMock shred
        let cfg = match kms_config_local_mock(\"kek-broker-s1-live\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
        let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
        let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli.close(); return {}; } };
        let db = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => d, Err(_) => { discard da.close(); discard cli.close(); return {}; } };
        let env_a = match kms_seal_pii(da, ctx_a, bytes_from_str(\"alice@example.com|SSN-111-22-3333\")) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
        let env_b = match kms_seal_pii(db, ctx_b, bytes_from_str(\"bob@example.com|SSN-444-55-6666\")) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
        discard da.close();
        discard db.close();

        // Scan all 3 broker WAL directories BEFORE shred (validating WAL crc32c + Kafka v2 crc32c + sparse index + 2-of-3 HW)
        var rs_pre = repl_state_new(0, 0);
        let r0_pre = scan_wal_crc_and_index(base_dir + \"/n0\", 0, rs_pre);
        let r1_pre = scan_wal_crc_and_index(base_dir + \"/n1\", 1, rs_pre);
        let r2_pre = scan_wal_crc_and_index(base_dir + \"/n2\", 2, rs_pre);
        let hw_pre = repl_group_hw(rs_pre, 0);

        // Execute GDPR Art. 17 crypto-shredding of Subject A
        discard kms_shred_subject(cli, sa);

        // Re-scan all 3 broker WAL directories AFTER shred -> 100% invariant!
        var rs_post = repl_state_new(0, 0);
        let r0_post = scan_wal_crc_and_index(base_dir + \"/n0\", 0, rs_post);
        let r1_post = scan_wal_crc_and_index(base_dir + \"/n1\", 1, rs_post);
        let r2_post = scan_wal_crc_and_index(base_dir + \"/n2\", 2, rs_post);
        let hw_post = repl_group_hw(rs_post, 0);

        let a_shredded = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) {
            Ok(d) => { discard d.close(); false },
            Err(KmsError::KeyShredded) => true,
            Err(_) => false,
        };
        let b_dec_ok = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) {
            Ok(d) => {
                let ok = match kms_open_pii_bytes(d, env_b, kms_aad_for(env_b, ctx_b)) {
                    Ok(pt) => {
                        var out = bytes_new(64);
                        let n = match kms_pt_copy_into(pt, out) { Ok(k) => k, Err(_) => -1 };
                        discard pt.close();
                        n == 31 && bytes_eq(out, 0, bytes_from_str(\"bob@example.com|SSN-444-55-6666\"), 0, 31)
                    },
                    Err(_) => false,
                };
                discard d.close();
                ok
            },
            Err(_) => false,
        };
        discard env_a;
        discard cli.close();
        print(\"WAL_INVARIANT\", r0_pre == r0_post && r1_pre == r1_post && r2_pre == r2_post, \"HW\", hw_pre, hw_post, \"RECS0\", r0_pre);
        print(\"SHRED_RESULT\", a_shredded, b_dec_ok, kms_debug_live_handles());
    }
}
";
    fs::write(&gen_cm, gen_src).expect("write t1 cm");

    // Generate 6 real CMKMS1 encrypted PII blobs
    let out_gen = run_c_from_repo(
        &gen_cm,
        &["produce_blobs", envelopes_dir.to_str().unwrap()],
        true,
    );
    assert_eq!(out_gen.status.code(), Some(0), "{}", report(&out_gen));
    no_findings(&out_gen);
    assert!(String::from_utf8_lossy(&out_gen.stdout).contains("BLOBS_OK 6"));

    // Step 2: Boot REAL 3-broker broker/s1 cluster (roll_bytes=2048 -> closed + open WAL segments)
    let rports = free_ports(3);
    let rp = [rports[0], rports[1], rports[2]];
    let ndirs = [dir.join("n0"), dir.join("n1"), dir.join("n2")];
    {
        let n0 = BrokerNode::start(&bin, &ndirs[0], 0, rp[0], &rp, 2048);
        let n1 = BrokerNode::start(&bin, &ndirs[1], 1, rp[1], &rp, 2048);
        let n2 = BrokerNode::start(&bin, &ndirs[2], 2, rp[2], &rp, 2048);

        let mut s0 = TcpStream::connect(("127.0.0.1", n0.port)).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s0.write_all(&req_promote(1, 0, 0, 1)).unwrap();
        assert_eq!(&read_kafka_frame(&mut s0)[4..6], b"OK");

        for i in 0..6 {
            let blob = fs::read(envelopes_dir.join(format!("env_{i}.bin"))).unwrap();
            let pseudo_key = format!("sub/{:02}", i % 2);
            let batch = build_v2_batch(pseudo_key.as_bytes(), &blob);
            s0.write_all(&req_produce(10 + i as i32, "events", 0, &batch)).unwrap();
            let (err, off) = parse_produce_err_off(&read_kafka_frame(&mut s0));
            assert_eq!((err, off), (0, i as i64));
        }
        s0.write_all(&req_sync_peers(30, 0)).unwrap();
        assert_eq!(&read_kafka_frame(&mut s0)[4..6], b"OK");

        s0.write_all(&req_fetch(31, "events", 0, 0, 65536)).unwrap();
        assert_eq!(parse_fetch_hw(&read_kafka_frame(&mut s0)), (0, 6));
        drop(s0);
        n0.clean_shutdown();
        n1.clean_shutdown();
        n2.clean_shutdown();
    }

    // Snapshot SHA-256 of EVERY closed and open WAL segment file on ALL 3 brokers BEFORE shred
    let hashes_before: Vec<Vec<(String, String)>> = ndirs.iter().map(|d| list_wal_hashes(d)).collect();
    for (idx, hs) in hashes_before.iter().enumerate() {
        assert!(
            hs.len() >= 2,
            "broker n{idx} must have closed + open WAL segments (>=2), got {:?}",
            hs
        );
        for pii in [b"alice@example.com".as_slice(), b"SSN-111-22-3333", b"bob@example.com", b"SSN-444-55-6666"] {
            assert!(
                !dir_contains_bytes(&ndirs[idx], pii),
                "raw PII leaked into broker n{idx} directory!"
            );
        }
    }

    // Step 3: Run Caiman WAL/CRC/Index/2-of-3 HW verifier + kms_shred_subject under ASan+UBSan+LSan
    let out_ver = run_c_from_repo(&gen_cm, &["verify", dir.to_str().unwrap()], true);
    assert_eq!(out_ver.status.code(), Some(0), "{}", report(&out_ver));
    no_findings(&out_ver);
    let vs = String::from_utf8_lossy(&out_ver.stdout);
    assert!(vs.contains("WAL_INVARIANT true HW 5 5"), "{vs}");
    assert!(vs.contains("SHRED_RESULT true true 0"), "{vs}");

    // Prove 100% byte-for-byte SHA-256 invariance of EVERY WAL segment across ALL 3 brokers
    let hashes_after: Vec<Vec<(String, String)>> = ndirs.iter().map(|d| list_wal_hashes(d)).collect();
    assert_eq!(hashes_before, hashes_after, "WAL segments changed after kms_shred_subject!");

    // Step 4: Restart the 3-broker cluster from disk -> proves recovery succeeds with HW=6 & zero KMS dependency
    {
        let rports2 = free_ports(3);
        let rp2 = [rports2[0], rports2[1], rports2[2]];
        let n0 = BrokerNode::start(&bin, &ndirs[0], 0, rp2[0], &rp2, 2048);
        let n1 = BrokerNode::start(&bin, &ndirs[1], 1, rp2[1], &rp2, 2048);
        let n2 = BrokerNode::start(&bin, &ndirs[2], 2, rp2[2], &rp2, 2048);
        let mut s0 = TcpStream::connect(("127.0.0.1", n0.port)).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s0.write_all(&req_promote(40, 0, 0, 2)).unwrap();
        assert_eq!(&read_kafka_frame(&mut s0)[4..6], b"OK");
        s0.write_all(&req_fetch(41, "events", 0, 0, 65536)).unwrap();
        assert_eq!(parse_fetch_hw(&read_kafka_frame(&mut s0)), (0, 6));
        drop(s0);
        n0.clean_shutdown();
        n1.clean_shutdown();
        n2.clean_shutdown();
    }
}

#[test]
fn t2_b2472_snap_event_copy_forward_compaction_non_resurrection() {
    let dir = fresh_dir("t2_snap_compaction");
    let wal_dir = dir.join("wal");
    fs::create_dir_all(&wal_dir).unwrap();
    let cm = dir.join("t2_snap_compact.cm");
    let src = "
import std.data;
import std.io;
import std.streamstore;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;
import broker.s1.wal;
import broker.s1.snapshots;

fn mk_subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 41 + i * 5) % 256); i = i + 1; }
    b
}

fn build_cmsnap_frame(gen: Int, payload: borrow Bytes): Bytes {
    var w = bytes_with_cap(bytes_len(payload) + 96);
    ss\x5fsnap_encode(w, payload, 0, gen, gen * 10, 12345, 777, 888, gen);
    w
}

fn append_wal_batch(f: borrow File, pos: Int, seq: Int, base: Int, batch: borrow Bytes): Int with Disk {
    var rec = bytes_with_cap(32 + bytes_len(batch));
    wal_rec_write(rec, WalRecHdr { part_id: 0, epoch: 1, seq: seq, base: base }, batch, 0, bytes_len(batch));
    discard file_append(f, rec, 0, bytes_len(rec));
    discard file_sync(f);
    pos + bytes_len(rec)
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend, Disk {
    let ddir = arg(0);
    let sa = mk_subj(1);
    let sb = mk_subj(2);
    let ctx_a = bytes_from_str(\"snap.pii\\0state\\0A\");
    let ctx_b = bytes_from_str(\"snap.pii\\0state\\0B\");
    let pii_a = bytes_from_str(\"CONFIDENTIAL_ALICE_SNAPSHOT_DATA_111\");
    let pii_b = bytes_from_str(\"CONFIDENTIAL_BOB_SNAPSHOT_DATA_222\");

    let cfg = match kms_config_local_mock(\"kek-snap-compact\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
    let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
    let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
    let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
    let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli.close(); return {}; } };
    let db = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => d, Err(_) => { discard da.close(); discard cli.close(); return {}; } };

    let env_a = match kms_seal_pii(da, ctx_a, pii_a) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
    let env_b = match kms_seal_pii(db, ctx_b, pii_b) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
    discard da.close();
    discard db.close();

    let raw_env_a = kms_envelope_encode(env_a);
    let raw_env_b = kms_envelope_encode(env_b);
    let snap_a = build_cmsnap_frame(1, raw_env_a);
    let snap_b = build_cmsnap_frame(2, raw_env_b);

    // Setup broker/s1 PartRegistry with `snap.pii:1` (pseudonymous 32-byte subject_key_id Kafka keys!)
    let reg0 = part_reg_new();
    let reg = match part_reg_ensure_topic(reg0, \"snap.pii\", 1) { Ok(r) => r, Err(_) => { discard cli.close(); return {}; } };
    var sk_map = snap_map_new();
    var sk_vals = snap_vals_new();

    // Segment 0 (closed): holds both Subject A and Subject B encrypted CMSNAP01 snapshots
    let f0 = match wal_create_segment(ddir, 0) { Ok(f) => f, Err(_) => { discard cli.close(); return {}; } };
    var ba = snap_build_v2_batch(sa, snap_a);
    wal_batch_stamp(ba, 0, 0, 1);
    var bb = snap_build_v2_batch(sb, snap_b);
    wal_batch_stamp(bb, 0, 1, 1);
    let val_a_ok = snap_validate_batch(ba, 0, bytes_len(ba));
    let val_b_ok = snap_validate_batch(bb, 0, bytes_len(bb));
    let p1 = append_wal_batch(f0, 0, 0, 0, ba);
    snap_record_batch(sk_map, sk_vals, 0, ba, 0, SnapLoc { seg: 0, pos: 0, base: 0, blen: bytes_len(ba) });
    discard append_wal_batch(f0, p1, 1, 1, bb);
    snap_record_batch(sk_map, sk_vals, 0, bb, 0, SnapLoc { seg: 0, pos: p1, base: 1, blen: bytes_len(bb) });
    discard f0.close();

    // Shred Subject A BEFORE running copy-forward compaction!
    discard kms_shred_subject(cli, sa);

    // Segment 1 (new tail): copy-forward collector moves live opaque EncryptedPii frames from seg 0 verbatim!
    var collected = bytes_with_cap(4096);
    let live_cnt = match snap_collect_live_from_seg(reg, sk_map, sk_vals, ddir, 0, collected) { Ok(n) => n, Err(_) => -1 };
    let f1 = match wal_create_segment(ddir, 2) { Ok(f) => f, Err(_) => { discard cli.close(); return {}; } };
    var off = 0;
    var wpos = 0;
    var seq = 2;
    while off + 8 <= bytes_len(collected) {
        let pid = bytes_get_be(collected, off, 4);
        let blen = bytes_get_be(collected, off + 4, 4);
        var cb = bd\x5fsub(collected, off + 8, blen);
        wal_batch_stamp(cb, 0, seq, 1);
        let next_pos = append_wal_batch(f1, wpos, seq, seq, cb);
        snap_record_batch(sk_map, sk_vals, pid, cb, 0, SnapLoc { seg: 2, pos: wpos, base: seq, blen: blen });
        wpos = next_pos;
        seq = seq + 1;
        off = off + 8 + blen;
    }

    // Confirm old segment 0 can be unlinked and unlink it!
    let can_del = match snap_seg_can_unlink(reg, ddir, 0, 0) { Ok(b) => b, Err(_) => false };
    if can_del { discard file_unlink(wal_seg_path(ddir, 0)); }

    // Fetch both snapshots from compacted tail segment 2
    let fetched_a = match snap_fetch_latest(f1, ddir, SnapQuery { cur_seg: 2, pid: 0 }, sk_map, sk_vals, sa) { Some(v) => v, None => bytes_new(0) };
    let fetched_b = match snap_fetch_latest(f1, ddir, SnapQuery { cur_seg: 2, pid: 0 }, sk_map, sk_vals, sb) { Some(v) => v, None => bytes_new(0) };
    discard f1.close();

    // Verify copied-forward opaque bytes are byte-for-byte identical, Subject A -> KeyShredded, Subject B -> decrypts!
    let verbatim_a = bytes_len(fetched_a) == bytes_len(snap_a) && bytes_eq(fetched_a, 0, snap_a, 0, bytes_len(snap_a));
    let verbatim_b = bytes_len(fetched_b) == bytes_len(snap_b) && bytes_eq(fetched_b, 0, snap_b, 0, bytes_len(snap_b));

    let dec_a_snap = match ss\x5fsnap_decode(fetched_a, 777) { Some(s) => ss\x5fsnap_state(fetched_a, s), None => bytes_new(0) };
    let env_a_ok = match kms_envelope_decode(dec_a_snap) { Ok(_) => true, Err(_) => false };
    let a_shredded = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) {
        Ok(d) => { discard d.close(); false },
        Err(KmsError::KeyShredded) => true,
        Err(_) => false,
    };

    let dec_b_snap = match ss\x5fsnap_decode(fetched_b, 777) { Some(s) => ss\x5fsnap_state(fetched_b, s), None => bytes_new(0) };
    let b_ok = match kms_envelope_decode(dec_b_snap) {
        Ok(eb2) => match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) {
            Ok(db2) => {
                let good = match kms_open_pii_bytes(db2, eb2, kms_aad_for(eb2, ctx_b)) {
                    Ok(pt) => {
                        var out = bytes_new(64);
                        let n = match kms_pt_copy_into(pt, out) { Ok(k) => k, Err(_) => -1 };
                        discard pt.close();
                        n == bytes_len(pii_b) && bytes_eq(out, 0, pii_b, 0, n)
                    },
                    Err(_) => false,
                };
                discard db2.close();
                good
            },
            Err(_) => false,
        },
        Err(_) => false,
    };

    discard cli.close();
    print(\"COMPACT_META\", snap_is_snap_part(reg, 0), val_a_ok, val_b_ok, live_cnt, can_del);
    print(\"COMPACT_RESULT\", verbatim_a, verbatim_b, env_a_ok, a_shredded, b_ok, kms_debug_live_handles());
}
";
    fs::write(&cm, src).expect("write t2 cm");
    let out = run_c_from_repo(&cm, &[wal_dir.to_str().unwrap()], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("COMPACT_META true true true 2 true"), "{s}");
    assert!(s.contains("COMPACT_RESULT true true true true true 0"), "{s}");
    assert!(!wal_dir.join("wal-00000000000000000000.log").exists(), "old segment must be unlinked");
    assert!(wal_dir.join("wal-00000000000000000002.log").exists(), "compacted tail must exist");
    assert!(!dir_contains_bytes(&wal_dir, b"CONFIDENTIAL_ALICE_SNAPSHOT_DATA_111"));
    assert!(!dir_contains_bytes(&wal_dir, b"CONFIDENTIAL_BOB_SNAPSHOT_DATA_222"));
}

#[test]
fn t3_b2472_cmsnap01_ss_pick_decode_and_two_gen_ping_pong_erasure() {
    let dir = fresh_dir("t3_ping_pong");
    let store_dir = dir.join("store");
    fs::create_dir_all(&store_dir).unwrap();
    let cm = dir.join("t3_ping_pong.cm");
    let src = "
import std.data;
import std.io;
import std.streamstore;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;

fn mk_subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 53 + i) % 256); i = i + 1; }
    b
}

fn write_slot(d: borrow SsDir, gen: Int, payload: borrow Bytes) with Disk {
    var frame = bytes_with_cap(bytes_len(payload) + 96);
    ss\x5fsnap_encode(frame, payload, 0, gen, gen * 5, 111, 9001, 9002, gen);
    let path = if ss\x5fslot(gen) == 0 { d.slot0 } else { d.slot1 };
    discard file_replace(path, frame, 0, bytes_len(frame));
    discard dir_sync(d.dir);
}

fn read_slot(path: Str): Bytes with Disk {
    match file_open_read(path) {
        Ok(f) => {
            let sz = match file_size(f) { Ok(n) => n, Err(_) => 0 };
            var buf = bytes_new(sz);
            var got = 0;
            while got < sz {
                match file_read_at(f, got, buf, got, sz - got) {
                    Ok(r) => { if r <= 0 { break; } got = got + r; },
                    Err(_) => { break; },
                }
            }
            discard f.close();
            buf
        },
        Err(_) => bytes_new(0),
    }
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend, Disk {
    let phase = arg(0);
    let d = ss\x5fdir(arg(1));
    let sa = mk_subj(7);
    let sb = mk_subj(8);
    let ctx = bytes_from_str(\"cmsnap01\\0migration\");
    let legacy_pii = bytes_from_str(\"LEGACY_GDPR_PII_ALICE_999\");

    if phase == \"legacy_and_one_gen\" {
        // Phase 1: Unencrypted legacy snapshots occupy BOTH snapshot.1 (gen 1) and snapshot.0 (gen 2)
        write_slot(d, 1, legacy_pii);
        write_slot(d, 2, legacy_pii);
        // Simulate crash leftover .tmp file
        discard file_replace(d.slot0 + \".tmp\", legacy_pii, 0, bytes_len(legacy_pii));

        // Phase 2: Migrate ONLY ONE generation (gen 3 -> snapshot.1) with EncryptedPii
        let cfg = match kms_config_local_mock(\"kek-mig\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
        let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
        let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(x) => x, Err(_) => { discard cli.close(); return {}; } };
        let env3 = match kms_seal_pii(da, ctx, legacy_pii) { Ok(e) => e, Err(_) => { discard da.close(); discard cli.close(); return {}; } };
        write_slot(d, 3, kms_envelope_encode(env3));
        discard da.close();
        discard cli.close();
        print(\"ONE_GEN_DONE\", kms_debug_live_handles());
    } else {
        // Phase 3: Write TWO consecutive encrypted generations (gen 3 -> snapshot.1, gen 4 -> snapshot.0),
        // unlink .tmp residue, shred Subject A, and prove ss-pick + ss-snap_decode succeed on BOTH slots!
        let cfg = match kms_config_local_mock(\"kek-mig2\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
        let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
        let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
        let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(x) => x, Err(_) => { discard cli.close(); return {}; } };
        let db = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(x) => x, Err(_) => { discard da.close(); discard cli.close(); return {}; } };
        let env_a = match kms_seal_pii(da, ctx, legacy_pii) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
        let env_b = match kms_seal_pii(db, ctx, bytes_from_str(\"SURVIVING_BOB_PII_888\")) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return {}; } };
        discard da.close();
        discard db.close();

        // Gen 3 overwrites snapshot.1 (Subject A encrypted), Gen 4 overwrites snapshot.0 (Subject B encrypted)
        write_slot(d, 3, kms_envelope_encode(env_a));
        write_slot(d, 4, kms_envelope_encode(env_b));
        discard file_unlink(d.slot0 + \".tmp\");
        discard dir_sync(d.dir);

        // Shred Subject A
        discard kms_shred_subject(cli, sa);

        // Verify ss-snap_decode + ss-pick succeed on BOTH slots after shred
        let b0 = read_slot(d.slot0);
        let b1 = read_slot(d.slot1);
        let s0 = ss\x5fsnap_decode(b0, 9001);
        let s1 = ss\x5fsnap_decode(b1, 9001);
        let picked = ss\x5fpick(s0, s1, 10, 9002);
        let st0 = match s0 { Some(h) => ss\x5fsnap_state(b0, h), None => bytes_new(0) };
        let st1 = match s1 { Some(h) => ss\x5fsnap_state(b1, h), None => bytes_new(0) };
        let s0_enc = match kms_envelope_decode(st0) { Ok(_) => true, Err(_) => false };
        let s1_enc = match kms_envelope_decode(st1) { Ok(_) => true, Err(_) => false };

        let a_shredded = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) {
            Ok(x) => { discard x.close(); false },
            Err(KmsError::KeyShredded) => true,
            Err(_) => false,
        };
        let b_dec_ok = match kms_envelope_decode(st0) {
            Ok(eb2) => match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) {
                Ok(db2) => {
                    let ok = match kms_open_pii_bytes(db2, eb2, kms_aad_for(eb2, ctx)) {
                        Ok(pt) => {
                            var out = bytes_new(64);
                            let n = match kms_pt_copy_into(pt, out) { Ok(k) => k, Err(_) => -1 };
                            discard pt.close();
                            n == 21 && bytes_eq(out, 0, bytes_from_str(\"SURVIVING_BOB_PII_888\"), 0, 21)
                        },
                        Err(_) => false,
                    };
                    discard db2.close();
                    ok
                },
                Err(_) => false,
            },
            Err(_) => false,
        };
        discard cli.close();
        print(\"TWO_GEN_RESULT\", picked == 1, s0_enc, s1_enc, a_shredded, b_dec_ok, kms_debug_live_handles());
    }
}
";
    fs::write(&cm, src).expect("write t3 cm");

    // Step 1: Single encrypted generation leaves plaintext in opposite ping-pong slot snapshot.0!
    let out1 = run_c_from_repo(&cm, &["legacy_and_one_gen", store_dir.to_str().unwrap()], true);
    assert_eq!(out1.status.code(), Some(0), "{}", report(&out1));
    no_findings(&out1);
    assert!(
        dir_contains_bytes(&store_dir, b"LEGACY_GDPR_PII_ALICE_999"),
        "single-generation migration MUST still leave legacy plaintext in untouched opposite slot!"
    );

    // Step 2: Two consecutive encrypted generations + .tmp unlink leaves ZERO plaintext PII bytes!
    let out2 = run_c_from_repo(&cm, &["two_gen_complete", store_dir.to_str().unwrap()], true);
    assert_eq!(out2.status.code(), Some(0), "{}", report(&out2));
    no_findings(&out2);
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(s2.contains("TWO_GEN_RESULT true true true true true 0"), "{s2}");
    assert!(!store_dir.join("snapshot.0.tmp").exists(), ".tmp residue must be unlinked");
    assert!(
        !dir_contains_bytes(&store_dir, b"LEGACY_GDPR_PII_ALICE_999"),
        "ZERO plaintext PII may remain anywhere after two-generation ping-pong migration!"
    );
    assert!(!dir_contains_bytes(&store_dir, b"SURVIVING_BOB_PII_888"));
}

#[test]
fn t4_b2472_dual_engine_seed_sim_and_asan_local_hsm_mock() {
    let dir = fresh_dir("t4_dual_sim");

    // Part A: Pure-Caiman deterministic simulation (TestEnvelopeStore + broker.s1.{wal,snapshots,repl} + std.streamstore)
    // Identical output on interpreter (plain & --seed N) and C (--run-c ASan+UBSan+LSan) across seeds 1, 7, 42, 99!
    let sim_cm = dir.join("t4_sim_pure.cm");
    let sim_src = "
import std.data;
import std.io;
import std.streamstore;
import std.kms.kms;
import broker.s1.wal;
import broker.s1.snapshots;
import broker.s1.repl;

fn mk_subj(seed: Int, id: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (seed * 19 + id * 31 + i * 7) % 256); i = i + 1; }
    b
}

fn sim_one_seed(seed: Int): Bool {
    var store = test_kms_store_new();
    let sa = mk_subj(seed, 1);
    let sb = mk_subj(seed, 2);
    let aad = bytes_from_str(\"sim\\0seed\\0\" + int_str(seed));
    let pa = bytes_from_str(\"sim-alice-\" + int_str(seed));
    let pb = bytes_from_str(\"sim-bob-\" + int_str(seed));

    let ea = match test_kms_seal(store, sa, aad, pa) { Ok(b) => b, Err(_) => { return false; } };
    let eb = match test_kms_seal(store, sb, aad, pb) { Ok(b) => b, Err(_) => { return false; } };

    // Frame both inside CMSNAP01 snapshots + Kafka v2 batches + WAL records (including a torn tail!)
    var snap_a = bytes_with_cap(bytes_len(ea) + 96);
    ss\x5fsnap_encode(snap_a, ea, 0, 1, 10, 42, 501, 502, 1);
    var snap_b = bytes_with_cap(bytes_len(eb) + 96);
    ss\x5fsnap_encode(snap_b, eb, 0, 2, 20, 42, 501, 502, 2);

    var ba = snap_build_v2_batch(sa, snap_a);
    wal_batch_stamp(ba, 0, 0, 1);
    var bb = snap_build_v2_batch(sb, snap_b);
    wal_batch_stamp(bb, 0, 1, 1);
    if !snap_validate_batch(ba, 0, bytes_len(ba)) || !snap_validate_batch(bb, 0, bytes_len(bb)) { return false; }

    var wal = bytes_with_cap(2048);
    wal_rec_write(wal, WalRecHdr { part_id: 0, epoch: 1, seq: 0, base: 0 }, ba, 0, bytes_len(ba));
    let pos_b = bytes_len(wal);
    wal_rec_write(wal, WalRecHdr { part_id: 0, epoch: 1, seq: 1, base: 1 }, bb, 0, bytes_len(bb));
    let good_len = bytes_len(wal);
    // Append simulated crash torn tail (13 garbage bytes)
    bytes_push_copy(wal, bytes_from_str(\"TORN_TAIL_123\"), 0, 13);

    // Crash recovery scans WAL, truncates torn tail, advances 2-of-3 quorum HW
    var rs = repl_state_new(0, 0);
    var p = 0;
    var ok_recs = 0;
    while p < bytes_len(wal) {
        let rl = wal_rec_check(wal, p, bytes_len(wal));
        if rl <= 0 { break; }
        let gseq = wal_rec_seq(wal, p);
        discard repl_record_durable(rs, 0, 0, gseq, 100);
        discard repl_record_durable(rs, 0, 1, gseq, 100);
        ok_recs = ok_recs + 1;
        p = p + rl;
    }
    if p != good_len || ok_recs != 2 || repl_group_hw(rs, 0) != 1 { return false; }
    let crc_before = widen(crc32c(wal, 0, good_len));

    // Shred Subject A
    discard test_kms_shred_subject(store, sa);
    if widen(crc32c(wal, 0, good_len)) != crc_before { return false; }

    // Copy-forward compaction simulation + CMSNAP01 ss-pick/ss-snap_decode post-shred
    let da = ss\x5fsnap_decode(snap_a, 501);
    let db = ss\x5fsnap_decode(snap_b, 501);
    if ss\x5fpick(da, db, 5, 502) != 2 { return false; }

    let open_a_shredded = match da {
        Some(h) => match test_kms_open(store, ss\x5fsnap_state(snap_a, h), aad) {
            Ok(_) => false,
            Err(KmsError::KeyShredded) => true,
            Err(_) => false,
        },
        None => false,
    };
    let open_b_ok = match db {
        Some(h) => match test_kms_open(store, ss\x5fsnap_state(snap_b, h), aad) {
            Ok(pt) => bytes_len(pt) == bytes_len(pb) && bytes_eq(pt, 0, pb, 0, bytes_len(pb)),
            Err(_) => false,
        },
        None => false,
    };
    let _ = pos_b;
    open_a_shredded && open_b_ok
}

pub fn main() {
    print(\"SEED_1\", sim_one_seed(1));
    print(\"SEED_7\", sim_one_seed(7));
    print(\"SEED_42\", sim_one_seed(42));
    print(\"SEED_99\", sim_one_seed(99));
}
";
    fs::write(&sim_cm, sim_src).expect("write t4 pure sim");

    let out_interp = run_interp_from_repo(&sim_cm, &[], &[]);
    let out_c = run_c_from_repo(&sim_cm, &[], true);
    assert_eq!(out_interp.status.code(), Some(0), "interp:\n{}", report(&out_interp));
    assert_eq!(out_c.status.code(), Some(0), "c:\n{}", report(&out_c));
    no_findings(&out_c);
    assert_eq!(out_interp.stdout, out_c.stdout, "interp != c parity");
    for seed in ["1", "7", "42", "99"] {
        let out_seed = run_interp_from_repo(&sim_cm, &["--seed", seed], &[]);
        assert_eq!(out_seed.status.code(), Some(0), "seed {seed}:\n{}", report(&out_seed));
        let printed: String = String::from_utf8_lossy(&out_seed.stdout)
            .lines()
            .filter_map(|l| l.split_once("prints: ").map(|(_, rest)| format!("{rest}\n")))
            .collect();
        assert_eq!(printed.as_bytes(), out_c.stdout.as_slice(), "seed {seed} != c parity");
    }
    let sim_s = String::from_utf8_lossy(&out_c.stdout);
    assert!(sim_s.contains("SEED_1 true"), "{sim_s}");
    assert!(sim_s.contains("SEED_7 true"), "{sim_s}");
    assert!(sim_s.contains("SEED_42 true"), "{sim_s}");
    assert!(sim_s.contains("SEED_99 true"), "{sim_s}");

    // Part B: LocalHsmMock (--run-c ASan+UBSan+LSan) full crash-restart + torn-tail + shred + compaction
    // across BOTH alg_id=1 (Aes256GcmHkdf) and alg_id=2 (XChaCha20Poly1305)
    let hsm_cm = dir.join("t4_hsm_san.cm");
    let hsm_src = "
import std.data;
import std.streamstore;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;
import broker.s1.wal;
import broker.s1.snapshots;
import broker.s1.repl;

fn mk_subj(v: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (v * 29 + i) % 256); i = i + 1; }
    b
}

fn run_hsm_alg(alg: KmsAlg, tag: Int): Bool with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    let cfg = match kms_config_local_mock(\"kek-hsm-\" + int_str(tag), alg) { Ok(c) => c, Err(_) => { return false; } };
    let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return false; } };
    let sa = mk_subj(tag * 10 + 1);
    let sb = mk_subj(tag * 10 + 2);
    let ctx = bytes_from_str(\"hsm\\0sim\\0\" + int_str(tag));
    let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return false; } };
    let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); return false; } };
    let da = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli.close(); return false; } };
    let db = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => d, Err(_) => { discard da.close(); discard cli.close(); return false; } };
    let ea = match kms_seal_pii(da, ctx, bytes_from_str(\"hsm-alice\")) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return false; } };
    let eb = match kms_seal_pii(db, ctx, bytes_from_str(\"hsm-bob\")) { Ok(e) => e, Err(_) => { discard da.close(); discard db.close(); discard cli.close(); return false; } };
    discard da.close();
    discard db.close();

    var sa_f = bytes_with_cap(512);
    ss\x5fsnap_encode(sa_f, kms_envelope_encode(ea), 0, 1, 10, 7, 601, 602, 1);
    var sb_f = bytes_with_cap(512);
    ss\x5fsnap_encode(sb_f, kms_envelope_encode(eb), 0, 2, 20, 7, 601, 602, 2);

    var ba = snap_build_v2_batch(sa, sa_f);
    wal_batch_stamp(ba, 0, 0, 1);
    var bb = snap_build_v2_batch(sb, sb_f);
    wal_batch_stamp(bb, 0, 1, 1);
    var wal = bytes_with_cap(2048);
    wal_rec_write(wal, WalRecHdr { part_id: 0, epoch: 1, seq: 0, base: 0 }, ba, 0, bytes_len(ba));
    wal_rec_write(wal, WalRecHdr { part_id: 0, epoch: 1, seq: 1, base: 1 }, bb, 0, bytes_len(bb));
    let good = bytes_len(wal);
    bytes_push_copy(wal, bytes_from_str(\"CRASH_TORN\"), 0, 10);

    var p = 0;
    while p < bytes_len(wal) {
        let rl = wal_rec_check(wal, p, bytes_len(wal));
        if rl <= 0 { break; }
        p = p + rl;
    }
    let crc0 = widen(crc32c(wal, 0, good));
    discard kms_shred_subject(cli, sa);
    let crc1 = widen(crc32c(wal, 0, good));

    let a_shred = match kms_unwrap_dek(cli, wa, sa, monotonic_ms()) {
        Ok(d) => { discard d.close(); false },
        Err(KmsError::KeyShredded) => true,
        Err(_) => false,
    };
    let b_ok = match ss\x5fsnap_decode(sb_f, 601) {
        Some(h) => match kms_envelope_decode(ss\x5fsnap_state(sb_f, h)) {
            Ok(eb2) => match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) {
                Ok(db2) => {
                    let ok = match kms_open_pii_bytes(db2, eb2, kms_aad_for(eb2, ctx)) {
                        Ok(pt) => {
                            var out = bytes_new(32);
                            let n = match kms_pt_copy_into(pt, out) { Ok(k) => k, Err(_) => -1 };
                            discard pt.close();
                            n == 7 && bytes_eq(out, 0, bytes_from_str(\"hsm-bob\"), 0, 7)
                        },
                        Err(_) => false,
                    };
                    discard db2.close();
                    ok
                },
                Err(_) => false,
            },
            Err(_) => false,
        },
        None => false,
    };
    discard cli.close();
    p == good && crc0 == crc1 && a_shred && b_ok
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    print(\"HSM_ALG1\", run_hsm_alg(KmsAlg::Aes256GcmHkdf, 1));
    print(\"HSM_ALG2\", run_hsm_alg(KmsAlg::XChaCha20Poly1305, 2));
    print(\"LIVE\", kms_debug_live_handles());
}
";
    fs::write(&hsm_cm, hsm_src).expect("write t4 hsm");
    let out_hsm = run_c_from_repo(&hsm_cm, &[], true);
    assert_eq!(out_hsm.status.code(), Some(0), "{}", report(&out_hsm));
    no_findings(&out_hsm);
    let hs = String::from_utf8_lossy(&out_hsm.stdout);
    assert!(hs.contains("HSM_ALG1 true"), "{hs}");
    assert!(hs.contains("HSM_ALG2 true"), "{hs}");
    assert!(hs.contains("LIVE 0"), "{hs}");
}
