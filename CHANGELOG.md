# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the project uses
[semantic versioning](https://semver.org/). Output is deterministic within a release (the
same version, input and settings give the same bytes on every platform and build profile);
every change to output is listed here with its measured effect.
Entries for changes not yet released are fragments in [changelog.d/](changelog.d/README.md)
until the release pull request folds them in.

## [0.1.0-beta.2] - 2026-12-23

### Added

- The ALSA playback opener lives in `dsdamp-sink`, and the network endpoint writes through it.
  A test plays one DSD period on ALSA's null plugin. The player still has no named ALSA output.
  A stand-in device owner and the `snd-usb-audio` `dsd_raw` hint are tested without a DAC (#10).
- Network files are paths the operating system has mounted (SMB, NFS, a sacdfs mount).
  A reader thread keeps 5 seconds of audio buffered, capped at 32 MiB, and counts the waits
  when that buffer is empty. The slow-source checks stand in for a long play from a NAS and
  for a DAC; they do not open a share and they do not play to hardware. HTTP input is not
  in this version. The 0.1 tag is not cut; the checklist is `docs/release-0.1.md`.
- `dsdamp-cli convert` turns a PCM or DSD file into DSD128–DSD1024 through dsd-upsample 0.2.0, one thread per channel, and drops the bytes after counting them. A volume of 0 dB leaves the library's −6 dB headroom. The null consumer stands in for a DAC; bit order, channel mapping and a USB device are still open.
- The control API can be driven over TCP from another process, with a six-digit pairing code
  and mDNS discovery. `dsdamp-cli serve` listens and `dsdamp-cli remote` sends the same keys as
  `play`. Loopback tests stand in for a remote on another machine and do not play to a DAC; a
  real DAC is still the hardware check (#7).
- macOS PCM build (#67): a nightly job on macos-latest builds `dsdamp-cli` (CoreAudio through cpal) and opens the default output for a short PCM buffer when the runner has one. This stands in for a DAC. DoP frames are not in this build (#9). A real DAC adds a DoP listen (#7). Native DSD on macOS stays after 1.0.
- Add a SlimProto output (`dsdamp-netout::slimproto`, `--output slimproto`) for
  squeezelite-compatible players: TCP listener and rate-limited UDP discovery responder on
  port 3483, bit-perfect HTTP streaming for FLAC and standard-rate integer WAV files (with
  FLAC fallback for float WAV, unsupported PCM rates, or DSD), play/pause/stop control, and
  `audg` volume/balance/mute handling (#172).
- Prefetch across format changes (part of #177): when the next entry has another rate or
  channel count and can't follow gaplessly, the engine opens it and decodes its first 500 ms
  while the current entry plays. The switch no longer waits for the file to open, the DSD-to-PCM
  filters to start or the first read.
- Added Roon output (`dsdamp-netout::roon`, `dsdamp-cli --output roon --zone NAME`) using the
  official extension API (`SOOD`, `MOO/1` over WebSocket, `com.roonlabs.audioinput:1`, and
  `com.roonlabs.transport:2`) with persisted pairing tokens, in-process fake Core tests, and
  fuzz targets for the SOOD, MOO/1, and WebSocket frame parsers. (#189)
- Open SACD ISO images directly in the engine, GUI, CLI and TUI using `scarletbook` `=1.3.4` (`MIT OR Apache-2.0`, `default-features = false`). Reads track titles, artists and durations from the TOC into `State.queue_meta`, selects stereo by default or multichannel via `Command::SetSacdArea` / `--area multichannel`, and streams plain DSD and DST-compressed tracks on the fly as MSB-first planar DSD64 via `source::open_dsd` (and `source::pack_dsd` for native DSD/DoP packing) through the exact same DSD path as DSF and DFF, with no ISO-specific PCM conversion. Seeks within tracks, shares boundary frames across contiguous tracks for gapless PCM fallback without leaking neighbour bytes into raw DSD, refuses non-SACD ISOs cleanly, verifies bit-for-bit native DSD and DoP captures against direct `scarletbook` extraction and DSF parity, and adds the `sacd_iso` fuzz target. Refs #207.

### Fixed

- Release workflow: `SHA256SUMS` no longer lists itself, files with `~` are renamed to `.` before
  hashing so names match what GitHub stores, and the draft release is downloaded back and checked
  with `sha256sum -c` (#206).
- Packaging: the RPM, `.deb`, Windows MSI (with a Start menu shortcut) and portable zip now ship
  the skinned window (`dsdamp`) alongside `dsdamp-cli`, plus the desktop entry, icon and AppStream
  metainfo on Linux, and the release workflow lists each built package to verify both programs are
  present (#208).
- The GUI Flatpak, RPM and `.deb` launchers now run `dsdamp` on X11 (XWayland
  on Wayland desktops) by removing `--socket=wayland` from the Flatpak manifest
  and unsetting `WAYLAND_DISPLAY` and `WAYLAND_SOCKET` in
  `org.dsdtoolbox.DsdAmp.desktop`, so file drag-and-drop works while winit 0.30
  lacks Wayland drop events (#209).
- Derive the GUI window's inner size and render scale from one `zoom * scale_factor` value and
  update both on `ScaleFactorChanged` (including updating X11 `WM_NORMAL_HINTS` for the
  non-resizable window), fixing clipping under X11 at scale 2.
- Bundle unmodified Liberation Sans (Regular and Bold, SIL OFL 1.1) inside the `dsdamp` binary
  as the default font so playlist text always renders without depending on host fonts, while
  keeping glyph-level system fallback for scripts it lacks (#211).

### Known limits

- Packages: the RPM, `.deb`, MSI and zip now include the window program (`dsdamp`) as well as
  `dsdamp-cli`; beta.1 packages other than the Flatpak held only `dsdamp-cli`. The Windows files are unsigned.
- DSD128 and above is still refused when playing to PCM (#220); DSD64 plays. `dsdamp-cli convert` writes DSD128-DSD1024.
- The window has no file chooser: files are dropped on it (or named on the command line).
- Drag and drop on native Wayland does not work yet (#209); the launchers run the window through X11 (XWayland) until it does.
- Nothing has been listened to on a real DAC yet; outputs to hardware are checked with stand-ins.

## [0.1.0-beta.1] - 2026-12-20

### Added

- AirPlay 1 (RAOP) output in `dsdamp-netout` (`outputs::airplay` and `dsdamp-cli --output airplay`): discovers `_raop._tcp` receivers over mDNS (sharing the browse helper with Cast), plays 16-bit/44.1 kHz stereo verbatim ALAC frames over RTP/UDP with optional RSA-OAEP-SHA1 and AES-128-CBC (`et=1`) or unencrypted (`et=0`) setup, supports pause (`FLUSH`), resume (`RECORD`), stop (`TEARDOWN`), volume (`SET_PARAMETER`), NTP timing replies, RTCP sync and UDP resend requests, and reports resampling in `OutputInfo`. Receivers requiring passwords or AirPlay 2 / FairPlay pairing are rejected with a clear error. Adds `fuzz/fuzz_targets/airplay_reply.rs`.
- Headroom, fixed volume and an overload counter (part of #176, control API version 3):
  `SetHeadroom(db)` lowers DSP paths only (resampled, converted from DSD, or equalized) by up to
  12 dB. `SetFixedVolume(true)` holds volume and balance at unity for an external preamp, and
  keeps mute, headroom and the equalizer. The shaped path now clips overs, such as resampler
  inter-sample peaks, to full scale and counts them. `Session::clipped_samples()` reports the
  count.
- Network endpoint (#68): `dsdamp-net` (MIT OR Apache-2.0) and `dsdamp-endpoint` (GPL-3.0-or-later). The player sends packed DSD over TCP; the endpoint writes an ALSA device or a capture file and reports buffer underruns and clock underruns separately. Loopback tests compare the capture file with the source. The two-hour stereo DSD256 gigabit run on aarch64 hardware is `scripts/endpoint-soak.sh` and is not part of this change. Protocol version 1 (`docs/net-protocol.md`) is the software contract the tests check; the hardware run can still change it.
- Windows packaging (#63): an unsigned per-user MSI and a portable zip of
  `dsdamp-cli`, built on Windows nightly, on `vMAJOR.MINOR.PATCH` tags and
  when the workflow is started by hand. Artifact names end in `-unsigned`.
  A winget manifest template is in `packaging/winget` and is not submitted.
  No audio output changes.


- Control API version 2 (#114): equalizer (on, preamp, ten bands, five built-in presets) and a
  visualiser tap. Both are PCM and conversion only; native DSD pass-through and network
  speakers keep the settings and do not apply them. Off, or every equalizer gain at 0 dB,
  skips the filters, so the default path (equalizer off, 0 dB, centre, mute off) still copies
  samples without multiplying and the resampler quality gate was not re-run. Any other
  equalizer gain ramps for about 20 ms, then snaps, and the callback clips to full scale only
  on frames it shapes. The visualiser is not part of `State`: the callback stores a decimated
  window of 2 048 frames (about 50 ms, allocated when the stream opens) with atomics and
  without allocating or locking, and `Session::visualiser` computes 16 band levels on the
  caller thread. The contract is `docs/control-api.md`.

- Control API version 1 (#114): `PlayIndex`, `Enqueue`, `Remove` and `Move` edit the queue
  without restarting the current entry. `SetVolume` (−80 to 0 dB), `SetBalance`, `SetMute`,
  shuffle and repeat. `TrackInfo` gains `bit_depth` and `bit_rate_bps`. `State` reports
  volume, balance, mute, whether engine gain applies, shuffle and repeat. `OutputInfo`
  reports PCM or DSD delivery. At 0 dB, centre balance and mute off the output callback
  copies samples and does not multiply them, so that path is unchanged and the resampler
  quality gate was not re-run. Any other setting multiplies in the callback (no allocation,
  no lock) after a ramp of about 20 ms that then snaps to the target. Native DSD
  pass-through and network speakers report gain unavailable. The command line `R` cycles
  repeat and `S` toggles shuffle. The contract is `docs/control-api.md`.

- Resampler quality gate (#96): `dsdamp-quality` and `.github/workflows/quality.yml` measure four paths with dsd-measure 0.1.3 on generated signals. Every path decodes to 88,200 Hz and FFT-downsamples to 44,100 Hz. The FFT, gapless and seek paths then resample 44,100 Hz to 48,000 Hz with the FFT backend. The sinc path forces the windowed-sinc backend on that same pair (playback would select the FFT; a 44,101 Hz source was not used, because reaching that rate moves the figures on its own). FFT reference: SINAD 133.940 dB, THD -156.715 dB, A-weighted THD+N -135.624 dB, peak SINAD 128.416 dB, dynamic range (A) 144.318 dB, noise (A) -151.149 dB, noise -149.117 dB, gain error 0.001, lowest level -126.021 dB, worst alias -165.735 dB. The sinc backend matches those figures within dsd-measure's repeatability except THD, which is -151.298 dB (+5.418 dB, repeatability 1.5 dB). The repeatability was not raised. The THD gap is #111. Gapless matches the FFT path in every figure and in the samples (maximum absolute difference 0). Seek at 1 s stays within repeatability (SINAD 134.163 dB, THD -156.130 dB) and matched the FFT samples on the generated noise signal.

- Crate notes (#28): `docs/crates.md` records the vetting of cpal 0.18.2, rtrb 0.4.1, symphonia
  0.6.1 and ratatui 0.30.2. No dependency was added or changed.

- Fuzzing and sanitizers in CI (#84): a `source_read` fuzz target for the engine's DSF, DFF,
  WAV and FLAC sources (seeds written by `fuzz/src/bin/make_seeds.rs`); `fuzz.yml` runs every
  target for 60 s on pull requests and 10 minutes weekly; `sanitizers.yml` runs the sink under
  Miri, the sink, engine and network outputs under ThreadSanitizer, and the network outputs
  (libFLAC FFI) under AddressSanitizer. No audio output changes.

- Resampler lifecycle (#89): gapless playback across consecutive same-rate tracks sharing one
  resampler on the decoder thread (start delay trimmed once per stream, flushed only at stop,
  seek, rate change or end of queue); seeking (`Command::Seek`, `Source::seek` for WAV, FLAC,
  DSF and DFF, `f`/`r` keys in `dsdamp-cli`) with real-time-safe ring flush, resampler reset
  and pre-roll; and mid-track output rebuild on cpal device/format changes (tested with
  `NullSink::with_rate_switch`).

- Bounded resampler and OS-mixer resampling reporting (#87): `Resampler32` caps the FFT block
  size at 4,096 frames on the reduced ratio and falls back to rubato's windowed-sinc resampler
  for odd or co-prime ratios (rejecting invalid rates, channel counts and ratios above 64:1),
  with a co-prime rate test and a `resampler_rate` fuzz target in `fuzz/`. `dsdamp-sink` adds
  `MixerResampling` on `StreamInfo` (WASAPI shared mode opens at the `GetMixFormat` rate and
  reports the exact mixer rate; CoreAudio checks the device rate after opening; Linux ALSA
  `default` / PipeWire / PulseAudio report `MayResample`), `OutputInfo::describe()` displays
  both engine and OS-mixer resampling, and `dsdamp-cli` prints it.

- Chromecast and other Cast devices (#77): `dsdamp-netout`'s `cast` module finds devices with
  mDNS (mdns-sd), speaks the Cast v2 protocol itself (length-prefixed protobuf messages with
  JSON payloads over TLS through rustls with the ring provider: connection, heartbeat,
  receiver and media channels) and plays through the Default Media Receiver, which pulls the
  same 24-bit FLAC stream as Sonos at up to 96 kHz (88.2 kHz for DSD64). A session thread
  answers heartbeats and polls the media status while the player waits. Cast devices present
  self-signed certificates, so the connection is encrypted but the device is not
  authenticated. `dsdamp-control` gets `outputs::cast()` and `outputs::cast_devices()`;
  `dsdamp-cli play --output cast --device <name>`, and `speakers` lists Cast devices too. A
  fuzz target for Cast frames and payloads; the fuzz crate's lock file and its cargo-deny
  policy (`fuzz/deny.toml`) are committed, so `make deny` checks it.

- Sonos speakers (#76): a new library crate, `dsdamp-netout`, with a 24-bit FLAC encoder over
  libFLAC (libflac-sys, built from source), a small HTTP media server for the local network
  (GET, HEAD, byte ranges, CORS, unguessable paths), SSDP discovery, SOAP calls and the XML
  reading they need, and `SonosRenderer`: each track is converted to FLAC at 44.1 or 48 kHz
  (the track's rate halved until it fits), served, and played through UPnP AVTransport on the
  speaker or its group's coordinator. `dsdamp-control` gets `outputs::sonos()` and
  `outputs::sonos_speakers()` (feature `network`); `dsdamp-cli play --output sonos --device
  <room>` and `dsdamp-cli speakers`. Fuzz targets for every parser of what a device sends
  (`fuzz/`). The engine exposes its resampler and constructors for `OutputInfo` and `Progress`
  so renderers can live outside it. CI installs cmake, make and gcc-c++ to build libFLAC.

- System output (#75): `dsdamp-sink`'s `system` module (feature `cpal`) plays through the
  operating system's default output with cpal 0.18.2, including Bluetooth devices the system
  routes; `dsdamp-control`'s `outputs::system()` (feature `system`); `dsdamp-cli play` uses it by
  default (`--output system`). The engine maps channels to the device (mono to both, missing
  channels silent) and resamples to the device's rate with rubato 4.0.0 (FFT resampler, the
  track keeps its exact length). The output is converted audio through the system mixer, never
  bit-perfect. CI builds in Fedora 44 containers, because UBI 10 has no `alsa-lib-devel`.
- The first slice of the shared core for the listenable prototype (#74): `dsdamp-engine` reads
  DSF and DFF (DSD64, converted to 24-bit PCM at 88.2 kHz with dsd2pcm 0.2.1's precise filter,
  frame runs with their neighbours so the samples equal a whole-file conversion), WAV and FLAC
  (dsd2pcm's readers); a player thread with a queue, play, pause, stop, next, previous, state
  and events; `dsdamp-sink`'s PCM stream (lock-free ring, real-time-safe `fill`) and a null
  sink; `dsdamp-control`'s in-process `Session`; `dsdamp-cli play` and `dsdamp-cli info`.
  Every track says whether it was converted. Multichannel files play their front pair.

- The repository (milestone M0): a Cargo workspace with placeholder crates `dsdamp-sink`,
  `dsdamp-engine`, `dsdamp-control` (MIT OR Apache-2.0), `dsdamp-cli` and `dsdamp`
  (GPL-3.0-or-later); the workspace lints, `clippy.toml` and `rustfmt.toml`; cargo-deny with
  one policy for the libraries and one for the programs; `make check`; CI for formatting,
  clippy, docs, tests on Linux, macOS and Windows, MSRV, cargo-deny, CodeQL, zizmor,
  dependency review and Scorecard; the project's decisions in `docs/design.md`.
- The licence checks accept MIT-only libraries (for `dsdamp-skin`); the rules for window chrome,
  native file pickers (rfd, no egui) and the dsd-measure quality gate in AGENTS.md and
  `docs/design.md`.
- The rule for working an issue under a unique agent identifier (claim comment, label, branch
  name, commit trailer, release, hand-over and stale claims) in AGENTS.md and CONTRIBUTING.md.
- Documentation-only pull requests skip the build, test, MSRV, cargo-deny and CodeQL work; the
  required checks still report.
- Simulated DAC matrix: PCM up to 768 kHz, DoP from DSD64 to DSD256, and native DSD where the
  ALSA loopback accepts the format, checked byte for byte against capture. A rate change,
  gapless playback and a seek are part of the same stand-in. A real DAC listen is still open,
  so this is not a bit-perfect claim.
- DSD packers (#9): `DSD_U8`, `DSD_U16_LE/BE`, `DSD_U32_LE/BE`, DoP and ASIO `Int8` LSB1/MSB1.
  The oldest sample is the most significant bit of a wire byte. DSF bytes are reversed onto that
  wire and split out of 4,096-byte channel blocks. DoP keeps the marker (`0x05`, then `0xFA`) in
  the top byte of a little-endian 32-bit sample. A capture sink records the packed bytes and a
  null sink counts them. The driver `Sink` trait and a clock-paced null are not in this change.
- `dsdamp-cli tui` is a full-screen terminal UI: transport, playlist, format readout and
  visualiser levels. It sends control API commands only. Keys come from the keymap. The mouse
  clicks the transport, drags the progress bar and scrolls the playlist (#12).
- `dsdamp-skin` (#14): classic Winamp 2.x skins, forked from g-amp's MIT `gamp-skin` and
  `gamp-ui` crates. Loads `.wsz` skins within size limits through a bounded zip reader of its
  own, draws and hit-tests the main, equalizer, playlist and generic windows headless, and
  draws its built-in skin from code. A new fuzz target (`wsz_skin`) and golden renders cover
  it. New dependencies: image, skrifa, ab_glyph_rasterizer, miniz_oxide and serde
  (docs/crates.md). No audio output changes.
- The skinned window (`dsdamp`, part of #15): the main, equalizer and playlist windows drawn
  with `dsdamp-skin` in a winit window through softbuffer, a client of the control API. It
  handles transport, seeking, drag-and-drop, the window shade and EQ/PL toggles, and `--skin`.
  No audio output changes.
- The skinned window now drives the whole control API (part of #15 and #56): volume and
  balance sliders, shuffle and repeat, the equalizer (on, preamp, ten bands, the presets), the
  main window's spectrum analyser and oscilloscope from the core's visualiser, and the
  playlist's double-click to play, drag to reorder, Shift and Ctrl selection, Delete, the
  Remove and Select menus. Winamp's keys work (Z X C V B, arrows for volume and seeking, M to
  mute). Files dropped on the playlist are added; elsewhere they replace the queue. The kbps
  figure shows high rates as `1M4` or `45M`, and the title names a DSD or 100 kHz+ rate.
- Another app can drive the player with a subset of the MPD text protocol. `dsdamp-cli mpd`
  listens on the loopback interface. `add` and `lsinfo` stay inside one library directory.
  Loopback tests on the null output stand in for that app and do not play to a DAC; a real
  DAC is still the hardware check (#7). An OpenHome renderer is not in this version.
- docs: add the tracker read and vetting note for `ndsd-asio-sys` 0.2.5 to `docs/crates.md`
  (spike only; do not adopt as a production dependency).
- Linux package recipes (#40): a Fedora source RPM that vendors its crates and builds
  offline, Flatpak bundles for the GUI (`org.dsdtoolbox.DsdAmp`) and the terminal program
  (`org.dsdtoolbox.DsdAmp.Tui`) from `make flatpak`, and a .deb recipe. CI builds each
  package. Publishing is left for a later issue. No audio output changes.
- docs: draft an upstream proposal for native DSD mode in `cpal`'s ASIO host in
  `docs/upstream/cpal-asio-dsd.md` (not filed upstream; waits for the owner).
- Release 1.0 test plan (#64): `docs/release-1.0.md` and `scripts/release-1.0.sh`. The script runs the null-sink and capture-file checks that stand in for the H1 listen. A nightly job runs it. The real-DAC steps are listed and are not run (#7). Attestations, checksums and the tagged-commit run stay open.
- DSD2048 as `DSD_U32` (2,822,400 frames per second) is checked through the in-memory capture.
  The stored bytes match the vector, a silence pad is not stored, a gapless join is the
  concatenation and a seek is the tail. A real device and a two-hour live conversion stay open.
- The null sink stands in for system output, Bluetooth included. A DSD64 track played
  through it is labelled converted to PCM, the output is PCM, and the label does not claim
  bit-perfect playback. A listen on a real Bluetooth route is still open. DSD128 and above
  stay refused until a newer dsd2pcm is published (0.2.1 converts DSD64 only).
- UPnP AV MediaRenderer output (`--output upnp --device NAME`, listed by `dsdamp-cli speakers`): discovers renderers via SSDP, serves the original FLAC, WAV, DSF or DFF file directly over HTTP when listed in `GetProtocolInfo` (bit-perfect, echoing the renderer's MIME token) or falls back to 24-bit FLAC up to 192 kHz, supports play, pause, stop, next and `RenderingControl` volume/mute, and shares UPnP discovery, TCP reachability, clock and DIDL-Lite helpers with Sonos (#171).
- Bit-perfect mode (#175, control API version 3): `SetBitPerfect(true)` bypasses volume,
  balance, mute and the equalizer while keeping their settings, and a track the output can't
  take at its own rate fails instead of being resampled. `State.bit_perfect` reports it.
- A local stream whose rate or channel count differs from the one before starts with 200 ms
  of silence, so a DAC that relocks doesn't click or swallow the first notes. The position
  counts from the end of the silence.
- M3U, M3U8 and PLS playlists (part of #180): `Open` and `Enqueue` expand a playlist into the
  files it lists, so every front end gets them. Relative entries resolve against the
  playlist's folder, `file://` URLs are decoded, and a `.m3u` that isn't UTF-8 is read as
  Windows-1252. Reading is bounded (1 MiB, 10 000 entries) and has a fuzz target,
  `playlist_file`.
- Release workflow: a `v*` tag checks that the tag matches the workspace version and that the
  changelog fragments are folded, builds the RPM (with the source RPM), the `.deb`, both
  Flatpak bundles and the unsigned Windows MSI and zip, and creates a draft GitHub Release with
  them and `SHA256SUMS` (a pre-release for a tag such as `v0.1.0-beta.1`). The Linux packaging
  workflow now keeps its packages as artifacts. The Windows build accepts a pre-release version
  and uses its numeric part as the MSI version.

### Changed

- Dependabot also updates the hash-pinned zizmor requirement. AGENTS.md lists the pins
  it cannot bump (container image digests, cargo-deny, rustup-init, `RUST_STABLE`) and
  says to move each version with its checksum.
- NOTICE names the copied zizmor requirements file, `rust-setup.sh` and
  `fuzz-smoke.sh`, matching PROVENANCE.md.
- The allowed crate licences live in `.github/scripts/crate-policies.py`. The licence
  check, cargo-deny and the MSRV job read it, and it checks that each crate's licence
  files match the root texts for its SPDX expression.
- `docs/design.md` links the development plan and records that conversion stays
  CPU-only. The open question about reopening GPU offload is removed.
- Each crate directory carries the licence text it will be published with:
  `LICENSE-MIT` and `LICENSE-APACHE` for the MIT OR Apache-2.0 crates, `COPYING` for
  the GPL-3.0-or-later crates. The copies match the texts at the repository root.
- Playback keys (#92): one keymap table (`crates/dsdamp-cli/keymap.toml`) drives the command
  line and the help text, and lists the terminal UI and the skin window for when they are
  built. The command line keeps `b` previous, `s` stop and `f`/`r` seek 10 s, and gains `z`
  previous, `v` stop, `x` play and `c` pause. `R` cycles repeat and `S` toggles shuffle.
  Space then Enter toggles pause. No audio output changes.
- Network outputs (Sonos, Cast): hardened input handling. Device text is bounded and has control
  characters removed; description and coordinator URLs are checked; discovery runs in parallel
  under one deadline; the media server limits head time and connections per peer; track files
  live in a private per-run directory. No audio output changes.
- Contributors: closing an issue removes its `status:` label, so a status search lists only
  open work. A merged pull request that finishes an issue is named in the closing comment.
  An issue that stays open says what remains, and its status is `blocked` or `fixed on main`
  rather than `ready`.
- Contributors: changelog entries are now fragments in `changelog.d/` (one file per entry,
  `<issue>.<section>.md`), folded into `CHANGELOG.md` by the release pull request, so pull
  requests no longer conflict on `CHANGELOG.md`. CI checks that a code change adds one.
- Sonos and Cast start a track once its first two seconds are encoded, instead of after the
  whole track (#129). The rest streams to the speaker while it is encoded; a request for part
  of the file waits until it is complete. An encoder failure after the start ends the track
  with an error, and skipping cancels the encode.
- The played formats are unchanged: DSF and DFF at DSD64, WAV and FLAC. An SACD image is not opened. Other formats surveyed on 20 December 2026 stay out until a decoder passes the crate notes.
- CI: the workflows behind the required checks (`ci`, `msrv`, `cargo-deny`, `zizmor`,
  `codeql`) also run for the merge queue (`merge_group`), so a queue can replace the rule that
  every branch be up to date with `main`. AGENTS.md says how to merge through the queue.
- CI: the macOS and Windows test jobs run in the merge queue and on `main`, not on every pull
  request push; on a pull request a stand-in job reports their check names as passed. The
  organisation's macOS and Windows runners are few.

### Fixed

- An unreachable output stops the queue once (#94). The player reports that and stays
  on the current track, instead of failing every later entry. A file that cannot be
  read is still skipped. No audio output changes.
- Sonos and Cast check that the speaker can be reached before encoding a track (#94).
  A failed connection, TLS handshake or timeout stops the queue once. A speaker that
  answers and then refuses the track, or sends a reply the player does not accept,
  fails that track only. No audio output changes.
- Sinc resampler THD (#111): the windowed-sinc backend builds its coefficients and accumulates the 256-tap kernel in `f64`, then stores `f32`. The window (squared Blackman-Harris), the length and the cubic phase-table interpolation are unchanged. dsd-measure 0.1.3, gate profile, 44,100 Hz to 48,000 Hz. Before: THD -151.298 dB (FFT -156.715 dB, +5.418 dB, repeatability 1.5 dB). After: THD -158.913 dB (-2.197 dB against the FFT). SINAD 133.840 dB to 137.251 dB, A-weighted THD+N -136.005 dB to -138.952 dB, peak SINAD 128.350 dB to 129.072 dB. Dynamic range, both noise figures, gain error and the lowest level stay on the FFT figures. The worst alias image stays at -165.7 dB. Gapless and seek are unchanged.
- Seeking while the output callback is slow or stalled no longer discards the audio decoded
  after the seek. The callback drops only samples committed before the seek (atomics, no lock
  or allocation on the callback) and keeps samples pushed after that mark. The seek still waits
  at most 250 ms for a prompt callback, then continues. When the callback runs within that
  wait, the played audio is unchanged.
- Cast (#95): when the receiver app quits (idle timeout, another sender), its transport id and
  media session are dropped, so the next track launches the app again instead of loading to
  the dead session and timing out.
- Sonos (#99): a speaker's zone group reply is followed only to a coordinator that discovery
  found (same UUID and address); otherwise commands go to the speaker itself.
- PCM source length bound (#100): `PcmSource::read` stops at `TrackInfo::frames` so a FLAC file
  holding audio frames past its STREAMINFO sample count stops at the header's stated length
  instead of running past its reported duration, and `fuzz/fuzz_targets/source_read.rs` asserts
  this bound. Files whose STREAMINFO states 0 (unknown length) still play to the end because
  `dsd2pcm` counts their frames on open. Valid files are unaffected.
- The `resampler_rate` fuzz target builds again: it widened a `usize` to `u128` with
  `u128::from`, which does not exist. It now widens the frame count's original `u8`.

