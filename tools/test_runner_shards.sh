#!/usr/bin/env bash
# Lane 462 check C5 (B-1310): a failing unit fails exactly its own shard step. Seeded: a directory of passing unit files from
# prototype/tests/testing plus ONE file from prototype/tests/testing/demo that fails on purpose (each_errors.cm: 1 passed,
# 1 error, so the runner exits 1 alone); the shard of the failing unit is found with `--list --shard`, then all N shards run
# through `matrix_gen.py --run-units` (the command of the gate steps) on that directory (`--paths`). Exit 0 when exactly that
# shard exits 1 and the other N-1 exit 0. Uses the real debug runner; ends in well under 120 s.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO" || exit 2
P="${CAIMAN_PROTO:-prototype/target/debug/caiman-proto}"
[ -x "$P" ] || { echo "FAIL no runner binary at $P"; exit 2; }
N=$(python3 tools/matrix_gen.py --runner-shards) || exit 2
mkdir -p scratch
W=$(mktemp -d scratch/runner_shards_seeded.XXXXXX) || exit 2   # inside the repo: relative unit keys, as in the gate
trap 'rm -rf "$W"' EXIT
T=prototype/tests/testing
for f in diff_seed guide_tests isolation shapes_037; do cp "$T/$f.cm" "$W/"; done
cp "$T/demo/each_errors.cm" "$W/"
fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

# the failing file alone makes the runner exit 1, and the whole directory as one run (the old single step) fails as a whole
"$P" test "$W/each_errors.cm" >"$W/alone.log" 2>&1; rc=$?
[ "$rc" -eq 1 ] && ok "the failing file alone: runner exit 1" || bad "the failing file alone: runner exit $rc (wanted 1)"
"$P" test "$W"/*.cm >"$W/whole.log" 2>&1; rc=$?
[ "$rc" -eq 1 ] && ok "all files in one unsharded run: runner exit 1 (the single-step behaviour this replaces)" || bad "unsharded run: exit $rc (wanted 1)"

key=$(sed -n 's/.*replay: caiman test \(.*\)$/\1/p' "$W/alone.log" | head -1)
[ -n "$key" ] || { bad "no failing unit key in the output of the failing file"; exit 1; }
want=0
for k in $(seq 1 "$N"); do
  "$P" test "$W"/*.cm --shard "$k/$N" --list | awk -v key="$key" '$2 == key { f = 1 } END { exit !f }' && { want=$k; break; }
done
[ "$want" -gt 0 ] && echo "seeded unit $key is in shard $want of $N" || { bad "the seeded unit $key is in no shard"; exit 1; }

others=0
for k in $(seq 1 "$N"); do
  python3 tools/matrix_gen.py --run-units "$k/$N" --bin "$P" --paths "$W/*.cm" >"$W/shard$k.log" 2>&1; rc=$?
  if [ "$k" -eq "$want" ]; then
    [ "$rc" -eq 1 ] && ok "shard $k exit 1" || bad "shard $k exit $rc (wanted 1)"
  else
    [ "$rc" -eq 0 ] && others=$((others + 1)) || bad "shard $k exit $rc (wanted 0)"
  fi
done
[ "$others" -eq $((N - 1)) ] && ok "$others other shards exit 0" || bad "only $others of $((N - 1)) other shards exit 0"
exit $fail
