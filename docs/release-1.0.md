[dsdamp](../README.md) › Release 1.0 test plan

# Release 1.0 test plan

The candidate gate for a 1.0 tag (#64). What a machine can run is below, and it is a software
stand-in. A real DAC is the only manual remainder (#7). Attestations, checksums, the docs
audit and running this plan on a tag are still open on #64.

Nothing in the automated steps is a bit-perfect claim. Bit-perfect stays out of the docs
until the manual list has been run on the tagged commit.

## Automated here

`scripts/release-1.0.sh` runs the in-tree checks that stand in for the H1 listen. A nightly
job and a manual dispatch run it on `ubuntu-24.04`. Pull requests do not: the same tests
already run in CI.

- `dsdamp-sink`: the null sink and the PCM ring. No device.
- `dsdamp-net` and `dsdamp-endpoint`: a capture file matches the bytes that were sent. The
  capture is not a DAC.

The script prints the manual list and then exits with the test result. A passing run has not
listened on a DAC.

## Automated elsewhere

These are other nightly or dispatch jobs. This plan does not run a second copy.

| Stand-in | What it does instead of hardware | Issue |
|---|---|---|
| Endpoint soak on one aarch64 runner | Two-hour stereo DSD256, sleep clock, loopback | #68 |
| macOS PCM build | CoreAudio shared output, short buffer | #67 |
| ALSA loopback on Ubuntu runners | PCM and DoP through `snd-aloop`, bit-exact capture | #7, #75 |
| FlexASIO on `windows-latest` | A software ASIO driver, not a DAC | #17, #26 |
| Android emulator | The touch remote | #19, #72 |

Each one stands in for hardware. A real DAC adds the listen those jobs cannot do.

## Manual remainder

Only a real DAC. The owner has not chosen the model (#7). Run this list on the tagged
commit, after the automated steps are green.

- Linux, native DSD: DSD64, DSD128, DSD256, DSD512 and DSD1024 on the DAC. Confirm bit
  order, channel mapping and, if the kernel table misses the device, the USB quirk.
- Linux, DoP: the same rates the DAC accepts over DoP.
- Windows, ASIO: DSD mode (`kAsioSetIoFormat`), DSD bit order (LSB1 and MSB1), U32 byte
  order and channel mapping, on that DAC.
- One channel of a known-polarity file, listened to on the DAC, on Linux and on Windows.
- macOS, DoP: a listen on a DAC. CoreAudio has no native DSD, so native DSD on macOS stays
  after 1.0 (#67).
- Endpoint: two machines on gigabit, the endpoint's device clock, stereo DSD256 for two
  hours, no underruns, byte-identical capture (#68). The nightly job is one machine and a
  sleep clock.

When this list has passed, the docs may say which DAC and OS pairs were bit-perfect. Not
before.
