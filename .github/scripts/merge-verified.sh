#!/bin/bash
# Did the merge queue already test this exact commit? Writes `verified=true|false` to
# $GITHUB_OUTPUT (stdout when unset). True only when EVENT is `push` and a completed, successful
# run of this workflow with event `merge_group` for SHA exists. A pull request, the queue's own
# run, no run, a failed or running one, an unreadable answer and any API error are all false:
# false means the scarce-runner tests run, so this fails closed.
#
#     GH_REPO=owner/repo GH_TOKEN=... EVENT=push SHA=<commit> .github/scripts/merge-verified.sh
# MERGE_RUNS_JSON replaces the API call (used by merge-verified-test.sh).
set -uo pipefail

event=${EVENT:?}
sha=${SHA:?}
verified=false

if [[ "$event" == push && "$sha" =~ ^[0-9a-f]{40}$ ]]; then
    if [[ -n "${MERGE_RUNS_JSON:-}" ]]; then
        runs=$MERGE_RUNS_JSON
    else
        runs=$(gh api "repos/${GH_REPO:?}/actions/workflows/ci.yml/runs?event=merge_group&head_sha=$sha&per_page=50" 2>/dev/null) || runs=''
    fi
    if jq -e --arg sha "$sha" '[.workflow_runs[]?
            | select(.event == "merge_group" and .head_sha == $sha and .status == "completed"
                     and .conclusion == "success" and (.path | endswith("/ci.yml")))] | length > 0' \
            <<< "$runs" > /dev/null 2>&1; then
        verified=true
    fi
fi

echo "merge queue verdict for $sha on $event: verified=$verified"
echo "verified=$verified" >> "${GITHUB_OUTPUT:-/dev/stdout}"
exit 0
