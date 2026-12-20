#!/bin/bash
# Automated stand-ins for the release 1.0 / H1 listen (docs/release-1.0.md).
# Not a DAC. The real-DAC steps are printed and are not run.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "Release 1.0: software stand-ins. These do not listen on a DAC (#7)."
echo

failed=0
run() {
    echo "+ $*"
    if ! "$@"; then
        failed=1
    fi
}

run nice cargo test -p dsdamp-sink --locked
run nice cargo test -p dsdamp-net --locked
run nice cargo test -p dsdamp-endpoint --locked

echo
if [[ "$failed" -eq 0 ]]; then
    echo "Automated stand-ins: pass. This is not a DAC listen."
else
    echo "Automated stand-ins: fail."
fi
echo
cat <<'EOF'
Manual remainder, not run (real DAC only, #7):

- Linux native DSD64 through DSD1024 on the DAC: bit order, channel mapping, USB quirk if needed.
- Linux DoP at the rates the DAC accepts.
- Windows ASIO DSD mode, bit order, U32 byte order and channel mapping on that DAC.
- One channel of a known-polarity file, listened to on the DAC, on Linux and on Windows.
- macOS DoP listen on a DAC. Native DSD on macOS stays after 1.0.
- Two machines on gigabit, endpoint device clock, stereo DSD256 for two hours (#68).

Other software stand-ins (ALSA loopback, FlexASIO, the Android emulator, the macOS PCM
nightly, the one-runner endpoint soak) are separate jobs. They are not a DAC either.
See docs/release-1.0.md.
EOF

exit "$failed"
