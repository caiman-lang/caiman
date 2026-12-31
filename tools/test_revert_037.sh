#!/usr/bin/env bash
# Lane 039 check C2: the acceptance shapes pass on the real checker and FAIL when lane 037's rule is reverted.
# The revert is made in a scratch copy (scratch/revert037/, git-ignored): a bare uppercase pattern name is a catch-all
# binding again, as before lane 037. Usage: tools/test_revert_037.sh   (exit 0 when the shapes pass here and fail there)
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO" || exit 2
W=scratch/revert037
rm -rf "$W"; mkdir -p "$W/prototype"
cp -r prototype/src prototype/Cargo.toml prototype/Cargo.lock prototype/build.rs "$W/prototype/"
cp -r runtime "$W/runtime"
cp -r prototype/examples "$W/prototype/examples"   # include_str! paths of the unit tests
python3 - "$W/prototype/src/parser.rs" <<'PY' || exit 2
import sys
p = sys.argv[1]
s = open(p).read()
old = "if name.chars().next().map_or(false, |c| c.is_uppercase()) {\n            let binds = self.pat_binds()?;\n            return Ok(Pat::Variant { ty: String::new(), name, binds });"
assert old in s, "parser.rs no longer has the unqualified-variant pattern branch; update this script"
s = s.replace(old, "if false {\n            let binds = self.pat_binds()?;\n            return Ok(Pat::Variant { ty: String::new(), name, binds });")
open(p, 'w').write(s)
PY
( cd "$W/prototype" && CARGO_TARGET_DIR="$REPO/$W/target" cargo build --color never 2>&1 | tail -2 ) || exit 2
SHAPES="prototype/tests/testing/shapes_037.cm prototype/tests/testing/compile/shape_bare_uppercase.cm prototype/tests/testing/compile/shape_not_exhaustive.cm"
# The reverted world also holds the program the rule would have rejected: `area` without its `Line` arm, as in
# docs/design/TESTING_DESIGN.md section 5 (a bare `Dot` swallows `Line`). The shapes are the same files.
mkdir -p "$W/shapes"
mkdir -p "$W/shapes/compile"
cp prototype/tests/testing/compile/shape_*.cm "$W/shapes/compile/"
python3 - "$W/shapes" <<'PY' || exit 2
import sys
d = sys.argv[1]
s = open("prototype/tests/testing/shapes_037.cm").read()
good = "fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Line => 1, Dot => 7 } }"
assert good in s
open(d + "/shapes_037.cm", "w").write(s.replace(good, "fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Dot => 7 } }"))
PY
echo "== real checker"; ( cd "$REPO" && prototype/target/debug/caiman-proto test $SHAPES ) ; real=$?
echo "== reverted rule, buggy area (scratch copy)"; ( cd "$REPO" && "$W/target/debug/caiman-proto" test "$W/shapes" ) ; rev=$?
# Shape 6 by hand (the mutation operator is lane 043): "unqualify a variant pattern" applied to area_ref gives the
# buggy reference on the reverted checker; the shape 4 loop must kill the mutant.
mkdir -p "$W/mutant"
python3 - "$W/mutant" <<'PY' || exit 2
import sys
s = open("prototype/tests/testing/shapes_037.cm").read()
qual = "Shape::Circle(r) => r, Shape::Line => 1, Shape::Dot => 7 } }"
area = "fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Line => 1, Dot => 7 } }"
ref = "fn area_ref(s: Shape): Int { match s { " + qual
assert area in s and ref in s
# `area` is written fully qualified so that only the mutated reference differs: the operator drops the Line arm
s = s.replace(area, "fn area(s: Shape): Int { match s { " + qual)
s = s.replace(ref, "fn area_ref(s: Shape): Int { match s { Shape::Circle(r) => r, Dot => 7 } }")
open(sys.argv[1] + "/mutant.cm", "w").write(s)
PY
echo "== shape 6: mutant of area_ref (unqualified), reverted checker"; "$W/target/debug/caiman-proto" test "$W/mutant/mutant.cm" --engine interp | grep -E "FAIL|test result"; mut=${PIPESTATUS[0]}
echo "real=$real reverted=$rev mutant=$mut"
[ "$real" = 0 ] && [ "$rev" != 0 ] && [ "$mut" != 0 ]
