#!/bin/bash
# Self-test of fuzz-smoke.sh with a stand-in for cargo: the shards together run every target once,
# and a target that did not run, or not for its whole time, is a failure that names it.
set -uo pipefail
script=$(cd "$(dirname "$0")" && pwd)/fuzz-smoke.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail=0
mkdir -p "$work/bin" "$work/repo/fuzz/fuzz_targets"
cd "$work/repo" || exit 1
touch fuzz/Cargo.toml
for t in a b c d e; do touch "fuzz/fuzz_targets/$t.rs"; done

# cargo fuzz list | build | run -O TARGET ...: `run` notes the target in $RAN and takes 1 s, except
# that $SHORT ends at once and $HANG never ends.
cat > "$work/bin/cargo" <<'EOF'
#!/bin/bash
case "$2" in
    list) printf '%s\n' $LIST ;;
    run)
        echo "$4" >> "$RAN"
        [[ "$4" == "${SHORT:-}" ]] && exit 0
        [[ "$4" == "${CRASH:-}" ]] && exit 77
        [[ "$4" == "${HANG:-}" ]] && exec sleep 60
        sleep 1 ;;
esac
exit 0
EOF
chmod +x "$work/bin/cargo"
export PATH="$work/bin:$PATH" LIST="a b c d e" RAN="$work/ran"

# expect <green|red> <name> <text the output must hold> <command...>
expect() {
    local want=$1 name=$2 text=$3 got=green out; shift 3
    out=$("$@" 2>&1) || got=red
    [[ "$got" == "$want" && "$out" == *"$text"* ]] || { echo "FAIL: $name: wanted $want with '$text', got $got: $out"; fail=1; }
}

expect red   "no run yet" "no fuzz target ran" "$script" --check
expect green "shard 1 of 2" "a: no failures" env FUZZ_SHARD=1/2 "$script" 1
expect green "shard 1 of 2, check" "" "$script" --check
expect green "shard 2 of 2" "b: no failures" env FUZZ_SHARD=2/2 "$script" 1
[[ "$(sort "$RAN" | tr -d '\n')" == abcde ]] || { echo "FAIL: two shards ran: $(tr '\n' ' ' < "$RAN")"; fail=1; }
expect red   "a crash" "fuzz target a failed" env FUZZ_SHARD=1/5 CRASH=a "$script" 1
expect red   "a short run" "fuzz target a stopped after" env FUZZ_SHARD=1/5 SHORT=a "$script" 1
expect red   "a source cargo-fuzz does not list" "e.rs is not a [[bin]]" env LIST="a b c d" "$script" 1
expect red   "a shard with no targets" "no targets" env FUZZ_SHARD=6/6 "$script" 1
# Out of time in the second of three targets (a, c, e).
expect red   "a run out of time" "" env FUZZ_SHARD=1/2 HANG=c timeout -k 1 3 "$script" 1
expect red   "a run out of time, check" "target c did not run to the end" "$script" --check
expect red   "a run out of time, check" "target e did not run to the end" "$script" --check

[[ $fail == 0 ]] && echo "fuzz-smoke self-test: all cases behave"
exit $fail
