//! DSD and PCM frame formats, the frame packers and the `Sink` trait of
//! [dsdamp](https://github.com/dsd-toolbox/dsdamp).
//!
//! The packers turn per-channel DSD or PCM into the frame layout a driver takes (`DSD_U8`,
//! `DSD_U16_LE/BE`, `DSD_U32_LE/BE`, DoP, ASIO `Int8` LSB/MSB). A capture sink records exactly
//! the bytes a backend would hand to its driver, so bit-perfect output is tested without
//! hardware. Platform backends sit behind features. The packers arrive with milestone M1; see
//! `docs/design.md`.
//!
//! What exists now is the PCM path of the listenable prototype (milestone L1): [`pcm`], an
//! interleaved `f32` stream fed through a lock-free ring, and [`pcm::NullSink`], which plays
//! into nothing for tests and headless runs. [`dop`] packs DoP frames into a capture, which is
//! the software stand-in for a DAC. On Windows, `wasapi_exclusive` tries exclusive mode.

pub mod dop;
pub mod error;
pub mod pcm;
#[cfg(feature = "cpal")]
pub mod system;
#[cfg(windows)]
pub mod wasapi_exclusive;

pub use error::{Error, Result};
pub use rtrb;
