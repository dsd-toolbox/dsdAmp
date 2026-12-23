//! Media keys and "now playing" for dsdamp's front ends.
//!
//! A front end starts [`Controls`] beside its session. The desktop then shows what plays, and
//! its media keys, its media panel, headset buttons and tools such as `playerctl` control it:
//! through MPRIS (D-Bus) on Linux and the system media transport controls on Windows. This
//! crate holds no playback logic. It turns the core's [`State`] and [`Event`]s into what the
//! desktop shows, and what the desktop asks for into [`Action`]s, which the front end carries
//! out as if they were its own keys.
//!
//! [`Controls::start`] returns at once: the desktop is reached from a thread of its own, so a
//! slow or missing one never delays the front end. Without a session bus nothing is published,
//! and nothing else changes.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", windows, test))]
mod model;
#[cfg(any(target_os = "linux", windows))]
mod run;
#[cfg(windows)]
mod windows;

use std::sync::mpsc::Receiver;

use dsdamp_control::{Command, Event, State};

/// Something the desktop asks the front end to do.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Action {
    /// Send this to the core.
    Send(Command),
    /// Bring the front end's window to the front.
    Raise,
    /// Leave the program.
    Quit,
}

/// How the program presents itself to the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Player {
    /// The end of the MPRIS bus name, for example `dsdamp`: letters, digits, `_` and `-`, not
    /// starting with a digit.
    pub name: &'static str,
    /// The name people see.
    pub identity: &'static str,
    /// The name of the installed `.desktop` file, without its extension, for the icon.
    pub desktop_entry: Option<&'static str>,
    /// Whether the front end acts on [`Action::Raise`].
    pub can_raise: bool,
}

/// Why the media controls could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// This operating system has no support here yet.
    #[error("media keys are not supported on this system")]
    Unsupported,
    /// A thread could not be started.
    #[error("can't start the media controls: {0}")]
    Thread(#[from] std::io::Error),
}

/// A result with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// The published controls. Dropping this takes them back without waiting for the desktop.
#[derive(Debug)]
pub struct Controls {
    #[cfg(any(target_os = "linux", windows))]
    _running: run::Running,
}

impl Controls {
    /// Publishes `player`, showing `state` and then what `events` report. `act` is called on
    /// another thread for each request; it should only hand the action on.
    ///
    /// Subscribe before taking `state`, so that no change is missed. The desktop is reached in
    /// the background: when that fails, for example without a session bus, the controls stay
    /// silently absent.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] where there is no support, [`Error::Thread`] when no thread can
    /// be started. A front end goes on without media keys then.
    pub fn start(
        player: Player,
        state: State,
        events: Receiver<Event>,
        act: impl Fn(Action) + Send + Sync + 'static,
    ) -> Result<Controls> {
        #[cfg(any(target_os = "linux", windows))]
        {
            let running = run::Running::start(player, state, events, Box::new(act), None)?;
            Ok(Controls { _running: running })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (player, state, events, act);
            Err(Error::Unsupported)
        }
    }
}
