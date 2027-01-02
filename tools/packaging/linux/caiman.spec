# Caiman SDK RPM package spec (prebuilt payload; nothing is compiled here).
#
# Rendered by tools/packaging/linux/build_deb_rpm.sh with rpmbuild overrides:
#   --define "caiman_version <upstream version>"
#   --define "caiman_release <release, default 1>"
#   --define "caiman_stage   <staged SDK prefix: bin/ + share/caiman/>"
#   --define "caiman_epoch   <SOURCE_DATE_EPOCH; every payload mtime is set from it>"
# The layout matches the .deb and the canonical SDK tree: /usr/lib/caiman/{bin,share/caiman}
# plus a /usr/bin/caiman symlink, so the binary resolves ../share/caiman/{std,runtime} with no
# environment variables.
#
# Reproducibility: nothing in the package may come from the wall clock. %install stamps every entry of the
# buildroot with caiman_epoch (files, directories and the symlink, via `touch -h`), and the caller passes
# `use_source_date_epoch_as_buildtime 1` so the BuildTime header tag is the epoch too. Two builds of the same
# staging tree with the same SOURCE_DATE_EPOCH are byte-identical.

%{!?caiman_version: %define caiman_version 0.1.0}
%{!?caiman_release: %define caiman_release 1}
%{!?caiman_stage: %define caiman_stage .}
%{!?caiman_epoch: %define caiman_epoch 1700000000}

%global debug_package %{nil}
%global __os_install_post %{nil}

Name:           caiman
Version:        %{caiman_version}
Release:        %{caiman_release}%{?dist}
Summary:        Caiman language SDK: compiler front end, standard library and C11 runtime
License:        Apache-2.0
URL:            https://github.com/caiman-lang/caiman
AutoReqProv:    no

# A C11 compiler is required to build any Caiman program; the boolean dependency accepts either one.
Requires:       (gcc or clang)
Requires:       openssl-devel
Requires:       sqlite-devel
Requires:       zlib-devel

%description
The Caiman SDK ships the unified `caiman` CLI, the standard library and the freestanding C11
runtime headers in one relocatable tree. Installing this package puts the toolchain in
/usr/lib/caiman and links /usr/bin/caiman, so `caiman check`, `caiman build` and `caiman run`
work from any directory with no environment variables to set.

%prep

%build

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}/usr/lib/caiman %{buildroot}/usr/bin
cp -a %{caiman_stage}/bin %{buildroot}/usr/lib/caiman/bin
cp -a %{caiman_stage}/share %{buildroot}/usr/lib/caiman/share
chmod 755 %{buildroot}/usr/lib/caiman/bin/caiman
ln -s ../lib/caiman/bin/caiman %{buildroot}/usr/bin/caiman
# No payload entry keeps a wall-clock mtime: `cp -a` preserves the staging tree, but the directory and the
# symlink created just above are stamped with the current time, which made two builds differ. `-h` stamps the
# symlink itself instead of following it.
find %{buildroot} -exec touch -h -d "@%{caiman_epoch}" {} +

%files
%defattr(-,root,root,-)
/usr/lib/caiman
/usr/bin/caiman
