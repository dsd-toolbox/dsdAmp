//! What the desktop is told, and what its requests mean, for every platform.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dsdamp_control::{
    Command, Container, Event, Repeat, State, Status, TrackInfo, VOLUME_MAX_DB, VOLUME_MIN_DB, find,
};

use crate::Action;

/// A position further than this from where playback should be is a jump. Network speakers
/// report theirs in whole seconds.
const JUMP: Duration = Duration::from_millis(1100);

/// The longest text handed to the desktop, in characters.
const MAX_TEXT: usize = 1024;

/// The current track, as the desktop shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Another number for each track that becomes current.
    pub id: u64,
    /// The title, or the file name.
    pub title: String,
    /// The artist, when known.
    pub artist: Option<String>,
    /// The playing time, when known.
    pub length: Option<Duration>,
    /// The file as a `file://` address. A track inside a disc image has none.
    pub url: Option<String>,
}

/// Everything the desktop is told, except the position.
#[derive(Clone, Debug, PartialEq)]
pub struct Now {
    pub status: Status,
    pub track: Option<Track>,
    /// `0..=1`, as a linear gain.
    pub volume: f64,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub can_next: bool,
    pub can_previous: bool,
    /// Something is there to play, and so to pause.
    pub can_play: bool,
    pub can_seek: bool,
}

/// What an event changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub before: Now,
    pub after: Now,
    /// Where playback jumped to, when the desktop could not have expected that position.
    pub jumped: Option<Duration>,
}

/// A request from the desktop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    Play,
    Pause,
    #[cfg_attr(all(windows, not(test)), expect(dead_code, reason = "the Windows button is Play or Pause"))]
    PlayPause,
    Stop,
    Next,
    Previous,
    /// Seek by this many microseconds.
    #[cfg_attr(all(windows, not(test)), expect(dead_code, reason = "Windows asks for positions only"))]
    SeekBy(i64),
    /// Seek track `id` to this many microseconds.
    SetPosition {
        id: u64,
        micros: i64,
    },
    #[cfg_attr(all(windows, not(test)), expect(dead_code, reason = "Windows has its own volume mixer"))]
    Volume(f64),
    #[cfg_attr(all(windows, not(test)), expect(dead_code, reason = "not offered on Windows"))]
    Shuffle(bool),
    #[cfg_attr(all(windows, not(test)), expect(dead_code, reason = "not offered on Windows"))]
    Repeat(Repeat),
}

/// The core's state as the desktop sees it.
#[derive(Debug)]
pub struct Model {
    state: State,
    /// The position and when it was true.
    position: (Duration, Instant),
    /// The file and number of the current track.
    current: Option<(PathBuf, u64)>,
    last_id: u64,
}

impl Model {
    pub fn new(state: State, now: Instant) -> Model {
        let position = (state.position, now);
        let mut model = Model { state, position, current: None, last_id: 0 };
        model.number_track();
        model
    }

    /// The current file: the open track, else the queue entry `Play` would start.
    fn file(&self) -> Option<&Path> {
        let queued = || self.state.index.and_then(|i| self.state.queue.get(i));
        self.state.track.as_ref().map(|t| &t.path).or_else(queued).map(PathBuf::as_path)
    }

    /// Gives the current track a new number when it is another file.
    fn number_track(&mut self) {
        let file = self.file().map(Path::to_path_buf);
        if file.as_deref() == self.current.as_ref().map(|(p, _)| p.as_path()) {
            return;
        }
        self.current = file.map(|path| {
            self.last_id += 1;
            (path, self.last_id)
        });
    }

    /// Takes in the core's news. `None` when it tells the desktop nothing new.
    pub fn event(&mut self, event: Event, now: Instant) -> Option<Change> {
        let expected = self.position(now);
        let before = self.now();
        let position = match event {
            Event::State(state) => {
                let position = state.position;
                self.state = state;
                position
            }
            Event::Position(position) => position,
            _ => return None,
        };
        self.position = (position, now);
        self.number_track();
        let after = self.now();
        let id = |n: &Now| n.track.as_ref().map(|t| t.id);
        // The desktop starts a new track at zero by itself.
        let expected = if id(&before) == id(&after) { expected } else { Duration::ZERO };
        let jumped = (position.abs_diff(expected) > JUMP).then_some(position);
        let after_stop = after.status == Status::Stopped;
        let change = Change { before, after, jumped: jumped.filter(|_| !after_stop) };
        (change.before != change.after || change.jumped.is_some()).then_some(change)
    }

    /// Where playback is now, between two reports from the core.
    pub fn position(&self, now: Instant) -> Duration {
        let (at, when) = self.position;
        if self.state.status != Status::Playing {
            return at;
        }
        let moved = at.saturating_add(now.saturating_duration_since(when));
        self.state.track.as_ref().map_or(moved, |t| moved.min(t.duration().max(at)))
    }

    pub fn now(&self) -> Now {
        let s = &self.state;
        let len = s.queue.len();
        let several = len > 1;
        let next = s.index.is_some_and(|i| i + 1 < len);
        let previous = s.index.is_some_and(|i| i > 0);
        Now {
            status: s.status,
            track: self.track(),
            volume: if s.muted { 0.0 } else { gain(s.volume_db) },
            shuffle: s.shuffle,
            repeat: s.repeat,
            can_next: next || (several && s.shuffle) || (len > 0 && s.repeat == Repeat::All),
            can_previous: previous || (several && s.shuffle),
            can_play: len > 0,
            can_seek: s.status != Status::Stopped && s.track.as_ref().is_some_and(|t| t.frames > 0),
        }
    }

    fn track(&self) -> Option<Track> {
        let (path, id) = self.current.as_ref()?;
        let open: Option<&TrackInfo> = self.state.track.as_ref();
        let meta = self.state.queue_meta.get(path);
        let title = open
            .map(|t| t.title.clone())
            .or_else(|| meta.map(|m| m.title.clone()))
            .or_else(|| self.state.index.and_then(|i| find::label(&self.state, i)))
            .unwrap_or_default();
        let artist = open.and_then(|t| t.artist.clone()).or_else(|| meta.and_then(|m| m.artist.clone()));
        let in_image = open.is_none_or(|t| t.container == Container::SacdIso);
        Some(Track {
            id: *id,
            title: clean(&title),
            artist: artist.map(|a| clean(&a)).filter(|a| !a.is_empty()),
            length: open.map(TrackInfo::duration).or_else(|| meta.map(|m| m.duration)),
            url: if in_image { None } else { file_url(path) },
        })
    }

    /// What to send to the core for `request`. Anyone on the desktop may ask for anything, so
    /// a request that makes no sense is left out.
    pub fn request(&mut self, request: Request, now: Instant) -> Vec<Action> {
        let one = |c: Command| vec![Action::Send(c)];
        match request {
            Request::Play => one(Command::Play),
            Request::Pause => one(Command::Pause),
            Request::PlayPause => one(Command::TogglePause),
            Request::Stop => one(Command::Stop),
            Request::Next => one(Command::Next),
            Request::Previous => one(Command::Previous),
            Request::SeekBy(micros) => {
                let Some(length) = self.seekable() else { return Vec::new() };
                let by = Duration::from_micros(micros.unsigned_abs());
                let at = self.position(now);
                let to = if micros < 0 { at.saturating_sub(by) } else { at.saturating_add(by) };
                // MPRIS: past the end acts like Next.
                one(if to > length { Command::Next } else { Command::Seek(to) })
            }
            Request::SetPosition { id, micros } => {
                let current = self.current.as_ref().is_some_and(|(_, n)| *n == id);
                match (self.seekable(), u64::try_from(micros).map(Duration::from_micros)) {
                    (Some(length), Ok(to)) if current && to <= length => one(Command::Seek(to)),
                    _ => Vec::new(),
                }
            }
            Request::Volume(volume) => self.set_volume(volume),
            Request::Shuffle(on) => {
                self.state.shuffle = on;
                one(Command::SetShuffle(on))
            }
            Request::Repeat(repeat) => {
                self.state.repeat = repeat;
                one(Command::SetRepeat(repeat))
            }
        }
    }

    /// The length of the open track, when it can be sought in.
    fn seekable(&self) -> Option<Duration> {
        self.now().can_seek.then(|| self.state.track.as_ref().map(TrackInfo::duration)).flatten()
    }

    /// The new value shows at once, because MPRIS reports it back before the core has it. The
    /// core's next state replaces it.
    fn set_volume(&mut self, volume: f64) -> Vec<Action> {
        if volume.is_nan() {
            return Vec::new();
        }
        let db = decibels(volume);
        self.state.volume_db = db;
        let mut actions = vec![Action::Send(Command::SetVolume(db))];
        if self.state.muted && volume > 0.0 {
            self.state.muted = false;
            actions.push(Action::Send(Command::SetMute(false)));
        }
        actions
    }
}

/// Decibels as a linear gain, `0..=1`. The core's lowest volume is shown as zero.
fn gain(db: f32) -> f64 {
    if db <= VOLUME_MIN_DB { 0.0 } else { 10f64.powf(f64::from(db.min(VOLUME_MAX_DB)) / 20.0) }
}

fn decibels(gain: f64) -> f32 {
    if gain <= 0.0 {
        return VOLUME_MIN_DB;
    }
    ((20.0 * gain.log10()) as f32).clamp(VOLUME_MIN_DB, VOLUME_MAX_DB)
}

/// Text from a file or its name, without the control characters D-Bus and panels choke on.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect()
}

/// `path` as a `file://` address. `None` when it is not absolute, or on Windows, where nothing
/// asks for it.
fn file_url(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::fmt::Write as _;
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = path.is_absolute().then(|| path.as_os_str().as_bytes())?;
        let mut url = String::from("file://");
        for &b in bytes {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                url.push(char::from(b));
            } else {
                let _ = write!(url, "%{b:02X}");
            }
        }
        Some(url)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dsdamp_control::QueueMeta;

    /// A state playing `seconds` of silence, first in a queue of three. The queue's other
    /// files do not exist.
    pub(crate) fn playing(name: &str, seconds: u32) -> State {
        let dir = std::env::temp_dir().join(format!("dsdamp-media-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a tone.wav");
        let data = 8000 * 2 * seconds;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(b"\x02\0\x10\0data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);
        std::fs::write(&path, wav).unwrap();
        let mut state = State::default();
        state.track = Some(dsdamp_control::probe(&path).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
        state.queue = vec![path, "/m/b.wav".into(), "/m/c.wav".into()];
        state.index = Some(0);
        state.status = Status::Playing;
        state
    }

    const S: Duration = Duration::from_secs(1);

    fn seek(secs: u64) -> Vec<Action> {
        vec![Action::Send(Command::Seek(S * u32::try_from(secs).unwrap()))]
    }

    #[test]
    fn the_track_is_described() {
        let now = Instant::now();
        let mut state = playing("described", 60);
        let track = Model::new(state.clone(), now).now().track.unwrap();
        assert_eq!((track.title.as_str(), track.length), ("a tone", Some(S * 60)));
        #[cfg(unix)]
        assert!(track.url.unwrap().ends_with("/a%20tone.wav"));

        // Stopped: what Play would start, from the queue alone.
        state.track = None;
        state.status = Status::Stopped;
        state.index = Some(1);
        let meta = QueueMeta::new("One\0Two\n", Some("\u{7}".into()), S);
        let mut model = Model::new(state.clone(), now);
        assert_eq!(model.now().track.unwrap().title, "b");
        state.queue_meta.insert("/m/b.wav".into(), meta);
        let track = model.event(Event::State(state), now).unwrap().after.track.unwrap();
        assert_eq!((track.title.as_str(), track.artist, track.url), ("OneTwo", None, None));

        let empty = Model::new(State::default(), now).now();
        assert_eq!(
            (empty.track, empty.can_play, empty.can_next, empty.can_seek),
            (None, false, false, false)
        );
    }

    #[test]
    fn a_track_keeps_its_number_until_another_file_plays() {
        let now = Instant::now();
        let state = playing("number", 60);
        let mut model = Model::new(state.clone(), now);
        let id = |m: &Model| m.now().track.unwrap().id;
        let first = id(&model);
        let mut moved = state.clone();
        moved.queue.swap(0, 2);
        moved.index = Some(2);
        model.event(Event::State(moved), now);
        assert_eq!(id(&model), first);
        let mut next = state;
        next.track = None;
        next.index = Some(1);
        model.event(Event::State(next), now);
        assert_ne!(id(&model), first);
    }

    #[test]
    fn the_position_runs_only_while_playing_and_stops_at_the_end() {
        let now = Instant::now();
        let mut state = playing("position", 10);
        state.position = S * 3;
        let mut model = Model::new(state.clone(), now);
        assert_eq!(model.position(now + S * 2), S * 5);
        assert_eq!(model.position(now + S * 60), S * 10);
        state.status = Status::Paused;
        model.event(Event::State(state), now);
        assert_eq!(model.position(now + S * 2), S * 3);
    }

    #[test]
    fn only_news_is_reported() {
        let now = Instant::now();
        let state = playing("news", 60);
        let mut model = Model::new(state.clone(), now);
        assert_eq!(model.event(Event::State(state.clone()), now), None);
        // On time, and a little off.
        assert_eq!(model.event(Event::Position(S), now + S), None);
        assert_eq!(model.event(Event::Position(S * 2), now + S * 3), None);
        assert_eq!(model.event(Event::QueueEnded, now + S * 3), None);
        // A seek.
        let change = model.event(Event::Position(S * 30), now + S * 3).unwrap();
        assert_eq!(change.jumped, Some(S * 30));
        assert_eq!(change.before, change.after);
        // The next track starts at zero, which is no jump.
        let mut next = state.clone();
        next.track = None;
        next.index = Some(1);
        let change = model.event(Event::State(next), now + S * 4).unwrap();
        assert_eq!(change.jumped, None);
        assert_ne!(change.before.track, change.after.track);
        // Nor is stopping.
        let mut model = Model::new(state.clone(), now);
        let mut stopped = state;
        stopped.status = Status::Stopped;
        assert_eq!(model.event(Event::State(stopped), now + S * 9).unwrap().jumped, None);
    }

    #[test]
    fn next_and_previous_follow_the_queue() {
        let now = Instant::now();
        let can = |state: &State| {
            let n = Model::new(state.clone(), now).now();
            (n.can_previous, n.can_next)
        };
        let mut state = playing("queue", 1);
        assert_eq!(can(&state), (false, true));
        state.index = Some(2);
        assert_eq!(can(&state), (true, false));
        state.repeat = Repeat::All;
        assert_eq!(can(&state), (true, true));
        state.repeat = Repeat::Off;
        state.shuffle = true;
        assert_eq!(can(&state), (true, true));
        state.queue.truncate(1);
        state.index = Some(0);
        assert_eq!(can(&state), (false, false));
    }

    #[test]
    fn plain_requests_are_commands() {
        let now = Instant::now();
        let mut model = Model::new(playing("plain", 1), now);
        for (request, command) in [
            (Request::Play, Command::Play),
            (Request::Pause, Command::Pause),
            (Request::PlayPause, Command::TogglePause),
            (Request::Stop, Command::Stop),
            (Request::Next, Command::Next),
            (Request::Previous, Command::Previous),
            (Request::Shuffle(true), Command::SetShuffle(true)),
            (Request::Repeat(Repeat::One), Command::SetRepeat(Repeat::One)),
        ] {
            assert_eq!(model.request(request, now), [Action::Send(command)]);
        }
        // Read back before the core has answered.
        assert!(model.now().shuffle);
        assert_eq!(model.now().repeat, Repeat::One);
    }

    #[test]
    fn seeking_is_kept_inside_the_track() {
        let now = Instant::now();
        let mut state = playing("seek", 60);
        state.position = S * 20;
        let mut model = Model::new(state.clone(), now);
        let next = vec![Action::Send(Command::Next)];
        assert_eq!(model.request(Request::SeekBy(5_000_000), now), seek(25));
        assert_eq!(model.request(Request::SeekBy(-5_000_000), now), seek(15));
        assert_eq!(model.request(Request::SeekBy(i64::MIN), now), seek(0));
        assert_eq!(model.request(Request::SeekBy(i64::MAX), now), next);

        let id = model.now().track.unwrap().id;
        let mut to = |id, micros| model.request(Request::SetPosition { id, micros }, now);
        assert_eq!(to(id, 60_000_000), seek(60));
        for (id, micros) in [(id + 1, 0), (id, -1), (id, 60_000_001), (id, i64::MAX), (id, i64::MIN)] {
            assert_eq!(to(id, micros), [], "{id} {micros}");
        }

        state.status = Status::Stopped;
        let mut model = Model::new(state, now);
        assert_eq!(model.request(Request::SeekBy(1), now), []);
        assert_eq!(model.request(Request::SetPosition { id: 1, micros: 1 }, now), []);
    }

    #[test]
    fn volume_is_a_gain_and_nonsense_is_clamped() {
        let now = Instant::now();
        let mut state = playing("volume", 1);
        state.volume_db = -20.0;
        state.muted = true;
        let mut model = Model::new(state, now);
        assert_eq!(model.now().volume, 0.0);
        assert_eq!(model.request(Request::Volume(f64::NAN), now), []);
        let set = |db| Action::Send(Command::SetVolume(db));
        assert_eq!(
            model.request(Request::Volume(f64::INFINITY), now),
            [set(0.0), Action::Send(Command::SetMute(false))]
        );
        assert_eq!(model.now().volume, 1.0);
        for low in [0.0, -3.0, f64::NEG_INFINITY] {
            assert_eq!(model.request(Request::Volume(low), now), [set(VOLUME_MIN_DB)]);
            assert_eq!(model.now().volume, 0.0);
        }
        model.request(Request::Volume(0.1), now);
        assert!((model.now().volume - 0.1).abs() < 1e-6);
    }

    #[test]
    fn long_text_is_cut_and_a_relative_path_has_no_address() {
        assert_eq!(clean(&"é".repeat(5000)).chars().count(), MAX_TEXT);
        assert_eq!(file_url(Path::new("a.wav")), None);
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_text_still_have_an_address() {
        use std::os::unix::ffi::OsStrExt as _;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/m/#\xFF?.wav"));
        assert_eq!(file_url(path).as_deref(), Some("file:///m/%23%FF%3F.wav"));
    }
}
