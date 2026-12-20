//! Roon output through the official extension API (`SOOD`, `MOO/1` over WebSocket,
//! `com.roonlabs.audioinput:1` and `com.roonlabs.transport:2`).
//!
//! No RAAT code is used and no JavaScript is vendored. Everything received from a Core is
//! untrusted, size-limited, bounds-checked and fuzzed (`fuzz/`). Audio is encoded to 24-bit
//! FLAC (DSD is converted to PCM) and pulled by Roon Core over [`crate::http::MediaServer`].

pub mod client;
pub mod moo;
pub mod renderer;
pub mod sood;
pub mod store;
pub mod ws;

pub use client::{CoreInfo, RoonClient, RoonOutput, RoonVolume, RoonZone, find_zone_among};
pub use renderer::{MAX_RATE, RoonRenderer};
pub use sood::{RoonCore, discover, discover_at};
pub use store::{TokenStore, default_config_path};

use crate::error::{Error, Result};
use std::time::Duration;

/// How long discovery waits for SOOD replies from Roon Cores.
pub const DISCOVERY_WAIT: Duration = Duration::from_secs(2);
/// How long initial pairing waits for the user to enable the extension in Roon.
pub const PAIR_TIMEOUT: Duration = Duration::from_secs(60);

/// Selects one Roon Core from `all` by name or IP (case-insensitive), or the only Core when
/// `all` has length 1.
pub fn find_core_among(all: &[RoonCore], name: Option<&str>) -> Result<RoonCore> {
    let names = || all.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => all
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(n) || c.authority == n || c.ip.to_string() == n)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("Roon Core {n:?} (found: {})", names()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound("no Roon Core found on the network".to_owned())),
        None => Ok(all[0].clone()),
    }
}
