//! Network outputs of [dsdamp](https://github.com/dsd-toolbox/dsdamp): speakers that pull
//! audio over HTTP while dsdamp controls them, and AirPlay 1 (RAOP) push receivers.
//!
//! - [`airplay`]: AirPlay 1 (RAOP) receivers (ALAC 16-bit/44.1 kHz over RTP/UDP with RTSP
//!   control), as an engine [`Renderer`](dsdamp_engine::renderer::Renderer).
//! - [`cast`]: Chromecast and other Cast devices, as an engine [`Renderer`](dsdamp_engine::renderer::Renderer).
//! - [`encode`]: a track to 24-bit FLAC (libFLAC) at a rate the target takes, through the
//!   engine's source and resampler.
//! - [`http`]: a small media server for the local network (GET, HEAD, byte ranges, CORS)
//!   and a small client for device control.
//! - [`upnp`]: SSDP discovery, SOAP calls and the XML reading they need.
//! - [`sonos`]: Sonos speakers, as an engine [`Renderer`](dsdamp_engine::renderer::Renderer).
//! - [`upnp_renderer`]: generic UPnP AV MediaRenderers, with direct bit-perfect serving when
//!   `GetProtocolInfo` lists the track format and 24-bit FLAC fallback otherwise.
//! - [`dop`]: DSD64 as DoP in 24-bit FLAC, for UPnP renderers that ask for it.
//! - [`cast`]: Chromecast and other Cast devices, the same way.
//! - [`stream`]: encoding on a worker thread while the media server already serves the file.
//!
//! Everything a device sends is untrusted input: size-limited, never panicking, fuzzed
//! (`fuzz/`).

pub mod airplay;
pub mod cast;
pub mod dop;
pub mod encode;
pub mod error;
pub mod flac;
pub mod http;
mod mdns;
pub mod slimproto;
pub mod sonos;
pub mod stream;
pub mod upnp;
pub mod upnp_renderer;
mod workdir;

pub use error::{Error, Result};
