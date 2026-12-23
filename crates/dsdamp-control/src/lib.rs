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
//! fixed volume and the read-ahead report. Version 4 adds changing the output while running
//! ([`Command::SwitchOutput`], [`output`]) and saving the settings and the queue between runs
//! ([`settings`]). The contract is docs/control-api.md.
//!
//! ```
//! use dsdamp_control::{Command, Session, Status, outputs};
//!
//! let session = Session::start(outputs::null())?;
//! assert_eq!(session.state().status, Status::Stopped);
//! session.send(Command::Stop)?;
//! # Ok::<(), dsdamp_control::Error>(())
//! ```

pub use dsdamp_engine::folder;
pub use dsdamp_engine::player::{
    Command, EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_MAX_DB, EQ_MIN_DB, Equalizer, Event, HEADROOM_MIN_DB,
    OpenOutput, Opened, Preset, QueueMeta, Repeat, State, Status, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
pub use dsdamp_engine::playlist_file;
pub use dsdamp_engine::readahead::{BYTE_CAP, FeedReport, MountKind, TARGET};
pub use dsdamp_engine::renderer::{Delivery, MixerResampling, OutputInfo, Renderer};
pub use dsdamp_engine::sacd::{self, SacdArea, SacdTrackMeta};
pub use dsdamp_engine::source::{Container, Encoding, TrackInfo, dsd_name};
pub use dsdamp_engine::{Error, Result};
pub use dsdamp_sink::pcm::{GUARD_CEILING_DB, PeakGuardReport, Visualiser};

mod conns;
pub mod mpd;
pub mod output;
pub mod remote;
pub mod settings;

pub use output::{OutputEntry, OutputId, OutputKind, OutputList};

use dsdamp_engine::player::Player;
use std::path::Path;
use std::sync::mpsc::Receiver;

/// The version of this API. It changes when a command, state field or event changes meaning.
pub const API_VERSION: u32 = 4;

/// A running core: a player on one renderer.
#[derive(Debug)]
pub struct Session {
    // Dropped first: the keeper then saves the player's last state and ends.
    player: Player,
    keeper: Option<settings::Keeper>,
}

impl Session {
    /// Starts a core playing through `renderer`. [`State::output_id`] is empty until playback
    /// moves to another output; [`Session::start_on`] sets it from the start.
    pub fn start(renderer: Box<dyn Renderer>) -> Result<Session> {
        Session::start_with(Opened { id: String::new(), renderer }, output::opener())
    }

    /// Opens the output `id` names, which can take seconds, and starts a core playing there.
    pub fn start_on(id: &OutputId) -> Result<Session> {
        Session::start_with(output::open(id)?, output::opener())
    }

    /// Starts a core on `first` that opens other outputs with `open`.
    pub fn start_with(first: Opened, open: OpenOutput) -> Result<Session> {
        Ok(Session { player: Player::spawn_switchable(first, open)?, keeper: None })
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

    /// What the true-peak guard has done on the current stream: whether it works, how far it
    /// turns the level down and the highest true peak it met.
    pub fn peak_guard(&self) -> PeakGuardReport {
        self.player.peak_guard()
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

pub use dsdamp_engine::upsample::{ConvertStats, DsdRate};

/// Converts `path` to DSD and drops the bytes after counting them.
///
/// This is not a versioned [`Command`]. Playback is unchanged. The count stands
/// in for a DAC: a real DAC adds bit order, channel mapping and the USB path.
pub fn convert(path: &Path, rate: DsdRate, volume_db: f64) -> Result<ConvertStats> {
    dsdamp_engine::upsample::convert_file(path, rate, volume_db)
}

/// The renderers a front end can choose from.
pub mod outputs {
    use super::Renderer;
    #[cfg(feature = "network")]
    use super::{OutputId, OutputKind};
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

    #[cfg(feature = "network")]
    fn open(kind: OutputKind, device: Option<&str>) -> crate::Result<Box<dyn Renderer>> {
        Ok(super::output::open(&OutputId::new(kind, device))?.renderer)
    }

    /// A Sonos speaker on the network.
    #[cfg(feature = "network")]
    pub use dsdamp_netout::sonos::SonosDevice;

    /// How long discovery listens for speakers.
    #[cfg(feature = "network")]
    pub(crate) const DISCOVERY: std::time::Duration = std::time::Duration::from_secs(2);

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
        open(OutputKind::Sonos, name)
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
        open(OutputKind::Cast, name)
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
        open(OutputKind::Roon, zone)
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
        open(OutputKind::Slimproto, name_or_mac)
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
        open(OutputKind::Airplay, name)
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
        open(OutputKind::Upnp, name)
    }
}
