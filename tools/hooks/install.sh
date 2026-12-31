#!/usr/bin/env bash
# Install Caiman hook shims into the shared git hooks directory without setting core.hooksPath.
set -eu

MARKER="# caiman-hook-shim"
HOOKS=(pre-commit commit-msg pre-push)

die() { echo "install.sh: $*" >&2; exit 1; }

TOP="$(git rev-parse --show-toplevel 2>/dev/null)" || die "run inside a git repository"
COMMON_DIR="$(git -C "$TOP" rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || die "cannot locate git common dir"
HOOKS_DIR="$COMMON_DIR/hooks"

if cfg_hp="$(git -C "$TOP" config --get core.hooksPath 2>/dev/null)" && [ -n "$cfg_hp" ]; then
  die "core.hooksPath is set ($cfg_hp); unset it rather than overriding hooks"
fi

mkdir -p "$HOOKS_DIR"

shim_body() {
  local name="$1"
  cat <<EOF
#!/usr/bin/env bash
$MARKER (installed by tools/hooks/install.sh)
TOP="\$(git rev-parse --show-toplevel 2>/dev/null)" || exit 0
HOOK="\$TOP/tools/hooks/$name"
if [ -x "\$HOOK" ]; then
  exec "\$HOOK" "\$@"
fi
exit 0
EOF
}

# Pre-flight: refuse to overwrite any existing non-shim hook before writing anything.
for h in "${HOOKS[@]}"; do
  dest="$HOOKS_DIR/$h"
  if [ -L "$dest" ]; then
    die "refusing to overwrite symlinked hook: $dest"
  elif [ -e "$dest" ]; then
    if ! grep -qF "$MARKER" "$dest" 2>/dev/null; then
      die "refusing to overwrite existing non-shim hook: $dest"
    fi
  fi
done

installed=0
unchanged=0
for h in "${HOOKS[@]}"; do
  dest="$HOOKS_DIR/$h"
  body="$(shim_body "$h")"
  if [ -f "$dest" ] && [ -x "$dest" ] && [ "$(cat "$dest")" = "$body" ]; then
    unchanged=$((unchanged + 1))
    continue
  fi
  printf '%s\n' "$body" > "$dest"
  chmod 0755 "$dest"
  installed=$((installed + 1))
done

echo "install.sh: hooks in $HOOKS_DIR (updated=$installed, unchanged=$unchanged)"
