#!/usr/bin/env bash
# Three-broker WSLC series (DECISIONS.md 63.2, 58.x, 73.1): images for host W, built on this machine.
# Output lives in scratch/wslc3/ (git-ignored). The repo sources are never edited: the bind addresses are
# patched in COPIES (bench-only, 0.0.0.0 so that other containers can reach the broker by name).
#
# Usage: build_wslc3.sh [--tag T] [--allow-dirty]
#   --tag T        image tags get the suffix -T (--tag b1 gives caiman-fenced-any-b1:local, and so on).
#                  Without it the names are the v2 names that bench/wslc/run_wslc3.py uses.
#   --allow-dirty  build although prototype/src, broker/ or kafka-subset/ have uncommitted changes.
#                  The provenance then says DIRTY. Without it the script refuses to build.
#
# Images (all static, on the local alpine:latest, no RUN steps):
#   A = rust-fenced-any-v2:local     kafka-subset (naive Rust reference), bind patched
#   B = caiman-fenced-any-v2:local   Caiman broker, C via gcc $CAIMAN_CFLAGS (tools/default_cflags.txt) from the CURRENT prototype, bind patched
#   C = tuned-fenced-any:local       bench/tuned-rust (tuned Rust twin), bind patched
#   L = loadgen2-fenced:local        bench/loadgen2 (unpatched, it is a client)
# Provenance (73.1): scratch/wslc3/PROVENANCE.txt (build time UTC, git HEAD and status, sha256 of the sources
# and binaries, toolchain versions, the gcc flags, sha256 and image id of each image tar). Each image also
# carries /provenance (the same block plus that image's binary hash), copied in from a staged Dockerfile
# (bench/docker/Dockerfile.* stay unchanged).
# Then the tarballs (docker save) go to scratch/wslc3/tar/ with SHA256SUMS.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
OUT="$REPO/scratch/wslc3"
BIN="$OUT/bin"
SRC="$OUT/src"
CTX="$OUT/ctx"
TAR="$OUT/tar"
PROTO="$REPO/prototype/target/release/caiman-proto"
LISTEN_STATIC='-C target-feature=+crt-static'

TAG=""
ALLOW_DIRTY=0
while [ $# -gt 0 ]; do
    case "$1" in
        --tag) TAG="${2:?build_wslc3.sh: --tag needs a value}"; shift 2 ;;
        --allow-dirty) ALLOW_DIRTY=1; shift ;;
        *) echo "build_wslc3.sh: unknown argument: $1" >&2; exit 64 ;;
    esac
done
case "$TAG" in
    ''|[A-Za-z0-9]*) ;;
    *) echo "build_wslc3.sh: --tag must start with a letter or digit: $TAG" >&2; exit 64 ;;
esac
case "$TAG" in
    *[!A-Za-z0-9._-]*) echo "build_wslc3.sh: --tag may contain only letters, digits, . _ -: $TAG" >&2; exit 64 ;;
esac
if [ -n "$TAG" ]; then
    IMG_CAIMAN="caiman-fenced-any-$TAG"; IMG_RUST="rust-fenced-any-$TAG"
    IMG_TUNED="tuned-fenced-any-$TAG"; IMG_LG="loadgen2-fenced-$TAG"
else
    IMG_CAIMAN="caiman-fenced-any-v2"; IMG_RUST="rust-fenced-any-v2"
    IMG_TUNED="tuned-fenced-any"; IMG_LG="loadgen2-fenced"
fi

# Refuse before anything is deleted: the broker sources must be committed (or --allow-dirty is given).
SRC_DIRTY="$(git -C "$REPO" status --porcelain --untracked-files=all -- prototype/src broker kafka-subset)"
if [ -n "$SRC_DIRTY" ]; then
    if [ "$ALLOW_DIRTY" -ne 1 ]; then
        echo "build_wslc3.sh: refusing to build, uncommitted changes in prototype/src, broker/ or kafka-subset/:" >&2
        echo "$SRC_DIRTY" >&2
        echo "commit them, or rerun with --allow-dirty (the provenance then says DIRTY)." >&2
        exit 1
    fi
    echo "build_wslc3.sh: --allow-dirty: building with uncommitted changes (provenance says DIRTY)" >&2
fi

rm -rf "$BIN" "$SRC" "$CTX" "$TAR"
mkdir -p "$BIN" "$SRC" "$CTX" "$TAR"

# 0. Current prototype (required before the Caiman emit).
cargo build --release --quiet --manifest-path "$REPO/prototype/Cargo.toml"

# 1. Caiman broker: emit C, patch the listen address in rt_tcp_listen only (the connect helper keeps loopback).
"$PROTO" --emit-c "$REPO/broker/broker.cm" -o "$OUT/broker-src.c"
python3 -I - "$OUT/broker-src.c" "$OUT/broker-any.c" <<'PY'
import sys
src, dst = sys.argv[1], sys.argv[2]
text = open(src, encoding="utf-8").read()
name = "rt_os_tcp_listen(" if "static inline int rt_os_tcp_listen(" in text else "rt_tcp_listen("  # lane 034: the bind moved to the OS layer with the runtime extraction
start = text.index("static inline int " + name)
end = text.index("\n}\n", start) + 3
fn = text[start:end]
old = "a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);"
assert fn.count(old) == 1, "expected one loopback bind in the listen function, found %d" % fn.count(old)
assert "bind(fd" in fn, "the listen function does not bind"
patched = fn.replace(old, "a.sin_addr.s_addr = htonl(INADDR_ANY);")
open(dst, "w", encoding="utf-8").write(text[:start] + patched + text[end:])
print("caiman: rt_tcp_listen patched to INADDR_ANY (bench only)")
PY
. "$(dirname "${BASH_SOURCE[0]}")/../../tools/cflags.sh"   # lane 033: the one definition of the default C flags
CAIMAN_GCC_FLAGS="$CAIMAN_CFLAGS -static -Wall"
gcc $CAIMAN_GCC_FLAGS -o "$BIN/caiman-broker-any" "$OUT/broker-any.c" -lm
echo "static Caiman broker (any): $BIN/caiman-broker-any"

# 2. Rust reference (kafka-subset): copy the crate, patch the one bind literal, build static.
cp -r "$REPO/kafka-subset" "$SRC/kafka-subset"
rm -rf "$SRC/kafka-subset/target"
python3 -I - "$SRC/kafka-subset/src/main.rs" <<'PY'
import sys
p = sys.argv[1]
text = open(p, encoding="utf-8").read()
old = 'TcpListener::bind(("127.0.0.1", port))'
assert text.count(old) == 1, "kafka-subset bind literal count %d" % text.count(old)
open(p, "w", encoding="utf-8").write(text.replace(old, 'TcpListener::bind(("0.0.0.0", port))'))
print("kafka-subset: listener patched to 0.0.0.0 (bench only)")
PY
RUSTFLAGS="$LISTEN_STATIC" CARGO_TARGET_DIR="$OUT/target-a" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$SRC/kafka-subset/Cargo.toml"
cp "$OUT/target-a/x86_64-unknown-linux-gnu/release/kafka-subset" "$BIN/kafka-subset-any"

# 3. Tuned Rust twin (bench/tuned-rust): copy the crate, patch the listener (HOST is also advertised in Metadata;
#    the advertised address is left as the other brokers have it), build static.
cp -r "$REPO/bench/tuned-rust" "$SRC/tuned-rust"
rm -rf "$SRC/tuned-rust/target"
python3 -I - "$SRC/tuned-rust/src/main.rs" <<'PY'
import sys
p = sys.argv[1]
text = open(p, encoding="utf-8").read()
old = "TcpListener::bind((HOST, port))"
assert text.count(old) == 1, "tuned-rust bind literal count %d" % text.count(old)
open(p, "w", encoding="utf-8").write(text.replace(old, 'TcpListener::bind(("0.0.0.0", port))'))
print("tuned-rust: listener patched to 0.0.0.0 (bench only)")
PY
RUSTFLAGS="$LISTEN_STATIC" CARGO_TARGET_DIR="$OUT/target-c" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$SRC/tuned-rust/Cargo.toml"
cp "$OUT/target-c/x86_64-unknown-linux-gnu/release/tuned-kafka-subset" "$BIN/tuned-kafka-subset-any"

# 4. Load generator loadgen2 (client, unpatched), static.
RUSTFLAGS="$LISTEN_STATIC" CARGO_TARGET_DIR="$OUT/target-lg" \
    cargo build --release --quiet --target x86_64-unknown-linux-gnu --manifest-path "$REPO/bench/loadgen2/Cargo.toml"
cp "$OUT/target-lg/x86_64-unknown-linux-gnu/release/loadgen2" "$BIN/loadgen2-static"

for f in "$BIN"/*; do
    echo "linkage of $(basename "$f"): $(ldd "$f" 2>&1 | head -1)"
done

# 5. Provenance block (common to all images), written before the images are built.
sha() { sha256sum "$1" | awk '{print $1}'; }
COMMON="$OUT/provenance-common.txt"
{
    echo "build time (UTC): $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "build_wslc3.sh: image tag suffix: ${TAG:-(none, v2 names)}; --allow-dirty: $([ "$ALLOW_DIRTY" -eq 1 ] && echo yes || echo no)"
    echo "git HEAD: $(git -C "$REPO" rev-parse HEAD)"
    MODIFIED="$(git -C "$REPO" status --short --untracked-files=no)"
    if [ -z "$MODIFIED" ] && [ -z "$SRC_DIRTY" ]; then
        echo "git status: clean (no tracked changes)"
    else
        echo "git status: DIRTY (tracked changes listed below, git status --short format)"
        [ -n "$MODIFIED" ] && echo "$MODIFIED" | sed 's/^/  /'
        [ -n "$SRC_DIRTY" ] && echo "$SRC_DIRTY" | sed 's/^/  untracked or in build paths: /'
    fi
    echo "git untracked files (any path, not in the stamp state unless listed): $(git -C "$REPO" ls-files --others --exclude-standard | wc -l)"
    echo "sha256 prototype/target/release/caiman-proto (built binary): $(sha "$PROTO")"
    echo "sha256 broker/broker.cm: $(sha "$REPO/broker/broker.cm")"
    echo "sha256 emitted C, broker-any.c (after the bench bind patch): $(sha "$OUT/broker-any.c")"
    echo "sha256 kafka-subset/src/main.rs (repo): $(sha "$REPO/kafka-subset/src/main.rs")"
    echo "sha256 kafka-subset/src/main.rs (built copy, bench bind patch): $(sha "$SRC/kafka-subset/src/main.rs")"
    echo "sha256 bench/tuned-rust/src/main.rs (repo): $(sha "$REPO/bench/tuned-rust/src/main.rs")"
    echo "sha256 bench/tuned-rust/src/main.rs (built copy, bench bind patch): $(sha "$SRC/tuned-rust/src/main.rs")"
    echo "rustc: $(rustc --version)"
    echo "cargo: $(cargo --version)"
    echo "gcc: $(gcc --version | head -1)"
    echo "caiman broker gcc flags: gcc $CAIMAN_GCC_FLAGS -o caiman-broker-any broker-any.c -lm"
    echo "rust build flags (kafka-subset, tuned-rust, loadgen2): RUSTFLAGS='$LISTEN_STATIC' --target x86_64-unknown-linux-gnu --release"
} > "$COMMON"

# 6. Images from staged contexts. Dockerfiles stay in bench/docker/: each staged copy adds one COPY line
#    after its FROM, so /provenance is inside the image.
stage() { # $1 = Dockerfile template, $2 = context dir, $3 = image tag, $4 = binary file name in the context
    mkdir -p "$2"
    sed '/^FROM /a COPY provenance.txt /provenance' "$1" > "$2/Dockerfile"
    [ "$(grep -c '^COPY provenance.txt /provenance$' "$2/Dockerfile")" = 1 ] \
        || { echo "build_wslc3.sh: could not add the /provenance COPY to $1" >&2; exit 1; }
    { echo "image: $3:local"; echo "image binary: $4 sha256 $(sha "$2/$4")"; cat "$COMMON"; } > "$2/provenance.txt"
}
mkdir -p "$CTX/caiman" "$CTX/rust" "$CTX/tuned" "$CTX/loadgen2"
cp "$BIN/caiman-broker-any" "$HERE/caiman-broker.sh" "$CTX/caiman/"
cp "$BIN/kafka-subset-any" "$CTX/rust/kafka-subset-static"
cp "$BIN/tuned-kafka-subset-any" "$CTX/tuned/tuned-kafka-subset-static"
cp "$BIN/loadgen2-static" "$CTX/loadgen2/loadgen2-static"
# The Caiman Dockerfile copies caiman-broker-bin by name.
mv "$CTX/caiman/caiman-broker-any" "$CTX/caiman/caiman-broker-bin"
stage "$HERE/Dockerfile.caiman" "$CTX/caiman" "$IMG_CAIMAN" caiman-broker-bin
stage "$HERE/Dockerfile.rust" "$CTX/rust" "$IMG_RUST" kafka-subset-static
stage "$HERE/Dockerfile.tuned" "$CTX/tuned" "$IMG_TUNED" tuned-kafka-subset-static
stage "$HERE/Dockerfile.loadgen2" "$CTX/loadgen2" "$IMG_LG" loadgen2-static
docker build -q -f "$CTX/caiman/Dockerfile" -t "$IMG_CAIMAN:local" "$CTX/caiman"
docker build -q -f "$CTX/rust/Dockerfile" -t "$IMG_RUST:local" "$CTX/rust"
docker build -q -f "$CTX/tuned/Dockerfile" -t "$IMG_TUNED:local" "$CTX/tuned"
docker build -q -f "$CTX/loadgen2/Dockerfile" -t "$IMG_LG:local" "$CTX/loadgen2"

# 7. Tarballs for wslc (docker save), checksums, PROVENANCE.txt.
for img in "$IMG_CAIMAN" "$IMG_RUST" "$IMG_TUNED" "$IMG_LG"; do
    docker save -o "$TAR/$img.tar" "$img:local"
done
(cd "$TAR" && sha256sum ./*.tar > SHA256SUMS)
{
    cat "$COMMON"
    echo "images (image id from docker; tar from docker save, path relative to scratch/wslc3/):"
    for img in "$IMG_CAIMAN" "$IMG_RUST" "$IMG_TUNED" "$IMG_LG"; do
        echo "  $img:local image-id $(docker image inspect -f '{{.Id}}' "$img:local")"
        echo "    tar tar/$img.tar sha256 $(sha "$TAR/$img.tar") bytes $(stat -c %s "$TAR/$img.tar")"
    done
} > "$OUT/PROVENANCE.txt"
echo "images: $IMG_CAIMAN:local $IMG_RUST:local $IMG_TUNED:local $IMG_LG:local"
echo "tarballs and SHA256SUMS: $TAR"
echo "provenance: $OUT/PROVENANCE.txt"
