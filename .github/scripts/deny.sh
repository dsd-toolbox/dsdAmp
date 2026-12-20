#!/bin/bash
# cargo-deny over the workspace, once per licence policy (cargo-deny applies one config per run):
#
#   - every library (licensed MIT OR Apache-2.0, or MIT alone for dsdamp-skin, which keeps the
#     licence of g-amp's crates it is forked from) with deny.toml, permissive only;
#   - every crate licensed GPL-3.0-or-later (the programs, dsdamp-asio) with deny-programs.toml.
#
# Each crate is its own graph root (--manifest-path of the member, no --workspace), so a GPL
# crate that a library depends on is caught by the library's run. Which config that is, and
# which licences are allowed, is .github/scripts/crate-policies.py: a new licence needs a
# decision first (AGENTS.md).
#
#     .github/scripts/deny.sh [CARGO_DENY_ARGS...]    # default: check advisories bans licenses sources
set -euo pipefail
cd "$(dirname "$0")/../.." || exit 1

checks=("$@")
[[ ${#checks[@]} -eq 0 ]] && checks=(check advisories bans licenses sources)

# name, licence, deny config, manifest. Tabs, because the licence text contains spaces.
policies=$(python3 -I .github/scripts/crate-policies.py)

failed=0
while IFS=$'\t' read -r name licence config manifest; do
    [[ -n "$name" ]] || continue
    echo "== $name ($licence): $config"
    if ! cargo-deny --log-level warn --all-features --manifest-path "$manifest" --config "$config" "${checks[@]}"; then
        failed=1
    fi
done <<< "$policies"

if [[ -f fuzz/Cargo.lock ]]; then
    echo "== fuzz targets: fuzz/deny.toml"
    (cd fuzz && cargo-deny --log-level warn --all-features --config deny.toml "${checks[@]}") || failed=1
fi

exit "$failed"
