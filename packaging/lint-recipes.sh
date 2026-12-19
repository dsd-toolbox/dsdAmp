#!/bin/bash
# Static checks for the package recipes. No network and no package build.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

for f in packaging/make-srpm.sh packaging/deb/build.sh packaging/flatpak/build.sh packaging/lint-recipes.sh; do
    bash -n "$f"
done

grep -q -- '--offline' packaging/dsdamp.spec
grep -q -- '--locked' packaging/dsdamp.spec
grep -q '@UPSTREAM@' packaging/dsdamp.spec
grep -q '@RPMVERSION@' packaging/dsdamp.spec
grep -q '@DATE@' packaging/dsdamp.spec
grep -q -- '--device=all' packaging/flatpak/org.dsdtoolbox.DsdAmp.yml
grep -q 'ReserveDevice1' packaging/flatpak/org.dsdtoolbox.DsdAmp.yml
grep -q 'no-debuginfo: true' packaging/flatpak/org.dsdtoolbox.DsdAmp.yml
grep -q 'strip --strip-unneeded /app/bin/dsdamp-cli' packaging/flatpak/org.dsdtoolbox.DsdAmp.yml
grep -q 'dpkg-deb' packaging/deb/build.sh
grep -q 'org.dsdtoolbox.DsdAmp' packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml
grep -q 'make-srpm.sh' .copr/Makefile

ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
meta=$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml)
[[ $ver == "$meta" ]] || { echo "metainfo version $meta != Cargo.toml $ver" >&2; exit 1; }

if grep -n -E 'home\.arpa|/home/|192\.168\.|forgejo' \
    packaging/dsdamp.spec \
    packaging/make-srpm.sh \
    packaging/deb/build.sh \
    packaging/flatpak/build.sh \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.yml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml \
    packaging/dsdamp-cli.1 \
    packaging/cargo-offline.toml \
    docs/packaging.md \
    .github/workflows/packaging.yml \
    .copr/Makefile; then
    echo "packaging text names a private path or host" >&2
    exit 1
fi
echo "ok    packaging recipes"
