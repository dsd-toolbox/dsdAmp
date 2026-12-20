#!/bin/bash
# List each built release package in DIR and fail if dsdamp or dsdamp-cli
# (or the Linux desktop entry, icon and metainfo files) is missing.
# Needs rpm, dpkg-deb, python3, msiinfo (msitools), flatpak and ostree.
set -euo pipefail

dir=${1:-assets}
[[ -d $dir ]] || { echo "check-release-assets.sh: missing directory $dir" >&2; exit 1; }

fail=0
need_file() {
    local label=$1
    local listing=$2
    local pattern=$3
    if ! printf '%s\n' "$listing" | grep -Eq "$pattern"; then
        echo "::error::$label is missing entry matching $pattern" >&2
        fail=1
    fi
}

shopt -s nullglob

rpms=()
for f in "$dir"/*.rpm; do
    [[ $f == *.src.rpm ]] && continue
    rpms+=("$f")
done
if [[ ${#rpms[@]} -eq 0 ]]; then
    echo "::error::no binary RPM found in $dir" >&2
    fail=1
fi
for f in "${rpms[@]}"; do
    echo "=== RPM: $(basename "$f") ==="
    listing=$(rpm -qpl "$f")
    printf '%s\n' "$listing"
    need_file "$f" "$listing" '^/usr/bin/dsdamp$'
    need_file "$f" "$listing" '^/usr/bin/dsdamp-cli$'
    need_file "$f" "$listing" '^/usr/share/applications/org\.dsdtoolbox\.DsdAmp\.desktop$'
    need_file "$f" "$listing" '^/usr/share/icons/hicolor/scalable/apps/org\.dsdtoolbox\.DsdAmp\.svg$'
    need_file "$f" "$listing" '^/usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.metainfo\.xml$'
    need_file "$f" "$listing" '^/usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.Tui\.metainfo\.xml$'
done

debs=("$dir"/*.deb)
if [[ ${#debs[@]} -eq 0 ]]; then
    echo "::error::no .deb found in $dir" >&2
    fail=1
fi
for f in "${debs[@]}"; do
    echo "=== DEB: $(basename "$f") ==="
    listing=$(dpkg-deb -c "$f")
    printf '%s\n' "$listing"
    need_file "$f" "$listing" ' \./usr/bin/dsdamp$'
    need_file "$f" "$listing" ' \./usr/bin/dsdamp-cli$'
    need_file "$f" "$listing" ' \./usr/share/applications/org\.dsdtoolbox\.DsdAmp\.desktop$'
    need_file "$f" "$listing" ' \./usr/share/icons/hicolor/scalable/apps/org\.dsdtoolbox\.DsdAmp\.svg$'
    need_file "$f" "$listing" ' \./usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.metainfo\.xml$'
    need_file "$f" "$listing" ' \./usr/share/metainfo/org\.dsdtoolbox\.DsdAmp\.Tui\.metainfo\.xml$'
done

msis=("$dir"/*.msi)
if [[ ${#msis[@]} -eq 0 ]]; then
    echo "::error::no .msi found in $dir" >&2
    fail=1
fi
for f in "${msis[@]}"; do
    echo "=== MSI: $(basename "$f") ==="
    table=$(msiinfo export "$f" File)
    printf '%s\n' "$table"
    if ! python3 - "$f" "$table" <<'PY'; then
import sys
label, table = sys.argv[1], sys.argv[2]
rows = table.splitlines()[3:]
names = {row.split("\t")[2].split("|")[-1] for row in rows if len(row.split("\t")) >= 3}
missing = [n for n in ("dsdamp.exe", "dsdamp-cli.exe") if n not in names]
if missing:
    print(f"::error::{label} is missing {', '.join(missing)}", file=sys.stderr)
    sys.exit(1)
PY
        fail=1
    fi
done

zips=("$dir"/*.zip)
if [[ ${#zips[@]} -eq 0 ]]; then
    echo "::error::no .zip found in $dir" >&2
    fail=1
fi
for f in "${zips[@]}"; do
    echo "=== ZIP: $(basename "$f") ==="
    python3 -m zipfile -l "$f"
    if ! python3 - "$f" <<'PY'; then
import sys, zipfile
path = sys.argv[1]
with zipfile.ZipFile(path) as zf:
    names = set(zf.namelist())
missing = [n for n in ("dsdamp.exe", "dsdamp-cli.exe") if n not in names]
if missing:
    print(f"::error::{path} is missing {', '.join(missing)}", file=sys.stderr)
    sys.exit(1)
PY
        fail=1
    fi
done

check_flatpak() {
    local path=$1
    local expected_bin=$2
    if [[ ! -f $path ]]; then
        echo "::error::missing Flatpak bundle $path" >&2
        fail=1
        return
    fi
    echo "=== FLATPAK: $(basename "$path") ==="
    local repo
    repo=$(mktemp -d)
    ostree init --mode=archive-z2 --repo="$repo"
    flatpak build-import-bundle --no-update-summary "$repo" "$path"
    local ref
    ref=$(ostree refs --repo="$repo" | head -n 1)
    local listing
    listing=$(ostree ls --repo="$repo" "$ref" /files/bin)
    printf '%s\n' "$listing"
    need_file "$path" "$listing" "/files/bin/${expected_bin}$"
    rm -rf "$repo"
}

check_flatpak "$dir/org.dsdtoolbox.DsdAmp.flatpak" dsdamp
check_flatpak "$dir/org.dsdtoolbox.DsdAmp.Tui.flatpak" dsdamp-cli

if [[ $fail -ne 0 ]]; then
    echo "check-release-assets.sh: FAILED" >&2
    exit 1
fi
echo "ok    all release packages contain the expected programs"
