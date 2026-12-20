[dsdamp](../README.md) › Network endpoint

# dsdamp-net protocol, version 1

The player sends packed DSD to a small endpoint. The endpoint owns the sink, so the DAC
clock is the only clock: the player may send only the bytes the endpoint has asked for.
The endpoint does not resample or repack.

`dsdamp-net` (MIT OR Apache-2.0) is the protocol and both roles. `dsdamp-endpoint`
(GPL-3.0-or-later) is the program: it listens, and it writes an ALSA playback device or a
capture file. The Android endpoint is not part of this version.

Version 1 is the software contract the tests check. It is not a release promise. The
two-hour hardware run is still open; if that run forces a wire change, the version number
moves.

## Limits

- One stream at a time. The listener accepts the next connection only after the current one
  finishes.
- DSD only. Channels are 1 to 8. The bit rate per channel is one of the ten rates below.
- A message payload is at most 65,536 bytes. A larger length is rejected and the connection
  closes. The decoder keeps one fixed buffer of that size and does not allocate to match a
  hostile length.
- The preamble must arrive within 5 seconds of accept. After that, 5 seconds without a player
  message closes the stream, except while the endpoint is draining or aborting a stream it
  already accepted. A quiet peer cannot hold the device.
- The default listen address is `127.0.0.1:57055`. A LAN listener is an explicit choice.
  Version 1 does not authenticate the player and does not encrypt the socket. Anyone who can
  open it can feed the DAC.
- Silence used to fill a device gap is the byte `0x69`. That fill is written only to the ALSA
  device. It is not written to the capture file and it is not part of the byte count.

## Connection

The player connects. Each side then sends the four bytes `DSNE` (the player first). Any other
preamble closes the connection with no reply. Messages follow, each:

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u32` little-endian | Payload length, 0 to 65,536 |
| 4 | `u16` little-endian | Message type |
| 6 | bytes | Payload |

Integers are little-endian. The machines this runs on are little-endian, and the audio bytes
keep the device packing, so the header does not use a second endianness. At stereo DSD1024
(about 11.3 MB/s) a 64 KiB payload is about 6 ms of audio, on the order of 170 messages a
second. The ring, not the message, absorbs jitter. A message rate in that range is intentional.

A short read is buffered until a whole message is present. A length above the cap, a truncated
connection before `Finished`, or a payload of the wrong size is a protocol error: send `Error`
when the preamble has succeeded, then close.

### Types

| Value | Name | Direction |
|---:|---|---|
| 1 | `ClientHello` | player to endpoint |
| 2 | `ServerHello` | endpoint to player |
| 3 | `Pull` | endpoint to player |
| 4 | `Data` | player to endpoint |
| 5 | `Status` | endpoint to player |
| 6 | `Finish` | player to endpoint |
| 7 | `Finished` | endpoint to player |
| 8 | `Error` | either way |
| 9 | `Caps` | player to endpoint, only before `ClientHello` |
| 10 | `CapsReply` | endpoint to player |
| 11 | `Abort` | player to endpoint, after accept |

### Alignment

The stride is `channels × container`. Every `Pull` credit, every `Data` audio length and every
clock period is a multiple of the stride. A short final write after `Finish` may be shorter
than a period and is still a multiple of the stride. It is the end of the stream, not an
underrun. A length that is not a multiple of the stride is a protocol error.

`Data` carries an 8-byte sequence in front of the audio, so the audio in one message is at most
65,528 bytes, then rounded down to a whole number of strides. `ServerHello` announces that
maximum. Stereo `DSD_U32` has stride 8, and 65,528 is a multiple of 8. Eight channels of
`DSD_U32` have stride 32, so the announced maximum is 65,504.

The sequence counts `Data` messages, starting at 0, increasing by 1, with no gap and no wrap.
It is not a byte offset. A two-hour stereo DSD256 stream is about 310,000 messages at this
cap, and the field is a `u64`. Byte counts and underrun counts are `u64` as well. Two hours of
stereo DSD256 is 20,321,280,000 bytes.

### ClientHello

Eight bytes.

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u16` | Version. This document is 1. |
| 2 | `u32` | DSD bit rate of one channel. |
| 6 | `u8` | Channels. |
| 7 | `u8` | Packing, below. |

Bit rates, and the bit each sets in the rate mask:

| Bit | Rate | Family |
|---:|---:|---|
| 0 | 2,822,400 | 44.1 kHz, DSD64 |
| 1 | 5,644,800 | DSD128 |
| 2 | 11,289,600 | DSD256 |
| 3 | 22,579,200 | DSD512 |
| 4 | 45,158,400 | DSD1024 |
| 5 | 3,072,000 | 48 kHz, DSD64 |
| 6 | 6,144,000 | DSD128 |
| 7 | 12,288,000 | DSD256 |
| 8 | 24,576,000 | DSD512 |
| 9 | 49,152,000 | DSD1024 |

Packing, the bit in the packing mask, and the ALSA format of the same layout:

| Value | Mask bit | Name | ALSA format | Container |
|---:|---:|---|---|---|
| 1 | 0 | `DSD_U8` | `DSD_U8` | 1 byte, 8 samples |
| 2 | 1 | `DSD_U16_LE` | `DSD_U16_LE` | 2 bytes |
| 3 | 2 | `DSD_U16_BE` | `DSD_U16_BE` | 2 bytes |
| 4 | 3 | `DSD_U32_LE` | `DSD_U32_LE` | 4 bytes |
| 5 | 4 | `DSD_U32_BE` | `DSD_U32_BE` | 4 bytes |

The ALSA rate is the bit rate divided by the samples in one container (8, 16 or 32).

### Caps and CapsReply

`Caps` has an empty payload. The endpoint answers with `CapsReply` (4 bytes) before the player
has to commit to a layout:

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u8` | Packing mask. |
| 1 | `u16` | Rate mask. |
| 3 | `u8` | Maximum channels, 1 to 8. |

A capture endpoint sets every packing bit, every rate bit and a channel maximum of 8. An ALSA
endpoint sets the bits `hw_params` accepts for the opened device. A player that does not
already know the device sends `Caps` and then one `ClientHello`. It does not search layouts by
reconnecting.

### ServerHello

Seventeen bytes. Sent in answer to `ClientHello`. The masks are filled on accept and on
reject, so a rejected hello still says what the output can take.

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u16` | Version, 1 when accepted. |
| 2 | `u8` | 1 accept, 0 reject. |
| 3 | `u16` | Reject reason, 0 when accepted. |
| 5 | `u32` | Largest audio payload in one `Data` message, a multiple of the stride, 0 on reject. |
| 9 | `u32` | Endpoint ring size, in bytes, 0 on reject. |
| 13 | `u8` | Packing mask. |
| 14 | `u16` | Rate mask. |
| 16 | `u8` | Maximum channels. |

Reject reasons: 1 version, 2 rate, 3 channels, 4 packing, 5 the output refused the format.
On reject the endpoint sends nothing further and closes. On accept it then sends `Pull`.

### Pull

Four bytes: a `u32` credit, a multiple of the stride (or 0). This many additional audio bytes
may be in flight. Credit outstanding plus bytes still in the ring never exceeds the ring.
A `Pull` of 0 is not sent; the endpoint simply waits. The player must not send more audio than
the credit it has been given and not yet used. Credit may be larger than one `Data` payload;
the player splits it.

### Data

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u64` | Message sequence. |
| 8 | bytes | Audio. |

The audio length is a multiple of the stride, at least one stride, and at most the remaining
credit and the announced maximum. The bytes are the device packing. The endpoint copies them.

### Status

Twenty-four bytes. Sent when either underrun count changes, and not more often than once per
period. `Finished` repeats the counts, so a missed `Status` is not the only report.

| Offset | Type | Meaning |
|---:|---|---|
| 0 | `u64` | Buffer underruns since the stream started. |
| 8 | `u64` | Clock underruns since the stream started. |
| 16 | `u32` | Bytes still queued in the ring. |
| 20 | `u32` | Nominal byte rate, `bit_rate × channels / 8`. |

A **buffer underrun** is a period that came due before `Finish`, while the ring held fewer
bytes than that period. The missing device bytes are `0x69` on ALSA. The capture file does not
gain those bytes.

A **clock underrun** is the device reporting that its own buffer ran dry (ALSA `XRUN`,
`EPIPE`), or the capture clock waking more than one period late. The endpoint prepares the
device and continues. A late player is a buffer underrun. A late endpoint or a device xrun is
a clock underrun.

### Finish, Abort, Finished, Error

`Finish` has an empty payload. The player sends it after the last `Data` and sends nothing
else. The endpoint stops granting credit, writes every byte still in the ring, and sends
`Finished`.

`Abort` has an empty payload. The player sends it instead of `Finish` when the tail must not
be played (a later seek stops this way, then opens a new connection). The endpoint discards
audio still in the ring, drops the device, and sends `Finished` with the count of bytes
actually written. Version 1 does not promise a gapless join to the next stream. `Abort` takes
effect by the next period if a device write is already in progress.

`Finished`, twenty-four bytes: `u64` audio bytes written to the sink (not silence, not a
discarded tail), `u64` buffer underruns, `u64` clock underruns.

`Error`, two bytes: a `u16` code. 1 malformed, 2 version, 3 credit, 4 sequence, 5 unexpected
message, 6 cancelled, 7 device, 8 format, 9 idle. No text. The connection closes after it.

## Clock and capture

The endpoint's ring is filled by the socket reader and emptied by the sink thread. That thread
only copies a prepared period out of the ring. It does not allocate, take a lock or read the
socket.

The ring holds 500 ms of audio at the negotiated byte rate, capped at 8 MiB and rounded down
to a whole number of strides. The period is 50 ms on the same terms, at least one stride. The
ALSA and sleep clocks wait until the ring is half full, or until `Finish` or `Abort` arrives
first, so a short test stream still completes and a live stream does not underrun during
prefill.

Four paces share the ring:

- **Immediate.** Bytes already received are written as soon as a full period is queued, and the
  tail is written on `Finish`. This pace does not invent underruns. The loopback test uses it.
- **Sleep.** The capture clock waits one period between writes. A wake more than one period
  late is a clock underrun. An empty ring is a buffer underrun. This is the stand-in when no
  DAC is open.
- **Manual.** A test supplies each period. Used to force a buffer underrun and a clock fault
  without sleeping.
- **ALSA.** `snd_pcm_writei` blocks on the device clock. A short ring writes `0x69` for the gap
  and counts a buffer underrun. `EPIPE` / `XRUN` counts a clock underrun; the device is prepared
  and the period is retried once.

The capture file is the audio bytes written from the ring, in order. Silence stays on the
device, so an underrun cannot change the file. A run that claims to be byte-identical must
also report both underrun counts as zero. `Finished.bytes` is the file length.

## Program

```text
dsdamp-endpoint listen [--listen ADDR] [--capture FILE | --alsa DEVICE] [--clock immediate|sleep] [--once]
dsdamp-endpoint send --connect ADDR --rate RATE --channels N --packing NAME --seconds S [--seed N]
dsdamp-endpoint check --capture FILE --rate RATE --channels N --packing NAME --seconds S [--seed N]
```

`listen` prints `listening ADDR` and, after a stream, `finished bytes=N buffer_underruns=N clock_underruns=N`.
`--once` exits after one stream. `--clock immediate` is the default. `--clock sleep` is the
realtime stand-in for a capture soak. `--alsa` is Linux only and uses the device clock; it is
not combined with `--clock`.

`send` generates a deterministic byte stream (a fixed function of the seed and the byte
offset) and speaks the player role. `check` regenerates that stream and compares it with the
capture file. The two-hour lab run is this trio, not a CI job.

## Tests and the hardware soak

Loopback tests run in CI on the existing Linux x86_64 job (and on the other CI systems, since
they are ordinary TCP tests):

- A stream longer than one message is captured and compared byte for byte with the source.
  Both underrun counts are zero.
- A period is forced while credit is still zero, so no audio can have arrived. The buffer
  underrun count is at least one, and the capture file still equals the source.
- A clock fault is counted on its own and reported apart from a buffer underrun.
- A bad preamble, an oversized length, a rejected rate, a sequence gap and an idle peer close
  the session.
- The decoder is fuzzed (`fuzz/`, target `net_message`).

The two-hour DSD256 stereo run is `scripts/endpoint-soak.sh`. A nightly job on an aarch64
runner plays both roles on one machine (`pair`), with the sleep clock, and compares the
capture through a pipe so the 20,321,280,000 bytes are not stored. That job is a software
stand-in for two machines on gigabit and for a DAC. A real DAC adds the device clock, USB
bit order, channel mapping and a second machine (#7). A late wake is counted and does not
fail the job. A buffer underrun or a byte mismatch does. Pull requests do not run it.

## What version 1 does not do

Authentication, TLS, discovery, repacking, PCM, DoP, more than one stream at a time, a gapless
seek, and the Android endpoint. A player inside `dsdamp-engine` can call this library later;
this version does not wire that in.
