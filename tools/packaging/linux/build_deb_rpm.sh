#!/bin/sh
# Builds the native Linux packages (.deb and .rpm) from a staged Caiman SDK prefix.
#
#   build_deb_rpm.sh --root <prefix> --version <V> --target-label <L> --out <D>
#                    [--deb-only | --rpm-only] [--stage-only <dir>]
#
# <prefix> is a staged SDK tree (`bin/caiman`, `share/caiman/{std,runtime,editors/vscode,...}`).
# The installed layout is identical for both packages:
#   /usr/lib/caiman/bin/caiman
#   /usr/lib/caiman/share/caiman/...
#   /usr/bin/caiman -> ../lib/caiman/bin/caiman
# so the binary resolves ../share/caiman/{std,runtime} with no environment variables.
#
# Both packages are reproducible from SOURCE_DATE_EPOCH (default 1700000000 when unset): file order, owner,
# group and mtimes never come from the wall clock. The .deb uses `dpkg-deb --root-owner-group --build` when it
# is installed and falls back to `ar` + `tar` otherwise. The .rpm is packed by `rpmbuild` from a prebuilt
# payload, so no compiler runs: the spec stamps every payload entry (files, directories and the symlink) with
# the epoch, `use_source_date_epoch_as_buildtime` makes the BuildTime header tag the epoch, and `_buildhost` is
# fixed, so two builds of the same staging tree on the same host are byte-identical.
#
# `--stage-only <dir>` writes the .deb tree (DEBIAN/ + usr/) and stops: no packaging tool is needed.

set -eu

PROG="build_deb_rpm.sh"
DEFAULT_EPOCH="1700000000"

usage() {
    cat <<'EOF'
usage: build_deb_rpm.sh --root <prefix> --version <V> --target-label <L> --out <D>
                        [--deb-only | --rpm-only] [--stage-only <dir>]

  --root <prefix>          staged SDK prefix containing bin/caiman and share/caiman
  --version <V>            package version, with or without a leading "v"
  --target-label <L>       x86_64-linux-gnu or aarch64-linux-gnu
  --out <D>                output directory for the built packages
  --deb-only               build only the .deb
  --rpm-only               build only the .rpm
  --stage-only <dir>       write the .deb tree into <dir> and exit (no packaging tool needed)
  -h, --help               show this help
EOF
}

log() { printf '%s\n' "$*"; }
err() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { err "$1"; exit 2; }

have() { command -v "$1" >/dev/null 2>&1; }

root=""
version=""
target_label=""
out=""
want_deb=1
want_rpm=1
stage_only=""

while [ $# -gt 0 ]; do
    case "$1" in
        --root) [ $# -ge 2 ] || die "--root needs a directory"; root=$2; shift 2 ;;
        --root=*) root=${1#--root=}; shift ;;
        --version) [ $# -ge 2 ] || die "--version needs a value"; version=$2; shift 2 ;;
        --version=*) version=${1#--version=}; shift ;;
        --target-label) [ $# -ge 2 ] || die "--target-label needs a value"; target_label=$2; shift 2 ;;
        --target-label=*) target_label=${1#--target-label=}; shift ;;
        --out) [ $# -ge 2 ] || die "--out needs a directory"; out=$2; shift 2 ;;
        --out=*) out=${1#--out=}; shift ;;
        --deb-only) want_rpm=0; shift ;;
        --rpm-only) want_deb=0; shift ;;
        --stage-only) [ $# -ge 2 ] || die "--stage-only needs a directory"; stage_only=$2; shift 2 ;;
        --stage-only=*) stage_only=${1#--stage-only=}; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown argument \`$1\`" ;;
    esac
done

[ -n "$root" ] || die "--root is required"
[ -n "$version" ] || die "--version is required"
[ -n "$target_label" ] || die "--target-label is required"

[ -d "$root/bin" ] || die "--root \`$root\` has no bin/ directory"
[ -f "$root/bin/caiman" ] || die "--root \`$root\` has no bin/caiman"
[ -d "$root/share/caiman/std" ] || die "--root \`$root\` has no share/caiman/std"

# Absolute paths: the build changes directory (ar, rpmbuild), so a relative --root or --out would break.
root=$(CDPATH= cd -- "$root" && pwd -P)
if [ -n "$out" ]; then
    mkdir -p "$out" || die "cannot create --out directory \`$out\`"
    out=$(CDPATH= cd -- "$out" && pwd -P)
fi

case "$target_label" in
    x86_64-linux-gnu) deb_arch="amd64"; rpm_arch="x86_64" ;;
    aarch64-linux-gnu) deb_arch="arm64"; rpm_arch="aarch64" ;;
    *) die "unsupported --target-label \`$target_label\` (expected x86_64-linux-gnu or aarch64-linux-gnu)" ;;
esac

pkg_version=${version#v}
case "$pkg_version" in
    [0-9]*) ;;
    *) die "--version \`$version\` must start with a digit after the optional leading v" ;;
esac
case "$pkg_version" in
    *-*) rpm_version=${pkg_version%%-*}; rpm_release=$(printf '%s' "${pkg_version#*-}" | tr '-' '.') ;;
    *) rpm_version=$pkg_version; rpm_release="1" ;;
esac

epoch="${SOURCE_DATE_EPOCH:-$DEFAULT_EPOCH}"
case "$epoch" in
    '' | *[!0-9]*) die "SOURCE_DATE_EPOCH must be a non-negative integer, got \`$epoch\`" ;;
esac
export SOURCE_DATE_EPOCH="$epoch"

spec_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
spec_file="$spec_dir/caiman.spec"
[ -f "$spec_file" ] || die "missing spec file \`$spec_file\`"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/caiman-pkg.XXXXXX") || die "cannot create a temporary directory"
trap 'rm -rf "$tmp"' EXIT

# --- stage the .deb tree ----------------------------------------------------------------------
stage_tree() {
    stage=$1
    mkdir -p "$stage/DEBIAN" "$stage/usr/lib/caiman" "$stage/usr/bin"
    cp -a "$root/bin" "$stage/usr/lib/caiman/bin"
    cp -a "$root/share" "$stage/usr/lib/caiman/share"
    chmod 755 "$stage/usr/lib/caiman/bin/caiman"
    ln -s ../lib/caiman/bin/caiman "$stage/usr/bin/caiman"
    cat >"$stage/DEBIAN/control" <<EOF
Package: caiman
Version: $pkg_version
Section: devel
Priority: optional
Architecture: $deb_arch
Maintainer: The Caiman Authors
Homepage: https://github.com/caiman-lang/caiman
Recommends: gcc | clang, libc6-dev, libssl-dev, zlib1g-dev, libsqlite3-dev
Description: Caiman language SDK: compiler front end, standard library and C11 runtime
 The Caiman SDK ships the unified caiman CLI, the standard library and the freestanding C11
 runtime headers in one relocatable tree under /usr/lib/caiman, with /usr/bin/caiman linked to
 it, so the binary resolves its standard library and runtime with no environment variables.
EOF
}

if [ -n "$stage_only" ]; then
    mkdir -p "$stage_only"
    stage_tree "$stage_only"
    log "staged deb tree: $stage_only"
    exit 0
fi

[ -n "$out" ] || die "--out is required unless --stage-only is given"
mkdir -p "$out"
stage="$tmp/deb"
stage_tree "$stage"

# --- .deb -------------------------------------------------------------------------------------
build_deb() {
    deb_path="$out/caiman_${pkg_version}_${deb_arch}.deb"
    rm -f "$deb_path"
    find "$stage" -exec touch -h -d "@$epoch" {} + 2>/dev/null || true
    if have dpkg-deb; then
        dpkg-deb --root-owner-group --build "$stage" "$deb_path" >/dev/null ||
            die "dpkg-deb failed to build $deb_path"
    elif have python3; then
        python3 - "$stage" "$deb_path" "$epoch" <<'PY' || die "python3 .deb builder failed"
import gzip, io, os, stat, sys, tarfile

stage, deb_path, epoch_s = sys.argv[1], sys.argv[2], int(sys.argv[3])

def make_targz(root_dir: str, rel_roots: list[str]) -> bytes:
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as tf:
        entries: list[tuple[str, str]] = []
        for rel_start in rel_roots:
            start_fs = os.path.normpath(os.path.join(root_dir, rel_start))
            entries.append((rel_start, start_fs))
            for dirpath, dirnames, filenames in os.walk(start_fs, followlinks=False):
                dirnames.sort()
                filenames.sort()
                rel_dir = os.path.relpath(dirpath, root_dir).replace("\\", "/")
                arc_prefix = "." if rel_dir == "." else f"./{rel_dir}"
                for d in dirnames:
                    entries.append((f"{arc_prefix}/{d}", os.path.join(dirpath, d)))
                for f in filenames:
                    entries.append((f"{arc_prefix}/{f}", os.path.join(dirpath, f)))
        seen = set()
        for arcname, fspath in entries:
            if arcname in seen:
                continue
            seen.add(arcname)
            st = os.lstat(fspath)
            ti = tarfile.TarInfo(name=arcname)
            ti.mtime = epoch_s
            ti.uid = 0
            ti.gid = 0
            ti.uname = "root"
            ti.gname = "root"
            if stat.S_ISLNK(st.st_mode):
                ti.type = tarfile.SYMTYPE
                ti.linkname = os.readlink(fspath)
                ti.mode = 0o777
                tf.addfile(ti)
            elif stat.S_ISDIR(st.st_mode):
                ti.type = tarfile.DIRTYPE
                if not ti.name.endswith("/"):
                    ti.name += "/"
                ti.mode = 0o755
                tf.addfile(ti)
            elif stat.S_ISREG(st.st_mode):
                ti.type = tarfile.REGTYPE
                ti.size = st.st_size
                ti.mode = 0o755 if (st.st_mode & 0o111) else 0o644
                with open(fspath, "rb") as fh:
                    tf.addfile(ti, fh)
    gz = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=gz, compresslevel=9, mtime=0) as gzf:
        gzf.write(raw.getvalue())
    return gz.getvalue()

members = [
    ("debian-binary", b"2.0\n"),
    ("control.tar.gz", make_targz(os.path.join(stage, "DEBIAN"), ["."])),
    ("data.tar.gz", make_targz(stage, ["./usr"])),
]

with open(deb_path, "wb") as out:
    out.write(b"!<arch>\n")
    for name, payload in members:
        hdr = f"{name:<16}{epoch_s:<12}{'0':<6}{'0':<6}{'100644':<8}{len(payload):<10}`\n"
        out.write(hdr.encode("ascii"))
        out.write(payload)
        if len(payload) % 2 == 1:
            out.write(b"\n")
PY
    else
        have ar || die "neither dpkg-deb, python3 nor ar is installed: install dpkg-deb (or python3) to build the .deb"
        have tar || die "tar is required to build the .deb without dpkg-deb"
        have gzip || die "gzip is required to build the .deb without dpkg-deb"
        work="$tmp/debwork"
        mkdir -p "$work"
        printf '2.0\n' >"$work/debian-binary"
        tar --sort=name --mtime="@$epoch" --owner=root --group=root --numeric-owner \
            -C "$stage/DEBIAN" -cf "$work/control.tar" .
        tar --sort=name --mtime="@$epoch" --owner=root --group=root --numeric-owner \
            -C "$stage" -cf "$work/data.tar" ./usr
        gzip -n -9 -c "$work/control.tar" >"$work/control.tar.gz"
        gzip -n -9 -c "$work/data.tar" >"$work/data.tar.gz"
        (cd "$work" && ar rcD "$deb_path" debian-binary control.tar.gz data.tar.gz) ||
            die "ar failed to build $deb_path"
    fi
    [ -s "$deb_path" ] || die "the .deb at $deb_path is empty"
    log "deb: $deb_path"
}

# --- .rpm -------------------------------------------------------------------------------------
build_rpm() {
    have rpmbuild || die "rpmbuild is not installed: install the rpm build tools to build the .rpm"
    topdir="$tmp/rpm"
    mkdir -p "$topdir/BUILD" "$topdir/BUILDROOT" "$topdir/RPMS" "$topdir/SOURCES" "$topdir/SPECS" "$topdir/SRPMS" "$tmp/rpmtmp"
    rpmbuild -bb "$spec_file" \
        --define "_topdir $topdir" \
        --define "_tmppath $tmp/rpmtmp" \
        --define "_buildhost localhost" \
        --define "use_source_date_epoch_as_buildtime 1" \
        --define "build_mtime_policy clamp_to_source_date_epoch" \
        --define "caiman_version $rpm_version" \
        --define "caiman_release $rpm_release" \
        --define "caiman_stage $root" \
        --define "caiman_epoch $epoch" \
        --target "$rpm_arch" >"$tmp/rpmbuild.log" 2>&1 ||
        { cat "$tmp/rpmbuild.log" >&2; die "rpmbuild failed"; }
    built=""
    for candidate in "$topdir"/RPMS/*/*.rpm; do
        [ -f "$candidate" ] || continue
        built=$candidate
        break
    done
    [ -n "$built" ] || die "rpmbuild produced no .rpm under $topdir/RPMS"
    rpm_path="$out/$(basename "$built")"
    cp "$built" "$rpm_path"
    log "rpm: $rpm_path"
}

if [ "$want_deb" -eq 1 ]; then
    build_deb
fi
if [ "$want_rpm" -eq 1 ]; then
    build_rpm
fi
