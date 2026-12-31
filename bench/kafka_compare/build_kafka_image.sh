#!/usr/bin/env bash
# Builds kafka-fenced-4.3.1:local from the SHA-512-verified Kafka tarball and writes scratch/kafka_compare/tar/.
# The tarball must already be in scratch/kafka_dl/ with its .sha512 (downloaded from archive.apache.org/dist/kafka/4.3.1/).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
V=4.3.1; TGZ="$REPO/scratch/kafka_dl/kafka_2.13-$V.tgz"
OUT="$REPO/scratch/kafka_compare"; CTX="$OUT/ctx"; TAR="$OUT/tar"
python3 -I - "$TGZ" <<'PY'
import re, sys, hashlib
t = open(sys.argv[1] + ".sha512").read()
want = re.sub(r"[^0-9a-fA-F]", "", t.split(":", 1)[1]).lower()
h = hashlib.sha512()
with open(sys.argv[1], "rb") as f:
    for b in iter(lambda: f.read(1 << 20), b""):
        h.update(b)
if h.hexdigest() != want:
    sys.exit("SHA-512 MISMATCH: lane 014 stops")
print("SHA-512 verified:", want)
PY
rm -rf "$CTX" "$TAR"; mkdir -p "$CTX/kafka" "$TAR"
tar -xzf "$TGZ" -C "$CTX" && cp -r "$CTX/kafka_2.13-$V/libs" "$CTX/kafka/libs" && mkdir "$CTX/kafka/config" \
    && cp "$CTX/kafka_2.13-$V/config/log4j2.yaml" "$CTX/kafka/config/" && rm -rf "$CTX/kafka_2.13-$V"
cp "$HERE/kafka-broker.sh" "$HERE/Dockerfile.kafka" "$CTX/"
docker build -q -f "$CTX/Dockerfile.kafka" -t "kafka-fenced-$V:local" "$CTX"
docker save -o "$TAR/kafka-fenced-$V.tar" "kafka-fenced-$V:local"
(cd "$TAR" && sha256sum ./*.tar > SHA256SUMS)
{
  echo "build time (UTC): $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "kafka tarball: kafka_2.13-$V.tgz sha512 $(sha512sum "$TGZ" | cut -d' ' -f1) (matches the published .sha512)"
  echo "base image: eclipse-temurin:21-jre-alpine $(docker image inspect eclipse-temurin:21-jre-alpine --format '{{index .RepoDigests 0}}')"
  echo "image: kafka-fenced-$V:local $(docker image inspect kafka-fenced-$V:local --format '{{.Id}}')"
  echo "tar sha256: $(cut -d' ' -f1 "$TAR/SHA256SUMS")"
  echo "kafka-broker.sh sha256: $(sha256sum "$HERE/kafka-broker.sh" | cut -d' ' -f1)"
} | tee "$OUT/KAFKA_IMAGE_PROVENANCE.txt"
