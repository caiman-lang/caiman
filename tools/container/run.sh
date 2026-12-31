#!/usr/bin/env bash
# Runs one command in a fresh container of the pinned caiman-vm image. Run on the host (the Mac) with the VM started.
# usage: bash tools/container/run.sh <out-dir> <command> [args...]
#   example: CHEAP_LANE=802 bash tools/container/run.sh scratch/802/prepush bash tools/container/pre_push.sh
# The checkout and its git directory are mounted read-only at their own paths. The container clones the checkout's HEAD
# (committed files only) to /work/caiman on its own disk and runs the command there, so the host checkout gets no build
# output and no Linux scratch, and a native test run in the same checkout is not disturbed. When the command ends, the
# folder /out of the container (CAIMAN_VM_OUT inside) is copied to <out-dir> and the container is removed.
# The image is the one whose id is the line of tools/container/LOCAL_DIGEST; another image is never started.
# --security-opt seccomp=unconfined: ThreadSanitizer restarts itself without address randomisation, and the default
# filter of the container runtime refuses that call (the two TSan runs of runtime/tests/run.sh fail without it).
# CHEAP_LANE and GATE_STEP_TIMEOUT are passed into the container when set. A persistent host build cache at
# $HOME/.cache/caiman/vm_cache/{target,ccache} is mounted at /cache/{target,ccache} (CARGO_TARGET_DIR=/cache/target,
# and CCACHE_DIR=/cache/ccache when ccache is installed); set CAIMAN_VM_NO_CACHE=1 to disable. On macOS, docker
# commands run under caffeinate -i so unattended runs do not stall on idle. Exit status: the command's (2 = could not start).
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
[ $# -ge 2 ] || { sed -n '2,4p' "${BASH_SOURCE[0]}" >&2; exit 2; }
OUT="$1"; shift
REPO="$(git -C "$HERE" rev-parse --show-toplevel)" || exit 2
if [ "${CAIMAN_HOST_LEASE_HELD:-0}" != "1" ]; then
  exec python3 "$REPO/tools/host_lease.py" hold --resource vm --worktree "$REPO" -- bash "$HERE/run.sh" "$OUT" "$@"
fi
GITDIR="$(git -C "$REPO" rev-parse --path-format=absolute --git-common-dir)" || exit 2
SHA="$(git -C "$REPO" rev-parse HEAD)" || exit 2
DIGEST="$(head -1 "$HERE/LOCAL_DIGEST" 2>/dev/null || true)"
case "$DIGEST" in
  sha256:*) [ ${#DIGEST} -eq 71 ] || { echo "run.sh: tools/container/LOCAL_DIGEST is not a sha256 image id" >&2; exit 2; } ;;
  *) echo "run.sh: tools/container/LOCAL_DIGEST holds no image id (build and pin: bash tools/container/build.sh --pin)" >&2; exit 2 ;;
esac
docker image inspect "$DIGEST" >/dev/null 2>&1 || { echo "run.sh: the pinned image $DIGEST is not in this VM (bash tools/container/build.sh shows the id of a new build)" >&2; exit 2; }
mkdir -p "$OUT" || exit 2
NAME="caiman-vm-$$"
MOUNTS=(-v "$REPO":"$REPO":ro -v "$GITDIR":"$GITDIR":ro)
ENVS=(-e CAIMAN_VM_OUT=/out)
if [ "${CAIMAN_VM_NO_CACHE:-0}" != "1" ]; then
  CACHE_VOL="${CAIMAN_VM_CACHE_VOLUME:-caiman-vm-cache}"
  MOUNTS+=(-v "$CACHE_VOL":/cache)
  ENVS+=(-e CARGO_TARGET_DIR=/cache/target)
fi
for v in CHEAP_LANE GATE_STEP_TIMEOUT; do [ -n "${!v:-}" ] && ENVS+=(-e "$v=${!v}"); done
run_host() {
  if [ "$(uname -s)" = Darwin ] && command -v caffeinate >/dev/null 2>&1; then
    caffeinate -i "$@"
  else
    "$@"
  fi
}
run_host docker run -d --init --name "$NAME" --security-opt seccomp=unconfined \
  "${MOUNTS[@]}" "$DIGEST" sleep infinity >/dev/null || exit 2
trap 'docker rm -f "$NAME" >/dev/null 2>&1' EXIT
if [ "${CAIMAN_VM_NO_CACHE:-0}" != "1" ]; then
  docker exec -u 0 "$NAME" sh -c 'mkdir -p /cache/target /cache/ccache && chmod 1777 /cache /cache/target /cache/ccache' >/dev/null 2>&1 || true
  if docker exec "$NAME" sh -c 'command -v ccache >/dev/null 2>&1'; then
    ENVS+=(-e CCACHE_DIR=/cache/ccache)
  fi
fi
run_host docker exec "$NAME" bash -c 'set -e; git clone -q --shared "$1" /work/caiman; cd /work/caiman; git checkout -q --detach "$2"' _ "$REPO" "$SHA" \
  || { echo "run.sh: the clone inside the container failed" >&2; exit 2; }
echo "run.sh: image $DIGEST, commit $SHA, container $NAME"
run_host docker exec -w /work/caiman "${ENVS[@]}" "$NAME" "$@"
RC=$?
docker cp "$NAME":/out/. "$OUT"/ >/dev/null 2>&1 || echo "run.sh: nothing was copied from /out" >&2
exit $RC
