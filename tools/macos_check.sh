#!/usr/bin/env bash
# The macOS regression check (DECISIONS 118.67, docs/SETUP.md section 5): tools/macos_check.py does the work; this wrapper sets the
# machine paths from mise when it is installed and keeps the Mac awake for the run. Ends with MACOS: PASS or MACOS: FAIL.
#   bash tools/macos_check.sh [--corpus] [--record] [--only step,step] [--jobs N]
set -u
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 2
if [ "${CAIMAN_HOST_LEASE_HELD:-0}" != "1" ]; then
  exec python3 tools/host_lease.py hold --resource macos_check --worktree "$PWD" -- bash "$PWD/tools/macos_check.sh" "$@"
fi
prepend_var() {
  local var="$1" d="$2"
  [ -n "$d" ] && [ -d "$d" ] || return 0
  local cur="" rest="" part old_opts="$-"
  eval "cur=\"\${$var:-}\""
  set -f
  local IFS=":"
  for part in $cur; do
    [ -n "$part" ] && [ "$part" != "$d" ] && rest="${rest:+$rest:}$part"
  done
  case "$old_opts" in *f*) ;; *) set +f ;; esac
  eval "export $var=\"\$d\${rest:+:\$rest}\""
}
for d in "${HOME:-}/.local/bin" "${HOME:-}/.cargo/bin" /opt/homebrew/opt/rustup/bin /opt/homebrew/bin /opt/homebrew/opt/sqlite/bin /opt/homebrew/opt/openssl@3/bin; do
  prepend_var PATH "$d"
done
if command -v mise >/dev/null 2>&1; then
  eval "$(mise env 2>/dev/null)"
  common_git="$(git rev-parse --git-common-dir 2>/dev/null || true)"
  if [ -n "$common_git" ] && [ -d "$common_git/.." ]; then
    main_root="$(cd "$common_git/.." && pwd)"
    if [ "$main_root" != "$PWD" ] && [ -f "$main_root/mise.local.toml" ]; then
      eval "$(mise env -C "$main_root" 2>/dev/null)"
    fi
  fi
fi
sqlite_pinned="${HOME:-}/.local/opt/sqlite/3.53.4"
if [ -d "$sqlite_pinned" ]; then
  case ":${CPATH:-}:" in
    *":$sqlite_pinned/include:"*)
      case ":${LIBRARY_PATH:-}:" in
        *":$sqlite_pinned/lib:"*) need_sqlite_fallback=0 ;;
        *) need_sqlite_fallback=1 ;;
      esac
      ;;
    *) need_sqlite_fallback=1 ;;
  esac
  if [ "$need_sqlite_fallback" = "1" ]; then
    prepend_var PATH "$sqlite_pinned/bin"
    for d in /opt/homebrew/opt/zlib/include /opt/homebrew/opt/openssl@3/include "$sqlite_pinned/include"; do
      prepend_var CPATH "$d"
    done
    for d in /opt/homebrew/opt/zlib/lib /opt/homebrew/opt/openssl@3/lib "$sqlite_pinned/lib"; do
      prepend_var LIBRARY_PATH "$d"
    done
    for d in /opt/homebrew/opt/zlib/lib/pkgconfig /opt/homebrew/opt/openssl@3/lib/pkgconfig "$sqlite_pinned/lib/pkgconfig"; do
      prepend_var PKG_CONFIG_PATH "$d"
    done
  fi
fi
for d in /opt/homebrew/opt/openssl@3/bin "$PWD/tools/macos/bin"; do
  prepend_var PATH "$d"
done
ulimit -Sn 20000 2>/dev/null || true   # launchd's default soft limit is 256; the reactor tests want 20000
if command -v caffeinate >/dev/null 2>&1; then exec caffeinate -i python3 tools/macos_check.py "$@"; fi
exec python3 tools/macos_check.py "$@"
