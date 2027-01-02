//! Packaging smoke tests: the relocatable SDK layout, the offline bootstrap installer, the native
//! Linux and macOS package builders, and the release workflow plus installer templates.
//!
//! What is covered:
//! - the canonical staged prefix (`bin/caiman` + `share/caiman/{std,runtime,editors/vscode,
//!   LICENSE,NOTICE,README.md}`) driven from outside the repository with a cleared environment;
//! - `install.sh` offline round trip, and its refusal to extract or install anything on a tampered
//!   digest;
//! - the `.deb` staging tree (plus a real `.deb` when a packer exists, built twice to prove
//!   reproducibility);
//! - a real `.rpm` built by rpmbuild, listed with rpm, extracted with rpm2cpio + cpio and run;
//! - the macOS `.pkg` staging tree and its postinstall script;
//! - `tools/workflows_check.py`, the WiX source and the Homebrew/WinGet templates.
//!
//! Optional tools (dpkg-deb, ar, rpmbuild, rpm, rpm2cpio, cpio, pkgbuild, productbuild, python3,
//! tar, sha256sum/shasum) print `SKIP <why>` and return: a missing optional tool is never a failure
//! of this suite.

mod common;

use common::{output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const CAIMAN_BIN: &str = env!("CARGO_BIN_EXE_caiman");
const TEST_TAG: &str = "v0.0.0-test";
const TEST_VERSION: &str = "0.0.0-test";
const TEST_TARGET: &str = "x86_64-linux-gnu";
const TEST_EPOCH: &str = "1700000000";

static COUNTER: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "caiman_packaging_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {}: {}", dst.display(), e));
    for entry in fs::read_dir(src).unwrap_or_else(|e| panic!("readdir {}: {}", src.display(), e)) {
        let entry = entry.expect("dir entry");
        let ft = entry.file_type().expect("file type");
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ft.is_file() {
            fs::copy(entry.path(), &target).unwrap_or_else(|e| panic!("copy {}: {}", target.display(), e));
        }
    }
}

fn copy_executable(src: &Path, dst: &Path) {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).expect("create bin parent");
    }
    fs::copy(src, dst).unwrap_or_else(|e| panic!("copy bin {}: {}", dst.display(), e));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(dst).expect("bin metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(dst, perms).expect("chmod +x");
    }
}

/// Stages the canonical SDK prefix `<tmp>/caiman-<tag>-<target>/{bin,share/caiman}` outside the repo.
fn stage_sdk(tag: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(tag);
    let prefix = tmp.path().join(format!("caiman-{}-{}", TEST_TAG, TEST_TARGET));
    let share = prefix.join("share").join("caiman");
    fs::create_dir_all(share.join("editors")).expect("create editors dir");
    copy_executable(Path::new(CAIMAN_BIN), &prefix.join("bin").join("caiman"));
    copy_dir_recursive(&repo_root().join("std"), &share.join("std"));
    copy_dir_recursive(&repo_root().join("runtime"), &share.join("runtime"));
    copy_dir_recursive(
        &repo_root().join("docs").join("recipes"),
        &share.join("docs").join("recipes"),
    );
    copy_dir_recursive(
        &repo_root().join("editors").join("vscode"),
        &share.join("editors").join("vscode"),
    );
    for name in ["LICENSE", "NOTICE", "README.md"] {
        fs::copy(repo_root().join(name), share.join(name))
            .unwrap_or_else(|e| panic!("copy {name}: {e}"));
    }
    (tmp, prefix)
}

fn bounded(cmd: &mut Command, what: &str) -> Output {
    output_within(cmd, scaled(600), what).unwrap_or_else(|e| panic!("{e}"))
}

/// A cleared environment with only PATH, HOME and TMPDIR: no `CAIMAN_*` variable can leak in.
fn hermetic_env(cmd: &mut Command) {
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    cmd.env("TMPDIR", std::env::temp_dir());
}

fn run_hermetic(bin: &Path, args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(bin);
    hermetic_env(&mut cmd);
    cmd.args(args).current_dir(cwd);
    bounded(&mut cmd, &format!("{} {:?}", bin.display(), args))
}

fn run_script(script: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new("sh");
    hermetic_env(&mut cmd);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.arg(script).args(args);
    bounded(&mut cmd, &format!("sh {} {:?}", script.display(), args))
}

fn have(prog: &str) -> bool {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(format!("command -v {prog} >/dev/null 2>&1"));
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

fn skip(why: &str) {
    println!("SKIP {why}");
}

fn out_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn dump(out: &Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        out_text(out),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn sha256_of(path: &Path) -> Option<String> {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg("if command -v sha256sum >/dev/null 2>&1; then sha256sum \"$1\"; else shasum -a 256 \"$1\"; fi")
        .arg("sh")
        .arg(path);
    let out = output_within(&mut cmd, scaled(300), "sha256").ok()?;
    if !out.status.success() {
        return None;
    }
    out_text(&out).split_whitespace().next().map(|s| s.to_lowercase())
}

/// Replaces every `@@...@@` placeholder with `0.0.0-test`; panics on an unterminated or empty one.
fn render_placeholders(rel: &str, text: &str) -> String {
    let mut rendered = text.to_string();
    while let Some(start) = rendered.find("@@") {
        let after = start + 2;
        let end = rendered[after..]
            .find("@@")
            .unwrap_or_else(|| panic!("{rel} has an unterminated placeholder"));
        let token = rendered[start..after + end + 2].to_string();
        assert!(token.len() > 4, "{rel} has an empty placeholder");
        rendered = rendered.replace(&token, "0.0.0-test");
    }
    assert!(!rendered.contains("@@"), "{rel} still has a placeholder after rendering");
    rendered
}

/// True when `python3` can import PyYAML, so a rendered manifest can be parsed instead of pattern-matched.
fn python_has_pyyaml() -> bool {
    if !have("python3") {
        return false;
    }
    let mut cmd = Command::new("python3");
    cmd.arg("-c").arg("import yaml");
    bounded(&mut cmd, "python3 -c 'import yaml'").status.success()
}

/// The fallback when PyYAML is absent: a plain (unquoted) scalar may not contain `": "`, which is exactly what
/// makes `ShortDescription: Caiman language SDK: compiler front end, ...` a YAML parse error.
fn assert_no_plain_scalar_with_colon_space(rel: &str, text: &str) {
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let rest = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let Some(colon) = rest.find(':') else { continue };
        let key = &rest[..colon];
        if key.is_empty() || key.chars().any(char::is_whitespace) {
            continue;
        }
        let value = rest[colon + 1..].trim();
        if value.is_empty()
            || value.starts_with('"')
            || value.starts_with('\'')
            || value.starts_with('|')
            || value.starts_with('>')
        {
            continue;
        }
        assert!(
            !value.contains(": "),
            "{rel}:{}: the plain scalar `{value}` contains \": \" and does not parse as YAML; quote it",
            idx + 1
        );
    }
}

#[test]
fn staged_sdk_prefix_runs_version_new_and_check_outside_the_repo() {
    let (_tmp, prefix) = stage_sdk("sdk");
    let bin = prefix.join("bin").join("caiman");
    assert!(bin.is_file(), "missing {}", bin.display());
    let share = prefix.join("share").join("caiman");
    for rel in ["std", "runtime", "docs/recipes", "editors/vscode"] {
        assert!(share.join(rel).is_dir(), "missing directory share/caiman/{rel}");
    }
    for rel in ["LICENSE", "NOTICE", "README.md"] {
        assert!(share.join(rel).is_file(), "missing file share/caiman/{rel}");
    }
    assert!(
        share.join("editors/vscode/language-configuration.json").is_file(),
        "the editor assets are missing from share/caiman/editors/vscode"
    );

    let ws = TempDir::new("ws");
    let version = run_hermetic(&bin, &["--version"], ws.path());
    assert_eq!(version.status.code(), Some(0), "{}", dump(&version));
    assert!(out_text(&version).contains("caiman 0.1.0"), "{}", dump(&version));

    let new = run_hermetic(&bin, &["new", "demo"], ws.path());
    assert_eq!(new.status.code(), Some(0), "{}", dump(&new));
    let demo = ws.path().join("demo");
    assert!(demo.join("app").join("main.cm").is_file(), "{}", dump(&new));

    let check = run_hermetic(&bin, &["check", "--lint-deny", "app/main.cm"], &demo);
    assert_eq!(check.status.code(), Some(0), "{}", dump(&check));
}

#[test]
fn install_sh_offline_round_trip_and_tampered_digest_installs_nothing() {
    if !have("sh") {
        skip("no sh: install.sh not exercised");
        return;
    }
    let script = repo_root().join("tools").join("packaging").join("install").join("install.sh");
    let syntax = run_script(&script, &["--help"], &[]);
    assert!(syntax.status.success(), "{}", dump(&syntax));

    let mut sh_n = Command::new("sh");
    sh_n.arg("-n").arg(&script);
    let parsed = bounded(&mut sh_n, "sh -n install.sh");
    assert!(parsed.status.success(), "{}", dump(&parsed));

    if !have("tar") || (!have("sha256sum") && !have("shasum")) {
        skip("no tar or no sha256sum/shasum: the offline round trip needs both");
        return;
    }

    let (tmp, prefix) = stage_sdk("install");
    let name = prefix
        .file_name()
        .expect("prefix name")
        .to_string_lossy()
        .into_owned();
    let tarball = tmp.path().join(format!("{name}.tar.gz"));
    let mut tar = Command::new("tar");
    tar.arg("-C").arg(tmp.path()).arg("-czf").arg(&tarball).arg(&name);
    let tarred = bounded(&mut tar, "tar -czf");
    assert!(tarred.status.success(), "{}", dump(&tarred));

    let digest = sha256_of(&tarball).expect("a sha256 tool must produce a digest");
    let sums = tmp.path().join("SHA256SUMS");
    fs::write(&sums, format!("{digest}  {name}.tar.gz\n")).expect("write SHA256SUMS");

    let dest = tmp.path().join("dest");
    let installed = run_script(
        &script,
        &[
            "--tarball",
            tarball.to_str().expect("tarball path"),
            "--sha256sums",
            sums.to_str().expect("sums path"),
            "--install-dir",
            dest.to_str().expect("dest path"),
        ],
        &[],
    );
    assert!(installed.status.success(), "{}", dump(&installed));
    assert!(dest.join("bin").join("caiman").is_file(), "{}", dump(&installed));
    assert!(dest.join("share").join("caiman").join("std").is_dir(), "{}", dump(&installed));
    assert!(
        dest.join("share").join("caiman").join("editors").join("vscode").is_dir(),
        "the installed tree lost editors/vscode"
    );

    let ws = TempDir::new("installed_ws");
    let version = run_hermetic(&dest.join("bin").join("caiman"), &["--version"], ws.path());
    assert_eq!(version.status.code(), Some(0), "{}", dump(&version));
    assert!(out_text(&version).contains("caiman 0.1.0"), "{}", dump(&version));

    // One flipped hex digit must abort before anything is extracted or installed.
    let mut bad = digest.clone();
    let flipped = if bad.starts_with('0') { "1" } else { "0" };
    bad.replace_range(0..1, flipped);
    let bad_sums = tmp.path().join("SHA256SUMS.bad");
    fs::write(&bad_sums, format!("{bad}  {name}.tar.gz\n")).expect("write tampered SHA256SUMS");
    let dest2 = tmp.path().join("dest2");
    fs::create_dir_all(&dest2).expect("create dest2");

    let refused = run_script(
        &script,
        &[
            "--tarball",
            tarball.to_str().expect("tarball path"),
            "--sha256sums",
            bad_sums.to_str().expect("sums path"),
            "--install-dir",
            dest2.to_str().expect("dest path"),
        ],
        &[],
    );
    assert!(!refused.status.success(), "a tampered digest must fail: {}", dump(&refused));
    let entries = fs::read_dir(&dest2).expect("read dest2").count();
    assert_eq!(entries, 0, "a tampered digest must install nothing, found {entries} entries");
}

#[test]
fn deb_stage_only_layout_and_real_deb_when_a_packer_exists() {
    if !have("sh") {
        skip("no sh: build_deb_rpm.sh not exercised");
        return;
    }
    let script = repo_root()
        .join("tools")
        .join("packaging")
        .join("linux")
        .join("build_deb_rpm.sh");
    let (tmp, prefix) = stage_sdk("deb");
    let stage = tmp.path().join("stage");
    let staged = run_script(
        &script,
        &[
            "--root",
            prefix.to_str().expect("prefix path"),
            "--version",
            TEST_TAG,
            "--target-label",
            TEST_TARGET,
            "--stage-only",
            stage.to_str().expect("stage path"),
        ],
        &[],
    );
    assert!(staged.status.success(), "{}", dump(&staged));

    let control = fs::read_to_string(stage.join("DEBIAN").join("control")).expect("DEBIAN/control");
    assert!(control.contains("Package: caiman"), "{control}");
    assert!(control.contains(&format!("Version: {TEST_VERSION}")), "{control}");
    assert!(control.contains("Architecture: amd64"), "{control}");
    assert!(
        control.contains("Recommends: gcc | clang, libc6-dev, libssl-dev, zlib1g-dev, libsqlite3-dev"),
        "{control}"
    );

    let lib = stage.join("usr").join("lib").join("caiman");
    assert!(lib.join("bin").join("caiman").is_file(), "missing usr/lib/caiman/bin/caiman");
    assert!(lib.join("share").join("caiman").join("std").is_dir(), "missing std under usr/lib/caiman");
    assert!(
        lib.join("share").join("caiman").join("editors").join("vscode").is_dir(),
        "missing editors/vscode under usr/lib/caiman"
    );
    let link = stage.join("usr").join("bin").join("caiman");
    let meta = fs::symlink_metadata(&link).expect("usr/bin/caiman");
    assert!(meta.file_type().is_symlink(), "usr/bin/caiman must be a symlink");
    assert_eq!(
        fs::read_link(&link).expect("read link"),
        Path::new("../lib/caiman/bin/caiman"),
        "the /usr/bin symlink must point at the SDK binary"
    );

    if !have("dpkg-deb") && !have("ar") {
        skip("neither dpkg-deb nor ar: no real .deb built");
        return;
    }
    let env = [("SOURCE_DATE_EPOCH", TEST_EPOCH)];
    let build = |out: &Path| -> Output {
        run_script(
            &script,
            &[
                "--root",
                prefix.to_str().expect("prefix path"),
                "--version",
                TEST_TAG,
                "--target-label",
                TEST_TARGET,
                "--out",
                out.to_str().expect("out path"),
                "--deb-only",
            ],
            &env,
        )
    };
    let out1 = tmp.path().join("out1");
    let built = build(&out1);
    assert!(built.status.success(), "{}", dump(&built));
    let deb = out1.join(format!("caiman_{TEST_VERSION}_amd64.deb"));
    assert!(deb.is_file(), "{}", dump(&built));

    let mut members = Command::new("ar");
    members.arg("t").arg(&deb);
    let listed = bounded(&mut members, "ar t");
    assert!(listed.status.success(), "{}", dump(&listed));
    let names = out_text(&listed);
    for member in ["debian-binary", "control.tar.gz", "data.tar.gz"] {
        assert!(names.contains(member), "the .deb is missing {member}: {names}");
    }

    let work = tmp.path().join("debwork");
    fs::create_dir_all(&work).expect("create debwork");
    let mut extract = Command::new("ar");
    extract.arg("x").arg(&deb).current_dir(&work);
    let extracted = bounded(&mut extract, "ar x");
    assert!(extracted.status.success(), "{}", dump(&extracted));
    let mut list = Command::new("tar");
    list.arg("-tzf").arg(work.join("data.tar.gz"));
    let data = bounded(&mut list, "tar -tzf data.tar.gz");
    assert!(data.status.success(), "{}", dump(&data));
    let data_names = out_text(&data);
    for member in ["./usr/bin/caiman", "./usr/lib/caiman/bin/caiman", "./usr/lib/caiman/share/caiman/std/"] {
        assert!(data_names.contains(member), "data.tar.gz is missing {member}");
    }

    let out2 = tmp.path().join("out2");
    let rebuilt = build(&out2);
    assert!(rebuilt.status.success(), "{}", dump(&rebuilt));
    let deb2 = out2.join(format!("caiman_{TEST_VERSION}_amd64.deb"));
    let first = fs::read(&deb).expect("read first .deb");
    let second = fs::read(&deb2).expect("read second .deb");
    assert!(
        first == second,
        "two builds with the same SOURCE_DATE_EPOCH must produce the same .deb ({} vs {} bytes)",
        first.len(),
        second.len()
    );
}

#[test]
fn rpm_builds_lists_extracts_and_runs() {
    if !have("sh") {
        skip("no sh: build_deb_rpm.sh not exercised");
        return;
    }
    if !have("rpmbuild") {
        skip("no rpmbuild: no real .rpm built");
        return;
    }
    let script = repo_root()
        .join("tools")
        .join("packaging")
        .join("linux")
        .join("build_deb_rpm.sh");
    let (tmp, prefix) = stage_sdk("rpm");
    let env = [("SOURCE_DATE_EPOCH", TEST_EPOCH)];
    let build = |out: &Path| -> Output {
        run_script(
            &script,
            &[
                "--root",
                prefix.to_str().expect("prefix path"),
                "--version",
                TEST_TAG,
                "--target-label",
                TEST_TARGET,
                "--out",
                out.to_str().expect("out path"),
                "--rpm-only",
            ],
            &env,
        )
    };
    let out1 = tmp.path().join("out1");
    let built = build(&out1);
    assert!(built.status.success(), "{}", dump(&built));
    let out2 = tmp.path().join("out2");
    let rebuilt = build(&out2);
    assert!(rebuilt.status.success(), "{}", dump(&rebuilt));

    let find_rpm = |dir: &Path| -> PathBuf {
        fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.extension().map(|e| e == "rpm").unwrap_or(false))
            .unwrap_or_else(|| panic!("rpmbuild produced no .rpm under {}", dir.display()))
    };
    let rpm = find_rpm(&out1);
    let rpm2 = find_rpm(&out2);

    // The .rpm must be reproducible from SOURCE_DATE_EPOCH, exactly like the .deb: no wall-clock BuildTime tag and
    // no wall-clock mtime on the entries %install creates (the /usr/bin/caiman symlink and /usr/lib/caiman).
    let first = sha256_of(&rpm).expect("a sha256 tool must digest the first .rpm");
    let second = sha256_of(&rpm2).expect("a sha256 tool must digest the second .rpm");
    assert_eq!(
        first,
        second,
        "two --rpm-only builds with SOURCE_DATE_EPOCH={TEST_EPOCH} must produce the same .rpm"
    );
    assert!(
        fs::read(&rpm).expect("read first .rpm") == fs::read(&rpm2).expect("read second .rpm"),
        "the two .rpm files differ even though their digests match"
    );

    if have("rpm") {
        let db = tmp.path().join("rpmdb");
        fs::create_dir_all(&db).expect("create rpmdb");
        let mut init = Command::new("rpm");
        init.arg("--dbpath").arg(&db).arg("--initdb");
        let _ = bounded(&mut init, "rpm --initdb");

        let mut list = Command::new("rpm");
        list.arg("--dbpath").arg(&db).arg("-qpl").arg(&rpm);
        let listed = bounded(&mut list, "rpm -qpl");
        assert!(listed.status.success(), "{}", dump(&listed));
        let names = out_text(&listed);
        for member in [
            "/usr/bin/caiman",
            "/usr/lib/caiman/bin/caiman",
            "/usr/lib/caiman/share/caiman/std/caiman.toml",
        ] {
            assert!(names.contains(member), "the .rpm is missing {member}");
        }

        let mut requires = Command::new("rpm");
        requires.arg("--dbpath").arg(&db).arg("-qp").arg("--requires").arg(&rpm);
        let req = bounded(&mut requires, "rpm -qp --requires");
        assert!(req.status.success(), "{}", dump(&req));
        assert!(
            out_text(&req).contains("(gcc or clang)"),
            "the .rpm must declare the boolean compiler dependency: {}",
            out_text(&req)
        );
    } else {
        skip("no rpm: the package listing and the dependencies were not checked");
    }

    if !have("rpm2cpio") || !have("cpio") {
        skip("no rpm2cpio/cpio: the extracted tree was not run");
        return;
    }
    let unpacked = tmp.path().join("unpacked");
    fs::create_dir_all(&unpacked).expect("create unpacked");
    let mut unpack = Command::new("sh");
    unpack
        .arg("-c")
        .arg("rpm2cpio \"$1\" | cpio -idmu --quiet")
        .arg("sh")
        .arg(&rpm)
        .current_dir(&unpacked);
    let extracted = bounded(&mut unpack, "rpm2cpio | cpio -idmu");
    assert!(extracted.status.success(), "{}", dump(&extracted));

    let bin = unpacked.join("usr").join("lib").join("caiman").join("bin").join("caiman");
    assert!(bin.is_file(), "the extracted .rpm has no usr/lib/caiman/bin/caiman");
    let version = run_hermetic(&bin, &["--version"], &unpacked);
    assert_eq!(version.status.code(), Some(0), "{}", dump(&version));
    assert!(out_text(&version).contains("caiman 0.1.0"), "{}", dump(&version));

    let link = unpacked.join("usr").join("bin").join("caiman");
    let new = run_hermetic(&link, &["new", "demo"], &unpacked);
    assert_eq!(new.status.code(), Some(0), "{}", dump(&new));
    let check = run_hermetic(&link, &["check", "--lint-deny", "app/main.cm"], &unpacked.join("demo"));
    assert_eq!(check.status.code(), Some(0), "{}", dump(&check));
}

#[test]
fn macos_pkg_stage_only_layout_and_postinstall_script() {
    if !have("sh") {
        skip("no sh: build_pkg.sh not exercised");
        return;
    }
    let script = repo_root()
        .join("tools")
        .join("packaging")
        .join("macos")
        .join("build_pkg.sh");
    let (tmp, prefix) = stage_sdk("pkg");
    let stage = tmp.path().join("stage");
    let staged = run_script(
        &script,
        &[
            "--root",
            prefix.to_str().expect("prefix path"),
            "--version",
            TEST_TAG,
            "--stage-only",
            stage.to_str().expect("stage path"),
        ],
        &[],
    );
    assert!(staged.status.success(), "{}", dump(&staged));

    let payload = stage.join("payload");
    assert!(payload.join("bin").join("caiman").is_file(), "missing payload/bin/caiman");
    for rel in ["std", "runtime", "editors/vscode"] {
        assert!(
            payload.join("share").join("caiman").join(rel).is_dir(),
            "missing payload/share/caiman/{rel}"
        );
    }

    let postinstall = stage.join("scripts").join("postinstall");
    assert!(postinstall.is_file(), "missing scripts/postinstall");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&postinstall).expect("postinstall metadata").permissions().mode();
        assert!(mode & 0o111 != 0, "scripts/postinstall must be executable");
    }
    let text = fs::read_to_string(&postinstall).expect("read postinstall");
    assert!(text.contains("/etc/paths.d/caiman"), "{text}");
    assert!(text.contains("/usr/local/lib/caiman/bin"), "{text}");
    assert!(text.contains("uninstall"), "{text}");

    let mut parse = Command::new("sh");
    parse.arg("-n").arg(&postinstall);
    let parsed = bounded(&mut parse, "sh -n postinstall");
    assert!(parsed.status.success(), "{}", dump(&parsed));

    if !(cfg!(target_os = "macos") && have("pkgbuild") && have("productbuild")) {
        skip("pkgbuild/productbuild unavailable (not macOS): no real .pkg built");
        return;
    }
    let out_dir = tmp.path().join("out");
    let built = run_script(
        &script,
        &[
            "--root",
            prefix.to_str().expect("prefix path"),
            "--version",
            TEST_TAG,
            "--out",
            out_dir.to_str().expect("out path"),
        ],
        &[],
    );
    assert!(built.status.success(), "{}", dump(&built));
    let pkg = out_dir.join(format!("caiman-{TEST_VERSION}-aarch64-macos.pkg"));
    assert!(pkg.is_file(), "{}", dump(&built));
}

#[test]
fn release_workflow_and_installer_templates_are_wellformed() {
    let root = repo_root();

    for rel in [
        "tools/packaging/install/install.sh",
        "tools/packaging/linux/build_deb_rpm.sh",
        "tools/packaging/macos/build_pkg.sh",
    ] {
        if !have("sh") {
            skip("no sh: shell syntax not checked");
            break;
        }
        let mut parse = Command::new("sh");
        parse.arg("-n").arg(root.join(rel));
        let parsed = bounded(&mut parse, "sh -n");
        assert!(parsed.status.success(), "sh -n {rel}: {}", dump(&parsed));
    }

    let install_sh = fs::read_to_string(root.join("tools/packaging/install/install.sh")).expect("read install.sh");
    let install_ps1 = fs::read_to_string(root.join("tools/packaging/install/install.ps1")).expect("read install.ps1");
    assert!(!install_sh.contains("http://"), "install.sh must download over HTTPS only");
    assert!(!install_ps1.contains("http://"), "install.ps1 must download over HTTPS only");
    assert!(install_ps1.contains("Get-FileHash"), "install.ps1 must verify with Get-FileHash");
    assert!(install_ps1.contains("Expand-Archive"), "install.ps1 must extract with Expand-Archive");

    let wxs_path = root.join("tools/packaging/windows/caiman.wxs");
    let wxs = fs::read_to_string(&wxs_path).expect("read caiman.wxs");
    assert!(wxs.contains("cb2c31c0-0136-565c-a63a-af0201778357"), "the fixed UpgradeCode is missing");
    assert!(wxs.contains("uuid.uuid5"), "the UpgradeCode derivation must be documented");
    assert!(wxs.contains("MSIINSTALLPERUSER=1"), "the per-user install must be documented");
    assert!(wxs.contains("ProgramFiles6432Folder"), "the install root must be ProgramFiles6432Folder\\Caiman");
    assert!(wxs.contains("CAIMAN_STD_ROOT"), "the CAIMAN_STD_ROOT entry is missing");

    if have("python3") {
        let mut wf = Command::new("python3");
        wf.arg("tools/workflows_check.py").current_dir(&root);
        let checked = bounded(&mut wf, "workflows_check.py");
        assert!(checked.status.success(), "{}", dump(&checked));

        let mut parse = Command::new("python3");
        parse
            .arg("-c")
            .arg("import sys, xml.dom.minidom; xml.dom.minidom.parse(sys.argv[1])")
            .arg(&wxs_path);
        let parsed = bounded(&mut parse, "xml.dom.minidom.parse");
        assert!(parsed.status.success(), "caiman.wxs is not well-formed XML: {}", dump(&parsed));
    } else {
        skip("no python3: workflows_check.py and the caiman.wxs parse were not run");
    }

    for (rel, placeholders) in [
        (
            "tools/packaging/homebrew/caiman.rb",
            vec!["@@VERSION@@", "@@URL_aarch64-macos@@", "@@SHA256_aarch64-macos@@"],
        ),
        (
            "tools/packaging/winget/caiman.yaml",
            vec!["@@VERSION@@", "@@URL_x86_64-windows@@", "@@SHA256_x86_64-windows@@"],
        ),
    ] {
        let path = root.join(rel);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        for placeholder in &placeholders {
            assert!(text.contains(placeholder), "{rel} must contain {placeholder}");
        }
        render_placeholders(rel, &text);
    }

    // The rendered WinGet manifest must PARSE as YAML, not merely be placeholder-free: an unquoted scalar holding
    // ": " (ShortDescription) makes the whole manifest invalid for `winget validate`.
    let winget_rel = "tools/packaging/winget/caiman.yaml";
    let winget_text = fs::read_to_string(root.join(winget_rel)).expect("read the winget manifest");
    let rendered = render_placeholders(winget_rel, &winget_text);
    let winget_tmp = TempDir::new("winget");
    let rendered_path = winget_tmp.path().join("CaimanLang.Caiman.yaml");
    fs::write(&rendered_path, &rendered).expect("write the rendered manifest");
    if python_has_pyyaml() {
        println!("winget manifest: parsed with PyYAML (yaml.safe_load)");
        let mut parse = Command::new("python3");
        parse
            .arg("-c")
            .arg("import json, sys, yaml; json.dump(yaml.safe_load(open(sys.argv[1], encoding='utf-8')), sys.stdout)")
            .arg(&rendered_path);
        let parsed = bounded(&mut parse, "yaml.safe_load");
        assert!(
            parsed.status.success(),
            "the rendered winget manifest is not valid YAML: {}",
            dump(&parsed)
        );
        let doc = out_text(&parsed);
        for key in ["\"PackageIdentifier\"", "\"ShortDescription\"", "\"Installers\""] {
            assert!(doc.contains(key), "the parsed manifest has no {key}: {doc}");
        }
    } else {
        println!("winget manifest: no PyYAML on this host, structural check only");
        assert_no_plain_scalar_with_colon_space(winget_rel, &rendered);
    }
}

#[test]
fn windows_installer_surfaces_state_the_platform_tier() {
    // Spec section 1.2 and DECISIONS 118.64: every Windows installer surface states the platform tier standing,
    // which is Tier 2 (built and installed, not a validated runtime platform).
    let root = repo_root();
    for rel in [
        "tools/packaging/windows/caiman.wxs",
        "tools/packaging/install/install.ps1",
        "tools/packaging/winget/caiman.yaml",
        ".github/workflows/release.yml",
    ] {
        let text = fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(
            text.to_lowercase().contains("tier 2"),
            "{rel} must state the Windows platform tier (Tier 2)"
        );
    }
}
