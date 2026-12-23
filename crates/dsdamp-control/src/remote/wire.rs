//! Length-prefixed JSON frames for the control transport.
//!
//! A frame is a little-endian `u32` length and then that many bytes of JSON. The length is at
//! least 1 and at most [`MAX_FRAME`]. A larger length closes the connection. The decoder does
//! not allocate to match a hostile length: it only copies bytes it has already received, and
//! it rejects the frame before parsing when the header is over the cap.

use super::details::{Details, queue_paths};
use super::{Error, Result};
use crate::{
    Command, EQ_BANDS, EQ_MAX_DB, EQ_MIN_DB, Event, HEADROOM_MIN_DB, PeakGuardReport, Preset, Repeat,
    SacdArea, State, Status, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Largest JSON payload, in bytes. A longer header is rejected.
pub const MAX_FRAME: usize = 262_144;
/// The `api` a client says hello with: the control API version of the frames as they were first
/// released. A listener takes this up to its own [`crate::API_VERSION`]. Anything newer than
/// this version is asked for with [`Frame::Details`], so it does not need another number.
pub const WIRE_API: u32 = 3;
/// Queue paths carried in one state. [`Snapshot::queue_total`] is the real length.
pub const MAX_QUEUE: usize = 256;
/// Paths in one command.
pub const MAX_PATHS: usize = 256;
/// Bytes in one path.
pub const MAX_PATH: usize = 4_096;
/// How many complete frames one [`Decoder::push`] returns. The rest stays buffered.
const MAX_PER_PUSH: usize = 64;
/// Bytes of JSON the queue may take in one state. The rest of [`MAX_FRAME`] is for the other
/// fields, so a queue of long paths shortens the list instead of failing the frame.
const QUEUE_BUDGET: usize = 160 * 1024;

/// One message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Frame {
    /// The client announces the API version and, on a later connection, its secret.
    Hello {
        /// The oldest control API version the client can use: [`WIRE_API`].
        api: u32,
        /// Present when this client has paired before.
        #[serde(default)]
        token: Option<String>,
    },
    /// The listener wants a pairing code.
    Challenge,
    /// The code shown on the playing machine.
    Pair {
        /// Six digits.
        code: String,
    },
    /// Pairing succeeded. The client stores `token` and sends it in the next [`Frame::Hello`].
    Paired {
        /// Hex secret. It is not a pairing code.
        token: String,
    },
    /// The listener refused the frame. The connection then closes.
    Reject {
        /// A short reason.
        why: String,
    },
    /// A command, after pairing.
    Cmd {
        /// What to do.
        cmd: WireCmd,
    },
    /// The state after a command, or just after pairing.
    State {
        /// What the player is doing.
        state: Snapshot,
    },
    /// Something the player reported on its own.
    Event {
        /// The report.
        event: Notice,
    },
    /// The client can read [`Snapshot::details`]. The listener answers with the state, and sends
    /// the details in every state from then on. A listener that predates this closes the
    /// connection.
    Details,
    /// The client is done.
    Bye,
}

/// A command on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireCmd {
    /// Replace the queue and play the first path.
    Open {
        /// Files.
        paths: Vec<String>,
    },
    /// Resume, or start the current track.
    Play,
    /// Pause when playing.
    Pause,
    /// Pause when playing, play otherwise.
    TogglePause,
    /// Stop. The queue stays.
    Stop,
    /// The next track.
    Next,
    /// The previous track.
    Previous,
    /// Seek to this many milliseconds from the start.
    Seek {
        /// Milliseconds.
        ms: u64,
    },
    /// Play this queue entry from the start.
    PlayIndex {
        /// Zero-based.
        index: u64,
    },
    /// Append files.
    Enqueue {
        /// Files.
        paths: Vec<String>,
    },
    /// Remove these entries.
    Remove {
        /// Zero-based indexes.
        indexes: Vec<u64>,
    },
    /// Move one entry. `to` is the index after the entry is taken out.
    Move {
        /// Index to take out.
        from: u64,
        /// Index to insert at.
        to: u64,
    },
    /// Volume in decibels.
    SetVolume {
        /// Decibels.
        #[serde(deserialize_with = "finite_f32")]
        db: f32,
    },
    /// Balance, -1 through 1.
    SetBalance {
        /// -1 left, 0 centre, 1 right.
        #[serde(deserialize_with = "finite_f32")]
        balance: f32,
    },
    /// Silence. The decibel value is kept.
    SetMute {
        /// Silence when true.
        mute: bool,
    },
    /// Shuffle on or off.
    SetShuffle {
        /// On when true.
        on: bool,
    },
    /// Flip shuffle.
    ToggleShuffle,
    /// Repeat mode: `off`, `all` or `one`.
    SetRepeat {
        /// The mode name.
        mode: String,
    },
    /// Cycle repeat.
    CycleRepeat,
    /// Equalizer on or off.
    SetEqEnabled {
        /// On when true.
        on: bool,
    },
    /// Equalizer preamp in decibels.
    SetPreamp {
        /// Decibels.
        #[serde(deserialize_with = "finite_f32")]
        db: f32,
    },
    /// One equalizer band.
    SetEqBand {
        /// Band index, low frequency first.
        band: u8,
        /// Decibels.
        #[serde(deserialize_with = "finite_f32")]
        db: f32,
    },
    /// A built-in equalizer curve.
    SetEqPreset {
        /// `flat`, `rock`, `pop`, `jazz` or `classical`.
        preset: String,
    },
    /// Bit-perfect mode on or off.
    SetBitPerfect {
        /// On when true.
        on: bool,
    },
    /// Headroom on DSP paths, in decibels.
    SetHeadroom {
        /// Decibels, -12 through 0.
        #[serde(deserialize_with = "finite_f32")]
        db: f32,
    },
    /// Fixed volume on or off.
    SetFixedVolume {
        /// On when true.
        on: bool,
    },
    /// The true-peak guard on or off.
    SetPeakGuard {
        /// On when true.
        on: bool,
    },
    /// Which area of a SACD ISO `open` and `enqueue` read.
    SetSacdArea {
        /// `stereo` or `multichannel`.
        area: String,
    },
}

impl WireCmd {
    /// Whether only a listener that answers [`Frame::Details`] knows this command.
    pub(super) fn needs_details(&self) -> bool {
        matches!(
            self,
            WireCmd::SetBitPerfect { .. }
                | WireCmd::SetHeadroom { .. }
                | WireCmd::SetFixedVolume { .. }
                | WireCmd::SetPeakGuard { .. }
                | WireCmd::SetSacdArea { .. }
        )
    }
}

/// The state a remote front end draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    /// `stopped`, `playing` or `paused`.
    pub status: String,
    /// At most [`MAX_QUEUE`] paths, from the start of the queue. Fewer when long paths would
    /// not fit in the frame.
    pub queue: Vec<String>,
    /// How many entries the queue really has.
    pub queue_total: u64,
    /// The current entry, when there is one.
    pub index: Option<u64>,
    /// The current title.
    pub title: Option<String>,
    /// Played time of the current track, in milliseconds.
    pub position_ms: u64,
    /// Engine volume in decibels.
    #[serde(deserialize_with = "finite_f32")]
    pub volume_db: f32,
    /// Balance, -1 through 1.
    #[serde(deserialize_with = "finite_f32")]
    pub balance: f32,
    /// Silence.
    pub muted: bool,
    /// Shuffle is on.
    pub shuffle: bool,
    /// `off`, `all` or `one`.
    pub repeat: String,
    /// Whether the engine is applying volume on this output.
    pub gain_applied: bool,
    /// The renderer's name.
    pub renderer: String,
    /// The equalizer is on.
    pub equalizer_on: bool,
    /// Equalizer preamp in decibels.
    #[serde(deserialize_with = "finite_f32")]
    pub preamp_db: f32,
    /// Ten band gains in decibels, low frequency first.
    #[serde(deserialize_with = "finite_f32s")]
    pub bands_db: Vec<f32>,
    /// What [`Frame::Details`] adds. Absent until the client asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<Details>>,
}

/// A report the player pushed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Notice {
    /// The state changed.
    State {
        /// The new state.
        state: Snapshot,
    },
    /// The position of the current track.
    Position {
        /// Milliseconds from the start.
        ms: u64,
    },
    /// A track was skipped.
    TrackFailed {
        /// The file.
        path: String,
        /// Why.
        error: String,
    },
    /// The output cannot be reached.
    OutputLost {
        /// Why.
        error: String,
    },
    /// The queue finished.
    QueueEnded,
}

impl Snapshot {
    /// The wire view of `state` with [`Snapshot::details`]. `clipped_samples` is
    /// [`crate::Session::clipped_samples`] and `guard` [`crate::Session::peak_guard`].
    pub fn detailed(state: &State, clipped_samples: u64, guard: &PeakGuardReport) -> Snapshot {
        let mut snapshot = Snapshot::from_state(state);
        let details = Details::from_state(state, clipped_samples, guard, snapshot.queue.len());
        snapshot.details = Some(Box::new(details));
        snapshot
    }

    /// The wire view of `state`, without the details. The queue is capped at [`MAX_QUEUE`].
    pub fn from_state(state: &State) -> Snapshot {
        let queue = queue_paths(state, MAX_QUEUE, QUEUE_BUDGET);
        Snapshot {
            status: status_name(state.status).to_owned(),
            queue_total: u64::try_from(state.queue.len()).unwrap_or(u64::MAX),
            queue,
            index: state.index.and_then(|i| u64::try_from(i).ok()),
            title: state.track.as_ref().map(|t| truncate_chars(&t.title, 1024)),
            position_ms: u64::try_from(state.position.as_millis()).unwrap_or(u64::MAX),
            volume_db: finite(state.volume_db, 0.0),
            balance: finite(state.balance, 0.0),
            muted: state.muted,
            shuffle: state.shuffle,
            repeat: repeat_name(state.repeat).to_owned(),
            gain_applied: state.gain_applied,
            renderer: truncate_chars(&state.renderer, 256),
            equalizer_on: state.equalizer.on,
            preamp_db: finite(state.equalizer.preamp_db, 0.0),
            bands_db: state.equalizer.bands_db.iter().copied().map(|db| finite(db, 0.0)).collect(),
            details: None,
        }
    }
}

impl Notice {
    /// The wire view of `event`, when it is one this transport carries.
    pub fn from_event(event: &Event) -> Option<Notice> {
        Some(match event {
            Event::State(state) => Notice::State { state: Snapshot::from_state(state) },
            Event::Position(pos) => {
                Notice::Position { ms: u64::try_from(pos.as_millis()).unwrap_or(u64::MAX) }
            }
            Event::TrackFailed { path, error } => {
                Notice::TrackFailed { path: path_string(path), error: truncate_chars(error, 1024) }
            }
            Event::OutputLost { error } => Notice::OutputLost { error: truncate_chars(error, 1024) },
            Event::QueueEnded => Notice::QueueEnded,
            _ => return None,
        })
    }
}

/// Reads complete frames out of a byte stream.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    /// An empty decoder.
    pub fn new() -> Decoder {
        Decoder { buf: Vec::new() }
    }

    /// Appends `data` and returns every complete frame it finishes.
    ///
    /// A length of 0 or above [`MAX_FRAME`], or JSON that is not a [`Frame`], is an error and
    /// the buffer is dropped. Bytes after the returned frames stay buffered.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Frame>> {
        if data.len() > MAX_FRAME + 4 || self.buf.len().saturating_add(data.len()) > MAX_FRAME + 4 + 8_192 {
            self.buf.clear();
            return Err(Error::TooLarge);
        }
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        while out.len() < MAX_PER_PUSH {
            match self.one()? {
                Some(frame) => out.push(frame),
                None => break,
            }
        }
        Ok(out)
    }

    fn one(&mut self) -> Result<Option<Frame>> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let n = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if n == 0 || n > MAX_FRAME {
            self.buf.clear();
            return Err(Error::TooLarge);
        }
        if self.buf.len() < 4 + n {
            return Ok(None);
        }
        let body = self.buf[4..4 + n].to_vec();
        self.buf.drain(..4 + n);
        match serde_json::from_slice(&body) {
            Ok(frame) => Ok(Some(frame)),
            Err(_) => {
                self.buf.clear();
                Err(Error::Malformed)
            }
        }
    }
}

/// Appends one frame to `out`.
pub fn encode(frame: &Frame, out: &mut Vec<u8>) -> Result<()> {
    let body = serde_json::to_vec(frame).map_err(|_| Error::Malformed)?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(Error::TooLarge);
    }
    let n = u32::try_from(body.len()).map_err(|_| Error::TooLarge)?;
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(())
}

/// The player command for `cmd`.
pub fn to_command(cmd: WireCmd) -> Result<Command> {
    Ok(match cmd {
        WireCmd::Open { paths } => Command::Open(paths_of(paths)?),
        WireCmd::Play => Command::Play,
        WireCmd::Pause => Command::Pause,
        WireCmd::TogglePause => Command::TogglePause,
        WireCmd::Stop => Command::Stop,
        WireCmd::Next => Command::Next,
        WireCmd::Previous => Command::Previous,
        WireCmd::Seek { ms } => Command::Seek(Duration::from_millis(ms)),
        WireCmd::PlayIndex { index } => Command::PlayIndex(index_of(index)?),
        WireCmd::Enqueue { paths } => Command::Enqueue(paths_of(paths)?),
        WireCmd::Remove { indexes } => Command::Remove(indexes_of(indexes)?),
        WireCmd::Move { from, to } => Command::Move { from: index_of(from)?, to: index_of(to)? },
        WireCmd::SetVolume { db } => Command::SetVolume(db_of(db, VOLUME_MIN_DB, VOLUME_MAX_DB)?),
        WireCmd::SetBalance { balance } => Command::SetBalance(db_of(balance, -1.0, 1.0)?),
        WireCmd::SetMute { mute } => Command::SetMute(mute),
        WireCmd::SetShuffle { on } => Command::SetShuffle(on),
        WireCmd::ToggleShuffle => Command::ToggleShuffle,
        WireCmd::SetRepeat { mode } => Command::SetRepeat(repeat_of(&mode)?),
        WireCmd::CycleRepeat => Command::CycleRepeat,
        WireCmd::SetEqEnabled { on } => Command::SetEqEnabled(on),
        WireCmd::SetPreamp { db } => Command::SetPreamp(db_of(db, EQ_MIN_DB, EQ_MAX_DB)?),
        WireCmd::SetEqBand { band, db } => {
            if usize::from(band) >= EQ_BANDS {
                return Err(Error::Malformed);
            }
            Command::SetEqBand { band, db: db_of(db, EQ_MIN_DB, EQ_MAX_DB)? }
        }
        WireCmd::SetEqPreset { preset } => Command::SetEqPreset(preset_of(&preset)?),
        WireCmd::SetBitPerfect { on } => Command::SetBitPerfect(on),
        WireCmd::SetHeadroom { db } => Command::SetHeadroom(db_of(db, HEADROOM_MIN_DB, 0.0)?),
        WireCmd::SetFixedVolume { on } => Command::SetFixedVolume(on),
        WireCmd::SetPeakGuard { on } => Command::SetPeakGuard(on),
        WireCmd::SetSacdArea { area } => Command::SetSacdArea(area_of(&area)?),
    })
}

/// The wire command for `cmd`.
pub fn from_command(cmd: Command) -> Result<WireCmd> {
    Ok(match cmd {
        Command::Open(paths) => WireCmd::Open { paths: strings_of(paths)? },
        Command::Play => WireCmd::Play,
        Command::Pause => WireCmd::Pause,
        Command::TogglePause => WireCmd::TogglePause,
        Command::Stop => WireCmd::Stop,
        Command::Next => WireCmd::Next,
        Command::Previous => WireCmd::Previous,
        Command::Seek(pos) => WireCmd::Seek { ms: u64::try_from(pos.as_millis()).unwrap_or(u64::MAX) },
        Command::PlayIndex(index) => {
            WireCmd::PlayIndex { index: u64::try_from(index).map_err(|_| Error::Malformed)? }
        }
        Command::Enqueue(paths) => WireCmd::Enqueue { paths: strings_of(paths)? },
        Command::Remove(indexes) => WireCmd::Remove {
            indexes: indexes.into_iter().map(|i| u64::try_from(i).unwrap_or(u64::MAX)).collect(),
        },
        Command::Move { from, to } => WireCmd::Move {
            from: u64::try_from(from).map_err(|_| Error::Malformed)?,
            to: u64::try_from(to).map_err(|_| Error::Malformed)?,
        },
        Command::SetVolume(db) => WireCmd::SetVolume { db },
        Command::SetBalance(balance) => WireCmd::SetBalance { balance },
        Command::SetMute(mute) => WireCmd::SetMute { mute },
        Command::SetShuffle(on) => WireCmd::SetShuffle { on },
        Command::ToggleShuffle => WireCmd::ToggleShuffle,
        Command::SetRepeat(mode) => WireCmd::SetRepeat { mode: repeat_name(mode).to_owned() },
        Command::CycleRepeat => WireCmd::CycleRepeat,
        Command::SetEqEnabled(on) => WireCmd::SetEqEnabled { on },
        Command::SetPreamp(db) => WireCmd::SetPreamp { db },
        Command::SetEqBand { band, db } => WireCmd::SetEqBand { band, db },
        Command::SetEqPreset(preset) => WireCmd::SetEqPreset { preset: preset_name(preset)?.to_owned() },
        Command::SetBitPerfect(on) => WireCmd::SetBitPerfect { on },
        Command::SetHeadroom(db) => WireCmd::SetHeadroom { db },
        Command::SetFixedVolume(on) => WireCmd::SetFixedVolume { on },
        Command::SetPeakGuard(on) => WireCmd::SetPeakGuard { on },
        Command::SetSacdArea(area) => WireCmd::SetSacdArea { area: area_name(area)?.to_owned() },
        // A new command is a decision: carry it above, or list it in `NOT_CARRIED` in the tests.
        _ => return Err(Error::Unsupported),
    })
}

fn paths_of(paths: Vec<String>) -> Result<Vec<PathBuf>> {
    if paths.len() > MAX_PATHS {
        return Err(Error::Malformed);
    }
    paths.into_iter().map(|p| one_path(&p).map(PathBuf::from)).collect()
}

fn strings_of(paths: Vec<PathBuf>) -> Result<Vec<String>> {
    if paths.len() > MAX_PATHS {
        return Err(Error::Malformed);
    }
    paths.iter().map(|p| one_path(&path_string(p))).collect()
}

fn one_path(path: &str) -> Result<String> {
    if path.is_empty() || path.len() > MAX_PATH || path.contains('\0') {
        return Err(Error::Malformed);
    }
    Ok(path.to_owned())
}

fn indexes_of(indexes: Vec<u64>) -> Result<Vec<usize>> {
    if indexes.len() > MAX_PATHS {
        return Err(Error::Malformed);
    }
    indexes.into_iter().map(index_of).collect()
}

fn index_of(index: u64) -> Result<usize> {
    usize::try_from(index).map_err(|_| Error::Malformed)
}

fn db_of(value: f32, low: f32, high: f32) -> Result<f32> {
    if !value.is_finite() {
        return Err(Error::Malformed);
    }
    Ok(value.clamp(low, high))
}

fn repeat_of(mode: &str) -> Result<Repeat> {
    Ok(match mode {
        "off" => Repeat::Off,
        "all" => Repeat::All,
        "one" => Repeat::One,
        _ => return Err(Error::Malformed),
    })
}

fn preset_of(name: &str) -> Result<Preset> {
    Ok(match name {
        "flat" => Preset::Flat,
        "rock" => Preset::Rock,
        "pop" => Preset::Pop,
        "jazz" => Preset::Jazz,
        "classical" => Preset::Classical,
        _ => return Err(Error::Malformed),
    })
}

fn area_of(name: &str) -> Result<SacdArea> {
    Ok(match name {
        "stereo" => SacdArea::Stereo,
        "multichannel" => SacdArea::Multichannel,
        _ => return Err(Error::Malformed),
    })
}

fn area_name(area: SacdArea) -> Result<&'static str> {
    Ok(match area {
        SacdArea::Stereo => "stereo",
        SacdArea::Multichannel => "multichannel",
        _ => return Err(Error::Unsupported),
    })
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Stopped => "stopped",
        Status::Playing => "playing",
        Status::Paused => "paused",
        _ => "stopped",
    }
}

fn repeat_name(mode: Repeat) -> &'static str {
    match mode {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
        _ => "off",
    }
}

fn preset_name(preset: Preset) -> Result<&'static str> {
    Ok(match preset {
        Preset::Flat => "flat",
        Preset::Rock => "rock",
        Preset::Pop => "pop",
        Preset::Jazz => "jazz",
        Preset::Classical => "classical",
        _ => return Err(Error::Unsupported),
    })
}

pub(super) fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// A JSON number that fits an `f32`. `1e300` is valid JSON and would become infinity, which
/// JSON can't write back.
pub(super) fn finite_f32<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<f32, D::Error> {
    let value = f32::deserialize(de)?;
    if value.is_finite() { Ok(value) } else { Err(serde::de::Error::custom("number out of range")) }
}

fn finite_f32s<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<Vec<f32>, D::Error> {
    let values = Vec::<f32>::deserialize(de)?;
    if values.iter().all(|v| v.is_finite()) {
        Ok(values)
    } else {
        Err(serde::de::Error::custom("number out of range"))
    }
}

/// At least the bytes `text` takes as a JSON string, quotes and escapes included.
pub(super) fn json_len(text: &str) -> usize {
    2 + text
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum::<usize>()
}

pub(super) fn path_string(path: &Path) -> String {
    truncate_chars(&path.to_string_lossy(), MAX_PATH)
}

pub(super) fn truncate_chars(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests;
