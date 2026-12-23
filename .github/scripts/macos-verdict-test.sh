#!/bin/bash
# Self-test of macos-verdict.sh: the skip is accepted only on a push with the merge queue proof.
set -uo pipefail
script=$(dirname "$0")/macos-verdict.sh
fail=0
# expect <green|red> <event> <attempts> <merge-verified result> <verified>
expect() {
    local want=$1 got=green
    EVENT=$2 ATTEMPTS=$3 MV_RESULT=$4 MV_VERIFIED=$5 "$script" > /dev/null 2>&1 || got=red
    [[ "$got" == "$want" ]] || { echo "FAIL: wanted $want, got $got: $*"; fail=1; }
}
expect green pull_request "skipped skipped skipped" skipped ""
expect green push "success skipped skipped" success false
expect green merge_group "abandoned success skipped" success false      # the second attempt passed
expect green push "skipped skipped skipped" success true                  # proven by the queue
expect red   push "skipped skipped skipped" success false
expect red   push "skipped skipped skipped" success ""
expect red   push "skipped skipped skipped" failure true
expect red   push "skipped skipped skipped" skipped true
expect red   push "skipped skipped skipped" missing ""
expect red   merge_group "skipped skipped skipped" success true            # the queue always runs it
expect red   push "failure skipped skipped" success true                  # an attempt ran and failed
expect red   push "cancelled skipped skipped" success true
expect red   push "abandoned abandoned abandoned" success false
expect red   push "skipped skipped abandoned" success true
expect red   push "" success true                                          # no attempt results at all
[[ $fail == 0 ]] && echo "macos-verdict self-test: all cases behave"
exit $fail
