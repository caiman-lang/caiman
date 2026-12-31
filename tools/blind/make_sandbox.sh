#!/usr/bin/env bash
# Builds one author sandbox: scratch/blind/<task>-<attempt>/ with ONLY the allowed files (lane 028 rubric).
# Usage: tools/blind/make_sandbox.sh T1 a      (prints the sandbox path)
set -eu
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
T="$1"; A="$2"
SB="$REPO/scratch/blind/$T-$A"
rm -rf "$SB"; mkdir -p "$SB/.bin" "$SB/task"
cp "$REPO/docs/spec/LANGUAGE_GUIDE.md" "$REPO/docs/spec/PACKAGES.md" "$SB/"
cp -r "$REPO/std" "$REPO/examples" "$SB/"
cp "$REPO/prototype/target/release/caiman-proto" "$SB/.bin/caiman-proto-real"
cp "$REPO/lanes/done/028-tasks/$T/statement.md" "$SB/task/"
cp -r "$REPO/lanes/done/028-tasks/$T/sample" "$SB/task/"
cat > "$SB/caiman-proto" <<'WRAP'
#!/usr/bin/env bash
# Wrapper for the Caiman prototype. Same command line as the guide's `caiman-proto`; --run-c builds inside this directory.
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REAL="$HERE/.bin/caiman-proto-real"
if [ "${1:-}" = "--run-c" ]; then
  shift; f="$1"; shift
  B="$HERE/.build/$$"; mkdir -p "$B"
  "$REAL" --emit-c "$f" -o "$B/prog.c" || exit $?
  cc -O2 -w -o "$B/prog" "$B/prog.c" -lm || exit $?
  "$B/prog" "$@"; rc=$?; rm -rf "$B"; exit $rc
fi
exec "$REAL" "$@"
WRAP
chmod +x "$SB/caiman-proto"
echo "$SB"
