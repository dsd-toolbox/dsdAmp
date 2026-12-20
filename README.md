# dsdamp

[![CI](https://github.com/dsd-toolbox/dsdAmp/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/dsd-toolbox/dsdAmp/actions/workflows/ci.yml)
[![CodeQL](https://github.com/dsd-toolbox/dsdAmp/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/dsd-toolbox/dsdAmp/actions/workflows/codeql.yml)
[![MSRV 1.85](https://img.shields.io/badge/MSRV-1.85-orange)](Cargo.toml)
[![Licence: MIT OR Apache-2.0 / GPL-3.0-or-later](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0%20%2F%20GPL--3.0--or--later-blue)](#licence-and-credits)

dsdamp is an audio player for DSD and PCM files built on the DSD Toolbox libraries. It has one
shared core (`dsdamp-engine` behind `dsdamp-control`, API version 3) and three ways to drive it:
a classic skinned window (`dsdamp`), a full-screen terminal UI (`dsdamp-cli tui`) and a command
line (`dsdamp-cli`).

**Status: beta (`v0.1.0-beta.1` published).** Playback supports DSF and DFF (DSD64, converted
to PCM for PCM outputs), SACD ISO images (plain DSD and DST-compressed, via `scarletbook`,
streamed on the fly through the same DSD path as DSF and DFF; stereo by default,
`--area multichannel` when the disc carries one; added on `main` after `v0.1.0-beta.1`), WAV and
FLAC, plus M3U, M3U8 and PLS playlist files. No real DSD DAC has been tested yet, so no
hardware bit-perfect claim is made.

DSF and DFF above DSD64 are refused. AAC, ALAC, MP1, MP2, MP3, Vorbis, ADPCM, Opus, WavPack,
Monkey's Audio, TTA, AIFF, CAF, MP4, Ogg, Matroska, Wave64, A-law and mu-law were surveyed on
20 December 2026 and are not played; each verdict is in
[the crate notes](docs/crates.md#formats-surveyed-on-20-december-2026) and
[issue 134](https://github.com/dsd-toolbox/dsdAmp/issues/134).

## Install

Pre-built packages are on the
[v0.1.0-beta.1 release](https://github.com/dsd-toolbox/dsdAmp/releases/tag/v0.1.0-beta.1).
In `v0.1.0-beta.1`, the RPM, `.deb` and Windows packages installed `dsdamp-cli` only (the
skinned window `dsdamp` was in the Flatpak bundle or built from source). On `main` after
`v0.1.0-beta.1`, the RPM, `.deb`, Windows MSI and portable zip also include `dsdamp`.

| System | Release asset | Contents | Guide |
|---|---|---|---|
| Fedora / RHEL | `dsdamp-0.1.0.beta.1-1.fc44.x86_64.rpm` (`src.rpm` also attached) | `dsdamp-cli` | [packaging](docs/packaging.md) |
| Debian / Ubuntu | `dsdamp_0.1.0.beta.1-1_amd64.deb` | `dsdamp-cli` | [packaging](docs/packaging.md) |
| Any Linux (Flatpak) | `org.dsdtoolbox.DsdAmp.flatpak` | `dsdamp` (skinned window) | [packaging](docs/packaging.md) |
| Any Linux (Flatpak) | `org.dsdtoolbox.DsdAmp.Tui.flatpak` | `dsdamp-cli` (CLI and TUI) | [packaging](docs/packaging.md) |
| Windows 10/11 | `dsdamp-0.1.0-beta.1-x86_64-windows-unsigned.msi` | `dsdamp-cli` (per-user installer, unsigned) | [Windows packaging](docs/packaging-windows.md) |
| Windows 10/11 | `dsdamp-cli-0.1.0-beta.1-x86_64-windows-unsigned.zip` | `dsdamp-cli` (portable zip, unsigned) | [Windows packaging](docs/packaging-windows.md) |
| macOS | Nightly build only (`dsdamp-cli`, CoreAudio) | `dsdamp-cli` | [design](docs/design.md) |

Verify downloads with the release's `SHA256SUMS`:

```sh
sha256sum -c SHA256SUMS --ignore-missing
```

The Windows builds are not code-signed yet, so Windows SmartScreen warns before running them.

### Build from source

With Rust 1.85 or later, `cmake`, a C and C++ compiler (for `libFLAC`), and on Linux the ALSA
development files (`alsa-lib-devel` on Fedora/RHEL, `libasound2-dev` on Debian/Ubuntu):

```sh
git clone https://github.com/dsd-toolbox/dsdAmp
cd dsdamp
cargo build --release --workspace
```

## Quick start

### Skinned window (`dsdamp`)

The classic main, equalizer and playlist windows, stacked in one OS window, wired to control
API v1–v3:

```sh
dsdamp "01 - Track.dsf" "02 - Track.flac"
dsdamp --skin MySkin.wsz --zoom 1 --output sonos --device "Living Room"
```

- `--output` accepts `system`, `sonos`, `cast` or `null` (`--device` names the speaker).
  `airplay`, `upnp` and `slimproto` are in `dsdamp-cli` only for now.
- `--skin` loads a classic `.wsz` skin; the built-in skin fills in anything missing.
- `--zoom` sets the scale (`2` by default, clamped to `1..=4`).
- Drop files (or M3U/M3U8/PLS playlists) on the window to replace the queue, or on the playlist
  to append them.
- Controls: transport buttons, position bar, volume, balance, shuffle, repeat, 10-band equalizer
  (on, preamp, bands, five built-in presets), spectrum/oscilloscope visualiser (click to cycle),
  and playlist editing (double-click to play, drag to reorder, Shift/Ctrl select, Delete,
  Remove and Select menus).
- Keys: `Z` previous, `X` play, `C` pause, `V` stop, `B` next, `Up`/`Down` volume,
  `Left`/`Right` seek 5 s, `M` mute, `Delete` remove selected, `Enter` play selected,
  `Ctrl+A` select all.
- Playlist text uses a bundled Liberation Sans font (SIL OFL 1.1;
  `LICENSES/OFL-1.1-LiberationSans.txt`) with system fallback for scripts it lacks. On Linux it
  runs on Wayland or X11, loading their libraries at run time.

### Terminal UI (`dsdamp-cli tui`)

```sh
dsdamp-cli tui "01 - Track.dsf" "02 - Track.flac"
```

Shows transport, playlist, format and level meters using control API commands only. Keys follow
the terminal rows of `crates/dsdamp-cli/keymap.toml` (`?` or `F1` shows help). The mouse clicks
transport buttons, drags the progress bar and scrolls the playlist. `q` asks before quitting
while playing; `F10` or `Ctrl+C` quits immediately. Omit files to start with an empty queue.
`--output` accepts all CLI outputs below.

### Command line (`dsdamp-cli`)

```sh
dsdamp-cli info "01 - Track.dsf"
dsdamp-cli play "01 - Track.dsf" "02 - Track.flac"
dsdamp-cli speakers
dsdamp-cli speakers --slimproto
```

While `play` runs, type a key and Enter: `p` or `Space` pause or resume, `c` pause, `x` play, `s` or `v` stop, `n` next, `b` or `z` previous, `f` forward 10 s, `r` back 10 s, `R` repeat, `S` shuffle, `q` quit, `Enter` show the position.

`speakers` lists Sonos speakers, Cast devices, UPnP AV MediaRenderers and AirPlay 1 receivers.
Add `--slimproto` to also listen on port 3483 for 3 seconds and list connecting SlimProto
players.

## Outputs and status

No output has been tested on a real DSD DAC yet. Native DSD output will be claimed only for
DAC and OS pairs tested on real hardware ([DAC matrix](docs/dac-matrix.md)).

| Output (`--output`) | Front ends | Audio path | Volume | Status |
|---|---|---|---|---|
| `system` (default) | `dsdamp`, `dsdamp-cli` | OS default output (speakers, headphones, Bluetooth) via cpal. DSD is converted to PCM; OS mixer may resample | Engine (PCM) | Tested via null sink and simulated rate switches; real Bluetooth listen still open |
| `sonos` | `dsdamp`, `dsdamp-cli` | 24-bit FLAC at 44.1 or 48 kHz over HTTP (starts after 2 s encoded); plays via group coordinator | Speaker | Tested on simulated endpoints only |
| `cast` | `dsdamp`, `dsdamp-cli` | 24-bit FLAC up to 96 kHz over HTTP (starts after 2 s encoded); Cast v2 over TLS (self-signed, unauthenticated) | Device | Tested on simulated endpoints only |
| `airplay` | `dsdamp-cli` | AirPlay 1 (RAOP) over RTSP and RTP/UDP; 16-bit/44.1 kHz stereo verbatim ALAC (`et=0` or `et=1`); rejects passwords and AirPlay 2/FairPlay | Receiver (`SET_PARAMETER`) | Tested on simulated endpoints only |
| `upnp` | `dsdamp-cli` | UPnP AV MediaRenderer part 1 (`MediaRenderer:1`). Serves original FLAC, WAV, DSF or DFF over HTTP when `GetProtocolInfo` lists it, else 24-bit FLAC up to 192 kHz | Renderer (`RenderingControl`) | Tested on simulated endpoints only; gapless, OpenHome and DoP fallback not yet included |
| `slimproto` | `dsdamp-cli` | TCP listener and UDP discovery on port 3483. Serves FLAC and standard-rate integer WAV directly over HTTP; float WAV, unsupported PCM rates and DSD fall back to 24-bit FLAC (default max 192 kHz) | Player (`audg`) | Added on `main` after `v0.1.0-beta.1`; tested on simulated endpoints only |
| `null` | `dsdamp`, `dsdamp-cli` | Real-time null sink for testing | Engine | Tested in CI |
| `dsdamp-endpoint` | Standalone binary | Packed DSD over TCP (`dsdamp-net` protocol v1) to ALSA (Linux) or capture file | None | Tested on loopback and capture file; two-hour DSD256 hardware run open |

For network speakers that pull over HTTP (`sonos`, `cast`, `upnp`, `slimproto`), the firewall
must allow the device to connect back to this computer. If an output cannot be reached before
converting, playback stops on the current track and reports the error once instead of failing
the rest of the queue.

```sh
dsdamp-cli play --output sonos --device "Living Room" "01 - Track.dsf"
dsdamp-cli play --output cast --device "Kitchen speaker" "01 - Track.flac"
dsdamp-cli play --output airplay --device "Bedroom" "01 - Track.flac"
dsdamp-cli play --output upnp --device "Living Room DAC" "01 - Track.dsf"
dsdamp-cli play --output slimproto --device "Player" "01 - Track.flac"
```

## Engine features

All playback features live in `dsdamp-engine` and are exposed through `dsdamp-control`
([control API](docs/control-api.md), version 3):

- **Bit-perfect mode** (`SetBitPerfect`): bypasses volume, balance, mute and the equalizer
  while keeping their settings, and fails any track the output cannot take at its own rate
  instead of resampling.
- **Headroom** (`SetHeadroom`, `-12..=0 dB`): lowers DSP paths only (resampled audio, PCM
  converted from DSD, or an active equalizer). Plain PCM paths stay untouched.
- **Fixed volume** (`SetFixedVolume`): holds volume and balance at unity for an external preamp
  while keeping mute, headroom and the equalizer.
- **Overload counter** (`Session::clipped_samples`): counts samples clipped to full scale on
  shaped DSP paths.
- **Gapless and prefetch**: consecutive same-rate tracks share one resampler (FFT for standard
  ratios, `f64`-accumulated windowed-sinc for odd ratios). On `main` (after `v0.1.0-beta.1`),
  when the next entry changes rate or channel count, the engine opens it and decodes its first
  500 ms ahead. Local streams add 200 ms of silence when the format changes.
- **Playlist files**: `Open` and `Enqueue` expand M3U, M3U8 and PLS files (up to 1 MiB and
  10,000 entries). Relative paths resolve against the playlist folder, `file://` URLs are
  decoded, and non-UTF-8 `.m3u` files fall back to Windows-1252. Network URLs are skipped.
- **Read-ahead**: tracks are any path the OS can read, including SMB, NFS and sacdfs mounts.
  A reader thread buffers about 5 seconds (capped at 32 MiB) and reports mount kind, buffer
  fill and stall counts in `State.feed`.

## Remote control, MPD and network endpoint

### Control transport (`serve` / `remote`)

`dsdamp-cli serve` (added on `main` after `v0.1.0-beta.1`) listens on TCP (default
`127.0.0.1:57056`, default output `null`) with a six-digit pairing code and optional
`--advertise NAME` mDNS announcement. See [the control transport note](docs/control-remote.md).

```sh
dsdamp-cli serve --code 135790
dsdamp-cli remote --addr 127.0.0.1:57056 --code 135790
dsdamp-cli remotes
```

### MPD text protocol subset

`dsdamp-cli mpd` listens on `127.0.0.1:6600` (default output `null`). `--root` restricts
`add` and `lsinfo` to one directory. See [the MPD protocol note](docs/mpd-protocol.md).

```sh
dsdamp-cli mpd --root music
```

### Network endpoint (`dsdamp-endpoint`)

`dsdamp-endpoint` receives packed DSD over TCP using `dsdamp-net` protocol version 1 and
writes an ALSA device (`--alsa`, Linux only) or a capture file (`--capture`). Credit-based pull
pacing keeps the endpoint clock in charge. See [the protocol note](docs/net-protocol.md).

```sh
dsdamp-endpoint listen --capture capture.raw
dsdamp-endpoint send --connect 127.0.0.1:57055 --rate 11289600 --channels 2 --packing DSD_U8 --seconds 1
dsdamp-endpoint check --capture capture.raw --rate 11289600 --channels 2 --packing DSD_U8 --seconds 1
```

The two-hour stereo DSD256 gigabit test script is
[scripts/endpoint-soak.sh](scripts/endpoint-soak.sh). CI does not run it.

## Known limits

- **No real DSD DAC tested yet.** Output paths are verified with simulated devices (an ALSA
  loopback matrix) and capture comparisons ([issue #7](https://github.com/dsd-toolbox/dsdAmp/issues/7)).
  No hardware bit-perfect claim is made.
- **No local native DSD output yet.** Direct DSF/DFF streaming currently exists only for UPnP
  renderers that advertise those formats in `GetProtocolInfo`.
- **Formats:** DSF and DFF at DSD64 (converted to PCM), SACD ISO images (plain DSD and
  DST-compressed, via `scarletbook`; added on `main` after `v0.1.0-beta.1`), WAV and FLAC only.
  DSD128+ DSF/DFF are refused; other formats are listed in [docs/crates.md](docs/crates.md).
- **Network outputs:** Sonos, Cast, AirPlay 1, UPnP AV MediaRenderer part 1 and SlimProto have
  been tested only against simulated endpoints. `dsdamp` GUI exposes `system`, `sonos`, `cast`
  and `null` only. UPnP gapless, OpenHome and DoP fallback are not implemented yet.
- **Network input:** no HTTP input in this version; SMB, NFS and sacdfs require OS mounts.
- **Windows:** builds are unsigned; ASIO and WASAPI exclusive native DSD are not shipped in
  this build (tracked on [#17](https://github.com/dsd-toolbox/dsdAmp/issues/17)).
- **macOS:** nightly PCM build only (`dsdamp-cli` over CoreAudio); no release asset or DoP
  frames yet ([#67](https://github.com/dsd-toolbox/dsdAmp/issues/67)).
- **Skinned window (`dsdamp`):**
  - No file pickers yet: drop files on the window or pass them on the command line.
  - No track lengths shown in playlist rows.
  - No main-window or preset popup menus; the preset button steps through the five curves.
  - Settings and the playlist are not saved between runs.
  - Playlist files (`.m3u`, `.m3u8`, `.pls`) can be opened/dropped, but not saved.
  - The three windows are stacked in one OS window (no separate windows, docking or snapping).
  - No media keys or now-playing integration (MPRIS, SMTC).
  - No UI controls yet for bit-perfect mode, headroom or fixed volume (all three are in the
    engine and control API v3).
- **Remote control (`serve` / `remote`):** the TCP transport currently carries control API v1
  and v2 commands/fields; v3 fields and commands are not on the wire yet. `tui` does not drive
  the TCP transport yet.
- **Network endpoint:** no authentication, TLS, discovery or repacking in protocol v1, and not
  wired into `dsdamp-engine` yet.

## Documentation

- [Control API](docs/control-api.md): versioned API (v1–v3), commands, state and read-ahead
- [Control transport](docs/control-remote.md): TCP framing, pairing and mDNS discovery
- [Design and decisions](docs/design.md): crates, architecture and decision log
- [Release 0.1 checklist](docs/release-0.1.md): beta status and what remains before `0.1.0`
- [Release 1.0 test plan](docs/release-1.0.md): automated stand-ins and manual DAC checks
- [DAC matrix](docs/dac-matrix.md): tested stand-ins and open hardware checks
- [Network endpoint protocol](docs/net-protocol.md): `dsdamp-net` protocol v1
- [MPD protocol subset](docs/mpd-protocol.md): commands and limits for `dsdamp-cli mpd`
- [Linux packaging](docs/packaging.md): Fedora RPM, Flatpak bundles and `.deb`
- [Windows packaging](docs/packaging-windows.md): unsigned installer and portable zip
- [Crate notes](docs/crates.md): licence, maintenance, advisories and format survey
- [Rules for contributors and agents](AGENTS.md)
- [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md) · [Provenance](PROVENANCE.md)

## Licence and credits

The library crates (`dsdamp-sink`, `dsdamp-engine`, `dsdamp-control`, `dsdamp-netout`,
`dsdamp-net`) are licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
at your option; `dsdamp-skin`, forked from g-amp, is [MIT](crates/dsdamp-skin/LICENSE-MIT)
only, with g-amp's notice in [its NOTICE](crates/dsdamp-skin/NOTICE). The programs (`dsdamp`,
`dsdamp-cli`, `dsdamp-quality`, `dsdamp-endpoint`) and, later, the ASIO backend `dsdamp-asio`
are licensed under [GPL-3.0-or-later](COPYING). The documentation is licensed under
[CC BY 4.0](LICENSES/CC-BY-4.0.txt). [NOTICE](NOTICE) and [PROVENANCE.md](PROVENANCE.md) list
what comes from elsewhere.

Part of the [DSD Toolbox](https://github.com/dsd-toolbox/dsd-toolbox).
