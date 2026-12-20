[dsdamp](../README.md) › Design

# Design and decisions

The full plan, with the review of the original proposal, the reuse inventory and the
milestones, is [the dsdAmp development plan](https://github.com/dsd-toolbox/dsdamp/issues/1)
(19 December 2026). This page records what the repository has decided, each with its
reason. Major decisions also get a row in the DSD Toolbox's DECISIONS.md.

## Architecture: one core, thin front ends

Every feature lives in the shared core: `dsdamp-engine`, behind the versioned control API in
`dsdamp-control`. The command line and terminal UI (`dsdamp-cli`), the Winamp-style GUI
(`dsdamp`) and later the Android remote are clients of that API and hold no playback, library,
playlist, conversion or settings logic. Window chrome (positions, docking, shading, which
windows are open) is the front end's own state and stays out of the control API, which carries
only what every front end shares. A feature is done when it is in the core and the
control API with tests there; each front end then exposes it, and a parity checklist in CI
fails while one lacks it. The command line's subcommands double as the core's integration
tests.

## Crates

| Crate | Kind | Licence | Milestone |
|---|---|---|---|
| `dsdamp-sink` | library: DSD and PCM frame formats, packers, the `Sink` trait, capture and null sinks; backends behind features | MIT OR Apache-2.0 | M1 |
| `dsdamp-engine` | library: sources, conversion chain, threads, telemetry; no platform code | MIT OR Apache-2.0 | M2 |
| `dsdamp-control` | library: the versioned control API | MIT OR Apache-2.0 | M2 |
| `dsdamp-cli` | program: command line and TUI | GPL-3.0-or-later | M2, M4 |
| `dsdamp-quality` | program: resampler paths for the dsd-measure gate | GPL-3.0-or-later | CI |
| `dsdamp` | program: the skinned GUI (winit + softbuffer + tiny-skia) | GPL-3.0-or-later | M6a |
| `dsdamp-skin` | library: `.wsz` skins, pixel-exact drawing and hit-testing (fork of g-amp's `gamp-skin` and `gamp-ui`), size-limited and fuzzed | MIT | M6a, added then |
| `dsdamp-asio` | library: the ASIO backend, native DSD on Windows | GPL-3.0-or-later | M6b, added then |
| `dsdamp-net`, `dsdamp-endpoint` | library and program: the network endpoint | MIT OR Apache-2.0; GPL-3.0-or-later | after 1.0 |

The crates that M0 creates are placeholders, so the CI, the lints and both licence policies
apply from the first line of code.

## Decisions

| Date | Decision | Why |
|---|---|---|
| 2026-12-19 | A new repository, `dsd-toolbox/dsdamp`, public, not the empty `dsd-toolbox-app` | The owner decided. dsdamp is its own product; every toolbox repository is public, and CodeQL, Scorecard and rulesets need a public repository on the organisation's plan. |
| 2026-12-19 | The name is `dsdamp`; the GUI and the CLI/TUI are equal front ends developed side by side over one core | The owner decided, from the lesson of the dsdbox project: one shared core driving every front end is what keeps them at feature parity. |
| 2026-12-19 | Licence split: libraries MIT OR Apache-2.0; the programs and the ASIO backend GPL-3.0-or-later; enforced by two cargo-deny policies | The owner confirmed. It is the toolbox's own pattern (permissive libraries, GPL sacdfs). Since late 2025 the ASIO SDK is GPL-3.0-or-later or proprietary, so the code built on it must be GPL; keeping it in its own crate leaves every library permissive. The GPL keeps the programs and their derivatives open, while DAC makers and other projects can reuse the libraries. Apache-2.0 is compatible with GPL-3.0 but not GPL-2.0, so the programs take version 3. AGPL is not needed. |
| 2026-12-19 | cargo-deny runs once per crate, with `deny.toml` (permissive only) for the libraries and `deny-programs.toml` (GPL-3.0-or-later allowed) for the GPL crates. `.github/scripts/crate-policies.py` is the one list of allowed licences, which deny config each uses, and which licence texts the crate directory must carry; `deny.sh`, the licence check and the MSRV job read it | cargo-deny applies one policy per run. With each crate as its own graph root, a library that depends on a GPL crate fails its own run (checked by hand on 2026-12-19 with a throwaway GPL crate). A crate with any other licence fails the script, so a new licence needs a decision first. The MSRV job's "libraries" are the `deny.toml` crates, so a GPL library such as `dsdamp-asio` stays with the programs and that set can keep a lower toolchain. |
| 2026-12-19 | GUI: g-amp's MIT `gamp-skin` and `gamp-ui` crates, forked and owned as `dsdamp-skin` (MIT only, keeping g-amp's notice), drawn into a winit window through softbuffer and tiny-skia (a pixel buffer); native file pickers through rfd, and no egui. Not Tauri, though Tauri is the toolbox's usual desktop UI | The owner decided. Winamp skins are bitmaps with region masks, and g-amp's crates already parse `.wsz` skins and draw and hit-test every window pixel-exactly with no window system and no audio code: a View state in, a Control out, which fits the control API directly. That reuses about 3,400 lines of working Rust instead of rebuilding the skin engine in a web view, keeps the GUI in one language with the core, and the same renderer runs on Android through winit for the remote. The crates are forked rather than depended on because g-amp has one maintainer and they are not on crates.io; the fork adds size limits and a fuzz target (untrusted skins). NeoAmp has no licence, so it is a behaviour reference only; Webamp (MIT) is the reference for skin parsing and layout. Not chosen: Tauri (a second language and a web view for bitmap skins), slint (GPL-3.0-only or its own licences). |
| 2026-12-19 | Audio output: cpal for PCM; native DSD through direct backends where cpal has none (ALSA, ASIO, CoreAudio) | cpal is the toolbox's decided audio output. Its native DSD formats work on the ALSA host only, and the ASIO host cannot switch a driver into DSD mode, so `dsdamp-sink` adds native-DSD backends beside it and uses cpal for every PCM path. |
| 2026-12-19 | rubato 4.0.0 (not 5.x) for sample-rate conversion; CI containers for the jobs that build the system output are Fedora 44, not UBI 10 | rubato 5.x needs Rust 1.87 and the MSRV is 1.85; 4.0.0 has the same FFT resampler and builds at 1.85. Move to 5.x when the MSRV rises. UBI 10 has no `alsa-lib-devel` (checked 2026-12-19), which cpal needs on Linux; Fedora has it and is on the Red Hat first list. |
| 2026-12-19 | Network speakers (Sonos now, Chromecast next) live in a library crate of their own, `dsdamp-netout`, as engine `Renderer`s: the track is converted to 24-bit FLAC with libFLAC (libflac-sys) at a rate the target takes (the track's rate halved until it fits: 44.1 or 48 kHz for Sonos), written to a temporary file and served by a small HTTP server bound to the one local address that reaches the speaker. UPnP control (SSDP, SOAP, the XML it needs) is written here, not taken from rupnp | A speaker pulls audio at its own pace, so it is a renderer, not a sink. A whole-file conversion first is the simplest correct start (Content-Length, ranges, seeking by the speaker); streaming while converting can follow. rupnp is async (tokio) and would bring a runtime and its dependency tree into a library for five SOAP calls; the hand-written parsers are size-limited and fuzzed. libflac-sys builds libFLAC from source, so building needs cmake and a C and C++ compiler. |
| 2026-12-19 | Cast control is written here (protobuf framing by hand, JSON through serde_json, TLS through rustls with the ring provider), not taken from rust_cast; discovery uses mdns-sd | rust_cast 0.21.0 builds its protobuf code with protobuf-codegen pinned exactly (=3.7.2) and takes rustls with default features, which brings aws-lc (cmake and, on Windows, NASM) into every build; the Cast message is six fields and the sender side needs about ten JSON messages. ring has no post-quantum key exchange, which Cast devices do not offer either. Cast devices present self-signed certificates, so the session is encrypted but the device is not authenticated, the same trust as the local network it was found on. |
| 2026-12-19 | Before any crate is adopted, its issue tracker is read (response time, oldest unanswered bug, open data-loss bugs, last real fix) and a short vetting note goes in the pull request | The toolbox rule, after a crate with unanswered data-loss bugs cost a day elsewhere. |
| 2026-12-19 | Crate notes for cpal 0.18.2, rtrb 0.4.1, symphonia 0.6.1 and ratatui 0.30.2 live in docs/crates.md. cpal 0.18.2 and rtrb 0.4.1 stay (both already in the tree). symphonia 0.6.1 waits for a release that fixes the hostile-input panics and the unbounded Vorbis allocation. ratatui 0.30 is for the GPL program only, once that program is built with Rust 1.88 or newer; the library MSRV stays 1.85. cargo-deny was already here | The toolbox vetting rule, written down so a later pull request can link the evidence. The 19 December 2026 deny run on the default-feature graph passed the library policy on Linux; Windows-only crates and the optional backends were not in that run. |
| 2026-12-19 | `dsdamp-skin` is MIT only, not MIT OR Apache-2.0; the licence checks accept MIT for libraries | The owner decided. It is a fork of g-amp's MIT crates; keeping their licence and notice unchanged is the simplest correct reading of the MIT terms, and MIT is as permissive for users of the library. |
| 2026-12-19 | Native file pickers through rfd; egui is dropped | The owner decided. The only unskinned dialogs dsdamp needs are file and folder pickers, which rfd gives in each platform's native form (GNOME, Windows, macOS), so a second GUI toolkit is not worth its dependencies. |
| 2026-12-19 | Window chrome stays out of `dsdamp-control` | The owner decided. Positions, docking, shading and which windows are open differ by front end (a terminal has none), so they are the front end's state; the control API carries what every front end shares. |
| 2026-12-19 | A dsd-measure quality gate, at a pinned version, for every change that alters audio output | The owner decided. Audio quality is measured, not claimed, as across the toolbox; pinning the tool keeps results comparable between changes, and a version bump is its own pull request. |
| 2026-12-19 | A seek discards only samples the producer committed before the request. The output callback does it with atomics and keeps samples committed after the mark. The seek waits at most 250 ms for a prompt callback, then continues either way | A boolean that clears the whole ring drops audio decoded after the seek when the callback is slower than the wait. Waiting with no bound deadlocks a stalled device. The callback still does not lock or allocate. |
| 2026-12-19 | Edition 2024, MSRV 1.85; CI pins stable 1.100.0 (`RUST_STABLE`) | A new project takes the current edition, as sacdfs did (1.85). The libraries are checked at the MSRV on their own as well as with the whole workspace, so they can keep a lower MSRV if the GUI and TUI stacks later need a newer Rust. |
| 2026-12-19 | `multiple-versions = "deny"` from the start | The toolbox rule. winit and the GUI stack will need a few `skip` entries, each with its reason beside it. |
| 2026-12-19 | Nothing is published to crates.io before release 0.1 (after M3) | `publish = false` in the workspace until the release workflow with trusted publishing exists. |
| 2026-12-19 | The resampler quality gate compares the sinc backend with the FFT backend on 44,100 Hz to 48,000 Hz and does not raise dsd-measure's repeatability | A 44,101 Hz source cannot be compared on the same files without mislabelling the rate or resampling onto that grid first, and both of those move the figures on their own. Forcing the sinc backend on the rate pair that playback resamples with the FFT measures the filter itself. The repeatability stays where dsd-measure published it. |
| 2026-12-19 | Conversion stays CPU-only; GPU offload is not reopened | The owner decided. The toolbox's November 2026 decision stands. Higher live rates come from CPU headroom (U2), including a per-channel pipeline, not from a GPU. |
| 2026-12-19 | Playback keys live in one table, `crates/dsdamp-cli/keymap.toml`. The command line dispatches it and help text is rendered from it. The terminal UI and the skin window are rows in that table until those fronts exist. Repeat and shuffle are named and not performed until the core has those commands | The family key contract: one table, so the keys and the help cannot drift apart. A shared crate waits until a second program would load the same file. |
| 2026-12-20 | The sinc backend keeps its window, length and cubic phase table, and accumulates in `f64` | `f32` accumulation of the 256-tap kernel was the THD gap (#111). A shorter kernel or a wider window moved those harmonics by weakening the stopband, and a longer kernel exceeds the 8,192-frame delay bound at 64:1. With `f64` coefficients and accumulation, stored back as `f32`, THD at 44.1 to 48 kHz is -158.913 dB against the FFT's -156.715 dB. No other gated figure is worse. |

## Resampling limits (L1)

- The resampler runs on the decoder thread, behind the ring; the output callback never resamples and does not allocate after start.
- The FFT resampler is used only when the reduced ratio (`rate / gcd(in, out)`) keeps both FFT block sizes at or below 4,096 frames (every standard PCM pair up to 44.1 to 384 kHz). Odd or co-prime ratios (such as an untrusted file header claiming 44,101 Hz against a 48,000 Hz device) fall back to rubato's windowed-sinc resampler so latency and memory stay bounded; ratios above 64:1 and invalid rates or channel counts are refused. The header-rate path is fuzzed (`fuzz/fuzz_targets/resampler_rate.rs`). The sinc coefficients and the dot product are `f64`; samples are `f32` at the boundary. On generated signals at 44,100 Hz to 48,000 Hz the sinc backend's THD is -158.913 dB against the FFT backend's -156.715 dB (dsd-measure 0.1.3, repeatability 1.5 dB). The other gated figures are not worse. The repeatability is not raised. Figures are in the changelog.
- Silent OS-mixer resampling varies by backend, and `OutputInfo::describe()` shows what can be known:
  - **Windows (WASAPI shared mode)**: cpal opens output streams with `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`, so it accepts common rates while Windows resamples everything to the mix format from `GetMixFormat` (`default_output_config()`). `SystemSink` opens at the mix format's rate so dsdamp resamples once and reports the exact OS mixer rate (`OS mixer at ...`).
  - **macOS (CoreAudio)**: cpal tries to set the device's nominal sample rate, and `SystemSink` re-reads `default_output_config()` after opening to detect an immediate mismatch (`OS mixer resamples to ...`). Because `DefaultOutput` is shared and auto-reroutes, CoreAudio can still insert a resampler if another app or a device change alters the hardware rate, so `SystemSink` otherwise reports `OS mixer may resample`.
  - **Linux (ALSA `default`, PipeWire, PulseAudio)**: cpal's default Linux host opens ALSA's `default` PCM, which routes to PipeWire (`pipewire-alsa`), PulseAudio (`pulse`) or ALSA `dmix`/`plug`. Its `hw_params` advertise a continuous rate range and do not report the underlying sound server's clock rate; even on cpal's optional PipeWire and PulseAudio hosts, whether PipeWire switches the graph clock or PulseAudio has `avoid-resampling` enabled is not exposed per stream. `SystemSink` therefore reports `OS mixer may resample` and never claims "no resampling".
- Consecutive tracks at the same rate and device channel count share one resampler on the decoder thread for gapless playback: the filter start delay is trimmed only when a stream starts, and the resampler is flushed only at stop, seek, a rate change or the end of the queue.
- Seeking (`Command::Seek`) marks the samples already committed to the output ring. The real-time callback drops only those (no allocation, no locks) and keeps samples pushed after the mark, including when it does not run within the seek's wait of at most 250 ms. The source is then seeked back by a pre-roll window, the resampler is reset, and both the filter delay and the pre-roll output are trimmed so playback lands at steady state with no click or lost transient.
- Mid-track device or format changes (Bluetooth profile switches, unplugged headsets) are flagged by cpal's error callback (ignoring transient xruns and real-time priority denials). The local renderer closes the invalidated stream, opens the device at its new format and asks the decoder thread to rebuild the resampler and resume from the same track position with pre-roll.
- Quality of the FFT and sinc backends at 44.1 to 48 kHz is measured (see above). A CPU comparison is still open.

## Network outputs limits (L1)

- Each track is converted to FLAC before the speaker starts, so a track starts a few seconds after it is chosen (longer for long DSD tracks), and the player waits meanwhile.
- A grouped Sonos speaker is played through its group's coordinator. Volume is the speaker's own.
- A Cast device plays through the Default Media Receiver; another sender that takes the device over ends the track. Cast audio devices take FLAC up to 96 kHz, so 88.2 and 96 kHz tracks (and DSD64, converted to 88.2 kHz) go at their own rate; higher rates are halved until they fit.
- The media server binds to the local address that reaches the speaker on a free port; a firewall that blocks incoming connections on that address stops playback (the speaker reports an error or never starts, which the player reports after 30 seconds).

## Open

- Which DAC and OS pair the S1 feasibility spike uses: no DAC is on hand yet (19 December 2026).
- The binary name of the terminal front end (`dsdamp-cli` for now).
- Resampler: CPU of the FFT backend against the sinc backend at 44.1 to 48 kHz. Quality is measured.
