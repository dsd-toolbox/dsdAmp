#!/bin/bash
# cargo-deny for a CI job that runs in a UBI container: the static release binary, pinned by
# version and SHA-256 (in place of the cargo-deny action, which runs it in an Alpine container
# image). Run as root after the checkout; it puts cargo-deny on the PATH of the job's later
# steps. The pin lives here because ci.yml (every change) and deny.yml (weekly) both use it.
#
#     .github/scripts/deny-setup.sh
set -euo pipefail

version=0.20.2
sha256=9f12ed4c49936e09b48bf862b595cde2fe64fcbd9d74dfacac6131ca824c8d5f

name=cargo-deny-$version-x86_64-unknown-linux-musl
dir=${RUNNER_TEMP:?}
curl -sSfL --proto =https --tlsv1.2 -o "$dir/$name.tar.gz" \
    "https://github.com/EmbarkStudios/cargo-deny/releases/download/$version/$name.tar.gz"
echo "$sha256  $dir/$name.tar.gz" | sha256sum -c
tar -C "$dir" -xzf "$dir/$name.tar.gz"
echo "$dir/$name" >> "${GITHUB_PATH:?}"
git config --global --add safe.directory "${GITHUB_WORKSPACE:?}"
