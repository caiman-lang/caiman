//! Lane 802 (item P2 of docs/plans/VERIFICATION_PLAN.md): the test helpers that asked `/proc` about another process work
//! where there is no `/proc` (macOS). `private_dir` used to remove the scratch folder of every other live test process
//! there, so two test runs in one checkout broke each other. No test here builds or runs C, so the target runs natively
//! on the Mac and in the Linux VM alike.
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The environment variable that turns `worker_802_holds_its_scratch` into a worker: the folder two workers share.
const WORKER_PARENT: &str = "CAIMAN_802_WORKER_PARENT";
/// Set to 1 by the two-run procedure of the goal: `a_second_run_is_seen_when_expected` then fails unless it sees a peer run.
const EXPECT_PEER: &str = "CAIMAN_802_EXPECT_PEER";

/// The scratch folder of this test process, made the way every other test target makes its own.
fn scratch() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch/private_dir_802"), "run")).clone()
}

/// The pids of the other live processes that own a `run-<pid>` folder in `parent`.
fn live_peers(parent: &Path) -> Vec<u32> {
    let mine = std::process::id();
    let mut v = Vec::new();
    if let Ok(entries) = std::fs::read_dir(parent) {
        for e in entries.flatten() {
            if let Some(pid) = e.file_name().to_string_lossy().strip_prefix("run-").and_then(|p| p.parse::<u32>().ok()) {
                if pid != mine && common::pid_alive(pid) {
                    v.push(pid);
                }
            }
        }
    }
    v
}

#[test]
fn pid_alive_tells_a_live_process_from_a_reaped_one() {
    assert!(common::pid_alive(std::process::id()), "this process is alive");
    let mut sleeper = Command::new("sleep").arg("30").stdin(Stdio::null()).spawn().expect("run sleep");
    assert!(common::pid_alive(sleeper.id()), "a running child is alive");
    sleeper.kill().expect("kill sleep");
    sleeper.wait().expect("reap sleep");
    assert!(!common::pid_alive(sleeper.id()), "a reaped child is not alive");
    // A pid that is no process id (0, or one that does not fit) is never reported dead: nothing is removed on its account.
    assert!(common::pid_alive(0));
    assert!(common::pid_alive(u32::MAX));
}

#[test]
fn private_dir_keeps_the_folder_of_a_live_process_and_removes_that_of_a_dead_one() {
    let parent = scratch().join("sweep");
    std::fs::create_dir_all(&parent).expect("the parent folder");
    let mut live = Command::new("sleep").arg("30").stdin(Stdio::null()).spawn().expect("run sleep");
    let mut dead = Command::new("true").spawn().expect("run true");
    dead.wait().expect("reap true");
    let live_dir = parent.join(format!("run-{}", live.id()));
    let dead_dir = parent.join(format!("run-{}", dead.id()));
    let other_label = parent.join(format!("cases-{}", dead.id()));
    for d in [&live_dir, &dead_dir, &other_label] {
        std::fs::create_dir_all(d).expect("a scratch folder");
        std::fs::write(d.join("generated.c"), "x").expect("a scratch file");
    }
    let mine = common::private_dir(&parent, "run");
    let (live_kept, dead_gone, other_kept) = (live_dir.join("generated.c").exists(), !dead_dir.exists(), other_label.exists());
    let _ = live.kill();
    let _ = live.wait();
    assert_eq!(mine, parent.join(format!("run-{}", std::process::id())));
    assert!(mine.is_dir(), "the folder of this process exists");
    assert!(live_kept, "the scratch of the live process {} was removed", live.id());
    assert!(dead_gone, "the scratch of the dead process {} was kept", dead.id());
    assert!(other_kept, "a folder of another label was removed");
}

#[test]
fn open_fd_count_sees_one_more_descriptor_after_an_open() {
    let me = std::process::id();
    // Other tests of this process open and close descriptors at the same time, so the +1 is looked for a few times.
    let mut seen = false;
    for _ in 0..50 {
        let before = common::open_fd_count(me).expect("the descriptor count of this process");
        let file = std::fs::File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).expect("open Cargo.toml");
        let with_file = common::open_fd_count(me).expect("the descriptor count of this process");
        drop(file);
        assert!(before >= 3, "stdin, stdout and stderr are open: {before}");
        if with_file == before + 1 {
            seen = true;
            break;
        }
    }
    assert!(seen, "an open file never added exactly one descriptor");
    let mut sleeper = Command::new("sleep").arg("30").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("run sleep");
    let child = common::open_fd_count(sleeper.id());
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    assert!(child.map_or(false, |n| n >= 3), "the descriptors of a child are counted: {child:?}");
    assert_eq!(common::open_fd_count(sleeper.id()), None, "a reaped process has no descriptor count");
}

#[test]
fn the_load_average_is_read_and_the_load_factor_is_in_range() {
    let load = common::load_avg_1m().expect("the 1-minute load average");
    assert!(load >= 0.0 && load.is_finite(), "{load}");
    assert!((1..=8).contains(&common::load_factor()));
}

/// One of the two workers of `two_concurrent_runs_keep_each_others_scratch`; without the variable it does nothing. For
/// three seconds it asks for its private folder again and again, as the tests of one target do, so it sweeps the shared
/// parent while the other worker is alive, and it checks each time that its own marker file is still there.
#[test]
fn worker_802_holds_its_scratch() {
    let Some(parent) = std::env::var_os(WORKER_PARENT).map(PathBuf::from) else { return };
    let me = std::process::id();
    let dir = common::private_dir(&parent, "run");
    let marker = dir.join("owner");
    std::fs::write(&marker, me.to_string()).expect("write the marker");
    let end = Instant::now() + Duration::from_secs(3);
    let (mut rounds, mut peer_rounds) = (0u32, 0u32);
    while Instant::now() < end {
        assert_eq!(common::private_dir(&parent, "run"), dir);
        let text = std::fs::read_to_string(&marker).unwrap_or_default();
        assert_eq!(text, me.to_string(), "the scratch of the live process {me} was removed by another run (round {rounds})");
        rounds += 1;
        if !live_peers(&parent).is_empty() {
            peer_rounds += 1;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("WORKER pid={me} rounds={rounds} rounds_with_a_live_peer={peer_rounds}");
    assert!(peer_rounds > 0, "worker {me} never saw the other worker: the two did not overlap");
}

/// Two processes share one parent folder and each keeps its own `run-<pid>` while the other sweeps. With the `/proc` test
/// of the base this fails on a host without `/proc`: each worker removes the other's folder.
#[test]
fn two_concurrent_runs_keep_each_others_scratch() {
    let parent = scratch().join("two");
    std::fs::create_dir_all(&parent).expect("the parent folder");
    let exe = std::env::current_exe().expect("the path of this test binary");
    let start = || {
        Command::new(&exe)
            .args(["worker_802_holds_its_scratch", "--exact", "--nocapture", "--test-threads=1"])
            .env(WORKER_PARENT, &parent)
            .env_remove(EXPECT_PEER)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start a worker")
    };
    let (a, b) = (start(), start());
    let (a, b) = (a.wait_with_output().expect("worker a"), b.wait_with_output().expect("worker b"));
    for (name, o) in [("a", &a), ("b", &b)] {
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        println!("worker {name}: {}", text.lines().find_map(|l| l.find("WORKER pid=").map(|i| &l[i..])).map_or("no WORKER line", |l| l));
        assert!(o.status.success(), "worker {name} failed:\n{text}");
    }
}

/// The two-run procedure of goal 802 starts this target twice at the same time with CAIMAN_802_EXPECT_PEER=1. Each run then
/// waits (at most 20 s) until it sees the scratch folder of the other live run, so a pass of both proves they overlapped.
#[test]
fn a_second_run_is_seen_when_expected() {
    if std::env::var(EXPECT_PEER).map_or(true, |v| v != "1") {
        return;
    }
    let dir = scratch();
    let parent = dir.parent().expect("the shared parent").to_path_buf();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let peers = live_peers(&parent);
        if !peers.is_empty() {
            println!("PEER run pid={} sees live run(s) {:?}", std::process::id(), peers);
            // Stay long enough for the peer to see this run too, and for both to sweep once more.
            std::thread::sleep(Duration::from_secs(2));
            assert_eq!(common::private_dir(&parent, "run"), dir);
            assert!(dir.is_dir(), "the scratch of this live run was removed by the other run");
            return;
        }
        assert!(Instant::now() < end, "no second run was seen within 20 s");
        std::thread::sleep(Duration::from_millis(50));
    }
}
