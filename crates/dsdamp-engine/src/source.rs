//! Sources: files read by dsd2pcm and delivered as interleaved `f32` PCM.
//!
//! DSF and DFF (DSD64) are converted to 24-bit PCM at 88.2 kHz with dsd2pcm's precise filter,
//! a run of Super Audio CD-sized frames at a time with their neighbours, so the samples are
//! those of a whole-file conversion. DSD128 to DSD1024, and DSD of the 48 kHz family (to
//! 96 kHz), go through the temporary `highrate` module until dsd2pcm converts them. WAV and
//! FLAC are read as they are. Every source says in its [`TrackInfo`] whether it was converted,
//! so no front end can show converted audio as the original.

use crate::error::{Error, Result};
use crate::highrate::HighRateSource;
use dsd2pcm::frames::{Converter, FRAME_BYTES_PER_CHANNEL, PcmConfig, PcmOut, Run};
use dsd2pcm::io::{DsdRead, PcmRead};
use dsd2pcm::{Cutoff, Input, PcmRate};
use dsdamp_sink::Capture;
use dsdamp_sink::dsd::{self, BitOrder, DopPhase, DsdFormat};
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
            Encoding::Dsd { rate } => dsd_name(rate),
            Encoding::Pcm { rate } => format!("PCM {}", khz(rate)),
        };
        let mut s = format!("{}, {what}, {} ch", self.container, self.channels);
        if self.converted {
            s.push_str(&format!(", converted to PCM {}", khz(self.rate)));
        }
        s
    }
}

/// `DSD128`, `DSD128 (48 kHz family)` for multiples of 48 kHz, or `DSD at 2000000 Hz`.
pub fn dsd_name(rate: u32) -> String {
    if rate % 44_100 == 0 {
        format!("DSD{}", rate / 44_100)
    } else if rate % 48_000 == 0 {
        format!("DSD{} (48 kHz family)", rate / 48_000)
    } else {
        format!("DSD at {rate} Hz")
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

    /// Whether this delivers the whole of [`TrackInfo::path`]. When it does not, a renderer
    /// must play what [`Self::read`] returns and not hand the file itself to a device.
    fn whole_file(&self) -> bool {
        true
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

/// The least [`Tail`] leaves to play: a network speaker refuses an empty stream.
const MIN_TAIL: Duration = Duration::from_secs(1);

/// `frames` at `rate` as time.
pub(crate) fn time_of(frames: u64, rate: u32) -> Duration {
    Duration::from_secs_f64(frames as f64 / f64::from(rate.max(1)))
}

/// Moves `source` to `position` and returns the frame it is at. A source that can't seek
/// stays at its beginning.
pub(crate) fn skip_to(source: &mut dyn Source, position: Duration) -> Result<u64> {
    if position.is_zero() {
        return Ok(0);
    }
    let info = source.info();
    let frame = (position.as_secs_f64() * f64::from(info.rate)).round() as u64;
    let frame = frame.min(info.frames);
    match source.seek(frame) {
        Err(Error::Unsupported(_)) => Ok(0),
        landed => landed,
    }
}

/// The rest of a track from some position on, presented as a track of its own, for a device
/// that can only play a stream from its beginning.
#[derive(Debug)]
pub struct Tail {
    inner: Box<dyn Source>,
    info: TrackInfo,
    skipped: u64,
}

impl Tail {
    /// `inner` from `position` on, or from a little earlier when under a second is left.
    pub fn new(mut inner: Box<dyn Source>, position: Duration) -> Result<Tail> {
        let latest = inner.info().duration().saturating_sub(MIN_TAIL);
        let skipped = skip_to(inner.as_mut(), position.min(latest))?;
        let mut info = inner.info().clone();
        info.frames = info.frames.saturating_sub(skipped);
        Ok(Tail { inner, info, skipped })
    }

    /// How much of the track comes before this.
    pub fn skipped(&self) -> Duration {
        time_of(self.skipped, self.info.rate)
    }
}

impl Source for Tail {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<usize> {
        self.inner.read(out)
    }

    fn seek(&mut self, frame: u64) -> Result<u64> {
        Ok(self.inner.seek(frame.saturating_add(self.skipped))?.saturating_sub(self.skipped))
    }

    fn feed(&self) -> Option<std::sync::Arc<crate::readahead::FeedStats>> {
        self.inner.feed()
    }

    fn whole_file(&self) -> bool {
        self.skipped == 0 && self.inner.whole_file()
    }
}

/// A streaming, seekable source of raw MSB-first planar DSD bytes (one buffer per channel,
/// oldest sample in bit 7): DSF, DFF, or a track inside a SACD ISO (with DST decoded to DSD
/// on the fly).
pub trait DsdStream: Send + fmt::Debug {
    /// Stream metadata with `converted: false` and `rate` equal to the DSD bit rate.
    fn info(&self) -> &TrackInfo;
    /// Appends up to `max_bytes` MSB-first bytes per channel to `out[ch]`.
    /// Returns the number of bytes appended per channel; 0 means end of stream.
    fn read_bytes(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> Result<usize>;
    /// Seeks to `dsd_frame` (in 4,704-byte SACD frames). Returns the interleaved frame
    /// immediately preceding `dsd_frame` as optional FIR context for PCM conversion.
    fn seek_frame(&mut self, dsd_frame: u64) -> Result<Option<Vec<u8>>>;
    /// Reads the interleaved frame immediately preceding track frame 0, when a track sits
    /// contiguously after another track on the same disc (used for gapless PCM conversion).
    fn leading_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Whether a trailing neighbour frame may exist beyond the end of this track.
    fn has_trailing_neighbour(&self) -> bool {
        false
    }
    /// Reads the interleaved frame immediately following the last frame of this track, when
    /// it sits contiguously before another track on the same disc (never appended to
    /// [`Self::read_bytes`]).
    fn trailing_neighbour(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// Opens a DSF, DFF or SACD ISO track as a raw, streaming MSB-first planar DSD source.
///
/// For SACD ISOs, `scarletbook` decodes plain DSD or DST frames to DSD on the fly. No PCM
/// converter is constructed on this path.
pub fn open_dsd(path: &Path) -> Result<(TrackInfo, Box<dyn DsdStream>)> {
    if let Some((iso, area, track)) = crate::sacd::parse_track_ref(path) {
        let stream = crate::sacd::open_dsd_stream(&iso, area, track)?;
        let info = stream.track_info().clone();
        return Ok((info, Box::new(stream)));
    }
    if crate::sacd::is_iso(path) {
        let stream = crate::sacd::open_dsd_stream(path, crate::sacd::SacdArea::Stereo, 1)?;
        let info = stream.track_info().clone();
        return Ok((info, Box::new(stream)));
    }
    let container = sniff(path)?;
    let title =
        path.file_stem().map_or_else(|| path.display().to_string(), |s| s.to_string_lossy().into_owned());
    match dsd2pcm::open_input(path)? {
        Input::Dsd(r) => {
            let stream = FileDsdStream::new(r, path, title, container);
            let info = stream.info.clone();
            Ok((info, Box::new(stream)))
        }
        Input::Pcm(_) => Err(Error::Unsupported(format!("not a DSD source: {}", path.display()))),
    }
}

/// Streams raw MSB-first DSD from `stream` through `dsdamp_sink::dsd::pack` into `capture`
/// with no PCM conversion. Returns the total packed wire bytes written.
///
/// Any trailing partial driver container (for a DSF/DFF whose byte count is not a multiple
/// of `format.sample_bytes()`) is padded with the DSD idle byte (`0x69`).
pub fn pack_dsd(
    stream: &mut dyn DsdStream,
    format: DsdFormat,
    phase: &mut DopPhase,
    capture: &mut Capture,
) -> Result<u64> {
    let channels = usize::from(stream.info().channels);
    let group = format.sample_bytes();
    let mut chan = vec![Vec::new(); channels];
    let mut wire = Vec::new();
    let mut total = 0u64;
    let mut eof = false;
    loop {
        if !eof && chan[0].len() < FRAME_BYTES_PER_CHANNEL {
            let want = FRAME_BYTES_PER_CHANNEL - chan[0].len();
            if stream.read_bytes(want, &mut chan)? == 0 {
                eof = true;
            }
        }
        let avail = chan.iter().map(Vec::len).min().unwrap_or(0);
        let ready = if eof {
            if avail == 0 {
                break;
            }
            let rem = avail % group;
            if rem != 0 {
                let pad = group - rem;
                for buf in &mut chan {
                    buf.resize(buf.len() + pad, dsd2pcm::decimator::IDLE);
                }
                avail + pad
            } else {
                avail
            }
        } else {
            (avail / group) * group
        };
        if ready == 0 {
            continue;
        }
        let refs: Vec<&[u8]> = chan.iter().map(|b| &b[..ready]).collect();
        wire.clear();
        dsd::pack(format, BitOrder::MsbFirst, &refs, phase, &mut wire)?;
        capture.write(&wire);
        total += wire.len() as u64;
        for buf in &mut chan {
            buf.drain(..ready);
        }
    }
    Ok(total)
}

/// Opens a DSF, DFF, WAV, FLAC file or SACD ISO image (track 1 of the stereo area when given
/// a bare `.iso` path, or a specific track when given `<iso>#sacd:<area>:<track>`).
///
/// All DSD sources (DSF, DFF and SACD ISO) are raw [`DsdStream`]s converted by the same code;
/// there is no ISO-specific conversion path.
pub fn open(path: &Path) -> Result<Box<dyn Source>> {
    if crate::sacd::parse_track_ref(path).is_some() || crate::sacd::is_iso(path) {
        let (info, stream) = open_dsd(path)?;
        return convert_dsd(stream, info);
    }
    let container = sniff(path)?;
    let title =
        path.file_stem().map_or_else(|| path.display().to_string(), |s| s.to_string_lossy().into_owned());
    match dsd2pcm::open_input(path)? {
        Input::Dsd(r) => {
            let stream = FileDsdStream::new(r, path, title, container);
            let info = stream.info.clone();
            convert_dsd(Box::new(stream), info)
        }
        Input::Pcm(r) => Ok(Box::new(PcmSource::new(r, path, title, container))),
    }
}

/// The converting source for a DSD stream: dsd2pcm for DSD64, `highrate` for the rest.
fn convert_dsd(stream: Box<dyn DsdStream>, info: TrackInfo) -> Result<Box<dyn Source>> {
    if info.encoding == (Encoding::Dsd { rate: DSD64 }) {
        return Ok(Box::new(DsdSource::new(stream, info)?));
    }
    Ok(Box::new(HighRateSource::new(stream, info)?))
}

fn sniff(path: &Path) -> Result<Container> {
    crate::regular::check(path)?;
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

/// A file-backed DSF or DFF reader implementing [`DsdStream`].
struct FileDsdStream {
    reader: Box<dyn DsdRead + Send>,
    info: TrackInfo,
    channels: usize,
    leftover: Vec<Vec<u8>>,
    leftover_off: usize,
}

impl fmt::Debug for FileDsdStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileDsdStream").field("info", &self.info).finish_non_exhaustive()
    }
}

impl FileDsdStream {
    fn new(
        reader: Box<dyn DsdRead + Send>,
        path: &Path,
        title: String,
        container: Container,
    ) -> FileDsdStream {
        let d = reader.info();
        let channels = usize::from(d.channels);
        FileDsdStream {
            reader,
            info: TrackInfo {
                path: path.to_owned(),
                title,
                artist: None,
                container,
                encoding: Encoding::Dsd { rate: d.sample_rate },
                channels: d.channels,
                rate: d.sample_rate,
                frames: d.samples,
                converted: false,
                bit_depth: Some(1),
                bit_rate_bps: encoding_rate(d.sample_rate, d.channels, 1),
            },
            channels,
            leftover: vec![Vec::new(); channels],
            leftover_off: 0,
        }
    }

    fn drain_leftover(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> usize {
        let avail = self.leftover[0].len().saturating_sub(self.leftover_off);
        if avail == 0 {
            return 0;
        }
        let take = avail.min(max_bytes);
        let end = self.leftover_off + take;
        for (dst, src) in out.iter_mut().zip(&self.leftover) {
            dst.extend_from_slice(&src[self.leftover_off..end]);
        }
        self.leftover_off = end;
        if self.leftover_off >= self.leftover[0].len() {
            for buf in &mut self.leftover {
                buf.clear();
            }
            self.leftover_off = 0;
        }
        take
    }
}

impl DsdStream for FileDsdStream {
    fn info(&self) -> &TrackInfo {
        &self.info
    }

    fn read_bytes(&mut self, max_bytes: usize, out: &mut [Vec<u8>]) -> Result<usize> {
        let from_buf = self.drain_leftover(max_bytes, out);
        if from_buf > 0 {
            return Ok(from_buf);
        }
        Ok(self.reader.read_bytes(max_bytes, out)?)
    }

    fn seek_frame(&mut self, dsd_frame: u64) -> Result<Option<Vec<u8>>> {
        let reader = match dsd2pcm::open_input(&self.info.path)? {
            Input::Dsd(r) => r,
            Input::Pcm(_) => return Err(Error::Unsupported("source changed from DSD to PCM".to_owned())),
        };
        self.reader = reader;
        for buf in &mut self.leftover {
            buf.clear();
        }
        self.leftover_off = 0;
        if dsd_frame == 0 {
            return Ok(None);
        }
        let mut scratch = vec![Vec::new(); self.channels];
        let mut rem = (dsd_frame - 1) * FRAME_BYTES_PER_CHANNEL as u64;
        let mut eof = false;
        while rem > 0 && !eof {
            let want = usize::try_from(rem).unwrap_or(usize::MAX).min(FRAME_BYTES_PER_CHANNEL * 64);
            let got = self.reader.read_bytes(want, &mut scratch)?;
            if got == 0 {
                eof = true;
                break;
            }
            let take = got.min(usize::try_from(rem).unwrap_or(usize::MAX));
            for c in &mut scratch {
                c.drain(..take);
            }
            rem -= take as u64;
        }
        while !eof && scratch[0].len() < FRAME_BYTES_PER_CHANNEL {
            let want = FRAME_BYTES_PER_CHANNEL - scratch[0].len();
            if self.reader.read_bytes(want, &mut scratch)? == 0 {
                eof = true;
            }
        }
        let got = scratch[0].len().min(FRAME_BYTES_PER_CHANNEL);
        if got == 0 {
            return Ok(None);
        }
        let mut prev = vec![dsd2pcm::decimator::IDLE; FRAME_BYTES_PER_CHANNEL * self.channels];
        for (c, bytes) in scratch.iter_mut().enumerate() {
            for (k, b) in bytes.drain(..got).enumerate() {
                prev[k * self.channels + c] = b;
            }
        }
        if !scratch[0].is_empty() {
            self.leftover = scratch;
            self.leftover_off = 0;
        }
        Ok(Some(prev))
    }
}

/// DSD64 (DSF, DFF, or SACD ISO) converted to PCM at 88.2 kHz for PCM-only sinks.
struct DsdSource {
    reader: Box<dyn DsdStream>,
    conv: Converter,
    info: TrackInfo,
    channels: usize,
    /// Interleaved frames read but not converted yet.
    queue: VecDeque<Vec<u8>>,
    /// The last frame converted: the next run's left neighbour.
    prev: Option<Vec<u8>>,
    /// Optional frame immediately after this track (right FIR neighbour only).
    after: Option<Vec<u8>>,
    after_checked: bool,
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
    fn new(mut reader: Box<dyn DsdStream>, raw: TrackInfo) -> Result<DsdSource> {
        let channels = u8::try_from(raw.channels)
            .ok()
            .filter(|c| (1..=dsd2pcm::frames::MAX_CHANNELS).contains(c))
            .ok_or_else(|| Error::Unsupported(format!("{} DSD channels", raw.channels)))?;
        let rate = PcmRate::Hz88200;
        let conv = Converter::new(PcmConfig::new(rate, Cutoff::Standard, channels))?;
        let frames = dsd2pcm::decimator::output_len(raw.frames, rate);
        let prev = reader.leading_neighbour()?;
        Ok(DsdSource {
            reader,
            conv,
            info: TrackInfo {
                path: raw.path,
                title: raw.title,
                artist: raw.artist,
                container: raw.container,
                encoding: raw.encoding,
                channels: raw.channels,
                rate: rate.hz(),
                frames,
                converted: true,
                bit_depth: Some(1),
                bit_rate_bps: raw.bit_rate_bps,
            },
            channels: usize::from(channels),
            queue: VecDeque::new(),
            prev,
            after: None,
            after_checked: false,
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
                if self.reader.has_trailing_neighbour() && !self.after_checked {
                    self.after = self.reader.trailing_neighbour()?;
                    self.after_checked = true;
                }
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
        let dsd_frame = target / per_frame;
        let sub_frame = (target % per_frame) as usize;
        self.prev = self.reader.seek_frame(dsd_frame)?;
        self.after = None;
        self.after_checked = false;
        self.queue.clear();
        for c in &mut self.chan {
            c.clear();
        }
        self.eof = false;
        self.stash.clear();
        self.stash_off = 0;
        self.left = self.info.frames.saturating_sub(dsd_frame * per_frame);
        if sub_frame > 0 && self.left > 0 {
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
