/* Minimal, allocation-free, constant-time HChaCha20 (draft-irtf-cfrg-xchacha)
   and RFC 7693 keyed variable-output BLAKE2b (1 <= out_len <= 64, 0 <= key_len <= 64).
   Pinned by SHA-256 in std/crypto/caiman.lock. */
#ifndef CM_HCHACHA20_BLAKE2B_H
#define CM_HCHACHA20_BLAKE2B_H

#include <stddef.h>
#include <stdint.h>

void cm_hchacha20(const uint8_t key[32], const uint8_t nonce16[16], uint8_t subkey_out[32]);

int cm_blake2b_keyed(
    const uint8_t *key,
    size_t key_len,
    const uint8_t *data,
    size_t data_len,
    uint8_t *out,
    size_t out_len
);

#endif /* CM_HCHACHA20_BLAKE2B_H */
