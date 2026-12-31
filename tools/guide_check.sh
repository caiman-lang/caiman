#!/usr/bin/env bash
# Runs every examples/guide/NN_name.cm (and examples/guide/pkg_demo) with the interpreter and with --run-c, and
# compares the program output (stdout as the program wrote it) with NN_name.expected.
# An optional NN_name.args holds the program arguments on one line; an argument that names a file of the repository
# is passed as an absolute path. Both engines run with scratch/ (git-ignored) as the working directory, so files a
# program writes land there. Usage: tools/guide_check.sh        Exit status 0 only when every example passes.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="$(cd "$HERE/.." && pwd -P)"
BIN="${CAIMAN_PROTO:-${CAIMAN_BIN:-$REPO/prototype/target/release/caiman-proto}}"
export CAIMAN_STD_ROOT="${CAIMAN_STD_ROOT:-$REPO/std}"
[ -x "$BIN" ] || (cd "$REPO/prototype" && cargo build --release >/dev/null 2>&1) || { echo "FAIL build"; exit 1; }
WORK="$REPO/scratch/guide_check"
rm -rf "$WORK"; mkdir -p "$WORK"
fail=0; count=0

check() { # name, program path (repo-relative), expected file, args file ("" for none)
  local name="$1" prog="$2" exp="$3" argsf="$4" args=() a
  if [ -n "$argsf" ] && [ -f "$argsf" ]; then
    for a in $(head -n1 "$argsf"); do
      if [ -e "$REPO/$a" ]; then args+=("$REPO/$a"); else args+=("$a"); fi
    done
  fi
  count=$((count+1))
  local dir="$WORK/$name"; mkdir -p "$dir"
  local ok=1 why=""
  # A sibling NN_name.conly marks a program that reads a real file: the interpreter has a simulated disk and cannot.
  local ic=0
  if [ -e "${exp%.expected}.conly" ]; then
    cp "$exp" "$dir/interp.txt"
  else
    (cd "$dir" && "$BIN" "$REPO/$prog" "${args[@]}" >"$dir/interp.out" 2>"$dir/interp.err"); ic=$?
    cp "$dir/interp.out" "$dir/interp.txt"
  fi
  (cd "$dir" && "$BIN" --run-c "$REPO/$prog" "${args[@]}" >"$dir/c.out" 2>"$dir/c.err"); local cc=$?
  cp "$dir/c.out" "$dir/c.txt"
  [ $ic -eq 0 ] || { ok=0; why="$why interpreter exit $ic;"; }
  [ $cc -eq 0 ] || { ok=0; why="$why C exit $cc;"; }
  cmp -s "$dir/interp.txt" "$exp" || { ok=0; why="$why interpreter output differs from expected;"; }
  cmp -s "$dir/c.txt" "$exp" || { ok=0; why="$why C output differs from expected;"; }
  if [ $ok -eq 1 ]; then echo "PASS $name"; else echo "FAIL $name:$why (see $dir)"; fail=1; fi
}

for f in "$REPO"/examples/guide/*.cm; do
  [ -e "$f" ] || continue
  base="${f%.cm}"; name="$(basename "$base")"
  check "$name" "examples/guide/$name.cm" "$base.expected" "$base.args"
done
if [ -f "$REPO/examples/guide/pkg_demo/app/main.cm" ]; then
  check pkg_demo "examples/guide/pkg_demo/app/main.cm" "$REPO/examples/guide/pkg_demo/expected.txt" ""
fi
# The guide must quote every example file verbatim, and every quoted output block must match its .expected file.
python3 -I - "$REPO" <<'PY' || fail=1
import sys, glob, os, re
repo = sys.argv[1]
guide = open(os.path.join(repo, "docs/spec/LANGUAGE_GUIDE.md")).read()
files = sorted(glob.glob(repo + "/examples/guide/*.cm") + glob.glob(repo + "/examples/guide/pkg_demo/*/*.cm")
               + glob.glob(repo + "/examples/guide/pkg_demo/*/caiman.toml"))
bad = 0
for f in files:
    t = open(f).read()
    if not t.endswith("\n"): t += "\n"
    if "```\n" + t + "```" not in guide:
        print("FAIL guide does not quote", os.path.relpath(f, repo)); bad += 1

lines = guide.splitlines()
cur_exp = None
cur_name = None
checked = set()
i = 0
prev_nonempty = ""
while i < len(lines):
    ln = lines[i]
    m_ex = re.fullmatch(r"`(examples/guide/(?:([^/`]+)\.cm|pkg_demo/app/main\.cm))`\s*", ln)
    if m_ex:
        rel = m_ex.group(1)
        if rel == "examples/guide/pkg_demo/app/main.cm":
            cur_name, cur_exp = "pkg_demo", os.path.join(repo, "examples/guide/pkg_demo/expected.txt")
        else:
            cur_name = m_ex.group(2)
            cur_exp = os.path.join(repo, f"examples/guide/{cur_name}.expected")
        prev_nonempty = ln
        i += 1
        continue
    if ln.startswith("## "):
        cur_exp = None
        cur_name = None
    if ln.startswith("```") and cur_exp is not None:
        is_output = bool(re.search(r"(?:\boutput\b|\brun\b.*examples/guide/).*:\s*$", prev_nonempty, re.I))
        j = i + 1
        while j < len(lines) and not lines[j].startswith("```"):
            j += 1
        if is_output and j < len(lines):
            block = "\n".join(lines[i + 1:j]) + "\n"
            want = open(cur_exp).read()
            if not want.endswith("\n"):
                want += "\n"
            checked.add(cur_name)
            if block != want:
                print(f"FAIL guide quoted output for {cur_name} differs from {os.path.relpath(cur_exp, repo)}")
                bad += 1
        i = j + 1
        prev_nonempty = ""
        continue
    if ln.strip():
        prev_nonempty = ln
    i += 1

req = {"01_hello_args", "13_json_etl", "17_read_file", "19_float_text", "20_equations_choices", "21_idioms"}
missing = sorted(req - checked)
if missing:
    print("FAIL guide output blocks not matched:", ", ".join(missing))
    bad += 1
print(f"PASS guide quotes all examples ({len(checked)} output blocks verified)" if not bad else "guide out of sync")
sys.exit(1 if bad else 0)
PY
echo "$count examples"
exit $fail
