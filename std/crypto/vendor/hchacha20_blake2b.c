/* Minimal, allocation-free, constant-time HChaCha20 and RFC 7693 keyed BLAKE2b.
   All stack state is wiped via OPENSSL_cleanse before return.
   Pinned by SHA-256 in std/crypto/caiman.lock. */
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <openssl/crypto.h>

#include "hchacha20_blake2b.h"

__attribute__((unused))
static inline uint32_t cm_load32_le(const uint8_t p[4]) {
    return ((uint32_t)p[0])
         | ((uint32_t)p[1] << 8)
         | ((uint32_t)p[2] << 16)
         | ((uint32_t)p[3] << 24);
}

__attribute__((unused))
static inline void cm_store32_le(uint8_t p[4], uint32_t v) {
    p[0] = (uint8_t)(v & 0xffu);
    p[1] = (uint8_t)((v >> 8) & 0xffu);
    p[2] = (uint8_t)((v >> 16) & 0xffu);
    p[3] = (uint8_t)((v >> 24) & 0xffu);
}

__attribute__((unused))
static inline uint64_t cm_load64_le(const uint8_t p[8]) {
    return ((uint64_t)p[0])
         | ((uint64_t)p[1] << 8)
         | ((uint64_t)p[2] << 16)
         | ((uint64_t)p[3] << 24)
         | ((uint64_t)p[4] << 32)
         | ((uint64_t)p[5] << 40)
         | ((uint64_t)p[6] << 48)
         | ((uint64_t)p[7] << 56);
}

__attribute__((unused))
static inline void cm_store64_le(uint8_t p[8], uint64_t v) {
    p[0] = (uint8_t)(v & 0xffu);
    p[1] = (uint8_t)((v >> 8) & 0xffu);
    p[2] = (uint8_t)((v >> 16) & 0xffu);
    p[3] = (uint8_t)((v >> 24) & 0xffu);
    p[4] = (uint8_t)((v >> 32) & 0xffu);
    p[5] = (uint8_t)((v >> 40) & 0xffu);
    p[6] = (uint8_t)((v >> 48) & 0xffu);
    p[7] = (uint8_t)((v >> 56) & 0xffu);
}

__attribute__((unused))
static inline uint32_t cm_rotl32(uint32_t x, unsigned int n) {
    return (x << n) | (x >> (32u - n));
}

__attribute__((unused))
static inline uint64_t cm_rotr64(uint64_t x, unsigned int n) {
    return (x >> n) | (x << (64u - n));
}

__attribute__((unused))
static inline void cm_chacha_qr(uint32_t x[16], int a, int b, int c, int d) {
    x[a] += x[b]; x[d] ^= x[a]; x[d] = cm_rotl32(x[d], 16u);
    x[c] += x[d]; x[b] ^= x[c]; x[b] = cm_rotl32(x[b], 12u);
    x[a] += x[b]; x[d] ^= x[a]; x[d] = cm_rotl32(x[d], 8u);
    x[c] += x[d]; x[b] ^= x[c]; x[b] = cm_rotl32(x[b], 7u);
}

void cm_hchacha20(const uint8_t key[32], const uint8_t nonce16[16], uint8_t subkey_out[32]) {
    uint32_t x[16];
    int i;
    if (!key || !nonce16 || !subkey_out) {
        if (subkey_out) OPENSSL_cleanse(subkey_out, 32);
        return;
    }
    x[0]  = 0x61707865u;
    x[1]  = 0x3320646eu;
    x[2]  = 0x79622d32u;
    x[3]  = 0x6b206574u;
    for (i = 0; i < 8; i++) {
        x[4 + i] = cm_load32_le(key + (size_t)i * 4u);
    }
    for (i = 0; i < 4; i++) {
        x[12 + i] = cm_load32_le(nonce16 + (size_t)i * 4u);
    }
    for (i = 0; i < 10; i++) {
        cm_chacha_qr(x, 0, 4,  8, 12);
        cm_chacha_qr(x, 1, 5,  9, 13);
        cm_chacha_qr(x, 2, 6, 10, 14);
        cm_chacha_qr(x, 3, 7, 11, 15);
        cm_chacha_qr(x, 0, 5, 10, 15);
        cm_chacha_qr(x, 1, 6, 11, 12);
        cm_chacha_qr(x, 2, 7,  8, 13);
        cm_chacha_qr(x, 3, 4,  9, 14);
    }
    for (i = 0; i < 4; i++) {
        cm_store32_le(subkey_out + (size_t)i * 4u, x[i]);
        cm_store32_le(subkey_out + 16u + (size_t)i * 4u, x[12 + i]);
    }
    OPENSSL_cleanse(x, sizeof(x));
}

static const uint64_t cm_b2b_iv[8] = {
    0x6a09e667f3bcc908ULL, 0xbb67ae8584caa73bULL,
    0x3c6ef372fe94f82bULL, 0xa54ff53a5f1d36f1ULL,
    0x510e527fade682d1ULL, 0x9b05688c2b3e6c1fULL,
    0x1f83d9abfb41bd6bULL, 0x5be0cd19137e2179ULL
};

static const uint8_t cm_b2b_sigma[10][16] = {
    {  0,  1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14, 15 },
    { 14, 10,  4,  8,  9, 15, 13,  6,  1, 12,  0,  2, 11,  7,  5,  3 },
    { 11,  8, 12,  0,  5,  2, 15, 13, 10, 14,  3,  6,  7,  1,  9,  4 },
    {  7,  9,  3,  1, 13, 12, 11, 14,  2,  6,  5, 10,  4,  0, 15,  8 },
    {  9,  0,  5,  7,  2,  4, 10, 15, 14,  1, 11, 12,  6,  8,  3, 13 },
    {  2, 12,  6, 10,  0, 11,  8,  3,  4, 13,  7,  5, 15, 14,  1,  9 },
    { 12,  5,  1, 15, 14, 13,  4, 10,  0,  7,  6,  3,  9,  2,  8, 11 },
    { 13, 11,  7, 14, 12,  1,  3,  9,  5,  0, 15,  4,  8,  6,  2, 10 },
    {  6, 15, 14,  9, 11,  3,  0,  8, 12,  2, 13,  7,  1,  4, 10,  5 },
    { 10,  2,  8,  4,  7,  6,  1,  5, 15, 11,  9, 14,  3, 12, 13,  0 }
};

__attribute__((unused))
static inline void cm_b2b_g(uint64_t v[16], int a, int b, int c, int d, uint64_t x, uint64_t y) {
    v[a] = v[a] + v[b] + x;
    v[d] = cm_rotr64(v[d] ^ v[a], 32u);
    v[c] = v[c] + v[d];
    v[b] = cm_rotr64(v[b] ^ v[c], 24u);
    v[a] = v[a] + v[b] + y;
    v[d] = cm_rotr64(v[d] ^ v[a], 16u);
    v[c] = v[c] + v[d];
    v[b] = cm_rotr64(v[b] ^ v[c], 63u);
}

static void cm_b2b_compress(uint64_t h[8], const uint8_t block[128], uint64_t t0, uint64_t t1, int last) {
    uint64_t m[16];
    uint64_t v[16];
    int i, r;

    for (i = 0; i < 16; i++) {
        m[i] = cm_load64_le(block + (size_t)i * 8u);
    }
    for (i = 0; i < 8; i++) {
        v[i] = h[i];
        v[8 + i] = cm_b2b_iv[i];
    }
    v[12] ^= t0;
    v[13] ^= t1;
    if (last) {
        v[14] = ~v[14];
    }
    for (r = 0; r < 12; r++) {
        const uint8_t *s = cm_b2b_sigma[r % 10];
        cm_b2b_g(v, 0, 4,  8, 12, m[s[0]],  m[s[1]]);
        cm_b2b_g(v, 1, 5,  9, 13, m[s[2]],  m[s[3]]);
        cm_b2b_g(v, 2, 6, 10, 14, m[s[4]],  m[s[5]]);
        cm_b2b_g(v, 3, 7, 11, 15, m[s[6]],  m[s[7]]);
        cm_b2b_g(v, 0, 5, 10, 15, m[s[8]],  m[s[9]]);
        cm_b2b_g(v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        cm_b2b_g(v, 2, 7,  8, 13, m[s[12]], m[s[13]]);
        cm_b2b_g(v, 3, 4,  9, 14, m[s[14]], m[s[15]]);
    }
    for (i = 0; i < 8; i++) {
        h[i] ^= v[i] ^ v[8 + i];
    }
    OPENSSL_cleanse(m, sizeof(m));
    OPENSSL_cleanse(v, sizeof(v));
}

int cm_blake2b_keyed(
    const uint8_t *key,
    size_t key_len,
    const uint8_t *data,
    size_t data_len,
    uint8_t *out,
    size_t out_len
) {
    uint64_t h[8];
    uint8_t buf[128];
    uint8_t out_full[64];
    size_t buflen = 0;
    size_t pos = 0;
    uint64_t t0 = 0;
    uint64_t t1 = 0;
    int i;

    if (!out || out_len < 1u || out_len > 64u || key_len > 64u) {
        if (out && out_len > 0u) OPENSSL_cleanse(out, out_len);
        return -1;
    }
    if ((key_len > 0u && !key) || (data_len > 0u && !data)) {
        OPENSSL_cleanse(out, out_len);
        return -1;
    }

    for (i = 0; i < 8; i++) {
        h[i] = cm_b2b_iv[i];
    }
    /* RFC 7693 section 2.5: param[0]=out_len, param[1]=key_len, param[2]=1, param[3]=1 */
    h[0] ^= 0x01010000ULL ^ ((uint64_t)key_len << 8) ^ (uint64_t)out_len;

    memset(buf, 0, sizeof(buf));
    if (key_len > 0u) {
        memcpy(buf, key, key_len);
        buflen = 128u;
    }

    while (pos < data_len) {
        if (buflen == 128u) {
            t0 += 128u;
            if (t0 < 128u) t1++;
            cm_b2b_compress(h, buf, t0, t1, 0);
            buflen = 0;
        }
        {
            size_t avail = 128u - buflen;
            size_t rem = data_len - pos;
            size_t take = rem < avail ? rem : avail;
            memcpy(buf + buflen, data + pos, take);
            buflen += take;
            pos += take;
        }
    }

    if (buflen < 128u) {
        memset(buf + buflen, 0, 128u - buflen);
    }
    t0 += (uint64_t)buflen;
    if (t0 < (uint64_t)buflen) t1++;
    cm_b2b_compress(h, buf, t0, t1, 1);

    for (i = 0; i < 8; i++) {
        cm_store64_le(out_full + (size_t)i * 8u, h[i]);
    }
    memcpy(out, out_full, out_len);

    OPENSSL_cleanse(h, sizeof(h));
    OPENSSL_cleanse(buf, sizeof(buf));
    OPENSSL_cleanse(out_full, sizeof(out_full));
    return 0;
}
