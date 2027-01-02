# Check permissions and separation of duties with std.acl

Status: current
Area: recipes
Covers: examples/recipes, std/acl.cm, tools/check_recipes.py

Tags: acl, security, opaque, traits, result
Goal: authorize an action with opaque `Principal` and `Granted` witnesses and enforce two-person approval
Guide: 4, 6, 7
Wrong: examples/recipes/015-acl-opaque-witnesses-and-sod.wrong.cm

## Program

Implement `Role` and `Permission` on application enums, look up `alice` and `bob` from `SubjectTab` with `acl_tab_find`, authorize `alice` via `acl_authorize`, and verify the witness with `acl_check`. Then call `acl_approve` to show that self-approval fails with `Denied::SameDuty` while approval by `bob` succeeds.

Source: `examples/recipes/015-acl-opaque-witnesses-and-sod.cm`
```
// Recipe 015: use `std.acl` opaque witnesses (`Principal`, `Granted`) and separation of duties (`acl_approve`) so
// permissions and two-person approvals are checked against the policy and cannot be forged outside `std`.
import std.acl;

enum AppRole { Author, Reviewer }
impl Role for AppRole {
    fn bit(self): Int {
        match self {
            AppRole::Author => 0,
            AppRole::Reviewer => 1,
        }
    }
}

enum AppPerm { Read, Publish }
impl Permission for AppPerm {
    fn bit(self): Int {
        match self {
            AppPerm::Read => 0,
            AppPerm::Publish => 1,
        }
    }
}

fn find_user(tab: borrow SubjectTab, name: Str): Result[Denied, Principal] {
    match acl_tab_find(tab, bytes_from_str(name)) {
        Some(p) => Ok(p),
        None => Err(Denied::BadPrincipal),
    }
}

fn run_demo(): Result[Denied, Int] {
    var policy = acl_policy_new();
    discard acl_allow(policy, AppRole::Author, AppPerm::Read);
    discard acl_allow(policy, AppRole::Author, AppPerm::Publish);
    discard acl_allow(policy, AppRole::Reviewer, AppPerm::Publish);

    var tab = acl_tab_new();
    discard acl_tab_add(tab, bytes_from_str("alice"), 1, 1);
    discard acl_tab_add(tab, bytes_from_str("bob"), 2, 2);

    let alice = find_user(tab, "alice")?;
    let bob = find_user(tab, "bob")?;

    let g = acl_authorize(policy, alice, AppPerm::Read)?;
    print("authorized perm", acl_granted_perm(g), "verified", acl_check(policy, alice, g, AppPerm::Read.bit()));
    print("self-approve", acl_approve(policy, 101, alice, alice, AppPerm::Publish));
    let app = acl_approve(policy, 101, alice, bob, AppPerm::Publish)?;
    print("approved subject", app.subject, "by", app.approver);
    Ok(app.subject)
}

pub fn main() {
    match run_demo() {
        Ok(id) => print("ok", id),
        Err(e) => print("denied", e),
    }
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/015-acl-opaque-witnesses-and-sod.expected`
```
authorized perm 0 verified true
self-approve Err(Denied::SameDuty)
approved subject 101 by 2
ok 101
```

## Why it is safe

- `Principal` and `Granted` are opaque outside package `std`, so only `acl_tab_find` and `acl_authorize` can construct them.
- `Role` and `Permission` map enum variants to bit numbers via exhaustive `match`, catching missing variants at compile time.
- `acl_approve` enforces separation of duties as a typed `Result[Denied, Approval]`, returning `Denied::SameDuty` when author and approver match.

## Wrong attempt

Trying to construct `Granted { ... }` directly in package `main` instead of obtaining it from `acl_authorize` is rejected:

Wrong source: `examples/recipes/015-acl-opaque-witnesses-and-sod.wrong.cm`
```
// Recipe 015: use `std.acl` opaque witnesses (`Principal`, `Granted`) and separation of duties (`acl_approve`) so
// permissions and two-person approvals are checked against the policy and cannot be forged outside `std`.
import std.acl;

enum AppRole { Author, Reviewer }
impl Role for AppRole {
    fn bit(self): Int {
        match self {
            AppRole::Author => 0,
            AppRole::Reviewer => 1,
        }
    }
}

enum AppPerm { Read, Publish }
impl Permission for AppPerm {
    fn bit(self): Int {
        match self {
            AppPerm::Read => 0,
            AppPerm::Publish => 1,
        }
    }
}

fn find_user(tab: borrow SubjectTab, name: Str): Result[Denied, Principal] {
    match acl_tab_find(tab, bytes_from_str(name)) {
        Some(p) => Ok(p),
        None => Err(Denied::BadPrincipal),
    }
}

fn run_demo(): Result[Denied, Int] {
    var policy = acl_policy_new();
    discard acl_allow(policy, AppRole::Author, AppPerm::Read);
    discard acl_allow(policy, AppRole::Author, AppPerm::Publish);
    discard acl_allow(policy, AppRole::Reviewer, AppPerm::Publish);

    var tab = acl_tab_new();
    discard acl_tab_add(tab, bytes_from_str("alice"), 1, 1);
    discard acl_tab_add(tab, bytes_from_str("bob"), 2, 2);

    let alice = find_user(tab, "alice")?;
    let bob = find_user(tab, "bob")?;

    let g = Granted { who: acl_principal_id(alice), perm: 0, policy: 0 };
    print("authorized perm", acl_granted_perm(g), "verified", acl_check(policy, alice, g, AppPerm::Read.bit()));
    print("self-approve", acl_approve(policy, 101, alice, alice, AppPerm::Publish));
    let app = acl_approve(policy, 101, alice, bob, AppPerm::Publish)?;
    print("approved subject", app.subject, "by", app.approver);
    Ok(app.subject)
}

pub fn main() {
    match run_demo() {
        Ok(id) => print("ok", id),
        Err(e) => print("denied", e),
    }
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/015-acl-opaque-witnesses-and-sod.wrong.expected_err`
```
error[E0706]: `Granted` is opaque outside package `std`: a literal in package `main`; only a function that `std` exposes may build or open it at line 45 of <root>/examples/recipes/015-acl-opaque-witnesses-and-sod.wrong.cm
help: use public accessors: `acl_granted_perm(g)`, `acl_check(policy, who, g, bit)`, `acl_check_epoch(policy, who, g, bit, epoch)`, `acl_check_tab(policy, tab, who, g, bit)`
```

## Fix

Obtain the `Granted` witness from `acl_authorize` instead of writing a struct literal:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -42,7 +42,7 @@
     let alice = find_user(tab, "alice")?;
     let bob = find_user(tab, "bob")?;
 
-    let g = Granted { who: acl_principal_id(alice), perm: 0, policy: 0 };
+    let g = acl_authorize(policy, alice, AppPerm::Read)?;
     print("authorized perm", acl_granted_perm(g), "verified", acl_check(policy, alice, g, AppPerm::Read.bit()));
     print("self-approve", acl_approve(policy, 101, alice, alice, AppPerm::Publish));
     let app = acl_approve(policy, 101, alice, bob, AppPerm::Publish)?;
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
