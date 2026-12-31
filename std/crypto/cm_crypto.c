/* Lane 317 (DECISIONS 117.317; docs/spec/STD_CRYPTO.md; FFI_DESIGN section 18, D3): the shim between the Caiman wrappers of
   crypto.cm and the system libcrypto. Five functions with only stable parameter types. A result is a count (>= 0) or a
   negative status: -1 for a size the library cannot take, -2 for a library failure. The shim allocates nothing, holds no
   global state and keeps no pointer after it returns. It writes no cryptography of its own. It has no prototype in the
   library header, so the tests of the package are the check of the declarations in crypto.cm. */
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/rand.h>

#define CM_DIGEST_LEN 32

int64_t cm_sha256(const uint8_t *data, size_t n, uint8_t *out, size_t outn) {
    unsigned int len = 0;
    uint8_t none = 0;
    if (outn < CM_DIGEST_LEN) return -1;
    if (n == 0) data = &none;
    if (EVP_Digest(data, n, out, &len, EVP_sha256(), NULL) != 1 || len != CM_DIGEST_LEN) {
        OPENSSL_cleanse(out, outn);
        return -2;
    }
    return (int64_t)len;
}

int64_t cm_hmac_sha256(const uint8_t *key, size_t kn, const uint8_t *data, size_t n, uint8_t *out, size_t outn) {
    unsigned int len = 0;
    uint8_t none = 0; /* an empty buffer may arrive as a null pointer, which the library refuses as a key */
    if (outn < CM_DIGEST_LEN || kn > (size_t)INT_MAX) return -1;
    if (kn == 0) key = &none;
    if (n == 0) data = &none;
    if (HMAC(EVP_sha256(), key, (int)kn, data, n, out, &len) == NULL || len != CM_DIGEST_LEN) {
        OPENSSL_cleanse(out, outn);
        return -2;
    }
    return (int64_t)len;
}

int64_t cm_random_fill(uint8_t *out, size_t n) {
    if (n > (size_t)INT_MAX) return -1;
    if (n == 0) return 0;
    if (RAND_bytes(out, (int)n) != 1) {
        OPENSSL_cleanse(out, n);
        return -2;
    }
    return (int64_t)n;
}

int32_t cm_ct_equal(const uint8_t *a, size_t an, const uint8_t *b, size_t bn) {
    if (an != bn) return 0;
    if (an == 0) return 1;
    return CRYPTO_memcmp(a, b, an) == 0 ? 1 : 0;
}

int64_t cm_wipe(uint8_t *p, size_t n) {
    if (n > 0) OPENSSL_cleanse(p, n);
    return 0;
}
