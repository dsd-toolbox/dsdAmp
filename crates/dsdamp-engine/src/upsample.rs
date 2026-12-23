//! Opt-in conversion to DSD through the published `dsd-upsample` 0.2.0 crate.
//!
//! Playback does not call this. Each channel runs on its own thread, because the
//! published [`dsd_upsample::Stream`] ignores `Options::threads` and allocates on
//! every push. The sink thread never converts. One mono stream per channel gives the
//! same bytes as one multi-channel stream, with two exceptions, which run as one stream
//! on one thread: dither, whose generator is seeded by the channel's index, and a room
//! filter whose channels peak at different times, because a mono stream would remove
//! each channel's own delay instead of the common one.
//!
//! What is converted how is a [`ConversionProfile`]. A volume of 0 dB does not add gain;
//! the profile's gain stays, by default the library's −6 dB. A negative volume attenuates
//! before the modulator, down to the engine floor of −80 dB.
//!
//! The consumer counts the DSD bytes and drops them. That stands in for a DAC.
//! A real DAC adds bit order, channel mapping and the USB path. This is not a
//! real-time claim: the published stream still allocates, and a DSD1024 run that
//! keeps up on a reference machine is still open. A seek drops the stream and
//! starts a new one from the new position. `dsd-upsample` 0.2.0 has no reset.

use crate::error::{Error, Result};
use crate::player::{VOLUME_MAX_DB, VOLUME_MIN_DB};
use crate::profile::{ConversionProfile, DEFAULT_PROFILE_GAIN_DB};
use crate::room::RoomFilter;
use dsd_upsample::modulator::Counters;
use dsd_upsample::{InputFormat, Options, Room, Stream};
use dsd2pcm::Input;
use dsd2pcm::io::{DsdRead, PcmRead};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How many frames (PCM) or bytes (DSD) one push carries.
const CHUNK: usize = 2048;
/// Chunks waiting on a conversion thread before the reader blocks.
const QUEUE: usize = 2;
/// Slack for the first chunk, so process start is not an underrun.
const FIRST_SLACK: Duration = Duration::from_secs(1);
/// Lowest gain dsd-upsample takes, in decibels.
const LIBRARY_GAIN_MIN_DB: f64 = -120.0;
/// The rate of the PCM that dsd-upsample makes from DSD input, in Hz.
const DSD_FRONT_RATE: u32 = 352_800;

/// DSD output rates this conversion offers. DSD64 output is not one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DsdRate {
    /// 5.6448 MHz.
    Dsd128,
    /// 11.2896 MHz.
    Dsd256,
    /// 22.5792 MHz.
    Dsd512,
    /// 45.1584 MHz.
    Dsd1024,
}

impl DsdRate {
    /// Every rate, lowest first.
    pub const ALL: [DsdRate; 4] = [DsdRate::Dsd128, DsdRate::Dsd256, DsdRate::Dsd512, DsdRate::Dsd1024];

    /// `128`, `256`, `512` or `1024`.
    pub fn multiplier(self) -> u32 {
        match self {
            DsdRate::Dsd128 => 128,
            DsdRate::Dsd256 => 256,
            DsdRate::Dsd512 => 512,
            DsdRate::Dsd1024 => 1024,
        }
    }

    /// Output sample rate in Hz (`44_100 × `[`Self::multiplier`]).
    pub fn hz(self) -> u32 {
        44_100 * self.multiplier()
    }

    /// `Some` for 128, 256, 512 and 1024.
    pub fn from_multiplier(mult: u32) -> Option<DsdRate> {
        match mult {
            128 => Some(DsdRate::Dsd128),
            256 => Some(DsdRate::Dsd256),
            512 => Some(DsdRate::Dsd512),
            1024 => Some(DsdRate::Dsd1024),
            _ => None,
        }
    }
}

impl std::fmt::Display for DsdRate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DSD{}", self.multiplier())
    }
}

/// What a conversion counted. The bytes themselves were dropped.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ConvertStats {
    /// The requested DSD rate.
    pub rate: DsdRate,
    /// Output sample rate in Hz.
    pub out_rate_hz: u32,
    /// Channels converted.
    pub channels: u16,
    /// DSD bytes produced, summed over channels, then dropped.
    pub bytes: u64,
    /// Chunks whose wait ran longer than the audio they hold.
    /// The first chunk may take up to one second.
    pub underruns: u64,
    /// Samples limited before the modulator, summed over channels. The signal was louder than
    /// the profile's input limit.
    pub limited: u64,
    /// Samples in which the modulator clipped its own state, summed over channels.
    pub clipped: u64,
    /// Modulator restarts after lasting overload, summed over channels.
    pub resets: u64,
    /// The gain of the room filter, when there was one.
    pub room: Option<RoomHeadroom>,
}

/// What a room filter's gain asks of a profile.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct RoomHeadroom {
    /// The filter's largest gain at any frequency, in decibels.
    pub peak_gain_db: f64,
    /// The [`ConversionProfile::gain_db`] that leaves a filtered signal the headroom the
    /// profile's own gain leaves without the filter. The profile's own when the filter does not
    /// amplify, and never below what a profile takes.
    pub suggested_gain_db: f64,
}

impl RoomHeadroom {
    fn new(peak_gain_db: f64, profile: &ConversionProfile) -> RoomHeadroom {
        let suggested = profile.gain_db - peak_gain_db.max(0.0);
        RoomHeadroom { peak_gain_db, suggested_gain_db: suggested.max(crate::profile::GAIN_MIN_DB) }
    }
}

/// Library gain for an engine volume at the default profile's gain, in dB.
///
/// A non-finite volume, or one at or above 0 dB, leaves [`dsd_upsample::DEFAULT_GAIN_DB`].
/// The engine does not boost past the library's start-up cap. A negative
/// volume is added to that cap and clamped at [`VOLUME_MIN_DB`].
pub fn modulator_gain_db(volume_db: f64) -> f64 {
    attenuated(DEFAULT_PROFILE_GAIN_DB, volume_db)
}

/// `gain_db` turned down by a volume. The volume never turns it up.
fn attenuated(gain_db: f64, volume_db: f64) -> f64 {
    let floor = f64::from(VOLUME_MIN_DB);
    if !volume_db.is_finite() || volume_db >= f64::from(VOLUME_MAX_DB) {
        gain_db
    } else {
        (gain_db + volume_db.max(floor)).max(LIBRARY_GAIN_MIN_DB)
    }
}

/// Whether a chunk missed its audio deadline.
///
/// `primed` is false for the first chunk, which may take up to one second.
/// Later chunks are late when `waited` is longer than `audio`. An empty chunk
/// is not late.
pub fn chunk_is_late(waited: Duration, audio: Duration, primed: bool) -> bool {
    if audio.is_zero() {
        return false;
    }
    let limit = if primed { audio } else { audio.max(FIRST_SLACK) };
    waited > limit
}

/// Converts `path` to `rate` with the default choices and drops the DSD bytes after counting
/// them. [`convert_file_with`] takes the choices.
pub fn convert_file(path: &Path, rate: DsdRate, volume_db: f64) -> Result<ConvertStats> {
    convert_file_with(path, &ConversionProfile::new("", rate), volume_db)
}

/// Converts `path` as `profile` says and drops the DSD bytes after counting them.
///
/// The count stands in for a DAC. A real DAC adds bit order, channel mapping
/// and the USB path. A seek or a volume change is another call: the published
/// stream has no reset, so the previous stream is dropped.
pub fn convert_file_with(path: &Path, profile: &ConversionProfile, volume_db: f64) -> Result<ConvertStats> {
    convert(path, profile, volume_db, false).map(|(stats, _)| stats)
}

/// The conversion. With `keep`, also its bytes, per channel.
fn convert(
    path: &Path,
    profile: &ConversionProfile,
    volume_db: f64,
    keep: bool,
) -> Result<(ConvertStats, Vec<Vec<u8>>)> {
    let mut opts = profile.options(attenuated(profile.gain_db, volume_db))?;
    let filter = profile.room.as_deref().map(RoomFilter::open).transpose()?;
    let (done, channels) = match dsd2pcm::open_input(path)? {
        Input::Pcm(reader) => {
            let info = reader.info();
            let fmt = pcm_format(info.sample_rate)?;
            opts.room = filter.as_ref().map(|f| f.for_conversion(info.sample_rate)).transpose()?;
            (convert_pcm(reader, spawn_workers(info.channels, fmt, &opts, keep)?)?, info.channels)
        }
        Input::Dsd(reader) => {
            let info = reader.info();
            let fmt = dsd_format(info.sample_rate)?;
            opts.room = filter.as_ref().map(|f| f.for_conversion(DSD_FRONT_RATE)).transpose()?;
            (convert_dsd(reader, spawn_workers(info.channels, fmt, &opts, keep)?)?, info.channels)
        }
    };
    let mut stats = ConvertStats {
        rate: profile.rate,
        out_rate_hz: profile.rate.hz(),
        channels,
        bytes: 0,
        underruns: 0,
        limited: 0,
        clipped: 0,
        resets: 0,
        room: filter.map(|f| RoomHeadroom::new(f.peak_gain_db(), profile)),
    };
    let mut kept = Vec::new();
    for worker in done {
        stats.bytes += worker.bytes;
        stats.underruns += worker.underruns;
        stats.limited += worker.counters.limited;
        stats.clipped += worker.counters.clipped;
        stats.resets += worker.counters.resets;
        kept.extend(worker.kept);
    }
    Ok((stats, kept))
}

fn up_err(err: dsd_upsample::Error) -> Error {
    Error::Upsample(err.to_string())
}

fn pcm_format(rate: u32) -> Result<InputFormat> {
    match rate {
        44_100 | 88_200 | 176_400 | 352_800 | 48_000 | 96_000 | 192_000 | 384_000 => {
            Ok(InputFormat::Pcm { rate })
        }
        other => Err(Error::Unsupported(format!("{other} Hz PCM is not a rate dsd-upsample 0.2.0 accepts"))),
    }
}

fn dsd_format(rate: u32) -> Result<InputFormat> {
    match rate {
        2_822_400 | 5_644_800 | 11_289_600 => Ok(InputFormat::Dsd { rate }),
        other => Err(Error::Unsupported(format!("{other} Hz DSD is not a rate dsd-upsample 0.2.0 accepts"))),
    }
}

fn audio_of(samples: u64, rate: u32) -> Duration {
    Duration::from_secs_f64(samples as f64 / f64::from(rate.max(1)))
}

/// One chunk for a worker: the samples or bytes of each of its channels.
enum Piece {
    Pcm(Vec<Vec<f64>>),
    Dsd(Vec<Vec<u8>>),
    End { samples: u64, exact: bool },
}

#[derive(Default)]
struct WorkerStat {
    bytes: u64,
    underruns: u64,
    counters: Counters,
    /// The bytes per channel, when they are kept.
    kept: Vec<Vec<u8>>,
}

impl WorkerStat {
    fn take(&mut self, out: &[Vec<u8>]) {
        self.bytes += out.iter().map(|ch| ch.len() as u64).sum::<u64>();
        for (kept, ch) in self.kept.iter_mut().zip(out) {
            kept.extend_from_slice(ch);
        }
    }
}

type WorkerJoin = JoinHandle<std::result::Result<WorkerStat, String>>;

/// A conversion thread and the channels it converts, taken in order.
struct Worker {
    tx: SyncSender<Piece>,
    channels: usize,
    join: WorkerJoin,
}

fn convert_pcm(mut reader: Box<dyn PcmRead + Send>, workers: Vec<Worker>) -> Result<Vec<WorkerStat>> {
    let mut bufs = vec![Vec::new(); usize::from(reader.info().channels)];
    let mut frames = 0u64;
    loop {
        bufs.iter_mut().for_each(Vec::clear);
        let sent = match reader.read_frames(CHUNK, &mut bufs) {
            Ok(0) => return finish(workers, frames, false),
            Ok(n) => {
                frames += n as u64;
                send(&workers, &mut bufs, Piece::Pcm)
            }
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            return Err(stop(workers, e));
        }
    }
}

fn convert_dsd(mut reader: Box<dyn DsdRead + Send>, workers: Vec<Worker>) -> Result<Vec<WorkerStat>> {
    let info = reader.info();
    let mut bufs = vec![Vec::new(); usize::from(info.channels)];
    let mut pushed = 0u64;
    loop {
        bufs.iter_mut().for_each(Vec::clear);
        let sent = match reader.read_bytes(CHUNK, &mut bufs) {
            Ok(0) => return finish(workers, finish_samples(pushed, info.samples), true),
            Ok(n) => {
                pushed += (n as u64).saturating_mul(8);
                send(&workers, &mut bufs, Piece::Dsd)
            }
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            return Err(stop(workers, e));
        }
    }
}

/// Hands each worker the buffers of its channels.
fn send<T>(workers: &[Worker], bufs: &mut [Vec<T>], piece: fn(Vec<Vec<T>>) -> Piece) -> Result<()> {
    let mut bufs = bufs.iter_mut().map(std::mem::take);
    for worker in workers {
        let own: Vec<Vec<T>> = bufs.by_ref().take(worker.channels).collect();
        worker.tx.send(piece(own)).map_err(|_| Error::Upsample("a conversion thread stopped".to_owned()))?;
    }
    Ok(())
}

/// Samples to declare at the end of a DSD input. Only the padding of the last
/// byte may be declared away.
fn finish_samples(pushed: u64, declared: u64) -> u64 {
    if declared <= pushed && declared > pushed.saturating_sub(8) { declared } else { pushed }
}

fn finish(workers: Vec<Worker>, samples: u64, exact: bool) -> Result<Vec<WorkerStat>> {
    for worker in &workers {
        if worker.tx.send(Piece::End { samples, exact }).is_err() {
            break;
        }
    }
    join_workers(workers)
}

fn stop(workers: Vec<Worker>, fallback: Error) -> Error {
    match join_workers(workers) {
        Err(Error::Upsample(msg)) if msg != "conversion stopped before the end" => Error::Upsample(msg),
        _ => fallback,
    }
}

/// How the channels are divided over streams that together give the bytes of one stream with
/// all channels: how many channels each takes, and its options.
fn split(channels: u16, opts: &Options) -> Result<Vec<(u16, Options)>> {
    let whole = || Ok(vec![(channels, opts.clone())]);
    if channels <= 1 || opts.dither {
        return whole();
    }
    let Some(room) = &opts.room else { return Ok(vec![(1, opts.clone()); usize::from(channels)]) };
    if room.channels() == 1 {
        return Ok(vec![(1, opts.clone()); usize::from(channels)]);
    }
    if room.channels() != usize::from(channels) {
        // One stream, which refuses it and says why.
        return whole();
    }
    let mut parts = Vec::with_capacity(usize::from(channels));
    for channel in 0..usize::from(channels) {
        // A channel that is all zeros can't stand alone; the filter as a whole can hold one.
        let Ok(own) = Room::new(room.rate(), vec![room.taps(channel).to_vec()]) else { return whole() };
        if own.delay() != room.delay() {
            return whole();
        }
        let mut opts = opts.clone();
        opts.room = Some(Arc::new(own));
        parts.push((1, opts));
    }
    Ok(parts)
}

fn spawn_workers(channels: u16, fmt: InputFormat, opts: &Options, keep: bool) -> Result<Vec<Worker>> {
    if channels == 0 {
        return Err(Error::Unsupported("the file has no channels".to_owned()));
    }
    let mut workers = Vec::with_capacity(usize::from(channels));
    for (i, (channels, opts)) in split(channels, opts)?.into_iter().enumerate() {
        // Here, so that a setting that does not fit is reported before any thread runs.
        let stream = Stream::new(fmt, channels, &opts).map_err(up_err)?;
        let (tx, rx) = sync_channel(QUEUE);
        let join = std::thread::Builder::new()
            .name(format!("dsdamp-up-{i}"))
            .spawn(move || run_worker(stream, fmt.rate(), keep, rx))
            .map_err(|err| Error::Upsample(format!("could not start a conversion thread: {err}")))?;
        workers.push(Worker { tx, channels: usize::from(channels), join });
    }
    Ok(workers)
}

fn join_workers(workers: Vec<Worker>) -> Result<Vec<WorkerStat>> {
    let mut stats = Vec::with_capacity(workers.len());
    let mut error = None;
    // Every sender goes first: a worker that was not told the end stops when its sender does.
    let joins: Vec<WorkerJoin> = workers.into_iter().map(|w| w.join).collect();
    for join in joins {
        match join.join() {
            Ok(Ok(stat)) => stats.push(stat),
            Ok(Err(msg)) => error = error.or(Some(msg)),
            Err(_) => error = error.or(Some("a conversion thread panicked".to_owned())),
        }
    }
    match error {
        Some(msg) => Err(Error::Upsample(msg)),
        None => Ok(stats),
    }
}

fn run_worker(
    mut stream: Stream,
    in_rate: u32,
    keep: bool,
    rx: Receiver<Piece>,
) -> std::result::Result<WorkerStat, String> {
    let mut stat = WorkerStat::default();
    if keep {
        stat.kept = vec![Vec::new(); stream.channels()];
    }
    let mut primed = false;
    while let Ok(piece) = rx.recv() {
        let started = Instant::now();
        let mut emit = |out: &[Vec<u8>]| {
            stat.take(out);
            Ok(())
        };
        let samples = match piece {
            Piece::End { samples, exact } => {
                let ended =
                    if exact { stream.finish_exact(samples, &mut emit) } else { stream.finish(&mut emit) };
                ended.map_err(|err| err.to_string())?;
                for channel in stream.counters() {
                    stat.counters.add(&channel);
                }
                return Ok(stat);
            }
            Piece::Pcm(data) => {
                let chans: Vec<&[f64]> = data.iter().map(Vec::as_slice).collect();
                stream.push_pcm(&chans, &mut emit).map_err(|err| err.to_string())?;
                data.first().map_or(0, Vec::len) as u64
            }
            Piece::Dsd(data) => {
                let chans: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
                stream.push_dsd(&chans, &mut emit).map_err(|err| err.to_string())?;
                (data.first().map_or(0, Vec::len) as u64).saturating_mul(8)
            }
        };
        if chunk_is_late(started.elapsed(), audio_of(samples, in_rate), primed) {
            stat.underruns += 1;
        }
        primed = true;
    }
    Err("conversion stopped before the end".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, ConversionProfile, DsdRate, chunk_is_late, convert, convert_file, modulator_gain_db};
    use super::{Input, split};
    use crate::profile::ConversionFilter;
    use crate::room::RoomFilter;
    use dsd_upsample::{DEFAULT_GAIN_DB, InputFormat, Options, Output, Stream};
    use dsd2pcm::dsf::DsfWriter;
    use dsd2pcm::io::DsdWrite as _;
    use dsd2pcm::wav::{WavFormat, WavWriter};
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsdamp-up-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_wav(path: &PathBuf, rate: u32, frames: usize) {
        let mut raw = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let t = i as f64 / f64::from(rate);
            let left = (0.2 * (std::f64::consts::TAU * 440.0 * t).sin() * f64::from(i16::MAX)) as i16;
            let right = (0.1 * (std::f64::consts::TAU * 660.0 * t).sin() * f64::from(i16::MAX)) as i16;
            raw.extend_from_slice(&left.to_le_bytes());
            raw.extend_from_slice(&right.to_le_bytes());
        }
        let mut w =
            WavWriter::new(BufWriter::new(File::create(path).unwrap()), WavFormat::I16, 2, rate).unwrap();
        w.write_raw(&raw).unwrap();
        w.finish().unwrap();
    }

    fn write_dsf(path: &PathBuf, bytes: usize) {
        let left = vec![0xA5u8; bytes];
        let right = vec![0x5Au8; bytes];
        let samples = (bytes as u64).saturating_mul(8);
        let mut w = DsfWriter::new(BufWriter::new(File::create(path).unwrap()), 2, 2_822_400, None).unwrap();
        w.write_bytes(&[left, right]).unwrap();
        w.finish(samples).unwrap();
    }

    /// The options `convert_file` used before there were profiles.
    fn defaults(rate: DsdRate, volume_db: f64) -> Options {
        let mut opts = Options::new(Output::Dsd { mult: rate.multiplier() });
        opts.gain_db = modulator_gain_db(volume_db);
        opts.dither = false;
        opts.room = None;
        opts.threads = false;
        opts.salvage = false;
        opts
    }

    /// A stereo impulse response at 44.1 kHz whose channels peak at these taps.
    fn write_room(path: &PathBuf, peaks: [usize; 2], gain: f32) {
        let mut raw = Vec::new();
        for i in 0..64usize {
            for (channel, peak) in peaks.into_iter().enumerate() {
                let tail = 0.1 / (1.0 + i as f32 + channel as f32);
                let tap = if i == peak { gain } else { tail };
                raw.extend_from_slice(&tap.to_le_bytes());
            }
        }
        let out = BufWriter::new(File::create(path).unwrap());
        let mut w = WavWriter::new(out, WavFormat::F32, 2, 44_100).unwrap();
        w.write_raw(&raw).unwrap();
        w.finish().unwrap();
    }

    /// The whole of `path` through one stream with all channels.
    fn one_stream(path: &Path, opts: &Options) -> Vec<Vec<u8>> {
        match dsd2pcm::open_input(path).unwrap() {
            Input::Pcm(mut reader) => {
                let mut bufs = vec![Vec::new(); 2];
                while reader.read_frames(CHUNK, &mut bufs).unwrap() > 0 {}
                render_pcm(&[&bufs[0], &bufs[1]], 2, opts)
            }
            Input::Dsd(mut reader) => {
                let info = reader.info();
                let mut bufs = vec![Vec::new(); 2];
                while reader.read_bytes(CHUNK, &mut bufs).unwrap() > 0 {}
                let fmt = InputFormat::Dsd { rate: info.sample_rate };
                let mut stream = Stream::new(fmt, 2, opts).unwrap();
                let mut out = vec![Vec::new(); 2];
                let mut emit = |got: &[Vec<u8>]| {
                    for (dst, src) in out.iter_mut().zip(got) {
                        dst.extend_from_slice(src);
                    }
                    Ok(())
                };
                stream.push_dsd(&[&bufs[0], &bufs[1]], &mut emit).unwrap();
                stream.finish_exact(info.samples, &mut emit).unwrap();
                out
            }
        }
    }

    fn render_pcm(chans: &[&[f64]], channels: u16, opts: &dsd_upsample::Options) -> Vec<Vec<u8>> {
        let fmt = InputFormat::Pcm { rate: 44_100 };
        let mut stream = Stream::new(fmt, channels, opts).unwrap();
        let mut out = vec![Vec::new(); usize::from(channels)];
        let mut emit = |got: &[Vec<u8>]| {
            for (dst, src) in out.iter_mut().zip(got) {
                dst.extend_from_slice(src);
            }
            Ok(())
        };
        stream.push_pcm(chans, &mut emit).unwrap();
        stream.finish(&mut emit).unwrap();
        out
    }

    fn render_pcm_split(ch: &[f64], opts: &dsd_upsample::Options) -> Vec<u8> {
        let fmt = InputFormat::Pcm { rate: 44_100 };
        let mut stream = Stream::new(fmt, 1, opts).unwrap();
        let mut out = Vec::new();
        let mut emit = |got: &[Vec<u8>]| {
            out.extend_from_slice(&got[0]);
            Ok(())
        };
        for piece in ch.chunks(64) {
            stream.push_pcm(&[piece], &mut emit).unwrap();
        }
        stream.finish(&mut emit).unwrap();
        out
    }

    #[test]
    fn zero_volume_keeps_the_library_headroom() {
        assert_eq!(modulator_gain_db(0.0), DEFAULT_GAIN_DB);
        assert_eq!(modulator_gain_db(3.0), DEFAULT_GAIN_DB);
        assert_eq!(modulator_gain_db(f64::NAN), DEFAULT_GAIN_DB);
        assert_eq!(modulator_gain_db(-3.0), DEFAULT_GAIN_DB - 3.0);
        assert_eq!(modulator_gain_db(-100.0), DEFAULT_GAIN_DB - 80.0);
    }

    #[test]
    fn the_first_chunk_has_one_second_of_slack() {
        let audio = Duration::from_millis(45);
        assert!(!chunk_is_late(Duration::from_millis(500), audio, false));
        assert!(chunk_is_late(Duration::from_secs(2), audio, false));
        assert!(chunk_is_late(Duration::from_millis(46), audio, true));
        assert!(!chunk_is_late(Duration::from_millis(40), audio, true));
        assert!(!chunk_is_late(Duration::from_secs(5), Duration::ZERO, true));
    }

    #[test]
    fn per_channel_streams_match_one_stream_without_dither() {
        let n = 256;
        let left: Vec<f64> = (0..n).map(|i| 0.2 * (i as f64 / 20.0).sin()).collect();
        let right: Vec<f64> = (0..n).map(|i| 0.1 * (i as f64 / 13.0).sin()).collect();
        let opts = defaults(DsdRate::Dsd128, 0.0);
        let multi = render_pcm(&[&left, &right], 2, &opts);
        let split = vec![render_pcm_split(&left, &opts), render_pcm_split(&right, &opts)];
        assert_eq!(multi, split);
        let again = render_pcm(&[&left[80..], &right[80..]], 2, &opts);
        let rebuilt = render_pcm(&[&left[80..], &right[80..]], 2, &opts);
        assert_eq!(again, rebuilt);
        assert_ne!(again, multi);
        let louder = defaults(DsdRate::Dsd128, 0.0);
        let quieter = defaults(DsdRate::Dsd128, -12.0);
        assert_ne!(louder.gain_db, quieter.gain_db);
        assert_ne!(render_pcm(&[&left], 1, &louder), render_pcm(&[&left], 1, &quieter));
    }

    #[test]
    fn a_pcm_file_matches_one_stream_and_the_bytes_are_only_counted() {
        let dir = scratch("pcm");
        let path = dir.join("tone.wav");
        write_wav(&path, 44_100, CHUNK);
        let stats = convert_file(&path, DsdRate::Dsd128, 0.0).unwrap();
        assert_eq!(stats.channels, 2);
        assert_eq!(stats.out_rate_hz, 44_100 * 128);
        assert_eq!(stats.rate, DsdRate::Dsd128);
        let input = dsd2pcm::open_input(&path).unwrap();
        let dsd2pcm::Input::Pcm(mut reader) = input else {
            panic!("wav opened as DSD");
        };
        let mut bufs = vec![Vec::new(), Vec::new()];
        reader.read_frames(CHUNK * 2, &mut bufs).unwrap();
        let opts = defaults(DsdRate::Dsd128, 0.0);
        let rendered = render_pcm(&[&bufs[0], &bufs[1]], 2, &opts);
        let expected: u64 = rendered.iter().map(|ch| ch.len() as u64).sum();
        assert_eq!(stats.bytes, expected);
        assert!(stats.bytes > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dsd_file_converts_and_an_odd_pcm_rate_is_refused() {
        let dir = scratch("dsd");
        let dsf = dir.join("tone.dsf");
        write_dsf(&dsf, 256);
        let stats = convert_file(&dsf, DsdRate::Dsd256, -6.0).unwrap();
        assert_eq!(stats.rate, DsdRate::Dsd256);
        assert_eq!(stats.out_rate_hz, 44_100 * 256);
        assert!(stats.bytes > 0);
        let wav = dir.join("odd.wav");
        write_wav(&wav, 22_050, 64);
        let err = convert_file(&wav, DsdRate::Dsd128, 0.0).unwrap_err();
        assert!(matches!(err, crate::Error::Unsupported(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_default_profile_gives_the_bytes_it_always_gave() {
        let dir = scratch("golden");
        let (wav, dsf) = (dir.join("tone.wav"), dir.join("tone.dsf"));
        write_wav(&wav, 44_100, CHUNK * 2 + 77);
        write_dsf(&dsf, CHUNK + 33);
        for path in [&wav, &dsf] {
            for volume in [0.0, -7.5] {
                let profile = ConversionProfile::new("x", DsdRate::Dsd128);
                let (stats, bytes) = convert(path, &profile, volume, true).unwrap();
                assert!(bytes == one_stream(path, &defaults(DsdRate::Dsd128, volume)), "{path:?} {volume}");
                assert_eq!((stats.limited, stats.clipped, stats.resets), (0, 0, 0));
                assert_eq!(stats.room, None);
                assert_eq!(stats.bytes, convert_file(path, DsdRate::Dsd128, volume).unwrap().bytes);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dither_gives_the_bytes_of_one_stream() {
        let dir = scratch("dither");
        let (wav, dsf) = (dir.join("tone.wav"), dir.join("tone.dsf"));
        write_wav(&wav, 44_100, CHUNK + 500);
        write_dsf(&dsf, CHUNK + 33);
        let mut profile = ConversionProfile::new("x", DsdRate::Dsd128);
        (profile.filter, profile.order) = (ConversionFilter::Minimum, 7);
        let (_, plain) = convert(&wav, &profile, 0.0, true).unwrap();
        profile.dither = true;
        let opts = profile.options(profile.gain_db).unwrap();
        assert_eq!(split(2, &opts).unwrap().len(), 1);
        for path in [&wav, &dsf] {
            let (_, bytes) = convert(path, &profile, 0.0, true).unwrap();
            assert!(bytes == one_stream(path, &opts), "{path:?}");
            assert!(bytes != plain);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_room_filter_gives_the_bytes_of_one_stream() {
        let dir = scratch("room");
        let (wav, ir) = (dir.join("tone.wav"), dir.join("room.wav"));
        write_wav(&wav, 44_100, CHUNK * 2 + 77);
        let mut profile = ConversionProfile::new("x", DsdRate::Dsd128);
        let (_, dry) = convert(&wav, &profile, 0.0, true).unwrap();
        profile.room = Some(ir.clone());
        // Channels that peak together run apart; channels that do not run in one stream.
        for (peaks, streams) in [([9, 9], 2), ([9, 21], 1), ([21, 9], 1)] {
            write_room(&ir, peaks, 0.9);
            let mut opts = profile.options(profile.gain_db).unwrap();
            opts.room = Some(RoomFilter::open(&ir).unwrap().for_conversion(44_100).unwrap());
            assert_eq!(split(2, &opts).unwrap().len(), streams, "{peaks:?}");
            let (_, bytes) = convert(&wav, &profile, 0.0, true).unwrap();
            assert!(bytes == one_stream(&wav, &opts), "{peaks:?}");
            assert!(bytes != dry);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_loud_room_filter_is_limited_and_the_suggested_gain_is_not() {
        let dir = scratch("loud");
        let (wav, ir) = (dir.join("tone.wav"), dir.join("room.wav"));
        write_wav(&wav, 44_100, CHUNK * 2);
        write_room(&ir, [0, 0], 24.0);
        let mut profile = ConversionProfile::new("x", DsdRate::Dsd128);
        profile.room = Some(ir);
        let (loud, _) = convert(&wav, &profile, 0.0, false).unwrap();
        assert!(loud.limited > 0);
        let room = loud.room.unwrap();
        assert!((27.0..29.0).contains(&room.peak_gain_db), "{room:?}");
        assert!((room.suggested_gain_db - (profile.gain_db - room.peak_gain_db)).abs() < 1e-9);
        profile.gain_db = room.suggested_gain_db;
        assert_eq!(convert(&wav, &profile, 0.0, false).unwrap().0.limited, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_profile_or_room_filter_is_refused() {
        let dir = scratch("refused");
        let wav = dir.join("tone.wav");
        write_wav(&wav, 44_100, 256);
        let mut profile = ConversionProfile::new("x", DsdRate::Dsd128);
        profile.order = 9;
        assert!(matches!(convert(&wav, &profile, 0.0, false), Err(crate::Error::Profile(_))));
        profile.order = 6;
        profile.room = Some(dir.join("none.wav"));
        assert!(convert(&wav, &profile, 0.0, false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
