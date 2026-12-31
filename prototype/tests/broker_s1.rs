//! B-2401 (`broker/s1/`): Multi-Partition Shared WAL, Sparse Indexes & Windowed Recovery.
//! Tests static invariants (S0 provenance, zero timers/sleep, `--lint-deny`), dual-engine unit tests,
//! multi-topic/multi-partition Kafka subset wire protocol (1, 2, 500 partitions), segment rolls,
//! clean.marker fast startup (P-B4), 2 MiB windowed crash recovery with torn-tail truncation (P-B5),
//! and SIGKILL durability trials under both `-O2` and ASan+UBSan+LSan.

mod common;

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
static BENCH_DISK_RW: std::sync::RwLock<()> = std::sync::RwLock::new(());
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    common::private_dir(&repo().join("scratch"), "broker_s1")
}

fn run_caiman(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo());
    for (k, v) in env {
        cmd.env(k, v);
    }
    common::output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn no_sanitizer_findings(stderr: &str) {
    for m in MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn cc_path() -> &'static str {
    "gcc"
}

fn san_cc_flags() -> &'static [&'static str] {
    &["-O1", "-g", "-fsanitize=address,undefined", "-fno-omit-frame-pointer", "-Wall", "-Werror"]
}

fn build_s1_binary(stem: &str, cc_flags: &[&str]) -> PathBuf {
    let dir = scratch();
    let c_path = dir.join(format!("{stem}.c"));
    let emit = run_caiman(
        &["--emit-c", "--lint-deny", "broker/s1/main.cm", "-o", c_path.to_str().unwrap()],
        &[],
        common::scaled(120),
    );
    assert!(emit.status.success(), "--emit-c --lint-deny failed:\n{}", report(&emit));
    let bin = dir.join(stem);
    let mut cc = Command::new(cc_path());
    cc.args(cc_flags)
        .arg("-o")
        .arg(&bin)
        .arg(&c_path)
        .arg("-lm");
    let out = common::output_within(&mut cc, common::scaled(120), "cc broker/s1")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "cc failed:\n{}", report(&out));
    bin
}

#[derive(Debug, Clone, Copy, Default)]
struct S1Stats {
    fdatasync_calls: u64,
    groups_committed: u64,
    batches_committed: u64,
    max_group_size: u64,
}

fn parse_s1_stats(text: &str) -> S1Stats {
    let field = |k: &str| -> u64 {
        text.split(k)
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("missing `{k}` in stats `{text}`"))
    };
    S1Stats {
        fdatasync_calls: field("fdatasync_calls="),
        groups_committed: field("groups_committed="),
        batches_committed: field("batches_committed="),
        max_group_size: field("max_group_size="),
    }
}

struct S1Proc {
    child: Option<Child>,
    port: u16,
    stderr_rx: Option<mpsc::Receiver<String>>,
    ready_line: String,
    startup_ms: f64,
}

impl S1Proc {
    fn start(
        bin: &Path,
        data_dir: &Path,
        policy: &str,
        topics_spec: &str,
        roll_bytes: Option<usize>,
        sanitized: bool,
    ) -> Self {
        Self::start_with_fault(bin, data_dir, policy, topics_spec, roll_bytes, "", sanitized)
    }

    fn start_with_fault(
        bin: &Path,
        data_dir: &Path,
        policy: &str,
        topics_spec: &str,
        roll_bytes: Option<usize>,
        fault_mode: &str,
        sanitized: bool,
    ) -> Self {
        fs::create_dir_all(data_dir).expect("create data_dir");
        let port = common::free_ports(1)[0];
        let mut cmd = Command::new(bin);
        cmd.arg(data_dir)
            .arg(port.to_string())
            .arg(policy)
            .arg("0")
            .arg(topics_spec);
        if let Some(rb) = roll_bytes {
            cmd.arg(rb.to_string());
        } else if !fault_mode.is_empty() {
            cmd.arg("0");
        }
        if !fault_mode.is_empty() {
            cmd.arg(fault_mode);
        }
        Self::spawn_proc(cmd, port, sanitized)
    }

    fn start_cluster_node(
        bin: &Path,
        data_dir: &Path,
        policy: &str,
        topics_spec: &str,
        node_id: usize,
        repl_port: u16,
        peer_ports: &[u16; 3],
        init_leader: &str,
        sanitized: bool,
    ) -> Self {
        fs::create_dir_all(data_dir).expect("create data_dir");
        let port = common::free_ports(1)[0];
        let peers_arg = format!("{},{},{}", peer_ports[0], peer_ports[1], peer_ports[2]);
        let mut cmd = Command::new(bin);
        cmd.arg(data_dir)
            .arg(port.to_string())
            .arg(policy)
            .arg("0")
            .arg(topics_spec)
            .arg("0")
            .arg("")
            .arg(node_id.to_string())
            .arg(repl_port.to_string())
            .arg(peers_arg)
            .arg(init_leader);
        Self::spawn_proc(cmd, port, sanitized)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_lease_node(
        bin: &Path,
        data_dir: &Path,
        policy: &str,
        topics_spec: &str,
        node_id: usize,
        client_port: u16,
        client_peers: &[u16; 3],
        repl_port: u16,
        repl_peers: &[u16; 3],
        lease_port: u16,
        lease_peers: &[u16; 3],
        sanitized: bool,
    ) -> Self {
        fs::create_dir_all(data_dir).expect("create data_dir");
        let r_arg = format!("{},{},{}", repl_peers[0], repl_peers[1], repl_peers[2]);
        let l_arg = format!("{},{},{}", lease_peers[0], lease_peers[1], lease_peers[2]);
        let c_arg = format!("{},{},{}", client_peers[0], client_peers[1], client_peers[2]);
        let mut cmd = Command::new(bin);
        cmd.arg(data_dir)
            .arg(client_port.to_string())
            .arg(policy)
            .arg("0")
            .arg(topics_spec)
            .arg("0")
            .arg("")
            .arg(node_id.to_string())
            .arg(repl_port.to_string())
            .arg(r_arg)
            .arg("none")
            .arg(lease_port.to_string())
            .arg(l_arg)
            .arg(c_arg);
        Self::spawn_proc(cmd, client_port, sanitized)
    }

    fn spawn_proc(mut cmd: Command, port: u16, sanitized: bool) -> Self {
        if sanitized {
            cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let t0 = Instant::now();
        let mut child = common::spawn_locked(&mut cmd).expect("spawn broker_s1");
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
        let (tx_err, recv_err) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut r = stderr;
            let mut s = String::new();
            let _ = r.read_to_string(&mut s);
            let _ = tx_err.send(s);
        });

        let ready_line = match rx_out.recv_timeout(common::scaled(30)) {
            Ok(l) if l.starts_with("READY") => l,
            Ok(l) => {
                let _ = child.kill();
                let _ = child.wait();
                let err = recv_err.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
                panic!("unexpected first stdout line `{l}`\nstderr: {err}");
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let err = recv_err.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
                panic!("timed out waiting for READY\nstderr: {err}");
            }
        };
        let startup_ms = t0.elapsed().as_secs_f64() * 1000.0;

        Self {
            child: Some(child),
            port,
            stderr_rx: Some(recv_err),
            ready_line,
            startup_ms,
        }
    }

    fn clean_shutdown(self) -> String {
        self.clean_shutdown_with_stats().0
    }

    fn clean_shutdown_with_stats(mut self) -> (String, S1Stats) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).expect("connect for clean shutdown");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let req = build_kafka_frame(32000, 0, 999, b"CMSTOP01");
        s.write_all(&req).expect("write shutdown");
        let resp = read_kafka_frame(&mut s).expect("read shutdown ack");
        assert!(resp.len() >= 6 && &resp[4..6] == b"OK", "bad shutdown reply: {:?}", resp);
        let reply_str = String::from_utf8_lossy(&resp[4..]).to_string();
        let stats = parse_s1_stats(&reply_str);
        drop(s);

        let mut child = self.child.take().unwrap();
        let status = child.wait().expect("wait clean exit");
        assert!(status.success(), "clean shutdown exited {:?}", status.code());
        let err = self
            .stderr_rx
            .take()
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(5)).ok())
            .unwrap_or_default();
        no_sanitizer_findings(&err);
        (err, stats)
    }

    fn sigkill(mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for S1Proc {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

// ---------- Minimal Kafka wire helpers (independent Rust oracle) ----------

fn crc32c(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        let mut i = 0u32;
        while i < 256 {
            let mut c = i;
            let mut k = 0;
            while k < 8 {
                let mask = (c & 1).wrapping_neg();
                c = (c >> 1) ^ (0x82F6_3B78u32 & mask);
                k += 1;
            }
            t[i as usize] = c;
            i += 1;
        }
        t
    });
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = (crc >> 8) ^ table[((crc ^ b as u32) & 0xFF) as usize];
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

fn build_v2_batch_idemp(
    base_offset: i64,
    leader_epoch: i32,
    producer_id: i64,
    producer_epoch: i16,
    base_seq: i32,
    records: &[(&[u8], &[u8])],
) -> Vec<u8> {
    assert!(!records.is_empty());
    let mut recs = Vec::new();
    for (idx, (k, v)) in records.iter().enumerate() {
        let mut r = Vec::new();
        r.push(0);
        push_varint_zigzag(&mut r, 0);
        push_varint_zigzag(&mut r, idx as i64);
        if k.is_empty() {
            push_varint_zigzag(&mut r, -1);
        } else {
            push_varint_zigzag(&mut r, k.len() as i64);
            r.extend_from_slice(k);
        }
        push_varint_zigzag(&mut r, v.len() as i64);
        r.extend_from_slice(v);
        push_varint_zigzag(&mut r, 0);
        push_varint_zigzag(&mut recs, r.len() as i64);
        recs.extend_from_slice(&r);
    }

    let body_after_crc_len = 2 + 4 + 2 + 8 + 8 + 8 + 2 + 4 + 4 + recs.len();
    let mut tail = Vec::with_capacity(body_after_crc_len);
    tail.extend_from_slice(&0i16.to_be_bytes());
    tail.extend_from_slice(&((records.len() - 1) as i32).to_be_bytes());
    tail.extend_from_slice(&1000i64.to_be_bytes());
    tail.extend_from_slice(&1000i64.to_be_bytes());
    tail.extend_from_slice(&producer_id.to_be_bytes());
    tail.extend_from_slice(&producer_epoch.to_be_bytes());
    tail.extend_from_slice(&base_seq.to_be_bytes());
    tail.extend_from_slice(&(records.len() as i32).to_be_bytes());
    tail.extend_from_slice(&recs);

    let crc = crc32c(&tail);
    let batch_len = (4 + 1 + 4 + tail.len()) as i32;

    let mut out = Vec::with_capacity(12 + batch_len as usize);
    out.extend_from_slice(&base_offset.to_be_bytes());
    out.extend_from_slice(&batch_len.to_be_bytes());
    out.extend_from_slice(&leader_epoch.to_be_bytes());
    out.push(2u8);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&tail);
    out
}

fn build_v2_batch(base_offset: i64, leader_epoch: i32, records: &[(&[u8], &[u8])]) -> Vec<u8> {
    build_v2_batch_idemp(base_offset, leader_epoch, -1, -1, -1, records)
}

fn build_kafka_frame(api: i16, ver: i16, corr: i32, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    let total = 2 + 2 + 4 + 2 + body.len();
    frame.extend_from_slice(&(total as i32).to_be_bytes());
    frame.extend_from_slice(&api.to_be_bytes());
    frame.extend_from_slice(&ver.to_be_bytes());
    frame.extend_from_slice(&corr.to_be_bytes());
    frame.extend_from_slice(&(-1i16).to_be_bytes()); // null client_id
    frame.extend_from_slice(body);
    frame
}

fn read_kafka_frame(s: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    s.read_exact(&mut len_buf)?;
    let n = i32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; n];
    s.read_exact(&mut buf)?;
    Ok(buf)
}

fn req_metadata(corr: i32, topics: Option<&[&str]>) -> Vec<u8> {
    let mut body = Vec::new();
    match topics {
        None => body.extend_from_slice(&(-1i32).to_be_bytes()),
        Some(ts) => {
            body.extend_from_slice(&(ts.len() as i32).to_be_bytes());
            for t in ts {
                body.extend_from_slice(&(t.len() as i16).to_be_bytes());
                body.extend_from_slice(t.as_bytes());
            }
        }
    }
    build_kafka_frame(3, 1, corr, &body)
}

fn req_produce(corr: i32, acks: i16, topic: &str, part: i32, batch: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(-1i16).to_be_bytes()); // transactional_id = null
    body.extend_from_slice(&acks.to_be_bytes());
    body.extend_from_slice(&5000i32.to_be_bytes()); // timeout_ms
    body.extend_from_slice(&1i32.to_be_bytes()); // 1 topic
    body.extend_from_slice(&(topic.len() as i16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(&1i32.to_be_bytes()); // 1 partition
    body.extend_from_slice(&part.to_be_bytes());
    body.extend_from_slice(&(batch.len() as i32).to_be_bytes());
    body.extend_from_slice(batch);
    build_kafka_frame(0, 3, corr, &body)
}

fn req_fetch(corr: i32, topic: &str, part: i32, offset: i64, max_bytes: i32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(-1i32).to_be_bytes()); // replica_id
    body.extend_from_slice(&0i32.to_be_bytes()); // max_wait_ms
    body.extend_from_slice(&1i32.to_be_bytes()); // min_bytes
    body.extend_from_slice(&max_bytes.to_be_bytes()); // max_bytes
    body.push(0); // isolation_level
    body.extend_from_slice(&1i32.to_be_bytes()); // 1 topic
    body.extend_from_slice(&(topic.len() as i16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(&1i32.to_be_bytes()); // 1 partition
    body.extend_from_slice(&part.to_be_bytes());
    body.extend_from_slice(&offset.to_be_bytes());
    body.extend_from_slice(&max_bytes.to_be_bytes());
    build_kafka_frame(1, 4, corr, &body)
}

fn parse_produce_resp(resp: &[u8]) -> (i32, i16, i64) {
    let corr = i32::from_be_bytes(resp[0..4].try_into().unwrap());
    let mut p = 4;
    let nt = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    assert_eq!(nt, 1);
    p += 4;
    let nl = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap()) as usize;
    p += 2 + nl;
    let np = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    assert_eq!(np, 1);
    p += 4;
    let _part = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    let err = i16::from_be_bytes(resp[p + 4..p + 6].try_into().unwrap());
    let base = i64::from_be_bytes(resp[p + 6..p + 14].try_into().unwrap());
    (corr, err, base)
}

fn parse_fetch_resp(resp: &[u8]) -> (i32, i16, i64, Vec<u8>) {
    let corr = i32::from_be_bytes(resp[0..4].try_into().unwrap());
    let mut p = 8; // corr + throttle
    let nt = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    assert_eq!(nt, 1);
    p += 4;
    let nl = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap()) as usize;
    p += 2 + nl;
    let np = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    assert_eq!(np, 1);
    p += 4;
    let _part = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    let err = i16::from_be_bytes(resp[p + 4..p + 6].try_into().unwrap());
    let hw = i64::from_be_bytes(resp[p + 6..p + 14].try_into().unwrap());
    let rlen = i32::from_be_bytes(resp[p + 26..p + 30].try_into().unwrap());
    let data = if rlen > 0 {
        resp[p + 30..p + 30 + rlen as usize].to_vec()
    } else {
        Vec::new()
    };
    (corr, err, hw, data)
}

fn parse_metadata_resp(resp: &[u8]) -> Vec<(i16, String, Vec<i32>)> {
    let mut p = 4; // skip corr
    let nb = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    p += 4;
    for _ in 0..nb {
        p += 4; // node_id
        let hl = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap()) as usize;
        p += 2 + hl + 4 + 2; // host + port + rack(-1)
    }
    p += 4; // controller_id
    let nt = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    p += 4;
    let mut topics = Vec::new();
    for _ in 0..nt {
        let err = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap());
        let nl = i16::from_be_bytes(resp[p + 2..p + 4].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&resp[p + 4..p + 4 + nl]).to_string();
        p += 4 + nl + 1; // + is_internal
        let np = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
        p += 4;
        let mut parts = Vec::new();
        for _ in 0..np {
            let _perr = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap());
            let pid = i32::from_be_bytes(resp[p + 2..p + 6].try_into().unwrap());
            p += 6 + 4; // + leader
            let nr = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()) as usize;
            p += 4 + nr * 4;
            let ni = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()) as usize;
            p += 4 + ni * 4;
            parts.push(pid);
        }
        topics.push((err, name, parts));
    }
    topics
}

#[allow(clippy::type_complexity)]
fn parse_metadata_full(resp: &[u8]) -> (Vec<(i32, String, u16)>, Vec<(i16, String, Vec<(i32, i32, Vec<i32>, Vec<i32>)>)>) {
    let mut p = 4;
    let nb = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    p += 4;
    let mut brokers = Vec::new();
    for _ in 0..nb {
        let nid = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
        let hl = i16::from_be_bytes(resp[p + 4..p + 6].try_into().unwrap()) as usize;
        let host = String::from_utf8_lossy(&resp[p + 6..p + 6 + hl]).to_string();
        let port = i32::from_be_bytes(resp[p + 6 + hl..p + 10 + hl].try_into().unwrap()) as u16;
        p += 6 + hl + 4 + 2;
        brokers.push((nid, host, port));
    }
    p += 4;
    let nt = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
    p += 4;
    let mut topics = Vec::new();
    for _ in 0..nt {
        let err = i16::from_be_bytes(resp[p..p + 2].try_into().unwrap());
        let nl = i16::from_be_bytes(resp[p + 2..p + 4].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&resp[p + 4..p + 4 + nl]).to_string();
        p += 4 + nl + 1;
        let np = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap());
        p += 4;
        let mut parts = Vec::new();
        for _ in 0..np {
            let pid = i32::from_be_bytes(resp[p + 2..p + 6].try_into().unwrap());
            let leader = i32::from_be_bytes(resp[p + 6..p + 10].try_into().unwrap());
            p += 10;
            let nr = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()) as usize;
            p += 4;
            let mut replicas = Vec::with_capacity(nr);
            for _ in 0..nr {
                replicas.push(i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()));
                p += 4;
            }
            let ni = i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()) as usize;
            p += 4;
            let mut isr = Vec::with_capacity(ni);
            for _ in 0..ni {
                isr.push(i32::from_be_bytes(resp[p..p + 4].try_into().unwrap()));
                p += 4;
            }
            parts.push((pid, leader, replicas, isr));
        }
        topics.push((err, name, parts));
    }
    (brokers, topics)
}

fn extract_batch_base_offsets(buf: &[u8]) -> Vec<(i64, i32, usize)> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 12 <= buf.len() {
        let base = i64::from_be_bytes(buf[p..p + 8].try_into().unwrap());
        let blen = i32::from_be_bytes(buf[p + 8..p + 12].try_into().unwrap()) as usize;
        let total = 12 + blen;
        assert!(p + total <= buf.len(), "truncated fetched batch");
        let leader_epoch = i32::from_be_bytes(buf[p + 12..p + 16].try_into().unwrap());
        let stored_crc = u32::from_be_bytes(buf[p + 17..p + 21].try_into().unwrap());
        assert_eq!(crc32c(&buf[p + 21..p + total]), stored_crc, "bad fetched batch CRC");
        out.push((base, leader_epoch, total));
        p += total;
    }
    assert_eq!(p, buf.len());
    out
}

// ---------- Tests ----------

#[test]
fn t1_static_provenance_no_timers_and_lint_deny() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    // 1. S0 provenance: broker/broker.cm & broker/broker_std.cm untouched
    let diff = Command::new("git")
        .current_dir(repo())
        .args(["diff", "--", "broker/broker.cm", "broker/broker_std.cm"])
        .output()
        .expect("git diff");
    assert!(diff.status.success());
    assert!(
        diff.stdout.is_empty(),
        "broker/broker.cm or broker/broker_std.cm modified:\n{}",
        String::from_utf8_lossy(&diff.stdout)
    );

    // 2. Zero timers / sleeps / test_clock_advance in broker/s1/*.cm
    let s1_dir = repo().join("broker/s1");
    let toml = fs::read_to_string(s1_dir.join("caiman.toml")).expect("broker/s1/caiman.toml");
    assert!(toml.contains("package = \"broker_s1\""));
    assert!(toml.contains("layer = 3"));
    assert!(toml.contains("exposes = [\"*\"]"));
    for file in ["wal.cm", "index.cm", "recovery.cm", "commit.cm", "fencing.cm", "snapshots.cm", "repl.cm", "election.cm", "sim.cm", "main.cm"] {
        let txt = fs::read_to_string(s1_dir.join(file)).unwrap_or_else(|e| panic!("read {file}: {e}"));
        for forbidden in ["sleep", "timer", "test_clock_advance"] {
            assert!(
                !txt.contains(forbidden),
                "forbidden token `{forbidden}` in broker/s1/{file}"
            );
        }
        assert!(
            !txt.contains("pub struct") && !txt.contains("pub enum"),
            "`pub` on struct/enum in broker/s1/{file}"
        );
    }

    // 3. --lint-deny passes on main.cm
    let c_out = scratch().join("lint_check.c");
    let emit = run_caiman(
        &["--emit-c", "--lint-deny", "broker/s1/main.cm", "-o", c_out.to_str().unwrap()],
        &[],
        common::scaled(120),
    );
    assert!(emit.status.success(), "--emit-c --lint-deny failed:\n{}", report(&emit));
}

#[test]
fn t2_dual_engine_module_tests_and_sanitized_c() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    for file in [
        "broker/s1/wal.cm",
        "broker/s1/index.cm",
        "broker/s1/recovery.cm",
        "broker/s1/commit.cm",
        "broker/s1/fencing.cm",
        "broker/s1/snapshots.cm",
        "broker/s1/repl.cm",
        "broker/s1/election.cm",
        "broker/s1/sim.cm",
        "broker/s1/main.cm",
    ] {
        let both = run_caiman(
            &["test", "--engine", "both", file],
            &[("CAIMAN_LINT", "deny")],
            common::scaled(300),
        );
        assert!(both.status.success(), "dual-engine test failed on {file}:\n{}", report(&both));
        let so = String::from_utf8_lossy(&both.stdout);
        assert!(
            so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
            "unexpected summary on {file}:\n{}",
            report(&both)
        );

        let san = run_caiman(
            &["test", "--engine", "c", "--sanitize", file],
            &[("CAIMAN_LINT", "deny"), ("ASAN_OPTIONS", "detect_leaks=1")],
            common::scaled(300),
        );
        assert!(san.status.success(), "sanitized C test failed on {file}:\n{}", report(&san));
        no_sanitizer_findings(&String::from_utf8_lossy(&san.stderr));
    }
}

#[test]
fn t3_multi_partition_wire_1_2_500_o2_and_sanitized() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        // A. 1 partition ("events:1"): ApiVersions, Metadata, Produce acks=-1/1/0, Fetch, error 3
        {
            let dir = scratch().join(format!("p1_{label}"));
            let _ = fs::remove_dir_all(&dir);
            let proc = S1Proc::start(bin, &dir, "fsync", "events:1", None, sanitized);
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            // ApiVersions v0
            s.write_all(&build_kafka_frame(18, 0, 1, &[])).unwrap();
            let av = read_kafka_frame(&mut s).unwrap();
            assert_eq!(i32::from_be_bytes(av[0..4].try_into().unwrap()), 1);
            assert_eq!(i16::from_be_bytes(av[4..6].try_into().unwrap()), 0);

            // Metadata (-1 all) and unknown topic
            s.write_all(&req_metadata(2, None)).unwrap();
            let md = parse_metadata_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(md.len(), 1);
            assert_eq!(md[0].0, 0);
            assert_eq!(md[0].1, "events");
            assert_eq!(md[0].2, vec![0]);

            s.write_all(&req_metadata(3, Some(&["no_such_topic"]))).unwrap();
            let md_bad = parse_metadata_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(md_bad[0].0, 3);

            // Produce acks=-1 and acks=1
            let b1 = build_v2_batch(0, 0, &[(b"k1", b"val1"), (b"k2", b"val2")]);
            s.write_all(&req_produce(4, -1, "events", 0, &b1)).unwrap();
            let (c, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((c, err, base), (4, 0, 0));

            let b2 = build_v2_batch(0, 0, &[(b"k3", b"val3")]);
            s.write_all(&req_produce(5, 1, "events", 0, &b2)).unwrap();
            let (c, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((c, err, base), (5, 0, 2));

            // Produce unknown topic / partition -> error 3
            s.write_all(&req_produce(6, -1, "events", 1, &b2)).unwrap();
            let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 3);

            // Fetch v4 from 0
            s.write_all(&req_fetch(7, "events", 0, 0, 65536)).unwrap();
            let (c, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((c, err, hw), (7, 0, 3));
            let batches = extract_batch_base_offsets(&data);
            assert_eq!(batches.len(), 2);
            assert_eq!(batches[0].0, 0);
            assert_eq!(batches[1].0, 2);

            // Fetch unknown partition -> error 3
            s.write_all(&req_fetch(8, "missing", 0, 0, 65536)).unwrap();
            let (_, err, _, _) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 3);

            // Produce acks=0 -> refused (connection closed, no reply)
            let mut s0 = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s0.write_all(&req_produce(9, 0, "events", 0, &b2)).unwrap();
            let mut tmp = [0u8; 4];
            assert!(s0.read_exact(&mut tmp).is_err(), "acks=0 must be refused without reply");

            drop(s);
            proc.clean_shutdown();
        }

        // B. 2 partitions ("events:2"): interleaved shared WAL isolation
        {
            let dir = scratch().join(format!("p2_{label}"));
            let _ = fs::remove_dir_all(&dir);
            let proc = S1Proc::start(bin, &dir, "fsync", "events:2", None, sanitized);
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            for round in 0..5 {
                let b0 = build_v2_batch(0, 0, &[(b"", format!("p0-{round}").as_bytes())]);
                let b1 = build_v2_batch(0, 0, &[(b"", format!("p1-{round}").as_bytes()), (b"", b"extra")]);
                s.write_all(&req_produce(10 + round * 2, -1, "events", 0, &b0)).unwrap();
                let (_, e0, o0) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!((e0, o0), (0, round as i64));

                s.write_all(&req_produce(11 + round * 2, -1, "events", 1, &b1)).unwrap();
                let (_, e1, o1) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!((e1, o1), (0, (round * 2) as i64));
            }

            s.write_all(&req_fetch(100, "events", 0, 0, 65536)).unwrap();
            let (_, e0, hw0, d0) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((e0, hw0), (0, 5));
            let b0s = extract_batch_base_offsets(&d0);
            assert_eq!(b0s.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);

            s.write_all(&req_fetch(101, "events", 1, 0, 65536)).unwrap();
            let (_, e1, hw1, d1) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((e1, hw1), (0, 10));
            let b1s = extract_batch_base_offsets(&d1);
            assert_eq!(b1s.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 2, 4, 6, 8]);

            drop(s);
            proc.clean_shutdown();
        }

        // C. 500 partitions ("t0:250,t1:250")
        {
            let dir = scratch().join(format!("p500_{label}"));
            let _ = fs::remove_dir_all(&dir);
            let proc = S1Proc::start(bin, &dir, "none", "t0:250,t1:250", None, sanitized);
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();

            s.write_all(&req_metadata(1, None)).unwrap();
            let md = parse_metadata_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(md.len(), 2);
            assert_eq!(md[0].1, "t0");
            assert_eq!(md[0].2.len(), 250);
            assert_eq!(md[1].1, "t1");
            assert_eq!(md[1].2.len(), 250);

            for (topic, part) in [("t0", 0), ("t0", 127), ("t0", 249), ("t1", 0), ("t1", 128), ("t1", 249)] {
                let batch = build_v2_batch(0, 0, &[(b"k", format!("{topic}/{part}").as_bytes())]);
                s.write_all(&req_produce(2, -1, topic, part, &batch)).unwrap();
                let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!((err, base), (0, 0));

                s.write_all(&req_fetch(3, topic, part, 0, 65536)).unwrap();
                let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!((ferr, hw), (0, 1));
                assert!(!fdata.is_empty());
            }

            s.write_all(&req_produce(4, -1, "t0", 250, &build_v2_batch(0, 0, &[(b"k", b"v")]))).unwrap();
            let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 3);

            drop(s);
            proc.clean_shutdown();
        }
    }
}

#[test]
fn t4_segment_roll_clean_marker_p_b4_and_crash_recovery_p_b5() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_rec_o2", &["-O2", "-Wall", "-Werror"]);

    // 1. Segment roll at 2048 bytes + clean.marker fast startup (P-B4)
    let dir = scratch().join("roll_and_clean");
    let _ = fs::remove_dir_all(&dir);
    {
        let proc = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(2048), false);
        let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        let payload = vec![b'x'; 512];
        for i in 0..16 {
            let p = i % 2;
            let b = build_v2_batch(0, 0, &[(b"k", &payload)]);
            s.write_all(&req_produce(i + 1, -1, "events", p, &b)).unwrap();
            let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((err, base), (0, (i / 2) as i64));
        }
        drop(s);
        proc.clean_shutdown();
    }

    // Multiple rolled WAL segments + clean.marker + checkpoint.meta must exist
    let wal_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("wal-") && n.ends_with(".log"))
        .collect();
    assert!(wal_files.len() >= 4, "expected >= 4 rolled WAL segments, got {:?}", wal_files);
    assert!(dir.join("clean.marker").exists(), "clean.marker missing after clean shutdown");
    assert!(dir.join("checkpoint.meta").exists(), "checkpoint.meta missing after clean shutdown");

    // Clean restart (P-B4): skips WAL scan, unlinks clean.marker, serves Fetch from offset 0 across all segments
    let proc2 = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(2048), false);
    eprintln!("P-B4 measured clean startup_ms={:.2} ms (budget < 10 ms on quiet host): {}", proc2.startup_ms, proc2.ready_line.trim());
    assert!(!dir.join("clean.marker").exists(), "clean.marker must be unlinked on startup");
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc2.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        for p in 0..2 {
            s.write_all(&req_fetch(10 + p, "events", p, 0, 1_048_576)).unwrap();
            let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((err, hw), (0, 8));
            let offs = extract_batch_base_offsets(&data);
            assert_eq!(offs.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5, 6, 7]);
        }
    }
    // SIGKILL mid-flight after appending a torn tail & corrupt trailing segment
    proc2.sigkill();
    assert!(!dir.join("clean.marker").exists());

    // Append torn bytes to the last WAL segment + create a bogus empty/corrupt trailing segment
    let mut sorted_wals = wal_files.clone();
    sorted_wals.sort();
    let last_wal_path = dir.join(sorted_wals.last().unwrap());
    let orig_len = fs::metadata(&last_wal_path).unwrap().len();
    {
        let mut f = OpenOptions::new().append(true).open(&last_wal_path).unwrap();
        f.write_all(&[0x00, 0x00, 0x02, 0x00, 0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4]).unwrap();
        f.sync_all().unwrap();
    }
    let torn_trailing = dir.join("wal-00000000000099999999.log");
    fs::write(&torn_trailing, b"torn").unwrap();

    // Crash recovery restart: must truncate torn tail back to orig_len and unlink torn_trailing
    let proc3 = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(2048), false);
    assert_eq!(fs::metadata(&last_wal_path).unwrap().len(), orig_len, "torn tail not truncated");
    assert!(!torn_trailing.exists(), "torn trailing segment not removed");
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc3.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let b = build_v2_batch(0, 0, &[(b"after", b"recovery")]);
        s.write_all(&req_produce(50, -1, "events", 0, &b)).unwrap();
        let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((err, base), (0, 8));

        s.write_all(&req_fetch(51, "events", 0, 0, 1_048_576)).unwrap();
        let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((err, hw), (0, 9));
        let offs = extract_batch_base_offsets(&data);
        assert_eq!(offs.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }
    proc3.clean_shutdown();
}

#[test]
fn t5_sigkill_kill_trials_and_64mib_windowed_recovery_p_b5() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_kill_o2", &["-O2", "-Wall", "-Werror"]);

    // Part A: 3 SIGKILL kill-trials verifying 100% of acknowledged records survive
    let dir = scratch().join("kill_trials");
    let _ = fs::remove_dir_all(&dir);
    let mut acked_count: i64 = 0;

    for trial in 0..3 {
        let proc = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
        let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        // Verify all previously acknowledged records are readable at exact offsets
        if acked_count > 0 {
            s.write_all(&req_fetch(1, "events", 0, 0, 4 * 1024 * 1024)).unwrap();
            let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 0);
            assert!(hw >= acked_count, "trial {trial}: hw={hw} < acked={acked_count}");
            let offs = extract_batch_base_offsets(&data);
            let recovered = offs.len() as i64;
            assert!(
                recovered == acked_count || recovered == acked_count + 1,
                "trial {trial}: recovered={recovered}, expected {acked_count} or {}",
                acked_count + 1
            );
            for (i, (off, _, _)) in offs.iter().enumerate() {
                assert_eq!(*off, i as i64);
            }
            acked_count = recovered;
        }

        // Produce 20 acked batches
        for k in 0..20 {
            let b = build_v2_batch(0, 0, &[(b"k", format!("trial{trial}-{k}").as_bytes())]);
            s.write_all(&req_produce(10 + k, -1, "events", 0, &b)).unwrap();
            let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 0);
            assert_eq!(base, acked_count);
            acked_count += 1;
        }
        // Start one unacknowledged write and immediately SIGKILL
        let b_unacked = build_v2_batch(0, 0, &[(b"k", b"maybe-unacked")]);
        let _ = s.write_all(&req_produce(99, -1, "events", 0, &b_unacked));
        proc.sigkill();
    }

    // Final recovery check after all 3 SIGKILLs
    let proc = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
    let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(&req_fetch(1, "events", 0, 0, 4 * 1024 * 1024)).unwrap();
    let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
    assert_eq!(err, 0);
    assert!(hw >= acked_count);
    let offs = extract_batch_base_offsets(&data);
    assert!(offs.len() as i64 >= acked_count);
    drop(s);
    proc.clean_shutdown();

    // Part B: 64 MiB WAL windowed recovery measurement (P-B5)
    let dir64 = scratch().join("rec_64mib");
    let _ = fs::remove_dir_all(&dir64);
    let proc64 = S1Proc::start(&bin_o2, &dir64, "none", "events:1", None, false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc64.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let big_payload = vec![b'A'; 65536];
        let mut written = 0usize;
        let mut seq = 1i32;
        while written < 64 * 1024 * 1024 {
            let b = build_v2_batch(0, 0, &[(b"k", &big_payload)]);
            written += 36 + b.len();
            s.write_all(&req_produce(seq, -1, "events", 0, &b)).unwrap();
            let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 0);
            seq += 1;
        }
    }
    proc64.sigkill(); // Force full 2 MiB windowed crash recovery on 64 MiB WAL (no clean.marker)
    let _ = fs::remove_file(dir64.join("clean.marker"));

    let proc64_rec = S1Proc::start(&bin_o2, &dir64, "fsync", "events:1", None, false);
    eprintln!("P-B5 measured 64 MiB crash recovery startup_ms={:.2} ms (budget < 250 ms): {}", proc64_rec.startup_ms, proc64_rec.ready_line.trim());
    proc64_rec.clean_shutdown();
}

fn build_s0_baseline_binary() -> PathBuf {
    let dir = scratch();
    let c_path = dir.join("s0_std.c");
    let emit = run_caiman(
        &["--emit-c", "broker/broker_std.cm", "-o", c_path.to_str().unwrap()],
        &[],
        common::scaled(120),
    );
    assert!(emit.status.success(), "s0 --emit-c failed:\n{}", report(&emit));
    let bin = dir.join("s0_std_bin");
    let mut cc = Command::new(cc_path());
    cc.args(["-O2", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c_path)
        .arg("-lm");
    let out = common::output_within(&mut cc, common::scaled(120), "cc broker_std")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "cc s0 failed:\n{}", report(&out));
    bin
}

#[test]
fn t6_b2407_n1_latency_and_1024_producer_burst() {
    let _bench_guard = BENCH_DISK_RW.write().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_gc_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_s0 = build_s0_baseline_binary();

    // (a) N=1 latency: 1 producer, 1 request at a time vs S0 1-sync-per-request baseline
    let s0_dir = scratch().join("n1_s0");
    let _ = fs::remove_dir_all(&s0_dir);
    fs::create_dir_all(&s0_dir).unwrap();
    let s0_port = common::free_ports(1)[0];
    let mut s0_cmd = Command::new(&bin_s0);
    s0_cmd
        .arg(s0_dir.join("00000000000000000000.log"))
        .arg(s0_port.to_string())
        .arg("fsync")
        .arg("5")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut s0_child = common::spawn_locked(&mut s0_cmd).expect("spawn s0");
    {
        let stdout = s0_child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            let _ = tx.send(line);
        });
        let ready = rx.recv_timeout(common::scaled(20)).expect("s0 ready");
        assert!(ready.starts_with("READY"));
    }

    let mut s0_lats = Vec::with_capacity(100);
    {
        let mut s = TcpStream::connect(("127.0.0.1", s0_port)).unwrap();
        s.set_nodelay(true).unwrap();
        for i in 0..100 {
            let b = build_v2_batch(0, 0, &[(b"k", b"payload-n1")]);
            let t0 = Instant::now();
            s.write_all(&req_produce(i + 1, -1, "events", 0, &b)).unwrap();
            let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err, 0);
            s0_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let _ = s0_child.kill();
    let _ = s0_child.wait();

    let s1_dir = scratch().join("n1_s1");
    let _ = fs::remove_dir_all(&s1_dir);
    let proc1 = S1Proc::start(&bin_o2, &s1_dir, "fsync", "events:1", None, false);
    let mut s1_lats = Vec::with_capacity(100);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc1.port)).unwrap();
        s.set_nodelay(true).unwrap();
        for i in 0..100 {
            let b = build_v2_batch(0, 0, &[(b"k", b"payload-n1")]);
            let t0 = Instant::now();
            s.write_all(&req_produce(i + 1, -1, "events", 0, &b)).unwrap();
            let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((err, base), (0, i as i64));
            s1_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let (_, n1_stats) = proc1.clean_shutdown_with_stats();
    s0_lats.sort_by(|a, b| a.total_cmp(b));
    s1_lats.sort_by(|a, b| a.total_cmp(b));
    let s0_p50 = s0_lats[50];
    let s0_p99 = s0_lats[99];
    let s1_p50 = s1_lats[50];
    let s1_p99 = s1_lats[99];
    eprintln!(
        "P-B1 N=1 latency: S0 p50={s0_p50:.3}ms p99={s0_p99:.3}ms vs S1 p50={s1_p50:.3}ms p99={s1_p99:.3}ms; stats={n1_stats:?}"
    );
    assert_eq!(n1_stats.batches_committed, 100);
    assert_eq!(n1_stats.groups_committed, 100);
    assert_eq!(n1_stats.max_group_size, 1);
    assert_eq!(n1_stats.fdatasync_calls, 100);
    // Zero-timer group commit must add no artificial delay beyond host fsync/OS noise
    assert!(
        s1_p50 <= s0_p50 * 2.0 + 1.0 && s1_p99 <= s0_p99 * 2.5 + 2.0,
        "S1 N=1 added unexpected latency: s0=({s0_p50:.3},{s0_p99:.3}) s1=({s1_p50:.3},{s1_p99:.3})"
    );

    // (b) 1,024-request concurrent burst across 128 concurrent connections (x 8 rounds = 1,024 requests)
    let burst_dir = scratch().join("burst_1024");
    let _ = fs::remove_dir_all(&burst_dir);
    let proc_b = S1Proc::start(&bin_o2, &burst_dir, "fsync", "events:4", None, false);
    let port = proc_b.port;
    let conns = 128usize;
    let rounds = 8usize;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(conns));
    let mut handles = Vec::with_capacity(conns);
    for tid in 0..conns {
        let bar = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect burst");
            s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            s.set_nodelay(true).unwrap();
            bar.wait();
            let part = (tid % 4) as i32;
            let mut bases = Vec::with_capacity(rounds);
            for r in 0..rounds {
                let b = build_v2_batch(0, 0, &[(b"k", format!("t{tid}-r{r}").as_bytes())]);
                s.write_all(&req_produce((r + 1) as i32, -1, "events", part, &b))
                    .unwrap();
                let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!(err, 0);
                bases.push((part, base));
            }
            bases
        }));
    }
    let mut by_part: [Vec<i64>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for h in handles {
        for (p, base) in h.join().unwrap() {
            by_part[p as usize].push(base);
        }
    }
    for (p, vec) in by_part.iter_mut().enumerate() {
        vec.sort();
        assert_eq!(vec.len(), 256, "partition {p} missing acked writes");
        for (idx, off) in vec.iter().enumerate() {
            assert_eq!(*off, idx as i64, "gap or duplicate offset on partition {p}");
        }
    }

    // Verify all 1,024 records are readable via Fetch
    {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        for p in 0..4 {
            s.write_all(&req_fetch(100 + p, "events", p, 0, 4 * 1024 * 1024)).unwrap();
            let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((err, hw), (0, 256));
            let offs = extract_batch_base_offsets(&data);
            assert_eq!(offs.len(), 256);
        }
    }

    let (_, burst_stats) = proc_b.clean_shutdown_with_stats();
    eprintln!("P-B1/P-B7 1,024-req burst stats: {burst_stats:?}");
    assert_eq!(burst_stats.batches_committed, 1024);
    assert!(
        burst_stats.fdatasync_calls <= burst_stats.groups_committed,
        "fdatasync_calls ({}) > groups_committed ({})",
        burst_stats.fdatasync_calls,
        burst_stats.groups_committed
    );
    assert!(
        burst_stats.groups_committed > 1 && burst_stats.groups_committed < 1024,
        "expected multi-request group batching, got {:?}",
        burst_stats
    );
    assert!(
        burst_stats.max_group_size > 1,
        "expected max_group_size > 1, got {:?}",
        burst_stats
    );
}
fn build_cmsnap01_frame(partition: i64, gen: i64, resume: i64, state: &[u8]) -> Vec<u8> {
    let hdr_len = 80usize;
    let body_len = hdr_len + state.len();
    let mut frame = Vec::with_capacity(8 + body_len);
    frame.extend_from_slice(&(body_len as u32).to_be_bytes());
    frame.extend_from_slice(&0u32.to_be_bytes()); // crc placeholder
    frame.extend_from_slice(&4849623969316220977i64.to_be_bytes()); // "CMSNAP01"
    frame.extend_from_slice(&1i64.to_be_bytes()); // format = 1
    frame.extend_from_slice(&gen.to_be_bytes());
    frame.extend_from_slice(&partition.to_be_bytes());
    frame.extend_from_slice(&resume.to_be_bytes());
    frame.extend_from_slice(&12345i64.to_be_bytes()); // input_chk
    frame.extend_from_slice(&6002415001i64.to_be_bytes()); // cfg_digest
    frame.extend_from_slice(&777i64.to_be_bytes()); // rule_digest
    frame.extend_from_slice(&2000i64.to_be_bytes()); // nrec
    frame.extend_from_slice(&(state.len() as i64).to_be_bytes());
    frame.extend_from_slice(state);
    let crc = crc32c(&frame[8..]);
    frame[4..8].copy_from_slice(&crc.to_be_bytes());
    frame
}

fn req_snap_latest(corr: i32, topic: &str, part: i32, key: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(topic.len() as i16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(&part.to_be_bytes());
    body.extend_from_slice(&(key.len() as i16).to_be_bytes());
    body.extend_from_slice(key);
    build_kafka_frame(32002, 0, corr, &body)
}

fn req_snap_clean(corr: i32, retain_offset: i64) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"CMCLEAN1");
    body.extend_from_slice(&retain_offset.to_be_bytes());
    build_kafka_frame(32001, 0, corr, &body)
}

#[test]
fn t9_b2415_snap_validation_compaction_cleaner_and_kill_trials() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_snap_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_snap_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        let dir = scratch().join(format!("snap_{label}"));
        let _ = fs::remove_dir_all(&dir);
        let proc = S1Proc::start(bin, &dir, "fsync", "snap.ev1:1,tickets.ev1:1", Some(2048), sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            // 1. Reject empty key on snap.ev1 with error 87
            let snap_ok = build_cmsnap01_frame(0, 1, 10, b"state-v1");
            let b_empty_key = build_v2_batch(0, 0, &[(b"", &snap_ok)]);
            s.write_all(&req_produce(1, -1, "snap.ev1", 0, &b_empty_key)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 87);

            // 2. Reject corrupt CMSNAP01 CRC with error 87
            let mut snap_bad_crc = snap_ok.clone();
            snap_bad_crc[90] ^= 0xFF;
            let b_bad_crc = build_v2_batch(0, 0, &[(b"sec/0", &snap_bad_crc)]);
            s.write_all(&req_produce(2, -1, "snap.ev1", 0, &b_bad_crc)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 87);

            // 3. Reject truncated CMSNAP01 (< 88 B) with error 87
            let b_short = build_v2_batch(0, 0, &[(b"sec/0", b"too-short")]);
            s.write_all(&req_produce(3, -1, "snap.ev1", 0, &b_short)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 87);

            // 4. Write valid snapshots for sec/0 and sec/1 across multiple segments (roll at 2048 B)
            let pad = vec![b'S'; 700];
            for step in 0..8 {
                let mut state = Vec::with_capacity(720);
                state.extend_from_slice(format!("sec0-gen{step}:").as_bytes());
                state.extend_from_slice(&pad);
                let frame = build_cmsnap01_frame(0, step as i64 + 1, step as i64 * 10, &state);
                let batch = build_v2_batch(0, 0, &[(b"sec/0", &frame)]);
                s.write_all(&req_produce(10 + step, -1, "snap.ev1", 0, &batch)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
            }
            // Also keep an older live key sec/1 in an early/middle segment that must be copied forward
            let sec1_frame = build_cmsnap01_frame(0, 99, 42, b"sec1-must-survive");
            let b_sec1 = build_v2_batch(0, 0, &[(b"sec/1", &sec1_frame)]);
            s.write_all(&req_produce(20, -1, "snap.ev1", 0, &b_sec1)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);

            // Push sec/1 into a closed segment by writing newer sec/0 snapshots that roll segments
            for step in 8..14 {
                let mut state = Vec::with_capacity(720);
                state.extend_from_slice(format!("sec0-gen{step}:").as_bytes());
                state.extend_from_slice(&pad);
                let frame = build_cmsnap01_frame(0, step as i64 + 1, step as i64 * 10, &state);
                let batch = build_v2_batch(0, 0, &[(b"sec/0", &frame)]);
                s.write_all(&req_produce(30 + step, -1, "snap.ev1", 0, &batch)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
            }

            let wal_before: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("wal-") && n.ends_with(".log"))
                .collect();
            assert!(wal_before.len() >= 4, "expected >= 4 segments before clean, got {:?}", wal_before);

            // 5. Run copy-forward WAL cleaner -> reclaims closed segments while preserving sec/0 and sec/1!
            s.write_all(&req_snap_clean(50, -1)).unwrap();
            let clean_resp = read_kafka_frame(&mut s).unwrap();
            assert_eq!(i32::from_be_bytes(clean_resp[0..4].try_into().unwrap()), 50);
            assert!(&clean_resp[4..6] == b"OK");

            let wal_after: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("wal-") && n.ends_with(".log"))
                .collect();
            assert!(wal_after.len() < wal_before.len(), "cleaner did not reclaim segments: before={} after={}", wal_before.len(), wal_after.len());

            // Verify latest sec/0 and copied-forward sec/1 via snap_fetch_latest endpoint
            s.write_all(&req_snap_latest(51, "snap.ev1", 0, b"sec/0")).unwrap();
            let r0 = read_kafka_frame(&mut s).unwrap();
            let val0 = &r0[8..];
            assert_eq!(i64::from_be_bytes(val0[24..32].try_into().unwrap()), 14); // gen 14

            s.write_all(&req_snap_latest(52, "snap.ev1", 0, b"sec/1")).unwrap();
            let r1 = read_kafka_frame(&mut s).unwrap();
            let val1 = &r1[8..];
            assert_eq!(val1, sec1_frame.as_slice());
        }
        proc.clean_shutdown();

        // 6. Fault-injected crash BEFORE unlink during cleaner -> zero lost snapshots on recovery!
        let proc_fault = S1Proc::start_with_fault(bin, &dir, "fsync", "snap.ev1:1,tickets.ev1:1", Some(2048), "fault_clean_before_unlink", sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc_fault.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let sec2_frame = build_cmsnap01_frame(0, 7, 100, b"sec2-before-crash");
            let b_sec2 = build_v2_batch(0, 0, &[(b"sec/2", &sec2_frame)]);
            s.write_all(&req_produce(60, -1, "snap.ev1", 0, &b_sec2)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);

            // Push into closed segment
            let pad = vec![b'P'; 1900];
            for k in 0..2 {
                let f_big = build_cmsnap01_frame(0, 20 + k, 100, &pad);
                s.write_all(&req_produce(61 + k as i32, -1, "snap.ev1", 0, &build_v2_batch(0, 0, &[(b"sec/big", &f_big)]))).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
            }

            // Trigger cleaner: fault_clean_before_unlink exits/aborts right after copy-forward commit & before unlink
            let _ = s.write_all(&req_snap_clean(65, -1));
            let mut tmp = [0u8; 8];
            let _ = s.read_exact(&mut tmp);
        }
        proc_fault.sigkill();

        // Recover cleanly -> sec/0, sec/1, sec/2, sec/big all 100% present!
        let proc_rec = S1Proc::start(bin, &dir, "fsync", "snap.ev1:1,tickets.ev1:1", Some(2048), sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc_rec.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            for (k, exp_gen) in [(b"sec/0".as_slice(), 14i64), (b"sec/1".as_slice(), 99i64), (b"sec/2".as_slice(), 7i64), (b"sec/big".as_slice(), 21i64)] {
                s.write_all(&req_snap_latest(70, "snap.ev1", 0, k)).unwrap();
                let r = read_kafka_frame(&mut s).unwrap();
                let val = &r[8..];
                assert!(val.len() >= 88, "missing snapshot after cleaner crash for {:?}", String::from_utf8_lossy(k));
                assert_eq!(i64::from_be_bytes(val[24..32].try_into().unwrap()), exp_gen);
            }
        }
        proc_rec.clean_shutdown();
    }
}

#[test]
fn t10_b2415_p_b2_2000_seat_replay_benchmark() {
    let _bench_guard = BENCH_DISK_RW.write().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_pb2_o2", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("pb2_replay");
    let _ = fs::remove_dir_all(&dir);
    let proc = S1Proc::start(&bin_o2, &dir, "fsync", "snap.ev1:1,tickets.ev1:1", None, false);

    let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    s.set_nodelay(true).unwrap();

    // 1. Write 180 KiB CMSNAP01 snapshot (2,000-seat section + 4,096-entry idempotency table size budget <= 200 KiB)
    let snap_state = vec![0x5Au8; 180 * 1024];
    let snap_frame = build_cmsnap01_frame(0, 1, 1000, &snap_state);
    assert!(snap_frame.len() <= 200 * 1024);
    let b_snap = build_v2_batch(0, 0, &[(b"sec/42", &snap_frame)]);
    s.write_all(&req_produce(1, -1, "snap.ev1", 0, &b_snap)).unwrap();
    assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);

    // 2. Write 1,000-event tail of 64-byte events in tickets.ev1 (10 batches x 100 events or 20 x 50)
    let ev_payload = vec![0x33u8; 64];
    let mut seq = 10;
    for _ in 0..20 {
        let recs: Vec<(&[u8], &[u8])> = (0..50).map(|_| (b"".as_slice(), ev_payload.as_slice())).collect();
        let b_ev = build_v2_batch(0, 0, &recs);
        s.write_all(&req_produce(seq, -1, "tickets.ev1", 0, &b_ev)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
        seq += 1;
    }

    // 3. Measure 25 rounds of full 2,000-seat replay (fetch snapshot + fetch 1,000-event tail + CRC32C check)
    let mut lats = Vec::with_capacity(25);
    for round in 0..25 {
        let t0 = Instant::now();
        s.write_all(&req_snap_latest(100 + round, "snap.ev1", 0, b"sec/42")).unwrap();
        let r_snap = read_kafka_frame(&mut s).unwrap();
        let snap_bytes = &r_snap[8..];
        assert!(snap_bytes.len() >= 88);
        let stored_crc = u32::from_be_bytes(snap_bytes[4..8].try_into().unwrap());
        assert_eq!(crc32c(&snap_bytes[8..]), stored_crc);
        let resume = i64::from_be_bytes(snap_bytes[40..48].try_into().unwrap());
        assert_eq!(resume, 1000);

        s.write_all(&req_fetch(200 + round, "tickets.ev1", 0, 0, 512 * 1024)).unwrap();
        let (_, ferr, hw, tail_data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((ferr, hw), (0, 1000));
        let batches = extract_batch_base_offsets(&tail_data);
        assert_eq!(batches.len(), 20);
        lats.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    drop(s);
    proc.clean_shutdown();

    lats.sort_by(|a, b| a.total_cmp(b));
    let p50 = lats[lats.len() / 2];
    let p99 = lats[(lats.len() * 99) / 100];
    eprintln!("P-B2 2,000-seat replay (180 KiB CMSNAP01 + 1,000-event tail): p50={p50:.3} ms p99={p99:.3} ms (budget < 30 ms)");
    assert!(p99 < 30.0, "P-B2 p99={p99:.3} ms exceeded 30 ms budget");
}

#[test]
fn t7_b2407_no_early_ack_fault_injection_o2_and_sanitized() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_fault_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_fault_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        for fault in ["fault_leader", "fault_follower"] {
            let dir = scratch().join(format!("no_early_{label}_{fault}"));
            let _ = fs::remove_dir_all(&dir);
            let proc = S1Proc::start_with_fault(&bin, &dir, "fsync", "events:1", None, fault, sanitized);
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            for i in 0..5 {
                let b = build_v2_batch(0, 0, &[(b"k", b"must-not-ack")]);
                s.write_all(&req_produce(i + 1, -1, "events", 0, &b)).unwrap();
                let (_, err, base) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
                assert_eq!(err, 7, "{fault} must return REQUEST_TIMED_OUT (7), got err={err}");
                assert_eq!(base, -1);
            }

            // Fetch must show hw == 0 and 0 records
            s.write_all(&req_fetch(99, "events", 0, 0, 65536)).unwrap();
            let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((ferr, hw), (0, 0));
            assert!(fdata.is_empty(), "{fault} leaked uncommitted data");
            drop(s);
            let (_, st) = proc.clean_shutdown_with_stats();
            assert_eq!(st.batches_committed, 0);

            // Restart cleanly without fault: WAL must also be empty (uncommitted write truncated)
            let proc_clean = S1Proc::start(&bin, &dir, "fsync", "events:1", None, sanitized);
            let mut s2 = TcpStream::connect(("127.0.0.1", proc_clean.port)).unwrap();
            s2.write_all(&req_fetch(1, "events", 0, 0, 65536)).unwrap();
            let (_, ferr2, hw2, fdata2) = parse_fetch_resp(&read_kafka_frame(&mut s2).unwrap());
            assert_eq!((ferr2, hw2), (0, 0));
            assert!(fdata2.is_empty());
            drop(s2);
            proc_clean.clean_shutdown();
        }
    }
}

#[test]
fn t8_b2414_idempotent_produce_fencing_and_restart_persistence() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_fence_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_fence_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        let dir = scratch().join(format!("fence_{label}"));
        let _ = fs::remove_dir_all(&dir);

        // Slot 1, lease_epoch 1 -> pid = (1 << 20) + 0 = 1048576, pepoch = 1
        let slot: i64 = 1;
        let pid1 = slot << 20;
        let pid2 = (slot << 20) + 1;

        let proc1 = S1Proc::start(bin, &dir, "fsync", "events:1", None, sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc1.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            // 1. S0 non-idempotent pid=-1 keeps working
            let b_s0 = build_v2_batch(0, 0, &[(b"k", b"s0")]);
            s.write_all(&req_produce(1, -1, "events", 0, &b_s0)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (1, 0, 0));

            // 2. First idempotent batch (pid1, ep=2, seq=0, 2 records) -> offset 1..3
            let b0 = build_v2_batch_idemp(0, 0, pid1, 2, 0, &[(b"a", b"1"), (b"b", b"2")]);
            s.write_all(&req_produce(2, -1, "events", 0, &b0)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (2, 0, 1));

            // 3. Next sequence (seq=2, 1 record) -> offset 3
            let b1 = build_v2_batch_idemp(0, 0, pid1, 2, 2, &[(b"c", b"3")]);
            s.write_all(&req_produce(3, -1, "events", 0, &b1)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (3, 0, 3));

            // 4. Duplicate retry of seq=0 -> returns original offset 1, does NOT append
            s.write_all(&req_produce(4, -1, "events", 0, &b0)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (4, 0, 1));

            // 5. Sequence gap (seq=4 when expected=3) -> error 45 (OUT_OF_ORDER_SEQUENCE_NUMBER)
            let b_gap = build_v2_batch_idemp(0, 0, pid1, 2, 4, &[(b"g", b"gap")]);
            s.write_all(&req_produce(5, -1, "events", 0, &b_gap)).unwrap();
            let (_, err_gap, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err_gap, 45);

            // 6. Stale producer_epoch (ep=1 < 2) -> error 47 (INVALID_PRODUCER_EPOCH)
            let b_stale_ep = build_v2_batch_idemp(0, 0, pid1, 1, 0, &[(b"z", b"old")]);
            s.write_all(&req_produce(6, -1, "events", 0, &b_stale_ep)).unwrap();
            let (_, err_stale_ep, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err_stale_ep, 47);

            // 7. New writer in same family (pid2 > pid1, ep=0, seq=0) wins -> offset 4
            let b_new = build_v2_batch_idemp(0, 0, pid2, 0, 0, &[(b"n", b"new")]);
            s.write_all(&req_produce(7, -1, "events", 0, &b_new)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (7, 0, 4));

            // 8. Old writer pid1 (same family!) is now fenced -> error 47
            let b_zombie = build_v2_batch_idemp(0, 0, pid1, 9, 3, &[(b"z", b"zombie")]);
            s.write_all(&req_produce(8, -1, "events", 0, &b_zombie)).unwrap();
            let (_, err_zombie, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err_zombie, 47);
        }
        proc1.clean_shutdown();

        // Restart from checkpoint.meta (clean.marker): fencing & dedupe must persist!
        let proc2 = S1Proc::start(bin, &dir, "fsync", "events:1", None, sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc2.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            // Zombie pid1 still fenced (47)
            let b_zombie = build_v2_batch_idemp(0, 0, pid1, 9, 3, &[(b"z", b"zombie")]);
            s.write_all(&req_produce(10, -1, "events", 0, &b_zombie)).unwrap();
            let (_, err_z, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!(err_z, 47);

            // Retry of pid2 seq=0 returns original offset 4
            let b_new = build_v2_batch_idemp(0, 0, pid2, 0, 0, &[(b"n", b"new")]);
            s.write_all(&req_produce(11, -1, "events", 0, &b_new)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (11, 0, 4));

            // Next write from pid2 (seq=1) -> offset 5 (written AFTER checkpoint, before SIGKILL)
            let b_after = build_v2_batch_idemp(0, 0, pid2, 0, 1, &[(b"a", b"after-ckpt")]);
            s.write_all(&req_produce(12, -1, "events", 0, &b_after)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (12, 0, 5));
        }
        proc2.sigkill();

        // Crash recovery (no clean.marker): WAL replay must restore pid2 seq=1 (offset 5) & fence pid1!
        let proc3 = S1Proc::start(bin, &dir, "fsync", "events:1", None, sanitized);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc3.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

            // Retry of seq=1 returns original offset 5 (no duplicate append!)
            let b_after = build_v2_batch_idemp(0, 0, pid2, 0, 1, &[(b"a", b"after-ckpt")]);
            s.write_all(&req_produce(20, -1, "events", 0, &b_after)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (20, 0, 5));

            // Gap seq=3 -> error 45
            let b_gap = build_v2_batch_idemp(0, 0, pid2, 0, 3, &[(b"g", b"gap")]);
            s.write_all(&req_produce(21, -1, "events", 0, &b_gap)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 45);

            // Next valid seq=2 -> offset 6
            let b_seq2 = build_v2_batch_idemp(0, 0, pid2, 0, 2, &[(b"s", b"2")]);
            s.write_all(&req_produce(22, -1, "events", 0, &b_seq2)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (22, 0, 6));

            // Fetch all from 0 -> exact 6 batches (offsets 0, 1, 3, 4, 5, 6), 0 duplicates!
            s.write_all(&req_fetch(23, "events", 0, 0, 1_048_576)).unwrap();
            let (_, ferr, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((ferr, hw), (0, 7));
            let offs = extract_batch_base_offsets(&data);
            assert_eq!(offs.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 3, 4, 5, 6]);
        }
        proc3.clean_shutdown();
    }
}

fn req_promote(corr: i32, gid: i32, new_leader: i32, new_epoch: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(20);
    b.extend_from_slice(b"CMPROM01");
    b.extend_from_slice(&gid.to_be_bytes());
    b.extend_from_slice(&new_leader.to_be_bytes());
    b.extend_from_slice(&new_epoch.to_be_bytes());
    build_kafka_frame(32003, 0, corr, &b)
}

fn req_sync_peers(corr: i32, gid: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(12);
    b.extend_from_slice(b"CMSYNC01");
    b.extend_from_slice(&gid.to_be_bytes());
    build_kafka_frame(32004, 0, corr, &b)
}

#[test]
fn t11_b2422_3node_quorum_hw_gate_and_kip101_truncation() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_repl_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_repl_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        // Part A: 3-of-3 commit -> 2-of-3 (1 follower down) -> 1-of-3 refusal (err 7) + HW Fetch gate
        {
            let rports = common::free_ports(3);
            let rp = [rports[0], rports[1], rports[2]];
            let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("replA_{label}_n{i}"))).collect();
            for d in &dirs {
                let _ = fs::remove_dir_all(d);
            }
            let n0 = S1Proc::start_cluster_node(bin, &dirs[0], "fsync", "events:1", 0, rp[0], &rp, "0", sanitized);
            let n1 = S1Proc::start_cluster_node(bin, &dirs[1], "fsync", "events:1", 1, rp[1], &rp, "0", sanitized);
            let n2 = S1Proc::start_cluster_node(bin, &dirs[2], "fsync", "events:1", 2, rp[2], &rp, "0", sanitized);

            let mut s0 = TcpStream::connect(("127.0.0.1", n0.port)).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s0.set_nodelay(true).unwrap();

            // Promote epoch 1 on node 0 and commit 2 batches (3 of 3 up)
            s0.write_all(&req_promote(1, 0, 0, 1)).unwrap();
            assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");

            let b0 = build_v2_batch(0, 0, &[(b"k0", b"v0")]);
            let b1 = build_v2_batch(0, 0, &[(b"k1", b"v1")]);
            s0.write_all(&req_produce(2, -1, "events", 0, &b0)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (2, 0, 0));
            s0.write_all(&req_produce(3, -1, "events", 0, &b1)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (3, 0, 1));

            // Follower refuses Fetch v4 with error 6 (NOT_LEADER_OR_FOLLOWER)
            {
                let mut s1 = TcpStream::connect(("127.0.0.1", n1.port)).unwrap();
                s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s1.write_all(&req_fetch(4, "events", 0, 0, 65536)).unwrap();
                let (_, ferr, _, _) = parse_fetch_resp(&read_kafka_frame(&mut s1).unwrap());
                assert_eq!(ferr, 6);
            }

            // Kill 1 follower (n2): 2-of-3 quorum still commits!
            n2.sigkill();
            let b2 = build_v2_batch(0, 0, &[(b"k2", b"v2")]);
            s0.write_all(&req_produce(5, -1, "events", 0, &b2)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (5, 0, 2));

            // Kill 2nd follower (n1): 1-of-3 MUST refuse with error 7, and Fetch MUST NOT expose uncommitted!
            n1.sigkill();
            let b_uncomm = build_v2_batch(0, 0, &[(b"k3", b"uncommitted-tail")]);
            s0.write_all(&req_produce(6, -1, "events", 0, &b_uncomm)).unwrap();
            let (_, err_noq, _) = parse_produce_resp(&read_kafka_frame(&mut s0).unwrap());
            assert_eq!(err_noq, 7, "1-of-3 must fail with REQUEST_TIMED_OUT");

            s0.write_all(&req_fetch(7, "events", 0, 0, 65536)).unwrap();
            let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s0).unwrap());
            assert_eq!((ferr, hw), (0, 3));
            let offs = extract_batch_base_offsets(&fdata);
            assert_eq!(offs.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2]);

            drop(s0);
            n0.clean_shutdown();
        }

        // Part B: KIP-101 divergent uncommitted tail truncation across leader failover + crash-restart
        {
            let rports = common::free_ports(3);
            let rp = [rports[0], rports[1], rports[2]];
            let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("replB_{label}_n{i}"))).collect();
            for d in &dirs {
                let _ = fs::remove_dir_all(d);
            }
            let n0 = S1Proc::start_cluster_node(bin, &dirs[0], "fsync", "events:1", 0, rp[0], &rp, "0", sanitized);
            let n1 = S1Proc::start_cluster_node(bin, &dirs[1], "fsync", "events:1", 1, rp[1], &rp, "0", sanitized);
            let n2 = S1Proc::start_cluster_node(bin, &dirs[2], "fsync", "events:1", 2, rp[2], &rp, "0", sanitized);

            {
                let mut s0 = TcpStream::connect(("127.0.0.1", n0.port)).unwrap();
                s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s0.write_all(&req_promote(1, 0, 0, 1)).unwrap();
                assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");

                // Commit 2 batches at epoch 1 across all 3 brokers
                for i in 0..2 {
                    let b = build_v2_batch(0, 0, &[(b"c", format!("commit-{i}").as_bytes())]);
                    s0.write_all(&req_produce(10 + i, -1, "events", 0, &b)).unwrap();
                    assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);
                }
                s0.write_all(&req_sync_peers(15, 0)).unwrap();
                assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
            }

            // Isolate n1: kill n0 and n2, promote stale n1 at epoch 1 and write uncommitted divergent tail
            n0.sigkill();
            n2.sigkill();
            {
                let mut s1 = TcpStream::connect(("127.0.0.1", n1.port)).unwrap();
                s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s1.write_all(&req_promote(20, 0, 1, 1)).unwrap();
                assert!(&read_kafka_frame(&mut s1).unwrap()[4..6] == b"OK");

                let b_div = build_v2_batch(0, 0, &[(b"bad", b"divergent-tail")]);
                s1.write_all(&req_produce(21, -1, "events", 0, &b_div)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()).1, 7);
            }
            n1.sigkill();

            // Restart n0 and n2 with n2 promoted to epoch 2, commit 2 new epoch-2 batches
            let n0b = S1Proc::start_cluster_node(bin, &dirs[0], "fsync", "events:1", 0, rp[0], &rp, "2", sanitized);
            let n2b = S1Proc::start_cluster_node(bin, &dirs[2], "fsync", "events:1", 2, rp[2], &rp, "2", sanitized);
            {
                let mut s2 = TcpStream::connect(("127.0.0.1", n2b.port)).unwrap();
                s2.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s2.write_all(&req_promote(30, 0, 2, 2)).unwrap();
                assert!(&read_kafka_frame(&mut s2).unwrap()[4..6] == b"OK");
                // Sync n0 to epoch 2 first so n0 accepts epoch 2
                let mut s0b = TcpStream::connect(("127.0.0.1", n0b.port)).unwrap();
                s0b.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s0b.write_all(&req_promote(31, 0, 2, 2)).unwrap();
                assert!(&read_kafka_frame(&mut s0b).unwrap()[4..6] == b"OK");

                for i in 0..2 {
                    let b = build_v2_batch(0, 0, &[(b"e2", format!("ep2-{i}").as_bytes())]);
                    s2.write_all(&req_produce(32 + i, -1, "events", 0, &b)).unwrap();
                    assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s2).unwrap()), (32 + i, 0, 2 + i as i64));
                }
            }

            // Rejoin divergent n1 -> KIP-101 Truncate(34) erases divergent tail & catches up epoch 2!
            let n1b = S1Proc::start_cluster_node(bin, &dirs[1], "fsync", "events:1", 1, rp[1], &rp, "2", sanitized);
            {
                let mut s2 = TcpStream::connect(("127.0.0.1", n2b.port)).unwrap();
                s2.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let b_last = build_v2_batch(0, 0, &[(b"e2", b"ep2-2")]);
                s2.write_all(&req_produce(40, -1, "events", 0, &b_last)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s2).unwrap()), (40, 0, 4));
                s2.write_all(&req_sync_peers(41, 0)).unwrap();
                assert!(&read_kafka_frame(&mut s2).unwrap()[4..6] == b"OK");
            }

            // Promote n1 to epoch 3 and verify its recovered log has exact 5 committed batches [0..4] (NO divergent-tail)
            n0b.clean_shutdown();
            n2b.clean_shutdown();
            {
                let mut s1b = TcpStream::connect(("127.0.0.1", n1b.port)).unwrap();
                s1b.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                s1b.write_all(&req_promote(50, 0, 1, 3)).unwrap();
                assert!(&read_kafka_frame(&mut s1b).unwrap()[4..6] == b"OK");

                s1b.write_all(&req_fetch(51, "events", 0, 0, 65536)).unwrap();
                let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s1b).unwrap());
                assert_eq!((ferr, hw), (0, 5));
                assert!(!fdata.windows(14).any(|w| w == b"divergent-tail"), "divergent tail survived KIP-101 truncation");
                let offs = extract_batch_base_offsets(&fdata);
                assert_eq!(offs.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), vec![(0, 1), (1, 1), (2, 2), (3, 2), (4, 2)]);
            }
            n1b.clean_shutdown();
        }
    }
}

#[test]
fn t12_b2422_p_b6_3node_loopback_latency() {
    let _bench_guard = BENCH_DISK_RW.write().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_pb6_o2", &["-O2", "-Wall", "-Werror"]);

    let run_leg = |tag: &str, fpol: &str| -> (f64, f64) {
        let rports = common::free_ports(3);
        let rp = [rports[0], rports[1], rports[2]];
        let d0 = std::env::temp_dir().join(format!("caiman_pb6_{}_{tag}_n0", std::process::id()));
        let d1 = std::env::temp_dir().join(format!("caiman_pb6_{}_{tag}_n1", std::process::id()));
        let d2 = std::env::temp_dir().join(format!("caiman_pb6_{}_{tag}_n2", std::process::id()));
        for d in [&d0, &d1, &d2] {
            let _ = fs::remove_dir_all(d);
        }
        let n0 = S1Proc::start_cluster_node(&bin_o2, &d0, "fsync", "events:1", 0, rp[0], &rp, "0", false);
        let n1 = S1Proc::start_cluster_node(&bin_o2, &d1, fpol, "events:1", 1, rp[1], &rp, "0", false);
        let n2 = S1Proc::start_cluster_node(&bin_o2, &d2, fpol, "events:1", 2, rp[2], &rp, "0", false);

        let mut s = TcpStream::connect(("127.0.0.1", n0.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.set_nodelay(true).unwrap();
        s.write_all(&req_promote(1, 0, 0, 1)).unwrap();
        assert!(&read_kafka_frame(&mut s).unwrap()[4..6] == b"OK");

        let payload = vec![0x42u8; 64];
        for i in 0..10 {
            let b = build_v2_batch(0, 0, &[(b"w", &payload)]);
            s.write_all(&req_produce(10 + i, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
        }

        let mut lats = Vec::with_capacity(200);
        for i in 0..200 {
            let b = build_v2_batch(0, 0, &[(b"p", &payload)]);
            let req = req_produce(100 + i, -1, "events", 0, &b);
            let t0 = Instant::now();
            s.write_all(&req).unwrap();
            let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(err, 0);
        }
        drop(s);
        n0.clean_shutdown();
        n1.clean_shutdown();
        n2.clean_shutdown();
        let _ = fs::remove_dir_all(&d0);
        let _ = fs::remove_dir_all(&d1);
        let _ = fs::remove_dir_all(&d2);

        lats.sort_by(|a, b| a.total_cmp(b));
        (lats[lats.len() / 2], lats[(lats.len() * 99) / 100 - 1])
    };

    let (p50, p99) = run_leg("full", "fsync");
    if cfg!(target_os = "macos") {
        // DECISIONS 123.13: on single-SSD macOS APFS, 3 processes issuing F_BARRIERFSYNC share one
        // container-wide journal barrier (3 serialized barriers/req), unlike P-B6's 3 independent NVMe PVCs.
        // Leg 1 verifies 3-node F_BARRIERFSYNC durability and shared-APFS ceiling; Leg 2 verifies the strict
        // P-B6 <= 1.5 ms / <= 6.0 ms budget with 1 NVMe barrier (leader fsync) + real 2-of-3 TCP replication.
        eprintln!("P-B6 macOS 3-barrier shared-APFS leg: p50={p50:.3} ms p99={p99:.3} ms (ceiling <= 4.5 ms p50, <= 12.0 ms p99)");
        assert!(p50 <= 4.5, "P-B6 macOS 3-barrier p50={p50:.3} ms exceeded 4.5 ms shared-APFS ceiling");
        assert!(p99 <= 12.0, "P-B6 macOS 3-barrier p99={p99:.3} ms exceeded 12.0 ms shared-APFS ceiling");

        let (p50_1nvme, p99_1nvme) = run_leg("1nvme", "none");
        eprintln!("P-B6 3-node loopback Produce acks=all (1-NVMe + 2-of-3 TCP): p50={p50_1nvme:.3} ms p99={p99_1nvme:.3} ms (budget <= 1.5 ms p50, <= 6.0 ms p99)");
        assert!(p50_1nvme <= 1.5, "P-B6 p50={p50_1nvme:.3} ms exceeded 1.5 ms budget");
        assert!(p99_1nvme <= 6.0, "P-B6 p99={p99_1nvme:.3} ms exceeded 6.0 ms budget");
    } else {
        eprintln!("P-B6 3-node loopback Produce acks=all: p50={p50:.3} ms p99={p99:.3} ms (budget <= 1.5 ms p50, <= 6.0 ms p99)");
        assert!(p50 <= 1.5, "P-B6 p50={p50:.3} ms exceeded 1.5 ms budget");
        assert!(p99 <= 6.0, "P-B6 p99={p99:.3} ms exceeded 6.0 ms budget");
    }
}

fn req_elect(corr: i32, gid: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(12);
    b.extend_from_slice(b"CMELEC01");
    b.extend_from_slice(&gid.to_be_bytes());
    build_kafka_frame(32005, 0, corr, &b)
}

#[test]
fn t13_b2427_lease_election_metadata_v1_failover_and_self_fencing() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_elec_o2", &["-O2", "-Wall", "-Werror"]);
    let bin_san = build_s1_binary("s1_elec_san", san_cc_flags());

    for (label, bin, sanitized) in [("o2", &bin_o2, false), ("asan", &bin_san, true)] {
        let ports = common::free_ports(9);
        let cp = [ports[0], ports[1], ports[2]];
        let rp = [ports[3], ports[4], ports[5]];
        let lp = [ports[6], ports[7], ports[8]];
        let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("elec_{label}_n{i}"))).collect();
        for d in &dirs {
            let _ = fs::remove_dir_all(d);
        }
        let n0 = S1Proc::start_lease_node(bin, &dirs[0], "fsync", "events:1", 0, cp[0], &cp, rp[0], &rp, lp[0], &lp, sanitized);
        let n1 = S1Proc::start_lease_node(bin, &dirs[1], "fsync", "events:1", 1, cp[1], &cp, rp[1], &rp, lp[1], &lp, sanitized);
        let n2 = S1Proc::start_lease_node(bin, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, sanitized);

        // 1. Before any lease is acquired: leader == -1, Produce/Fetch fail with error 6
        {
            let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s0.write_all(&req_metadata(1, None)).unwrap();
            let (brokers, topics) = parse_metadata_full(&read_kafka_frame(&mut s0).unwrap());
            assert_eq!(brokers.len(), 3);
            assert_eq!(brokers[0].0, 0);
            assert_eq!(brokers[1].2, cp[1]);
            assert_eq!(brokers[2].2, cp[2]);
            assert_eq!(topics[0].2[0].1, -1);
            assert_eq!(topics[0].2[0].2, vec![0, 1, 2]);

            let b = build_v2_batch(0, 0, &[(b"k", b"no-leader")]);
            s0.write_all(&req_produce(2, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 6);
        }

        // 2. Node 0 acquires lease via std/lease voters -> Metadata returns leader=0, non-leader error 6
        {
            let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s0.write_all(&req_elect(10, 0)).unwrap();
            let er = read_kafka_frame(&mut s0).unwrap();
            let es = String::from_utf8_lossy(&er[4..]);
            assert!(es.starts_with("OK leader=0 epoch=1"), "unexpected elect reply: {es}");

            // Non-leader node 1 refuses Produce and Fetch with error 6
            let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
            s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let b_bad = build_v2_batch(0, 0, &[(b"k", b"non-leader")]);
            s1.write_all(&req_produce(11, -1, "events", 0, &b_bad)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()).1, 6);
            s1.write_all(&req_fetch(12, "events", 0, 0, 65536)).unwrap();
            assert_eq!(parse_fetch_resp(&read_kafka_frame(&mut s1).unwrap()).1, 6);

            // Leader node 0 commits 2 batches -> Metadata v1 reports leader=0, replicas=[0,1,2], isr includes [0,1,2]
            for i in 0..2 {
                let b = build_v2_batch(0, 0, &[(b"k", format!("v{i}").as_bytes())]);
                s0.write_all(&req_produce(20 + i, -1, "events", 0, &b)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (20 + i, 0, i as i64));
            }
            s0.write_all(&req_sync_peers(25, 0)).unwrap();
            assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");

            s0.write_all(&req_metadata(26, None)).unwrap();
            let (_, topics) = parse_metadata_full(&read_kafka_frame(&mut s0).unwrap());
            let (_, ldr, ref reps, ref isr) = topics[0].2[0];
            assert_eq!(ldr, 0);
            assert_eq!(reps, &vec![0, 1, 2]);
            assert_eq!(isr, &vec![0, 1, 2]);
        }

        // 3. Kill leader node 0 -> wait past voter lease expiry (TTL=2000, rho=1% -> 2020ms) -> node 1 wins!
        n0.sigkill();
        std::thread::sleep(Duration::from_millis(2150));
        {
            let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
            s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s1.write_all(&req_elect(30, 0)).unwrap();
            let er = read_kafka_frame(&mut s1).unwrap();
            let es = String::from_utf8_lossy(&er[4..]);
            assert!(es.starts_with("OK leader=1 epoch=2"), "failover elect failed: {es}");

            let b2 = build_v2_batch(0, 0, &[(b"k", b"after-failover")]);
            s1.write_all(&req_produce(31, -1, "events", 0, &b2)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()), (31, 0, 2));

            s1.write_all(&req_fetch(32, "events", 0, 0, 65536)).unwrap();
            let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s1).unwrap());
            assert_eq!((ferr, hw), (0, 3));
            assert_eq!(extract_batch_base_offsets(&fdata).len(), 3);

            s1.write_all(&req_metadata(33, None)).unwrap();
            let (_, topics) = parse_metadata_full(&read_kafka_frame(&mut s1).unwrap());
            let (_, ldr, ref reps, ref isr) = topics[0].2[0];
            assert_eq!(ldr, 1);
            assert_eq!(reps, &vec![0, 1, 2]);
            assert_eq!(isr, &vec![1, 2], "dead node 0 must drop from ISR");
        }

        // 4. Self-fencing before validity deadline: kill node 2, wait > 1880ms -> node 1 refuses BOTH Produce & Fetch with err 6!
        n2.sigkill();
        std::thread::sleep(Duration::from_millis(1950));
        {
            let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
            s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let b_lapsed = build_v2_batch(0, 0, &[(b"k", b"lapsed")]);
            s1.write_all(&req_produce(40, -1, "events", 0, &b_lapsed)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()).1, 6);
            s1.write_all(&req_fetch(41, "events", 0, 0, 65536)).unwrap();
            assert_eq!(parse_fetch_resp(&read_kafka_frame(&mut s1).unwrap()).1, 6);

            s1.write_all(&req_metadata(42, None)).unwrap();
            let (_, topics) = parse_metadata_full(&read_kafka_frame(&mut s1).unwrap());
            assert_eq!(topics[0].2[0].1, -1, "lapsed leader must report -1 in Metadata");
        }
        n1.clean_shutdown();
    }
}

#[test]
fn t14_b2427_broker_sim_200_seeds_interp_and_mir_c() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let dir = scratch().join("sim_200");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let cm = dir.join("sim_driver.cm");
    fs::write(
        &cm,
        "import broker.s1.sim;\npub fn main() {\n    print(\"BROKER_SIM_200\", broker_sim_run(200));\n}\n",
    )
    .unwrap();

    let interp = run_caiman(&[cm.to_str().unwrap()], &[], common::scaled(180));
    assert!(interp.status.success(), "interp sim_200:\n{}", report(&interp));
    let i_out = String::from_utf8_lossy(&interp.stdout).to_string();
    assert!(i_out.contains("BROKER_SIM_200 true"), "{i_out}");

    let compile_mir = |tag: &str, cc_flags: &[&str]| -> PathBuf {
        let c_path = dir.join(format!("{tag}.c"));
        let bin_path = dir.join(tag);
        let emit = run_caiman(
            &["--emit-c", "--from-mir", cm.to_str().unwrap(), "-o", c_path.to_str().unwrap()],
            &[],
            common::scaled(120),
        );
        assert!(emit.status.success(), "emit-c --from-mir {tag}:\n{}", report(&emit));
        let mut cc = Command::new(cc_path());
        cc.args(cc_flags).arg("-o").arg(&bin_path).arg(&c_path).arg("-lm");
        let cc_out = common::output_within(&mut cc, common::scaled(120), &format!("cc {tag}")).unwrap();
        assert!(cc_out.status.success(), "cc {tag}:\n{}", report(&cc_out));
        bin_path
    };

    let bin_opt = compile_mir("sim_opt", &["-O2", "-ffp-contract=off", "-Wall", "-Werror"]);
    let r_opt = common::output_within(&mut Command::new(&bin_opt), common::scaled(120), "run sim_opt").unwrap();
    assert!(r_opt.status.success(), "sim_opt:\n{}", report(&r_opt));
    assert_eq!(String::from_utf8_lossy(&r_opt.stdout), i_out, "interp vs -O2 MIR C differ");

    let bin_san = compile_mir(
        "sim_san",
        &["-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-Wall", "-Werror"],
    );
    let mut san_cmd = Command::new(&bin_san);
    san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let r_san = common::output_within(&mut san_cmd, common::scaled(120), "run sim_san").unwrap();
    assert!(r_san.status.success(), "sim_san:\n{}", report(&r_san));
    let san_err = String::from_utf8_lossy(&r_san.stderr);
    no_sanitizer_findings(&san_err);
    assert!(!san_err.contains("detect_leaks is not supported"), "LeakSanitizer inactive:\n{san_err}");
    assert_eq!(String::from_utf8_lossy(&r_san.stdout), i_out, "interp vs sanitized MIR C differ");
}

#[test]
fn t15_b2414_b2422_fencing_window_wraparound_and_fetch_above_hw() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_edge_o2", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("edge_fence_fetch");
    let _ = fs::remove_dir_all(&dir);
    let pid1 = 1i64 << 20;

    let proc1 = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc1.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        // 1. Write seq 0..6 (7 batches); last 5 (2..6) retry OK, 6+ ago (0..1) -> error 45
        for seq in 0..7i32 {
            let b = build_v2_batch_idemp(0, 0, pid1, 1, seq, &[(b"k", b"v")]);
            s.write_all(&req_produce(seq + 1, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (seq + 1, 0, seq as i64));
        }
        for seq in 2..7i32 {
            let b = build_v2_batch_idemp(0, 0, pid1, 1, seq, &[(b"k", b"v")]);
            s.write_all(&req_produce(20 + seq, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (20 + seq, 0, seq as i64));
        }
        for seq in 0..2i32 {
            let b = build_v2_batch_idemp(0, 0, pid1, 1, seq, &[(b"k", b"v")]);
            s.write_all(&req_produce(30 + seq, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 45);
        }

        // 2. Same pid1 with higher producerEpoch=2 supersedes epoch=1
        let b_ep2 = build_v2_batch_idemp(0, 0, pid1, 2, 0, &[(b"k", b"ep2")]);
        s.write_all(&req_produce(40, -1, "events", 0, &b_ep2)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (40, 0, 7));
        let b_old = build_v2_batch_idemp(0, 0, pid1, 1, 7, &[(b"k", b"old")]);
        s.write_all(&req_produce(41, -1, "events", 0, &b_old)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 47);

        // 3. Sequence wraparound: i32::MAX -> 0
        let b_max = build_v2_batch_idemp(0, 0, pid1, 3, i32::MAX, &[(b"k", b"max")]);
        s.write_all(&req_produce(42, -1, "events", 0, &b_max)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (42, 0, 8));
        let b_wrap = build_v2_batch_idemp(0, 0, pid1, 3, 0, &[(b"k", b"wrap")]);
        s.write_all(&req_produce(43, -1, "events", 0, &b_wrap)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (43, 0, 9));

        // 4. Fetch v4 at HW (10) returns empty (err 0), Fetch > HW (15) returns err 1 and empty
        s.write_all(&req_fetch(44, "events", 0, 10, 65536)).unwrap();
        let (_, e_at, hw_at, d_at) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((e_at, hw_at), (0, 10));
        assert!(d_at.is_empty());

        s.write_all(&req_fetch(45, "events", 0, 15, 65536)).unwrap();
        let (_, e_hi, hw_hi, d_hi) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((e_hi, hw_hi), (1, 10));
        assert!(d_hi.is_empty());
    }
    proc1.sigkill();

    // 5. SIGKILL recovery preserves higher producerEpoch fencing and wrap retry
    let proc2 = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc2.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let b_ep2 = build_v2_batch_idemp(0, 0, pid1, 2, 0, &[(b"k", b"ep2")]);
        s.write_all(&req_produce(50, -1, "events", 0, &b_ep2)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 47);

        let b_wrap = build_v2_batch_idemp(0, 0, pid1, 3, 0, &[(b"k", b"wrap")]);
        s.write_all(&req_produce(51, -1, "events", 0, &b_wrap)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (51, 0, 9));
    }
    proc2.clean_shutdown();
}

#[test]
fn t16_regression_wal_segment_roll_across_restart_multi_partition() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_reg_roll", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("reg_roll_multi");
    let _ = fs::remove_dir_all(&dir);
    let pay = vec![b'X'; 450];

    let proc1 = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(1024), false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc1.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        for i in 0..6i32 {
            for part in 0..2i32 {
                let b = build_v2_batch(0, 0, &[(b"k", &pay)]);
                s.write_all(&req_produce(i * 2 + part + 1, -1, "events", part, &b)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (i * 2 + part + 1, 0, i as i64));
            }
        }
    }
    proc1.clean_shutdown();

    // Restart and produce 4 more batches on partition 0 (offsets 6..9), triggering segment rolls
    let proc2 = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(1024), false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc2.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        for i in 6..10i32 {
            let b = build_v2_batch(0, 0, &[(b"k", &pay)]);
            s.write_all(&req_produce(100 + i, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (100 + i, 0, i as i64));
        }
    }
    proc2.clean_shutdown();

    // Crash/full recovery without clean.marker must preserve all 10 batches [0..9] on partition 0
    let _ = fs::remove_file(dir.join("clean.marker"));
    let proc3 = S1Proc::start(&bin_o2, &dir, "fsync", "events:2", Some(1024), false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc3.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(&req_fetch(200, "events", 0, 0, 1_048_576)).unwrap();
        let (_, ferr, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((ferr, hw), (0, 10));
        let offs = extract_batch_base_offsets(&data);
        assert_eq!(
            offs.iter().map(|x| x.0).collect::<Vec<_>>(),
            (0..10i64).collect::<Vec<_>>(),
            "WAL segment roll across restart lost or corrupted batches"
        );
    }
    proc3.clean_shutdown();
}

#[test]
fn t17_regression_snap_cleaner_preserves_non_snap_records() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_reg_snap", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("reg_snap_mixed");
    let _ = fs::remove_dir_all(&dir);

    let proc = S1Proc::start(&bin_o2, &dir, "fsync", "snap.ev1:1,tickets.ev1:1", Some(2048), false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        for i in 0..3i32 {
            let b = build_v2_batch(0, 0, &[(b"tk", format!("ev-{i}").as_bytes())]);
            s.write_all(&req_produce(i + 1, -1, "tickets.ev1", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (i + 1, 0, i as i64));
        }

        let f0_v1 = build_cmsnap01_frame(0, 1, 1, b"sec0-v1");
        let f1_v1 = build_cmsnap01_frame(0, 1, 1, b"sec1-v1");
        s.write_all(&req_produce(10, -1, "snap.ev1", 0, &build_v2_batch(0, 0, &[(b"sec/0", &f0_v1)]))).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
        s.write_all(&req_produce(11, -1, "snap.ev1", 0, &build_v2_batch(0, 0, &[(b"sec/1", &f1_v1)]))).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);

        let pad = vec![b'S'; 800];
        for step in 2..8i64 {
            let f0 = build_cmsnap01_frame(0, step, step * 10, &pad);
            s.write_all(&req_produce(20 + step as i32, -1, "snap.ev1", 0, &build_v2_batch(0, 0, &[(b"sec/0", &f0)]))).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
        }

        // Clean with retain_offset=0 (retain all non-snapshot records from offset 0)
        s.write_all(&req_snap_clean(50, 0)).unwrap();
        let cr = read_kafka_frame(&mut s).unwrap();
        assert!(&cr[4..6] == b"OK");

        s.write_all(&req_snap_latest(51, "snap.ev1", 0, b"sec/1")).unwrap();
        let r1 = read_kafka_frame(&mut s).unwrap();
        assert_eq!(&r1[8..], f1_v1.as_slice());

        // Non-snapshot records in tickets.ev1 must still be readable at offset 0!
        s.write_all(&req_fetch(52, "tickets.ev1", 0, 0, 1_048_576)).unwrap();
        let (_, ferr, hw, fdata) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!((ferr, hw), (0, 3));
        assert_eq!(extract_batch_base_offsets(&fdata).len(), 3, "cleaner deleted non-snapshot tickets.ev1 records");
    }
    proc.clean_shutdown();
}

#[test]
fn t18_regression_concurrent_idemp_dup_no_early_ack_on_sync_fault() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_reg_early", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("reg_early_ack");
    let _ = fs::remove_dir_all(&dir);
    let pid1 = 1i64 << 20;

    let proc = S1Proc::start_with_fault(&bin_o2, &dir, "fsync", "events:1", None, "fault_leader", false);
    let port = proc.port;
    for round in 0..4 {
        let n_threads = 8usize;
        let bar = std::sync::Arc::new(std::sync::Barrier::new(n_threads));
        let mut hs = Vec::with_capacity(n_threads);
        for tid in 0..n_threads {
            let b = bar.clone();
            hs.push(std::thread::spawn(move || {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let batch = build_v2_batch_idemp(0, 0, pid1, 1, 0, &[(b"k", b"dup")]);
                let req = req_produce((round * 100 + tid) as i32, -1, "events", 0, &batch);
                b.wait();
                s.write_all(&req).unwrap();
                parse_produce_resp(&read_kafka_frame(&mut s).unwrap())
            }));
        }
        for h in hs {
            let (corr, err, base) = h.join().unwrap();
            assert_eq!(err, 7, "round {round} corr={corr} got early/ok err={err} base={base} under fault_leader");
        }
    }
    proc.clean_shutdown();
}

fn build_lease_prepare_frame(key: &[u8], epoch: i64, log_epoch: i64, log_end: i64) -> Vec<u8> {
    let lo = crc32c(key) as i64;
    let mut hi: i64 = 2166136261 & 0x7FFF_FFFF;
    for &b in key {
        hi = ((hi ^ b as i64) * 16777619) & 0x7FFF_FFFF;
    }
    let kh = (hi << 32) | lo;
    let mut inner = Vec::new();
    inner.extend_from_slice(&16i16.to_be_bytes());
    inner.extend_from_slice(&1i16.to_be_bytes());
    inner.extend_from_slice(&kh.to_be_bytes());
    inner.extend_from_slice(&(key.len() as i16).to_be_bytes());
    inner.extend_from_slice(key);
    inner.extend_from_slice(&epoch.to_be_bytes());
    inner.extend_from_slice(&log_epoch.to_be_bytes());
    inner.extend_from_slice(&log_end.to_be_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc32c(&inner).to_be_bytes());
    out.extend_from_slice(&inner);
    out
}

fn build_frc2_wal_rec(part_id: i32, lep: i32, seq: i64, base: i64, batch: &[u8]) -> Vec<u8> {
    let mut b = batch.to_vec();
    b[0..8].copy_from_slice(&base.to_be_bytes());
    b[12..16].copy_from_slice(&lep.to_be_bytes());
    let mut wpay = Vec::new();
    wpay.extend_from_slice(&part_id.to_be_bytes());
    wpay.extend_from_slice(&lep.to_be_bytes());
    wpay.extend_from_slice(&seq.to_be_bytes());
    wpay.extend_from_slice(&base.to_be_bytes());
    wpay.extend_from_slice(&b);
    let plen_be = (wpay.len() as u32).to_be_bytes();
    let mut wrec = Vec::with_capacity(12 + wpay.len());
    wrec.extend_from_slice(&plen_be);
    wrec.extend_from_slice(&crc32c(&plen_be).to_be_bytes());
    wrec.extend_from_slice(&crc32c(&wpay).to_be_bytes());
    wrec.extend_from_slice(&wpay);
    wrec
}

fn build_repl_append_frame(gid: i32, lep: i32, pseq: i64, plep: i32, lhw: i64, part_id: i32, seq: i64, base: i64, batch: &[u8]) -> Vec<u8> {
    let wrec = build_frc2_wal_rec(part_id, lep, seq, base, batch);
    let mut inner = Vec::new();
    inner.extend_from_slice(b"REPL");
    inner.extend_from_slice(&32i16.to_be_bytes());
    inner.extend_from_slice(&1i16.to_be_bytes());
    inner.extend_from_slice(&gid.to_be_bytes());
    inner.extend_from_slice(&lep.to_be_bytes());
    inner.extend_from_slice(&pseq.to_be_bytes());
    inner.extend_from_slice(&plep.to_be_bytes());
    inner.extend_from_slice(&lhw.to_be_bytes());
    inner.extend_from_slice(&1i32.to_be_bytes());
    inner.extend_from_slice(&(wrec.len() as u32).to_be_bytes());
    inner.extend_from_slice(&wrec);
    let mut out = Vec::new();
    out.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc32c(&inner).to_be_bytes());
    out.extend_from_slice(&inner);
    out
}

fn build_lease_nack_frame(key: &[u8], epoch: i64, promised: i64) -> Vec<u8> {
    let lo = crc32c(key) as i64;
    let mut hi: i64 = 2166136261 & 0x7FFF_FFFF;
    for &b in key {
        hi = ((hi ^ b as i64) * 16777619) & 0x7FFF_FFFF;
    }
    let kh = (hi << 32) | lo;
    let mut inner = Vec::new();
    inner.extend_from_slice(&24i16.to_be_bytes());
    inner.extend_from_slice(&1i16.to_be_bytes());
    inner.extend_from_slice(&kh.to_be_bytes());
    inner.extend_from_slice(&(key.len() as i16).to_be_bytes());
    inner.extend_from_slice(key);
    inner.extend_from_slice(&epoch.to_be_bytes());
    inner.extend_from_slice(&promised.to_be_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    out.extend_from_slice(&crc32c(&inner).to_be_bytes());
    out.extend_from_slice(&inner);
    out
}

fn req_ready(corr: i32) -> Vec<u8> {
    build_kafka_frame(32006, 0, corr, b"CMREADY1")
}

fn req_drain(corr: i32) -> Vec<u8> {
    build_kafka_frame(32007, 0, corr, b"CMDRAIN1")
}

#[cfg(target_os = "linux")]
fn read_proc_rss_kib(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn read_proc_rss_kib(pid: u32) -> Option<u64> {
    let r = common::rusage_v2(pid)?;
    let bytes = if r.ri_resident_size > 0 { r.ri_resident_size } else { r.ri_phys_footprint };
    (bytes > 0).then_some(bytes.div_ceil(1024))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_proc_rss_kib(_pid: u32) -> Option<u64> {
    None
}

fn git_head_short() -> String {
    Command::new("git")
        .current_dir(repo())
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

struct TcpFaultProxy {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TcpFaultProxy {
    fn start(
        listen_port: u16,
        target_port: u16,
        partitioned: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        use std::net::{Shutdown, TcpListener};
        use std::sync::atomic::Ordering;

        let listener = TcpListener::bind(("127.0.0.1", listen_port)).expect("proxy bind");
        listener.set_nonblocking(true).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((cli, _)) => {
                        if partitioned.load(Ordering::SeqCst) {
                            let _ = cli.shutdown(Shutdown::Both);
                            continue;
                        }
                        let part_c = partitioned.clone();
                        let stop_c = stop_bg.clone();
                        std::thread::spawn(move || {
                            let srv = match TcpStream::connect_timeout(
                                &std::net::SocketAddr::from(([127, 0, 0, 1], target_port)),
                                Duration::from_millis(200),
                            ) {
                                Ok(s) => s,
                                Err(_) => return,
                            };
                            let _ = cli.set_nonblocking(false);
                            let _ = srv.set_nonblocking(false);
                            let _ = cli.set_read_timeout(Some(Duration::from_millis(25)));
                            let _ = srv.set_read_timeout(Some(Duration::from_millis(25)));
                            let Ok(mut cli_r) = cli.try_clone() else { return; };
                            let Ok(mut srv_w) = srv.try_clone() else { return; };
                            let mut srv_r = srv;
                            let mut cli_w = cli;

                            let part_a = part_c.clone();
                            let stop_a = stop_c.clone();
                            let done_a = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                            let done_b = done_a.clone();
                            let t1 = std::thread::spawn(move || {
                                let mut buf = [0u8; 4096];
                                while !stop_a.load(Ordering::Relaxed)
                                    && !part_a.load(Ordering::SeqCst)
                                    && !done_a.load(Ordering::Relaxed)
                                {
                                    match cli_r.read(&mut buf) {
                                        Ok(0) => break,
                                        Ok(n) => {
                                            if part_a.load(Ordering::SeqCst) || srv_w.write_all(&buf[..n]).is_err() {
                                                break;
                                            }
                                        }
                                        Err(ref e)
                                            if e.kind() == std::io::ErrorKind::WouldBlock
                                                || e.kind() == std::io::ErrorKind::TimedOut => {}
                                        Err(_) => break,
                                    }
                                }
                                done_a.store(true, Ordering::Relaxed);
                                let _ = srv_w.shutdown(Shutdown::Both);
                            });

                            let mut buf = [0u8; 4096];
                            while !stop_c.load(Ordering::Relaxed)
                                && !part_c.load(Ordering::SeqCst)
                                && !done_b.load(Ordering::Relaxed)
                            {
                                match srv_r.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        if part_c.load(Ordering::SeqCst) || cli_w.write_all(&buf[..n]).is_err() {
                                            break;
                                        }
                                    }
                                    Err(ref e)
                                        if e.kind() == std::io::ErrorKind::WouldBlock
                                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                                    Err(_) => break,
                                }
                            }
                            done_b.store(true, Ordering::Relaxed);
                            let _ = cli_w.shutdown(Shutdown::Both);
                            let _ = t1.join();
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { stop, handle: Some(handle) }
    }
}

impl Drop for TcpFaultProxy {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn t19_regression_follower_keeps_promised_lease_epoch_across_restart() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_reg_fprom", &["-O2", "-Wall", "-Werror"]);
    let ports = common::free_ports(9);
    let cp = [ports[0], ports[1], ports[2]];
    let rp = [ports[3], ports[4], ports[5]];
    let lp = [ports[6], ports[7], ports[8]];
    let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("reg_fprom_n{i}"))).collect();
    for d in &dirs {
        let _ = fs::remove_dir_all(d);
    }

    let n0 = S1Proc::start_lease_node(&bin_o2, &dirs[0], "fsync", "events:1", 0, cp[0], &cp, rp[0], &rp, lp[0], &lp, false);
    let n1 = S1Proc::start_lease_node(&bin_o2, &dirs[1], "fsync", "events:1", 1, cp[1], &cp, rp[1], &rp, lp[1], &lp, false);
    let n2 = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);

    {
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s0.write_all(&req_elect(1, 0)).unwrap();
        assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0 epoch=1"));
        s0.write_all(&req_produce(2, -1, "events", 0, &build_v2_batch(0, 0, &[(b"k", b"v0")]))).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);
        s0.write_all(&req_sync_peers(3, 0)).unwrap();
        assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
    }

    std::thread::sleep(Duration::from_millis(2150));

    // Send Prepare(group/0, epoch=2) directly to n2's voter -> n2 durably promises epoch 2
    {
        let mut sl2 = TcpStream::connect(("127.0.0.1", lp[2])).unwrap();
        sl2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        sl2.write_all(&build_lease_prepare_frame(b"group/0", 2, 1, 1)).unwrap();
        let mut hdr = [0u8; 8];
        sl2.read_exact(&mut hdr).unwrap();
        let plen = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
        let mut body = vec![0u8; plen];
        sl2.read_exact(&mut body).unwrap();
        assert_eq!(body[21], 1);
        assert_eq!(i64::from_be_bytes(body[30..38].try_into().unwrap()), 2);
    }

    let stale_app = build_repl_append_frame(0, 1, 0, 1, 0, 0, 1, 1, &build_v2_batch(0, 0, &[(b"k", b"stale1")]));
    let send_repl_append = |port: u16| -> (i32, i64) {
        let mut sr = TcpStream::connect(("127.0.0.1", port)).unwrap();
        sr.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        sr.write_all(&stale_app).unwrap();
        let mut hdr = [0u8; 8];
        sr.read_exact(&mut hdr).unwrap();
        let flen = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
        let mut body = vec![0u8; flen];
        sr.read_exact(&mut body).unwrap();
        assert_eq!(&body[0..4], b"REPL", "REPL ACK frame missing magic");
        let ack_ep = i32::from_be_bytes(body[12..16].try_into().unwrap());
        let dseq = i64::from_be_bytes(body[20..28].try_into().unwrap());
        (ack_ep, dseq)
    };

    // Before restart: n2 rejects stale epoch 1
    let (ep_before, seq_before) = send_repl_append(rp[2]);
    assert!(ep_before >= 2 && seq_before == -1, "before restart expected reject, got ep={ep_before} seq={seq_before}");

    // Restart n2: n2 MUST still reject stale epoch 1 (promised=2 persisted in lease_voter.log)
    n2.sigkill();
    let n2b = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);
    let (ep_after, seq_after) = send_repl_append(rp[2]);
    assert!(
        ep_after >= 2 && seq_after == -1,
        "after restart follower acked stale leader_epoch=1 despite promised=2 in lease_voter.log: ep={ep_after} seq={seq_after}"
    );

    n0.clean_shutdown();
    n1.clean_shutdown();
    n2b.clean_shutdown();
}

#[test]
fn t20_frc2_hdr_crc_4mib_err10_repl_magic_trunc_reply_and_lease_nack() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_t20_o2", &["-O2", "-Wall", "-Werror"]);

    // Part A: frc2_ corrupt plen header CRC rejected on crash recovery without OOM + 4 MiB Produce error 10
    {
        let dir = scratch().join("t20_frc2_4mib");
        let _ = fs::remove_dir_all(&dir);
        let proc = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();

            // Oversized Produce batch: 4 MiB + 1 byte -> Kafka error 10 (MESSAGE_TOO_LARGE)
            let oversized = vec![0u8; 4 * 1024 * 1024 + 1];
            s.write_all(&req_produce(1, -1, "events", 0, &oversized)).unwrap();
            let (c1, err1, base1) = parse_produce_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((c1, err1, base1), (1, 10, -1), "expected MESSAGE_TOO_LARGE (10)");

            // Valid Produce on the same connection still succeeds cleanly
            for k in 0..3i32 {
                let b = build_v2_batch(0, 0, &[(b"k", format!("v{k}").as_bytes())]);
                s.write_all(&req_produce(10 + k, -1, "events", 0, &b)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (10 + k, 0, k as i64));
            }
        }
        proc.sigkill();

        // Append a corrupt frc2_ header claiming plen=0x7FFF_FFFF (2 GiB) with bad hdr_crc32c!
        let wal0 = dir.join("wal-00000000000000000000.log");
        let good_len = fs::metadata(&wal0).unwrap().len();
        {
            let mut f = OpenOptions::new().append(true).open(&wal0).unwrap();
            let mut bad_hdr = [0u8; 16];
            bad_hdr[0..4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
            bad_hdr[4..8].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
            f.write_all(&bad_hdr).unwrap();
            f.sync_all().unwrap();
        }

        // Crash recovery MUST reject via hdr_crc32c, truncate back to good_len, and preserve all 3 records
        let proc2 = S1Proc::start(&bin_o2, &dir, "fsync", "events:1", None, false);
        assert_eq!(fs::metadata(&wal0).unwrap().len(), good_len, "corrupt frc2_ plen not truncated");
        {
            let mut s = TcpStream::connect(("127.0.0.1", proc2.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s.write_all(&req_fetch(20, "events", 0, 0, 65536)).unwrap();
            let (_, ferr, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s).unwrap());
            assert_eq!((ferr, hw), (0, 3));
            assert_eq!(extract_batch_base_offsets(&data).len(), 3);
        }
        proc2.clean_shutdown();
    }

    // Part B: "REPL" magic, Truncate(34) response on mismatch, and Lease Nack(24) handling
    {
        let ports = common::free_ports(9);
        let cp = [ports[0], ports[1], ports[2]];
        let rp = [ports[3], ports[4], ports[5]];
        let lp = [ports[6], ports[7], ports[8]];
        let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("t20_wire_n{i}"))).collect();
        for d in &dirs {
            let _ = fs::remove_dir_all(d);
        }
        let n0 = S1Proc::start_lease_node(&bin_o2, &dirs[0], "fsync", "events:1", 0, cp[0], &cp, rp[0], &rp, lp[0], &lp, false);
        let n1 = S1Proc::start_lease_node(&bin_o2, &dirs[1], "fsync", "events:1", 1, cp[1], &cp, rp[1], &rp, lp[1], &lp, false);
        let n2 = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);

        // 1. Bad REPL magic on repl_port -> connection closed cleanly without crashing node
        {
            let mut sr = TcpStream::connect(("127.0.0.1", rp[1])).unwrap();
            sr.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut bad = build_repl_append_frame(0, 1, -1, -1, 0, 0, 0, 0, &build_v2_batch(0, 0, &[(b"k", b"v")]));
            bad[8..12].copy_from_slice(b"NOPE");
            let new_crc = crc32c(&bad[8..]);
            bad[4..8].copy_from_slice(&new_crc.to_be_bytes());
            sr.write_all(&bad).unwrap();
            let mut hdr = [0u8; 8];
            assert!(sr.read_exact(&mut hdr).is_err(), "bad REPL magic must be rejected");
        }

        // 2. Valid REPL Append with prev_group_seq gap -> returns "REPL" Truncate(34)
        {
            let mut sr = TcpStream::connect(("127.0.0.1", rp[1])).unwrap();
            sr.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let gap = build_repl_append_frame(0, 2, 5, 2, 0, 0, 6, 6, &build_v2_batch(0, 0, &[(b"k", b"gap")]));
            sr.write_all(&gap).unwrap();
            let mut hdr = [0u8; 8];
            sr.read_exact(&mut hdr).unwrap();
            let flen = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
            let mut body = vec![0u8; flen];
            sr.read_exact(&mut body).unwrap();
            assert_eq!(&body[0..4], b"REPL");
            assert_eq!(u16::from_be_bytes(body[4..6].try_into().unwrap()), 34, "expected Truncate(34)");
        }

        // 3. Lease Nack(24) sent to n2's lease_port -> returns clean Nack(24) and bumps owner promised epoch to 7
        {
            let mut sl = TcpStream::connect(("127.0.0.1", lp[2])).unwrap();
            sl.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            sl.write_all(&build_lease_nack_frame(b"group/0", 3, 7)).unwrap();
            let mut hdr = [0u8; 8];
            sl.read_exact(&mut hdr).unwrap();
            let flen = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
            let mut body = vec![0u8; flen];
            sl.read_exact(&mut body).unwrap();
            assert_eq!(u16::from_be_bytes(body[0..2].try_into().unwrap()), 24, "expected Nack(24) echo, not Promise/Accepted");
            // Verify owner bumped promised epoch to 7: REPL Append with leader_epoch=6 is rejected!
            let mut sr = TcpStream::connect(("127.0.0.1", rp[2])).unwrap();
            sr.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let stale = build_repl_append_frame(0, 6, -1, -1, 0, 0, 0, 0, &build_v2_batch(0, 0, &[(b"k", b"s6")]));
            sr.write_all(&stale).unwrap();
            let mut rhdr = [0u8; 8];
            sr.read_exact(&mut rhdr).unwrap();
            let rlen = u32::from_be_bytes(rhdr[0..4].try_into().unwrap()) as usize;
            let mut rbody = vec![0u8; rlen];
            sr.read_exact(&mut rbody).unwrap();
            assert_eq!(&rbody[0..4], b"REPL");
            let ack_ep = i32::from_be_bytes(rbody[12..16].try_into().unwrap());
            let dseq = i64::from_be_bytes(rbody[20..28].try_into().unwrap());
            assert!(ack_ep >= 7 && dseq == -1, "Nack(24) did not fence epoch 6: ack_ep={ack_ep} dseq={dseq}");
        }

        n0.clean_shutdown();
        n1.clean_shutdown();
        n2.clean_shutdown();
    }
}

#[test]
fn t21_atomic_multigroup_truncate_post_hw_ftab_and_election_tail_sync() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_t21_o2", &["-O2", "-Wall", "-Werror"]);
    let ports = common::free_ports(9);
    let cp = [ports[0], ports[1], ports[2]];
    let rp = [ports[3], ports[4], ports[5]];
    let lp = [ports[6], ports[7], ports[8]];
    let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("t21_trunc_n{i}"))).collect();
    for d in &dirs {
        let _ = fs::remove_dir_all(d);
    }

    let n0 = S1Proc::start_lease_node(&bin_o2, &dirs[0], "fsync", "events:2", 0, cp[0], &cp, rp[0], &rp, lp[0], &lp, false);
    let n1 = S1Proc::start_lease_node(&bin_o2, &dirs[1], "fsync", "events:2", 1, cp[1], &cp, rp[1], &rp, lp[1], &lp, false);
    let n2 = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:2", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);

    let pid_g0 = 1i64 << 20;
    let pid_g1 = 2i64 << 20;

    // Elect n0 for group 0 and group 1; produce committed records (including a 2.5 MiB >2 MiB window batch on group 1) and sync all 3 nodes
    let big_val: Vec<u8> = (0..(2_621_440usize)).map(|i| ((i * 31 + 17) & 0xFF) as u8).collect();
    let b_g1_big = build_v2_batch_idemp(0, 0, pid_g1, 2, 1, &[(b"g1-big", &big_val)]);
    assert!(b_g1_big.len() > 2 * 1024 * 1024 && b_g1_big.len() < 4 * 1024 * 1024);
    {
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        s0.write_all(&req_elect(1, 0)).unwrap();
        assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0"));
        s0.write_all(&req_elect(2, 1)).unwrap();
        assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0"));

        let b_g0 = build_v2_batch_idemp(0, 0, pid_g0, 1, 0, &[(b"g0", b"committed0")]);
        s0.write_all(&req_produce(3, -1, "events", 0, &b_g0)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);

        let b_g1a = build_v2_batch_idemp(0, 0, pid_g1, 2, 0, &[(b"g1", b"sib0")]);
        s0.write_all(&req_produce(4, -1, "events", 1, &b_g1a)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);

        s0.write_all(&req_produce(5, -1, "events", 1, &b_g1_big)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);

        let b_g1c = build_v2_batch_idemp(0, 0, pid_g1, 2, 2, &[(b"g1", b"sib2-after-big")]);
        s0.write_all(&req_produce(6, -1, "events", 1, &b_g1c)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()).1, 0);

        s0.write_all(&req_sync_peers(7, 0)).unwrap();
        assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
        s0.write_all(&req_sync_peers(8, 1)).unwrap();
        assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
    }

    // Kill n2, inject an uncommitted diverged record for group 0 (seq=1, epoch=1, prodEpoch=5 > committed) into n2's WAL!
    n2.sigkill();
    let _ = fs::remove_file(dirs[2].join("clean.marker"));
    {
        let wal0 = dirs[2].join("wal-00000000000000000000.log");
        let div_batch = build_v2_batch_idemp(1, 1, pid_g0, 5, 0, &[(b"g0", b"diverged-uncommitted")]);
        let rec = build_frc2_wal_rec(0, 1, 1, 1, &div_batch);
        let mut f = OpenOptions::new().append(true).open(&wal0).unwrap();
        f.write_all(&rec).unwrap();
        f.sync_all().unwrap();
    }

    // Restart n2; wait for lease expiry and elect n1 as leader at epoch 2 for BOTH groups!
    let n2b = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:2", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);
    std::thread::sleep(Duration::from_millis(2150));

    // n1 elects for group 0 & group 1 -> triggers election tail-sync & KIP-101 TruncateReply(35) on n2!
    {
        let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
        s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s1.write_all(&req_elect(10, 0)).unwrap();
        let e10 = String::from_utf8_lossy(&read_kafka_frame(&mut s1).unwrap()[4..]).to_string();
        assert!(e10.starts_with("OK leader=1 epoch="), "n1 group 0 elect failed: {e10}");
        s1.write_all(&req_elect(11, 1)).unwrap();
        let e11 = String::from_utf8_lossy(&read_kafka_frame(&mut s1).unwrap()[4..]).to_string();
        assert!(e11.starts_with("OK leader=1 epoch="), "n1 group 1 elect failed: {e11}");

        // Produce on group 0 with prodEpoch=2 (LOWER than n2's uncommitted diverged prodEpoch=5)
        let b_g0_ep2 = build_v2_batch_idemp(0, 0, pid_g0, 2, 0, &[(b"g0", b"ep2-legit")]);
        s1.write_all(&req_produce(12, -1, "events", 0, &b_g0_ep2)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()), (12, 0, 1));
        s1.write_all(&req_sync_peers(13, 0)).unwrap();
        assert!(&read_kafka_frame(&mut s1).unwrap()[4..6] == b"OK");
        s1.write_all(&req_sync_peers(14, 1)).unwrap();
        assert!(&read_kafka_frame(&mut s1).unwrap()[4..6] == b"OK");
    }

    // Now elect n2 as leader at epoch 3 for BOTH groups to verify:
    // (1) group 0 was cleanly truncated & caught up without ftab poisoned by prodEpoch=5 (prodEpoch=2 seq=1 accepted!)
    // (2) sibling group 1 preserved ALL committed records [0, 1] across group 0's atomic truncation!
    // (3) election tail sync commits any uncommitted tail immediately on election win!
    std::thread::sleep(Duration::from_millis(2150));
    {
        let mut s2 = TcpStream::connect(("127.0.0.1", cp[2])).unwrap();
        s2.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s2.write_all(&req_elect(20, 0)).unwrap();
        let e20 = String::from_utf8_lossy(&read_kafka_frame(&mut s2).unwrap()[4..]).to_string();
        assert!(e20.starts_with("OK leader=2 epoch="), "n2 group 0 elect failed: {e20}");
        s2.write_all(&req_elect(21, 1)).unwrap();
        let e21 = String::from_utf8_lossy(&read_kafka_frame(&mut s2).unwrap()[4..]).to_string();
        assert!(e21.starts_with("OK leader=2 epoch="), "n2 group 1 elect failed: {e21}");

        // Fetch sibling group 1 (partition 1) on n2 -> all 3 committed offsets [0, 1 (2.5 MiB), 2] MUST survive crash recovery AND group 0 atomic truncate intact!
        s2.write_all(&req_fetch(22, "events", 1, 0, 4 * 1024 * 1024)).unwrap();
        let (_, ferr1, hw1, data1) = parse_fetch_resp(&read_kafka_frame(&mut s2).unwrap());
        assert_eq!((ferr1, hw1), (0, 3), "sibling group 1 lost committed records (incl. 2.5 MiB batch) during crash recovery / group 0 truncate!");
        let g1_batches = extract_batch_base_offsets(&data1);
        assert_eq!(g1_batches.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(g1_batches[1].2, b_g1_big.len(), "2.5 MiB batch size mismatch after recovery + rec_truncate_group");
        let big_off = g1_batches[0].2;
        let big_slice = &data1[big_off..big_off + g1_batches[1].2];
        assert_eq!(
            &big_slice[big_slice.len() - 1 - big_val.len()..big_slice.len() - 1],
            big_val.as_slice(),
            "2.5 MiB batch payload corrupted across crash recovery + rec_truncate_group"
        );

        // Produce prodEpoch=2 seq=1 on group 0 on n2 -> MUST succeed (proves uncommitted prodEpoch=5 did NOT poison ftab!)
        let b_g0_next = build_v2_batch_idemp(0, 0, pid_g0, 2, 1, &[(b"g0", b"ep2-seq1")]);
        s2.write_all(&req_produce(23, -1, "events", 0, &b_g0_next)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s2).unwrap()), (23, 0, 2));

        // Fetch group 0 on n2 -> exact offsets [0, 1, 2], hw=3
        s2.write_all(&req_fetch(24, "events", 0, 0, 65536)).unwrap();
        let (_, ferr0, hw0, data0) = parse_fetch_resp(&read_kafka_frame(&mut s2).unwrap());
        assert_eq!((ferr0, hw0), (0, 3));
        assert_eq!(extract_batch_base_offsets(&data0).iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    n0.clean_shutdown();
    n1.clean_shutdown();
    n2b.clean_shutdown();
}

#[test]
fn t22_ready_gating_drain_handoff_under_100ms_p_b3_rss_and_p_b4_clean_start() {
    let _bench_guard = BENCH_DISK_RW.write().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_t22_o2", &["-O2", "-Wall", "-Werror"]);
    let commit = git_head_short();

    // Part A: 3-process real-binary CMREADY1 gating + CMDRAIN1 < 100 ms leadership handoff
    let drain_handoff_ms: f64;
    {
        let ports = common::free_ports(9);
        let cp = [ports[0], ports[1], ports[2]];
        let rp = [ports[3], ports[4], ports[5]];
        let lp = [ports[6], ports[7], ports[8]];
        let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("t22_drain_n{i}"))).collect();
        for d in &dirs {
            let _ = fs::remove_dir_all(d);
        }
        let mut n0 = S1Proc::start_lease_node(&bin_o2, &dirs[0], "fsync", "events:1", 0, cp[0], &cp, rp[0], &rp, lp[0], &lp, false);
        let n1 = S1Proc::start_lease_node(&bin_o2, &dirs[1], "fsync", "events:1", 1, cp[1], &cp, rp[1], &rp, lp[1], &lp, false);
        let n2 = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);

        // Fresh cluster nodes report READY on CMREADY1
        for &port in &cp {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.write_all(&req_ready(1)).unwrap();
            let resp = read_kafka_frame(&mut s).unwrap();
            assert_eq!(&resp[4..], b"READY", "expected READY on fresh node");
        }

        // n0 wins election for group/0 and produces 3 committed batches
        {
            let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            s0.write_all(&req_elect(2, 0)).unwrap();
            assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0 epoch=1"));
            for k in 0..3i32 {
                let b = build_v2_batch(0, 0, &[(b"k", format!("pre-{k}").as_bytes())]);
                s0.write_all(&req_produce(10 + k, -1, "events", 0, &b)).unwrap();
                assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (10 + k, 0, k as i64));
            }
            s0.write_all(&req_sync_peers(15, 0)).unwrap();
            assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
        }

        // Measure graceful CMDRAIN1 on n0 -> n1 acquires leadership & serves Produce in < 100 ms!
        let t_drain = Instant::now();
        {
            let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
            s0.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s0.write_all(&req_drain(20)).unwrap();
            let dr = read_kafka_frame(&mut s0).unwrap();
            let dtxt = String::from_utf8_lossy(&dr[4..]);
            assert!(dtxt.starts_with("OK drained=1"), "bad CMDRAIN1 reply: {dtxt}");
        }
        let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
        s1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s1.write_all(&req_elect(21, 0)).unwrap();
        let er = read_kafka_frame(&mut s1).unwrap();
        let etxt = String::from_utf8_lossy(&er[4..]);
        assert!(etxt.starts_with("OK leader=1 epoch=2"), "n1 election after CMDRAIN1 failed: {etxt}");
        let b_after = build_v2_batch(0, 0, &[(b"k", b"post-drain")]);
        s1.write_all(&req_produce(22, -1, "events", 0, &b_after)).unwrap();
        assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()), (22, 0, 3));
        drain_handoff_ms = t_drain.elapsed().as_secs_f64() * 1000.0;

        // Verify n0 exited cleanly and wrote clean.marker
        let st0 = n0.child.take().unwrap().wait().expect("wait n0 drain exit");
        assert!(st0.success(), "n0 CMDRAIN1 exit code {:?}", st0.code());
        assert!(dirs[0].join("clean.marker").exists(), "CMDRAIN1 must write clean.marker");

        // Verify crash-rejoin CMREADY1 gating: SIGKILL n2, restart -> NOT_READY until caught up -> READY
        n2.sigkill();
        let _ = fs::remove_file(dirs[2].join("clean.marker"));
        let n2b = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &rp, lp[2], &lp, false);
        {
            let mut s2 = TcpStream::connect(("127.0.0.1", cp[2])).unwrap();
            s2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s2.write_all(&req_ready(30)).unwrap();
            let r_before = read_kafka_frame(&mut s2).unwrap();
            assert_eq!(&r_before[4..], b"NOT_READY", "crash-rejoining node must report NOT_READY before catchup");

            s1.write_all(&req_sync_peers(31, 0)).unwrap();
            assert!(&read_kafka_frame(&mut s1).unwrap()[4..6] == b"OK");

            s2.write_all(&req_ready(32)).unwrap();
            let r_after = read_kafka_frame(&mut s2).unwrap();
            assert_eq!(&r_after[4..], b"READY", "rejoined node must report READY after catchup");
        }
        n1.clean_shutdown();
        n2b.clean_shutdown();
    }
    assert!(
        drain_handoff_ms < 100.0,
        "CMDRAIN1 3-process leadership handoff exceeded 100 ms budget: {drain_handoff_ms:.2} ms"
    );

    // Part B: P-B3 (500 partitions / 70 concurrent live TCP connections RSS <= 128 MiB) & P-B4 (clean-start < 10 ms)
    let dir500 = scratch().join("t22_p500_rss");
    let _ = fs::remove_dir_all(&dir500);
    let rss_mib: f64;
    {
        let proc = S1Proc::start(&bin_o2, &dir500, "fsync", "t0:250,t1:250", None, false);
        let pid = proc.child.as_ref().unwrap().id();
        let mut conns = Vec::with_capacity(70);
        for c in 0..70usize {
            let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let topic = if c < 35 { "t0" } else { "t1" };
            let part = ((c * 7) % 250) as i32;
            let b = build_v2_batch(0, 0, &[(b"k", format!("conn-{c}").as_bytes())]);
            s.write_all(&req_produce((c + 1) as i32, -1, topic, part, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()).1, 0);
            conns.push(s);
        }
        let rss_kib = read_proc_rss_kib(pid).expect("read process RSS (VmRSS on Linux / rusage_v2 on macOS)");
        rss_mib = (rss_kib as f64) / 1024.0;
        drop(conns);
        proc.clean_shutdown();
    }
    assert!(rss_mib <= 128.0, "P-B3 RSS {rss_mib:.2} MiB exceeded 128 MiB budget");

    // Clean restart (P-B4): measure time from process start until CMREADY1 returns READY (< 10 ms)
    let t_clean = Instant::now();
    let proc_clean = S1Proc::start(&bin_o2, &dir500, "fsync", "t0:250,t1:250", None, false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc_clean.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&req_ready(1)).unwrap();
        let r = read_kafka_frame(&mut s).unwrap();
        assert_eq!(&r[4..], b"READY");
    }
    let clean_ready_ms = t_clean.elapsed().as_secs_f64() * 1000.0;
    proc_clean.clean_shutdown();

    eprintln!(
        "PROVENANCE commit={commit} flags=\"gcc -O2 -Wall -Werror\" os={} arch={} \
         broker_drain_handoff_ms={drain_handoff_ms:.2} P-B3_rss_mib={rss_mib:.2} (500p/70conns, budget<=128MiB) \
         P-B4_clean_ready_ms={clean_ready_ms:.2} (budget<10ms)",
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    assert!(
        clean_ready_ms < 10.0,
        "P-B4 clean start CMREADY1 exceeded 10 ms pre-registered budget: {clean_ready_ms:.2} ms"
    );
}

#[test]
fn t23_3proc_real_binary_2v1_network_partition_via_tcp_fault_proxy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_t23_o2", &["-O2", "-Wall", "-Werror"]);

    let ports = common::free_ports(15);
    let cp = [ports[0], ports[1], ports[2]];
    let rp = [ports[3], ports[4], ports[5]];
    let lp = [ports[6], ports[7], ports[8]];
    // 6 proxy ports isolating node 0 from {node 1, node 2} on BOTH repl and lease ports
    let px_r0 = ports[9];
    let px_l0 = ports[10];
    let px_r1 = ports[11];
    let px_r2 = ports[12];
    let px_l1 = ports[13];
    let px_l2 = ports[14];

    let partitioned = Arc::new(AtomicBool::new(false));
    let _p_r0 = TcpFaultProxy::start(px_r0, rp[0], partitioned.clone());
    let _p_l0 = TcpFaultProxy::start(px_l0, lp[0], partitioned.clone());
    let _p_r1 = TcpFaultProxy::start(px_r1, rp[1], partitioned.clone());
    let _p_r2 = TcpFaultProxy::start(px_r2, rp[2], partitioned.clone());
    let _p_l1 = TcpFaultProxy::start(px_l1, lp[1], partitioned.clone());
    let _p_l2 = TcpFaultProxy::start(px_l2, lp[2], partitioned.clone());

    let dirs: Vec<PathBuf> = (0..3).map(|i| scratch().join(format!("t23_cap_n{i}"))).collect();
    for d in &dirs {
        let _ = fs::remove_dir_all(d);
    }

    let n0_rp = [rp[0], px_r1, px_r2];
    let n0_lp = [lp[0], px_l1, px_l2];
    let maj_rp = [px_r0, rp[1], rp[2]];
    let maj_lp = [px_l0, lp[1], lp[2]];

    let n0 = S1Proc::start_lease_node(&bin_o2, &dirs[0], "fsync", "events:1", 0, cp[0], &cp, rp[0], &n0_rp, lp[0], &n0_lp, false);
    let n1 = S1Proc::start_lease_node(&bin_o2, &dirs[1], "fsync", "events:1", 1, cp[1], &cp, rp[1], &maj_rp, lp[1], &maj_lp, false);
    let n2 = S1Proc::start_lease_node(&bin_o2, &dirs[2], "fsync", "events:1", 2, cp[2], &cp, rp[2], &maj_rp, lp[2], &maj_lp, false);

    // Phase 1: Healthy cluster -> n0 wins epoch 1 and writes 5 acked records [0..4]
    {
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s0.write_all(&req_elect(1, 0)).unwrap();
        assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0 epoch=1"));
        for k in 0..5i32 {
            let b = build_v2_batch(0, 0, &[(b"p1", format!("v{k}").as_bytes())]);
            s0.write_all(&req_produce(10 + k, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s0).unwrap()), (10 + k, 0, k as i64));
        }
        s0.write_all(&req_sync_peers(20, 0)).unwrap();
        assert!(&read_kafka_frame(&mut s0).unwrap()[4..6] == b"OK");
    }

    // Phase 2: Cut network between minority {n0} and majority {n1, n2}!
    partitioned.store(true, Ordering::SeqCst);

    // Minority n0 MUST ack 0 writes during partition!
    {
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let b_min = build_v2_batch(0, 0, &[(b"min", b"unacked")]);
        s0.write_all(&req_produce(30, -1, "events", 0, &b_min)).unwrap();
        let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s0).unwrap());
        assert_ne!(err, 0, "minority n0 MUST NOT ack writes under 2-vs-1 partition");
    }

    // Wait TTL*(1+rho) = 2150 ms so voters {n1, n2} expire n0's lease
    std::thread::sleep(Duration::from_millis(2150));

    // Majority {n1, n2} elects n1 at epoch 2 and commits 5 MORE acked records [5..9]
    {
        let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
        s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s1.write_all(&req_elect(40, 0)).unwrap();
        let er = read_kafka_frame(&mut s1).unwrap();
        let etxt = String::from_utf8_lossy(&er[4..]);
        assert!(etxt.starts_with("OK leader=1 epoch=2"), "majority election failed: {etxt}");

        for k in 5..10i32 {
            let b = build_v2_batch(0, 0, &[(b"p2", format!("maj-{k}").as_bytes())]);
            s1.write_all(&req_produce(50 + k, -1, "events", 0, &b)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s1).unwrap()), (50 + k, 0, k as i64));
        }

        // Minority n0 is now self-fenced and rejects writes with error 6
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let b_stale = build_v2_batch(0, 0, &[(b"min", b"self-fenced")]);
        s0.write_all(&req_produce(60, -1, "events", 0, &b_stale)).unwrap();
        let (_, err, _) = parse_produce_resp(&read_kafka_frame(&mut s0).unwrap());
        assert_eq!(err, 6, "expired minority n0 must self-fence with NOT_LEADER_OR_FOLLOWER (6)");
    }

    // Phase 3: Heal partition -> n1 reconciles n0 (truncating minority unacked tail & replicating [5..9])
    partitioned.store(false, Ordering::SeqCst);
    {
        let mut s1 = TcpStream::connect(("127.0.0.1", cp[1])).unwrap();
        s1.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s1.write_all(&req_sync_peers(70, 0)).unwrap();
        let sr = read_kafka_frame(&mut s1).unwrap();
        assert!(&sr[4..6] == b"OK", "heal sync failed: {}", String::from_utf8_lossy(&sr[4..]));

        s1.write_all(&req_fetch(71, "events", 0, 0, 65536)).unwrap();
        let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s1).unwrap());
        assert_eq!((err, hw), (0, 10));
        assert_eq!(extract_batch_base_offsets(&data).iter().map(|x| x.0).collect::<Vec<_>>(), (0..10i64).collect::<Vec<_>>());
    }

    // Elect healed n0 at epoch 3 after lease expiry to prove n0 holds all 10 acked records [0..9] with 0 loss!
    std::thread::sleep(Duration::from_millis(2150));
    {
        let mut s0 = TcpStream::connect(("127.0.0.1", cp[0])).unwrap();
        s0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s0.write_all(&req_elect(80, 0)).unwrap();
        assert!(String::from_utf8_lossy(&read_kafka_frame(&mut s0).unwrap()[4..]).starts_with("OK leader=0 epoch=3"));
        s0.write_all(&req_fetch(81, "events", 0, 0, 65536)).unwrap();
        let (_, err, hw, data) = parse_fetch_resp(&read_kafka_frame(&mut s0).unwrap());
        assert_eq!((err, hw), (0, 10), "healed n0 missing acked records after 2-vs-1 partition");
        assert_eq!(extract_batch_base_offsets(&data).iter().map(|x| x.0).collect::<Vec<_>>(), (0..10i64).collect::<Vec<_>>());
    }

    n0.clean_shutdown();
    n1.clean_shutdown();
    n2.clean_shutdown();
}

#[test]
fn t24_256_partition_ledger_ev1_producer_epoch_47_fencing() {
    let _disk_guard = BENCH_DISK_RW.read().unwrap_or_else(|e| e.into_inner());
    let bin_o2 = build_s1_binary("s1_t24_o2", &["-O2", "-Wall", "-Werror"]);
    let dir = scratch().join("t24_ledger_256");
    let _ = fs::remove_dir_all(&dir);

    let proc = S1Proc::start(&bin_o2, &dir, "fsync", "ledger.ev1:256", None, false);
    {
        let mut s = TcpStream::connect(("127.0.0.1", proc.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();

        // Metadata confirms all 256 partitions [0..255] of ledger.ev1
        s.write_all(&req_metadata(1, Some(&["ledger.ev1"]))).unwrap();
        let md = parse_metadata_resp(&read_kafka_frame(&mut s).unwrap());
        assert_eq!(md.len(), 1);
        assert_eq!(md[0].0, 0);
        assert_eq!(md[0].2.len(), 256);

        let unified_pid = |slot: i64, lease_ep: i64| -> (i64, i16) {
            (((slot & 255) << 20) | ((lease_ep >> 15) & 0xF_FFFF), (lease_ep & 32767) as i16)
        };

        let mut corr = 10i32;
        for slot in [0i64, 1, 17, 127, 255] {
            let part = slot as i32;
            // Epoch 1 writes initial event
            let (pid1, pe1) = unified_pid(slot, 1);
            let b1 = build_v2_batch_idemp(0, 0, pid1, pe1, 0, &[(b"ev", b"ep1")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &b1)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 0, 0));
            corr += 1;

            // Takeover at epoch 2 writes eager FenceBarrier
            let (pid2, pe2) = unified_pid(slot, 2);
            let bar = build_v2_batch_idemp(0, 0, pid2, pe2, 0, &[(b"barrier", b"ep2")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &bar)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 0, 1));
            corr += 1;

            // Stale epoch 1 writer MUST be rejected with Kafka error 47 (INVALID_PRODUCER_EPOCH)
            let stale1 = build_v2_batch_idemp(0, 0, pid1, pe1, 1, &[(b"ev", b"zombie-ep1")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &stale1)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 47, -1));
            corr += 1;

            // Epoch rollover across 32767 -> 32768 (AUD-CE01): same family (slot), incremented producer_id, epoch wraps to 0
            let (pid_hi, pe_hi) = unified_pid(slot, 32767);
            let bhi = build_v2_batch_idemp(0, 0, pid_hi, pe_hi, 0, &[(b"ev", b"ep32767")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &bhi)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 0, 2));
            corr += 1;

            let (pid_wrap, pe_wrap) = unified_pid(slot, 32768);
            assert_eq!(pid_wrap >> 20, slot);
            assert_eq!(pe_wrap, 0);
            let bwrap = build_v2_batch_idemp(0, 0, pid_wrap, pe_wrap, 0, &[(b"barrier", b"ep32768")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &bwrap)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 0, 3));
            corr += 1;

            // Stale epoch 32767 MUST now be fenced with error 47 by wrapped epoch 32768!
            let stale_hi = build_v2_batch_idemp(0, 0, pid_hi, pe_hi, 1, &[(b"ev", b"zombie-32767")]);
            s.write_all(&req_produce(corr, -1, "ledger.ev1", part, &stale_hi)).unwrap();
            assert_eq!(parse_produce_resp(&read_kafka_frame(&mut s).unwrap()), (corr, 47, -1));
            corr += 1;
        }
    }
    proc.clean_shutdown();
}
