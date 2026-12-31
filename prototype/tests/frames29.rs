//! Lane 029, checks C1 and C4: what the frame layout (only the dropped places of a frame are zeroed (lane 140), freed frames are kept in a size-class
//! list) and the reclaim of finished riverflows must not break.
//!
//! * negative tests for frame reuse: a riverflow cancelled while suspended before it binds its Bytes (the cancel path frees a
//!   place that was never assigned), a fallible call repeated many times (a reused frame must not leak its tail into the next
//!   call), run with the frame tail poisoned (`-DRT_FRAME_POISON`) under ASan+UBSan and at `-O2` with the pool on;
//! * a mutant of the layout (nothing past the header zeroed) must make the cancel test fail, so the tests have teeth;
//! * live blocks at exit do not grow with the number of riverflows that are detached, joined, or lose a race.
//!
//! Generated files go to `scratch/frames29/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/frames29"), "run")
}

fn emit(cm: &PathBuf, c: &PathBuf) {
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(cm).arg("-o").arg(c).output().unwrap();
    assert!(o.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&o.stderr));
}

fn gcc(c: &PathBuf, bin: &PathBuf, flags: &[&str]) {
    let o = Command::new("gcc").args(flags).arg("-w").arg("-o").arg(bin).arg(c).arg("-lm").output().unwrap();
    assert!(o.status.success(), "gcc failed: {}", String::from_utf8_lossy(&o.stderr));
}

fn printed(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once("prints: ").map(|x| x.1.to_string())).collect()
}

fn corpus(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

const PROGRAMS: &[&str] = &["frame29_cancel_before_binding", "frame29_reuse_after_error", "frame29_detached_spawns", "frame29_chan_receiver_moves", "frame29_reply_channels", "chan29c_marker_literal", "chan29c_dead_send_fail", "chan29c_dead_send_block", "chan29c_blocked_sender_at_free", "chan29c_buffered_at_end"];

#[test]
fn frames_with_a_poisoned_tail_run_like_the_interpreter_under_asan_and_with_the_pool_on() {
    let s = scratch();
    for name in PROGRAMS {
        let cm = corpus(name);
        let c = s.join(format!("{name}.c"));
        emit(&cm, &c);
        let want = printed(&Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&cm).output().unwrap());
        assert!(!want.is_empty(), "{name}: the interpreter printed nothing");
        for (tag, flags) in [("asan", vec!["-O1", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]), ("pool", vec!["-O2", "-DRT_FRAME_POISON"]), ("nopool", vec!["-O2", "-DRT_FRAME_POISON", "-DRT_NO_FRAME_POOL"])] {
            let bin = s.join(format!("{name}_{tag}"));
            gcc(&c, &bin, &flags);
            let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
            assert!(run.status.success(), "{name} [{tag}]: exit {:?}: {}", run.status.code(), String::from_utf8_lossy(&run.stderr));
            assert_eq!(printed(&run), want, "{name} [{tag}]");
        }
    }
}

#[test]
fn a_layout_that_zeroes_only_the_header_makes_the_cancel_test_fail() {
    // Mutant: every frame zeroes its header, result and mark only. The cancel path then frees an unassigned place.
    let s = scratch();
    let name = "frame29_cancel_before_binding";
    let c = s.join(format!("{name}_mutsrc.c"));
    emit(&corpus(name), &c);
    let text = fs::read_to_string(&c).unwrap();
    let mut out = String::new();
    for line in text.lines() {
        if let (Some(i), true) = (line.find("rt_frame_alloc(sizeof("), line.contains("offsetof(") || line.contains(", sizeof(") || line.contains(", 0, 0)")) {
            let ty = &line[i + "rt_frame_alloc(sizeof(".len()..];
            let ty = &ty[..ty.find(')').unwrap()];
            out.push_str(&format!("{}rt_frame_alloc(sizeof({ty}), 0, offsetof({ty}, smark) + sizeof(int));\n", &line[..i]));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert_ne!(out, text, "the mutant changed nothing");
    let mc = s.join(format!("{name}_mut.c"));
    fs::write(&mc, out).unwrap();
    let bin = s.join(format!("{name}_mut"));
    gcc(&mc, &bin, &["-O1", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]);
    let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
    assert!(!run.status.success(), "the mutant passed: the cancel test does not exercise the zeroed prefix");
}

/// Live blocks the program reports at exit (CAIMAN_STATS), ASan+UBSan build.
fn live(name: &str, src: &str) -> u64 {
    let s = scratch();
    let cm = s.join(format!("{name}.cm"));
    fs::write(&cm, src).unwrap();
    let c = s.join(format!("{name}.c"));
    emit(&cm, &c);
    let bin = s.join(name);
    gcc(&c, &bin, &["-O0", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]);
    let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=1").output().unwrap();
    let err = String::from_utf8_lossy(&run.stderr).to_string();
    assert!(run.status.success() && !err.contains("Sanitizer"), "{name}: {err}");
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(" live=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()
}

fn grow_free(label: &str, template: &str) {
    let (a, b) = (live(&format!("{label}_50"), &template.replace("@N@", "50")), live(&format!("{label}_400"), &template.replace("@N@", "400")));
    assert_eq!(a, b, "{label}: live blocks at exit grow with the number of riverflows ({a} at 50, {b} at 400)");
}

/// The channel flag of the program's `channel(..)` sites, in source order (`#define RT_CHLOC_<n>_ 0|1` in the emitted text).
fn chan_flags(name: &str) -> Vec<char> {
    let s = scratch();
    let c = s.join(format!("{name}.flags.c"));
    emit(&corpus(name), &c);
    let text = fs::read_to_string(&c).unwrap();
    let mut defs: Vec<(usize, char)> = text
        .lines()
        .filter_map(|l| l.strip_prefix("#define RT_CHLOC_"))
        .filter_map(|r| {
            let (n, v) = r.split_once("_ ")?;
            Some((n.parse().ok()?, v.trim().chars().next()?))
        })
        .collect();
    defs.sort();
    defs.into_iter().map(|d| d.1).collect()
}

#[test]
fn only_channels_nobody_else_receives_on_are_freed_by_their_creator() {
    // The receiver end moves to another riverflow: not freed. The reply channel of a request/reply pair is received on by
    // its creator only: freed. (`main` creates the request channel, which is received on by the server: not freed.)
    // Lane 492 / B-473: bit 2 of the flag is the counted bit (`chan_counted=4`); all resolved channels have bit 2 set (`1 | 4 = 5`), main is `4`.
    assert_eq!(chan_flags("frame29_chan_receiver_moves"), vec!['4']);
    assert_eq!(chan_flags("frame29_reply_channels"), vec!['5', '5', '4']); // client, slow_client, main
}

#[test]
fn detached_joined_and_race_loser_riverflows_leave_no_live_blocks_behind() {
    grow_free(
        "detached",
        "fn worker(c: Channel[Int], k: Int) with Suspend {\n    var b = bytes_new(8);\n    bytes_set(b, 0, 3);\n    yield();\n    discard send(c, bytes_len(b) + k);\n}\npub fn main() with Spawn, Suspend {\n    let c = channel(8, Block);\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        spawn worker(c, i % 7);\n        sum = sum + recv(c);\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
    grow_free(
        "joined",
        "fn work(k: Int): Int with Suspend {\n    var b = bytes_new(8);\n    yield();\n    bytes_len(b) + k\n}\npub fn main() with Spawn, Suspend {\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        let h = spawn work(i % 5);\n        sum = sum + h.join();\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
    grow_free(
        "chan_local",
        "fn worker(k: Int): Int with Suspend {\n    let c = channel(1, Block);\n    discard send(c, k);\n    recv(c)\n}\npub fn main() with Spawn, Suspend {\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        let h = spawn worker(i % 5);\n        sum = sum + h.join();\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
    grow_free(
        "race",
        "fn slow(): Int with Suspend {\n    var b = bytes_new(16);\n    yield();\n    yield();\n    bytes_len(b)\n}\nfn fast(): Int { 2 }\npub fn main() with Spawn, Suspend {\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        sum = sum + race(slow, fast);\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
}

#[test]
fn a_string_literal_that_contains_the_flag_macro_text_is_printed_as_written() {
    // F1 of the lane 029b review: the flag fill used to rewrite `RT_CHLOC_0_` inside the literal and keep its length.
    let s = scratch();
    let c = s.join("chan29c_marker_literal.lit.c");
    emit(&corpus("chan29c_marker_literal"), &c);
    let text = fs::read_to_string(&c).unwrap();
    assert!(text.contains("\"RT_CHLOC_0_ is text\", 19"), "the literal was rewritten");
    let bin = s.join("chan29c_marker_literal_lit");
    gcc(&c, &bin, &["-O1", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]);
    let run = Command::new(&bin).env("CAIMAN_TRACE", "on").output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(printed(&run), vec!["RT_CHLOC_0_ is text 1".to_string()]);
}

#[test]
fn a_receive_on_a_freed_channel_is_a_loud_internal_error_not_a_silent_hang() {
    // The mutant of a wrong proof (F4): the channel `maker` creates is received on by another riverflow, so the compiler leaves
    // it allocated; forcing every flag to 1 frees it when `maker` ends, and the late receive must fail with the message.
    let s = scratch();
    let cm = s.join("dead_recv.cm");
    fs::write(
        &cm,
        "fn taker(bus: Channel[Channel[Int]]) with Suspend {\n    let c = recv(bus);\n    yield();\n    yield();\n    print(recv(c))\n}\nfn maker(bus: Channel[Channel[Int]]) with Suspend {\n    let c = channel(1, Block);\n    discard send(bus, c.clone());\n}\npub fn main() with Spawn, Suspend {\n    let bus = channel(2, Block);\n    spawn taker(bus.clone());\n    let m = spawn maker(bus.clone());\n    m.join();\n    yield();\n    yield();\n    yield();\n    print(1)\n}\n",
    )
    .unwrap();
    let c = s.join("dead_recv.c");
    emit(&cm, &c);
    let text = fs::read_to_string(&c).unwrap();
    // Lane 492 / B-473: not local, and counted (bit 2), so 4 (was 0); the mutant below forces bit 0 (local) on `_ 4` (`_ 5`).
    assert!(text.contains("#define RT_CHLOC_1_ 4"), "the proof should refuse this channel");
    let mutant = text.replace("_ 4\n", "_ 5\n");
    let mc = s.join("dead_recv_mut.c");
    fs::write(&mc, mutant).unwrap();
    let bin = s.join("dead_recv_mut");
    gcc(&mc, &bin, &["-O1", "-fsanitize=undefined,address", "-fno-sanitize-recover=all"]);
    let run = Command::new(&bin).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
    assert!(!run.status.success(), "the wrong proof went unnoticed");
    assert!(String::from_utf8_lossy(&run.stderr).contains("receive on a freed channel"), "{}", String::from_utf8_lossy(&run.stderr));
    // unmutated, the program runs like the interpreter
    let bin = s.join("dead_recv_ok");
    gcc(&c, &bin, &["-O1"]);
    let want = printed(&Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&cm).output().unwrap());
    assert_eq!(printed(&Command::new(&bin).env("CAIMAN_TRACE", "on").output().unwrap()), want);
}

#[test]
fn messages_left_in_a_local_channel_when_its_creator_finishes_are_freed() {
    // F3: decision 21.7 drops buffered values when the scope ends; before lane 029c each riverflow kept 4 blocks.
    grow_free(
        "buffered",
        "fn leaver(k: Int): Int with Suspend {\n    let c = channel(4, Block);\n    var a = bytes_new(8);\n    var b = bytes_new(16);\n    discard send(c, a);\n    discard send(c, b);\n    k\n}\npub fn main() with Spawn, Suspend {\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        let h = spawn leaver(i % 5);\n        sum = sum + h.join();\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
    // records that carry Bytes are dropped through their fields
    grow_free(
        "buffered_record",
        "unique type Msg { id: Int, body: Bytes }\nfn leaver(k: Int): Int with Suspend {\n    let c = channel(4, Block);\n    var a = bytes_new(8);\n    var b = bytes_new(16);\n    discard send(c, Msg { id: k, body: a });\n    discard send(c, Msg { id: k, body: b });\n    k\n}\npub fn main() with Spawn, Suspend {\n    var i = 0;\n    var sum = 0;\n    while i < @N@ {\n        let h = spawn leaver(i % 5);\n        sum = sum + h.join();\n        i = i + 1;\n    }\n    print(sum)\n}\n",
    );
}
