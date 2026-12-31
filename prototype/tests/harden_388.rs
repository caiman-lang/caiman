//! Lane 388 (B-708): `--run-c` builds with PIE, a stack protector, fortify and bind-now when the host cc accepts them.
//!
//! The cc command line is read through a fake `cc` (a shell script placed first on PATH for the child only): it appends its
//! arguments to a log file and runs the real gcc, or exits 1 when told to reject one flag. The flags are defined once, in
//! tools/hardening_cflags.txt; `CAIMAN_CFLAGS` (a sanitizer run) and `CAIMAN_HARDEN=0` turn them off.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
#[cfg(target_os = "macos")]
const HARDENING: [&str; 3] = ["-fPIE", "-fstack-protector-strong", "-D_FORTIFY_SOURCE=2"];
#[cfg(not(target_os = "macos"))]
const HARDENING: [&str; 5] = ["-fPIE", "-pie", "-fstack-protector-strong", "-D_FORTIFY_SOURCE=2", "-Wl,-z,relro,-z,now"];
const PROGRAM: &str = "fn main() {\n    print(\"hardened line\");\n}\n";

mod common;

fn root() -> PathBuf {
    common::private_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("harden_388"), "run")
}

/// One case: a fresh folder with the program, a fake `cc` and its log.
struct Case {
    dir: PathBuf,
    prog: PathBuf,
    log: PathBuf,
}

fn case(name: &str) -> Case {
    let dir = root().join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    let cc = dir.join("bin").join("cc");
    fs::write(
        &cc,
        "#!/bin/sh\n\
         echo \"$*\" >> \"$FAKE_CC_LOG\"\n\
         is_probe=0\n\
         for a in \"$@\"; do\n\
           case \"$a\" in *harden_probe*) is_probe=1 ;; esac\n\
         done\n\
         if [ -n \"$FAKE_CC_REJECT\" ]; then for a in \"$@\"; do [ \"$a\" = \"$FAKE_CC_REJECT\" ] && exit 1; done; fi\n\
         if [ \"$is_probe\" = 0 ] && [ -n \"$FAKE_CC_REJECT_NONPROBE\" ]; then\n\
           for a in \"$@\"; do\n\
             if [ \"$a\" = \"$FAKE_CC_REJECT_NONPROBE\" ]; then\n\
               echo \"ld: non-PIC relocation error\" >&2\n\
               exit 1\n\
             fi\n\
           done\n\
         fi\n\
         if [ \"$is_probe\" = 0 ] && [ -n \"$FAKE_CC_FAIL_NONPROBE\" ]; then\n\
           echo \"ld: undefined symbol in foreign object\" >&2\n\
           exit 1\n\
         fi\n\
         exec gcc \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).unwrap();
    let prog = dir.join("hello.cm");
    fs::write(&prog, PROGRAM).unwrap();
    Case { log: dir.join("cc.log"), dir, prog }
}

impl Case {
    /// `--run-c` of the program with the fake cc first on PATH; `env` entries are set (a `None` value removes the variable).
    fn run(&self, env: &[(&str, Option<&str>)]) -> Output {
        let path = format!("{}:{}", self.dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
        let mut c = Command::new(BIN);
        c.arg("--run-c").arg(&self.prog).env("PATH", path).env("FAKE_CC_LOG", &self.log).env("CAIMAN_SCRATCH", self.dir.join("work"));
        for v in [
            "CAIMAN_CFLAGS",
            "CAIMAN_HARDEN",
            "CAIMAN_TRACE",
            "CAIMAN_KEEP_C",
            "FAKE_CC_REJECT",
            "FAKE_CC_REJECT_NONPROBE",
            "FAKE_CC_FAIL_NONPROBE",
        ] {
            c.env_remove(v);
        }
        for (k, v) in env {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        c.output().expect("run caiman-proto --run-c")
    }

    /// The argument lines the fake cc logged, one per cc call; the last one is the real build.
    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(&self.log).unwrap_or_default().lines().map(|l| l.split_whitespace().map(|w| w.to_string()).collect()).collect()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn assert_prints_its_line(o: &Output, what: &str) {
    assert!(o.status.success(), "{}: {}", what, text(&o.stderr));
    assert!(text(&o.stdout).contains("hardened line"), "{}: stdout {:?}", what, text(&o.stdout));
}

fn pos(call: &[String], flag: &str) -> Option<usize> {
    call.iter().position(|a| a == flag)
}

#[test]
fn default_run_carries_the_hardening_flags_after_the_plain_ones() {
    let c = case("default");
    let o = c.run(&[]);
    assert_prints_its_line(&o, "default");
    assert_eq!(text(&o.stderr), "", "a successful default run writes nothing to stderr");
    let calls = c.calls();
    let build = calls.last().expect("cc was called");
    let o2 = pos(build, "-O2").expect("-O2 on the build line");
    for f in HARDENING {
        assert!(pos(build, f).map_or(false, |p| p > o2), "{} must follow -O2 on the build line: {:?}", f, build);
    }
}

#[test]
fn caiman_cflags_replaces_the_defaults_and_the_hardening() {
    let c = case("cflags");
    let o = c.run(&[("CAIMAN_CFLAGS", Some("-O2"))]);
    assert_prints_its_line(&o, "CAIMAN_CFLAGS");
    let calls = c.calls();
    assert_eq!(calls.len(), 1, "no probe when the caller sets the flags: {:?}", calls);
    for f in HARDENING {
        assert!(pos(&calls[0], f).is_none(), "{} must not be on the line: {:?}", f, calls[0]);
    }
}

#[test]
fn caiman_harden_zero_turns_the_hardening_off() {
    let c = case("harden0");
    let o = c.run(&[("CAIMAN_HARDEN", Some("0"))]);
    assert_prints_its_line(&o, "CAIMAN_HARDEN=0");
    let calls = c.calls();
    assert_eq!(calls.len(), 1, "no probe when hardening is off: {:?}", calls);
    for f in HARDENING {
        assert!(pos(&calls[0], f).is_none(), "{} must not be on the line: {:?}", f, calls[0]);
    }
    assert!(pos(&calls[0], "-O2").is_some());
}

#[test]
fn a_cc_that_rejects_a_flag_gets_the_plain_build_silently() {
    let c = case("reject");
    let o = c.run(&[("FAKE_CC_REJECT", Some("-fstack-protector-strong"))]);
    assert_prints_its_line(&o, "rejecting cc");
    assert_eq!(text(&o.stderr), "", "a rejected probe says nothing without CAIMAN_TRACE");
    let calls = c.calls();
    assert_eq!(calls.len(), 2, "one probe, one build: {:?}", calls);
    for f in HARDENING {
        assert!(pos(&calls[1], f).is_none(), "{} must not be on the final line: {:?}", f, calls[1]);
    }
    let c = case("reject_traced");
    let o = c.run(&[("FAKE_CC_REJECT", Some("-fstack-protector-strong")), ("CAIMAN_TRACE", Some("on"))]);
    assert_prints_its_line(&o, "rejecting cc, traced");
    assert!(text(&o.stderr).contains("note: cc rejects the hardening flags; building without them"), "stderr: {}", text(&o.stderr));
}

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().map_or(false, |o| o.status.success())
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "ELF readelf checks (GNU_RELRO, BIND_NOW) apply to Linux binaries only")]
fn the_default_binary_is_pie_with_relro_and_bind_now() {
    if !have("readelf") {
        eprintln!("skipped: readelf is not installed");
        return;
    }
    let c = case("elf");
    let o = c.run(&[("CAIMAN_KEEP_C", Some("1"))]);
    assert_prints_its_line(&o, "elf");
    let bin = c.dir.join("work").join("hello");
    let readelf = |flag: &str| text(&Command::new("readelf").arg(flag).arg(&bin).output().expect("run readelf").stdout);
    let header = readelf("-h");
    assert!(header.contains("Type:") && header.contains("DYN"), "not a PIE: {}", header);
    assert!(readelf("-l").contains("GNU_RELRO"), "no GNU_RELRO");
    let dynamic = readelf("-d");
    assert!(dynamic.contains("BIND_NOW") || dynamic.lines().any(|l| l.contains("FLAGS") && l.contains("NOW")), "no bind-now: {}", dynamic);
}

#[test]
fn b1544_caiman_harden_synonyms_and_invalid_values() {
    for (idx, val) in ["0", "off", "OFF", "false", "no", "  false  "].iter().enumerate() {
        let c = case(&format!("harden_off_{idx}"));
        let o = c.run(&[("CAIMAN_HARDEN", Some(val))]);
        assert_prints_its_line(&o, val);
        assert_eq!(text(&o.stderr), "", "CAIMAN_HARDEN={val:?} should be silent");
        let calls = c.calls();
        assert_eq!(calls.len(), 1, "no probe when CAIMAN_HARDEN={val:?}: {:?}", calls);
        for f in HARDENING {
            assert!(pos(&calls[0], f).is_none(), "{f} must not be on the line for CAIMAN_HARDEN={val:?}: {:?}", calls[0]);
        }
    }

    for (idx, val) in ["1", "on", "true", "yes"].iter().enumerate() {
        let c = case(&format!("harden_on_{idx}"));
        let o = c.run(&[("CAIMAN_HARDEN", Some(val))]);
        assert_prints_its_line(&o, val);
        assert_eq!(text(&o.stderr), "", "CAIMAN_HARDEN={val:?} should be silent");
        let calls = c.calls();
        let build = calls.last().expect("cc was called");
        let o2 = pos(build, "-O2").expect("-O2 on the build line");
        for f in HARDENING {
            assert!(pos(build, f).map_or(false, |p| p > o2), "{f} must follow -O2 for CAIMAN_HARDEN={val:?}: {:?}", build);
        }
    }

    for (idx, bad) in ["", "   ", "maybe"].iter().enumerate() {
        let c = case(&format!("harden_bad_{idx}"));
        let o = c.run(&[("CAIMAN_HARDEN", Some(bad))]);
        assert_eq!(o.status.code(), Some(2), "CAIMAN_HARDEN={bad:?} must exit 2; stderr={}", text(&o.stderr));
        let err = text(&o.stderr);
        assert!(err.contains("error:") && err.contains("CAIMAN_HARDEN"), "unexpected stderr for {bad:?}: {err}");
        assert!(c.calls().is_empty(), "cc must not run when CAIMAN_HARDEN={bad:?} is invalid");
    }
}

#[test]
fn b1543_hardened_link_failure_after_probe_retries_without_hardening() {
    let c = case("retry_quiet");
    let o = c.run(&[("FAKE_CC_REJECT_NONPROBE", Some("-fPIE"))]);
    assert_prints_its_line(&o, "retry after hardened link failure");
    assert_eq!(text(&o.stderr), "", "retry must not leak the failed hardened attempt's stderr");
    let calls = c.calls();
    assert_eq!(calls.len(), 3, "probe + failed hardened link + plain retry: {:?}", calls);
    for f in HARDENING {
        assert!(pos(&calls[2], f).is_none(), "{f} must not be on the retry line: {:?}", calls[2]);
    }

    let c2 = case("retry_traced");
    let o2 = c2.run(&[("FAKE_CC_REJECT_NONPROBE", Some("-fPIE")), ("CAIMAN_TRACE", Some("on"))]);
    assert_prints_its_line(&o2, "retry traced");
    let err2 = text(&o2.stderr);
    assert!(err2.contains("note: cc rejects the hardening flags; building without them"), "stderr: {err2}");
    assert!(!err2.contains("non-PIC relocation error"), "failed hardened stderr leaked: {err2}");
    assert_eq!(c2.calls().len(), 3);
}

#[test]
fn b1543_genuine_link_error_fails_both_attempts_and_exits_nonzero() {
    let c = case("genuine_fail");
    let o = c.run(&[("FAKE_CC_FAIL_NONPROBE", Some("1"))]);
    assert!(!o.status.success(), "genuine link failure must exit non-zero");
    assert_eq!(o.status.code(), Some(1));
    let err = text(&o.stderr);
    assert!(err.contains("error: cc failed on"), "missing cc failed diagnostic: {err}");
    assert!(err.contains("ld: undefined symbol in foreign object"), "missing retry stderr: {err}");
    assert_eq!(c.calls().len(), 3, "probe + failed hardened + failed retry: {:?}", c.calls());
}
