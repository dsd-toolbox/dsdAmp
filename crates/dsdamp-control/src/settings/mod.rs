//! What survives a restart: the settings and the queue, for every front end that keeps them.
//!
//! [`Session::restore`] reads the file, sends the ordinary [`Command`]s and from then on saves
//! what changes. It never starts playback. A front end calls it or it does not: the players
//! people sit in front of (the window and the terminal UI) do, one-shot commands and listeners
//! don't, so `dsdamp-cli play` neither takes a saved volume nor replaces the saved queue.
//!
//! The file is JSON ([`FILE`] in dsdamp's config folder), described in docs/control-api.md.
//! [`Store`] and [`Autosave`] also serve a front end's own file for its window state.

mod autosave;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use autosave::Keeper;
pub use autosave::{Autosave, Report};
pub use store::{Document, Loaded, Store, Unusable, decode, encode};

use crate::Session;
use autosave::Delays;
use dsdamp_engine::Result;
use dsdamp_engine::player::{
    Command, EQ_BANDS, EQ_MAX_DB, EQ_MIN_DB, HEADROOM_MIN_DB, QueueMeta, Repeat, State, VOLUME_MAX_DB,
    VOLUME_MIN_DB,
};
use dsdamp_engine::sacd::SacdArea;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The settings file's name.
pub const FILE: &str = "settings.json";
/// The most queue entries saved or read; the rest are left out.
pub const MAX_ENTRIES: usize = 100_000;
/// The longest title or artist kept, in characters.
const MAX_LABEL: usize = 512;

/// Everything the core saves. The defaults are the core's own.
///
/// To add a setting (the chosen output, say): a field here with its range in
/// [`Document::sanitise`], a line in `from_state` and its command in `commands`. Files without
/// it still load, and an older dsdamp keeps it in [`Settings::other`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct Settings {
    /// Volume, balance and everything else that shapes the sound.
    pub sound: Sound,
    /// Shuffle is on.
    pub shuffle: bool,
    /// `off`, `all` or `one`.
    pub repeat: String,
    /// `stereo` or `multichannel`.
    pub sacd_area: String,
    /// The queue.
    pub queue: SavedQueue,
    /// Keys this version does not know. They are written back as they were.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// The settings that shape the sound. They belong to an output the engine applies volume on:
/// see [`Session::restore`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct Sound {
    /// Decibels.
    pub volume_db: f32,
    /// `-1` to `1`.
    pub balance: f32,
    /// Silence.
    pub muted: bool,
    /// The equalizer is on.
    pub equalizer: bool,
    /// Decibels.
    pub preamp_db: f32,
    /// Decibels, low frequency first.
    pub bands_db: [f32; EQ_BANDS],
    /// Bit-perfect mode.
    pub bit_perfect: bool,
    /// Decibels.
    pub headroom_db: f32,
    /// Fixed volume.
    pub fixed_volume: bool,
}

/// The queue and the place in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct SavedQueue {
    /// The current entry.
    pub index: Option<usize>,
    /// The position in it, in milliseconds.
    pub position_ms: u64,
    /// The entries, in order.
    pub entries: Vec<SavedEntry>,
}

/// One queue entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SavedEntry {
    /// The file.
    #[serde(flatten)]
    pub path: SavedPath,
    /// Title, artist and length where the queue shows them before the file is opened (SACD
    /// images), so restoring does not have to open it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<SavedMeta>,
}

/// [`QueueMeta`] as saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SavedMeta {
    /// Title.
    pub title: String,
    /// Artist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Length in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
}

/// A path as text. One that is not UTF-8 (Unix allows it) has its other bytes and every `%`
/// written as `%XX`, and `escaped` set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SavedPath {
    /// The text.
    pub path: String,
    /// Whether `path` holds `%XX` for bytes that are not text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub escaped: bool,
}

impl SavedPath {
    /// `path`, made absolute: the next start may be in another folder.
    pub fn new(path: &Path) -> SavedPath {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        SavedPath::exact(&absolute)
    }

    fn exact(path: &Path) -> SavedPath {
        if let Some(text) = path.to_str() {
            return SavedPath { path: text.to_owned(), escaped: false };
        }
        #[cfg(unix)]
        {
            use std::fmt::Write as _;
            use std::os::unix::ffi::OsStrExt as _;
            let mut text = String::new();
            for chunk in path.as_os_str().as_bytes().utf8_chunks() {
                text.push_str(&chunk.valid().replace('%', "%25"));
                for byte in chunk.invalid() {
                    // Writing to a string can't fail.
                    let _ = write!(text, "%{byte:02X}");
                }
            }
            SavedPath { path: text, escaped: true }
        }
        // Elsewhere the entry stays, as text that names no file.
        #[cfg(not(unix))]
        SavedPath { path: path.to_string_lossy().into_owned(), escaped: false }
    }

    /// The path.
    pub fn to_path(&self) -> PathBuf {
        if !self.escaped {
            return PathBuf::from(&self.path);
        }
        let bytes = unescape(&self.path);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            PathBuf::from(std::ffi::OsString::from_vec(bytes))
        }
        #[cfg(not(unix))]
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The one way to write this path.
    pub fn sanitise(&mut self) {
        if self.escaped {
            *self = SavedPath::exact(&self.to_path());
        }
    }
}

/// `%XX` as its byte; anything else stays as it is.
fn unescape(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let digit = |b: &u8| char::from(*b).to_digit(16).and_then(|d| u8::try_from(d).ok());
        let byte = match (first, tail) {
            (b'%', [high, low, ..]) => digit(high).zip(digit(low)).map(|(h, l)| h << 4 | l),
            _ => None,
        };
        out.push(byte.unwrap_or(*first));
        rest = if byte.is_some() { &tail[2..] } else { tail };
    }
    out
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            sound: Sound::default(),
            shuffle: false,
            repeat: repeat_name(Repeat::Off).to_owned(),
            sacd_area: SacdArea::Stereo.as_str().to_owned(),
            queue: SavedQueue::default(),
            other: serde_json::Map::new(),
        }
    }
}

impl Default for Sound {
    fn default() -> Sound {
        Sound::from_state(&State::default())
    }
}

/// Whose volume, equalizer and so on it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoundOwner {
    /// The engine applies them.
    Engine,
    /// The output keeps its own volume (a network speaker).
    Output,
}

fn repeat_name(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::All => "all",
        Repeat::One => "one",
        _ => "off",
    }
}

/// `off` for anything unknown.
fn repeat_named(name: &str) -> Repeat {
    match name {
        "all" => Repeat::All,
        "one" => Repeat::One,
        _ => Repeat::Off,
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Text for display: no control characters, not endless.
fn label(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(MAX_LABEL).collect()
}

fn within(value: &mut f32, min: f32, max: f32) {
    *value = if value.is_finite() { value.clamp(min, max) } else { 0.0 };
}

impl Sound {
    fn from_state(state: &State) -> Sound {
        Sound {
            volume_db: state.volume_db,
            balance: state.balance,
            muted: state.muted,
            equalizer: state.equalizer.on,
            preamp_db: state.equalizer.preamp_db,
            bands_db: state.equalizer.bands_db,
            bit_perfect: state.bit_perfect,
            headroom_db: state.headroom_db,
            fixed_volume: state.fixed_volume,
        }
    }

    fn sanitise(&mut self) {
        within(&mut self.volume_db, VOLUME_MIN_DB, VOLUME_MAX_DB);
        within(&mut self.balance, -1.0, 1.0);
        within(&mut self.preamp_db, EQ_MIN_DB, EQ_MAX_DB);
        for band in &mut self.bands_db {
            within(band, EQ_MIN_DB, EQ_MAX_DB);
        }
        within(&mut self.headroom_db, HEADROOM_MIN_DB, 0.0);
    }

    fn commands(&self) -> Vec<Command> {
        let mut out = vec![
            Command::SetVolume(self.volume_db),
            Command::SetBalance(self.balance),
            Command::SetMute(self.muted),
            Command::SetPreamp(self.preamp_db),
        ];
        out.extend((0u8..).zip(self.bands_db).map(|(band, db)| Command::SetEqBand { band, db }));
        out.extend([
            Command::SetEqEnabled(self.equalizer),
            Command::SetHeadroom(self.headroom_db),
            Command::SetFixedVolume(self.fixed_volume),
            Command::SetBitPerfect(self.bit_perfect),
        ]);
        out
    }
}

impl SavedEntry {
    fn new(path: &Path, meta: Option<&QueueMeta>) -> SavedEntry {
        SavedEntry {
            path: SavedPath::new(path),
            meta: meta.map(|m| SavedMeta {
                title: m.title.clone(),
                artist: m.artist.clone(),
                duration_ms: millis(m.duration),
            }),
        }
    }
}

impl SavedQueue {
    fn command(&self) -> Command {
        let paths: Vec<PathBuf> = self.entries.iter().map(|e| e.path.to_path()).collect();
        let meta: BTreeMap<PathBuf, QueueMeta> = paths
            .iter()
            .zip(&self.entries)
            .filter_map(|(path, entry)| {
                let m = entry.meta.as_ref()?;
                let duration = Duration::from_millis(m.duration_ms);
                Some((path.clone(), QueueMeta::new(m.title.clone(), m.artist.clone(), duration)))
            })
            .collect();
        let position = Duration::from_millis(self.position_ms);
        Command::LoadQueue { paths, meta, index: self.index, position }
    }
}

impl Settings {
    /// What to save for `state`. Keys this version does not know, and the sound settings of an
    /// output that has its own, stay as they were `saved`.
    pub(crate) fn from_state(state: &State, saved: &Settings, sound: SoundOwner) -> Settings {
        let entries = state.queue.iter().take(MAX_ENTRIES);
        Settings {
            sound: match sound {
                SoundOwner::Engine => Sound::from_state(state),
                SoundOwner::Output => saved.sound.clone(),
            },
            shuffle: state.shuffle,
            repeat: repeat_name(state.repeat).to_owned(),
            sacd_area: state.sacd_area.as_str().to_owned(),
            queue: SavedQueue {
                index: state.index,
                position_ms: millis(state.position),
                entries: entries.map(|p| SavedEntry::new(p, state.queue_meta.get(p))).collect(),
            },
            other: saved.other.clone(),
        }
    }

    /// The commands that bring a fresh core here. None of them plays anything.
    fn commands(&self, sound: SoundOwner, queue: bool) -> Vec<Command> {
        let mut out = match sound {
            SoundOwner::Engine => self.sound.commands(),
            SoundOwner::Output => Vec::new(),
        };
        out.push(Command::SetSacdArea(SacdArea::parse(&self.sacd_area).unwrap_or_default()));
        out.push(Command::SetRepeat(repeat_named(&self.repeat)));
        out.push(Command::SetShuffle(self.shuffle));
        if queue && !self.queue.entries.is_empty() {
            out.push(self.queue.command());
        }
        out
    }
}

impl Document for Settings {
    const VERSION: u64 = 1;
    const MAX_BYTES: usize = 16 << 20;

    fn sanitise(&mut self) {
        self.sound.sanitise();
        repeat_name(repeat_named(&self.repeat)).clone_into(&mut self.repeat);
        SacdArea::parse(&self.sacd_area).unwrap_or_default().as_str().clone_into(&mut self.sacd_area);
        self.queue.entries.truncate(MAX_ENTRIES);
        for entry in &mut self.queue.entries {
            entry.path.sanitise();
            if let Some(meta) = &mut entry.meta {
                meta.title = label(&meta.title);
                meta.artist = meta.artist.as_deref().map(label);
            }
        }
        let len = self.queue.entries.len();
        self.queue.index = self.queue.index.filter(|i| *i < len);
        if self.queue.index.is_none() {
            self.queue.position_ms = 0;
        }
        // The version stands beside these fields, not among them.
        self.other.remove("version");
    }

    fn shrink(&mut self) -> bool {
        self.queue = SavedQueue::default();
        true
    }
}

impl Session {
    /// Brings the settings and the queue saved in `store` back, and saves them there from now
    /// on, until this session is dropped (which writes the last changes). Call it before any
    /// other command. Nothing plays: the queue shows stopped at the entry, and the position,
    /// where it was left.
    ///
    /// `queue` is false when the user named files to play: those replace the saved queue.
    ///
    /// An output that keeps its own volume (a network speaker) is neither sent the saved
    /// [`Sound`] settings, which could turn it up, nor are they replaced by its own.
    ///
    /// Returns what to tell the user when the file could not be used. `report` is called, on
    /// another thread, when saving fails later.
    pub fn restore(&mut self, store: Store, queue: bool, report: Report) -> Result<Option<String>> {
        self.restore_with(store, queue, report, Delays::default())
    }

    fn restore_with(
        &mut self,
        store: Store,
        queue: bool,
        report: Report,
        delays: Delays,
    ) -> Result<Option<String>> {
        let Loaded { document: saved, problem, writable } = store.load::<Settings>();
        let sound = if self.engine_gain { SoundOwner::Engine } else { SoundOwner::Output };
        // Before the first command, so no change is missed.
        let events = self.subscribe();
        for command in saved.commands(sound, queue) {
            self.send(command)?;
        }
        if writable {
            self.keeper = Some(Keeper::start(events, store, saved, sound, delays, report)?);
        }
        Ok(problem)
    }
}
