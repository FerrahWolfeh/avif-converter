#!/usr/bin/env bash
# Builds the avif-converter RPM from the last commit; uncommitted changes are
# left out. With --install, installs it too (dnf, through sudo).
# Needs: sudo dnf install rpm-build nasm gcc libdav1d-devel
#
# Everything is written to $AVIF_CONVERTER_RPM_TOPDIR: by default
# /mnt/ram/avif-converter-rpm (a RAM disk, to spare the SSDs), or ~/rpmbuild
# without /mnt/ram. The cargo target dir lives there too, so later builds only
# compile what changed.
# Prints the path of the built RPM as the last line, unless it installs it.
set -euo pipefail

install=no
case "${1:-}" in
    "") ;;
    --install) install=yes ;;
    *)
        echo "usage: $0 [--install]" >&2
        exit 2
        ;;
esac

repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"

if [ -n "${AVIF_CONVERTER_RPM_TOPDIR:-}" ]; then
    topdir=$(realpath -m "$AVIF_CONVERTER_RPM_TOPDIR")
elif [ -d /mnt/ram ] && [ -w /mnt/ram ]; then
    topdir=/mnt/ram/avif-converter-rpm
else
    topdir=$HOME/rpmbuild
    echo "warning: no /mnt/ram; building in $topdir" >&2
fi

commit=$(git rev-parse HEAD)
version=$(git show HEAD:Cargo.toml | sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"/\1/p')
if [ -z "$version" ]; then
    echo "error: version not found in Cargo.toml" >&2
    exit 1
fi

# A release tag gets Release 1; anything else sorts after that release and
# before the next version.
if git tag --points-at HEAD | grep -qx "v$version"; then
    release=1
else
    release="1.$(git log -1 --format=%cd --date=format:%Y%m%d%H%M HEAD).g$(git rev-parse --short HEAD)"
fi

if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "warning: uncommitted changes; the package uses only the last commit ($(git rev-parse --short HEAD))" >&2
fi

mkdir -p "$topdir"/{SOURCES,SPECS,tmp}
git archive --format=tar.gz --prefix="avif-converter-$version/" \
    -o "$topdir/SOURCES/avif-converter-$version.tar.gz" HEAD
git show HEAD:packaging/fedora/avif-converter.spec >"$topdir/SPECS/avif-converter.spec"
# The build runs --offline: make sure the cargo cache has every crate.
cargo fetch --locked >&2

# No %changelog: file times come from the commit instead. rpmbuild and the
# tests would write their temporary files to /var/tmp and /tmp.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct HEAD)
export SOURCE_DATE_EPOCH TMPDIR="$topdir/tmp"
rpmbuild --define "_topdir $topdir" \
    --define "_tmppath $topdir/tmp" \
    --define "source_date_epoch_from_changelog 0" \
    --define "ac_version $version" \
    --define "ac_release $release" \
    --define "ac_commit $commit" \
    --define "ac_target_dir $topdir/target" \
    -bb "$topdir/SPECS/avif-converter.spec" >&2

rpm_file=$(ls -1 "$topdir"/RPMS/*/avif-converter-"$version"-"$release".*.rpm)
if [ "$install" = yes ]; then
    sudo dnf install "$rpm_file"
else
    echo "$rpm_file"
fi
