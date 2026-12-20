[dsdamp](../README.md) › Release 0.1

# Release 0.1 checklist

Release 0.1 is a headless Linux player: `dsdamp-cli`, playing files the operating system can
read. This page is the checklist. The tag is not cut here.

## In this tree

- [x] DSF, DFF, WAV and FLAC play through the shared core to the system output, a null output,
      or a network speaker.
- [x] SMB, NFS and sacdfs are paths. The player opens whatever the operating system mounted.
      It does not speak SMB, NFS or sacdfs itself. sacdfs is GPL-3.0-or-later, so the engine
      does not link it.
- [x] Read-ahead is 5 seconds of delivered audio, capped at 32 MiB. `State.feed` reports the
      mount kind, the bytes buffered, and how often playback waited on an empty buffer.
- [x] A slow in-memory source stands in for a long play from a NAS, and the null output stands
      in for a DAC. The tests say so. They do not open a share and they do not play to hardware.
- [ ] HTTP input. The plan leaves internet radio until after 1.0, so it is not part of this
      release.

## Still open before the tag

- [ ] A two-hour play from sacdfs over SMB with zero read-ahead stalls. The slow-source test
      stands in for it. It does not replace it.
- [ ] A listen on a real DAC. The null output and any capture file stand in for the device.
      A real DAC still has to show native DSD bit order, channel mapping and USB behaviour.
      That listen is the hardware pass, and it is not done.
- [ ] The release itself: fold the changelog, tag, checksums, attestations and trusted
      publishing. A review asked not to tag until the real mount and the real DAC have been
      tried.
- [ ] Publishing the Linux packages. The recipes build. COPR, Flathub and apt need the
      owner's accounts. See the packaging note.

## What the stand-in does not prove

The buffered tests prove that a reader thread can hide a slow source and that an empty
buffer is counted. They do not prove that a kernel mount stays up for two hours, that a DAC
clock matches the file, or that a USB device accepts the DSD layout. Those stay open, and
no bit-perfect claim is made for a device that has not been listened to.
