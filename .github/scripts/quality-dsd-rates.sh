#!/bin/bash
# DSD-to-PCM quality at every DSD rate. Measures the engine's own conversion (dsdamp-quality
# decode, no resampler) with dsd-measure's gate profile, DSD64 to DSD1024, and fails if a higher
# rate is worse than the DSD64 path in distortion and noise, dynamic range or alias rejection, or
# is off in level.
#
# dsd-measure's own gate refuses to compare results of different DSD rates, so the figures are
# read from its reports. The signals are encoded once per rate; the run takes several minutes.
# dsd-measure 0.1.3 must be on PATH, as for quality.sh. CI does not run this script yet.
#
#     .github/scripts/quality-dsd-rates.sh
set -euo pipefail
cd "$(dirname "$0")/../.." || exit 1

version=$(dsd-measure --version)
if [[ $version != *0.1.3* ]]; then
    echo "dsd-measure 0.1.3 is required, found: $version" >&2
    exit 1
fi
cargo build -p dsdamp-quality --release --locked
bin=$(readlink -f "${CARGO_TARGET_DIR:-target}/release/dsdamp-quality")

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export DSD_MEASURE_CACHE_DIR=$work/cache
mkdir -m 700 "$DSD_MEASURE_CACHE_DIR"

rates=(64 128 256 512 1024)
{
    printf '[suite]\nname = "DSD rates"\n'
    for m in "${rates[@]}"; do
        printf '\n[[device]]\nname = "dsd%s"\nadapter = "cli"\nclass = "A"\ndsd_rate = %s\n' "$m" $((44100 * m))
        printf 'command = "%s decode {input} {output}"\nversion_command = "%s --version"\n' "$bin" "$bin"
    done
} > "$work/suite.toml"
dsd-measure run "$work/suite.toml" --profile gate -o "$work/report" -j 2

python3 -I - "$work/report" "${rates[@]}" <<'PY'
import json, pathlib, sys

report, rates = pathlib.Path(sys.argv[1]), sys.argv[2:]
base, failed = None, False
print("rate      THD+N dB  DR(A) dB  worst alias dB  gain error dB")
for rate in rates:
    m = json.loads((report / f"dsd{rate}" / "results.json").read_text())["metrics"]
    thdn = m["tone_0dbsacd"]["thdn_db"]
    dr = m["dynamic_range"]["dr_a_db"]
    alias = m["alias_tones"]["worst_image_db"]
    gain = m["gain_error_db"]
    print(f"DSD{rate:<5} {thdn:9.1f} {dr:9.1f} {alias:15.1f} {gain:14.4f}")
    base = base or (thdn, dr, alias)
    if not (thdn <= base[0] and dr >= base[1] and alias <= base[2] and abs(gain) < 0.01):
        failed = True
print("DSD rates: FAILED" if failed else "DSD rates: no rate is worse than DSD64")
sys.exit(failed)
PY
