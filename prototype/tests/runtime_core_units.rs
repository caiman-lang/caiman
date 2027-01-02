//! Unit tests of the C runtime core pieces that `tools/matrix_gen.py --check` reported as new public functions with no unit
//! test (docs/design/TESTING_DESIGN_2.md; the C-only pieces of `CORE_MAP.json` are reached by the test files that name them).
//!
//! These eleven pieces are C-only: no std binding names them, so no `.cm` runner unit reaches them and the interpreter has
//! nothing to compare with. Each test therefore writes one small C driver that includes `runtime/rt.h`, builds it twice
//! (`gcc -O1 -g -fsanitize=address,undefined` and the plain `-O2` build, as `runtime/tests/run.sh` does for the C-only suite),
//! runs both with `ASAN_OPTIONS=detect_leaks=1`, and compares every printed line with a model computed here. The model is the
//! second implementation the `// diff-model:` line below promises: the C build and this file's model must agree, and the two
//! builds must agree with each other.
//!
//! Generated files go to `scratch/runtime_core_units/` at the repository root (git-ignored).

// diff-model: rt_f_bits rt_f_from_bits rt_ctx_siphash rt_sim_dl_clock_ns rt_sel_link_chan rt_uw_drop rt_suspend_uring rt_drain_trigger rt_on_drain_guard rt_term_signal rt_os_install_sig

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

/// The repository root (`prototype/..`).
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// `scratch/runtime_core_units/run-<pid>` at the repository root.
fn scratch() -> PathBuf {
    common::private_dir(&root().join("scratch/runtime_core_units"), "run")
}

/// The head of every driver: the runtime, the five symbols a generated program provides (`runtime/tests/harness.h` defines
/// the same set for the C-only suite), a task maker and two bit helpers.
const PRELUDE: &str = r##"
#include "rt.h"
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <unistd.h>
#include <sys/wait.h>

#pragma GCC diagnostic ignored "-Wunused-variable"
#pragma GCC diagnostic ignored "-Wunused-function"

static int tw_step_default(rt_fhdr* h) { (void)h; return STEP_FINISHED; }
static int (*tw_step)(rt_fhdr*) = tw_step_default;
static int tw_drops = 0;
static int tw_enters = 0;
static int tw_steps = 0;
int rt_step_dispatch(rt_fhdr* h) { tw_steps++; return tw_step(h); }
void rt_frame_drop(rt_fhdr* h) { (void)h; tw_drops++; }
void rt_frame_enter(rt_fhdr* h) { (void)h; tw_enters++; }
#ifndef TW_UWTAB
const rt_uwinfo rt_uwtab[1] = {{"", "", 0, 0}};
rt_fhdr* rt_uw_new(int k, void* v) { (void)k; (void)v; return NULL; }
#endif

static int tw_new_slot(const char* name) {
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    t->name = name;
    t->status = ST_READY;
    t->wnext = -1;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = rt_ntasks == 0 ? 0 : ++rt_nspawned;
    t->jw = -1;
    return rt_add_task(t);
}
static rt_task* tw_new_task(const char* name) {
    int s = tw_new_slot(name);
    return rt_tasks[s];
}
static void tw_init(void) {
    rt_trace_mode = 0;
    rt_init_process();
    if (rt_ntasks == 0) tw_new_task("main");
    rt_cur = 0;
}
static double tw_d_of(uint64_t b) { double x; memcpy(&x, &b, sizeof x); return x; }
"##;

/// An `int64_t` literal C accepts under `-Werror`: `INT64_MIN` has no literal of its own.
fn c_i64(v: i64) -> String {
    if v == i64::MIN {
        "(-9223372036854775807LL - 1)".to_string()
    } else {
        format!("{v}LL")
    }
}

/// `@@NAME@@` -> value, for the drivers that take parameters.
fn subst(src: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = src.to_string();
    for (k, v) in pairs {
        let token = format!("@@{k}@@");
        assert!(out.contains(&token), "the driver has no {token} to replace");
        out = out.replace(&token, v);
    }
    out
}

fn build(label: &str, variant: &str, src: &Path, defines: &[&str], sanitized: bool) -> PathBuf {
    let bin = scratch().join(format!("{label}_{variant}"));
    let compiler = std::env::var("CC").unwrap_or_else(|_| {
        let mac_cc = root().join("tools/macos/bin/cc");
        if cfg!(target_os = "macos") && mac_cc.is_file() {
            mac_cc.to_string_lossy().into_owned()
        } else {
            "gcc".to_string()
        }
    });
    let mut cc = Command::new(&compiler);
    cc.args([
        "-std=gnu11",
        "-pthread",
        "-Wall",
        "-Wextra",
        "-Wno-unused-parameter",
        "-Wno-unknown-warning-option",
        "-Werror",
    ]);
    if cfg!(target_os = "macos") {
        cc.arg("-DRT_OS_MACOS");
    }
    if sanitized {
        cc.args(["-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer"]);
    } else {
        cc.args(["-O2", "-g"]);
    }
    for d in defines {
        cc.arg(format!("-D{d}"));
    }
    cc.arg("-I").arg(root().join("runtime")).arg("-o").arg(&bin).arg(src);
    let out = cc.output().expect("run C compiler");
    assert!(out.status.success(), "{label} ({variant}): {compiler} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    bin
}

fn run(label: &str, variant: &str, bin: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.env("CAIMAN_TRACE", "off").env("ASAN_OPTIONS", "detect_leaks=1");
    let what = format!("{label} ({variant})");
    let out = common::output_within(&mut cmd, common::scaled(120), &what).unwrap_or_else(|e| panic!("{e}"));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    if let Some(why) = common::sanitizer_setup_error(&err) {
        panic!("{label} ({variant}): {why}");
    }
    assert!(
        out.status.success(),
        "{label} ({variant}): the driver ended with {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        err
    );
    assert!(
        !err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error:"),
        "{label} ({variant}): a sanitizer report:\n{err}"
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Builds `body` (after the prelude) twice, runs both binaries, and returns the printed lines of the sanitized run.
fn drive(label: &str, body: &str, defines: &[&str]) -> Vec<String> {
    let src = scratch().join(format!("{label}.c"));
    fs::write(&src, format!("{PRELUDE}\n{body}\n")).expect("write the driver");
    let san = run(label, "asan", &build(label, "asan", &src, defines, true));
    let plain = run(label, "plain", &build(label, "plain", &src, defines, false));
    assert_eq!(san, plain, "{label}: the sanitized and the plain build print different lines");
    san.lines().filter(|l| !l.trim().is_empty()).map(|l| l.to_string()).collect()
}

fn check(label: &str, actual: &[String], expected: &[String]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label}: {} lines printed, {} expected\nactual: {actual:#?}\nexpected: {expected:#?}",
        actual.len(),
        expected.len()
    );
    for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(a, e, "{label}: line {i} differs\nactual:   {a}\nexpected: {e}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// rt_f_bits and rt_f_from_bits (runtime/rt_text.h): the IEEE-754 bit pattern of a double, and back.
// ---------------------------------------------------------------------------------------------------------------

/// The bit patterns every double case is written with: 1.0, 0.0, -0.0, -1.5, +inf, -inf, DBL_MAX, the smallest subnormal,
/// the largest subnormal, the smallest normal, the double next after 1.0, a quiet NaN, a signalling NaN and a negative NaN
/// with a payload.
const BIT_PATTERNS: [u64; 14] = [
    0x3ff0_0000_0000_0000,
    0x0000_0000_0000_0000,
    0x8000_0000_0000_0000,
    0xbff8_0000_0000_0000,
    0x7ff0_0000_0000_0000,
    0xfff0_0000_0000_0000,
    0x7fef_ffff_ffff_ffff,
    0x0000_0000_0000_0001,
    0x000f_ffff_ffff_ffff,
    0x0010_0000_0000_0000,
    0x3ff0_0000_0000_0001,
    0x7ff8_0000_0000_0000,
    0x7ff0_0000_0000_0001,
    0xfff8_0000_0000_0123,
];

/// The canonical quiet NaN both directions produce for every NaN.
const CANONICAL_NAN: u64 = 0x7ff8_0000_0000_0000;

/// `rt_f_bits`: the pattern of a double, with every NaN replaced by the canonical quiet NaN.
fn model_f_bits(p: u64) -> u64 {
    if f64::from_bits(p).is_nan() {
        CANONICAL_NAN
    } else {
        p
    }
}

/// `rt_f_from_bits`: the double of a pattern, with every NaN pattern (exponent all ones, mantissa not zero) replaced by the
/// canonical quiet NaN; infinities and every other pattern keep their bits.
fn model_f_from_bits(p: u64) -> u64 {
    let exponent = (p >> 52) & 2047;
    let mantissa = p & 0x000f_ffff_ffff_ffff;
    if exponent == 2047 && mantissa != 0 {
        CANONICAL_NAN
    } else {
        p
    }
}

const BITS_DRIVER: &str = r##"
int main(void) {
    static const uint64_t PATS[] = { @@PATS@@ };
    size_t i;
    for (i = 0; i < sizeof PATS / sizeof PATS[0]; i++) {
        double x = tw_d_of(PATS[i]);
        printf("bits %016llx %016llx\n", (unsigned long long)PATS[i], (unsigned long long)rt_f_bits(x));
        printf("from %016llx %016llx\n", (unsigned long long)PATS[i], (unsigned long long)rt_f_bits(rt_f_from_bits((int64_t)PATS[i])));
        printf("round %016llx %d\n", (unsigned long long)PATS[i], rt_f_bits(rt_f_from_bits(rt_f_bits(x))) == (int64_t)PATS[i] || x != x);
    }
    return 0;
}
"##;

#[test]
fn rt_f_bits_and_rt_f_from_bits_match_the_ieee_model() {
    let pats: Vec<String> = BIT_PATTERNS.iter().map(|p| format!("UINT64_C(0x{p:016x})")).collect();
    let body = subst(BITS_DRIVER, &[("PATS", &pats.join(", "))]);
    let actual = drive("f_bits", &body, &[]);
    let mut expected = Vec::new();
    for p in BIT_PATTERNS {
        expected.push(format!("bits {p:016x} {:016x}", model_f_bits(p)));
        expected.push(format!("from {p:016x} {:016x}", model_f_from_bits(p)));
        // A round trip keeps the bits of every double that is not a NaN; a NaN comes back as the canonical one.
        let round = model_f_from_bits(model_f_bits(p)) == p || f64::from_bits(p).is_nan();
        expected.push(format!("round {p:016x} {}", if round { 1 } else { 0 }));
    }
    check("rt_f_bits/rt_f_from_bits", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_ctx_siphash (runtime/rt_task.h): keyed SipHash-2-4 over two 64-bit words.
// ---------------------------------------------------------------------------------------------------------------

fn sipround(v: &mut [u64; 4]) {
    v[0] = v[0].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(13);
    v[1] ^= v[0];
    v[0] = v[0].rotate_left(32);
    v[2] = v[2].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(16);
    v[3] ^= v[2];
    v[0] = v[0].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(21);
    v[3] ^= v[0];
    v[2] = v[2].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(17);
    v[1] ^= v[2];
    v[2] = v[2].rotate_left(32);
}

fn le64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_le_bytes(a)
}

/// SipHash-2-4 (Aumasson and Bernstein) of `msg` under the key `(k0, k1)`, words read little-endian.
fn siphash24(k0: u64, k1: u64, msg: &[u8]) -> u64 {
    let mut v = [0x736f_6d65_7073_6575u64 ^ k0, 0x646f_7261_6e64_6f6d ^ k1, 0x6c79_6765_6e65_7261 ^ k0, 0x7465_6462_7974_6573 ^ k1];
    let n = msg.len();
    let mut i = 0;
    while i + 8 <= n {
        let m = le64(&msg[i..i + 8]);
        v[3] ^= m;
        sipround(&mut v);
        sipround(&mut v);
        v[0] ^= m;
        i += 8;
    }
    let mut tail = [0u8; 8];
    tail[..n - i].copy_from_slice(&msg[i..]);
    let m = u64::from_le_bytes(tail) | (((n as u64) & 0xff) << 56);
    v[3] ^= m;
    sipround(&mut v);
    sipround(&mut v);
    v[0] ^= m;
    v[2] ^= 0xff;
    for _ in 0..4 {
        sipround(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

/// The model is SipHash-2-4 itself: it must reproduce the published vectors before it is used to judge the runtime.
#[test]
fn the_siphash_model_reproduces_the_published_vectors() {
    let k0 = 0x0706_0504_0302_0100u64;
    let k1 = 0x0f0e_0d0c_0b0a_0908u64;
    assert_eq!(siphash24(k0, k1, &[]), 0x726f_db47_dd0e_0e31, "the empty message");
    assert_eq!(siphash24(k0, k1, &[0u8]), 0x74f8_39c5_93dc_67fd, "one zero byte");
}

/// (key0, key1, word a, word b): all zero; the published key with the 16-byte message 00..0f; one bit of the key, of the
/// first word and of the second word flipped; the two words swapped; and the extremes of the signed range.
const SIPHASH_ROWS: [(i64, i64, i64, i64); 9] = [
    (0, 0, 0, 0),
    (0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908, 0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908),
    (0x0706_0504_0302_0101, 0x0f0e_0d0c_0b0a_0908, 0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908),
    (0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908, 0x0706_0504_0302_0101, 0x0f0e_0d0c_0b0a_0908),
    (0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908, 0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0909),
    (0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908, 0x0f0e_0d0c_0b0a_0908, 0x0706_0504_0302_0100),
    (0, 0, i64::MIN, i64::MAX),
    (0, 0, -1, -1),
    (i64::MAX, i64::MIN, 0, 0),
];

const SIPHASH_DRIVER: &str = r##"
int main(void) {
    static const int64_t ROWS[][4] = { @@ROWS@@ };
    size_t i;
    for (i = 0; i < sizeof ROWS / sizeof ROWS[0]; i++) {
        printf("sip %016llx %016llx %016llx %016llx %016llx\n",
            (unsigned long long)ROWS[i][0], (unsigned long long)ROWS[i][1], (unsigned long long)ROWS[i][2], (unsigned long long)ROWS[i][3],
            (unsigned long long)rt_ctx_siphash(ROWS[i][0], ROWS[i][1], ROWS[i][2], ROWS[i][3]));
    }
    /* the same input twice is the same digest */
    printf("stable %d\n", rt_ctx_siphash(1, 2, 3, 4) == rt_ctx_siphash(1, 2, 3, 4));
    return 0;
}
"##;

#[test]
fn rt_ctx_siphash_matches_siphash_2_4() {
    let rows: Vec<String> = SIPHASH_ROWS.iter().map(|(k0, k1, a, b)| format!("{{{}, {}, {}, {}}}", c_i64(*k0), c_i64(*k1), c_i64(*a), c_i64(*b))).collect();
    let body = subst(SIPHASH_DRIVER, &[("ROWS", &rows.join(", "))]);
    let actual = drive("ctx_siphash", &body, &[]);
    let mut expected = Vec::new();
    for (k0, k1, a, b) in SIPHASH_ROWS {
        let mut msg = Vec::new();
        msg.extend_from_slice(&(a as u64).to_le_bytes());
        msg.extend_from_slice(&(b as u64).to_le_bytes());
        let digest = siphash24(k0 as u64, k1 as u64, &msg);
        expected.push(format!("sip {:016x} {:016x} {:016x} {:016x} {digest:016x}", k0 as u64, k1 as u64, a as u64, b as u64));
    }
    expected.push("stable 1".to_string());
    check("rt_ctx_siphash", &actual, &expected);
    // The digests of the model are pairwise different for the rows that differ in one input, and equal for none of them.
    let mut seen = std::collections::BTreeSet::new();
    for (k0, k1, a, b) in SIPHASH_ROWS {
        let mut msg = Vec::new();
        msg.extend_from_slice(&(a as u64).to_le_bytes());
        msg.extend_from_slice(&(b as u64).to_le_bytes());
        assert!(seen.insert(siphash24(k0 as u64, k1 as u64, &msg)), "two different inputs share a digest");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// rt_sim_dl_clock_ns (runtime/rt_reactor.h): the seeded virtual monotonic clock, in nanoseconds.
// ---------------------------------------------------------------------------------------------------------------

/// (rt_sim_mono0, rt_sim_tick): zero, one tick, a sum, a negative start, a negative tick, a large start, a large tick and
/// the off-by-one pair 1 and 2.
const CLOCK_ROWS: [(i64, u64); 8] = [(0, 0), (0, 1), (5, 7), (-3, 10), (0, u64::MAX - 1), (1_000_000, 1), (0, 1_000_000), (0, 2)];

/// `(mono0 + tick) * 1e6` in unsigned arithmetic; the sum is taken as a signed 64-bit number, as the runtime does.
fn model_sim_dl_clock_ns(mono0: i64, tick: u64) -> u64 {
    let sum = mono0.wrapping_add(tick as i64);
    (sum as u64).wrapping_mul(1_000_000)
}

const CLOCK_DRIVER: &str = r##"
int main(void) {
    static const int64_t MONO[] = { @@MONO@@ };
    static const uint64_t TICK[] = { @@TICK@@ };
    size_t i;
    for (i = 0; i < sizeof MONO / sizeof MONO[0]; i++) {
        rt_sim_mono0 = MONO[i];
        rt_sim_tick = TICK[i];
        printf("clock %lld %llu %llu\n", (long long)MONO[i], (unsigned long long)TICK[i], (unsigned long long)rt_sim_dl_clock_ns());
    }
    /* a seeded build reads the same function through rt_dl_clock_ns */
    rt_sim_mono0 = 5;
    rt_sim_tick = 2;
    rt_dl_virt_clock = rt_sim_dl_clock_ns;
    printf("virtual %llu %llu %d\n", (unsigned long long)rt_sim_dl_clock_ns(), (unsigned long long)rt_dl_clock_ns(), rt_dl_has_virtual_clock());
    return 0;
}
"##;

#[test]
fn rt_sim_dl_clock_ns_matches_the_virtual_clock_model() {
    // The runtime adds two signed 64-bit numbers; a pair whose sum does not fit would be undefined behaviour, not a test.
    for (mono0, tick) in CLOCK_ROWS {
        assert!(mono0.checked_add(tick as i64).is_some(), "the pair ({mono0}, {tick}) overflows the signed sum");
    }
    let mono: Vec<String> = CLOCK_ROWS.iter().map(|(m, _)| format!("{m}LL")).collect();
    let tick: Vec<String> = CLOCK_ROWS.iter().map(|(_, t)| format!("UINT64_C({t})")).collect();
    let body = subst(CLOCK_DRIVER, &[("MONO", &mono.join(", ")), ("TICK", &tick.join(", "))]);
    let actual = drive("sim_dl_clock", &body, &[]);
    let mut expected: Vec<String> = CLOCK_ROWS
        .iter()
        .map(|(m, t)| format!("clock {m} {t} {}", model_sim_dl_clock_ns(*m, *t)))
        .collect();
    let virtual_ns = model_sim_dl_clock_ns(5, 2);
    expected.push(format!("virtual {virtual_ns} {virtual_ns} 1"));
    check("rt_sim_dl_clock_ns", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_sel_link_chan (runtime/rt_chan.h): links a select node on a channel and marks sw_head == -2 when sel_sw fills.
// ---------------------------------------------------------------------------------------------------------------

/// One select node of the model: its task id, its arm index, its list and its two neighbours (`None` for none).
#[derive(Clone)]
struct SelNode {
    tid: i32,
    arm: i32,
    list: Option<&'static str>,
    prev: Option<usize>,
    next: Option<usize>,
}

/// The model of one channel's two select lists and of `sw_head`.
struct SelModel {
    sw: Vec<usize>,
    rw: Vec<usize>,
    sw_head: i32,
    nodes: Vec<SelNode>,
}

impl SelModel {
    fn new(tids_arms: &[(i32, i32)]) -> Self {
        SelModel {
            sw: Vec::new(),
            rw: Vec::new(),
            sw_head: -1,
            nodes: tids_arms.iter().map(|(tid, arm)| SelNode { tid: *tid, arm: *arm, list: None, prev: None, next: None }).collect(),
        }
    }

    /// `rt_sel_link_chan`: append at the tail of the send or the receive list, and mark `sw_head == -2` when a send arm
    /// makes `sel_sw` non-empty while `sw_head` still says "no sender".
    fn link_chan(&mut self, node: usize, send: bool) {
        let list = if send { "sw" } else { "rw" };
        let entries = if send { &mut self.sw } else { &mut self.rw };
        let prev = entries.last().copied();
        if let Some(p) = prev {
            self.nodes[p].next = Some(node);
        }
        entries.push(node);
        self.nodes[node].list = Some(list);
        self.nodes[node].prev = prev;
        self.nodes[node].next = None;
        if send && self.sw_head == -1 {
            self.sw_head = -2;
        }
    }

    fn order(entries: &[usize]) -> String {
        entries.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
    }

    fn tail(entries: &[usize]) -> i32 {
        entries.last().map(|i| *i as i32).unwrap_or(-1)
    }

    fn lists_line(&self, tag: &str) -> String {
        format!(
            "{tag} sw_head={} sw=[{}] sw_tail={} rw=[{}] rw_tail={}",
            self.sw_head,
            SelModel::order(&self.sw),
            SelModel::tail(&self.sw),
            SelModel::order(&self.rw),
            SelModel::tail(&self.rw)
        )
    }

    fn node_line(&self, i: usize) -> String {
        let n = &self.nodes[i];
        let idx = |x: Option<usize>| x.map(|v| v as i32).unwrap_or(-1);
        format!("node {i} list={} prev={} next={} tid={} arm={}", n.list.unwrap_or("none"), idx(n.prev), idx(n.next), n.tid, n.arm)
    }
}

const SEL_DRIVER: &str = r##"
static rt_chan* C;
static rt_sel_node NODES[5];
static int idx_of(const rt_sel_node* n) {
    int i;
    if (n == NULL) return -1;
    for (i = 0; i < 5; i++) if (&NODES[i] == n) return i;
    return -2;
}
static void dump_lists(const char* tag) {
    rt_sel_node* n;
    int k;
    printf("%s sw_head=%d sw=[", tag, C->sw_head);
    for (n = C->sel_sw.head, k = 0; n != NULL && k < 8; n = n->next, k++) printf("%d%s", idx_of(n), n->next ? "," : "");
    printf("] sw_tail=%d rw=[", idx_of(C->sel_sw.tail));
    for (n = C->sel_rw.head, k = 0; n != NULL && k < 8; n = n->next, k++) printf("%d%s", idx_of(n), n->next ? "," : "");
    printf("] rw_tail=%d\n", idx_of(C->sel_rw.tail));
}
static void dump_node(int i) {
    rt_sel_node* n = &NODES[i];
    const char* list = n->list == &C->sel_sw ? "sw" : (n->list == &C->sel_rw ? "rw" : (n->list == NULL ? "none" : "other"));
    printf("node %d list=%s prev=%d next=%d tid=%d arm=%d\n", i, list, idx_of(n->prev), idx_of(n->next), (int)n->task_id, (int)n->arm_idx);
}
int main(void) {
    int ci;
    tw_init();
    ci = rt_chan_new(4, POL_BLOCK, sizeof(int64_t), 0, NULL);
    C = rt_chans[ci];
    dump_lists("fresh");
    rt_sel_link_chan(C, 1, &NODES[0], 3, 2);
    dump_lists("after n1 send");
    dump_node(0);
    rt_sel_link_chan(C, 1, &NODES[1], 4, 0);
    dump_lists("after n2 send");
    dump_node(1);
    rt_sel_link_chan(C, 0, &NODES[2], 5, 1);
    dump_lists("after n3 recv");
    dump_node(2);
    /* a sender already waits on the channel: sw_head names it and stays */
    C->sw_head = 7;
    rt_sel_link_chan(C, 1, &NODES[3], 6, 3);
    dump_lists("after n4 send");
    dump_node(3);
    /* a receive arm never marks sw_head, not even when it says "no sender" */
    C->sw_head = -1;
    rt_sel_link_chan(C, 0, &NODES[4], 7, 4);
    dump_lists("after n5 recv");
    dump_node(4);
    return 0;
}
"##;

#[test]
fn rt_sel_link_chan_links_and_marks_sw_head() {
    let actual = drive("sel_link_chan", SEL_DRIVER, &[]);
    let mut model = SelModel::new(&[(3, 2), (4, 0), (5, 1), (6, 3), (7, 4)]);
    let mut expected = vec![model.lists_line("fresh")];
    model.link_chan(0, true);
    expected.push(model.lists_line("after n1 send"));
    expected.push(model.node_line(0));
    model.link_chan(1, true);
    expected.push(model.lists_line("after n2 send"));
    expected.push(model.node_line(1));
    model.link_chan(2, false);
    expected.push(model.lists_line("after n3 recv"));
    expected.push(model.node_line(2));
    model.sw_head = 7;
    model.link_chan(3, true);
    expected.push(model.lists_line("after n4 send"));
    expected.push(model.node_line(3));
    model.sw_head = -1;
    model.link_chan(4, false);
    expected.push(model.lists_line("after n5 recv"));
    expected.push(model.node_line(4));
    check("rt_sel_link_chan", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_uw_drop (runtime/rt_sched.h): unwinds a resource held inside an abandoned riverflow result.
// ---------------------------------------------------------------------------------------------------------------

const UW_HOST_DRIVER: &str = r##"
static int tw_uw_new_calls = 0;
const rt_uwinfo rt_uwtab[2] = {{"", "", 0, 0}, {"res", "Res", 0, 0}};
rt_fhdr* rt_uw_new(int k, void* v) { (void)k; (void)v; tw_uw_new_calls++; return NULL; }
int main(void) {
    int fds[2];
    int64_t h, bad = -1, v = 7;
    int nfd;
    tw_init();
    if (pipe(fds) != 0) return 1;
    h = rt_h_make(fds[0]);
    printf("handle ok=%d\n", h >= 0);
    /* a host handle: the descriptor is closed, and no unwinder frame is made */
    rt_uw_drop(0, &h);
    printf("closed=%d uw_new_calls=%d\n", fcntl(fds[0], F_GETFD) == -1 && errno == EBADF, tw_uw_new_calls);
    /* the number is taken again by a new descriptor: the stale handle closes nothing */
    nfd = open("/dev/null", O_RDONLY);
    if (nfd < 0) return 1;
    if (nfd != fds[0]) { if (dup2(nfd, fds[0]) == -1) return 1; close(nfd); }
    rt_uw_drop(0, &h);
    printf("reused_still_open=%d\n", fcntl(fds[0], F_GETFD) != -1);
    /* a handle that names no descriptor closes nothing */
    rt_uw_drop(0, &bad);
    printf("bad_handle_ok=%d\n", fcntl(fds[0], F_GETFD) != -1);
    /* a user resource whose frame cannot be made leaves the riverflow alone */
    rt_uw_drop(1, &v);
    printf("null_frame uw_new_calls=%d status=%d nframes=%d\n", tw_uw_new_calls, rt_tasks[rt_cur]->status, rt_tasks[rt_cur]->nframes);
    close(fds[0]);
    close(fds[1]);
    return 0;
}
"##;

#[test]
fn rt_uw_drop_closes_a_host_handle_once() {
    let actual = drive("uw_drop_host", UW_HOST_DRIVER, &["TW_UWTAB"]);
    let expected: Vec<String> = [
        "handle ok=1",
        "closed=1 uw_new_calls=0",
        "reused_still_open=1",
        "bad_handle_ok=1",
        "null_frame uw_new_calls=1 status=0 nframes=0",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    check("rt_uw_drop (host handle)", &actual, &expected);
}

const UW_USER_DRIVER: &str = r##"
static int tw_uw_new_calls = 0;
static int tw_uw_new_k = -1;
static void* tw_uw_new_val = NULL;
const rt_uwinfo rt_uwtab[3] = {{"", "", 0, 0}, {"res", "Res", 0, 0}, {"res2", "Res2", 1, 0}};
rt_fhdr* rt_uw_new(int k, void* v) {
    rt_fhdr* f;
    tw_uw_new_calls++;
    tw_uw_new_k = k;
    tw_uw_new_val = v;
    if (k != 1 && k != 2) return NULL;
    f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    f->fn = k;
    f->state = 0;
    f->ret = NULL;
    f->retsz = 0;
    f->child = NULL;
    return f;
}
static int tw_step_ret = RT_RET;
static int tw_step_unwind(rt_fhdr* h) { (void)h; return tw_step_ret; }
static void dump_restored(const char* tag, rt_task* t) {
    printf("%s frames=%d cap=%d nf=%d unw=%d hb=%d budget=%lld nslots=%d pclean=%d status=%d cur=%d\n", tag,
        t->frames == NULL, t->capframes, t->nframes, t->unwinding, t->has_budget, (long long)t->budget, t->nslots,
        t->pclean == NULL, t->status, rt_cur);
}
int main(void) {
    rt_task* t;
    int64_t v = 42;
    int other;
    tw_init();
    t = rt_tasks[rt_cur];
    tw_step = tw_step_unwind;
    tw_uw_new_calls = 0; tw_steps = 0; tw_drops = 0;
    /* a user resource: its on_unwind runs synchronously under the current riverflow; one that returns keeps nothing to drop */
    tw_step_ret = RT_RET;
    rt_uw_drop(1, &v);
    printf("unwind uw_new=%d k=%d val_ok=%d steps=%d drops=%d\n", tw_uw_new_calls, tw_uw_new_k, tw_uw_new_val == (void*)&v, tw_steps, tw_drops);
    dump_restored("restored", t);
    tw_uw_new_calls = 0; tw_steps = 0; tw_drops = 0;
    /* one that suspends cannot be resumed by an abandoned result: every frame it pushed is dropped */
    tw_step_ret = RT_SUSP;
    rt_uw_drop(1, &v);
    printf("suspend uw_new=%d k=%d steps=%d drops=%d\n", tw_uw_new_calls, tw_uw_new_k, tw_steps, tw_drops);
    dump_restored("restored", t);
    tw_uw_new_calls = 0; tw_steps = 0; tw_drops = 0;
    /* a resource whose unwind budget is spent is abandoned before any step runs */
    tw_step_ret = RT_RET;
    rt_uw_drop(2, &v);
    printf("abandon uw_new=%d k=%d steps=%d drops=%d status=%d nf=%d unw=%d hb=%d\n",
        tw_uw_new_calls, tw_uw_new_k, tw_steps, tw_drops, t->status, t->nframes, t->unwinding, t->has_budget);
    /* a freed record is left alone */
    other = tw_new_slot("other");
    {
        rt_task* saved = rt_tasks[other];
        rt_tasks[other] = &rt_dead_task;
        rt_cur = other;
        tw_uw_new_calls = 0; tw_steps = 0; tw_drops = 0;
        rt_uw_drop(1, &v);
        printf("dead uw_new=%d steps=%d drops=%d\n", tw_uw_new_calls, tw_steps, tw_drops);
        rt_tasks[other] = saved;
        rt_cur = 0;
    }
    return 0;
}
"##;

#[test]
fn rt_uw_drop_runs_on_unwind_and_restores_the_riverflow() {
    let actual = drive("uw_drop_user", UW_USER_DRIVER, &["TW_UWTAB"]);
    let expected: Vec<String> = [
        "unwind uw_new=1 k=1 val_ok=1 steps=1 drops=0",
        "restored frames=1 cap=0 nf=0 unw=0 hb=0 budget=0 nslots=0 pclean=1 status=0 cur=0",
        "suspend uw_new=1 k=1 steps=1 drops=1",
        "restored frames=1 cap=0 nf=0 unw=0 hb=0 budget=0 nslots=0 pclean=1 status=0 cur=0",
        "abandon uw_new=1 k=2 steps=0 drops=1 status=0 nf=0 unw=0 hb=0",
        "dead uw_new=0 steps=0 drops=0",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    check("rt_uw_drop (user resource)", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_suspend_uring (runtime/rt_file.h): suspends the current riverflow on an in-flight io_uring send slot.
// ---------------------------------------------------------------------------------------------------------------

const SUSPEND_DRIVER: &str = r##"
int main(void) {
    int other, me, nwfd0, ndl0, heap0;
    rt_task* a;
    uint64_t clock0;
    tw_init();
    rt_dl_virt_clock = rt_sim_dl_clock_ns;
    rt_sim_mono0 = 7;
    rt_sim_tick = 3;
    /* another ready riverflow, so the dispatch the suspend ends with runs it and returns */
    other = tw_new_slot("other");
    rt_enqueue(other);
    me = rt_cur;
    a = rt_tasks[me];
    a->dl_ms_next = @@DL_MS@@;
    nwfd0 = rt_nwfd;
    ndl0 = rt_ndl;
    heap0 = rt_dl_heap_n;
    clock0 = rt_dl_clock_ns();
    printf("ret=%d\n", rt_suspend_uring(@@FD@@, @@SLOT@@));
    printf("cur_is_other=%d nwfd=%d ndl=%d heap=%d heap0_is_a=%d\n", rt_cur == other, rt_nwfd - nwfd0, rt_ndl - ndl0,
        rt_dl_heap_n - heap0, rt_dl_heap_n > 0 && rt_tasks[rt_dl_heap[0]] == a);
    printf("task status=%d wait_arg=%d wait_write=%d fd_ready=%d poll_only=%d timed_out=%d uring_slot=%d uring_dl_ns=%llu dl_ms_next=%lld deadline=%llu clock0=%llu\n",
        a->status, a->wait_arg, a->wait_write, a->fd_ready, a->poll_only, a->timed_out, a->uring_slot,
        (unsigned long long)a->uring_dl_ns, (long long)a->dl_ms_next, (unsigned long long)a->wait_deadline_ns, (unsigned long long)clock0);
    return 0;
}
"##;

/// `rt_dl_clock_ns()` of the driver before the call: `(7 + 3) * 1e6`.
const SUSPEND_CLOCK0: u64 = 10_000_000;

/// The deadline `rt_suspend_uring` stores: `clock + dl_ms * 1e6`, `UINT64_MAX` when that overflows, and never 0.
fn model_suspend_deadline(clock0: u64, dl_ms: i64) -> u64 {
    let add = (dl_ms as u64).wrapping_mul(1_000_000);
    match clock0.overflowing_add(add) {
        (_, true) => u64::MAX,
        (0, false) => 1,
        (v, false) => v,
    }
}

#[test]
fn rt_suspend_uring_marks_the_wait() {
    // (descriptor, io_uring slot, dl_ms_next): no deadline, a deadline, a deadline that overflows the clock, and the
    // "no slot in flight" edge with the smallest deadline.
    let cases: [(i32, i32, i64); 4] = [(7, 0, 0), (9, 3, 5), (11, 127, i64::MAX), (0, -1, 1)];
    for (fd, slot, dl_ms) in cases {
        let body = subst(SUSPEND_DRIVER, &[("FD", &fd.to_string()), ("SLOT", &slot.to_string()), ("DL_MS", &c_i64(dl_ms))]);
        let actual = drive(&format!("suspend_uring_{fd}_{slot}"), &body, &[]);
        let deadline = if dl_ms > 0 { model_suspend_deadline(SUSPEND_CLOCK0, dl_ms) } else { 0 };
        let pushed = if dl_ms > 0 { 1 } else { 0 };
        let expected = vec![
            "ret=2".to_string(),
            format!("cur_is_other=1 nwfd=1 ndl={pushed} heap={pushed} heap0_is_a={pushed}"),
            format!(
                "task status=6 wait_arg={fd} wait_write=1 fd_ready=0 poll_only=0 timed_out=0 uring_slot={slot} uring_dl_ns={deadline} dl_ms_next=0 deadline={deadline} clock0={SUSPEND_CLOCK0}"
            ),
        ];
        check(&format!("rt_suspend_uring (fd {fd}, slot {slot}, dl {dl_ms})"), &actual, &expected);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// rt_drain_trigger (runtime/rt_main.h): the programmatic Running -> Draining transition.
// ---------------------------------------------------------------------------------------------------------------

const DRAIN_DRIVER: &str = r##"
int main(void) {
    int64_t ev = 0;
    uint64_t clock0;
    int got1, got2, installed;
    tw_init();
    rt_seeded = 1; /* no exit guard timer: the virtual clock decides */
    rt_dl_virt_clock = rt_sim_dl_clock_ns;
    rt_sim_mono0 = 0;
    rt_sim_tick = 0;
    printf("before active=%d phase=%d dl=%llu ev_chan=%d\n", rt_drain_active, rt_drain_phase, (unsigned long long)rt_drain_dl_ns, rt_drain_ev_chan);
    installed = @@INSTALL@@ ? rt_drain_install(@@INSTALL_GRACE@@) : 0;
    printf("install=%d\n", installed);
    clock0 = rt_dl_clock_ns();
    rt_drain_trigger(@@GRACE@@);
    got1 = rt_drain_ev_chan >= 0 ? rt_chan_try_recv(rt_drain_ev_chan, &ev) : 0;
    printf("after active=%d phase=%d sig=%d dl=%llu clock0=%llu accept_fired=%d ev_got=%d ev=%lld grace_ms=%lld\n",
        rt_drain_active, rt_drain_phase, rt_drain_sig, (unsigned long long)rt_drain_dl_ns, (unsigned long long)clock0,
        rt_drain_accept_cancel > 0 ? rt_cancel_is_fired(rt_drain_accept_cancel) : -1, got1, (long long)ev, (long long)rt_drain_grace_ms);
    /* a second trigger while Draining does nothing */
    rt_drain_trigger(@@GRACE@@);
    got2 = rt_drain_ev_chan >= 0 ? rt_chan_try_recv(rt_drain_ev_chan, &ev) : 0;
    printf("again phase=%d dl=%llu ev_got=%d\n", rt_drain_phase, (unsigned long long)rt_drain_dl_ns, got2);
    rt_drain_cleanup();
    printf("cleanup active=%d phase=%d dl=%llu ev_chan=%d fd=%d\n", rt_drain_active, rt_drain_phase, (unsigned long long)rt_drain_dl_ns, rt_drain_ev_chan, rt_term_fd);
    return 0;
}
"##;

/// The grace `rt_drain_trigger` hands to the transition: the argument clamped to one hour, or the installed grace for a
/// negative argument.
fn model_trigger_grace(grace: i64, installed_grace: i64) -> i64 {
    if grace >= 0 {
        grace.min(3_600_000)
    } else {
        installed_grace.min(3_600_000)
    }
}

/// The drain deadline of `rt_drain_to_draining`: `clock + grace * 1e6`, `UINT64_MAX` when that overflows, and never 0.
fn model_drain_deadline(clock0: u64, grace_ms: i64) -> u64 {
    let g = if grace_ms > 0 { grace_ms.min(3_600_000) } else { 0 };
    let add = (g as u64).wrapping_mul(1_000_000);
    match clock0.overflowing_add(add) {
        (_, true) => u64::MAX,
        (0, false) => 1,
        (v, false) => v,
    }
}

#[test]
fn rt_drain_trigger_moves_running_to_draining() {
    // (install?, installed grace, trigger grace): not installed, the installed grace, a negative argument that falls back to
    // the installed grace, an argument above the one-hour clamp, and no grace at all.
    let cases: [(bool, i64, i64); 5] = [(false, 0, 100), (true, 1500, 1500), (true, 1500, -1), (true, 1500, 3_600_001), (true, 1500, 0)];
    for (install, installed_grace, grace) in cases {
        let body = subst(
            DRAIN_DRIVER,
            &[
                ("INSTALL", if install { "1" } else { "0" }),
                ("INSTALL_GRACE", &c_i64(installed_grace)),
                ("GRACE", &c_i64(grace)),
            ],
        );
        let label = format!("drain_trigger_{}_{}_{}", install as u8, installed_grace, grace);
        let actual = drive(&label, &body, &[]);
        let mut expected = vec![format!("before active=0 phase=0 dl=0 ev_chan=-1")];
        expected.push(format!("install={}", if install { 1 } else { 0 }));
        if install {
            let dl = model_drain_deadline(0, model_trigger_grace(grace, installed_grace));
            expected.push(format!(
                "after active=1 phase=1 sig=0 dl={dl} clock0=0 accept_fired=1 ev_got=1 ev=1 grace_ms={installed_grace}"
            ));
            expected.push(format!("again phase=1 dl={dl} ev_got=0"));
        } else {
            expected.push("after active=0 phase=0 sig=0 dl=0 clock0=0 accept_fired=-1 ev_got=0 ev=0 grace_ms=25000".to_string());
            expected.push("again phase=0 dl=0 ev_got=0".to_string());
        }
        expected.push("cleanup active=0 phase=0 dl=0 ev_chan=-1 fd=-1".to_string());
        check(&format!("rt_drain_trigger (install {install}, grace {grace})"), &actual, &expected);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// rt_on_drain_guard (runtime/rt_main.h): the drain guard handler.
// ---------------------------------------------------------------------------------------------------------------

/// The one line the guard writes to descriptor 2 before it ends the process with status 0.
const GUARD_MESSAGE: &str = "caiman: sigterm drain timed out at guard";

const GUARD_DRIVER: &str = r##"
static const char EXPECTED[] = "@@MESSAGE@@\n";
static void run_child(int sig, int close_err) {
    int fds[2];
    pid_t pid;
    char buf[512];
    ssize_t n;
    int st = 0;
    if (pipe(fds) != 0) { printf("child sig=%d close_err=%d pipe_failed\n", sig, close_err); return; }
    fflush(stdout);
    pid = fork();
    if (pid == 0) {
        close(fds[0]);
        if (close_err) close(2);
        else if (dup2(fds[1], 2) == -1) _exit(78);
        rt_on_drain_guard(sig);
        _exit(77); /* it did not stop */
    }
    close(fds[1]);
    n = read(fds[0], buf, sizeof buf - 1);
    if (n < 0) n = 0;
    buf[n] = 0;
    close(fds[0]);
    if (waitpid(pid, &st, 0) != pid) { printf("child sig=%d close_err=%d wait_failed\n", sig, close_err); return; }
    printf("child sig=%d close_err=%d exited=%d code=%d msg_ok=%d msg_len=%d\n", sig, close_err, WIFEXITED(st),
        WIFEXITED(st) ? WEXITSTATUS(st) : -1, n == (ssize_t)(sizeof EXPECTED - 1) && memcmp(buf, EXPECTED, (size_t)n) == 0, (int)n);
}
int main(void) {
    run_child(15, 0);  /* SIGTERM */
    run_child(14, 0);  /* SIGALRM: the handler ignores the number */
    run_child(0, 0);   /* no signal at all */
    run_child(15, 1);  /* nothing to report to */
    return 0;
}
"##;

#[test]
fn rt_on_drain_guard_reports_and_exits() {
    let body = subst(GUARD_DRIVER, &[("MESSAGE", GUARD_MESSAGE)]);
    let actual = drive("on_drain_guard", &body, &[]);
    let len = GUARD_MESSAGE.len() + 1;
    let expected = vec![
        format!("child sig=15 close_err=0 exited=1 code=0 msg_ok=1 msg_len={len}"),
        format!("child sig=14 close_err=0 exited=1 code=0 msg_ok=1 msg_len={len}"),
        format!("child sig=0 close_err=0 exited=1 code=0 msg_ok=1 msg_len={len}"),
        "child sig=15 close_err=1 exited=1 code=0 msg_ok=0 msg_len=0".to_string(),
    ];
    check("rt_on_drain_guard", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_term_signal (runtime/rt_main.h): the default 25000 ms SIGTERM drain channel.
// ---------------------------------------------------------------------------------------------------------------

const TERM_DRIVER: &str = r##"
int main(void) {
    int ch1, ch2;
    rt_chan* c;
    int64_t made0;
    tw_init();
    made0 = rt_nchanmade;
    ch1 = rt_term_signal();
    c = rt_chans[ch1];
    printf("first ok=%d cap=%lld policy=%d esz=%zu count=%zu term_chan_is_ch=%d drain_ms=%lld delivered=%d ep_reg=%d made=%lld\n",
        ch1 >= 0, (long long)c->cap, c->policy, c->esz, c->count, rt_term_chan == ch1, (long long)rt_term_drain_ms,
        rt_term_delivered, rt_term_ep_reg, (long long)(rt_nchanmade - made0));
    ch2 = rt_term_signal();
    printf("second same=%d drain_ms=%lld made=%lld\n", ch2 == ch1, (long long)rt_term_drain_ms, (long long)(rt_nchanmade - made0));
    /* a shorter drain is replaced by the default on the next call */
    rt_term_signal_with_drain(5);
    printf("short drain_ms=%lld\n", (long long)rt_term_drain_ms);
    ch2 = rt_term_signal();
    printf("default again same=%d drain_ms=%lld made=%lld\n", ch2 == ch1, (long long)rt_term_drain_ms, (long long)(rt_nchanmade - made0));
    rt_term_cleanup();
    printf("cleanup fd=%d\n", rt_term_fd);
    return 0;
}
"##;

#[test]
fn rt_term_signal_creates_the_default_drain_channel_once() {
    let actual = drive("term_signal", TERM_DRIVER, &[]);
    let expected: Vec<String> = [
        "first ok=1 cap=1 policy=0 esz=8 count=0 term_chan_is_ch=1 drain_ms=25000 delivered=0 ep_reg=0 made=1",
        "second same=1 drain_ms=25000 made=1",
        "short drain_ms=5",
        "default again same=1 drain_ms=25000 made=1",
        "cleanup fd=-1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    check("rt_term_signal", &actual, &expected);
}

// ---------------------------------------------------------------------------------------------------------------
// rt_os_install_sig (runtime/os/linux/sys.h): installs a restarting handler that blocks SIGTERM and SIGUSR1.
// ---------------------------------------------------------------------------------------------------------------

const SIG_DRIVER: &str = r##"
static volatile sig_atomic_t h1_calls = 0;
static volatile sig_atomic_t h2_calls = 0;
static volatile sig_atomic_t masked_ok = 0;
static void h1(int sig) {
    sigset_t cur;
    (void)sig;
    h1_calls++;
    if (sigprocmask(SIG_BLOCK, NULL, &cur) == 0 && sigismember(&cur, SIGTERM) == 1 && sigismember(&cur, SIGUSR1) == 1) masked_ok = 1;
}
static void h2(int sig) { (void)sig; h2_calls++; }
static const char* name_of(void (*h)(int)) {
    if (h == h1) return "h1";
    if (h == h2) return "h2";
    if (h == SIG_IGN) return "ign";
    if (h == SIG_DFL) return "dfl";
    return "other";
}
static void dump(const char* tag) {
    struct sigaction old;
    memset(&old, 0, sizeof old);
    if (sigaction(SIGWINCH, NULL, &old) != 0) { printf("%s query_failed\n", tag); return; }
    printf("%s handler=%s restart=%d mask_term=%d mask_usr1=%d mask_self=%d\n", tag, name_of(old.sa_handler),
        (old.sa_flags & SA_RESTART) != 0, sigismember(&old.sa_mask, SIGTERM) == 1, sigismember(&old.sa_mask, SIGUSR1) == 1,
        sigismember(&old.sa_mask, SIGWINCH) == 1);
}
int main(void) {
    signal(SIGWINCH, SIG_IGN);
    printf("before handler=%s\n", name_of(signal(SIGWINCH, SIG_IGN)));
    rt_os_install_sig(SIGWINCH, h1);
    dump("installed");
    raise(SIGWINCH);
    printf("raised h1=%d h2=%d masked=%d\n", (int)h1_calls, (int)h2_calls, (int)masked_ok);
    /* a second install replaces the first */
    rt_os_install_sig(SIGWINCH, h2);
    dump("replaced");
    raise(SIGWINCH);
    printf("raised2 h1=%d h2=%d\n", (int)h1_calls, (int)h2_calls);
    /* a signal number no system has is refused by sigaction and changes nothing */
    rt_os_install_sig(0, h1);
    dump("after_invalid");
    return 0;
}
"##;

#[test]
fn rt_os_install_sig_installs_a_restarting_handler() {
    let actual = drive("os_install_sig", SIG_DRIVER, &[]);
    let expected: Vec<String> = [
        "before handler=ign",
        "installed handler=h1 restart=1 mask_term=1 mask_usr1=1 mask_self=0",
        "raised h1=1 h2=0 masked=1",
        "replaced handler=h2 restart=1 mask_term=1 mask_usr1=1 mask_self=0",
        "raised2 h1=1 h2=1",
        "after_invalid handler=h2 restart=1 mask_term=1 mask_usr1=1 mask_self=0",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    check("rt_os_install_sig", &actual, &expected);
}
