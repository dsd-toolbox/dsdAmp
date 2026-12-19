# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the project uses
[semantic versioning](https://semver.org/). Output is deterministic within a release (the
same version, input and settings give the same bytes on every platform and build profile);
every change to output is listed here with its measured effect.

## Unreleased

### Added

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
- The S1 feasibility spike (`spikes/s1`, throwaway): real-time conversion through dsd-upsample
  with a thread per channel on a simulated device clock, a draft pull-model `Sink` trait and an
  ASIO player on ndsd-asio-sys. Results and the go/no-go on live DSD1024 in `docs/spikes/s1.md`.
- The licence checks accept MIT-only libraries (for `dsdamp-skin`); the rules for window chrome,
  native file pickers (rfd, no egui) and the dsd-measure quality gate in AGENTS.md and
  `docs/design.md`.
- The rule for working an issue under a unique agent identifier (claim comment, label, branch
  name, commit trailer, release, hand-over and stale claims) in AGENTS.md and CONTRIBUTING.md.
- Documentation-only pull requests skip the build, test, MSRV, cargo-deny and CodeQL work; the
  required checks still report.
