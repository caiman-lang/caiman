#!/usr/bin/env bash
# Builds the std/-based broker variant (lane 006): broker_std.cm -> C (caiman-proto --emit-c) -> cc $CAIMAN_CFLAGS (tools/default_cflags.txt) -> binary.
# Output goes to scratch/broker/ (git-ignored): broker.c and caiman-broker-bin.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
PROTO="$REPO/prototype/target/release/caiman-proto"
. "$REPO/tools/cflags.sh"   # CAIMAN_CFLAGS: the one definition of the default C flags (lane 033)
OUT="$REPO/scratch/broker_std"

if [ ! -x "$PROTO" ]; then
    cargo build --release --quiet --manifest-path "$REPO/prototype/Cargo.toml"
fi
mkdir -p "$OUT"
"$PROTO" --emit-c "$HERE/broker_std.cm" -o "$OUT/broker.c"
cc $CAIMAN_CFLAGS -Wall -o "$OUT/caiman-broker-bin" "$OUT/broker.c"
echo "built $OUT/caiman-broker-bin"
