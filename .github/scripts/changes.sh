#!/bin/bash
# Whether a change needs the code checks: prints `code=true` or `code=false` to $GITHUB_OUTPUT
# (stdout outside Actions). A pull request that touches only documentation (Markdown files,
# docs/, the licence texts, NOTICE, CITATION.cff) gives `code=false`, and the build, test, MSRV,
# cargo-deny and CodeQL jobs skip; skipped jobs and steps count as passing for the required
# checks. Everything else, workflows included, gives `code=true`, and so does any event other
# than a pull request, or a diff that cannot be read.
#
#     EVENT=pull_request BASE_SHA=... HEAD_SHA=... .github/scripts/changes.sh
set -uo pipefail

out=${GITHUB_OUTPUT:-/dev/stdout}
docs='^(docs/.*|.*\.md|LICENSES/.*|LICENSE-[A-Z]+|COPYING|NOTICE|CITATION\.cff)$'

decide() {
    [[ "${EVENT:-}" == pull_request ]] || { echo true; return; }
    local files
    files=$(git diff --name-only "${BASE_SHA:?}...${HEAD_SHA:?}") || { echo true; return; }
    [[ -n "$files" ]] || { echo true; return; }
    if grep -qvE "$docs" <<< "$files"; then echo true; else echo false; fi
}

code=$(decide)
echo "code=$code" >> "$out"
[[ "$code" == true ]] || echo "Documentation only: the code checks are skipped."
