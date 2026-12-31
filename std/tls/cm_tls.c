/* Lane 335 (DECISIONS 117.335, B-967; docs/spec/STD_TLS.md, docs/design/TLS_BINDING_DESIGN.md): TLS over OpenSSL memory BIOs.
   Extended by B-2410 (32-slot context table, mTLS, peer URI SAN, SHA-256 thumbprint, ALPN), B-2417 (ManyIdle profile with
   SSL_MODE_RELEASE_BUFFERS, drained BIO shrink, and OpenSSL heap accounting), B-2424 (STEK ring & stateless 1-RTT psk_dhe_ke
   resumption without 0-RTT), and B-2444 (AUD-G01, AUD-CE07, AUD-G13).
   OpenSSL never touches a descriptor: a session owns two memory BIOs and this file only moves bytes between them and the caller
   and runs the state machine. Caiman moves the bytes between the BIOs and the socket, so the scheduler, the reactor and the
   deadlines work unchanged and no function here waits on anything.
   Contract: only stable parameter types (const char * with a length, uint8_t * with a length, int64_t) and opaque void * handles;
   no Caiman pointer is kept past a call; every size that does not fit is a bad size (-1), never a truncation.
   The scheduler is one thread and no function here is called from a pool thread; heap counters use C11 atomics. */
#if !defined(_POSIX_C_SOURCE) && !defined(_GNU_SOURCE) && !defined(__APPLE__)
#define _POSIX_C_SOURCE 200809L
#endif

#include <openssl/ssl.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/crypto.h>
#include <openssl/rand.h>
#include <openssl/buffer.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
#include <openssl/core_names.h>
#include <openssl/params.h>
#else
#include <openssl/hmac.h>
#endif
#include <arpa/inet.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#if OPENSSL_VERSION_NUMBER < 0x10101000L
#error "std/tls needs OpenSSL 1.1.1 or later"
#endif

#define CM_REC 16384  /* one TLS record of plaintext: the most any one feed, out, read or write call moves */
#define CM_MAXCTX 32
#define CM_MAXRINGS 32
#define CM_ERRLEN 256
#define CM_BIO_SHRINK_MAX 4096
#define CM_STEK_KEY_LEN 80
#define CM_STEK_MAX_AGE_MS 7200000LL  /* 2 hours in milliseconds */

/* ---- OpenSSL heap accounting (B-2417 + AUD-G13) ---- */

typedef struct {
    size_t sz;
    size_t pad;
} cm_mem_hdr;
_Static_assert(sizeof(cm_mem_hdr) == 16, "16B align");

static _Atomic int64_t cm_heap_bytes_live = 0;
static _Atomic int64_t cm_heap_blocks_live = 0;
static _Atomic int cm_mem_hooks_inited = 0;

static void *cm_tls_malloc(size_t num, const char *file, int line) {
    cm_mem_hdr *h;
    (void)file;
    (void)line;
    if (num == 0) return NULL;
    if (num > SIZE_MAX - sizeof(cm_mem_hdr) || num > (size_t)INT64_MAX) return NULL;
    h = (cm_mem_hdr *)malloc(sizeof(cm_mem_hdr) + num);
    if (!h) return NULL;
    h->sz = num;
    h->pad = 0;
    atomic_fetch_add_explicit(&cm_heap_bytes_live, (int64_t)num, memory_order_relaxed);
    atomic_fetch_add_explicit(&cm_heap_blocks_live, 1, memory_order_relaxed);
    return (void *)(h + 1);
}

static void cm_tls_free_mem(void *str, const char *file, int line) {
    cm_mem_hdr *h;
    size_t old_sz;
    (void)file;
    (void)line;
    if (!str) return;
    h = ((cm_mem_hdr *)str) - 1;
    old_sz = h->sz;
    atomic_fetch_sub_explicit(&cm_heap_bytes_live, (int64_t)old_sz, memory_order_relaxed);
    atomic_fetch_sub_explicit(&cm_heap_blocks_live, 1, memory_order_relaxed);
    free(h);
}

static void *cm_tls_realloc(void *str, size_t num, const char *file, int line) {
    cm_mem_hdr *old_h;
    cm_mem_hdr *new_h;
    size_t old_sz;
    if (!str) return cm_tls_malloc(num, file, line);
    if (num == 0) {
        cm_tls_free_mem(str, file, line);
        return NULL;
    }
    if (num > SIZE_MAX - sizeof(cm_mem_hdr) || num > (size_t)INT64_MAX) return NULL;
    old_h = ((cm_mem_hdr *)str) - 1;
    old_sz = old_h->sz;
    new_h = (cm_mem_hdr *)realloc(old_h, sizeof(cm_mem_hdr) + num);
    if (!new_h) return NULL;
    new_h->sz = num;
    new_h->pad = 0;
    if (num >= old_sz) {
        atomic_fetch_add_explicit(&cm_heap_bytes_live, (int64_t)(num - old_sz), memory_order_relaxed);
    } else {
        atomic_fetch_sub_explicit(&cm_heap_bytes_live, (int64_t)(old_sz - num), memory_order_relaxed);
    }
    return (void *)(new_h + 1);
}

static void cm_tls_mem_init(void) {
    int expected = 0;
    if (atomic_compare_exchange_strong_explicit(&cm_mem_hooks_inited, &expected, 1,
                                                memory_order_acq_rel, memory_order_acquire)) {
        (void)CRYPTO_set_mem_functions(cm_tls_malloc, cm_tls_realloc, cm_tls_free_mem);
    }
}

__attribute__((constructor))
static void cm_tls_mem_ctor(void) {
    cm_tls_mem_init();
}

int64_t cm_tls_heap_bytes_live(void) {
    return atomic_load_explicit(&cm_heap_bytes_live, memory_order_relaxed);
}

int64_t cm_tls_heap_blocks_live(void) {
    return atomic_load_explicit(&cm_heap_blocks_live, memory_order_relaxed);
}

/* ---- Session, context table, and STEK ring state ---- */

typedef struct {
    SSL *ssl;
    BIO *rb;        /* read BIO: ciphertext from the peer, fed by Caiman. Owned by ssl after SSL_set_bio. */
    BIO *wb;        /* write BIO: ciphertext for the peer, drained by Caiman. Owned by ssl after SSL_set_bio. */
    int client;
    int mtls;       /* 1 on a server session that requires and verifies a client certificate */
    int many_idle;  /* 1 when created on a ManyIdle context: shrinks drained BIOs above CM_BIO_SHRINK_MAX */
    int ready;      /* the handshake finished and required verify checks passed: the only gate for app data */
    int failed;     /* a fatal error was seen: every later call answers with the failure again */
    char err[CM_ERRLEN];
} cm_tls;

typedef struct {
    unsigned char name[16];
    unsigned char aes[32];
    unsigned char hmac[32];
    int64_t born_ms;
    int64_t born_os_ms;
    int valid;
} cm_stek_key;

typedef struct {
    int active;
    cm_stek_key current;
    cm_stek_key previous;
    int64_t lease_epoch;
    int64_t rotation_seq;
    int64_t now_ms;
    int use_clock_override;
} cm_stek_ring;

static SSL_CTX *cm_ctx[CM_MAXCTX];
static int cm_ctx_client[CM_MAXCTX];
static int cm_ctx_mtls[CM_MAXCTX];
static int cm_ctx_many_idle[CM_MAXCTX];
static int cm_ctx_tickets[CM_MAXCTX];
static int cm_ctx_alpn_prefer_h2[CM_MAXCTX];
static int cm_ctx_stek_slot_plus1[CM_MAXCTX];  /* 0 = none attached; 1..CM_MAXRINGS = slot + 1 */
static cm_stek_ring cm_rings[CM_MAXRINGS];
static int cm_sys_client = -1;  /* the slot of the one HighThroughput system-store client context, made on first use */
static int64_t cm_live = 0;

static inline __attribute__((unused)) int64_t cm_os_mono_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 0;
    return (int64_t)ts.tv_sec * 1000LL + (int64_t)(ts.tv_nsec / 1000000L);
}

static inline __attribute__((unused)) void cm_tls_maybe_shrink_rb(cm_tls *t) {
    if (!t || !t->many_idle || !t->ssl || !t->rb) return;
    if (BIO_ctrl_pending(t->rb) == 0 && BIO_ctrl_wpending(t->rb) == 0) {
        BUF_MEM *bm = NULL;
        BIO_get_mem_ptr(t->rb, &bm);
        if (bm && bm->max > CM_BIO_SHRINK_MAX) {
            BIO *fresh = BIO_new(BIO_s_mem());
            if (fresh) {
                SSL_set0_rbio(t->ssl, fresh);
                t->rb = fresh;
            }
        }
    }
}

static inline __attribute__((unused)) void cm_tls_maybe_shrink_wb(cm_tls *t) {
    if (!t || !t->many_idle || !t->ssl || !t->wb) return;
    if (BIO_ctrl_pending(t->wb) == 0 && BIO_ctrl_wpending(t->wb) == 0) {
        BUF_MEM *bm = NULL;
        BIO_get_mem_ptr(t->wb, &bm);
        if (bm && bm->max > CM_BIO_SHRINK_MAX) {
            BIO *fresh = BIO_new(BIO_s_mem());
            if (fresh) {
                SSL_set0_wbio(t->ssl, fresh);
                t->wb = fresh;
            }
        }
    }
}

static inline __attribute__((unused)) int cm_err_is_verify(void) {
    unsigned long e1 = ERR_peek_error();
    unsigned long e2 = ERR_peek_last_error();
    int r1 = ERR_GET_REASON(e1);
    int r2 = ERR_GET_REASON(e2);
    if (r1 == SSL_R_PEER_DID_NOT_RETURN_A_CERTIFICATE || r2 == SSL_R_PEER_DID_NOT_RETURN_A_CERTIFICATE ||
        r1 == SSL_R_CERTIFICATE_VERIFY_FAILED || r2 == SSL_R_CERTIFICATE_VERIFY_FAILED) {
        return 1;
    }
    return 0;
}

static inline __attribute__((unused)) int cm_stek_key_fresh(const cm_stek_ring *r, const cm_stek_key *k) {
    if (!r || !k || !k->valid) return 0;
    if (r->use_clock_override) {
        if (r->now_ms < k->born_ms) return 0;
        return ((uint64_t)r->now_ms - (uint64_t)k->born_ms) <= (uint64_t)CM_STEK_MAX_AGE_MS;
    } else {
        int64_t now_os = cm_os_mono_ms();
        if (now_os < k->born_os_ms) return 0;
        return ((uint64_t)now_os - (uint64_t)k->born_os_ms) <= (uint64_t)CM_STEK_MAX_AGE_MS;
    }
}

static inline __attribute__((unused)) cm_stek_ring *cm_ring_for_ssl(SSL *ssl) {
    SSL_CTX *c = SSL_get_SSL_CTX(ssl);
    if (!c) return NULL;
    for (int i = 0; i < CM_MAXCTX; i++) {
        if (cm_ctx[i] == c) {
            int rs = cm_ctx_stek_slot_plus1[i] - 1;
            if (rs >= 0 && rs < CM_MAXRINGS && cm_rings[rs].active) {
                return &cm_rings[rs];
            }
            return NULL;
        }
    }
    return NULL;
}

#if OPENSSL_VERSION_NUMBER >= 0x30000000L
static int cm_stek_ticket_evp_cb(SSL *ssl, unsigned char *key_name, unsigned char *iv,
                                 EVP_CIPHER_CTX *ctx, EVP_MAC_CTX *hctx, int enc) {
    cm_stek_ring *r = cm_ring_for_ssl(ssl);
    OSSL_PARAM params[3];
    if (!r) return 0;
    if (enc == 1) {
        if (!cm_stek_key_fresh(r, &r->current)) return 0;
        if (RAND_bytes(iv, 16) != 1) return -1;
        memcpy(key_name, r->current.name, 16);
        if (EVP_EncryptInit_ex(ctx, EVP_aes_256_cbc(), NULL, r->current.aes, iv) != 1) return -1;
        params[0] = OSSL_PARAM_construct_octet_string(OSSL_MAC_PARAM_KEY, r->current.hmac, 32);
        params[1] = OSSL_PARAM_construct_utf8_string(OSSL_MAC_PARAM_DIGEST, (char *)"SHA256", 0);
        params[2] = OSSL_PARAM_construct_end();
        if (EVP_MAC_CTX_set_params(hctx, params) != 1) return -1;
        return 1;
    } else {
        cm_stek_key *chosen = NULL;
        int ret = 0;
        if (cm_stek_key_fresh(r, &r->current) && CRYPTO_memcmp(key_name, r->current.name, 16) == 0) {
            chosen = &r->current;
            ret = 1;
        } else if (cm_stek_key_fresh(r, &r->previous) && CRYPTO_memcmp(key_name, r->previous.name, 16) == 0) {
            chosen = &r->previous;
            ret = 2; /* accept and re-issue under current */
        } else {
            return 0; /* unknown or expired: fall back to full handshake */
        }
        if (EVP_DecryptInit_ex(ctx, EVP_aes_256_cbc(), NULL, chosen->aes, iv) != 1) return -1;
        params[0] = OSSL_PARAM_construct_octet_string(OSSL_MAC_PARAM_KEY, chosen->hmac, 32);
        params[1] = OSSL_PARAM_construct_utf8_string(OSSL_MAC_PARAM_DIGEST, (char *)"SHA256", 0);
        params[2] = OSSL_PARAM_construct_end();
        if (EVP_MAC_CTX_set_params(hctx, params) != 1) return -1;
        return ret;
    }
}
#else
static int cm_stek_ticket_cb(SSL *ssl, unsigned char *key_name, unsigned char *iv,
                             EVP_CIPHER_CTX *ctx, HMAC_CTX *hctx, int enc) {
    cm_stek_ring *r = cm_ring_for_ssl(ssl);
    if (!r) return 0;
    if (enc == 1) {
        if (!cm_stek_key_fresh(r, &r->current)) return 0;
        if (RAND_bytes(iv, 16) != 1) return -1;
        memcpy(key_name, r->current.name, 16);
        if (EVP_EncryptInit_ex(ctx, EVP_aes_256_cbc(), NULL, r->current.aes, iv) != 1) return -1;
        if (HMAC_Init_ex(hctx, r->current.hmac, 32, EVP_sha256(), NULL) != 1) return -1;
        return 1;
    } else {
        cm_stek_key *chosen = NULL;
        int ret = 0;
        if (cm_stek_key_fresh(r, &r->current) && CRYPTO_memcmp(key_name, r->current.name, 16) == 0) {
            chosen = &r->current;
            ret = 1;
        } else if (cm_stek_key_fresh(r, &r->previous) && CRYPTO_memcmp(key_name, r->previous.name, 16) == 0) {
            chosen = &r->previous;
            ret = 2; /* accept and re-issue under current */
        } else {
            return 0; /* unknown or expired: fall back to full handshake */
        }
        if (EVP_DecryptInit_ex(ctx, EVP_aes_256_cbc(), NULL, chosen->aes, iv) != 1) return -1;
        if (HMAC_Init_ex(hctx, chosen->hmac, 32, EVP_sha256(), NULL) != 1) return -1;
        return ret;
    }
}
#endif

/* A passphrase-protected key must fail, never ask on the terminal: the callback answers "no passphrase". */
static int cm_nopass(char *buf, int size, int rwflag, void *u) {
    (void)buf; (void)size; (void)rwflag; (void)u;
    return 0;
}

/* A NUL-terminated copy of a Caiman Str (which is not terminated). NULL on a short allocation or an embedded NUL. */
static char *cm_z(const char *p, size_t n) {
    char *z;
    if (n > 0 && memchr(p, 0, n) != NULL) return NULL;
    z = (char *)malloc(n + 1);
    if (!z) return NULL;
    if (n > 0) memcpy(z, p, n);
    z[n] = 0;
    return z;
}

static int64_t cm_slot_full(SSL_CTX *c, int client, int mtls, int many_idle, int tickets) {
    for (int i = 0; i < CM_MAXCTX; i++) {
        if (!cm_ctx[i]) {
            cm_ctx[i] = c;
            cm_ctx_client[i] = client;
            cm_ctx_mtls[i] = mtls;
            cm_ctx_many_idle[i] = many_idle;
            cm_ctx_tickets[i] = tickets;
            cm_ctx_alpn_prefer_h2[i] = 0;
            cm_ctx_stek_slot_plus1[i] = 0;
            return i;
        }
    }
    SSL_CTX_free(c);
    return -5;
}

/* Settings both kinds of context share: TLS 1.2 or later, and a higher minimum that the system OpenSSL configuration set is kept
   (lane 482, B-1592: SSL_CTX_new has applied the `system_default` section, so `MinProtocol = TLSv1.3` is already in the context; the
   minimum is raised to 1.2 only when it is below 1.2, including 0, unset), no compression, no renegotiation, no session cache,
   no 0-RTT early data, no non-DHE PSK key exchange, and no tickets by default. OpenSSL's default cipher list. */
static SSL_CTX *cm_new_ctx(const SSL_METHOD *m) {
    cm_tls_mem_init();
    SSL_CTX *c = SSL_CTX_new(m);
    if (!c) return NULL;
    if ((long)SSL_CTX_get_min_proto_version(c) < TLS1_2_VERSION && SSL_CTX_set_min_proto_version(c, TLS1_2_VERSION) != 1) {
        SSL_CTX_free(c);
        return NULL;
    }
    SSL_CTX_set_options(c, SSL_OP_NO_RENEGOTIATION | SSL_OP_NO_COMPRESSION | SSL_OP_NO_TICKET);
    SSL_CTX_clear_options(c, SSL_OP_ALLOW_NO_DHE_KEX);
    SSL_CTX_set_session_cache_mode(c, SSL_SESS_CACHE_OFF);
    SSL_CTX_set_num_tickets(c, 0);
    SSL_CTX_set_max_early_data(c, 0);
    SSL_CTX_set_default_passwd_cb(c, cm_nopass);
    return c;
}

static int cm_apply_server_opts(SSL_CTX *c, int64_t profile, int64_t tickets) {
    if (profile == 1) {
        SSL_CTX_set_mode(c, SSL_MODE_RELEASE_BUFFERS);
    }
    if (tickets == 1) {
        if (SSL_CTX_set_min_proto_version(c, TLS1_3_VERSION) != 1) return 0;
        SSL_CTX_clear_options(c, SSL_OP_NO_TICKET | SSL_OP_ALLOW_NO_DHE_KEX);
        SSL_CTX_set_session_cache_mode(c, SSL_SESS_CACHE_OFF);
        SSL_CTX_set_num_tickets(c, 1);
        SSL_CTX_set_max_early_data(c, 0);
        SSL_CTX_set_timeout(c, 7200);
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
        if (SSL_CTX_set_tlsext_ticket_key_evp_cb(c, cm_stek_ticket_evp_cb) != 1) return 0;
#else
        if (SSL_CTX_set_tlsext_ticket_key_cb(c, cm_stek_ticket_cb) != 1) return 0;
#endif
    }
    return 1;
}

/* Server context with profile (0 HighThroughput, 1 ManyIdle) and tickets (0 off, 1 stateless TLS 1.3 STEK tickets). */
int64_t cm_tls_ctx_server_opts(const char *cert, size_t cn, const char *key, size_t kn,
                               int64_t profile, int64_t tickets) {
    SSL_CTX *c;
    char *zc, *zk;
    int64_t st = 0;
    if (cn == 0 || kn == 0 || (profile != 0 && profile != 1) || (tickets != 0 && tickets != 1)) return -1;
    c = cm_new_ctx(TLS_server_method());
    if (!c) return -1;
    zc = cm_z(cert, cn);
    zk = cm_z(key, kn);
    if (!zc || !zk) st = -1;
    else if (SSL_CTX_use_certificate_chain_file(c, zc) != 1) st = -2;
    else if (SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1) st = -3;
    else if (SSL_CTX_check_private_key(c) != 1) st = -4;
    else if (!cm_apply_server_opts(c, profile, tickets)) st = -1;
    free(zc);
    free(zk);
    ERR_clear_error();
    if (st != 0) {
        SSL_CTX_free(c);
        return st;
    }
    return cm_slot_full(c, 0, 0, (int)profile, (int)tickets);
}

/* A server context from a certificate chain file and a PEM private key file (HighThroughput, tickets off). */
int64_t cm_tls_ctx_server(const char *cert, size_t cn, const char *key, size_t kn) {
    return cm_tls_ctx_server_opts(cert, cn, key, kn, 0, 0);
}

/* An mTLS server context requiring verified client certificates signed by client_ca, with profile and ticket options. */
int64_t cm_tls_ctx_server_mtls_opts(const char *cert, size_t cn, const char *key, size_t kn,
                                    const char *client_ca, size_t can, int64_t profile, int64_t tickets) {
    SSL_CTX *c;
    char *zc, *zk, *zca;
    int64_t st = 0;
    if (cn == 0 || kn == 0 || can == 0 || (profile != 0 && profile != 1) || (tickets != 0 && tickets != 1)) return -1;
    c = cm_new_ctx(TLS_server_method());
    if (!c) return -1;
    zc = cm_z(cert, cn);
    zk = cm_z(key, kn);
    zca = cm_z(client_ca, can);
    if (!zc || !zk || !zca) {
        st = -1;
    } else if (SSL_CTX_use_certificate_chain_file(c, zc) != 1) {
        st = -2;
    } else if (SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1) {
        st = -3;
    } else if (SSL_CTX_check_private_key(c) != 1) {
        st = -4;
    } else if (SSL_CTX_load_verify_locations(c, zca, NULL) != 1) {
        st = -2;
    } else {
        STACK_OF(X509_NAME) *ca_list = SSL_load_client_CA_file(zca);
        if (!ca_list) {
            st = -2;
        } else {
            SSL_CTX_set_client_CA_list(c, ca_list);
            SSL_CTX_set_verify(c, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
            if (!cm_apply_server_opts(c, profile, tickets)) st = -1;
        }
    }
    free(zc);
    free(zk);
    free(zca);
    ERR_clear_error();
    if (st != 0) {
        SSL_CTX_free(c);
        return st;
    }
    return cm_slot_full(c, 0, 1, (int)profile, (int)tickets);
}

int64_t cm_tls_ctx_server_mtls(const char *cert, size_t cn, const char *key, size_t kn,
                               const char *client_ca, size_t can) {
    return cm_tls_ctx_server_mtls_opts(cert, cn, key, kn, client_ca, can, 0, 0);
}

/* A client context with profile (0 HighThroughput, 1 ManyIdle); always verifies the chain. Does not cache in cm_sys_client. */
int64_t cm_tls_ctx_client_opts(const char *ca, size_t n, int64_t profile) {
    SSL_CTX *c;
    int ok;
    if (profile != 0 && profile != 1) return -1;
    c = cm_new_ctx(TLS_client_method());
    if (!c) return -1;
    SSL_CTX_set_verify(c, SSL_VERIFY_PEER, NULL);
    if (profile == 1) {
        SSL_CTX_set_mode(c, SSL_MODE_RELEASE_BUFFERS);
    }
    if (n == 0) {
        ok = SSL_CTX_set_default_verify_paths(c) == 1;
    } else {
        char *z = cm_z(ca, n);
        ok = z != NULL && SSL_CTX_load_verify_locations(c, z, NULL) == 1;
        free(z);
    }
    ERR_clear_error();
    if (!ok) {
        SSL_CTX_free(c);
        return -2;
    }
    return cm_slot_full(c, 1, 0, (int)profile, 0);
}

/* A client context that always verifies the chain: SSL_VERIFY_PEER is set here and no function clears it. A path trusts exactly
   that PEM file; an empty path trusts the system store (cached in cm_sys_client for HighThroughput). */
int64_t cm_tls_ctx_client(const char *ca, size_t n) {
    int64_t id;
    if (n == 0 && cm_sys_client >= 0) return cm_sys_client;
    id = cm_tls_ctx_client_opts(ca, n, 0);
    if (id >= 0 && n == 0) cm_sys_client = (int)id;
    return id;
}

/* An mTLS client context: always sets SSL_VERIFY_PEER, trusts ca (or system store when empty, without caching in cm_sys_client),
   and loads client certificate chain and private key. */
int64_t cm_tls_ctx_client_mtls(const char *ca, size_t can, const char *cert, size_t cn,
                               const char *key, size_t kn) {
    SSL_CTX *c;
    char *zca = NULL;
    char *zc = NULL;
    char *zk = NULL;
    int64_t st = 0;
    if (cn == 0 || kn == 0) return -1;
    c = cm_new_ctx(TLS_client_method());
    if (!c) return -1;
    SSL_CTX_set_verify(c, SSL_VERIFY_PEER, NULL);
    zc = cm_z(cert, cn);
    zk = cm_z(key, kn);
    if (can > 0) zca = cm_z(ca, can);
    if (!zc || !zk || (can > 0 && !zca)) {
        st = -1;
    } else if (can == 0) {
        if (SSL_CTX_set_default_verify_paths(c) != 1) st = -2;
    } else {
        if (SSL_CTX_load_verify_locations(c, zca, NULL) != 1) st = -2;
    }
    if (st == 0) {
        if (SSL_CTX_use_certificate_chain_file(c, zc) != 1) st = -2;
        else if (SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1) st = -3;
        else if (SSL_CTX_check_private_key(c) != 1) st = -4;
    }
    free(zca);
    free(zc);
    free(zk);
    ERR_clear_error();
    if (st != 0) {
        SSL_CTX_free(c);
        return st;
    }
    return cm_slot_full(c, 1, 0, 0, 0);
}

/* ---- ALPN configuration (B-2410) ---- */

static int cm_alpn_select_cb(SSL *ssl, const unsigned char **out, unsigned char *outlen,
                             const unsigned char *in, unsigned int inlen, void *arg) {
    static const unsigned char srv_h2[] = "\x02h2\x08http/1.1";
    static const unsigned char srv_h1[] = "\x08http/1.1";
    int prefer_h2 = arg ? (*(const int *)arg) : 0;
    const unsigned char *srv = prefer_h2 ? srv_h2 : srv_h1;
    unsigned int srvlen = prefer_h2 ? (unsigned int)(sizeof(srv_h2) - 1) : (unsigned int)(sizeof(srv_h1) - 1);
    unsigned char *sel = NULL;
    (void)ssl;
    if (SSL_select_next_proto(&sel, outlen, srv, srvlen, in, inlen) == OPENSSL_NPN_NEGOTIATED) {
        *out = sel;
        return SSL_TLSEXT_ERR_OK;
    }
    return SSL_TLSEXT_ERR_NOACK;
}

int64_t cm_tls_ctx_set_alpn_h2(int64_t ctx, int64_t prefer_h2) {
    static const unsigned char protos_h2[] = "\x02h2\x08http/1.1";
    static const unsigned char protos_h1[] = "\x08http/1.1";
    if (ctx < 0 || ctx >= CM_MAXCTX || !cm_ctx[ctx]) return 0;
    if (cm_ctx_client[ctx]) {
        const unsigned char *p = prefer_h2 ? protos_h2 : protos_h1;
        unsigned int plen = prefer_h2 ? (unsigned int)(sizeof(protos_h2) - 1) : (unsigned int)(sizeof(protos_h1) - 1);
        return SSL_CTX_set_alpn_protos(cm_ctx[ctx], p, plen) == 0 ? 1 : 0;
    } else {
        cm_ctx_alpn_prefer_h2[ctx] = prefer_h2 ? 1 : 0;
        SSL_CTX_set_alpn_select_cb(cm_ctx[ctx], cm_alpn_select_cb, &cm_ctx_alpn_prefer_h2[ctx]);
        return 1;
    }
}

/* ---- Session lifecycle and memory BIO state machine ---- */

/* A session with both memory BIOs. NULL for an unknown context id, short memory, a client with an empty host name (or one with a NUL,
   a leading dot, an empty label or a '*'): the host name goes to the verifier and to SNI, so a client session cannot exist without
   one; and NULL for a server context given a non-empty host name. An IP address literal is checked against the certificate and is not sent as SNI. */
void *cm_tls_new(int64_t ctx, const char *host, size_t hn) {
    cm_tls *t;
    cm_tls_mem_init();
    if (ctx < 0 || ctx >= CM_MAXCTX || !cm_ctx[ctx]) return NULL;
    t = (cm_tls *)calloc(1, sizeof *t);
    if (!t) return NULL;
    t->client = cm_ctx_client[ctx];
    t->mtls = cm_ctx_mtls[ctx];
    t->many_idle = cm_ctx_many_idle[ctx];
    if (!t->client && hn != 0) {
        free(t);
        return NULL;
    }
    t->ssl = SSL_new(cm_ctx[ctx]);
    if (!t->ssl) {
        free(t);
        return NULL;
    }
    SSL_set_max_early_data(t->ssl, 0);
    t->rb = BIO_new(BIO_s_mem());
    t->wb = BIO_new(BIO_s_mem());
    if (!t->rb || !t->wb) {
        BIO_free(t->rb);   /* BIO_free(NULL) is a no-op; the BIOs are not yet owned by the SSL */
        BIO_free(t->wb);
        SSL_free(t->ssl);
        free(t);
        ERR_clear_error();
        return NULL;
    }
    SSL_set_bio(t->ssl, t->rb, t->wb);   /* the SSL now owns both BIOs; SSL_free frees them */
    if (t->client) {
        char *h = (hn == 0) ? NULL : cm_z(host, hn);
        /* A name that starts with a dot or has an empty label (".com", "a..b") is not a host name; the verifier would match it as a
           suffix of a longer name. */
        if (h && (h[0] == '.' || strstr(h, "..") != NULL || strchr(h, '*') != NULL)) {
            free(h);
            h = NULL;
        }
        if (h) {
            unsigned char ip[16];
            int is_ip = inet_pton(AF_INET, h, ip) == 1 || inet_pton(AF_INET6, h, ip) == 1;
            if (SSL_set1_host(t->ssl, h) != 1 || (!is_ip && SSL_set_tlsext_host_name(t->ssl, h) != 1)) {
                free(h);
                h = NULL;
            }
        }
        if (!h) {
            SSL_free(t->ssl);
            free(t);
            ERR_clear_error();
            return NULL;
        }
        free(h);
        /* Names come from subjectAltName only (never the common name), and a wildcard stands for a whole label. */
        SSL_set_hostflags(t->ssl, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS | X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
        SSL_set_verify(t->ssl, SSL_VERIFY_PEER, NULL);
        SSL_set_connect_state(t->ssl);
    } else {
        SSL_set_accept_state(t->ssl);
    }
    cm_live++;
    return t;
}

/* The first OpenSSL error of the call, as text, kept in the session (never key material: OpenSSL's error strings are fixed text). */
static void cm_note(cm_tls *t) {
    unsigned long e = ERR_peek_error();
    if (e != 0) ERR_error_string_n(e, t->err, CM_ERRLEN);
    else snprintf(t->err, CM_ERRLEN, "no OpenSSL error queued");
    ERR_clear_error();
}

/* Copies n bytes of ciphertext from b (starting at off) into the read BIO. n from 0 to 16,384; -1 bad size, -2 failed. */
int64_t cm_tls_feed(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_tls *t = (cm_tls *)p;
    if (off < 0 || n < 0 || n > CM_REC || (size_t)off > len || (size_t)n > len - (size_t)off) return -1;
    if (n == 0) return 0;
    return BIO_write(t->rb, b + off, (int)n) == (int)n ? n : -2;
}

/* Copies pending ciphertext from the write BIO into b, at most max (and at most 16,384 and the length of b). 0 when none; -1 bad size. */
int64_t cm_tls_out(void *p, uint8_t *b, size_t len, int64_t max) {
    cm_tls *t = (cm_tls *)p;
    int r;
    size_t m;
    if (max < 0) return -1;
    m = (size_t)max;
    if (m > len) m = len;
    if (m > CM_REC) m = CM_REC;
    if (m == 0) return 0;
    r = BIO_read(t->wb, b, (int)m);
    cm_tls_maybe_shrink_wb(t);
    return r > 0 ? r : 0;
}

/* 1 done, 0 needs input or output to move, -1 failed, -2 failed because the peer certificate did not verify, -3 the session has
   the other role than the caller asked for (role 1: must be a client; role 2: must be a server; 0: either). Clients and mTLS
   servers verify once more on completion that a peer certificate is present and SSL_get_verify_result is X509_V_OK. */
int64_t cm_tls_handshake(void *p, int64_t role) {
    cm_tls *t = (cm_tls *)p;
    int r, e, is_verify;
    if ((role == 1 && !t->client) || (role == 2 && t->client)) return -3;
    if (t->failed) return t->failed;
    ERR_clear_error();
    r = SSL_do_handshake(t->ssl);
    if (r == 1) {
        cm_tls_maybe_shrink_rb(t);
        if (t->client || (!t->client && t->mtls)) {
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
            X509 *peer = SSL_get1_peer_certificate(t->ssl);
#else
            X509 *peer = SSL_get_peer_certificate(t->ssl);
#endif
            int bad = (peer == NULL) || SSL_get_verify_result(t->ssl) != X509_V_OK;
            X509_free(peer);
            if (bad) {
                snprintf(t->err, CM_ERRLEN, "no verified peer certificate");
                t->failed = -2;
                return -2;
            }
        }
        t->ready = 1;
        return 1;
    }
    e = SSL_get_error(t->ssl, r);
    if (e == SSL_ERROR_WANT_READ || e == SSL_ERROR_WANT_WRITE) {
        cm_tls_maybe_shrink_rb(t);
        return 0;
    }
    is_verify = (SSL_get_verify_result(t->ssl) != X509_V_OK) || ((t->client || t->mtls) && cm_err_is_verify());
    cm_note(t);
    t->failed = is_verify ? -2 : -1;
    return t->failed;
}

/* Decrypted bytes into b (> 0), 0 needs input, -1 the peer sent close_notify (a clean end), -2 error (also: handshake not finished). */
int64_t cm_tls_read(void *p, uint8_t *b, size_t len) {
    cm_tls *t = (cm_tls *)p;
    int r, e;
    size_t m = len > CM_REC ? CM_REC : len;
    if (t->failed || !t->ready) return -2;
    if (m == 0) return 0;
    ERR_clear_error();
    r = SSL_read(t->ssl, b, (int)m);
    if (r > 0) {
        cm_tls_maybe_shrink_rb(t);
        return r;
    }
    e = SSL_get_error(t->ssl, r);
    if (e == SSL_ERROR_WANT_READ || e == SSL_ERROR_WANT_WRITE) {
        cm_tls_maybe_shrink_rb(t);
        return 0;
    }
    if (e == SSL_ERROR_ZERO_RETURN) {
        cm_tls_maybe_shrink_rb(t);
        return -1;
    }
    cm_note(t);
    t->failed = -1;
    return -2;
}

/* Encrypts n bytes of b (from off) into the write BIO; the count taken (n), 0 for n = 0 or when the session needs input first (feed it
   and call again), -1 bad size (n above 16,384), -2 error (also: handshake not finished, or after our own close_notify). */
int64_t cm_tls_write(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_tls *t = (cm_tls *)p;
    int r;
    if (off < 0 || n < 0 || n > CM_REC || (size_t)off > len || (size_t)n > len - (size_t)off) return -1;
    if (t->failed || !t->ready) return -2;
    if (n == 0) return 0;
    ERR_clear_error();
    r = SSL_write(t->ssl, b + off, (int)n);
    if (r == (int)n) return n;
    {
        /* TLS 1.3 can be in the middle of a post-handshake message that spans records: nothing was taken, feed input and retry. */
        int e = SSL_get_error(t->ssl, r);
        if (r <= 0 && (e == SSL_ERROR_WANT_READ || e == SSL_ERROR_WANT_WRITE)) {
            ERR_clear_error();
            return 0;
        }
    }
    cm_note(t);
    return -2;
}

/* Mode 0: queues a close_notify alert in the write BIO; 0 or 1 on success, -2 when the handshake is not finished or the session
   failed. Mode 1: abort: the session is marked failed, so every later call answers with a failure. */
int64_t cm_tls_shutdown(void *p, int64_t mode) {
    cm_tls *t = (cm_tls *)p;
    int r;
    if (mode == 1) {
        if (!t->failed) t->failed = -1;
        snprintf(t->err, CM_ERRLEN, "session aborted after an incomplete send");
        return 0;
    }
    if (t->failed || !t->ready || (SSL_get_shutdown(t->ssl) & SSL_SENT_SHUTDOWN)) return -2;
    ERR_clear_error();
    r = SSL_shutdown(t->ssl);
    if (r < 0) {
        cm_note(t);
        return -2;
    }
    return r;
}

/* The X509 verify result of the session (0 is OK). */
int64_t cm_tls_verify(void *p) {
    cm_tls *t = (cm_tls *)p;
    return (int64_t)SSL_get_verify_result(t->ssl);
}

/* The negotiated protocol as 0x0303 (TLS 1.2) or 0x0304 (TLS 1.3); 0 before the handshake ends. */
int64_t cm_tls_version(void *p) {
    cm_tls *t = (cm_tls *)p;
    return t->ready ? (int64_t)SSL_version(t->ssl) : 0;
}

/* The first error text of the session (for logs) into b, at most its length; the number of bytes copied. */
int64_t cm_tls_error(void *p, uint8_t *b, size_t len) {
    cm_tls *t = (cm_tls *)p;
    char line[CM_ERRLEN + 96];
    size_t n;
    long v = (long)SSL_get_verify_result(t->ssl);
    if (v != X509_V_OK) snprintf(line, sizeof line, "certificate verify failed: %s (%ld)", X509_verify_cert_error_string(v), v);
    else snprintf(line, sizeof line, "%s", t->err);
    n = strlen(line);
    if (n > len) n = len;
    if (n > 0) memcpy(b, line, n);
    return (int64_t)n;
}

/* ---- Peer identity and ALPN readers (B-2410) ---- */

int64_t cm_tls_peer_uri_san(void *p, uint8_t *out, size_t out_len) {
    cm_tls *t = (cm_tls *)p;
    X509 *peer;
    GENERAL_NAMES *sans;
    int64_t res = 0;
    int count;
    if (!t || !t->ready || t->failed || SSL_get_verify_result(t->ssl) != X509_V_OK) return 0;
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    peer = SSL_get1_peer_certificate(t->ssl);
#else
    peer = SSL_get_peer_certificate(t->ssl);
#endif
    if (!peer) return 0;
    sans = (GENERAL_NAMES *)X509_get_ext_d2i(peer, NID_subject_alt_name, NULL, NULL);
    if (!sans) {
        X509_free(peer);
        return 0;
    }
    count = sk_GENERAL_NAME_num(sans);
    for (int i = 0; i < count; i++) {
        const GENERAL_NAME *gn = sk_GENERAL_NAME_value(sans, i);
        if (gn && gn->type == GEN_URI && gn->d.uniformResourceIdentifier) {
            const unsigned char *data = ASN1_STRING_get0_data(gn->d.uniformResourceIdentifier);
            int ulen = ASN1_STRING_length(gn->d.uniformResourceIdentifier);
            if (ulen <= 0 || !data) {
                res = 0;
                break;
            }
            if (memchr(data, 0, (size_t)ulen) != NULL) {
                res = -1;
                break;
            }
            if ((size_t)ulen > out_len) {
                res = -1;
                break;
            }
            memcpy(out, data, (size_t)ulen);
            res = (int64_t)ulen;
            break;
        }
    }
    GENERAL_NAMES_free(sans);
    X509_free(peer);
    return res;
}

int64_t cm_tls_peer_sha256(void *p, uint8_t *out, size_t out_len) {
    cm_tls *t = (cm_tls *)p;
    X509 *peer;
    unsigned char md[EVP_MAX_MD_SIZE];
    unsigned int md_len = 0;
    int ok;
    if (!t || !t->ready || t->failed || SSL_get_verify_result(t->ssl) != X509_V_OK) return 0;
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    peer = SSL_get1_peer_certificate(t->ssl);
#else
    peer = SSL_get_peer_certificate(t->ssl);
#endif
    if (!peer) return 0;
    if (out_len < 32) {
        X509_free(peer);
        return -1;
    }
    ok = X509_digest(peer, EVP_sha256(), md, &md_len);
    X509_free(peer);
    if (ok != 1 || md_len != 32) return -1;
    memcpy(out, md, 32);
    return 32;
}

int64_t cm_tls_alpn(void *p, uint8_t *out, size_t out_len) {
    cm_tls *t = (cm_tls *)p;
    const unsigned char *proto = NULL;
    unsigned int plen = 0;
    if (!t || !t->ready || t->failed) return 0;
    SSL_get0_alpn_selected(t->ssl, &proto, &plen);
    if (!proto || plen == 0) return 0;
    if ((size_t)plen > out_len) return -1;
    memcpy(out, proto, (size_t)plen);
    return (int64_t)plen;
}

/* ---- Client TLS 1.3 ticket handle and resumption (B-2424) ---- */

void cm_tls_ticket_free(void *p) {
    if (p) SSL_SESSION_free((SSL_SESSION *)p);
}

void *cm_tls_ticket_take(void *p) {
    cm_tls *t = (cm_tls *)p;
    SSL_SESSION *sess;
    if (!t || !t->client || !t->ready || t->failed) return NULL;
    /* Process any pending post-handshake NewSessionTicket without consuming application data. */
    if (BIO_ctrl_pending(t->rb) > 0) {
        unsigned char dummy = 0;
        (void)SSL_peek(t->ssl, &dummy, 1);
        ERR_clear_error();
        cm_tls_maybe_shrink_rb(t);
    }
    sess = SSL_get1_session(t->ssl);
    if (!sess) return NULL;
    if (!SSL_SESSION_has_ticket(sess) || !SSL_SESSION_is_resumable(sess)) {
        SSL_SESSION_free(sess);
        return NULL;
    }
    SSL_SESSION_set_max_early_data(sess, 0);
    return (void *)sess;
}

int64_t cm_tls_ticket_use(void *p, void *tk) {
    cm_tls *t = (cm_tls *)p;
    SSL_SESSION *sess = (SSL_SESSION *)tk;
    SSL_SESSION *dup;
    int ok;
    if (!t || !sess || !t->client || t->ready || t->failed) return 0;
    if (!SSL_SESSION_has_ticket(sess) || !SSL_SESSION_is_resumable(sess)) return 0;
    dup = SSL_SESSION_dup(sess);
    if (!dup) {
        ERR_clear_error();
        return 0;
    }
    SSL_SESSION_set_max_early_data(dup, 0);
    ok = SSL_set_session(t->ssl, dup) == 1 ? 1 : 0;
    SSL_SESSION_free(dup);
    return ok;
}

int64_t cm_tls_session_reused(void *p) {
    cm_tls *t = (cm_tls *)p;
    if (!t || !t->ready || t->failed) return 0;
    return SSL_session_reused(t->ssl) ? 1 : 0;
}

/* ---- Server STEK ring operations (B-2424 + AUD-G01, AUD-CE07) ---- */

static inline __attribute__((unused)) int cm_stek_key_valid(const uint8_t *key, size_t key_len) {
    unsigned char acc = 0;
    if (!key || key_len != CM_STEK_KEY_LEN) return 0;
    for (int i = 0; i < 16; i++) acc |= key[i];
    return acc != 0;
}

int64_t cm_tls_stek_ring_new(uint8_t *key, size_t key_len, int64_t lease_epoch, int64_t rotation_seq,
                             int64_t now_ms, int64_t use_override) {
    int64_t res = -5;
    cm_tls_mem_init();
    if (!cm_stek_key_valid(key, key_len)) {
        res = -3;
    } else {
        for (int i = 0; i < CM_MAXRINGS; i++) {
            if (!cm_rings[i].active) {
                cm_stek_ring *r = &cm_rings[i];
                OPENSSL_cleanse(r, sizeof(*r));
                r->active = 1;
                memcpy(r->current.name, key, 16);
                memcpy(r->current.aes, key + 16, 32);
                memcpy(r->current.hmac, key + 48, 32);
                r->current.born_ms = now_ms;
                r->current.born_os_ms = cm_os_mono_ms();
                r->current.valid = 1;
                r->previous.valid = 0;  /* cold boot: has_previous = 0 (AUD-CE07) */
                r->lease_epoch = lease_epoch;
                r->rotation_seq = rotation_seq;
                r->now_ms = now_ms;
                r->use_clock_override = use_override ? 1 : 0;
                res = i;
                break;
            }
        }
    }
    if (key && key_len > 0) OPENSSL_cleanse(key, key_len);
    return res;
}

int64_t cm_tls_stek_rotate(int64_t slot, uint8_t *key, size_t key_len, int64_t lease_epoch, int64_t rotation_seq,
                           int64_t now_ms, int64_t use_override) {
    int64_t res = -3;
    if (slot >= 0 && slot < CM_MAXRINGS && cm_rings[slot].active && cm_stek_key_valid(key, key_len)) {
        cm_stek_ring *r = &cm_rings[slot];
        int stale = (lease_epoch < r->lease_epoch) ||
                    (lease_epoch == r->lease_epoch && rotation_seq <= r->rotation_seq);
        if (!stale) {
            OPENSSL_cleanse(&r->previous, sizeof(r->previous));
            if (r->current.valid) {
                r->previous = r->current;
            } else {
                r->previous.valid = 0;
            }
            OPENSSL_cleanse(&r->current, sizeof(r->current));
            memcpy(r->current.name, key, 16);
            memcpy(r->current.aes, key + 16, 32);
            memcpy(r->current.hmac, key + 48, 32);
            r->current.born_ms = now_ms;
            r->current.born_os_ms = cm_os_mono_ms();
            r->current.valid = 1;
            r->lease_epoch = lease_epoch;
            r->rotation_seq = rotation_seq;
            r->now_ms = now_ms;
            if (use_override) r->use_clock_override = 1;
            res = 0;
        }
    }
    if (key && key_len > 0) OPENSSL_cleanse(key, key_len);
    return res;
}

int64_t cm_tls_stek_attach(int64_t ctx, int64_t slot) {
    if (ctx < 0 || ctx >= CM_MAXCTX || !cm_ctx[ctx]) return -3;
    if (cm_ctx_client[ctx] || !cm_ctx_tickets[ctx]) return -3;
    if (slot < 0 || slot >= CM_MAXRINGS || !cm_rings[slot].active) return -3;
    cm_ctx_stek_slot_plus1[ctx] = (int)slot + 1;
    return 0;
}

void cm_tls_stek_set_now_ms(int64_t slot, int64_t now_ms) {
    if (slot < 0 || slot >= CM_MAXRINGS || !cm_rings[slot].active) return;
    cm_rings[slot].now_ms = now_ms;
    cm_rings[slot].use_clock_override = 1;
}

void cm_tls_stek_wipe(int64_t slot) {
    if (slot < 0 || slot >= CM_MAXRINGS || !cm_rings[slot].active) return;
    OPENSSL_cleanse(&cm_rings[slot].current, sizeof(cm_rings[slot].current));
    OPENSSL_cleanse(&cm_rings[slot].previous, sizeof(cm_rings[slot].previous));
    cm_rings[slot].current.valid = 0;
    cm_rings[slot].previous.valid = 0;
}

/* The closer: called once by Caiman, by close() or by the unwind of a cancelled riverflow. Frees the SSL and, through it, both BIOs. */
void cm_tls_free(void *p) {
    cm_tls *t = (cm_tls *)p;
    if (!t) return;
    SSL_free(t->ssl);
    free(t);
    cm_live--;
}

int64_t cm_tls_live(void) {
    return cm_live;
}
