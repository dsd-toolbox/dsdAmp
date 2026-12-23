#!/bin/bash
# Self-test of ci-ok.sh: the verdict must be red for a failed job, a cancelled job, a skip with
# no reason, a skip when `changes` failed, and an unknown job; green for the legitimate skips.
set -uo pipefail
script=$(dirname "$0")/ci-ok.sh
fail=0
# expect <green|red> <event> <needs json>
expect() {
    local want=$1 event=$2 json=$3 got=green
    NEEDS_JSON="$json" EVENT="$event" "$script" > /dev/null 2>&1 || got=red
    [[ "$got" == "$want" ]] || { echo "FAIL: wanted $want, got $got: $event $json"; fail=1; }
}
chg='"changes":{"result":"success","outputs":{"code":"true","fuzz":"[]","miri":"false","asan":"false"}}'
ok='"result":"success"'
base="\"zizmor\":{$ok},\"lint\":{$ok},\"deny\":{$ok}"
expect green pull_request "{$chg,$base,\"fuzz-affected\":{\"result\":\"skipped\"},\"miri-affected\":{\"result\":\"skipped\"},\"changelog\":{$ok}}"
expect red   pull_request "{$chg,$base,\"msrv\":{\"result\":\"failure\"}}"
expect red   pull_request "{$chg,$base,\"msrv\":{\"result\":\"cancelled\"}}"
expect red   pull_request "{$chg,$base,\"msrv\":{\"result\":\"skipped\"}}"            # code=true: no reason to skip
expect red   pull_request "{$chg,$base,\"fuzz-affected\":{\"result\":\"skipped\"},\"zizmor-x\":{\"result\":\"skipped\"}}"
expect red   pull_request "{$chg,\"zizmor\":{\"result\":\"skipped\"}}"                 # never skipped
expect red   pull_request '{"changes":{"result":"failure","outputs":{}},"lint":{"result":"skipped"}}'
expect green pull_request '{"changes":{"result":"success","outputs":{"code":"false","fuzz":"[]","miri":"false","asan":"false"}},"lint":{"result":"skipped"},"msrv":{"result":"skipped"},"zizmor":{"result":"success"}}'
expect red   pull_request '{"changes":{"result":"success","outputs":{}},"lint":{"result":"skipped"}}'   # no explicit output
expect red   merge_group "{$chg,$base,\"test-other\":{\"result\":\"skipped\"}}"
expect green merge_group "{$chg,$base,\"test-other\":{$ok},\"dependency-review\":{\"result\":\"skipped\"},\"fuzz-affected\":{\"result\":\"skipped\"}}"
# A macOS job GitHub never started (no runner, no step) stays red and says why; a test failure
# does not get that message. Attempts 2 and 3 are skipped when attempt 1 never ran.
needs_failed="{$chg,$base,\"test-macos\":{\"result\":\"failure\"}}"
att() { echo "{\"name\":\"macOS tests, attempt $1\",\"conclusion\":\"$2\",\"runner_name\":\"$3\",\"steps\":$4}"; }
step='[{"name":"Tests (debug)"}]'
unstarted="{\"jobs\":[$(att 1 cancelled '' '[]'),$(att 2 cancelled '' '[]'),$(att 3 skipped '' '[]')]}"
ran="{\"jobs\":[$(att 1 cancelled '' '[]'),$(att 2 failure 'Mac 7' "$step")]}"
none='{"jobs":[]}'
verdict() { NEEDS_JSON="$needs_failed" EVENT=push JOBS_JSON="$1" "$script" 2>&1; }
out=$(verdict "$unstarted"); rc=$?
[[ $rc == 1 && "$out" == *"GitHub had no Mac runner"* ]] || { echo "FAIL: never-started macOS: rc=$rc $out"; fail=1; }
out=$(verdict "$ran"); rc=$?
[[ $rc == 1 && "$out" != *"no Mac runner"* && "$out" == *"RED      test-macos (failure)"* ]] || { echo "FAIL: macOS that ran: rc=$rc $out"; fail=1; }
for j in "$none" ''; do
    out=$(verdict "$j"); rc=$?
    [[ $rc == 1 && "$out" != *"no Mac runner"* ]] || { echo "FAIL: no job data: rc=$rc $out"; fail=1; }
done
# merge-verified: skipped only on a pull request.
expect green pull_request "{$chg,$base,\"merge-verified\":{\"result\":\"skipped\"}}"
expect red   push "{$chg,$base,\"merge-verified\":{\"result\":\"skipped\"}}"
expect green push "{$chg,$base,\"merge-verified\":{$ok}}"
[[ $fail == 0 ]] && echo "ci-ok self-test: all cases behave"
exit $fail
