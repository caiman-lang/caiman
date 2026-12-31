/* std/actor_mesh/transport/cm_mesh_mtls.c: OpenSSL TLS 1.3 mutual-TLS shim over BIO_s_mem() ONLY.
   OpenSSL never touches a socket fd (DECISIONS 117.335): Caiman pumps ciphertext between
   memory BIOs and std/net sockets, keeping the cooperative scheduler, net_deadline, and
   cancellation unwind intact. All symbols use the cm_mesh_mtls_* prefix so there is zero
   collision with std/tls/cm_tls.c. */

#include <openssl/ssl.h>
#include <openssl/err.h>
#include <openssl/bio.h>
#include <openssl/pem.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if OPENSSL_VERSION_NUMBER < 0x10101000L
#error "std/actor_mesh/transport needs OpenSSL 1.1.1 or later"
#endif

#define CM_MESH_MAXCTX 64
#define CM_MESH_REC 16384
#define CM_MESH_IO_MAX 65536
#define CM_MESH_ERRLEN 256

typedef struct {
    SSL_CTX *ctx;
    int is_client;
    int64_t refs;
    uint32_t gen;
} cm_mesh_ctx_slot;

typedef struct {
    int64_t ctx_id;
} cm_mesh_ctx_handle;

typedef struct {
    SSL *ssl;
    BIO *rb;
    BIO *wb;
    int64_t ctx_id;
    int is_client;
    int ready;
    int failed;
    char err[CM_MESH_ERRLEN];
} cm_mesh_sess;

static cm_mesh_ctx_slot cm_mesh_ctxs[CM_MESH_MAXCTX];
static uint32_t cm_mesh_next_gen = 0;
static int64_t cm_mesh_live_ctxs = 0;
static int64_t cm_mesh_live_sessions = 0;
static int64_t cm_mesh_last_err_code = 0;

static inline __attribute__((unused)) uint32_t cm_mesh_alloc_gen(void) {
    cm_mesh_next_gen++;
    if (cm_mesh_next_gen == 0) cm_mesh_next_gen = 1;
    return cm_mesh_next_gen;
}

static inline __attribute__((unused)) int cm_mesh_lookup_slot(int64_t ctx_id) {
    if (ctx_id <= 0) return -1;
    int64_t slot = ctx_id & 255;
    uint64_t ugen = (uint64_t)ctx_id >> 8;
    if (slot < 0 || slot >= CM_MESH_MAXCTX || ugen == 0 || ugen > (uint64_t)UINT32_MAX) {
        return -1;
    }
    if (!cm_mesh_ctxs[slot].ctx || cm_mesh_ctxs[slot].refs <= 0 ||
        cm_mesh_ctxs[slot].gen != (uint32_t)ugen) {
        return -1;
    }
    return (int)slot;
}

static inline __attribute__((unused)) int cm_mesh_nopass(char *buf, int size, int rwflag, void *u) {
    (void)buf;
    (void)size;
    (void)rwflag;
    (void)u;
    return 0;
}

static inline __attribute__((unused)) char *cm_mesh_z(const char *p, size_t n) {
    char *z;
    if (!p && n > 0) return NULL;
    if (n > 0 && memchr(p, 0, n) != NULL) return NULL;
    z = (char *)malloc(n + 1);
    if (!z) return NULL;
    if (n > 0) memcpy(z, p, n);
    z[n] = '\0';
    return z;
}

static inline __attribute__((unused)) void cm_mesh_note(cm_mesh_sess *s) {
    unsigned long e = ERR_peek_error();
    if (e != 0) ERR_error_string_n(e, s->err, CM_MESH_ERRLEN);
    else snprintf(s->err, CM_MESH_ERRLEN, "no OpenSSL error queued");
    ERR_clear_error();
}

static inline __attribute__((unused)) int cm_mesh_is_verify_reason(int reason) {
    if (reason == SSL_R_PEER_DID_NOT_RETURN_A_CERTIFICATE ||
        reason == SSL_R_CERTIFICATE_VERIFY_FAILED) {
        return 1;
    }
#ifdef SSL_R_TLSV1_ALERT_UNKNOWN_CA
    if (reason == SSL_R_TLSV1_ALERT_UNKNOWN_CA) return 1;
#endif
#ifdef SSL_R_TLSV13_ALERT_CERTIFICATE_REQUIRED
    if (reason == SSL_R_TLSV13_ALERT_CERTIFICATE_REQUIRED) return 1;
#endif
#ifdef SSL_R_SSLV3_ALERT_BAD_CERTIFICATE
    if (reason == SSL_R_SSLV3_ALERT_BAD_CERTIFICATE) return 1;
#endif
#ifdef SSL_R_SSLV3_ALERT_CERTIFICATE_EXPIRED
    if (reason == SSL_R_SSLV3_ALERT_CERTIFICATE_EXPIRED) return 1;
#endif
#ifdef SSL_R_SSLV3_ALERT_HANDSHAKE_FAILURE
    if (reason == SSL_R_SSLV3_ALERT_HANDSHAKE_FAILURE) return 0;
#endif
    return 0;
}

static inline __attribute__((unused)) SSL_CTX *cm_mesh_new_ctx(const SSL_METHOD *m) {
    SSL_CTX *c = SSL_CTX_new(m);
    if (!c) return NULL;
    if (SSL_CTX_set_min_proto_version(c, TLS1_3_VERSION) != 1 ||
        SSL_CTX_set_max_proto_version(c, TLS1_3_VERSION) != 1) {
        SSL_CTX_free(c);
        return NULL;
    }
    SSL_CTX_set_options(c, SSL_OP_NO_RENEGOTIATION | SSL_OP_NO_COMPRESSION | SSL_OP_NO_TICKET);
    SSL_CTX_set_session_cache_mode(c, SSL_SESS_CACHE_OFF);
    SSL_CTX_set_num_tickets(c, 0);
    SSL_CTX_set_max_early_data(c, 0);
    SSL_CTX_set_default_passwd_cb(c, cm_mesh_nopass);
    SSL_CTX_set_verify(c, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
    return c;
}

static inline __attribute__((unused)) int cm_mesh_load_pem_ca(SSL_CTX *c, const uint8_t *ca, size_t ca_n) {
    if (!ca || ca_n == 0 || ca_n > (size_t)INT_MAX) return -1;
    BIO *bio = BIO_new_mem_buf(ca, (int)ca_n);
    if (!bio) return -1;
    X509_STORE *store = SSL_CTX_get_cert_store(c);
    if (!store) {
        BIO_free(bio);
        return -1;
    }
    int loaded = 0;
    int ok = 1;
    for (;;) {
        X509 *cert = PEM_read_bio_X509(bio, NULL, cm_mesh_nopass, NULL);
        if (!cert) break;
        if (X509_STORE_add_cert(store, cert) != 1) {
            unsigned long e = ERR_peek_last_error();
            if (ERR_GET_REASON(e) != X509_R_CERT_ALREADY_IN_HASH_TABLE) {
                X509_free(cert);
                ok = 0;
                break;
            }
            ERR_clear_error();
        }
        X509_free(cert);
        loaded++;
    }
    BIO_free(bio);
    ERR_clear_error();
    return (ok && loaded > 0) ? 0 : -1;
}

static inline __attribute__((unused)) int cm_mesh_load_pem_cert_chain(SSL_CTX *c, const uint8_t *cert, size_t cert_n) {
    if (!cert || cert_n == 0 || cert_n > (size_t)INT_MAX) return -1;
    BIO *bio = BIO_new_mem_buf(cert, (int)cert_n);
    if (!bio) return -1;
    X509 *leaf = PEM_read_bio_X509(bio, NULL, cm_mesh_nopass, NULL);
    if (!leaf) {
        BIO_free(bio);
        ERR_clear_error();
        return -1;
    }
    if (SSL_CTX_use_certificate(c, leaf) != 1) {
        X509_free(leaf);
        BIO_free(bio);
        ERR_clear_error();
        return -1;
    }
    X509_free(leaf);
    for (;;) {
        X509 *extra = PEM_read_bio_X509(bio, NULL, cm_mesh_nopass, NULL);
        if (!extra) break;
        if (SSL_CTX_add_extra_chain_cert(c, extra) != 1) {
            X509_free(extra);
            BIO_free(bio);
            ERR_clear_error();
            return -1;
        }
    }
    BIO_free(bio);
    ERR_clear_error();
    return 0;
}

static inline __attribute__((unused)) int cm_mesh_load_pem_key(SSL_CTX *c, const uint8_t *key, size_t key_n) {
    if (!key || key_n == 0 || key_n > (size_t)INT_MAX) return -1;
    BIO *bio = BIO_new_mem_buf(key, (int)key_n);
    if (!bio) return -1;
    EVP_PKEY *pk = PEM_read_bio_PrivateKey(bio, NULL, cm_mesh_nopass, NULL);
    BIO_free(bio);
    if (!pk) {
        ERR_clear_error();
        return -1;
    }
    int ok = (SSL_CTX_use_PrivateKey(c, pk) == 1);
    EVP_PKEY_free(pk);
    ERR_clear_error();
    return ok ? 0 : -1;
}

static inline __attribute__((unused)) void *cm_mesh_ctx_alloc_slot(SSL_CTX *c, int is_client) {
    for (int i = 0; i < CM_MESH_MAXCTX; i++) {
        if (!cm_mesh_ctxs[i].ctx) {
            cm_mesh_ctx_handle *h = (cm_mesh_ctx_handle *)calloc(1, sizeof(*h));
            if (!h) {
                SSL_CTX_free(c);
                cm_mesh_last_err_code = -1;
                return NULL;
            }
            uint32_t g = cm_mesh_alloc_gen();
            cm_mesh_ctxs[i].ctx = c;
            cm_mesh_ctxs[i].is_client = is_client;
            cm_mesh_ctxs[i].refs = 1;
            cm_mesh_ctxs[i].gen = g;
            cm_mesh_live_ctxs++;
            h->ctx_id = (int64_t)(((uint64_t)g << 8) | (uint64_t)(unsigned)i);
            cm_mesh_last_err_code = 0;
            return h;
        }
    }
    SSL_CTX_free(c);
    cm_mesh_last_err_code = -5;
    return NULL;
}

static inline __attribute__((unused)) void *cm_mesh_ctx_from_files(int is_client,
                                                                   const char *ca, size_t ca_n,
                                                                   const char *cert, size_t cert_n,
                                                                   const char *key, size_t key_n) {
    if (ca_n == 0 || cert_n == 0 || key_n == 0) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    SSL_CTX *c = cm_mesh_new_ctx(is_client ? TLS_client_method() : TLS_server_method());
    if (!c) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    char *zca = cm_mesh_z(ca, ca_n);
    char *zc = cm_mesh_z(cert, cert_n);
    char *zk = cm_mesh_z(key, key_n);
    int err = 0;
    if (!zca || !zc || !zk) err = -1;
    else if (SSL_CTX_load_verify_locations(c, zca, NULL) != 1) err = -2;
    else if (SSL_CTX_use_certificate_chain_file(c, zc) != 1) err = -3;
    else if (SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1) err = -4;
    else if (SSL_CTX_check_private_key(c) != 1) err = -4;
    free(zca);
    free(zc);
    free(zk);
    ERR_clear_error();
    if (err != 0) {
        SSL_CTX_free(c);
        cm_mesh_last_err_code = err;
        return NULL;
    }
    return cm_mesh_ctx_alloc_slot(c, is_client);
}

static inline __attribute__((unused)) void *cm_mesh_ctx_from_pem(int is_client,
                                                                 const uint8_t *ca, size_t ca_n,
                                                                 const uint8_t *cert, size_t cert_n,
                                                                 const uint8_t *key, size_t key_n) {
    if (ca_n == 0 || cert_n == 0 || key_n == 0) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    SSL_CTX *c = cm_mesh_new_ctx(is_client ? TLS_client_method() : TLS_server_method());
    if (!c) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    int err = 0;
    if (cm_mesh_load_pem_ca(c, ca, ca_n) != 0) err = -2;
    else if (cm_mesh_load_pem_cert_chain(c, cert, cert_n) != 0) err = -3;
    else if (cm_mesh_load_pem_key(c, key, key_n) != 0) err = -4;
    else if (SSL_CTX_check_private_key(c) != 1) err = -4;
    ERR_clear_error();
    if (err != 0) {
        SSL_CTX_free(c);
        cm_mesh_last_err_code = err;
        return NULL;
    }
    return cm_mesh_ctx_alloc_slot(c, is_client);
}

void *cm_mesh_mtls_ctx_server_files(const char *ca, size_t ca_n,
                                    const char *cert, size_t cert_n,
                                    const char *key, size_t key_n) {
    return cm_mesh_ctx_from_files(0, ca, ca_n, cert, cert_n, key, key_n);
}

void *cm_mesh_mtls_ctx_client_files(const char *ca, size_t ca_n,
                                    const char *cert, size_t cert_n,
                                    const char *key, size_t key_n) {
    return cm_mesh_ctx_from_files(1, ca, ca_n, cert, cert_n, key, key_n);
}

void *cm_mesh_mtls_ctx_server_pem(const uint8_t *ca, size_t ca_n,
                                  const uint8_t *cert, size_t cert_n,
                                  const uint8_t *key, size_t key_n) {
    return cm_mesh_ctx_from_pem(0, ca, ca_n, cert, cert_n, key, key_n);
}

void *cm_mesh_mtls_ctx_client_pem(const uint8_t *ca, size_t ca_n,
                                  const uint8_t *cert, size_t cert_n,
                                  const uint8_t *key, size_t key_n) {
    return cm_mesh_ctx_from_pem(1, ca, ca_n, cert, cert_n, key, key_n);
}

int64_t cm_mesh_mtls_ctx_id(void *p) {
    cm_mesh_ctx_handle *h = (cm_mesh_ctx_handle *)p;
    if (!h || cm_mesh_lookup_slot(h->ctx_id) < 0) return -1;
    return h->ctx_id;
}

int64_t cm_mesh_mtls_ctx_retain_id(int64_t id) {
    int slot = cm_mesh_lookup_slot(id);
    if (slot < 0) return -1;
    cm_mesh_ctxs[slot].refs++;
    return 0;
}

int64_t cm_mesh_mtls_ctx_release_id(int64_t id) {
    int slot = cm_mesh_lookup_slot(id);
    if (slot < 0) return -1;
    cm_mesh_ctxs[slot].refs--;
    if (cm_mesh_ctxs[slot].refs == 0) {
        SSL_CTX_free(cm_mesh_ctxs[slot].ctx);
        cm_mesh_ctxs[slot].ctx = NULL;
        cm_mesh_ctxs[slot].is_client = 0;
        cm_mesh_ctxs[slot].gen = 0;
        cm_mesh_live_ctxs--;
    }
    return 0;
}

void cm_mesh_mtls_ctx_free(void *p) {
    cm_mesh_ctx_handle *h = (cm_mesh_ctx_handle *)p;
    if (!h) return;
    (void)cm_mesh_mtls_ctx_release_id(h->ctx_id);
    h->ctx_id = -1;
    free(h);
}

void *cm_mesh_mtls_session_new(int64_t ctx_id) {
    int slot = cm_mesh_lookup_slot(ctx_id);
    if (slot < 0) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    cm_mesh_sess *s = (cm_mesh_sess *)calloc(1, sizeof(*s));
    if (!s) {
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    s->ssl = SSL_new(cm_mesh_ctxs[slot].ctx);
    if (!s->ssl) {
        free(s);
        ERR_clear_error();
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    SSL_set_max_early_data(s->ssl, 0);
    s->rb = BIO_new(BIO_s_mem());
    s->wb = BIO_new(BIO_s_mem());
    if (!s->rb || !s->wb) {
        BIO_free(s->rb);
        BIO_free(s->wb);
        SSL_free(s->ssl);
        free(s);
        ERR_clear_error();
        cm_mesh_last_err_code = -1;
        return NULL;
    }
    SSL_set_bio(s->ssl, s->rb, s->wb);
    SSL_set_verify(s->ssl, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
    s->ctx_id = ctx_id;
    s->is_client = cm_mesh_ctxs[slot].is_client;
    if (s->is_client) SSL_set_connect_state(s->ssl);
    else SSL_set_accept_state(s->ssl);
    cm_mesh_ctxs[slot].refs++;
    cm_mesh_live_sessions++;
    cm_mesh_last_err_code = 0;
    return s;
}

void cm_mesh_mtls_session_free(void *p) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s) return;
    int64_t cid = s->ctx_id;
    if (s->ssl) SSL_free(s->ssl);
    free(s);
    cm_mesh_live_sessions--;
    (void)cm_mesh_mtls_ctx_release_id(cid);
}

int64_t cm_mesh_mtls_feed(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || (!b && len > 0) || off < 0 || n < 0 || n > CM_MESH_IO_MAX ||
        (size_t)off > len || (size_t)n > len - (size_t)off) {
        return -1;
    }
    if (n == 0) return 0;
    return BIO_write(s->rb, b + off, (int)n) == (int)n ? n : -2;
}

int64_t cm_mesh_mtls_out(void *p, uint8_t *b, size_t len, int64_t max) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || max < 0 || (!b && len > 0)) return -1;
    size_t m = (size_t)max;
    if (m > len) m = len;
    if (m > CM_MESH_IO_MAX) m = CM_MESH_IO_MAX;
    if (m == 0) return 0;
    int r = BIO_read(s->wb, b, (int)m);
    return r > 0 ? (int64_t)r : 0;
}

int64_t cm_mesh_mtls_handshake(void *p, int64_t role) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl) return -3;
    if ((role == 1 && !s->is_client) || (role == 2 && s->is_client)) return -3;
    if (s->failed) return (int64_t)s->failed;
    if (s->ready) return 1;
    ERR_clear_error();
    int r = SSL_do_handshake(s->ssl);
    if (r == 1) {
        if (SSL_version(s->ssl) != TLS1_3_VERSION) {
            snprintf(s->err, CM_MESH_ERRLEN, "negotiated TLS version is not TLS 1.3");
            s->failed = -1;
            return -1;
        }
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
        X509 *peer = SSL_get1_peer_certificate(s->ssl);
#else
        X509 *peer = SSL_get_peer_certificate(s->ssl);
#endif
        int bad = (peer == NULL) || (SSL_get_verify_result(s->ssl) != X509_V_OK);
        X509_free(peer);
        if (bad) {
            snprintf(s->err, CM_MESH_ERRLEN, "missing or unverified peer certificate");
            s->failed = -2;
            return -2;
        }
        s->ready = 1;
        return 1;
    }
    int se = SSL_get_error(s->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) return 0;
    unsigned long err = ERR_peek_error();
    int reason = err ? ERR_GET_REASON(err) : 0;
    cm_mesh_note(s);
    if (SSL_get_verify_result(s->ssl) != X509_V_OK || cm_mesh_is_verify_reason(reason)) {
        s->failed = -2;
    } else {
        s->failed = -1;
    }
    return (int64_t)s->failed;
}

int64_t cm_mesh_mtls_read(void *p, uint8_t *b, size_t len) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl || s->failed || !s->ready || (!b && len > 0)) return -2;
    size_t m = len > CM_MESH_REC ? CM_MESH_REC : len;
    if (m == 0) return 0;
    ERR_clear_error();
    int r = SSL_read(s->ssl, b, (int)m);
    if (r > 0) return (int64_t)r;
    int se = SSL_get_error(s->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) return 0;
    if (se == SSL_ERROR_ZERO_RETURN) return -1;
    unsigned long err = ERR_peek_error();
    int reason = err ? ERR_GET_REASON(err) : 0;
    cm_mesh_note(s);
    if (cm_mesh_is_verify_reason(reason)) {
        s->failed = -2;
        return -3;
    }
    s->failed = -1;
    return -2;
}

int64_t cm_mesh_mtls_write(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || (!b && len > 0) || off < 0 || n < 0 || n > CM_MESH_REC ||
        (size_t)off > len || (size_t)n > len - (size_t)off) {
        return -1;
    }
    if (!s->ssl || s->failed || !s->ready) return -2;
    if (n == 0) return 0;
    ERR_clear_error();
    int r = SSL_write(s->ssl, b + off, (int)n);
    if (r == (int)n) return n;
    int se = SSL_get_error(s->ssl, r);
    if (r <= 0 && (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE)) {
        ERR_clear_error();
        return 0;
    }
    cm_mesh_note(s);
    return -2;
}

int64_t cm_mesh_mtls_shutdown(void *p, int64_t mode) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl) return -2;
    if (mode == 1) {
        if (!s->failed) s->failed = -1;
        snprintf(s->err, CM_MESH_ERRLEN, "session aborted after socket failure");
        return 0;
    }
    if (s->failed || !s->ready || (SSL_get_shutdown(s->ssl) & SSL_SENT_SHUTDOWN)) return -2;
    ERR_clear_error();
    int r = SSL_shutdown(s->ssl);
    if (r < 0) {
        cm_mesh_note(s);
        return -2;
    }
    return (int64_t)r;
}

int64_t cm_mesh_mtls_peer_uri_san(void *p, uint8_t *b, size_t len) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl || !s->ready || s->failed) return -1;
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    X509 *peer = SSL_get1_peer_certificate(s->ssl);
#else
    X509 *peer = SSL_get_peer_certificate(s->ssl);
#endif
    if (!peer) return -1;
    if (SSL_get_verify_result(s->ssl) != X509_V_OK) {
        X509_free(peer);
        return -1;
    }
    GENERAL_NAMES *sans = (GENERAL_NAMES *)X509_get_ext_d2i(peer, NID_subject_alt_name, NULL, NULL);
    if (!sans) {
        X509_free(peer);
        return 0;
    }
    int64_t copied = 0;
    int found = 0;
    int count = sk_GENERAL_NAME_num(sans);
    for (int i = 0; i < count; i++) {
        const GENERAL_NAME *gn = sk_GENERAL_NAME_value(sans, i);
        if (gn && gn->type == GEN_URI && gn->d.uniformResourceIdentifier) {
            const unsigned char *u = ASN1_STRING_get0_data(gn->d.uniformResourceIdentifier);
            int ulen = ASN1_STRING_length(gn->d.uniformResourceIdentifier);
            if (u && ulen > 0) {
                if (memchr(u, 0, (size_t)ulen) != NULL) {
                    copied = -3;
                    break;
                }
                if (!found) {
                    if (!b || (size_t)ulen > len) {
                        copied = -2;
                        break;
                    }
                    memcpy(b, u, (size_t)ulen);
                    copied = (int64_t)ulen;
                    found = 1;
                }
            }
        }
    }
    GENERAL_NAMES_free(sans);
    X509_free(peer);
    return copied;
}

int64_t cm_mesh_mtls_verify(void *p) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl) return -1;
    return (int64_t)SSL_get_verify_result(s->ssl);
}

int64_t cm_mesh_mtls_version(void *p) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !s->ssl || !s->ready) return 0;
    return (int64_t)SSL_version(s->ssl);
}

int64_t cm_mesh_mtls_error(void *p, uint8_t *b, size_t len) {
    cm_mesh_sess *s = (cm_mesh_sess *)p;
    if (!s || !b || len == 0) return 0;
    char line[CM_MESH_ERRLEN + 96];
    long v = (long)SSL_get_verify_result(s->ssl);
    if (v != X509_V_OK) {
        snprintf(line, sizeof(line), "certificate verify failed: %s (%ld)",
                 X509_verify_cert_error_string(v), v);
    } else {
        snprintf(line, sizeof(line), "%s", s->err);
    }
    size_t n = strlen(line);
    if (n > len) n = len;
    if (n > 0) memcpy(b, line, n);
    return (int64_t)n;
}

int64_t cm_mesh_mtls_live(void) {
    return cm_mesh_live_ctxs + cm_mesh_live_sessions;
}

int64_t cm_mesh_mtls_sessions_live(void) {
    return cm_mesh_live_sessions;
}

int64_t cm_mesh_mtls_ctxs_live(void) {
    return cm_mesh_live_ctxs;
}

int64_t cm_mesh_mtls_last_err(void) {
    return cm_mesh_last_err_code;
}
