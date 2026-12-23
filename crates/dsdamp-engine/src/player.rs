//! The player: a queue of files, the transport (play, pause, stop, next, previous) and the
//! state every front end shows. It runs on its own thread and plays through one
//! [`Renderer`].

use crate::error::{Error, Result};
use crate::expand::{Expanded, Scans, Target, expand};
use crate::queue::{Playlist, Transport};
use crate::readahead::{self, FeedReport, FeedStats};
use crate::renderer::{Delivery, OutputInfo, Renderer, device_channels};
use crate::sacd::SacdArea;
use crate::source::{self, Prerolled, Source, TrackInfo};
pub use dsdamp_sink::pcm::{EQ_BANDS, EQ_FREQUENCIES_HZ, EQ_MAX_DB, EQ_MIN_DB};
use dsdamp_sink::pcm::{EqSettings, Gain, PeakGuardReport, Visualiser};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

mod output;

pub use output::{OpenOutput, Opened};
use output::{Outputs, StartError};

/// How often the player checks the renderer while playing.
const TICK: Duration = Duration::from_millis(20);
/// How often a position event is sent while playing.
const POSITION_EVERY: Duration = Duration::from_millis(500);

/// How much of the next entry is decoded ahead when it can't follow gaplessly (another rate
/// or channel count), so the switch doesn't wait for opening and the first decode.
pub const PREFETCH: Duration = Duration::from_millis(500);

/// Lowest headroom, in decibels. See [`Command::SetHeadroom`].
pub const HEADROOM_MIN_DB: f32 = -12.0;

/// Lowest engine volume, in decibels. Silence is [`Command::SetMute`], not this floor.
pub const VOLUME_MIN_DB: f32 = -80.0;
/// Highest engine volume, in decibels. Unity, and the loudest the engine will play.
pub const VOLUME_MAX_DB: f32 = 0.0;

/// What happens after the current entry ends, or when the listener asks.
pub use crate::queue::Repeat;

/// A built-in equalizer curve. Applying one turns the equalizer on and sets the ten bands.
/// The preamp is left as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Preset {
    /// Every band at 0 dB.
    #[default]
    Flat,
    /// Lifted lows and highs, a little less in the low mids.
    Rock,
    /// A smaller lift in the lows and the presence band.
    Pop,
    /// A little warmth and a little air.
    Jazz,
    /// A gentle rise toward the top bands.
    Classical,
}

impl Preset {
    /// The ten band gains, in decibels, low frequency first.
    pub fn bands(self) -> [f32; EQ_BANDS] {
        match self {
            Preset::Flat => [0.0; EQ_BANDS],
            Preset::Rock => [4.0, 3.0, 1.0, -1.0, -1.0, 1.0, 3.0, 4.0, 4.0, 3.0],
            Preset::Pop => [3.0, 2.0, 0.0, 0.0, 1.0, 2.0, 3.0, 2.0, 1.0, 0.0],
            Preset::Jazz => [2.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 2.0, 1.0],
            Preset::Classical => [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 3.0],
        }
    }
}

/// Equalizer the front end draws. Off, or every gain at 0 dB, does not filter.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Equalizer {
    /// Whether the equalizer is on. The gains are kept while it is off.
    pub on: bool,
    /// Decibels, clamped to [`EQ_MIN_DB`]..=[`EQ_MAX_DB`]. `0` is unity.
    pub preamp_db: f32,
    /// Decibels per band, low frequency first. Same clamp as the preamp.
    pub bands_db: [f32; EQ_BANDS],
}

impl Default for Equalizer {
    fn default() -> Equalizer {
        Equalizer { on: false, preamp_db: 0.0, bands_db: [0.0; EQ_BANDS] }
    }
}

/// Display metadata for a queue entry supplied by its container (for example a SACD ISO TOC),
/// so front ends can show title, artist and duration before playback reaches the entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueMeta {
    /// Track title.
    pub title: String,
    /// Track artist or performer, when present.
    pub artist: Option<String>,
    /// Track duration.
    pub duration: Duration,
}

impl QueueMeta {
    /// Creates display metadata for one queue entry.
    pub fn new(title: impl Into<String>, artist: Option<String>, duration: Duration) -> QueueMeta {
        QueueMeta { title: title.into(), artist, duration }
    }
}

/// The settings that shape the sound, for [`Command::LoadSound`]. The fields are those of
/// [`State`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    /// Decibels.
    pub volume_db: f32,
    /// `-1` to `1`.
    pub balance: f32,
    /// Silence.
    pub muted: bool,
    /// The equalizer.
    pub equalizer: Equalizer,
    /// Bit-perfect mode.
    pub bit_perfect: bool,
    /// Decibels.
    pub headroom_db: f32,
    /// Fixed volume.
    pub fixed_volume: bool,
    /// The true-peak guard.
    pub peak_guard: bool,
}

/// A request to the player.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// Replace the queue with these files and play the first. An M3U, M3U8 or PLS file is
    /// replaced by the files it lists, and a folder by the playable files in it
    /// ([`crate::folder`]). A folder is read in the background: until it is read, the queue
    /// stays as it is and other commands act on it. A later `Open` replaces this one.
    Open(Vec<PathBuf>),
    /// Replace the queue, as it was saved earlier, and play nothing: whatever plays stops, and
    /// the entry at `index` becomes the current one. The next [`Command::Play`] starts it at
    /// `position`. The files are not opened or looked for: one that is missing stays in the
    /// queue and fails when it is played. A playlist file or SACD ISO is not expanded.
    LoadQueue {
        /// The entries, as [`State::queue`] listed them.
        paths: Vec<PathBuf>,
        /// Their display metadata, as in [`State::queue_meta`].
        meta: BTreeMap<PathBuf, QueueMeta>,
        /// The current entry. An index past the end is none.
        index: Option<usize>,
        /// Where in that entry to start. From its start when the entry is shorter.
        position: Duration,
    },
    /// Bring back the settings that shape the sound, as they were saved earlier. Every value is
    /// clamped like the command that sets it. Unlike those commands this is not the user moving
    /// a control, so an output that keeps its own volume is not turned up or down by it.
    LoadSound(Sound),
    /// Play: resume when paused, start the current track when stopped.
    Play,
    /// Pause when playing.
    Pause,
    /// Pause when playing, play otherwise.
    TogglePause,
    /// Stop and release the output. The queue and the current index stay.
    Stop,
    /// The next track in the queue.
    Next,
    /// The previous track in the queue.
    Previous,
    /// Seek within the current track to this position from its start.
    Seek(Duration),
    /// Play this queue entry from the start, including when playback is stopped.
    PlayIndex(usize),
    /// Append files. Does not start playback and does not interrupt the current entry. An M3U,
    /// M3U8 or PLS file is replaced by the files it lists, and a folder by the playable files
    /// in it, read in the background as for [`Command::Open`]. The order of requests is kept.
    Enqueue(Vec<PathBuf>),
    /// Remove these entries. Unknown indexes are ignored.
    Remove(Vec<usize>),
    /// Move one entry. `to` is the index after the entry is taken out.
    Move {
        /// Index to take out.
        from: usize,
        /// Index to insert at, after the removal.
        to: usize,
    },
    /// Engine volume in decibels, clamped to [`VOLUME_MIN_DB`]..=[`VOLUME_MAX_DB`].
    SetVolume(f32),
    /// Balance, `-1` (left) through `0` (centre) to `1` (right).
    SetBalance(f32),
    /// Silence. The decibel value is kept.
    SetMute(bool),
    /// Shuffle on or off.
    SetShuffle(bool),
    /// Flip shuffle.
    ToggleShuffle,
    /// Repeat mode.
    SetRepeat(Repeat),
    /// `Off` → `All` → `One` → `Off`.
    CycleRepeat,
    /// Equalizer on or off. The gains are kept.
    SetEqEnabled(bool),
    /// Equalizer preamp in decibels, clamped to [`EQ_MIN_DB`]..=[`EQ_MAX_DB`].
    SetPreamp(f32),
    /// One equalizer band, `0` the lowest. An unknown band is ignored.
    SetEqBand {
        /// Band index, `0..`[`EQ_BANDS`].
        band: u8,
        /// Decibels, clamped to [`EQ_MIN_DB`]..=[`EQ_MAX_DB`].
        db: f32,
    },
    /// Apply a built-in curve and turn the equalizer on. The preamp is unchanged.
    SetEqPreset(Preset),
    /// Bit-perfect mode. On: volume, balance, mute and the equalizer are bypassed (their
    /// settings are kept), and a track the output cannot take at its own rate fails instead
    /// of being resampled. The rate rule applies from the next track opened.
    SetBitPerfect(bool),
    /// Headroom in decibels, clamped to [`HEADROOM_MIN_DB`]..=`0`: a ceiling applied on DSP
    /// paths only (resampled, converted from DSD, or equalized), so inter-sample peaks and
    /// equalizer boosts have room. A plain PCM path stays untouched. Not a number is ignored.
    SetHeadroom(f32),
    /// Fixed volume, for an external preamp: engine volume and balance stay at unity while
    /// their settings are kept. Mute, headroom and the equalizer still apply.
    SetFixedVolume(bool),
    /// The true-peak guard: on DSP paths (as for headroom) a look-ahead limiter keeps the peaks
    /// between samples below full scale, so equalizer boosts and resampled loud masters don't
    /// clip. It delays the sound by about 2 ms. A plain PCM path stays untouched.
    SetPeakGuard(bool),
    /// Which area to read when opening or enqueuing a SACD ISO. Stereo is the default.
    SetSacdArea(SacdArea),
    /// Move playback to the output with this identifier, keeping the queue, the position and
    /// every setting. The current output plays on while the new one is opened. The last
    /// request wins; asking for the current output cancels one in progress. A failure is
    /// reported with [`Event::OutputSwitchFailed`] and the old output stays in use.
    SwitchOutput(String),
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
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct State {
    /// The transport state.
    pub status: Status,
    /// The queue, in file order. Shuffle does not reorder this list.
    pub queue: Vec<PathBuf>,
    /// Container metadata (title, artist, duration) for queue entries that provide it, keyed
    /// by queue path (for example tracks expanded from a SACD ISO).
    pub queue_meta: BTreeMap<PathBuf, QueueMeta>,
    /// Which area is selected when opening or enqueuing a SACD ISO.
    pub sacd_area: SacdArea,
    /// The current position in the queue.
    pub index: Option<usize>,
    /// The track playing or paused.
    pub track: Option<TrackInfo>,
    /// Where it plays and in what format.
    pub output: Option<OutputInfo>,
    /// Time played of the current track. While stopped, where [`Command::Play`] will start it:
    /// zero, except after [`Command::LoadQueue`].
    pub position: Duration,
    /// The renderer's name.
    pub renderer: String,
    /// Engine volume in decibels. `0` is unity.
    pub volume_db: f32,
    /// Balance, `-1` (left) through `0` to `1` (right).
    pub balance: f32,
    /// Silence. [`Self::volume_db`] is kept.
    pub muted: bool,
    /// Whether the engine is applying volume on the current output. False for native DSD,
    /// in bit-perfect mode, and for a renderer that owns volume itself. True when nothing is playing on a local
    /// renderer, so a front end can draw the control as active.
    pub gain_applied: bool,
    /// Shuffle is on.
    pub shuffle: bool,
    /// What happens at the end of an entry.
    pub repeat: Repeat,
    /// Equalizer settings. Applied on PCM only, under the same rule as [`Self::gain_applied`].
    pub equalizer: Equalizer,
    /// Read-ahead of the current track. Idle limits when nothing is open.
    pub feed: FeedReport,
    /// Bit-perfect mode is on. See [`Command::SetBitPerfect`].
    pub bit_perfect: bool,
    /// Headroom on DSP paths, in decibels. See [`Command::SetHeadroom`].
    pub headroom_db: f32,
    /// Fixed volume is on. See [`Command::SetFixedVolume`].
    pub fixed_volume: bool,
    /// The true-peak guard is on. See [`Command::SetPeakGuard`].
    pub peak_guard: bool,
    /// The output keeps its own volume (a network speaker): the engine's volume and equalizer
    /// do not shape what it plays.
    pub own_volume: bool,
    /// The identifier of the output in use. Empty when the player was started without one.
    pub output_id: String,
    /// The output being opened by [`Command::SwitchOutput`], until it is in use or has failed.
    pub switching_to: Option<String>,
}

impl Default for State {
    fn default() -> State {
        State {
            status: Status::Stopped,
            queue: Vec::new(),
            queue_meta: BTreeMap::new(),
            sacd_area: SacdArea::Stereo,
            index: None,
            track: None,
            output: None,
            position: Duration::ZERO,
            renderer: String::new(),
            volume_db: 0.0,
            balance: 0.0,
            muted: false,
            gain_applied: true,
            shuffle: false,
            repeat: Repeat::Off,
            equalizer: Equalizer::default(),
            feed: FeedReport::idle(),
            bit_perfect: false,
            headroom_db: 0.0,
            fixed_volume: false,
            peak_guard: false,
            own_volume: false,
            output_id: String::new(),
            switching_to: None,
        }
    }
}

/// Something the player tells its front ends.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[expect(
    clippy::large_enum_variant,
    reason = "front ends match State by value; boxing it would change every binding"
)]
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
    /// [`Command::SwitchOutput`] failed. The output named in [`State::output_id`] is in use.
    OutputSwitchFailed {
        /// The identifier of the output that failed.
        output: String,
        /// Why.
        error: String,
    },
}

enum Msg {
    Command(Command),
    /// An output opened on its own thread, for the switch with this number.
    Opened(u64, Result<Opened>),
    Quit,
}

/// Whether a [`Transport::Goto`] starts playback.
#[derive(Clone, Copy, Debug)]
enum PlayPolicy {
    /// Start playback even when stopped.
    Always,
    /// Start only when something is already playing or paused. Stopped only moves the index.
    IfRunning,
}

type Subscribers = Arc<Mutex<Vec<Sender<Event>>>>;

/// The handle of a running player. Dropping it stops the player.
#[derive(Debug)]
pub struct Player {
    tx: Sender<Msg>,
    state: Arc<Mutex<State>>,
    subscribers: Subscribers,
    /// PCM stream the callback is filling. The audio thread never locks this.
    live: Arc<Mutex<Option<Arc<dsdamp_sink::pcm::Shared>>>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Msg::Command(c) => write!(f, "Command({c:?})"),
            Msg::Opened(n, r) => write!(f, "Opened({n}, {})", if r.is_ok() { "ok" } else { "failed" }),
            Msg::Quit => f.write_str("Quit"),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Player {
    /// Starts a player on its own thread, playing through `renderer`. It can't change outputs.
    pub fn spawn(renderer: Box<dyn Renderer>) -> Result<Player> {
        Player::spawn_switchable(Opened { id: String::new(), renderer }, output::fixed())
    }

    /// Starts a player on its own thread, playing through `first`. [`Command::SwitchOutput`]
    /// calls `open` on a thread of its own.
    pub fn spawn_switchable(first: Opened, open: OpenOutput) -> Result<Player> {
        let Opened { id, renderer } = first;
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(State {
            renderer: renderer.name(),
            own_volume: !renderer.engine_gain(),
            output_id: id,
            ..State::default()
        }));
        let subscribers: Subscribers = Arc::default();
        let live = Arc::new(Mutex::new(None));
        let mut core = Core {
            renderer,
            state: lock(&state).clone(),
            shared: Arc::clone(&state),
            subscribers: Arc::clone(&subscribers),
            live: Arc::clone(&live),
            last_position: Instant::now(),
            queued_tracks: VecDeque::new(),
            feed: None,
            prefetched: None,
            playlist: Playlist::new(),
            scans: Scans::default(),
            track_meta: BTreeMap::new(),
            sacd_area: SacdArea::Stereo,
            volume_db: 0.0,
            balance: 0.0,
            muted: false,
            equalizer: Equalizer::default(),
            bit_perfect: false,
            headroom_db: 0.0,
            fixed_volume: false,
            peak_guard: false,
            outputs: Outputs::new(open, tx.clone()),
            resume: None,
        };
        let thread =
            std::thread::Builder::new().name("dsdamp-player".to_owned()).spawn(move || core.run(&rx))?;
        Ok(Player { tx, state, subscribers, live, thread: Some(thread) })
    }

    /// The latest visualiser window. Empty when nothing is playing on a PCM stream.
    /// Levels are computed on this thread.
    /// Samples the engine clipped to full scale on the current stream (volume, headroom or
    /// equalizer path), or `0` when nothing local plays. A front end shows this as an overload
    /// counter.
    pub fn clipped_samples(&self) -> u64 {
        lock(&self.live).as_ref().map_or(0, |s| s.clipped_samples())
    }

    /// What the true-peak guard has done on the current stream. The default, inactive, when
    /// nothing local plays.
    pub fn peak_guard(&self) -> PeakGuardReport {
        lock(&self.live).as_ref().map(|s| s.guard_report()).unwrap_or_default()
    }

    pub fn visualiser(&self) -> Visualiser {
        let Some(shared) = lock(&self.live).clone() else {
            return Visualiser::default();
        };
        shared.copy_visualiser()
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

/// A track already handed to the renderer for gapless playback.
struct Queued {
    index: usize,
    info: TrackInfo,
    feed: Option<Arc<FeedStats>>,
}

/// The player thread's own state.
struct Core {
    renderer: Box<dyn Renderer>,
    state: State,
    shared: Arc<Mutex<State>>,
    subscribers: Subscribers,
    live: Arc<Mutex<Option<Arc<dsdamp_sink::pcm::Shared>>>>,
    last_position: Instant,
    /// Track metadata for tracks already handed to the renderer for gapless playback.
    queued_tracks: VecDeque<Queued>,
    /// Read-ahead counters for the audible track.
    feed: Option<Arc<FeedStats>>,
    /// The next entry, opened and decoded ahead, when it can't be queued gaplessly.
    prefetched: Option<(usize, PathBuf, Box<dyn Source>)>,
    playlist: Playlist,
    /// Folders being read for `Open` and `Enqueue`.
    scans: Scans,
    /// Display metadata for queue entries that supply it (SACD ISO tracks).
    track_meta: BTreeMap<PathBuf, QueueMeta>,
    sacd_area: SacdArea,
    volume_db: f32,
    balance: f32,
    muted: bool,
    equalizer: Equalizer,
    bit_perfect: bool,
    headroom_db: f32,
    fixed_volume: bool,
    peak_guard: bool,
    /// Switching between outputs.
    outputs: Outputs,
    /// Where the stopped current entry starts when it is played, after a queue was loaded.
    resume: Option<Duration>,
}

impl Core {
    fn run(&mut self, rx: &Receiver<Msg>) {
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Msg::Command(c)) => self.command(c),
                Ok(Msg::Opened(number, result)) => self.opened(number, result),
                Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            while let Some((target, expanded)) = self.scans.poll() {
                self.add(target, expanded);
            }
            self.tick();
        }
        self.renderer.stop();
        *lock(&self.live) = None;
    }

    fn emit(&self, event: &Event) {
        lock(&self.subscribers).retain(|s| s.send(event.clone()).is_ok());
    }

    fn sync_controls(&mut self) {
        self.state.queue.clear();
        self.state.queue.extend_from_slice(self.playlist.entries());
        self.state.queue_meta = self.track_meta.clone();
        self.state.sacd_area = self.sacd_area;
        self.state.index = self.playlist.current();
        self.state.shuffle = self.playlist.shuffling();
        self.state.repeat = self.playlist.repeating();
        self.state.equalizer = self.equalizer;
        self.state.volume_db = self.volume_db;
        self.state.balance = self.balance;
        self.state.muted = self.muted;
        self.state.feed = self.feed.as_ref().map(|stats| stats.report()).unwrap_or_else(FeedReport::idle);
        self.state.bit_perfect = self.bit_perfect;
        self.state.headroom_db = self.headroom_db;
        self.state.fixed_volume = self.fixed_volume;
        self.state.peak_guard = self.peak_guard;
        self.state.gain_applied = self.gain_enabled();
    }

    fn publish(&mut self) {
        self.sync_controls();
        *lock(&self.shared) = self.state.clone();
        self.emit(&Event::State(self.state.clone()));
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Stop => self.scans.hold(true),
            Command::Play | Command::TogglePause | Command::PlayIndex(_) => self.scans.hold(false),
            _ => {}
        }
        match command {
            Command::Open(paths) => {
                self.scans.clear();
                self.request(Target::Open, paths);
            }
            Command::LoadQueue { paths, meta, index, position } => {
                // Like `Open`, it replaces what an earlier request would have brought.
                self.scans.clear();
                self.load_queue(paths, meta, index, position);
            }
            Command::Play => self.play(),
            Command::Pause => {
                if self.state.status == Status::Playing {
                    self.set_paused(true);
                }
            }
            Command::TogglePause => match self.state.status {
                Status::Playing => self.set_paused(true),
                Status::Paused => self.set_paused(false),
                Status::Stopped => self.play(),
            },
            Command::Stop => self.stop(),
            Command::Next => {
                let effect = self.playlist.next();
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::Previous => {
                let effect = self.playlist.previous();
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::Seek(pos) => self.seek(pos),
            Command::PlayIndex(index) => {
                let effect = self.playlist.play_index(index);
                self.apply(effect, PlayPolicy::Always);
            }
            Command::Enqueue(paths) => self.request(Target::Enqueue, paths),
            Command::Remove(indexes) => self.remove(&indexes),
            Command::Move { from, to } => {
                let effect = self.playlist.relocate(from, to);
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::LoadSound(sound) => self.load_sound(sound),
            Command::SetVolume(db) => self.set_volume(db),
            Command::SetBalance(balance) => self.set_balance(balance),
            Command::SetMute(muted) => self.set_muted(muted),
            Command::SetShuffle(on) => {
                let effect = self.playlist.set_shuffle(on);
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::ToggleShuffle => {
                let on = !self.playlist.shuffling();
                let effect = self.playlist.set_shuffle(on);
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::SetRepeat(mode) => {
                let effect = self.playlist.set_repeat(mode);
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::CycleRepeat => {
                let effect = self.playlist.cycle_repeat();
                self.apply(effect, PlayPolicy::IfRunning);
            }
            Command::SetEqEnabled(on) => self.set_eq_enabled(on),
            Command::SetPreamp(db) => self.set_preamp(db),
            Command::SetEqBand { band, db } => self.set_eq_band(band, db),
            Command::SetEqPreset(preset) => self.set_eq_preset(preset),
            Command::SetBitPerfect(on) => self.set_bit_perfect(on),
            Command::SetHeadroom(db) => self.set_headroom(db),
            Command::SetFixedVolume(on) => self.set_fixed_volume(on),
            Command::SetPeakGuard(on) => self.set_peak_guard(on),
            Command::SetSacdArea(area) => {
                self.sacd_area = area;
                self.publish();
            }
            Command::SwitchOutput(id) => self.switch_output(id),
        }
    }

    /// Expands `paths` and adds them to the queue: at once, or in the background when a folder
    /// has to be read. Files, playlists and ISOs stay on this thread, so commands that follow
    /// see them in the queue.
    fn request(&mut self, target: Target, paths: Vec<PathBuf>) {
        if self.scans.wanted(&paths) {
            self.scans.push(target, paths, self.sacd_area);
        } else {
            self.add(target, expand(paths, self.sacd_area, &AtomicBool::new(false)));
        }
    }

    /// Puts expanded paths in the queue. What could not be read is reported with
    /// [`Event::TrackFailed`].
    fn add(&mut self, target: Target, Expanded { paths, meta, failed }: Expanded) {
        for (path, error) in failed {
            self.emit(&Event::TrackFailed { path, error });
        }
        if target == Target::Enqueue {
            self.track_meta.extend(meta);
            let effect = self.playlist.enqueue(paths);
            self.apply(effect, PlayPolicy::IfRunning);
            return;
        }
        self.track_meta = meta;
        self.renderer.stop();
        *lock(&self.live) = None;
        self.queued_tracks.clear();
        self.feed = None;
        let effect = self.playlist.open(paths);
        // Stopped while the folder was read: the files are there, playing waits for Play.
        let policy = if self.scans.held() { PlayPolicy::IfRunning } else { PlayPolicy::Always };
        self.apply(effect, policy);
    }

    fn load_queue(
        &mut self,
        paths: Vec<PathBuf>,
        meta: BTreeMap<PathBuf, QueueMeta>,
        index: Option<usize>,
        position: Duration,
    ) {
        self.track_meta = meta;
        self.playlist.load(paths, index);
        self.halt();
        if self.playlist.current().is_some() && !position.is_zero() {
            self.resume = Some(position);
            self.state.position = position;
        }
        self.publish();
    }

    fn play(&mut self) {
        match self.state.status {
            Status::Paused => self.set_paused(false),
            Status::Playing => {}
            Status::Stopped => {
                if self.playlist.entries().is_empty() {
                    if self.scans.opening() {
                        // It plays when the folder is read.
                        return;
                    }
                    self.end_queue();
                    return;
                }
                let index = self.playlist.current().unwrap_or(0);
                self.playlist.confirm(index);
                let resume = self.resume;
                self.play_from(index);
                // An output that could not be reached keeps the place for the next try.
                if let (Some(at), Status::Stopped, Some(_)) =
                    (resume, self.state.status, self.playlist.current())
                {
                    self.resume = resume;
                    self.state.position = at;
                    self.publish();
                }
            }
        }
    }

    fn remove(&mut self, indexes: &[usize]) {
        let effect = self.playlist.remove(indexes);
        let entries = self.playlist.entries();
        self.track_meta.retain(|p, _| entries.contains(p));
        let policy =
            if matches!(effect, Transport::Goto(_)) { PlayPolicy::Always } else { PlayPolicy::IfRunning };
        self.apply(effect, policy);
    }

    fn apply(&mut self, effect: Transport, policy: PlayPolicy) {
        match effect {
            Transport::None => {}
            Transport::Keep { successor_changed } => {
                if successor_changed {
                    self.refresh_gapless();
                }
                self.publish();
            }
            Transport::Goto(index) => {
                // The place to resume belonged to the entry that was current.
                self.resume = None;
                if self.state.status != Status::Stopped || matches!(policy, PlayPolicy::Always) {
                    self.play_from(index);
                } else {
                    self.state.position = Duration::ZERO;
                    self.publish();
                }
            }
            Transport::Stop => self.end_queue(),
        }
    }

    fn seek(&mut self, pos: Duration) {
        if self.state.status == Status::Stopped {
            return;
        }
        if self.seek_parked(pos) {
            return;
        }
        let origin = self.outputs.origin;
        if let Ok(landed) = self.renderer.seek(pos.saturating_sub(origin)) {
            let landed = landed + origin;
            self.state.position = landed;
            self.last_position = Instant::now();
            self.publish();
            self.emit(&Event::Position(landed));
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if !paused && self.resume_parked() {
            return;
        }
        match self.renderer.set_paused(paused) {
            Ok(()) => {
                self.state.status = if paused { Status::Paused } else { Status::Playing };
                self.publish();
            }
            Err(e) => self.fail(&e),
        }
    }

    fn stop(&mut self) {
        self.halt();
        self.publish();
    }

    /// Stops without telling anyone yet.
    fn halt(&mut self) {
        self.renderer.stop();
        *lock(&self.live) = None;
        self.queued_tracks.clear();
        self.feed = None;
        self.prefetched = None;
        self.outputs.parked = false;
        self.resume = None;
        self.state.status = Status::Stopped;
        self.state.track = None;
        self.state.output = None;
        self.state.position = Duration::ZERO;
    }

    fn end_queue(&mut self) {
        self.playlist.clear_current();
        self.stop();
        self.emit(&Event::QueueEnded);
    }

    fn load_sound(&mut self, sound: Sound) {
        // Not a number is the default, 0.
        let within = |v: f32, min: f32, max: f32| if v.is_finite() { v.clamp(min, max) } else { 0.0 };
        self.volume_db = within(sound.volume_db, VOLUME_MIN_DB, VOLUME_MAX_DB);
        self.balance = within(sound.balance, -1.0, 1.0);
        self.muted = sound.muted;
        self.equalizer = Equalizer {
            on: sound.equalizer.on,
            preamp_db: within(sound.equalizer.preamp_db, EQ_MIN_DB, EQ_MAX_DB),
            bands_db: sound.equalizer.bands_db.map(|db| within(db, EQ_MIN_DB, EQ_MAX_DB)),
        };
        self.bit_perfect = sound.bit_perfect;
        self.headroom_db = within(sound.headroom_db, HEADROOM_MIN_DB, 0.0);
        self.fixed_volume = sound.fixed_volume;
        self.peak_guard = sound.peak_guard;
        self.renderer.set_bit_perfect(self.bit_perfect);
        // Snapped, as at the start of a track: a speaker with its own volume keeps it.
        self.push_gain(true);
        self.push_eq(true);
        self.publish();
    }

    fn set_volume(&mut self, db: f32) {
        if !db.is_finite() {
            return;
        }
        self.volume_db = db.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB);
        self.push_gain(false);
        self.publish();
    }

    fn set_balance(&mut self, balance: f32) {
        if !balance.is_finite() {
            return;
        }
        self.balance = balance.clamp(-1.0, 1.0);
        self.push_gain(false);
        self.publish();
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.push_gain(false);
        self.publish();
    }

    fn set_eq_enabled(&mut self, on: bool) {
        self.equalizer.on = on;
        self.push_eq(false);
        self.push_gain(false);
        self.publish();
    }

    fn set_preamp(&mut self, db: f32) {
        if !db.is_finite() {
            return;
        }
        self.equalizer.preamp_db = db.clamp(EQ_MIN_DB, EQ_MAX_DB);
        self.push_eq(false);
        self.push_gain(false);
        self.publish();
    }

    fn set_eq_band(&mut self, band: u8, db: f32) {
        if !db.is_finite() {
            return;
        }
        let Some(slot) = self.equalizer.bands_db.get_mut(usize::from(band)) else {
            return;
        };
        *slot = db.clamp(EQ_MIN_DB, EQ_MAX_DB);
        self.push_eq(false);
        self.push_gain(false);
        self.publish();
    }

    fn set_eq_preset(&mut self, preset: Preset) {
        self.equalizer.on = true;
        self.equalizer.bands_db = preset.bands();
        self.push_eq(false);
        self.push_gain(false);
        self.publish();
    }

    fn set_bit_perfect(&mut self, on: bool) {
        self.bit_perfect = on;
        self.renderer.set_bit_perfect(on);
        self.push_gain(false);
        self.push_eq(false);
        self.publish();
    }

    fn set_headroom(&mut self, db: f32) {
        if !db.is_finite() {
            return;
        }
        self.headroom_db = db.clamp(HEADROOM_MIN_DB, 0.0);
        self.push_gain(false);
        self.publish();
    }

    fn set_fixed_volume(&mut self, on: bool) {
        self.fixed_volume = on;
        self.push_gain(false);
        self.publish();
    }

    fn set_peak_guard(&mut self, on: bool) {
        self.peak_guard = on;
        self.push_gain(false);
        self.publish();
    }

    /// Whether the current output is a DSP path: resampled, converted from DSD, or equalized.
    fn dsp_path(&self) -> bool {
        let resampled = self.state.output.as_ref().is_some_and(|o| o.resampled_from.is_some());
        let converted = self.state.track.as_ref().is_some_and(|t| t.converted);
        let eq = self.equalizer.on
            && (self.equalizer.preamp_db != 0.0 || self.equalizer.bands_db.iter().any(|b| *b != 0.0));
        resampled || converted || eq
    }

    fn push_gain(&mut self, snap: bool) {
        let enabled = self.gain_enabled();
        let (volume_db, balance) =
            if self.fixed_volume { (0.0, 0.0) } else { (self.volume_db, self.balance) };
        let dsp = self.dsp_path();
        let headroom = if dsp { self.headroom_db } else { 0.0 };
        self.renderer.set_gain(
            Gain {
                volume_db: (volume_db + headroom).max(VOLUME_MIN_DB + HEADROOM_MIN_DB),
                balance,
                muted: self.muted,
                enabled,
                guard: dsp && self.peak_guard,
            },
            snap,
        );
    }

    fn push_eq(&mut self, snap: bool) {
        let enabled = self.gain_enabled();
        let eq = if enabled && self.equalizer.on {
            EqSettings { preamp_db: self.equalizer.preamp_db, bands_db: self.equalizer.bands_db }
        } else {
            EqSettings::default()
        };
        self.renderer.set_eq(eq, snap);
    }

    fn gain_enabled(&self) -> bool {
        let dsd = self.state.output.as_ref().is_some_and(|out| out.delivery == Delivery::Dsd);
        self.renderer.engine_gain() && !dsd && !self.bit_perfect
    }

    fn attach_meter(&mut self) {
        let show = self.gain_enabled() && self.state.status != Status::Stopped;
        if show {
            if let Some(shared) = self.renderer.pcm_shared() {
                shared.set_meter(true);
                *lock(&self.live) = Some(shared);
                return;
            }
        }
        if let Some(shared) = self.renderer.pcm_shared() {
            shared.set_meter(false);
        }
        *lock(&self.live) = None;
    }

    /// Plays the first track from `index` on that opens; stops at the end of the queue.
    fn play_from(&mut self, index: usize) {
        self.play_at(index, None);
    }

    /// [`Self::play_from`], with the first track carried on from `resume`, the position it had
    /// reached on another output.
    fn play_at(&mut self, mut index: usize, mut resume: Option<Duration>) {
        self.queued_tracks.clear();
        // The place in a loaded queue counts for this entry only: when it fails, the next one
        // starts at its beginning. Unlike `resume`, it says nothing about the file being good.
        let mut saved = self.resume.take();
        while let Some(path) = self.playlist.entry(index).cloned() {
            self.playlist.confirm(index);
            let next_index = self.playlist.successor();
            let ready = self.take_prefetched(index, &path);
            let position = resume.or(saved).unwrap_or_default();
            match self.start_at(&path, ready, next_index, position) {
                Ok(()) => return,
                Err(StartError::Output(e)) if self.revert_output(&e, resume.is_some()) => continue,
                Err(StartError::Source(e) | StartError::Output(e)) if e.is_output_level() => {
                    self.output_lost(Some(index), &e);
                    return;
                }
                Err(StartError::Source(e) | StartError::Output(e)) => {
                    self.emit(&Event::TrackFailed { path, error: e.to_string() });
                }
            }
            resume = None;
            saved = None;
            match self.playlist.skip_broken(index) {
                Some(next) => index = next,
                None => break,
            }
        }
        self.end_queue();
    }

    fn start_at(
        &mut self,
        path: &std::path::Path,
        ready: Option<Box<dyn Source>>,
        next_index: Option<usize>,
        position: Duration,
    ) -> std::result::Result<(), StartError> {
        let source = match ready {
            Some(s) => s,
            None => readahead::open_buffered(path).map_err(StartError::Source)?,
        };
        let feed = source.feed();
        let info = source.info().clone();
        let mut next = next_index.and_then(|i| self.open_index(i));
        let next_feed = next.as_ref().and_then(|n| n.feed());
        let next_info = next.as_ref().map(|n| n.info().clone());
        // Another format can't follow gaplessly: decode it ahead instead, after this starts.
        let deferred = match (&next_info, next_index) {
            (Some(n), Some(ni)) if !same_format(&info, n) => next.take().map(|src| (ni, src)),
            _ => None,
        };
        // A saved position can be past the end when the file has changed since.
        let position = if position < info.duration() { position } else { Duration::ZERO };
        let started = self.renderer.start_from(source, next, position).map_err(StartError::Output)?;
        let queued = started.queued;
        self.outputs.started(started.origin);
        self.state.status = Status::Playing;
        self.state.track = Some(info);
        self.state.output = Some(started.output);
        self.state.position = started.position;
        self.feed = feed;
        self.queued_tracks.clear();
        if queued {
            if let (Some(ni), Some(ninfo)) = (next_index, next_info) {
                self.queued_tracks.push_back(Queued { index: ni, info: ninfo, feed: next_feed });
            }
        }
        self.prefetched = None;
        if let Some((ni, src)) = deferred {
            self.prefetch(ni, src);
        }
        self.push_gain(true);
        self.push_eq(true);
        self.attach_meter();
        self.publish();
        Ok(())
    }

    /// Tries to open `index` for gapless pre-queuing. Errors are reported only when playback
    /// reaches that entry.
    fn open_index(&self, index: usize) -> Option<Box<dyn source::Source>> {
        let path = self.playlist.entry(index)?;
        readahead::open_buffered(path).ok()
    }

    /// Decodes the first [`PREFETCH`] of entry `index` ahead. A source that fails to read is
    /// dropped; the error is reported when playback reaches it.
    fn prefetch(&mut self, index: usize, src: Box<dyn Source>) {
        let Some(path) = self.playlist.entry(index).cloned() else { return };
        let frames = (PREFETCH.as_secs_f64() * f64::from(src.info().rate)).round() as usize;
        self.prefetched =
            Prerolled::new(src, frames).ok().map(|p| (index, path, Box::new(p) as Box<dyn Source>));
    }

    /// The prefetched source for entry `index` at `path`, if that is what was prefetched.
    fn take_prefetched(&mut self, index: usize, path: &std::path::Path) -> Option<Box<dyn Source>> {
        match self.prefetched.take() {
            Some((i, p, src)) if i == index && p == path => Some(src),
            _ => None,
        }
    }

    fn refresh_gapless(&mut self) {
        if self.state.status == Status::Stopped {
            return;
        }
        self.renderer.drop_pending();
        self.queued_tracks.clear();
        self.prefetched = None;
        self.try_queue_next();
    }

    /// Pre-queues the next track after the last currently queued (or playing) track if compatible.
    fn try_queue_next(&mut self) {
        let next_index = self
            .queued_tracks
            .back()
            .map(|queued| queued.index)
            .and_then(|index| self.playlist.after(index))
            .or_else(|| self.playlist.successor());
        let Some(next_index) = next_index else { return };
        if self.prefetched.as_ref().is_some_and(|(i, _, _)| *i == next_index) {
            return;
        }
        let Some(next_src) = self.open_index(next_index) else { return };
        let next_info = next_src.info().clone();
        let next_feed = next_src.feed();
        let tail = self.queued_tracks.back().map(|q| &q.info).or(self.state.track.as_ref());
        if tail.is_some_and(|t| !same_format(t, &next_info)) {
            self.prefetch(next_index, next_src);
            return;
        }
        if self.renderer.queue_next(next_src).unwrap_or(false) {
            self.queued_tracks.push_back(Queued { index: next_index, info: next_info, feed: next_feed });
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
        let failed = self.playlist.current().unwrap_or(0);
        match self.playlist.skip_broken(failed) {
            Some(next) => self.play_from(next),
            None => self.end_queue(),
        }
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
            Ok(progress) => self.on_progress(progress),
            Err(e) => self.fail(&e),
        }
    }

    fn on_progress(&mut self, progress: crate::renderer::Progress) {
        let mut state_changed = false;
        if progress.advanced {
            self.outputs.origin = Duration::ZERO;
            if let Some(queued) = self.queued_tracks.pop_front() {
                self.playlist.observe(queued.index);
                self.state.track = Some(queued.info);
                self.feed = queued.feed;
                state_changed = true;
            }
        }
        if let Some(out) = progress.output {
            self.state.output = Some(out);
            state_changed = true;
            self.attach_meter();
        }
        if state_changed {
            // A gapless or rebuilt stream can enter or leave a DSP path.
            self.push_gain(false);
        }
        let position = progress.position + self.outputs.origin;
        self.state.position = position;
        self.state.feed = self.feed.as_ref().map(|stats| stats.report()).unwrap_or_else(FeedReport::idle);
        if state_changed {
            self.publish();
        } else {
            let mut shared = lock(&self.shared);
            shared.position = position;
            shared.feed = self.state.feed;
        }
        if progress.advanced && !progress.finished {
            self.try_queue_next();
        }
        if progress.finished {
            self.finish_entry();
        } else if self.last_position.elapsed() >= POSITION_EVERY {
            self.last_position = Instant::now();
            self.emit(&Event::Position(position));
        }
    }

    fn finish_entry(&mut self) {
        match self.playlist.natural_end() {
            Transport::Goto(index) => self.play_from(index),
            Transport::Stop => self.end_queue(),
            Transport::None | Transport::Keep { .. } => {}
        }
    }
}

/// Whether `b` can follow `a` on the same local stream: the same rate and device channels.
fn same_format(a: &TrackInfo, b: &TrackInfo) -> bool {
    a.rate == b.rate && device_channels(a.channels) == device_channels(b.channels)
}
