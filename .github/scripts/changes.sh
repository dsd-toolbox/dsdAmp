#!/bin/bash
# Whether a change needs the code checks: prints `code=true` or `code=false` to $GITHUB_OUTPUT
# (stdout outside Actions). A pull request that touches only documentation (Markdown files,
# docs/, the licence texts, NOTICE, CITATION.cff) gives `code=false`, and the build, test, MSRV,
# cargo-deny and CodeQL jobs skip; skipped jobs and steps count as passing for the required
# checks. Everything else, workflows included, gives `code=true`, and so does any event other
# than a pull request, or a diff that cannot be read. A moved file counts for both its old and its
# new path (--no-renames; by default git names only the new one), so code moved into docs/ is a
# code change. Self-test: changes-test.sh.
#
#     EVENT=pull_request BASE_SHA=... HEAD_SHA=... .github/scripts/changes.sh
set -uo pipefail

out=${GITHUB_OUTPUT:-/dev/stdout}
docs='^(docs/.*|.*\.md|LICENSES/.*|LICENSE-[A-Z]+|COPYING|NOTICE|CITATION\.cff)$'

decide() {
    [[ "${EVENT:-}" == pull_request ]] || { echo true; return; }
    local files
    files=$(git diff --no-renames --name-only "${BASE_SHA:?}...${HEAD_SHA:?}") || { echo true; return; }
    [[ -n "$files" ]] || { echo true; return; }
    if grep -qvE "$docs" <<< "$files"; then echo true; else echo false; fi
}

code=$(decide)
echo "code=$code" >> "$out"

# Which crates a pull request touches that parse outside input, hold unsafe code or FFI, or run
# threads: prints `fuzz=<JSON array of crate names>`, `miri=true|false` and `asan=true|false`.
# Anything that can change what they build with (Cargo.lock, fuzz/, the toolchain pin, the
# workflows and CI scripts) selects every crate. Other events select none: the long tier covers
# pushes to main.
# JSON matrix entries for the crates given, each as {"crate":..,"shard":"i/n"}: netout has ten
# fuzz targets, so it runs as four parallel shards; the others as one.
shards() {
    local c n i sep='' json='['
    for c in "$@"; do
        n=1; [[ "$c" == netout ]] && n=4
        for ((i = 1; i <= n; i++)); do json+="$sep{\"crate\":\"$c\",\"shard\":\"$i/$n\"}"; sep=,; done
    done
    echo "$json]"
}

deep() {
    local all
    all=$(shards engine control netout net sink skin)
    if [[ "${EVENT:-}" != pull_request ]]; then echo "[] false false"; return; fi
    local files
    files=$(git diff --no-renames --name-only "${BASE_SHA:?}...${HEAD_SHA:?}") || { echo "$all true true"; return; }
    if grep -qE '^(Cargo\.lock|Cargo\.toml|fuzz/|rust-toolchain.*|\.github/(workflows|scripts)/)' <<< "$files"; then
        echo "$all true true"; return
    fi
    local crates=() c
    for c in engine control netout net sink skin; do
        grep -qE "^crates/dsdamp-$c/" <<< "$files" && crates+=("$c")
    done
    local json
    json=$([[ ${#crates[@]} -gt 0 ]] && shards "${crates[@]}" || echo '[]')
    local miri=false asan=false
    grep -qE '^crates/dsdamp-(sink|engine|control)/' <<< "$files" && miri=true
    grep -qE '^crates/dsdamp-netout/' <<< "$files" && asan=true
    echo "$json $miri $asan"
}
read -r fuzz miri asan <<< "$(deep)"
{ echo "fuzz=$fuzz"; echo "miri=$miri"; echo "asan=$asan"; } >> "$out"
echo "deep checks: fuzz=$fuzz miri=$miri asan=$asan"
[[ "$code" == true ]] || echo "Documentation only: the code checks are skipped."
