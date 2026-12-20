#!/bin/bash
# Software stand-in for a DAC on a GitHub-hosted Windows runner (#17, #26).
#
# The runner has no audio endpoint, so FlexASIO fails with NoDrivers. This installs the
# virtual render endpoint FlexASIO's own CI uses (Scream 4.0, MS-PL, not linked into dsdAmp),
# starts the Windows audio service, installs FlexASIO 1.10b, and plays. Exclusive mode is
# tried first. A refusal is retried in shared mode and recorded: that is as far as the runner
# goes. The byte compare is the ASIO callback buffer (what FlexASIO lets us see), not a DAC.
#
# A real DAC (issue #7) still has to confirm DSD mode, bit order and channel mapping.
# Usage: flexasio-sim.sh path/to/s1-asio.exe
set -euo pipefail

exe=${1:?path to s1-asio.exe}
work=${RUNNER_TEMP:-/tmp}/dsdamp-flexasio
rm -rf "$work"
mkdir -p "$work"

echo "This job stands in for a DAC. Scream is a virtual render endpoint, not hardware."

curl -fsSL -o "$work/Scream4.0.zip" \
    https://github.com/duncanthrax/scream/releases/download/4.0/Scream4.0.zip
echo "fa33e25f9a46c61e4e0cd83362c51c3d2a45c6fe4091aad7507e240e40f1a520  $work/Scream4.0.zip" | sha256sum -c
powershell.exe -NoProfile -Command "Expand-Archive -LiteralPath '$work/Scream4.0.zip' -DestinationPath '$work/Scream'"

# Resign the catalog. Scream 4.0's signature is not accepted as-is (the same workaround
# FlexASIO's CI uses). The certificate exists only for this job.
openssl req -batch -x509 -newkey rsa -keyout "$work/key.pem" -out "$work/cert.pem" \
    -nodes -extensions v3_req -subj "/CN=dsdamp simulated endpoint"
openssl pkcs12 -export -nodes -in "$work/cert.pem" -inkey "$work/key.pem" \
    -out "$work/cert.pfx" -passout pass:
signtool sign /fd SHA256 /f "$work/cert.pfx" "$work/Scream/Install/driver/x64/scream.cat"
powershell.exe -NoProfile -Command "Import-Certificate -FilePath '$work/cert.pem' -CertStoreLocation Cert:\\LocalMachine\\Root; Import-Certificate -FilePath '$work/cert.pem' -CertStoreLocation Cert:\\LocalMachine\\TrustedPublisher"
"$work/Scream/Install/helpers/devcon-x64.exe" install "$work/Scream/Install/driver/x64/Scream.inf" "*Scream"
net start audiosrv || true

curl -fsSL -o "$work/FlexASIO-1.10b.exe" \
    https://github.com/dechamps/FlexASIO/releases/download/flexasio-1.10b/FlexASIO-1.10b.exe
echo "fe496bcc08d6c421c6244c8a60ac7b538560bda138000fd1a54ab8ebce031209  $work/FlexASIO-1.10b.exe" | sha256sum -c
"$work/FlexASIO-1.10b.exe" //VERYSILENT //SUPPRESSMSGBOXES //NORESTART

profile=${USERPROFILE:?}
write_toml() {
    local exclusive=$1
    cat > "$profile/FlexASIO.toml" <<EOF
# Written by the simulated-DAC job. Not a hardware device.
backend = "Windows WASAPI"
bufferSizeSamples = 480

[input]
device = ""

[output]
wasapiExclusiveMode = ${exclusive}
wasapiExplicitSampleFormat = true
wasapiAutoConvert = false
sampleType = "Int32"
channels = 2
EOF
    echo "FlexASIO.toml wasapiExclusiveMode = ${exclusive}"
}

export S1_ASIO_SECONDS=${S1_ASIO_SECONDS:-2}
write_toml true
echo "### FlexASIO, WASAPI exclusive (virtual endpoint)"
set +e
"$exe"
status=$?
set -e
if [ "$status" -eq 0 ]; then
    echo "exclusive playback: callback capture matched"
elif [ "$status" -eq 4 ]; then
    echo "exclusive mode played and the callback capture did not match; not a device refusal"
    exit 4
else
    echo "exclusive mode did not open (exit ${status}); retrying shared mode (runner limit, not a DAC result)"
    write_toml false
    echo "### FlexASIO, WASAPI shared (virtual endpoint)"
    "$exe"
    echo "shared playback: callback capture matched"
fi
