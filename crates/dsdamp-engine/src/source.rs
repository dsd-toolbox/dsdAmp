//! Sources: files read by dsd2pcm and delivered as interleaved `f32` PCM.
//!
//! DSF and DFF (DSD64) are converted to 24-bit PCM at 88.2 kHz with dsd2pcm's precise filter,
//! a run of Super Audio CD-sized frames at a time with their neighbours, so the samples are
//! those of a whole-file conversion. WAV and FLAC are read as they are. Every source says in
//! its [`TrackInfo`] whether it was converted, so no front end can show converted audio as
//! the original.

use crate::error::{Error, Result};
use dsd2pcm::frames::{Converter, FRAME_BYTES_PER_CHANNEL, PcmConfig, PcmOut, Run};
use dsd2pcm::io::{DsdRead, PcmRead};
use dsd2pcm::{Cutoff, Input, PcmRate};
use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The DSD64 rate: the only DSD rate dsd2pcm 0.2 converts.
const DSD64: u32 = 2_822_400;
/// Frames converted per call: about 0.1 s of audio.
const RUN_FRAMES: usize = 8;
/// PCM frames read per call from a WAV or FLAC file.
const PCM_CHUNK: usize = 4096;
/// Full scale of dsd2pcm's 24-bit output.
const I24_SCALE: f32 = 8_388_608.0;

/// The file format of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Container {
    /// DSD Stream File.
    Dsf,
    /// DSDIFF.
    Dff,
    /// RIFF WAVE.
    Wav,
    /// FLAC.
    Flac,
    /// Super Audio CD ISO image.
    SacdIso,
}

impl fmt::Display for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Container::Dsf => "DSF",
            Container::Dff => "DFF",
            Container::Wav => "WAV",
            Container::Flac => "FLAC",
            Container::SacdIso => "SACD ISO",
        })
    }
}

/// What the file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Encoding {
    /// One-bit DSD at `rate` samples per second per channel.
    Dsd {
        /// Samples per second per channel.
        rate: u32,
    },
    /// PCM at `rate` frames per second.
    Pcm {
        /// Frames per second.
        rate: u32,
    },
}

/// What a source is and what it delivers.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TrackInfo {
    /// The file.
    pub path: PathBuf,
    /// A title for display: the file name without its extension, or TOC title for SACD ISO.
    pub title: String,
    /// Artist or performer from container metadata, when available (for example SACD TOC).
    pub artist: Option<String>,
    /// The file format.
    pub container: Container,
    /// What the file holds.
    pub encoding: Encoding,
    /// Channels delivered.
    pub channels: u16,
    /// PCM frames per second delivered.
    pub rate: u32,
    /// PCM frames delivered in all.
    pub frames: u64,
    /// Whether the delivered PCM was converted from DSD (never bit-perfect).
    pub converted: bool,
    /// Bits per sample the file declares. `Some(1)` for DSD. `None` when the header cannot say.
    pub bit_depth: Option<u16>,
    /// Uncompressed bits per second: sample rate × channels × [`Self::bit_depth`]. DSD uses the
    /// DSD rate. `None` when the depth is unknown.
    pub bit_rate_bps: Option<u64>,
}

impl TrackInfo {
    /// The playing time.
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames as f64 / f64::from(self.rate.max(1)))
    }

    /// One line for display, for example `DSF, DSD64, 2 ch, converted to PCM 88.2 kHz`.
    pub fn describe(&self) -> String {
        let what = match self.encoding {
            Encoding::Dsd { rate } => format!("DSD{}", rate / 44_100),
            Encoding::Pcm { rate } => format!("PCM {}", khz(rate)),
        };
        let mut s = format!("{}, {what}, {} ch", self.container, self.channels);
        if self.converted {
            s.push_str(&format!(", converted to PCM {}", khz(self.rate)));
        }
        s
    }
}

/// `88.2 kHz`, `48 kHz`, or `44101 Hz` for rates that are not multiples of 100 Hz.
pub fn khz(rate: u32) -> String {
    let k = f64::from(rate) / 1000.0;
    if rate % 1000 == 0 {
        format!("{k:.0} kHz")
    } else if rate % 100 == 0 {
        format!("{k:.1} kHz")
    } else {
        format!("{rate} Hz")
    }
}

/// A track being read: interleaved `f32` PCM, full scale at +-1.0.
pub trait Source: Send + fmt::Debug {
    /// What the source is and delivers.
    fn info(&self) -> &TrackInfo;
    /// Appends interleaved frames to `out` and returns how many; 0 at the end.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize>;
    /// Moves the read position to `frame` (clamped to [`TrackInfo::frames`]) and returns the
    /// frame landed on.
    fn seek(&mut self, frame: u64) -> Result<u64> {
        let _ = frame;
        Err(Error::Unsupported("source does not support seeking".to_owned()))
    }

    /// Read-ahead counters, when a reader thread is filling this source.
    fn feed(&self) -> Option<std::sync::Arc<crate::readahead::FeedStats>> {
        None
    }
}

/// A source with its first frames already decoded: opening the file, the DSD-to-PCM
/// filters and the first reads happen before playback asks for it.
#[derive(Debug)]
pub struct Prerolled {
    inner: Box<dyn Source>,
    ready: Vec<f32>,
    frames: usize,
}

impl Prerolled {
    /// Reads at least `frames` frames of `inner` ahead (less at its end).
    pub fn new(mut inner: Box<dyn Source>, frames: usize) -> Result<Prerolled> {
        let mut ready = Vec::new();
        let mut got = 0;
        while got < frames {
            let n = inner.read(&mut ready)?;
            if n == 0 {
                break;
            }
            got += n;
        }
        Ok(Prerolled { inner, ready, frames: got })
    }

    /// Frames decoded ahead and not yet handed out.
    pub fn ready_frames(&self) -> usize {
        self.frames
    }
}

impl Source for Prerolled {
    fn info(&self) -> &TrackInfo {
        self.inner.info()
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        if self.frames > 0 {
            out.append(&mut self.ready);
            return Ok(std::mem::take(&mut self.frames));
        }
        self.inner.read(out)
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        self.ready.clear();
        self.frames = 0;
        self.inner.seek(frame)
    }

    fn feed(&self) -> Option<std::sync::Arc<crate::readahead::FeedStats>> {
        self.inner.feed()
    }
}

/// Opens a DSF, DFF, WAV, FLAC file or SACD ISO image (track 1 of the stereo area when given
/// a bare `.iso` path, or a specific track when given `<iso>#sacd:<area>:<track>`).
pub fn open(path: &Path) -> Result<Box<dyn Source>> {
    if let Some((iso, area, track)) = crate::sacd::parse_track_ref(path) {
        return crate::sacd::open_track(&iso, area, track);
    }
    if crate::sacd::is_iso(path) {
        return crate::sacd::open_track(path, crate::sacd::SacdArea::Stereo, 1);
    }
    let container = sniff(path)?;
    let title =
        path.file_stem().map_or_else(|| path.display().to_string(), |s| s.to_string_lossy().into_owned());
    match dsd2pcm::open_input(path)? {
        Input::Dsd(r) => Ok(Box::new(DsdSource::new(r, path, title, container)?)),
        Input::Pcm(r) => Ok(Box::new(PcmSource::new(r, path, title, container))),
    }
}

fn sniff(path: &Path) -> Result<Container> {
    let mut magic = [0u8; 4];
    File::open(path)?.read_exact(&mut magic).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::Unsupported("not a DSF, DFF, WAV or FLAC file (too short)".to_owned())
        } else {
            Error::Io(e)
        }
    })?;
    Ok(match &magic {
        b"DSD " => Container::Dsf,
        b"FRM8" => Container::Dff,
        b"RIFF" => Container::Wav,
        _ => Container::Flac,
    })
}

fn encoding_rate(rate: u32, channels: u16, depth: u16) -> Option<u64> {
    u64::from(rate).checked_mul(u64::from(channels))?.checked_mul(u64::from(depth))
}

/// Bits the WAV or FLAC header declares. A second open of the concrete reader: `open_input`
/// boxes the trait and does not expose the depth.
fn header_depth(path: &Path, container: Container) -> Option<u16> {
    let file = File::open(path).ok()?;
    match container {
        Container::Wav => wav_depth(file),
        Container::Flac => flac_depth(file),
        Container::Dsf | Container::Dff | Container::SacdIso => None,
    }
}

fn wav_depth(file: File) -> Option<u16> {
    let reader = dsd2pcm::wav::WavReader::new(file).ok()?;
    match reader.format() {
        dsd2pcm::wav::WavFormat::I16 => Some(16),
        dsd2pcm::wav::WavFormat::I24 => Some(24),
        dsd2pcm::wav::WavFormat::I32 | dsd2pcm::wav::WavFormat::F32 => Some(32),
        dsd2pcm::wav::WavFormat::F64 => Some(64),
        _ => None,
    }
}

fn flac_depth(file: File) -> Option<u16> {
    let reader = dsd2pcm::flac::FlacReader::new(file).ok()?;
    u16::try_from(reader.bits_per_sample()).ok()
}

/// DSD64 converted to PCM at 88.2 kHz.
struct DsdSource {
    reader: Box<dyn DsdRead + Send>,
    conv: Converter,
    info: TrackInfo,
    channels: usize,
    /// Interleaved frames read but not converted yet.
    queue: VecDeque<Vec<u8>>,
    /// The last frame converted: the next run's left neighbour.
    prev: Option<Vec<u8>>,
    /// Per-channel read buffers.
    chan: Vec<Vec<u8>>,
    /// Converter output.
    pcm: Vec<i32>,
    eof: bool,
    /// Frames still to deliver (the last frame is padded).
    left: u64,
    /// Interleaved leftover PCM frames after a sub-frame seek.
    stash: Vec<f32>,
    stash_off: usize,
}

impl fmt::Debug for DsdSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DsdSource").field("info", &self.info).finish_non_exhaustive()
    }
}

impl DsdSource {
    fn new(
        reader: Box<dyn DsdRead + Send>,
        path: &Path,
        title: String,
        container: Container,
    ) -> Result<DsdSource> {
        let d = reader.info();
        if d.sample_rate != DSD64 {
            return Err(Error::Unsupported(format!(
                "DSD{} (this build converts DSD64 only; higher rates need a newer dsd2pcm)",
                d.sample_rate / 44_100
            )));
        }
        let channels = u8::try_from(d.channels)
            .ok()
            .filter(|c| (1..=dsd2pcm::frames::MAX_CHANNELS).contains(c))
            .ok_or_else(|| Error::Unsupported(format!("{} DSD channels", d.channels)))?;
        let rate = PcmRate::Hz88200;
        let conv = Converter::new(PcmConfig::new(rate, Cutoff::Standard, channels))?;
        let frames = dsd2pcm::decimator::output_len(d.samples, rate);
        Ok(DsdSource {
            reader,
            conv,
            info: TrackInfo {
                path: path.to_owned(),
                title,
                artist: None,
                container,
                encoding: Encoding::Dsd { rate: d.sample_rate },
                channels: d.channels,
                rate: rate.hz(),
                frames,
                converted: true,
                bit_depth: Some(1),
                bit_rate_bps: encoding_rate(d.sample_rate, d.channels, 1),
            },
            channels: usize::from(channels),
            queue: VecDeque::new(),
            prev: None,
            chan: vec![Vec::new(); usize::from(channels)],
            pcm: Vec::new(),
            eof: false,
            left: frames,
            stash: Vec::new(),
            stash_off: 0,
        })
    }

    /// Reads one frame (padded with the idle pattern at the end) into the queue. The reader
    /// may return more than asked; the rest waits in `chan` for the next frame.
    fn read_frame(&mut self) -> Result<()> {
        while !self.eof && self.chan[0].len() < FRAME_BYTES_PER_CHANNEL {
            let want = FRAME_BYTES_PER_CHANNEL - self.chan[0].len();
            if self.reader.read_bytes(want, &mut self.chan)? == 0 {
                self.eof = true;
            }
        }
        let got = self.chan[0].len().min(FRAME_BYTES_PER_CHANNEL);
        if got == 0 {
            return Ok(());
        }
        let mut frame = vec![dsd2pcm::decimator::IDLE; FRAME_BYTES_PER_CHANNEL * self.channels];
        for (c, bytes) in self.chan.iter_mut().enumerate() {
            for (k, b) in bytes.drain(..got).enumerate() {
                frame[k * self.channels + c] = b;
            }
        }
        self.queue.push_back(frame);
        Ok(())
    }
}

impl Source for DsdSource {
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
        // Keep one frame beyond the run as its right neighbour.
        while self.queue.len() <= RUN_FRAMES && !(self.eof && self.chan[0].is_empty()) {
            self.read_frame()?;
        }
        if self.queue.is_empty() || self.left == 0 {
            return Ok(0);
        }
        let n = if self.eof { self.queue.len().min(RUN_FRAMES) } else { RUN_FRAMES };
        let per_frame = self.conv.samples_per_frame();
        self.pcm.resize(n * per_frame * self.channels, 0);
        {
            let run: Vec<&[u8]> = self.queue.iter().take(n).map(Vec::as_slice).collect();
            let run = Run::new(&run[..])
                .with_before(self.prev.as_deref())
                .with_after(self.queue.get(n).map(Vec::as_slice));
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
        let reader = match dsd2pcm::open_input(&self.info.path)? {
            Input::Dsd(r) => r,
            Input::Pcm(_) => return Err(Error::Unsupported("source changed from DSD to PCM".to_owned())),
        };
        self.reader = reader;
        self.queue.clear();
        self.prev = None;
        for c in &mut self.chan {
            c.clear();
        }
        self.eof = false;
        self.stash.clear();
        self.stash_off = 0;

        let per_frame = self.conv.samples_per_frame() as u64;
        let dsd_frame = target / per_frame;
        let sub_frame = (target % per_frame) as usize;
        if dsd_frame > 0 {
            let skip_bytes = (dsd_frame - 1) * FRAME_BYTES_PER_CHANNEL as u64;
            let mut rem = skip_bytes;
            while rem > 0 && !self.eof {
                let want = usize::try_from(rem).unwrap_or(usize::MAX).min(FRAME_BYTES_PER_CHANNEL * 64);
                let got = self.reader.read_bytes(want, &mut self.chan)?;
                if got == 0 {
                    self.eof = true;
                    break;
                }
                let take = got.min(usize::try_from(rem).unwrap_or(usize::MAX));
                for c in &mut self.chan {
                    c.drain(..take);
                }
                rem -= take as u64;
            }
            self.read_frame()?;
            self.prev = self.queue.pop_front();
        }
        self.left = self.info.frames.saturating_sub(dsd_frame * per_frame);
        if sub_frame > 0 {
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

/// WAV or FLAC, as it is.
struct PcmSource {
    reader: Box<dyn PcmRead + Send>,
    info: TrackInfo,
    chan: Vec<Vec<f64>>,
    pos: u64,
    stash: Vec<f32>,
    stash_off: usize,
}

impl fmt::Debug for PcmSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcmSource").field("info", &self.info).finish_non_exhaustive()
    }
}

impl PcmSource {
    fn new(reader: Box<dyn PcmRead + Send>, path: &Path, title: String, container: Container) -> PcmSource {
        let p = reader.info();
        let depth = header_depth(path, container);
        PcmSource {
            chan: vec![Vec::new(); usize::from(p.channels)],
            reader,
            info: TrackInfo {
                path: path.to_owned(),
                title,
                artist: None,
                container,
                encoding: Encoding::Pcm { rate: p.sample_rate },
                channels: p.channels,
                rate: p.sample_rate,
                frames: p.frames,
                converted: false,
                bit_depth: depth,
                bit_rate_bps: depth.and_then(|bits| encoding_rate(p.sample_rate, p.channels, bits)),
            },
            pos: 0,
            stash: Vec::new(),
            stash_off: 0,
        }
    }
}

impl Source for PcmSource {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        let left = self.info.frames.saturating_sub(self.pos);
        if left == 0 {
            self.stash.clear();
            self.stash_off = 0;
            return Ok(0);
        }
        let max = usize::try_from(left).unwrap_or(usize::MAX);
        let ch = self.chan.len().max(1);
        if self.stash_off < self.stash.len() {
            let avail = (self.stash.len() - self.stash_off) / ch;
            let frames = avail.min(max);
            let end = self.stash_off + frames * ch;
            out.extend_from_slice(&self.stash[self.stash_off..end]);
            self.stash_off = end;
            if self.stash_off >= self.stash.len() || frames == max {
                self.stash.clear();
                self.stash_off = 0;
            }
            self.pos += frames as u64;
            return Ok(frames);
        }
        for c in &mut self.chan {
            c.clear();
        }
        let want = max.min(PCM_CHUNK);
        let n = self.reader.read_frames(want, &mut self.chan)?.min(want);
        out.reserve(n * ch);
        for i in 0..n {
            out.extend(self.chan.iter().map(|c| c.get(i).copied().unwrap_or(0.0) as f32));
        }
        self.pos += n as u64;
        Ok(n)
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        let target = frame.min(self.info.frames);
        let ch = self.chan.len().max(1);
        if target < self.pos {
            let reader = match dsd2pcm::open_input(&self.info.path)? {
                Input::Pcm(r) => r,
                Input::Dsd(_) => return Err(Error::Unsupported("source changed from PCM to DSD".to_owned())),
            };
            self.reader = reader;
            self.pos = 0;
            self.stash.clear();
            self.stash_off = 0;
        }
        let mut skip = target - self.pos;
        if skip > 0 && self.stash_off < self.stash.len() {
            let avail = (self.stash.len() - self.stash_off) / ch;
            let drop = usize::try_from(skip).unwrap_or(usize::MAX).min(avail);
            self.stash_off += drop * ch;
            self.pos += drop as u64;
            skip -= drop as u64;
            if self.stash_off >= self.stash.len() {
                self.stash.clear();
                self.stash_off = 0;
            }
        }
        while skip > 0 {
            for c in &mut self.chan {
                c.clear();
            }
            let want = usize::try_from(skip).unwrap_or(usize::MAX).min(PCM_CHUNK);
            let n = self.reader.read_frames(want, &mut self.chan)?;
            if n == 0 {
                break;
            }
            if (n as u64) <= skip {
                self.pos += n as u64;
                skip -= n as u64;
            } else {
                let drop = skip as usize;
                self.pos += skip;
                let left = usize::try_from(self.info.frames.saturating_sub(self.pos)).unwrap_or(usize::MAX);
                let end = n.min(drop.saturating_add(left));
                self.stash.clear();
                self.stash.reserve((end - drop) * ch);
                for i in drop..end {
                    self.stash.extend(self.chan.iter().map(|c| c.get(i).copied().unwrap_or(0.0) as f32));
                }
                self.stash_off = 0;
                skip = 0;
            }
        }
        Ok(self.pos)
    }
}
