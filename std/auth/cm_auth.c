/* Stage-F2 secret handles (PasetoLocalKey, ClientSecret), PASETO v4.local
   in-shim key derivation + MAC-then-decrypt, and keyed principal_sub_hmac for std/auth (B-2463/B-2464).
   All secret buffers are wiped with OPENSSL_cleanse on close, unwind, and every error path. */
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>

/* Linked from std/crypto/cm_crypto_ext.c when Foreign[CryptoExt] is active (e.g. paseto_v4_local_open).
   Weak fail-closed fallbacks allow Foreign[Auth]-only callers (principal_sub_hmac, client_secret_*)
   to link cleanly when pruned AST does not link cm_crypto_ext.c. */
__attribute__((weak, noinline))
void cm_hchacha20(const uint8_t key[32], const uint8_t nonce16[16], uint8_t subkey_out[32]) {
    (void)key;
    (void)nonce16;
    if (subkey_out != NULL) {
        OPENSSL_cleanse(subkey_out, 32u);
    }
}

__attribute__((weak, noinline))
int cm_blake2b_keyed(
    const uint8_t *key,
    size_t key_len,
    const uint8_t *data,
    size_t data_len,
    uint8_t *out,
    size_t out_len
) {
    (void)key;
    (void)key_len;
    (void)data;
    (void)data_len;
    if (out != NULL && out_len > 0u) {
        OPENSSL_cleanse(out, out_len);
    }
    return -2;
}

#define CM_AUTH_KEY_MAGIC    0x41554B31u
#define CM_AUTH_SECRET_MAGIC 0x41555331u
#define CM_AUTH_MAX_BODY     16384u
#define CM_AUTH_MAX_META     4096u
#define CM_AUTH_MAX_SECRET   4096u

typedef struct {
    uint8_t key[32];
    uint32_t magic;
} cm_auth_local_key;

typedef struct {
    uint8_t *buf;
    size_t len;
    uint32_t magic;
} cm_auth_secret;

static int64_t g_cm_auth_live = 0;
static int64_t g_cm_auth_cleanse_count = 0;

__attribute__((unused))
static inline void cm_auth_cleanse_out(uint8_t *out, size_t outn) {
    if (out != NULL && outn > 0u) {
        OPENSSL_cleanse(out, outn);
    }
}

__attribute__((unused))
static inline void cm_auth_put_le64(uint8_t p[8], uint64_t v) {
    p[0] = (uint8_t)(v & 0xffu);
    p[1] = (uint8_t)((v >> 8) & 0xffu);
    p[2] = (uint8_t)((v >> 16) & 0xffu);
    p[3] = (uint8_t)((v >> 24) & 0xffu);
    p[4] = (uint8_t)((v >> 32) & 0xffu);
    p[5] = (uint8_t)((v >> 40) & 0xffu);
    p[6] = (uint8_t)((v >> 48) & 0xffu);
    p[7] = (uint8_t)((v >> 56) & 0xffu);
}

void *cm_auth_local_key_new(const uint8_t *raw, size_t n) {
    cm_auth_local_key *k;
    if (!raw || n != 32u) return NULL;
    k = (cm_auth_local_key *)calloc(1u, sizeof(*k));
    if (!k) return NULL;
    memcpy(k->key, raw, 32u);
    k->magic = CM_AUTH_KEY_MAGIC;
    g_cm_auth_live++;
    return k;
}

void cm_auth_local_key_free(void *p) {
    cm_auth_local_key *k = (cm_auth_local_key *)p;
    if (!k) return;
    OPENSSL_cleanse(k->key, sizeof(k->key));
    k->magic = 0u;
    free(k);
    g_cm_auth_live--;
    g_cm_auth_cleanse_count++;
}

void *cm_auth_secret_new(const uint8_t *raw, size_t n) {
    cm_auth_secret *s;
    if (!raw || n < 1u || n > CM_AUTH_MAX_SECRET) return NULL;
    s = (cm_auth_secret *)calloc(1u, sizeof(*s));
    if (!s) return NULL;
    s->buf = (uint8_t *)malloc(n);
    if (!s->buf) {
        free(s);
        return NULL;
    }
    memcpy(s->buf, raw, n);
    s->len = n;
    s->magic = CM_AUTH_SECRET_MAGIC;
    g_cm_auth_live++;
    return s;
}

void cm_auth_secret_free(void *p) {
    cm_auth_secret *s = (cm_auth_secret *)p;
    if (!s) return;
    if (s->buf) {
        OPENSSL_cleanse(s->buf, s->len);
        free(s->buf);
        s->buf = NULL;
    }
    s->len = 0u;
    s->magic = 0u;
    free(s);
    g_cm_auth_live--;
    g_cm_auth_cleanse_count++;
}

int64_t cm_auth_secret_len(void *p) {
    cm_auth_secret *s = (cm_auth_secret *)p;
    if (!s || s->magic != CM_AUTH_SECRET_MAGIC) return -1;
    return (int64_t)s->len;
}

int64_t cm_auth_secret_copy_into(void *p, uint8_t *out, size_t outn) {
    cm_auth_secret *s = (cm_auth_secret *)p;
    if (!s || s->magic != CM_AUTH_SECRET_MAGIC || !out || outn < s->len) {
        cm_auth_cleanse_out(out, outn);
        return -1;
    }
    memcpy(out, s->buf, s->len);
    return (int64_t)s->len;
}

int64_t cm_auth_sub_hmac(
    void *pepper_ptr,
    const uint8_t *msg, size_t msgn,
    uint8_t *out, size_t outn
) {
    cm_auth_local_key *k = (cm_auth_local_key *)pepper_ptr;
    uint8_t none = 0;
    unsigned int dlen = 0;

    if (!k || k->magic != CM_AUTH_KEY_MAGIC || !out || outn < 32u ||
        msgn > (size_t)INT_MAX || (msgn > 0u && !msg)) {
        cm_auth_cleanse_out(out, outn);
        return -1;
    }
    if (msgn == 0u) {
        msg = &none;
    }
    if (HMAC(EVP_sha256(), k->key, 32, msg, msgn, out, &dlen) == NULL || dlen != 32u) {
        cm_auth_cleanse_out(out, outn);
        ERR_clear_error();
        return -2;
    }
    ERR_clear_error();
    return 32;
}

/* Authenticates and decrypts PASETO v4.local body = nonce(32) || ciphertext(ctn) || tag(32)
   directly inside C so k, Ek, n2, Ak, and subkey never enter Caiman Bytes heap.
   Returns ctn (>= 0) on success, -1 invalid args, -2 MAC/decrypt failure. */
int64_t cm_auth_paseto_v4_local_open(
    void *key_ptr,
    const uint8_t *body, size_t bodyn,
    const uint8_t *footer, size_t fn,
    const uint8_t *ia, size_t ian,
    uint8_t *out, size_t outn
) {
    static const uint8_t hdr[9] = { 'v','4','.','l','o','c','a','l','.' };
    static const char enc_dom[] = "paseto-encryption-key";
    static const char auth_dom[] = "paseto-auth-key-for-aead";

    cm_auth_local_key *k = (cm_auth_local_key *)key_ptr;
    uint8_t none = 0;
    uint8_t enc_in[21 + 32];
    uint8_t auth_in[24 + 32];
    uint8_t tmp[56];
    uint8_t ak[32];
    uint8_t t2[32];
    uint8_t subkey[32];
    uint8_t iv16[16];
    uint8_t *pae = NULL;
    size_t pae_len = 0u;
    size_t ctn = 0u;
    const uint8_t *nonce32;
    const uint8_t *ct;
    const uint8_t *tag32;
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int64_t ret = -2;

    if (!k || k->magic != CM_AUTH_KEY_MAGIC || !body || bodyn < 64u || bodyn > CM_AUTH_MAX_BODY ||
        fn > CM_AUTH_MAX_META || ian > CM_AUTH_MAX_META ||
        (fn > 0u && !footer) || (ian > 0u && !ia)) {
        cm_auth_cleanse_out(out, outn);
        return -1;
    }
    ctn = bodyn - 64u;
    if (outn < ctn || (ctn > 0u && !out)) {
        cm_auth_cleanse_out(out, outn);
        return -1;
    }
    if (fn == 0u) footer = &none;
    if (ian == 0u) ia = &none;

    nonce32 = body;
    ct = body + 32u;
    tag32 = body + bodyn - 32u;

    /* 1. Derive Ek (32 B) || n2 (24 B) using RFC 7693 BLAKE2b(outlen=56). */
    memcpy(enc_in, enc_dom, 21u);
    memcpy(enc_in + 21u, nonce32, 32u);
    if (cm_blake2b_keyed(k->key, 32u, enc_in, sizeof(enc_in), tmp, 56u) != 0) {
        goto cleanup;
    }

    /* 2. Derive Ak (32 B) using RFC 7693 BLAKE2b(outlen=32). */
    memcpy(auth_in, auth_dom, 24u);
    memcpy(auth_in + 24u, nonce32, 32u);
    if (cm_blake2b_keyed(k->key, 32u, auth_in, sizeof(auth_in), ak, 32u) != 0) {
        goto cleanup;
    }

    /* 3. Compute PAE(["v4.local.", n, c, footer, ia]) and authenticate BEFORE decrypting. */
    pae_len = 8u + (8u + 9u) + (8u + 32u) + (8u + ctn) + (8u + fn) + (8u + ian);
    pae = (uint8_t *)malloc(pae_len);
    if (!pae) {
        goto cleanup;
    }
    {
        size_t pos = 0u;
        cm_auth_put_le64(pae + pos, 5ULL); pos += 8u;
        cm_auth_put_le64(pae + pos, 9ULL); pos += 8u;
        memcpy(pae + pos, hdr, 9u); pos += 9u;
        cm_auth_put_le64(pae + pos, 32ULL); pos += 8u;
        memcpy(pae + pos, nonce32, 32u); pos += 32u;
        cm_auth_put_le64(pae + pos, (uint64_t)ctn); pos += 8u;
        if (ctn > 0u) { memcpy(pae + pos, ct, ctn); pos += ctn; }
        cm_auth_put_le64(pae + pos, (uint64_t)fn); pos += 8u;
        if (fn > 0u) { memcpy(pae + pos, footer, fn); pos += fn; }
        cm_auth_put_le64(pae + pos, (uint64_t)ian); pos += 8u;
        if (ian > 0u) { memcpy(pae + pos, ia, ian); pos += ian; }
    }

    if (cm_blake2b_keyed(ak, 32u, pae, pae_len, t2, 32u) != 0) {
        goto cleanup;
    }

    /* 4. Constant-time MAC verification. */
    if (CRYPTO_memcmp(tag32, t2, 32u) != 0) {
        goto cleanup;
    }

    /* 5. XChaCha20 decrypt c with (Ek = tmp[0..32], n2 = tmp[32..56]). */
    if (ctn == 0u) {
        ret = 0;
        goto cleanup;
    }
    cm_hchacha20(tmp, tmp + 32u, subkey);
    memset(iv16, 0, sizeof(iv16));
    memcpy(iv16 + 8u, tmp + 32u + 16u, 8u);

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_EncryptInit_ex(ctx, EVP_chacha20(), NULL, subkey, iv16) == 1 &&
        EVP_EncryptUpdate(ctx, out, &outl, ct, (int)ctn) == 1 &&
        EVP_EncryptFinal_ex(ctx, out + outl, &finl) == 1 &&
        (size_t)(outl + finl) == ctn) {
        ret = (int64_t)ctn;
    }

cleanup:
    EVP_CIPHER_CTX_free(ctx);
    if (pae) {
        OPENSSL_cleanse(pae, pae_len);
        free(pae);
    }
    OPENSSL_cleanse(enc_in, sizeof(enc_in));
    OPENSSL_cleanse(auth_in, sizeof(auth_in));
    OPENSSL_cleanse(tmp, sizeof(tmp));
    OPENSSL_cleanse(ak, sizeof(ak));
    OPENSSL_cleanse(t2, sizeof(t2));
    OPENSSL_cleanse(subkey, sizeof(subkey));
    OPENSSL_cleanse(iv16, sizeof(iv16));
    ERR_clear_error();
    if (ret < 0) {
        cm_auth_cleanse_out(out, outn);
    }
    return ret;
}

int64_t cm_auth_cleanse_count(void) {
    return g_cm_auth_cleanse_count;
}

int64_t cm_auth_live_handles(void) {
    return g_cm_auth_live;
}
