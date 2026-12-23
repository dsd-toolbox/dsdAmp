[dsdamp](../README.md) › Crate notes

# Crate notes

Checked on 19 December 2026. The workspace MSRV is Rust 1.85. A dependency count is the number of
other crate names in the normal and build graph (`cargo tree -e normal,build`), excluding the
crate itself and excluding dev-dependencies. Counts differ by operating system because host
backends are target-gated.

cargo-deny is already in this repository: `deny.toml` for the libraries, `deny-programs.toml` for
the GPL crates, `fuzz/deny.toml`, and `make deny` in CI. This note adds no second policy.
MPL-2.0 is already on the library allow list. Its files stay unmodified in this tree.

On 19 December 2026 the library policy was run on Linux against an isolated package depending on
cpal 0.18.2 (default features off), rtrb 0.4.1, symphonia 0.6.1 (default features) and ratatui
0.30.2 (default features). Advisories, bans, licences and sources passed. Unmatched skips for
`windows-sys` 0.52, `thiserror` 1 and `jni-sys` 0.3 are expected: ring and the Android crates are
absent from that graph. The same run did not cover Windows-only crates, and it did not cover
optional features that were off: cpal's JACK, PipeWire, PulseAudio and ASIO hosts; symphonia's
mp3, aac, alac and ISO MP4 codecs; ratatui's termwiz and termina backends. A later pull request
that adds one of these crates re-runs `make deny` on the real workspace graph.

The OSV database returned no advisories that day for cpal, symphonia, symphonia-core, ratatui,
ratatui-core, crossterm or alsa. rtrb's one advisory is recorded below, and 0.4.1 is past it.

## cpal 0.18.2

**Verdict: adopt**, already in the tree, for PCM system output and for the ALSA DSD sample
formats. WASAPI exclusive mode, ASIO DSD and CoreAudio DSD stay outside it. Stay on the published
release.

**Licence.** Apache-2.0. [crates.io](https://crates.io/crates/cpal/0.18.2).

**Maintenance.** The 0.18.2 release is 16 August 2026 and contains real audio fixes, including
WASAPI drop, play and pause no longer panicking after the device is lost. The repository was
pushed on 19 December 2026. Fixes merged after the release (ASIO and WASAPI, pull request
[1478](https://github.com/RustAudio/cpal/pull/1478), 18 December 2026) are not in 0.18.2. On
19 December 2026 the tracker had 86 open issues and 38 open pull requests. The oldest open items
are feature requests from 2015, including memory-mapped ALSA
([48](https://github.com/RustAudio/cpal/issues/48)) and exclusive mode
([106](https://github.com/RustAudio/cpal/issues/106)). The oldest defect-like report in that set
is ALSA input crashes ([215](https://github.com/RustAudio/cpal/issues/215), 2018). Replies are
mixed: some the same day, some after one or two weeks. Several reports from November and December
2026 had no maintainer reply on the day of this note. The security policy covers master and the
latest stable only.

**Advisories.** None in RustSec or OSV on 19 December 2026.

**Unsafe.** 203 `unsafe` keywords in the published sources, almost all in the host backends
(WASAPI, CoreAudio, ALSA, ASIO, AAudio). This repository calls the typed output API with cpal's
own sample types and an `f32` ring.

**MSRV.** 1.85, the same as this workspace.

**Dependencies.** With default features off: 7 on Linux, 16 on Windows, 14 on macOS. Linux is
alsa, alsa-sys, libc, bitflags, cfg-if, dasp_sample, and pkg-config as a build dependency.

**Issues that matter here.**

- [106](https://github.com/RustAudio/cpal/issues/106), open since 2 March 2016: WASAPI exclusive
  mode. The published host opens shared mode with automatic conversion. Exclusive mode is not
  available from this crate.
- DSD sample formats (`DsdU8`, `DsdU16`, `DsdU32`) are mapped on the ALSA host only.
  [SampleFormat](https://docs.rs/cpal/0.18.2/cpal/enum.SampleFormat.html).
- [1431](https://github.com/RustAudio/cpal/issues/1431), open, no comment since 23 November 2026:
  `Data::as_slice` checks `T::FORMAT` and not the size of `T`. `SizedSample` is a public safe
  trait, so a lying implementation can go out of bounds in a typed callback. This is not a
  RustSec advisory. Playback here uses cpal's own `SizedSample` types. Do not implement
  `SizedSample` for a local type.
- [1473](https://github.com/RustAudio/cpal/issues/1473), opened 14 December 2026, no comments:
  after an ALSA device disappears, the host reports `BackendError` in a tight loop. The system
  output callback stores one atomic flag (`mark_needs_rebuild`) and returns. The renderer drops
  the stream on its next poll. Until that poll the host can keep invoking the callback, so the
  callback has to stay that single store.
- [1428](https://github.com/RustAudio/cpal/issues/1428): an ALSA open that blocks also blocks
  other devices. A maintainer reply arrived after about 17 days.
- [1447](https://github.com/RustAudio/cpal/issues/1447) is a PipeWire `SIGXCPU` report. The
  PipeWire feature is off.
- [1432](https://github.com/RustAudio/cpal/issues/1432) is an ASIO buffer-size report. Native DSD
  on Windows does not go through cpal's ASIO host.

**Evidence.** [Repository](https://github.com/RustAudio/cpal) ·
[0.18.2](https://crates.io/crates/cpal/0.18.2) ·
[changelog](https://github.com/RustAudio/cpal/blob/master/CHANGELOG.md) ·
[security policy](https://github.com/RustAudio/cpal/blob/master/SECURITY.md)

## alsa 0.11.0

**Verdict: pin `=0.11.0`.** cpal 0.18.2 already links this crate. `dsdamp-sink` (Linux) and
`dsdamp-endpoint` use the same version so the graph does not carry two. 0.12.0 and 0.12.1 were not taken. The lockfile checksum
is `812947049edcd670a82cd5c73c3661d2e58468577ba8489de58e1a73c04cbd5d`.

**Licence.** The published crate says `Apache-2.0/MIT`, which cargo-deny already accepts through
cpal.

**What this repository calls.** Playback goes through `PCM`, `HwParams` and `io_bytes`/`writei`.
A device name is rejected when it is empty or contains a NUL before `PCM::new`, because that
constructor builds a `CString` and panics on a NUL. The playback path does not use the PCM
backend-type accessor that the open soundness request is about.

**Tracker, read 20 December 2026.** [diwic/alsa-rs](https://github.com/diwic/alsa-rs). Open
issue [162](https://github.com/diwic/alsa-rs/issues/162) (27 November 2026, no reply) asks for a
release that includes pull request 159, a safe accessor for the PCM backend type; the report
says the current path is unsound. Playback here does not call it. Closed issue
[128](https://github.com/diwic/alsa-rs/issues/128) (November 2024, closed in two days) was a
PipeWire initialisation report, not a wrapper leak. No open data-loss report turned up in that
pass. 0.12.1 fixes a timespec stack overflow and other defects; taking it while cpal stays on
0.11.0 would put two copies of alsa in the tree, which the dependency policy forbids.

## ndsd-asio-sys 0.2.5

**Verdict: spike only; do not adopt as a production dependency.** It is useful for prototyping
ASIO DSD mode, but `dsdamp-asio` (GPL-3.0-or-later) should not depend on it as published: it has
no issue-triage history, drops its `LICENSE` and `NOTICE` files at HEAD, takes a global `Mutex`
in the real-time callback, and downloads the ASIO SDK without a pin or checksum when
`CPAL_ASIO_DIR` is unset. Prefer upstream cpal once it adds ASIO DSD mode, or maintain a local
binding in `dsdamp-asio` with lock-free callback state, checked pointers, intact attribution,
and a pinned local SDK.

**Licence.** `Cargo.toml` declares `Apache-2.0`. However, commit
[`a4305f1`](https://github.com/KGAFT/ndsd-asio-sys/commit/a4305f1789e4ee9091ecd9c5c64a3a5f9cfd2861)
(26 January 2026) removed both `LICENSE` and `NOTICE`, so GitHub reports no detected licence
and `README.md` points to a missing `../LICENSE`. The underlying Steinberg ASIO SDK is
GPL-3.0-or-later or proprietary (`docs/design.md`), so any crate built against it stays in the
GPL-3.0-or-later `dsdamp-asio` crate, separate from the permissive libraries.

**Maintenance.** Checked on 20 December 2026. Single maintainer (`kgaft`), forked from cpal's
`asio-sys`. 9 commits total, all between 5 November 2025 and 26 January 2026, with no commits
since (nearly 11 months). No GitHub releases or tags. `CHANGELOG.md` is copied unchanged from
upstream `asio-sys` (its comparison links still point to `RustAudio/cpal`). Commit
[`c4ffeda`](https://github.com/KGAFT/ndsd-asio-sys/commit/c4ffeda4165a1e0110b38ebeb70bee9edda51680)
(26 January 2026) added `ASIOClockSource`, `ASIOGetLatencies`, `ASIOGetClockSources`,
`ASIOSetClockSource`, and `ASIOGetBuffer` to the bindgen allowlist and changed `build.rs` to
regenerate bindings on every build. The earlier import added `ASIOFuture`, `ASIOIoFormat`,
`ASIOIoFormatType_e`, `kASIODSDFormat`, `kAsioCanDoIoFormat`, `kAsioSetIoFormat`, and
`kAsioGetIoFormat`. None of those DSD symbols have safe `Driver` wrappers, and
`asio_stub_bindings.rs` omits them, so callers do not type-check off Windows against the docs.rs
stubs.

**Tracker, read 20 December 2026.**
[KGAFT/ndsd-asio-sys](https://github.com/KGAFT/ndsd-asio-sys). Issues are enabled, with 0 open
issues, 0 closed issues, 0 open or closed pull requests, 0 stars, and 0 forks. There are no open
data-loss bugs and no unanswered reports, and equally no response history by which to judge
maintenance.

**Advisories.** None found in `rustsec/advisory-db` on 20 December 2026. (Web searches for
`asio.sys` match unrelated ASUS kernel driver CVEs.)

**Unsafe.** 20 `unsafe` keywords in `src/bindings/mod.rs` and 17 in `asio_stub_bindings.rs`
(0 in `src/lib.rs`, `src/bindings/errors.rs`, `src/bindings/asio_import.rs`, `build.rs`, and
`examples/`). Key risks in `src/bindings/mod.rs`:

- `buffer_switch_time_info` locks the global `BUFFER_CALLBACK: Mutex<Vec<...>>` with `.unwrap()`
  on the real-time audio callback thread; `asio_message` locks `MESSAGE_CALLBACKS` with
  `.unwrap()`.
- `buffer_switch_time_info` casts and dereferences `time` as `&mut AsioTime` without a null
  check.
- `stream_data_type` panics via `.expect("unknown `ASIOSampletype` value")` if a driver returns
  an unrecognised `ASIOSampleType`.
- `add_callback` and `remove_callback` panic if the callback mutex is poisoned or the callback ID
  overflows.

**MSRV.** `rust-version = "1.82"` (edition 2021), below this workspace's 1.85.

**Dependencies.** Runtime: `num-derive = "0.4"`, `num-traits = "0.2"`. Build: `bindgen = "0.72"`,
`walkdir = "2"`, `cc = "1.2"`, `parse_cfg = "4.1"`. When `CPAL_ASIO_DIR` is unset, `build.rs`
downloads `https://www.steinberg.net/asiosdk` with PowerShell `Invoke-WebRequest` (Windows) or
`curl` (other platforms) and extracts it with `Expand-Archive` or `unzip`, with no version pin
and no checksum.

**Evidence.** [Repository](https://github.com/KGAFT/ndsd-asio-sys) ·
[Cargo.toml](https://github.com/KGAFT/ndsd-asio-sys/blob/abf33324330cbcedc4aa8e6b9974ab46919f6f56/Cargo.toml) ·
[build.rs](https://github.com/KGAFT/ndsd-asio-sys/blob/abf33324330cbcedc4aa8e6b9974ab46919f6f56/build.rs) ·
[src/bindings/mod.rs](https://github.com/KGAFT/ndsd-asio-sys/blob/abf33324330cbcedc4aa8e6b9974ab46919f6f56/src/bindings/mod.rs)

## symphonia 0.6.1

**Verdict: hold.** Do not add 0.6.1. WAV and FLAC stay on dsd2pcm. A later release is in range
only once it fixes the known panics on hostile input and the unbounded Vorbis allocation
([630](https://github.com/pdeljanov/Symphonia/issues/630)). Checking a size before decode does
not stop one allocation large enough to abort the process. Checked again on 20 December 2026:
the issues below are still open, the crate is still not a dependency, and the feature verdicts
are in the format survey that follows this note.

**Licence.** MPL-2.0, already allowed by `deny.toml`. [crates.io](https://crates.io/crates/symphonia/0.6.1).

**Maintenance.** One primary author. The 0.6.1 release is 13 August 2026. Main was pushed on
5 December 2026 and is four months ahead of that release. Fixes on main that 0.6.1 does not
contain include the Ogg seek loop ([548](https://github.com/pdeljanov/Symphonia/issues/548)),
mixed MP3 blocks ([613](https://github.com/pdeljanov/Symphonia/issues/613)), FLAC sample rates
([597](https://github.com/pdeljanov/Symphonia/issues/597)), ID3 recursion
([607](https://github.com/pdeljanov/Symphonia/issues/607), opened 6 November 2026 and fixed the
next day), an MP3 block type ([557](https://github.com/pdeljanov/Symphonia/issues/557)), Vorbis
channel mapping ([592](https://github.com/pdeljanov/Symphonia/issues/592)), a Vorbis codeword
longer than 32 bits ([589](https://github.com/pdeljanov/Symphonia/issues/589)), Vorbis inverse
coupling ([603](https://github.com/pdeljanov/Symphonia/issues/603), commit
[0eac4c55](https://github.com/pdeljanov/Symphonia/commit/0eac4c55c1eda8844f9ae70dddade05ebecdcfe4)
on 1 November 2026, so multichannel Vorbis can be wrong in the published crate) and AAC PNS
([577](https://github.com/pdeljanov/Symphonia/issues/577)). On 19 December 2026 the tracker had
72 open issues and 89 open pull requests. The oldest open items are enhancements, including Opus
([8](https://github.com/pdeljanov/Symphonia/issues/8), 2020). Reports opened in December 2026
were mostly unanswered that day.

**Advisories.** None in RustSec or OSV on 19 December 2026.

**Unsafe.** No `unsafe` keyword in the published 0.6.1 sources of symphonia, symphonia-core, the
codec crates, the format crates or symphonia-metadata. The facade and symphonia-core set
`forbid(unsafe_code)`. SIMD in the default tree comes from rustfft.

**MSRV.** 1.85, the same as this workspace.

**Dependencies.** 25 other crates with the default features, on every platform checked. Default
features are opt-simd, metadata, adpcm, flac, mkv, ogg, pcm, vorbis and wav. mp3, aac, alac and
ISO MP4 are off by default.

**Issues that matter here.**

- [630](https://github.com/pdeljanov/Symphonia/issues/630): a Vorbis input of about 1.5 KB asks
  for an allocation of about 18 GB. Open.
- [620](https://github.com/pdeljanov/Symphonia/issues/620): FLAC resync can buffer up to about
  four 16 MiB blocks. Open.
- [631](https://github.com/pdeljanov/Symphonia/issues/631): probing can treat an embedded RIFF
  chunk inside an unsupported container as WAV and emit noise. The wav feature is on by default.
  Open.
- [650](https://github.com/pdeljanov/Symphonia/issues/650) and
  [657](https://github.com/pdeljanov/Symphonia/issues/657): RIFF and WAV overflow panics. Open.
  [659](https://github.com/pdeljanov/Symphonia/issues/659),
  [658](https://github.com/pdeljanov/Symphonia/issues/658) and
  [622](https://github.com/pdeljanov/Symphonia/issues/622): Vorbis panics. Open.
  [674](https://github.com/pdeljanov/Symphonia/issues/674): ADPCM out of bounds. Open.
  [676](https://github.com/pdeljanov/Symphonia/issues/676): a CAF overflow. Open.
  [678](https://github.com/pdeljanov/Symphonia/issues/678): MKV `FlagDefault`, opened
  18 December 2026. Open.
- [638](https://github.com/pdeljanov/Symphonia/issues/638): an MP3 file with no Xing, Info or VBRI
  header is cut short (a VBR file loses audio, a CBR file loses the last frame). Open data loss.
  The mp3 feature is off by default; it matters only if that codec is enabled later.
- [95](https://github.com/pdeljanov/Symphonia/issues/95): FLAC and WAV are always decoded to
  `S32`. WAV and FLAC stay on dsd2pcm, so this does not affect those formats here.
- [149](https://github.com/pdeljanov/Symphonia/issues/149): fuzzing is still an open enhancement.

**Evidence.** [Repository](https://github.com/pdeljanov/Symphonia) ·
[0.6.1](https://crates.io/crates/symphonia/0.6.1)

## Formats surveyed on 20 December 2026

**Verdict: add nothing.** Playback stays DSF, DFF (converted to PCM), WAV and
FLAC. The decision and the follow-up issues are
[issue 134](https://github.com/dsd-toolbox/dsdAmp/issues/134). A second opinion agreed, including
not taking `ape-decoder` 0.3.2: denying `unsafe` and shipping fuzz targets does not prove a bound
on allocation.

Symphonia 0.6.1 is still the latest release (13 August 2026). Confirmed still open that day:
Vorbis allocation of about 18 GB ([630](https://github.com/pdeljanov/Symphonia/issues/630)),
Vorbis panics ([659](https://github.com/pdeljanov/Symphonia/issues/659),
[658](https://github.com/pdeljanov/Symphonia/issues/658),
[622](https://github.com/pdeljanov/Symphonia/issues/622)), RIFF overflows
([650](https://github.com/pdeljanov/Symphonia/issues/650),
[657](https://github.com/pdeljanov/Symphonia/issues/657)), ADPCM out of bounds
([674](https://github.com/pdeljanov/Symphonia/issues/674)), CAF overflow
([676](https://github.com/pdeljanov/Symphonia/issues/676)), MKV `FlagDefault`
([678](https://github.com/pdeljanov/Symphonia/issues/678)), MP3 without Xing, Info or VBRI cut
short ([638](https://github.com/pdeljanov/Symphonia/issues/638)). Fuzzing is still
[149](https://github.com/pdeljanov/Symphonia/issues/149). Licence MPL-2.0, no `unsafe` in the
published sources, MSRV 1.85. The hold is the panics and the allocation, not the licence.

| Format | Crate | Verdict | Why |
|---|---|---|---|
| AAC-LC | symphonia `aac` | later | Perceptual-noise fix is on main, not in 0.6.1. iTunSMPB is not implemented. [135](https://github.com/dsd-toolbox/dsdAmp/issues/135) |
| ALAC | symphonia `alac` | later | Same release hold. ISO MP4 does not do gapless. [136](https://github.com/dsd-toolbox/dsdAmp/issues/136) |
| MP1, MP2, MP3 | symphonia `mp1` `mp2` `mp3` | later | [638](https://github.com/pdeljanov/Symphonia/issues/638) is open data loss. [137](https://github.com/dsd-toolbox/dsdAmp/issues/137) |
| Vorbis | symphonia `vorbis` | later | [630](https://github.com/pdeljanov/Symphonia/issues/630) and the panics above. `lewton` 0.10.2 was last updated January 2021 and is not a replacement. [138](https://github.com/dsd-toolbox/dsdAmp/issues/138) |
| ADPCM | symphonia `adpcm` | later | [674](https://github.com/pdeljanov/Symphonia/issues/674). [139](https://github.com/dsd-toolbox/dsdAmp/issues/139) |
| A-law, mu-law, other PCM | symphonia `pcm` | later | Integer and float WAV stay on dsd2pcm. The rest share the RIFF panics. [140](https://github.com/dsd-toolbox/dsdAmp/issues/140) |
| MP4 / M4A | symphonia `isomp4` | later | No gapless. Needs AAC or ALAC. [141](https://github.com/dsd-toolbox/dsdAmp/issues/141) |
| CAF | symphonia `caf` | later | [676](https://github.com/pdeljanov/Symphonia/issues/676). [142](https://github.com/dsd-toolbox/dsdAmp/issues/142) |
| MKV / WebM | symphonia `mkv` | later | [678](https://github.com/pdeljanov/Symphonia/issues/678). No Opus codec ([8](https://github.com/pdeljanov/Symphonia/issues/8)). [143](https://github.com/dsd-toolbox/dsdAmp/issues/143) |
| Ogg | symphonia `ogg` | later | Vorbis panics; Opus is [8](https://github.com/pdeljanov/Symphonia/issues/8). The `ogg` crate 0.9.2 does not decode. [144](https://github.com/dsd-toolbox/dsdAmp/issues/144) |
| AIFF | symphonia `aiff` | later | Same RIFF panics. Not opened today. [145](https://github.com/dsd-toolbox/dsdAmp/issues/145) |
| WAV | dsd2pcm | already | Do not switch while [650](https://github.com/pdeljanov/Symphonia/issues/650) and [657](https://github.com/pdeljanov/Symphonia/issues/657) are open. |
| Wave64 | symphonia `wav` | later | Not opened. Same RIFF panics. [146](https://github.com/dsd-toolbox/dsdAmp/issues/146) |
| Opus | `opus_rs` 0.1.42, `ropus` 0.13.0, `opus-decoder` 0.1.1 | later | `opus_rs` fails RFC 8251 test vector 07 ([restsend/opus-rs#120](https://github.com/restsend/opus-rs/issues/120), no reply since 27 November 2026) and has an open rewrite cleanup. `ropus` (released 19 December 2026) declares Rust 1.88 and uses `unsafe`. `opus-decoder` panics ([TadeuszWolfGang/Rusopus#9](https://github.com/TadeuszWolfGang/Rusopus/issues/9)) and was last published March 2026. All three decode packets, not files. [147](https://github.com/dsd-toolbox/dsdAmp/issues/147) |
| WavPack, including DSD | `wavicle` 0.2.0, `oxideav-wavpack` 0.0.6 | later | `wavicle` is MPL-2.0, forbids `unsafe`, is fuzzed and bit-exact for PCM, and declares Rust 1.97. It rejects DSD. `oxideav-wavpack` declares Rust 1.95. [148](https://github.com/dsd-toolbox/dsdAmp/issues/148) |
| Monkey's Audio | `ape-decoder` 0.3.2, `oxideav-ape` 0.0.6 | later | `ape-decoder` is MIT OR Apache-2.0, Rust 1.70, denies `unsafe`, and has fuzz targets. Last release commit 18 March 2026, no issue-response record. `oxideav-ape` declares Rust 1.95 and overflows on a hostile header ([OxideAV/oxideav-ape#8](https://github.com/OxideAV/oxideav-ape/issues/8)). [149](https://github.com/dsd-toolbox/dsdAmp/issues/149) |
| TTA | `oxideav-tta` 0.0.5 | later | Only pure-Rust TTA crate found. MIT, Rust 1.95, 0.0.x. [150](https://github.com/dsd-toolbox/dsdAmp/issues/150) |
| SACD ISO | `scarletbook` `=1.3.4` (`default-features = false`) | supported (shared DSD path) | MIT OR Apache-2.0, MSRV 1.85. Reads TOC title, artist and duration; streams plain DSD and DST decoded to DSD64 on the fly via `source::open_dsd` into the exact same DSD path as DSF and DFF (`source::pack_dsd` for native DSD/DoP packing, or the shared `DsdSource` on PCM outputs). No ISO-specific PCM conversion. Stereo by default; multichannel selectable via `SetSacdArea` / `--area multichannel`. Contiguous tracks share boundary frames for gapless PCM fallback without leaking bytes into raw DSD. Fuzz target `sacd_iso`. [207](https://github.com/dsd-toolbox/dsdAmp/issues/207) |

C library bindings were not added. Opus via `opus` 0.4.0 and `opusic-sys` 0.7.9 (November 2026)
needs a C toolchain and `unsafe` FFI. `audiopus` was last updated April 2021. WavPack via
`wavpack` 0.4.0 was last published November 2023 and its notes call the binding under-tested.
`minimp3` and `fdk-aac` have the same kind of cost and do not fix the demuxer panics.

## ratatui 0.30.2

**Verdict: adopt later, in the GPL program only.** The first terminal UI paints with crossterm
0.29.0 instead. `dsdamp-cli` may take the 0.30 line once that program is built with Rust 1.88
or newer and `make deny` is run again. It does not go in a library. 0.29.0 is not a way to stay
on Rust 1.85.

**Licence.** MIT. The default backend is crossterm 0.29.0, also MIT.
[crates.io](https://crates.io/crates/ratatui/0.30.2).

**Maintenance.** 0.30.2 was published on 19 June 2026. Main was pushed on 18 December 2026 and
carries panic fixes that are not in 0.30.2: a bar chart `u16`
([2950](https://github.com/ratatui/ratatui/issues/2950)), a span past `u16::MAX`
([2965](https://github.com/ratatui/ratatui/issues/2965)), chart layout
([3039](https://github.com/ratatui/ratatui/issues/3039),
[2951](https://github.com/ratatui/ratatui/issues/2951)), layout counts
([3026](https://github.com/ratatui/ratatui/issues/3026)), highlight clamping
([3008](https://github.com/ratatui/ratatui/issues/3008)) and colour parsing
([3024](https://github.com/ratatui/ratatui/issues/3024)). Take the 0.30 release that is current
when the terminal UI is built. On 19 December 2026 the tracker had 129 open issues and 58 open
pull requests. Recent reports from outside the project usually get a reply within a day or a few
days. The oldest open bug found while reading the tracker is inline viewport flicker
([584](https://github.com/ratatui/ratatui/issues/584), 22 October 2023, labelled as a bug); that
pass did not exhaust every bug label, so an older one may exist.
[2826](https://github.com/ratatui/ratatui/issues/2826) (stale cells and unicode-width, opened
12 October 2026) had no comments.
[2813](https://github.com/ratatui/ratatui/issues/2813) (`Buffer::index` panics on a degenerate
rectangle) is open and has a maintainer reply.
[3000](https://github.com/ratatui/ratatui/issues/3000), an advisory-CI failure, was closed on
12 December 2026. The crate is not on the audio path, so it has no audio data-loss bugs.

**Advisories.** The isolated check of 0.30.2 on 19 December 2026 reported none. 0.29.0 failed
the same policy that day: [RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436)
(`paste` is unmaintained, with no safe upgrade), plus two copies of unicode-width (0.1.14 via
unicode-truncate, and 0.2.0) and two copies of windows-sys (0.59.0 via rustix 0.38 and crossterm
0.28, and 0.61.2). The 0.29.0 licences themselves were acceptable. That is why 0.29.0 stays out.

**Unsafe.** No `unsafe` keyword in the published sources of ratatui 0.30.2, ratatui-core 0.1.2,
ratatui-widgets 0.3.2, ratatui-crossterm 0.1.2, ratatui-macros 0.7.2, ratatui-termina 0.1.0 or
ratatui-termwiz 0.1.2.

**MSRV.** 0.30.2 declares Rust 1.88.0. 0.30.0 declares 1.86. The last stable release that
declares 1.85 or older is 0.29.0 (21 October 2024, Rust 1.74). The library MSRV of this
workspace stays 1.85. The MSRV workflow installs that one compiler, from `rust-version` in the
workspace manifest, and builds the libraries and then the whole workspace with it. A program
that depends on ratatui 0.30 does not compile with 1.85, and a per-package `rust-version` does
not change the compiler that job installs. The program build has to move to 1.88 or newer
before the dependency is added. The library build can stay on 1.85. That split is what the
workflow comment already describes, and the workflow does not do it yet.

**Dependencies.** Default features (all widgets, crossterm, the layout cache, macros,
underline colour): 69 other crates on Linux and 62 on Windows. The Windows tree adds
crossterm_winapi, winapi 0.3.9 and windows-link. The calendar widget pulls `time`. Leaving
`widget-calendar` off shrinks the tree; the terminal UI does not need a calendar.

The termwiz and termina features stay off until a licence decision and a new deny run. terminfo
0.9.0 is WTFPL. wezterm-bidi 0.2.3 is MIT AND Unicode-DFS-2016. Neither identifier is on the
`deny.toml` allow list, and neither crate was in the default-feature graph that passed.
winapi 0.3.9 publishes its licence as the string `MIT/Apache-2.0` (a slash). It is on the
default Windows path and was not in the Linux graph, so the passing run does not cover it.

**Evidence.** [Repository](https://github.com/ratatui/ratatui) ·
[0.30.2](https://crates.io/crates/ratatui/0.30.2) ·
[0.29.0](https://crates.io/crates/ratatui/0.29.0)

## crossterm 0.29.0

**Verdict: adopt, in the GPL program only, pinned `=0.29.0`.** The terminal UI uses raw mode,
the alternate screen, mouse capture, `poll`/`read` and printing lines. It does not call
`cursor::position` or `supports_keyboard_enhancement`. Bracketed paste is off.

**Licence.** MIT. [crates.io](https://crates.io/crates/crossterm/0.29.0).

**Maintenance.** 0.29.0 was published on 5 April 2025. That is still the crates.io release.
Issue [1023](https://github.com/crossterm-rs/crossterm/issues/1023) (January 2026, still open
in December 2026) says later fixes are on the repository and not in this release. Issue
[1175](https://github.com/crossterm-rs/crossterm/issues/1175) (17 November 2026) had a reply
the next day. The oldest open bug found in this pass is
[993](https://github.com/crossterm-rs/crossterm/issues/993) (30 May 2025): an escape-sequence
read can treat a split reply as a key. That is the cursor-position query, which this program
does not call. The same class of hang is
[1133](https://github.com/crossterm-rs/crossterm/issues/1133) and
[1175](https://github.com/crossterm-rs/crossterm/issues/1175) on the keyboard-enhancement
query, also not called, and
[1060](https://github.com/crossterm-rs/crossterm/issues/1060) on bracketed paste, which is not
enabled. No open report in that pass was audio data loss. The crate is not on the audio path.
This pass did not read every open bug, so an older one may exist.

**Features.** `events` and `windows` only. `windows` pulls `winapi` 0.3.9 on Windows, whose
published licence string is `MIT/Apache-2.0`. The Linux graph does not build it.

**Evidence.** [Repository](https://github.com/crossterm-rs/crossterm) ·
[0.29.0](https://crates.io/crates/crossterm/0.29.0)

## rtrb 0.4.1

**Verdict: adopt**, already in the tree, for the real-time single-producer single-consumer ring.
Stay on 0.4.1. The 0.3 line is still maintained (0.3.6 was published on the same day, and
crates.io lists it as newer because it was published later). This repository uses 0.4.1.

**Licence.** MIT OR Apache-2.0 on the published crate, which ships both licence files.
[crates.io](https://crates.io/crates/rtrb/0.4.1). GitHub's licence detector reports the
repository as Apache-2.0 only. The crate text is the one cargo-deny reads.

**Maintenance.** Matthias Geier has maintained it since 2020 and usually answers the same day or
within a few days. The first reply on [185](https://github.com/mgeier/rtrb/issues/185) took
about five days. On 19 December 2026 the tracker had 8 open issues and 4 open pull requests, the
same counts as on 25 October 2026. The open issues are API questions and requests: memory
locking ([3](https://github.com/mgeier/rtrb/issues/3)), marker traits
([4](https://github.com/mgeier/rtrb/issues/4)), benchmarks
([39](https://github.com/mgeier/rtrb/issues/39)), allocation
([67](https://github.com/mgeier/rtrb/issues/67)), a conditional pop
([85](https://github.com/mgeier/rtrb/issues/85)), reading everything
([97](https://github.com/mgeier/rtrb/issues/97)), a blocking pop
([98](https://github.com/mgeier/rtrb/issues/98)) and two slices
([113](https://github.com/mgeier/rtrb/issues/113)). None is an open data-loss or soundness bug.
Closed history worth knowing: possible corruption
([58](https://github.com/mgeier/rtrb/issues/58), 2021), an unsound public buffer field
([26](https://github.com/mgeier/rtrb/issues/26), 2020), a leak
([71](https://github.com/mgeier/rtrb/issues/71)) and the advisory below. The last library fixes
are in 0.4.1 (25 October 2026): a cached index, an iterator that consumes a forgotten chunk,
drop traversal and a fold change. Commits after that, through 1 November 2026, are benchmarks.
Publishing uses crates.io trusted publishing. 0.4.0 changed `is_abandoned()`.

**Advisories.** [RUSTSEC-2026-0274](https://rustsec.org/advisories/RUSTSEC-2026-0274.html): a
double free in `ReadChunk::commit` and `commit_all` if `Drop` panics. Reported 4 August 2026,
issued 1 September 2026, affecting versions before 0.3.5, patched in `^0.3.5` and in `>=0.4.0`.
The same bug is closed issue [185](https://github.com/mgeier/rtrb/issues/185) (10 August 2026).
0.4.1 includes the patch. The ring here carries `f32`, whose `Drop` does not panic.

**Unsafe.** 69 `unsafe` keywords in the published 0.4.1 sources, in `chunks.rs`, `lib.rs`,
`arc_ring_buffer.rs` and `cache_padded.rs`. They sit in the ring index and the chunk types.
Continuous integration runs Miri, including the tree-borrows model (1 September 2026).

**MSRV.** 1.38, below this workspace.

**Dependencies.** None.

**Evidence.** [Repository](https://github.com/mgeier/rtrb) ·
[0.4.1](https://crates.io/crates/rtrb/0.4.1) ·
[releases](https://github.com/mgeier/rtrb/releases) ·
[RUSTSEC-2026-0274](https://rustsec.org/advisories/RUSTSEC-2026-0274.html)

## Skin crates (dsdamp-skin)

Checked on 19 December 2026 for pull request #14. `make deny` passed on the real workspace graph
with one new `skip`: png 0.18 pulls in miniz_oxide 0.8 and, through flate2, 0.9. The skin crate
adds 44 crate names to the normal and build graph (`cargo tree -e normal,build -p dsdamp-skin`).

### g-amp (forked, not a dependency)

**Verdict: fork**, as decided in docs/design.md. 186 commits from 16 October to 19 December
2026, 182 of them by one author; issues are not used on its tracker, so there is no response
record to read. The crates were copied at commit `2b17d3b` (PROVENANCE.md) and are maintained
here from now on. Upstream fixes are taken by hand when useful.

### zip (not adopted)

zip 9.x needs Rust 1.89 and 8.x 1.88, above this workspace's 1.85. The newest release within
1.85 (7.3.0) carries RustSec advisories about `extract` (symlinks, permission bits, a large
declared size), which skins never call, but
cargo-deny rejects it. A skin needs only stored and deflated entries, so `dsdamp-skin` reads
them with its own ~150-line reader (`archive.rs`: every offset checked, inflate stopped at a
limit, CRC checked) on miniz_oxide, fuzzed by `wsz_skin`. That also keeps zip's own dependencies
(getrandom, zeroize, typed-path, indexmap and a second hashbrown among them) out of the tree.

### image 0.25.9

**Verdict: adopt**, BMP and PNG decoders only (default features off). MIT OR Apache-2.0. The
image-rs organisation is active: 155 open issues, the oldest a 2014 API proposal; issues closed
as recently as 13 December 2026. A search on 19 December 2026 found no open panic reports for
the BMP or PNG decoders. 0.25.10 needs Rust 1.88; 0.25.9 is the newest within 1.85. Decoding
runs under `image::Limits` (size and allocation) set from the skin limits.

### skrifa 0.50.0 and ab_glyph_rasterizer 0.1.10

**Verdict: adopt** for drawing text. g-amp used fontdue and ab_glyph; both read fonts with
ttf-parser, which is unmaintained (RUSTSEC-2026-0192, whose suggested replacement is skrifa).
skrifa (Google Fonts' fontations, MIT OR Apache-2.0, 87 pull requests merged since 1 November
2026) reads the font and its outlines; ab_glyph_rasterizer (Apache-2.0, no dependencies, the
rasteriser of ab_glyph) turns them into coverage. Fonts come from the program or the system,
never from a skin.

### miniz_oxide 0.8.9

**Verdict: adopt**, already in the tree through png. MIT OR Zlib OR Apache-2.0. Active (issues
closed on 15 December 2026); its two open bugs are a slow compression level and a streaming
consumption edge case, neither on the one-shot inflate with a limit used here.

### serde and serde_json

Already in the tree (the network outputs). Used once, to parse the compiled-in sprite table.
The control transport also uses them for its JSON frames.

### getrandom 0.2.17

**Verdict: adopt**, already in the tree through ring (the Cast TLS provider). `dsdamp-control`
now depends on it directly so a pairing secret is drawn from the operating system. Stay on
0.2.17. The 0.3 line would be a second copy, and `multiple-versions` is denied.

**Licence.** MIT OR Apache-2.0. It is a small wrapper over the platform random source, not a
parser of audio or of network payloads. The rust-random project maintains it; 0.2.17 is the
current 0.2 release and is the copy ring 0.17.14 already links.

## dsd-upsample 0.2.0

**Verdict: adopt the published crate**, pinned `=0.2.0`, for opt-in conversion only. MIT OR
Apache-2.0. Released 16 December 2026. It is a toolbox crate. Its rust-version is 1.83, under
this workspace's 1.85.

**Open issues checked 20 December 2026.** Real-time streaming (no allocation, cancel at a block
boundary, a per-channel constructor) is still open. An emit error drops that push's output and
the stream carries on; our callback always returns success and appends, and a failed push drops
the stream. No release after 0.2.0. The unpublished main uses dsd2pcm 0.2, which this pin does
not. `cargo deny` skips the second `dsd2pcm` 0.1 until a release moves.

Playback does not call it. The null consumer stands in for a DAC. A real DAC adds bit order,
channel mapping and the USB path. This pin makes no real-time claim.
## GUI crates (dsdamp)

Checked on 19 December 2026 for the skinned window (#15). Program-only dependencies of
`dsdamp` (GPL-3.0-or-later). `make deny` passed with new `skip` entries in `deny-programs.toml`,
each naming the winit 0.30 platform crate that pulls in the older release.

### winit 0.30.13

**Verdict: adopt.** Apache-2.0. The standard Rust windowing crate (rust-windowing). 0.30.13 is
the newest release within the workspace MSRV; the 0.31 betas need Rust 1.86 to 1.88. The
tracker is large and busy: 549 open issues (the oldest from 2016), 183 labelled bugs, 41 pull
requests merged since 1 October 2026. Open crash reports are platform-specific (mostly macOS,
iOS and Wayland compositors); none touches the plain undecorated window used here. Default
features are off: X11 and Wayland, loaded at run time, and no client-side decoration crate
(`sctk-adwaita` would bring ttf-parser, which is unmaintained).

### softbuffer 0.4.8

**Verdict: adopt.** MIT OR Apache-2.0, rust-windowing. Shows a CPU-drawn pixel buffer in a
winit window, which is all the skin renderer needs. 22 open issues, the oldest a 2022 colour
space request; quiet since its December 2025 release. X11 and Wayland only, loaded at run time.

### Not used yet

tiny-skia (named in docs/design.md) is not needed: `dsdamp-skin` draws every pixel itself.

### rfd 0.16.1, pollster 0.4 and log 0.4

Checked on 23 December 2026 for the file dialogs (#226). Program-only dependencies of `dsdamp`.

**Verdict: adopt rfd 0.16.1 while the MSRV is 1.85**, with default features off and
`xdg-portal`, `async-std` and `wayland` on. MIT, released 22 October 2026 from the 0.16
maintenance branch. The newer lines do not build with 1.85 on Linux: 0.17.0 to 0.17.2 use
`Default` for raw pointers (Rust 1.88; the crate declares no `rust-version`), and 0.18.0 declares
1.92. The `gtk3` feature would need GTK's development files at build time.

**Cost.** On Linux it talks to the desktop portal through ashpd 0.11 and zbus 5, and runs
`zenity` when that fails. That is about 80 more crates in the lock file, all permissive, none
with a system library. `Cargo.lock` holds the newest releases that build with 1.85 (zbus 5.13.2,
zvariant 5.9.2, icu 2.1); a plain `cargo update` can move them past it. `deny-programs.toml` has
a `skip` for each second version and three ignored advisories: zvariant, zvariant_derive and
zbus_names are marked unmaintained because they became part of zbus 6, which needs 1.89. They
report no vulnerability. rfd 0.17 replaces all of it with libdbus loaded at run time, so move
there, and drop these exceptions, as soon as the MSRV reaches 1.88.

**Tracker.** 73 open issues, the oldest from December 2021. Busy: 23 pull requests merged since
June 2026. What matters here:

- A dialog that can't open looks like a cancelled one (#320). On Linux rfd logs the difference,
  so `picker.rs` listens to its log. The Windows backend logs nothing, so a failure there looks
  like a cancel, and so may one on macOS.
- Without a portal, the zenity path splits names that contain `|` and drops names that are not
  UTF-8. Both are fixed in 0.18 only (pull requests 347 and 352).
- If the portal goes away while its dialog is open, the answer never comes (tried here).
  Playback, the window and drag and drop go on, but no other dialog opens until dsdamp restarts.
- Open crash reports: macOS (#239, #259); Windows, for repeated async dialogs (#280) and for
  dragging a file out of the dialog onto a winit window (#71). The dialogs were run on Linux
  only.

`pollster` (Apache-2.0 or MIT, no dependencies) waits for rfd's answer, and `log` (MIT OR
Apache-2.0) carries its errors. rfd already brings both in.

### zbus 5.13.2 and windows 0.62.2, used directly

Checked on 23 December 2026 for media keys (`dsdamp-media`, #56). Neither is new to the tree.

**Verdict: adopt zbus 5.13.2 while the MSRV is 1.85.** MIT, published 19 January 2026. rfd
already locks this release; 5.14 to 5.19 need Rust 1.87 and 6.x needs 1.89. Features `async-io`
and `blocking-api` only, so no tokio. MPRIS needs an object on the session bus with properties
and signals, which is most of what zbus does; writing D-Bus by hand would mean a second parser
of outside input. The library is now also in the graph of `deny.toml`, with the same three
"merged into zbus 6" notices ignored as in `deny-programs.toml`. They report no vulnerability.
The ignored notices go when the MSRV reaches 1.89.

**Verdict: adopt windows 0.62.2.** MIT OR Apache-2.0, Microsoft's own bindings, published
6 October 2025, MSRV 1.82. cpal already uses this release on Windows, so the newer 0.101 would
be a second copy. The features added here are `Foundation`, `Media` and `Media_Playback`. All
calls used are safe functions.

The advisory database (cargo-deny) holds nothing else against either. Their issue trackers were
not read for this note, because the session that wrote it could not reach them; that part of the
vetting is open.
