#!/bin/bash
# The `ci-ok` verdict, failing closed. Reads the `needs` context as JSON (NEEDS_JSON) and the
# event name (EVENT). A job passes the verdict when it succeeded, or when it was skipped AND the
# `changes` job succeeded AND its explicit output says that job's area was not touched (or the
# event is one the job does not run on). A failed or cancelled job, a skip for any other reason
# (a broken condition, an upstream failure) and a job this script does not know are all red.
# The macOS tests may also be skipped on a push to main when `merge-verified` proved that the
# merge queue ran a green ci for the same commit (its `verified` output); not otherwise.
# A job that GitHub cancelled before it ever started (no runner, no step) stays red but says so:
# JOBS_JSON, or the jobs API with GH_TOKEN, GH_REPO and RUN_ID, supplies the evidence.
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
mv_result=$(jq -r '.["merge-verified"].result // "missing"' <<< "$needs")
mv_verified=$(jq -r '.["merge-verified"].outputs.verified // ""' <<< "$needs")

# Whether job $1 may be skipped now.
skip_ok() {
    case "$1" in
        lint|test-linux|deny|msrv|resampler) [[ "$code" == false ]] ;;
        changelog|dependency-review|test-other-deferred) [[ "$pr" == false ]] ;;
        test-other) [[ "$pr" == true ]] ;;
        merge-verified) [[ "$pr" == true ]] ;;
        test-macos) [[ "$pr" == true || ( "$event" == push && "$mv_result" == success && "$mv_verified" == true ) ]] ;;
        fuzz-affected) [[ "$pr" == false || "$fuzz" == '[]' ]] ;;
        miri-affected) [[ "$pr" == false || "$miri" == false ]] ;;
        asan-affected) [[ "$pr" == false || "$asan" == false ]] ;;
        *) return 1 ;;  # zizmor, ci-ok-selftest, anything unknown: never skipped
    esac
}

# Whether GitHub never started the job shown as $1: no runner was assigned and no step ran.
jobs_json=${JOBS_JSON:-}
never_started() {
    if [[ -z "$jobs_json" && -n "${GH_TOKEN:-}" && -n "${GH_REPO:-}" && -n "${RUN_ID:-}" ]]; then
        jobs_json=$(gh api --paginate "repos/$GH_REPO/actions/runs/$RUN_ID/jobs?per_page=100" 2>/dev/null | jq -s '{jobs: [.[].jobs[]]}' 2>/dev/null) || jobs_json=''
    fi
    [[ -n "$jobs_json" ]] && jq -e --arg n "$1" '[.jobs[] | select(.name == $n)] | length > 0 and all(
        (.steps | length) == 0 and ((.runner_name // "") == "") and (.conclusion == "cancelled" or .conclusion == "failure"))' \
        <<< "$jobs_json" > /dev/null 2>&1
}

while IFS=$'\t' read -r job result; do
    [[ "$job" == changes ]] && continue
    case "$result" in
        success) echo "ok       $job" ;;
        skipped)
            if skip_ok "$job"; then
                if [[ "$job" == test-macos && "$pr" == false ]]; then echo "ok       $job (skipped: the merge queue ran this exact commit green)"
                else echo "ok       $job (skipped, area untouched or event not applicable)"; fi
            else echo "RED      $job (skipped without a reason)"; bad=1; fi ;;
        cancelled|failure)
            if [[ "$job" == test-macos ]] && never_started "tests (aarch64-macos)"; then
                echo "RED      $job (GitHub had no Mac runner: the job never started, so no test ran or failed; run it again)"
            else echo "RED      $job ($result)"; fi
            bad=1 ;;
        *) echo "RED      $job ($result)"; bad=1 ;;
    esac
done < <(jq -r 'to_entries[] | [.key, .value.result] | @tsv' <<< "$needs")
exit $bad
