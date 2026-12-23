#!/bin/bash
# Self-test of changes.sh on a throwaway repository: which areas a change selects. A file that
# moves counts for the place it left as well as the place it went to, so moving code into docs/
# is still a code change, and moving a parser between crates selects both crates.
set -uo pipefail
script=$(cd "$(dirname "$0")" && pwd)/changes.sh
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo" || exit 1
fail=0

g() { git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false "$@"; }
# commit: everything in the work tree, its id on stdout
commit() { g add -A && g commit -q -m change && g rev-parse HEAD; }
# expect <name> <code> <fuzz crates, comma-separated> <miri> <asan> [event]: the outputs for
# base...HEAD; then back to base.
expect() {
    local name=$1 want="$2 $3 $4 $5" event=${6:-pull_request} out got
    local head; head=$(commit)
    out=$(mktemp)
    EVENT=$event BASE_SHA=$base HEAD_SHA=$head GITHUB_OUTPUT=$out "$script" > /dev/null 2>&1
    got="$(sed -n 's/^code=//p' "$out") $(sed -n 's/^fuzz=//p' "$out" | jq -r 'map(.crate) | unique | join(",")')"
    got+=" $(sed -n 's/^miri=//p' "$out") $(sed -n 's/^asan=//p' "$out")"
    rm -f "$out"
    [[ "$got" == "$want" ]] || { echo "FAIL: $name: wanted '$want', got '$got'"; fail=1; }
    g reset -q --hard "$base"
}

g init -q .
mkdir -p docs crates/dsdamp-{engine,control,netout,skin,cli}/src
for c in engine control netout skin cli; do seq 1 40 | sed "s/^/$c line /" > "crates/dsdamp-$c/src/parser.rs"; done
echo text > docs/a.md
base=$(commit)

all=control,engine,net,netout,sink,skin
echo more >> docs/a.md;                                expect "documentation only" false "" false false
echo more >> crates/dsdamp-cli/src/parser.rs;          expect "a crate with no deep checks" true "" false false
echo more >> crates/dsdamp-skin/src/parser.rs;         expect "one parser crate" true skin false false
echo more > Cargo.lock;                                expect "the lock file" true "$all" true true
echo more >> crates/dsdamp-skin/src/parser.rs;         expect "not a pull request" true "" false false push
g mv crates/dsdamp-skin/src/parser.rs docs/parser.rs;  expect "a crate file moved into docs/" true skin false false
g mv crates/dsdamp-cli/src/parser.rs docs/parser.md;   expect "a file moved out of a crate with no deep checks" true "" false false
g mv crates/dsdamp-netout/src/parser.rs crates/dsdamp-control/src/moved.rs
expect "a parser moved between crates" true control,netout true true
g mv crates/dsdamp-engine/src/parser.rs crates/dsdamp-cli/src/moved.rs
expect "a parser moved to a crate with no deep checks" true engine true false

[[ $fail == 0 ]] && echo "changes self-test: all cases behave"
exit $fail
