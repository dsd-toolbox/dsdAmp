//! DSD and PCM frame formats, the frame packers and the `Sink` trait of
//! [dsdamp](https://github.com/dsd-toolbox/dsdamp).
//!
//! The packers in [`dsd`] turn per-channel DSD into the frame layout a driver takes (`DSD_U8`,
//! `DSD_U16_LE/BE`, `DSD_U32_LE/BE`, DoP, ASIO `Int8` LSB/MSB). [`Capture`] records exactly the
//! bytes a backend would hand to its driver, and [`NullBytes`] drops them and counts. Platform
//! backends sit behind features. The driver `Sink` trait, and a null paced by a clock, are the
//! S1 draft; see `docs/design.md`.
//!
//! The PCM path of the listenable prototype is [`pcm`]: an interleaved `f32` stream fed through
//! a lock-free ring, and [`pcm::NullSink`], which plays into nothing for tests and headless runs.
//! [`dop`] packs DoP frames into a capture, which is the software stand-in for a DAC. On
//! Windows, `wasapi_exclusive` tries exclusive mode.

pub mod dop;
pub mod dsd;
pub mod error;
pub mod pcm;
#[cfg(feature = "cpal")]
pub mod system;
#[cfg(windows)]
pub mod wasapi_exclusive;

pub use error::{Error, Result};
pub use rtrb;

/// Bytes a backend would hand its driver. Tests compare this with a golden pack.
#[derive(Debug, Default)]
pub struct Capture {
    bytes: Vec<u8>,
}

impl Capture {
    /// Append one packed buffer.
    pub fn write(&mut self, packed: &[u8]) {
        self.bytes.extend_from_slice(packed);
    }

    /// Everything recorded so far.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Drops packed bytes and counts them. A clock-paced null waits on the driver `Sink` trait.
#[derive(Debug, Default)]
pub struct NullBytes {
    written: u64,
}

impl NullBytes {
    /// Count `packed` and drop it.
    pub fn write(&mut self, packed: &[u8]) {
        self.written += packed.len() as u64;
    }

    /// Bytes passed to [`Self::write`].
    pub fn written(&self) -> u64 {
        self.written
    }
}
