#!/usr/bin/env bash
# One command for the four attack surfaces of lane 068 (docs/reviews/SECURITY_AUDIT_068.md has scope and budgets).
#   bash tools/security/run_all.sh            full budgets (about 60 minutes on a quiet machine)
#   QUICK=1 bash tools/security/run_all.sh    a minute-sized pass of every harness (used to show the command works)
# Output: scratch/l068/ (git-ignored). Exit status is nonzero if any harness reports a finding. Local targets only.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/../.." && pwd -P)"
OUT="$REPO/scratch/l068"
mkdir -p "$OUT/broker"
cd "$REPO" || exit 2
if [ "${QUICK:-0}" = 1 ]; then FRONT=1500; BCASES=300; BSLOW=30; SEEDS="30000..30019"; else FRONT=60000; BCASES=6000; BSLOW=300; SEEDS="30000..30399"; fi
fail=0
step() { local label="$1"; shift; echo "=== $label"; if "$@"; then echo "--- $label: clean"; else echo "--- $label: FINDINGS (exit $?)"; fail=1; fi; }

cargo build --release --quiet --manifest-path prototype/Cargo.toml || exit 2
BIN=prototype/target/release/caiman-proto

# surface 1: hostile source into the compiler and interpreter
step "surface 1: compiler and interpreter" python3 tools/security/fuzz_front.py --count "$FRONT" --jobs 4 --budget 1800 --seed 21 --out "$OUT/front"

step "surface 1b: manifests, lint files, include lines" python3 tools/security/fuzz_pkg.py --count "$((FRONT / 40))" --seed 21

# surface 2: generated C under sanitizers (the diff_c corpus is the gate's `differential_corpus`; here the generated programs)
if [ "${QUICK:-0}" = 1 ]; then echo "=== surface 2a: diff_c corpus skipped in QUICK mode (it takes about 27 minutes under load)"
else step "surface 2a: diff_c corpus, ASan+UBSan" bash -c 'cd prototype && cargo test --test diff_c --color never'; fi
step "surface 2b: generated programs, ASan+UBSan" python3 tools/fuzz/run.py --seeds "$SEEDS" --jobs 3 --c-every 1 --json "$OUT/gen_run.json"

# surface 3: runtime probes and the review reproducers
if [ "${QUICK:-0}" = 1 ]; then DIRS=""; else DIRS="prototype/tests/repros_065 prototype/tests/repros_035 prototype/tests/arena_r10_repros prototype/tests/t3_review_repros"; fi
# b1b_double_field_bytes and b1c_double_field_node were B-684, fixed by lane 293 (E0110 and E0102): the front end rejects them, so they are notes now
step "surface 3: runtime probes and reproducers" python3 tools/security/probe_runtime.py --dirs $DIRS

# surface 4: the broker frame decoder against a sanitizer build
step "surface 4: broker build (ASan+UBSan)" bash -c "$BIN --emit-c broker/broker.cm -o $OUT/broker/broker.c && cc -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer -w -o $OUT/broker/broker-asan $OUT/broker/broker.c -lm -lpthread"
step "surface 4: broker frames" python3 tools/security/fuzz_broker.py --cases "$BCASES" --slow "$BSLOW" --seed 31 --out "$OUT/broker_run"

# emitted binary hardening (checksec is not installed: readelf)
step "hardening of an emitted binary" bash "$HERE/hardening.sh" "$OUT/broker/broker-asan"
exit $fail
