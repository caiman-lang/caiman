#!/usr/bin/env bash
# What `checksec` would print, from readelf, for the broker built with the default C flags (not the sanitizer build).
# Informational (always exits 0): the lane records the result; protections are never bypassed, only read.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
OUT="$REPO/scratch/l068/broker"
. "$REPO/tools/cflags.sh"
[ -f "$OUT/broker.c" ] || exit 0
cc $CAIMAN_CFLAGS -w -o "$OUT/broker-default" "$OUT/broker.c" -lm -lpthread || exit 0
f="$OUT/broker-default"
echo "file: $f   flags: $CAIMAN_CFLAGS (plus cc defaults on this host)"
echo "type:    $(readelf -h "$f" | awk '/Type:/{print $2,$3}')   (DYN = PIE)"
echo "relro:   $(readelf -lW "$f" | grep -q GNU_RELRO && echo yes || echo no); bind-now: $(readelf -dW "$f" | grep -qE 'BIND_NOW|FLAGS.*NOW' && echo full || echo partial/none)"
echo "nx:      $(readelf -lW "$f" | awk '/GNU_STACK/{print ($NF ~ /E/) ? "stack EXECUTABLE" : "stack not executable"}')"
echo "canary:  $(readelf -sW "$f" | grep -q __stack_chk_fail && echo yes || echo no)"
echo "fortify: $(readelf -sW "$f" | grep -q '_chk' && echo yes || echo no)"
echo "rpath:   $(readelf -dW "$f" | grep -E 'RPATH|RUNPATH' || echo none)"
exit 0
