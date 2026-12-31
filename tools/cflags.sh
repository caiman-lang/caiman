# Sourced by shell scripts: sets CAIMAN_CFLAGS to the default C flags unless the caller already set it (lane 033).
# The default is defined once, in tools/default_cflags.txt.
CAIMAN_CFLAGS="${CAIMAN_CFLAGS:-$(tr -d '\n' < "$(dirname "${BASH_SOURCE[0]}")/default_cflags.txt")}"
export CAIMAN_CFLAGS
