//! Object-safe ports can be implemented without sealing the trait.
mod common;
use std::{fs, process::Command};

fn run(name: &str, source: &str, args: &[&str]) -> Result<String, String> {
    let path = common::private_dir(&std::env::temp_dir(), "open_dyn").join(format!("{name}.cm"));
    fs::write(&path, source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_caiman-proto"))
        .args(args)
        .arg(&path)
        .output()
        .unwrap();
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

#[test]
fn single_port_is_direct() {
    let src = r#"
trait Clock { fn time(borrow self): Int; }
struct Watch { ticks: Int }
impl Clock for Watch { fn time(borrow self): Int { self.ticks } }
fn read(clock: borrow dyn Clock): Int { clock.time() }
fn main() { let w = Watch { ticks: 42 }; print(read(w)); }
"#;
    for args in [&[][..], &["--run-mir"]] {
        assert_eq!(run("clock", src, args).unwrap().trim(), "42");
    }
    let c = run("clock", src, &["--emit-c"]).unwrap();
    assert!(!c.contains("vt->"));
}

#[test]
fn receiver_only_self() {
    let src = "trait Copy { fn copy(borrow self): Self; } fn get(v: borrow dyn Copy) {} fn main() {}";
    assert!(run("unsafe_object", src, &["--emit-c"]).unwrap_err().contains("E0606"));
}

#[test]
fn distinct_adapters_and_counted_values() {
    let src = r#"
trait Clock { fn time(borrow self): Int; }
struct Watch { ticks: Int }
struct Calendar { date: Int }
impl Clock for Watch { fn time(borrow self): Int { self.ticks } }
impl Clock for Calendar { fn time(borrow self): Int { self.date } }
fn read(clock: borrow dyn Clock): Int { clock.time() }
fn make(short: Bool): dyn Clock {
    if short { Watch { ticks: 42 } } else { Calendar { date: 23 } }
}
fn main() {
    let x = make(true);
    let y = make(false);
    print(read(x));
    print(read(y));
    print(read(x));
}
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("adapters", src, args).unwrap().trim(), "42\n23\n42");
    }
}

#[test]
fn send_bound_is_enforced_for_spawn() {
    let src = r#"
trait Clock: Send { fn time(borrow self): Int; }
struct Watch { ticks: Int }
impl Clock for Watch { fn time(borrow self): Int { self.ticks } }
fn read(clock: dyn Clock): Int { clock.time() }
fn main() with Spawn, Suspend {
    let x: dyn Clock = Watch { ticks: 42 };
    let h = spawn read(x);
    print(h.join());
}
"#;
    assert_eq!(run("send", src, &["--run-c"]).unwrap().trim(), "42");
    assert!(run("not_send", &src.replace(": Send", ""), &["--emit-c"])
        .unwrap_err()
        .contains("E0403"));
}

#[test]
fn suspending_adapter_lends_and_moves_a_unique_owner() {
    let src = r#"
trait Job { fn execute(borrow self): Int with Suspend; }
unique type Work { data: Bytes }
unique type Other { data: Bytes }
impl Job for Work { fn execute(borrow self): Int with Suspend { yield(); bytes_len(self.data) } }
impl Job for Other { fn execute(borrow self): Int with Suspend { yield(); bytes_len(self.data) } }
fn perform(job: borrow dyn Job): Int with Suspend { job.execute() }
fn main() with Suspend {
    let work = Work { data: bytes_new(7) };
    print(perform(work));
    let other = Other { data: bytes_new(8) };
    print(perform(other));
    let job: unique dyn Job = work;
    print(perform(job));
}
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("suspend", src, args).unwrap().trim(), "7\n8\n7");
    }
}

#[test]
fn open_suspending_trait_is_not_a_stable_export() {
    let src = r#"
trait Job { fn execute(borrow self): Int with Suspend; }
@export(symbol: "run_job") pub fn run_job(job: borrow dyn Job): Int { 0 }
fn main() {}
"#;
    let dir = common::private_dir(&std::env::temp_dir(), "dyn_lib");
    assert!(run("library", src, &["--emit-c-lib", dir.to_str().unwrap()])
        .unwrap_err()
        .contains("E0611"));
}

#[test]
fn multiple_borrowed_adapters_use_two_words() {
    let src = r#"
trait Clock { fn time(borrow self, offset: Int): Int; }
struct Watch { ticks: Int, zone: Int, freq: Int }
struct Calendar { date: Int }
impl Clock for Watch { fn time(borrow self, offset: Int): Int { self.ticks + offset } }
impl Clock for Calendar { fn time(borrow self, offset: Int): Int { self.date - offset } }
fn read(clock: borrow dyn Clock): Int { clock.time(5) }
fn main() {
    let w = Watch { ticks: 42, zone: 2, freq: 1000 };
    print(read(w));
    print(read(Calendar { date: 23 }));
}
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("borrowed", src, args).unwrap().trim(), "47\n18");
    }
    let c = run("borrowed", src, &["--emit-c"]).unwrap();
    assert!(c.contains("void *data; const cm_vt_Clock_dyn *vt;"));
    assert!(c.contains("static const cm_vt_Clock_dyn"));
    assert!(c.contains(".vt->m_time("));
}

#[test]
fn cancellation_keeps_no_buffers_across_a_thousand_schedules() {
    let src = r#"
trait Wait { fn block(borrow self, ready: Channel[Int], seed: Int): Int with Suspend; }
unique type Job { data: Bytes }
impl Wait for Job {
    fn block(borrow self, ready: Channel[Int], seed: Int): Int with Suspend {
        let gate: Channel[Int] = channel(1, Block);
        discard send(ready, bytes_len(self.data));
        var n = ((seed * 1664525 + 1013904223) & 2147483647) >> 28;
        while n > 0 { yield(); n = n - 1; }
        recv(gate) + bytes_len(self.data)
    }
}
fn start(seed: Int, ready: Channel[Int]) with Suspend {
    let x: unique dyn Wait = Job { data: bytes_new(seed) };
    print(x.block(ready, seed));
}
pub fn main() with Spawn, Suspend {
    var seed = 1;
    while seed <= 1000 {
        let ready: Channel[Int] = channel(1, Block);
        let h = spawn start(seed, ready.clone());
        if recv(ready) != seed { print(-seed); return {}; }
        var n = (seed * 13) & 7;
        while n > 0 { yield(); n = n - 1; }
        cancel(h);
        yield();
        seed = seed + 1;
    }
    print(seed - 1);
}
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("cancel", src, args).unwrap().trim(), "1000");
    }
    let unit = src.replace("pub fn main()", "fn schedules()") + "\ntest \"cancel during dispatch\" { schedules(); }\n";
    let output = run(
        "cancel_unit",
        &unit,
        &[
            "test",
            "--engine",
            "c",
            "--sanitize",
            "--leaks",
            "--json",
            "--timeout-ms",
            "60000",
        ],
    )
    .unwrap();
    eprintln!("{output}");
    assert!(
        output.lines().any(|line| line.contains(r#""name":"cancel during dispatch""#)
            && line.contains(r#""verdict":"pass""#)
            && line.contains(r#""live":0,"#)),
        "{output}"
    );
}

#[test]
fn unused_borrowing_helper_needs_no_live_coercion() {
    let src = r#"
trait A { fn count(borrow self): Int; }
struct X { x: Int }
impl A for X { fn count(borrow self): Int { self.x } }
fn read(a: borrow dyn A): Int { a.count() }
fn main() { print(1); }
"#;
    for args in [&[][..], &["--run-mir"], &["--run-c"], &["--run-c", "--from-mir"]] {
        assert_eq!(run("unused_port", src, args).unwrap().trim(), "1");
    }
}
