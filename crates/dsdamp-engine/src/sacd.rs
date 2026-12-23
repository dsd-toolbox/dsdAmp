//! Super Audio CD (SACD) ISO images read through `scarletbook`.
//!
//! Plain DSD and DST-compressed areas are decoded on the fly to MSB-first planar DSD64 bytes
//! via [`SacdDsdStream`] (which implements both `dsd2pcm::io::DsdRead` and
//! [`crate::source::DsdStream`]). There is no ISO-specific DSD-to-PCM conversion: ISO tracks
//! enter the exact same DSD path as DSF and DFF files in [`crate::source`]. Contiguous tracks
//! expose their adjacent frames as optional FIR neighbours so PCM fallback conversion across
//! track boundaries has no seam.

use crate::error::{Error, Result};
use crate::source::{Container, DsdStream, Encoding, TrackInfo};
use dsd2pcm::frames::FRAME_BYTES_PER_CHANNEL;
use dsd2pcm::io::{DsdInfo, DsdRead, MAX_CHUNK};
use scarletbook::toc::{Area, Toc, Track};
use scarletbook::{CursorOptions, Disc, FrameSpan, IndexOptions, Slot, TrackAudioCursor};
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// DSD64 sample rate (SACD always stores DSD64).
pub(crate) const DSD64: u32 = 2_822_400;
/// SACD frames per second.
const FRAMES_PER_SEC: f64 = 75.0;
/// Most tracks accepted from a TOC (hostile-image guard; SACD defines at most 255).
const MAX_TRACKS: usize = 255;
/// Marker separating an ISO path from its area and 1-based track number in queue entries.
const REF_SEP: &str = "#sacd:";

/// Which SACD audio area to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SacdArea {
    /// Two-channel stereo area (the default).
    #[default]
    Stereo,
    /// Multichannel area (when the disc carries one).
    Multichannel,
}

impl SacdArea {
    /// The `scarletbook` slot for this area.
    pub(crate) fn slot(self) -> Slot {
        match self {
            SacdArea::Stereo => Slot::TwoChannel,
            SacdArea::Multichannel => Slot::Multichannel,
        }
    }

    /// Lower-case name used in track references and command-line flags.
    pub fn as_str(self) -> &'static str {
        match self {
            SacdArea::Stereo => "stereo",
            SacdArea::Multichannel => "multichannel",
        }
    }

    /// Parses `"stereo"` or `"multichannel"` (any ASCII case).
    pub fn parse(s: &str) -> Option<SacdArea> {
        if s.eq_ignore_ascii_case("stereo") {
            Some(SacdArea::Stereo)
        } else if s.eq_ignore_ascii_case("multichannel") {
            Some(SacdArea::Multichannel)
        } else {
            None
        }
    }
}

/// Display metadata read from a SACD disc's TOC for one track.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SacdTrackMeta {
    /// 1-based track number.
    pub number: u32,
    /// Track title (sanitised; falls back to `Track N` when absent).
    pub title: String,
    /// Track performer or album/disc artist when present (sanitised).
    pub artist: Option<String>,
    /// Track duration (`duration_frames / 75`).
    pub duration: Duration,
    /// Area this track belongs to.
    pub area: SacdArea,
    /// Channel count of the area.
    pub channels: u16,
    /// True when the area stores DST-compressed frames.
    pub dst: bool,
    /// Track reference path (`<iso>#sacd:<area>:<track>`).
    pub path: PathBuf,
}

/// Whether `path` has an `.iso` extension (any ASCII case).
pub fn is_iso(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
}

/// Builds the queue path referencing `track` (1-based) of `area` inside `iso`.
pub fn format_track_path(iso: &Path, area: SacdArea, track: u32) -> PathBuf {
    let mut s = iso.as_os_str().to_os_string();
    s.push(format!("{REF_SEP}{}:{track}", area.as_str()));
    PathBuf::from(s)
}

/// Parses `<iso>#sacd:<area>:<track>` back into `(iso, area, track)`.
///
/// Returns `None` if `path` does not carry a valid marker or points to an existing file on disk.
pub fn parse_track_ref(path: &Path) -> Option<(PathBuf, SacdArea, u32)> {
    let s = path.to_str()?;
    let (iso_str, tail) = s.rsplit_once(REF_SEP)?;
    if iso_str.is_empty() {
        return None;
    }
    let (area_str, track_str) = tail.split_once(':')?;
    let area = SacdArea::parse(area_str)?;
    if track_str.is_empty() || !track_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let track: u32 = track_str.parse().ok()?;
    if track == 0 || path.exists() {
        return None;
    }
    Some((PathBuf::from(iso_str), area, track))
}

/// Opens a SACD image file through `scarletbook`.
fn open_disc(path: &Path) -> Result<Disc<BufReader<File>>> {
    crate::regular::check(path)?;
    let file = File::open(path)?;
    Disc::open(BufReader::new(file))
        .map_err(|e| Error::Unsupported(format!("not a playable SACD ISO ({}): {e}", path.display())))
}

/// Removes C0, DEL and C1 control characters from untrusted TOC text and trims whitespace.
fn clean_text(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

fn disc_artist(toc: &Toc) -> Option<String> {
    let t = &toc.master.text;
    t.album_artist.as_deref().or(t.disc_artist.as_deref()).map(clean_text).filter(|s| !s.is_empty())
}

fn track_meta(iso: &Path, toc: &Toc, area: &Area, choice: SacdArea, tr: &Track) -> SacdTrackMeta {
    let number = u32::from(tr.number);
    let title = tr
        .text
        .title
        .as_deref()
        .map(clean_text)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Track {number}"));
    let artist =
        tr.text.performer.as_deref().map(clean_text).filter(|s| !s.is_empty()).or_else(|| disc_artist(toc));
    SacdTrackMeta {
        number,
        title,
        artist,
        duration: Duration::from_secs_f64(f64::from(tr.duration_frames) / FRAMES_PER_SEC),
        area: choice,
        channels: u16::from(area.channel_count),
        dst: area.frame_format & 0x0f == 0,
        path: format_track_path(iso, choice, number),
    }
}

fn find_area(toc: &Toc, choice: SacdArea) -> Result<&Area> {
    toc.area(choice.slot())
        .ok_or_else(|| Error::Unsupported(format!("SACD ISO has no {} area", choice.as_str())))
}

/// Lists every track in `area` of the SACD ISO at `path`.
pub fn list_tracks(path: &Path, area_choice: SacdArea) -> Result<Vec<SacdTrackMeta>> {
    let disc = open_disc(path)?;
    let toc = disc.toc();
    let area = find_area(toc, area_choice)?;
    if area.tracks.is_empty() {
        return Err(Error::Unsupported(format!("SACD ISO {} area has no tracks", area_choice.as_str())));
    }
    let tracks =
        area.tracks.iter().take(MAX_TRACKS).map(|tr| track_meta(path, toc, area, area_choice, tr)).collect();
    Ok(tracks)
}

/// Opens a track of `iso` as an on-the-fly, streaming MSB-first planar DSD64 reader with DST
/// decoded to DSD by `scarletbook`. No PCM converter is constructed.
pub fn open_dsd_stream(iso: &Path, area_choice: SacdArea, track_number: u32) -> Result<SacdDsdStream> {
    let mut disc = open_disc(iso)?;
    let slot = area_choice.slot();
    let (meta, start_frame, duration_frames, has_prev, has_next) = {
        let toc = disc.toc();
        let area = find_area(toc, area_choice)?;
        let tr = area
            .track(track_number)
            .ok_or_else(|| Error::Unsupported(format!("SACD track {track_number} not found")))?;
        let meta = track_meta(iso, toc, area, area_choice, tr);
        let prev_ok = track_number > 1
            && area
                .track(track_number - 1)
                .is_some_and(|p| p.end_frame() == tr.start_frame && tr.start_frame > 0);
        let next_ok = area
            .track(track_number + 1)
            .is_some_and(|n| n.start_frame == tr.end_frame() && tr.end_frame() < area.playtime_frames());
        (meta, tr.start_frame, tr.duration_frames, prev_ok, next_ok)
    };
    let channels = u8::try_from(meta.channels)
        .ok()
        .filter(|c| (1..=dsd2pcm::frames::MAX_CHANNELS).contains(c))
        .ok_or_else(|| Error::Unsupported(format!("{} SACD channels", meta.channels)))?;
    if duration_frames == 0 {
        return Err(Error::Unsupported(format!("SACD track {track_number} is empty")));
    }
    let _ = disc.enable_seek_index(slot, IndexOptions::default());
    let dsd_samples_per_frame = (FRAME_BYTES_PER_CHANNEL as u64) * 8;
    let total_samples = u64::from(duration_frames) * dsd_samples_per_frame;
    let track_info = TrackInfo {
        path: meta.path,
        title: meta.title,
        artist: meta.artist,
        container: Container::SacdIso,
        encoding: Encoding::Dsd { rate: DSD64 },
        channels: meta.channels,
        rate: DSD64,
        frames: total_samples,
        converted: false,
        bit_depth: Some(1),
        bit_rate_bps: u64::from(DSD64).checked_mul(u64::from(meta.channels)),
    };
    let mut stream = SacdDsdStream {
        disc,
        slot,
        cursor: None,
        dsd_info: DsdInfo::new(meta.channels, DSD64, total_samples),
        track_info,
        channels: usize::from(channels),
        track_start: start_frame,
        track_duration: duration_frames,
        has_prev,
        has_next,
        frames_left: u64::from(duration_frames),
        pending: Vec::new(),
        pending_off: 0,
        after: None,
        after_read: false,
    };
    stream.open_cursor(0, false)?;
    Ok(stream)
}

/// On-the-fly streaming reader for one SACD ISO track delivering MSB-first planar DSD64 bytes
/// (with DST decoded to DSD by `scarletbook`).
pub struct SacdDsdStream {
    disc: Disc<BufReader<File>>,
    slot: Slot,
    cursor: Option<TrackAudioCursor>,
    dsd_info: DsdInfo,
    track_info: TrackInfo,
    channels: usize,
    track_start: u32,
    track_duration: u32,
    has_prev: bool,
    has_next: bool,
    /// Remaining track DSD frames not yet pulled from `cursor`.
    frames_left: u64,
    /// Current decoded interleaved DSD frame (`channels * 4704` bytes).
    pending: Vec<u8>,
    /// Next byte-per-channel offset within `pending`.
    pending_off: usize,
    /// Cached first frame of the next contiguous track (FIR neighbour only).
    after: Option<Vec<u8>>,
    after_read: bool,
}

impl fmt::Debug for SacdDsdStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SacdDsdStream").field("info", &self.track_info).finish_non_exhaustive()
    }
}

impl SacdDsdStream {
    /// Raw DSD stream metadata (`converted: false`).
    pub fn track_info(&self) -> &TrackInfo {
        &self.track_info
    }

    fn next_dsd_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        match cursor.next_frame(self.disc.image_mut()) {
            Some(Ok(f)) => {
                let expected = FRAME_BYTES_PER_CHANNEL * self.channels;
                if f.data.len() != expected {
                    return Err(Error::Unsupported(format!(
                        "unexpected SACD frame size: got {} bytes, expected {expected}",
                        f.data.len()
                    )));
                }
                Ok(Some(f.data))
            }
            Some(Err(e)) => Err(Error::Unsupported(format!("SACD read error: {e}"))),
            None => Ok(None),
        }
    }

    fn open_cursor(&mut self, dsd_frame: u32, include_prev: bool) -> Result<Option<Vec<u8>>> {
        if let Some(mut old) = self.cursor.take() {
            self.disc.absorb_seek_checkpoints(&mut old);
        }
        self.pending.clear();
        self.pending_off = 0;
        self.after = None;
        self.after_read = false;
        if dsd_frame >= self.track_duration {
            self.frames_left = 0;
            return Ok(None);
        }
        let range_start = if include_prev {
            self.track_start.saturating_add(dsd_frame).saturating_sub(1)
        } else {
            self.track_start.saturating_add(dsd_frame)
        };
        let track_end = self.track_start.saturating_add(self.track_duration);
        let range_end = if self.has_next { track_end.saturating_add(1) } else { track_end };
        let cursor = self
            .disc
            .audio_cursor(self.slot, FrameSpan::Range(range_start, range_end), CursorOptions::new())
            .map_err(|e| Error::Unsupported(format!("cannot seek SACD track: {e}")))?;
        self.cursor = Some(cursor);
        self.frames_left = u64::from(self.track_duration - dsd_frame);
        if include_prev { self.next_dsd_frame() } else { Ok(None) }
    }

    fn read_planar(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> Result<usize> {
        let ch = self.channels;
        if out.len() < ch {
            return Err(Error::Unsupported(format!(
                "DSD output slice has {} channels, expected at least {ch}",
                out.len()
            )));
        }
        let limit = max_bytes.min(MAX_CHUNK);
        let mut appended = 0usize;
        while appended < limit {
            if self.pending_off * ch >= self.pending.len() {
                if self.frames_left == 0 {
                    break;
                }
                match self.next_dsd_frame()? {
                    Some(data) => {
                        self.pending = data;
                        self.pending_off = 0;
                        self.frames_left -= 1;
                    }
                    None => {
                        self.frames_left = 0;
                        break;
                    }
                }
            }
            let avail = (self.pending.len() / ch).saturating_sub(self.pending_off);
            let take = avail.min(limit - appended);
            for buf in out.iter_mut().take(ch) {
                buf.reserve(take);
            }
            let start = self.pending_off;
            for k in start..start + take {
                let base = k * ch;
                for (c, buf) in out.iter_mut().take(ch).enumerate() {
                    buf.push(self.pending[base + c]);
                }
            }
            self.pending_off += take;
            appended += take;
        }
        Ok(appended)
    }
}

impl DsdRead for SacdDsdStream {
    fn info(&self) -> DsdInfo {
        self.dsd_info
    }

    fn read_bytes(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> dsd2pcm::Result<usize> {
        self.read_planar(max_bytes, out).map_err(|e| dsd2pcm::Error::Io(std::io::Error::other(e)))
    }
}

impl DsdStream for SacdDsdStream {
    fn info(&self) -> &TrackInfo {
        &self.track_info
    }

    fn read_bytes(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> Result<usize> {
        self.read_planar(max_bytes, out)
    }

    fn seek_frame(&mut self, dsd_frame: u64) -> Result<Option<Vec<u8>>> {
        let clamped = u32::try_from(dsd_frame).unwrap_or(self.track_duration).min(self.track_duration);
        let include_prev = clamped < self.track_duration && (clamped > 0 || self.has_prev);
        self.open_cursor(clamped, include_prev)
    }

    fn leading_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        if !self.has_prev {
            return Ok(None);
        }
        self.open_cursor(0, true)
    }

    fn has_trailing_neighbour(&self) -> bool {
        self.has_next
    }

    fn trailing_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        if !self.has_next || self.frames_left > 0 {
            return Ok(None);
        }
        if !self.after_read {
            self.after = self.next_dsd_frame()?;
            self.after_read = true;
        }
        Ok(self.after.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_ref_round_trips() {
        let iso = Path::new("/music/album.iso");
        let r = format_track_path(iso, SacdArea::Stereo, 3);
        assert_eq!(parse_track_ref(&r), Some((iso.to_path_buf(), SacdArea::Stereo, 3)));
        let mc = format_track_path(iso, SacdArea::Multichannel, 12);
        assert_eq!(parse_track_ref(&mc), Some((iso.to_path_buf(), SacdArea::Multichannel, 12)));
    }

    #[test]
    fn track_ref_rejects_malformed() {
        assert_eq!(parse_track_ref(Path::new("album.iso")), None);
        assert_eq!(parse_track_ref(Path::new("#sacd:stereo:1")), None);
        assert_eq!(parse_track_ref(Path::new("a.iso#sacd:stereo:0")), None);
        assert_eq!(parse_track_ref(Path::new("a.iso#sacd:quad:1")), None);
        assert_eq!(parse_track_ref(Path::new("a.iso#sacd:stereo:x")), None);
    }

    #[test]
    fn is_iso_matches_extension_case_insensitively() {
        assert!(is_iso(Path::new("disc.iso")));
        assert!(is_iso(Path::new("/a/b/DISC.ISO")));
        assert!(!is_iso(Path::new("track.dsf")));
    }

    #[test]
    fn clean_text_strips_controls_and_trims() {
        assert_eq!(clean_text("  Hello\x1b[31m World\u{9b}  "), "Hello[31m World");
    }

    #[test]
    fn area_parse_and_display() {
        assert_eq!(SacdArea::parse("stereo"), Some(SacdArea::Stereo));
        assert_eq!(SacdArea::parse("MULTICHANNEL"), Some(SacdArea::Multichannel));
        assert_eq!(SacdArea::parse("other"), None);
        assert_eq!(SacdArea::Stereo.as_str(), "stereo");
        assert_eq!(SacdArea::Multichannel.as_str(), "multichannel");
    }
}
