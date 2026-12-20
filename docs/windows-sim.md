# Simulated Windows output

This is not a DAC. A GitHub-hosted Windows runner has no audio hardware, so the checks here
stand in for one. A real DAC (issue #7) is what confirms native DSD mode, the bit order, the
channel map, and bit-perfect exclusive playback. Nothing in this document is a bit-perfect claim.

The job is `.github/workflows/spike-s1.yml`. It runs nightly (03:17 UTC) and when started by
hand. It does not run on pull requests.

## What the runner installs

The Windows job installs two programs and does not link either of them into dsdAmp:

- Scream 4.0 (MS-PL), a virtual render endpoint. Its catalog signature is not accepted as
  shipped, so the job signs the catalog for that run only, the same workaround FlexASIO's own
  CI uses. The zip is pinned by SHA-256 in `.github/scripts/flexasio-sim.sh`.
- FlexASIO 1.10b (MIT), a software ASIO driver, also pinned by SHA-256. Its backend is Windows
  WASAPI. The input side is disabled. The output asks for 32-bit integer samples, stereo, with
  automatic conversion off.

## What is checked

1. **ASIO PCM.** `spikes/s1/s1-asio` loads FlexASIO, asks for DSD mode, and expects a software
   driver to refuse it with an error code. It then plays a prepared PCM pattern. Each callback
   copies that pattern into the driver buffer and reads it back. The job fails if those bytes
   differ. That compare is what FlexASIO allows. It is the callback buffer, not a recording of
   a converter, and not a loopback of exclusive mode (exclusive playback is not visible to a
   WASAPI loopback).
2. **Exclusive, then shared.** Exclusive mode is tried first. If the endpoint refuses to open
   it, the job records that and retries in shared mode. Shared mode is not bit-perfect. A
   callback that runs and does not match fails the job in either mode; that failure is not
   treated as a refusal.
3. **WASAPI exclusive probe.** `dsdamp-sink`'s Windows-only probe opens the default render
   endpoint in exclusive mode and submits the DoP capture below. No endpoint fails the nightly
   job, because the virtual endpoint should be there. A refusal is the runner's limit and does
   not fail the job. If exclusive mode opens, the bytes read back from the render buffer must
   match what was written.
4. **DoP framing.** `dsdamp-sink` packs DSD into a 24-bit sample in the high 24 bits of a
   32-bit little-endian word: padding, the older DSD byte, the newer DSD byte, then the marker
   `0x05` or `0xFA` (the same marker on every channel). A golden capture checks that layout on
   every platform. The exclusive probe submits those bytes when the buffer can hold them. Bit
   order inside a DSD byte (bit 7 is the oldest) is the software definition. Issue #7 confirms
   it on hardware.

The conversion benchmark in the same workflow uses a simulated clock. It is the measurement
behind the go / no-go in [spikes/s1.md](spikes/s1.md), not a playback test.
