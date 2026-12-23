//! The versioned control API of [dsdamp](https://github.com/dsd-toolbox/dsdamp): play, seek,
//! queue, settings and telemetry.
//!
//! Every front end (command line, terminal UI, Winamp-style GUI, the Android remote) is a
//! client of this API, so none of them gets a feature another can't reach. Used in-process,
//! and over TCP with pairing ([`remote`]). Another app can also send a subset of the MPD text
//! protocol ([`mpd`]).
//!
//! The first slice (milestone L1) is in-process: start a [`Session`] on a renderer, send it
//! [`Command`]s, read its [`State`] and subscribe to its [`Event`]s.
//!
//! Version 1 adds queue editing, volume, balance, mute, shuffle, repeat and format fields.
//! Version 2 adds the equalizer and the visualiser. Version 3 adds bit-perfect mode, headroom,
//! fixed volume and the read-ahead report. [`settings`] saves the settings and the queue
//! between runs. The contract is docs/control-api.md.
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
    Command, EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_MAX_DB, EQ_MIN_DB, Equalizer, Event, HEADROOM_MIN_DB, Preset,
    QueueMeta, Repeat, State, Status, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
pub use dsdamp_engine::playlist_file;
pub use dsdamp_engine::readahead::{BYTE_CAP, FeedReport, MountKind, TARGET};
pub use dsdamp_engine::renderer::{Delivery, MixerResampling, OutputInfo, Renderer};
pub use dsdamp_engine::sacd::{self, SacdArea, SacdTrackMeta};
pub use dsdamp_engine::source::{Container, Encoding, TrackInfo};
pub use dsdamp_engine::{Error, Result};
pub use dsdamp_sink::pcm::Visualiser;

pub mod mpd;
pub mod profiles;
pub mod remote;
pub mod settings;

use dsdamp_engine::player::Player;
use std::path::Path;
use std::sync::mpsc::Receiver;

/// The version of this API. It changes when a command, state field or event changes meaning.
pub const API_VERSION: u32 = 3;

/// A running core: a player on one renderer.
#[derive(Debug)]
pub struct Session {
    // Dropped first: the keeper then saves the player's last state and ends.
    player: Player,
    keeper: Option<settings::Keeper>,
    /// Whether the engine applies volume on this output. A network speaker has its own.
    engine_gain: bool,
}

impl Session {
    /// Starts a core playing through `renderer`.
    pub fn start(renderer: Box<dyn Renderer>) -> Result<Session> {
        let engine_gain = renderer.engine_gain();
        Ok(Session { player: Player::spawn(renderer)?, keeper: None, engine_gain })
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

    /// Samples clipped to full scale on the current stream: an overload counter. `0` when
    /// nothing local plays.
    pub fn clipped_samples(&self) -> u64 {
        self.player.clipped_samples()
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

pub use dsdamp_engine::profile::{ConversionFilter, ConversionProfile};
pub use dsdamp_engine::upsample::{ConvertStats, DsdRate, RoomHeadroom};

/// Converts `path` to DSD and drops the bytes after counting them.
///
/// This is not a versioned [`Command`]. Playback is unchanged. The count stands
/// in for a DAC: a real DAC adds bit order, channel mapping and the USB path.
pub fn convert(path: &Path, rate: DsdRate, volume_db: f64) -> Result<ConvertStats> {
    dsdamp_engine::upsample::convert_file(path, rate, volume_db)
}

/// [`convert`] with the choices of `profile`. [`profiles`] has the built-in and saved ones.
///
/// Playback does not convert to DSD yet, so a profile does not change what is heard.
pub fn convert_with(path: &Path, profile: &ConversionProfile, volume_db: f64) -> Result<ConvertStats> {
    dsdamp_engine::upsample::convert_file_with(path, profile, volume_db)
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

    /// A connected SlimProto player.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::slimproto::SlimprotoDevice;

    /// A running SlimProto listener and player registry.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::slimproto::SlimprotoServer;

    /// Starts a SlimProto server on the standard port (3483 TCP and UDP discovery) and waits
    /// briefly for a player matching `name_or_mac` (or the only connected player). FLAC and
    /// standard integer WAV files are streamed bit-perfect; volume uses `audg`.
    #[cfg(feature = "network")]
    pub fn slimproto(name_or_mac: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], dsdamp_netout::slimproto::DEFAULT_PORT));
        let server = SlimprotoServer::bind_with_discovery(addr, addr, "dsdamp")?;
        let device = server.wait_for_player(name_or_mac, std::time::Duration::from_secs(5))?;
        Ok(Box::new(dsdamp_netout::slimproto::SlimprotoRenderer::new(server, &device)))
    }

    /// An AirPlay 1 (RAOP) receiver on the network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::airplay::AirPlayDevice;

    /// The AirPlay 1 (RAOP) receivers on the local network, by name.
    #[cfg(feature = "network")]
    pub fn airplay_devices() -> crate::Result<Vec<AirPlayDevice>> {
        Ok(dsdamp_netout::airplay::discover(DISCOVERY)?)
    }

    /// Plays on the AirPlay 1 (RAOP) receiver named `name` (or the only one on the network):
    /// each track is converted to 16-bit/44.1 kHz ALAC and pushed over RTP/UDP. Never
    /// bit-perfect.
    #[cfg(feature = "network")]
    pub fn airplay(name: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let device = dsdamp_netout::airplay::find(name, DISCOVERY)?;
        Ok(Box::new(dsdamp_netout::airplay::AirPlayRenderer::new(device)))
    }

    /// A UPnP AV MediaRenderer on the network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::upnp_renderer::UpnpDevice;

    /// The UPnP AV MediaRenderers on the local network, by friendly name.
    #[cfg(feature = "network")]
    pub fn upnp_renderers() -> crate::Result<Vec<UpnpDevice>> {
        Ok(dsdamp_netout::upnp_renderer::discover(DISCOVERY)?)
    }

    /// Plays on the UPnP AV MediaRenderer named `name` (or the only one on the network).
    /// Serves the original file over HTTP when `GetProtocolInfo` lists its format (bit-perfect);
    /// otherwise converts to 24-bit FLAC at up to 192 kHz. Volume belongs to the renderer.
    #[cfg(feature = "network")]
    pub fn upnp(name: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        let device = dsdamp_netout::upnp_renderer::find(name, DISCOVERY)?;
        Ok(Box::new(dsdamp_netout::upnp_renderer::UpnpRenderer::new(device)))
    }
}
