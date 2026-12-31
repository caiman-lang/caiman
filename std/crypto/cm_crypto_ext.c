/* Hardened cryptographic primitives extension for std/crypto (B-2462):
   Ed25519 verify, ES256 (ECDSA P-256 low-S) verify, RS256 verify, raw XChaCha20 XOR,
   RFC 7693 keyed BLAKE2b (variable out_len 1..64), HKDF-SHA256, AES-256-GCM, and
   XChaCha20-Poly1305. Enforces RT3-15 empty-slice sentinels and OPENSSL_cleanse on
   every -1 / -2 error path and all stack key/tag buffers. */
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/ec.h>
#include <openssl/ecdsa.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/obj_mac.h>
#include <openssl/rsa.h>

#if OPENSSL_VERSION_NUMBER >= 0x30000000L
#include <openssl/core_names.h>
#include <openssl/kdf.h>
#include <openssl/param_build.h>
#else
#include <openssl/kdf.h>
#endif

#include "vendor/hchacha20_blake2b.h"
#include "vendor/hchacha20_blake2b.c"

#define CM_EXT_MAX_AEAD ((size_t)(16u * 1024u * 1024u))

__attribute__((unused))
static inline void cm_ext_cleanse_out(uint8_t *out, size_t outn) {
    if (out != NULL && outn > 0u) {
        OPENSSL_cleanse(out, outn);
    }
}

int64_t cm_crypto_ext_ready(void) {
    return 1;
}

/* Ed25519 signature verification (RFC 8032).
   Returns: 1 valid, 0 invalid signature, -1 bad lengths/args, -2 OpenSSL internal error. */
int64_t cm_ed25519_verify(
    const uint8_t *pk, size_t pkn,
    const uint8_t *msg, size_t msgn,
    const uint8_t *sig, size_t sign
) {
    uint8_t none = 0;
    EVP_PKEY *pkey = NULL;
    EVP_MD_CTX *mctx = NULL;
    int rc = 0;
    int64_t ret = -2;

    if (!pk || pkn != 32u || !sig || sign != 64u || msgn > (size_t)INT_MAX) {
        return -1;
    }
    if (msgn == 0u || !msg) {
        msg = &none;
    }

    pkey = EVP_PKEY_new_raw_public_key(EVP_PKEY_ED25519, NULL, pk, 32u);
    if (!pkey) {
        ERR_clear_error();
        return -2;
    }
    mctx = EVP_MD_CTX_new();
    if (!mctx) {
        EVP_PKEY_free(pkey);
        ERR_clear_error();
        return -2;
    }
    if (EVP_DigestVerifyInit(mctx, NULL, NULL, NULL, pkey) == 1) {
        rc = EVP_DigestVerify(mctx, sig, 64u, msg, msgn);
        if (rc == 1) {
            ret = 1;
        } else if (rc == 0) {
            ret = 0;
        } else {
            ret = 0;
        }
    }
    EVP_MD_CTX_free(mctx);
    EVP_PKEY_free(pkey);
    ERR_clear_error();
    return ret;
}

/* P-256 curve order n and floor(n/2) for canonical low-S enforcement. */
static const uint8_t cm_p256_n[32] = {
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84,
    0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51
};

static const uint8_t cm_p256_half_n[32] = {
    0x7f, 0xff, 0xff, 0xff, 0x80, 0x00, 0x00, 0x00,
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xde, 0x73, 0x7d, 0x56, 0xd3, 0x8b, 0xcf, 0x42,
    0x79, 0xdc, 0xe5, 0x61, 0x7e, 0x31, 0x92, 0xa8
};

/* ES256 (ECDSA P-256 + SHA-256) verification.
   pk: 65-byte uncompressed SEC1 (0x04 || X(32) || Y(32)).
   sig: 64-byte raw R(32) || S(32) with strict low-S (1 <= S <= n/2).
   Returns: 1 valid, 0 invalid/malleable signature, -1 bad key/length, -2 OpenSSL error. */
int64_t cm_ecdsa_p256_verify(
    const uint8_t *pk, size_t pkn,
    const uint8_t *msg, size_t msgn,
    const uint8_t *sig, size_t sign
) {
    uint8_t none = 0;
    EC_GROUP *group = NULL;
    EC_POINT *pt = NULL;
    BN_CTX *bn_ctx = NULL;
    BIGNUM *r = NULL;
    BIGNUM *s = NULL;
    BIGNUM *order = NULL;
    BIGNUM *half_order = NULL;
    ECDSA_SIG *esig = NULL;
    uint8_t *der = NULL;
    int der_len = 0;
    EVP_PKEY *pkey = NULL;
    EVP_MD_CTX *mctx = NULL;
    int64_t ret = -2;

    if (!pk || pkn != 65u || pk[0] != 0x04u || !sig || sign != 64u || msgn > (size_t)INT_MAX) {
        return -1;
    }
    if (msgn == 0u || !msg) {
        msg = &none;
    }

    group = EC_GROUP_new_by_curve_name(NID_X9_62_prime256v1);
    bn_ctx = BN_CTX_new();
    if (!group || !bn_ctx) goto cleanup;
    pt = EC_POINT_new(group);
    if (!pt) goto cleanup;

    /* Validate public key point is on prime256v1 and not at infinity. */
    if (EC_POINT_oct2point(group, pt, pk, 65u, bn_ctx) != 1 ||
        EC_POINT_is_at_infinity(group, pt) != 0 ||
        EC_POINT_is_on_curve(group, pt, bn_ctx) != 1) {
        ret = -1;
        goto cleanup;
    }

    r = BN_bin2bn(sig, 32, NULL);
    s = BN_bin2bn(sig + 32, 32, NULL);
    order = BN_bin2bn(cm_p256_n, 32, NULL);
    half_order = BN_bin2bn(cm_p256_half_n, 32, NULL);
    if (!r || !s || !order || !half_order) goto cleanup;

    /* Reject zero R/S, R >= n, S >= n, and non-canonical high-S (S > n/2). */
    if (BN_is_zero(r) || BN_cmp(r, order) >= 0 ||
        BN_is_zero(s) || BN_cmp(s, half_order) > 0) {
        ret = 0;
        goto cleanup;
    }

    esig = ECDSA_SIG_new();
    if (!esig || ECDSA_SIG_set0(esig, r, s) != 1) goto cleanup;
    r = NULL;
    s = NULL;

    der_len = i2d_ECDSA_SIG(esig, &der);
    if (der_len <= 0 || !der) goto cleanup;

#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    {
        OSSL_PARAM_BLD *bld = OSSL_PARAM_BLD_new();
        OSSL_PARAM *params = NULL;
        EVP_PKEY_CTX *pctx = NULL;
        if (bld &&
            OSSL_PARAM_BLD_push_utf8_string(bld, OSSL_PKEY_PARAM_GROUP_NAME, "prime256v1", 0) == 1 &&
            OSSL_PARAM_BLD_push_octet_string(bld, OSSL_PKEY_PARAM_PUB_KEY, pk, 65u) == 1) {
            params = OSSL_PARAM_BLD_to_param(bld);
        }
        if (params) {
            pctx = EVP_PKEY_CTX_new_from_name(NULL, "EC", NULL);
            if (pctx &&
                EVP_PKEY_fromdata_init(pctx) == 1 &&
                EVP_PKEY_fromdata(pctx, &pkey, EVP_PKEY_PUBLIC_KEY, params) != 1) {
                EVP_PKEY_free(pkey);
                pkey = NULL;
            }
        }
        EVP_PKEY_CTX_free(pctx);
        OSSL_PARAM_free(params);
        OSSL_PARAM_BLD_free(bld);
    }
#else
    {
        EC_KEY *ec = EC_KEY_new_by_curve_name(NID_X9_62_prime256v1);
        if (ec && EC_KEY_set_public_key(ec, pt) == 1) {
            pkey = EVP_PKEY_new();
            if (!pkey || EVP_PKEY_assign_EC_KEY(pkey, ec) != 1) {
                EVP_PKEY_free(pkey);
                pkey = NULL;
                EC_KEY_free(ec);
            }
        } else {
            EC_KEY_free(ec);
        }
    }
#endif
    if (!pkey) goto cleanup;

    mctx = EVP_MD_CTX_new();
    if (!mctx) goto cleanup;
    if (EVP_DigestVerifyInit(mctx, NULL, EVP_sha256(), NULL, pkey) == 1 &&
        EVP_DigestVerifyUpdate(mctx, msg, msgn) == 1) {
        int vrc = EVP_DigestVerifyFinal(mctx, der, (size_t)der_len);
        if (vrc == 1) {
            ret = 1;
        } else if (vrc == 0) {
            ret = 0;
        }
    }

cleanup:
    EVP_MD_CTX_free(mctx);
    EVP_PKEY_free(pkey);
    if (der) {
        OPENSSL_cleanse(der, (size_t)der_len);
        OPENSSL_free(der);
    }
    ECDSA_SIG_free(esig);
    BN_free(half_order);
    BN_free(order);
    BN_free(s);
    BN_free(r);
    EC_POINT_free(pt);
    BN_CTX_free(bn_ctx);
    EC_GROUP_free(group);
    ERR_clear_error();
    return ret;
}

/* RS256 (RSASSA-PKCS1-v1_5 + SHA-256) verification.
   Enforces 2048 <= bits(n) <= 8192, no leading zeros on n/e, odd 3 <= e <= 65537,
   and sign == nn. Returns 1 valid, 0 invalid, -1 bad key/args, -2 OpenSSL error. */
int64_t cm_rs256_verify(
    const uint8_t *n_be, size_t nn,
    const uint8_t *e_be, size_t en,
    const uint8_t *msg, size_t msgn,
    const uint8_t *sig, size_t sign
) {
    uint8_t none = 0;
    uint64_t e_val = 0;
    size_t i;
    BIGNUM *bn_n = NULL;
    BIGNUM *bn_e = NULL;
    EVP_PKEY *pkey = NULL;
    EVP_MD_CTX *mctx = NULL;
    EVP_PKEY_CTX *vctx = NULL;
    int64_t ret = -2;

    if (!n_be || nn < 256u || nn > 1024u || n_be[0] == 0u) return -1;
    if (!e_be || en < 1u || en > 4u || e_be[0] == 0u) return -1;
    if (!sig || sign != nn || msgn > (size_t)INT_MAX) return -1;

    for (i = 0; i < en; i++) {
        e_val = (e_val << 8) | (uint64_t)e_be[i];
    }
    if (e_val < 3u || e_val > 65537u || (e_val & 1u) == 0u) {
        return -1;
    }
    if (msgn == 0u || !msg) {
        msg = &none;
    }

    bn_n = BN_bin2bn(n_be, (int)nn, NULL);
    bn_e = BN_bin2bn(e_be, (int)en, NULL);
    if (!bn_n || !bn_e) goto cleanup;

    {
        int nbits = BN_num_bits(bn_n);
        if (nbits < 2048 || nbits > 8192) {
            ret = -1;
            goto cleanup;
        }
    }

#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    {
        OSSL_PARAM_BLD *bld = OSSL_PARAM_BLD_new();
        OSSL_PARAM *params = NULL;
        EVP_PKEY_CTX *pctx = NULL;
        if (bld &&
            OSSL_PARAM_BLD_push_BN(bld, OSSL_PKEY_PARAM_RSA_N, bn_n) == 1 &&
            OSSL_PARAM_BLD_push_BN(bld, OSSL_PKEY_PARAM_RSA_E, bn_e) == 1) {
            params = OSSL_PARAM_BLD_to_param(bld);
        }
        if (params) {
            pctx = EVP_PKEY_CTX_new_from_name(NULL, "RSA", NULL);
            if (pctx &&
                EVP_PKEY_fromdata_init(pctx) == 1 &&
                EVP_PKEY_fromdata(pctx, &pkey, EVP_PKEY_PUBLIC_KEY, params) != 1) {
                EVP_PKEY_free(pkey);
                pkey = NULL;
            }
        }
        EVP_PKEY_CTX_free(pctx);
        OSSL_PARAM_free(params);
        OSSL_PARAM_BLD_free(bld);
    }
#else
    {
        RSA *rsa = RSA_new();
        if (rsa && RSA_set0_key(rsa, bn_n, bn_e, NULL) == 1) {
            bn_n = NULL;
            bn_e = NULL;
            pkey = EVP_PKEY_new();
            if (!pkey || EVP_PKEY_assign_RSA(pkey, rsa) != 1) {
                EVP_PKEY_free(pkey);
                pkey = NULL;
                RSA_free(rsa);
            }
        } else {
            RSA_free(rsa);
        }
    }
#endif
    if (!pkey) goto cleanup;

    mctx = EVP_MD_CTX_new();
    if (!mctx) goto cleanup;
    if (EVP_DigestVerifyInit(mctx, &vctx, EVP_sha256(), NULL, pkey) == 1 &&
        EVP_PKEY_CTX_set_rsa_padding(vctx, RSA_PKCS1_PADDING) > 0 &&
        EVP_DigestVerifyUpdate(mctx, msg, msgn) == 1) {
        int vrc = EVP_DigestVerifyFinal(mctx, sig, sign);
        if (vrc == 1) {
            ret = 1;
        } else if (vrc == 0) {
            ret = 0;
        }
    }

cleanup:
    EVP_MD_CTX_free(mctx);
    EVP_PKEY_free(pkey);
    BN_free(bn_e);
    BN_free(bn_n);
    ERR_clear_error();
    return ret;
}

/* Raw XChaCha20 stream XOR (counter = 0 LE, 24-byte nonce).
   NOT an AEAD: caller must authenticate with BLAKE2b MAC (PASETO v4.local). */
int64_t cm_xchacha20_xor(
    const uint8_t *key, size_t kn,
    const uint8_t *nonce24, size_t nn,
    const uint8_t *msg, size_t msgn,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    uint8_t subkey[32];
    uint8_t iv16[16];
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int ok = 0;

    if (!key || kn != 32u || !nonce24 || nn != 24u || msgn > CM_EXT_MAX_AEAD || outn < msgn || (msgn > 0u && !out)) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    if (msgn == 0u) {
        return 0;
    }
    if (!msg) {
        msg = &none;
    }

    cm_hchacha20(key, nonce24, subkey);
    memset(iv16, 0, sizeof(iv16));
    /* OpenSSL EVP_chacha20 IV layout: le32(counter=0) || 4 zero bytes || nonce24[16..24] */
    memcpy(iv16 + 8u, nonce24 + 16u, 8u);

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_EncryptInit_ex(ctx, EVP_chacha20(), NULL, subkey, iv16) == 1 &&
        EVP_EncryptUpdate(ctx, out, &outl, msg, (int)msgn) == 1 &&
        EVP_EncryptFinal_ex(ctx, out + outl, &finl) == 1 &&
        (size_t)(outl + finl) == msgn) {
        ok = 1;
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(subkey, sizeof(subkey));
    OPENSSL_cleanse(iv16, sizeof(iv16));
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return (int64_t)msgn;
}

/* FFI entry point for RFC 7693 keyed variable-output BLAKE2b (1 <= out_len <= 64). */
int64_t cm_blake2b_keyed_ffi(
    const uint8_t *key, size_t kn,
    const uint8_t *data, size_t dn,
    int64_t out_len,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;

    if (kn > 64u || out_len < 1 || out_len > 64 || !out || outn < (size_t)out_len) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    if (kn == 0u || !key) key = &none;
    if (dn == 0u || !data) data = &none;

    if (cm_blake2b_keyed(key, kn, data, dn, out, (size_t)out_len) != 0) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return out_len;
}

/* HKDF-SHA256 (RFC 5869): 1 <= out_len <= 8160 (255 * 32). */
int64_t cm_hkdf_sha256(
    const uint8_t *ikm, size_t ikmn,
    const uint8_t *salt, size_t saltn,
    const uint8_t *info, size_t infon,
    int64_t out_len,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    int ok = 0;

    if (out_len < 1 || out_len > 8160 || !out || outn < (size_t)out_len ||
        ikmn > (size_t)INT_MAX || saltn > (size_t)INT_MAX || infon > (size_t)INT_MAX) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    if (ikmn == 0u || !ikm) ikm = &none;
    if (saltn == 0u || !salt) salt = &none;
    if (infon == 0u || !info) info = &none;

#if OPENSSL_VERSION_NUMBER >= 0x30000000L
    {
        EVP_KDF *kdf = EVP_KDF_fetch(NULL, "HKDF", NULL);
        EVP_KDF_CTX *kctx = kdf ? EVP_KDF_CTX_new(kdf) : NULL;
        OSSL_PARAM params[5];
        size_t idx = 0;
        char digest_name[] = "SHA256";

        params[idx++] = OSSL_PARAM_construct_utf8_string(OSSL_KDF_PARAM_DIGEST, digest_name, 0);
        params[idx++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_KEY, (void *)(uintptr_t)ikm, ikmn);
        params[idx++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_SALT, (void *)(uintptr_t)salt, saltn);
        params[idx++] = OSSL_PARAM_construct_octet_string(OSSL_KDF_PARAM_INFO, (void *)(uintptr_t)info, infon);
        params[idx] = OSSL_PARAM_construct_end();

        if (kctx && EVP_KDF_derive(kctx, out, (size_t)out_len, params) == 1) {
            ok = 1;
        }
        EVP_KDF_CTX_free(kctx);
        EVP_KDF_free(kdf);
    }
#else
    {
        EVP_PKEY_CTX *pctx = EVP_PKEY_CTX_new_id(EVP_PKEY_HKDF, NULL);
        size_t derived = (size_t)out_len;
        if (pctx &&
            EVP_PKEY_derive_init(pctx) > 0 &&
            EVP_PKEY_CTX_set_hkdf_md(pctx, EVP_sha256()) > 0 &&
            EVP_PKEY_CTX_set1_hkdf_salt(pctx, salt, (int)saltn) > 0 &&
            EVP_PKEY_CTX_set1_hkdf_key(pctx, ikm, (int)ikmn) > 0 &&
            EVP_PKEY_CTX_add1_hkdf_info(pctx, info, (int)infon) > 0 &&
            EVP_PKEY_derive(pctx, out, &derived) > 0 &&
            derived == (size_t)out_len) {
            ok = 1;
        }
        EVP_PKEY_CTX_free(pctx);
    }
#endif
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return out_len;
}

/* AES-256-GCM AEAD seal (32-byte key, 12-byte nonce, 16-byte tag appended). */
int64_t cm_ext_aes256_gcm_seal(
    const uint8_t *key, size_t kn,
    const uint8_t *nonce, size_t nn,
    const uint8_t *aad, size_t an,
    const uint8_t *pt, size_t ptn,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int ok = 0;

    if (!key || kn != 32u || !nonce || nn != 12u || ptn > CM_EXT_MAX_AEAD ||
        an > CM_EXT_MAX_AEAD || !out || outn < ptn + 16u) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    if (an == 0u || !aad) aad = &none;
    if (ptn == 0u || !pt) pt = &none;

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_EncryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_EncryptInit_ex(ctx, NULL, NULL, key, nonce) == 1) {
        int aad_ok = (an == 0u) ? 1 : (EVP_EncryptUpdate(ctx, NULL, &outl, aad, (int)an) == 1);
        int ct_ok = (ptn == 0u) ? 1 : (EVP_EncryptUpdate(ctx, out, &outl, pt, (int)ptn) == 1);
        if (aad_ok && ct_ok &&
            EVP_EncryptFinal_ex(ctx, out + (ptn == 0u ? 0 : outl), &finl) == 1) {
            size_t written = (ptn == 0u ? 0u : (size_t)outl) + (size_t)finl;
            if (written == ptn &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_GET_TAG, 16, out + ptn) == 1) {
                ok = 1;
            }
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return (int64_t)(ptn + 16u);
}

/* AES-256-GCM AEAD open (32-byte key, 12-byte nonce, 16-byte tag at tail). */
int64_t cm_ext_aes256_gcm_open(
    const uint8_t *key, size_t kn,
    const uint8_t *nonce, size_t nn,
    const uint8_t *aad, size_t an,
    const uint8_t *sealed, size_t sn,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    uint8_t tag[16];
    size_t ctn;
    uint8_t *out_p;
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int ok = 0;

    if (!key || kn != 32u || !nonce || nn != 12u || !sealed || sn < 16u ||
        sn - 16u > CM_EXT_MAX_AEAD || an > CM_EXT_MAX_AEAD || outn < sn - 16u ||
        (sn > 16u && !out)) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    ctn = sn - 16u;
    if (an == 0u || !aad) aad = &none;
    out_p = (ctn == 0u || !out) ? &none : out;
    memcpy(tag, sealed + ctn, 16u);

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_DecryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_DecryptInit_ex(ctx, NULL, NULL, key, nonce) == 1) {
        int aad_ok = (an == 0u) ? 1 : (EVP_DecryptUpdate(ctx, NULL, &outl, aad, (int)an) == 1);
        int pt_ok = (ctn == 0u) ? 1 : (EVP_DecryptUpdate(ctx, out_p, &outl, sealed, (int)ctn) == 1);
        if (aad_ok && pt_ok &&
            EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_TAG, 16, tag) == 1 &&
            EVP_DecryptFinal_ex(ctx, out_p + (ctn == 0u ? 0 : outl), &finl) == 1) {
            size_t written = (ctn == 0u ? 0u : (size_t)outl) + (size_t)finl;
            if (written == ctn) ok = 1;
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(tag, sizeof(tag));
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return (int64_t)ctn;
}

/* XChaCha20-Poly1305 AEAD seal (32-byte key, 24-byte nonce, 16-byte tag appended). */
int64_t cm_xchacha20_poly1305_seal(
    const uint8_t *key, size_t kn,
    const uint8_t *nonce24, size_t nn,
    const uint8_t *aad, size_t an,
    const uint8_t *pt, size_t ptn,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    uint8_t subkey[32];
    uint8_t n12[12];
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int ok = 0;

    if (!key || kn != 32u || !nonce24 || nn != 24u || ptn > CM_EXT_MAX_AEAD ||
        an > CM_EXT_MAX_AEAD || !out || outn < ptn + 16u) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    if (an == 0u || !aad) aad = &none;
    if (ptn == 0u || !pt) pt = &none;

    cm_hchacha20(key, nonce24, subkey);
    memset(n12, 0, 4u);
    memcpy(n12 + 4u, nonce24 + 16u, 8u);

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_EncryptInit_ex(ctx, EVP_chacha20_poly1305(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_IVLEN, 12, NULL) == 1 &&
        EVP_EncryptInit_ex(ctx, NULL, NULL, subkey, n12) == 1) {
        int aad_ok = (an == 0u) ? 1 : (EVP_EncryptUpdate(ctx, NULL, &outl, aad, (int)an) == 1);
        int ct_ok = (ptn == 0u) ? 1 : (EVP_EncryptUpdate(ctx, out, &outl, pt, (int)ptn) == 1);
        if (aad_ok && ct_ok &&
            EVP_EncryptFinal_ex(ctx, out + (ptn == 0u ? 0 : outl), &finl) == 1) {
            size_t written = (ptn == 0u ? 0u : (size_t)outl) + (size_t)finl;
            if (written == ptn &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_GET_TAG, 16, out + ptn) == 1) {
                ok = 1;
            }
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(subkey, sizeof(subkey));
    OPENSSL_cleanse(n12, sizeof(n12));
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return (int64_t)(ptn + 16u);
}

/* XChaCha20-Poly1305 AEAD open (32-byte key, 24-byte nonce, 16-byte tag at tail). */
int64_t cm_xchacha20_poly1305_open(
    const uint8_t *key, size_t kn,
    const uint8_t *nonce24, size_t nn,
    const uint8_t *aad, size_t an,
    const uint8_t *sealed, size_t sn,
    uint8_t *out, size_t outn
) {
    uint8_t none = 0;
    uint8_t subkey[32];
    uint8_t n12[12];
    uint8_t tag[16];
    size_t ctn;
    uint8_t *out_p;
    EVP_CIPHER_CTX *ctx = NULL;
    int outl = 0;
    int finl = 0;
    int ok = 0;

    if (!key || kn != 32u || !nonce24 || nn != 24u || !sealed || sn < 16u ||
        sn - 16u > CM_EXT_MAX_AEAD || an > CM_EXT_MAX_AEAD || outn < sn - 16u ||
        (sn > 16u && !out)) {
        cm_ext_cleanse_out(out, outn);
        return -1;
    }
    ctn = sn - 16u;
    if (an == 0u || !aad) aad = &none;
    out_p = (ctn == 0u || !out) ? &none : out;
    memcpy(tag, sealed + ctn, 16u);

    cm_hchacha20(key, nonce24, subkey);
    memset(n12, 0, 4u);
    memcpy(n12 + 4u, nonce24 + 16u, 8u);

    ctx = EVP_CIPHER_CTX_new();
    if (ctx &&
        EVP_DecryptInit_ex(ctx, EVP_chacha20_poly1305(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_IVLEN, 12, NULL) == 1 &&
        EVP_DecryptInit_ex(ctx, NULL, NULL, subkey, n12) == 1) {
        int aad_ok = (an == 0u) ? 1 : (EVP_DecryptUpdate(ctx, NULL, &outl, aad, (int)an) == 1);
        int pt_ok = (ctn == 0u) ? 1 : (EVP_DecryptUpdate(ctx, out_p, &outl, sealed, (int)ctn) == 1);
        if (aad_ok && pt_ok &&
            EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_AEAD_SET_TAG, 16, tag) == 1 &&
            EVP_DecryptFinal_ex(ctx, out_p + (ctn == 0u ? 0 : outl), &finl) == 1) {
            size_t written = (ctn == 0u ? 0u : (size_t)outl) + (size_t)finl;
            if (written == ctn) ok = 1;
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(subkey, sizeof(subkey));
    OPENSSL_cleanse(n12, sizeof(n12));
    OPENSSL_cleanse(tag, sizeof(tag));
    ERR_clear_error();
    if (!ok) {
        cm_ext_cleanse_out(out, outn);
        return -2;
    }
    return (int64_t)ctn;
}
