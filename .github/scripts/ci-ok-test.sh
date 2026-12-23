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
# The macOS tests on a push to main: skipped only with the merge queue's proof for the same commit.
mv() { echo "\"merge-verified\":{\"result\":\"$1\",\"outputs\":{\"verified\":\"$2\"}}"; }
mac_skip='"test-macos":{"result":"skipped"}'
expect green push "{$chg,$base,$mac_skip,$(mv success true)}"
expect red   push "{$chg,$base,$mac_skip,$(mv success false)}"
expect red   push "{$chg,$base,$mac_skip,$(mv failure true)}"                        # the check itself broke
expect red   push "{$chg,$base,$mac_skip,$(mv skipped true)}"
expect red   push "{$chg,$base,$mac_skip}"                                           # no merge-verified at all
expect red   push "{$chg,$base,$mac_skip,$(mv success '')}"
expect red   merge_group "{$chg,$base,$mac_skip,$(mv success true)}"                # the queue always runs it
expect green merge_group "{$chg,$base,\"test-macos\":{$ok},$(mv success false)}"
expect green pull_request "{$chg,$base,$mac_skip,\"merge-verified\":{\"result\":\"skipped\"}}"
expect red   push "{$chg,$base,\"test-macos\":{\"result\":\"cancelled\"},$(mv success true)}"   # verified does not excuse a red run
expect red   push "{$chg,$base,\"test-macos\":{\"result\":\"failure\"},$(mv success false)}"

# A macOS job GitHub never started (no runner, no step) stays red and says why; a test failure
# does not get that message.
needs_cancelled="{$chg,$base,\"test-macos\":{\"result\":\"cancelled\"},$(mv success false)}"
unstarted='{"jobs":[{"name":"tests (aarch64-macos)","conclusion":"cancelled","runner_name":"","steps":[]}]}'
ran='{"jobs":[{"name":"tests (aarch64-macos)","conclusion":"failure","runner_name":"Mac 7","steps":[{"name":"Tests (debug)"}]}]}'
verdict() { NEEDS_JSON="$needs_cancelled" EVENT=push JOBS_JSON="$1" "$script" 2>&1; }
out=$(verdict "$unstarted"); rc=$?
[[ $rc == 1 && "$out" == *"GitHub had no Mac runner"* ]] || { echo "FAIL: never-started macOS job: rc=$rc $out"; fail=1; }
out=$(verdict "$ran"); rc=$?
[[ $rc == 1 && "$out" != *"no Mac runner"* && "$out" == *"RED      test-macos (cancelled)"* ]] || { echo "FAIL: a macOS job that ran: rc=$rc $out"; fail=1; }
out=$(verdict ''); rc=$?
[[ $rc == 1 && "$out" != *"no Mac runner"* ]] || { echo "FAIL: no job data: rc=$rc $out"; fail=1; }
[[ $fail == 0 ]] && echo "ci-ok self-test: all cases behave"
exit $fail
