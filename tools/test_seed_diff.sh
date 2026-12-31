#!/usr/bin/env bash
# Lane 039 check C4: the differential mode flags a seeded interpreter-versus-C disagreement, and the sanitizer mode runs.
# The fault is seeded in a scratch copy (scratch/seeddiff/, git-ignored): the C backend's `*` returns one too many.
# Exit 0 when: the real build passes the file in both engines, the seeded build reports "the engines disagree" on the
# multiplication units only, and `--sanitize` runs the real build clean.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO" || exit 2
W=scratch/seeddiff
rm -rf "$W"; mkdir -p "$W/prototype"
cp -r prototype/src prototype/Cargo.toml prototype/Cargo.lock prototype/build.rs "$W/prototype/"
cp -r runtime "$W/runtime"
cp -r prototype/examples "$W/prototype/examples"
python3 - "$W/prototype/src/cgen.rs" <<'PY' || exit 2
import sys
p = sys.argv[1]
s = open(p).read()
old = '"{{ {ct} r_; {chk} {t} = r_; }}",\n                        chk = ovf_stmt(&format!("__builtin_mul_overflow({a}, {b}, &r_)")),'
assert old in s, "cgen.rs no longer has the Mul emission this script patches"
s = s.replace(old, old.replace("{t} = r_;", "{t} = r_ + 1;"))
open(p, 'w').write(s)
PY
( cd "$W/prototype" && CARGO_TARGET_DIR="$REPO/$W/target" cargo build --color never 2>&1 | tail -2 ) || exit 2
F=prototype/tests/testing/diff_seed.cm
echo "== real build, both engines"; prototype/target/debug/caiman-proto test $F; a=$?
echo "== real build, --sanitize (ASan+UBSan)"; prototype/target/debug/caiman-proto test $F --sanitize --engine c; s=$?
echo "== seeded fault"; "$W/target/debug/caiman-proto" test $F > "$W/out.txt" 2>&1; b=$?; cat "$W/out.txt"
echo "real=$a sanitize=$s seeded=$b"
[ "$a" = 0 ] && [ "$s" = 0 ] && [ "$b" != 0 ] && grep -q "the engines disagree" "$W/out.txt" && ! grep -q "addition" "$W/out.txt"
