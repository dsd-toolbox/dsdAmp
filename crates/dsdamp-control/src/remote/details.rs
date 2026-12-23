//! The part of the state that only a client that asked for it gets.
//!
//! A client from before these fields existed rejects a state with a field it does not know, so
//! the listener sends [`Details`] only after [`super::Frame::Details`]. From here on the
//! reader is lenient: a field it does not know is skipped and a missing one takes its default,
//! so a later version can add fields without another handshake.

use super::wire::{finite, finite_f32, json_len, path_string, truncate_chars};
use crate::{
    Delivery, Encoding, FeedReport, MixerResampling, MountKind, OutputInfo, PeakGuardReport, SacdArea, State,
    TrackInfo,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Bytes of JSON the queue metadata may take in one state.
const META_BUDGET: usize = 48 * 1024;
/// Bytes of one title, artist or device name.
const MAX_TEXT: usize = 256;

/// The settings and reports added with control API version 3, and the format fields.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    /// The listener's [`crate::API_VERSION`].
    pub api: u32,
    /// Bit-perfect mode is on.
    pub bit_perfect: bool,
    /// Headroom on DSP paths, in decibels.
    #[serde(deserialize_with = "finite_f32")]
    pub headroom_db: f32,
    /// Fixed volume is on.
    pub fixed_volume: bool,
    /// The true-peak guard is on.
    pub peak_guard: bool,
    /// `stereo` or `multichannel`: which area of a SACD ISO `open` and `enqueue` read.
    pub sacd_area: String,
    /// Samples clipped to full scale on the current stream.
    pub clipped_samples: u64,
    /// What the true-peak guard has done on the current stream.
    pub guard: Guard,
    /// Read-ahead of the current track.
    pub feed: Feed,
    /// The current track, when there is one.
    pub track: Option<Track>,
    /// Where it plays, when it does.
    pub output: Option<Output>,
    /// Titles of the entries in [`super::Snapshot::queue`] whose container names them.
    pub queue_meta: Vec<QueueEntry>,
}

/// What the true-peak guard has done on the current stream.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Guard {
    /// It is working on the stream. False on a path it leaves alone.
    pub active: bool,
    /// Frames it turned down.
    pub limited_frames: u64,
    /// How far it turns the level down now, in decibels.
    #[serde(deserialize_with = "finite_f32")]
    pub reduction_db: f32,
    /// The furthest it has.
    #[serde(deserialize_with = "finite_f32")]
    pub max_reduction_db: f32,
    /// The highest true peak that reached it, in dBTP, when any sound has.
    pub true_peak_db: Option<f32>,
}

/// Read-ahead of the current track.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Feed {
    /// `local`, `smb`, `nfs`, `sacdfs` or `other`.
    pub mount: String,
    /// Times playback waited on an empty buffer.
    pub stalls: u64,
    /// Milliseconds spent in those waits.
    pub stall_wait_ms: u64,
    /// Bytes in the buffer.
    pub buffered_bytes: u64,
    /// Milliseconds of audio the reader tries to keep.
    pub target_ms: u64,
    /// The hard cap, in bytes.
    pub byte_cap: u64,
}

/// What the current track is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Track {
    /// Artist, when the container names one.
    pub artist: Option<String>,
    /// The file format, for example `FLAC`.
    pub container: String,
    /// `dsd` or `pcm`.
    pub encoding: String,
    /// Samples per second per channel in the file.
    pub source_rate: u32,
    /// Channels.
    pub channels: u16,
    /// PCM frames per second delivered.
    pub rate: u32,
    /// Playing time in milliseconds.
    pub duration_ms: u64,
    /// The PCM was converted from DSD.
    pub converted: bool,
    /// Bits per sample the file declares.
    pub bit_depth: Option<u16>,
    /// Uncompressed bits per second.
    pub bit_rate_bps: Option<u64>,
}

/// Where the current track plays.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    /// The device.
    pub device: String,
    /// What it receives, for display.
    pub format: String,
    /// The stream's rate, when known.
    pub rate: Option<u32>,
    /// The track's rate, when the engine resampled it.
    pub resampled_from: Option<u32>,
    /// `none`, `known`, `may_resample` or `unknown`: what is known of the system mixer.
    pub mixer: String,
    /// The system mixer's rate, when `mixer` is `known`.
    pub mixer_rate: Option<u32>,
    /// `pcm` or `dsd`.
    pub delivery: String,
}

/// Display metadata of one queue entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueEntry {
    /// Index in the queue.
    pub index: u64,
    /// Title.
    pub title: String,
    /// Artist, when the container names one.
    pub artist: Option<String>,
    /// Playing time in milliseconds.
    pub duration_ms: u64,
}

impl Details {
    /// The wire view of `state`. `queued` is how many queue entries the snapshot carries.
    pub(super) fn from_state(
        state: &State,
        clipped_samples: u64,
        guard: &PeakGuardReport,
        queued: usize,
    ) -> Details {
        Details {
            api: crate::API_VERSION,
            bit_perfect: state.bit_perfect,
            headroom_db: finite(state.headroom_db, 0.0),
            fixed_volume: state.fixed_volume,
            peak_guard: state.peak_guard,
            sacd_area: area_name(state.sacd_area).to_owned(),
            clipped_samples,
            guard: Guard::from_report(guard),
            feed: Feed::from_report(&state.feed),
            track: state.track.as_ref().map(Track::from_info),
            output: state.output.as_ref().map(Output::from_info),
            queue_meta: queue_meta(state, queued),
        }
    }
}

impl Guard {
    fn from_report(guard: &PeakGuardReport) -> Guard {
        Guard {
            active: guard.active,
            limited_frames: guard.limited_frames,
            reduction_db: finite(guard.reduction_db, 0.0),
            max_reduction_db: finite(guard.max_reduction_db, 0.0),
            true_peak_db: guard.true_peak_db.filter(|db| db.is_finite()),
        }
    }
}

impl Feed {
    fn from_report(feed: &FeedReport) -> Feed {
        Feed {
            mount: match feed.mount {
                MountKind::Local => "local",
                MountKind::Smb => "smb",
                MountKind::Nfs => "nfs",
                MountKind::Sacdfs => "sacdfs",
                _ => "other",
            }
            .to_owned(),
            stalls: feed.stalls,
            stall_wait_ms: millis(feed.stall_wait),
            buffered_bytes: feed.buffered_bytes,
            target_ms: millis(feed.target),
            byte_cap: feed.byte_cap,
        }
    }
}

impl Track {
    fn from_info(info: &TrackInfo) -> Track {
        let (encoding, source_rate) = match info.encoding {
            Encoding::Dsd { rate } => ("dsd", rate),
            Encoding::Pcm { rate } => ("pcm", rate),
            _ => ("unknown", 0),
        };
        Track {
            artist: info.artist.as_deref().map(text),
            container: info.container.to_string(),
            encoding: encoding.to_owned(),
            source_rate,
            channels: info.channels,
            rate: info.rate,
            duration_ms: millis(info.duration()),
            converted: info.converted,
            bit_depth: info.bit_depth,
            bit_rate_bps: info.bit_rate_bps,
        }
    }
}

impl Output {
    fn from_info(info: &OutputInfo) -> Output {
        let (mixer, mixer_rate) = match info.mixer {
            MixerResampling::None => ("none", None),
            MixerResampling::Known { rate } => ("known", Some(rate)),
            MixerResampling::MayResample => ("may_resample", None),
            _ => ("unknown", None),
        };
        Output {
            device: text(&info.device),
            format: text(&info.format),
            rate: info.rate,
            resampled_from: info.resampled_from,
            mixer: mixer.to_owned(),
            mixer_rate,
            delivery: match info.delivery {
                Delivery::Pcm => "pcm",
                Delivery::Dsd => "dsd",
                _ => "unknown",
            }
            .to_owned(),
        }
    }
}

fn queue_meta(state: &State, queued: usize) -> Vec<QueueEntry> {
    let mut left = META_BUDGET;
    let mut out = Vec::new();
    for (index, path) in state.queue.iter().take(queued).enumerate() {
        let Some(meta) = state.queue_meta.get(path) else { continue };
        let entry = QueueEntry {
            index: u64::try_from(index).unwrap_or(u64::MAX),
            title: text(&meta.title),
            artist: meta.artist.as_deref().map(text),
            duration_ms: millis(meta.duration),
        };
        // The field names and the two numbers take less than 96 bytes.
        let cost = 96 + json_len(&entry.title) + entry.artist.as_deref().map_or(0, json_len);
        let Some(rest) = left.checked_sub(cost) else { break };
        left = rest;
        out.push(entry);
    }
    out
}

fn area_name(area: SacdArea) -> &'static str {
    match area {
        SacdArea::Multichannel => "multichannel",
        _ => "stereo",
    }
}

fn text(value: &str) -> String {
    truncate_chars(value, MAX_TEXT)
}

fn millis(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

/// The first queue entries that fit in `budget` bytes of JSON, at most `max`.
pub(super) fn queue_paths(state: &State, max: usize, mut budget: usize) -> Vec<String> {
    let mut out = Vec::new();
    for path in state.queue.iter().take(max) {
        let path = path_string(path);
        let Some(rest) = budget.checked_sub(json_len(&path) + 1) else { break };
        budget = rest;
        out.push(path);
    }
    out
}
