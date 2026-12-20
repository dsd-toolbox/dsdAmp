//! Super Audio CD (SACD) ISO images read through `scarletbook`.
//!
//! Plain DSD and DST-compressed areas are decoded to DSD64 bytes by `scarletbook`, then
//! converted to 24-bit PCM at 88.2 kHz by `dsd2pcm` (the same path as DSF and DFF while this
//! engine delivers PCM). Contiguous tracks share their boundary frame as left/right FIR
//! neighbour so playback across track boundaries has no seam.

use crate::error::{Error, Result};
use crate::source::{Container, Encoding, Source, TrackInfo};
use dsd2pcm::frames::{Converter, FRAME_BYTES_PER_CHANNEL, PcmConfig, PcmOut, Run};
use dsd2pcm::{Cutoff, PcmRate};
use scarletbook::toc::{Area, Toc, Track};
use scarletbook::{CursorOptions, Disc, FrameSpan, IndexOptions, Slot, TrackAudioCursor};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// DSD64 sample rate (SACD always stores DSD64).
const DSD64: u32 = 2_822_400;
/// SACD frames per second.
const FRAMES_PER_SEC: f64 = 75.0;
/// Frames converted per call: about 0.1 s of audio.
const RUN_FRAMES: usize = 8;
/// Full scale of dsd2pcm's 24-bit output.
const I24_SCALE: f32 = 8_388_608.0;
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

/// Opens a track's decoded DSD bytes directly from `iso`, with DST already decoded to DSD by
/// `scarletbook`. Each returned frame holds `channels * 4704` interleaved DSD bytes.
pub fn open_track_dsd(
    iso: &Path,
    area_choice: SacdArea,
    track_number: u32,
) -> Result<(SacdTrackMeta, Vec<Vec<u8>>)> {
    let mut disc = open_disc(iso)?;
    let slot = area_choice.slot();
    let area = find_area(disc.toc(), area_choice)?;
    let tr = area
        .track(track_number)
        .ok_or_else(|| Error::Unsupported(format!("SACD track {track_number} not found")))?;
    let meta = track_meta(iso, disc.toc(), area, area_choice, tr);
    let mut iter = disc
        .track_audio(slot, track_number)
        .map_err(|e| Error::Unsupported(format!("cannot read SACD track {track_number}: {e}")))?;
    let mut frames = Vec::new();
    for item in &mut iter {
        let frame =
            item.map_err(|e| Error::Unsupported(format!("SACD read error on track {track_number}: {e}")))?;
        frames.push(frame.data);
    }
    Ok((meta, frames))
}

/// Opens one track of a SACD ISO for playback as interleaved `f32` PCM at 88.2 kHz.
pub(crate) fn open_track(iso: &Path, area_choice: SacdArea, track_number: u32) -> Result<Box<dyn Source>> {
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
    let rate = PcmRate::Hz88200;
    let conv = Converter::new(PcmConfig::new(rate, Cutoff::Standard, channels))?;
    let per_frame = conv.samples_per_frame() as u64;
    let total_pcm_frames = u64::from(duration_frames) * per_frame;
    let dsd_samples_per_frame = (FRAME_BYTES_PER_CHANNEL as u64) * 8;
    debug_assert_eq!(
        dsd2pcm::decimator::output_len(u64::from(duration_frames) * dsd_samples_per_frame, rate),
        total_pcm_frames
    );
    let info = TrackInfo {
        path: meta.path,
        title: meta.title,
        artist: meta.artist,
        container: Container::SacdIso,
        encoding: Encoding::Dsd { rate: DSD64 },
        channels: meta.channels,
        rate: rate.hz(),
        frames: total_pcm_frames,
        converted: true,
        bit_depth: Some(1),
        bit_rate_bps: u64::from(DSD64).checked_mul(u64::from(meta.channels)),
    };
    let mut src = SacdSource {
        disc,
        slot,
        cursor: None,
        conv,
        info,
        channels: usize::from(channels),
        track_start: start_frame,
        track_duration: duration_frames,
        has_prev,
        has_next,
        queue: VecDeque::new(),
        prev: None,
        after: None,
        pcm: Vec::new(),
        frames_left: u64::from(duration_frames),
        left: total_pcm_frames,
        eof: false,
        stash: Vec::new(),
        stash_off: 0,
    };
    src.reset_cursor(0)?;
    Ok(Box::new(src))
}

/// One track from a SACD ISO, decoded from DST (if needed) by `scarletbook` and converted to
/// PCM at 88.2 kHz by `dsd2pcm`, borrowing adjacent frames on contiguous tracks for gapless
/// conversion across track boundaries.
struct SacdSource {
    disc: Disc<BufReader<File>>,
    slot: Slot,
    cursor: Option<TrackAudioCursor>,
    conv: Converter,
    info: TrackInfo,
    channels: usize,
    track_start: u32,
    track_duration: u32,
    has_prev: bool,
    has_next: bool,
    /// Decoded DSD frames belonging to this track, queued for conversion.
    queue: VecDeque<Vec<u8>>,
    /// Frame immediately before the next conversion run (left FIR neighbour).
    prev: Option<Vec<u8>>,
    /// Frame immediately after this track's last frame (right FIR neighbour only).
    after: Option<Vec<u8>>,
    /// Reusable converter output buffer.
    pcm: Vec<i32>,
    /// This track's remaining DSD frames not yet read from `cursor`.
    frames_left: u64,
    /// Remaining PCM frames to deliver.
    left: u64,
    /// No more DSD frames remain to read (for this track and any trailing neighbour).
    eof: bool,
    /// Leftover interleaved PCM frames after a sub-frame seek.
    stash: Vec<f32>,
    stash_off: usize,
}

impl fmt::Debug for SacdSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SacdSource").field("info", &self.info).finish_non_exhaustive()
    }
}

impl SacdSource {
    fn next_dsd_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(cursor) = self.cursor.as_mut() else {
            return Ok(None);
        };
        let frame = cursor.next_frame(self.disc.image_mut());
        match frame {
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

    fn reset_cursor(&mut self, dsd_frame: u32) -> Result<()> {
        if let Some(mut old) = self.cursor.take() {
            self.disc.absorb_seek_checkpoints(&mut old);
        }
        self.queue.clear();
        self.prev = None;
        self.after = None;
        self.stash.clear();
        self.stash_off = 0;
        let per_frame = self.conv.samples_per_frame() as u64;
        if dsd_frame >= self.track_duration {
            self.frames_left = 0;
            self.left = 0;
            self.eof = true;
            return Ok(());
        }
        let need_prev = dsd_frame > 0 || self.has_prev;
        let range_start = if need_prev {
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
        self.left = self.info.frames.saturating_sub(u64::from(dsd_frame) * per_frame);
        self.eof = false;
        if need_prev {
            self.prev = self.next_dsd_frame()?;
        }
        Ok(())
    }

    fn fill_queue(&mut self) -> Result<()> {
        while !self.eof && self.queue.len() <= RUN_FRAMES {
            if self.frames_left > 0 {
                match self.next_dsd_frame()? {
                    Some(data) => {
                        self.queue.push_back(data);
                        self.frames_left -= 1;
                    }
                    None => {
                        self.eof = true;
                        break;
                    }
                }
            } else {
                if self.has_next {
                    self.after = self.next_dsd_frame()?;
                }
                self.eof = true;
                break;
            }
        }
        Ok(())
    }
}

impl Source for SacdSource {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        if self.stash_off < self.stash.len() {
            let slice = &self.stash[self.stash_off..];
            let frames = slice.len() / self.channels;
            out.extend_from_slice(slice);
            self.stash.clear();
            self.stash_off = 0;
            return Ok(frames);
        }
        self.fill_queue()?;
        if self.queue.is_empty() || self.left == 0 {
            return Ok(0);
        }
        let n = self.queue.len().min(RUN_FRAMES);
        let per_frame = self.conv.samples_per_frame();
        self.pcm.resize(n * per_frame * self.channels, 0);
        {
            let run: Vec<&[u8]> = self.queue.iter().take(n).map(Vec::as_slice).collect();
            let right = self.queue.get(n).or(self.after.as_ref()).map(Vec::as_slice);
            let run = Run::new(&run[..]).with_before(self.prev.as_deref()).with_after(right);
            self.conv.convert(run, PcmOut::I32(&mut self.pcm), None)?;
        }
        for _ in 0..n {
            self.prev = self.queue.pop_front();
        }
        let frames = ((n * per_frame) as u64).min(self.left);
        self.left -= frames;
        let samples = usize::try_from(frames).unwrap_or(usize::MAX) * self.channels;
        out.extend(self.pcm[..samples].iter().map(|&v| v as f32 / I24_SCALE));
        Ok(samples / self.channels)
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        let target = frame.min(self.info.frames);
        let per_frame = self.conv.samples_per_frame() as u64;
        let dsd_frame = u32::try_from(target / per_frame).unwrap_or(self.track_duration);
        let sub_frame = (target % per_frame) as usize;
        self.reset_cursor(dsd_frame)?;
        if sub_frame > 0 && dsd_frame < self.track_duration {
            let mut tmp = Vec::new();
            let got = self.read(&mut tmp)?;
            let skip_samples = sub_frame.min(got) * self.channels;
            if skip_samples < tmp.len() {
                self.stash = tmp;
                self.stash_off = skip_samples;
            }
        }
        Ok(target)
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
