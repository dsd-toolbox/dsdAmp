#!/bin/bash
# Static checks for the package recipes. No network and no package build.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

for f in packaging/make-srpm.sh packaging/deb/build.sh packaging/flatpak/build.sh \
    packaging/flatpak/inside.sh packaging/lint-recipes.sh; do
    bash -n "$f"
done

grep -q -- '--offline' packaging/dsdamp.spec
grep -q -- '--locked' packaging/dsdamp.spec
grep -q '@UPSTREAM@' packaging/dsdamp.spec
grep -q '@RPMVERSION@' packaging/dsdamp.spec
grep -q '@DATE@' packaging/dsdamp.spec
grep -q 'dpkg-deb' packaging/deb/build.sh
grep -q 'make-srpm.sh' .copr/Makefile
grep -q -- '-p dsdamp-cli -p dsdamp' packaging/dsdamp.spec
grep -q -- '-p dsdamp-cli -p dsdamp' packaging/deb/build.sh
grep -q 'org.dsdtoolbox.DsdAmp.desktop' packaging/dsdamp.spec
grep -q 'org.dsdtoolbox.DsdAmp.desktop' packaging/deb/build.sh
grep -q 'org.dsdtoolbox.DsdAmp.svg' packaging/dsdamp.spec
grep -q 'org.dsdtoolbox.DsdAmp.svg' packaging/deb/build.sh
grep -q 'org.dsdtoolbox.DsdAmp.metainfo.xml' packaging/dsdamp.spec
grep -q 'org.dsdtoolbox.DsdAmp.metainfo.xml' packaging/deb/build.sh
grep -q 'org.dsdtoolbox.DsdAmp.Tui.metainfo.xml' packaging/dsdamp.spec
grep -q 'org.dsdtoolbox.DsdAmp.Tui.metainfo.xml' packaging/deb/build.sh
grep -q 'desktop-file-validate' packaging/dsdamp.spec
grep -q 'desktop-file-validate' packaging/deb/build.sh
desktop=packaging/flatpak/org.dsdtoolbox.DsdAmp.desktop
grep -qx 'StartupNotify=true' "$desktop"
grep -qx 'StartupWMClass=org.dsdtoolbox.DsdAmp' "$desktop"
grep -q '"org.dsdtoolbox.DsdAmp"' crates/dsdamp/src/window.rs
if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$desktop"
fi
grep -q 'hicolor-icon-theme' packaging/dsdamp.spec
grep -q 'hicolor-icon-theme' packaging/deb/build.sh
grep -q -- '-p dsdamp-cli -p dsdamp' packaging/windows/build.ps1
grep -q 'DsdampGui' packaging/windows/dsdamp.wxs
grep -q 'ProgramMenuFolder' packaging/windows/dsdamp.wxs
grep -q 'check-release-assets.sh' .github/workflows/release.yml

gui=packaging/flatpak/org.dsdtoolbox.DsdAmp.yml
tui=packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.yml
for manifest in "$gui" "$tui"; do
    grep -q -- '--device=all' "$manifest"
    grep -q 'ReserveDevice1' "$manifest"
    grep -q -- '--socket=pulseaudio' "$manifest"
    grep -q -- '--share=network' "$manifest"
    grep -q 'no-debuginfo: true' "$manifest"
    grep -q 'strip --strip-unneeded' "$manifest"
done
grep -q 'command: dsdamp$' "$gui"
grep -q -- '--socket=wayland' "$gui"
grep -q -- '--socket=fallback-x11' "$gui"
grep -q 'command: dsdamp-cli' "$tui"
grep -q 'org.dsdtoolbox.DsdAmp' packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml
grep -q 'org.dsdtoolbox.DsdAmp.Tui' packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml
grep -q 'podman run' packaging/flatpak/build.sh
grep -q 'vol_suffix=' packaging/flatpak/build.sh
if grep -n 'vol=:' packaging/flatpak/build.sh; then
    echo "an empty volume option is invalid" >&2
    exit 1
fi
grep -q 'flatpak build "' packaging/flatpak/inside.sh
grep -q '^flatpak:' Makefile
if grep -n -- '--user' packaging/flatpak/build.sh packaging/flatpak/inside.sh; then
    echo "flatpak build must not pass --user" >&2
    exit 1
fi

ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
for meta_path in packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml; do
    meta=$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' "$meta_path")
    [[ $ver == "$meta" ]] || { echo "metainfo version $meta != Cargo.toml $ver" >&2; exit 1; }
done

if grep -n -E 'home\.arpa|/home/|192\.168\.|forgejo' \
    packaging/dsdamp.spec \
    packaging/make-srpm.sh \
    packaging/deb/build.sh \
    packaging/flatpak/build.sh \
    packaging/flatpak/inside.sh \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.yml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.yml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml \
    packaging/flatpak/org.dsdtoolbox.DsdAmp.desktop \
    packaging/dsdamp-cli.1 \
    packaging/cargo-offline.toml \
    packaging/windows/build.ps1 \
    packaging/windows/dsdamp.wxs \
    docs/packaging.md \
    docs/packaging-windows.md \
    .github/workflows/packaging.yml \
    .github/workflows/windows-packaging.yml \
    .github/workflows/release.yml \
    .github/scripts/check-release-assets.sh \
    .copr/Makefile; then
    echo "packaging text names a private path or host" >&2
    exit 1
fi
echo "ok    packaging recipes"
