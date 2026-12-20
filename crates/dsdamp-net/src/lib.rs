//! TCP protocol for a DSD endpoint.
//!
//! The player sends packed DSD. The endpoint owns the output and grants credit, so the output
//! clock is the only clock. Buffer underruns and clock underruns are counted apart. The byte
//! layout is `docs/net-protocol.md`.
//!
//! [`serve_one`] is the endpoint role. [`play_slice`], [`play_pattern`] and [`query_caps`] are
//! the player role. A capture file is the audio bytes taken from the ring; a byte-identical
//! claim also needs both underrun counts to be zero.

mod error;
mod format;
mod output;
mod player;
mod serve;
mod sink;
mod wire;

#[cfg(test)]
mod loopback;

pub use error::{Error, Result};
pub use format::{Caps, Packing, RATES, StreamFormat};
pub use output::{AudioOut, CaptureFile, CaptureOpen, OpenOut};
pub use player::{check_pattern, pattern_at, play_pattern, play_slice, query_caps};
pub use serve::{ManualClock, Pace, QUIET, Report, ServeCfg, serve_one};
pub use wire::reject;
pub use wire::{
    CapsReply, Data, Decoder, Finished, Hello, Message, PREAMBLE, ServerHello, Status, VERSION, encode,
};
