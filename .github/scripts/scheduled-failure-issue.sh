#!/bin/bash
# Opens one issue per failing scheduled workflow, or comments on the open one. Reads RUN_ID
# (the failed run), GH_REPO and GH_TOKEN. The issue is titled "Scheduled run failing: <workflow>";
# a new failure while it is open adds a comment, so there is never a second issue for the same
# workflow. Nothing from the run is trusted beyond its name, event, date, commit and link, which
# GitHub assigns; they only go into the issue text.
set -euo pipefail

run_id=${RUN_ID:?}
[[ "$run_id" =~ ^[0-9]+$ ]] || { echo "::error::RUN_ID is not a number"; exit 1; }

run=$(gh api "repos/$GH_REPO/actions/runs/$run_id")
name=$(jq -r '.name' <<< "$run")
event=$(jq -r '.event' <<< "$run")
conclusion=$(jq -r '.conclusion' <<< "$run")
url=$(jq -r '.html_url' <<< "$run")
sha=$(jq -r '.head_sha[0:12]' <<< "$run")
when=$(jq -r '.created_at' <<< "$run")

if [[ "$event" != schedule || "$conclusion" != failure ]]; then
    echo "run $run_id is $event/$conclusion, not a failed scheduled run: nothing to report"
    exit 0
fi

title="Scheduled run failing: $name"
existing=$(gh issue list --state open --search "\"$title\" in:title" --json number,title \
    | jq -r --arg t "$title" '[.[] | select(.title == $t)] | sort_by(.number) | .[0].number // empty')

if [[ -n "$existing" ]]; then
    gh issue comment "$existing" --body "Failed again: $url (commit $sha, $when)."
    echo "commented on #$existing"
else
    gh issue create --title "$title" --label bug --body "The scheduled workflow \`$name\` failed: $url (commit $sha, $when).

This issue is opened by \`.github/workflows/scheduled-failure-issue.yml\`. Each further failure adds a comment here; close the issue when the workflow is green again."
    echo "opened an issue"
fi
