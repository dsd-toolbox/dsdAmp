[dsdamp](../README.md) › Control API

# Control API

`dsdamp-control` is the versioned API every front end uses. [`API_VERSION`](../crates/dsdamp-control/src/lib.rs)
changes when a command or a state field changes meaning. Old commands keep their meaning.
`Command`, `State`, `Event`, `Repeat` and `Delivery` are `#[non_exhaustive]`.

`convert` is a function, not a command. It does not change this version. It turns one file into
DSD and drops the bytes after counting them. The count stands in for a DAC. A real DAC adds bit
order, channel mapping and the USB path. Playback is unchanged.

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

`Open` and `Enqueue` replace an M3U, M3U8 or PLS file with the files it lists
(`playlist_file`, in the core so every front end gets it). Relative entries resolve against
the playlist's folder, `file://` URLs are decoded, and a `.m3u` that is not UTF-8 is read as
Windows-1252. Network URLs are left out until a network source exists. A playlist is at
most 1 MiB and 10 000 entries. One that can't be read is reported with `TrackFailed` and
left out; the other paths still open.

They replace a folder with the playable files in it (`folder`, in the core too): names ending
in `.dsf`, `.dff`, `.wav`, `.flac` or `.iso`, in subfolders as well. An ISO becomes its tracks.
The files of a folder come first, then its subfolders, each in natural order (`2` before `10`,
upper and lower case alike), so the order is the same on every system. Hidden names (a leading
dot) and playlists inside the folder are left out. Links are followed, and each folder is read
once, so a loop ends. At most 10 000 files are used, 32 levels are read and 200 000 directory
entries are looked at. A folder with nothing playable, a subfolder that can't be read and a
limit that was reached are each reported with `TrackFailed`; the rest still opens. Up to 20
subfolders are reported one by one, the others as a count.

A folder is read on its own thread, because a slow network mount can take minutes and the
player has to answer in the meantime. Until it is read:

- the queue stays as it is, the current track plays on, and other commands act on that queue;
- a later `Enqueue` waits, so entries are added in the order they were asked for;
- a later `Open` replaces the request;
- `Stop` lets the folder fill the queue without playing it, until `Play` or `PlayIndex`;
- `Play` with an empty queue waits for the folder.

A request without a folder is handled at once, as before.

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

Version 2 adds the equalizer and the visualiser. Version 1 commands and fields keep their
meaning.

### Equalizer

| Command | Effect |
|---|---|
| `SetEqEnabled(bool)` | On or off. The gains are kept while it is off. |
| `SetPreamp(f32)` | Decibels, clamped to `-12..=12`. Not a number is ignored. |
| `SetEqBand { band, db }` | One band. `band` `0` is 60 Hz, then 170, 310, 600, 1 000, 3 000, 6 000, 12 000, 14 000 and 16 000 Hz. An unknown band is ignored. The same clamp as the preamp. |
| `SetEqPreset(Preset)` | `Flat`, `Rock`, `Pop`, `Jazz` or `Classical`. Sets the ten bands and turns the equalizer on. The preamp is unchanged. |

`State.equalizer` is `on`, `preamp_db` and `bands_db`. The default is off and every gain at
0 dB.

The curves, in decibels from the lowest band, are dsdamp's own:

| Preset | Bands |
|---|---|
| Flat | 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 |
| Rock | 4, 3, 1, −1, −1, 1, 3, 4, 4, 3 |
| Pop | 3, 2, 0, 0, 1, 2, 3, 2, 1, 0 |
| Jazz | 2, 1, 1, 0, 0, 0, 1, 2, 2, 1 |
| Classical | 1, 0, 0, 0, 0, 0, 1, 2, 3, 3 |

Off, or every gain at 0 dB including the preamp, skips the filters and does not clip. That
path stays bit-exact at unity volume. Any other gain is smoothed over about 20 ms and then
snaps, the same idea as volume. A band at 0 dB is skipped exactly. The preamp is a gain in
front of the filters; 0 dB is not multiplied. The callback clips to full scale only on
frames it actually filters or boosts.

Availability is `gain_applied`, the same flag as volume: PCM and conversion only. Native
DSD pass-through and a network speaker keep the settings and do not apply them. The first
two channels are filtered. Any further channel follows volume only. There is no boost past
+12 dB per band and +12 dB of preamp.

### Visualiser

The visualiser is not a `State` field. `Session::visualiser` returns the latest samples and
16 log-spaced band levels. The callback writes a fixed window of 2 048 decimated frames,
about 50 ms, into storage allocated when the stream is created. It uses atomics. It does not
allocate and it does not lock. Levels are computed on the caller thread when the front end
polls, at the front end's own rate. Each level is the louder channel at that band, so a
left and right signal that would cancel if summed still shows. Native DSD publishes no
frames, so the result is empty.
A stopped player is empty too.

A second opinion on the earlier split disagreed with an unsmoothed callback gain, with a
volume floor that never reaches silence, with deriving bit rate from the file size, and with
calling one version finished before the equalizer exists. The ramp snaps to the target, mute
is separate from the floor, bit rate comes from the encoding, and the equalizer and the
visualiser are this version. Equalizer gains ramp and then snap, and the callback clips
only while it is shaping, because a one-pole smoother never gets back to a bit-exact bypass
and an unsmoothed coefficient swap can ring.

## Version 3

Version 3 adds bit-perfect mode, a pause at format changes and the read-ahead report. Earlier commands and fields
keep their meaning.

| Command | Effect |
|---|---|
| `SetBitPerfect(bool)` | On: volume, balance, mute and the equalizer are bypassed, and a track the output cannot take at its own rate fails with `TrackFailed` instead of being resampled. The settings are kept and return when it is turned off. |
| `SetHeadroom(f32)` | Decibels, clamped to `-12..=0`, default `0`. A ceiling applied on DSP paths only: a stream the engine resamples, PCM converted from DSD, or the equalizer away from flat. A plain PCM path is not touched. Not a number is ignored. |
| `SetFixedVolume(bool)` | For an external preamp: volume and balance stay at unity while their settings are kept. Mute, headroom and the equalizer still apply. |

`State.bit_perfect` is the setting. `State.gain_applied` is false while it is on, so a
front end draws volume and the equalizer as inactive. The bypass takes effect at once: the
callback ramps to unity and the equalizer to flat, then copies samples untouched (the same
bit-exact path as unity volume). The rate rule applies from the next track opened, so a
track already playing through the resampler keeps playing.

Bit-perfect here means the engine does not change the samples. What the operating system's
mixer does is reported in `OutputInfo.mixer`, as before; a shared-mode mixer can still
resample or mix.

`State.headroom_db` and `State.fixed_volume` are the settings. `Session::clipped_samples`
counts samples the engine clipped to full scale on the current stream. Only a shaped path
clips (volume, balance, headroom or the equalizer away from unity): it multiplies, then
clips anything past full scale, such as an inter-sample peak from the resampler, and counts
it. The bit-exact path does not look at the samples, so an over there reaches the device
as it is. Headroom is what keeps a DSP path from clipping: -3 dB covers typical
inter-sample peaks, -6 dB leaves room for equalizer boosts.

A new local stream whose rate or channel count differs from the stream before it starts
with 200 ms of digital silence (`FORMAT_SWITCH_SILENCE`), so a DAC that relocks or
switches relays does not click or swallow the first notes. The position counts from the end
of the silence. Gapless tracks of one format, and a stream reopened at the same format, get
none. When the next entry has another rate or channel count, so it can't follow gaplessly,
the engine opens it and decodes its first 500 ms (`PREFETCH`) as soon as the current entry
starts, so the switch does not wait for opening, the DSD-to-PCM filters or the first read.
A queue edit that changes the next entry drops it. A native DSD output, once one exists, uses its idle pattern (`0x69`) for the same
pause; none exists yet (#175).

## Version 4

Version 4 adds changing the output while running. Earlier commands and fields keep their
meaning.

| Command | Effect |
|---|---|
| `SwitchOutput(String)` | Move playback to the output with this identifier. The queue, the index, the position, paused or playing, volume, equalizer, bit-perfect mode, headroom and fixed volume stay. |

| State field | Meaning |
|---|---|
| `output_id` | The identifier of the output in use. Empty for a session started with `Session::start`, which is given a renderer and no name. |
| `switching_to` | The identifier being opened, or `None`. |
| `own_volume` | The output keeps its own volume (a network speaker). |

| Event | Meaning |
|---|---|
| `OutputSwitchFailed { output, error }` | `output` could not be used and why. The output in `output_id` is in use. |

### Identifiers

An identifier is `kind` or `kind:device`: `system`, `null`, `sonos`, `cast`, `roon`,
`slimproto`, `upnp` or `airplay`, and after the colon the device. `OutputId` parses it, writes
it and serialises as that text, so a settings file can hold it. Sonos, UPnP and SlimProto
devices are named by their own identifier (`sonos:RINCON_...`), which survives a new name or
address; Cast and AirPlay devices and Roon zones by name. A name is accepted for every kind,
and no device means the only one on the network. That is what `--output` and `--device` make.
`output_id` always carries the exact one that was opened, so it can differ from the one asked
for. The device part is at most 256 bytes and has no control characters.

### Changing

Opening an output can take seconds (discovery, or up to a minute for a Roon Core that waits for
approval), so it runs on a thread of its own while the current output plays on. Then the player
stops the old output, gives the new one the settings, and carries on from the position reached.
A local output starts at that sample. A network speaker, which can't seek, is given the rest of
the track as one stream; a player that otherwise fetches the original file gets that rest as
FLAC, and the next track is the original again. A paused track is not sent to the new output
until it is resumed, so nothing is heard; until then `State.output` is `None`.

- If the output does not open, playback is not interrupted.
- If it opens but does not start the track, the old output resumes at the same position. The old
  output is kept until the new one has started a track, so this also holds when the change was
  made while paused. After a change made while stopped, only an output that cannot be reached
  goes back: another refusal may be the track's fault and is reported as `TrackFailed`.
- The last of several requests wins. Asking for the output in use cancels a change.
- Dropping the session does not wait for an output being opened.

An output that applies its own volume keeps doing so. AirPlay and SlimProto are set to the
engine's volume when a track starts, and `0` dB there is the device's full volume.

### Listing

`OutputList::discover` returns at once and looks for Sonos, Cast, UPnP, AirPlay and Roon in
parallel. `poll` takes in what has been found; a kind that fails is in `failed` and does not
hold up the others. Entries are only added at the end. The list also has the system's default
output and the output in use. Other local devices are not listed: on Linux the audio library
returns every ALSA alias of a card, and telling the usable ones apart means opening each.
SlimProto players connect to this computer, so they are listed only while its server runs;
otherwise one entry starts the server and waits five seconds for a player. A Roon Core names
its zones only to a paired extension, so it is one entry for the only zone.

The remote transport and the MPD listener do not carry this command, the two fields or the
event.

### True-peak guard

| Command | Effect |
|---|---|
| `SetPeakGuard(bool)` | On: a look-ahead limiter keeps the peaks between samples below full scale on DSP paths. Off, the default, changes nothing. |

A converter draws a curve through the samples, and the curve can pass full scale where no
sample does. The guard looks for that (eight points per sample at 44.1 and 48 kHz, four at 88.2
and 96, two at 176.4 and 192; the samples themselves above that), turns the level down
over 1.5 ms before such a peak to -0.2 dBTP (`GUARD_CEILING_DB`), and lets it return with a time
constant of 0.2 s. All channels get the same gain. It works last, after the equalizer and the
volume, so with the volume down it has little or nothing to do.

It applies where headroom does: a stream the engine resamples, PCM converted from DSD, or the
equalizer away from flat, on an output the engine applies volume on. A plain PCM path and
bit-perfect mode are never touched. While it applies, the sound comes about 1.8 ms later, and a
signal that needs no limiting comes out bit for bit. Switching it while playing cross-fades.

Headroom and the guard do different things: headroom turns everything down by a fixed amount
and leaves the dynamics alone; the guard acts only on the peaks. With both, headroom comes
first.

`State.peak_guard` is the setting. `Session::peak_guard` returns the live `PeakGuardReport`:
`active`, `limited_frames`, `reduction_db` (now), `max_reduction_db` and `true_peak_db` (the
highest true peak that reached it). It counts per stream, like `Session::clipped_samples`, which
stays at zero while the guard works except for overs in the few milliseconds around switching it
on or off.

### Loading a saved session

| Command | Effect |
|---|---|
| `LoadSound(Sound)` | Bring back volume, balance, mute, the equalizer, bit-perfect mode, headroom, fixed volume and the true-peak guard together. Values are clamped like the single commands. An output that keeps its own volume is not turned up or down by it. |
| `LoadQueue { paths, meta, index, position }` | Replace the queue as it was saved, and play nothing. What plays stops, and the entry at `index` becomes the current one (an index past the end is none). The next `Play` starts it at `position`, without a sound from before it. An entry shorter than that starts at the beginning. Files are not opened or looked for, so a missing one stays in the list and fails when it is played. Playlist files and SACD ISOs are not expanded. |

While stopped after `LoadQueue`, `State.position` is the place `Play` will start from. Moving to
another entry, or `Stop`, sets it back to zero. An output that can't be reached keeps it. The
command is in-process: the network transport and the MPD listener don't carry it.

### Saved settings

`Session::restore` reads the saved settings and queue, sends the ordinary commands for them, and
saves changes from then on. It never starts playback. Who calls it is the rule for what is
remembered:

| Front end | Saved settings and queue |
|---|---|
| The skinned window, `dsdamp-cli tui` | Restored at start and saved. Files on the command line replace the saved queue and play; the settings still come back. `--area` wins over the saved area. |
| `dsdamp-cli play`, `serve`, `mpd`, `remote` and the other commands | Neither read nor written. A script gets the same volume every time, and does not replace the queue somebody left in the player. |

An output that keeps its own volume (`State.own_volume`, a network speaker) is not turned up or
down when settings come back, and sound settings changed while it is in use are not saved.
AirPlay and SlimProto have no volume to keep: a track there starts at the restored one. After
a change to an output the engine applies volume on, the current settings are in force and are
saved again.

The file is `settings.json` in dsdamp's config folder: `$XDG_CONFIG_HOME/dsdamp` when that is
set, otherwise `~/.config/dsdamp`, `~/Library/Application Support/dsdamp` on macOS or
`%APPDATA%\dsdamp` on Windows. It is JSON with `"version": 1`:

```json
{
  "version": 1,
  "sound": { "volume_db": -12.5, "balance": 0.0, "muted": false, "equalizer": true,
             "preamp_db": 0.0, "bands_db": [4, 3, 1, -1, -1, 1, 3, 4, 4, 3],
             "bit_perfect": false, "headroom_db": 0.0, "fixed_volume": false,
             "peak_guard": false },
  "shuffle": false, "repeat": "all", "sacd_area": "stereo",
  "queue": { "index": 0, "position_ms": 61000,
             "entries": [ { "path": "/music/01.dsf" },
                          { "path": "/music/Caf%E9.flac", "escaped": true } ] }
}
```

- Paths are absolute. One that is not UTF-8 is written with `%XX` for its other bytes and
  `"escaped": true`. SACD entries also carry their title, artist and length (`meta`).
- A missing key takes its default and a value out of range is brought into it. Unknown keys are
  written back unchanged.
- A missing file is not mentioned. One that is damaged, over 16 MiB or from a newer dsdamp is
  renamed to `settings.json.damaged` or `settings.json.newer` (then `-2` and so on, up to 20) and
  reported, and the defaults are used. If it can't be read or renamed, nothing is saved in that
  run, so it is not overwritten.
- It is written on a thread of its own, at most once a second, and on exit. The position alone is
  written every 30 seconds. After a crash those are the most that is lost.
- It is written beside the old one and renamed, with permissions `0600` on Unix, because it names
  personal files. With two players open the last one to change something wins; one that changes
  nothing does not write.
- The first 100 000 queue entries are kept. If the file would still be over 16 MiB, the queue is
  left out and that is reported.

The skinned window keeps its skin, zoom, open and rolled-up windows and place in `window.json`
beside it, by the same rules (`settings::Store`, `settings::Autosave`). The core knows nothing
of that file.

## Read-ahead report

Version 3 also adds `State.feed`, the read-ahead of the current track. Nothing new is sent: the
player fills the report while a track is open.

| Field | Meaning |
|---|---|
| `mount` | `Local`, `Smb`, `Nfs`, `Sacdfs` or `Other`, from the operating system's mount table. This is the filesystem of the path. A sacdfs mount that sits on another share is `Sacdfs`. |
| `stalls` | Times playback waited because the buffer was empty. |
| `stall_wait` | Time spent in those waits. |
| `buffered_bytes` | Interleaved `f32` bytes in the buffer. |
| `target` | How much audio the reader tries to keep. Five seconds. |
| `byte_cap` | The hard cap, 32 MiB. It wins when five seconds would be larger. |

SMB, NFS and sacdfs are paths the operating system has already mounted. The player does not
speak those protocols. HTTP input is not in this version. While nothing is open, `feed` is
the idle report: local, no stalls, and the same target and cap.

The slow-source tests that exercise this buffer stand in for a long play from a NAS and for
a DAC. They do not open a share and they do not play to hardware. A real soak, and a listen
on a real DAC, are still open.

## From another app

A subset of the MPD text protocol sends these same commands. The command list, the library
directory and what the loopback tests stand in for are
[the protocol note](mpd-protocol.md). The listener does not carry audio.

## Over the network

The same commands and the same state travel over TCP. Pairing, the frame layout and what the loopback tests stand
in for are [the control transport](control-remote.md). The visualiser stays in-process.
## Terminal UI

`dsdamp-cli tui` is a client of this API. It sends the commands above and draws `State`, plus the
levels from `Session::visualiser`. It does not play audio itself. Choosing an output, editing
the queue and seeking are commands. Which row is selected, which rows are marked and whether
help is open stay in the terminal. The local socket transport is not part of this client.
