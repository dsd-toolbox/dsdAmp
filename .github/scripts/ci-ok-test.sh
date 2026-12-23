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
[[ $fail == 0 ]] && echo "ci-ok self-test: all cases behave"
exit $fail
