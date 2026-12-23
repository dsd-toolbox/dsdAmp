[dsdamp](../README.md) › DAC matrix

# DAC and OS matrix

No DAC is on hand (20 December 2026). Each row is a software stand-in, or the real listen that
is still open. A stand-in is not a bit-perfect claim. Bit order on the wire, channel mapping,
USB quirks and an ASIO DSD-mode switch are what a real DAC adds, and they stay open on the
hardware issue.

The loopback driver accepts PCM and the native DSD formats up to 768 kHz. It does not change
the bytes it copies. A cell faster than that is checked on the in-memory capture only.

## Pairs

| Pair | Where it runs | What is checked now | What a real DAC adds |
|---|---|---|---|
| ALSA loopback (`snd-aloop`) | Linux x86_64 and aarch64, nightly and by hand | Stereo PCM S32_LE at 44.1, 48, 88.2, 96, 176.4, 192, 352.8, 384, 705.6 and 768 kHz, and S16_LE at 48 kHz. DoP for DSD64, DSD128 and DSD256 (176.4, 352.8 and 705.6 kHz). Native `DSD_U8`, `DSD_U16_LE`, `DSD_U16_BE`, `DSD_U32_LE` and `DSD_U32_BE` when the rate is at or under 768 kHz. Capture equals the bytes written. A rate change closes the device and opens the new rate. Gapless playback is two writes on one open. A seek writes only the tail. | The analogue output, the USB quirk, DSD bit order, the channel map and the clock. The loopback does not decode DoP. |
| In-memory capture | Every CI system, on every change | The same vectors, including DSD256 as `DSD_U8` (1,411,200 frames per second) and DSD2048 as `DSD_U32` (2,822,400 frames per second), both over the loopback ceiling. The capture keeps the audio bytes. A pad of silence (`0x69`) that a device would play is not stored. A gapless join is two writes. A seek stores the tail only. | The driver and the DAC. Matching bytes here do not show what the DAC did with them. Live conversion to DSD2048 is not this check. |
| Null sink | Every CI system | PCM with no device, including a rate change that stands in for a Bluetooth profile switch. | Sound. A listen on Bluetooth is still open. |
| FlexASIO | Windows, for the ASIO spikes | Named here as the software ASIO driver. This matrix does not open it. | ASIO DSD mode, bit order and a real device. |
| Android emulator | Android, for the remote | Named here as the remote stand-in. It is not a DAC. | A USB DAC on a device, later. |
| Real DAC | Linux first, then Windows | Nothing. No listen has been done. | DSD64 through DSD256 or DSD512 on the early pass (bit order, byte order, channel map, the ASIO DSD-mode switch). Through DSD1024 before a bit-perfect claim. |

DSD2048 is 90,316,800 bits per second per channel, which is 2,822,400 `DSD_U32` frames per
second. That is above the loopback ceiling, so the check is the in-memory capture: the bytes
written are the bytes stored, a silence pad is not stored, a gapless join is the concatenation,
and a seek is the tail. Playback on a real device, and a two-hour live conversion, stay open.

## Byte layouts

Stereo, interleaved. These are the vectors the stand-in writes. They are not a DSF packer.

- **PCM.** S16_LE or S32_LE. The left sample is the frame index. The right sample is that index
  times 3. Both are little-endian.
- **DoP.** One 32-bit little-endian word per channel. The top byte alternates `0x05` and `0xFA`
  with the frame, the same marker on both channels, starting at `0x05` for frame 0. The next
  two bytes are 16 DSD bits. The low byte is zero. A gapless join keeps the marker going. A
  seek keeps the marker of the frame it lands on.
- **Native DSD.** Opaque bytes in the container the ALSA format names (`DSD_U8` is one byte,
  `DSD_U16` is two, `DSD_U32` is four), one container per channel per frame. The format tells
  the driver the container. It does not choose LSB-first or MSB-first bit order. That choice
  is part of the real-DAC listen.

## Running the loopback

The device half runs when `DSDAMP_ALOOP=1` and snd-aloop is loaded. Playback is
`hw:Loopback,0,0` and capture is `hw:Loopback,1,0`. The clip is one period of about 20 ms.
It is written before the device starts, and playback and capture are started together,
because the driver copies on a timer and will insert silence if capture runs ahead. That
silence fails the check. Playback is told to run on past the end of the clip, because an
underrun there would stop the linked capture before it is read. A missing device is a failure, and so is a refused rate at or under
768 kHz. Without `DSDAMP_ALOOP=1` only the in-memory checks run, so a normal test run does
not need the module.

```sh
sudo modprobe snd-aloop
DSDAMP_ALOOP=1 cargo test -p dsdamp-endpoint --lib loopback -- --nocapture
```

Some kernels are built without sound, among them Ubuntu's 7.0 kernels for Azure and AWS, which
the GitHub runners use. There, and in a container, `.github/scripts/loopback-vm.sh` runs the
compiled test in a small virtual machine with Ubuntu's generic kernel. It needs an Ubuntu host
and QEMU, uses KVM when it can, and passes only when the guest reports that the test passed.

```sh
cargo test -p dsdamp-endpoint --lib --no-run   # prints the path of the test program
.github/scripts/loopback-vm.sh target/debug/.../dsdamp_endpoint-...
```

The GitHub workflow that does this is nightly and manual. It is not part of a pull
request, because the shared runner pool is small. It runs on x86_64 and aarch64.
