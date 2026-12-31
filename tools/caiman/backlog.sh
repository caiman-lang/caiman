#!/usr/bin/env bash
# Runs tools/caiman/backlog.cm (the BACKLOG.md tool written in Caiman) on this checkout.
# Usage: tools/caiman/backlog.sh list|next|set|check ...   (the arguments of tools/backlog.py)
# It builds the program once (C via cc, flags from tools/default_cflags.txt), writes the list of files that exist (the
# program cannot test a path it read from the table, finding G1), and runs it with --root set to the checkout.
set -eu
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd "$HERE/../.." && pwd -P)"
BIN="$ROOT/scratch/run_c/backlog"
PROTO="${CAIMAN_PROTO:-$ROOT/prototype/target/release/caiman-proto}"
if [ ! -x "$BIN" ] || [ "$HERE/backlog.cm" -nt "$BIN" ]; then
    # no command: exits 2 after building; --run-c removes its files unless told to keep them (B-734)
    CAIMAN_SCRATCH="$ROOT/scratch/run_c" CAIMAN_KEEP_C=1 "$PROTO" --run-c "$HERE/backlog.cm" >/dev/null 2>&1 || true
fi
LIST="$(mktemp)"
trap 'rm -f "$LIST"' EXIT
(cd "$ROOT" && find . -type f \( -name '*.md' -o -name '*.txt' -o -name '*.json' -o -name '*.py' -o -name '*.sh' -o -name '*.rs' \
    -o -name '*.c' -o -name '*.h' -o -name '*.cm' -o -name '*.tsv' -o -name '*.toml' \) \
    -not -path './.git/*' -not -path './prototype/target/*' -not -path './scratch/*' | sed 's|^\./||') > "$LIST"
exec "$BIN" --root "$ROOT" --files "$LIST" "$@"
