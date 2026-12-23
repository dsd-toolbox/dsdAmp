#!/bin/bash
# The `ci-ok` verdict, failing closed. Reads the `needs` context as JSON (NEEDS_JSON) and the
# event name (EVENT). A job passes the verdict when it succeeded, or when it was skipped AND the
# `changes` job succeeded AND its explicit output says that job's area was not touched (or the
# event is one the job does not run on). A failed or cancelled job, a skip for any other reason
# (a broken condition, an upstream failure) and a job this script does not know are all red.
#
#     NEEDS_JSON="$(cat needs.json)" EVENT=pull_request .github/scripts/ci-ok.sh
set -uo pipefail

needs=${NEEDS_JSON:?}
event=${EVENT:?}
pr=false; [[ "$event" == pull_request ]] && pr=true
bad=0

out() { jq -r --arg k "$1" '.changes.outputs[$k] // ""' <<< "$needs"; }

if [[ "$(jq -r '.changes.result // "missing"' <<< "$needs")" != success ]]; then
    echo "::error::the changes job did not succeed: no skip can be trusted"
    bad=1
fi
code=$(out code); fuzz=$(out fuzz); miri=$(out miri); asan=$(out asan)

# Whether job $1 may be skipped now.
skip_ok() {
    case "$1" in
        lint|test-linux|deny|msrv|resampler) [[ "$code" == false ]] ;;
        changelog|dependency-review|test-other-deferred) [[ "$pr" == false ]] ;;
        test-other) [[ "$pr" == true ]] ;;
        fuzz-affected) [[ "$pr" == false || "$fuzz" == '[]' ]] ;;
        miri-affected) [[ "$pr" == false || "$miri" == false ]] ;;
        asan-affected) [[ "$pr" == false || "$asan" == false ]] ;;
        neg-skip) [[ "$code" == false ]] ;;
        *) return 1 ;;  # zizmor, ci-ok-selftest, anything unknown: never skipped
    esac
}

while IFS=$'\t' read -r job result; do
    [[ "$job" == changes ]] && continue
    case "$result" in
        success) echo "ok       $job" ;;
        skipped)
            if skip_ok "$job"; then echo "ok       $job (skipped, area untouched or event not applicable)"
            else echo "RED      $job (skipped without a reason)"; bad=1; fi ;;
        *) echo "RED      $job ($result)"; bad=1 ;;
    esac
done < <(jq -r 'to_entries[] | [.key, .value.result] | @tsv' <<< "$needs")
exit $bad
