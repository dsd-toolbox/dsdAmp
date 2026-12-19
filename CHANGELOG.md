# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the project uses
[semantic versioning](https://semver.org/). Output is deterministic within a release (the
same version, input and settings give the same bytes on every platform and build profile);
every change to output is listed here with its measured effect.

## Unreleased

### Added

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
