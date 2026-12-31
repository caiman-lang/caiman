/* std/kms/cm_kms.c: Stage-F2 KMS handles (Dek, KmsClient, KmsSecret, PlaintextBytes),
   CMKMS1 AEAD + independent key-commitment (alg_id 1 HKDF-SHA256+AES-256-GCM, alg_id 2
   XChaCha20-Poly1305) with branchless verification, synchronized process-wide bounded LRU
   DEK cache (O6) driven by Caiman monotonic_ms(), LocalHsmMock, SIGTERM drain, and AWS SigV4. */
#define _POSIX_C_SOURCE 200809L

#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/kdf.h>
#include <openssl/rand.h>
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
#include <openssl/core_names.h>
#include <openssl/params.h>
#endif

#if OPENSSL_VERSION_NUMBER < 0x10101000L
#error "std/kms needs OpenSSL 1.1.1 or later"
#endif

/* Weak fail-closed fallbacks overridden by strong symbols in std/crypto/cm_crypto_ext.c
   whenever crypto_ext_ready() is linked; lets pure-Caiman TestEnvelopeStore binaries link cleanly. */
__attribute__((weak)) void cm_hchacha20(const uint8_t key[32], const uint8_t nonce16[16], uint8_t subkey_out[32]) {
    (void)key; (void)nonce16;
    if (subkey_out) OPENSSL_cleanse(subkey_out, 32);
}

__attribute__((weak)) int cm_blake2b_keyed(const uint8_t *key, size_t key_len, const uint8_t *data, size_t data_len, uint8_t *out, size_t out_len) {
    (void)key; (void)key_len; (void)data; (void)data_len;
    if (out && out_len > 0) OPENSSL_cleanse(out, out_len);
    return -1;
}

#define CM_KMS_MAX_PT       1048576u
#define CM_KMS_MAX_AAD      65536u
#define CM_KMS_MAX_SECRET   8192u
#define CM_KMS_MAX_STR      4096u
#define CM_KMS_LRU_CAP      512
#define CM_KMS_MOCK_CAP     1024
#define CM_KMS_TLS_CTX_CAP  16

#define CM_KMS_ERR_OK           0
#define CM_KMS_ERR_SHREDDED     1
#define CM_KMS_ERR_INTEGRITY    2
#define CM_KMS_ERR_AUTH         3
#define CM_KMS_ERR_UNAVAILABLE  4
#define CM_KMS_ERR_INVALID      5
#define CM_KMS_ERR_RATELIMIT    6
#define CM_KMS_ERR_INTERNAL     7

#define CM_KMS_OVERHEAD_V1_GCM  156u
#define CM_KMS_OVERHEAD_V1_XCH  148u

static const uint8_t CM_KMS_MAGIC[6] = { 'C', 'M', 'K', 'M', 'S', '1' };

typedef struct {
    uint8_t dek[32];
    uint8_t subject_key_id[32];
    uint8_t kek_id_hash[32];
    uint8_t alg_id;
} cm_kms_dek;

typedef struct {
    uint8_t *buf;
    size_t len;
} cm_kms_pt;

typedef struct {
    uint8_t *buf;
    size_t len;
} cm_kms_secret;

typedef struct {
    int64_t backend;
    uint8_t alg_id;
    uint8_t endpoint_hash[32];
    uint8_t kek_id_hash[32];
    uint8_t *cred;
    size_t cred_len;
    char *endpoint;
    char *kek_id;
    char *region;
    char *access_key_id;
    char *ca_path;
    int64_t cache_ttl_ms;
    int64_t cache_max_entries;
    int64_t last_err;
} cm_kms_client;

typedef struct {
    int used;
    uint8_t endpoint_hash[32];
    uint8_t kek_id_hash[32];
    uint8_t subject_key_id[32];
    uint8_t wrapped_hash[32];
    uint8_t dek[32];
    int64_t expires_at_ms;
    uint64_t lru_seq;
} cm_kms_lru_entry;

typedef struct {
    int used;
    int shredded;
    uint8_t kek_id_hash[32];
    uint8_t subject_key_id[32];
    uint8_t wrap_key[32];
} cm_kms_mock_subj;

typedef struct {
    int used;
    char *ca_path;
    int64_t ctx_id;
} cm_kms_tls_entry;

static pthread_mutex_t g_kms_mu = PTHREAD_MUTEX_INITIALIZER;
static int64_t g_cleanse_count = 0;
static int64_t g_dek_live = 0;
static int64_t g_pt_live = 0;
static int64_t g_secret_live = 0;
static int64_t g_client_live = 0;

static cm_kms_lru_entry g_lru[CM_KMS_LRU_CAP];
static uint64_t g_lru_clock = 0;
static int g_atexit_armed = 0;

static cm_kms_mock_subj g_mock[CM_KMS_MOCK_CAP];
static cm_kms_tls_entry g_tls_ctxs[CM_KMS_TLS_CTX_CAP];

static volatile sig_atomic_t g_term_flag = 0;
static struct sigaction g_prev_term;
static int g_term_installed = 0;

/* ---------- Helpers (every static inline marked unused for -Wall -Wextra -Werror) ---------- */

__attribute__((unused)) static inline void cm_kms_cleanse_out(uint8_t *out, size_t outn) {
    if (out && outn > 0u) {
        OPENSSL_cleanse(out, outn);
    }
}

__attribute__((unused)) static inline void cm_cleanse_counted_unlocked(void *ptr, size_t len) {
    if (ptr && len > 0) {
        OPENSSL_cleanse(ptr, len);
    }
    g_cleanse_count++;
}

__attribute__((unused)) static inline void cm_cleanse_counted(void *ptr, size_t len) {
    if (ptr && len > 0) {
        OPENSSL_cleanse(ptr, len);
    }
    pthread_mutex_lock(&g_kms_mu);
    g_cleanse_count++;
    pthread_mutex_unlock(&g_kms_mu);
}

__attribute__((unused)) static inline void cm_put_be32(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xffu);
    p[1] = (uint8_t)((v >> 16) & 0xffu);
    p[2] = (uint8_t)((v >> 8) & 0xffu);
    p[3] = (uint8_t)(v & 0xffu);
}

__attribute__((unused)) static inline uint32_t cm_get_be32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

__attribute__((unused)) static inline void cm_hex_lower(const uint8_t *in, size_t n, char *out) {
    static const char H[] = "0123456789abcdef";
    for (size_t i = 0; i < n; i++) {
        out[i * 2] = H[(in[i] >> 4) & 0xfu];
        out[i * 2 + 1] = H[in[i] & 0xfu];
    }
}

static char *cm_dup_str(const char *p, size_t n) {
    if (n > CM_KMS_MAX_STR) return NULL;
    if (n > 0 && (!p || memchr(p, 0, n) != NULL)) return NULL;
    char *s = (char *)malloc(n + 1);
    if (!s) return NULL;
    if (n > 0) memcpy(s, p, n);
    s[n] = '\0';
    return s;
}

static int cm_sha256_raw(const uint8_t *data, size_t n, uint8_t out[32]) {
    if (!out || (n > 0 && !data)) {
        if (out) OPENSSL_cleanse(out, 32);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *dp = (n == 0) ? &dummy : data;
    unsigned int len = 0;
    int ok = (EVP_Digest(dp, n, out, &len, EVP_sha256(), NULL) == 1 && len == 32);
    ERR_clear_error();
    if (!ok) OPENSSL_cleanse(out, 32);
    return ok ? 0 : -1;
}

static int cm_hmac_sha256_raw(const uint8_t *key, size_t kn, const uint8_t *data, size_t dn, uint8_t out[32]) {
    if (!out || kn > (size_t)INT_MAX || (kn > 0 && !key) || (dn > 0 && !data)) {
        if (out) OPENSSL_cleanse(out, 32);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *kp = (kn == 0) ? &dummy : key;
    const uint8_t *dp = (dn == 0) ? &dummy : data;
    unsigned int len = 0;
    int ok = (HMAC(EVP_sha256(), kp, (int)kn, dp, dn, out, &len) != NULL && len == 32);
    ERR_clear_error();
    if (!ok) OPENSSL_cleanse(out, 32);
    return ok ? 0 : -1;
}

static int cm_hkdf_sha256_raw(const uint8_t *ikm, size_t ikmn,
                              const uint8_t *salt, size_t saltn,
                              const uint8_t *info, size_t infon,
                              uint8_t *out, size_t outn) {
    if (!out || outn < 1 || outn > 8160 ||
        (ikmn > 0 && !ikm) || (saltn > 0 && !salt) || (infon > 0 && !info)) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *ip = (ikmn == 0) ? &dummy : ikm;
    const uint8_t *sp = (saltn == 0) ? &dummy : salt;
    const uint8_t *np = (infon == 0) ? &dummy : info;
    int ok = 0;
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    EVP_KDF *kdf = EVP_KDF_fetch(NULL, "HKDF", NULL);
    if (kdf) {
        EVP_KDF_CTX *kctx = EVP_KDF_CTX_new(kdf);
        if (kctx) {
            OSSL_PARAM params[5];
            params[0] = OSSL_PARAM_construct_utf8_string(OSSL_KDF_PARAM_DIGEST, (char *)"SHA256", 0);
            params[1] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_KEY, (void *)ip, ikmn);
            params[2] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_SALT, (void *)sp, saltn);
            params[3] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_INFO, (void *)np, infon);
            params[4] = OSSL_PARAM_construct_end();
            ok = (EVP_KDF_derive(kctx, out, outn, params) == 1);
            EVP_KDF_CTX_free(kctx);
        }
        EVP_KDF_free(kdf);
    }
#else
    if (saltn > (size_t)INT_MAX || ikmn > (size_t)INT_MAX || infon > (size_t)INT_MAX) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    EVP_PKEY_CTX *pctx = EVP_PKEY_CTX_new_id(EVP_PKEY_HKDF, NULL);
    if (pctx) {
        size_t len = outn;
        if (EVP_PKEY_derive_init(pctx) == 1 &&
            EVP_PKEY_CTX_set_hkdf_md(pctx, EVP_sha256()) == 1 &&
            EVP_PKEY_CTX_set1_hkdf_salt(pctx, sp, (int)saltn) == 1 &&
            EVP_PKEY_CTX_set1_hkdf_key(pctx, ip, (int)ikmn) == 1 &&
            EVP_PKEY_CTX_add1_hkdf_info(pctx, np, (int)infon) == 1 &&
            EVP_PKEY_derive(pctx, out, &len) == 1 && len == outn) {
            ok = 1;
        }
        EVP_PKEY_CTX_free(pctx);
    }
#endif
    ERR_clear_error();
    if (!ok) OPENSSL_cleanse(out, outn);
    return ok ? 0 : -1;
}

static int cm_aead_gcm_seal(const uint8_t key[32], const uint8_t iv12[12],
                            const uint8_t *aad, size_t an,
                            const uint8_t *pt, size_t ptn,
                            uint8_t *ct_out, uint8_t tag_out[16]) {
    if (!key || !iv12 || !tag_out || ptn > CM_KMS_MAX_PT || an > (size_t)INT_MAX ||
        (an > 0 && !aad) || (ptn > 0 && (!pt || !ct_out))) {
        if (ct_out && ptn > 0 && ptn <= CM_KMS_MAX_PT) OPENSSL_cleanse(ct_out, ptn);
        if (tag_out) OPENSSL_cleanse(tag_out, 16);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *ap = (an == 0) ? &dummy : aad;
    const uint8_t *pp = (ptn == 0) ? &dummy : pt;
    uint8_t *cp = (ptn == 0) ? &dummy : ct_out;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) {
        if (ct_out && ptn > 0) OPENSSL_cleanse(ct_out, ptn);
        OPENSSL_cleanse(tag_out, 16);
        return -1;
    }
    int ok = 0, outl = 0, finl = 0;
    if (EVP_EncryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_EncryptInit_ex(ctx, NULL, NULL, key, iv12) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_EncryptUpdate(ctx, NULL, &outl, ap, (int)an) == 1);
        int ct_ok = (ptn == 0) ? 1 : (EVP_EncryptUpdate(ctx, cp, &outl, pp, (int)ptn) == 1);
        if (aad_ok && ct_ok &&
            EVP_EncryptFinal_ex(ctx, cp + (ptn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ptn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ptn &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_GET_TAG, 16, tag_out) == 1) {
                ok = 1;
            }
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    ERR_clear_error();
    if (!ok) {
        if (ct_out && ptn > 0) OPENSSL_cleanse(ct_out, ptn);
        OPENSSL_cleanse(tag_out, 16);
    }
    return ok ? 0 : -1;
}

static int cm_aead_gcm_open(const uint8_t key[32], const uint8_t iv12[12],
                            const uint8_t *aad, size_t an,
                            const uint8_t *ct, size_t ctn,
                            const uint8_t tag[16], uint8_t *pt_out) {
    if (!key || !iv12 || !tag || ctn > CM_KMS_MAX_PT || an > (size_t)INT_MAX ||
        (an > 0 && !aad) || (ctn > 0 && (!ct || !pt_out))) {
        if (pt_out && ctn > 0 && ctn <= CM_KMS_MAX_PT) OPENSSL_cleanse(pt_out, ctn);
        return 0;
    }
    uint8_t dummy = 0;
    const uint8_t *ap = (an == 0) ? &dummy : aad;
    const uint8_t *cp = (ctn == 0) ? &dummy : ct;
    uint8_t *pp = (ctn == 0) ? &dummy : pt_out;
    uint8_t tag_copy[16];
    memcpy(tag_copy, tag, 16);
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) {
        OPENSSL_cleanse(tag_copy, sizeof(tag_copy));
        if (pt_out && ctn > 0) OPENSSL_cleanse(pt_out, ctn);
        return 0;
    }
    int ok = 0, outl = 0, finl = 0;
    if (EVP_DecryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_DecryptInit_ex(ctx, NULL, NULL, key, iv12) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_DecryptUpdate(ctx, NULL, &outl, ap, (int)an) == 1);
        int pt_ok = (ctn == 0) ? 1 : (EVP_DecryptUpdate(ctx, pp, &outl, cp, (int)ctn) == 1);
        if (aad_ok && pt_ok &&
            EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_TAG, 16, tag_copy) == 1 &&
            EVP_DecryptFinal_ex(ctx, pp + (ctn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ctn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ctn) ok = 1;
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(tag_copy, sizeof(tag_copy));
    ERR_clear_error();
    if (!ok && pt_out && ctn > 0) OPENSSL_cleanse(pt_out, ctn);
    return ok;
}

static int cm_aead_chacha_seal(const uint8_t key[32], const uint8_t iv12[12],
                               const uint8_t *aad, size_t an,
                               const uint8_t *pt, size_t ptn,
                               uint8_t *ct_out, uint8_t tag_out[16]) {
    if (!key || !iv12 || !tag_out || ptn > CM_KMS_MAX_PT || an > (size_t)INT_MAX ||
        (an > 0 && !aad) || (ptn > 0 && (!pt || !ct_out))) {
        if (ct_out && ptn > 0 && ptn <= CM_KMS_MAX_PT) OPENSSL_cleanse(ct_out, ptn);
        if (tag_out) OPENSSL_cleanse(tag_out, 16);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *ap = (an == 0) ? &dummy : aad;
    const uint8_t *pp = (ptn == 0) ? &dummy : pt;
    uint8_t *cp = (ptn == 0) ? &dummy : ct_out;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) {
        if (ct_out && ptn > 0) OPENSSL_cleanse(ct_out, ptn);
        OPENSSL_cleanse(tag_out, 16);
        return -1;
    }
    int ok = 0, outl = 0, finl = 0;
    if (EVP_EncryptInit_ex(ctx, EVP_chacha20_poly1305(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_IVLEN, 12, NULL) == 1 &&
        EVP_EncryptInit_ex(ctx, NULL, NULL, key, iv12) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_EncryptUpdate(ctx, NULL, &outl, ap, (int)an) == 1);
        int ct_ok = (ptn == 0) ? 1 : (EVP_EncryptUpdate(ctx, cp, &outl, pp, (int)ptn) == 1);
        if (aad_ok && ct_ok &&
            EVP_EncryptFinal_ex(ctx, cp + (ptn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ptn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ptn &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_GET_TAG, 16, tag_out) == 1) {
                ok = 1;
            }
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    ERR_clear_error();
    if (!ok) {
        if (ct_out && ptn > 0) OPENSSL_cleanse(ct_out, ptn);
        OPENSSL_cleanse(tag_out, 16);
    }
    return ok ? 0 : -1;
}

static int cm_aead_chacha_open(const uint8_t key[32], const uint8_t iv12[12],
                               const uint8_t *aad, size_t an,
                               const uint8_t *ct, size_t ctn,
                               const uint8_t tag[16], uint8_t *pt_out) {
    if (!key || !iv12 || !tag || ctn > CM_KMS_MAX_PT || an > (size_t)INT_MAX ||
        (an > 0 && !aad) || (ctn > 0 && (!ct || !pt_out))) {
        if (pt_out && ctn > 0 && ctn <= CM_KMS_MAX_PT) OPENSSL_cleanse(pt_out, ctn);
        return 0;
    }
    uint8_t dummy = 0;
    const uint8_t *ap = (an == 0) ? &dummy : aad;
    const uint8_t *cp = (ctn == 0) ? &dummy : ct;
    uint8_t *pp = (ctn == 0) ? &dummy : pt_out;
    uint8_t tag_copy[16];
    memcpy(tag_copy, tag, 16);
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) {
        OPENSSL_cleanse(tag_copy, sizeof(tag_copy));
        if (pt_out && ctn > 0) OPENSSL_cleanse(pt_out, ctn);
        return 0;
    }
    int ok = 0, outl = 0, finl = 0;
    if (EVP_DecryptInit_ex(ctx, EVP_chacha20_poly1305(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_IVLEN, 12, NULL) == 1 &&
        EVP_DecryptInit_ex(ctx, NULL, NULL, key, iv12) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_DecryptUpdate(ctx, NULL, &outl, ap, (int)an) == 1);
        int pt_ok = (ctn == 0) ? 1 : (EVP_DecryptUpdate(ctx, pp, &outl, cp, (int)ctn) == 1);
        if (aad_ok && pt_ok &&
            EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_TAG, 16, tag_copy) == 1 &&
            EVP_DecryptFinal_ex(ctx, pp + (ctn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ctn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ctn) ok = 1;
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(tag_copy, sizeof(tag_copy));
    ERR_clear_error();
    if (!ok && pt_out && ctn > 0) OPENSSL_cleanse(pt_out, ctn);
    return ok;
}

/* ---------- Process-wide synchronized LRU cache (O6) ---------- */

static int64_t cm_lru_evict_all_unlocked(void) {
    int64_t n = 0;
    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (g_lru[i].used) {
            cm_cleanse_counted_unlocked(g_lru[i].dek, sizeof(g_lru[i].dek));
            OPENSSL_cleanse(&g_lru[i], sizeof(g_lru[i]));
            g_lru[i].used = 0;
            n++;
        }
    }
    return n;
}

static void cm_kms_atexit_drain(void) {
    pthread_mutex_lock(&g_kms_mu);
    (void)cm_lru_evict_all_unlocked();
    for (int i = 0; i < CM_KMS_MOCK_CAP; i++) {
        if (g_mock[i].used) {
            OPENSSL_cleanse(g_mock[i].wrap_key, sizeof(g_mock[i].wrap_key));
        }
    }
    for (int i = 0; i < CM_KMS_TLS_CTX_CAP; i++) {
        if (g_tls_ctxs[i].used) {
            free(g_tls_ctxs[i].ca_path);
            g_tls_ctxs[i].ca_path = NULL;
            g_tls_ctxs[i].used = 0;
        }
    }
    pthread_mutex_unlock(&g_kms_mu);
}

static void cm_arm_atexit_unlocked(void) {
    if (!g_atexit_armed) {
        g_atexit_armed = 1;
        (void)atexit(cm_kms_atexit_drain);
    }
}

static int64_t cm_lru_evict_subject_unlocked(const uint8_t subj[32]) {
    int64_t n = 0;
    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (g_lru[i].used && CRYPTO_memcmp(g_lru[i].subject_key_id, subj, 32) == 0) {
            cm_cleanse_counted_unlocked(g_lru[i].dek, sizeof(g_lru[i].dek));
            OPENSSL_cleanse(&g_lru[i], sizeof(g_lru[i]));
            g_lru[i].used = 0;
            n++;
        }
    }
    return n;
}

static int64_t cm_lru_evict_client_unlocked(const uint8_t ep_hash[32], const uint8_t kek_hash[32]) {
    int64_t n = 0;
    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (g_lru[i].used &&
            CRYPTO_memcmp(g_lru[i].endpoint_hash, ep_hash, 32) == 0 &&
            CRYPTO_memcmp(g_lru[i].kek_id_hash, kek_hash, 32) == 0) {
            cm_cleanse_counted_unlocked(g_lru[i].dek, sizeof(g_lru[i].dek));
            OPENSSL_cleanse(&g_lru[i], sizeof(g_lru[i]));
            g_lru[i].used = 0;
            n++;
        }
    }
    return n;
}

static int cm_lru_lookup_unlocked(const cm_kms_client *c, const uint8_t subj[32],
                                  const uint8_t wrapped_hash[32],
                                  int64_t now_mono_ms, uint8_t out_dek[32]) {
    if (!c || c->cache_ttl_ms <= 0 || now_mono_ms < 0) return 0;
    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (g_lru[i].used &&
            CRYPTO_memcmp(g_lru[i].endpoint_hash, c->endpoint_hash, 32) == 0 &&
            CRYPTO_memcmp(g_lru[i].kek_id_hash, c->kek_id_hash, 32) == 0 &&
            CRYPTO_memcmp(g_lru[i].subject_key_id, subj, 32) == 0 &&
            CRYPTO_memcmp(g_lru[i].wrapped_hash, wrapped_hash, 32) == 0) {
            if (now_mono_ms >= g_lru[i].expires_at_ms) {
                cm_cleanse_counted_unlocked(g_lru[i].dek, sizeof(g_lru[i].dek));
                OPENSSL_cleanse(&g_lru[i], sizeof(g_lru[i]));
                g_lru[i].used = 0;
                return 0;
            }
            g_lru[i].lru_seq = ++g_lru_clock;
            memcpy(out_dek, g_lru[i].dek, 32);
            return 1;
        }
    }
    return 0;
}

static void cm_lru_insert_unlocked(const cm_kms_client *c, const uint8_t subj[32],
                                   const uint8_t wrapped_hash[32],
                                   const uint8_t dek[32], int64_t now_mono_ms) {
    if (!c || c->cache_ttl_ms <= 0 || c->cache_max_entries <= 0 || now_mono_ms < 0) return;
    cm_arm_atexit_unlocked();
    int64_t cap = c->cache_max_entries;
    if (cap > CM_KMS_LRU_CAP) cap = CM_KMS_LRU_CAP;

    int existing = -1;
    int free_slot = -1;
    int64_t scope_count = 0;
    int oldest_scope = -1;
    uint64_t oldest_scope_seq = UINT64_MAX;
    int oldest_any = -1;
    uint64_t oldest_any_seq = UINT64_MAX;

    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (!g_lru[i].used) {
            if (free_slot < 0) free_slot = i;
            continue;
        }
        if (now_mono_ms >= g_lru[i].expires_at_ms) {
            cm_cleanse_counted_unlocked(g_lru[i].dek, sizeof(g_lru[i].dek));
            OPENSSL_cleanse(&g_lru[i], sizeof(g_lru[i]));
            g_lru[i].used = 0;
            if (free_slot < 0) free_slot = i;
            continue;
        }
        if (g_lru[i].lru_seq < oldest_any_seq) {
            oldest_any_seq = g_lru[i].lru_seq;
            oldest_any = i;
        }
        if (CRYPTO_memcmp(g_lru[i].endpoint_hash, c->endpoint_hash, 32) == 0 &&
            CRYPTO_memcmp(g_lru[i].kek_id_hash, c->kek_id_hash, 32) == 0) {
            if (CRYPTO_memcmp(g_lru[i].subject_key_id, subj, 32) == 0) {
                existing = i;
            }
            scope_count++;
            if (g_lru[i].lru_seq < oldest_scope_seq) {
                oldest_scope_seq = g_lru[i].lru_seq;
                oldest_scope = i;
            }
        }
    }

    int target = existing;
    if (target < 0) {
        if (scope_count >= cap && oldest_scope >= 0) {
            cm_cleanse_counted_unlocked(g_lru[oldest_scope].dek, sizeof(g_lru[oldest_scope].dek));
            OPENSSL_cleanse(&g_lru[oldest_scope], sizeof(g_lru[oldest_scope]));
            g_lru[oldest_scope].used = 0;
            target = oldest_scope;
        } else if (free_slot >= 0) {
            target = free_slot;
        } else if (oldest_any >= 0) {
            cm_cleanse_counted_unlocked(g_lru[oldest_any].dek, sizeof(g_lru[oldest_any].dek));
            OPENSSL_cleanse(&g_lru[oldest_any], sizeof(g_lru[oldest_any]));
            g_lru[oldest_any].used = 0;
            target = oldest_any;
        } else {
            return;
        }
    } else {
        cm_cleanse_counted_unlocked(g_lru[target].dek, sizeof(g_lru[target].dek));
    }

    int64_t exp_ms = (now_mono_ms > INT64_MAX - c->cache_ttl_ms)
                         ? INT64_MAX
                         : (now_mono_ms + c->cache_ttl_ms);
    g_lru[target].used = 1;
    memcpy(g_lru[target].endpoint_hash, c->endpoint_hash, 32);
    memcpy(g_lru[target].kek_id_hash, c->kek_id_hash, 32);
    memcpy(g_lru[target].subject_key_id, subj, 32);
    memcpy(g_lru[target].wrapped_hash, wrapped_hash, 32);
    memcpy(g_lru[target].dek, dek, 32);
    g_lru[target].expires_at_ms = exp_ms;
    g_lru[target].lru_seq = ++g_lru_clock;
}

/* ---------- Stage-F2 Handle Lifecycle ---------- */

void *cm_kms_secret_new(const uint8_t *raw, size_t n) {
    if (n < 1 || n > CM_KMS_MAX_SECRET || !raw) return NULL;
    cm_kms_secret *s = (cm_kms_secret *)calloc(1, sizeof(*s));
    if (!s) return NULL;
    s->buf = (uint8_t *)malloc(n);
    if (!s->buf) {
        free(s);
        return NULL;
    }
    memcpy(s->buf, raw, n);
    s->len = n;
    pthread_mutex_lock(&g_kms_mu);
    g_secret_live++;
    pthread_mutex_unlock(&g_kms_mu);
    return s;
}

void cm_kms_secret_free(void *p) {
    cm_kms_secret *s = (cm_kms_secret *)p;
    if (!s) return;
    if (s->buf) {
        cm_cleanse_counted(s->buf, s->len);
        free(s->buf);
    } else {
        cm_cleanse_counted(s, sizeof(*s));
    }
    OPENSSL_cleanse(s, sizeof(*s));
    free(s);
    pthread_mutex_lock(&g_kms_mu);
    g_secret_live--;
    pthread_mutex_unlock(&g_kms_mu);
}

void *cm_kms_dek_new(const uint8_t *raw_dek, size_t rn,
                     const uint8_t *subj, size_t sn,
                     const uint8_t *kekh, size_t kn,
                     int64_t alg_id) {
    if (rn != 32 || sn != 32 || kn != 32 || !raw_dek || !subj || !kekh) return NULL;
    if (alg_id != 1 && alg_id != 2) return NULL;
    cm_kms_dek *d = (cm_kms_dek *)calloc(1, sizeof(*d));
    if (!d) return NULL;
    memcpy(d->dek, raw_dek, 32);
    memcpy(d->subject_key_id, subj, 32);
    memcpy(d->kek_id_hash, kekh, 32);
    d->alg_id = (uint8_t)alg_id;
    pthread_mutex_lock(&g_kms_mu);
    g_dek_live++;
    pthread_mutex_unlock(&g_kms_mu);
    return d;
}

void cm_kms_dek_free(void *p) {
    cm_kms_dek *d = (cm_kms_dek *)p;
    if (!d) return;
    cm_cleanse_counted(d, sizeof(*d));
    free(d);
    pthread_mutex_lock(&g_kms_mu);
    g_dek_live--;
    pthread_mutex_unlock(&g_kms_mu);
}

int64_t cm_kms_dek_alg(void *p) {
    cm_kms_dek *d = (cm_kms_dek *)p;
    return d ? (int64_t)d->alg_id : -1;
}

int64_t cm_kms_dek_subject_id(void *p, uint8_t *out, size_t outn) {
    cm_kms_dek *d = (cm_kms_dek *)p;
    if (!d || !out || outn < 32) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, d->subject_key_id, 32);
    return 32;
}

int64_t cm_kms_dek_kek_hash(void *p, uint8_t *out, size_t outn) {
    cm_kms_dek *d = (cm_kms_dek *)p;
    if (!d || !out || outn < 32) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, d->kek_id_hash, 32);
    return 32;
}

int64_t cm_kms_dek_export_b64(void *p, uint8_t *out, size_t outn) {
    cm_kms_dek *d = (cm_kms_dek *)p;
    if (!d || !out || outn < 44) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    uint8_t tmp[48];
    int n = EVP_EncodeBlock(tmp, d->dek, 32);
    if (n != 44) {
        OPENSSL_cleanse(tmp, sizeof(tmp));
        OPENSSL_cleanse(out, outn);
        return -2;
    }
    memcpy(out, tmp, 44);
    OPENSSL_cleanse(tmp, sizeof(tmp));
    return 44;
}

void cm_kms_pt_free(void *p) {
    cm_kms_pt *pt = (cm_kms_pt *)p;
    if (!pt) return;
    if (pt->buf && pt->len > 0) {
        cm_cleanse_counted(pt->buf, pt->len);
        free(pt->buf);
    } else {
        if (pt->buf) free(pt->buf);
        cm_cleanse_counted(pt, sizeof(*pt));
    }
    OPENSSL_cleanse(pt, sizeof(*pt));
    free(pt);
    pthread_mutex_lock(&g_kms_mu);
    g_pt_live--;
    pthread_mutex_unlock(&g_kms_mu);
}

int64_t cm_kms_pt_len(void *p) {
    cm_kms_pt *pt = (cm_kms_pt *)p;
    return pt ? (int64_t)pt->len : -1;
}

int64_t cm_kms_pt_copy_into(void *p, uint8_t *out, size_t outn) {
    cm_kms_pt *pt = (cm_kms_pt *)p;
    if (!pt) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    if (pt->len == 0) return 0;
    if (!out || outn < pt->len) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, pt->buf, pt->len);
    return (int64_t)pt->len;
}

/* ---------- KmsClient lifecycle ---------- */

/* meta_pack layout: u32 ep_len || ep || u32 kek_len || kek || u32 reg_len || reg ||
   u32 ak_len || ak || u32 ca_len || ca */
static int cm_unpack_str(const uint8_t *b, size_t n, size_t *pos, char **out) {
    if (*pos + 4 > n) return -1;
    uint32_t slen = cm_get_be32(b + *pos);
    *pos += 4;
    if (slen > CM_KMS_MAX_STR || *pos + slen > n) return -1;
    *out = cm_dup_str((const char *)(b + *pos), slen);
    if (!*out) return -1;
    *pos += slen;
    return 0;
}

static void cm_free_client_fields(cm_kms_client *c) {
    if (!c) return;
    if (c->cred) {
        if (c->cred_len > 0) cm_cleanse_counted(c->cred, c->cred_len);
        free(c->cred);
    }
    free(c->endpoint);
    free(c->kek_id);
    free(c->region);
    free(c->access_key_id);
    free(c->ca_path);
    OPENSSL_cleanse(c, sizeof(*c));
    free(c);
}

static void *cm_client_new_common(int64_t backend, int64_t alg_id, int64_t cache_ttl_ms,
                                  int64_t cache_max_entries, const uint8_t *meta, size_t mn,
                                  const cm_kms_secret *sec) {
    if (backend < 0 || backend > 3) return NULL;
    if (alg_id != 1 && alg_id != 2) return NULL;
    if (cache_ttl_ms < 0 || cache_max_entries < 0 || cache_max_entries > CM_KMS_LRU_CAP) return NULL;
    if (!meta || mn < 20) return NULL;

    cm_kms_client *c = (cm_kms_client *)calloc(1, sizeof(*c));
    if (!c) return NULL;
    c->backend = backend;
    c->alg_id = (uint8_t)alg_id;
    c->cache_ttl_ms = cache_ttl_ms;
    c->cache_max_entries = (cache_ttl_ms > 0 && cache_max_entries == 0) ? 64 : cache_max_entries;
    c->last_err = CM_KMS_ERR_OK;

    size_t pos = 0;
    if (cm_unpack_str(meta, mn, &pos, &c->endpoint) != 0 ||
        cm_unpack_str(meta, mn, &pos, &c->kek_id) != 0 ||
        cm_unpack_str(meta, mn, &pos, &c->region) != 0 ||
        cm_unpack_str(meta, mn, &pos, &c->access_key_id) != 0 ||
        cm_unpack_str(meta, mn, &pos, &c->ca_path) != 0 ||
        pos != mn) {
        cm_free_client_fields(c);
        return NULL;
    }

    if (cm_sha256_raw((const uint8_t *)c->endpoint, strlen(c->endpoint), c->endpoint_hash) != 0 ||
        cm_sha256_raw((const uint8_t *)c->kek_id, strlen(c->kek_id), c->kek_id_hash) != 0) {
        cm_free_client_fields(c);
        return NULL;
    }

    if (sec != NULL) {
        if (!sec->buf || sec->len < 1 || sec->len > CM_KMS_MAX_SECRET) {
            cm_free_client_fields(c);
            return NULL;
        }
        c->cred = (uint8_t *)malloc(sec->len);
        if (!c->cred) {
            cm_free_client_fields(c);
            return NULL;
        }
        memcpy(c->cred, sec->buf, sec->len);
        c->cred_len = sec->len;
    }

    pthread_mutex_lock(&g_kms_mu);
    cm_arm_atexit_unlocked();
    g_client_live++;
    pthread_mutex_unlock(&g_kms_mu);
    return c;
}

void *cm_kms_client_new_mock(int64_t alg_id, int64_t cache_ttl_ms, int64_t cache_max_entries,
                             const uint8_t *meta, size_t mn) {
    return cm_client_new_common(0, alg_id, cache_ttl_ms, cache_max_entries, meta, mn, NULL);
}

void *cm_kms_client_new_authed(int64_t backend, int64_t alg_id, int64_t cache_ttl_ms,
                               int64_t cache_max_entries, const uint8_t *meta, size_t mn,
                               void *sec_p) {
    if (!sec_p) return NULL;
    return cm_client_new_common(backend, alg_id, cache_ttl_ms, cache_max_entries, meta, mn,
                                (const cm_kms_secret *)sec_p);
}

void cm_kms_client_free(void *p) {
    cm_kms_client *c = (cm_kms_client *)p;
    if (!c) return;
    pthread_mutex_lock(&g_kms_mu);
    if (c->cache_ttl_ms > 0) {
        (void)cm_lru_evict_client_unlocked(c->endpoint_hash, c->kek_id_hash);
    }
    g_client_live--;
    pthread_mutex_unlock(&g_kms_mu);
    cm_free_client_fields(c);
}

int64_t cm_kms_client_info(void *p, int64_t which) {
    cm_kms_client *c = (cm_kms_client *)p;
    if (!c) return -1;
    if (which == 0) return c->backend;
    if (which == 1) return (int64_t)c->alg_id;
    if (which == 2) return c->cache_ttl_ms;
    if (which == 3) return c->last_err;
    return -1;
}

int64_t cm_kms_client_kek_hash(void *p, uint8_t *out, size_t outn) {
    cm_kms_client *c = (cm_kms_client *)p;
    if (!c || !out || outn < 32) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, c->kek_id_hash, 32);
    return 32;
}

int64_t cm_kms_client_get_str(void *p, int64_t field, uint8_t *out, size_t outn) {
    cm_kms_client *c = (cm_kms_client *)p;
    if (!c || !out) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    const char *s = NULL;
    if (field == 0) s = c->endpoint;
    else if (field == 1) s = c->kek_id;
    else if (field == 2) s = c->region;
    else if (field == 3) s = c->access_key_id;
    else if (field == 4) s = c->ca_path;
    else {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    size_t n = s ? strlen(s) : 0;
    if (n > outn) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    if (n > 0) memcpy(out, s, n);
    return (int64_t)n;
}

int64_t cm_kms_client_vault_hdr(void *p, uint8_t *out, size_t outn) {
    cm_kms_client *c = (cm_kms_client *)p;
    if (!c || !c->cred || c->cred_len == 0 || !out) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    const char *pfx = "X-Vault-Token: ";
    const size_t pfx_len = 15;
    size_t need = pfx_len + c->cred_len + 2;
    if (outn < need) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, pfx, pfx_len);
    memcpy(out + pfx_len, c->cred, c->cred_len);
    out[pfx_len + c->cred_len] = '\r';
    out[pfx_len + c->cred_len + 1] = '\n';
    return (int64_t)need;
}

/* ---------- LocalHsmMock backend (in-process synchronized HSM) ---------- */

static cm_kms_mock_subj *cm_mock_find_unlocked(const uint8_t kekh[32], const uint8_t subj[32]) {
    for (int i = 0; i < CM_KMS_MOCK_CAP; i++) {
        if (g_mock[i].used &&
            CRYPTO_memcmp(g_mock[i].kek_id_hash, kekh, 32) == 0 &&
            CRYPTO_memcmp(g_mock[i].subject_key_id, subj, 32) == 0) {
            return &g_mock[i];
        }
    }
    return NULL;
}

static cm_kms_mock_subj *cm_mock_get_or_create_unlocked(const uint8_t kekh[32], const uint8_t subj[32]) {
    cm_kms_mock_subj *m = cm_mock_find_unlocked(kekh, subj);
    if (m) return m;
    for (int i = 0; i < CM_KMS_MOCK_CAP; i++) {
        if (!g_mock[i].used) {
            if (RAND_bytes(g_mock[i].wrap_key, 32) != 1) {
                ERR_clear_error();
                return NULL;
            }
            g_mock[i].used = 1;
            g_mock[i].shredded = 0;
            memcpy(g_mock[i].kek_id_hash, kekh, 32);
            memcpy(g_mock[i].subject_key_id, subj, 32);
            return &g_mock[i];
        }
    }
    return NULL;
}

int64_t cm_kms_mock_generate_dek(void *client_p, const uint8_t *subj, size_t sn,
                                 uint8_t *out_wrapped, size_t outn) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    if (!c || c->backend != 0 || sn != 32 || !subj || !out_wrapped || outn < 60) {
        if (c) c->last_err = CM_KMS_ERR_INVALID;
        cm_kms_cleanse_out(out_wrapped, outn);
        return -1;
    }
    uint8_t wrap_key[32];
    pthread_mutex_lock(&g_kms_mu);
    cm_kms_mock_subj *m = cm_mock_get_or_create_unlocked(c->kek_id_hash, subj);
    if (!m) {
        pthread_mutex_unlock(&g_kms_mu);
        c->last_err = CM_KMS_ERR_INTERNAL;
        cm_kms_cleanse_out(out_wrapped, outn);
        return -2;
    }
    if (m->shredded) {
        pthread_mutex_unlock(&g_kms_mu);
        c->last_err = CM_KMS_ERR_SHREDDED;
        cm_kms_cleanse_out(out_wrapped, outn);
        return -3;
    }
    memcpy(wrap_key, m->wrap_key, 32);
    pthread_mutex_unlock(&g_kms_mu);

    uint8_t dek[32];
    uint8_t iv12[12];
    uint8_t aad[64];
    memcpy(aad, c->kek_id_hash, 32);
    memcpy(aad + 32, subj, 32);
    int rc = -2;
    if (RAND_bytes(dek, 32) == 1 && RAND_bytes(iv12, 12) == 1) {
        memcpy(out_wrapped, iv12, 12);
        if (cm_aead_gcm_seal(wrap_key, iv12, aad, 64, dek, 32, out_wrapped + 12, out_wrapped + 44) == 0) {
            rc = 60;
            c->last_err = CM_KMS_ERR_OK;
        } else {
            c->last_err = CM_KMS_ERR_INTERNAL;
        }
    } else {
        ERR_clear_error();
        c->last_err = CM_KMS_ERR_INTERNAL;
    }
    cm_cleanse_counted(dek, sizeof(dek));
    OPENSSL_cleanse(wrap_key, sizeof(wrap_key));
    OPENSSL_cleanse(iv12, sizeof(iv12));
    OPENSSL_cleanse(aad, sizeof(aad));
    if (rc < 0) OPENSSL_cleanse(out_wrapped, outn);
    return rc;
}

void *cm_kms_mock_unwrap_dek(void *client_p, const uint8_t *subj, size_t sn,
                             const uint8_t *wrapped, size_t wn, int64_t now_mono_ms) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    if (!c || c->backend != 0 || sn != 32 || !subj || !wrapped || wn != 60 || now_mono_ms < 0) {
        if (c) c->last_err = CM_KMS_ERR_INVALID;
        return NULL;
    }
    uint8_t wh[32];
    if (cm_sha256_raw(wrapped, wn, wh) != 0) {
        c->last_err = CM_KMS_ERR_INTERNAL;
        return NULL;
    }
    uint8_t dek[32];
    pthread_mutex_lock(&g_kms_mu);
    if (cm_lru_lookup_unlocked(c, subj, wh, now_mono_ms, dek)) {
        pthread_mutex_unlock(&g_kms_mu);
        OPENSSL_cleanse(wh, sizeof(wh));
        void *h = cm_kms_dek_new(dek, 32, subj, 32, c->kek_id_hash, 32, c->alg_id);
        OPENSSL_cleanse(dek, sizeof(dek));
        c->last_err = h ? CM_KMS_ERR_OK : CM_KMS_ERR_INTERNAL;
        return h;
    }
    cm_kms_mock_subj *m = cm_mock_find_unlocked(c->kek_id_hash, subj);
    if (!m || m->shredded) {
        pthread_mutex_unlock(&g_kms_mu);
        OPENSSL_cleanse(wh, sizeof(wh));
        c->last_err = (m && m->shredded) ? CM_KMS_ERR_SHREDDED : CM_KMS_ERR_INTEGRITY;
        return NULL;
    }
    uint8_t wrap_key[32];
    memcpy(wrap_key, m->wrap_key, 32);
    pthread_mutex_unlock(&g_kms_mu);

    uint8_t aad[64];
    memcpy(aad, c->kek_id_hash, 32);
    memcpy(aad + 32, subj, 32);
    int ok = cm_aead_gcm_open(wrap_key, wrapped, aad, 64, wrapped + 12, 32, wrapped + 44, dek);
    OPENSSL_cleanse(wrap_key, sizeof(wrap_key));
    OPENSSL_cleanse(aad, sizeof(aad));
    if (!ok) {
        OPENSSL_cleanse(dek, sizeof(dek));
        OPENSSL_cleanse(wh, sizeof(wh));
        c->last_err = CM_KMS_ERR_INTEGRITY;
        return NULL;
    }
    pthread_mutex_lock(&g_kms_mu);
    cm_kms_mock_subj *m2 = cm_mock_find_unlocked(c->kek_id_hash, subj);
    if (!m2 || m2->shredded) {
        pthread_mutex_unlock(&g_kms_mu);
        OPENSSL_cleanse(dek, sizeof(dek));
        OPENSSL_cleanse(wh, sizeof(wh));
        c->last_err = (m2 && m2->shredded) ? CM_KMS_ERR_SHREDDED : CM_KMS_ERR_INTEGRITY;
        return NULL;
    }
    if (c->cache_ttl_ms > 0) {
        cm_lru_insert_unlocked(c, subj, wh, dek, now_mono_ms);
    }
    pthread_mutex_unlock(&g_kms_mu);
    OPENSSL_cleanse(wh, sizeof(wh));
    void *h = cm_kms_dek_new(dek, 32, subj, 32, c->kek_id_hash, 32, c->alg_id);
    OPENSSL_cleanse(dek, sizeof(dek));
    c->last_err = h ? CM_KMS_ERR_OK : CM_KMS_ERR_INTERNAL;
    return h;
}

int64_t cm_kms_mock_shred_subject(void *client_p, const uint8_t *subj, size_t sn) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    if (!c || sn != 32 || !subj) return -1;
    pthread_mutex_lock(&g_kms_mu);
    cm_kms_mock_subj *m = cm_mock_find_unlocked(c->kek_id_hash, subj);
    if (!m) {
        for (int i = 0; i < CM_KMS_MOCK_CAP; i++) {
            if (!g_mock[i].used) {
                m = &g_mock[i];
                m->used = 1;
                memcpy(m->kek_id_hash, c->kek_id_hash, 32);
                memcpy(m->subject_key_id, subj, 32);
                break;
            }
        }
    }
    if (m) {
        cm_cleanse_counted_unlocked(m->wrap_key, sizeof(m->wrap_key));
        m->shredded = 1;
    }
    (void)cm_lru_evict_subject_unlocked(subj);
    pthread_mutex_unlock(&g_kms_mu);
    return 0;
}

/* ---------- Cache & SIGTERM public C hooks ---------- */

void *cm_kms_cache_lookup(void *client_p, const uint8_t *subj, size_t sn,
                          const uint8_t *wrapped, size_t wn, int64_t now_mono_ms) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    if (!c || sn != 32 || !subj || !wrapped || wn < 1 || now_mono_ms < 0 || c->cache_ttl_ms <= 0) return NULL;
    uint8_t wh[32];
    if (cm_sha256_raw(wrapped, wn, wh) != 0) return NULL;
    uint8_t dek[32];
    pthread_mutex_lock(&g_kms_mu);
    int hit = cm_lru_lookup_unlocked(c, subj, wh, now_mono_ms, dek);
    pthread_mutex_unlock(&g_kms_mu);
    OPENSSL_cleanse(wh, sizeof(wh));
    if (!hit) return NULL;
    void *h = cm_kms_dek_new(dek, 32, subj, 32, c->kek_id_hash, 32, c->alg_id);
    OPENSSL_cleanse(dek, sizeof(dek));
    return h;
}

int64_t cm_kms_cache_insert(void *client_p, void *dek_p,
                            const uint8_t *wrapped, size_t wn, int64_t now_mono_ms) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    cm_kms_dek *d = (cm_kms_dek *)dek_p;
    if (!c || !d || !wrapped || wn < 1 || now_mono_ms < 0) return -1;
    if (c->cache_ttl_ms <= 0) return 0;
    uint8_t wh[32];
    if (cm_sha256_raw(wrapped, wn, wh) != 0) return -2;
    pthread_mutex_lock(&g_kms_mu);
    cm_lru_insert_unlocked(c, d->subject_key_id, wh, d->dek, now_mono_ms);
    pthread_mutex_unlock(&g_kms_mu);
    OPENSSL_cleanse(wh, sizeof(wh));
    return 1;
}

int64_t cm_kms_evict_subject(const uint8_t *subj, size_t sn) {
    if (sn != 32 || !subj) return -1;
    pthread_mutex_lock(&g_kms_mu);
    int64_t n = cm_lru_evict_subject_unlocked(subj);
    pthread_mutex_unlock(&g_kms_mu);
    return n;
}

int64_t cm_kms_evict_all(void) {
    pthread_mutex_lock(&g_kms_mu);
    int64_t n = cm_lru_evict_all_unlocked();
    pthread_mutex_unlock(&g_kms_mu);
    return n;
}

static void cm_kms_sigterm_handler(int sig) {
    (void)sig;
    g_term_flag = 1;
}

int64_t cm_kms_term_signal_install(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = cm_kms_sigterm_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    g_term_flag = 0;
    if (!g_term_installed) {
        if (sigaction(SIGTERM, &sa, &g_prev_term) != 0) return -1;
        g_term_installed = 1;
    } else {
        if (sigaction(SIGTERM, &sa, NULL) != 0) return -1;
    }
    return 0;
}

int64_t cm_kms_term_signal_uninstall(void) {
    if (g_term_installed) {
        (void)sigaction(SIGTERM, &g_prev_term, NULL);
        g_term_installed = 0;
    }
    g_term_flag = 0;
    return 0;
}

int64_t cm_kms_term_signal_poll(void) {
    return g_term_flag != 0 ? 1 : 0;
}

int64_t cm_kms_term_signal_raise(void) {
    return raise(SIGTERM) == 0 ? 0 : -1;
}

int64_t cm_kms_drain_on_term_signal(void) {
    g_term_flag = 0;
    return cm_kms_evict_all();
}

/* ---------- TLS client context table (avoids exhausting std/tls CM_MAXCTX=8) ---------- */

int64_t cm_kms_tls_ctx_lookup(const char *ca, size_t n) {
    if (n > CM_KMS_MAX_STR || (n > 0 && !ca)) return -1;
    pthread_mutex_lock(&g_kms_mu);
    for (int i = 0; i < CM_KMS_TLS_CTX_CAP; i++) {
        if (g_tls_ctxs[i].used && strlen(g_tls_ctxs[i].ca_path) == n &&
            (n == 0 || memcmp(g_tls_ctxs[i].ca_path, ca, n) == 0)) {
            int64_t id = g_tls_ctxs[i].ctx_id;
            pthread_mutex_unlock(&g_kms_mu);
            return id;
        }
    }
    pthread_mutex_unlock(&g_kms_mu);
    return -1;
}

int64_t cm_kms_tls_ctx_store(const char *ca, size_t n, int64_t ctx_id) {
    if (n > CM_KMS_MAX_STR || (n > 0 && !ca) || ctx_id < 0) return -1;
    char *copy = cm_dup_str(ca, n);
    if (!copy) return -1;
    pthread_mutex_lock(&g_kms_mu);
    cm_arm_atexit_unlocked();
    for (int i = 0; i < CM_KMS_TLS_CTX_CAP; i++) {
        if (g_tls_ctxs[i].used && strlen(g_tls_ctxs[i].ca_path) == n &&
            (n == 0 || memcmp(g_tls_ctxs[i].ca_path, ca, n) == 0)) {
            g_tls_ctxs[i].ctx_id = ctx_id;
            pthread_mutex_unlock(&g_kms_mu);
            free(copy);
            return 0;
        }
    }
    for (int i = 0; i < CM_KMS_TLS_CTX_CAP; i++) {
        if (!g_tls_ctxs[i].used) {
            g_tls_ctxs[i].used = 1;
            g_tls_ctxs[i].ca_path = copy;
            g_tls_ctxs[i].ctx_id = ctx_id;
            pthread_mutex_unlock(&g_kms_mu);
            return 0;
        }
    }
    pthread_mutex_unlock(&g_kms_mu);
    free(copy);
    return -1;
}

/* ---------- CMKMS1 Seal & Branchless Open (alg_id=1 156B, alg_id=2 148B) ---------- */

int64_t cm_kms_seal_raw(void *dek_p, const uint8_t *ctx_aad, size_t cn,
                        const uint8_t *pt, size_t ptn,
                        uint8_t *out, size_t outn) {
    cm_kms_dek *d = (cm_kms_dek *)dek_p;
    if (!d || ptn > CM_KMS_MAX_PT || cn > CM_KMS_MAX_AAD ||
        (cn > 0 && !ctx_aad) || (ptn > 0 && !pt) || !out) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    uint8_t dummy = 0;
    const uint8_t *cp = (cn == 0) ? &dummy : ctx_aad;
    const uint8_t *pp = (ptn == 0) ? &dummy : pt;

    size_t salt_len = (d->alg_id == 1) ? 32u : 24u;
    size_t hdr_len = 72u + salt_len;        /* 104 or 96 */
    size_t overhead = (d->alg_id == 1) ? CM_KMS_OVERHEAD_V1_GCM : CM_KMS_OVERHEAD_V1_XCH;
    size_t total = overhead + ptn;
    if (outn < total) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }

    uint8_t salt_or_nonce[32];
    if (RAND_bytes(salt_or_nonce, (int)salt_len) != 1) {
        ERR_clear_error();
        OPENSSL_cleanse(out, outn);
        return -2;
    }

    memcpy(out, CM_KMS_MAGIC, 6);
    out[6] = 1;
    out[7] = d->alg_id;
    memcpy(out + 8, d->subject_key_id, 32);
    memcpy(out + 40, d->kek_id_hash, 32);
    memcpy(out + 72, salt_or_nonce, salt_len);

    size_t aad_len = hdr_len + cn;
    uint8_t *aad_buf = (uint8_t *)malloc(aad_len);
    if (!aad_buf) {
        OPENSSL_cleanse(salt_or_nonce, sizeof(salt_or_nonce));
        OPENSSL_cleanse(out, outn);
        return -2;
    }
    memcpy(aad_buf, out, hdr_len);
    if (cn > 0) memcpy(aad_buf + hdr_len, cp, cn);

    uint8_t *commit_out = out + hdr_len;
    uint8_t *ctlen_out = out + hdr_len + 32u;
    uint8_t *ct_out = out + hdr_len + 36u;
    uint8_t *tag_out = ct_out + ptn;
    cm_put_be32(ctlen_out, (uint32_t)ptn);

    int ok = 0;
    if (d->alg_id == 1) {
        static const char INFO_PFX[] = "CAIMAN-KMS-V1";
        size_t info_len = 13u + aad_len;
        uint8_t *info_buf = (uint8_t *)malloc(info_len);
        uint8_t okm[64];
        uint8_t iv_zero[12];
        memset(iv_zero, 0, sizeof(iv_zero));
        if (info_buf) {
            memcpy(info_buf, INFO_PFX, 13);
            memcpy(info_buf + 13, aad_buf, aad_len);
            if (cm_hkdf_sha256_raw(d->dek, 32, salt_or_nonce, 32, info_buf, info_len, okm, 64) == 0 &&
                cm_hmac_sha256_raw(okm + 32, 32, aad_buf, aad_len, commit_out) == 0 &&
                cm_aead_gcm_seal(okm, iv_zero, aad_buf, aad_len, pp, ptn, ct_out, tag_out) == 0) {
                ok = 1;
            }
            OPENSSL_cleanse(info_buf, info_len);
            free(info_buf);
        }
        OPENSSL_cleanse(okm, sizeof(okm));
    } else {
        static const char CMT_PFX[] = "CAIMAN-KMS-COMMIT-V1";
        size_t cmsg_len = 20u + aad_len;
        uint8_t *cmsg = (uint8_t *)malloc(cmsg_len);
        uint8_t enc_key[32];
        uint8_t iv12[12];
        memset(iv12, 0, 4);
        memcpy(iv12 + 4, salt_or_nonce + 16, 8);
        cm_hchacha20(d->dek, salt_or_nonce, enc_key);
        if (cmsg) {
            memcpy(cmsg, CMT_PFX, 20);
            memcpy(cmsg + 20, aad_buf, aad_len);
            if (cm_blake2b_keyed(d->dek, 32, cmsg, cmsg_len, commit_out, 32) >= 0 &&
                cm_aead_chacha_seal(enc_key, iv12, aad_buf, aad_len, pp, ptn, ct_out, tag_out) == 0) {
                ok = 1;
            }
            OPENSSL_cleanse(cmsg, cmsg_len);
            free(cmsg);
        }
        OPENSSL_cleanse(enc_key, sizeof(enc_key));
        OPENSSL_cleanse(iv12, sizeof(iv12));
    }

    OPENSSL_cleanse(aad_buf, aad_len);
    free(aad_buf);
    OPENSSL_cleanse(salt_or_nonce, sizeof(salt_or_nonce));
    if (!ok) {
        OPENSSL_cleanse(out, outn);
        return -2;
    }
    return (int64_t)total;
}

static int cm_parse_wire_hdr(const uint8_t *wire, size_t wn,
                             uint8_t *alg_out, size_t *hdr_len_out,
                             size_t *ct_len_out) {
    if (!wire || wn < CM_KMS_OVERHEAD_V1_XCH) return -1;
    if (memcmp(wire, CM_KMS_MAGIC, 6) != 0 || wire[6] != 1) return -1;
    uint8_t alg = wire[7];
    if (alg != 1 && alg != 2) return -1;
    size_t overhead = (alg == 1) ? CM_KMS_OVERHEAD_V1_GCM : CM_KMS_OVERHEAD_V1_XCH;
    size_t hdr_len = (alg == 1) ? 104u : 96u;
    if (wn < overhead) return -1;
    uint32_t ct_len = cm_get_be32(wire + hdr_len + 32u);
    if (ct_len > CM_KMS_MAX_PT || overhead + (size_t)ct_len != wn) return -1;
    *alg_out = alg;
    *hdr_len_out = hdr_len;
    *ct_len_out = (size_t)ct_len;
    return 0;
}

static int64_t cm_kms_open_core(cm_kms_dek *d, const uint8_t *wire, size_t wn,
                                const uint8_t *aad_full, size_t aad_len,
                                uint8_t *out, size_t outn) {
    uint8_t alg = 0;
    size_t hdr_len = 0, ct_len = 0;
    if (!d || cm_parse_wire_hdr(wire, wn, &alg, &hdr_len, &ct_len) != 0 ||
        (aad_len > 0 && !aad_full) || (ct_len > 0 && !out) ||
        ct_len > outn || aad_len > hdr_len + CM_KMS_MAX_AAD) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    uint8_t aad_dummy = 0;
    const uint8_t *ap = (aad_len == 0) ? &aad_dummy : aad_full;

    /* Check metadata match without early return (branchless combination below). */
    int aad_hdr_ok = (aad_len >= hdr_len) && (CRYPTO_memcmp(ap, wire, hdr_len) == 0);
    int meta_ok = (int)(d->alg_id == alg) &
                  (int)(CRYPTO_memcmp(d->subject_key_id, wire + 8, 32) == 0) &
                  (int)(CRYPTO_memcmp(d->kek_id_hash, wire + 40, 32) == 0) &
                  aad_hdr_ok;

    const uint8_t *wire_commit = wire + hdr_len;
    const uint8_t *ct_ptr = wire + hdr_len + 36u;
    const uint8_t *tag_ptr = ct_ptr + ct_len;

    uint8_t expected_commit[32];
    memset(expected_commit, 0, sizeof(expected_commit));
    int commit_computed = 0;
    int aead_ok = 0;

    if (alg == 1) {
        static const char INFO_PFX[] = "CAIMAN-KMS-V1";
        size_t info_len = 13u + aad_len;
        uint8_t *info_buf = (uint8_t *)malloc(info_len);
        uint8_t okm[64];
        uint8_t iv_zero[12];
        memset(okm, 0, sizeof(okm));
        memset(iv_zero, 0, sizeof(iv_zero));
        if (info_buf) {
            memcpy(info_buf, INFO_PFX, 13);
            if (aad_len > 0) memcpy(info_buf + 13, ap, aad_len);
            if (cm_hkdf_sha256_raw(d->dek, 32, wire + 72, 32, info_buf, info_len, okm, 64) == 0) {
                if (cm_hmac_sha256_raw(okm + 32, 32, ap, aad_len, expected_commit) == 0) {
                    commit_computed = 1;
                }
                /* Always run full AEAD decrypt + EVP_DecryptFinal_ex regardless of commit_diff! */
                aead_ok = cm_aead_gcm_open(okm, iv_zero, ap, aad_len, ct_ptr, ct_len, tag_ptr, out);
            }
            OPENSSL_cleanse(info_buf, info_len);
            free(info_buf);
        }
        OPENSSL_cleanse(okm, sizeof(okm));
    } else {
        static const char CMT_PFX[] = "CAIMAN-KMS-COMMIT-V1";
        size_t cmsg_len = 20u + aad_len;
        uint8_t *cmsg = (uint8_t *)malloc(cmsg_len);
        uint8_t enc_key[32];
        uint8_t iv12[12];
        memset(iv12, 0, 4);
        memcpy(iv12 + 4, wire + 72 + 16, 8);
        cm_hchacha20(d->dek, wire + 72, enc_key);
        if (cmsg) {
            memcpy(cmsg, CMT_PFX, 20);
            if (aad_len > 0) memcpy(cmsg + 20, ap, aad_len);
            if (cm_blake2b_keyed(d->dek, 32, cmsg, cmsg_len, expected_commit, 32) >= 0) {
                commit_computed = 1;
            }
            /* Always run full AEAD decrypt + EVP_DecryptFinal_ex regardless of commit_diff! */
            aead_ok = cm_aead_chacha_open(enc_key, iv12, ap, aad_len, ct_ptr, ct_len, tag_ptr, out);
            OPENSSL_cleanse(cmsg, cmsg_len);
            free(cmsg);
        }
        OPENSSL_cleanse(enc_key, sizeof(enc_key));
        OPENSSL_cleanse(iv12, sizeof(iv12));
    }

    int commit_diff = CRYPTO_memcmp(wire_commit, expected_commit, 32);
    int all_ok = (meta_ok == 1) & (commit_computed == 1) & (commit_diff == 0) & (aead_ok == 1);
    OPENSSL_cleanse(expected_commit, sizeof(expected_commit));
    if (!all_ok) {
        if (out && outn > 0) OPENSSL_cleanse(out, outn);
        return -2;
    }
    return (int64_t)ct_len;
}

int64_t cm_kms_open_into(void *dek_p, const uint8_t *wire, size_t wn,
                         const uint8_t *aad_full, size_t aad_len,
                         uint8_t *out, size_t outn) {
    return cm_kms_open_core((cm_kms_dek *)dek_p, wire, wn, aad_full, aad_len, out, outn);
}

void *cm_kms_open_pt(void *dek_p, const uint8_t *wire, size_t wn,
                     const uint8_t *aad_full, size_t aad_len) {
    uint8_t alg = 0;
    size_t hdr_len = 0, ct_len = 0;
    if (!dek_p || cm_parse_wire_hdr(wire, wn, &alg, &hdr_len, &ct_len) != 0) return NULL;
    cm_kms_pt *pt = (cm_kms_pt *)calloc(1, sizeof(*pt));
    if (!pt) return NULL;
    if (ct_len > 0) {
        pt->buf = (uint8_t *)malloc(ct_len);
        if (!pt->buf) {
            free(pt);
            return NULL;
        }
    }
    pt->len = ct_len;
    int64_t r = cm_kms_open_core((cm_kms_dek *)dek_p, wire, wn, aad_full, aad_len, pt->buf, ct_len);
    if (r < 0) {
        if (pt->buf) {
            OPENSSL_cleanse(pt->buf, ct_len);
            free(pt->buf);
        }
        OPENSSL_cleanse(pt, sizeof(*pt));
        free(pt);
        return NULL;
    }
    pthread_mutex_lock(&g_kms_mu);
    g_pt_live++;
    pthread_mutex_unlock(&g_kms_mu);
    return pt;
}

/* ---------- AWS Signature Version 4 (with OPENSSL_cleanse on all signing keys) ---------- */

static int cm_unpack_slice(const uint8_t *b, size_t n, size_t *pos, const uint8_t **ptr, size_t *len) {
    if (*pos + 4 > n) return -1;
    uint32_t sl = cm_get_be32(b + *pos);
    *pos += 4;
    if (*pos + sl > n) return -1;
    *ptr = b + *pos;
    *len = sl;
    *pos += sl;
    return 0;
}

static int64_t cm_sigv4_core(const uint8_t *secret, size_t sec_len,
                             const uint8_t *ak, size_t ak_len,
                             const uint8_t *region, size_t reg_len,
                             const uint8_t *service, size_t svc_len,
                             const uint8_t *amz_date, size_t date_len,
                             const uint8_t *method, size_t m_len,
                             const uint8_t *uri, size_t u_len,
                             const uint8_t *query, size_t q_len,
                             const uint8_t *canon_hdrs, size_t ch_len,
                             const uint8_t *signed_hdrs, size_t sh_len,
                             const uint8_t *payload, size_t pay_len,
                             uint8_t *out, size_t outn) {
    if (!secret || sec_len == 0 || sec_len > CM_KMS_MAX_SECRET ||
        !amz_date || date_len != 16 || !out ||
        (ak_len > 0 && !ak) || (reg_len > 0 && !region) || (svc_len > 0 && !service) ||
        (m_len > 0 && !method) || (u_len > 0 && !uri) || (q_len > 0 && !query) ||
        (ch_len > 0 && !canon_hdrs) || (sh_len > 0 && !signed_hdrs) ||
        (pay_len > 0 && !payload)) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    uint8_t pay_hash[32];
    char pay_hex[65];
    if (cm_sha256_raw(payload, pay_len, pay_hash) != 0) {
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    cm_hex_lower(pay_hash, 32, pay_hex);
    pay_hex[64] = '\0';

    /* 1. CanonicalRequest */
    size_t creq_len = m_len + 1 + u_len + 1 + q_len + 1 + ch_len + 1 + sh_len + 1 + 64;
    uint8_t *creq = (uint8_t *)malloc(creq_len);
    if (!creq) {
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    size_t p = 0;
    if (m_len > 0) { memcpy(creq + p, method, m_len); p += m_len; }
    creq[p++] = '\n';
    if (u_len > 0) { memcpy(creq + p, uri, u_len); p += u_len; }
    creq[p++] = '\n';
    if (q_len > 0) { memcpy(creq + p, query, q_len); p += q_len; }
    creq[p++] = '\n';
    if (ch_len > 0) { memcpy(creq + p, canon_hdrs, ch_len); p += ch_len; }
    creq[p++] = '\n';
    if (sh_len > 0) { memcpy(creq + p, signed_hdrs, sh_len); p += sh_len; }
    creq[p++] = '\n';
    memcpy(creq + p, pay_hex, 64); p += 64;

    uint8_t creq_hash[32];
    char creq_hex[65];
    int ok = (cm_sha256_raw(creq, p, creq_hash) == 0);
    OPENSSL_cleanse(creq, creq_len);
    free(creq);
    if (!ok) {
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    cm_hex_lower(creq_hash, 32, creq_hex);
    creq_hex[64] = '\0';

    /* 2. CredentialScope & StringToSign */
    size_t scope_len = 8 + 1 + reg_len + 1 + svc_len + 13;
    char *scope = (char *)malloc(scope_len + 1);
    if (!scope) {
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    size_t sp = 0;
    memcpy(scope + sp, amz_date, 8); sp += 8; scope[sp++] = '/';
    if (reg_len > 0) { memcpy(scope + sp, region, reg_len); sp += reg_len; }
    scope[sp++] = '/';
    if (svc_len > 0) { memcpy(scope + sp, service, svc_len); sp += svc_len; }
    memcpy(scope + sp, "/aws4_request", 13); sp += 13;
    scope[sp] = '\0';

    size_t sts_len = 16 + 1 + 16 + 1 + sp + 1 + 64;
    uint8_t *sts = (uint8_t *)malloc(sts_len);
    if (!sts) {
        free(scope);
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    size_t tp = 0;
    memcpy(sts + tp, "AWS4-HMAC-SHA256\n", 17); tp += 17;
    memcpy(sts + tp, amz_date, 16); tp += 16; sts[tp++] = '\n';
    memcpy(sts + tp, scope, sp); tp += sp; sts[tp++] = '\n';
    memcpy(sts + tp, creq_hex, 64); tp += 64;

    /* 3. Derive kDate, kRegion, kService, kSigning (cleanse EVERY intermediate key!) */
    uint8_t *ksecret = (uint8_t *)malloc(4 + sec_len);
    uint8_t kdate[32], kregion[32], kservice[32], ksigning[32], sig[32];
    int drv_ok = 0;
    if (ksecret) {
        memcpy(ksecret, "AWS4", 4);
        memcpy(ksecret + 4, secret, sec_len);
        if (cm_hmac_sha256_raw(ksecret, 4 + sec_len, amz_date, 8, kdate) == 0 &&
            cm_hmac_sha256_raw(kdate, 32, region, reg_len, kregion) == 0 &&
            cm_hmac_sha256_raw(kregion, 32, service, svc_len, kservice) == 0 &&
            cm_hmac_sha256_raw(kservice, 32, (const uint8_t *)"aws4_request", 12, ksigning) == 0 &&
            cm_hmac_sha256_raw(ksigning, 32, sts, tp, sig) == 0) {
            drv_ok = 1;
        }
        cm_cleanse_counted(ksecret, 4 + sec_len);
        free(ksecret);
    }
    cm_cleanse_counted(kdate, sizeof(kdate));
    cm_cleanse_counted(kregion, sizeof(kregion));
    cm_cleanse_counted(kservice, sizeof(kservice));
    cm_cleanse_counted(ksigning, sizeof(ksigning));
    OPENSSL_cleanse(sts, sts_len);
    free(sts);

    if (!drv_ok) {
        OPENSSL_cleanse(sig, sizeof(sig));
        free(scope);
        OPENSSL_cleanse(out, outn);
        return -2;
    }

    char sig_hex[65];
    cm_hex_lower(sig, 32, sig_hex);
    sig_hex[64] = '\0';
    OPENSSL_cleanse(sig, sizeof(sig));

    size_t need = 28 + ak_len + 1 + sp + 16 + sh_len + 12 + 64;
    if (outn < need) {
        free(scope);
        OPENSSL_cleanse(out, outn);
        return -1;
    }
    size_t op = 0;
    memcpy(out + op, "AWS4-HMAC-SHA256 Credential=", 28); op += 28;
    memcpy(out + op, ak, ak_len); op += ak_len;
    out[op++] = '/';
    memcpy(out + op, scope, sp); op += sp;
    memcpy(out + op, ", SignedHeaders=", 16); op += 16;
    if (sh_len > 0) { memcpy(out + op, signed_hdrs, sh_len); op += sh_len; }
    memcpy(out + op, ", Signature=", 12); op += 12;
    memcpy(out + op, sig_hex, 64); op += 64;
    free(scope);
    return (int64_t)op;
}

int64_t cm_kms_aws_sigv4_sign(void *sec_p, const uint8_t *creds_pack, size_t cn,
                              const uint8_t *req_pack, size_t rn,
                              const uint8_t *payload, size_t pn,
                              uint8_t *out, size_t outn) {
    cm_kms_secret *s = (cm_kms_secret *)sec_p;
    if (!s || !creds_pack || !req_pack || (pn > 0 && !payload) || !out) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    size_t cp = 0, rp = 0;
    const uint8_t *ak, *reg, *svc, *dt, *m, *u, *q, *ch, *sh;
    size_t akl, regl, svcl, dtl, ml, ul, ql, chl, shl;
    if (cm_unpack_slice(creds_pack, cn, &cp, &ak, &akl) != 0 ||
        cm_unpack_slice(creds_pack, cn, &cp, &reg, &regl) != 0 ||
        cm_unpack_slice(creds_pack, cn, &cp, &svc, &svcl) != 0 ||
        cm_unpack_slice(creds_pack, cn, &cp, &dt, &dtl) != 0 || cp != cn) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    if (cm_unpack_slice(req_pack, rn, &rp, &m, &ml) != 0 ||
        cm_unpack_slice(req_pack, rn, &rp, &u, &ul) != 0 ||
        cm_unpack_slice(req_pack, rn, &rp, &q, &ql) != 0 ||
        cm_unpack_slice(req_pack, rn, &rp, &ch, &chl) != 0 ||
        cm_unpack_slice(req_pack, rn, &rp, &sh, &shl) != 0 || rp != rn) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    return cm_sigv4_core(s->buf, s->len, ak, akl, reg, regl, svc, svcl, dt, dtl,
                         m, ml, u, ul, q, ql, ch, chl, sh, shl, payload, pn, out, outn);
}

int64_t cm_kms_client_aws_auth(void *client_p, const char *amz_date, size_t dn,
                               const char *host, size_t hn,
                               const char *target, size_t tn,
                               const uint8_t *payload, size_t pn,
                               uint8_t *out, size_t outn) {
    cm_kms_client *c = (cm_kms_client *)client_p;
    if (!c || !c->cred || c->cred_len == 0 || !amz_date || dn != 16 ||
        !host || hn == 0 || hn > CM_KMS_MAX_STR ||
        !target || tn == 0 || tn > CM_KMS_MAX_STR ||
        (pn > 0 && !payload) || !out) {
        cm_kms_cleanse_out(out, outn);
        return -1;
    }
    const char *sh = "content-type;host;x-amz-date;x-amz-target";
    size_t ch_cap = 128 + hn + tn;
    char *ch = (char *)malloc(ch_cap);
    if (!ch) {
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    int chl = snprintf(ch, ch_cap,
                       "content-type:application/x-amz-json-1.1\nhost:%.*s\nx-amz-date:%.*s\nx-amz-target:%.*s\n",
                       (int)hn, host, (int)dn, amz_date, (int)tn, target);
    if (chl <= 0 || (size_t)chl >= ch_cap) {
        free(ch);
        cm_kms_cleanse_out(out, outn);
        return -2;
    }
    int64_t r = cm_sigv4_core(c->cred, c->cred_len,
                              (const uint8_t *)c->access_key_id, strlen(c->access_key_id),
                              (const uint8_t *)c->region, strlen(c->region),
                              (const uint8_t *)"kms", 3,
                              (const uint8_t *)amz_date, dn,
                              (const uint8_t *)"POST", 4,
                              (const uint8_t *)"/", 1,
                              (const uint8_t *)"", 0,
                              (const uint8_t *)ch, (size_t)chl,
                              (const uint8_t *)sh, strlen(sh),
                              payload, pn, out, outn);
    free(ch);
    return r;
}

/* ---------- Debug / Audit Introspection ---------- */

int64_t cm_kms_debug_cleanse_count(void) {
    pthread_mutex_lock(&g_kms_mu);
    int64_t v = g_cleanse_count;
    pthread_mutex_unlock(&g_kms_mu);
    return v;
}

int64_t cm_kms_debug_live_handles(void) {
    pthread_mutex_lock(&g_kms_mu);
    int64_t v = g_dek_live + g_pt_live + g_secret_live + g_client_live;
    pthread_mutex_unlock(&g_kms_mu);
    return v;
}

int64_t cm_kms_debug_cache_live(void) {
    pthread_mutex_lock(&g_kms_mu);
    int64_t v = 0;
    for (int i = 0; i < CM_KMS_LRU_CAP; i++) {
        if (g_lru[i].used) v++;
    }
    pthread_mutex_unlock(&g_kms_mu);
    return v;
}
