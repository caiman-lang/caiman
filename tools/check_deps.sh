#!/usr/bin/env bash
# Environment dependency check for Caiman (macOS, Arch Linux, Debian/Ubuntu).
# Verifies pinned toolchains and native libraries against docs/SETUP.md section 2.
# Usage: bash tools/check_deps.sh [--strict]
#   Default: exits 0 if all required tools/libs are present (prints WARN for version drift/optional tools).
#   --strict: exits 1 on any WARN as well as MISSING.
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")/.." 2>/dev/null && pwd -P || pwd -P)"
STRICT=0
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    -h|--help) sed -n '2,6p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "check_deps.sh: unknown option $arg" >&2; exit 2 ;;
  esac
done

OS="$(uname -s)"
DISTRO="unknown"
if [ "$OS" = "Linux" ] && [ -r /etc/os-release ]; then
  # shellcheck disable=SC1091
  . /etc/os-release
  DISTRO="${ID:-linux}"
fi

MISSING=0
WARNS=0
HINTS=()

ok()   { printf 'OK      %-18s %s\n' "$1" "$2"; }
warn() { printf 'WARN    %-18s %s\n' "$1" "$2"; WARNS=$((WARNS + 1)); }
miss() { printf 'MISSING %-18s %s\n' "$1" "$2"; MISSING=$((MISSING + 1)); }
hint() { HINTS+=("$1"); }

echo "Caiman dependency check (host: $OS $(uname -m), distro: $DISTRO)"

# 1. Rust (pinned 1.95.0 in rust-toolchain.toml and mise.toml)
if command -v rustc >/dev/null 2>&1; then
  rv="$(rustc --version 2>/dev/null | awk '{print $2}')"
  if [ "$rv" = "1.95.0" ]; then
    ok "rustc" "$rv (pinned 1.95.0)"
  else
    warn "rustc" "$rv (expected 1.95.0; run: mise install or rustup toolchain install 1.95.0)"
  fi
else
  miss "rustc" "not found (expected 1.95.0)"
  hint "mise install   # or: curl https://sh.rustup.rs -sSf | sh -s -- -y --default-toolchain 1.95.0"
fi

# 2. C compiler + sanitizer support
if [ "$OS" = "Darwin" ]; then
  MAC_CC="$ROOT/tools/macos/bin/cc"
  if [ -x "$MAC_CC" ]; then
    cv="$("$MAC_CC" --version 2>/dev/null | head -n 1)"
    ok "cc (macos)" "$cv"
  else
    miss "cc (macos)" "tools/macos/bin/cc not executable (Homebrew LLVM clang required for ASan/LSan)"
    hint "brew install llvm"
  fi
else
  if command -v gcc >/dev/null 2>&1; then
    gv="$(gcc --version 2>/dev/null | head -n 1)"
    gmajor="$(gcc -dumpversion 2>/dev/null | cut -d. -f1)"
    if [ -n "$gmajor" ] && [ "$gmajor" -ge 14 ] 2>/dev/null; then
      ok "gcc" "$gv"
    else
      warn "gcc" "$gv (gcc >= 14 recommended; primary host uses 16.2)"
    fi
  else
    miss "gcc" "not found"
    case "$DISTRO" in
      arch|cachyos|endeavouros) hint "sudo pacman -S --needed base-devel gcc" ;;
      ubuntu|debian) hint "sudo apt install -y build-essential" ;;
      *) hint "install gcc >= 14 with libasan/libubsan/libtsan" ;;
    esac
  fi
fi

# 3. Zig (pinned 0.17.1 for cross-builds, optional for native tests)
if command -v zig >/dev/null 2>&1; then
  zv="$(zig version 2>/dev/null || echo unknown)"
  if [ "$zv" = "0.17.1" ]; then
    ok "zig" "$zv (pinned 0.17.1)"
  else
    warn "zig" "$zv (pinned 0.17.1 in mise.toml; optional for native tests, used by zig_cross_check.sh)"
  fi
else
  warn "zig" "not found (optional; pinned 0.17.1 in mise.toml for tools/zig_cross_check.sh)"
  hint "mise install zig@0.17.1"
fi

# 4. Python (>= 3.12)
if command -v python3 >/dev/null 2>&1; then
  pv="$(python3 -c 'import sys; print(f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}")' 2>/dev/null || echo 0.0.0)"
  pmin="$(echo "$pv" | cut -d. -f2)"
  if [ -n "$pmin" ] && [ "$pmin" -ge 12 ] 2>/dev/null; then
    ok "python3" "$pv"
  else
    warn "python3" "$pv (expected >= 3.12)"
  fi
else
  miss "python3" "not found (expected >= 3.12)"
  hint "mise install python@3.13"
fi

# 5. Node.js (24.x for pipeline tools)
if command -v node >/dev/null 2>&1; then
  nv="$(node --version 2>/dev/null | sed 's/^v//')"
  nmaj="$(echo "$nv" | cut -d. -f1)"
  if [ -n "$nmaj" ] && [ "$nmaj" -ge 20 ] 2>/dev/null; then
    ok "node" "$nv"
  else
    warn "node" "$nv (expected 24.x)"
  fi
else
  warn "node" "not found (needed by pipeline tools; run: mise install node@24)"
  hint "mise install node@24"
fi

# 6. Valgrind (Linux only; >= 3.27 for gcc 16 / modern glibc)
if [ "$OS" = "Linux" ]; then
  if command -v valgrind >/dev/null 2>&1; then
    vv="$(valgrind --version 2>/dev/null | sed 's/^valgrind-//')"
    vmin="$(echo "$vv" | cut -d. -f2)"
    if [ -n "$vmin" ] && [ "$vmin" -ge 27 ] 2>/dev/null; then
      ok "valgrind" "$vv"
    else
      warn "valgrind" "$vv (pinned VM uses 3.27.1; older versions may fail with gcc 16 / modern glibc)"
      case "$DISTRO" in
        arch|cachyos|endeavouros) hint "sudo pacman -Syu valgrind   # or run inside tools/container/run.sh" ;;
        ubuntu|debian) hint "sudo apt install -y valgrind   # or build 3.27.1 / use tools/container/run.sh" ;;
      esac
    fi
  else
    miss "valgrind" "not found (required by tools/container/valgrind_sample.sh)"
    case "$DISTRO" in
      arch|cachyos|endeavouros) hint "sudo pacman -S --needed valgrind" ;;
      ubuntu|debian) hint "sudo apt install -y valgrind" ;;
    esac
  fi
fi

# 7. SQLite (3.53.4 exact pin for sqlite_ffi.rs)
if command -v sqlite3 >/dev/null 2>&1; then
  sv="$(sqlite3 --version 2>/dev/null | awk '{print $1}')"
  if [ "$sv" = "3.53.4" ]; then
    ok "sqlite3" "$sv (pinned 3.53.4)"
  else
    warn "sqlite3" "$sv (docs/SETUP.md pins 3.53.4; 3.54+ changes one pragma_authorizer expectation)"
  fi
else
  warn "sqlite3" "CLI not found (libsqlite3 + sqlite3.h required by sqlite_ffi)"
fi

# 8. OpenSSL + zlib headers (via pkg-config if available)
if command -v pkg-config >/dev/null 2>&1; then
  for lib in openssl zlib; do
    if pkg-config --exists "$lib" 2>/dev/null; then
      ok "$lib" "$(pkg-config --modversion "$lib")"
    else
      warn "$lib" "not found via pkg-config"
      case "$DISTRO" in
        arch|cachyos|endeavouros) hint "sudo pacman -S --needed openssl zlib pkgconf" ;;
        ubuntu|debian) hint "sudo apt install -y pkg-config libssl-dev zlib1g-dev" ;;
        *) [ "$OS" = "Darwin" ] && hint "brew install openssl@3 pkg-config" ;;
      esac
    fi
  done
else
  warn "pkg-config" "not found (cannot probe openssl/zlib headers)"
fi

# 9. macOS Linux VM runtime (docker / colima)
if [ "$OS" = "Darwin" ]; then
  if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
    ok "docker (VM)" "running"
  else
    warn "docker (VM)" "not running (required for tools/container/pre_push.sh via Colima)"
    hint "colima start --cpu 8 --memory 16"
  fi
fi

# 10. mise + task
for tool in mise task; do
  if command -v "$tool" >/dev/null 2>&1; then
    ok "$tool" "$("$tool" --version 2>/dev/null | head -n 1)"
  else
    warn "$tool" "not installed (recommended: https://mise.jdx.dev and go-task)"
  fi
done

echo "---"
echo "summary: $MISSING missing, $WARNS warnings"
if [ ${#HINTS[@]} -gt 0 ]; then
  echo "suggested fixes:"
  printf '%s\n' "${HINTS[@]}" | awk '!seen[$0]++' | sed 's/^/  /'
fi

if [ "$MISSING" -gt 0 ] || { [ "$STRICT" = 1 ] && [ "$WARNS" -gt 0 ]; }; then
  exit 1
fi
exit 0
