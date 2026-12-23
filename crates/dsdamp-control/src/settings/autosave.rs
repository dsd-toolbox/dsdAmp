//! Writing in the background: changes are gathered for a moment and written on a thread of
//! their own, and the last ones are written when the owner lets go.

use super::store::{Document, Store};
use super::{Settings, SoundOwner};
use dsdamp_engine::player::{Event, State};
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long changes are gathered before they are written. A dragged slider makes one write in
/// this time, not one for every step.
const GATHER: Duration = Duration::from_secs(1);
/// How often the position in the current entry is written while it plays. It is written on
/// exit as well; this is for a crash or a power cut.
const POSITION_EVERY: Duration = Duration::from_secs(30);

/// Told on the saving thread, once, when saving starts to fail.
pub type Report = Box<dyn Fn(&str) + Send>;

/// The delays, so tests need not wait for the real ones.
#[derive(Clone, Copy, Debug)]
pub(super) struct Delays {
    pub(super) gather: Duration,
    pub(super) position: Duration,
}

impl Default for Delays {
    fn default() -> Delays {
        Delays { gather: GATHER, position: POSITION_EVERY }
    }
}

/// Gathers messages and writes what they add up to.
trait Gather<M> {
    /// Takes a message. `Some` when it needs writing, at the latest after this long.
    fn take(&mut self, message: M) -> Option<Duration>;
    /// Writes, if anything differs from the file.
    fn write(&mut self);
}

/// Runs until every sender is gone, then writes what is left.
fn gather<M>(rx: &Receiver<M>, sink: &mut impl Gather<M>) {
    let mut due: Option<Instant> = None;
    loop {
        let got = match due {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => match at.checked_duration_since(Instant::now()) {
                Some(left) => rx.recv_timeout(left),
                // Overdue, even when messages keep coming.
                None => Err(RecvTimeoutError::Timeout),
            },
        };
        match got {
            Ok(message) => {
                if let Some(within) = sink.take(message) {
                    let at = Instant::now() + within;
                    due = Some(due.map_or(at, |d| d.min(at)));
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                due = None;
                sink.write();
            }
            Err(RecvTimeoutError::Disconnected) => {
                sink.write();
                return;
            }
        }
    }
}

/// The file and what it holds.
struct Target<T> {
    store: Store,
    saved: T,
    report: Report,
    /// The last write had a problem, which has been reported.
    failing: bool,
}

impl<T: Document> Target<T> {
    fn new(store: Store, saved: T, report: Report) -> Target<T> {
        Target { store, saved, report, failing: false }
    }

    /// Writes `now` unless the file already holds it, as far as this program knows: one that
    /// changed nothing leaves another's file alone.
    fn write(&mut self, mut now: T) {
        now.sanitise();
        if now == self.saved {
            return;
        }
        let problem = match self.store.save(&now) {
            Ok(short) => {
                self.saved = now;
                short.then(|| "the queue is too long to save; the rest is saved".to_owned())
            }
            Err(e) => Some(format!("can't save {}: {e}", self.store.path().display())),
        };
        if let Some(p) = &problem {
            if !self.failing {
                (self.report)(p);
            }
        }
        self.failing = problem.is_some();
    }
}

/// Saves one document whenever it changes. Dropping it writes the last change and waits for
/// that.
#[derive(Debug)]
pub struct Autosave<T> {
    tx: Option<Sender<T>>,
    thread: Option<JoinHandle<()>>,
}

struct Latest<T> {
    target: Target<T>,
    now: Option<T>,
    gather: Duration,
}

impl<T: Document> Gather<T> for Latest<T> {
    fn take(&mut self, message: T) -> Option<Duration> {
        self.now = Some(message);
        Some(self.gather)
    }

    fn write(&mut self) {
        if let Some(now) = self.now.take() {
            self.target.write(now);
        }
    }
}

impl<T: Document + 'static> Autosave<T> {
    /// Saves to `store`, which holds `saved` now.
    pub fn start(store: Store, saved: T, report: Report) -> io::Result<Autosave<T>> {
        let (tx, rx) = mpsc::channel();
        let mut sink = Latest { target: Target::new(store, saved, report), now: None, gather: GATHER };
        let thread = std::thread::Builder::new()
            .name("dsdamp-save".to_owned())
            .spawn(move || gather(&rx, &mut sink))?;
        Ok(Autosave { tx: Some(tx), thread: Some(thread) })
    }

    /// Saves `document` soon. Returns at once.
    pub fn save(&self, document: T) {
        if let Some(tx) = &self.tx {
            // The thread ends only when this is dropped.
            let _ = tx.send(document);
        }
    }
}

impl<T> Drop for Autosave<T> {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Saves a session's [`Settings`] from its events. It ends, after a last write, when the
/// player is gone; dropping it waits for that, so drop the player first.
#[derive(Debug)]
pub(crate) struct Keeper {
    thread: Option<JoinHandle<()>>,
}

struct Listening {
    target: Target<Settings>,
    sound: SoundOwner,
    state: Option<State>,
    delays: Delays,
}

impl Gather<Event> for Listening {
    fn take(&mut self, event: Event) -> Option<Duration> {
        match event {
            Event::State(state) => {
                self.state = Some(state);
                Some(self.delays.gather)
            }
            Event::Position(at) => {
                self.state.as_mut()?.position = at;
                Some(self.delays.position)
            }
            _ => None,
        }
    }

    fn write(&mut self) {
        if let Some(state) = &self.state {
            let now = Settings::from_state(state, &self.target.saved, self.sound);
            self.target.write(now);
        }
    }
}

impl Keeper {
    pub(super) fn start(
        events: Receiver<Event>,
        store: Store,
        saved: Settings,
        sound: SoundOwner,
        delays: Delays,
        report: Report,
    ) -> io::Result<Keeper> {
        let mut sink = Listening { target: Target::new(store, saved, report), sound, state: None, delays };
        let thread = std::thread::Builder::new()
            .name("dsdamp-save".to_owned())
            .spawn(move || gather(&events, &mut sink))?;
        Ok(Keeper { thread: Some(thread) })
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
