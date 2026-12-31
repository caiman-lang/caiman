//! 100-case golden completion & synthesis corpus for `ide_complete.rs` and `fix_snippets.rs`.
//!
//! Covers:
//! - Next-missing enum variants in `match` and `is` with snake_case payload binder snippets
//! - Expected-type `Enum::Variant` completion in `let`, `return`, call args, and `==`
//! - Linear resource closers ranked #1 (`close`, `commit`, `rollback`)
//! - Strict `E0706` opaque type field hiding + opaque-safe accessor elevation
//! - Mode (`let -> var`) and effect (`adds with ...`) adaptation badges + `additional_edits`
//! - UFCS package function discovery & rewrite (with automatic in-scope `Context` injection)
//! - Struct literal unfilled-field ranking
//! - Deterministic `fix --fill-match` and `fix --fill-struct`

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
static SEQ: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "caiman_ide_golden_{}_{}_{}",
        label,
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_complete_stdin(file_arg: &str, line: u32, col: u16, src: &str) -> String {
    let loc = format!("{}:{}:{}", file_arg, line, col);
    let mut child = Command::new(BIN)
        .args(["complete", &loc, "--json", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn complete");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "complete {} failed: {}",
        loc,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_complete_file(path: &Path, line: u32, col: u16) -> String {
    let loc = format!("{}:{}:{}", path.display(), line, col);
    let out = Command::new(BIN)
        .args(["complete", &loc, "--json"])
        .output()
        .expect("run complete on file");
    assert!(
        out.status.success(),
        "complete {} failed: {}",
        loc,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_fix(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN)
        .arg("fix")
        .args(args)
        .output()
        .expect("run fix");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Extracts top-level item labels in ranked order from `complete --json` output.
fn extract_labels(json: &str) -> Vec<String> {
    let mut labels = Vec::new();
    let mut rest = json;
    while let Some(pos) = rest.find("{\"label\": \"") {
        let after = &rest[pos + 11..];
        if let Some(end) = after.find('"') {
            labels.push(after[..end].to_string());
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    labels
}

#[test]
fn golden_corpus_100_cases() {
    let mut passed = 0usize;

    let pay_enum = concat!(
        "struct AuthCode { code: Int }\n",
        "struct Money128 { cents: Int }\n",
        "struct ReceiptId { id: Int }\n",
        "struct ReasonCode { why: Int }\n",
        "enum PaymentState {\n",
        "    Created,\n",
        "    Authorized(AuthCode, Money128),\n",
        "    Captured(ReceiptId),\n",
        "    Refunded(ReasonCode),\n",
        "}\n",
    );

    // Cases 1..=20: Next-missing enum variants in match with binder snippets & batch fill
    {
        // Case 1: 0 arms covered -> Created is #1
        let src = format!(
            "{}fn handle(s: PaymentState): Int {{\n    match s {{\n        \n    }}\n}}\n",
            pay_enum
        );
        let j = run_complete_stdin("-", 13, 9, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "PaymentState::Created", "case 1: {labels:?}");
        passed += 1;

        // Case 2: Created covered -> Authorized is #1 with snake_case payload binders
        let src = format!(
            "{}fn handle(s: PaymentState): Int {{\n    match s {{\n        PaymentState::Created => 0,\n        \n    }}\n}}\n",
            pay_enum
        );
        let j = run_complete_stdin("-", 14, 9, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "PaymentState::Authorized", "case 2: {labels:?}");
        assert!(j.contains("PaymentState::Authorized(auth_code, money128) => $0,"));
        passed += 1;

        // Case 3: Authorized is #1, Captured is #2, Refunded is #3, batch is #4
        assert_eq!(labels[1], "PaymentState::Captured");
        assert_eq!(labels[2], "PaymentState::Refunded");
        assert!(labels[3].contains("[Fill all 3 remaining PaymentState arms]"));
        passed += 1;

        // Case 4: Already covered variant is demoted to bottom with badge
        assert_eq!(labels.last().unwrap(), "PaymentState::Created");
        assert!(j.contains("already matched"));
        passed += 1;

        // Case 5: Created + Authorized covered -> Captured is #1
        let src = format!(
            "{}fn handle(s: PaymentState): Int {{\n    match s {{\n        PaymentState::Created => 0,\n        PaymentState::Authorized(a, m) => 1,\n        \n    }}\n}}\n",
            pay_enum
        );
        let j = run_complete_stdin("-", 15, 9, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "PaymentState::Captured");
        assert!(j.contains("PaymentState::Captured(receipt_id) => $0,"));
        passed += 1;

        // Case 6: 3 arms covered -> Refunded is #1
        let src = format!(
            "{}fn handle(s: PaymentState): Int {{\n    match s {{\n        PaymentState::Created => 0,\n        PaymentState::Authorized(a, m) => 1,\n        PaymentState::Captured(r) => 2,\n        \n    }}\n}}\n",
            pay_enum
        );
        let j = run_complete_stdin("-", 16, 9, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "PaymentState::Refunded");
        assert!(j.contains("PaymentState::Refunded(reason_code) => $0,"));
        passed += 1;

        // Cases 7..=12: Multi-payload deduplication & primitive binder naming
        let prim_enum = concat!(
            "enum Packet {\n",
            "    Header(Int, Int, Str),\n",
            "    Data(Bytes, Bool),\n",
            "    Eof,\n",
            "}\n",
        );
        let src = format!(
            "{}fn p(pkt: Packet): Int {{\n    match pkt {{\n        \n    }}\n}}\n",
            prim_enum
        );
        let j = run_complete_stdin("-", 8, 9, &src);
        assert!(j.contains("Packet::Header(n, n_2, s) => $0,"), "{j}");
        passed += 1;
        assert!(j.contains("Packet::Data(buf, flag) => $0,"), "{j}");
        passed += 1;
        assert!(j.contains("Packet::Eof => $0,"), "{j}");
        passed += 1;
        assert!(j.contains("[Fill all 3 remaining Packet arms]"), "{j}");
        passed += 1;

        // Case 11: Header covered -> Data #1
        let src = format!(
            "{}fn p(pkt: Packet): Int {{\n    match pkt {{\n        Packet::Header(a, b, c) => 1,\n        \n    }}\n}}\n",
            prim_enum
        );
        let j = run_complete_stdin("-", 9, 9, &src);
        assert_eq!(extract_labels(&j)[0], "Packet::Data");
        passed += 1;

        // Case 12: Partial typing `Packet::E` filters cleanly
        let src = format!(
            "{}fn p(pkt: Packet): Int {{\n    match pkt {{\n        Packet::Header(a, b, c) => 1,\n        Packet::E\n    }}\n}}\n",
            prim_enum
        );
        let j = run_complete_stdin("-", 9, 18, &src);
        assert_eq!(extract_labels(&j)[0], "Packet::Eof");
        passed += 1;

        // Cases 13..=16: Option[T] & Result[E, T] match variants
        let src = "fn f(o: Option[Int]): Int {\n    match o {\n        \n    }\n}\n";
        let j = run_complete_stdin("-", 3, 9, src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "Some");
        assert_eq!(labels[1], "None");
        passed += 1;

        let src = "fn f(o: Option[Int]): Int {\n    match o {\n        Some(v) => v,\n        \n    }\n}\n";
        let j = run_complete_stdin("-", 4, 9, src);
        assert_eq!(extract_labels(&j)[0], "None");
        passed += 1;

        let src = "enum MyErr { Timeout, BadInput }\nimpl Error for MyErr { code: \"E_MY\", retryable: true, personal: false }\nfn f(r: Result[MyErr, Int]): Int {\n    match r {\n        Ok(v) => v,\n        \n    }\n}\n";
        let j = run_complete_stdin("-", 6, 9, src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "Err");
        passed += 1;
        assert!(labels.contains(&"Err(MyErr::Timeout)".to_string()));
        assert!(labels.contains(&"Err(MyErr::BadInput)".to_string()));
        passed += 1;

        // Cases 17..=20: Foreign impl Error enum catch-all E0506 reminder
        let dir = scratch_dir("foreign_err");
        fs::write(
            dir.join("caiman.toml"),
            "package = \"app\"\nlayer = 2\ndepends = [\"errpkg\"]\n",
        )
        .unwrap();
        let pkg_dir = dir.join("errpkg");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("caiman.toml"),
            "package = \"errpkg\"\nlayer = 1\nexposes = [\"*\"]\n",
        )
        .unwrap();
        fs::write(
            pkg_dir.join("errs.cm"),
            "enum RemoteErr { Down, Auth }\nimpl Error for RemoteErr { code: \"E_REM\", retryable: false, personal: false }\n",
        )
        .unwrap();
        let main_cm = dir.join("main.cm");
        let main_src = "import errpkg.errs;\nfn handle(e: RemoteErr): Int {\n    match e {\n        RemoteErr::Down => 1,\n        \n    }\n}\n";
        fs::write(&main_cm, main_src).unwrap();
        let j = run_complete_file(&main_cm, 5, 9);
        assert!(j.contains("RemoteErr::Auth"), "{j}");
        passed += 1;
        assert!(j.contains("E0506 foreign error"), "{j}");
        passed += 1;
        assert!(j.contains("_ => $0,"), "{j}");
        passed += 1;
        // Nested Result[RemoteErr, Int] inside match also reminds Err(_)
        let main_src2 = "import errpkg.errs;\nfn handle(r: Result[RemoteErr, Int]): Int {\n    match r {\n        Ok(v) => v,\n        \n    }\n}\n";
        fs::write(&main_cm, main_src2).unwrap();
        let j2 = run_complete_file(&main_cm, 5, 9);
        assert!(j2.contains("Err(_) => $0,"), "{j2}");
        passed += 1;
        let _ = fs::remove_dir_all(&dir);
    }

    // Cases 21..=35: `is` patterns & expected-type Enum::Variant completions
    {
        let base = "enum JobState { Queued, Running(Int), Done(Str) }\n";
        // Case 21..=23: `is` hole
        let src = format!(
            "{}fn check_job(s: JobState): Bool {{\n    if s is \n}}\n",
            base
        );
        let j = run_complete_stdin("-", 3, 13, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "JobState::Queued");
        passed += 1;
        assert!(j.contains("JobState::Running(n)"));
        assert!(!j.contains("=> $0"), "is pattern should not insert =>");
        passed += 1;
        assert!(j.contains("JobState::Done(s)"));
        passed += 1;

        // Case 24..=25: `is not`
        let src = format!(
            "{}fn check_job(s: JobState): Bool {{\n    if s is not \n}}\n",
            base
        );
        let j = run_complete_stdin("-", 3, 17, &src);
        assert_eq!(extract_labels(&j)[0], "JobState::Queued");
        passed += 1;
        assert_eq!(extract_labels(&j)[1], "JobState::Running");
        passed += 1;

        // Case 26..=27: `let st: JobState = <CURSOR>`
        let src = format!("{}fn mk() {{\n    let st: JobState = \n}}\n", base);
        let j = run_complete_stdin("-", 3, 24, &src);
        assert_eq!(extract_labels(&j)[0], "JobState::Queued");
        passed += 1;
        assert!(j.contains("JobState::Running($1)"));
        passed += 1;

        // Case 28..=29: `return <CURSOR>`
        let src = format!("{}fn mk(): JobState {{\n    return \n}}\n", base);
        let j = run_complete_stdin("-", 3, 12, &src);
        assert_eq!(extract_labels(&j)[0], "JobState::Queued");
        passed += 1;
        assert_eq!(extract_labels(&j)[2], "JobState::Done");
        passed += 1;

        // Case 30..=31: call arg expected type `set_job(1, <CURSOR>)`
        let src = format!(
            "{}fn set_job(id: Int, st: JobState) {{}}\nfn run() {{\n    set_job(1, )\n}}\n",
            base
        );
        let j = run_complete_stdin("-", 4, 16, &src);
        assert_eq!(extract_labels(&j)[0], "JobState::Queued");
        passed += 1;
        assert_eq!(extract_labels(&j)[1], "JobState::Running");
        passed += 1;

        // Case 32..=33: binary equality `if st == <CURSOR>`
        let src = format!(
            "{}fn is_q(st: JobState): Bool {{\n    st == \n}}\n",
            base
        );
        let j = run_complete_stdin("-", 3, 11, &src);
        assert_eq!(extract_labels(&j)[0], "JobState::Queued");
        passed += 1;
        assert_eq!(extract_labels(&j)[2], "JobState::Done");
        passed += 1;

        // Case 34..=35: path hole `JobState::` and partial `JobState::Ru`
        let src = format!("{}fn mk(): JobState {{\n    JobState::\n}}\n", base);
        let j = run_complete_stdin("-", 3, 15, &src);
        assert_eq!(extract_labels(&j), vec!["Queued", "Running", "Done"]);
        passed += 1;
        let src2 = format!("{}fn mk(): JobState {{\n    JobState::Ru\n}}\n", base);
        let j2 = run_complete_stdin("-", 3, 17, &src2);
        assert_eq!(extract_labels(&j2), vec!["Running"]);
        passed += 1;
    }

    // Cases 36..=45: Linear resource closers ranked #1
    {
        let res_src = concat!(
            "enum DbErr { Closed }\n",
            "impl Error for DbErr { code: \"E_DB\", retryable: false, personal: false }\n",
            "trait TxOps {\n",
            "    fn commit(self): Result[DbErr, Unit];\n",
            "    fn rollback(self): Result[DbErr, Unit];\n",
            "}\n",
            "resource type PgTx closes DbErr {\n",
            "    id: Int,\n",
            "    on_unwind(self) { discard self.close(); }\n",
            "}\n",
            "impl TxOps for PgTx {\n",
            "    fn commit(self): Result[DbErr, Unit] { self.close() }\n",
            "    fn rollback(self): Result[DbErr, Unit] { self.close() }\n",
            "}\n",
            "fn work(tx: PgTx): Result[DbErr, Unit] {\n",
            "    tx.\n",
            "    Ok(())\n",
            "}\n",
        );
        let j = run_complete_stdin("-", 16, 8, res_src);
        let labels = extract_labels(&j);
        assert_eq!(labels[0], "close", "case 36: {labels:?}");
        passed += 1;
        assert!(labels.contains(&"commit".to_string()));
        passed += 1;
        assert!(labels.contains(&"rollback".to_string()));
        passed += 1;
        assert!(j.contains("must-close linear resource"));
        passed += 1;

        // Case 40..=42: Host linear resources File, Conn, Listener
        for (idx, call) in [
            "file_open_read(\"a\")?",
            "tcp_connect(\"127.0.0.1\", 8080)?",
            "tcp_listen(8080)?",
        ]
        .iter()
        .enumerate()
        {
            let s = format!(
                "fn run(): Result[IoError, Unit] with Disk, Net, Suspend {{\n    let h = {};\n    h.\n    Ok(())\n}}\n",
                call
            );
            let j = run_complete_stdin("-", 3, 7, &s);
            assert_eq!(extract_labels(&j)[0], "close", "host res {idx}");
            assert!(j.contains("LinearAction"));
            passed += 1;
        }

        // Case 43: Already closed resource does NOT emit LinearAction tier 1
        let closed_src = concat!(
            "enum DbErr { Closed }\n",
            "impl Error for DbErr { code: \"E_DB\", retryable: false, personal: false }\n",
            "resource type PgTx closes DbErr {\n",
            "    id: Int,\n",
            "    on_unwind(self) { discard self.close(); }\n",
            "}\n",
            "fn work(tx: PgTx): Result[DbErr, Unit] {\n",
            "    discard tx.close();\n",
            "    tx.\n",
            "    Ok(())\n",
            "}\n",
        );
        let j = run_complete_stdin("-", 9, 8, closed_src);
        assert!(!j.contains("LinearAction"), "{j}");
        passed += 1;

        // Case 44..=45: Handle.join() & Sender.clone() / Cell.get()+set()
        let h_src = "fn child(): Int = 1;\npub fn main() {\n    let h = spawn child();\n    h.\n}\n";
        let j = run_complete_stdin("-", 4, 7, h_src);
        assert_eq!(extract_labels(&j)[0], "join");
        assert!(j.contains("adds with Suspend"));
        passed += 1;

        let c_src = "struct Box { cell: Cell[Int] }\nfn f(c: Cell[Int]) {\n    c.\n}\n";
        let j = run_complete_stdin("-", 3, 7, c_src);
        let labels = extract_labels(&j);
        assert!(labels.contains(&"get".to_string()) && labels.contains(&"set".to_string()));
        passed += 1;
    }

    // Cases 46..=55: Opaque E0706 boundary enforcement & Classified PII
    {
        let dir = scratch_dir("opaque_e0706");
        let vault_dir = dir.join("vault");
        let app_dir = dir.join("app");
        fs::create_dir_all(&vault_dir).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        fs::write(
            vault_dir.join("caiman.toml"),
            concat!(
                "package = \"vault\"\n",
                "layer = 1\n",
                "exposes = [\"*\"]\n",
                "opaque = [\"Account\"]\n",
                "aggregates = [\"Ledger\"]\n",
                "classified_fields = [\"pan\"]\n",
            ),
        )
        .unwrap();
        let vault_cm = vault_dir.join("account.cm");
        fs::write(
            &vault_cm,
            concat!(
                "struct Account { balance_cents: Int, secret_salt: Int }\n",
                "struct Ledger { internal_seq: Int }\n",
                "struct Card { pan: Str }\n",
                "fn account_balance(a: borrow Account): Int { a.balance_cents }\n",
                "fn account_deposit(a: borrow Account, amt: Int): Account { Account { balance_cents: a.balance_cents + amt, secret_salt: a.secret_salt } }\n",
                "fn same_pkg(a: Account): Int {\n    a.\n}\n",
            ),
        )
        .unwrap();

        fs::write(
            app_dir.join("caiman.toml"),
            "package = \"app\"\nlayer = 2\ndepends = [\"vault\"]\n",
        )
        .unwrap();
        let app_cm = app_dir.join("main.cm");
        fs::write(
            &app_cm,
            concat!(
                "import vault.account;\n",
                "fn use_acct(a: Account): Int {\n",
                "    a.\n",
                "}\n",
                "fn make_ledger(): Ledger {\n",
                "    Ledger { }\n",
                "}\n",
                "fn use_card(c: Card): Str {\n",
                "    c.\n",
                "}\n",
            ),
        )
        .unwrap();

        // Cases 46..=49: External package MUST hide private fields of opaque Account
        let j = run_complete_file(&app_cm, 3, 7);
        assert!(!j.contains("balance_cents"), "private field leaked: {j}");
        passed += 1;
        assert!(!j.contains("secret_salt"), "private field leaked: {j}");
        passed += 1;
        assert!(j.contains("account_balance"), "expected opaque accessor: {j}");
        assert!(j.contains("opaque-safe accessor"), "{j}");
        passed += 1;
        assert!(j.contains("account_deposit"), "{j}");
        passed += 1;

        // Cases 50..=51: External package MUST hide fields of aggregate Ledger in struct literal
        let j_led = run_complete_file(&app_cm, 6, 14);
        assert!(!j_led.contains("internal_seq"), "aggregate field leaked: {j_led}");
        passed += 1;
        assert!(j_led.contains("opaque"), "{j_led}");
        passed += 1;

        // Cases 52..=53: Same package CAN see Account fields
        let j_same = run_complete_file(&vault_cm, 7, 7);
        assert!(j_same.contains("balance_cents"), "{j_same}");
        passed += 1;
        assert!(j_same.contains("secret_salt"), "{j_same}");
        passed += 1;

        // Cases 54..=55: Classified PII badge on `classified_fields` and `Classified[Str]`
        let j_card = run_complete_file(&app_cm, 9, 7);
        assert!(j_card.contains("Classified PII"), "{j_card}");
        passed += 1;
        let cls_src = "fn show(secret: Classified[Str]) {\n    \n}\n";
        let j_cls = run_complete_stdin("-", 2, 5, cls_src);
        assert!(j_cls.contains("Classified PII"), "{j_cls}");
        passed += 1;

        let _ = fs::remove_dir_all(&dir);
    }

    // Cases 56..=68: Mode (`let -> var`) and effect (`adds with ...`) adaptation
    {
        // Cases 56..=59: UFCS `requires var` rewrites `let` -> `var`
        let src = "fn run() {\n    let v = vec_fill(2, 0);\n    v.\n}\n";
        let j = run_complete_stdin("-", 3, 7, src);
        assert!(j.contains("requires var"), "{j}");
        passed += 1;
        let let_b = src.find("let v").unwrap();
        let patch = format!(
            "{{\"start_byte\": {}, \"end_byte\": {}, \"new_text\": \"var\"}}",
            let_b,
            let_b + 3
        );
        assert!(j.contains(&patch), "{j}");
        passed += 1;

        let b_src = "fn run() {\n    let b = bytes_new(8);\n    b.\n}\n";
        let jb = run_complete_stdin("-", 3, 7, b_src);
        assert!(jb.contains("bytes_clear"));
        assert!(jb.contains("requires var"));
        passed += 1;

        // Already `var` -> NO `requires var`
        let var_src = "fn run() {\n    var v = vec_fill(2, 0);\n    v.\n}\n";
        let jv = run_complete_stdin("-", 3, 7, var_src);
        assert!(!jv.contains("requires var"), "{jv}");
        passed += 1;

        // Cases 60..=64: Trait method `requires var` + `adds with`
        let tr_src = concat!(
            "trait Accum {\n",
            "    fn add_val(var self, n: Int);\n",
            "    fn flush(self) with Net;\n",
            "}\n",
            "struct Acc { sum: Int }\n",
            "impl Accum for Acc {\n",
            "    fn add_val(var self, n: Int) { }\n",
            "    fn flush(self) with Net { net_call(\"x\"); }\n",
            "}\n",
            "pub fn use_acc() {\n",
            "    let a = Acc { sum: 0 };\n",
            "    a.\n",
            "}\n",
        );
        let jt = run_complete_stdin("-", 12, 7, tr_src);
        assert!(jt.contains("add_val"), "{jt}");
        passed += 1;
        assert!(jt.contains("requires var"), "{jt}");
        passed += 1;
        assert!(jt.contains("flush"), "{jt}");
        passed += 1;
        assert!(jt.contains("adds with Net"), "{jt}");
        passed += 1;
        assert!(jt.contains("\"new_text\": \" with Net\""), "{jt}");
        passed += 1;

        // Cases 65..=68: Existing `with Clock` gets `, Net` appended; existing `with Net` does not
        let tr_src2 = tr_src.replace("pub fn use_acc() {", "pub fn use_acc() with Clock {");
        let jt2 = run_complete_stdin("-", 12, 7, &tr_src2);
        assert!(jt2.contains("\"new_text\": \", Net\""), "{jt2}");
        passed += 1;
        assert!(jt2.contains("adds with Net"), "{jt2}");
        passed += 1;

        let tr_src3 = tr_src.replace("pub fn use_acc() {", "pub fn use_acc() with Net {");
        let jt3 = run_complete_stdin("-", 12, 7, &tr_src3);
        assert!(!jt3.contains("adds with Net"), "{jt3}");
        passed += 1;

        // Mode-aware UFCS function on user struct
        let ufcs_var = concat!(
            "struct Buf { n: Int }\n",
            "fn reset_buf(b: var Buf) {}\n",
            "fn go() {\n    let b = Buf { n: 1 };\n    b.\n}\n",
        );
        let ju = run_complete_stdin("-", 5, 7, ufcs_var);
        assert!(ju.contains("reset_buf") && ju.contains("requires var"), "{ju}");
        passed += 1;
    }

    // Cases 69..=80: UFCS rewrite & Context injection
    {
        let dir = scratch_dir("ufcs");
        let mod_cm = dir.join("pg.cm");
        fs::write(
            &mod_cm,
            concat!(
                "struct Context { id: Int }\n",
                "struct PgConn { fd: Int }\n",
                "fn pg_ping(c: borrow PgConn): Int { c.fd }\n",
                "fn pg_query_ctx(ctx: borrow Context, c: borrow PgConn, sql: Str): Int with Net { c.fd }\n",
            ),
        )
        .unwrap();
        let app_cm = dir.join("app.cm");
        let app_src = concat!(
            "import pg;\n",
            "pub fn run(ctx: borrow Context, conn: borrow PgConn): Int {\n",
            "    conn.\n",
            "}\n",
        );
        fs::write(&app_cm, app_src).unwrap();
        let j = run_complete_file(&app_cm, 3, 10);
        assert!(j.contains("pg_ping"), "{j}");
        passed += 1;
        assert!(j.contains("\"insert_text\": \"pg_ping(conn)\""), "{j}");
        passed += 1;
        assert!(j.contains("pg_query_ctx"), "{j}");
        passed += 1;
        // Auto-injects in-scope `ctx: Context`!
        assert!(
            j.contains("\"insert_text\": \"pg_query_ctx(ctx, conn, $1)\""),
            "{j}"
        );
        passed += 1;
        assert!(j.contains("UFCS rewrite"), "{j}");
        passed += 1;
        let conn_byte = app_src.find("    conn.").unwrap() + 4;
        let rep = format!("[{}, {}]", conn_byte, conn_byte + 5);
        assert!(j.contains(&rep), "expected replace_span {rep} in {j}");
        passed += 1;

        // Case 75..=76: Partial UFCS `conn.pg_q` replaces entire `conn.pg_q` cleanly
        let app_src2 = concat!(
            "import pg;\n",
            "pub fn run(ctx: borrow Context, conn: borrow PgConn): Int {\n",
            "    conn.pg_q\n",
            "}\n",
        );
        fs::write(&app_cm, app_src2).unwrap();
        let j2 = run_complete_file(&app_cm, 3, 14);
        assert!(j2.contains("pg_query_ctx(ctx, conn, $1)"), "{j2}");
        passed += 1;
        let rep2 = format!("[{}, {}]", conn_byte, conn_byte + 9);
        assert!(j2.contains(&rep2), "expected replace_span {rep2} in {j2}");
        passed += 1;

        // Case 77..=78: Builtin Str & Bytes UFCS
        let s_src = "fn f(s: Str): Int {\n    s.\n}\n";
        let js = run_complete_stdin("-", 2, 7, s_src);
        assert!(js.contains("bytes_from_str(s)") && js.contains("len(s)"), "{js}");
        passed += 1;
        let b_src = "fn f(b: borrow Bytes): Int {\n    b.\n}\n";
        let jb = run_complete_stdin("-", 2, 7, b_src);
        assert!(jb.contains("bytes_len(b)") && jb.contains("str_from_bytes(b)"), "{jb}");
        passed += 1;

        // Case 79..=80: Module qualifier `pg.` lists module exports
        let q_src = "import pg;\nfn f(): Int {\n    pg.\n}\n";
        fs::write(&app_cm, q_src).unwrap();
        let jq = run_complete_file(&app_cm, 3, 8);
        assert!(jq.contains("pg_ping") && jq.contains("module pg"), "{jq}");
        passed += 1;
        assert!(jq.contains("pg_query_ctx"), "{jq}");
        passed += 1;

        let _ = fs::remove_dir_all(&dir);
    }

    // Cases 81..=90: Struct literal unfilled fields
    {
        let s_decl = "struct Order { id: Int, total: Int, tag: Str, active: Bool }\n";
        // Case 81..=84: Empty struct literal -> all 4 fields in order + batch fill
        let src = format!("{}fn mk(): Order {{\n    Order {{  }}\n}}\n", s_decl);
        let j = run_complete_stdin("-", 3, 13, &src);
        let labels = extract_labels(&j);
        assert_eq!(
            &labels[..4],
            &["id", "total", "tag", "active"],
            "case 81: {labels:?}"
        );
        passed += 1;
        assert!(labels[4].contains("[Fill all 4 remaining Order fields]"));
        passed += 1;
        assert!(j.contains("id: $0"));
        passed += 1;
        assert!(j.contains("id: $1, total: $2, tag: $3, active: $4"));
        passed += 1;

        // Case 85..=87: 1 field filled -> only remaining 3
        let src = format!("{}fn mk(): Order {{\n    Order {{ id: 1,  }}\n}}\n", s_decl);
        let j = run_complete_stdin("-", 3, 19, &src);
        let labels = extract_labels(&j);
        assert_eq!(&labels[..3], &["total", "tag", "active"]);
        passed += 1;
        assert!(!labels.contains(&"id".to_string()));
        passed += 1;
        assert!(labels[3].contains("[Fill all 3 remaining Order fields]"));
        passed += 1;

        // Case 88..=89: 3 fields filled -> only `active`, no batch action
        let src = format!(
            "{}fn mk(): Order {{\n    Order {{ id: 1, total: 2, tag: \"x\",  }}\n}}\n",
            s_decl
        );
        let j = run_complete_stdin("-", 3, 39, &src);
        let labels = extract_labels(&j);
        assert_eq!(labels, vec!["active"]);
        passed += 1;
        assert!(!j.contains("BatchAction"));
        passed += 1;

        // Case 90: All fields filled -> 0 Field items
        let src = format!(
            "{}fn mk(): Order {{\n    Order {{ id: 1, total: 2, tag: \"x\", active: true,  }}\n}}\n",
            s_decl
        );
        let j = run_complete_stdin("-", 3, 53, &src);
        assert!(extract_labels(&j).is_empty(), "{j}");
        passed += 1;
    }

    // Cases 91..=100: Deterministic `fix --fill-match` and `fix --fill-struct`
    {
        let dir = scratch_dir("fill_cli");

        // Case 91..=93: `fix --fill-match` fills missing enum arms and compiles cleanly
        let m_file = dir.join("match_fix.cm");
        fs::write(
            &m_file,
            concat!(
                "enum Status { Open, Closed, Pending(Int) }\n",
                "fn code(s: Status): Int {\n",
                "    match s {\n",
                "        Status::Open => 1,\n",
                "    }\n",
                "}\n",
                "pub fn main() { print(code(Status::Open)); }\n",
            ),
        )
        .unwrap();
        let (ok, stdout, err) = run_fix(&["--fill-match", m_file.to_str().unwrap()]);
        assert!(ok, "fill-match failed: {err}");
        assert!(stdout.contains("Status::Closed => exit(1),"), "{stdout}");
        passed += 1;
        assert!(stdout.contains("Status::Pending(n) => exit(1),"), "{stdout}");
        passed += 1;

        // Case 93: Filled file compiles & runs through caiman-proto!
        let filled_m = dir.join("match_filled.cm");
        fs::write(&filled_m, &stdout).unwrap();
        let run_out = Command::new(BIN).arg(&filled_m).output().unwrap();
        assert!(
            run_out.status.success(),
            "filled match program failed to run: {}",
            String::from_utf8_lossy(&run_out.stderr)
        );
        passed += 1;

        // Case 94..=95: `fix --fill-match <file>:<line>` + `--write` + idempotency
        let (ok_w, _, err_w) = run_fix(&[
            "--fill-match",
            &format!("{}:3", m_file.display()),
            "--write",
        ]);
        assert!(ok_w, "{err_w}");
        let disk_m = fs::read_to_string(&m_file).unwrap();
        assert!(disk_m.contains("Status::Closed => exit(1),"));
        passed += 1;
        let (ok_j, j_idem, _) = run_fix(&["--fill-match", "--json", m_file.to_str().unwrap()]);
        assert!(ok_j);
        assert!(j_idem.contains("\"patches\": []"), "{j_idem}");
        passed += 1;

        // Case 96..=100: `fix --fill-struct` fills missing struct fields and compiles cleanly
        let s_file = dir.join("struct_fix.cm");
        fs::write(
            &s_file,
            concat!(
                "struct Config { port: Int, host: Str, tls: Bool }\n",
                "fn make_cfg(): Config {\n",
                "    Config { port: 8080 }\n",
                "}\n",
                "pub fn main() { print(make_cfg().port); }\n",
            ),
        )
        .unwrap();
        let (ok_s, s_out, s_err) = run_fix(&["--fill-struct", s_file.to_str().unwrap()]);
        assert!(ok_s, "{s_err}");
        assert!(s_out.contains("host: \"\""), "{s_out}");
        passed += 1;
        assert!(s_out.contains("tls: false"), "{s_out}");
        passed += 1;

        let filled_s = dir.join("struct_filled.cm");
        fs::write(&filled_s, &s_out).unwrap();
        let run_s = Command::new(BIN).arg(&filled_s).output().unwrap();
        assert!(
            run_s.status.success(),
            "filled struct program failed to run: {}",
            String::from_utf8_lossy(&run_s.stderr)
        );
        passed += 1;

        let (ok_sj, sj_out, _) = run_fix(&[
            "--fill-struct",
            "--json",
            "--write",
            &format!("{}:3", s_file.display()),
        ]);
        assert!(ok_sj);
        assert!(sj_out.contains("\"patches\": ["), "{sj_out}");
        passed += 1;

        let (ok_si, si_out, _) = run_fix(&["--fill-struct", "--json", s_file.to_str().unwrap()]);
        assert!(ok_si);
        assert!(si_out.contains("\"patches\": []"), "{si_out}");
        passed += 1;

        let _ = fs::remove_dir_all(&dir);
    }

    assert_eq!(passed, 100, "expected exactly 100 golden cases, ran {passed}");
}
