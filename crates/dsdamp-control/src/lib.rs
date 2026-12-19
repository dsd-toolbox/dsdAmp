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
//! ```
//! use dsdamp_control::{Command, Session, Status, outputs};
//!
//! let session = Session::start(outputs::null())?;
//! assert_eq!(session.state().status, Status::Stopped);
//! session.send(Command::Stop)?;
//! # Ok::<(), dsdamp_control::Error>(())
//! ```

pub use dsdamp_engine::player::{Command, Event, State, Status};
pub use dsdamp_engine::renderer::{OutputInfo, Renderer};
pub use dsdamp_engine::source::{Container, Encoding, TrackInfo};
pub use dsdamp_engine::{Error, Result};

use dsdamp_engine::player::Player;
use std::path::Path;
use std::sync::mpsc::Receiver;

/// The version of this API. It changes when a command, state field or event changes meaning.
pub const API_VERSION: u32 = 0;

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
}
