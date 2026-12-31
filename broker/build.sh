#!/usr/bin/env bash
# Builds the Caiman Kafka-subset broker: broker.cm -> C (caiman-proto --emit-c) -> cc $CAIMAN_CFLAGS (tools/default_cflags.txt) -> binary.
# Output goes to scratch/broker/ (git-ignored): broker.c and caiman-broker-bin.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
PROTO="$REPO/prototype/target/release/caiman-proto"
. "$REPO/tools/cflags.sh"   # CAIMAN_CFLAGS: the one definition of the default C flags (lane 033)
# BROKER_SRC / BROKER_OUT select a variant (lane 035 S7: broker/broker_registry.cm into scratch/broker_registry); the default is unchanged.
SRC="${BROKER_SRC:-$HERE/broker.cm}"
OUT="${BROKER_OUT:-$REPO/scratch/broker}"

# Always let cargo decide (a no-op when up to date): a stale release compiler cannot parse newer language items.
cargo build --release --quiet --manifest-path "$REPO/prototype/Cargo.toml"
mkdir -p "$OUT"
"$PROTO" --emit-c "$SRC" -o "$OUT/broker.c"
cc $CAIMAN_CFLAGS -Wall -o "$OUT/caiman-broker-bin" "$OUT/broker.c"
echo "built $OUT/caiman-broker-bin"
