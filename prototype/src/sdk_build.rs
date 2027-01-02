//! Native `caiman build` driver and `zig cc -target <triple>` cross-compilation hook (`ref`).
//!
//! Compiles verified MIR -> C11 (`#pragma STDC FP_CONTRACT OFF`) into `.caiman-cache/gen/`,
//! compiles transitive `[foreign.X]` `c_sources` into `.caiman-cache/obj/<sha256>.o` after
//! verifying `caiman.lock` SHA-256 supply-chain integrity (`E1502`), and links native executables
//! or freestanding `.a` + `.h` static libraries (`--lib`, `--c-lib`).

use crate::allocs::jstr;
use crate::{cgen, diag, front_end_loaded, lint_size, loader, mir_lower, mir_opt, mir_verify, pkg, rodata_lib, set_w1612_pkgs, sha256, split_cflags};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const FP_PRAGMA: &str = "#pragma STDC FP_CONTRACT OFF\n";

/// Target artifact kind for `caiman build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactMode {
    Executable,
    StaticLib,
    CSharedOrStaticLib,
}

impl ArtifactMode {
    fn as_meta_str(self) -> &'static str {
        match self {
            ArtifactMode::Executable => "executable",
            ArtifactMode::StaticLib => "static-lib",
            ArtifactMode::CSharedOrStaticLib => "c-lib",
        }
    }

    fn is_lib(self) -> bool {
        !matches!(self, ArtifactMode::Executable)
    }
}

/// Configuration for `build_native`.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub entry: PathBuf,
    pub out: PathBuf,
    pub release: bool,
    pub mode: ArtifactMode,
    pub target: Option<String>,
}

/// Resulting native build artifact metadata.
#[derive(Debug, Clone)]
pub struct BuildArtifact {
    pub output: PathBuf,
    pub header: Option<PathBuf>,
    pub metadata_path: Option<PathBuf>,
    pub cross_built: bool,
    pub target: Option<String>,
}

pub(crate) enum BuildFailure {
    Load(loader::LoadError, String),
    Diags(Vec<String>, String),
    Fatal(ExitCode, String),
}

impl BuildFailure {
    pub(crate) fn emit_and_code(self) -> ExitCode {
        match self {
            BuildFailure::Load(err, path) => crate::load_error_exit(err, &path),
            BuildFailure::Diags(diags, path) => {
                diag::emit(&diags, &path);
                ExitCode::from(1)
            }
            BuildFailure::Fatal(code, msg) => {
                eprintln!("{}", loader::fatal_line(&msg));
                code
            }
        }
    }

    fn into_message(self) -> String {
        match self {
            BuildFailure::Load(err, _) => err.message(),
            BuildFailure::Diags(diags, _) => diags
                .into_iter()
                .map(|d| loader::show_lines(&d))
                .collect::<Vec<_>>()
                .join("\n"),
            BuildFailure::Fatal(_, msg) => msg,
        }
    }
}

struct ToolchainCmd {
    cc_prog: PathBuf,
    cc_prefix: Vec<String>,
    ar_prog: PathBuf,
    ar_prefix: Vec<String>,
    ident: String,
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(md) = std::fs::metadata(path) else { return false };
    if !md.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (md.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin_name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let cand_exe = dir.join(format!("{}.exe", bin_name));
            if is_executable_file(&cand_exe) {
                return Some(cand_exe);
            }
        }
    }
    None
}

fn select_toolchain(target: Option<&str>) -> Result<ToolchainCmd, BuildFailure> {
    if let Some(triple) = target {
        let zig_bin = find_in_path("zig").ok_or_else(|| {
            BuildFailure::Fatal(
                ExitCode::from(2),
                format!(
                    "cross-compilation for target `{}` requires `zig cc -target {}`, but `zig` was not found on PATH; install Zig and ensure `zig` is on PATH",
                    triple, triple
                ),
            )
        })?;
        let ident = format!("zig-cc:{}:{}", zig_bin.display(), triple);
        return Ok(ToolchainCmd {
            cc_prog: zig_bin.clone(),
            cc_prefix: vec!["cc".to_string(), "-target".to_string(), triple.to_string()],
            ar_prog: zig_bin,
            ar_prefix: vec!["ar".to_string()],
            ident,
        });
    }

    let cc_raw = std::env::var("CC").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "cc".to_string());
    let mut cc_parts = split_cflags(&cc_raw).map_err(|e| BuildFailure::Fatal(ExitCode::from(2), e))?;
    if cc_parts.is_empty() {
        cc_parts.push("cc".to_string());
    }
    let cc_prog = PathBuf::from(cc_parts.remove(0));

    let ar_raw = std::env::var("AR").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "ar".to_string());
    let mut ar_parts = split_cflags(&ar_raw).map_err(|e| BuildFailure::Fatal(ExitCode::from(2), e))?;
    if ar_parts.is_empty() {
        ar_parts.push("ar".to_string());
    }
    let ar_prog = PathBuf::from(ar_parts.remove(0));

    let ident = format!("host-cc:{}:{:?}", cc_prog.display(), cc_parts);
    Ok(ToolchainCmd {
        cc_prog,
        cc_prefix: cc_parts,
        ar_prog,
        ar_prefix: ar_parts,
        ident,
    })
}

pub(crate) fn resolve_cache_dir(out_path: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("CAIMAN_CACHE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    for anc in out_path.ancestors() {
        if anc.file_name().and_then(|n| n.to_str()) == Some(".caiman-cache") {
            return anc.to_path_buf();
        }
    }
    let parent = match out_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    parent.join(".caiman-cache")
}

fn lower_verified_mir(prog: &crate::parser::Program, optimize: bool) -> Result<crate::mir::MirProgram, BuildFailure> {
    let inferred = crate::checker::check(prog).inferred;
    let (mut mir, stats) = mir_lower::lower(prog, &inferred);
    if !stats.unsupported.is_empty() {
        return Err(BuildFailure::Fatal(
            ExitCode::from(2),
            format!("mir: unsupported: {}", stats.unsupported.join(", ")),
        ));
    }
    let opt_env = match std::env::var("CAIMAN_MIR_OPT") {
        Err(std::env::VarError::NotPresent) => None,
        Ok(v) if v == "0" => Some(false),
        Ok(v) if v == "1" => Some(true),
        Ok(v) => {
            return Err(BuildFailure::Fatal(
                ExitCode::from(2),
                format!("CAIMAN_MIR_OPT must be 0 or 1, got `{}`", v),
            ))
        }
        Err(_) => {
            return Err(BuildFailure::Fatal(
                ExitCode::from(2),
                "CAIMAN_MIR_OPT must be 0 or 1".to_string(),
            ))
        }
    };
    let errs = mir_verify::verify(&mir);
    if !errs.is_empty() {
        return Err(BuildFailure::Fatal(
            ExitCode::from(3),
            format!("mir verify: {}", errs.join("\nmir verify: ")),
        ));
    }
    if opt_env.unwrap_or(optimize) {
        mir_opt::optimize(&mut mir);
        let errs2 = mir_verify::verify(&mir);
        if !errs2.is_empty() {
            return Err(BuildFailure::Fatal(
                ExitCode::from(3),
                format!("mir verify: {}", errs2.join("\nmir verify: ")),
            ));
        }
    }
    Ok(mir)
}

fn with_fp_pragma(c_text: String) -> String {
    if c_text.starts_with("#pragma STDC FP_CONTRACT OFF") {
        c_text
    } else {
        let mut out = String::with_capacity(FP_PRAGMA.len() + c_text.len());
        out.push_str(FP_PRAGMA);
        out.push_str(&c_text);
        out
    }
}

fn compute_obj_hash(
    c_src: &Path,
    src_bytes: &[u8],
    pkg_dir: Option<&Path>,
    tc: &ToolchainCmd,
    cflags: &[String],
    target: Option<&str>,
    mode: ArtifactMode,
) -> String {
    let mut payload = Vec::with_capacity(src_bytes.len() + 512);
    payload.extend_from_slice(b"caiman-obj-v1\0");
    payload.extend_from_slice(tc.ident.as_bytes());
    payload.push(0);
    payload.extend_from_slice(target.unwrap_or("host").as_bytes());
    payload.push(0);
    payload.extend_from_slice(mode.as_meta_str().as_bytes());
    payload.push(0);
    for f in cflags {
        payload.extend_from_slice(f.as_bytes());
        payload.push(0);
    }
    payload.extend_from_slice(c_src.to_string_lossy().as_bytes());
    payload.push(0);
    payload.extend_from_slice(src_bytes);
    if let Some(dir) = pkg_dir {
        if let Ok(lock_bytes) = std::fs::read(dir.join(pkg::LOCK_FILE)) {
            payload.push(0);
            payload.extend_from_slice(&lock_bytes);
        }
    }
    sha256::sha256_hex(&payload)
}

fn compile_c_to_obj(
    tc: &ToolchainCmd,
    cflags: &[String],
    include_dirs: &[PathBuf],
    c_src: &Path,
    obj_out: &Path,
) -> Result<(), BuildFailure> {
    if obj_out.is_file() {
        return Ok(());
    }
    if let Some(parent) = obj_out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            BuildFailure::Fatal(ExitCode::from(2), format!("cannot create {}: {}", parent.display(), e))
        })?;
    }
    let tmp_obj = obj_out.with_extension(format!("tmp.{}.o", std::process::id()));
    let mut cmd = Command::new(&tc.cc_prog);
    cmd.args(&tc.cc_prefix).args(cflags);
    for inc in include_dirs {
        cmd.arg(format!("-I{}", inc.display()));
    }
    cmd.arg("-c").arg(c_src).arg("-o").arg(&tmp_obj);
    let out = cmd.output().map_err(|e| {
        BuildFailure::Fatal(
            ExitCode::from(2),
            format!("cannot run `{}`: {}", tc.cc_prog.display(), e),
        )
    })?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp_obj);
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if stderr.is_empty() { String::new() } else { format!(": {}", stderr) };
        return Err(BuildFailure::Fatal(
            ExitCode::from(1),
            format!("cc failed compiling {}{}", c_src.display(), detail),
        ));
    }
    if tmp_obj.exists() {
        std::fs::rename(&tmp_obj, obj_out).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_obj);
            BuildFailure::Fatal(
                ExitCode::from(2),
                format!("cannot finalize object {}: {}", obj_out.display(), e),
            )
        })?;
    }
    Ok(())
}

pub(crate) fn build_native_detailed(opts: &BuildOptions) -> Result<BuildArtifact, BuildFailure> {
    let entry_str = opts.entry.to_string_lossy().into_owned();

    // Validate cross-compiler early so a missing `zig` fails fast with an actionable diagnostic.
    let tc = select_toolchain(opts.target.as_deref())?;

    // 1. Load world + syntactic package rules + lock checks (`E1501` / `E1502`).
    let loaded = loader::load_program(&entry_str).map_err(|e| BuildFailure::Load(e, entry_str.clone()))?;
    set_w1612_pkgs(&loaded);

    // Explicit `pkg::lock_check_dir` verification across all loaded packages declaring `[foreign.X]`.
    let mut checked_dirs = BTreeSet::new();
    for m in &loaded.world.manifests {
        if m.foreign.is_empty() {
            continue;
        }
        if let Some(dir) = loaded
            .world
            .files
            .iter()
            .find(|f| f.pkg == m.name)
            .and_then(|f| f.dir.as_deref())
        {
            if checked_dirs.insert(dir.to_string()) {
                if let Err(errs) = pkg::lock_check_dir(dir) {
                    return Err(BuildFailure::Load(
                        loader::LoadError::Fatal(errs.join("\n")),
                        entry_str,
                    ));
                }
            }
        }
    }

    // 2. Full front-end type, effect, ownership, region, and typed package check.
    let all_libs = pkg::foreign_libs(&loaded.world);
    let (prog, _notes) =
        front_end_loaded(loaded.prog, &loaded.typed).map_err(|d| BuildFailure::Diags(d, entry_str.clone()))?;
    diag::flush_warnings(&entry_str);

    // 3. Verified MIR -> C11 emission (`#pragma STDC FP_CONTRACT OFF`) into `.caiman-cache/gen/`.
    let stem = opts
        .entry
        .file_stem()
        .map_or_else(|| "main".to_string(), |s| s.to_string_lossy().into_owned());

    let (c_text, h_text, used_libs) = if opts.mode.is_lib() {
        let (prepared, plan) = rodata_lib::prepare_lib(&prog);
        let _ro_guard = rodata_lib::install_plan(plan);
        let lib_prog = prepared.as_ref().unwrap_or(&prog);
        let mir = lower_verified_mir(lib_prog, opts.release)?;
        let (raw_c, raw_h) = cgen::cgen_mir::emit_lib(lib_prog, &mir, &stem, &entry_str).map_err(|msg| {
            let code = if msg.starts_with("mir-emit:") { ExitCode::from(2) } else { ExitCode::from(1) };
            BuildFailure::Fatal(code, loader::show_lines(&msg))
        })?;
        let pruned = cgen::prune_unreached_lib(lib_prog);
        let used = pkg::used_foreign_libs(&all_libs, pruned.as_ref().unwrap_or(lib_prog));
        (with_fp_pragma(raw_c), Some(raw_h), used)
    } else {
        let mir = lower_verified_mir(&prog, opts.release)?;
        let raw_c = cgen::cgen_mir::emit(&prog, &mir).map_err(|msg| {
            let code = if msg.starts_with("mir-emit:") { ExitCode::from(2) } else { ExitCode::from(1) };
            BuildFailure::Fatal(code, loader::show_lines(&msg))
        })?;
        let pruned = cgen::prune_unreached(&prog);
        let used = pkg::used_foreign_libs(&all_libs, pruned.as_ref().unwrap_or(&prog));
        (with_fp_pragma(raw_c), None, used)
    };

    let cache_dir = resolve_cache_dir(&opts.out);
    let gen_dir = cache_dir.join("gen");
    let obj_dir = cache_dir.join("obj");
    std::fs::create_dir_all(&gen_dir).map_err(|e| {
        BuildFailure::Fatal(ExitCode::from(2), format!("cannot create {}: {}", gen_dir.display(), e))
    })?;
    std::fs::create_dir_all(&obj_dir).map_err(|e| {
        BuildFailure::Fatal(ExitCode::from(2), format!("cannot create {}: {}", obj_dir.display(), e))
    })?;

    let c_hash = &sha256::sha256_hex(c_text.as_bytes())[..16];
    let gen_c_path = gen_dir.join(format!("{}-{}.c", stem, c_hash));
    std::fs::write(&gen_c_path, &c_text).map_err(|e| {
        BuildFailure::Fatal(ExitCode::from(2), format!("cannot write {}: {}", gen_c_path.display(), e))
    })?;

    // 4. Construct C11 compilation flags and include paths.
    let mut cflags = vec![
        "-std=c11".to_string(),
        "-fvisibility=hidden".to_string(),
        "-ffp-contract=off".to_string(),
    ];
    if opts.release {
        cflags.push("-O2".to_string());
        cflags.push("-DNDEBUG".to_string());
    } else {
        cflags.push("-O0".to_string());
        cflags.push("-g".to_string());
    }
    let is_windows_target = opts
        .target
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().contains("windows"));
    if opts.mode.is_lib() && !is_windows_target {
        cflags.push("-fPIC".to_string());
    }
    if let Some(extra_raw) = std::env::var("CAIMAN_CFLAGS").ok().filter(|v| !v.trim().is_empty()) {
        let extra = split_cflags(&extra_raw).map_err(|e| BuildFailure::Fatal(ExitCode::from(2), e))?;
        cflags.extend(extra);
        crate::with_fp_pin_args(&mut cflags, "-ffp-contract=off");
    }

    let mut include_dirs = Vec::new();
    if let Ok(rt_root) = loader::resolve_runtime_root(None) {
        include_dirs.push(rt_root);
    }
    for f in &loaded.world.files {
        if let Some(dir) = &f.dir {
            let p = PathBuf::from(dir);
            if !include_dirs.contains(&p) {
                include_dirs.push(p);
            }
        }
    }

    // 5. Compile transitive `used_foreign_libs` `c_sources` to `.caiman-cache/obj/<sha256>.o`.
    let mut foreign_objs = Vec::new();
    let mut seen_c_sources = BTreeSet::new();
    for lib in &used_libs {
        for c_src_str in &lib.c_sources {
            if !seen_c_sources.insert(c_src_str.clone()) {
                continue;
            }
            let c_src_path = PathBuf::from(c_src_str);
            let src_bytes = std::fs::read(&c_src_path).map_err(|e| {
                BuildFailure::Fatal(
                    ExitCode::from(2),
                    format!("cannot read foreign C source {}: {}", c_src_path.display(), e),
                )
            })?;
            let pkg_dir = loaded
                .world
                .files
                .iter()
                .filter_map(|f| f.dir.as_deref())
                .map(Path::new)
                .find(|d| c_src_path.starts_with(d));
            let key = compute_obj_hash(
                &c_src_path,
                &src_bytes,
                pkg_dir,
                &tc,
                &cflags,
                opts.target.as_deref(),
                opts.mode,
            );
            let obj_path = obj_dir.join(format!("{}.o", key));
            compile_c_to_obj(&tc, &cflags, &include_dirs, &c_src_path, &obj_path)?;
            foreign_objs.push(obj_path);
        }
    }

    // Ensure output parent directory exists.
    if let Some(out_parent) = opts.out.parent() {
        if !out_parent.as_os_str().is_empty() {
            std::fs::create_dir_all(out_parent).map_err(|e| {
                BuildFailure::Fatal(
                    ExitCode::from(2),
                    format!("cannot create output directory {}: {}", out_parent.display(), e),
                )
            })?;
        }
    }

    // 6. Archive static library (`--lib` / `--c-lib`) or link native executable.
    let header_path = if let Some(h_body) = h_text {
        let gen_obj_key = compute_obj_hash(
            &gen_c_path,
            c_text.as_bytes(),
            None,
            &tc,
            &cflags,
            opts.target.as_deref(),
            opts.mode,
        );
        let gen_obj_path = obj_dir.join(format!("{}.o", gen_obj_key));
        compile_c_to_obj(&tc, &cflags, &include_dirs, &gen_c_path, &gen_obj_path)?;

        let _ = std::fs::remove_file(&opts.out);
        let mut ar_cmd = Command::new(&tc.ar_prog);
        ar_cmd
            .args(&tc.ar_prefix)
            .arg("rcs")
            .arg(&opts.out)
            .arg(&gen_obj_path)
            .args(&foreign_objs);
        let ar_out = ar_cmd.output().map_err(|e| {
            BuildFailure::Fatal(
                ExitCode::from(2),
                format!("cannot run archiver `{}`: {}", tc.ar_prog.display(), e),
            )
        })?;
        if !ar_out.status.success() {
            let stderr = String::from_utf8_lossy(&ar_out.stderr).trim().to_string();
            let detail = if stderr.is_empty() { String::new() } else { format!(": {}", stderr) };
            return Err(BuildFailure::Fatal(
                ExitCode::from(1),
                format!("ar failed archiving {}{}", opts.out.display(), detail),
            ));
        }

        let h_dir = match opts.out.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let h_path = h_dir.join(format!("{}.h", stem));
        std::fs::write(&h_path, h_body).map_err(|e| {
            BuildFailure::Fatal(ExitCode::from(2), format!("cannot write {}: {}", h_path.display(), e))
        })?;
        Some(h_path)
    } else {
        let mut link_flags: Vec<String> = Vec::new();
        for lib in &used_libs {
            for l in &lib.link {
                let flag = format!("-l{}", l);
                if !link_flags.contains(&flag) {
                    link_flags.push(flag);
                }
            }
        }
        if !link_flags.iter().any(|f| f == "-lm") {
            link_flags.push("-lm".to_string());
        }

        let mut cmd = Command::new(&tc.cc_prog);
        cmd.args(&tc.cc_prefix).args(&cflags);
        for inc in &include_dirs {
            cmd.arg(format!("-I{}", inc.display()));
        }
        cmd.arg("-o")
            .arg(&opts.out)
            .arg(&gen_c_path)
            .args(&foreign_objs)
            .args(&link_flags);

        let cc_out = cmd.output().map_err(|e| {
            BuildFailure::Fatal(
                ExitCode::from(2),
                format!("cannot run `{}`: {}", tc.cc_prog.display(), e),
            )
        })?;
        if !cc_out.status.success() {
            let stderr = String::from_utf8_lossy(&cc_out.stderr).trim().to_string();
            let detail = if stderr.is_empty() { String::new() } else { format!(": {}", stderr) };
            return Err(BuildFailure::Fatal(
                ExitCode::from(1),
                format!("cc failed linking {}{}", opts.out.display(), detail),
            ));
        }
        None
    };

    // 7. Stamp `cross-built` metadata when `--target <triple>` is passed (`DECISIONS 118.64`).
    let (metadata_path, cross_built) = if let Some(triple) = &opts.target {
        let mut meta_os: OsString = opts.out.as_os_str().to_os_string();
        meta_os.push(".meta.json");
        let meta_path = PathBuf::from(meta_os);
        let meta_json = format!(
            "{{\n  \"stamp\": \"cross-built\",\n  \"target\": {},\n  \"mode\": {},\n  \"release\": {}\n}}\n",
            jstr(triple),
            jstr(opts.mode.as_meta_str()),
            opts.release
        );
        std::fs::write(&meta_path, meta_json).map_err(|e| {
            BuildFailure::Fatal(
                ExitCode::from(2),
                format!("cannot write metadata {}: {}", meta_path.display(), e),
            )
        })?;
        (Some(meta_path), true)
    } else {
        (None, false)
    };

    Ok(BuildArtifact {
        output: opts.out.clone(),
        header: header_path,
        metadata_path,
        cross_built,
        target: opts.target.clone(),
    })
}

/// Public contract: compiles a Caiman entry file into a native executable or freestanding `.a` + `.h` library.
pub fn build_native(opts: &BuildOptions) -> Result<BuildArtifact, String> {
    build_native_detailed(opts).map_err(BuildFailure::into_message)
}

/// Resolves default entry (`app/main.cm`, `src/main.cm`, `src/lib.cm`, `main.cm`, `lib.cm`) when `<entry.cm>` is omitted.
pub(crate) fn resolve_default_entry() -> Result<PathBuf, String> {
    for cand in ["app/main.cm", "src/main.cm", "src/lib.cm", "main.cm", "lib.cm"] {
        let p = Path::new(cand);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }
    Err("no entry `.cm` file specified and neither `app/main.cm` nor `src/main.cm` exists".to_string())
}

const BUILD_USAGE: &str =
    "usage: caiman build [--release] [--lib | --c-lib] [--target <triple>] [-o <out>] [--lint-deny] [--diagnostics=json] [<entry.cm>]";

/// Every flag `caiman build` accepts, with one line of help each: `build_help` prints them, one flag per line, and
/// `tests::build_help_names_every_flag_the_parser_accepts` derives the same set from the two arg loops.
const BUILD_FLAGS: &[(&str, &str)] = &[
    ("-h", "print this help and exit"),
    ("--help", "print this help and exit"),
    ("--release", "build with optimisations (default: debug)"),
    ("--lib", "build a freestanding static library (.a and .h)"),
    ("--c-lib", "build a C-callable library"),
    ("--emit-c", "emit C source instead of a native binary"),
    ("--emit-c-lib", "emit a C library (source and header)"),
    ("--out-dir", "<dir>: where the emitted C is written"),
    ("--from-mir", "build through the MIR pipeline"),
    ("--target", "<triple>: cross-build for a target triple"),
    ("--target=", "<triple>: the --target form with an equals sign"),
    ("-o", "<path>: the output file"),
    ("--lint-deny", "turn size-lint warnings into errors"),
    ("--diagnostics=json", "print diagnostics as JSON"),
];

/// The text `caiman build --help` prints: one line per flag the parser accepts.
fn build_help() -> String {
    let mut out = String::from("usage: caiman build [flags] [<entry.cm>]\n");
    for (flag, what) in BUILD_FLAGS {
        out.push_str(&format!("  {:<24} {}\n", flag, what));
    }
    out
}

/// CLI entrypoint for `caiman build`.
pub fn build_cli(args: &[String]) -> ExitCode {
    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--emit-c" | "--emit-c-lib" | "--out-dir" | "--from-mir"))
    {
        return crate::sdk_new::build_cli(args);
    }
    let mut release = false;
    let mut mode = ArtifactMode::Executable;
    let mut saw_lib_flag = false;
    let mut target: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut entry: Option<PathBuf> = None;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", build_help());
                return ExitCode::SUCCESS;
            }
            "--release" => release = true,
            "--lib" => {
                if saw_lib_flag && mode != ArtifactMode::StaticLib {
                    eprintln!("error: `--lib` and `--c-lib` cannot be combined\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
                saw_lib_flag = true;
                mode = ArtifactMode::StaticLib;
            }
            "--c-lib" => {
                if saw_lib_flag && mode != ArtifactMode::CSharedOrStaticLib {
                    eprintln!("error: `--lib` and `--c-lib` cannot be combined\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
                saw_lib_flag = true;
                mode = ArtifactMode::CSharedOrStaticLib;
            }
            "--lint-deny" => lint_size::set_force_deny(true),
            "--diagnostics=json" => diag::set_json(true),
            "--target" => match it.next() {
                Some(t) if !t.trim().is_empty() => target = Some(t.clone()),
                _ => {
                    eprintln!("error: `--target` requires a target triple\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with("--target=") => {
                let t = &s["--target=".len()..];
                if t.trim().is_empty() {
                    eprintln!("error: `--target` requires a target triple\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
                target = Some(t.to_string());
            }
            "-o" => match it.next() {
                Some(p) if !p.is_empty() => out = Some(PathBuf::from(p)),
                _ => {
                    eprintln!("error: `-o` requires an output path\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with('-') => {
                eprintln!("error: unknown `build` option `{}`\n{}", s, BUILD_USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if entry.replace(PathBuf::from(a)).is_some() {
                    eprintln!("error: more than one entry file given\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                }
            }
        }
    }

    let entry = match entry {
        Some(e) => e,
        None => match resolve_default_entry() {
            Ok(e) => e,
            Err(msg) => {
                eprintln!("error: {}\n{}", msg, BUILD_USAGE);
                return ExitCode::from(2);
            }
        },
    };

    let stem = entry
        .file_stem()
        .map_or_else(|| "main".to_string(), |s| s.to_string_lossy().into_owned());
    let out = out.unwrap_or_else(|| {
        if mode.is_lib() {
            PathBuf::from(format!("lib{}.a", stem))
        } else if target
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains("windows"))
        {
            PathBuf::from(format!("{}.exe", stem))
        } else {
            PathBuf::from(&stem)
        }
    });

    let opts = BuildOptions { entry, out, release, mode, target };
    match build_native_detailed(&opts) {
        Ok(_) => ExitCode::SUCCESS,
        Err(fail) => fail.emit_and_code(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fp_pragma_is_prepended_once() {
        let s = with_fp_pragma("int main(void) { return 0; }\n".to_string());
        assert!(s.starts_with(FP_PRAGMA));
        assert_eq!(with_fp_pragma(s.clone()), s);
    }

    #[test]
    fn cache_dir_reuses_ancestor_caiman_cache() {
        let p = PathBuf::from("/tmp/work/.caiman-cache/bin/app-123");
        assert_eq!(resolve_cache_dir(&p), PathBuf::from("/tmp/work/.caiman-cache"));
        let p2 = PathBuf::from("/tmp/work/out/app");
        assert_eq!(resolve_cache_dir(&p2), PathBuf::from("/tmp/work/out/.caiman-cache"));
    }

    /// The arg loop of `pub fn build_cli` in `src`: from the function up to the end of its `while` loop.
    fn arg_loop(src: &str) -> &str {
        let start = src.find("pub fn build_cli").expect("build_cli in the source");
        let rest = &src[start..];
        let loop_at = rest.find("while ").expect("the arg loop of build_cli");
        let end = rest[loop_at..].find("\n    }\n").expect("the end of the arg loop") + loop_at;
        &rest[..end]
    }

    /// Every flag-shaped string literal of the `build_cli` arg loop in `src`: a double-quoted literal made of `-`, ASCII
    /// letters, digits, `_` and `=` only. The loops of `sdk_build::build_cli` and of `sdk_new::build_cli` (which the first
    /// delegates to for `--emit-c` and friends) are the parser of `caiman build`, so this list cannot drift from it.
    fn parser_flags(src: &str) -> Vec<String> {
        let chars: Vec<char> = arg_loop(src).chars().collect();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '"' {
                i += 1;
                continue;
            }
            let mut lit = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                lit.push(chars[i]);
                i += 1;
            }
            i += 1;
            let flag_shaped =
                lit.starts_with('-') && lit.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '='));
            if flag_shaped {
                flags.push(lit);
            }
        }
        flags
    }

    /// ref: `caiman build --help` must name every flag the parser accepts, one flag per line, and no flag it does not
    /// accept. The flag list is derived from the two arg loops, so a flag added to a loop fails here until the help has a
    /// line for it. Before the fix the runtime help omitted `--emit-c`, `--emit-c-lib`, `--out-dir` and `--from-mir`.
    #[test]
    fn build_help_names_every_flag_the_parser_accepts() {
        let mut flags = parser_flags(include_str!("sdk_build.rs"));
        flags.extend(parser_flags(include_str!("sdk_new.rs")));
        flags.sort();
        flags.dedup();
        assert!(flags.iter().any(|f| f == "--emit-c-lib"), "the parser must accept --emit-c-lib: {flags:?}");

        let help = build_help();
        let first: Vec<&str> = help.lines().map(|l| l.split_whitespace().next().unwrap_or("")).collect();
        let named: Vec<&str> = first.iter().copied().filter(|t| t.starts_with('-')).collect();
        let expected: Vec<&str> = flags.iter().map(String::as_str).collect();
        let missing: Vec<&str> = expected.iter().copied().filter(|f| !named.contains(f)).collect();
        assert!(missing.is_empty(), "`caiman build --help` has no line for {missing:?}; help:\n{help}");

        let mut sorted = named.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, expected, "help must name exactly the accepted flags, one line each; help:\n{help}");
        assert_eq!(named.len(), expected.len(), "a flag is named on two lines; help:\n{help}");

        // The runtime `--help` arm prints `build_help()`; a help text nobody prints would pin nothing.
        let src = include_str!("sdk_build.rs");
        let arm = &src[src.find("\"-h\" | \"--help\" =>").expect("the --help arm")..];
        let arm = &arm[..arm.find("return ExitCode::SUCCESS").expect("the end of the --help arm")];
        assert!(arm.contains("build_help()"), "the `--help` arm must print build_help(): {arm}");
    }
}
