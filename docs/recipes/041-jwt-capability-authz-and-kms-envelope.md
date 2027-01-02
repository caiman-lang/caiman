# Check token claims, mint a capability and seal a KMS envelope

Status: current
Area: recipes
Covers: examples/recipes, std/auth/auth.cm, std/authz/authz.cm, std/kms/kms.cm, tools/check_recipes.py
Tags: auth, jwt, authz, kms, capability
Goal: validate token claims against a policy, mint an authorization capability and seal an envelope
Guide: 4, 6, 7
Wrong: examples/recipes/041-jwt-capability-authz-and-kms-envelope.wrong.cm

## Program

Build an Ed25519 verification key, read a token's `kid`, validate the token's claims against a verification policy, mint a capability from an RBAC plus one ABAC rule, then seal, open and shred a KMS envelope.

The signature check itself is not in this recipe. `jwt_verify_token`, `jwt_verify_with_kid`, `verify_key_wipe`, `authz_proof_bind`, `authz_policy_new`, `authz_policy_allow`, `kms_client_open_mock`, `kms_secret_from_bytes` and `wipe()` all reach libcrypto or libauth through `@foreign`, and the interpreter has no stand-in body for a foreign function: it stops with `foreign function ... has no stand-in body; run it with --run-c`. A recipe has to run on both engines, so it uses the pure twins (`auth_validate_claims_pure`, the `authz_pure_*` family, the hermetic `test_kms_*` envelope store) and the constructors that need no library call. `std` has no signer either, so there is no in-program key pair: the key is a fixed 32-byte public value, no signature is checked, and the printed `kid` is the unverified header value.

The digest arguments of the pure authorization calls are fixed 32-byte stand-ins for the same reason (a real digest is a SHA-256 call). The policy allows role 0 to use permission 0 and sets one ABAC rule for it: same tenant, production only, clearance at least 1, a 60 s lifetime.

The token is assembled from its three base64url segments at run time, so no file holds a whole token; the subject of the capability is an opaque id, not an address.

Source: `examples/recipes/041-jwt-capability-authz-and-kms-envelope.cm`
```
// Recipe 041: build an Ed25519 verification key, check token claims against a policy, mint a capability and seal a
// KMS envelope. Everything here is the part of `std/auth`, `std/authz` and `std/kms` that needs no libcrypto call,
// because the interpreter has no stand-in body for a foreign function.
import std.data;
import std.auth.auth;
import std.authz.authz;
import std.kms.kms;

// A deterministic 32-byte digest stand-in (the real digests come from SHA-256, which is a foreign call).
fn fill32(v: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (v + i) & 255); i = i + 1; }
    b
}

pub fn main() with Clock {
    // 1. The key, the unverified `kid` of a token, and the claims of that token against a policy.
    let key = match verify_key_ed25519(fill32(1)) { Ok(k) => k, Err(_) => { print("bad key"); return {}; } };
    let alg = match verify_key_alg(key) { VerifyAlg::Ed25519 => 1, _ => 0 };
    // The token is assembled from its three base64url segments at run time, so no file holds a whole token.
    let jwt = "eyJhbGciOiJFZERTQSIsImtpZCI6ImsxIn0" + "." + "eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ" + "." + "WTQlF73AxNUN-P0ekvYzrRLAMmSgoKoXj49_gYvFnjVZRKwZ3HG0x6sVbW8wzVc-vGzK-hegFUf09uX_wH8lAA";
    let kid = match jwt_peek_unverified_kid(jwt) { Ok(s) => s, Err(_) => "?" };
    let policy = match verify_policy_default("https://idp.example", "api.caiman", 60) { Ok(p) => p, Err(_) => { print("bad policy"); return {}; } };
    let claims = bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"user-12345678\",\"exp\":4000000000}");
    let exp_ms = match auth_validate_claims_pure(claims, policy, 1700000000000) { Ok(v) => v, Err(_) => -1 };
    print("alg", alg, "kid", kid, "exp_ms", exp_ms);

    // 2. A capability: policy (RBAC + one ABAC rule), subject registry, proof, evaluation.
    var pol = match authz_pure_policy_new(77) { Ok(p) => p, Err(_) => { print("bad policy store"); return {}; } };
    discard authz_pure_policy_allow_bit(pol, 0, 0);
    let rule = AbacRule { perm_bit: 0, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 };
    discard authz_pure_policy_set_rule(pol, rule, bytes_new(32));
    var reg = match authz_pure_registry_new(88) { Ok(r) => r, Err(_) => { print("bad registry"); return {}; } };
    let sub_dig = fill32(5);
    let ten_dig = fill32(9);
    let wl_dig = fill32(11);
    discard authz_pure_registry_upsert(reg, sub_dig, ten_dig, wl_dig, 1, 3);
    let proof = match authz_pure_proof_bind(reg, "subject-7", "tenant-a", "spiffe://prod/gw", sub_dig, ten_dig, wl_dig, 4000000000000) {
        Ok(p) => p,
        Err(_) => { print("bind failed"); return {}; },
    };
    let req = AuthzRequest { target_tenant: "tenant-a", target_resource_id: 42, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 0 };
    match authz_pure_eval(pol, reg, proof, 0, req, ten_dig, wl_dig, 1) {
        Ok(cap) => print("cap_perm", authz_cap_perm(cap), "tenant", authz_cap_tenant(cap), "audit_seq", authz_cap_audit_seq(cap)),
        Err(_) => print("denied"),
    }

    // 3. The hermetic KMS envelope: seal, open, shred the subject key, and see the open fail closed.
    var store = test_kms_store_new();
    let subject = fill32(21);
    let aad = bytes_from_str("order:42");
    let pt = bytes_from_str("Ada Lovelace");
    let env = match test_kms_seal(store, subject, aad, pt) { Ok(b) => b, Err(_) => { print("seal failed"); return {}; } };
    let opened = match test_kms_open(store, env, aad) { Ok(b) => b, Err(_) => bytes_new(0) };
    print("envelope_bytes", bytes_len(env), "opened_same", bytes_eq(opened, 0, pt, 0, bytes_len(pt)));
    discard test_kms_shred_subject(store, subject);
    print("shredded", test_kms_is_shredded(store, subject));
    print("open_after_shred", match test_kms_open(store, env, aad) { Ok(_) => 1, Err(KmsError::KeyShredded) => 0, Err(_) => -1 });

    // 4. The mock KEK configuration and a wrapped DEK value over that envelope.
    let cfg = match kms_config_local_mock("kek-1", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { print("bad kms cfg"); return {}; } };
    let _ = cfg;
    let wrapped = match kms_wrapped_dek_new(subject, fill32(31), KmsAlg::Aes256GcmHkdf, env) { Ok(w) => w, Err(_) => { print("bad wrapped dek"); return {}; } };
    print("wrapped_ct_bytes", bytes_len(kms_wrapped_dek_ciphertext(wrapped)));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/041-jwt-capability-authz-and-kms-envelope.expected`
```
alg 1 kid k1 exp_ms 4000000000000
cap_perm 0 tenant tenant-a audit_seq 1
envelope_bytes 168 opened_same true
shredded true
open_after_shred 0
wrapped_ct_bytes 168
```

## Why it is safe

- `VerifyKey`, `AuthProof`, `Capability`, `PolicyStore` and `SubjectRegistry` are opaque, so this program builds them only through the functions `std/auth` and `std/authz` expose and reads them only through accessors such as `authz_cap_perm`.
- `main` declares `with Clock` because the proof and the capability are stamped with wall and monotonic times; no clock value is printed and the token expiry is a constant far in the future.
- Every `Result` is matched before use, so a bad key, a denied capability or a shredded key is a value and never a crash.
- The envelope store is the hermetic one: it derives its key stream from the subject id and a counter, so the sealed bytes are identical on both engines.

## Wrong attempt

The key type is opaque. Building one with a literal instead of calling `verify_key_ed25519` is refused:

Wrong source: `examples/recipes/041-jwt-capability-authz-and-kms-envelope.wrong.cm`
```
// Recipe 041: build an Ed25519 verification key, check token claims against a policy, mint a capability and seal a
// KMS envelope. Everything here is the part of `std/auth`, `std/authz` and `std/kms` that needs no libcrypto call,
// because the interpreter has no stand-in body for a foreign function.
import std.data;
import std.auth.auth;
import std.authz.authz;
import std.kms.kms;

// A deterministic 32-byte digest stand-in (the real digests come from SHA-256, which is a foreign call).
fn fill32(v: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (v + i) & 255); i = i + 1; }
    b
}

pub fn main() with Clock {
    // 1. The key, the unverified `kid` of a token, and the claims of that token against a policy.
    let key = VerifyKey { alg: VerifyAlg::Ed25519, key_bytes: [] };
    let alg = match verify_key_alg(key) { VerifyAlg::Ed25519 => 1, _ => 0 };
    // The token is assembled from its three base64url segments at run time, so no file holds a whole token.
    let jwt = "eyJhbGciOiJFZERTQSIsImtpZCI6ImsxIn0" + "." + "eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ" + "." + "WTQlF73AxNUN-P0ekvYzrRLAMmSgoKoXj49_gYvFnjVZRKwZ3HG0x6sVbW8wzVc-vGzK-hegFUf09uX_wH8lAA";
    let kid = match jwt_peek_unverified_kid(jwt) { Ok(s) => s, Err(_) => "?" };
    let policy = match verify_policy_default("https://idp.example", "api.caiman", 60) { Ok(p) => p, Err(_) => { print("bad policy"); return {}; } };
    let claims = bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"user-12345678\",\"exp\":4000000000}");
    let exp_ms = match auth_validate_claims_pure(claims, policy, 1700000000000) { Ok(v) => v, Err(_) => -1 };
    print("alg", alg, "kid", kid, "exp_ms", exp_ms);

    // 2. A capability: policy (RBAC + one ABAC rule), subject registry, proof, evaluation.
    var pol = match authz_pure_policy_new(77) { Ok(p) => p, Err(_) => { print("bad policy store"); return {}; } };
    discard authz_pure_policy_allow_bit(pol, 0, 0);
    let rule = AbacRule { perm_bit: 0, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 };
    discard authz_pure_policy_set_rule(pol, rule, bytes_new(32));
    var reg = match authz_pure_registry_new(88) { Ok(r) => r, Err(_) => { print("bad registry"); return {}; } };
    let sub_dig = fill32(5);
    let ten_dig = fill32(9);
    let wl_dig = fill32(11);
    discard authz_pure_registry_upsert(reg, sub_dig, ten_dig, wl_dig, 1, 3);
    let proof = match authz_pure_proof_bind(reg, "subject-7", "tenant-a", "spiffe://prod/gw", sub_dig, ten_dig, wl_dig, 4000000000000) {
        Ok(p) => p,
        Err(_) => { print("bind failed"); return {}; },
    };
    let req = AuthzRequest { target_tenant: "tenant-a", target_resource_id: 42, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 0 };
    match authz_pure_eval(pol, reg, proof, 0, req, ten_dig, wl_dig, 1) {
        Ok(cap) => print("cap_perm", authz_cap_perm(cap), "tenant", authz_cap_tenant(cap), "audit_seq", authz_cap_audit_seq(cap)),
        Err(_) => print("denied"),
    }

    // 3. The hermetic KMS envelope: seal, open, shred the subject key, and see the open fail closed.
    var store = test_kms_store_new();
    let subject = fill32(21);
    let aad = bytes_from_str("order:42");
    let pt = bytes_from_str("Ada Lovelace");
    let env = match test_kms_seal(store, subject, aad, pt) { Ok(b) => b, Err(_) => { print("seal failed"); return {}; } };
    let opened = match test_kms_open(store, env, aad) { Ok(b) => b, Err(_) => bytes_new(0) };
    print("envelope_bytes", bytes_len(env), "opened_same", bytes_eq(opened, 0, pt, 0, bytes_len(pt)));
    discard test_kms_shred_subject(store, subject);
    print("shredded", test_kms_is_shredded(store, subject));
    print("open_after_shred", match test_kms_open(store, env, aad) { Ok(_) => 1, Err(KmsError::KeyShredded) => 0, Err(_) => -1 });

    // 4. The mock KEK configuration and a wrapped DEK value over that envelope.
    let cfg = match kms_config_local_mock("kek-1", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { print("bad kms cfg"); return {}; } };
    let _ = cfg;
    let wrapped = match kms_wrapped_dek_new(subject, fill32(31), KmsAlg::Aes256GcmHkdf, env) { Ok(w) => w, Err(_) => { print("bad wrapped dek"); return {}; } };
    print("wrapped_ct_bytes", bytes_len(kms_wrapped_dek_ciphertext(wrapped)));
}
```

The compiler stops with the same message on both engines (the warning before it comes from importing the three packages):

Message: `examples/recipes/041-jwt-capability-authz-and-kms-envelope.wrong.expected_err`
```
warning[W1505]: package `std` has 837 top-level items (limit 400)
error[E0706]: `VerifyKey` is opaque outside package `auth`: a literal in package `main`; only a function that `auth` exposes may build or open it at line 19 of <root>/examples/recipes/041-jwt-capability-authz-and-kms-envelope.wrong.cm
help: use public accessors: `verify_key_alg(k)`, `verify_key_clone(k)`, `verify_key_wipe(k)`, `paseto_v4_public_verify(token, key, implicit_assertion, policy, replay)`, `jwt_verify_token(token, key, policy, replay)`, `jwt_verify_with_kid(token, expected_kid, key, policy, replay)`
```

## Fix

Build the key with the function `std/auth` exposes:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -16,7 +16,7 @@
 
 pub fn main() with Clock {
     // 1. The key, the unverified `kid` of a token, and the claims of that token against a policy.
-    let key = VerifyKey { alg: VerifyAlg::Ed25519, key_bytes: [] };
+    let key = match verify_key_ed25519(fill32(1)) { Ok(k) => k, Err(_) => { print("bad key"); return {}; } };
     let alg = match verify_key_alg(key) { VerifyAlg::Ed25519 => 1, _ => 0 };
     // The token is assembled from its three base64url segments at run time, so no file holds a whole token.
     let jwt = "eyJhbGciOiJFZERTQSIsImtpZCI6ImsxIn0" + "." + "eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ" + "." + "WTQlF73AxNUN-P0ekvYzrRLAMmSgoKoXj49_gYvFnjVZRKwZ3HG0x6sVbW8wzVc-vGzK-hegFUf09uX_wH8lAA";
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
