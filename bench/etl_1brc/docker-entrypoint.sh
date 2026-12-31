#!/usr/bin/env bash
set -uo pipefail

ENG="${CAIMAN_ETL_ENGINE:-cspark-worker}"
REP="${CAIMAN_REPLICA_ID:-0}"
RC=0

if [ -d /work ]; then
  export CAIMAN_STATS="${CAIMAN_STATS:-1}"
  export CAIMAN_STATS_JSON="${CAIMAN_STATS_JSON:-/work/stats_r${REP}.json}"
fi

case "$ENG" in
  rust_ref)
    /usr/local/bin/rust_ref "$@" || RC=$?
    ;;
  go_ref)
    /usr/local/bin/go_ref "$@" || RC=$?
    ;;
  *)
    /usr/local/bin/caiman_etl_1brc "$@" || RC=$?
    ;;
esac

if [ -d /work ]; then
  if [ -r /sys/fs/cgroup/memory.peak ]; then
    cat /sys/fs/cgroup/memory.peak > "/work/cg_peak_r${REP}.txt" 2>/dev/null || true
  elif [ -r /sys/fs/cgroup/memory/memory.max_usage_in_bytes ]; then
    cat /sys/fs/cgroup/memory/memory.max_usage_in_bytes > "/work/cg_peak_r${REP}.txt" 2>/dev/null || true
  fi
fi

exit "$RC"
