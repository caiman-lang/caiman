//! Reactor scale, default persistent reactors, 4-ary deadline heap, listen backlog, SIGTERM drain,
//! and Linux opt-in io_uring batched send verification (B-2398, B-2405, B-2406, B-2412, B-2429, B-2444).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const SAN_FLAGS: &[&str] = &[
    "-O0",
    "-g",
    "-ffp-contract=off",
    "-fsanitize=address,undefined",
    "-fno-sanitize-recover=undefined",
    "-Wall",
    "-Wextra",
    "-Werror",
];

const OPT_FLAGS: &[&str] = &["-O2", "-Wall", "-Werror"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().expect("repo root")
}

fn scratch() -> PathBuf {
    common::private_dir(&repo_root().join("scratch/reactor_scale_300k"), "run")
}

fn cc_bin() -> String {
    std::env::var("CC").unwrap_or_else(|_| "cc".to_string())
}

fn is_clang(cc: &str) -> bool {
    Command::new(cc)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("clang"))
        .unwrap_or(false)
}

fn compile_c_harness(name: &str, body: &str, flags: &[&str], extra: &[&str]) -> PathBuf {
    let dir = scratch();
    let src_path = dir.join(format!("{name}.c"));
    let bin_path = dir.join(name);
    let rt_tests_dir = repo_root().join("runtime/tests");
    let full = format!("#include \"harness.h\"\n{body}\n");
    fs::write(&src_path, full).expect("write C harness");

    let cc = cc_bin();
    let mut cmd = Command::new(&cc);
    cmd.arg("-std=gnu11")
        .arg("-pthread")
        .args(flags)
        .arg("-Wno-unused-parameter");
    if is_clang(&cc) {
        cmd.arg("-Wno-unknown-warning-option");
    }
    if cfg!(target_os = "macos") {
        cmd.arg("-DRT_OS_MACOS");
    }
    cmd.arg("-I")
        .arg(&rt_tests_dir)
        .args(extra)
        .arg("-o")
        .arg(&bin_path)
        .arg(&src_path)
        .arg("-lm");

    let out = cmd.output().expect("compile C harness");
    assert!(
        out.status.success(),
        "compile {name} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    bin_path
}

fn run_bin(bin: &Path, envs: &[(&str, &str)], san: bool) -> (String, String, i32) {
    let mut cmd = Command::new(bin);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = common::output_within(&mut cmd, common::scaled(120), &bin.display().to_string())
        .unwrap_or_else(|e| panic!("{e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
        panic!("{setup_err}");
    }
    if san {
        assert!(
            !stderr.contains("AddressSanitizer")
                && !stderr.contains("LeakSanitizer")
                && !stderr.contains("runtime error:"),
            "sanitizer error in {}:\nstdout:\n{stdout}\nstderr:\n{stderr}",
            bin.display()
        );
    }
    (stdout, stderr, out.status.code().unwrap_or(-1))
}

fn build_cm(name: &str, src: &str, flags: &[&str]) -> PathBuf {
    let dir = scratch();
    let cm_path = dir.join(format!("{name}.cm"));
    let c_path = dir.join(format!("{name}.c"));
    let bin_path = dir.join(name);
    fs::write(&cm_path, src).expect("write .cm");
    let emit = Command::new(BIN)
        .arg("--emit-c")
        .arg(&cm_path)
        .arg("-o")
        .arg(&c_path)
        .output()
        .expect("emit-c");
    assert!(
        emit.status.success(),
        "--emit-c {name} failed:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let cc = cc_bin();
    let mut cmd = Command::new(&cc);
    cmd.args(flags)
        .arg("-Wno-unused-parameter")
        .arg("-Wno-missing-field-initializers");
    if is_clang(&cc) {
        cmd.arg("-Wno-unknown-warning-option");
    }
    if cfg!(target_os = "macos") {
        cmd.arg("-DRT_OS_MACOS");
    }
    cmd.arg("-o").arg(&bin_path).arg(&c_path).arg("-lm");
    let out = cmd.output().expect("cc .c");
    assert!(
        out.status.success(),
        "cc {name} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    bin_path
}

fn stat_val(stderr: &str, key: &str) -> Option<u64> {
    let line = stderr.lines().find(|l| l.starts_with("stats:"))?;
    let needle = format!("{key}=");
    let rest = line.split(&needle).nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[test]
fn b2398_paged_fd_table_boundaries_300k_budget_and_high_fds() {
    let c_src = r#"
static void make_nb_pair(int sv[2]) {
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
    rt_fd_nonblock(sv[0]);
    rt_fd_nonblock(sv[1]);
}
int main(void) {
    t_init();
    CHECK_EQ(sizeof(rt_fdent), 12);
    CHECK_EQ(RT_FDPAGE_SIZE, 4096);
    CHECK_EQ(RT_FD_HARD_MAX, 1048576);
    CHECK_EQ(RT_FD_MAX_PAGES, 256);

    /* 1. Boundary checks: 0, 1, 4095, 4096, cap-1, cap with zero-alloc page 0. */
    rt_fd_pages_release();
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    uint64_t live0 = rt_st_live;
    uint64_t alloc0 = rt_st_allocs;

    rt_fd_set_cap_for_test(0);
    CHECK_EQ(rt_h_make(0), -1);
    CHECK_EQ(rt_h_fd(0), -1);

    rt_fd_set_cap_for_test(1);
    CHECK(rt_h_make(0) >= 0);
    CHECK_EQ(rt_h_make(1), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);

    rt_fd_set_cap_for_test(4095);
    CHECK(rt_h_make(4094) >= 0);
    CHECK_EQ(rt_h_make(4095), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);

    rt_fd_set_cap_for_test(4096);
    CHECK(rt_h_make(4095) >= 0);
    CHECK_EQ(rt_h_make(4096), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    CHECK_EQ(rt_st_allocs, alloc0); /* Page 0 in BSS -> 0 rt_alloc calls! */

    /* 2. P-A1 memory budget at 300,000 descriptors: <= 4 MiB (74 pages * 48 KiB = 3.47 MiB). */
    rt_fd_set_cap_for_test(300000);
    for (int fd = 0; fd < 300000; fd += 4096) {
        CHECK(rt_h_make(fd) >= 0);
    }
    CHECK(rt_h_make(299999) >= 0);
    CHECK_EQ(rt_h_make(300000), -1);
    CHECK_EQ(rt_h_fd(300000), -1);
    int pages = rt_fd_pages_allocated();
    size_t total_bytes = (size_t)(pages + 1) * sizeof(rt_fdent) * RT_FDPAGE_SIZE;
    printf("p_a1: lazy_pages=%d total_pages=%d bytes=%zu\n", pages, pages + 1, total_bytes);
    CHECK_EQ(pages, 73); /* pages 1..73 + page 0 in BSS = 74 pages */
    CHECK(total_bytes <= 4u * 1024u * 1024u);

    /* Release pages cleanly when rt_nwfd == 0 -> live returns to baseline. */
    CHECK_EQ(rt_nwfd, 0);
    rt_fd_pages_release();
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    CHECK_EQ(rt_st_live, live0);

    /* 3. Real socketpairs past old 16,384 cliff under persistent reactor (rt_npollonly == 0). */
    rt_fd_set_cap_for_test(-1);
    int cap = rt_fd_cap_get();
    printf("os_fd_cap=%d epoll=%d\n", cap, rt_ep_on());
    if (cap >= 22000) {
        int npairs = cap >= 75000 ? 35000 : 10000;
        int* fds = (int*)malloc(sizeof(int) * (size_t)npairs * 2);
        int64_t* hs = (int64_t*)malloc(sizeof(int64_t) * (size_t)npairs);
        CHECK(fds != NULL && hs != NULL);
        int max_fd = 0;
        for (int i = 0; i < npairs; i++) {
            int sv[2];
            make_nb_pair(sv);
            fds[2 * i] = sv[0];
            fds[2 * i + 1] = sv[1];
            hs[i] = rt_h_make(sv[0]);
            CHECK(hs[i] >= 0);
            if (sv[0] > max_fd) max_fd = sv[0];
            if (sv[1] > max_fd) max_fd = sv[1];
        }
        CHECK(max_fd > RT_MAXFD);
        /* Suspend & wake on the highest fd (> RT_MAXFD) via persistent reactor with rt_npollonly == 0. */
        int last_rd = fds[2 * (npairs - 1)];
        int last_wr = fds[2 * (npairs - 1) + 1];
        char ch = 'Z';
        CHECK_EQ(write(last_wr, &ch, 1), 1);
        rt_cur = 0;
        CHECK_EQ(rt_suspend_fd(last_rd, 0), 2);
        CHECK_EQ(rt_npollonly, 0);
        CHECK_EQ(rt_nwfd, 0);
        if (rt_ep_on()) CHECK_EQ(rt_fd_at(last_rd)->ep_mode, 1);
        char got = 0;
        CHECK_EQ(read(last_rd, &got, 1), 1);
        CHECK_EQ(got, 'Z');
        /* Close all pairs and verify stale handles are refused. */
        for (int i = 0; i < npairs; i++) {
            rt_host_close(hs[i]);
            CHECK_EQ(rt_h_fd(hs[i]), -1);
            rt_fd_close(fds[2 * i + 1]);
        }
        free(fds);
        free(hs);
        printf("high_fds_ok: pairs=%d max_fd=%d npollonly=%d\n", npairs, max_fd, rt_npollonly);
    }
    rt_exit(0);
    return 0;
}
"#;
    let bin = compile_c_harness("b2398_paged_300k", c_src, SAN_FLAGS, &[]);
    let (stdout, stderr, code) = run_bin(&bin, &[("CAIMAN_STATS", "1")], true);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("p_a1: lazy_pages=73 total_pages=74"), "{stdout}");
    assert!(stdout.contains("high_fds_ok:"), "{stdout}");
    eprintln!("{stdout}");
}

#[test]
fn b2405_default_reactor_close_wakeup_and_portable_fallback() {
    let c_src = r#"
int main(void) {
    t_init();
    int ep = rt_ep_on();
#ifdef RT_OS_PORTABLE
    CHECK_EQ(ep, 0);
    CHECK(rt_rx_open_refused >= 1);
#else
    const char* env = getenv("CAIMAN_EPOLL");
    if (env != NULL && env[0] == '0') CHECK_EQ(ep, 0);
    else CHECK_EQ(ep, 1);
#endif
    /* B-1788: close-while-waiting wakes parked riverflow immediately. */
    {
        int sv[2], t1 = t_new_slot("w1");
        int64_t h, got = -1;
        rt_bytes b = rt_bytes_new(8);
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
        rt_fd_nonblock(sv[0]);
        rt_fd_nonblock(sv[1]);
        h = rt_h_make(sv[0]);
        rt_enqueue(0);
        rt_cur = t1;
        CHECK_EQ(rt_tcp_read(h, &b, 0, 8, &got), 2);
        CHECK_EQ(rt_cur, 0);
        rt_host_close(h);
        CHECK_EQ(rt_tasks[t1]->fd_ready, 1);
        rt_dispatch(0);
        CHECK_EQ(rt_cur, t1);
        CHECK_EQ(rt_tcp_read(h, &b, 0, 8, &got), 1);
        rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
        rt_cur = 0;
        rt_fd_close(sv[1]);
        rt_bytes_free(b);
    }
    printf("reactor_ok ep=%d open_ref=%llu fd_ref=%llu\n", ep, (unsigned long long)rt_rx_open_refused, (unsigned long long)rt_rx_fd_refused);
    rt_exit(0);
    return 0;
}
"#;
    let bin_native = compile_c_harness("b2405_native", c_src, SAN_FLAGS, &[]);
    let (out_def, _, c1) = run_bin(&bin_native, &[], true);
    assert_eq!(c1, 0);
    assert!(out_def.contains("reactor_ok ep=1"), "{out_def}");

    let (out_off, _, c2) = run_bin(&bin_native, &[("CAIMAN_EPOLL", "0")], true);
    assert_eq!(c2, 0);
    assert!(out_off.contains("reactor_ok ep=0"), "{out_off}");

    let bin_port = compile_c_harness("b2405_portable", c_src, SAN_FLAGS, &["-DRT_OS_PORTABLE"]);
    let (out_p, _, c3) = run_bin(&bin_port, &[], true);
    assert_eq!(c3, 0);
    assert!(out_p.contains("reactor_ok ep=0 open_ref=1"), "{out_p}");
}

#[test]
fn b2405_deadline_4ary_heap_1k_to_60k_scaling() {
    let c_src = r#"
static uint64_t fake_now = 1000000000ull;
static uint64_t fake_clock(void) { return fake_now; }

static double bench_heap(int n, int ops, double* peek_ns_out) {
    int* ids = (int*)malloc(sizeof(int) * (size_t)n);
    CHECK(ids != NULL);
    rt_dl_virt_clock = fake_clock;
    fake_now = 1000000000ull;
    unsigned seed = 42u;
    for (int i = 0; i < n; i++) {
        ids[i] = t_new_slot("dl");
        rt_tasks[ids[i]]->status = ST_WFD;
        rt_tasks[ids[i]]->queued = 0;
        rt_tasks[ids[i]]->timed_out = 0;
        seed = seed * 1664525u + 1013904223u;
        rt_tasks[ids[i]]->wait_deadline_ns = fake_now + (uint64_t)(1000 + (seed % 1000000u)) * 1000ull;
        rt_ndl++;
        rt_dl_heap_push(ids[i]);
    }
    CHECK_EQ(rt_dl_heap_n, n);
    /* Measure O(1) rt_dl_wait_ms peek cost. */
    volatile int sink = 0;
    double t0 = t_now_us();
    for (int k = 0; k < ops; k++) {
        sink += rt_dl_wait_ms();
    }
    double peek_us = t_now_us() - t0;
    *peek_ns_out = (peek_us * 1000.0) / (double)ops;
    (void)sink;

    /* Measure O(log_4 n) remove + push cycle cost. */
    t0 = t_now_us();
    for (int k = 0; k < ops; k++) {
        int id = ids[k % n];
        rt_dl_heap_remove(id);
        seed = seed * 1664525u + 1013904223u;
        rt_tasks[id]->wait_deadline_ns = fake_now + (uint64_t)(1000 + (seed % 1000000u)) * 1000ull;
        rt_dl_heap_push(id);
    }
    double churn_ns = ((t_now_us() - t0) * 1000.0) / (double)ops;

    /* Expire all N deadlines in monotonic + slot order. */
    fake_now += 2000000000ull;
    rt_dl_expire();
    CHECK_EQ(rt_dl_heap_n, 0);
    uint64_t prev_dl = 0;
    int prev_id = -1;
    int popped = 0;
    while (rt_qn > 0) {
        int id = rt_q[rt_qhead];
        rt_qhead = (rt_qhead + 1) & (rt_qcap - 1);
        rt_qn--;
        rt_tasks[id]->queued = 0;
        CHECK(rt_tasks[id]->wait_deadline_ns >= prev_dl);
        if (rt_tasks[id]->wait_deadline_ns == prev_dl) CHECK(id > prev_id);
        prev_dl = rt_tasks[id]->wait_deadline_ns;
        prev_id = id;
        rt_tasks[id]->wait_deadline_ns = 0;
        rt_tasks[id]->timed_out = 0;
        rt_tasks[id]->status = ST_DONE;
        rt_ndl--;
        popped++;
    }
    CHECK_EQ(popped, n);
    CHECK_EQ(rt_ndl, 0);
    for (int i = 0; i < n; i++) rt_reclaim_all(ids[i]);
    free(ids);
    rt_dl_virt_clock = NULL;
    return churn_ns;
}

int main(void) {
    t_init();
    double peek_1k = 0.0, peek_60k = 0.0;
    double churn_1k = bench_heap(1000, 50000, &peek_1k);
    double churn_60k = bench_heap(60000, 50000, &peek_60k);
    printf("heap_1k: peek_ns=%.2f churn_ns=%.2f\n", peek_1k, churn_1k);
    printf("heap_60k: peek_ns=%.2f churn_ns=%.2f\n", peek_60k, churn_60k);
    /* O(1) peek and O(log_4 n) churn: vastly sublinear vs 60x O(ntasks) scan. */
    CHECK(peek_60k < peek_1k * 8.0 + 25.0);
    CHECK(churn_60k < churn_1k * 8.0 + 200.0);
    rt_exit(0);
    return 0;
}
"#;
    let bin = compile_c_harness("b2405_heap_60k", c_src, OPT_FLAGS, &[]);
    let (stdout, stderr, code) = run_bin(&bin, &[], false);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("heap_1k:") && stdout.contains("heap_60k:"), "{stdout}");
    eprintln!("{stdout}");
}

#[test]
fn b2406_invisible_listen_backlog_4096_and_cm_burst() {
    let cm = r#"
fn serve(c: Conn, out: Channel[Int]): Int with Net, Suspend {
    var b = bytes_with_cap(8);
    let r = match tcp_read(c, b, 0, 4) { Ok(n) => n, Err(_) => 0 };
    discard tcp_write(c, b, 0, r);
    discard c.close();
    discard send(out, r);
    r
}
fn client_ping(port: Int, out: Channel[Int]): Int with Net, Suspend {
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { discard send(out, -1); return -1; } };
    let msg = bytes_from_str("ping");
    discard tcp_write(c, msg, 0, 4);
    var rb = bytes_with_cap(8);
    let n = match tcp_read(c, rb, 0, 4) { Ok(v) => v, Err(_) => -2 };
    discard c.close();
    discard send(out, n);
    n
}
fn run_burst(): Int with Net, Suspend, Spawn {
    let l = match tcp_listen(0) { Ok(v) => v, Err(_) => { return -1; } };
    let port = match tcp_listener_port(l) { Ok(p) => p, Err(_) => { discard l.close(); return -2; } };
    let cdone = channel(64, Block);
    let sdone = channel(64, Block);
    var i = 0;
    while i < 32 {
        discard spawn client_ping(port, cdone.clone());
        i = i + 1;
    }
    var accepted = 0;
    while accepted < 32 {
        match tcp_accept(l) {
            Ok(conn) => {
                discard spawn serve(conn, sdone.clone());
                accepted = accepted + 1;
            },
            Err(_) => { break; },
        }
    }
    var sum = 0;
    var k = 0;
    while k < accepted {
        discard recv(sdone);
        sum = sum + recv(cdone);
        k = k + 1;
    }
    discard l.close();
    print("backlog_cm", accepted, sum);
    0
}
pub fn main() with Net, Suspend, Spawn {
    discard run_burst();
}
"#;
    let bin = build_cm("b2406_cm_burst", cm, SAN_FLAGS);
    let (stdout, stderr, code) = run_bin(&bin, &[("CAIMAN_STATS", "1")], true);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("backlog_cm 32 128"), "{stdout}");
    assert_eq!(stat_val(&stderr, "alloc_grow"), Some(0), "stderr:\n{stderr}");
}

#[test]
fn b2412_sigterm_drain_channel_non_polling_and_hung_guard() {
    let c_src = r#"
static void run_clean_drain(void) {
    int rd[2], st = 0;
    char c;
    CHECK(pipe(rd) == 0);
    fflush(stdout);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int ch;
        int64_t sig = 0;
        close(rd[0]);
        ch = rt_term_signal_with_drain(5000);
        CHECK(ch >= 0 && rt_term_fd >= 0);
        rt_cur = 0;
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ch;
        rt_wl_add(rt_chans[ch], 0, 0);
        CHECK_EQ(write(rd[1], "R", 1), 1);
        close(rd[1]);
        while (!rt_chan_try_recv(ch, &sig)) {
            CHECK(rt_poll_fds(0));
        }
        rt_tasks[0]->status = ST_READY;
        CHECK_EQ(sig, 15);
        rt_exit(0);
    }
    close(rd[1]);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    close(rd[0]);
    kill(pid, SIGTERM);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
}

static void run_hung_guard(void) {
    int rd[2], ep[2], st = 0;
    char c, buf[512];
    ssize_t n;
    CHECK(pipe(rd) == 0);
    CHECK(pipe(ep) == 0);
    fflush(stdout);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int ch;
        int64_t sig = 0;
        close(rd[0]);
        close(ep[0]);
        dup2(ep[1], 2);
        close(ep[1]);
        ch = rt_term_signal_with_drain(100);
        rt_cur = 0;
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ch;
        rt_wl_add(rt_chans[ch], 0, 0);
        CHECK_EQ(write(rd[1], "R", 1), 1);
        close(rd[1]);
        while (!rt_chan_try_recv(ch, &sig)) {
            CHECK(rt_poll_fds(0));
        }
        CHECK_EQ(sig, 15);
        for (;;) pause();
    }
    close(rd[1]);
    close(ep[1]);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    close(rd[0]);
    kill(pid, SIGTERM);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    n = read(ep[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    close(ep[0]);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    CHECK(strstr(buf, "sigterm drain timed out at guard") != NULL);
}

int main(void) {
    t_init();
    run_clean_drain();
    run_hung_guard();
    printf("sigterm_drain_ok\n");
    rt_exit(0);
    return 0;
}
"#;
    let bin = compile_c_harness("b2412_drain", c_src, SAN_FLAGS, &[]);
    let (stdout, stderr, code) = run_bin(&bin, &[], true);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("sigterm_drain_ok"), "{stdout}");
}

#[test]
fn b2429_io_uring_differential_cm_and_30k_fanout_and_cancel_uaf() {
    // 1. Differential Caiman program under CAIMAN_IOURING=0 vs CAIMAN_IOURING=1 (sanitized C + LSan).
    let cm = r#"
fn echo_one(c: Conn, out: Channel[Int]): Int with Net, Suspend {
    var b = bytes_with_cap(64);
    var got = 0;
    while got < 64 {
        net_deadline(2000);
        match tcp_read(c, b, got, 64 - got) {
            Ok(r) => {
                if r <= 0 { break; }
                got = got + r;
            },
            Err(_) => { break; },
        }
    }
    net_deadline(0);
    var sent = 0;
    while sent < got {
        net_deadline(2000);
        match tcp_write(c, b, sent, got - sent) {
            Ok(w) => {
                if w <= 0 { break; }
                sent = sent + w;
            },
            Err(_) => { break; },
        }
    }
    net_deadline(0);
    discard c.close();
    discard send(out, sent);
    sent
}
fn diff_client(port: Int, idx: Int, out: Channel[Int]): Int with Net, Suspend {
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { discard send(out, -1); return -1; } };
    var msg = bytes_new(64);
    var k = 0;
    while k < 64 {
        bytes_put_be(msg, k, 1, (idx + k) % 251);
        k = k + 1;
    }
    var sent = 0;
    var write_ok = true;
    while sent < 64 {
        net_deadline(2000);
        match tcp_write(c, msg, sent, 64 - sent) {
            Ok(w) => {
                if w <= 0 { write_ok = false; break; }
                sent = sent + w;
            },
            Err(_) => { write_ok = false; break; },
        }
    }
    net_deadline(0);
    var rb = bytes_with_cap(64);
    var got = 0;
    if write_ok {
        while got < 64 {
            net_deadline(2000);
            match tcp_read(c, rb, got, 64 - got) {
                Ok(r) => {
                    if r <= 0 { break; }
                    got = got + r;
                },
                Err(_) => { break; },
            }
        }
        net_deadline(0);
    }
    discard c.close();
    let res = if write_ok && got == 64 && bytes_eq(msg, 0, rb, 0, 64) { 64 } else { -3 };
    discard send(out, res);
    res
}
fn run_diff(): Int with Net, Suspend, Spawn {
    let l = match tcp_listen(0) { Ok(v) => v, Err(_) => { return -1; } };
    let port = match tcp_listener_port(l) { Ok(p) => p, Err(_) => { discard l.close(); return -2; } };
    let cdone = channel(64, Block);
    let sdone = channel(64, Block);
    var i = 0;
    while i < 24 {
        discard spawn diff_client(port, i, cdone.clone());
        i = i + 1;
    }
    var a = 0;
    while a < 24 {
        match tcp_accept(l) {
            Ok(conn) => {
                discard spawn echo_one(conn, sdone.clone());
                a = a + 1;
            },
            Err(_) => { break; },
        }
    }
    var ssum = 0;
    var csum = 0;
    var k = 0;
    while k < a {
        ssum = ssum + recv(sdone);
        csum = csum + recv(cdone);
        k = k + 1;
    }
    discard l.close();
    print("diff_uring", a, ssum, csum);
    0
}
pub fn main() with Net, Suspend, Spawn {
    discard run_diff();
}
"#;
    let bin_cm = build_cm("b2429_diff_cm", cm, SAN_FLAGS);
    let (out0, err0, code0) = run_bin(&bin_cm, &[("CAIMAN_IOURING", "0"), ("CAIMAN_STATS", "1")], true);
    let (out1, err1, code1) = run_bin(&bin_cm, &[("CAIMAN_IOURING", "1"), ("CAIMAN_STATS", "1")], true);
    assert_eq!(code0, 0, "uring=0 stderr:\n{err0}");
    assert_eq!(code1, 0, "uring=1 stderr:\n{err1}");
    assert_eq!(out0, out1, "differential mismatch:\n0: {out0}\n1: {out1}");
    assert!(out0.contains("diff_uring 24 1536 1536"), "{out0}");

    // 2. Sanitized C mid-flight cancel + fallback stress (AUD-G04, 100 rounds).
    let cancel_c = r#"
int main(void) {
    t_init();
#if !defined(RT_OS_PORTABLE) && !defined(RT_OS_MACOS)
    setenv("CAIMAN_IOURING", "1", 1);
    if (rt_uring_on()) {
        for (int round = 0; round < 100; round++) {
            int sv[2];
            int tc = t_new_slot("can");
            int64_t ch, out = -1;
            rt_bytes b = rt_bytes_new(512);
            memset(b.p, (int)(round & 0xFF), 512);
            CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
            rt_fd_nonblock(sv[0]);
            rt_fd_nonblock(sv[1]);
            ch = rt_h_make(sv[0]);
            rt_enqueue(0);
            rt_cur = tc;
            CHECK_EQ(rt_tcp_write(ch, b, 0, 512, &out), 2);
            CHECK_EQ(rt_cur, 0);
            rt_tasks[tc]->cancelled = 1;
            rt_wake_cancelled(tc);
            CHECK_EQ(rt_tasks[tc]->uring_slot, -1);
            /* Immediately free caller buffer to prove CQE-owned pool avoids ASan UAF! */
            rt_bytes_free(b);
            for (int k = 0; k < 8 && rt_os_uring_has_work(); k++) rt_uring_flush();
            while (rt_qn > 0) rt_dispatch(0);
            rt_tasks[tc]->status = ST_DONE;
            rt_reclaim_all(tc);
            rt_cur = 0;
            rt_host_close(ch);
            rt_fd_close(sv[1]);
        }
        printf("cancel_uaf_ok cancels=%llu\n", (unsigned long long)rt_os_uring_stat_cancels());
    } else {
        printf("cancel_uaf_ok skipped_kernel\n");
    }
#else
    printf("cancel_uaf_ok non_linux\n");
#endif
    rt_exit(0);
    return 0;
}
"#;
    let bin_cancel = compile_c_harness("b2429_cancel_uaf", cancel_c, SAN_FLAGS, &[]);
    let (out_c, err_c, code_c) = run_bin(&bin_cancel, &[("CAIMAN_IOURING", "1")], true);
    assert_eq!(code_c, 0, "stdout:\n{out_c}\nstderr:\n{err_c}");
    assert!(out_c.contains("cancel_uaf_ok"), "{out_c}");

    // 3. 30,000 x 64 B fan-out benchmark (-O2): CAIMAN_IOURING=0 vs CAIMAN_IOURING=1.
    let bench_c = r#"
static double run_fanout_30k(int use_uring, uint64_t* writes_out, uint64_t* batches_out) {
    enum { CONNS = 100, ROUNDS = 300, TOTAL = CONNS * ROUNDS };
    int sv[CONNS][2], tids[CONNS];
    int64_t hs[CONNS], outs[CONNS];
    rt_bytes payload = rt_bytes_new(64);
    memset(payload.p, 'X', 64);
    if (use_uring) setenv("CAIMAN_IOURING", "1", 1);
    else setenv("CAIMAN_IOURING", "0", 1);
    rt_os_uring_reset_for_test(0);
    for (int i = 0; i < CONNS; i++) {
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv[i]) == 0);
        rt_fd_nonblock(sv[i][0]);
        rt_fd_nonblock(sv[i][1]);
        hs[i] = rt_h_make(sv[i][0]);
        tids[i] = t_new_slot("fo");
    }
    uint64_t w0 = rt_st_sys[RT_SYS_WRITE];
    uint64_t b0 = rt_os_uring_stat_batches();
    double t0 = t_now_us();
    size_t total_rx = 0;
    char drain[8192];
    for (int r = 0; r < ROUNDS; r++) {
        if (use_uring && rt_uring_on()) {
            for (int i = 1; i < CONNS; i++) rt_enqueue(tids[i]);
            rt_cur = tids[0];
            for (int i = 0; i < CONNS; i++) {
                CHECK_EQ(rt_cur, tids[i]);
                CHECK_EQ(rt_tcp_write(hs[i], payload, 0, 64, &outs[i]), 2);
            }
            for (int i = 0; i < CONNS; i++) {
                int cur = rt_cur;
                int idx = -1;
                for (int k = 0; k < CONNS; k++) if (tids[k] == cur) { idx = k; break; }
                CHECK(idx >= 0);
                CHECK_EQ(rt_tcp_write(hs[idx], payload, 0, 64, &outs[idx]), 0);
                CHECK_EQ(outs[idx], 64);
                if (i + 1 < CONNS) rt_dispatch(cur);
            }
            rt_cur = 0;
        } else {
            rt_cur = 0;
            for (int i = 0; i < CONNS; i++) {
                CHECK_EQ(rt_tcp_write(hs[i], payload, 0, 64, &outs[i]), 0);
                CHECK_EQ(outs[i], 64);
            }
        }
        /* Periodically drain peer socket buffers so buffers never stall. */
        if ((r & 15) == 15 || r == ROUNDS - 1) {
            for (int i = 0; i < CONNS; i++) {
                for (;;) {
                    ssize_t n = read(sv[i][1], drain, sizeof drain);
                    if (n > 0) total_rx += (size_t)n;
                    else break;
                }
            }
        }
    }
    double elapsed_us = t_now_us() - t0;
    CHECK_EQ(total_rx, (size_t)TOTAL * 64u);
    *writes_out = rt_st_sys[RT_SYS_WRITE] - w0;
    *batches_out = rt_os_uring_stat_batches() - b0;
    for (int i = 0; i < CONNS; i++) {
        rt_tasks[tids[i]]->status = ST_DONE;
        rt_reclaim_all(tids[i]);
        rt_host_close(hs[i]);
        rt_fd_close(sv[i][1]);
    }
    rt_uring_cleanup();
    rt_bytes_free(payload);
    return (elapsed_us * 1000.0) / (double)TOTAL;
}

int main(void) {
    t_init();
    uint64_t w0 = 0, b0 = 0, w1 = 0, b1 = 0;
    double ns_write = run_fanout_30k(0, &w0, &b0);
    double ns_uring = run_fanout_30k(1, &w1, &b1);
    printf("fanout_30k_64b: write_ns=%.1f write_sys=%llu uring_ns=%.1f uring_sys=%llu uring_batches=%llu\n",
           ns_write, (unsigned long long)w0, ns_uring, (unsigned long long)w1, (unsigned long long)b1);
    CHECK_EQ(w0, 30000u);
    if (b1 > 0) {
        CHECK(w1 < w0 / 10); /* Batched io_uring cuts write syscalls by > 10x! */
    }
    rt_exit(0);
    return 0;
}
"#;
    let bin_bench = compile_c_harness("b2429_fanout_30k", bench_c, OPT_FLAGS, &[]);
    let (out_b, err_b, code_b) = run_bin(&bin_bench, &[], false);
    assert_eq!(code_b, 0, "stdout:\n{out_b}\nstderr:\n{err_b}");
    assert!(out_b.contains("fanout_30k_64b:"), "{out_b}");
    eprintln!("{out_b}");

    // 4. Regression tests (Gate 2 Findings #1 & #2):
    //    - Staged-but-unsubmitted io_uring send cancelled before flush transmits 0 bytes (overwritten with NOP).
    //    - rt_tcp_writev rejects NULL sent_inout and enforces expired deadline after partial io_uring completion.
    let reg_c = r#"
#include <fcntl.h>
#include <sys/socket.h>
int main(void) {
    t_init();
    setenv("CAIMAN_IOURING", "1", 1);
    rt_os_uring_reset_for_test(0);
    if (!rt_uring_on()) {
        printf("uring_reg_skip_unavail\n");
        rt_exit(0);
        return 0;
    }
    /* (a) Staged-but-unsubmitted cancel must transmit 0 bytes to peer */
    {
        int sv[2];
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
        rt_fd_nonblock(sv[0]);
        rt_fd_nonblock(sv[1]);
        const char msg[] = "MUST_NOT_ARRIVE!";
        int slot = rt_os_uring_stage_send(sv[0], msg, 16, 0);
        CHECK(slot >= 0);
        rt_os_uring_cancel_slot(slot);
        rt_uring_flush();
        {
            int tid = -1;
            int tries = 0;
            while (rt_os_uring_inflight_count() > 0 && tries < 16) {
                while (rt_os_uring_reap_one(&tid)) {}
                if (rt_os_uring_inflight_count() > 0) (void)rt_os_uring_submit(1);
                tries++;
            }
            while (rt_os_uring_reap_one(&tid)) {}
        }
        CHECK_EQ(rt_os_uring_inflight_count(), 0);
        char rx[32];
        ssize_t n = read(sv[1], rx, sizeof rx);
        CHECK(n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK));
        close(sv[0]);
        close(sv[1]);
    }
    /* (b) rt_tcp_writev NULL sent_inout rejected; partial CQE + expired deadline returns TimedOut */
    {
        int sv[2];
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
        rt_fd_nonblock(sv[0]);
        rt_fd_nonblock(sv[1]);
        int64_t h = rt_h_make(sv[0]);
        rt_bytes parts[2] = { rt_bytes_new(32), rt_bytes_new(32) };
        memset(parts[0].p, 'A', 32);
        memset(parts[1].p, 'B', 32);
        int64_t out = 0, sent = 0;
        CHECK_EQ(rt_tcp_writev(h, parts, 2, NULL, &out), 1);
        /* Stage a partial 16-byte send on slot with an already-expired uring_dl_ns */
        int slot = rt_os_uring_stage_send(sv[0], parts[0].p, 16, 0);
        CHECK(slot >= 0);
        (void)rt_os_uring_submit(1);
        int tid = -1;
        while (!rt_os_uring_poll_slot(slot, &(int32_t){0})) {
            if (!rt_os_uring_reap_one(&tid)) (void)rt_os_uring_submit(1);
        }
        rt_tasks[0]->uring_slot = slot;
        rt_tasks[0]->uring_dl_ns = 1; /* strictly in the past */
        CHECK_EQ(rt_tcp_writev(h, parts, 2, &sent, &out), 1);
        CHECK_EQ(sent, 16);
        CHECK_EQ(errno, ETIMEDOUT);
        rt_bytes_free(parts[0]);
        rt_bytes_free(parts[1]);
        rt_host_close(h);
        /* (c) Stale/closed handle with total==0 must still fail with RT_OS_SET_STALE (DECISIONS 117.487) */
        sent = 0;
        CHECK_EQ(rt_tcp_writev(h, NULL, 0, &sent, &out), 1);
        close(sv[1]);
    }
    /* (d) rt_os_uring_cleanup must NOT hang when a slot is left in state==2 (COMPLETED) */
    {
        int sv[2];
        CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
        rt_fd_nonblock(sv[0]);
        rt_fd_nonblock(sv[1]);
        const char ping[] = "PING";
        int slot = rt_os_uring_stage_send(sv[0], ping, 4, 0);
        CHECK(slot >= 0);
        (void)rt_os_uring_submit(1);
        int tid = -1;
        while (!rt_os_uring_poll_slot(slot, &(int32_t){0})) {
            if (!rt_os_uring_reap_one(&tid)) (void)rt_os_uring_submit(1);
        }
        /* Leave slot in state==2 (COMPLETED) without calling release_slot, then clean up! */
        rt_os_uring_cleanup();
        CHECK_EQ(rt_os_uring_inflight_count(), 0);
        close(sv[0]);
        close(sv[1]);
    }
    printf("uring_reg_ok\n");
    rt_exit(0);
    return 0;
}
"#;
    let bin_reg = compile_c_harness("b2429_uring_reg", reg_c, SAN_FLAGS, &[]);
    let (out_r, err_r, code_r) = run_bin(&bin_reg, &[], true);
    assert_eq!(code_r, 0, "stdout:\n{out_r}\nstderr:\n{err_r}");
    assert!(out_r.contains("uring_reg_ok") || out_r.contains("uring_reg_skip_unavail"), "{out_r}");
}

#[test]
fn b2444_macos_clock_kqueue_and_split_c_build_hygiene() {
    let root = repo_root();
    let macos_sys = fs::read_to_string(root.join("runtime/os/macos/sys.h")).expect("macos/sys.h");
    assert!(
        macos_sys.contains("clock_gettime_nsec_np(CLOCK_MONOTONIC)"),
        "AUD-CE04: macOS rt_os_clock_ns must use CLOCK_MONOTONIC"
    );
    assert!(
        !macos_sys.contains("clock_gettime_nsec_np(CLOCK_UPTIME_RAW)"),
        "AUD-CE04: CLOCK_UPTIME_RAW must be removed from rt_os_clock_ns"
    );
    let macos_idx = fs::read_to_string(root.join("runtime/os/macos/index.h")).expect("macos/index.h");
    assert!(macos_idx.contains("#include \"reactor.h\""), "macos/index.h must include kqueue reactor.h");
    let macos_rx = fs::read_to_string(root.join("runtime/os/macos/reactor.h")).expect("macos/reactor.h");
    assert!(macos_rx.contains("kqueue()") && macos_rx.contains("EVFILT_READ") && macos_rx.contains("EVFILT_WRITE") && macos_rx.contains("EV_DELETE"));

    // Split C build check (`--emit-c-split`) + steady-state stats check.
    let cm = r#"
fn run_split(): Int with Net, Suspend {
    let l = match tcp_listen(0) { Ok(v) => v, Err(_) => { return -1; } };
    let p = match tcp_listener_port(l) { Ok(v) => v, Err(_) => { discard l.close(); return -2; } };
    discard l.close();
    print("split_ok", p > 0);
    0
}
pub fn main() with Net, Suspend {
    discard run_split();
}
"#;
    let dir = scratch();
    let cm_path = dir.join("split_check.cm");
    let out_dir = dir.join("split_out");
    let _ = fs::remove_dir_all(&out_dir);
    fs::create_dir_all(&out_dir).expect("mkdir split_out");
    fs::write(&cm_path, cm).expect("write split_check.cm");

    let emit = Command::new(BIN)
        .arg("--emit-c-split")
        .arg(&cm_path)
        .arg("--out-dir")
        .arg(&out_dir)
        .args(["--chunk-fns", "4"])
        .output()
        .expect("emit-c-split");
    assert!(
        emit.status.success(),
        "--emit-c-split failed:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let mut c_files: Vec<PathBuf> = fs::read_dir(&out_dir)
        .expect("read split_out")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("c"))
        .collect();
    c_files.sort();
    assert!(!c_files.is_empty(), "expected split .c files");
    let bin = dir.join("split_check_bin");
    let cc = cc_bin();
    let mut cmd = Command::new(&cc);
    cmd.args(SAN_FLAGS)
        .arg("-Wno-unused-parameter")
        .arg("-Wno-missing-field-initializers");
    if is_clang(&cc) {
        cmd.arg("-Wno-unknown-warning-option");
    }
    if cfg!(target_os = "macos") {
        cmd.arg("-DRT_OS_MACOS");
    }
    cmd.arg("-I").arg(&out_dir).arg("-o").arg(&bin).args(&c_files).arg("-lm");
    let built = cmd.output().expect("compile split C");
    assert!(
        built.status.success(),
        "split C build failed:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (stdout, stderr, code) = run_bin(&bin, &[("CAIMAN_STATS", "1")], true);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert!(stdout.contains("split_ok true"), "{stdout}");
    assert_eq!(stat_val(&stderr, "alloc_grow"), Some(0), "stderr:\n{stderr}");
}
