//! The versioned control API of [dsdamp](https://github.com/dsd-toolbox/dsdamp): play, seek,
//! queue, settings and telemetry.
//!
//! Every front end (command line, terminal UI, Winamp-style GUI, the Android remote) is a
//! client of this API, so none of them gets a feature another can't reach. Used in-process
//! first, then over a local socket.
//!
//! The first slice (milestone L1) is in-process: start a [`Session`] on a renderer, send it
//! [`Command`]s, read its [`State`] and subscribe to its [`Event`]s.
//!
//! Version 1 adds queue editing, volume, balance, mute, shuffle, repeat and format fields.
//! Version 2 adds the equalizer and the visualiser. The contract is docs/control-api.md.
//!
//! ```
//! use dsdamp_control::{Command, Session, Status, outputs};
//!
//! let session = Session::start(outputs::null())?;
//! assert_eq!(session.state().status, Status::Stopped);
//! session.send(Command::Stop)?;
//! # Ok::<(), dsdamp_control::Error>(())
//! ```

pub use dsdamp_engine::player::{
    Command, EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_MAX_DB, EQ_MIN_DB, Equalizer, Event, Preset, Repeat, State,
    Status, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
pub use dsdamp_engine::renderer::{Delivery, MixerResampling, OutputInfo, Renderer};
pub use dsdamp_engine::source::{Container, Encoding, TrackInfo};
pub use dsdamp_engine::{Error, Result};
pub use dsdamp_sink::pcm::Visualiser;

use dsdamp_engine::player::Player;
use std::path::Path;
use std::sync::mpsc::Receiver;

/// The version of this API. It changes when a command, state field or event changes meaning.
pub const API_VERSION: u32 = 2;

/// A running core: a player on one renderer.
#[derive(Debug)]
pub struct Session {
    player: Player,
}

impl Session {
    /// Starts a core playing through `renderer`.
    pub fn start(renderer: Box<dyn Renderer>) -> Result<Session> {
        Ok(Session { player: Player::spawn(renderer)? })
    }

    /// Sends a command.
    pub fn send(&self, command: Command) -> Result<()> {
        self.player.send(command)
    }

    /// The current state.
    pub fn state(&self) -> State {
        self.player.state()
    }

    /// Events from now on.
    pub fn subscribe(&self) -> Receiver<Event> {
        self.player.subscribe()
    }

    /// The latest visualiser window and its band levels. Empty when playback is stopped or
    /// the output is not PCM. Levels are computed on this thread.
    pub fn visualiser(&self) -> Visualiser {
        self.player.visualiser()
    }
}

/// What a file is and how it would play, without playing it.
pub fn probe(path: &Path) -> Result<TrackInfo> {
    dsdamp_engine::source::open(path).map(|s| s.info().clone())
}

/// The renderers a front end can choose from.
pub mod outputs {
    use super::Renderer;
    use dsdamp_engine::renderer::LocalRenderer;
    use dsdamp_sink::pcm::{NullSink, Pace};

    /// Plays into nothing, at real-time pace: for headless tests.
    pub fn null() -> Box<dyn Renderer> {
        Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))
    }

    /// Plays on the system's default output (Bluetooth earbuds and speakers included),
    /// through the operating system's mixer. Converted to PCM and never bit-perfect.
    #[cfg(feature = "system")]
    pub fn system() -> Box<dyn Renderer> {
        Box::new(LocalRenderer::new(dsdamp_sink::system::SystemSink::new()))
    }

    /// A Sonos speaker on the network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::sonos::SonosDevice;

    /// How long discovery listens for speakers.
    #[cfg(feature = "network")]
    const DISCOVERY: std::time::Duration = std::time::Duration::from_secs(2);

    /// The Sonos speakers on the local network, by room name (grouped speakers play through
    /// their group).
    #[cfg(feature = "network")]
    pub fn sonos_speakers() -> crate::Result<Vec<SonosDevice>> {
        Ok(dsdamp_netout::sonos::discover(DISCOVERY)?)
    }

    /// Plays on the Sonos speaker in room `name` (or the only one on the network): each
    /// track is converted to 24-bit FLAC at 44.1 or 48 kHz, which the speaker pulls over
    /// HTTP. Never bit-perfect.
    #[cfg(feature = "network")]
    pub fn sonos(name: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let all = dsdamp_netout::sonos::discover(DISCOVERY)?;
        let device = dsdamp_netout::sonos::find_among(&all, name)?;
        Ok(Box::new(dsdamp_netout::sonos::SonosRenderer::with_speakers(device, &all)))
    }

    /// A Chromecast or other Cast device on the network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::cast::CastDevice;

    /// The Cast devices on the local network, by name.
    #[cfg(feature = "network")]
    pub fn cast_devices() -> crate::Result<Vec<CastDevice>> {
        Ok(dsdamp_netout::cast::discover(DISCOVERY)?)
    }

    /// Plays on the Cast device named `name` (or the only one on the network) through its
    /// Default Media Receiver: each track is converted to 24-bit FLAC at up to 96 kHz, which
    /// the device pulls over HTTP. Never bit-perfect.
    #[cfg(feature = "network")]
    pub fn cast(name: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let device = dsdamp_netout::cast::find(name, DISCOVERY)?;
        Ok(Box::new(dsdamp_netout::cast::CastRenderer::new(device)))
    }

    /// A Roon Core discovered over SOOD on the local network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::roon::RoonCore;

    /// The Roon Cores discovered on the local network over SOOD. Empty when no Core answers.
    #[cfg(feature = "network")]
    pub fn roon_cores() -> crate::Result<Vec<RoonCore>> {
        Ok(dsdamp_netout::roon::discover(DISCOVERY)?)
    }

    /// Connects to a discovered Roon Core, waits for pairing approval if not yet paired
    /// (persisting the pairing token in dsdamp's config dir), selects `zone`, and returns
    /// a renderer streaming 24-bit FLAC over HTTP through `com.roonlabs.audioinput:1`.
    #[cfg(feature = "network")]
    pub fn roon(zone: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let cores = dsdamp_netout::roon::discover(DISCOVERY)?;
        let core = dsdamp_netout::roon::find_core_among(&cores, None)?;
        let store = dsdamp_netout::roon::default_config_path();
        let client = std::sync::Arc::new(dsdamp_netout::roon::RoonClient::connect(
            &core.authority,
            store,
            dsdamp_netout::roon::PAIR_TIMEOUT,
        )?);
        let target = client.find_zone(zone)?;
        Ok(Box::new(dsdamp_netout::roon::RoonRenderer::new(client, target)))
    }
}
