#!/usr/bin/env bash
# Lane 046: the baseline series, 4 layers x 3 runs, sequential. Log: scratch/child_test_run.log
cd "$(dirname "$0")/../.."
for run in 1 2 3; do for L in L0 L1 L2 L3; do python3 tools/child_test/run.py --layer $L --run $run --jobs 4; done; done
echo SERIES_DONE
