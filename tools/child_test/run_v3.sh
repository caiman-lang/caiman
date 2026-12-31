#!/usr/bin/env bash
# Lane 045: the round 3 series (bench/child_test/PROTOCOL.md section 10), 4 layers x 3 runs, sequential.
cd "$(dirname "$0")/../.."
for run in 1 2 3; do for L in L0 L1 L2 L3; do python3 tools/child_test/run.py --layer $L --run $run --jobs 4 --set programs_v3 --excerpts excerpts_v2; done; done
echo SERIES_DONE
