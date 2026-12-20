#!/bin/bash
# Source RPM for a later COPR build. Does not publish anything.
#
#   packaging/make-srpm.sh REF OUTDIR
#
# REF is a git commit (HEAD for the checkout you have). The script writes
# OUTDIR/dsdamp-<version>-1.src.rpm. It needs git, cargo (network, to vendor),
# rpmbuild, gzip and xz. The RPM build itself is offline.
set -euo pipefail

ref=${1:?REF}
out=${2:?OUTDIR}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
commit=$(git -C "$root" rev-parse --verify "$ref^{commit}")
version=$(git -C "$root" show "$commit:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || {
    echo "make-srpm.sh: version '$version'" >&2
    exit 1
}
rpmversion=${version/-/\~}
mtime=$(git -C "$root" log -1 --format=%ct "$commit")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/SOURCES" "$work/SPECS" "$out"

src=dsdamp-$version
git -C "$root" archive --format=tar --prefix="$src/" "$commit" | gzip -n -9 > "$work/SOURCES/$src.tar.gz"
tar -C "$work" -xzf "$work/SOURCES/$src.tar.gz"
if ! (cd "$work/$src" && cargo vendor --locked --versioned-dirs vendor >"$work/vendor.log" 2>&1); then
    cat "$work/vendor.log" >&2
    echo "make-srpm.sh: cargo vendor failed" >&2
    exit 1
fi
tar -C "$work/$src" --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$mtime" \
    -cf - vendor | xz -T1 -6 > "$work/SOURCES/$src-vendor.tar.xz"
date=$(LC_ALL=C date -u -d "@$mtime" '+%a %b %e %Y')
sed -e "s/@UPSTREAM@/$version/g" -e "s/@RPMVERSION@/$rpmversion/g" -e "s/@DATE@/$date/" \
    "$here/dsdamp.spec" > "$work/SPECS/dsdamp.spec"
if grep -n '@[A-Z][A-Z]*@' "$work/SPECS/dsdamp.spec"; then
    echo "make-srpm.sh: unsubstituted placeholder" >&2
    exit 1
fi

SOURCE_DATE_EPOCH=$mtime rpmbuild -bs \
    --define "_topdir $work" \
    --define "dist %{nil}" \
    --define "use_source_date_epoch_as_buildtime 1" \
    "$work/SPECS/dsdamp.spec"
cp "$work/SRPMS/dsdamp-$rpmversion-1.src.rpm" "$out/"
ls -l "$out/dsdamp-$rpmversion-1.src.rpm"
