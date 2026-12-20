# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the project uses
[semantic versioning](https://semver.org/). Output is deterministic within a release (the
same version, input and settings give the same bytes on every platform and build profile);
every change to output is listed here with its measured effect.
Entries for changes not yet released are fragments in [changelog.d/](changelog.d/README.md)
until the release pull request folds them in.

## Unreleased

### Added

- Network endpoint (#68): `dsdamp-net` (MIT OR Apache-2.0) and `dsdamp-endpoint` (GPL-3.0-or-later). The player sends packed DSD over TCP; the endpoint writes an ALSA device or a capture file and reports buffer underruns and clock underruns separately. Loopback tests compare the capture file with the source. The two-hour stereo DSD256 gigabit run on aarch64 hardware is `scripts/endpoint-soak.sh` and is not part of this change. Protocol version 1 (`docs/net-protocol.md`) is the software contract the tests check; the hardware run can still change it.
- Windows packaging (#63): an unsigned per-user MSI and a portable zip of
  `dsdamp-cli`, built on Windows nightly, on `vMAJOR.MINOR.PATCH` tags and
  when the workflow is started by hand. Artifact names end in `-unsigned`.
  A winget manifest template is in `packaging/winget` and is not submitted.
  No audio output changes.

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

### Added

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
