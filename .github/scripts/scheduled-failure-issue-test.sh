#!/bin/bash
# Self-test of scheduled-failure-issue.sh with a stub `gh`: a failed scheduled run opens an
# issue when none is open and comments when one is; anything else reports nothing.
set -uo pipefail
script=$(dirname "$0")/scheduled-failure-issue.sh
dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT
fail=0
cat > "$dir/gh" <<'STUB'
#!/bin/bash
echo "$*" >> "$STUB_LOG"
case "$1 $2" in
    "api repos/x/y/actions/runs/1") echo "$STUB_RUN" ;;
    "issue list") echo "$STUB_ISSUES" ;;
    *) ;;
esac
STUB
chmod +x "$dir/gh"
# expect <what the log must contain> <event> <conclusion> <open issues json> <run id>
expect() {
    local want=$1 event=$2 concl=$3 issues=$4 id=${5:-1}
    : > "$dir/log"
    STUB_LOG="$dir/log" PATH="$dir:$PATH" GH_REPO=x/y RUN_ID=$id \
    STUB_ISSUES="$issues" \
    STUB_RUN="{\"name\":\"nightly\",\"event\":\"$event\",\"conclusion\":\"$concl\",\"html_url\":\"https://example.test/r/1\",\"head_sha\":\"0123456789abcdef\",\"created_at\":\"2026-12-23T04:17:00Z\"}" \
        "$script" > /dev/null 2>&1
    local rc=$?
    if [[ "$want" == error ]]; then
        [[ $rc -ne 0 ]] || { echo "FAIL: wanted an error ($event $concl $id)"; fail=1; }
    elif [[ $rc -ne 0 ]] || ! grep -q -- "$want" "$dir/log" || { [[ "$want" == none ]] && grep -qE '^issue (create|comment)' "$dir/log"; }; then
        echo "FAIL: wanted '$want' ($event $concl): $(tr '\n' '|' < "$dir/log")"; fail=1
    fi
}
none='[]'
other='[{"number":7,"title":"Scheduled run failing: other"}]'
open='[{"number":9,"title":"Scheduled run failing: nightly"},{"number":12,"title":"Scheduled run failing: nightly"}]'
expect "issue create --title Scheduled run failing: nightly" schedule failure "$none"
expect "issue create" schedule failure "$other"
expect "issue comment 9 " schedule failure "$open"
expect "api repos" push failure "$none"
expect "api repos" schedule success "$none"
expect error schedule failure "$none" '1; echo x'
for c in push:failure schedule:success; do
    : > "$dir/log"
    STUB_LOG="$dir/log" PATH="$dir:$PATH" GH_REPO=x/y RUN_ID=1 STUB_ISSUES="$none" \
    STUB_RUN="{\"name\":\"nightly\",\"event\":\"${c%%:*}\",\"conclusion\":\"${c##*:}\",\"html_url\":\"u\",\"head_sha\":\"0123456789abcdef\",\"created_at\":\"t\"}" "$script" > /dev/null 2>&1
    grep -qE '^issue ' "$dir/log" && { echo "FAIL: $c must not touch issues"; fail=1; }
done
[[ $fail == 0 ]] && echo "scheduled-failure-issue self-test: all cases behave"
exit $fail
