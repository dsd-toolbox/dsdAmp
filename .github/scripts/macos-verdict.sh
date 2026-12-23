#!/bin/bash
# The verdict behind the required check `tests (aarch64-macos)`, failing closed. Reads EVENT, the
# results of the three attempts (ATTEMPTS, space separated: attempt 1, 2, 3) and the merge
# queue proof (MV_RESULT: result of the merge-verified job, MV_VERIFIED: its output). Green when:
#   - the event is a pull request (the tests are deferred to the merge queue), or
#   - an attempt succeeded, or
#   - the event is a push, merge-verified succeeded with verified=true, and no attempt ran
#     (every attempt skipped): the merge queue tested this exact commit green.
# Everything else is red, including a skip without that proof.
set -uo pipefail

event=${EVENT:?}
read -r -a attempts <<< "${ATTEMPTS:-}"
mv_result=${MV_RESULT:-missing}
mv_verified=${MV_VERIFIED:-}

echo "event: $event; attempts: ${attempts[*]:-none}; merge queue proof: $mv_result/$mv_verified"

[[ "$event" == pull_request ]] && { echo "pull request: deferred to the merge queue"; exit 0; }

for a in "${attempts[@]}"; do
    [[ "$a" == success ]] && { echo "an attempt passed"; exit 0; }
done

all_skipped=false
if [[ ${#attempts[@]} -ge 1 ]]; then
    all_skipped=true
    for a in "${attempts[@]}"; do [[ "$a" == skipped ]] || all_skipped=false; done
fi
if [[ "$event" == push && "$mv_result" == success && "$mv_verified" == true && "$all_skipped" == true ]]; then
    echo "skipped: the merge queue ran this exact commit green"
    exit 0
fi
echo "::error::no macOS attempt passed and the merge queue did not prove this commit"
exit 1
