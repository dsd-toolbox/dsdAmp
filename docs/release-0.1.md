[dsdamp](../README.md) › Release 0.1

# Release 0.1 checklist

`v0.1.0-beta.1` is published as a pre-release with the skinned window (`dsdamp`), the
terminal UI and CLI (`dsdamp-cli`), and the Linux and unsigned Windows packages. This page
tracks what is in the tree and what remains before a final `0.1.0` tag.

## In this tree

- [x] DSF, DFF (DSD64), WAV and FLAC play through the shared core, with M3U, M3U8 and PLS
      playlist expansion in `Open` and `Enqueue`.
- [x] Local system output (`system`), null sink (`null`), Sonos (`sonos`), Cast (`cast`),
      AirPlay 1 (`airplay`), UPnP AV MediaRenderer part 1 (`upnp`) and SlimProto (`slimproto`)
      outputs in `dsdamp-cli`. The skinned window (`dsdamp`) exposes `system`, `sonos`, `cast`
      and `null`.
- [x] Skinned window (`dsdamp`) wired to control API v1–v3 for transport, volume, balance,
      mute, shuffle, repeat, 10-band equalizer, visualiser and playlist editing.
- [x] Bit-perfect mode, headroom (`-12..=0 dB`), fixed volume, clipped-sample counter,
      200 ms format-switch silence and 500 ms format-change prefetch in the engine and control
      API v3.
- [x] SMB, NFS and sacdfs are paths. The player opens whatever the operating system mounted.
      It does not speak SMB, NFS or sacdfs itself. sacdfs is GPL-3.0-or-later, so the engine
      does not link it.
- [x] Read-ahead is 5 seconds of delivered audio, capped at 32 MiB. `State.feed` reports the
      mount kind, the bytes buffered, and how often playback waited on an empty buffer.
- [x] A slow in-memory source stands in for a long play from a NAS, and the null output stands
      in for a DAC. The tests say so. They do not open a share and they do not play to hardware.
- [ ] HTTP input. The plan leaves internet radio until after 1.0, so it is not part of this
      release.

## Still open before the final `0.1.0` tag

- [ ] A two-hour play from sacdfs over SMB with zero read-ahead stalls. The slow-source test
      stands in for it. It does not replace it.
- [ ] A listen on a real DAC. The null output and any capture file stand in for the device.
      A real DAC still has to show native DSD bit order, channel mapping and USB behaviour.
      That listen is the hardware pass, and it is not done.
- [ ] Final `0.1.0` release: fold the changelog, tag, checksums, attestations and trusted
      publishing.
- [ ] Publishing Linux packages to COPR, Flathub and apt. The recipes build and GitHub
      Release assets are published for `v0.1.0-beta.1`; external repositories need accounts.

## What the stand-in does not prove

The buffered tests prove that a reader thread can hide a slow source and that an empty
buffer is counted. They do not prove that a kernel mount stays up for two hours, that a DAC
clock matches the file, or that a USB device accepts the DSD layout. Those stay open, and
no bit-perfect claim is made for a device that has not been listened to.
