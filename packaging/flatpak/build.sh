#!/bin/bash
# Build the GUI and terminal Flatpak bundles. The host needs podman and nothing
# else: flatpak-builder, the Freedesktop runtimes and the Flathub remote are
# set up inside a Fedora container. Bundles are written to out/flatpak/.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
# Fedora 44, the same digest as the CI workflows (AGENTS.md).
image=registry.fedoraproject.org/fedora@sha256:a72f477f7aab1348dfba1ecfee1662f55e7ffe1de50ca48f25d5ea2dd69c06ac
out=$root/out/flatpak

if ! command -v podman >/dev/null 2>&1; then
    echo "podman is required" >&2
    exit 1
fi

mkdir -p "$out"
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
    --exclude fuzz/coverage \
    --exclude out \
    -cf - . | tar -C "$src" -xf -

# flatpak-builder runs bubblewrap, which needs mounts a normal container cannot
# make, so this container is privileged. The host does not need flatpak.
# :z and label=disable are for SELinux. Podman rejects them when SELinux is off.
# The suffix stays empty in that case: a trailing colon is an empty option.
selinux=()
vol_suffix=
if command -v getenforce >/dev/null 2>&1 && [[ $(getenforce) != Disabled ]]; then
    selinux=(--security-opt label=disable)
    vol_suffix=:z
fi
nice -n 15 podman run --rm \
    --privileged \
    --network host \
    "${selinux[@]}" \
    -v "$src:/src${vol_suffix}" \
    -v "$out:/out${vol_suffix}" \
    "$image" \
    bash /src/packaging/flatpak/inside.sh

test -f "$out/org.dsdtoolbox.DsdAmp.flatpak"
test -f "$out/org.dsdtoolbox.DsdAmp.Tui.flatpak"
ls -l "$out"/*.flatpak
