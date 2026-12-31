#!/usr/bin/env bash
# Builds the audit log writer, verifier and viewer (C only) into scratch/audit_log/: writer-bin, verify-bin, view-bin.
# Uses the release compiler already built (prototype/target/release/caiman-proto); PROTO overrides it.
# The programs live in sha/ (a package of their own: they hash with std/crypto, algorithm 2, lane 383); the emitted C calls
# the shim of std/crypto, so it is compiled with that file and linked with libcrypto, which `--run-c` does by itself.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../../.." && pwd -P)"
PROTO="${PROTO:-$REPO/prototype/target/release/caiman-proto}"
. "$REPO/tools/cflags.sh"   # CAIMAN_CFLAGS: the one definition of the default C flags
OUT="${AUDIT_OUT:-$REPO/scratch/audit_log}"
mkdir -p "$OUT"
for p in main:writer-bin verify:verify-bin audit_view:view-bin; do
    src="${p%%:*}"; bin="${p##*:}"
    "$PROTO" --emit-c "$HERE/sha/$src.cm" -o "$OUT/$src.c" 2>/dev/null
    cc $CAIMAN_CFLAGS -Wall -o "$OUT/$bin" "$OUT/$src.c" "$REPO/std/crypto/cm_crypto.c" -lcrypto -lm
done
echo "built $OUT/writer-bin, $OUT/verify-bin and $OUT/view-bin"
