# Hot TLS 1.3 and SPIFFE mTLS rotation

Status: current
Area: operations
Covers: std/tls/tls.cm, std/acl.cm, std/h2_server/h2_server.cm, std/uds_tls/uds_tls.cm, docs/spec/STD_TLS.md, docs/spec/STD_ACL.md, docs/spec/STD_H2_SERVER.md

Keep a TLS 1.3 mutual-TLS service running while its session-ticket keys rotate, and rotate the certificate, the private key and the list of authorized SPIFFE peers without an outage. `std/tls` provides the contexts, the verification calls and the ticket-key ring; `std/h2_server` and `std/uds_tls` enforce TLS 1.3, ALPN `h2` and the peer identity.

## When to use

- A scheduled rotation of the session-ticket encryption key.
- A certificate or key renewal, or a change to the set of peers allowed to connect.
- An incident where a peer was refused with `UnauthorizedPeer`, or where a handshake failed the TLS 1.3 or ALPN check.

## Preconditions

- The service builds a server context with `tls_ctx_server_mtls` (or `tls_ctx_server_mtls_opts` with a `TlsProfile` and tickets on or off) and offers ALPN `h2` with `tls_ctx_set_alpn_h2`.
- Certificate, key and client CA files exist on disk and are readable by the process. `prototype/tests/h2_server_pkg.rs` shows the fixture shape the package tests use.
- The peer list is a `SubjectTab` from `std/acl.cm`, built before the server starts.
- A second process can take the port while the first drains (runbook 001), for a certificate or peer-list change.

## Steps

### 1. Rotate the session-ticket key in place

This is the only rotation that needs no restart and drops no connection.

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2_server.stream_io;
import std.h2_server.h2_server;

fn allow_peer(tab: var SubjectTab, uri: Str, id: Int): Bool {
    h2_server_acl_allow_spiffe(tab, bytes_from_str(uri), id)
}

pub fn main() with Foreign[Tls], Clock {
    match tls_ctx_server_mtls("srv.pem", "srv.key", "ca.pem") {
        Ok(ctx) => {
            discard tls_ctx_set_alpn_h2(ctx, true);
            var tab = acl_tab_new();
            discard allow_peer(tab, "spiffe://mesh.example/ns/app/sa/api", 7);
            var key = bytes_new(80);
            match tls_stek_ring_new(key, 1, 1) {
                Ok(ring) => {
                    discard tls_stek_attach(ctx, ring);
                    var next = bytes_new(80);
                    match tls_stek_rotate(ring, next, 1, 2) {
                        Ok(_) => { print("session ticket key rotated"); },
                        Err(_) => { print("rotation refused"); },
                    }
                    tls_stek_wipe(ring);
                },
                Err(_) => { print("no ticket key ring"); },
            }
            print("live sessions", tls_sessions_live());
        },
        Err(_) => { print("no TLS context"); },
    }
}
```

- `tls_stek_ring_new(key_80b, lease_epoch, rotation_seq)` creates the ring; `tls_stek_attach(ctx, ring)` binds it to a context.
- `tls_stek_rotate(ring, key_80b, lease_epoch, rotation_seq)` fences the epoch and the sequence, wipes the retired key and promotes the current one, so a ticket issued before the rotation still resumes.
- A rotation whose epoch is lower than the ring's, or whose sequence is not higher at the same epoch, is refused; the caller keeps the previous key.
- `tls_stek_wipe(ring)` clears the ring when the context is retired.

### 2. Register the authorized SPIFFE peers before the server starts

`h2_server_acl_allow_spiffe(tab, uri, id)` adds one URI SAN to the table. The HTTP/2 server checks each peer with `h2_server_verify_mtls_peer(sess, acl, now_ms)`, which requires TLS 1.3 (`tls_version(sess) == 772`), ALPN `h2`, a URI SAN in the peer certificate, and an entry in the table; anything else is `H2ServerErr::UnauthorizedPeer`. `tls_peer_uri_san_into` and `tls_peer_sha256_into` read the identity, and `tls_verify_code` reads the verification result.

### 3. Rotate the certificate or the peer list

There is no reload call for a live context. Rotate by replacement:

1. Start a second process with the new certificate, key, client CA and peer table on the same port behind your load balancer, or on a second port.
2. Confirm the new process answers: TLS 1.3, ALPN `h2`, and an authorized peer.
3. Drain the old process with runbook 001 and stop it.

### 4. The Unix-domain variant

`std/uds_tls` serves the same protocol over a Unix socket, with the peer identified by its user id as well as its certificate.

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.uds_tls.uds_tls;

pub fn main() with Foreign[UdsTls], Suspend, Clock {
    match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {
        Ok(ctx) => {
            match uds_listen_0600("/run/caiman/api.sock", 16) {
                Ok(listener) => {
                    match uds_accept_mtls_h2(ctx, listener, uds_current_uid(), 5000) {
                        Ok(conn) => {
                            print("tls version", uds_tls_version(conn));
                            print("peer uid", uds_tls_peer_uid(conn));
                            discard uds_tls_shutdown(conn, 200);
                            discard conn.close();
                        },
                        Err(_) => { print("no peer"); },
                    }
                    discard listener.close();
                },
                Err(_) => { print("no socket"); },
            }
        },
        Err(_) => { print("no TLS context"); },
    }
}
```

`uds_listen_0600` binds a socket with mode `0600` inside a directory that must be `0700`, and refuses symlinks and wider permissions. `uds_accept_mtls_h2(ctx, listener, expected_uid, deadline_ms)` refuses a peer whose user id is not the expected one. `uds_tls_version`, `uds_tls_verify_code`, `uds_tls_alpn` and `uds_tls_live` are the matching checks.

### 5. A leaked handle stops the build

A `UdsListener`, a `UdsTlsConn` and a `TlsSession` are linear resources: a scope that ends without closing one is a compile error, not a leak at run time.

<!-- caiman-check: fail E0107 $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.uds_tls.uds_tls;

pub fn main() with Foreign[UdsTls], Suspend, Clock {
    match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") {
        Ok(ctx) => {
            match uds_listen_0600("/run/caiman/api.sock", 16) {
                Ok(listener) => {
                    match uds_accept_mtls_h2(ctx, listener, uds_current_uid(), 5000) {
                        Ok(conn) => { print("tls version", uds_tls_version(conn)); },
                        Err(_) => { print("no peer"); },
                    }
                },
                Err(_) => { print("no socket"); },
            }
        },
        Err(_) => { print("no TLS context"); },
    }
}
```

### 6. Test certificates for a rehearsal

```bash
mkdir -p scratch/tls && cd scratch/tls
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 365 -subj "/CN=caiman-test-ca"
openssl req -newkey rsa:2048 -nodes -keyout srv.key -out srv.csr -subj "/CN=localhost"
openssl x509 -req -in srv.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out srv.pem -days 365
openssl req -newkey rsa:2048 -nodes -keyout cli.key -out cli.csr -subj "/CN=client"
openssl x509 -req -in cli.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out cli.pem -days 365
```

These produce a CA, a server certificate and a client certificate for a rehearsal only; a production certificate comes from your own authority.

## Verify

- `tls_version(sess)` is `772` (TLS 1.3) and `tls_alpn_into` returns the two bytes of `h2`; `h2_server_verify_tls_alpn` answers `Ok(772)` or `AlpnNotH2`.
- An authorized peer answers `Ok(uri)` from `h2_server_verify_mtls_peer`; an unknown URI or a certificate without a URI SAN answers `UnauthorizedPeer`.
- After a ticket-key rotation, `tls_stek_rotate` answers `Ok` and existing sessions keep working; a refused rotation leaves the previous key in place.
- After a certificate rotation and a drain, `tls_sessions_live()` and `tls_heap_blocks_live()` return to their baseline. A growth means a session or a block was not released.

## Rollback

- Ticket key: rotate again with a fresh 80-byte key and a higher sequence. The ring keeps the current and the previous key, so a ticket from before either rotation still resumes.
- Certificate or peer list: keep the old process running until the new one is verified; if the new one fails its checks, drain it and keep the old one.
- There is no way to swap a certificate or a peer table inside a running process on this version.

## Not on this version

- No hot certificate or key reload: nothing re-reads a certificate file into a live context.
- No OCSP, CRL or revocation check, and no stapling.
- No SPIFFE workload API: the identity is read from the peer certificate's URI SAN and matched against the table; no SVID is fetched or renewed, and the table of a running `H2Server` cannot be replaced.
- No rotation scheduler: the application calls `tls_stek_rotate` on its own schedule.

## See also

- [std/tls](../spec/STD_TLS.md)
- [std/acl](../spec/STD_ACL.md)
- [std/uds_tls](../spec/STD_UDS_TLS.md)
- [std/h2_server](../spec/STD_H2_SERVER.md)
