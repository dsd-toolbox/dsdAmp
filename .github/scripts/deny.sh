#!/bin/bash
# cargo-deny over the workspace, once per licence policy (cargo-deny applies one config per run):
#
#   - every library (licensed MIT OR Apache-2.0, or MIT alone for dsdamp-skin, which keeps the
#     licence of g-amp's crates it is forked from) with deny.toml, permissive only;
#   - every crate licensed GPL-3.0-or-later (the programs, dsdamp-asio) with deny-programs.toml.
#
# Each crate is its own graph root (--manifest-path of the member, no --workspace), so a GPL
# crate that a library depends on is caught by the library's run. A member with any other
# licence fails the script: a new licence needs a decision first (AGENTS.md).
#
#     .github/scripts/deny.sh [CARGO_DENY_ARGS...]    # default: check advisories bans licenses sources
set -euo pipefail
cd "$(dirname "$0")/../.." || exit 1

checks=("$@")
[[ ${#checks[@]} -eq 0 ]] && checks=(check advisories bans licenses sources)

members=$(cargo metadata --format-version 1 --no-deps --locked | python3 -I -c '
import json, os, sys
meta = json.load(sys.stdin)
root = meta["workspace_root"]
for p in meta["packages"]:
    print(p["license"] or "", os.path.relpath(p["manifest_path"], root), p["name"], sep="\t")
')

failed=0
while IFS=$'\t' read -r licence manifest name; do
    case "$licence" in
        "MIT OR Apache-2.0" | "MIT") config=deny.toml ;;
        "GPL-3.0-or-later") config=deny-programs.toml ;;
        *) echo "::error::$name has licence '$licence'; only MIT OR Apache-2.0, MIT and GPL-3.0-or-later are allowed"
           failed=1; continue ;;
    esac
    echo "== $name ($licence): $config"
    if ! cargo-deny --log-level warn --all-features --manifest-path "$manifest" --config "$config" "${checks[@]}"; then
        failed=1
    fi
done <<< "$members"

if [[ -f fuzz/Cargo.lock ]]; then
    echo "== fuzz targets: fuzz/deny.toml"
    (cd fuzz && cargo-deny --log-level warn --all-features --config deny.toml "${checks[@]}") || failed=1
fi

exit "$failed"
