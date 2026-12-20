[dsdamp](../README.md) › Control API

# Control API

`dsdamp-control` is the versioned API every front end uses. [`API_VERSION`](../crates/dsdamp-control/src/lib.rs)
changes when a command or a state field changes meaning. Old commands keep their meaning.
`Command`, `State`, `Event`, `Repeat` and `Delivery` are `#[non_exhaustive]`.

## Version 1

Version 0 is play, pause, stop, next, previous, seek and `Open`. Version 1 adds the queue,
volume, shuffle, repeat and the format fields below.

### Commands

| Command | Effect |
|---|---|
| `PlayIndex(usize)` | Play that queue entry from the start, including when it is already current. An index past the end does nothing. |
| `Enqueue(Vec<PathBuf>)` | Append files. Does not start playback and does not interrupt the current entry. |
| `Remove(Vec<usize>)` | Remove those entries. Unknown indexes are ignored. If the current entry remains, it keeps playing from the same position and the index is adjusted. If it is removed, the next remaining entry plays, or playback stops when none remain. |
| `Move { from, to }` | Move one entry. `to` is the index after the entry is taken out. The current entry keeps playing and its index follows it. |
| `SetVolume(f32)` | Decibels, clamped to `-80..=0`. `0` is unity. Not a number is ignored. |
| `SetBalance(f32)` | `-1` (left) through `0` (centre) to `1` (right). Not a number is ignored. |
| `SetMute(bool)` | Silence. The decibel value is kept and returns when mute is cleared. |
| `SetShuffle(bool)` | On or off. Turning it on starts a round: the current entry first, then each other entry once. |
| `ToggleShuffle` | Flip shuffle. |
| `SetRepeat(Repeat)` | `Off`, `All` or `One`. |
| `CycleRepeat` | `Off` → `All` → `One` → `Off`. |

`Open` still replaces the queue and plays the first file.

### Queue, shuffle and repeat

The queue in `State` is file order. Shuffle does not reorder that list. It is a play order
in which each entry is used once per round. `Next` follows the round. `Previous` walks back
through the entries actually played, and the next `Next` retraces that path before taking a
new entry. A jump with `PlayIndex` starts a new branch from there.

`Repeat::One` plays the current entry again when it ends. `Next` and `Previous` still move.
`Repeat::All` starts another round after the last entry (a shuffled round does not open on
the entry that just finished when another entry exists). `Repeat::Off` stops at the end of
the round. `Next` on the last entry, while it is still playing, does nothing. While playback
is stopped, `Next` and `Previous` only move the current index.

Editing the queue does not restart the current entry. If the entry that would play next
changes, the one already opened for gapless playback is dropped and the new one is opened.
Samples of the current entry that are already in the output ring stay. The gapless entry is
not mixed into that ring until the current entry ends, so dropping it does not cut what is
audible. A round that wraps, and `Repeat::One`, start the next pass with a fresh open.

### Volume and balance

`State.volume_db`, `State.balance`, `State.muted` and `State.gain_applied` are the values
the front end draws.

The engine applies them only on a local PCM stream, including PCM converted from DSD.
`gain_applied` is false when `OutputInfo.delivery` is `Delivery::Dsd` (native DSD
pass-through; no such output exists yet) and when the renderer owns volume itself (a
network speaker). The stored decibels and mute flag stay, and they apply again on a later
PCM stream.

`0` dB, centre balance and mute off leave the samples untouched: the output callback copies
them and does not multiply. Any other setting multiplies in the callback. A linear ramp of
about 20 ms reaches the new gain, then snaps to it, so a change does not click. Mute ramps
to silence. Balance only turns the louder side down; it never raises a channel above the
volume gain. Centre is exactly unity. The first channel follows the left gain, the second
the right gain, and any further channel follows the volume alone. The loudest gain is
`0` dB (no boost). That is the start-up cap: playback cannot amplify.

The callback does this with atomics. It does not allocate and it does not lock. At unity
it does not multiply.

### Format fields

`TrackInfo` already carries channels, the source encoding (DSD or PCM rate) and the PCM
rate that playback delivers. Version 1 adds:

- `bit_depth`: `Some(1)` for DSD. For WAV and FLAC, the bits the file header declares, when
  the reader can say. `None` when it cannot.
- `bit_rate_bps`: `sample_rate * channels * bit_depth` for that encoding. DSD uses the DSD
  rate. PCM uses the uncompressed rate, so a cover image does not change it. `None` when
  the depth is unknown.

The main window's kHz figure is the source rate (`encoding`), its channel figure is
`channels`, and its kbps figure is `bit_rate_bps / 1000`.

## Version 2

The equalizer and the visualiser are the next version. They are not in version 1.

The equalizer will be on or off, a preamp, ten bands (60, 170, 310, 600, 1 000, 3 000,
6 000, 12 000, 14 000 and 16 000 Hz) and built-in presets. Gains are decibels, clamped, and
smoothed the same way as volume. Off, or every gain at zero, skips the filters. The same
`gain_applied` rule as volume: PCM and conversion only. The callback will clip to full scale
when a boost would pass it. Presets are not files.

The visualiser will not be a `State` field. The callback will append a decimated, fixed-size
rolling window (about 50 ms, allocated when the stream opens) and publish it with atomics.
No lock and no allocation on that path. A front end will poll `Session::visualiser` at its
own frame rate and receive the latest samples plus band levels computed on the caller
thread. Native DSD will publish no frames.

A second opinion on this split disagreed with an unsmoothed callback gain, with a volume
floor that never reaches silence, with deriving bit rate from the file size, and with
calling one version finished before the equalizer exists. Version 1 follows that: the ramp
snaps to the target, mute is separate from the floor, bit rate comes from the encoding, and
version 2 is the equalizer and the visualiser.
