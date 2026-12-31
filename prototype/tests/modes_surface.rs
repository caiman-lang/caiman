//! Parameter-mode surface (docs/design/PARAM_MODE_DESIGN.md section 3): each `modes_N_ok_<what>_old.cm` program is the
//! old spelling of `modes_N_ok_<what>.cm`, the new spelling that starts with `// modes: new`. Both must run in the
//! interpreter with the same stdout and the same exit status. The C differential (`tests/diff_c.rs`, filter
//! `CAIMAN_DIFF_C_ONLY=modes_`) checks each new-spelling program against the interpreter.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// Every `modes_*_old.cm` file with its new-spelling partner, sorted by name.
fn pairs() -> Vec<(PathBuf, PathBuf)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut v: Vec<(PathBuf, PathBuf)> = fs::read_dir(&dir)
        .expect("program directory exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            name.starts_with("modes_") && name.ends_with("_old.cm")
        })
        .map(|old| {
            let new = PathBuf::from(old.to_string_lossy().replace("_old.cm", ".cm"));
            (old, new)
        })
        .collect();
    v.sort();
    v
}

/// The interpreter's stdout and exit code for one program.
fn run(src: &Path) -> (Vec<u8>, Option<i32>) {
    let name = src.file_name().expect("file name").to_string_lossy().to_string();
    let out = common::output_within(Command::new(BIN).arg(src), common::scaled(120), &format!("{name}: the interpreter"))
        .unwrap_or_else(|m| panic!("{m}"));
    (out.stdout, out.status.code())
}

#[test]
fn every_new_spelling_program_has_an_old_partner_and_back() {
    let found = pairs();
    assert!(found.len() >= 7, "expected at least 7 modes_*_old.cm pairs, found {}", found.len());
    for (old, new) in &found {
        assert!(new.exists(), "{} has no new-spelling partner {}", old.display(), new.display());
        let text = fs::read_to_string(new).expect("readable");
        assert!(
            text.lines().take_while(|l| l.starts_with("//")).any(|l| l.trim() == "// modes: new"),
            "{} must start with the `// modes: new` marker among its leading comment lines",
            new.display()
        );
        let old_text = fs::read_to_string(old).expect("readable");
        assert!(!old_text.contains("// modes: new"), "{} must not carry the marker", old.display());
    }
}

#[test]
fn new_and_old_spellings_run_to_the_same_stdout_and_exit_status() {
    for (old, new) in pairs() {
        let (old_out, old_code) = run(&old);
        let (new_out, new_code) = run(&new);
        assert_eq!(
            String::from_utf8_lossy(&new_out),
            String::from_utf8_lossy(&old_out),
            "{} stdout differs from {}",
            new.display(),
            old.display()
        );
        assert_eq!(new_code, old_code, "{} exit status differs from {}", new.display(), old.display());
        assert_eq!(new_code, Some(0), "{} must run to completion", new.display());
    }
}

fn compile_err(name: &str, src: &str) -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/modes_surface");
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    let out = common::output_within(Command::new(BIN).arg(&p), common::scaled(120), name)
        .unwrap_or_else(|m| panic!("{m}"));
    assert_ne!(out.status.code(), Some(0), "{name} unexpectedly succeeded");
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// B-1479: PM-3 diagnostic fixes from 322v FINDING 10:
/// 1. `E0106` hint never suggests invalid `own(x)` (channels, arena/resource borrows, `read`-default params match DECISIONS 118.71).
/// 2. `read` `x: unique dyn T` rejects counted `dyn T` and counted implementors (`322v` v23), while still accepting `unique dyn T`.
/// 3. `v31`/`v32` reject cleanly without formatting an empty trait name (`has no impl of `` `).
#[test]
fn b1479_pm3_diagnostics_and_read_unique_dyn() {
    // 1a. 322v v14 (`read` default `self`): suggests `write own self`, never `own(x)`.
    let v14 = "// modes: new\n\
trait W { fn wrap(self): Hold; }\n\
struct Circle { r: Int }\n\
struct Hold { c: Circle }\n\
impl W for Circle { fn wrap(self): Hold { Hold { c: self } } }\n\
pub fn main() { let c = Circle{r: 2}; let h = c.wrap(); print(h.c.r); }\n";
    let err_v14 = compile_err("b1479_v14", v14);
    assert!(err_v14.contains("error[E0106]:"), "{err_v14}");
    assert!(!err_v14.contains("write `own(x)` to convert"), "{err_v14}");
    assert!(err_v14.contains("write `own self`"), "{err_v14}");

    // 1b. 322v v27 & v29: `read` dyn to `own` dyn never suggests `write own(x) to convert`.
    let v27 = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
struct Hold { d: dyn Shape }\n\
fn keep(own d: dyn Shape): Hold { Hold { d: d } }\n\
fn via(d: dyn Shape): Hold { keep(d) }\n\
pub fn main() { let u: unique dyn Shape = Sq{side: 3, data: bytes_new(8)}; let h = via(u); print(h.d.area()); }\n";
    let err_v27 = compile_err("b1479_v27", v27);
    assert!(err_v27.contains("error[E0106]:"), "{err_v27}");
    assert!(!err_v27.contains("write `own(x)` to convert"), "{err_v27}");

    // 1c. Unique value sent to counted channel: E0106 never suggests `write own(x) to convert`.
    let chan_send = "unique type Item { n: Int }\n\
pub fn main() with Suspend {\n\
    let ch: Channel[Int] = channel(1, Block);\n\
    let it = Item { n: 1 };\n\
    discard send(ch, it);\n\
}\n";
    let err_chan = compile_err("b1479_chan_send", chan_send);
    assert!(err_chan.contains("error[E0106]:"), "{err_chan}");
    assert!(!err_chan.contains("own(x)"), "{err_chan}");

    // 2. 322v v23: a `read` `x: unique dyn T` rejects counted `dyn` and counted implementor, and forwarding counted `read` dyn.
    let v23 = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
fn f(x: unique dyn Shape): Int { x.area() }\n\
pub fn main() { let c: dyn Shape = Circle{r: 2}; print(f(c)); }\n";
    let err_v23 = compile_err("b1479_v23", v23);
    assert!(err_v23.contains("error[E0601]:"), "{err_v23}");

    let v23_fwd = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
fn f(x: unique dyn Shape): Int { x.area() }\n\
fn g(c: dyn Shape): Int { f(c) }\n\
pub fn main() { let c: dyn Shape = Circle{r: 2}; print(g(c)); }\n";
    let err_v23_fwd = compile_err("b1479_v23_fwd", v23_fwd);
    assert!(err_v23_fwd.contains("error[E0601]:"), "{err_v23_fwd}");

    let v23_lit = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
fn f(x: unique dyn Shape): Int { x.area() }\n\
pub fn main() { print(f(Circle{r: 2})); }\n";
    let err_v23_lit = compile_err("b1479_v23_lit", v23_lit);
    assert!(err_v23_lit.contains("error[E0601]:"), "{err_v23_lit}");

    // 2b. Trait/impl method (`u.take(c)`), `dyn` method (`du.take(c)`), and bound generic (`use_t(u, c)` / `T::take(c)`)
    // also reject counted `dyn Shape`, while accepting `unique dyn Shape` across interp, MIR, and C.
    let trait_hdr = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
sealed trait Use { fn take(self, x: unique dyn Shape): Int; }\n\
struct U { k: Int }\n\
impl Use for U { fn take(self, x: unique dyn Shape): Int { self.k + x.area() } }\n";
    let impl_counted = format!(
        "{trait_hdr}pub fn main() {{ let u = U {{ k: 1 }}; let c: dyn Shape = Circle {{ r: 2 }}; print(u.take(c)); }}\n"
    );
    let err_impl = compile_err("b1479_impl_method_counted", &impl_counted);
    assert!(err_impl.contains("error[E0601]:"), "{err_impl}");

    let dyn_counted = format!(
        "{trait_hdr}pub fn main() {{ let du: dyn Use = U {{ k: 1 }}; let c: dyn Shape = Circle {{ r: 2 }}; print(du.take(c)); }}\n"
    );
    let err_dyn = compile_err("b1479_dyn_method_counted", &dyn_counted);
    assert!(err_dyn.contains("error[E0601]:"), "{err_dyn}");

    let generic_counted = format!(
        "{trait_hdr}fn call_t[T: Use](t: T, x: dyn Shape): Int {{ t.take(x) }}\n\
pub fn main() {{ let u = U {{ k: 1 }}; let c: dyn Shape = Circle {{ r: 2 }}; print(call_t(u, c)); }}\n"
    );
    let err_gen = compile_err("b1479_generic_method_counted", &generic_counted);
    assert!(err_gen.contains("error[E0601]:"), "{err_gen}");

    let static_trait_hdr = "// modes: new\n\
sealed trait Shape { fn area(self): Int; }\n\
unique type Sq { side: Int, data: Bytes }\n\
struct Circle { r: Int }\n\
impl Shape for Sq { fn area(self): Int { self.side } }\n\
impl Shape for Circle { fn area(self): Int { self.r } }\n\
trait Pick { fn take(x: unique dyn Shape): Int; }\n\
struct P { k: Int }\n\
impl Pick for P { fn take(x: unique dyn Shape): Int { x.area() } }\n";
    let static_counted = format!(
        "{static_trait_hdr}fn go[T: Pick](x: dyn Shape): Int {{ T::take(x) }}\n\
pub fn main() {{ let c: dyn Shape = Circle {{ r: 2 }}; print(go[P](c)); }}\n"
    );
    let err_static = compile_err("b1479_static_call_counted", &static_counted);
    assert!(err_static.contains("error[E0601]:"), "{err_static}");

    let methods_ok = format!(
        "{trait_hdr}fn call_u[T: Use](t: T, x: unique dyn Shape): Int {{ t.take(x) }}\n\
pub fn main() {{\n\
    let u = U {{ k: 1 }};\n\
    let s: unique dyn Shape = Sq {{ side: 4, data: bytes_new(2) }};\n\
    print(u.take(s));\n\
    let du: dyn Use = U {{ k: 10 }};\n\
    print(du.take(s));\n\
    print(call_u(u, s));\n\
}}\n"
    );
    run_all_engines("b1479_methods_unique_ok", &methods_ok, "5\n14\n5\n");

    // Positive control: `pm3b_g2_unique_dyn_reads` still compiles and runs on interpreter, MIR, and C.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs/pm3b_g2_unique_dyn_reads.cm");
    for flag in [None, Some("--run-mir"), Some("--run-c")] {
        let mut cmd = Command::new(BIN);
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let out = common::output_within(cmd.arg(&dir), common::scaled(120), "b1479_pm3b_g2")
            .unwrap_or_else(|m| panic!("{m}"));
        assert_eq!(out.status.code(), Some(0), "{flag:?}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "3\n3\n", "{flag:?}");
    }

    // 3. 322v v31 & v32: E0601 never formats an empty trait name (`has no impl of ```).
    let v31 = "// modes: new\n\
fn b[T](own y: T): Int { 1 }\n\
fn a[T](x: T): Int { b(x) }\n\
pub fn main() { let s = bytes_new(3); print(a(s)); print(bytes_len(s)); }\n";
    let v32 = "// modes: new\n\
fn keep[T](own y: T): T { y }\n\
fn a[T](x: T): Int { let z = keep(x); 1 }\n\
pub fn main() { let s = bytes_new(3); print(a(s)); print(bytes_len(s)); }\n";
    for (name, src) in [("b1479_v31", v31), ("b1479_v32", v32)] {
        let err = compile_err(name, src);
        assert!(err.contains("error[E0601]:"), "{name}: {err}");
        assert!(!err.contains("``") && !err.contains("impl of ``"), "{name}: {err}");
    }
}

fn run_all_engines(name: &str, src: &str, want_stdout: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/modes_surface");
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    for flag in [None, Some("--run-mir"), Some("--run-c")] {
        let mut cmd = Command::new(BIN);
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let out = common::output_within(cmd.arg(&p), common::scaled(120), name)
            .unwrap_or_else(|m| panic!("{m}"));
        assert_eq!(out.status.code(), Some(0), "{name} ({flag:?}): {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), want_stdout, "{name} ({flag:?})");
    }
}

/// B-1478 (322c FINDING 322c-2): `?` and direct `convert(x)` resolve `impl Convert[From, To]` on
/// `unique` error types, missing impls still fail with `E0503`, and `std.io` `convert(e)` compiles.
#[test]
fn b1478_unique_error_convert() {
    let c03 = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { if n % 2 == 0 { Err(Boom{b: bytes_new(n + 1)}) } else { Ok(n) } }\n\
impl Convert[Boom, Wrap] for Boom { fn convert(own self): Wrap { Wrap{w: self} } }\n\
fn g(n: Int): Result[Wrap, Int] { let v = boom(n)?; Ok(v * 10) }\n\
pub fn main() {\n\
    var i = 0;\n\
    var t = 0;\n\
    while i < 100 {\n\
        match g(i) { Ok(v) => { t = t + v; }, Err(e) => { let Wrap { w } = e; let Boom { b } = w; t = t + bytes_len(b); } }\n\
        i = i + 1;\n\
    }\n\
    print(t);\n\
}\n";
    run_all_engines("b1478_c03", c03, "27500\n");

    let c04u = "unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { if n % 2 == 0 { Err(Boom{b: bytes_new(n + 1)}) } else { Ok(n) } }\n\
impl Convert[Boom, Wrap] for Boom { fn convert(self): Wrap { Wrap{w: self} } }\n\
fn g(n: Int): Result[Wrap, Int] { let v = boom(n)?; Ok(v * 10) }\n\
pub fn main() { match g(4) { Ok(v) => print(v), Err(e) => { let Wrap { w } = e; let Boom { b } = w; print(bytes_len(b)); } } }\n";
    run_all_engines("b1478_c04u", c04u, "5\n");

    let c06b = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
impl Convert[Boom, Wrap] for Boom { fn convert(own self): Wrap { Wrap{w: self} } }\n\
pub fn main() {\n\
    let x = Boom{b: bytes_new(3)};\n\
    let wr: Wrap = convert(x);\n\
    let Wrap { w } = wr;\n\
    let Boom { b } = w;\n\
    print(bytes_len(b));\n\
}\n";
    run_all_engines("b1478_c06b", c06b, "3\n");

    let c06 = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
impl Convert[Boom, Wrap] for Boom { fn convert(own self): Wrap { Wrap{w: self} } }\n\
pub fn main() {\n\
    let x = Boom{b: bytes_new(3)};\n\
    let wr: Wrap = convert(x);\n\
    print(bytes_len(x.b));\n\
    let Wrap { w } = wr;\n\
    let Boom { b } = w;\n\
    print(bytes_len(b));\n\
}\n";
    let err_c06 = compile_err("b1478_c06", c06);
    assert!(err_c06.contains("error[E0102]:"), "{err_c06}");

    let c07 = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { if n % 2 == 0 { Err(Boom{b: bytes_new(n + 1)}) } else { Ok(n) } }\n\
impl Convert[Boom, Wrap] for Boom { fn convert(own self): Wrap { Wrap{w: self} } }\n\
fn g(n: Int): Result[Wrap, Int] {\n\
    let r = boom(n);\n\
    let v = r?;\n\
    match r { Ok(k) => print(k), Err(e) => { let Boom { b } = e; print(bytes_len(b)); } }\n\
    Ok(v)\n\
}\n\
pub fn main() { match g(3) { Ok(v) => print(v), Err(e) => { let Wrap { w } = e; let Boom { b } = w; print(bytes_len(b)); } } }\n";
    let err_c07 = compile_err("b1478_c07", c07);
    assert!(err_c07.contains("error[E0102]:"), "{err_c07}");
    assert!(!err_c07.contains("E0503"), "{err_c07}");

    let c08 = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { if n % 2 == 0 { Err(Boom{b: bytes_new(n + 1)}) } else { Ok(n) } }\n\
enum Gone { Yes(Int) }\n\
impl Error for Gone { code: \"E_G\", retryable: false, personal: false }\n\
impl Convert[Boom, Gone] for Boom { fn convert(own self): Gone { Gone::Yes(7) } }\n\
fn g(n: Int): Result[Gone, Int] { let v = boom(n)?; Ok(v) }\n\
pub fn main() { var i = 0; var t = 0; while i < 50 { match g(i) { Ok(v) => { t = t + v; }, Err(e) => match e { Gone::Yes(k) => { t = t + k; } } } i = i + 1; } print(t); }\n";
    run_all_engines("b1478_c08", c08, "800\n");

    let c09 = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { if n % 2 == 0 { Err(Boom{b: bytes_new(n + 1)}) } else { Ok(n) } }\n\
unique type Out { r: Bytes }\n\
impl Error for Out { code: \"E_R\", retryable: false, personal: false }\n\
impl Convert[Boom, Out] for Boom { fn convert(own self): Out { let Boom { b } = self; Out{r: b} } }\n\
fn g(n: Int): Result[Out, Int] { let v = boom(n)?; Ok(v) }\n\
pub fn main() { match g(6) { Ok(v) => print(v), Err(e) => { let Out { r } = e; print(bytes_len(r)); } } match g(5) { Ok(v) => print(v), Err(e) => { let Out { r } = e; print(bytes_len(r)); } } }\n";
    run_all_engines("b1478_c09", c09, "7\n5\n");

    // Negative control: unique error without Convert still fails with E0503.
    let no_impl = "// modes: new\n\
unique type Boom { b: Bytes }\n\
impl Error for Boom { code: \"E_BOOM\", retryable: false, personal: false }\n\
unique type Wrap { w: Boom }\n\
impl Error for Wrap { code: \"E_W\", retryable: false, personal: false }\n\
fn boom(n: Int): Result[Boom, Int] { Err(Boom{b: bytes_new(n)}) }\n\
fn g(n: Int): Result[Wrap, Int] { let v = boom(n)?; Ok(v) }\n\
pub fn main() { discard g(1); }\n";
    let err_no_impl = compile_err("b1478_no_impl", no_impl);
    assert!(err_no_impl.contains("error[E0503]:"), "{err_no_impl}");

    // std/io.cm: direct `let c: IoCause = convert(e)` compiles and runs cleanly.
    let std_io = "import std.io;\n\
fn check_err(e: IoError): Int {\n\
    let c: IoCause = convert(e);\n\
    match c { IoCause::NotFound => 1, _ => 0 }\n\
}\n\
pub fn main() { print(check_err(IoError::NotFound)); }\n";
    run_all_engines("b1478_std_io", std_io, "1\n");
}
