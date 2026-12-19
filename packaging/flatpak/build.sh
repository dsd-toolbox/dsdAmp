#!/bin/bash
# Build the Flatpak bundle. Needs flatpak, flatpak-builder, a Flathub remote,
# and network (the SDK, the Rust extension, and the crates). Writes
# packaging/dist/org.dsdtoolbox.DsdAmp.flatpak. Does not publish anything.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
app=org.dsdtoolbox.DsdAmp
manifest=$here/org.dsdtoolbox.DsdAmp.yml
dist=$root/packaging/dist
mkdir -p "$dist"

# A clean tree, so a local target directory is not copied into the sandbox.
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
# `src` is beside this copy of the manifest, so the path stays relative.
sed 's|path: ../..|path: src|' "$manifest" > "$work/$app.yml"

user_flag=()
if flatpak info --user org.freedesktop.Sdk//26.08 >/dev/null 2>&1; then
    user_flag=(--user)
elif ! flatpak info org.freedesktop.Sdk//26.08 >/dev/null 2>&1; then
    user_flag=(--user)
fi

remote=
if flatpak remotes --columns=name | grep -qx flathub; then
    remote=flathub
else
    while read -r name; do
        [[ -n $name ]] || continue
        if flatpak remote-info "$name" org.freedesktop.Sdk//26.08 >/dev/null 2>&1; then
            remote=$name
            break
        fi
    done < <(flatpak remotes --columns=name)
fi

args=(--disable-rofiles-fuse --force-clean --jobs=16 --state-dir="$dist/flatpak-builder-state" --repo="$dist/flatpak-repo")
if [[ ${#user_flag[@]} -gt 0 ]]; then
    args+=("${user_flag[@]}")
fi
if [[ -n $remote ]]; then
    args+=(--install-deps-from="$remote")
fi

nice -n 15 flatpak-builder "${args[@]}" "$dist/flatpak-build" "$work/$app.yml"
grep -q 'devices=all' "$dist/flatpak-build/metadata"
grep -F -q 'org.freedesktop.ReserveDevice1.*=own' "$dist/flatpak-build/metadata"
flatpak_cmd=(flatpak)
if [[ ${#user_flag[@]} -gt 0 ]]; then
    flatpak_cmd+=("${user_flag[@]}")
fi
"${flatpak_cmd[@]}" build "$dist/flatpak-build" dsdamp-cli --version
flatpak build-bundle "$dist/flatpak-repo" "$dist/$app.flatpak" "$app"
ls -l "$dist/$app.flatpak"
