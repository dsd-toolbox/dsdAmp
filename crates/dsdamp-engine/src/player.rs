//! The player: a queue of files, the transport (play, pause, stop, next, previous) and the
//! state every front end shows. It runs on its own thread and plays through one
//! [`Renderer`].

use crate::error::{Error, Result};
use crate::renderer::{OutputInfo, Renderer};
use crate::source::{self, TrackInfo};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the player checks the renderer while playing.
const TICK: Duration = Duration::from_millis(20);
/// How often a position event is sent while playing.
const POSITION_EVERY: Duration = Duration::from_millis(500);

/// A request to the player.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// Replace the queue with these files and play the first.
    Open(Vec<PathBuf>),
    /// Play: resume when paused, start the current track when stopped.
    Play,
    /// Pause when playing.
    Pause,
    /// Pause when playing, play otherwise.
    TogglePause,
    /// Stop and release the output.
    Stop,
    /// The next track in the queue.
    Next,
    /// The previous track in the queue.
    Previous,
    /// Seek within the current track to this position from its start.
    Seek(Duration),
}

/// The transport state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Status {
    /// Nothing plays.
    #[default]
    Stopped,
    /// A track plays.
    Playing,
    /// A track is paused.
    Paused,
}

/// What the player is doing.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct State {
    /// The transport state.
    pub status: Status,
    /// The queue.
    pub queue: Vec<PathBuf>,
    /// The current position in the queue.
    pub index: Option<usize>,
    /// The track playing or paused.
    pub track: Option<TrackInfo>,
    /// Where it plays and in what format.
    pub output: Option<OutputInfo>,
    /// Time played of the current track.
    pub position: Duration,
    /// The renderer's name.
    pub renderer: String,
}

/// Something the player tells its front ends.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// The state changed (other than the position).
    State(State),
    /// The position of the current track.
    Position(Duration),
    /// A track could not be played and was skipped.
    TrackFailed {
        /// The file.
        path: PathBuf,
        /// Why.
        error: String,
    },
    /// The output cannot be reached. The queue has stopped on the current track.
    OutputLost {
        /// Why the output cannot be reached.
        error: String,
    },
    /// The end of the queue was reached.
    QueueEnded,
}

enum Msg {
    Command(Command),
    Quit,
}

type Subscribers = Arc<Mutex<Vec<Sender<Event>>>>;

/// The handle of a running player. Dropping it stops the player.
#[derive(Debug)]
pub struct Player {
    tx: Sender<Msg>,
    state: Arc<Mutex<State>>,
    subscribers: Subscribers,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Msg::Command(c) => write!(f, "Command({c:?})"),
            Msg::Quit => f.write_str("Quit"),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Player {
    /// Starts a player on its own thread, playing through `renderer`.
    pub fn spawn(renderer: Box<dyn Renderer>) -> Result<Player> {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(State { renderer: renderer.name(), ..State::default() }));
        let subscribers: Subscribers = Arc::default();
        let mut core = Core {
            renderer,
            state: lock(&state).clone(),
            shared: Arc::clone(&state),
            subscribers: Arc::clone(&subscribers),
            last_position: Instant::now(),
            queued_tracks: VecDeque::new(),
        };
        let thread =
            std::thread::Builder::new().name("dsdamp-player".to_owned()).spawn(move || core.run(&rx))?;
        Ok(Player { tx, state, subscribers, thread: Some(thread) })
    }

    /// Sends a command; it runs on the player's thread.
    pub fn send(&self, command: Command) -> Result<()> {
        self.tx.send(Msg::Command(command)).map_err(|_| Error::Closed)
    }

    /// The current state.
    pub fn state(&self) -> State {
        lock(&self.state).clone()
    }

    /// A stream of events from now on.
    pub fn subscribe(&self) -> Receiver<Event> {
        let (tx, rx) = mpsc::channel();
        lock(&self.subscribers).push(tx);
        rx
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The thread may already be gone; then there is nothing to stop.
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The player thread's own state.
struct Core {
    renderer: Box<dyn Renderer>,
    state: State,
    shared: Arc<Mutex<State>>,
    subscribers: Subscribers,
    last_position: Instant,
    /// Track metadata for tracks already handed to the renderer for gapless playback.
    queued_tracks: VecDeque<(usize, TrackInfo)>,
}

impl Core {
    fn run(&mut self, rx: &Receiver<Msg>) {
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Msg::Command(c)) => self.command(c),
                Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
        self.renderer.stop();
    }

    fn emit(&self, event: &Event) {
        lock(&self.subscribers).retain(|s| s.send(event.clone()).is_ok());
    }

    fn publish(&mut self) {
        *lock(&self.shared) = self.state.clone();
        self.emit(&Event::State(self.state.clone()));
    }

    fn command(&mut self, c: Command) {
        match c {
            Command::Open(paths) => {
                self.renderer.stop();
                self.state.queue = paths;
                self.play_from(0);
            }
            Command::Play => match self.state.status {
                Status::Paused => self.set_paused(false),
                Status::Stopped => self.play_from(self.state.index.unwrap_or(0)),
                Status::Playing => {}
            },
            Command::Pause => {
                if self.state.status == Status::Playing {
                    self.set_paused(true);
                }
            }
            Command::TogglePause => match self.state.status {
                Status::Playing => self.set_paused(true),
                Status::Paused => self.set_paused(false),
                Status::Stopped => self.play_from(self.state.index.unwrap_or(0)),
            },
            Command::Stop => self.stop(),
            Command::Next => self.step(1),
            Command::Previous => self.step(-1),
            Command::Seek(pos) => self.seek(pos),
        }
    }

    fn seek(&mut self, pos: Duration) {
        if self.state.status == Status::Stopped {
            return;
        }
        if let Ok(landed) = self.renderer.seek(pos) {
            self.state.position = landed;
            self.last_position = Instant::now();
            self.publish();
            self.emit(&Event::Position(landed));
        }
    }

    fn set_paused(&mut self, paused: bool) {
        match self.renderer.set_paused(paused) {
            Ok(()) => {
                self.state.status = if paused { Status::Paused } else { Status::Playing };
                self.publish();
            }
            Err(e) => self.fail(&e),
        }
    }

    fn stop(&mut self) {
        self.renderer.stop();
        self.queued_tracks.clear();
        self.state.status = Status::Stopped;
        self.state.track = None;
        self.state.output = None;
        self.state.position = Duration::ZERO;
        self.publish();
    }

    /// Moves `by` tracks; plays there unless stopped.
    fn step(&mut self, by: isize) {
        let Some(i) = self.state.index.and_then(|i| i.checked_add_signed(by)) else {
            return;
        };
        if i >= self.state.queue.len() {
            return;
        }
        if self.state.status == Status::Stopped {
            self.state.index = Some(i);
            self.publish();
        } else {
            self.play_from(i);
        }
    }

    /// Plays the first track from `index` on that opens; stops at the end of the queue.
    fn play_from(&mut self, mut index: usize) {
        self.queued_tracks.clear();
        while let Some(path) = self.state.queue.get(index).cloned() {
            match source::open(&path).and_then(|s| {
                let info = s.info().clone();
                let next = self.open_gapless_candidate(index + 1);
                let next_info = next.as_ref().map(|n| n.info().clone());
                self.renderer.start_gapless(s, next).map(|(out, queued)| (info, out, queued, next_info))
            }) {
                Ok((info, out, queued, next_info)) => {
                    self.state.index = Some(index);
                    self.state.status = Status::Playing;
                    self.state.track = Some(info);
                    self.state.output = Some(out);
                    self.state.position = Duration::ZERO;
                    if queued {
                        if let Some(ni) = next_info {
                            self.queued_tracks.push_back((index + 1, ni));
                        }
                    }
                    self.publish();
                    return;
                }
                Err(e) if e.is_output_level() => {
                    self.output_lost(Some(index), &e);
                    return;
                }
                Err(e) => self.emit(&Event::TrackFailed { path, error: e.to_string() }),
            }
            index += 1;
        }
        self.state.index = None;
        self.stop();
        self.emit(&Event::QueueEnded);
    }

    /// Tries to open `index` for gapless pre-queuing; leaves errors to be reported only when
    /// playback actually reaches `index`.
    fn open_gapless_candidate(&self, index: usize) -> Option<Box<dyn source::Source>> {
        let path = self.state.queue.get(index)?;
        source::open(path).ok()
    }

    /// Pre-queues the next track after the last currently queued (or playing) track if compatible.
    fn try_queue_next(&mut self) {
        let next_index =
            self.queued_tracks.back().map(|(i, _)| i + 1).or_else(|| self.state.index.map(|i| i + 1));
        let Some(next_index) = next_index else { return };
        let Some(next_src) = self.open_gapless_candidate(next_index) else { return };
        let next_info = next_src.info().clone();
        if self.renderer.queue_next(next_src).unwrap_or(false) {
            self.queued_tracks.push_back((next_index, next_info));
        }
    }

    fn fail(&mut self, e: &Error) {
        if e.is_output_level() {
            self.output_lost(self.state.index, e);
            return;
        }
        if let Some(path) = self.state.track.as_ref().map(|t| t.path.clone()) {
            self.emit(&Event::TrackFailed { path, error: e.to_string() });
        }
        self.play_from(self.state.index.map_or(0, |i| i + 1));
    }

    /// Stops on `index` and reports the output failure once. The queue is not advanced.
    fn output_lost(&mut self, index: Option<usize>, e: &Error) {
        if let Some(index) = index {
            self.state.index = Some(index);
        }
        self.stop();
        self.emit(&Event::OutputLost { error: e.to_string() });
    }

    fn tick(&mut self) {
        if self.state.status != Status::Playing {
            return;
        }
        match self.renderer.poll() {
            Ok(p) => {
                let mut state_changed = false;
                if p.advanced {
                    if let Some((next_idx, next_info)) = self.queued_tracks.pop_front() {
                        self.state.index = Some(next_idx);
                        self.state.track = Some(next_info);
                        state_changed = true;
                    }
                }
                if let Some(out) = p.output {
                    self.state.output = Some(out);
                    state_changed = true;
                }
                self.state.position = p.position;
                if state_changed {
                    self.publish();
                } else {
                    lock(&self.shared).position = p.position;
                }
                if p.advanced && !p.finished {
                    self.try_queue_next();
                }
                if p.finished {
                    self.play_from(self.state.index.map_or(0, |i| i + 1));
                } else if self.last_position.elapsed() >= POSITION_EVERY {
                    self.last_position = Instant::now();
                    self.emit(&Event::Position(p.position));
                }
            }
            Err(e) => self.fail(&e),
        }
    }
}
