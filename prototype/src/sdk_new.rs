//! Standalone project scaffolding (`new`), checking (`check`), and native building (`build`)
//! for out-of-tree Caiman workspaces (`B-2532`).

use crate::{advise, cgen, diag, lint_size, loader, pkg};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const NEW_USAGE: &str = "usage: caiman new <dir> [--template ddd-service|grpc-service|cli|c-lib]";
const CHECK_USAGE: &str = "usage: caiman check [--lint-deny] [--advise] [--diagnostics=json] [<file.cm>]";
const BUILD_USAGE: &str = "usage: caiman build [--release] [-o <path>] [--out-dir <dir>] [--emit-c] [--emit-c-lib|--c-lib] [--lib] [--lint-deny] [--diagnostics=json] [--from-mir] [<entry.cm>]";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Template {
    DddService,
    GrpcService,
    Cli,
    CLib,
}

impl Template {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "ddd-service" => Some(Self::DddService),
            "grpc-service" => Some(Self::GrpcService),
            "cli" => Some(Self::Cli),
            "c-lib" => Some(Self::CLib),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::DddService => "ddd-service",
            Self::GrpcService => "grpc-service",
            Self::Cli => "cli",
            Self::CLib => "c-lib",
        }
    }
}

pub fn main(args: &[String]) -> ExitCode {
    let mut dir: Option<String> = None;
    let mut template = Template::DddService;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-h" || a == "--help" {
            println!("{}", NEW_USAGE);
            return ExitCode::SUCCESS;
        } else if let Some(val) = a.strip_prefix("--template=") {
            match Template::parse(val) {
                Some(t) => template = t,
                None => {
                    eprintln!("error: unknown template `{}`\n{}", val, NEW_USAGE);
                    return ExitCode::from(2);
                }
            }
        } else if a == "--template" || a == "-t" {
            let Some(val) = args.get(i + 1) else {
                eprintln!("error: {} needs a template name\n{}", a, NEW_USAGE);
                return ExitCode::from(2);
            };
            match Template::parse(val) {
                Some(t) => template = t,
                None => {
                    eprintln!("error: unknown template `{}`\n{}", val, NEW_USAGE);
                    return ExitCode::from(2);
                }
            }
            i += 1;
        } else if a.starts_with('-') {
            eprintln!("error: unknown option `{}`\n{}", a, NEW_USAGE);
            return ExitCode::from(2);
        } else if dir.replace(a.clone()).is_some() {
            eprintln!("error: unexpected argument `{}`\n{}", a, NEW_USAGE);
            return ExitCode::from(2);
        }
        i += 1;
    }

    let Some(target) = dir else {
        eprintln!("{}", NEW_USAGE);
        return ExitCode::from(2);
    };
    let root = Path::new(&target);
    if root.is_file() {
        eprintln!("error: `{}` is a file, expected a directory", root.display());
        return ExitCode::from(2);
    }

    let mut files = template_files(template);
    files.extend([("AGENTS.md", AGENT_GUIDE), (".mcp.json", MCP_CONFIG)]);
    if let Err(e) = write_template_tree(root, &files) {
        eprintln!("error: {}", e);
        return ExitCode::from(2);
    }
    println!("created {} project at {} ({} files)", template.as_str(), root.display(), files.len());
    ExitCode::SUCCESS
}

fn write_template_tree(root: &Path, files: &[(&str, &str)]) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|e| format!("cannot create {}: {}", root.display(), e))?;
    for (rel, _) in files {
        let dest = root.join(rel);
        if dest.exists() {
            return Err(format!("destination `{}` already exists", dest.display()));
        }
    }
    for (rel, contents) in files {
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
        }
        std::fs::write(&dest, contents)
            .map_err(|e| format!("cannot write {}: {}", dest.display(), e))?;
    }
    Ok(())
}

fn discover_entry_file(explicit: Option<String>) -> Result<String, String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    for cand in ["app/main.cm", "src/main.cm", "src/lib.cm", "main.cm", "lib.cm"] {
        if Path::new(cand).is_file() {
            return Ok(cand.to_string());
        }
    }
    Err("no entry `.cm` file given and none of app/main.cm, src/main.cm, src/lib.cm, main.cm, lib.cm found".to_string())
}

fn register_loaded_sources(loaded: &loader::Loaded) {
    if diag::json_on() {
        for f in &loaded.world.files {
            let raw = std::fs::read_to_string(&f.path).unwrap_or_else(|_| f.text.clone());
            diag::set_source_text(&f.shown, &raw);
            diag::set_source_text(&f.path, &raw);
        }
    }
}

pub fn check_cli(args: &[String]) -> ExitCode {
    let mut run_advise = false;
    let mut entry: Option<String> = None;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", CHECK_USAGE);
                return ExitCode::SUCCESS;
            }
            "--lint-deny" => lint_size::set_force_deny(true),
            "--diagnostics=json" => diag::set_json(true),
            "--advise" => run_advise = true,
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, CHECK_USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if entry.replace(a.clone()).is_some() {
                    eprintln!("error: multiple files given to check");
                    return ExitCode::from(2);
                }
            }
        }
    }

    let path = match discover_entry_file(entry) {
        Ok(p) => p,
        Err(msg) => {
            if diag::json_on() {
                diag::emit_fatal(&msg, ".");
            } else {
                eprintln!("error: {}", msg);
            }
            return ExitCode::from(2);
        }
    };

    if diag::json_on() {
        if let Ok(src) = std::fs::read_to_string(&path) {
            diag::set_source_text(&path, &src);
        }
    }

    let loaded = match crate::load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    register_loaded_sources(&loaded);

    match crate::front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(_) => {
            diag::flush_warnings(&path);
            if run_advise {
                return advise::advise_cli(&[path]);
            }
            ExitCode::SUCCESS
        }
        Err(diags) => {
            diag::emit(&diags, &path);
            ExitCode::from(1)
        }
    }
}

/// Discovers an optional host runtime headers directory (`runtime/*.h`) for out-of-tree C builds.
pub(crate) fn runtime_root() -> Option<PathBuf> {
    crate::loader::resolve_runtime_root(None).ok()
}

pub fn build_cli(args: &[String]) -> ExitCode {
    let mut release = false;
    let mut emit_c = false;
    let mut emit_c_lib = false;
    let mut build_lib = false;
    let mut out_path: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut entry: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", BUILD_USAGE);
                return ExitCode::SUCCESS;
            }
            "--release" => release = true,
            "--emit-c" => emit_c = true,
            "--emit-c-lib" | "--c-lib" => emit_c_lib = true,
            "--lib" => build_lib = true,
            "--lint-deny" => lint_size::set_force_deny(true),
            "--diagnostics=json" => diag::set_json(true),
            "--from-mir" => cgen::cgen_mir::set_from_mir(true),
            "-o" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: -o needs a path\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                };
                out_path = Some(val.clone());
                i += 1;
            }
            "--out-dir" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --out-dir needs a directory\n{}", BUILD_USAGE);
                    return ExitCode::from(2);
                };
                out_dir = Some(val.clone());
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, BUILD_USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if entry.replace(a.clone()).is_some() {
                    eprintln!("error: multiple entry files given to build");
                    return ExitCode::from(2);
                }
            }
        }
        i += 1;
    }

    let path = match discover_entry_file(entry) {
        Ok(p) => p,
        Err(msg) => {
            if diag::json_on() {
                diag::emit_fatal(&msg, ".");
            } else {
                eprintln!("error: {}", msg);
            }
            return ExitCode::from(2);
        }
    };

    if diag::json_on() {
        if let Ok(src) = std::fs::read_to_string(&path) {
            diag::set_source_text(&path, &src);
        }
    }

    let loaded = match crate::load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    register_loaded_sources(&loaded);

    // Supply-chain lock verification across packages declaring [foreign.X].
    let mut foreign_dirs: BTreeSet<String> = BTreeSet::new();
    for f in &loaded.world.files {
        if let Some(dir) = &f.dir {
            if loaded
                .world
                .manifests
                .iter()
                .any(|m| m.name == f.pkg && !m.foreign.is_empty())
            {
                foreign_dirs.insert(dir.clone());
            }
        }
    }
    for dir in foreign_dirs {
        if let Err(errs) = pkg::lock_check_dir(&dir) {
            diag::emit(&errs, &path);
            return ExitCode::from(1);
        }
    }

    let libs = pkg::foreign_libs(&loaded.world);
    let pkg_dirs: BTreeSet<String> = loaded.world.files.iter().filter_map(|f| f.dir.clone()).collect();
    let (prog, _notes) = match crate::front_end_loaded(loaded.prog, &loaded.typed) {
        Ok(x) => x,
        Err(diags) => {
            diag::emit(&diags, &path);
            return ExitCode::from(1);
        }
    };
    diag::flush_warnings(&path);

    let stem = Path::new(&path)
        .file_stem()
        .map_or_else(|| "program".to_string(), |s| s.to_string_lossy().to_string());

    if emit_c_lib || build_lib {
        let target_dir = PathBuf::from(out_dir.as_deref().unwrap_or("build"));
        if let Err(e) = std::fs::create_dir_all(&target_dir) {
            eprintln!("error: cannot create {}: {}", target_dir.display(), e);
            return ExitCode::from(2);
        }
        let (c_text, h_text) = match crate::emit_lib_one(&prog, &stem, &path) {
            Ok(pair) => pair,
            Err(code) => return code,
        };
        let c_path = target_dir.join(format!("{}.c", stem));
        let h_path = target_dir.join(format!("{}.h", stem));
        if let Err(e) = std::fs::write(&c_path, &c_text) {
            eprintln!("error: cannot write {}: {}", c_path.display(), e);
            return ExitCode::from(2);
        }
        if let Err(e) = std::fs::write(&h_path, &h_text) {
            eprintln!("error: cannot write {}: {}", h_path.display(), e);
            return ExitCode::from(2);
        }
        if build_lib {
            let so_path = out_path
                .map(PathBuf::from)
                .unwrap_or_else(|| target_dir.join(format!("lib{}.so", stem)));
            let mut cflags = build_cflags(release);
            for d in &pkg_dirs {
                cflags.push(format!("-I{}", d));
            }
            if let Some(rt) = runtime_root() {
                cflags.push(format!("-I{}", rt.display()));
            }
            let pruned = cgen::prune_unreached_lib(&prog);
            let used_libs = pkg::used_foreign_libs(&libs, pruned.as_ref().unwrap_or(&prog));
            let link = pkg::link_args(&used_libs);
            let status = Command::new("cc")
                .args(&cflags)
                .args(["-shared", "-fPIC", "-fvisibility=hidden", "-o"])
                .arg(&so_path)
                .arg(&c_path)
                .args(&link)
                .status();
            match status {
                Ok(st) if st.success() => {}
                Ok(_) => {
                    eprintln!("error: cc failed building {}", so_path.display());
                    return ExitCode::from(1);
                }
                Err(e) => {
                    eprintln!("error: cannot run cc: {}", e);
                    return ExitCode::from(2);
                }
            }
        }
        return ExitCode::SUCCESS;
    }

    let c_text = match crate::emit_one(&prog) {
        Ok(t) => t,
        Err(code) => return code,
    };

    if emit_c {
        let dest = if let Some(p) = out_path {
            PathBuf::from(p)
        } else if let Some(d) = out_dir {
            PathBuf::from(d).join(format!("{}.c", stem))
        } else {
            PathBuf::from("build").join(format!("{}.c", stem))
        };
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("error: cannot create {}: {}", parent.display(), e);
                return ExitCode::from(2);
            }
        }
        if let Err(e) = std::fs::write(&dest, c_text) {
            eprintln!("error: cannot write {}: {}", dest.display(), e);
            return ExitCode::from(2);
        }
        return ExitCode::SUCCESS;
    }

    let bin_path = if let Some(p) = out_path {
        PathBuf::from(p)
    } else if let Some(d) = out_dir {
        PathBuf::from(d).join(&stem)
    } else {
        PathBuf::from("build").join(&stem)
    };
    if let Some(parent) = bin_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("error: cannot create {}: {}", parent.display(), e);
            return ExitCode::from(2);
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp_dir = std::env::temp_dir().join(format!("caiman_build_{}_{}", std::process::id(), nanos));
    if let Err(e) = std::fs::create_dir_all(&temp_dir) {
        eprintln!("error: cannot create {}: {}", temp_dir.display(), e);
        return ExitCode::from(2);
    }
    let c_path = temp_dir.join(format!("{}.c", stem));
    if let Err(e) = std::fs::write(&c_path, c_text) {
        let _ = std::fs::remove_dir_all(&temp_dir);
        eprintln!("error: cannot write {}: {}", c_path.display(), e);
        return ExitCode::from(2);
    }

    let mut cflags = build_cflags(release);
    for d in &pkg_dirs {
        cflags.push(format!("-I{}", d));
    }
    if let Some(rt) = runtime_root() {
        cflags.push(format!("-I{}", rt.display()));
    }
    let pruned = cgen::prune_unreached(&prog);
    let used_libs = pkg::used_foreign_libs(&libs, pruned.as_ref().unwrap_or(&prog));
    let link = pkg::link_args(&used_libs);

    let status = Command::new("cc")
        .args(&cflags)
        .arg("-o")
        .arg(&bin_path)
        .arg(&c_path)
        .args(&link)
        .status();
    let _ = std::fs::remove_dir_all(&temp_dir);

    match status {
        Ok(st) if st.success() => ExitCode::SUCCESS,
        Ok(_) => {
            eprintln!("error: cc failed building {}", bin_path.display());
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("error: cannot run cc: {}", e);
            ExitCode::from(2)
        }
    }
}

fn build_cflags(release: bool) -> Vec<String> {
    let base_owned = std::env::var("CAIMAN_CFLAGS").ok().filter(|v| !v.trim().is_empty());
    let base = match base_owned.as_deref() {
        Some(s) => s,
        None if release => include_str!("../../tools/default_cflags.txt").trim(),
        None => "-O0 -g",
    };
    let mut cflags = crate::split_cflags(base).unwrap_or_else(|_| vec!["-O2".to_string()]);
    crate::with_fp_pin_args(&mut cflags, include_str!("../../tools/fp_cflags.txt").trim());
    if !cflags.iter().any(|a| a.starts_with("-fvisibility=")) {
        cflags.push("-fvisibility=hidden".to_string());
    }
    if release && !cflags.iter().any(|a| a == "-DNDEBUG") {
        cflags.push("-DNDEBUG".to_string());
    }
    cflags
}

// ---------- Embedded Project Templates ----------

pub(crate) const MCP_CONFIG: &str = r#"{"mcpServers":{"caiman":{"command":"caiman","args":["mcp"]}}}
"#;

const AGENT_GUIDE: &str = r#"# Working on this Caiman project

Read the README for this template's entry file and build command.
Run these commands from the project root.

1. Run `caiman doctor` to check the installation.
2. Try `caiman recipe search ownership` and `caiman recipe show 005` for a
   working program, a rejected version and its fix.
3. Run `caiman check --lint-deny` after edits. Use `caiman explain E0102`
   to look up a diagnostic by code.
4. Add a test beside the change. Run `caiman test --seed 42` and keep
   the seed when reporting a failure.
5. Run `caiman audit <entry.cm>` on the entry file and review changes
   to effects and network access.

## Language rules

- Plain values copy. In default mode, passing an owned buffer by value
  moves it. Use `borrow Bytes` to read it or `var Bytes` to mutate it.
  Keep arena values in their region and close resources on every path.
- Declare effects on public functions, for example `with Disk` for file I/O.
- In `Result[E, T]` the error comes first. Match both `Ok` and `Err`, or
  use `?` to propagate the error in a function returning a compatible Result.

## Editor help

The local MCP server runs `caiman mcp`. Read `caiman://skill/author`
for language rules and `caiman://recipes/index` for examples.
Use `caiman_search_recipes` with a query such as `channels`.
"#;

fn template_files(t: Template) -> Vec<(&'static str, &'static str)> {
    match t {
        Template::DddService => vec![
            ("domain/caiman.toml", DDD_DOMAIN_TOML),
            ("domain/order.cm", DDD_DOMAIN_ORDER_CM),
            ("ports/caiman.toml", DDD_PORTS_TOML),
            ("ports/repo.cm", DDD_PORTS_REPO_CM),
            ("application/caiman.toml", DDD_APP_LAYER_TOML),
            ("application/service.cm", DDD_APP_SERVICE_CM),
            ("adapters/caiman.toml", DDD_ADAPTERS_TOML),
            ("adapters/inmem_repo.cm", DDD_ADAPTERS_REPO_CM),
            ("app/caiman.toml", DDD_APP_TOML),
            ("app/middleware.cm", DDD_APP_MIDDLEWARE_CM),
            ("app/main.cm", DDD_APP_MAIN_CM),
            ("tests/service_sim.cm", DDD_TESTS_SIM_CM),
            ("Dockerfile", DDD_DOCKERFILE),
            ("README.md", DDD_README),
        ],
        Template::GrpcService => vec![
            ("app/caiman.toml", GRPC_APP_TOML),
            ("app/firewall.cm", GRPC_FIREWALL_CM),
            ("app/main.cm", GRPC_MAIN_CM),
            ("proto/service.proto", GRPC_PROTO),
            ("README.md", GRPC_README),
        ],
        Template::Cli => vec![
            ("caiman.toml", CLI_TOML),
            ("src/main.cm", CLI_MAIN_CM),
            ("README.md", CLI_README),
        ],
        Template::CLib => vec![
            ("caiman.toml", CLIB_TOML),
            ("src/lib.cm", CLIB_LIB_CM),
            ("README.md", CLIB_README),
        ],
    }
}

const DDD_DOMAIN_TOML: &str = r#"package = "domain"
layer = 3
depends = ["std"]
shared = ["std"]
exposes = ["*"]
aggregates = ["Order"]
"#;

const DDD_DOMAIN_ORDER_CM: &str = r#"import std.classified;

enum OrderStatus {
    Created,
    Authorized,
    Settled,
    Voided,
}

enum DomainErr {
    InvalidAmount,
    InvalidState,
}
impl Error for DomainErr { code: "E_DOMAIN", retryable: false, personal: false }

struct Order {
    id: Int,
    amount_cents: Int,
    customer_contact: Classified[Str],
    status: OrderStatus,
}

pub fn order_new(id: Int, amount_cents: Int, contact: Str): Result[DomainErr, Order] {
    if amount_cents <= 0 {
        return Err(DomainErr::InvalidAmount);
    }
    Ok(Order {
        id: id,
        amount_cents: amount_cents,
        customer_contact: classify(contact),
        status: OrderStatus::Created,
    })
}

pub fn order_id(o: borrow Order): Int { o.id }
pub fn order_amount_cents(o: borrow Order): Int { o.amount_cents }
pub fn order_status(o: borrow Order): OrderStatus { o.status }
pub fn order_masked_contact(o: borrow Order): Str { cls_mask_last(o.customer_contact, 4) }

pub fn order_authorize(o: Order): Result[DomainErr, Order] {
    match o.status {
        OrderStatus::Created => Ok(Order {
            id: o.id,
            amount_cents: o.amount_cents,
            customer_contact: o.customer_contact,
            status: OrderStatus::Authorized,
        }),
        _ => Err(DomainErr::InvalidState),
    }
}

pub fn order_settle(o: Order): Result[DomainErr, Order] {
    match o.status {
        OrderStatus::Authorized => Ok(Order {
            id: o.id,
            amount_cents: o.amount_cents,
            customer_contact: o.customer_contact,
            status: OrderStatus::Settled,
        }),
        _ => Err(DomainErr::InvalidState),
    }
}
"#;

const DDD_PORTS_TOML: &str = r#"package = "ports"
layer = 4
depends = ["std", "domain"]
shared = ["std", "domain"]
exposes = ["*"]
"#;

const DDD_PORTS_REPO_CM: &str = r#"import domain.order;

enum PortErr {
    StorageFull,
    NotFound,
}
impl Error for PortErr { code: "E_PORT", retryable: true, personal: false }

struct OrderReceipt {
    order_id: Int,
    amount_cents: Int,
    masked_contact: Str,
}

trait OrderRepo {
    fn save(borrow self, ord: Order): Result[PortErr, Int];
}
"#;

const DDD_APP_LAYER_TOML: &str = r#"package = "application"
layer = 5
depends = ["std", "domain", "ports"]
shared = ["std", "domain", "ports"]
exposes = ["*"]
"#;

const DDD_APP_SERVICE_CM: &str = r#"import domain.order;
import ports.repo;

enum AppErr {
    ValidationFailed,
    RepoFailed,
}
impl Error for AppErr { code: "E_APP", retryable: false, personal: true }

impl Convert[DomainErr, AppErr] for DomainErr {
    fn convert(self): AppErr { AppErr::ValidationFailed }
}

impl Convert[PortErr, AppErr] for PortErr {
    fn convert(self): AppErr { AppErr::RepoFailed }
}

pub fn place_order[R: OrderRepo](repo: borrow R, id: Int, amount_cents: Int, contact: Str): Result[AppErr, OrderReceipt] {
    let created = order_new(id, amount_cents, contact)?;
    let authorized = order_authorize(created)?;
    let settled = order_settle(authorized)?;
    let masked = order_masked_contact(settled);
    let saved_id = repo.save(settled)?;
    Ok(OrderReceipt {
        order_id: saved_id,
        amount_cents: amount_cents,
        masked_contact: masked,
    })
}
"#;

const DDD_ADAPTERS_TOML: &str = r#"package = "adapters"
layer = 6
depends = ["std", "domain", "ports"]
shared = ["std", "domain", "ports"]
exposes = ["*"]
"#;

const DDD_ADAPTERS_REPO_CM: &str = r#"import domain.order;
import ports.repo;

struct InMemOrderRepo {
    endpoint_port: Int,
}

impl OrderRepo for InMemOrderRepo {
    fn save(borrow self, ord: Order): Result[PortErr, Int] {
        let oid = order_id(ord);
        if oid <= 0 {
            return Err(PortErr::NotFound);
        }
        Ok(oid)
    }
}

enum SessionErr {
    Closed,
}
impl Error for SessionErr { code: "E_SESSION", retryable: false, personal: false }

resource type ServiceSession closes SessionErr {
    session_id: Int,
    on_unwind(self) {
        discard self.close();
    }
}

pub fn open_session(session_id: Int): Result[SessionErr, ServiceSession] {
    Ok(ServiceSession { session_id: session_id })
}

pub fn session_id_of(s: borrow ServiceSession): Int {
    s.session_id
}
"#;

const DDD_APP_TOML: &str = r#"package = "app"
layer = 7
depends = ["std", "ctx", "domain", "ports", "application", "adapters"]
shared = ["std", "ctx", "domain", "ports", "application", "adapters"]
exposes = ["*"]
"#;

const DDD_APP_MIDDLEWARE_CM: &str = r#"import ports.repo;

struct WireResponse {
    status: Int,
    request_id: Int,
    summary: Str,
}

pub fn pii_firewall_ok(request_id: Int, receipt: OrderReceipt): WireResponse {
    WireResponse {
        status: 200,
        request_id: request_id,
        summary: receipt.masked_contact,
    }
}

pub fn pii_firewall_error(request_id: Int, code: Str, personal: Bool, detail: Str): WireResponse {
    let safe_detail = if personal { code } else { detail };
    WireResponse {
        status: 422,
        request_id: request_id,
        summary: safe_detail,
    }
}

pub fn wire_write_dto(resp: borrow WireResponse): Str {
    resp.summary
}
"#;

const DDD_APP_MAIN_CM: &str = r#"import std.ctx.ctx;
import domain.order;
import ports.repo;
import application.service;
import adapters.inmem_repo;
import app.middleware;

fn handle_request(repo: borrow InMemOrderRepo, req_id: Int, order_id: Int, amount_cents: Int, contact: Str): Result[SessionErr, WireResponse] {
    with sess = open_session(req_id)? {
        let sid = session_id_of(sess);
        match place_order(repo, order_id, amount_cents, contact) {
            Ok(receipt) => Ok(pii_firewall_ok(sid, receipt)),
            Err(_) => Ok(pii_firewall_error(sid, "E_APP", true, "redacted")),
        }
    }
}

pub fn main() {
    let repo = InMemOrderRepo { endpoint_port: 8080 };
    match handle_request(repo, 1, 1001, 2500, "cust-ref-9901") {
        Ok(resp) => print("status", resp.status, "req", resp.request_id, wire_write_dto(resp)),
        Err(_) => print("session error"),
    }
}

test "ddd_service_smoke" {
    let repo = InMemOrderRepo { endpoint_port: 8080 };
    let r = handle_request(repo, 7, 101, 5000, "acct-alpha-4242");
    check r is Ok(_);
    match r {
        Ok(resp) => {
            check resp.status == 200;
            check resp.summary == "****4242";
        },
        Err(_) => { check false; },
    }
}
"#;

const DDD_TESTS_SIM_CM: &str = r#"import domain.order;
import ports.repo;
import application.service;
import adapters.inmem_repo;

test "ddd_order_firewall_rejects_bad_amount" {
    let repo = InMemOrderRepo { endpoint_port: 8080 };
    let bad = place_order(repo, 5, 0, "acct-ref-1001");
    check bad is Err(_);
    let ok = place_order(repo, 5, 1200, "acct-ref-1001");
    check ok is Ok(_);
}
"#;

const DDD_DOCKERFILE: &str = r#"FROM caiman-sdk:0.1 AS build
WORKDIR /work
COPY . .
RUN caiman check --lint-deny app/main.cm && caiman build --release -o /out/app app/main.cm

FROM debian:bookworm-slim
WORKDIR /srv/app
USER 65532:65532
COPY --from=build /out/app /srv/app/app
EXPOSE 8080
ENTRYPOINT ["/srv/app/app"]
"#;

const DDD_README: &str = r#"# Caiman DDD Service

Five-layer bounded-context workspace (`domain` -> `ports` -> `application` -> `adapters` -> `app`)
with lexical `with` resource scopes and a `Classified[Str]` PII firewall boundary.

Commands:
- `caiman check --lint-deny app/main.cm`
- `caiman test --seed 42`
- `caiman build --release -o build/service app/main.cm`
"#;

const GRPC_APP_TOML: &str = r#"package = "grpc_app"
layer = 4
depends = ["std", "ctx", "grpc_ipc"]
shared = ["std", "ctx", "grpc_ipc"]
exposes = ["*"]
"#;

const GRPC_FIREWALL_CM: &str = r#"import std.classified;
import std.grpc_ipc.grpc_wire;

struct UserRecord {
    id: Int,
    account_ref: Classified[Str],
}

struct SafeWireDto {
    id: Int,
    masked_ref: Str,
}

pub fn make_user_record(id: Int, raw_ref: Str): UserRecord {
    UserRecord { id: id, account_ref: classify(raw_ref) }
}

pub fn firewall_sanitize(rec: borrow UserRecord): SafeWireDto {
    SafeWireDto { id: rec.id, masked_ref: cls_mask_last(rec.account_ref, 4) }
}

pub fn encode_safe_grpc_frame(dto: borrow SafeWireDto): Result[GrpcStatus, Bytes] {
    var out = bytes_with_cap(64);
    let payload = bytes_from_str(dto.masked_ref);
    let _ = grpc_frame_encode(out, false, payload, 4096)?;
    Ok(out)
}
"#;

const GRPC_MAIN_CM: &str = r#"import std.ctx.ctx;
import std.grpc_ipc.grpc_wire;
import app.firewall;

enum RpcScopeErr {
    TimedOut,
    FrameErr,
}
impl Error for RpcScopeErr { code: "E_RPC", retryable: false, personal: false }

impl Convert[CtxErr, RpcScopeErr] for CtxErr {
    fn convert(self): RpcScopeErr { RpcScopeErr::TimedOut }
}

impl Convert[GrpcStatus, RpcScopeErr] for GrpcStatus {
    fn convert(self): RpcScopeErr { RpcScopeErr::FrameErr }
}

fn handle_rpc(ctx: borrow Context, id: Int, raw_ref: Str): Result[RpcScopeErr, Bytes] with Clock {
    with ds = ctx_timeout(ctx, 5000)? {
        let child = scope_ctx(ds);
        let _ = ctx_check(child)?;
        let rec = make_user_record(id, raw_ref);
        let dto = firewall_sanitize(rec);
        let frame = encode_safe_grpc_frame(dto)?;
        Ok(frame)
    }
}

pub fn main() with Clock {
    let bg = ctx_background();
    match handle_rpc(bg, 42, "acct-ref-9876") {
        Ok(frame) => {
            match grpc_frame_decode(frame, 0, 4096) {
                Ok(decoded) => {
                    let msg = slice(frame, decoded.msg_off, decoded.msg_len);
                    match str_from_bytes(msg) {
                        Ok(s) => print("grpc ok", s),
                        Err(_) => print("utf8 err"),
                    }
                },
                Err(_) => print("decode err"),
            }
        },
        Err(_) => print("rpc err"),
    }
}

test "grpc_service_smoke" {
    let bg = ctx_background();
    let r = handle_rpc(bg, 1, "cust-ref-1234");
    check r is Ok(_);
    match r {
        Ok(frame) => {
            let dec = grpc_frame_decode(frame, 0, 4096);
            check dec is Ok(_);
        },
        Err(_) => { check false; },
    }
}
"#;

const GRPC_PROTO: &str = r#"syntax = "proto3";
package service.v1;

message LookupRequest {
  int64 account_id = 1;
}

message LookupResponse {
  int64 account_id = 1;
  string masked_ref = 2;
  int32 status_code = 3;
}

service AccountService {
  rpc Lookup(LookupRequest) returns (LookupResponse);
}
"#;

const GRPC_README: &str = r#"# Caiman gRPC Service

Pure-Caiman gRPC wire framing (`std/grpc_ipc`) with `Context` deadline scopes (`std/ctx`)
and a `Classified[Str]` PII firewall boundary. Default bind target: `127.0.0.1:50051`.

Commands:
- `caiman proto check proto/service.proto`
- `caiman check --lint-deny app/main.cm`
- `caiman test --seed 42`
- `caiman build --release -o build/grpc_app app/main.cm`
"#;

const CLI_TOML: &str = r#"package = "cli_app"
layer = 3
depends = []
exposes = ["*"]
"#;

const CLI_MAIN_CM: &str = r#"enum CliErr {
    InvalidInput,
}
impl Error for CliErr { code: "E_CLI", retryable: false, personal: false }

pub fn compute_checksum(text: borrow Str): Result[CliErr, Int] {
    if len(text) == 0 {
        return Err(CliErr::InvalidInput);
    }
    Ok(str_hash64(text))
}

pub fn main() {
    match compute_checksum("caiman-cli") {
        Ok(h) => print("checksum", h),
        Err(_) => print("error: empty input"),
    }
}

test "cli_smoke" {
    check compute_checksum("hello") is Ok(_);
    check compute_checksum("") is Err(_);
}
"#;

const CLI_README: &str = r#"# Caiman CLI Application

Commands:
- `caiman check --lint-deny src/main.cm`
- `caiman test --seed 42`
- `caiman build --release -o build/cli_app src/main.cm`
"#;

const CLIB_TOML: &str = r#"package = "clib_pkg"
layer = 3
depends = []
exposes = ["*"]
"#;

const CLIB_LIB_CM: &str = r#"@export(symbol: "clib_add")
pub fn clib_add(a: Int, b: Int): Int {
    a + b
}

@export(symbol: "clib_hash_text")
pub fn clib_hash_text(s: borrow Str): Int {
    str_hash64(s)
}

pub fn main() {
    print(clib_add(20, 22));
}

test "clib_smoke" {
    check clib_add(10, 32) == 42;
    check clib_hash_text("abc") == clib_hash_text("abc");
}
"#;

const CLIB_README: &str = r#"# Caiman Freestanding C11 Library

Commands:
- `caiman check --lint-deny src/lib.cm`
- `caiman test --seed 42`
- `caiman build --release --emit-c-lib --out-dir build src/lib.cm`
"#;
