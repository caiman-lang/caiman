#!/usr/bin/env bash
# Static binaries and local Docker images for the fenced series (DECISIONS.md 45.1, 45.2).
# Outputs live in scratch/docker/ (git-ignored). No network: the toolchain is local, the images are based on the
# local alpine:latest and have no RUN steps. Images: caiman-fenced:local, rust-fenced:local, loadgen-fenced:local.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
. "$REPO/tools/cflags.sh"   # lane 033: CAIMAN_CFLAGS, the one definition of the default C flags
OUT="$REPO/scratch/docker"
BIN="$OUT/bin"
PROTO="$REPO/prototype/target/release/caiman-proto"
mkdir -p "$BIN"

# 1. Caiman broker: broker.cm -> C (caiman-proto --emit-c) -> gcc $CAIMAN_CFLAGS -static (default flags, tools/default_cflags.txt; same source as broker/build.sh).
if [ ! -x "$PROTO" ]; then
    cargo build --release --quiet --manifest-path "$REPO/prototype/Cargo.toml"
fi
"$PROTO" --emit-c "$REPO/broker/broker.cm" -o "$OUT/broker-static.c"
gcc $CAIMAN_CFLAGS -static -Wall -o "$BIN/caiman-broker-bin" "$OUT/broker-static.c" -lm
echo "static Caiman broker: $BIN/caiman-broker-bin"

# 2. Rust reference: glibc target with crt-static. Separate target dir, so the normal build is untouched.
RUSTFLAGS='-C target-feature=+crt-static' CARGO_TARGET_DIR="$OUT/rust-target" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$REPO/kafka-subset/Cargo.toml"
cp "$OUT/rust-target/x86_64-unknown-linux-gnu/release/kafka-subset" "$BIN/kafka-subset-static"
echo "static Rust reference: $BIN/kafka-subset-static"

# 3. Load generator for the host (std only), and a static copy for the container image (Dockerfile.loadgen).
cargo build --release --quiet --manifest-path "$REPO/bench/loadgen/Cargo.toml"
RUSTFLAGS='-C target-feature=+crt-static' CARGO_TARGET_DIR="$OUT/loadgen-target" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$REPO/bench/loadgen/Cargo.toml"
cp "$OUT/loadgen-target/x86_64-unknown-linux-gnu/release/loadgen" "$BIN/loadgen-static"

for f in "$BIN/caiman-broker-bin" "$BIN/kafka-subset-static"; do
    echo "linkage of $(basename "$f"): $(ldd "$f" 2>&1 | head -1)"
done

# 4. Local images. Build contexts are staged copies; the Dockerfiles stay in bench/docker/.
rm -rf "$OUT/ctx-caiman" "$OUT/ctx-rust" "$OUT/ctx-loadgen"
mkdir -p "$OUT/ctx-caiman" "$OUT/ctx-rust" "$OUT/ctx-loadgen"
cp "$BIN/caiman-broker-bin" "$HERE/caiman-broker.sh" "$OUT/ctx-caiman/"
cp "$BIN/kafka-subset-static" "$OUT/ctx-rust/"
cp "$BIN/loadgen-static" "$OUT/ctx-loadgen/"
docker build -q -f "$HERE/Dockerfile.caiman" -t caiman-fenced:local "$OUT/ctx-caiman"
docker build -q -f "$HERE/Dockerfile.rust" -t rust-fenced:local "$OUT/ctx-rust"
docker build -q -f "$HERE/Dockerfile.loadgen" -t loadgen-fenced:local "$OUT/ctx-loadgen"
echo "images: caiman-fenced:local rust-fenced:local loadgen-fenced:local"
