# dsdamp

[![CI](https://github.com/dsd-toolbox/dsdamp/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/dsd-toolbox/dsdamp/actions/workflows/ci.yml)
[![CodeQL](https://github.com/dsd-toolbox/dsdamp/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/dsd-toolbox/dsdamp/actions/workflows/codeql.yml)
[![MSRV 1.85](https://img.shields.io/badge/MSRV-1.85-orange)](Cargo.toml)
[![Licence: MIT OR Apache-2.0 / GPL-3.0-or-later](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0%20%2F%20GPL--3.0--or--later-blue)](#licence-and-credits)

dsdamp is a bit-perfect audio player for native DSD up to DSD1024, with real-time PCM-to-DSD
and DSD-to-DSD conversion, built on the DSD Toolbox libraries. It has two equal front ends over
one shared core: a Winamp 2.x-style skinned GUI and a command line with a full-screen terminal UI.

**Status: listenable prototype (milestone L1), in progress.** The command line plays DSF, DFF and
SACD ISO images (plain DSD and DST-compressed, via `scarletbook`, streamed on the fly through
the same DSD path as DSF and DFF; stereo by default, `--area multichannel` when the disc carries
one; converted to PCM only on PCM outputs), WAV and FLAC files through the shared core, on the
system output (Bluetooth included), a Sonos speaker or a Chromecast. Converted audio is labelled
as converted; nothing here is bit-perfect yet. DSF and DFF play from DSD64 to DSD1024. AAC, ALAC,
MP1, MP2, MP3, Vorbis, ADPCM, Opus, WavPack, Monkey's Audio, TTA, AIFF, CAF, MP4, Ogg, Matroska,
Wave64, A-law and mu-law were surveyed on 20 December 2026 and are not played. Each verdict is in
[the crate notes](docs/crates.md#formats-surveyed-on-20-december-2026) and
[issue 134](https://github.com/dsd-toolbox/dsdAmp/issues/134).

## Platforms

| System | How | Guide |
|---|---|---|
| Linux, macOS, Windows | Built and tested in CI from source; no release yet (0.1 is planned after milestone M3) | [design](docs/design.md) |
| Linux packages | Fedora RPM, two Flatpaks and a .deb, built in CI, not published | [packaging](docs/packaging.md) |
| Windows packages | Unsigned MSI and a portable zip (`dsdamp.exe` and `dsdamp-cli.exe`), built nightly, on tags and when started by hand. Not a release, and not signed | [Windows packaging](docs/packaging-windows.md) |
| macOS PCM | Nightly build of `dsdamp-cli` on macos-latest (CoreAudio). Not a release and not a DAC. DoP frames are not in this build yet | [design](docs/design.md) |

Native DSD output will be claimed only for DAC and OS pairs tested on real hardware.
The pairs, and the software stand-ins that run until then, are the [DAC matrix](docs/dac-matrix.md).

## Quick start

With Rust 1.85 or later:

<!-- docs-run: skip="no release yet: builds from a clone; the docs tools arrive with 0.1" -->
```sh
git clone https://github.com/dsd-toolbox/dsdamp
cd dsdamp
cargo run --release -p dsdamp-cli -- info "01 - Track.dsf"
cargo run --release -p dsdamp-cli -- play "01 - Track.dsf" "02 - Track.flac"
```

While it plays, type a key and Enter: `p` or `Space` pause or resume, `c` pause, `x` play, `s` or `v` stop, `n` next, `b` or `z` previous, `f` forward 10 s, `r` back 10 s, `R` repeat, `S` shuffle, `q` quit, `Enter` show the position.

`play` and `tui` also take playlists (M3U, M3U8, PLS) and folders. A folder is read with its
subfolders, in natural order (`2` before `10`), up to 10 000 files.

The full-screen terminal UI is the same player:

<!-- docs-run: skip="needs a terminal" -->
```sh
cargo run --release -p dsdamp-cli -- tui "01 - Track.dsf" "02 - Track.flac"
```

It shows the transport, the playlist, the format and a level meter, and it only sends control API commands. Keys are the terminal rows of the keymap (`?` lists them). The mouse clicks the transport buttons, drags the progress bar and scrolls the playlist. `--output` is the same as `play`, including `--output null`. It needs a terminal. Click the output in the first line, or press `u`, to choose another output while playing. Press `/` and type to find an entry in the queue, then Enter plays it. F3 shows file info: for the selected entry in the playlist, otherwise for the track that plays, with what dsdamp does to its samples. Quit while audio is playing asks first; F10 quits immediately.

`play` uses the system's default output (`--output system`): speakers, headphones, or Bluetooth
earbuds once the system routes them. The operating system's mixer handles the stream, so this
path is never bit-perfect, and DSD is converted to PCM first (the output line says so, along
with whether dsdamp resampled and what is known about OS-mixer resampling). Tracks whose rate
the device does not take are resampled (with a bounded FFT resampler for standard ratios and a
windowed-sinc fallback for odd ratios); consecutive same-rate tracks play gaplessly through one
resampler, seeking resets and pre-rolls the resampler, and a mid-track device or format change
rebuilds the output at the new rate from the same position. CI measures the sinc backend,
gapless playback and seek against the FFT path with dsd-measure (the figures are in the changelog). A mono track plays on both channels
of a stereo pair. Building needs the ALSA development files on Linux (`alsa-lib-devel` on Fedora
and RHEL, `libasound2-dev` on Debian and Ubuntu). `--output null` plays into nothing, for tests.
CI uses that null sink as the stand-in for system output, Bluetooth included: a DSD64 track is
labelled converted to PCM, the output line is PCM, and neither line claims bit-perfect playback.
That check stands in for hardware. A listen on a real Bluetooth route is still open.
DSD64 to DSD1024 all become PCM at 88.2 kHz (96 kHz for DSD of the 48 kHz family). dsd2pcm
converts DSD64; the higher rates use a temporary filter in dsdamp until dsd2pcm has them. A seek
in a DSF or DFF file reads it from the start, so far into a long DSD1024 file it takes a while.
If the output cannot be reached, playback stops on the current track and reports that once;
it does not fail the rest of the queue. A file that cannot be read is still skipped.

`convert` turns one file into DSD128, DSD256, DSD512 or DSD1024 and drops the bytes after
counting them (`cargo run -p dsdamp-cli -- convert --rate 128 track.flac`). Playback is
unchanged. The null consumer stands in for a DAC. A real DAC adds bit order, channel mapping
and the USB path. This build does not claim real-time DSD1024: the published converter still
allocates on each push.

A track can be any path the operating system can read, including an SMB or NFS mount and a
sacdfs mount. The player does not contain those clients. A reader thread keeps about five
seconds of audio buffered, and never more than 32 MiB. `State.feed` counts the waits that
happen when that buffer is empty. HTTP input is not in this version. The checks that fill
the buffer from a slow in-memory source stand in for a long play from a NAS and for a DAC.
They do not open a share and they do not play to hardware. What a real DAC still has to
show, and the rest of the 0.1 checklist, is [the release note](docs/release-0.1.md).

To play on a Sonos speaker on the same network:

<!-- docs-run: skip="needs a Sonos speaker on the network" -->
```sh
cargo run --release -p dsdamp-cli -- speakers
cargo run --release -p dsdamp-cli -- play --output sonos --device "Living Room" "01 - Track.dsf"
```

For a Chromecast or other Cast device, use `--output cast --device "Kitchen speaker"`.
For a UPnP AV MediaRenderer, use `--output upnp --device "Living Room DAC"`
(`speakers` lists all three kinds).

For a squeezelite-compatible SlimProto player, use `--output slimproto` (add `--device` with
the player name or MAC address when more than one connects; `speakers --slimproto` listens on
port 3483 for 3 seconds to list them):

<!-- docs-run: skip="needs a SlimProto player on the network" -->
```sh
cargo run --release -p dsdamp-cli -- play --output slimproto "01 - Track.flac"
```

dsdamp listens on TCP port 3483 (and answers extended UDP discovery probes on port 3483).
FLAC and standard-rate integer WAV files are streamed bit-perfect over HTTP; float WAV,
unsupported PCM rates and DSD tracks currently fall back to 24-bit FLAC encoding. Volume,
balance and mute are sent with `audg`.

Each track is converted to 24-bit FLAC (44.1 or 48 kHz for Sonos, up to 96 kHz for Cast), which
the speaker fetches from dsdamp over HTTP. The speaker is told to play once the first two
seconds are converted, and the rest streams to it while it is converted; volume is the
speaker's own. UPnP renderers get the original FLAC, WAV, DSF or DFF file served directly when
their `GetProtocolInfo` lists it (bit-perfect), otherwise 24-bit FLAC up to 192 kHz; volume goes
through `RenderingControl`. Neither kind of speaker has been tried on real hardware yet: if one refuses a
track or stops early, please open an issue with its model and firmware version. The player connects to the speaker before converting. If the connection,
the TLS session or the timeout fails, playback stops on the current track. The firewall must let
the speaker connect back to this computer. Building the network outputs needs cmake and a C and
C++ compiler (libFLAC is built from source).

## Remote control

`dsdamp-cli serve` listens for a front end on another machine. The default is the loopback
interface, port 57056, and the null output. That stand-in does not open a DAC. A real DAC is
still the hardware check in
[issue #7](https://github.com/dsd-toolbox/dsdAmp/issues/7): native DSD, bit order, channel
mapping and a listen on hardware. The message layout is
[the control transport](docs/control-remote.md).

```sh
dsdamp-cli serve --code 135790
dsdamp-cli remote --addr 127.0.0.1:57056 --code 135790
```

`--advertise NAME` publishes the listener over mDNS. The advertisement does not carry the
pairing code. `dsdamp-cli remotes` lists listeners that answer.

`dsdamp-cli serve --headless --output system` is the same listener as a daemon, for a machine
without a screen: it needs no terminal and runs until SIGINT or SIGTERM.
[Headless daemon](docs/daemon.md) covers who can control it and has a systemd user unit.

## Another app

`dsdamp-cli mpd` listens for a subset of the MPD text protocol, so another app can list a
directory, add files and change playback. The default bind is `127.0.0.1:6600` and the default
output is the null output. `--root` is the only directory `add` and `lsinfo` can see. This does
not play to a DAC. A real DAC ([#7](https://github.com/dsd-toolbox/dsdAmp/issues/7)) is what
still confirms native DSD, bit order, channel mapping and a listen on hardware. The commands
are [the protocol note](docs/mpd-protocol.md).

```sh
cargo run --release -p dsdamp-cli -- mpd --root music
```

## Network endpoint

`dsdamp-endpoint` receives packed DSD over TCP and writes an ALSA playback device, or a capture
file. The player sends audio only when the endpoint grants credit, so the output clock paces the
stream. Buffer underruns and clock underruns are counted separately. The capture file matches
the bytes the player sent when both counts are zero. The message layout is
[the protocol note](docs/net-protocol.md).

```sh
cargo run --release -p dsdamp-endpoint -- listen --capture capture.raw
cargo run --release -p dsdamp-endpoint -- send --connect 127.0.0.1:57055 --rate 11289600 --channels 2 --packing DSD_U8 --seconds 1
cargo run --release -p dsdamp-endpoint -- check --capture capture.raw --rate 11289600 --channels 2 --packing DSD_U8 --seconds 1
```

The two-hour stereo DSD256 run over gigabit, on aarch64 hardware, is
[scripts/endpoint-soak.sh](scripts/endpoint-soak.sh). CI does not run it. Loopback tests cover
the capture path. `--alsa` needs the same ALSA development files as the system output, and it
is Linux only.

### The skinned window

The classic main, equalizer and playlist windows, docked in one window:

<!-- docs-run: skip="opens a window" -->
```sh
cargo run --release -p dsdamp -- "01 - Track.dsf" "02 - Track.flac"
cargo run --release -p dsdamp -- --skin MySkin.wsz --zoom 1 --output sonos --device "Living Room"
```

It takes the same `--output` and `--device` as `dsdamp-cli`. The Eject button opens
files or a playlist in the system's own file dialog, and the playlist's Add menu adds files or
a folder; its List menu loads a playlist. You can also drop files and folders on the window to
play them, or on the playlist to add them. The transport buttons, the position bar, volume,
balance, shuffle, repeat and the equalizer (on, preamp, bands, presets) all work. In the
playlist, double-click plays an entry, dragging moves it, Shift and Ctrl select, and Delete or
the Remove menu removes. Winamp's keys work: Z previous, X play, C pause, V stop, B next, up
and down for volume, left and right to seek, M to mute, L to open files, Shift+L a folder and
Ctrl+O a playlist. J opens Jump to File: type any part of a title, artist or file name, and
Enter plays the match. Alt+3 or F3 opens File Info about the selected playlist entry, or about
the track that plays; the I beside the time always shows the track that plays. The desktop's
media keys work too, and its player panel shows the song (`playerctl` on Linux). U, the options button at the left of the
title bar or the O beside the time opens the menu of outputs, which fills up while the network is
searched; the track carries on at the same position on the one you pick. Volume and the equalizer apply to PCM
output only. Click the visualiser to switch between the spectrum, the oscilloscope and off.
The title bar moves the window, and the EQ and PL buttons and the shade buttons open, close
and roll up the windows. `--skin` loads a classic `.wsz` skin, and `--zoom` sets the size (2,
Winamp's double size, at first). Both are remembered, as are the open windows and, except on
Wayland, the window's place; `--skin none` goes back to the built-in skin. Playlist text uses a
bundled Liberation Sans font (SIL OFL 1.1; `LICENSES/OFL-1.1-LiberationSans.txt`) with system
fallback for scripts it lacks.
On Linux it runs on Wayland or X11, loading their libraries at run time. The file dialog there
is the desktop portal's (`xdg-desktop-portal`), or `zenity` when there is no portal.

The window and `dsdamp-cli tui` share what they remember: volume, balance, mute, equalizer,
shuffle, repeat, bit-perfect, headroom, fixed volume, the SACD area, and the queue with the place
in it. The next start shows that queue, stopped; Play goes on from there. Files on the command
line replace it. `dsdamp-cli play` and the other commands neither use nor change any of this. The
files are in `~/.config/dsdamp` ([where else, and what is in them](docs/control-api.md#saved-settings)).

## Documentation

- [Design and decisions](docs/design.md): the crates, the architecture and each decision with its reason
- [Release 1.0 test plan](docs/release-1.0.md): automated stand-ins, and the real-DAC steps that remain
- [DAC matrix](docs/dac-matrix.md): which DAC and OS pairs are checked, and what a real DAC still has to show
- [Network endpoint protocol](docs/net-protocol.md)
- [MPD protocol subset](docs/mpd-protocol.md)
- [Headless daemon](docs/daemon.md)
- [Linux packaging](docs/packaging.md): Fedora RPM, Flatpak bundles and a .deb
- [Windows packaging](docs/packaging-windows.md): unsigned installer and portable zip
- [Crate notes](docs/crates.md): licence, maintenance, advisories and the issues that matter for
  cpal, symphonia, ratatui and rtrb, and the skin crates
- [Rules for contributors and agents](AGENTS.md)
- [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md) · [Provenance](PROVENANCE.md)

## Licence and credits

The library crates (`dsdamp-sink`, `dsdamp-engine`, `dsdamp-control`, `dsdamp-media`,
`dsdamp-net`) are licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option;
`dsdamp-skin`, forked from g-amp, is [MIT](crates/dsdamp-skin/LICENSE-MIT) only, with g-amp's
notice in [its NOTICE](crates/dsdamp-skin/NOTICE). The programs (`dsdamp`, `dsdamp-cli`,
`dsdamp-quality`, `dsdamp-endpoint`) and, later, the ASIO backend `dsdamp-asio` are licensed under
[GPL-3.0-or-later](COPYING). The documentation is licensed under
[CC BY 4.0](LICENSES/CC-BY-4.0.txt). [NOTICE](NOTICE) and [PROVENANCE.md](PROVENANCE.md) list
what comes from elsewhere.

Part of the [DSD Toolbox](https://github.com/dsd-toolbox/dsd-toolbox).
