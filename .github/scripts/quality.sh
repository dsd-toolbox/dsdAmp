#!/bin/bash
# Resampler quality gate. Builds dsdamp-quality, measures four paths with dsd-measure's gate
# profile (generated signals only) and compares each path with the FFT path. The sinc path is
# the windowed-sinc backend on the same 44,100 Hz to 48,000 Hz pair (playback would select FFT).
# Then checks the
# samples of one generated signal: gapless must match the FFT path exactly, and a seek must stay
# within the engine's existing bound (max absolute difference 0.005, length within 1 frame).
#
# dsd-measure 0.1.3 must be on PATH (the CI workflow installs that release). A figure worse than
# the FFT path by more than dsd-measure's own repeatability fails this script. Do not raise that
# repeatability to make a run pass.
#
#     .github/scripts/quality.sh
set -euo pipefail
cd "$(dirname "$0")/../.." || exit 1

if ! command -v dsd-measure >/dev/null; then
    echo "dsd-measure is not on PATH" >&2
    exit 1
fi
version=$(dsd-measure --version)
case "$version" in
    *0.1.3*) ;;
    *) echo "dsd-measure 0.1.3 is required, found: $version" >&2; exit 1 ;;
esac
if ! command -v cc >/dev/null; then
    echo "no C compiler named cc (dsd-measure compiles a small core on first use)" >&2
    exit 1
fi

echo "dsd-measure: $version"
nice -n 10 cargo build -p dsdamp-quality --release --locked --jobs 16
bin="${CARGO_TARGET_DIR:-target}/release/dsdamp-quality"
test -x "$bin"
bin=$(readlink -f "$bin")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cache=$work/cache
out=$work/report
mkdir -p "$cache" "$out"
chmod 700 "$cache"
export DSD_MEASURE_CACHE_DIR=$cache

suite=$work/suite.toml
cat > "$suite" <<EOF
[suite]
name = "resampler paths"
in_rate = 88200

[[device]]
name = "fft"
adapter = "cli"
class = "A"
command = "$bin fft {input} {output}"
version_command = "$bin --version"

[[device]]
name = "sinc"
adapter = "cli"
class = "A"
command = "$bin sinc {input} {output}"
version_command = "$bin --version"

[[device]]
name = "gapless"
adapter = "cli"
class = "A"
command = "$bin gapless {input} {output}"
version_command = "$bin --version"

[[device]]
name = "seek"
adapter = "cli"
class = "A"
command = "$bin seek {input} {output}"
version_command = "$bin --version"
EOF

status=0
dsd-measure run "$suite" --profile gate -o "$out" -j 4 || status=$?
if [[ $status -ge 2 ]]; then
    echo "dsd-measure run failed (exit $status)" >&2
    exit "$status"
fi
if [[ $status -eq 1 ]]; then
    echo "dsd-measure run: some tests raised an error; the gate below treats a missing figure as a failure"
fi

failed=0
gate() {
    local name=$1
    local rc=0
    dsd-measure gate "$out/fft" "$out/$name" --json "$out/gate-$name.json" > "$out/gate-$name.txt" || rc=$?
    echo "----- fft vs $name (exit $rc) -----"
    cat "$out/gate-$name.txt"
    if [[ $rc -ne 0 ]]; then
        failed=1
    fi
}
gate sinc
gate gapless
gate seek

# Sample check on one generated signal, so a click at the 1 s boundary cannot hide in a spectrum.
sig=$work/signals
# The gate profile uses the quick profile's signals. `signals` accepts quick or full, not gate.
dsd-measure signals "$sig" --class A --profile quick --only noise >/dev/null
test -f "$sig/noise.dsf"
"$bin" fft "$sig/noise.dsf" "$work/fft.wav"
"$bin" gapless "$sig/noise.dsf" "$work/gapless.wav"
"$bin" seek "$sig/noise.dsf" "$work/seek.wav"
"$bin" maxdiff 0 0 "$work/fft.wav" "$work/gapless.wav"
"$bin" maxdiff 0.005 1 "$work/fft.wav" "$work/seek.wav"

if [[ $failed -ne 0 ]]; then
    echo "resampler quality gate: FAILED"
    exit 1
fi
echo "resampler quality gate: all green"
