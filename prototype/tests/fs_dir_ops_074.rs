//! Lane 074 (DECISIONS 117.74): the directory and path builtins (`dir_create`, `dir_sync`, `dir_list`, `file_unlink`,
//! `file_mtime`, `path_from_bytes`). Check C5: a function without the matching effect that calls one is E0301 in the
//! interpreter's checker and on the C path, and the pure `path_from_bytes` needs no effect. The run-time checks
//! (C1 to C4) are the differential programs `tests/programs/fsd74_*.cm`, run in both engines by `diff_c.rs`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/fs_dir_ops_074"), "run")
}

/// (name, a function body that uses the builtin; every one of them needs exactly the Disk effect).
const DISK_BUILTINS: [(&str, &str); 5] = [
    ("dir_create", "match dir_create(\"d\") { Ok(_) => 1, Err(_) => 0 }"),
    ("dir_sync", "match dir_sync(\"d\") { Ok(_) => 1, Err(_) => 0 }"),
    ("dir_list", "match dir_list(\"d\") { Ok(b) => bytes_len(b), Err(_) => 0 }"),
    ("file_unlink", "match file_unlink(\"f\") { Ok(_) => 1, Err(_) => 0 }"),
    ("file_mtime", "match file_mtime(\"f\") { Ok(t) => t, Err(_) => 0 }"),
];

/// What the interpreter's checker and the C path say about the program: (interpreter stdout+stderr, emit-c stderr, emit-c ok).
fn check_both(text: &str) -> (String, String, bool) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let src = scratch().join(format!("neg_{}.cm", NEXT.fetch_add(1, Ordering::SeqCst)));
    fs::write(&src, text).expect("write");
    let i = Command::new(BIN).arg(&src).stdin(Stdio::null()).output().expect("run");
    let interp = format!("{}{}", String::from_utf8_lossy(&i.stdout), String::from_utf8_lossy(&i.stderr));
    let c = src.with_extension("c");
    let _ = fs::remove_file(&c);
    let e = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run");
    (interp, String::from_utf8_lossy(&e.stderr).to_string(), e.status.success() && c.exists())
}

#[test]
fn c5_a_function_without_disk_is_e0301_in_the_checker_and_on_the_c_path() {
    for (name, body) in DISK_BUILTINS {
        // The row is written out, as a function with no `with` clause has its effects inferred.
        let text = format!("fn f(): Int with Clock {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(interp.contains("E0301"), "{name} without Disk: interpreter said {interp}");
        assert!(emit.contains("E0301") && !built, "{name} without Disk: C path said {emit}");
        // With Disk the program is accepted by both.
        let text = format!("fn f(): Int with Disk {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(!interp.contains("error"), "{name}: interpreter said {interp}");
        assert!(built, "{name}: C path said {emit}");
    }
}

#[test]
fn c5_path_from_bytes_is_pure_and_idempotent_but_the_disk_calls_are_not() {
    // No effect row at all, and an `idempotent fn` body may call it (R-SND-8).
    let pure = "idempotent fn f(b: borrow Bytes): Int { match path_from_bytes(b) { Ok(s) => len(s), Err(_) => 0 } }\npub fn main() {}\n";
    let (interp, emit, built) = check_both(pure);
    assert!(!interp.contains("error"), "interpreter said {interp}");
    assert!(built, "C path said {emit}");
    // The five Disk calls carry no Idempotent marker (R-IO-9): an `idempotent fn` that calls one is rejected.
    for (name, body) in DISK_BUILTINS {
        let text = format!("idempotent fn f(): Int with Disk {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(interp.contains("error"), "{name} in an idempotent fn: interpreter said {interp}");
        assert!(!built, "{name} in an idempotent fn: C path said {emit}");
    }
}

/// Runs `src` with `args` in isolated fresh subdirectories under `BIN` (interpreter, `--run-mir`, and `--run-c`)
/// and asserts all three exit 0 with identical stdout.
fn run_all_engines_agree_with_args(tag: &str, src: &str, extra_args: &[&str]) {
    let base = scratch().join(tag);
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("mkdir base");
    let file = base.join("prog.cm");
    fs::write(&file, src).expect("write");
    let mut outputs = Vec::new();
    for (mode, args) in [("interp", vec![]), ("mir", vec!["--run-mir"]), ("c", vec!["--run-c"])] {
        let dir = base.join(mode);
        fs::create_dir_all(&dir).expect("mkdir");
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&dir);
        for a in &args {
            cmd.arg(a);
        }
        cmd.arg(&file);
        for a in extra_args {
            cmd.arg(a);
        }
        cmd.stdin(Stdio::null());
        let out = cmd.output().expect("run");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{tag} ({mode}) failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
        outputs.push((mode, stdout));
    }
    assert_eq!(outputs[0].1, outputs[1].1, "{tag}: interp vs --run-mir differed\ninterp:\n{}\nmir:\n{}", outputs[0].1, outputs[1].1);
    assert_eq!(outputs[0].1, outputs[2].1, "{tag}: interp vs --run-c differed\ninterp:\n{}\nc:\n{}", outputs[0].1, outputs[2].1);
}

/// Runs `src` in isolated fresh subdirectories under `BIN` (interpreter, `--run-mir`, and `--run-c`)
/// and asserts all three exit 0 with identical stdout (B-1391).
fn run_all_engines_agree(tag: &str, src: &str) {
    run_all_engines_agree_with_args(tag, src, &[]);
}

#[test]
fn b1391_working_dir_paths_agree_across_engines() {
    let prog = r#"
fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => "NotFound",
        IoError::Denied => "Denied",
        IoError::Closed => "Closed",
        IoError::Failed => "Failed",
        IoError::TimedOut => "TimedOut",
    }
}
fn unit(r: Result[IoError, Unit]): Str {
    match r { Ok(_) => "ok", Err(e) => "err " + cause(e) }
}
fn made(r: Result[IoError, File]): Str with Disk {
    match r { Ok(f) => { discard f.close(); "ok" }, Err(e) => "err " + cause(e) }
}
fn stamp(r: Result[IoError, Int]): Str {
    match r { Ok(n) => if n > 0 { "ok" } else { "zero" }, Err(e) => "err " + cause(e) }
}
fn count(r: Result[IoError, Bytes]): Str {
    match r { Ok(b) => "ok " + int_str(bytes_len(b)), Err(e) => "err " + cause(e) }
}
fn any_list(r: Result[IoError, Bytes]): Str {
    match r { Ok(b) => if bytes_len(b) >= 0 { "ok" } else { "neg" }, Err(e) => "err " + cause(e) }
}
fn has_entry(list: borrow Bytes, want: Str): Bool {
    let wb = bytes_from_str(want);
    let wl = bytes_len(wb);
    let n = bytes_len(list);
    var i = 0;
    while i + 2 <= n {
        let len = widen(bytes_get(list, i)) * 256 + widen(bytes_get(list, i + 1));
        if i + 2 + len > n { return false; }
        if len == wl && bytes_eq(list, i + 2, wb, 0, wl) { return true; }
        i = i + 2 + len;
    }
    false
}
pub fn main() with Disk {
    // Empty path "", working dir ".", parent "..", and "a/.." before any dir_create(".", ".."):
    print("empty fc", made(file_create("")));
    print("empty fo", made(file_open("")));
    print("empty fa", made(file_open_append("")));
    print("empty fr", made(file_open_read("")));
    print("empty dc", unit(dir_create("")));
    print("empty ds", unit(dir_sync("")));
    print("empty dl", count(dir_list("")));
    print("empty fu", unit(file_unlink("")));
    print("empty mt", stamp(file_mtime("")));

    print("dot fc", made(file_create(".")));
    print("dot fo", made(file_open(".")));
    print("dot fa", made(file_open_append(".")));
    print("dot fr", made(file_open_read(".")));
    print("dot ds", unit(dir_sync(".")));
    print("dot fu", unit(file_unlink(".")));
    print("dot mt", stamp(file_mtime(".")));
    print("dot dc", unit(dir_create(".")));

    print("dotdot fc", made(file_create("..")));
    print("dotdot fr", made(file_open_read("..")));
    print("dotdot ds", unit(dir_sync("..")));
    print("dotdot dl", any_list(dir_list("..")));
    print("dotdot fu", unit(file_unlink("..")));
    print("dotdot mt", stamp(file_mtime("..")));
    print("dotdot dc", unit(dir_create("..")));

    // "missing/.." walks through missing -> creates missing on dir_create, NotFound on others (unlink Ok):
    print("miss_dd fc", made(file_create("miss/..")));
    print("miss_dd fr", made(file_open_read("miss/..")));
    print("miss_dd ds", unit(dir_sync("miss/..")));
    print("miss_dd dl", count(dir_list("miss/..")));
    print("miss_dd fu", unit(file_unlink("miss/..")));
    print("miss_dd dc", unit(dir_create("miss/..")));
    print("miss ds", unit(dir_sync("miss")));

    // Existing dir "a" and file "f": "a/.." resolves to ".", "f/.." is NotFound (ENOTDIR):
    discard dir_create("a");
    discard made(file_create("f"));
    print("a_dd fc", made(file_create("a/..")));
    print("a_dd fr", made(file_open_read("a/..")));
    print("a_dd ds", unit(dir_sync("a/..")));
    print("a_dd fu", unit(file_unlink("a/..")));
    print("a_dd mt", stamp(file_mtime("a/..")));
    print("a_dd dc", unit(dir_create("a/..")));
    print("f_dd fc", made(file_create("f/..")));
    print("f_dd ds", unit(dir_sync("f/..")));
    print("f_dd fu", unit(file_unlink("f/..")));
    print("f_dd dc", unit(dir_create("f/..")));

    // dir_list(".") and dir_list("a/..") must contain "a", "f", "miss" and match each other bytewise across all three engines:
    let dl_dot = dir_list(".");
    let dl_add = dir_list("a/..");
    match dl_dot {
        Ok(b1) => match dl_add {
            Ok(b2) => {
                print("dl_has_a", has_entry(b1, "a"));
                print("dl_has_f", has_entry(b1, "f"));
                print("dl_has_miss", has_entry(b1, "miss"));
                print("dl_eq", bytes_len(b1) == bytes_len(b2) && bytes_eq(b1, 0, b2, 0, bytes_len(b1)));
            }
            Err(_) => print("dl_eq", false),
        },
        Err(_) => print("dl_eq", false),
    }
}
"#;
    run_all_engines_agree("b1391_wd", prog);
}

#[test]
fn b1391_file_open_read_of_directory_agrees_across_engines() {
    let prog = r#"
fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => "NotFound",
        IoError::Denied => "Denied",
        IoError::Closed => "Closed",
        IoError::Failed => "Failed",
        IoError::TimedOut => "TimedOut",
    }
}
fn probe_open(tag: Str, p: Str) with Disk {
    match file_open_read(p) {
        Err(e) => print(tag, "err", cause(e)),
        Ok(h) => {
            var buf = bytes_new(8);
            let r = match file_read_at(h, 0, buf, 0, 8) {
                Ok(n) => "ok " + int_str(n),
                Err(e) => "err " + cause(e),
            };
            let sz = match file_size(h) { Ok(n) => n >= 0, Err(_) => false };
            let sy = match file_sync(h) { Ok(_) => "ok", Err(e) => "err " + cause(e) };
            let ap = match file_append(h, bytes_from_str("x"), 0, 1) { Ok(_) => "ok", Err(e) => "err " + cause(e) };
            let tr = match file_truncate(h, 0) { Ok(_) => "ok", Err(e) => "err " + cause(e) };
            discard h.close();
            print(tag, "ok", "read", r, "sz", sz, "sync", sy, "app", ap, "tr", tr);
        }
    }
}
pub fn main() with Disk {
    // s1 and q6/t/ shapes from lane 370c:
    discard dir_create("s1/t");
    discard dir_create("q6/t/");
    match file_create("s1/t/f") { Ok(w) => { discard w.close(); } Err(_) => {} }
    probe_open("s1_t", "s1/t");
    probe_open("s1_t_slash", "s1/t/");
    probe_open("q6_t_slash", "q6/t/");
    probe_open("dot", ".");
    probe_open("a_dotdot", "s1/..");
    probe_open("dotdot", "..");
    probe_open("file_slash", "s1/t/f/");
    probe_open("miss_slash", "q6/miss/");
}
"#;
    run_all_engines_agree("b1391_dir_open", prog);
}

#[test]
fn b1390_absolute_path_below_missing_dir_agrees_across_engines() {
    let abs_root = scratch().join("b1390_abs_root");
    let _ = fs::remove_dir_all(&abs_root);
    fs::create_dir_all(&abs_root).expect("mkdir abs_root");
    let abs_root_str = abs_root.to_str().expect("utf8 scratch path");
    let prog = r#"
fn cause(e: IoError): Str {
    match e {
        IoError::NotFound => "NotFound",
        IoError::Denied => "Denied",
        IoError::Closed => "Closed",
        IoError::Failed => "Failed",
        IoError::TimedOut => "TimedOut",
    }
}
fn unit(r: Result[IoError, Unit]): Str {
    match r { Ok(_) => "ok", Err(e) => "err " + cause(e) }
}
fn made(r: Result[IoError, File]): Str with Disk {
    match r { Ok(f) => { discard f.close(); "ok" }, Err(e) => "err " + cause(e) }
}
fn stamp(r: Result[IoError, Int]): Str {
    match r { Ok(n) => if n > 0 { "ok" } else { "zero" }, Err(e) => "err " + cause(e) }
}
fn count(r: Result[IoError, Bytes]): Str {
    match r { Ok(b) => "ok " + int_str(bytes_len(b)), Err(e) => "err " + cause(e) }
}
pub fn main() with Disk {
    let root = arg(0);
    // Top-level missing parent under "/":
    print("top fc", made(file_create("/caiman_missing_b1390/sub/f")));
    print("top fo", made(file_open("/caiman_missing_b1390/sub/f")));
    print("top fa", made(file_open_append("/caiman_missing_b1390/sub/f")));
    print("top fr", made(file_open_read("/caiman_missing_b1390/sub/f")));
    print("top ds", unit(dir_sync("/caiman_missing_b1390/sub")));
    print("top dl", count(dir_list("/caiman_missing_b1390/sub")));
    print("top fu", unit(file_unlink("/caiman_missing_b1390/sub")));
    print("top mt", stamp(file_mtime("/caiman_missing_b1390/sub")));

    // Missing parent under an existing host directory (arg(0)):
    print("sub fc", made(file_create(root + "/missing/f")));
    print("sub fo", made(file_open(root + "/missing/f")));
    print("sub fa", made(file_open_append(root + "/missing/f")));
    print("sub fr", made(file_open_read(root + "/missing/f")));
    print("sub deep fc", made(file_create(root + "/missing/sub/f")));
    print("sub dotdot fc", made(file_create(root + "/missing/../f")));
    print("sub fu", unit(file_unlink(root + "/missing/f")));

    // Direct child of existing host directory works, and creating virtual/real subdir unlocks files under it:
    print("direct fc", made(file_create(root + "/direct.txt")));
    print("direct fr", made(file_open_read(root + "/direct.txt")));
    print("direct below file", made(file_create(root + "/direct.txt/child")));
    print("mk made", unit(dir_create(root + "/made/sub")));
    print("made fc", made(file_create(root + "/made/sub/f")));
    print("made fr", made(file_open_read(root + "/made/sub/f")));
    print("dir fc", made(file_create(root + "/made/sub")));
}
"#;
    run_all_engines_agree_with_args("b1390_abs", prog, &[abs_root_str]);
    let _ = fs::remove_dir_all(&abs_root);
}
