//! Changing the output while the player runs.
//!
//! Opening an output can take seconds (discovery, pairing), so it happens on a thread of its
//! own while the current one plays on. The player thread then swaps the renderers and carries
//! on at the same position. The output given up is kept until the new one has started its
//! first track, so a device that opens and then refuses to play is undone too.
//!
//! The engine does not know what the identifiers mean: whoever starts the player supplies the
//! function that opens them.

use super::{Core, Event, Msg, Status, lock};
use crate::error::{Error, Result};
use crate::renderer::Renderer;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// An output ready to play.
#[derive(Debug)]
pub struct Opened {
    /// Its identifier, as [`State::output_id`](super::State::output_id) will show it. It may be
    /// more exact than the one asked for.
    pub id: String,
    /// The output.
    pub renderer: Box<dyn Renderer>,
}

/// Opens the output with an identifier. Called on a thread of its own, so it may block, and
/// possibly several times at once.
pub type OpenOutput = Arc<dyn Fn(&str) -> Result<Opened> + Send + Sync>;

/// For a player that has no way to open another output.
pub(super) fn fixed() -> OpenOutput {
    Arc::new(|_| Err(Error::Unsupported("this player can't change outputs".to_owned())))
}

/// Why a track did not start.
pub(super) enum StartError {
    /// It could not be opened.
    Source(Error),
    /// The renderer did not take it.
    Output(Error),
}

/// The player's state for changing outputs.
pub(super) struct Outputs {
    open: OpenOutput,
    tx: Sender<Msg>,
    /// Counts the requests; only the answer to the last one is used.
    number: u64,
    /// The output given up, and its identifier, until the new one has started a track.
    previous: Option<Opened>,
    /// Paused across a change: the new output has not been given the track yet.
    pub(super) parked: bool,
    /// Added to the renderer's positions ([`crate::renderer::Started::origin`]).
    pub(super) origin: Duration,
}

impl Outputs {
    pub(super) fn new(open: OpenOutput, tx: Sender<Msg>) -> Outputs {
        Outputs { open, tx, number: 0, previous: None, parked: false, origin: Duration::ZERO }
    }

    /// A track has started: the output works, so the one before it can go.
    pub(super) fn started(&mut self, origin: Duration) {
        self.origin = origin;
        self.parked = false;
        if let Some(previous) = self.previous.take() {
            retire(previous.renderer);
        }
    }
}

/// Drops a stopped renderer without making the player wait for its connections to close.
fn retire(renderer: Box<dyn Renderer>) {
    // Without a thread the closure, and the renderer with it, is dropped here.
    let _ = std::thread::Builder::new().name("dsdamp-output-close".to_owned()).spawn(move || drop(renderer));
}

impl Core {
    /// Starts [`super::Command::SwitchOutput`].
    pub(super) fn switch_output(&mut self, id: String) {
        // An earlier request still being opened is out of date from here on.
        self.outputs.number += 1;
        if id == self.state.output_id {
            self.state.switching_to = None;
            self.publish();
            return;
        }
        let number = self.outputs.number;
        let (open, tx) = (Arc::clone(&self.outputs.open), self.outputs.tx.clone());
        let wanted = id.clone();
        let thread = std::thread::Builder::new().name("dsdamp-output-open".to_owned()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| open(&wanted)))
                .unwrap_or_else(|_| Err(Error::Renderer("opening the output panicked".to_owned())));
            // The player may be gone; then the output is closed here.
            let _ = tx.send(Msg::Opened(number, result));
        });
        self.state.switching_to = Some(id);
        match thread {
            // Never joined: a player that is dropped does not wait for a slow device.
            Ok(_) => self.publish(),
            Err(e) => self.opened(number, Err(e.into())),
        }
    }

    /// The answer of the thread started by [`Self::switch_output`].
    pub(super) fn opened(&mut self, number: u64, result: Result<Opened>) {
        if number != self.outputs.number {
            if let Ok(late) = result {
                retire(late.renderer);
            }
            return;
        }
        let wanted = self.state.switching_to.take().unwrap_or_default();
        match result {
            Ok(opened) => self.adopt(opened),
            Err(e) => {
                self.publish();
                self.emit(&Event::OutputSwitchFailed { output: wanted, error: e.to_string() });
            }
        }
    }

    /// Moves playback to `new`.
    fn adopt(&mut self, new: Opened) {
        // The position, and which track is audible, as of now.
        self.tick();
        self.renderer.stop();
        *lock(&self.live) = None;
        self.queued_tracks.clear();
        self.prefetched = None;
        let old = self.install(new);
        // After several changes without a track in between, only the first one is known to work.
        if self.outputs.previous.is_none() {
            self.outputs.previous = Some(old);
        } else {
            retire(old.renderer);
        }
        match (self.state.status, self.playlist.current()) {
            (Status::Playing, Some(index)) => self.play_at(index, Some(self.state.position)),
            (Status::Paused, Some(_)) => {
                self.outputs.parked = true;
                self.state.output = None;
                self.publish();
            }
            _ => self.publish(),
        }
    }

    /// Puts `new` in place with the player's settings and returns what was there.
    fn install(&mut self, new: Opened) -> Opened {
        let renderer = std::mem::replace(&mut self.renderer, new.renderer);
        let id = std::mem::replace(&mut self.state.output_id, new.id);
        self.state.renderer = self.renderer.name();
        self.state.own_volume = !self.renderer.engine_gain();
        self.renderer.set_bit_perfect(self.bit_perfect);
        // Before the first sample, so a track does not start at full volume.
        self.push_gain(true);
        self.push_eq(true);
        Opened { id, renderer }
    }

    /// Goes back to the previous output when the new one fails to start its first track with
    /// `error`. A track that was `resuming` played on the previous output, so any error is the
    /// new output's; otherwise the track itself may be at fault, and only an unreachable
    /// output counts. Returns whether it went back.
    pub(super) fn revert_output(&mut self, error: &Error, resuming: bool) -> bool {
        if !resuming && !error.is_output_level() {
            return false;
        }
        let Some(previous) = self.outputs.previous.take() else { return false };
        self.renderer.stop();
        let failed = self.install(previous);
        retire(failed.renderer);
        self.emit(&Event::OutputSwitchFailed { output: failed.id, error: error.to_string() });
        true
    }

    /// Resumes a track paused across an output change. Returns whether there was one.
    pub(super) fn resume_parked(&mut self) -> bool {
        let (true, Some(index)) = (self.outputs.parked, self.playlist.current()) else { return false };
        self.play_at(index, Some(self.state.position));
        true
    }

    /// Seeks a track paused across an output change. Returns whether there was one.
    pub(super) fn seek_parked(&mut self, to: Duration) -> bool {
        if !self.outputs.parked {
            return false;
        }
        let end = self.state.track.as_ref().map_or(Duration::ZERO, |t| t.duration());
        self.state.position = to.min(end);
        self.publish();
        self.emit(&Event::Position(self.state.position));
        true
    }
}
