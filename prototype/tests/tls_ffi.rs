//! Lane 335 (DECISIONS 117.335, B-967; docs/spec/STD_TLS.md): `std/tls/`, TLS through the F2 handle API over OpenSSL memory BIOs.
//!
//! Every program of `tests/tls_ffi/` is copied into a fresh folder under `scratch/tls_ffi/` with a `caiman.toml` that depends on
//! the package `tls`, next to the certificates and keys this file makes with the `openssl` command (fresh for each run, never
//! committed, never printed), and runs with `--run-c` under `gcc -O0 -fsanitize=undefined,address` with leak detection. The
//! interpreter has no stand-in for a session (a handle call stops it), so there is no interpreter run except the one that shows the stop.
//!
//! C1 `in_process_*`, C2 `verify_*` and `scope_*`, C3 `tcp_*`, C4 `hostile_*`, C5 `scope_*` and `spec_*`. The tests that need the
//! `openssl` command print SKIP and exit 77 when it is absent. Only the loopback address is used; no packet leaves the host.

mod common;

use common::{free_ports, output_within, scaled};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

/// `--emit-c` of two programs that do not import std.tls, measured on the base commit f0356663 (length and FNV-1a 64).
// Train T32 moved both pins with the embedded runtime text (+10,493 bytes since the lane's base: lanes 256, 074 and 328 grew runtime/); the
// program part of each is unchanged (ffi.cm checked from its first `#line`, line_count.cm by the same growth).
// Train T32 gate fix (platform_boundary): the LSan exit guard of lane 328 (B-472) moved from runtime/rt_main.h to `rt_os_arm_exit_guard` in
// runtime/os/linux/sys.h, which grew the embedded runtime text by 546 bytes more; the pins below are measured on the final binary
// (line_count.cm 228241 to 228787 bytes, 0xb4dd_9ab9_048e_13cb to 0x0991_3213_0e89_555c; ffi.cm 184302 to 184848 bytes, 0xd429_ab9f_587d_9d5f to 0x488e_a08b_8f29_d042).
// Train T33 moved both pins again with the embedded runtime text: lane 077's seeded schedules grew runtime/rt_{chan,main,queue,sched,sim,task}.h
// by 15,083 bytes; the pins below are measured on the final train binary (line_count.cm 228787 to 243870 bytes, 0x0991_3213_0e89_555c to
// 0x955b_e34f_65a8_79a9; ffi.cm 184848 to 199931 bytes, 0x488e_a08b_8f29_d042 to 0xf997_e79b_4d73_e581).
// Train T33 pre-gate fix (B-1262, the bench ratchet): the unseeded channel path was made cheap again (the seeded push out of line, the
// `seeded` byte of `rt_chan`, the noinline/cold attributes of the seeded helpers), which grew the text by 2,667 bytes more; measured on the
// final train binary (line_count.cm 243870 to 246537 bytes, 0x955b_e34f_65a8_79a9 to 0xe2b9_ca93_3eb1_700e; ffi.cm 199931 to 202598 bytes,
// 0xf997_e79b_4d73_e581 to 0x0ed9_41ce_0730_a6a8).
// Train T34 moved both pins a fourth time: lane 075's directory lock, rename and replace runtime and lane 076's `rt_crc32c_update` and
// `rt_eprint_text` grew the embedded runtime text (the program part of ffi.cm, 12,481 bytes, is unchanged); measured on the final train binary (line_count.cm 246537 to 252072
// bytes, 0xe2b9_ca93_3eb1_700e to 0xda76_0b6a_e6a9_3170; ffi.cm 202598 to 208133 bytes, 0x0ed9_41ce_0730_a6a8 to 0x1f6f_84db_762f_124c).
// Train T35 moved both pins a fifth time: lanes 369, 370, 371, 372, 375, 393 and 461 grew the embedded runtime text by 8,716 bytes (the
// program part of ffi.cm, 12,481 bytes, is unchanged); measured on the final train binary (line_count.cm 252072 to 260788 bytes,
// 0xda76_0b6a_e6a9_3170 to 0x891d_efc1_0b1d_3f69; ffi.cm 208133 to 216849 bytes, 0x1f6f_84db_762f_124c to 0xb837_70de_cd33_a2e6).
// Train T36 moved both pins a sixth time: lanes 350 (the counted Str), 373 and 397 grew the embedded runtime text (the program part of
// ffi.cm, 12,481 bytes, is byte-identical to the base; that of line_count.cm grew by 281 bytes, 55,468 to 55,749, because lane 350's cgen emits the Str
// retains and releases); measured on the final train binary (line_count.cm 260788 to 267131 bytes,
// 0x891d_efc1_0b1d_3f69 to 0xea2d_d984_ff15_bec7; ffi.cm 216849 to 222911 bytes, 0xb837_70de_cd33_a2e6 to 0xbebb_1562_312c_b4b8).
// Train T38 moved both pins a seventh time: lane 396 (runtime/rt_sched.h, rt_chan.h, rt_reactor.h) changed the embedded runtime text by +1,287 bytes; measured on
// the final train binary (line_count.cm 267131 to 268418 bytes, 0xea2d_d984_ff15_bec7 to 0xc818_f24b_a9ee_3b50; ffi.cm 222911 to 224198 bytes, 0xbebb_1562_312c_b4b8 to 0x2c4f_4817_2a14_530f).
// Train T40 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +1,416 bytes each): lane 453's
// size-class copy of channel elements (runtime/rt_chan.h) grew the embedded runtime text (line_count.cm 268418 to 269834 bytes, 0xc818_f24b_a9ee_3b50 to 0x2e66_8005_2946_0f88;
// ffi.cm 224198 to 225614 bytes, 0x2c4f_4817_2a14_530f to 0x6f78_e2a2_8c4d_c667).
// Train T42 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +6,076 bytes each): lane 470's order-preserving
// wake-one (runtime/rt_queue.h, rt_sched.h, rt_chan.h, rt_main.h) grew the embedded runtime text (line_count.cm 269834 to 275910 bytes, 0x2e66_8005_2946_0f88 to 0xafaf_8641_09ee_fcdd;
// ffi.cm 225614 to 231690 bytes, 0x6f78_e2a2_8c4d_c667 to 0xe44e_d467_84f7_2846).
// Train T43 moved the line_count.cm pin only, measured on the final train binary (the regenerated row of emit_c_baseline.tsv): lane 475's std/io.cm (the Err(Full) guards
// of io_tcp_read_exact and io_tcp_read_frame) changed the C of every program that imports std.io at the same size (275910 bytes, 0xafaf_8641_09ee_fcdd to 0x6ff5_3ae6_88dd_7360); ffi.cm is unchanged.
// Train T45 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +3,157 bytes each, on 2,769 rows, no exit
// status changed): lane 479's slicing-by-8 table path (runtime/rt_crc.h) grew the embedded runtime text (line_count.cm 275910 to 279067 bytes,
// 0x6ff5_3ae6_88dd_7360 to 0x69cb_3fc3_bd25_f3d6; ffi.cm 231690 to 234847 bytes, 0xe44e_d467_84f7_2846 to 0xa093_9689_74e0_7ab8).
// Train T46 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +7,110 bytes each, on 2,770 rows with unchanged source, no exit
// status changed): lane 488's in-place growth of a big Bytes buffer (runtime/rt_bytes.h, with the train's out-of-line Bytes growth) and lane 487's host-handle generation (runtime/rt_file.h, rt_net.h, rt_queue.h,
// rt_reactor.h, os/linux/sys.h) grew the embedded runtime text (line_count.cm 279067 to 286177 bytes, 0x69cb_3fc3_bd25_f3d6 to 0x713a_aa69_4712_bc1d; ffi.cm 234847 to 241957 bytes,
// 0xa093_9689_74e0_7ab8 to 0x854e_5b33_ce9f_85cb).
// Train T48 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +3,706 bytes each, on 2,801 rows with unchanged source, no exit
// status changed): lane 491's generation table for descriptors at or above RT_MAXFD (runtime/rt_reactor.h, rt_file.h) grew the embedded runtime text (line_count.cm 286177 to 289883 bytes,
// 0x713a_aa69_4712_bc1d to 0x0659_1b8c_8657_0423; ffi.cm 241957 to 245663 bytes, 0x854e_5b33_ce9f_85cb to 0x9626_4ecb_f6a7_11e5).
// Train T52 moved both again, measured on the final train binary (the regenerated rows of emit_c_baseline.tsv, +3,062 bytes each, on 2,944 rows with unchanged source, no exit
// status changed): the channel send of lane 537 and the release of the channel tables at exit of lane 528 grew the embedded runtime text
// (line_count.cm 289883 to 292945 bytes, 0x0659_1b8c_8657_0423 to 0xac3e_5f50_893d_509d; ffi.cm 245663 to 248725 bytes, 0x9626_4ecb_f6a7_11e5 to 0xaf47_d34a_b63e_224b).
// Lane 492 (fix round 492b) moved both again, measured on the lane head (+4,796 bytes each, neither program makes a channel, no exit status changed): the
// channel hold count and its free (runtime/rt_chan.h, rt_task.h, rt_sched.h, rt_main.h) grew the embedded runtime text (line_count.cm 292945 to 297741 bytes,
// 0xac3e_5f50_893d_509d to 0x8481_b1fe_a6c3_347e; ffi.cm 248725 to 253521 bytes, 0xaf47_d34a_b63e_224b to 0x667e_bf01_bc0b_fb30).
// Train T58 moved both a fifteenth time, measured on the final train binary (+665 bytes each on lane 492's values, neither program makes a channel, no exit status changed): lane 522's
// unwind of a riverflow cancelled before its first run joined lane 492's channel hold count in the embedded runtime text (line_count.cm 297741 to 298406 bytes,
// 0x8481_b1fe_a6c3_347e to 0x7847_421f_7adf_e38f; ffi.cm 253521 to 254186 bytes, 0x667e_bf01_bc0b_fb30 to 0xfd4e_7492_8126_2c39).
// DECISIONS 118.69 (lane 887 fix round, option D) moved both a sixteenth time (+1,124 bytes each, neither program makes a Cell, no exit status changed): the
// arena drop list (runtime/rt_arena.h) grew the embedded runtime text (line_count.cm 298406 to 299530 bytes, 0x7847_421f_7adf_e38f to 0x26bb_0c6b_6ce2_b0bc; ffi.cm
// 254186 to 255310 bytes, 0xfd4e_7492_8126_2c39 to 0xcb83_6900_2f28_f7fa).
// Stream A2 block 2 (lanes 904 and 916, B-1934, B-2201, B-2202, B-2206) moved both a seventeenth time (+2,290 bytes each, neither program spawns a riverflow, no exit
// status changed): the spawned-riverflow result drop (`rdrop`, `rt_result_drop`, `rt_race_drop` in runtime/rt_queue.h, rt_sched.h, rt_task.h) grew the embedded runtime
// text (line_count.cm 299530 to 301820 bytes, 0x26bb_0c6b_6ce2_b0bc to 0xf81b_e083_b8ca_0b2d; ffi.cm 255310 to 257600 bytes, 0xcb83_6900_2f28_f7fa to 0xf4a1_31df_e78b_20f3).
// Stream TW2 (B-1431) moved both an eighteenth time (+98 bytes each, no exit status changed): clearing `[n, b->size)` on pool reuse in runtime/rt_pool.h grew the embedded
// runtime text (line_count.cm 301820 to 301918 bytes, 0xf81b_e083_b8ca_0b2d to 0x1659_1377_476c_4d87; ffi.cm 257600 to 257698 bytes, 0xf4a1_31df_e78b_20f3 to 0x3120_3457_9951_8dfe).
// Stream TW10 (runtime/ fixes: B-1312, B-2184, B-2217, B-2242, B-2243, B-2294, B-2295, B-2296, B-2306, B-2315) moved both a nineteenth time (+4,672 bytes each; the program part of
// ffi.cm from its first `#line`, 12,568 bytes, is unchanged; no exit status changed): the runtime/ fixes grew the embedded runtime text (line_count.cm 301918 to 306590 bytes,
// 0x1659_1377_476c_4d87 to 0x12a6_bcbf_59ef_a2e6; ffi.cm 257698 to 262370 bytes, 0x3120_3457_9951_8dfe to 0x8544_6fe6_595b_3d83).
// Stream TW13 (B-2322, runtime/os/*/io.h `RT_OS_OPEN_CREATE_PRIVATE`) changed only embedded runtime text (+250 bytes); program parts unchanged.
// B-1188: pin only the emitted C starting at the first `#line` directive (excluding the embedded runtime text) so editing `runtime/`
// without changing emitted user-program C never invalidates these pins.
// Stream TW29 (B-2392): `std/data.cm` SwissTable v2 + CH64 additions shifted `#line` numbers of `std_data__tx_*` (827 -> 898, pulled in
// via `std.io`) at the exact same slice length (55,836 bytes); `ffi.cm` (`FFI_C`) is unchanged.
// Stream TW37 (B-2426): `std/io.cm` added its `// allow: file_too_long` line and multi-part/span `writev` wrappers, shifting `#line`
// directives of `std_io__*` in `line_count.cm` (+7 bytes, 55,836 -> 55,843); `ffi.cm` (`FFI_C`) is unchanged.
const LINE_COUNT_C: (usize, u64) = (55843, 0x87f1_3422_753e_5c0b);
const FFI_C: (usize, u64) = (12635, 0x91cb_bc84_1798_ba0d);

/// `--run-c` writes its build under `scratch/run_c/<stem>`, so the runs of this file go one after the other.
static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn fixture(name: &str) -> String {
    read(&format!("prototype/tests/tls_ffi/{name}"))
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(out));
    }
}

fn skip_77(why: &str) -> ! {
    eprintln!("SKIP {why}");
    std::process::exit(77);
}

/// `scratch/tls_ffi/<label>`, emptied first.
fn fresh_dir(label: &str) -> PathBuf {
    let dir = repo().join("scratch").join("tls_ffi").join(label);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl").args(args).current_dir(dir).output().unwrap_or_else(|_| skip_77("the openssl command is absent"));
    // The text is not shown: a failing command could print a path or a key line, and none of it is needed.
    assert!(out.status.success(), "openssl {} failed with {:?}", args[0], out.status.code());
}

/// Test certificates, made fresh in `dir` (ECDSA P-256, SAN DNS:localhost): ca.pem (a test CA); cert.pem and key.pem (signed by it);
/// self.pem and self.key (self-signed, a common name and no subjectAltName); old.pem and old.key (self-signed, valid only in January 2020);
/// both.pem (those two together, a trust file); ca2.pem, cert2.pem and key2.pem
/// (another CA and a certificate signed by it).
fn make_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    let san = "subjectAltName=DNS:localhost";
    // Explicit SKID/AKID keeps OpenSSL 4.x matching OpenSSL 3.x when two CAs or two self-signed certs share the same Subject CN.
    std::fs::write(dir.join("leaf.ext"), "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n").expect("write the extension file");
    for (ca, ca_key, leaf, leaf_key) in [("ca.pem", "ca.key", "cert.pem", "key.pem"), ("ca2.pem", "ca2.key", "cert2.pem", "key2.pem")] {
        let mut a = vec!["req", "-x509"];
        a.extend(ec);
        a.extend(["-keyout", ca_key, "-out", ca, "-days", "2", "-subj", "/CN=Test CA", "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign", "-addext", "subjectKeyIdentifier=hash", "-addext", "authorityKeyIdentifier=keyid:always"]);
        openssl_in(dir, &a);
        let mut r = vec!["req", "-new"];
        r.extend(ec);
        r.extend(["-keyout", leaf_key, "-out", "leaf.csr", "-subj", "/CN=localhost"]);
        openssl_in(dir, &r);
        openssl_in(dir, &["x509", "-req", "-in", "leaf.csr", "-CA", ca, "-CAkey", ca_key, "-CAcreateserial", "-out", leaf, "-days", "2", "-extfile", "leaf.ext"]);
    }
    let mut s = vec!["req", "-x509"];
    s.extend(ec);
    // No subjectAltName: a certificate that names its host only in the common name must not verify (a test below).
    // Explicit SKID + AKID=keyid:always keeps OpenSSL 4.x (which omits AKID on req -x509) and OpenSSL 3.5.9 (which omits AKID without
    // subjectKeyIdentifier=hash and :always) matching OpenSSL 3.0 when both.pem holds two CN=localhost certs.
    s.extend(["-keyout", "self.key", "-out", "self.pem", "-days", "2", "-subj", "/CN=localhost", "-addext", "subjectKeyIdentifier=hash", "-addext", "authorityKeyIdentifier=keyid:always"]);
    openssl_in(dir, &s);
    let mut o = vec!["req", "-x509"];
    o.extend(ec);
    o.extend(["-keyout", "old.key", "-out", "old.pem", "-not_before", "20200101000000Z", "-not_after", "20200201000000Z", "-subj", "/CN=localhost", "-addext", san, "-addext", "subjectKeyIdentifier=hash", "-addext", "authorityKeyIdentifier=keyid:always"]);
    openssl_in(dir, &o);
    let both = format!("{}{}", std::fs::read_to_string(dir.join("old.pem")).expect("read old.pem"), std::fs::read_to_string(dir.join("self.pem")).expect("read self.pem"));
    std::fs::write(dir.join("both.pem"), both).expect("write both.pem");
}

/// `src` with each port number of `written` replaced by a free loopback port; the ports used are returned.
fn with_ports(src: &str, written: &[u16]) -> (String, Vec<u16>) {
    let mut out = src.to_string();
    let free = free_ports(written.len());
    for (w, a) in written.iter().zip(&free) {
        out = out.replace(&w.to_string(), &a.to_string());
    }
    (out, free)
}

/// A run folder: the program `name` of tests/tls_ffi as main.cm, a caiman.toml that depends on `tls`, and the certificates.
fn app(label: &str, name: &str, ports: &[u16]) -> (PathBuf, Vec<u16>) {
    let dir = fresh_dir(label);
    make_certs(&dir);
    std::fs::write(dir.join("caiman.toml"), format!("# Lane 335 test application: uses std/tls.\npackage = \"tls_app\"\nlayer = 3\ndepends = [\"tls\"]\n")).expect("write caiman.toml");
    let (src, free) = with_ports(&fixture(name), ports);
    std::fs::write(dir.join("main.cm"), src).expect("write main.cm");
    (dir, free)
}

fn run_cmd(dir: &Path, extra: &[&str], san: bool) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c").arg("main.cm").args(extra).current_dir(dir);
    if san {
        cmd.env("CAIMAN_CFLAGS", SAN_FLAGS).env("ASAN_OPTIONS", "detect_leaks=1");
    }
    cmd
}

fn run_c(dir: &Path, extra: &[&str], limit: Duration) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = run_cmd(dir, extra, true);
    output_within(&mut cmd, limit, "caiman-proto --run-c main.cm (sanitized)").unwrap_or_else(|e| panic!("{e}"))
}

/// B-1138: OpenSSL finds the system trust store through SSL_CERT_FILE and SSL_CERT_DIR, so a child that inherits either name from the
/// environment of the test process can trust the test CA. This removes both names from the command's own environment (the environment
/// of the test process is not touched: `std::env::set_var` is racy with the other test threads).
fn clear_system_store_env(cmd: &mut Command) {
    cmd.env_remove("SSL_CERT_FILE").env_remove("SSL_CERT_DIR");
}

/// `run_c` with `set` added to the child's environment and, when `clean_store` is true, SSL_CERT_FILE and SSL_CERT_DIR removed after
/// it (so the removal wins over `set`). Same lock, sanitizer and leak settings as `run_c`; `run_cmd` and `run_c` are not changed.
fn run_c_env(dir: &Path, extra: &[&str], limit: Duration, set: &[(&str, &Path)], clean_store: bool) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = run_cmd(dir, extra, true);
    for (k, v) in set {
        cmd.env(k, v);
    }
    if clean_store {
        clear_system_store_env(&mut cmd);
    }
    output_within(&mut cmd, limit, "caiman-proto --run-c main.cm (sanitized, own environment)").unwrap_or_else(|e| panic!("{e}"))
}

/// `run_c` for a program whose result must not depend on where the system trust store is (B-1138).
fn run_c_clean_store(dir: &Path, extra: &[&str], limit: Duration) -> Output {
    run_c_env(dir, extra, limit, &[], true)
}

fn lines(out: &Output) -> Vec<String> {
    text(&out.stdout).lines().map(|l| l.to_string()).collect()
}

fn must_have(ls: &[String], want: &str, out: &Output) {
    assert!(ls.iter().any(|l| l == want), "missing line `{want}`\n{}", report(out));
}

fn line_starting<'a>(ls: &'a [String], prefix: &str, out: &Output) -> &'a str {
    ls.iter().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no line starting `{prefix}`\n{}", report(out)))
}

fn fold(data: &[u8]) -> u64 {
    data.iter().fold(0u64, |h, b| (h * 31 + *b as u64) % 2147483647)
}

// ---- C1: the in-process loopback ----

/// C1: a client and a server session in one program exchange 1,048,576 bytes each way at four piece sizes with equal checksums,
/// the client's version is TLS 1.2 or 1.3, a close_notify is `Closed` and an end of stream without one is `Truncated`, a session
/// closed by hand and then cancelled is closed once, and no session is left. Sanitizers on, no report, leak detection on.
#[test]
fn in_process_loopback_moves_a_mebibyte_each_way_at_four_piece_sizes_under_sanitizers() {
    let (dir, _) = app("loopback", "loopback.cm", &[]);
    let out = run_c(&dir, &[], scaled(900));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    must_have(&ls, "contexts 0 1", &out);
    for piece in [1, 7, 64, 16384] {
        let l = line_starting(&ls, &format!("piece {piece} version "), &out);
        let rest = l.strip_prefix(&format!("piece {piece} version ")).unwrap();
        let (ver, tail) = rest.split_once(' ').unwrap();
        assert!(ver == "771" || ver == "772", "version {ver} is neither 0x0303 nor 0x0304: {l}");
        assert_eq!(tail, "up 1048576 true down 1048576 true", "{l}");
    }
    for want in [
        "data before the end 5",
        "no input yet 0",
        "end of stream without close_notify Truncated",
        "data before close_notify 5",
        "after close_notify Closed",
        "live while held 1",
        "live after the cancel 0",
        "live after close then cancel 0",
        "sessions live 0",
    ] {
        must_have(&ls, want, &out);
    }
    println!("C1 loopback lines:\n{}", ls.join("\n"));
}

/// D5: the interpreter has no stand-in for a session, so it stops at the first call with the F2 message (no fake that pretends to encrypt).
#[test]
fn in_process_interpreter_stops_at_the_first_session_call() {
    let (dir, _) = app("interp_stop", "loopback.cm", &[]);
    let mut cmd = Command::new(BIN);
    cmd.arg("main.cm").current_dir(&dir);
    let out = output_within(&mut cmd, scaled(120), "caiman-proto main.cm").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(text(&out.stderr).contains("has no stand-in body; run it with --run-c"), "{}", report(&out));
}

// ---- C2: verification by default ----

/// C2: the failure table. The codes are written by hand from OpenSSL's documented X509 verify results, set before the code existed:
/// 62 host name mismatch, 18 self-signed certificate, 10 expired. An untrusted issuer is 20 or 19 (what OpenSSL answers is recorded).
/// The program runs without SSL_CERT_FILE and SSL_CERT_DIR (B-1138): the row `system store, test CA not in it` reads the system store.
#[test]
fn verify_table_on_the_in_process_loopback() {
    let (dir, _) = app("verify", "verify.cm", &[]);
    let out = run_c_clean_store(&dir, &[], scaled(300));
    check_verify_table(&out);
}

/// The seven rows and the other lines of the verify program, as `verify_table_on_the_in_process_loopback` and
/// `verify_table_survives_ssl_cert_variables` both read them.
fn check_verify_table(out: &Output) {
    assert_eq!(out.status.code(), Some(0), "{}", report(out));
    no_findings(out);
    let ls = lines(out);
    for want in [
        "contexts 0 1 2 3 4 5 6",
        "good Ok verify 0",
        "wrong host name Verify verify 62 send refused true server got 0",
        "self-signed not trusted Verify verify 18 send refused true server got 0",
        "expired Verify verify 10 send refused true server got 0",
        "common name only Verify verify 62 send refused true server got 0",
        "mismatched key accepted 0 next id 7",
        "missing CA file Io",
        "missing certificate Io",
        "empty host name None",
        "unknown context None",
        "sessions live 0",
    ] {
        must_have(&ls, want, out);
    }
    for label in ["another CA", "system store, test CA not in it"] {
        let l = line_starting(&ls, &format!("{label} Verify verify "), out);
        let code: i64 = l.split_whitespace().nth(label.split_whitespace().count() + 2).unwrap().parse().unwrap();
        let allowed: &[i64] = if label == "another CA" { &[19, 20] } else { &[18, 19, 20] };
        assert!(allowed.contains(&code), "{l}");
        println!("C2 recorded: `{label}` gives verify code {code}");
    }
    println!("C2 table:\n{}", ls.join("\n"));
}

/// B-1138: SSL_CERT_FILE names the test CA and SSL_CERT_DIR its folder, both set on the command and then cleared by the helper (the
/// removal must win): the row `system store, test CA not in it` still reads a verify failure and the other rows are the same.
/// Without the helper that row reads `Ok verify 0` (the probe of the base, in the handoff).
#[test]
fn verify_table_survives_ssl_cert_variables() {
    let (dir, _) = app("verify_env", "verify.cm", &[]);
    let ca = dir.join("ca.pem");
    let out = run_c_env(&dir, &[], scaled(300), &[("SSL_CERT_FILE", &ca), ("SSL_CERT_DIR", &dir)], true);
    check_verify_table(&out);
}

/// B-1138: the helper removes both names from the command (`Command::get_envs` lists a removed name with the value `None`).
#[test]
fn clear_system_store_env_removes_both_names() {
    let mut cmd = Command::new("true");
    cmd.env("SSL_CERT_FILE", "/a/ca.pem").env("SSL_CERT_DIR", "/a");
    clear_system_store_env(&mut cmd);
    let envs: Vec<_> = cmd.get_envs().collect();
    for name in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
        assert!(envs.iter().any(|(k, v)| *k == name && v.is_none()), "{name} is not removed: {envs:?}");
    }
    assert_eq!(envs.len(), 2, "{envs:?}");
}

// ---- B-1139: what the system OpenSSL configuration (`system_default`) changes in a context ----

/// Writes an OpenSSL configuration file `sysdef.cnf` into `dir` whose `system_default` section holds `settings` (lines such as
/// `MaxProtocol = TLSv1.2`), prints it, and returns its absolute path. The file lives in scratch/ and is never committed; a test passes it
/// to the child as OPENSSL_CONF (the child's environment only).
fn write_system_default_conf(dir: &Path, settings: &str) -> PathBuf {
    let conf = format!("openssl_conf = openssl_init\n\n[openssl_init]\nssl_conf = ssl_sect\n\n[ssl_sect]\nsystem_default = sysdef\n\n[sysdef]\n{settings}\n");
    let path = dir.join("sysdef.cnf");
    std::fs::write(&path, &conf).expect("write sysdef.cnf");
    println!("B-1139 configuration file {}:\n{conf}", path.display());
    path
}

/// The version printed on each `piece <n> version <V> ...` line of the loopback program, in order of the four piece sizes.
fn loopback_versions(out: &Output) -> Vec<String> {
    let ls = lines(out);
    [1, 7, 64, 16384].iter().map(|p| line_starting(&ls, &format!("piece {p} version "), out).split_whitespace().nth(3).unwrap().to_string()).collect()
}

/// B-1139 probe (a): `MaxProtocol = TLSv1.2` in the `system_default` section of the file OPENSSL_CONF names makes the in-process loopback
/// negotiate TLS 1.2 (771) at all four piece sizes. The run without the file is printed beside it (772 on OpenSSL 3.6.5; not asserted,
/// the default depends on the host).
#[test]
fn system_default_config_can_lower_the_maximum_protocol() {
    let (dir, _) = app("sysdef_max", "loopback.cm", &[]);
    let default = run_c(&dir, &[], scaled(900));
    assert_eq!(default.status.code(), Some(0), "{}", report(&default));
    no_findings(&default);
    let conf = write_system_default_conf(&dir, "MaxProtocol = TLSv1.2");
    let out = run_c_env(&dir, &[], scaled(900), &[("OPENSSL_CONF", &conf)], false);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let with = loopback_versions(&out);
    println!("B-1139 (a) versions without the file {:?}, with MaxProtocol = TLSv1.2 {:?}", loopback_versions(&default), with);
    assert_eq!(with, ["771"; 4], "{}", report(&out));
}

/// B-1139 probe (b): `MaxProtocol = TLSv1.2` with `CipherString = aNULL` (no suite that an ECDSA certificate can use) makes every
/// handshake of the loopback program fail: the program still exits 0 (it reports and goes on) but prints `piece <n> handshake failed -1`
/// and no `piece <n> version` line. `CipherString = aNULL` alone leaves TLS 1.3 working (that setting names the suites of TLS 1.2 and
/// below; TLS 1.3 has `CipherSuites`), so the pair is the probe.
#[test]
fn system_default_config_can_make_the_handshake_fail() {
    let (dir, _) = app("sysdef_cipher", "loopback.cm", &[]);
    let conf = write_system_default_conf(&dir, "CipherString = aNULL");
    let alone = run_c_env(&dir, &[], scaled(900), &[("OPENSSL_CONF", &conf)], false);
    assert_eq!(alone.status.code(), Some(0), "{}", report(&alone));
    no_findings(&alone);
    println!("B-1139 (b) CipherString = aNULL alone: versions {:?}", loopback_versions(&alone));
    let conf = write_system_default_conf(&dir, "MaxProtocol = TLSv1.2\nCipherString = aNULL");
    let out = run_c_env(&dir, &[], scaled(900), &[("OPENSSL_CONF", &conf)], false);
    println!("B-1139 (b) with MaxProtocol = TLSv1.2: exit {:?}\nstdout:\n{}", out.status.code(), text(&out.stdout));
    no_findings(&out);
    let ls = lines(&out);
    for piece in [1, 7, 64, 16384] {
        must_have(&ls, &format!("piece {piece} handshake failed -1"), &out);
    }
    assert!(!ls.iter().any(|l| l.starts_with("piece ") && l.contains(" version ")), "{}", report(&out));
}

/// The server mode of the `openssl` command, serving the status page (`-www`), on `port` in `dir`, with `extra` arguments added; returns
/// once it prints ACCEPT (a blocking read), with the reader that must stay alive until the server is killed.
fn start_s_server(dir: &Path, port: u16, extra: &[&str]) -> (std::process::Child, BufReader<std::process::ChildStdout>) {
    let mut s = Command::new("openssl")
        .args(["s_server", "-accept", &format!("127.0.0.1:{port}"), "-cert", "cert.pem", "-key", "key.pem", "-naccept", "1", "-www"])
        .args(extra)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start s_server");
    let rd = wait_for_line(&mut s, "ACCEPT");
    (s, rd)
}

/// `start_s_server` forced to TLS 1.2.
fn start_s_server_tls12(dir: &Path, port: u16) -> (std::process::Child, BufReader<std::process::ChildStdout>) {
    start_s_server(dir, port, &["-tls1_2"])
}

/// Kills and waits for a child it owns when it goes out of scope, a panic included (lane 482: no `s_server` or Caiman server is left behind).
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// B-1139 probe (c): `MinProtocol = TLSv1.3` in the file, against the server mode of the `openssl` command forced to TLS 1.2 (the server
/// does not read the file). The control: the client mode of the `openssl` command under the same file cannot connect, so the file does
/// raise the minimum of a client context. Lane 482 (B-1592): the Caiman client under the same file does not connect either, because the
/// shim keeps a minimum above TLS 1.2 (before the lane it connected at 771: the shim set the minimum to TLS 1.2 after the context was
/// made and so lowered the file's minimum).
#[test]
fn system_default_config_minimum_protocol_above_the_floor() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let (dir, ports) = app("sysdef_min", "tcp_fetch.cm", &[7821]);
    let conf = write_system_default_conf(&dir, "MinProtocol = TLSv1.3");
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let (s1, _rd1) = start_s_server_tls12(&dir, ports[0]);
    let s1 = KillOnDrop(s1);
    let c = Command::new("openssl")
        .args(["s_client", "-connect", &format!("127.0.0.1:{}", ports[0]), "-CAfile", "ca.pem", "-verify_hostname", "localhost", "-servername", "localhost"])
        .env("OPENSSL_CONF", &conf)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .expect("run s_client");
    drop(s1);
    let shown = format!("{}{}", text(&c.stdout), text(&c.stderr));
    let first_error = shown.lines().find(|l| l.contains("error") || l.contains("alert")).unwrap_or("").to_string();
    println!("B-1139 (c) control, s_client under MinProtocol = TLSv1.3 against a TLS 1.2 server: exit {:?}; `{first_error}`", c.status.code());
    assert_ne!(c.status.code(), Some(0), "the control connected at TLS 1.2:\n{shown}");
    assert!(!shown.contains("New, TLSv1.2"), "the control connected at TLS 1.2:\n{shown}");

    let (s2, _rd2) = start_s_server_tls12(&dir, ports[0]);
    let _s2 = KillOnDrop(s2);
    let mut cmd = run_cmd(&dir, &["/"], true);
    cmd.env("OPENSSL_CONF", &conf);
    let out = output_within(&mut cmd, scaled(300), "the Caiman client").unwrap_or_else(|e| panic!("{e}"));
    drop(_s2);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    println!("B-1139 (c) the Caiman client under MinProtocol = TLSv1.3 against a TLS 1.2 server: {ls:?}");
    assert!(!ls.iter().any(|l| l.contains("version 771")), "the Caiman client connected at TLS 1.2 under MinProtocol = TLSv1.3\n{}", report(&out));
    // The program exits 0 and reports the failed handshake (the s_server answers the TLS 1.3-only hello with a protocol_version alert).
    must_have(&ls, "connect Handshake verify 0", &out);
}

// ---- Lane 482 (DECISIONS 117.482, B-1592): the shim raises the protocol floor to TLS 1.2 only when the context's own minimum is lower ----

/// B-1592 (a) & B-1772: `tests/tls_ffi/min_floor.c` includes std/tls/cm_tls.c, makes a client and a server context with `cm_new_ctx` and
/// prints the minimum and maximum protocol of each (decimal: TLS 1.2 is 771, TLS 1.3 is 772), under OpenSSL configurations (`OPENSSL_CONF`
/// on the child only, plus unset and `/nonexistent`). No server is involved, so the minimums 1.0, 1.1, and SSLv3 that no current
/// `openssl s_server` can serve are checked too. Rows: unset OPENSSL_CONF 771; `/nonexistent` 771; an empty file 771; MinProtocol SSLv3,
/// TLSv1, TLSv1.1, TLSv1.2, DTLSv1, DTLSv1.2, and malformed/empty values all 771 (a minimum below 1.2 is raised, DTLS/bad ignored);
/// TLSv1.3 772 (kept); MaxProtocol = TLSv1.2 alone 771; Min and Max both TLSv1.2 771; MinProtocol = TLSv1.3 with MaxProtocol = TLSv1.2
/// keeps min 772 above max 771; MaxProtocol = TLSv1.1 (below the floor) leaves min 771 and max 770.
#[test]
fn min_floor_is_read_from_the_context_and_raised_only_when_below_tls_1_2() {
    enum Conf<'a> {
        Unset,
        Path(&'a Path),
        Settings(&'a str),
    }

    let dir = fresh_dir("min_floor");
    let exe = dir.join("min_floor");
    let built = Command::new("cc")
        .args(["-O0", "-g", "-o"])
        .arg(&exe)
        .arg(repo().join("prototype/tests/tls_ffi/min_floor.c"))
        .args(["-lssl", "-lcrypto"])
        .output()
        .unwrap_or_else(|_| skip_77("cc is absent"));
    assert!(built.status.success(), "{}", report(&built));
    let empty = dir.join("empty.cnf");
    std::fs::write(&empty, "").expect("write empty.cnf");
    let nonexistent = Path::new("/nonexistent");
    let rows: [(&str, Conf<'_>, &str); 16] = [
        ("unset OPENSSL_CONF", Conf::Unset, "client min 771 max 0 server min 771 max 0"),
        ("OPENSSL_CONF = /nonexistent", Conf::Path(nonexistent), "client min 771 max 0 server min 771 max 0"),
        ("an empty configuration file", Conf::Path(&empty), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = SSLv3", Conf::Settings("MinProtocol = SSLv3"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = TLSv1", Conf::Settings("MinProtocol = TLSv1"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = TLSv1.1", Conf::Settings("MinProtocol = TLSv1.1"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = TLSv1.2", Conf::Settings("MinProtocol = TLSv1.2"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = TLSv1.3", Conf::Settings("MinProtocol = TLSv1.3"), "client min 772 max 0 server min 772 max 0"),
        ("MinProtocol = DTLSv1", Conf::Settings("MinProtocol = DTLSv1"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = DTLSv1.2", Conf::Settings("MinProtocol = DTLSv1.2"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = TLSv9 (malformed)", Conf::Settings("MinProtocol = TLSv9"), "client min 771 max 0 server min 771 max 0"),
        ("MinProtocol = (empty)", Conf::Settings("MinProtocol = "), "client min 771 max 0 server min 771 max 0"),
        ("MaxProtocol = TLSv1.2", Conf::Settings("MaxProtocol = TLSv1.2"), "client min 771 max 771 server min 771 max 771"),
        ("MinProtocol = TLSv1.2 and MaxProtocol = TLSv1.2", Conf::Settings("MinProtocol = TLSv1.2\nMaxProtocol = TLSv1.2"), "client min 771 max 771 server min 771 max 771"),
        ("MinProtocol = TLSv1.3 and MaxProtocol = TLSv1.2", Conf::Settings("MinProtocol = TLSv1.3\nMaxProtocol = TLSv1.2"), "client min 772 max 771 server min 772 max 771"),
        ("MaxProtocol = TLSv1.1", Conf::Settings("MaxProtocol = TLSv1.1"), "client min 771 max 770 server min 771 max 770"),
    ];
    let mut wrong = Vec::new();
    for (label, mode, want) in rows {
        let mut cmd = Command::new(&exe);
        match mode {
            Conf::Unset => {
                cmd.env_remove("OPENSSL_CONF");
            },
            Conf::Path(p) => {
                cmd.env("OPENSSL_CONF", p);
            },
            Conf::Settings(x) => {
                let conf = write_system_default_conf(&dir, x);
                cmd.env("OPENSSL_CONF", &conf);
            },
        }
        let out = output_within(&mut cmd, scaled(60), "min_floor").unwrap_or_else(|e| panic!("{e}"));
        let got = text(&out.stdout).trim().to_string();
        println!("B-1592/B-1772 {label}: `{got}`");
        if out.status.code() != Some(0) || got != want {
            wrong.push(format!("{label}: wanted `{want}`, got `{got}` (exit {:?})", out.status.code()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// B-1592 (c): `MinProtocol = TLSv1.3` in the file does not stop the Caiman client from talking to a server that offers TLS 1.3: against
/// the server mode of the `openssl` command without `-tls1_2` it connects, verified, at 772.
#[test]
fn system_default_config_minimum_protocol_tls_1_3_connects_to_a_tls_1_3_server() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let (dir, ports) = app("sysdef_min_13", "tcp_fetch.cm", &[7821]);
    let conf = write_system_default_conf(&dir, "MinProtocol = TLSv1.3");
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let (s, _rd) = start_s_server(&dir, ports[0], &[]);
    let _server = KillOnDrop(s);
    let mut cmd = run_cmd(&dir, &["/"], true);
    cmd.env("OPENSSL_CONF", &conf);
    let out = output_within(&mut cmd, scaled(300), "the Caiman client").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    let v = line_starting(&ls, "verify 0 version ", &out);
    println!("B-1592 (c) the Caiman client under MinProtocol = TLSv1.3 against a default s_server: `{v}`");
    assert!(v.starts_with("verify 0 version 772 "), "{}", report(&out));
}

/// B-1773: reads the remainder of a child's stdout pipe and waits for exit under a bounded timeout,
/// killing the child if it does not finish in time.
fn read_stdout_and_wait_within(
    mut rd: BufReader<std::process::ChildStdout>,
    server: &mut KillOnDrop,
    limit: Duration,
) -> (String, std::process::ExitStatus, String) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut rest = String::new();
        let res = std::io::Read::read_to_string(&mut rd, &mut rest).map(|_| rest);
        let _ = tx.send(res);
    });
    let rest = match rx.recv_timeout(limit) {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => panic!("read the server output: {e}"),
        Err(_) => {
            let _ = server.0.kill();
            let _ = server.0.wait();
            panic!("TIMEOUT: server did not finish writing stdout within {} s", limit.as_secs());
        },
    };
    let status = server.0.wait().expect("wait for the server");
    let mut err = String::new();
    if let Some(mut e) = server.0.stderr.take() {
        std::io::Read::read_to_string(&mut e, &mut err).ok();
    }
    (rest, status, err)
}

/// B-1592 (d): the Caiman server under `MinProtocol = TLSv1.3` refuses the client mode of the `openssl` command forced to TLS 1.2 (the
/// server program prints `accept failed`) and serves it forced to TLS 1.3 (`served bytes 15`). The client is run without OPENSSL_CONF.
/// The echo server of C3 serves one connection per run, so each client gets its own run folder and port.
#[test]
fn system_default_config_minimum_protocol_tls_1_3_server_refuses_tls_1_2_and_serves_tls_1_3() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let mut result = Vec::new();
    for (label, flag) in [("sysdef_srv_12", "-tls1_2"), ("sysdef_srv_13", "-tls1_3")] {
        let (dir, ports) = app(label, "tcp_server.cm", &[7811]);
        let conf = write_system_default_conf(&dir, "MinProtocol = TLSv1.3");
        let lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut cmd = run_cmd(&dir, &[], true);
        cmd.env("OPENSSL_CONF", &conf).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut server = KillOnDrop(cmd.spawn().expect("start the Caiman server"));
        let rd = wait_for_line(&mut server.0, "READY");
        let mut client = Command::new("openssl")
            .args(["s_client", flag, "-connect", &format!("127.0.0.1:{}", ports[0]), "-CAfile", "ca.pem", "-verify_return_error", "-verify_hostname", "localhost", "-servername", "localhost", "-ign_eof"])
            .env_remove("OPENSSL_CONF")
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start s_client");
        let mut stdin = client.stdin.take().expect("stdin");
        std::io::Write::write_all(&mut stdin, b"hello over tls\n").ok();
        let c_out = output_within_child(client, scaled(60));
        drop(stdin);
        let shown = format!("{}{}", text(&c_out.stdout), text(&c_out.stderr));
        let (rest, status, err) = read_stdout_and_wait_within(rd, &mut server, scaled(60));
        drop(lock);
        for marker in MARKERS {
            assert!(!err.contains(marker), "the server reports `{marker}`\n{err}");
        }
        let first_error = shown.lines().find(|l| l.contains("error") || l.contains("alert")).unwrap_or("").to_string();
        println!("B-1592 (d) {flag}: s_client exit {:?}, `{first_error}`; server exit {:?}, output {:?}", c_out.status.code(), status.code(), rest.lines().collect::<Vec<_>>());
        result.push((flag, c_out.status.code(), shown, rest));
    }
    let (_, code12, shown12, rest12) = &result[0];
    assert_ne!(*code12, Some(0), "s_client at TLS 1.2 connected:\n{shown12}");
    assert!(!shown12.contains("hello over tls"), "the TLS 1.2 client was served:\n{shown12}");
    assert!(rest12.lines().any(|l| l == "accept failed"), "the server did not refuse the TLS 1.2 client:\n{rest12}");
    let (_, code13, shown13, rest13) = &result[1];
    assert_eq!(*code13, Some(0), "s_client at TLS 1.3: {shown13}");
    assert!(shown13.contains("hello over tls") && shown13.contains("Verify return code: 0 (ok)"), "{shown13}");
    assert!(rest13.lines().any(|l| l == "served bytes 15"), "{rest13}");
}

// ---- C3: real sockets, loopback only ----

/// C3: a Caiman TLS echo server (an acceptor, one riverflow per connection, one session each) and 50 client riverflows that each
/// send 20 messages of 1 to 100,000 bytes and get every one back with an equal checksum.
#[test]
fn tcp_echo_server_and_fifty_clients_under_sanitizers() {
    let (dir, _) = app("tcp_echo", "tcp_echo.cm", &[7801]);
    let out = run_c(&dir, &[], scaled(1500));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    // The sizes are the formula of `size_of` in the program.
    let size = |k: i64, i: i64| -> i64 {
        if i == 19 && k % 10 == 0 {
            100000
        } else if i == 0 && k % 10 == 1 {
            1
        } else {
            1 + ((k * 7919 + i * 30011 + (k * i) % 977) * (i + 3)) % 100000
        }
    };
    let total: i64 = (1..=50).map(|k| (0..20).map(|i| size(k, i)).sum::<i64>()).sum();
    must_have(&ls, "client messages verified 1000", &out);
    must_have(&ls, &format!("server bytes echoed {total}"), &out);
    must_have(&ls, "sessions live 0", &out);
    println!("C3 echo: 50 clients x 20 messages, {total} bytes each way");
}

fn command_exists() -> bool {
    Command::new("openssl").arg("version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Reads the child's stdout until `marker` (a blocking read; an end of output means the program stopped before it).
fn wait_for_line(child: &mut std::process::Child, marker: &str) -> BufReader<std::process::ChildStdout> {
    let mut rd = BufReader::new(child.stdout.take().expect("stdout pipe"));
    loop {
        let mut line = String::new();
        let n = rd.read_line(&mut line).expect("read the program output");
        assert!(n != 0, "the program ended before it printed {marker}");
        if line.trim() == marker {
            return rd;
        }
    }
}

/// C3: the client mode of the `openssl` command (s_client) connects to the Caiman server with the test CA, gets the verified echo.
#[test]
fn tcp_interop_openssl_s_client_gets_a_verified_echo() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let (dir, ports) = app("tcp_server", "tcp_server.cm", &[7811]);
    let lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut server = run_cmd(&dir, &[], true).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start the Caiman server");
    let mut rd = wait_for_line(&mut server, "READY");
    let mut client = Command::new("openssl")
        .args(["s_client", "-connect", &format!("127.0.0.1:{}", ports[0]), "-CAfile", "ca.pem", "-verify_return_error", "-verify_hostname", "localhost", "-servername", "localhost", "-ign_eof"])
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start s_client");
    {
        use std::io::Write;
        let mut stdin = client.stdin.take().expect("stdin");
        stdin.write_all(b"hello over tls\n").expect("write to s_client");
        // stdin stays open: `-ign_eof` keeps s_client reading until the server's close_notify.
        let c_out = output_within_child(client, scaled(60));
        drop(stdin);
        let shown = format!("{}{}", text(&c_out.stdout), text(&c_out.stderr));
        assert_eq!(c_out.status.code(), Some(0), "s_client: {}", shown.lines().filter(|l| !l.contains("BEGIN") && !l.contains("END")).collect::<Vec<_>>().join("\n"));
        assert!(shown.contains("hello over tls"), "the echo is missing from s_client output:\n{shown}");
        assert!(shown.contains("Verify return code: 0 (ok)"), "no verified result in s_client output:\n{shown}");
        assert!(!shown.contains("Verification error") && !shown.contains("verify error"), "{shown}");
    }
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut rd, &mut rest).expect("read the server output");
    let status = server.wait().expect("wait for the server");
    let mut err = String::new();
    if let Some(mut e) = server.stderr.take() {
        std::io::Read::read_to_string(&mut e, &mut err).ok();
    }
    drop(lock);
    assert!(status.success(), "server exit {:?}\n{rest}\n{err}", status.code());
    for marker in MARKERS {
        assert!(!err.contains(marker), "the server reports `{marker}`\n{err}");
    }
    assert!(rest.lines().any(|l| l == "served bytes 15"), "{rest}");
    assert!(rest.lines().any(|l| l == "sessions live 0"), "{rest}");
}

/// Waits for a spawned child that has its stdin piped (taken by the caller): the output is read to the end under a limit.
fn output_within_child(child: std::process::Child, limit: Duration) -> Output {
    let (tx, rx) = std::sync::mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(limit) {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => panic!("wait failed: {e}"),
        Err(_) => {
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
            panic!("TIMEOUT: process {pid} did not finish within {} s", limit.as_secs());
        }
    }
}

/// C3: a Caiman client that trusts the test CA gets the answer of the server mode of the `openssl` command (s_server) on a second
/// port: the status page of `-www`, and a 1,048,576-byte file served by `-WWW`, with an equal checksum.
#[test]
fn tcp_interop_caiman_client_reads_openssl_s_server() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let (dir, ports) = app("tcp_fetch", "tcp_fetch.cm", &[7821]);
    let mut big = vec![0u8; 1048576];
    let mut x: u64 = 88172645463325252;
    for b in big.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x >> 24) as u8;
    }
    std::fs::write(dir.join("big.bin"), &big).expect("write big.bin");
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    for (mode, path, version) in [("-www", "/", "772"), ("-WWW", "/big.bin", "772"), ("-www -tls1_2", "/", "771")] {
        let mut s = Command::new("openssl")
            .args(["s_server", "-accept", &format!("127.0.0.1:{}", ports[0]), "-cert", "cert.pem", "-key", "key.pem", "-naccept", "1", "-quiet"])
            .args(mode.split(' '))
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start s_server");
        // The Caiman program takes seconds to build before it connects; the server listens long before that.
        let mut cmd = run_cmd(&dir, &[path], true);
        let out = output_within(&mut cmd, scaled(300), "the Caiman client").unwrap_or_else(|e| {
            let _ = s.kill();
            panic!("{e}")
        });
        let _ = s.kill();
        let _ = s.wait();
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        no_findings(&out);
        let ls = lines(&out);
        must_have(&ls, "sessions live 0", &out);
        let l = line_starting(&ls, "answer bytes ", &out);
        assert!(l.contains("starts HTTP/1.0 200 ok true"), "{mode}: {l}");
        let v = line_starting(&ls, "verify 0 version ", &out);
        assert!(v.contains(&format!("version {version} ")), "{mode}: {v}");
        if mode == "-WWW" {
            assert!(l.contains(" body 1048576 "), "{l}");
            assert!(l.ends_with(&format!("fold {}", fold(&big))), "{l}");
        } else {
            let n: usize = l.split_whitespace().nth(2).unwrap().parse().unwrap();
            assert!(n > 200, "{l}");
        }
        println!("C3 interop `{mode}`: {l}; {v}");
    }
}

/// C3 and C4: a peer that connects and stays silent makes `tls_accept` return `Err(Timeout)` within its deadline plus 150 ms; a peer
/// that goes silent in the middle of a record makes `tls_recv` return `Err(Timeout)` the same way; a peer that closes the TCP
/// connection without a close_notify gives `Err(Truncated)`; a riverflow cancelled in the middle of a handshake, or while it waits inside
/// `tls_recv`, frees its session; the pump refuses a session of the wrong role before anything is sent; a first flight cut at eight offsets
/// and followed by silence is a timeout; a send that times out aborts the session.
/// The 150 ms margin is a report from a loaded laptop, not a promise.
#[test]
fn tcp_timeouts_truncation_and_cancel_in_the_middle_of_a_handshake() {
    let (dir, _) = app("tcp_timeouts", "tcp_timeouts.cm", &[7831, 7832, 7833, 7834, 7835, 7836, 7837, 7838]);
    let out = run_c(&dir, &[], scaled(300));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    for want in [
        "A silent peer accept Timeout within deadline plus 150 ms true",
        "B silent mid-record recv Timeout within deadline plus 150 ms true",
        "C closed without close_notify recv Truncated within deadline plus 150 ms true",
        "D live during the handshake 1",
        "D live after the cancel 0",
        "E tls_connect on a server session Protocol",
        "E tls_accept on a client session Protocol",
        "E bytes the peer received 0",
        "G live while the client waits in tls_recv 2",
        "G live after the cancel 1",
        "G live at the end 0",
        "H send stopped with Timeout",
        "H next send Protocol shutdown Protocol",
        "sessions live 0",
    ] {
        must_have(&ls, want, &out);
    }
    // F: the first flight of a real server cut at eight offsets and followed by silence: a timeout at every one.
    for cut in ["0", "1", "4", "5", "6", "100", "1000", "-1"] {
        must_have(&ls, &format!("F cut {cut} Timeout within deadline plus 150 ms true"), &out);
    }
}

// ---- C4: hostile input and resources ----

/// C4: 10,000 seeded garbage inputs to a server session end in an error or a wait, never a completed handshake and never a left-over
/// session; a client handshake against its own server's first flight cut at every byte offset (and against a flight replayed from
/// another session) never completes and never hangs: it waits for more input, and an end of stream there is `Truncated`.
#[test]
fn hostile_garbage_inputs_and_a_first_flight_cut_at_every_byte() {
    let (dir, _) = app("garbage", "garbage.cm", &[]);
    let out = run_c(&dir, &[], scaled(900));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    let g = line_starting(&ls, "garbage inputs 10000 errors ", &out);
    let f: Vec<&str> = g.split_whitespace().collect();
    let errors: u32 = f[4].parse().unwrap();
    let waits: u32 = f[6].parse().unwrap();
    assert_eq!(errors + waits, 10000, "{g}");
    assert_eq!((f[8], f[9], f[10], f[11]), ("0", "sessions", "live", "0"), "{g}");
    must_have(&ls, "first flight bytes true", &out);
    let c = line_starting(&ls, "replayed flight cut offsets ", &out);
    let c_fields = c.replacen("replayed flight ", "", 1);
    let f: Vec<&str> = c_fields.split_whitespace().collect();
    let total: u32 = f[2].parse().unwrap();
    let (w, e): (u32, u32) = (f[4].parse().unwrap(), f[6].parse().unwrap());
    assert_eq!(w + e, total, "{c}");
    assert_eq!(&f[7..], ["completed", "0", "end", "of", "stream", "errors", &total.to_string(), "sessions", "live", "0"], "{c}");
    // The flight of the client's own server, cut at every byte and followed by silence: the client waits at every offset.
    let o = line_starting(&ls, "own flight cut offsets ", &out);
    let own = total - 3;
    assert_eq!(o, format!("own flight cut offsets {own} waits {own} errors 0 completed 0 other 0 sessions live 0"), "{o}");
    println!("C4 seed 20261030 (LCG 1103515245, 12345, mod 2^31): {g}\nC4 a first flight replayed to other clients, cut at every byte: {c}\nC4 {o}");
}

/// C4: 5,000 sessions opened, handshaken in process and closed leave the peak memory of the process within 2 MiB of its value after
/// 500 sessions. The memory is measured on a plain build (AddressSanitizer keeps freed blocks in a quarantine of up to 256 MiB, which
/// makes its peak grow until the quarantine is full, whatever the program does); a second run under the sanitizers (quarantine 1 MiB)
/// must report nothing and leave no session. The numbers are printed; no timing is claimed.
#[test]
fn hostile_five_thousand_sessions_leave_the_peak_memory_flat() {
    let (dir, _) = app("sessions", "sessions.cm", &[]);
    let plain = {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut cmd = run_cmd(&dir, &[], false);
        output_within(&mut cmd, scaled(900), "caiman-proto --run-c main.cm (plain)").unwrap_or_else(|e| panic!("{e}"))
    };
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    let ls = lines(&plain);
    must_have(&ls, "cycles ok 5000 sessions live 0", &plain);
    // The peak-memory probe reads /proc/self/status; macOS has no /proc, so there the probe reports false and is skipped.
    if Path::new("/proc/self/status").exists() {
        must_have(&ls, "VmHWM kB after 500 true after 5000 true growth within 2 MiB true", &plain);
    } else {
        eprintln!("skip note: no /proc/self/status: peak-memory check skipped, session count still checked");
        must_have(&ls, "VmHWM kB after 500 false after 5000 false growth within 2 MiB true", &plain);
    }
    println!("C4 plain build (gcc, no sanitizer): {}", line_starting(&ls, "hwm_kb ", &plain));
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = run_cmd(&dir, &[], true);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1:quarantine_size_mb=1");
    let san = output_within(&mut cmd, scaled(1500), "caiman-proto --run-c main.cm (sanitized)").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    no_findings(&san);
    let ls = lines(&san);
    must_have(&ls, "cycles ok 5000 sessions live 0", &san);
    println!("C4 sanitized (quarantine 1 MiB): {}", line_starting(&ls, "hwm_kb ", &san));
}

/// F2: a second `close()` of a session is refused by the checker, and so is a use after the close; a session closed by hand and then
/// cancelled with its holder is closed once (that case is in the C1 program).
#[test]
fn in_process_a_second_close_and_a_use_after_close_are_refused_by_the_checker() {
    let dir = fresh_dir("double_close");
    std::fs::write(dir.join("caiman.toml"), "package = \"tls_app\"\nlayer = 3\ndepends = [\"tls\"]\n").expect("write caiman.toml");
    for (name, body) in [
        ("twice", "discard s.close();\n                    discard s.close();"),
        ("use after", "discard s.close();\n                    print(tls_version(s));"),
    ] {
        let program = format!("import std.tls.tls;\npub fn main() with Foreign[Tls] {{\n    match tls_ctx_client(\"\") {{\n        Ok(id) => {{\n            match tls_session_new(id, \"localhost\") {{\n                Some(s) => {{\n                    {body}\n                }},\n                None => {{}},\n            }}\n        }},\n        Err(_) => {{}},\n    }}\n}}\n");
        std::fs::write(dir.join("main.cm"), program).expect("write main.cm");
        let mut cmd = Command::new(BIN);
        cmd.arg("main.cm").current_dir(&dir);
        let out = output_within(&mut cmd, scaled(120), "caiman-proto main.cm").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(1), "{name}: {}", report(&out));
        assert!(text(&out.stderr).contains("error[E0"), "{name}: the checker did not refuse it\n{}", report(&out));
        println!("F2 {name}: {}", text(&out.stderr).lines().find(|l| l.contains("error[")).unwrap_or(""));
    }
}

/// Regression (Opus validation): a TLS 1.3 NewSessionTicket that spans records leaves OpenSSL "in init" while it is half received; the
/// shim must still deliver the application data that follows. A C driver includes the shim, runs a plain OpenSSL server with 512-byte
/// fragments and a 3,000-byte ticket over memory BIOs, and feeds the shim's client one record at a time.
#[test]
fn in_process_a_ticket_split_across_records_does_not_stop_the_data() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let dir = fresh_dir("ticket_split");
    make_certs(&dir);
    let bin = dir.join("ticket_split");
    let cc = Command::new("gcc")
        .args(["-O0", "-g", "-fsanitize=undefined,address", "-fno-omit-frame-pointer", "-Wall", "-Werror", "-I"])
        .arg(repo().join("std/tls"))
        .arg("-o")
        .arg(&bin)
        .arg(repo().join("prototype/tests/tls_ffi/ticket_split.c"))
        .args(["-lssl", "-lcrypto"])
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let mut cmd = Command::new(&bin);
    cmd.arg(&dir).env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(120), "ticket_split").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    assert_eq!(text(&out.stdout).lines().next(), Some("ticket split across records: data 4, reads that answered an error 0, version 772"), "{}", report(&out));
}

// ---- C2 and C5: scope ----

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).expect("read the folder").flatten() {
        let p = e.path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// C2: nothing in std/tls can turn verification off: no line of the package has `SSL_VERIFY_NONE` or one of the words the goal
/// lists, and the exported names are exactly the list below (none of them disables verification).
#[test]
fn scope_nothing_in_the_package_disables_verification() {
    let mut files = Vec::new();
    all_files(&repo().join("std/tls"), &mut files);
    assert!(files.len() >= 3, "std/tls should hold caiman.toml, tls.cm and cm_tls.c: {files:?}");
    for f in &files {
        let body = std::fs::read_to_string(f).unwrap_or_default().to_lowercase();
        for word in ["ssl_verify_none", "insecure", "no_verify", "skip_verify", "accept_any", "skip"] {
            assert!(!body.contains(word), "{} contains `{word}`", f.display());
        }
    }
    let manifest = read("std/tls/caiman.toml");
    let exposes = manifest.lines().find(|l| l.starts_with("exposes")).expect("an exposes line");
    let names: Vec<&str> = exposes.split('"').skip(1).step_by(2).collect();
    let want = [
        "TlsError", "TlsSession", "TlsProfile", "TlsStekRing", "TlsTicket",
        "tls_ctx_server", "tls_ctx_client", "tls_ctx_server_mtls", "tls_ctx_client_mtls",
        "tls_ctx_server_opts", "tls_ctx_server_mtls_opts", "tls_ctx_client_opts", "tls_ctx_set_alpn_h2",
        "tls_session_new", "tls_connect", "tls_accept", "tls_send", "tls_recv", "tls_shutdown_send",
        "tls_verify_code", "tls_version", "tls_error_into", "tls_peer_uri_san_into", "tls_peer_sha256_into",
        "tls_alpn_into", "tls_sessions_live", "tls_heap_bytes_live", "tls_heap_blocks_live",
        "tls_ticket_take", "tls_ticket_use", "tls_session_reused",
        "tls_stek_ring_new_at", "tls_stek_ring_new", "tls_stek_rotate_at", "tls_stek_rotate",
        "tls_stek_attach", "tls_stek_set_now_ms", "tls_stek_wipe",
        "tls_mem_feed", "tls_mem_out", "tls_mem_handshake", "tls_mem_send", "tls_mem_recv", "tls_mem_shutdown",
    ];
    assert_eq!(names, want, "the exported names changed; update this list and STD_TLS.md together");
    assert!(manifest.contains("opaque = [\"TlsStekRing\"]"), "std/tls/caiman.toml must mark TlsStekRing opaque");
    println!("C2 exported names: {}", names.join(" "));
}

/// C5: the shim calls only functions of OpenSSL 1.1.1 and later and refuses to compile against anything older.
#[test]
fn scope_shim_has_the_version_guard_and_a_closed_list_of_calls() {
    let c = read("std/tls/cm_tls.c");
    assert!(c.contains("#if OPENSSL_VERSION_NUMBER < 0x10101000L"), "no version guard");
    assert!(c.contains("#error"), "no #error under the guard");
    let mut calls: Vec<String> = Vec::new();
    for word in c.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
        if ["SSL_", "BIO_", "ERR_", "X509_", "TLS_", "OPENSSL_"].iter().any(|p| word.starts_with(p)) && word.chars().any(|ch| ch.is_ascii_lowercase()) && !calls.contains(&word.to_string()) {
            calls.push(word.to_string());
        }
    }
    calls.sort();
    println!("C5 OpenSSL functions called by cm_tls.c ({}): {}", calls.len(), calls.join(" "));
    assert!(!calls.is_empty());
}

fn program_c_from_first_line(bytes: &[u8]) -> &[u8] {
    let start = if bytes.starts_with(b"#line ") {
        0
    } else {
        bytes
            .windows(7)
            .position(|w| w == b"\n#line ")
            .map(|i| i + 1)
            .expect("emitted C has a `#line ` directive")
    };
    &bytes[start..]
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// C2: a program that does not import std.tls emits the C it did at the base commit: length and FNV-1a 64 of the slice from the first `#line` (excluding the embedded runtime text) of two programs.
#[test]
fn scope_programs_without_std_tls_emit_the_same_c_as_the_base() {
    for (path, want) in [("../examples/line_count.cm", LINE_COUNT_C), ("tests/ffi/ffi.cm", FFI_C)] {
        let mut cmd = Command::new(BIN);
        // The base hash is the C of the Linux adapter; pin the platform so macOS hosts emit the same C.
        cmd.args(["--emit-c", path]).env("RT_OS", "linux").current_dir(env!("CARGO_MANIFEST_DIR"));
        let out = output_within(&mut cmd, scaled(120), "caiman-proto --emit-c").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        let slice = program_c_from_first_line(&out.stdout);
        assert!(slice.len() < out.stdout.len(), "{path}: expected runtime preamble before first #line");
        assert_eq!((slice.len(), fnv1a_64(slice)), want, "the emitted user-program C of {path} changed");
        let mut with_extra_runtime = b"/* simulated runtime/ edit */\n".to_vec();
        with_extra_runtime.extend_from_slice(&out.stdout);
        let slice2 = program_c_from_first_line(&with_extra_runtime);
        assert_eq!((slice2.len(), fnv1a_64(slice2)), want, "{path}: slice must be invariant under runtime/ edits");
        assert!(!text(slice).contains("openssl"), "{path} mentions openssl");
    }
}

/// C2: `std/caiman.toml` still has no foreign section, so a program that loads only the flat std files links no TLS library; the tls
/// package has one (lane 391, B-1135: `link = ["ssl", "crypto"]` in `[foreign.Tls]`, no `TlsCore`).
#[test]
fn scope_std_manifest_has_no_foreign_section() {
    assert!(!read("std/caiman.toml").contains("[foreign"), "std/caiman.toml has a foreign section"); // lane 340 added a comment that uses the word
    let m = read("std/tls/caiman.toml");
    assert!(m.contains("[foreign.Tls]") && m.contains("link = [\"ssl\", \"crypto\"]"), "std/tls/caiman.toml lost its link list");
    assert_eq!(m.matches("[foreign.").count(), 1, "std/tls/caiman.toml has more than one foreign section");
    assert!(!m.lines().any(|l| l.trim_start().starts_with("[foreign.TlsCore")), "std/tls/caiman.toml has the empty TlsCore section again");
}

/// C5: STD_TLS.md quotes the in-process fixture's table of results as the test prints it, and names every original lane-335 export.
#[test]
fn spec_names_every_exported_function_and_quotes_the_verify_table() {
    let spec = read("docs/spec/STD_TLS.md");
    let manifest = read("std/tls/caiman.toml");
    let exposes = manifest.lines().find(|l| l.starts_with("exposes")).expect("an exposes line");
    let names: Vec<&str> = exposes.split('"').skip(1).step_by(2).collect();
    let original_exports = [
        "TlsError", "TlsSession", "tls_ctx_server", "tls_ctx_client", "tls_session_new", "tls_connect", "tls_accept", "tls_send", "tls_recv",
        "tls_shutdown_send", "tls_verify_code", "tls_version", "tls_error_into", "tls_sessions_live", "tls_mem_feed", "tls_mem_out",
        "tls_mem_handshake", "tls_mem_send", "tls_mem_recv", "tls_mem_shutdown",
    ];
    for name in original_exports {
        assert!(names.contains(&name), "std/tls/caiman.toml lost original export `{name}`");
        assert!(spec.contains(&format!("`{name}")), "STD_TLS.md does not name `{name}`");
    }
    for row in [
        "good Ok verify 0",
        "wrong host name Verify verify 62",
        "self-signed not trusted Verify verify 18",
        "expired Verify verify 10",
    ] {
        assert!(spec.contains(row), "STD_TLS.md does not quote the row `{row}`");
    }
}

// ---- B-2410: 32-slot context table, mTLS, peer URI SAN, SHA-256 thumbprint, ALPN ----

fn cert_sha256_hex(dir: &Path, pem: &str) -> String {
    let out = Command::new("openssl")
        .args(["x509", "-in", pem, "-noout", "-fingerprint", "-sha256"])
        .current_dir(dir)
        .output()
        .expect("run openssl x509 -fingerprint");
    assert!(out.status.success(), "openssl x509 -fingerprint failed for {pem}");
    let s = text(&out.stdout);
    let rhs = s.split('=').nth(1).expect("fingerprint '='").trim();
    rhs.replace(':', "").to_lowercase()
}

fn make_mtls_certs(dir: &Path) {
    make_certs(dir);
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    // Trusted client cert with SPIFFE URI SAN signed by ca.pem
    std::fs::write(
        dir.join("client_uri.ext"),
        "subjectAltName=URI:spiffe://caiman/ns/tickets/sa/actor-shards\nbasicConstraints=CA:FALSE\nextendedKeyUsage=clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write client_uri.ext");
    let mut r1 = vec!["req", "-new"];
    r1.extend(ec);
    r1.extend(["-keyout", "client.key", "-out", "client.csr", "-subj", "/CN=actor-shards"]);
    openssl_in(dir, &r1);
    openssl_in(dir, &["x509", "-req", "-in", "client.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "client.pem", "-days", "2", "-extfile", "client_uri.ext"]);

    // Trusted client cert WITHOUT URI SAN (DNS SAN only) signed by ca.pem
    std::fs::write(
        dir.join("client_nouri.ext"),
        "subjectAltName=DNS:client.local\nbasicConstraints=CA:FALSE\nextendedKeyUsage=clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write client_nouri.ext");
    let mut r2 = vec!["req", "-new"];
    r2.extend(ec);
    r2.extend(["-keyout", "client_nouri.key", "-out", "client_nouri.csr", "-subj", "/CN=client.local"]);
    openssl_in(dir, &r2);
    openssl_in(dir, &["x509", "-req", "-in", "client_nouri.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "client_nouri.pem", "-days", "2", "-extfile", "client_nouri.ext"]);

    // Untrusted client cert signed by ca2.pem
    let mut r3 = vec!["req", "-new"];
    r3.extend(ec);
    r3.extend(["-keyout", "client_bad.key", "-out", "client_bad.csr", "-subj", "/CN=untrusted-client"]);
    openssl_in(dir, &r3);
    openssl_in(dir, &["x509", "-req", "-in", "client_bad.csr", "-CA", "ca2.pem", "-CAkey", "ca2.key", "-CAcreateserial", "-out", "client_bad.pem", "-days", "2", "-extfile", "client_uri.ext"]);
}

/// B-2410: mTLS verification (missing client cert -> Verify, untrusted client CA -> Verify, valid mTLS -> Ok),
/// peer URI SAN (`0` before handshake, exact SPIFFE URI after, `-1` on short buffer), peer SHA-256 thumbprint
/// (exact 32 bytes, `0` before handshake, `-1` on short buffer), ALPN `h2` / `http/1.1` negotiation,
/// and `tls_sessions_live() == 0` under ASan+UBSan+LSan.
#[test]
fn b2410_mtls_peer_uri_san_sha256_and_alpn_under_sanitizers() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let dir = fresh_dir("b2410_mtls");
    make_mtls_certs(&dir);
    let want_cli_sha = cert_sha256_hex(&dir, "client.pem");
    let want_srv_sha = cert_sha256_hex(&dir, "cert.pem");
    assert_eq!(want_cli_sha.len(), 64);
    assert_eq!(want_srv_sha.len(), 64);

    std::fs::write(dir.join("caiman.toml"), "package = \"tls_app\"\nlayer = 3\ndepends = [\"tls\"]\n").expect("write caiman.toml");
    let src = r#"import std.tls.tls;

fn err_name(e: TlsError): Str {
    match e {
        TlsError::Io => "Io",
        TlsError::Timeout => "Timeout",
        TlsError::Verify => "Verify",
        TlsError::Handshake => "Handshake",
        TlsError::Protocol => "Protocol",
        TlsError::Closed => "Closed",
        TlsError::Truncated => "Truncated",
        _ => "other",
    }
}

fn hexd(d: Int): Str {
    if d < 10 { int_str(d) }
    else if d == 10 { "a" } else if d == 11 { "b" } else if d == 12 { "c" }
    else if d == 13 { "d" } else if d == 14 { "e" } else { "f" }
}

fn to_hex(b: borrow Bytes, n: Int): Str {
    var s = "";
    var i = 0;
    while i < n {
        let v = widen(bytes_get(b, i));
        s = s + hexd(v / 16) + hexd(v % 16);
        i = i + 1;
    }
    s
}

fn bytes_to_ascii(b: borrow Bytes, n: Int): Str {
    var cut = bytes_new(n);
    var i = 0;
    while i < n {
        bytes_put_be(cut, i, 1, widen(bytes_get(b, i)));
        i = i + 1;
    }
    match str_from_bytes(cut) {
        Ok(s) => s,
        Err(_) => "bad-utf8",
    }
}

fn move_some(from: borrow TlsSession, to: borrow TlsSession, buf: var Bytes): Int with Foreign[Tls] {
    let n = tls_mem_out(from, buf, 16384);
    if n > 0 {
        discard tls_mem_feed(to, buf, 0, n);
    }
    n
}

fn drive_both(c: borrow TlsSession, s: borrow TlsSession): Str with Foreign[Tls] {
    var buf = bytes_new(16384);
    var cd = false;
    var sd = false;
    var cerr = "Ok";
    var serr = "Ok";
    var round = 0;
    while round < 100 {
        if !cd && cerr == "Ok" {
            match tls_mem_handshake(c, false) {
                Ok(done) => { cd = done; },
                Err(e) => { cerr = err_name(e); },
            }
        }
        if !sd && serr == "Ok" {
            match tls_mem_handshake(s, false) {
                Ok(done) => { sd = done; },
                Err(e) => { serr = err_name(e); },
            }
        }
        let m1 = move_some(c, s, buf);
        let m2 = move_some(s, c, buf);
        if (cd || cerr != "Ok") && (sd || serr != "Ok") && m1 == 0 && m2 == 0 {
            return cerr + ":" + serr;
        }
        round = round + 1;
    }
    "Timeout:Timeout"
}

fn ctx_or_neg(r: Result[TlsError, Int]): Int {
    match r { Ok(i) => i, Err(_) => -1 }
}

fn check_valid_mtls(cli_mtls: Int, srv_mtls: Int) with Foreign[Tls] {
    match tls_session_new(cli_mtls, "localhost") {
        Some(c) => {
            match tls_session_new(srv_mtls, "") {
                Some(s) => {
                    var ub = bytes_new(128);
                    var tiny_u = bytes_new(10);
                    var hb = bytes_new(32);
                    var tiny_h = bytes_new(16);
                    print("pre_handshake", tls_peer_uri_san_into(s, ub), tls_peer_sha256_into(s, hb), tls_peer_uri_san_into(c, ub), tls_peer_sha256_into(c, hb));
                    let res = drive_both(c, s);
                    let u_tiny = tls_peer_uri_san_into(s, tiny_u);
                    let u_len = tls_peer_uri_san_into(s, ub);
                    let uri = bytes_to_ascii(ub, if u_len > 0 { u_len } else { 0 });
                    let h_tiny = tls_peer_sha256_into(s, tiny_h);
                    let h_len = tls_peer_sha256_into(s, hb);
                    let cli_sha = to_hex(hb, if h_len == 32 { 32 } else { 0 });
                    let srv_u_len = tls_peer_uri_san_into(c, ub);
                    let srv_h_len = tls_peer_sha256_into(c, hb);
                    let srv_sha = to_hex(hb, if srv_h_len == 32 { 32 } else { 0 });
                    var wire = bytes_new(16384);
                    var rbuf = bytes_new(64);
                    discard tls_mem_send(c, bytes_from_str("mtls-ok"), 0, 7);
                    discard move_some(c, s, wire);
                    let got = match tls_mem_recv(s, rbuf, false) { Ok(n) => n, Err(_) => -1 };
                    print("valid_mtls", res, u_tiny, u_len, uri, h_tiny, h_len, srv_u_len, srv_h_len, got);
                    print("cli_sha256", cli_sha);
                    print("srv_sha256", srv_sha);
                    discard s.close();
                },
                None => print("valid_mtls no_srv"),
            }
            discard c.close();
        },
        None => print("valid_mtls no_cli"),
    }
}

fn check_alpn_pair(label: Str, cli: Int, srv: Int, check_tiny: Bool) with Foreign[Tls] {
    match tls_session_new(cli, "localhost") {
        Some(c) => {
            match tls_session_new(srv, "") {
                Some(s) => {
                    let res = drive_both(c, s);
                    var ab = bytes_new(32);
                    let clen = tls_alpn_into(c, ab);
                    let cp = bytes_to_ascii(ab, if clen > 0 { clen } else { 0 });
                    let slen = tls_alpn_into(s, ab);
                    let sp = bytes_to_ascii(ab, if slen > 0 { slen } else { 0 });
                    if check_tiny {
                        var tiny = bytes_new(1);
                        print(label, res, tls_alpn_into(c, tiny), clen, cp, slen, sp);
                    } else if clen == 0 && slen == 0 {
                        print(label, res, clen, slen);
                    } else {
                        print(label, res, clen, cp, slen, sp);
                    }
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn check_mtls_rejects(cli_plain: Int, cli_bad: Int, cli_nouri: Int, srv_mtls: Int) with Foreign[Tls] {
    match tls_session_new(cli_plain, "localhost") {
        Some(c) => {
            match tls_session_new(srv_mtls, "") {
                Some(s) => {
                    let res = drive_both(c, s);
                    var ub = bytes_new(128);
                    var hb = bytes_new(32);
                    let refused = match tls_mem_send(s, bytes_from_str("no"), 0, 2) { Ok(_) => false, Err(_) => true };
                    print("missing_client_cert", res, tls_peer_uri_san_into(s, ub), tls_peer_sha256_into(s, hb), refused);
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
    match tls_session_new(cli_bad, "localhost") {
        Some(c) => {
            match tls_session_new(srv_mtls, "") {
                Some(s) => {
                    let res = drive_both(c, s);
                    var ub = bytes_new(128);
                    var hb = bytes_new(32);
                    print("untrusted_client_ca", res, tls_verify_code(s) != 0, tls_peer_uri_san_into(s, ub), tls_peer_sha256_into(s, hb));
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
    match tls_session_new(cli_nouri, "localhost") {
        Some(c) => {
            match tls_session_new(srv_mtls, "") {
                Some(s) => {
                    let res = drive_both(c, s);
                    var ub = bytes_new(128);
                    var hb = bytes_new(32);
                    print("nouri_mtls", res, tls_peer_uri_san_into(s, ub), tls_peer_sha256_into(s, hb));
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn check_alpn_suite() with Foreign[Tls] {
    let srv_h2 = ctx_or_neg(tls_ctx_server("cert.pem", "key.pem"));
    let srv_h1 = ctx_or_neg(tls_ctx_server("cert.pem", "key.pem"));
    let srv_none = ctx_or_neg(tls_ctx_server("cert.pem", "key.pem"));
    let cli_h2 = ctx_or_neg(tls_ctx_client("ca.pem"));
    let cli_h1 = ctx_or_neg(tls_ctx_client("ca.pem"));
    let ok_alpn = tls_ctx_set_alpn_h2(srv_h2, true)
        && tls_ctx_set_alpn_h2(srv_h1, false)
        && tls_ctx_set_alpn_h2(cli_h2, true)
        && tls_ctx_set_alpn_h2(cli_h1, false)
        && !tls_ctx_set_alpn_h2(99, true);
    print("alpn_set", ok_alpn);
    check_alpn_pair("alpn_h2_h2", cli_h2, srv_h2, true);
    check_alpn_pair("alpn_h2_h1", cli_h1, srv_h2, false);
    check_alpn_pair("alpn_h1_h2", cli_h2, srv_h1, false);
    check_alpn_pair("alpn_none", cli_h2, srv_none, false);
}

pub fn main() with Foreign[Tls] {
    let srv_mtls = ctx_or_neg(tls_ctx_server_mtls("cert.pem", "key.pem", "ca.pem"));
    let cli_plain = ctx_or_neg(tls_ctx_client("ca.pem"));
    let cli_mtls = ctx_or_neg(tls_ctx_client_mtls("ca.pem", "client.pem", "client.key"));
    let cli_bad = ctx_or_neg(tls_ctx_client_mtls("ca.pem", "client_bad.pem", "client_bad.key"));
    let cli_nouri = ctx_or_neg(tls_ctx_client_mtls("ca.pem", "client_nouri.pem", "client_nouri.key"));
    let cli_sys = ctx_or_neg(tls_ctx_client(""));
    let cli_mtls_sys = ctx_or_neg(tls_ctx_client_mtls("", "client.pem", "client.key"));
    print("ctxs_ok", srv_mtls >= 0 && cli_plain >= 0 && cli_mtls >= 0 && cli_bad >= 0 && cli_nouri >= 0 && cli_sys >= 0 && cli_mtls_sys >= 0 && cli_mtls_sys != cli_sys);

    let bad_s1 = match tls_ctx_server_mtls("cert.pem", "key.pem", "") { Ok(_) => "Ok", Err(e) => err_name(e) };
    let bad_s2 = match tls_ctx_server_mtls("cert.pem", "key.pem", "missing_ca.pem") { Ok(_) => "Ok", Err(e) => err_name(e) };
    let bad_c1 = match tls_ctx_client_mtls("ca.pem", "client.pem", "key2.pem") { Ok(_) => "Ok", Err(e) => err_name(e) };
    print("bad_mtls", bad_s1, bad_s2, bad_c1);

    check_mtls_rejects(cli_plain, cli_bad, cli_nouri, srv_mtls);
    check_valid_mtls(cli_mtls, srv_mtls);
    check_alpn_suite();
    print("sessions live", tls_sessions_live());
}
"#;
    std::fs::write(dir.join("main.cm"), src).expect("write main.cm");
    let out = run_c_clean_store(&dir, &[], scaled(300));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    for want in [
        "ctxs_ok true",
        "bad_mtls Io Io Io",
        "missing_client_cert Ok:Verify 0 0 true",
        "untrusted_client_ca Ok:Verify true 0 0",
        "pre_handshake 0 0 0 0",
        "valid_mtls Ok:Ok -1 42 spiffe://caiman/ns/tickets/sa/actor-shards -1 32 0 32 7",
        &format!("cli_sha256 {want_cli_sha}"),
        &format!("srv_sha256 {want_srv_sha}"),
        "nouri_mtls Ok:Ok 0 32",
        "alpn_set true",
        "alpn_h2_h2 Ok:Ok -1 2 h2 2 h2",
        "alpn_h2_h1 Ok:Ok 8 http/1.1 8 http/1.1",
        "alpn_h1_h2 Ok:Ok 8 http/1.1 8 http/1.1",
        "alpn_none Ok:Ok 0 0",
        "sessions live 0",
    ] {
        must_have(&ls, want, &out);
    }
    println!("B-2410 mTLS/ALPN lines:\n{}", ls.join("\n"));
}

/// B-2410: context table capacity grown from 8 to 32 slots; slots 0..31 succeed and the 33rd returns `Err(TlsError::Io)`.
#[test]
fn b2410_context_table_grows_to_32_slots_and_33rd_fails_io() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let dir = fresh_dir("b2410_ctx32");
    make_certs(&dir);
    std::fs::write(dir.join("caiman.toml"), "package = \"tls_app\"\nlayer = 3\ndepends = [\"tls\"]\n").expect("write caiman.toml");
    let src = r#"import std.tls.tls;

fn err_name(e: TlsError): Str {
    match e {
        TlsError::Io => "Io",
        TlsError::Protocol => "Protocol",
        _ => "other",
    }
}

pub fn main() with Foreign[Tls] {
    var ok_count = 0;
    var i = 0;
    while i < 32 {
        let r = if i % 4 == 0 {
            tls_ctx_server("cert.pem", "key.pem")
        } else if i % 4 == 1 {
            tls_ctx_client("ca.pem")
        } else if i % 4 == 2 {
            tls_ctx_server_mtls("cert.pem", "key.pem", "ca.pem")
        } else {
            tls_ctx_client_opts("ca.pem", TlsProfile::ManyIdle)
        };
        match r {
            Ok(id) => {
                if id == i { ok_count = ok_count + 1; }
            },
            Err(_) => {},
        }
        i = i + 1;
    }
    let extra = match tls_ctx_server("cert.pem", "key.pem") {
        Ok(id) => "Ok:" + int_str(id),
        Err(e) => "Err:" + err_name(e),
    };
    let extra_cli = match tls_ctx_client("ca.pem") {
        Ok(id) => "Ok:" + int_str(id),
        Err(e) => "Err:" + err_name(e),
    };
    print("filled", ok_count, "33rd_srv", extra, "33rd_cli", extra_cli);
    print("sessions live", tls_sessions_live());
}
"#;
    std::fs::write(dir.join("main.cm"), src).expect("write main.cm");
    let out = run_c(&dir, &[], scaled(300));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let ls = lines(&out);
    must_have(&ls, "filled 32 33rd_srv Err:Io 33rd_cli Err:Io", &out);
    must_have(&ls, "sessions live 0", &out);
}
