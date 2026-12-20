//! Opt-in conversion to DSD through the published `dsd-upsample` 0.2.0 crate.
//!
//! Playback does not call this. Each channel runs on its own thread, because the
//! published [`dsd_upsample::Stream`] ignores `Options::threads` and allocates on
//! every push. The sink thread never converts. Dither and room correction stay
//! off: with both off, one mono stream per channel matches one multi-channel
//! stream byte for byte. A volume of 0 dB does not add gain; the library's
//! default of −6 dB stays, which is the start-up cap. A negative volume
//! attenuates before the modulator, down to the engine floor of −80 dB.
//!
//! The consumer counts the DSD bytes and drops them. That stands in for a DAC.
//! A real DAC adds bit order, channel mapping and the USB path. This is not a
//! real-time claim: the published stream still allocates, and a DSD1024 run that
//! keeps up on a reference machine is still open. A seek drops the stream and
//! starts a new one from the new position. `dsd-upsample` 0.2.0 has no reset.

use crate::error::{Error, Result};
use crate::player::{VOLUME_MAX_DB, VOLUME_MIN_DB};
use dsd_upsample::{DEFAULT_GAIN_DB, InputFormat, Options, Output, Stream};
use dsd2pcm::Input;
use dsd2pcm::io::{DsdRead, PcmRead};
use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How many frames (PCM) or bytes (DSD) one push carries.
const CHUNK: usize = 2048;
/// Chunks waiting on a conversion thread before the reader blocks.
const QUEUE: usize = 2;
/// Slack for the first chunk, so process start is not an underrun.
const FIRST_SLACK: Duration = Duration::from_secs(1);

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
#[derive(Clone, Debug, PartialEq, Eq)]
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
}

/// Library gain for an engine volume, in dB.
///
/// A non-finite volume, or one at or above 0 dB, leaves [`DEFAULT_GAIN_DB`].
/// The engine does not boost past the library's start-up cap. A negative
/// volume is added to that cap and clamped at [`VOLUME_MIN_DB`].
pub fn modulator_gain_db(volume_db: f64) -> f64 {
    let floor = f64::from(VOLUME_MIN_DB);
    if !volume_db.is_finite() || volume_db >= f64::from(VOLUME_MAX_DB) {
        DEFAULT_GAIN_DB
    } else {
        DEFAULT_GAIN_DB + volume_db.max(floor)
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

/// Converts `path` to `rate` and drops the DSD bytes after counting them.
///
/// The count stands in for a DAC. A real DAC adds bit order, channel mapping
/// and the USB path. A seek or a volume change is another call: the published
/// stream has no reset, so the previous stream is dropped.
pub fn convert_file(path: &Path, rate: DsdRate, volume_db: f64) -> Result<ConvertStats> {
    let opts = options(rate, volume_db)?;
    match dsd2pcm::open_input(path)? {
        Input::Pcm(reader) => convert_pcm(reader, rate, opts),
        Input::Dsd(reader) => convert_dsd(reader, rate, opts),
    }
}

fn options(rate: DsdRate, volume_db: f64) -> Result<Options> {
    let mut opts = Options::new(Output::Dsd { mult: rate.multiplier() });
    opts.gain_db = modulator_gain_db(volume_db);
    opts.dither = false;
    opts.room = None;
    opts.threads = false;
    opts.salvage = false;
    opts.validate().map_err(up_err)?;
    Ok(opts)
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

fn add_bytes(total: &mut u64, out: &[Vec<u8>]) {
    for ch in out {
        *total += ch.len() as u64;
    }
}

enum Piece {
    Pcm(Vec<f64>),
    Dsd(Vec<u8>),
    End { samples: u64, exact: bool },
}

struct WorkerStat {
    bytes: u64,
    underruns: u64,
}

type WorkerJoin = JoinHandle<std::result::Result<WorkerStat, String>>;

fn convert_pcm(mut reader: Box<dyn PcmRead + Send>, rate: DsdRate, opts: Options) -> Result<ConvertStats> {
    let info = reader.info();
    let fmt = pcm_format(info.sample_rate)?;
    let (txs, joins) = spawn_workers(info.channels, fmt, &opts)?;
    let mut bufs = vec![Vec::new(); info.channels as usize];
    let mut frames = 0u64;
    let read = read_pcm(&mut *reader, &txs, &mut bufs, &mut frames);
    if let Err(err) = read {
        return Err(stop(txs, joins, err));
    }
    finish(txs, joins, frames, false, rate, info.channels)
}

fn read_pcm(
    reader: &mut dyn PcmRead,
    txs: &[SyncSender<Piece>],
    bufs: &mut [Vec<f64>],
    frames: &mut u64,
) -> Result<()> {
    loop {
        for buf in bufs.iter_mut() {
            buf.clear();
        }
        let n = reader.read_frames(CHUNK, bufs)?;
        if n == 0 {
            return Ok(());
        }
        *frames += n as u64;
        send_pcm(txs, bufs)?;
    }
}

fn send_pcm(txs: &[SyncSender<Piece>], bufs: &mut [Vec<f64>]) -> Result<()> {
    for (tx, buf) in txs.iter().zip(bufs.iter_mut()) {
        let piece = Piece::Pcm(std::mem::take(buf));
        tx.send(piece).map_err(|_| Error::Upsample("a conversion thread stopped".to_owned()))?;
    }
    Ok(())
}

fn convert_dsd(mut reader: Box<dyn DsdRead + Send>, rate: DsdRate, opts: Options) -> Result<ConvertStats> {
    let info = reader.info();
    let fmt = dsd_format(info.sample_rate)?;
    let (txs, joins) = spawn_workers(info.channels, fmt, &opts)?;
    let mut bufs = vec![Vec::new(); info.channels as usize];
    let mut pushed = 0u64;
    let read = read_dsd(&mut *reader, &txs, &mut bufs, &mut pushed);
    if let Err(err) = read {
        return Err(stop(txs, joins, err));
    }
    let samples = finish_samples(pushed, info.samples);
    finish(txs, joins, samples, true, rate, info.channels)
}

fn read_dsd(
    reader: &mut dyn DsdRead,
    txs: &[SyncSender<Piece>],
    bufs: &mut [Vec<u8>],
    pushed: &mut u64,
) -> Result<()> {
    loop {
        for buf in bufs.iter_mut() {
            buf.clear();
        }
        let n = reader.read_bytes(CHUNK, bufs)?;
        if n == 0 {
            return Ok(());
        }
        *pushed += (n as u64).saturating_mul(8);
        send_dsd(txs, bufs)?;
    }
}

fn send_dsd(txs: &[SyncSender<Piece>], bufs: &mut [Vec<u8>]) -> Result<()> {
    for (tx, buf) in txs.iter().zip(bufs.iter_mut()) {
        let piece = Piece::Dsd(std::mem::take(buf));
        tx.send(piece).map_err(|_| Error::Upsample("a conversion thread stopped".to_owned()))?;
    }
    Ok(())
}

/// Samples to declare at the end of a DSD input. Only the padding of the last
/// byte may be declared away.
fn finish_samples(pushed: u64, declared: u64) -> u64 {
    if declared <= pushed && declared > pushed.saturating_sub(8) { declared } else { pushed }
}

fn finish(
    txs: Vec<SyncSender<Piece>>,
    joins: Vec<WorkerJoin>,
    samples: u64,
    exact: bool,
    rate: DsdRate,
    channels: u16,
) -> Result<ConvertStats> {
    for tx in txs {
        let end = Piece::End { samples, exact };
        if tx.send(end).is_err() {
            break;
        }
    }
    let workers = join_workers(joins)?;
    let bytes = workers.iter().map(|w| w.bytes).sum();
    let underruns = workers.iter().map(|w| w.underruns).sum();
    Ok(ConvertStats { rate, out_rate_hz: rate.hz(), channels, bytes, underruns })
}

fn stop(txs: Vec<SyncSender<Piece>>, joins: Vec<WorkerJoin>, fallback: Error) -> Error {
    drop(txs);
    match join_workers(joins) {
        Err(Error::Upsample(msg)) if msg != "conversion stopped before the end" => Error::Upsample(msg),
        _ => fallback,
    }
}

fn spawn_workers(
    channels: u16,
    fmt: InputFormat,
    opts: &Options,
) -> Result<(Vec<SyncSender<Piece>>, Vec<WorkerJoin>)> {
    if channels == 0 {
        return Err(Error::Unsupported("the file has no channels".to_owned()));
    }
    let mut txs = Vec::with_capacity(usize::from(channels));
    let mut joins = Vec::with_capacity(usize::from(channels));
    for i in 0..channels {
        let (tx, rx) = sync_channel(QUEUE);
        let opts = opts.clone();
        let name = format!("dsdamp-up-{i}");
        let handle = std::thread::Builder::new()
            .name(name)
            .spawn(move || run_worker(fmt, opts, rx))
            .map_err(|err| Error::Upsample(format!("could not start a conversion thread: {err}")))?;
        txs.push(tx);
        joins.push(handle);
    }
    Ok((txs, joins))
}

fn join_workers(joins: Vec<WorkerJoin>) -> Result<Vec<WorkerStat>> {
    let mut stats = Vec::with_capacity(joins.len());
    let mut error = None;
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
    fmt: InputFormat,
    opts: Options,
    rx: Receiver<Piece>,
) -> std::result::Result<WorkerStat, String> {
    let mut stream = Stream::new(fmt, 1, &opts).map_err(|err| err.to_string())?;
    let mut bytes = 0u64;
    let mut underruns = 0u64;
    let mut primed = false;
    let mut finished = false;
    let in_rate = fmt.rate();
    while let Ok(piece) = rx.recv() {
        match piece {
            Piece::End { samples, exact } => {
                end_stream(&mut stream, samples, exact, &mut bytes)?;
                finished = true;
                break;
            }
            Piece::Pcm(samples) => {
                let audio = audio_of(samples.len() as u64, in_rate);
                let started = Instant::now();
                stream
                    .push_pcm(&[&samples], &mut |out| {
                        add_bytes(&mut bytes, out);
                        Ok(())
                    })
                    .map_err(|err| err.to_string())?;
                if chunk_is_late(started.elapsed(), audio, primed) {
                    underruns += 1;
                }
                primed = true;
            }
            Piece::Dsd(data) => {
                let audio = audio_of((data.len() as u64).saturating_mul(8), in_rate);
                let started = Instant::now();
                stream
                    .push_dsd(&[&data], &mut |out| {
                        add_bytes(&mut bytes, out);
                        Ok(())
                    })
                    .map_err(|err| err.to_string())?;
                if chunk_is_late(started.elapsed(), audio, primed) {
                    underruns += 1;
                }
                primed = true;
            }
        }
    }
    if finished {
        Ok(WorkerStat { bytes, underruns })
    } else {
        Err("conversion stopped before the end".to_owned())
    }
}

fn end_stream(
    stream: &mut Stream,
    samples: u64,
    exact: bool,
    bytes: &mut u64,
) -> std::result::Result<(), String> {
    let mut emit = |out: &[Vec<u8>]| {
        add_bytes(bytes, out);
        Ok(())
    };
    if exact {
        stream.finish_exact(samples, &mut emit).map_err(|err| err.to_string())?;
    } else {
        stream.finish(&mut emit).map_err(|err| err.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, DsdRate, chunk_is_late, convert_file, modulator_gain_db};
    use dsd_upsample::{DEFAULT_GAIN_DB, InputFormat, Stream};
    use dsd2pcm::dsf::DsfWriter;
    use dsd2pcm::io::DsdWrite as _;
    use dsd2pcm::wav::{WavFormat, WavWriter};
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::PathBuf;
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
        let opts = super::options(DsdRate::Dsd128, 0.0).unwrap();
        let multi = render_pcm(&[&left, &right], 2, &opts);
        let split = vec![render_pcm_split(&left, &opts), render_pcm_split(&right, &opts)];
        assert_eq!(multi, split);
        let again = render_pcm(&[&left[80..], &right[80..]], 2, &opts);
        let rebuilt = render_pcm(&[&left[80..], &right[80..]], 2, &opts);
        assert_eq!(again, rebuilt);
        assert_ne!(again, multi);
        let louder = super::options(DsdRate::Dsd128, 0.0).unwrap();
        let quieter = super::options(DsdRate::Dsd128, -12.0).unwrap();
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
        let opts = super::options(DsdRate::Dsd128, 0.0).unwrap();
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
}
