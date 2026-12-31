#!/bin/sh
# For each probe: the first diagnostic line (or ok). Run from bench/algos/gaps.
P=../../../prototype/target/release/caiman-proto
for f in g*.cm; do
  out=$($P $f 2>&1 | grep -m1 -i "error\|E[0-9]\{4\}" ); [ -z "$out" ] && out="accepted"
  printf '%s | %s\n' "${f%.cm}" "$out"
done
