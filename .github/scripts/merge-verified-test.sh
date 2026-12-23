#!/bin/bash
# Self-test of merge-verified.sh: true only for a push whose SHA has a green merge_group run.
set -uo pipefail
script=$(dirname "$0")/merge-verified.sh
fail=0
sha=44ba20a4386f91cc48e8223e588b1490f1231dba
other=f2712f6eeba553010b91262293bfc4657393b723
# expect <true|false> <event> <sha> <runs json>
expect() {
    local want=$1 event=$2 s=$3 json=$4 got
    got=$(GITHUB_OUTPUT=/dev/stdout GH_REPO=x/y EVENT="$event" SHA="$s" MERGE_RUNS_JSON="$json" "$script" | grep '^verified=')
    [[ "$got" == "verified=$want" ]] || { echo "FAIL: wanted $want, got $got: $event $s $json"; fail=1; }
}
run() { echo "{\"workflow_runs\":[{\"event\":\"$1\",\"head_sha\":\"$2\",\"status\":\"$3\",\"conclusion\":$4,\"path\":\".github/workflows/ci.yml\"}]}"; }
expect true  push $sha "$(run merge_group $sha completed '"success"')"
expect false push $sha "$(run merge_group $sha completed '"failure"')"
expect false push $sha "$(run merge_group $sha completed '"cancelled"')"
expect false push $sha "$(run merge_group $sha in_progress null)"
expect false push $sha "$(run merge_group $other completed '"success"')"      # another commit
expect false push $sha "$(run push $sha completed '"success"')"               # not the queue's run
expect false push $sha '{"workflow_runs":[]}'
expect false push $sha ''                                                      # API error
expect false push $sha 'not json'
expect false push $sha '{"workflow_runs":[{"event":"merge_group","head_sha":"'$sha'","status":"completed","conclusion":"success","path":".github/workflows/other.yml"}]}'
expect false merge_group $sha "$(run merge_group $sha completed '"success"')" # the queue's own run
expect false pull_request $sha "$(run merge_group $sha completed '"success"')"
expect false push abc "$(run merge_group abc completed '"success"')"           # not a full SHA
[[ $fail == 0 ]] && echo "merge-verified self-test: all cases behave"
exit $fail
