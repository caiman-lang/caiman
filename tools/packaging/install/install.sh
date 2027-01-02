#!/bin/sh
# Caiman SDK bootstrap installer. Pure POSIX sh (`set -eu`), no `sudo`, no build step.
#
# Online (default): detects the host with `uname -s` / `uname -m`, downloads the release tarball and the
# release `SHA256SUMS` over HTTPS, verifies the digest BEFORE anything is extracted, then installs the
# relocatable SDK into `${CAIMAN_INSTALL_DIR:-$HOME/.caiman}` and runs `caiman --version`.
#
# Offline: `--tarball <file> --sha256sums <file>` uses only local files (no network at all).
#
# A digest mismatch aborts before the install directory is created, so nothing is extracted or installed.

set -eu

RELEASE_BASE="https://github.com/caiman-lang/caiman/releases/download"
DEFAULT_TAG="v0.1.0-alpha.1"
PROG="install.sh"

usage() {
    cat <<'EOF'
usage: install.sh [options]

  --tarball <file>       install from a local release tarball (offline mode)
  --sha256sums <file>    SHA256SUMS file that covers the tarball (offline mode)
  --version <tag>        release tag to download (default: the latest published pre-alpha tag)
  --install-dir <dir>    install prefix (default: $CAIMAN_INSTALL_DIR, else $HOME/.caiman)
  -h, --help             show this help

Offline mode needs both --tarball and --sha256sums and never touches the network.
EOF
}

log() { printf '%s\n' "$*"; }
err() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { err "$1"; exit 1; }
die_usage() { err "$1"; usage >&2; exit 2; }

# --- arguments -------------------------------------------------------------------------------
tarball=""
sums=""
tag="$DEFAULT_TAG"
install_dir="${CAIMAN_INSTALL_DIR:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        --tarball)
            [ $# -ge 2 ] || die_usage "--tarball needs a file"
            tarball=$2
            shift 2
            ;;
        --tarball=*) tarball=${1#--tarball=}; shift ;;
        --sha256sums)
            [ $# -ge 2 ] || die_usage "--sha256sums needs a file"
            sums=$2
            shift 2
            ;;
        --sha256sums=*) sums=${1#--sha256sums=}; shift ;;
        --version)
            [ $# -ge 2 ] || die_usage "--version needs a tag"
            tag=$2
            shift 2
            ;;
        --version=*) tag=${1#--version=}; shift ;;
        --install-dir)
            [ $# -ge 2 ] || die_usage "--install-dir needs a directory"
            install_dir=$2
            shift 2
            ;;
        --install-dir=*) install_dir=${1#--install-dir=}; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die_usage "unknown argument \`$1\`" ;;
    esac
done

[ -n "$install_dir" ] || install_dir="${HOME:-.}/.caiman"

if [ -n "$tarball" ] || [ -n "$sums" ]; then
    [ -n "$tarball" ] || die_usage "--sha256sums needs --tarball as well"
    [ -n "$sums" ] || die_usage "--tarball needs --sha256sums as well (the digest is verified before extraction)"
    offline=1
else
    offline=0
fi

# --- helpers --------------------------------------------------------------------------------
have() { command -v "$1" >/dev/null 2>&1; }

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Linux) os_label=linux-gnu ;;
        Darwin) os_label=macos ;;
        *) die "unsupported operating system \`$os\` (supported: Linux, macOS)" ;;
    esac
    case "$arch" in
        x86_64 | amd64) arch_label=x86_64 ;;
        aarch64 | arm64) arch_label=aarch64 ;;
        *) die "unsupported architecture \`$arch\` (supported: x86_64, aarch64)" ;;
    esac
    if [ "$os_label" = macos ] && [ "$arch_label" = x86_64 ]; then
        die "no x86_64 macOS artifact is published; install on Apple Silicon or build from source"
    fi
    printf '%s-%s\n' "$arch_label" "$os_label"
}

sha256_of() {
    if have sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif have shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    else
        die "no SHA-256 tool found: install \`sha256sum\` (coreutils) or \`shasum\` (perl)"
    fi
}

is_hex64() {
    case "$1" in
        *[!0-9a-fA-F]*) return 1 ;;
    esac
    [ "${#1}" -eq 64 ]
}

# Prints the expected digest for archive base name $1, read from the SHA256SUMS file $2.
expected_digest() {
    want=$1
    file=$2
    [ -f "$file" ] || die "checksum file \`$file\` does not exist"
    found=""
    while read -r digest rest || [ -n "$digest" ]; do
        [ -n "$digest" ] || continue
        case "$digest" in \#*) continue ;; esac
        name=${rest#\*}
        name=${name##*/}
        if [ "$name" = "$want" ]; then
            found=$digest
            break
        fi
    done <"$file"
    [ -n "$found" ] || die "no SHA256SUMS entry for \`$want\` in \`$file\`"
    is_hex64 "$found" || die "malformed digest for \`$want\` in \`$file\` (expected 64 hex digits)"
    printf '%s\n' "$found" | tr 'A-F' 'a-f'
}

download() {
    url=$1
    out=$2
    if have curl; then
        curl -fsSL --retry 3 -o "$out" "$url"
    elif have wget; then
        wget -q -O "$out" "$url"
    else
        die "need \`curl\` or \`wget\` to download $url (or pass --tarball and --sha256sums for an offline install)"
    fi
}

# --- staging --------------------------------------------------------------------------------
tmp=$(mktemp -d "${TMPDIR:-/tmp}/caiman-install.XXXXXX") || die "cannot create a temporary directory"
trap 'rm -rf "$tmp"' EXIT

if [ "$offline" -eq 1 ]; then
    [ -f "$tarball" ] || die "tarball \`$tarball\` does not exist"
    archive_path=$tarball
    sums_path=$sums
    log "offline install from $tarball"
else
    target=$(detect_target)
    archive="caiman-${tag}-${target}.tar.gz"
    archive_path="$tmp/$archive"
    sums_path="$tmp/SHA256SUMS"
    log "downloading caiman ${tag} for ${target}"
    download "${RELEASE_BASE}/${tag}/${archive}" "$archive_path"
    download "${RELEASE_BASE}/${tag}/SHA256SUMS" "$sums_path"
fi

archive_name=${archive_path##*/}
expected=$(expected_digest "$archive_name" "$sums_path")
actual=$(sha256_of "$archive_path" | tr 'A-F' 'a-f')
if [ "$actual" != "$expected" ]; then
    die "checksum mismatch for $archive_name: expected $expected, got $actual (nothing was extracted or installed)"
fi
log "verified $archive_name ($actual)"

# --- extraction (only after the digest matched) ----------------------------------------------
extract_dir="$tmp/extract"
mkdir -p "$extract_dir"
tar -xzf "$archive_path" -C "$extract_dir" || die "cannot extract $archive_name"

inner=""
for candidate in "$extract_dir"/*; do
    [ -d "$candidate" ] || continue
    [ -z "$inner" ] || die "archive $archive_name has more than one top-level directory"
    inner=$candidate
done
[ -n "$inner" ] || die "archive $archive_name has no top-level directory"

bin_name=caiman
[ -f "$inner/bin/caiman" ] || bin_name=caiman.exe
[ -f "$inner/bin/$bin_name" ] || die "archive $archive_name does not contain bin/caiman"
[ -d "$inner/share/caiman/std" ] || die "archive $archive_name does not contain share/caiman/std"

# --- install --------------------------------------------------------------------------------
mkdir -p "$install_dir"
cp -R "$inner/." "$install_dir/"
if [ "$bin_name" = caiman ]; then
    chmod 755 "$install_dir/bin/caiman"
fi

log ""
log "installed caiman into $install_dir"
log "add it to your PATH:"
log "  export PATH=\"$install_dir/bin:\$PATH\""
log ""
log "create a project with: caiman new my-app"
"$install_dir/bin/$bin_name" --version
