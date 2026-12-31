#!/usr/bin/env bash
# Lane 045 (extended B-505): the layer check gate step (SIMPLICITY_DOCTRINE section 7). Vocabulary of every layer 0 to 3
# diagnostic over the child-test programs and their one-token mutants, L0..L4 trigger coverage (including manifest-backed W1612),
# and the child-test scores against bench/child_test/baseline.tsv.
# Usage: tools/layer_check.sh [layer_check.py options]. Exit 0 only when nothing offends. LAYER_CHECK_BIN overrides the compiler.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
exec python3 "$HERE/layer_check.py" "$@"
