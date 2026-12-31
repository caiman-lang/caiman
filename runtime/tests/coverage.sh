#!/usr/bin/env bash
# Function coverage of the runtime by each C unit test (gcc --coverage, gcov -f). Writes scratch/runtime_cov/map.json:
# {function: {test: percent of lines executed}} for every function of the runtime headers (the C unit tests, and the
# differential corpus as `diff_corpus`), and prints the functions that no test executes. The map is for people to read; nothing reads it automatically (`tests=` is derived by tools/core_map.py from the test reach, lane 040, docs/spec/CORE_MAP_SPEC.md).
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
OUT="$HERE/../../scratch/runtime_cov"
rm -rf "$OUT"; mkdir -p "$OUT"
ulimit -n 20000 2>/dev/null || true
for src in "$HERE"/test_*.c; do
  t="$(basename "$src" .c)"; t="${t#test_}"
  for variant in a b; do
    d="$OUT/$t.$variant"; mkdir -p "$d"
    flags="--coverage -O0 -g"; env="CAIMAN_EPOLL=1"
    if [ "$variant" = b ]; then
      case "$t" in
        reactor) env="CAIMAN_EPOLL=0" ;;
        sendfile) flags="$flags -DRT_SF_FORCE_FALLBACK" ;;
        *) rmdir "$d"; continue ;;
      esac
    fi
    gcc -std=gnu11 -pthread $flags -o "$d/t" "$src" 2>"$d/build.err" || { echo "build failed: $t" >&2; continue; }
    ( cd "$d" && env $env timeout 300 ./t >out.txt 2>&1; gcov -f "t-test_$t.gcda" >gcov.txt 2>&1 )
  done
done
# The differential corpus (prototype/tests/programs/*.cm), emitted by the built compiler and run with coverage: the
# functions the corpus executes get the test id `diff_corpus`. Skipped when the compiler is not built.
BIN="$HERE/../../prototype/target/debug/caiman-proto"
if [ -x "$BIN" ]; then
  mkdir -p "$OUT/corpus"
  for cm in "$HERE"/../../prototype/tests/programs/*.cm; do echo "$cm"; done | xargs -P 6 -I{} bash -c '
    cm="{}"; b=$(basename "$cm" .cm); d="'"$OUT"'/corpus/$b"; mkdir -p "$d"; cd "$d" || exit 0
    "'"$BIN"'" --emit-c "$cm" -o prog.c >/dev/null 2>&1 || exit 0
    gcc -std=gnu11 --coverage -O0 -w -o prog prog.c 2>build.err || exit 0
    timeout 20 ./prog >/dev/null 2>&1 </dev/null
    gcov -f "prog-prog.gcda" > gcov.txt 2>&1 || gcov -f *.gcda > gcov.txt 2>&1'
fi
python3 -I - "$OUT" "$HERE/.." <<'PY'
import json, os, re, sys
out, rt = sys.argv[1], sys.argv[2]
fns = set()
for f in sorted(os.listdir(rt)):
    if f.startswith("rt_") and f.endswith(".h"):
        for line in open(os.path.join(rt, f)):
            m = re.match(r"^static inline [^;{]*?\b(rt_\w+)\(.*\{\s*$", line)
            if m:
                fns.add(m.group(1))
cov = {}
for d in sorted(os.listdir(out)):
    p = os.path.join(out, d, "gcov.txt")
    if not os.path.isfile(p):
        continue
    test = "rt_" + d.split(".")[0]
    cur = None
    for line in open(p):
        m = re.match(r"Function '(\w+)'", line)
        if m:
            cur = m.group(1)
            continue
        m = re.match(r"Lines executed:([\d.]+)% of", line)
        if m and cur in fns:
            cov.setdefault(cur, {})
            cov[cur][test] = max(cov[cur].get(test, 0.0), float(m.group(1)))
            cur = None
corpus = os.path.join(out, "corpus")
if os.path.isdir(corpus):
    for d in sorted(os.listdir(corpus)):
        p = os.path.join(corpus, d, "gcov.txt")
        if not os.path.isfile(p):
            continue
        cur = None
        for line in open(p):
            m = re.match(r"Function '(\w+)'", line)
            if m:
                cur = m.group(1)
                continue
            m = re.match(r"Lines executed:([\d.]+)% of", line)
            if m and cur in fns:
                cov.setdefault(cur, {})
                cov[cur]["diff_corpus"] = max(cov[cur].get("diff_corpus", 0.0), float(m.group(1)))
                cur = None
json.dump(cov, open(os.path.join(out, "map.json"), "w"), indent=1, sort_keys=True)
none = sorted(f for f in fns if not any(v > 0 for v in cov.get(f, {}).values()))
print("functions: %d; executed by at least one test: %d; none: %d" % (len(fns), len(fns) - len(none), len(none)))
for f in none:
    print("  no test executes", f)
PY
