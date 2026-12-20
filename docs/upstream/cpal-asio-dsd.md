[dsdamp](../../README.md) › Upstream drafts › cpal ASIO DSD mode

# Draft upstream proposal: ASIO native DSD mode in `cpal`

Status: **draft, not filed upstream.** Waiting for the owner to review and file on
[`RustAudio/cpal`](https://github.com/RustAudio/cpal). Tracks
[dsdAmp#62](https://github.com/dsd-toolbox/dsdAmp/issues/62).

Below the divider is the proposed issue text, ready to copy into a new `RustAudio/cpal` issue
after review.

---

## Title

Support native DSD output mode in the ASIO host (`ASIOFuture` / `kASIODSDFormat`)

## Problem

`cpal` already defines `SampleFormat::{DsdU8, DsdU16, DsdU32}`, `SampleFormat::is_dsd()`, and
`DSD_EQUILIBRIUM_BYTE` (`0x69`), and the ALSA host supports DSD playback (PR #1078).

On Windows, the ASIO host cannot currently open native DSD streams for two reasons:

1. `asio-sys` defines `AsioSampleType::{ASIOSTDSDInt8LSB1, ASIOSTDSDInt8MSB1, ASIOSTDSDInt8NER8}`,
   but its `build.rs` bindgen allowlist does not expose `ASIOFuture`, `ASIOIoFormat`,
   `ASIOIoFormatType_e`, `kASIODSDFormat`, `kAsioCanDoIoFormat`, `kAsioGetIoFormat`, or
   `kAsioSetIoFormat`.
2. `src/host/asio/device.rs` (`convert_data_type`) only maps integer and float sample types, and
   `src/host/asio/stream.rs` has no path to switch a driver into `kASIODSDFormat` or copy DSD
   bytes without scaling.

Without this, Windows applications that need native DSD output have to maintain a separate ASIO
binding and backend outside `cpal`.

## Minimal API sketch

This keeps `SampleFormat` unchanged for the first step and confines the public change to
`asio-sys` plus documented contract rules for `SampleFormat::DsdU8`.

### 1. `asio-sys` bindings and safe `Driver` methods

Extend the `bindgen` allowlist in `asio-sys/build.rs`:

- types: `ASIOIoFormat`, `ASIOIoFormatType_e`
- constants: `kASIODSDFormat`, `kAsioCanDoIoFormat`, `kAsioGetIoFormat`, `kAsioSetIoFormat`
- function: `ASIOFuture`

Add matching entries to `asio-sys/asio_stub_bindings.rs` so docs.rs and off-Windows checks keep
working.

Add a small enum and three methods on `asio_sys::Driver`:

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsioIoFormat {
    Pcm,
    Dsd,
}

impl Driver {
    /// Query `ASIOFuture(kAsioCanDoIoFormat, ...)` without changing active mode.
    pub fn can_do_io_format(&self, format: AsioIoFormat) -> Result<bool, AsioError>;

    /// Query `ASIOFuture(kAsioGetIoFormat, ...)`.
    pub fn io_format(&self) -> Result<AsioIoFormat, AsioError>;

    /// Switch driver mode via `ASIOFuture(kAsioSetIoFormat, ...)`.
    /// Note: drivers may respond with `kAsioResetRequest`.
    pub fn set_io_format(&self, format: AsioIoFormat) -> Result<(), AsioError>;
}
```

### 2. Canonical `DsdU8` contract (no new `SampleFormat` variants)

Rather than passing raw `LSB1`, `MSB1`, and `NER8` bytes interchangeably under
`SampleFormat::DsdU8` (which would silently corrupt audio when bit order or packing differs):

- Document one canonical bit order for `SampleFormat::DsdU8` matching ALSA's
  `SNDRV_PCM_FORMAT_DSD_U8` (8 samples per byte, oldest sample in the MSB).
- In the ASIO output copy loop, pass `ASIOSTDSDInt8MSB1` bytes through directly and reverse bits
  via a 256-byte lookup table for `ASIOSTDSDInt8LSB1` (no allocation, no scaling).
- Reject `ASIOSTDSDInt8NER8` (1 sample per byte, 8× different density) in the initial change.
- Fill silence on pause or underrun with `DSD_EQUILIBRIUM_BYTE` (`0x69`), reusing
  `src/host/equilibrium.rs`.

### 3. `StreamConfig::sample_rate` semantics

ASIO reports and sets DSD rates as the 1-bit clock rate (for example, `2_822_400` Hz for DSD64),
whereas `DsdU8` carries 8 DSD samples per byte-frame (`352_800` frames/s for DSD64).

Proposal: keep `StreamConfig::sample_rate` consistent with ALSA's frame-rate convention for
`DsdU8` (`352_800` for DSD64), converting `× 8` / `÷ 8` at the ASIO `ASIOSetSampleRate` /
`ASIOGetSampleRate` boundary so `StreamConfig` frame and buffer math stays portable across hosts.
Please confirm whether ALSA PR #1078 already assumes byte-frame rates or 1-bit clock rates before
freezing this rule.

### 4. Driver mode switching in `src/host/asio/`

- In `device.rs`:
  - Map `ASIOSTDSDInt8MSB1 | ASIOSTDSDInt8LSB1` to `SampleFormat::DsdU8` in `convert_data_type`.
  - Report DSD configs only when `can_do_io_format(AsioIoFormat::Dsd)` returns `Ok(true)`.
    Note: some drivers report valid DSD rates and `ASIOSampleType` values only *after* switching
    to `kASIODSDFormat`, so enumeration must not silently mutate an active stream.
- In `stream.rs` (`build_output_stream_raw`):
  - When `sample_format == SampleFormat::DsdU8`, verify no conflicting PCM stream is active on
    the single loaded driver (reject mixed PCM/DSD duplex), save `driver.io_format()`, and call
    `driver.set_io_format(AsioIoFormat::Dsd)` before `output_data_type()`, `set_sample_rate()`,
    and `create_buffers()`.
  - Restore the prior `AsioIoFormat` if setup fails or when the last DSD stream drops (with
    reference-counted mode state so dropping one handle cannot flip an active driver).
  - Copy planar `u8` channel slices directly (applying the bit-reversal LUT only for `LSB1`).

## Open questions for maintainers

1. Can we confirm the canonical bit order and `StreamConfig::sample_rate` convention for
   `SampleFormat::DsdU8` across ALSA (PR #1078) and ASIO?
2. Should `supported_output_configs` expose DSD configs via `kAsioCanDoIoFormat` alone when a
   driver is idle, or require an explicit opt-in helper so enumeration never mutates driver mode?
3. How should `kAsioResetRequest` fired during `set_io_format` be surfaced during stream setup
   (retry once vs return `ErrorKind::StreamInvalidated` / `UnsupportedConfig`)?
4. Separate from DSD: `asio-sys`'s `buffer_switch_time_info` currently locks a global `Mutex`
   with `.unwrap()` and dereferences `time` without a null check. Would a follow-up PR moving
   callback dispatch to lock-free state be welcome?

## Testing / minimal reproducer plan

- Software-only check (no DAC): load a software ASIO driver such as FlexASIO and verify that
  `can_do_io_format(Dsd)`, `io_format()`, and `set_io_format(Dsd)` return clean error codes or
  `false` without crashing or leaving the driver in a broken state.
- Hardware check (with a native-DSD ASIO DAC): verify DSD64/128/256 playback across at least two
  drivers covering both `ASIOSTDSDInt8MSB1` and `ASIOSTDSDInt8LSB1`, mode switching back to PCM
  on drop, mixed-mode duplex rejection, and `kAsioResetRequest` handling.

## Scope

Not included in this initial proposal:

- WASAPI exclusive mode (tracked separately in #106).
- CoreAudio DSD.
- `ASIOSTDSDInt8NER8`.
- New `SampleFormat` variants for bit order.
