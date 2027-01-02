#!/bin/sh
# Builds the native macOS .pkg from a staged Caiman SDK prefix.
#
#   build_pkg.sh --root <prefix> --version <V> --out <D> [--stage-only <dir>]
#
# The payload is installed into /usr/local/lib/caiman (bin/ + share/caiman/), and the postinstall
# script registers /usr/local/lib/caiman/bin in /etc/paths.d/caiman so new shells find `caiman`
# with no environment variables. Uninstall is a two-line removal printed by the postinstall.
#
# Signing and notarization are optional and driven by the environment, never by secrets in this file:
#   CAIMAN_PKG_SIGN_IDENTITY  Developer ID identity name -> productsign
#   CAIMAN_NOTARY_PROFILE     notarytool keychain profile name -> notarytool submit + stapler
# Without them the script still produces a valid unsigned pre-alpha package.
#
# `--stage-only <dir>` writes payload/ and scripts/ and stops, so the layout can be checked on any
# POSIX host without pkgbuild.

set -eu

PROG="build_pkg.sh"
PKG_ID="org.caiman-lang.pkg.caiman"
INSTALL_LOCATION="/usr/local/lib/caiman"
PATHS_FILE="/etc/paths.d/caiman"

usage() {
    cat <<'EOF'
usage: build_pkg.sh --root <prefix> --version <V> --out <D> [--stage-only <dir>]

  --root <prefix>        staged SDK prefix containing bin/caiman and share/caiman
  --version <V>          package version, with or without a leading "v"
  --out <D>              output directory for the built .pkg
  --stage-only <dir>     write payload/ and scripts/ into <dir> and exit (no pkgbuild needed)
  -h, --help             show this help
EOF
}

log() { printf '%s\n' "$*"; }
err() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { err "$1"; exit 2; }

have() { command -v "$1" >/dev/null 2>&1; }

root=""
version=""
out=""
stage_only=""

while [ $# -gt 0 ]; do
    case "$1" in
        --root) [ $# -ge 2 ] || die "--root needs a directory"; root=$2; shift 2 ;;
        --root=*) root=${1#--root=}; shift ;;
        --version) [ $# -ge 2 ] || die "--version needs a value"; version=$2; shift 2 ;;
        --version=*) version=${1#--version=}; shift ;;
        --out) [ $# -ge 2 ] || die "--out needs a directory"; out=$2; shift 2 ;;
        --out=*) out=${1#--out=}; shift ;;
        --stage-only) [ $# -ge 2 ] || die "--stage-only needs a directory"; stage_only=$2; shift 2 ;;
        --stage-only=*) stage_only=${1#--stage-only=}; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown argument \`$1\`" ;;
    esac
done

[ -n "$root" ] || die "--root is required"
[ -n "$version" ] || die "--version is required"

[ -d "$root/bin" ] || die "--root \`$root\` has no bin/ directory"
[ -f "$root/bin/caiman" ] || die "--root \`$root\` has no bin/caiman"
[ -d "$root/share/caiman/std" ] || die "--root \`$root\` has no share/caiman/std"

root=$(CDPATH= cd -- "$root" && pwd -P)
pkg_version=${version#v}
case "$pkg_version" in
    [0-9]*) ;;
    *) die "--version \`$version\` must start with a digit after the optional leading v" ;;
esac

tmp=$(mktemp -d "${TMPDIR:-/tmp}/caiman-pkg.XXXXXX") || die "cannot create a temporary directory"
trap 'rm -rf "$tmp"' EXIT

stage_tree() {
    stage=$1
    mkdir -p "$stage/payload" "$stage/scripts"
    cp -a "$root/bin" "$stage/payload/bin"
    cp -a "$root/share" "$stage/payload/share"
    chmod 755 "$stage/payload/bin/caiman"
    cat >"$stage/scripts/postinstall" <<EOF
#!/bin/sh
# Registers the Caiman bin directory for new shells and prints the uninstall steps.
set -eu

paths_file="$PATHS_FILE"
bin_dir="$INSTALL_LOCATION/bin"

if [ ! -d /etc/paths.d ]; then
    mkdir -p /etc/paths.d 2>/dev/null || true
fi

if printf '%s\n' "\$bin_dir" >"\$paths_file" 2>/dev/null; then
    chmod 644 "\$paths_file" 2>/dev/null || true
    echo "registered \$bin_dir in \$paths_file"
else
    echo "warning: cannot write \$paths_file; add \$bin_dir to your PATH by hand" >&2
fi

echo "Caiman is installed in $INSTALL_LOCATION"
echo "uninstall: sudo rm -rf $INSTALL_LOCATION $PATHS_FILE"
exit 0
EOF
    chmod 755 "$stage/scripts/postinstall"
}

if [ -n "$stage_only" ]; then
    mkdir -p "$stage_only"
    stage_tree "$stage_only"
    log "staged pkg tree: $stage_only"
    exit 0
fi

[ -n "$out" ] || die "--out is required unless --stage-only is given"
mkdir -p "$out" || die "cannot create --out directory \`$out\`"
out=$(CDPATH= cd -- "$out" && pwd -P)

have pkgbuild || die "pkgbuild is not available: this script builds a macOS .pkg and must run on macOS"
have productbuild || die "productbuild is not available: this script builds a macOS .pkg and must run on macOS"

stage="$tmp/stage"
stage_tree "$stage"

component="$tmp/caiman-${pkg_version}-component.pkg"
pkgbuild --root "$stage/payload" \
    --identifier "$PKG_ID" \
    --version "$pkg_version" \
    --install-location "$INSTALL_LOCATION" \
    --scripts "$stage/scripts" \
    "$component" >/dev/null || die "pkgbuild failed"

pkg_path="$out/caiman-${pkg_version}-aarch64-macos.pkg"
rm -f "$pkg_path"
productbuild --package "$component" \
    --identifier "$PKG_ID" \
    --version "$pkg_version" \
    "$pkg_path" >/dev/null || die "productbuild failed"
[ -s "$pkg_path" ] || die "the .pkg at $pkg_path is empty"

if [ -n "${CAIMAN_PKG_SIGN_IDENTITY:-}" ]; then
    signed="$tmp/signed.pkg"
    productsign --sign "$CAIMAN_PKG_SIGN_IDENTITY" --timestamp "$pkg_path" "$signed" >/dev/null ||
        die "productsign failed"
    mv "$signed" "$pkg_path"
    log "signed with the configured Developer ID identity"
else
    log "unsigned package: clear the quarantine attribute after installing (xattr -d com.apple.quarantine $INSTALL_LOCATION/bin/caiman)"
fi

if [ -n "${CAIMAN_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$pkg_path" --keychain-profile "$CAIMAN_NOTARY_PROFILE" --wait ||
        die "notarytool submit failed"
    xcrun stapler staple "$pkg_path" || die "stapler failed"
    log "notarized and stapled"
fi

log "pkg: $pkg_path"
