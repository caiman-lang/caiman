#!/usr/bin/env bash
# Builds the caiman-vm image from tools/container/Containerfile and prints its id. Run on the host (the Mac) with the VM started.
# usage: bash tools/container/build.sh [--pin] [options for docker buildx build, for example --no-cache]
#   --pin   also writes the id to tools/container/LOCAL_DIGEST, the one image tools/container/run.sh starts; commit that file.
# The base image is named by digest and every Debian package comes from one snapshot date (see the Containerfile), so a rebuild
# installs the same versions; the id of a rebuilt image still differs (file times), so a rebuild is pinned on purpose.
set -eu
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
PIN=0
if [ "${1:-}" = "--pin" ]; then PIN=1; shift; fi
docker buildx build --load --progress plain -t caiman-vm:local -f "$HERE/Containerfile" "$@" "$HERE"
DIGEST="$(docker image inspect caiman-vm:local --format '{{.Id}}')"
case "$DIGEST" in sha256:*) [ ${#DIGEST} -eq 71 ] ;; *) false ;; esac || { echo "build.sh: unexpected image id '$DIGEST'" >&2; exit 1; }
echo "image: caiman-vm:local $DIGEST"
if [ "$PIN" = 1 ]; then printf '%s\n' "$DIGEST" >"$HERE/LOCAL_DIGEST"; echo "pinned: tools/container/LOCAL_DIGEST"; fi
