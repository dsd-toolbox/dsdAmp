#!/bin/bash
# Runs inside the Fedora container started by build.sh. Not for the host.
set -euo pipefail

dnf -y -q --setopt=install_weak_deps=False install flatpak flatpak-builder ca-certificates
flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo

build_one() {
    local app=$1
    local bin=$2
    local manifest=/src/packaging/flatpak/${app}.yml
    local build=/tmp/flatpak-build-${app}
    local repo=/tmp/flatpak-repo-${app}
    local ver=/tmp/version-${app}.txt
    nice -n 15 flatpak-builder \
        --disable-rofiles-fuse \
        --force-clean \
        --jobs=16 \
        --install-deps-from=flathub \
        --repo="$repo" \
        "$build" \
        "$manifest"
    # Context keys in the build metadata, not the manifest's finish-args.
    grep -q 'devices=all' "$build/metadata"
    grep -F -q 'org.freedesktop.ReserveDevice1.*=own' "$build/metadata"
    grep -E -q 'shared=.*network' "$build/metadata"
    grep -E -q 'sockets=.*pulseaudio' "$build/metadata"
    # The GUI opens a window without arguments; --version prints and exits for both.
    flatpak build "$build" "$bin" --version | tee "$ver"
    if [[ $bin != dsdamp-cli ]]; then
        grep -E -q 'sockets=.*x11' "$build/metadata"
        ! grep -E -q 'sockets=.*wayland' "$build/metadata"
        ! grep -E -q 'sockets=.*fallback-x11' "$build/metadata"
    fi
    grep -q "$bin" "$ver"
    flatpak build-bundle "$repo" "/out/${app}.flatpak" "$app"
}

build_one org.dsdtoolbox.DsdAmp dsdamp
build_one org.dsdtoolbox.DsdAmp.Tui dsdamp-cli
