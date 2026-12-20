//! A subset of the MPD text protocol, so another app can drive this player.
//!
//! The listener speaks line-oriented commands. It does not carry audio. Playback uses the
//! [`crate::Session`] output, which in tests is the null output on the loopback interface.
//! That stands in for another app and for a DAC. A real DAC is issue #7: native DSD, bit
//! order, channel mapping and a listen on hardware.
//!
//! The commands and the limits are `docs/mpd-protocol.md`. An OpenHome renderer is not this
//! module.

mod error;
mod paths;
mod proto;
mod server;

#[cfg(all(test, not(miri)))]
mod loopback;

pub use error::{Error, Result};
pub use proto::{LineDecoder, MAX_LINE, parse_line};
pub use server::{MpdServer, canonical_root};
