#!/usr/bin/env bash
# Lane 062 check C5: the unchecked profile cannot feed baselines (seeded). Exit 0 when:
#  - the default C and a default binary pass the guard; the --no-checks C, its binary and its stats line are refused;
#  - callgrind_run.py refuses the unchecked C before building anything when it would write a baseline (--out);
#  - the compiler warns at compile time and the default emit has no mark.
# Lane 395 (B-487, DECISIONS 103.8 debug-heap): the guard also refuses the debug-heap mark (a text that holds it, the --debug-heap
# C and its binary, and a baseline written from them); a dev (--alloc-profile) build and the release build are accepted.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$REPO" || exit 2
P="${CAIMAN_PROTO:-prototype/target/debug/caiman-proto}"
W=scratch/unchecked_guard
rm -rf "$W"; mkdir -p "$W"
F=bench/kernels/k3/kernel.cm
fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
"$P" --emit-c $F -o $W/ok.c || exit 2
"$P" --emit-c --no-checks $F -o $W/un.c 2> $W/warn.txt || exit 2
grep -q "UNCHECKED BUILD" $W/warn.txt && ok "compile-time warning" || bad "compile-time warning"
python3 tools/unchecked_guard.py $W/ok.c && ok "default C accepted" || bad "default C accepted"
python3 tools/unchecked_guard.py $W/un.c >/dev/null && bad "unchecked C refused" || ok "unchecked C refused"
gcc -O0 -o $W/un $W/un.c -lm && gcc -O0 -o $W/okb $W/ok.c -lm || exit 2
python3 tools/unchecked_guard.py $W/okb && ok "default binary accepted" || bad "default binary accepted"
python3 tools/unchecked_guard.py $W/un >/dev/null && bad "unchecked binary refused" || ok "unchecked binary refused"
CAIMAN_STATS=1 $W/un 2>&1 | grep -q "^stats: unchecked=ovf,bnd" && ok "stats line says unchecked" || bad "stats line says unchecked"
python3 bench/callgrind_run.py --c $W/un.c --cm $F --mode produce --n 10 --out $W/x.json 2> $W/cg.txt; r=$?
{ [ $r != 0 ] && grep -q "refused" $W/cg.txt && [ ! -e $W/x.json ]; } && ok "baseline writer refuses" || bad "baseline writer refuses"
# Lane 395: the debug-heap profile.
printf 'static const char m[] = "CAIMAN_DEBUG_HEAP_BUILD";\n' > $W/mark.txt
python3 tools/unchecked_guard.py $W/mark.txt >/dev/null && bad "debug-heap mark text refused" || ok "debug-heap mark text refused"
"$P" --emit-c --debug-heap $F -o $W/dh.c || exit 2
"$P" --emit-c --alloc-profile $F -o $W/dev.c || exit 2
python3 tools/unchecked_guard.py $W/dh.c >/dev/null && bad "debug-heap C refused" || ok "debug-heap C refused"
python3 tools/unchecked_guard.py $W/dev.c && ok "dev C accepted" || bad "dev C accepted"
gcc -O0 -o $W/dh $W/dh.c -lm || exit 2
python3 tools/unchecked_guard.py $W/dh >/dev/null && bad "debug-heap binary refused" || ok "debug-heap binary refused"
python3 tools/unchecked_guard.py $W/dh 2>&1 | grep -q "DEBUG-HEAP" && ok "guard names the profile" || bad "guard names the profile"
python3 bench/callgrind_run.py --c $W/dh.c --cm $F --mode produce --n 10 --out $W/y.json 2> $W/cg2.txt; r=$?
{ [ $r != 0 ] && grep -q "refused" $W/cg2.txt && [ ! -e $W/y.json ]; } && ok "baseline writer refuses debug-heap" || bad "baseline writer refuses debug-heap"
exit $fail
