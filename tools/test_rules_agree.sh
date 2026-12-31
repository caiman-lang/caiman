#!/usr/bin/env bash
# Lane 039 check C3: the 30 converted rule cases give the same verdicts as the Rust rule tests they came from.
# Same program, two oracles: (1) both pass on the real build; (2) with lane 037's rule reverted in a scratch copy
# (scratch/revert037/, built by tools/test_revert_037.sh), the set of Rust tests that fail equals the set of converted
# files that fail. Needs the mapping prototype/tests/testing/rules/MAPPING.tsv. Exit 0 when the two sets are equal
# and not empty.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO" || exit 2
W=scratch/revert037
[ -x "$W/target/debug/caiman-proto" ] || { echo "run tools/test_revert_037.sh first (it builds the reverted copy)"; exit 2; }
NAMES=$(cut -f1 prototype/tests/testing/rules/MAPPING.tsv | grep '^\(mat\|is\)_' | sort)
echo "== real build: converted files"
prototype/target/debug/caiman-proto test prototype/tests/testing/rules prototype/tests/testing/compile/rules | tail -1 || exit 1
echo "== reverted rule: Rust tests (cargo test --bins in the scratch copy)"
( cd "$W/prototype" && CARGO_TARGET_DIR="$REPO/$W/target" cargo test --bins --color never mat_ 2>&1 ) > "$W/rust_mat.log"
grep -E '^test .* \.\.\. FAILED$' "$W/rust_mat.log" | sed -E 's/^test (.*) \.\.\. FAILED$/\1/; s/^[a-z_]+:://' | sort > "$W/rust_failed.txt"
echo "== reverted rule: converted files"
"$W/target/debug/caiman-proto" test prototype/tests/testing/rules prototype/tests/testing/compile/rules --json > "$W/cm.jsonl"
python3 - "$W" "$NAMES" <<'PY'
import json, sys, os
w, names = sys.argv[1], set(sys.argv[2].split())
cm = set()
for l in open(w + "/cm.jsonl"):
    d = json.loads(l)
    if d["verdict"] != "pass":
        cm.add(os.path.splitext(os.path.basename(d["file"]))[0])
rust = set(x.strip() for x in open(w + "/rust_failed.txt")) & names
print("rust tests failing on the reverted rule:", len(rust))
print("converted files failing on the reverted rule:", len(cm))
print("only in rust:", sorted(rust - cm))
print("only in converted:", sorted(cm - rust))
sys.exit(0 if rust == cm and rust else 1)
PY
