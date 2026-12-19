#!/bin/bash
# The checks a change must pass before it is pushed: `make check`. Quiet when green (one
# line per step); the full output of the step that fails; non-zero exit on any failure.
# CI's lint job calls this, so the two cannot drift. Heavy checks (the tests on every
# platform, MSRV, cargo-deny, CodeQL, zizmor; later fuzzing, sanitizers and Miri) stay CI jobs.
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1

export CARGO_TERM_COLOR=never
export RUSTDOCFLAGS="-D warnings"

log=$(mktemp)
trap 'rm -f "$log" "$log.doc"' EXIT
failed=0

step() {
    local name=$1; shift
    if "$@" >"$log" 2>&1; then
        echo "ok    $name"
    else
        echo "FAIL  $name"
        cat "$log"
        failed=1
        return 1
    fi
}

doc_no_warnings() {
    cargo doc --workspace --no-deps --locked 2>&1 | tee "$log.doc"
    local rc=${PIPESTATUS[0]}
    ! grep -q '^warning' "$log.doc" && [[ $rc -eq 0 ]]
}

scripts_parse() {
    local f
    for f in .github/scripts/*.sh; do bash -n "$f" || return 1; done
}

# Each crate states one of the allowed licences (AGENTS.md, "Licence boundary").
licences() {
    cargo metadata --format-version 1 --no-deps --locked | python3 -I -c '
import json, sys
bad = [p["name"] for p in json.load(sys.stdin)["packages"]
       if p["license"] not in ("MIT OR Apache-2.0", "MIT", "GPL-3.0-or-later")]
if bad:
    sys.exit("crates with another licence: " + ", ".join(bad))
'
}

step "cargo fmt"           cargo fmt --all --check
step "cargo clippy"        cargo clippy --workspace --all-targets --locked -- -D warnings
step "cargo doc"           doc_no_warnings
step "crate licences"      licences
step "shell scripts parse" scripts_parse
step "packaging recipes"   packaging/lint-recipes.sh
step "unit tests"          cargo test --workspace --lib --bins --locked

if [[ $failed -ne 0 ]]; then echo "make check: FAILED"; exit 1; fi
echo "make check: all green"
