//! TCP transport for the control API: length-prefixed JSON, a pairing code, and mDNS.
//!
//! A front end connects, pairs with the six-digit code shown on the playing machine, and then
//! sends [`crate::Command`]s. Later connections send the secret issued at pairing. The secret
//! is not advertised.
//!
//! The tests bind `127.0.0.1` and use the null output. That stands in for a remote on another
//! machine. It does not play to a DAC. What a real DAC still has to confirm is issue #7:
//! native DSD, bit order, channel mapping and the hardware listen.
//!
//! The byte layout is `docs/control-remote.md`.

mod client;
mod details;
mod discover;
mod error;
mod io;
mod pair;
mod server;
mod wire;

#[cfg(all(test, not(miri)))]
mod loopback;

pub use client::RemoteClient;
pub use details::{Details, Feed, Output, QueueEntry, Track};
pub use discover::{Advertiser, Found, SERVICE, browse, service_info};
pub use error::{Error, Result};
pub use pair::Pairing;
pub use server::RemoteServer;
pub use wire::{
    Decoder, Frame, MAX_FRAME, MAX_PATH, MAX_PATHS, MAX_QUEUE, Notice, Snapshot, WIRE_API, WireCmd, encode,
    from_command, to_command,
};
