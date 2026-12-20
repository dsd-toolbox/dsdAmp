#!/bin/bash
# Binary .deb of dsdamp and dsdamp-cli. Needs Rust >= 1.85, gcc, g++, cmake, make,
# pkg-config, ALSA headers and dpkg-deb. Ubuntu 24.04's rustc package is older
# than 1.85, so install a newer Rust first. This is not a Debian archive
# source package. Writes packaging/dist/dsdamp_<version>-1_<arch>.deb.
# Does not publish anything.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || {
    echo "deb/build.sh: version '$version'" >&2
    exit 1
}
debversion=${version/-/\~}

rustc_line=$(rustc --version)
rustc_mm=$(printf '%s\n' "$rustc_line" | sed -n 's/^rustc \([0-9][0-9]*\)\.\([0-9][0-9]*\).*/\1 \2/p')
read -r major minor <<< "$rustc_mm"
if [[ -z ${major:-} || $major -lt 1 || ( $major -eq 1 && $minor -lt 85 ) ]]; then
    echo "deb/build.sh: rustc >= 1.85 required, found $rustc_line" >&2
    exit 1
fi
command -v dpkg-deb >/dev/null || { echo "deb/build.sh: dpkg-deb is not installed" >&2; exit 1; }

if command -v dpkg >/dev/null; then
    arch=$(dpkg --print-architecture)
else
    case $(uname -m) in
        x86_64) arch=amd64 ;;
        aarch64) arch=arm64 ;;
        *) echo "deb/build.sh: unknown architecture $(uname -m)" >&2; exit 1 ;;
    esac
fi

jobs=$(nproc)
[[ $jobs -gt 16 ]] && jobs=16
export CARGO_BUILD_JOBS=$jobs

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
src=$work/src
mkdir -p "$src"
tar -C "$root" \
    --exclude .git \
    --exclude target \
    --exclude packaging/dist \
    --exclude vendor \
    --exclude .flatpak-builder \
    --exclude fuzz/target \
    --exclude fuzz/artifacts \
    --exclude fuzz/corpus \
    -cf - . | tar -C "$src" -xf -
(cd "$src" && nice -n 15 cargo vendor --locked --versioned-dirs vendor > /dev/null)
mkdir -p "$src/.cargo"
cp "$root/packaging/cargo-offline.toml" "$src/.cargo/config.toml"

if [[ -n ${CARGO_TARGET_DIR:-} ]]; then
    td=$CARGO_TARGET_DIR
else
    td=$src/target
fi
unset CARGO_TARGET_DIR || true
(cd "$src" && nice -n 15 cargo build --release --offline --locked -p dsdamp-cli -p dsdamp --target-dir "$td")
gui_bin=$td/release/dsdamp
cli_bin=$td/release/dsdamp-cli
[[ -x $gui_bin ]] || { echo "deb/build.sh: missing $gui_bin" >&2; exit 1; }
[[ -x $cli_bin ]] || { echo "deb/build.sh: missing $cli_bin" >&2; exit 1; }
"$gui_bin" --version | grep -qx "dsdamp $version"
"$cli_bin" --version | grep -qx "dsdamp-cli $version"
if command -v strip >/dev/null; then
    strip --strip-unneeded "$gui_bin" "$cli_bin"
fi

depends='libasound2t64 | libasound2'
if command -v dpkg-shlibdeps >/dev/null; then
    if dep_line=$(dpkg-shlibdeps -O "$gui_bin" "$cli_bin" 2>/dev/null); then
        depends=${dep_line#shlibs:Depends=}
    fi
fi

pkg=$work/pkg
mkdir -p "$pkg/DEBIAN" "$pkg/usr/bin" "$pkg/usr/share/applications" \
    "$pkg/usr/share/icons/hicolor/scalable/apps" "$pkg/usr/share/man/man1" \
    "$pkg/usr/share/metainfo" "$pkg/usr/share/doc/dsdamp"
install -m 0755 "$gui_bin" "$pkg/usr/bin/dsdamp"
install -m 0755 "$cli_bin" "$pkg/usr/bin/dsdamp-cli"
gzip -n -9 -c "$root/packaging/dsdamp-cli.1" > "$pkg/usr/share/man/man1/dsdamp-cli.1.gz"
install -m 0644 "$root/packaging/flatpak/org.dsdtoolbox.DsdAmp.desktop" \
    "$pkg/usr/share/applications/org.dsdtoolbox.DsdAmp.desktop"
install -m 0644 "$root/packaging/flatpak/org.dsdtoolbox.DsdAmp.svg" \
    "$pkg/usr/share/icons/hicolor/scalable/apps/org.dsdtoolbox.DsdAmp.svg"
install -m 0644 "$root/packaging/flatpak/org.dsdtoolbox.DsdAmp.metainfo.xml" \
    "$pkg/usr/share/metainfo/org.dsdtoolbox.DsdAmp.metainfo.xml"
install -m 0644 "$root/packaging/flatpak/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml" \
    "$pkg/usr/share/metainfo/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml"
install -m 0644 "$root/README.md" "$root/CHANGELOG.md" "$root/COPYING" "$pkg/usr/share/doc/dsdamp/"
cat > "$pkg/usr/share/doc/dsdamp/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: dsdamp
Source: https://github.com/dsd-toolbox/dsdamp

Files: *
Copyright: 2026 dsdamp contributors
License: GPL-3.0-or-later
 The programs dsdamp and dsdamp-cli are GPL-3.0-or-later. A copy is
 installed as /usr/share/doc/dsdamp/COPYING.
 The binaries are statically linked with crates under their own permissive
 licences, listed in the source tree's Cargo.lock.
EOF

if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$pkg/usr/share/applications/org.dsdtoolbox.DsdAmp.desktop"
fi
if command -v appstream-util >/dev/null; then
    appstream-util validate-relax --nonet "$pkg/usr/share/metainfo/org.dsdtoolbox.DsdAmp.metainfo.xml"
    appstream-util validate-relax --nonet "$pkg/usr/share/metainfo/org.dsdtoolbox.DsdAmp.Tui.metainfo.xml"
fi

size=$(du -sk "$pkg/usr" | cut -f1)
cat > "$pkg/DEBIAN/control" <<EOF
Package: dsdamp
Version: ${debversion}-1
Architecture: ${arch}
Maintainer: aclater <105859+aclater@users.noreply.github.com>
Section: sound
Priority: optional
Installed-Size: ${size}
Depends: ${depends}
Recommends: hicolor-icon-theme, libwayland-client0, libxkbcommon0, libx11-6, libxcb1, libx11-xcb1, libxkbcommon-x11-0
Homepage: https://github.com/dsd-toolbox/dsdamp
Description: Play DSD and PCM files in a skinned window or from the terminal
 Provides the skinned window (dsdamp) and the terminal program (dsdamp-cli).
 Plays DSF, DFF, WAV and FLAC files through the system output or a network
 speaker. DSD is converted to PCM for these outputs, and the programs say so.
 This is a pre-release package.
EOF

(cd "$pkg" && find usr -type f -print0 | sort -z | xargs -0 md5sum) > "$pkg/DEBIAN/md5sums"
mkdir -p "$root/packaging/dist"
out=$root/packaging/dist/dsdamp_${debversion}-1_${arch}.deb
dpkg-deb --root-owner-group -Zxz --build "$pkg" "$out"
dpkg-deb -I "$out"
contents=$(dpkg-deb -c "$out")
printf '%s\n' "$contents"
printf '%s\n' "$contents" | grep -q ' \./usr/bin/dsdamp$'
printf '%s\n' "$contents" | grep -q ' \./usr/bin/dsdamp-cli$'
printf '%s\n' "$contents" | grep -q ' \./usr/share/applications/org\.dsdtoolbox\.DsdAmp\.desktop$'
printf '%s\n' "$contents" | grep -q ' \./usr/share/icons/hicolor/scalable/apps/org\.dsdtoolbox\.DsdAmp\.svg$'
printf '%s\n' "$contents" | grep -q ' \./usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.metainfo\.xml$'
printf '%s\n' "$contents" | grep -q ' \./usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.Tui\.metainfo\.xml$'
ls -l "$out"
