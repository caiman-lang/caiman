#!/usr/bin/env bash
# Image for the null server used by bench/wslc/run_wslc3.py --v2 (loadgen ceiling). Same recipe as the loadgen2 image
# in build_wslc3.sh: static glibc binary on the local alpine:latest, no RUN steps. Output in scratch/wslc3/ (git-ignored).
# Usage: build_nullserver.sh --tag T     -> nullserver-fenced-T:local and scratch/wslc3/tar-null/nullserver-fenced-T.tar
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
TAG=""
while [ $# -gt 0 ]; do
    case "$1" in
        --tag) TAG="${2:?build_nullserver.sh: --tag needs a value}"; shift 2 ;;
        *) echo "build_nullserver.sh: unknown argument: $1" >&2; exit 64 ;;
    esac
done
[ -n "$TAG" ] || { echo "build_nullserver.sh: --tag is required" >&2; exit 64; }
OUT="$REPO/scratch/wslc3"; CTX="$OUT/ctx-null"; TAR="$OUT/tar-null"
rm -rf "$CTX" "$TAR"; mkdir -p "$CTX" "$TAR"
RUSTFLAGS='-C target-feature=+crt-static' CARGO_TARGET_DIR="$OUT/target-null" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$REPO/bench/nullserver/Cargo.toml"
cp "$OUT/target-null/x86_64-unknown-linux-gnu/release/nullserver" "$CTX/nullserver-static"
cp "$HERE/Dockerfile.nullserver" "$CTX/Dockerfile"
docker build -q -f "$CTX/Dockerfile" -t "nullserver-fenced-$TAG:local" "$CTX"
docker save -o "$TAR/nullserver-fenced-$TAG.tar" "nullserver-fenced-$TAG:local"
(cd "$TAR" && sha256sum ./*.tar > SHA256SUMS)
echo "binary sha256: $(sha256sum "$CTX/nullserver-static" | cut -d' ' -f1)"
echo "source sha256: $(cat "$REPO"/bench/nullserver/src/main.rs | sha256sum | cut -d' ' -f1)  git: $(git -C "$REPO" rev-parse HEAD)"
echo "image id: $(docker image inspect -f '{{.Id}}' "nullserver-fenced-$TAG:local")"
echo "tar: $TAR/nullserver-fenced-$TAG.tar"
