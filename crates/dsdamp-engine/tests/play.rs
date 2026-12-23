//! End-to-end: files written with dsd2pcm's writers, read and played through the null sink.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_engine::Error;
use dsdamp_engine::player::{
    Command, EQ_MAX_DB, EQ_MIN_DB, Event, Player, Preset, Repeat, Status, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
use dsdamp_engine::readahead::{BYTE_CAP, MountKind};
use dsdamp_engine::renderer::{
    Delivery, FORMAT_SWITCH_SILENCE, LocalRenderer, MixerResampling, OutputInfo, Progress, Renderer,
};
use dsdamp_engine::source::{self, Container, Encoding, Source};
use dsdamp_sink::pcm::{NullSink, Pace, PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
use std::f64::consts::TAU;
use std::fs::File;
use std::io::BufWriter;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A fresh scratch directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsdamp-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A stereo DSD64 DSF file of `secs` seconds: a sine of `hz` at `amp` on the left channel
/// (first-order sigma-delta, MSB first), silence (idle pattern) on the right.
fn write_dsf(path: &PathBuf, secs: f64, hz: f64, amp: f64) {
    let rate = 2_822_400u32;
    let samples = (secs * f64::from(rate)) as u64;
    let bytes = usize::try_from(samples / 8).unwrap();
    let mut left = vec![0u8; bytes];
    let mut integ = 0.0f64;
    let mut y = 0.0f64;
    for (n, byte) in left.iter_mut().enumerate() {
        for bit in 0..8 {
            let t = (n * 8 + bit) as f64 / f64::from(rate);
            integ += amp * (TAU * hz * t).sin() - y;
            y = if integ >= 0.0 { 1.0 } else { -1.0 };
            if y > 0.0 {
                *byte |= 0x80 >> bit;
            }
        }
    }
    let right = vec![0x69u8; bytes];
    let mut w = DsfWriter::new(BufWriter::new(File::create(path).unwrap()), 2, rate, None).unwrap();
    w.write_bytes(&[left, right]).unwrap();
    w.finish(samples).unwrap();
}

/// A 16-bit stereo WAV of `frames` frames of silence at `rate` Hz.
fn write_wav_rate(path: &PathBuf, frames: usize, rate: u32) {
    let mut w = WavWriter::new(BufWriter::new(File::create(path).unwrap()), WavFormat::I16, 2, rate).unwrap();
    w.write_raw(&vec![0u8; frames * 4]).unwrap();
    w.finish().unwrap();
}

/// A 16-bit stereo WAV of `frames` frames of silence at 44.1 kHz.
fn write_wav(path: &PathBuf, frames: usize) {
    write_wav_rate(path, frames, 44_100);
}

/// A 16-bit stereo WAV whose left sample is the frame index and whose right sample is silence.
/// `frames` must fit in an `i16`.
fn write_wav_frame_index(path: &PathBuf, rate: u32, frames: usize) {
    let mut w = WavWriter::new(BufWriter::new(File::create(path).unwrap()), WavFormat::I16, 2, rate).unwrap();
    let mut raw = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let q = i16::try_from(i).unwrap();
        raw.extend_from_slice(&q.to_le_bytes());
        raw.extend_from_slice(&0i16.to_le_bytes());
    }
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
}

/// A 16-bit stereo WAV containing frames `[start_frame .. start_frame + frames)` of a continuous
/// `hz` sine wave at `rate` Hz (left = +sine, right = -sine, amplitude 0.5).
fn write_wav_sine(path: &PathBuf, rate: u32, hz: f64, start_frame: usize, frames: usize) {
    let mut w = WavWriter::new(BufWriter::new(File::create(path).unwrap()), WavFormat::I16, 2, rate).unwrap();
    let mut raw = Vec::with_capacity(frames * 4);
    for i in start_frame..start_frame + frames {
        let s = (TAU * hz * i as f64 / f64::from(rate)).sin() * 0.5;
        let q = (s * f64::from(i16::MAX)).round() as i16;
        raw.extend_from_slice(&q.to_le_bytes());
        raw.extend_from_slice(&(-q).to_le_bytes());
    }
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
}

/// A test `PcmSink` that records every non-silence frame taken from the ring via `fill`.
#[derive(Clone, Debug)]
struct CaptureSink {
    rate: u32,
    pace: Pace,
    captured: Arc<Mutex<Vec<f32>>>,
    record: Arc<AtomicBool>,
}

impl CaptureSink {
    fn new(rate: u32, pace: Pace) -> (CaptureSink, Arc<Mutex<Vec<f32>>>, Arc<AtomicBool>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::new(AtomicBool::new(true));
        (
            CaptureSink { rate, pace, captured: Arc::clone(&captured), record: Arc::clone(&record) },
            captured,
            record,
        )
    }
}

struct CaptureGuard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl PcmSink for CaptureSink {
    fn name(&self) -> String {
        "capture output".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> dsdamp_sink::Result<PcmStream> {
        let info = StreamInfo {
            channels: spec.channels.max(1),
            // Rate 0: take whatever rate the engine asks for.
            rate: if self.rate == 0 { spec.rate } else { self.rate },
            device: self.name(),
            mixer: MixerResampling::None,
        };
        let (producer, mut consumer) = ring_for(&info);
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let channels = usize::from(info.channels);
        let period_frames = 512usize;
        let period = Duration::from_secs_f64(period_frames as f64 / f64::from(info.rate));
        let pace = self.pace;
        let captured = Arc::clone(&self.captured);
        let record = Arc::clone(&self.record);
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dsdamp-capture-sink".to_owned())
                .spawn(move || {
                    let mut buf = vec![0.0f32; period_frames * channels];
                    while !stop.load(Ordering::Relaxed) {
                        let got = fill(&mut consumer, &shared, channels, &mut buf);
                        if got > 0 && record.load(Ordering::Acquire) {
                            captured.lock().unwrap().extend_from_slice(&buf[..got * channels]);
                        }
                        if pace == Pace::RealTime || got == 0 {
                            std::thread::sleep(if pace == Pace::RealTime {
                                period
                            } else {
                                Duration::from_millis(1)
                            });
                        }
                    }
                })
                .map_err(|e| dsdamp_sink::Error::Device(e.to_string()))?
        };
        Ok(PcmStream::new(info, producer, shared, Box::new(CaptureGuard { stop, thread: Some(thread) })))
    }
}

/// A command for [`ManualSink`]'s output thread. The thread calls [`fill`] only when asked, so a
/// test can stall the callback across a seek and then run it once.
enum ManualCmd {
    Slots(Sender<usize>),
    Fill { frames: usize, ack: Sender<Vec<f32>> },
}

/// A test sink whose callback does not run until the test sends [`ManualCmd::Fill`].
struct ManualSink {
    rate: u32,
    ring_frames: usize,
    cmds: Option<Receiver<ManualCmd>>,
}

impl ManualSink {
    fn new(rate: u32) -> (ManualSink, Sender<ManualCmd>) {
        Self::with_ring_frames(rate, 64_000)
    }

    fn with_ring_frames(rate: u32, ring_frames: usize) -> (ManualSink, Sender<ManualCmd>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (ManualSink { rate, ring_frames, cmds: Some(rx) }, tx)
    }
}

impl std::fmt::Debug for ManualSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManualSink")
            .field("rate", &self.rate)
            .field("ring_frames", &self.ring_frames)
            .finish_non_exhaustive()
    }
}

impl PcmSink for ManualSink {
    fn name(&self) -> String {
        "manual output".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> dsdamp_sink::Result<PcmStream> {
        let rx = self
            .cmds
            .take()
            .ok_or_else(|| dsdamp_sink::Error::Device("manual output already open".to_owned()))?;
        let info = StreamInfo {
            channels: spec.channels.max(1),
            rate: self.rate,
            device: self.name(),
            mixer: MixerResampling::None,
        };
        // Larger than the tracks these tests play, so the decoder can push the post-seek
        // audio while the callback is still stalled and the pre-seek samples are still buffered.
        let channels = usize::from(info.channels);
        let (producer, mut consumer) = dsdamp_sink::rtrb::RingBuffer::new(self.ring_frames.max(1) * channels);
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dsdamp-manual-sink".to_owned())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(ManualCmd::Slots(ack)) => {
                                let _ = ack.send(consumer.slots());
                            }
                            Ok(ManualCmd::Fill { frames, ack }) => {
                                let mut buf = vec![0.0f32; frames * channels];
                                let got = fill(&mut consumer, &shared, channels, &mut buf);
                                let _ = ack.send(buf[..got * channels].to_vec());
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                })
                .map_err(|e| dsdamp_sink::Error::Device(e.to_string()))?
        };
        Ok(PcmStream::new(info, producer, shared, Box::new(CaptureGuard { stop, thread: Some(thread) })))
    }
}

fn manual_slots(tx: &Sender<ManualCmd>) -> usize {
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    tx.send(ManualCmd::Slots(ack_tx)).unwrap();
    ack_rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn manual_fill(tx: &Sender<ManualCmd>, frames: usize) -> Vec<f32> {
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    tx.send(ManualCmd::Fill { frames, ack: ack_tx }).unwrap();
    ack_rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn wait_slots_at_least(tx: &Sender<ManualCmd>, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let n = manual_slots(tx);
        if n >= want {
            return;
        }
        assert!(Instant::now() < deadline, "ring has {n} samples, want at least {want}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Left-channel sample written by [`write_wav_frame_index`], recovered as a frame number.
fn frame_index(sample: f32) -> i64 {
    (f64::from(sample) * 32768.0).round() as i64
}

#[test]
fn dsd64_converts_to_the_right_pcm() {
    let dir = scratch("convert");
    let path = dir.join("sine.dsf");
    write_dsf(&path, 1.0, 1000.0, 0.5);
    let mut src = source::open(&path).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, Container::Dsf);
    assert_eq!(info.encoding, Encoding::Dsd { rate: 2_822_400 });
    assert!(info.converted);
    assert_eq!((info.channels, info.rate, info.frames), (2, 88_200, 88_200));
    assert_eq!(info.describe(), "DSF, DSD64, 2 ch, converted to PCM 88.2 kHz");
    assert_eq!(info.bit_depth, Some(1));
    assert_eq!(info.bit_rate_bps, Some(2_822_400 * 2));
    let mut pcm = Vec::new();
    while src.read(&mut pcm).unwrap() > 0 {}
    assert_eq!(pcm.len(), 2 * 88_200);
    // Skip the filter's start-up; the left channel is a sine of amplitude 0.5, the right
    // channel silent.
    let mid = &pcm[2 * 8_820..2 * 79_380];
    let rms = |ch: usize| {
        let v: Vec<f64> = mid.iter().skip(ch).step_by(2).map(|&s| f64::from(s)).collect();
        (v.iter().map(|s| s * s).sum::<f64>() / v.len() as f64).sqrt()
    };
    let expect = 0.5 / 2f64.sqrt();
    assert!((rms(0) - expect).abs() < 0.02, "left rms {}", rms(0));
    assert!(rms(1) < 1e-3, "right rms {}", rms(1));
    // 1 kHz: about 2,000 sign changes per second on the left.
    let crossings = mid
        .iter()
        .step_by(2)
        .collect::<Vec<_>>()
        .windows(2)
        .filter(|w| (*w[0] < 0.0) != (*w[1] < 0.0))
        .count();
    assert!((1550..=1650).contains(&crossings), "{crossings} crossings in 0.8 s");
    let _ = std::fs::remove_dir_all(dir);
}

/// The null sink stands in for system output, Bluetooth included. It is not a DAC and not a
/// Bluetooth route: a real listen on that route is still open.
#[test]
fn system_output_stand_in_labels_converted_pcm() {
    let dir = scratch("system-stand-in");
    let dsf = dir.join("tone.dsf");
    write_dsf(&dsf, 0.4, 1000.0, 0.25);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![dsf])).unwrap();
    let seen = wait_for(&events, |e| {
        matches!(
            e,
            Event::State(s) if s.status == Status::Playing && s.track.is_some() && s.output.is_some()
        )
    });
    let state = seen
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::State(s) if s.status == Status::Playing => Some(s),
            _ => None,
        })
        .unwrap();
    let track = state.track.as_ref().unwrap();
    assert!(track.converted);
    let line = track.describe();
    assert!(line.contains("converted to PCM"), "{line}");
    assert!(!line.to_ascii_lowercase().contains("bit-perfect"), "{line}");
    assert_eq!(line, "DSF, DSD64, 2 ch, converted to PCM 88.2 kHz");
    let output = state.output.as_ref().unwrap();
    assert_eq!(output.device, "null output");
    assert_eq!(output.format, "PCM 88.2 kHz, 2 ch");
    assert!(output.format.starts_with("PCM"), "{}", output.format);
    assert_eq!(output.delivery, Delivery::Pcm);
    let _ = std::fs::remove_dir_all(dir);
}

/// DSD128 and up play on a PCM output, back to back, to the end of the queue.
#[test]
fn high_rate_dsd_plays_on_a_pcm_output() {
    use dsd_upsample::testsignal::{Sine, write_dsd};
    let dir = scratch("highrate");
    let tone = Sine { freq: 1000, level_db: -6.0, seconds: 0.05, channels: 2 };
    let files: Vec<PathBuf> = [(128, "dsf"), (256, "dff"), (512, "dsf"), (1024, "dff")]
        .into_iter()
        .map(|(mult, ext)| {
            let path = dir.join(format!("{mult}.{ext}"));
            write_dsd(&path, mult, &tone).unwrap();
            path
        })
        .collect();
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(files.clone())).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::QueueEnded));
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    for path in &files {
        let track = seen
            .iter()
            .find_map(|e| match e {
                Event::State(s) => s.track.as_ref().filter(|t| t.path == *path),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{} did not play", path.display()));
        assert!(track.describe().ends_with("2 ch, converted to PCM 88.2 kHz"), "{}", track.describe());
        assert_eq!(track.frames, 4410);
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn wait_for(events: &Receiver<Event>, mut want: impl FnMut(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            let done = want(&e);
            seen.push(e);
            if done {
                return seen;
            }
        }
    }
    panic!("timed out; saw {seen:?}");
}

#[test]
fn player_plays_a_queue_to_its_end_and_skips_bad_files() {
    let dir = scratch("queue");
    let dsf = dir.join("a.dsf");
    let bad = dir.join("b.dsf");
    let wav = dir.join("c.wav");
    write_dsf(&dsf, 0.5, 1000.0, 0.25);
    std::fs::write(&bad, b"DSD not really").unwrap();
    write_wav(&wav, 22_050);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![dsf, bad.clone(), wav])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    let played: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            Event::State(s) if s.status == Status::Playing => {
                s.track.as_ref().map(|t| (t.title.clone(), t.converted))
            }
            _ => None,
        })
        .collect();
    assert_eq!(played, [("a".to_owned(), true), ("c".to_owned(), false)]);
    assert!(seen.iter().any(|e| {
        matches!(
            e,
            Event::State(s)
                if s.status == Status::Playing
                    && s.feed.mount == MountKind::Local
                    && s.feed.byte_cap == BYTE_CAP as u64
                    && s.feed.target == dsdamp_engine::readahead::TARGET
        )
    }));
    assert!(seen.iter().any(|e| matches!(e, Event::TrackFailed { path, .. } if *path == bad)));
    assert_eq!(player.state().status, Status::Stopped);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_playlist_file_opens_the_files_it_lists() {
    let dir = scratch("playlist");
    write_wav(&dir.join("a.wav"), 100);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    write_wav(&dir.join("sub").join("b.wav"), 100);
    std::fs::write(dir.join("list.m3u"), "#EXTM3U\na.wav\nsub/b.wav\nhttp://radio/x\n").unwrap();
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![dir.join("list.m3u")])).unwrap();
    wait_for(&events, |e| *e == Event::QueueEnded);
    assert_eq!(player.state().queue, vec![dir.join("a.wav"), dir.join("sub").join("b.wav")]);
    // An unreadable playlist is reported and left out.
    player.send(Command::Enqueue(vec![dir.join("missing.pls")])).unwrap();
    wait_for(&events, |e| matches!(e, Event::TrackFailed { .. }));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pause_resume_stop_and_next() {
    let dir = scratch("transport");
    let a = dir.join("a.dsf");
    let b = dir.join("b.dsf");
    write_dsf(&a, 3.0, 440.0, 0.25);
    write_dsf(&b, 3.0, 440.0, 0.25);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![a, b])).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    player.send(Command::Pause).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Paused));
    let held = player.state().position;
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(player.state().position, held, "position moved while paused");
    player.send(Command::Play).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    player.send(Command::Next).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.index == Some(1) && s.status == Status::Playing));
    player.send(Command::Stop).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Stopped));
    let s = player.state();
    assert_eq!((s.index, s.track.is_none()), (Some(1), true));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_track_is_resampled_to_the_device_rate_and_keeps_its_length() {
    let dir = scratch("resample");
    let wav = dir.join("c.wav");
    write_wav(&wav, 44_100);
    // The device takes 48 kHz only.
    let sink = NullSink::new(Pace::Unpaced).with_rate(48_000);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    let formats: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            Event::State(s) => s.output.as_ref().map(|o| o.format.clone()),
            _ => None,
        })
        .collect();
    assert!(formats.iter().any(|f| f == "PCM 48 kHz, 2 ch"), "{formats:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn coprime_wav_header_rate_plays_and_describes_resampling() {
    let dir = scratch("coprime");
    let wav = dir.join("odd.wav");
    write_wav_rate(&wav, 22_050, 44_101);
    let sink = NullSink::new(Pace::Unpaced).with_rate(48_000).with_mixer(MixerResampling::MayResample);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    let described: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            Event::State(s) => s.output.as_ref().map(|o| o.describe()),
            _ => None,
        })
        .collect();
    assert!(
        described.iter().any(|d| d == "PCM 48 kHz, 2 ch, resampled from 44101 Hz, OS mixer may resample"),
        "{described:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn gapless_same_rate_tracks_match_joined_file_with_no_seam() {
    let dir = scratch("gapless");
    let part1 = dir.join("part1.wav");
    let part2 = dir.join("part2.wav");
    let joined = dir.join("joined.wav");
    let split = 33_333usize;
    let total = 88_200usize;
    write_wav_sine(&part1, 44_100, 1000.0, 0, split);
    write_wav_sine(&part2, 44_100, 1000.0, split, total - split);
    write_wav_sine(&joined, 44_100, 1000.0, 0, total);

    // Play the two split files back to back through one 48 kHz capture sink.
    let (sink_ab, cap_ab, _) = CaptureSink::new(48_000, Pace::Unpaced);
    let player_ab = Player::spawn(Box::new(LocalRenderer::new(sink_ab))).unwrap();
    let events_ab = player_ab.subscribe();
    player_ab.send(Command::Open(vec![part1, part2])).unwrap();
    let seen_ab = wait_for(&events_ab, |e| *e == Event::QueueEnded);
    assert!(!seen_ab.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen_ab:?}");
    let titles: Vec<_> = seen_ab
        .iter()
        .filter_map(|e| match e {
            Event::State(s) if s.status == Status::Playing => s.track.as_ref().map(|t| t.title.clone()),
            _ => None,
        })
        .collect();
    assert!(titles.contains(&"part1".to_owned()) && titles.contains(&"part2".to_owned()), "{titles:?}");

    // Play the single joined file through the same 48 kHz capture sink.
    let (sink_j, cap_j, _) = CaptureSink::new(48_000, Pace::Unpaced);
    let player_j = Player::spawn(Box::new(LocalRenderer::new(sink_j))).unwrap();
    let events_j = player_j.subscribe();
    player_j.send(Command::Open(vec![joined])).unwrap();
    let seen_j = wait_for(&events_j, |e| *e == Event::QueueEnded);
    assert!(!seen_j.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen_j:?}");

    let samples_ab = cap_ab.lock().unwrap().clone();
    let samples_j = cap_j.lock().unwrap().clone();
    assert_eq!(samples_ab.len(), samples_j.len(), "sample counts differ");
    assert_eq!(samples_ab.len(), 96_000 * 2);
    let max_diff: f32 =
        samples_ab.iter().zip(samples_j.iter()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(max_diff == 0.0, "seam between gapless tracks: max diff {max_diff}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn seek_into_sine_wave_resets_resampler_with_preroll_and_no_discontinuity() {
    let dir = scratch("seek");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 1000.0, 0, 44_100 * 3);

    let (sink, captured, record) = CaptureSink::new(48_000, Pace::RealTime);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    // Pause first so we cleanly start recording from the exact seek landing point.
    player.send(Command::Pause).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Paused));
    record.store(false, Ordering::Release);
    captured.lock().unwrap().clear();

    // Seek to 1.5 s (frame 66,150 at 44.1 kHz -> frame 72,000 at 48 kHz).
    let seek_to = Duration::from_millis(1500);
    player.send(Command::Seek(seek_to)).unwrap();
    wait_for(&events, |e| matches!(e, Event::Position(p) if *p >= Duration::from_millis(1450)));
    record.store(true, Ordering::Release);
    player.send(Command::Play).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));

    // Wait until at least 8,000 stereo frames are captured after the seek.
    let deadline = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() < 8_000 * 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    player.send(Command::Stop).unwrap();

    let samples = captured.lock().unwrap().clone();
    assert!(samples.len() >= 4_000 * 2, "captured only {} samples", samples.len());
    let left: Vec<f32> = samples.iter().step_by(2).copied().collect();

    // Check that right from sample 0 after the seek, the waveform matches the analytical
    // 1 kHz sine wave at t = 1.5 s with no click or discontinuity.
    let max_err: f32 = left[..4_000]
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let t = 1.5 + i as f64 / 48_000.0;
            let expected = (TAU * 1000.0 * t).sin() as f32 * 0.5;
            (s - expected).abs()
        })
        .fold(0.0, f32::max);
    assert!(max_err < 0.01, "discontinuity after seek: max error {max_err}");

    // Check consecutive sample steps for any click.
    let max_step = (TAU * 1000.0 / 48_000.0 * 0.5) as f32 + 0.01;
    for w in left[..4_000].windows(2) {
        assert!((w[1] - w[0]).abs() < max_step, "click after seek: step {}", (w[1] - w[0]).abs());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn seek_with_a_stalled_callback_keeps_the_audio_decoded_after_the_seek() {
    // The callback never runs during the seek. The ring therefore still holds the pre-seek
    // audio when the decoder pushes the post-seek audio. The first callback must play the
    // new position, not silence and not the old audio, and the seek must return without it.
    const RATE: u32 = 48_000;
    const FRAMES: usize = 9_600;
    const SEEK_FRAME: usize = 4_800;
    let dir = scratch("seek-stall");
    let wav = dir.join("index.wav");
    write_wav_frame_index(&wav, RATE, FRAMES);

    let (sink, tx) = ManualSink::new(RATE);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));

    let pre = FRAMES * 2;
    wait_slots_at_least(&tx, pre);

    let started = Instant::now();
    player.send(Command::Seek(Duration::from_millis(100))).unwrap();
    let mut seen = Vec::new();
    let mut landed = false;
    while started.elapsed() < Duration::from_secs(2) {
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            landed = matches!(e, Event::Position(p) if p >= Duration::from_millis(90));
            let failed = matches!(e, Event::TrackFailed { .. });
            seen.push(e);
            assert!(!failed, "{seen:?}");
            if landed {
                break;
            }
        }
    }
    assert!(landed, "seek did not return within 2s; saw {seen:?}");

    let post = (FRAMES - SEEK_FRAME) * 2;
    wait_slots_at_least(&tx, pre + post);
    assert_eq!(manual_slots(&tx), pre + post, "pre-seek and post-seek audio should both still be buffered");

    let played = manual_fill(&tx, 256);
    assert_eq!(played.len(), 256 * 2, "first callback returned {} samples", played.len());
    for i in 0..256 {
        assert_eq!(frame_index(played[i * 2]), i64::try_from(SEEK_FRAME + i).unwrap(), "frame {i}");
        assert!(played[i * 2 + 1].abs() < 1e-6, "right channel {}", played[i * 2 + 1]);
    }

    let want = Duration::from_secs_f64(f64::from(u32::try_from(SEEK_FRAME).unwrap() + 256) / f64::from(RATE));
    let deadline = Instant::now() + Duration::from_secs(2);
    while player.state().position + Duration::from_millis(2) < want && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let pos = player.state().position;
    assert!((pos.as_secs_f64() - want.as_secs_f64()).abs() < 0.002, "position {pos:?}, want about {want:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn seek_returns_while_a_full_ring_is_stalled_and_then_plays_the_new_position() {
    // The ring is already full of pre-seek audio and the callback is not running, so the
    // decoder cannot push the post-seek audio until the callback drops the prefix. The seek
    // still returns, the first callback plays none of the old audio, and the next audio is
    // the seek target.
    const RATE: u32 = 48_000;
    const RING_FRAMES: usize = 2_048;
    const FRAMES: usize = 9_600;
    const SEEK_FRAME: i64 = 4_800;
    let dir = scratch("seek-full");
    let wav = dir.join("index.wav");
    write_wav_frame_index(&wav, RATE, FRAMES);

    let (sink, tx) = ManualSink::with_ring_frames(RATE, RING_FRAMES);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));

    let capacity = RING_FRAMES * 2;
    wait_slots_at_least(&tx, capacity);
    assert_eq!(manual_slots(&tx), capacity, "the ring should be full of pre-seek audio");

    let started = Instant::now();
    player.send(Command::Seek(Duration::from_millis(100))).unwrap();
    let mut seen = Vec::new();
    let mut landed = false;
    while started.elapsed() < Duration::from_secs(2) {
        if let Ok(e) = events.recv_timeout(Duration::from_millis(50)) {
            landed = matches!(e, Event::Position(p) if p >= Duration::from_millis(90));
            let failed = matches!(e, Event::TrackFailed { .. });
            seen.push(e);
            assert!(!failed, "{seen:?}");
            if landed {
                break;
            }
        }
    }
    assert!(landed, "seek did not return within 2s; saw {seen:?}");
    assert_eq!(manual_slots(&tx), capacity, "the stalled callback has not freed the ring");

    let flushed = manual_fill(&tx, 256);
    assert!(flushed.is_empty(), "flush callback played {} samples", flushed.len());

    wait_slots_at_least(&tx, 2);
    let played = manual_fill(&tx, 64);
    assert!(played.len() >= 2, "no post-seek audio after the ring was freed");
    assert_eq!(frame_index(played[0]), SEEK_FRAME, "first sample {}", played[0]);
    assert!(played[1].abs() < 1e-6, "right channel {}", played[1]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn dsd64_source_seek_matches_continuous_conversion() {
    let dir = scratch("dsd-seek");
    let dsf = dir.join("sine.dsf");
    write_dsf(&dsf, 1.0, 1000.0, 0.5);

    let mut full_src = source::open(&dsf).unwrap();
    let mut full_pcm = Vec::new();
    while full_src.read(&mut full_pcm).unwrap() > 0 {}

    let mut seek_src = source::open(&dsf).unwrap();
    let target = 20_000u64;
    let landed = seek_src.seek(target).unwrap();
    assert_eq!(landed, target);
    let mut seek_pcm = Vec::new();
    while seek_src.read(&mut seek_pcm).unwrap() > 0 {}

    let expected = &full_pcm[target as usize * 2..];
    assert_eq!(seek_pcm.len(), expected.len());
    let max_diff: f32 = seek_pcm.iter().zip(expected.iter()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(max_diff < 1e-6, "DSD seek mismatch: max diff {max_diff}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn device_format_change_mid_track_rebuilds_at_new_rate_and_keeps_position() {
    let dir = scratch("rate-switch");
    let wav = dir.join("track.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 44_100 * 3);

    // Start playing at 48 kHz (resampled from 44.1 kHz).
    let (sink, rate_switch) = NullSink::new(Pace::RealTime).with_rate(48_000).with_rate_switch();
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_for(&events, |e| {
        matches!(e, Event::State(s) if s.status == Status::Playing
            && s.output.as_ref().is_some_and(|o| o.format == "PCM 48 kHz, 2 ch"))
    });

    // Let playback advance past 350 ms.
    let deadline = Instant::now() + Duration::from_secs(5);
    while player.state().position < Duration::from_millis(350) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let pos_before = player.state().position;
    assert!(pos_before >= Duration::from_millis(350), "position was {pos_before:?}");

    // Simulate a Bluetooth profile switch from 48 kHz to 16 kHz mid-track.
    rate_switch.set_rate(16_000);
    let seen = wait_for(&events, |e| {
        matches!(e, Event::State(s) if s.status == Status::Playing
            && s.output.as_ref().is_some_and(|o| o.format == "PCM 16 kHz, 2 ch"))
    });
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    let pos_after = player.state().position;
    assert!(
        pos_after + Duration::from_millis(50) >= pos_before,
        "position jumped back across rebuild: before {pos_before:?}, after {pos_after:?}"
    );

    // Confirm playback keeps advancing at the new 16 kHz rate.
    let deadline = Instant::now() + Duration::from_secs(5);
    while player.state().position < pos_after + Duration::from_millis(250) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        player.state().position >= pos_after + Duration::from_millis(250),
        "playback stalled after rebuild: {:?}",
        player.state().position
    );

    // Switch again to the source's own 44.1 kHz rate (drops resampler mid-track) and confirm.
    rate_switch.set_rate(44_100);
    let seen2 = wait_for(&events, |e| {
        matches!(e, Event::State(s) if s.status == Status::Playing
            && s.output.as_ref().is_some_and(|o| o.format == "PCM 44.1 kHz, 2 ch" && o.resampled_from.is_none()))
    });
    assert!(!seen2.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen2:?}");

    player.send(Command::Stop).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

fn wait_status(events: &Receiver<Event>, pred: impl Fn(&dsdamp_engine::player::State) -> bool) {
    wait_for(events, |e| matches!(e, Event::State(s) if pred(s)));
}

#[test]
fn format_fields_and_controls_round_trip() {
    let dir = scratch("format");
    let wav = dir.join("tone.wav");
    write_wav(&wav, 8_000);
    let info = source::open(&wav).unwrap().info().clone();
    assert_eq!(info.bit_depth, Some(16));
    assert_eq!(info.bit_rate_bps, Some(44_100 * 2 * 16));

    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let fresh = player.state();
    assert_eq!(fresh.volume_db, 0.0);
    assert_eq!(fresh.balance, 0.0);
    assert!(!fresh.muted);
    assert!(fresh.gain_applied);
    assert!(!fresh.shuffle);
    assert_eq!(fresh.repeat, Repeat::Off);

    let events = player.subscribe();
    player.send(Command::SetVolume(f32::NAN)).unwrap();
    player.send(Command::SetVolume(-100.0)).unwrap();
    wait_status(&events, |s| s.volume_db == VOLUME_MIN_DB);
    player.send(Command::SetVolume(3.0)).unwrap();
    wait_status(&events, |s| s.volume_db == VOLUME_MAX_DB);
    player.send(Command::SetBalance(f32::NAN)).unwrap();
    player.send(Command::SetBalance(4.0)).unwrap();
    wait_status(&events, |s| s.balance == 1.0);
    player.send(Command::SetMute(true)).unwrap();
    wait_status(&events, |s| s.muted && s.gain_applied && s.volume_db == VOLUME_MAX_DB);
    player.send(Command::CycleRepeat).unwrap();
    wait_status(&events, |s| s.repeat == Repeat::All);
    player.send(Command::ToggleShuffle).unwrap();
    wait_status(&events, |s| s.shuffle);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn queue_edits_do_not_restart_a_paused_track() {
    let dir = scratch("edits");
    let paths: Vec<_> = (0..4).map(|n| dir.join(format!("{n}.wav"))).collect();
    for path in &paths {
        write_wav(path, 44_100 * 3);
    }
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(paths[..3].to_vec())).unwrap();
    wait_status(&events, |s| s.status == Status::Playing);
    player.send(Command::Pause).unwrap();
    wait_status(&events, |s| s.status == Status::Paused);
    let held = player.state().position;
    player.send(Command::Enqueue(vec![paths[3].clone()])).unwrap();
    wait_status(&events, |s| s.queue.len() == 4 && s.status == Status::Paused);
    let after = player.state();
    assert_eq!(after.index, Some(0));
    assert_eq!(after.position, held);
    player.send(Command::Remove(vec![2])).unwrap();
    wait_status(&events, |s| s.queue.len() == 3 && s.status == Status::Paused);
    assert_eq!(player.state().index, Some(0));
    assert_eq!(player.state().position, held);
    player.send(Command::Move { from: 1, to: 2 }).unwrap();
    wait_status(&events, |s| s.queue.len() == 3 && s.index == Some(0) && s.status == Status::Paused);
    assert_eq!(player.state().position, held);
    player.send(Command::PlayIndex(2)).unwrap();
    wait_status(&events, |s| s.index == Some(2) && s.status == Status::Playing);
    assert!(player.state().position < Duration::from_millis(500));
    player.send(Command::PlayIndex(9)).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(player.state().index, Some(2));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn removing_the_current_entry_starts_the_next() {
    let dir = scratch("remove-current");
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    write_wav(&a, 44_100 * 3);
    write_wav(&b, 44_100 * 3);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![a, b.clone()])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && s.index == Some(0));
    player.send(Command::Remove(vec![0])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && s.track.as_ref().is_some_and(|t| t.path == b));
    assert_eq!(player.state().index, Some(0));
    assert_eq!(player.state().queue.len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn shuffle_previous_retraces_and_repeat_one_holds() {
    let dir = scratch("shuffle");
    let paths: Vec<_> = (0..3).map(|n| dir.join(format!("{n}.wav"))).collect();
    for path in &paths {
        write_wav(path, 44_100 * 3);
    }
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(paths.clone())).unwrap();
    wait_status(&events, |s| s.status == Status::Playing);
    player.send(Command::Pause).unwrap();
    wait_status(&events, |s| s.status == Status::Paused);
    player.send(Command::SetShuffle(true)).unwrap();
    wait_status(&events, |s| s.shuffle && s.index == Some(0) && s.status == Status::Paused);
    player.send(Command::Next).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && s.index != Some(0));
    let first = player.state().index;
    player.send(Command::Next).unwrap();
    wait_status(&events, |s| s.index != first);
    let second = player.state().index;
    player.send(Command::Previous).unwrap();
    wait_status(&events, |s| s.index == first);
    player.send(Command::Previous).unwrap();
    wait_status(&events, |s| s.index == Some(0));
    player.send(Command::Next).unwrap();
    wait_status(&events, |s| s.index == first);
    assert_ne!(second, first);
    drop(player);

    let short = dir.join("short.wav");
    write_wav(&short, 4_000);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::SetRepeat(Repeat::One)).unwrap();
    player.send(Command::Open(vec![short])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && s.repeat == Repeat::One);
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if let Ok(Event::QueueEnded) = events.recv_timeout(Duration::from_millis(20)) {
            panic!("repeat one ended the queue");
        }
    }
    assert_eq!(player.state().status, Status::Playing);
    player.send(Command::SetRepeat(Repeat::Off)).unwrap();
    wait_for(&events, |e| *e == Event::QueueEnded);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn volume_scales_pcm_and_is_unavailable_for_dsd_delivery() {
    let dir = scratch("volume");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 4_000);
    let unity = capture(&wav, |player| {
        player.send(Command::SetVolume(0.0)).unwrap();
    });
    let quiet = capture(&wav, |player| {
        player.send(Command::SetVolume(-6.0)).unwrap();
    });
    let scale = 10f32.powf(-6.0 / 20.0);
    let mut compared = 0;
    for (full, scaled) in unity.iter().zip(quiet.iter()) {
        if full.abs() > 1e-3 {
            assert!((scaled / full - scale).abs() < 1e-3, "{scaled} / {full}");
            compared += 1;
        }
    }
    assert!(compared > 100, "only compared {compared} samples");

    let muted = capture(&wav, |player| {
        player.send(Command::SetMute(true)).unwrap();
    });
    assert!(muted.iter().all(|s| s.abs() < 1e-5));

    let sided = capture(&wav, |player| {
        player.send(Command::SetBalance(1.0)).unwrap();
    });
    let left: Vec<_> = sided.iter().step_by(2).copied().collect();
    let right: Vec<_> = sided.iter().skip(1).step_by(2).copied().collect();
    assert!(left.iter().all(|s| s.abs() < 1e-5));
    assert!(right.iter().any(|s| s.abs() > 1e-2));

    let player =
        Player::spawn(Box::new(DsdDelivery { inner: LocalRenderer::new(NullSink::new(Pace::RealTime)) }))
            .unwrap();
    let events = player.subscribe();
    player.send(Command::SetVolume(-6.0)).unwrap();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing);
    let state = player.state();
    assert!(!state.gain_applied);
    assert_eq!(state.volume_db, -6.0);
    assert_eq!(state.output.as_ref().map(|o| o.delivery), Some(Delivery::Dsd));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bit_perfect_bypasses_volume_and_eq_and_refuses_resampling() {
    let dir = scratch("bit-perfect");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 4_000);
    let unity = capture(&wav, |_| {});
    let exact = capture(&wav, |player| {
        player.send(Command::SetVolume(-20.0)).unwrap();
        player.send(Command::SetBalance(0.5)).unwrap();
        player.send(Command::SetEqPreset(Preset::Rock)).unwrap();
        player.send(Command::SetBitPerfect(true)).unwrap();
    });
    assert_eq!(unity.len(), exact.len());
    assert!(unity.iter().zip(&exact).all(|(a, b)| a.to_bits() == b.to_bits()), "samples changed");

    // The device takes 48 kHz only: the 44.1 kHz track fails instead of being resampled.
    let player =
        Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced).with_rate(48_000)))).unwrap();
    let events = player.subscribe();
    player.send(Command::SetVolume(-6.0)).unwrap();
    player.send(Command::SetBitPerfect(true)).unwrap();
    player.send(Command::Open(vec![wav])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    let failed = seen.iter().find_map(|e| match e {
        Event::TrackFailed { error, .. } => Some(error.clone()),
        _ => None,
    });
    assert!(failed.as_deref().is_some_and(|e| e.contains("bit-perfect")), "{seen:?}");
    let state = player.state();
    assert!(state.bit_perfect && !state.gain_applied);
    assert_eq!(state.volume_db, -6.0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn headroom_applies_on_dsp_paths_and_fixed_volume_holds_unity() {
    let dir = scratch("headroom");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 4_000);
    // A plain path: headroom changes nothing, and fixed volume ignores the volume setting.
    let unity = capture(&wav, |_| {});
    let plain = capture(&wav, |player| {
        player.send(Command::SetHeadroom(-6.0)).unwrap();
        player.send(Command::SetVolume(-20.0)).unwrap();
        player.send(Command::SetFixedVolume(true)).unwrap();
    });
    assert!(unity.iter().zip(&plain).all(|(a, b)| a.to_bits() == b.to_bits()), "plain path changed");

    // A resampled path (44.1 kHz into a 48 kHz device) gets the headroom.
    let resampled = |headroom: f32| {
        let (sink, captured, _) = CaptureSink::new(48_000, Pace::Unpaced);
        let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
        let events = player.subscribe();
        player.send(Command::SetHeadroom(headroom)).unwrap();
        player.send(Command::Open(vec![wav.clone()])).unwrap();
        wait_for(&events, |e| *e == Event::QueueEnded);
        assert_eq!(player.state().headroom_db, headroom);
        captured.lock().unwrap().iter().fold(0.0f32, |m, s| m.max(s.abs()))
    };
    let (full, down) = (resampled(0.0), resampled(-6.0));
    let ratio = down / full;
    assert!((ratio - 10f32.powf(-6.0 / 20.0)).abs() < 0.01, "{ratio}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_peak_guard_works_on_dsp_paths_only() {
    let dir = scratch("peak-guard");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 997.0, 0, 30_000);
    let unity = capture(&wav, |_| {});
    let plain = capture(&wav, |player| player.send(Command::SetPeakGuard(true)).unwrap());
    assert!(unity.iter().zip(&plain).all(|(a, b)| a.to_bits() == b.to_bits()), "plain path changed");
    let exact = capture(&wav, |player| {
        player.send(Command::SetPeakGuard(true)).unwrap();
        player.send(Command::SetEqPreset(Preset::Rock)).unwrap();
        player.send(Command::SetBitPerfect(true)).unwrap();
    });
    assert!(unity.iter().zip(&exact).all(|(a, b)| a.to_bits() == b.to_bits()), "bit-perfect changed");

    let boosted = |guard: bool| {
        let (sink, captured, _) = CaptureSink::new(48_000, Pace::RealTime);
        let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
        let events = player.subscribe();
        player.send(Command::SetPeakGuard(guard)).unwrap();
        player.send(Command::SetPreamp(12.0)).unwrap();
        player.send(Command::SetEqEnabled(true)).unwrap();
        player.send(Command::Open(vec![wav.clone()])).unwrap();
        // Read while it plays: the counters go with the stream.
        let mut last = (0, player.peak_guard());
        while events.try_iter().all(|e| e != Event::QueueEnded) {
            let now = (player.clipped_samples(), player.peak_guard());
            if now.1.true_peak_db.is_some() || now.0 > 0 {
                last = now;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(player.state().peak_guard, guard);
        let peak = captured.lock().unwrap().iter().fold(0.0f32, |m, s| m.max(s.abs()));
        (last.0, last.1, peak)
    };
    let (clipped, report, peak) = boosted(false);
    assert!(clipped > 0 && peak == 1.0 && !report.active, "{clipped} {report:?} {peak}");
    let (clipped, report, peak) = boosted(true);
    assert!(clipped == 0 && peak < 0.98, "{clipped} {peak}");
    assert!(report.active && report.limited_frames > 0 && report.max_reduction_db > 1.0, "{report:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_prefetched_entry_of_another_rate_plays_whole() {
    let dir = scratch("prefetch");
    let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
    write_wav_frame_index(&a, 44_100, 3_000);
    write_wav_frame_index(&b, 48_000, 6_000);
    let (sink, captured, _) = CaptureSink::new(0, Pace::Unpaced);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![a, b])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    // Left channel: 0..3000, then the switch silence, then 0..6000 with nothing lost.
    let left: Vec<i64> = captured.lock().unwrap().iter().step_by(2).map(|s| frame_index(*s)).collect();
    let second = left.iter().rposition(|i| *i == 0).unwrap();
    let want: Vec<i64> = (0..6_000).collect();
    assert_eq!(&left[second..], &want[..], "second track lost or reordered frames");
    let _ = std::fs::remove_dir_all(dir);
}

/// The longest run of exact zeros in `samples`.
fn longest_zero_run(samples: &[f32]) -> usize {
    let (mut best, mut run) = (0, 0);
    for s in samples {
        run = if *s == 0.0 { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

#[test]
fn a_rate_change_between_tracks_starts_with_silence() {
    let dir = scratch("switch-silence");
    let (a, b, c) = (dir.join("a.wav"), dir.join("b.wav"), dir.join("c.wav"));
    write_wav_sine(&a, 44_100, 441.0, 1, 4_410);
    write_wav_sine(&b, 44_100, 441.0, 1, 4_410);
    write_wav_sine(&c, 48_000, 480.0, 1, 4_800);
    let play = |files: Vec<PathBuf>| {
        let (sink, captured, _) = CaptureSink::new(0, Pace::Unpaced);
        let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
        let events = player.subscribe();
        player.send(Command::Open(files)).unwrap();
        let seen = wait_for(&events, |e| *e == Event::QueueEnded);
        assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
        captured.lock().unwrap().clone()
    };
    // Same format: no added silence (a sine at a whole number of cycles per 100 frames
    // only touches zero on single samples).
    let same = play(vec![a.clone(), b]);
    assert!(longest_zero_run(&same) < 16, "{}", longest_zero_run(&same));
    // 44.1 kHz then 48 kHz: about 200 ms of silence (stereo) before the second track.
    let switched = play(vec![a, c]);
    let want = (FORMAT_SWITCH_SILENCE.as_secs_f64() * 48_000.0) as usize * 2;
    let run = longest_zero_run(&switched);
    assert!(run >= want && run < want + 64, "{run} vs {want}");
    let _ = std::fs::remove_dir_all(dir);
}

fn capture(path: &Path, prepare: impl FnOnce(&Player)) -> Vec<f32> {
    let (sink, captured, _) = CaptureSink::new(44_100, Pace::Unpaced);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    prepare(&player);
    player.send(Command::Open(vec![path.to_path_buf()])).unwrap();
    wait_for(&events, |e| *e == Event::QueueEnded);
    captured.lock().unwrap().clone()
}

/// Reports every local stream as native DSD so gain is stored and not applied.
#[derive(Debug)]
struct DsdDelivery {
    inner: LocalRenderer<NullSink>,
}

impl Renderer for DsdDelivery {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        let mut info = self.inner.start(source)?;
        info.delivery = Delivery::Dsd;
        Ok(info)
    }

    fn start_gapless(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
    ) -> dsdamp_engine::Result<(OutputInfo, bool)> {
        let (mut info, queued) = self.inner.start_gapless(source, next)?;
        info.delivery = Delivery::Dsd;
        Ok((info, queued))
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        self.inner.set_paused(paused)
    }

    fn stop(&mut self) {
        self.inner.stop();
    }

    fn poll(&mut self) -> dsdamp_engine::Result<dsdamp_engine::renderer::Progress> {
        let mut progress = self.inner.poll()?;
        if let Some(info) = &mut progress.output {
            info.delivery = Delivery::Dsd;
        }
        Ok(progress)
    }

    fn set_gain(&mut self, gain: dsdamp_sink::pcm::Gain, snap: bool) {
        self.inner.set_gain(gain, snap);
    }
}

#[test]
fn equalizer_commands_round_trip_and_a_zero_curve_is_bit_exact() {
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    assert!(!player.state().equalizer.on);
    assert_eq!(player.state().equalizer.preamp_db, 0.0);
    player.send(Command::SetPreamp(f32::NAN)).unwrap();
    player.send(Command::SetPreamp(40.0)).unwrap();
    wait_status(&events, |s| s.equalizer.preamp_db == EQ_MAX_DB);
    player.send(Command::SetEqBand { band: 2, db: -40.0 }).unwrap();
    wait_status(&events, |s| s.equalizer.bands_db[2] == EQ_MIN_DB);
    player.send(Command::SetEqBand { band: 30, db: 3.0 }).unwrap();
    player.send(Command::SetEqEnabled(false)).unwrap();
    wait_status(&events, |s| !s.equalizer.on && s.equalizer.bands_db[2] == EQ_MIN_DB);
    assert_eq!(player.state().equalizer.bands_db.iter().filter(|db| **db != 0.0).count(), 1);
    player.send(Command::SetEqPreset(Preset::Rock)).unwrap();
    wait_status(&events, |s| s.equalizer.on && s.equalizer.bands_db == Preset::Rock.bands());
    assert_eq!(player.state().equalizer.preamp_db, EQ_MAX_DB);
    player.send(Command::SetEqPreset(Preset::Flat)).unwrap();
    wait_status(&events, |s| s.equalizer.on && s.equalizer.bands_db.iter().all(|db| *db == 0.0));
    assert_eq!(player.state().equalizer.preamp_db, EQ_MAX_DB);
    drop(player);

    let dir = scratch("eq");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 4_000);
    let unity = capture(&wav, |_| {});
    let flat = capture(&wav, |player| {
        player.send(Command::SetEqEnabled(true)).unwrap();
    });
    assert_eq!(unity, flat);
    let quiet = capture(&wav, |player| {
        player.send(Command::SetEqEnabled(true)).unwrap();
        player.send(Command::SetPreamp(-6.0)).unwrap();
    });
    let scale = 10f32.powf(-6.0 / 20.0);
    let mut compared = 0;
    for (full, scaled) in unity.iter().zip(quiet.iter()) {
        if full.abs() > 1e-3 {
            assert!((scaled / full - scale).abs() < 1e-3, "{scaled} / {full}");
            compared += 1;
        }
    }
    assert!(compared > 100, "only compared {compared} samples");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn visualiser_follows_pcm_and_dsd_publishes_nothing() {
    let dir = scratch("vis");
    let wav = dir.join("sine.wav");
    write_wav_sine(&wav, 44_100, 440.0, 0, 88_200);
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav.clone()])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && s.gain_applied);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut vis = player.visualiser();
    while Instant::now() < deadline {
        vis = player.visualiser();
        if vis.levels.iter().any(|level| *level > 0.01) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!vis.samples.is_empty(), "no visualiser frames");
    assert!(vis.levels.iter().any(|level| *level > 0.01), "{:?}", vis.levels);
    assert!(vis.rate > 0);
    drop(player);

    let player =
        Player::spawn(Box::new(DsdDelivery { inner: LocalRenderer::new(NullSink::new(Pace::RealTime)) }))
            .unwrap();
    let events = player.subscribe();
    player.send(Command::SetPreamp(6.0)).unwrap();
    player.send(Command::SetEqPreset(Preset::Classical)).unwrap();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_status(&events, |s| s.status == Status::Playing && !s.gain_applied);
    std::thread::sleep(Duration::from_millis(200));
    let state = player.state();
    assert!(state.equalizer.on);
    assert_eq!(state.equalizer.preamp_db, 6.0);
    assert_eq!(state.equalizer.bands_db, Preset::Classical.bands());
    assert!(player.visualiser().samples.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

/// Three short WAV files in a fresh directory.
fn queue_of_three(name: &str) -> (PathBuf, Vec<PathBuf>) {
    let dir = scratch(name);
    let paths: Vec<_> = (1..=3).map(|i| dir.join(format!("{i}.wav"))).collect();
    for path in &paths {
        write_wav(path, 8_000);
    }
    (dir, paths)
}

/// How a stand-in network output fails.
#[derive(Debug)]
enum FakeNet {
    /// `start_gapless` fails with a connection refusal, without opening a socket.
    ///
    /// A real connect to a closed loopback port is not refused at once on every OS, so the
    /// test builds that error itself.
    Refusing,
    /// The device accepts the track, then disappears on the next poll.
    Unplugged,
    /// The device answered and refused this track. Later tracks play.
    RefuseTrack,
}

/// A network output that never encodes. It only reports reachability.
#[derive(Debug)]
struct FakeNetwork {
    mode: FakeNet,
    starts: Arc<AtomicUsize>,
}

impl FakeNetwork {
    fn refusing() -> (FakeNetwork, Arc<AtomicUsize>) {
        Self::boxed(FakeNet::Refusing)
    }

    fn unplugged() -> (FakeNetwork, Arc<AtomicUsize>) {
        Self::boxed(FakeNet::Unplugged)
    }

    fn refuse_track() -> (FakeNetwork, Arc<AtomicUsize>) {
        Self::boxed(FakeNet::RefuseTrack)
    }

    fn boxed(mode: FakeNet) -> (FakeNetwork, Arc<AtomicUsize>) {
        let starts = Arc::new(AtomicUsize::new(0));
        (FakeNetwork { mode, starts: Arc::clone(&starts) }, starts)
    }
}

/// The refusal a closed control port would return, built here so the test does not wait
/// on the operating system's connect timeout.
fn refused_output() -> dsdamp_engine::Result<OutputInfo> {
    let refused = std::io::Error::new(ErrorKind::ConnectionRefused, "connection refused");
    Err(Error::OutputUnavailable(format!("speaker cannot be reached: {refused}")))
}

impl Renderer for FakeNetwork {
    fn name(&self) -> String {
        "network".to_owned()
    }

    fn start(&mut self, source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        let _ = source;
        let n = self.starts.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            FakeNet::Refusing => refused_output(),
            FakeNet::Unplugged => Ok(OutputInfo::new("usb", "PCM 44.1 kHz, 2 ch")),
            FakeNet::RefuseTrack if n == 0 => Err(Error::Renderer("the device refused the track".to_owned())),
            FakeNet::RefuseTrack => Ok(OutputInfo::new("speaker", "FLAC")),
        }
    }

    fn start_gapless(
        &mut self,
        source: Box<dyn Source>,
        next: Option<Box<dyn Source>>,
    ) -> dsdamp_engine::Result<(OutputInfo, bool)> {
        let _ = next;
        self.start(source).map(|info| (info, false))
    }

    fn set_paused(&mut self, _paused: bool) -> dsdamp_engine::Result<()> {
        Ok(())
    }

    fn stop(&mut self) {}

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        match self.mode {
            FakeNet::Unplugged => {
                Err(Error::Output(dsdamp_sink::Error::Device("the device was unplugged".to_owned())))
            }
            FakeNet::RefuseTrack => Ok(Progress::new(Duration::ZERO, true)),
            FakeNet::Refusing => Ok(Progress::default()),
        }
    }
}

#[test]
fn unreachable_output_fails_once_and_stops_the_queue() {
    let (dir, paths) = queue_of_three("unreachable");
    let (renderer, starts) = FakeNetwork::refusing();
    let player = Player::spawn(Box::new(renderer)).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(paths)).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::OutputLost { .. }));
    assert_eq!(starts.load(Ordering::SeqCst), 1, "later tracks were started");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(starts.load(Ordering::SeqCst), 1, "the queue kept trying the dead output");
    let lost: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            Event::OutputLost { error } => Some(error.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(lost.len(), 1, "{seen:?}");
    assert!(lost[0].contains("speaker cannot be reached"), "{}", lost[0]);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. } | Event::QueueEnded)), "{seen:?}");
    let state = player.state();
    assert_eq!(state.status, Status::Stopped);
    assert_eq!(state.index, Some(0));
    assert_eq!(state.queue.len(), 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unplugged_device_stops_the_queue_once() {
    let (dir, paths) = queue_of_three("unplugged");
    let (renderer, starts) = FakeNetwork::unplugged();
    let player = Player::spawn(Box::new(renderer)).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(paths)).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::OutputLost { .. }));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(starts.load(Ordering::SeqCst), 1, "later tracks were started");
    assert_eq!(seen.iter().filter(|e| matches!(e, Event::OutputLost { .. })).count(), 1);
    assert!(!seen.iter().any(|e| matches!(e, Event::QueueEnded)), "{seen:?}");
    assert_eq!(player.state().status, Status::Stopped);
    assert_eq!(player.state().index, Some(0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn track_refusal_still_skips_to_the_next_file() {
    let (dir, paths) = queue_of_three("refuse-track");
    let (renderer, starts) = FakeNetwork::refuse_track();
    let player = Player::spawn(Box::new(renderer)).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(paths)).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert_eq!(starts.load(Ordering::SeqCst), 3);
    let failed = seen.iter().filter(|e| matches!(e, Event::TrackFailed { .. })).count();
    assert_eq!(failed, 1, "{seen:?}");
    assert!(!seen.iter().any(|e| matches!(e, Event::OutputLost { .. })), "{seen:?}");
    assert_eq!(player.state().status, Status::Stopped);
    let _ = std::fs::remove_dir_all(dir);
}

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
        }
    }
    crc
}

/// Writes a valid 16-bit stereo 44.1 kHz FLAC file containing `blocks` fixed-size 256-frame
/// verbatim blocks while stating `declared_frames` in STREAMINFO (0 means unknown length).
/// Frame `i` carries `((i + 1) as i16)` on the left and `-((i + 1) as i16)` on the right.
fn write_flac_blocks(path: &PathBuf, declared_frames: u64, blocks: usize) {
    assert!(blocks < 128);
    let block_size = 256u16;
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    // Last metadata block (0x80) of type STREAMINFO (0), length 34.
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    out.extend_from_slice(&block_size.to_be_bytes());
    out.extend_from_slice(&block_size.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let packed = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | (declared_frames & ((1u64 << 36) - 1));
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]);

    for b in 0..blocks {
        let mut frame = Vec::new();
        // Sync + fixed blocksize, 256 samples @ 44.1 kHz, 2 independent channels 16-bit.
        frame.extend_from_slice(&[0xFF, 0xF8, 0x89, 0x18, b as u8]);
        frame.push(flac_crc8(&frame));
        let base = b * usize::from(block_size);
        // Left channel: verbatim subframe (0x02).
        frame.push(0x02);
        for k in 0..usize::from(block_size) {
            let sample = (base + k + 1) as i16;
            frame.extend_from_slice(&sample.to_be_bytes());
        }
        // Right channel: verbatim subframe (0x02).
        frame.push(0x02);
        for k in 0..usize::from(block_size) {
            let sample = -((base + k + 1) as i16);
            frame.extend_from_slice(&sample.to_be_bytes());
        }
        let crc = flac_crc16(&frame);
        frame.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&frame);
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn flac_stops_at_header_length_when_frames_exceed_streaminfo() {
    let dir = scratch("flac-header-len");
    let flac = dir.join("short.flac");
    // STREAMINFO states 100 samples, while the single audio frame carries 256.
    write_flac_blocks(&flac, 100, 1);

    let mut src = source::open(&flac).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, Container::Flac);
    assert_eq!((info.channels, info.rate, info.frames), (2, 44_100, 100));
    let mut pcm = Vec::new();
    while src.read(&mut pcm).unwrap() > 0 {}
    assert_eq!(pcm.len(), 100 * 2, "read delivered {} frames, expected 100", pcm.len() / 2);
    // Verify the first and last delivered samples match frames 0 and 99.
    let scale = 1.0f32 / 32_768.0;
    assert!((pcm[0] - scale).abs() < 1e-6);
    assert!((pcm[1] + scale).abs() < 1e-6);
    assert!((pcm[99 * 2] - 100.0 * scale).abs() < 1e-6);
    assert!((pcm[99 * 2 + 1] + 100.0 * scale).abs() < 1e-6);

    // Seeking within the declared length stops at the declared length too.
    assert_eq!(src.seek(50).unwrap(), 50);
    let mut tail = Vec::new();
    while src.read(&mut tail).unwrap() > 0 {}
    assert_eq!(tail.len(), 50 * 2, "read after seek(50) delivered {} frames", tail.len() / 2);
    assert!((tail[0] - 51.0 * scale).abs() < 1e-6);

    // Seeking past the declared length clamps to 100 and delivers nothing.
    assert_eq!(src.seek(200).unwrap(), 100);
    let mut empty = Vec::new();
    assert_eq!(src.read(&mut empty).unwrap(), 0);

    // Playing through the player stops at the declared 100 frames.
    let (sink, captured, _) = CaptureSink::new(44_100, Pace::Unpaced);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![flac])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    assert_eq!(captured.lock().unwrap().len(), 100 * 2);

    // Multi-block FLAC declaring 300 frames across two 256-frame blocks (512 encoded).
    let multi = dir.join("multi.flac");
    write_flac_blocks(&multi, 300, 2);
    let mut src_m = source::open(&multi).unwrap();
    assert_eq!(src_m.info().frames, 300);
    let mut pcm_m = Vec::new();
    while src_m.read(&mut pcm_m).unwrap() > 0 {}
    assert_eq!(pcm_m.len(), 300 * 2, "read delivered {} frames, expected 300", pcm_m.len() / 2);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flac_with_unknown_header_length_plays_every_frame() {
    let dir = scratch("flac-unknown-len");
    let flac = dir.join("unknown.flac");
    // STREAMINFO states 0 (unknown total), while two 256-frame blocks carry 512 frames.
    write_flac_blocks(&flac, 0, 2);

    let mut src = source::open(&flac).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, Container::Flac);
    // dsd2pcm counts all frames on open when STREAMINFO's total is 0.
    assert_eq!((info.channels, info.rate, info.frames), (2, 44_100, 512));
    let mut pcm = Vec::new();
    while src.read(&mut pcm).unwrap() > 0 {}
    assert_eq!(pcm.len(), 512 * 2);
    let scale = 1.0f32 / 32_768.0;
    assert!((pcm[511 * 2] - 512.0 * scale).abs() < 1e-6);

    assert_eq!(src.seek(200).unwrap(), 200);
    let mut tail = Vec::new();
    while src.read(&mut tail).unwrap() > 0 {}
    assert_eq!(tail.len(), 312 * 2);
    assert!((tail[0] - 201.0 * scale).abs() < 1e-6);

    let _ = std::fs::remove_dir_all(dir);
}

/// Loads `paths` as a saved queue.
fn load(player: &Player, paths: Vec<PathBuf>, index: Option<usize>, position: Duration) {
    let meta = std::collections::BTreeMap::new();
    player.send(Command::LoadQueue { paths, meta, index, position }).unwrap();
}

/// The player's state once every command sent so far has run.
fn settled(player: &Player) -> dsdamp_engine::player::State {
    let events = player.subscribe();
    let marker = if player.state().headroom_db == -1.0 { -2.0 } else { -1.0 };
    player.send(Command::SetHeadroom(marker)).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.headroom_db == marker));
    player.state()
}

#[test]
fn a_loaded_queue_is_silent_and_keeps_missing_files() {
    let (dir, mut files) = queue_of_three("load-silent");
    files.insert(1, dir.join("gone.wav"));
    let (sink, captured, _) = CaptureSink::new(44_100, Pace::RealTime);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    load(&player, files.clone(), Some(1), Duration::from_millis(40));
    let s = settled(&player);
    assert_eq!((s.status, s.index, s.position), (Status::Stopped, Some(1), Duration::from_millis(40)));
    assert_eq!(s.queue, files);
    std::thread::sleep(Duration::from_millis(100));
    assert!(captured.lock().unwrap().is_empty());
    assert!(events.try_iter().all(|e| matches!(e, Event::State(s) if s.status == Status::Stopped)));

    // The missing entry fails when it is played; the next one starts at its beginning.
    player.send(Command::Play).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    assert!(seen.iter().any(|e| matches!(e, Event::TrackFailed { path, .. } if *path == files[1])));
    let Some(Event::State(s)) = seen.last() else { panic!("no state") };
    assert_eq!((s.index, s.position), (Some(2), Duration::ZERO));

    // An index past the end is no index, and loading over a playing queue stops it.
    load(&player, files.clone(), Some(9), Duration::from_secs(1));
    let s = settled(&player);
    assert_eq!((s.status, s.index, s.position), (Status::Stopped, None, Duration::ZERO));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_loaded_queue_resumes_at_its_place_without_a_sound_from_the_start() {
    let dir = scratch("load-resume");
    let path = dir.join("index.wav");
    write_wav_frame_index(&path, 44_100, 30_000);
    let (sink, captured, _) = CaptureSink::new(44_100, Pace::RealTime);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    load(&player, vec![path.clone()], Some(0), Duration::from_millis(500));
    player.send(Command::Play).unwrap();
    wait_for(&events, |e| matches!(e, Event::QueueEnded));
    let left: Vec<i64> = captured.lock().unwrap().iter().step_by(2).map(|s| frame_index(*s)).collect();
    let first = left.iter().copied().find(|i| *i != 0).unwrap();
    assert!((22_000..22_100).contains(&first), "sound began at frame {first}");
    assert!(left.iter().all(|i| *i == 0 || *i >= first), "a sound from before the saved place");
    assert_eq!(left.iter().max(), Some(&29_999));

    // A place past the end of the file starts it from the beginning.
    load(&player, vec![path], Some(0), Duration::from_secs(60));
    player.send(Command::Play).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    assert!(matches!(seen.last(), Some(Event::State(s)) if s.position == Duration::ZERO));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn moving_to_another_entry_forgets_the_loaded_place() {
    let (dir, files) = queue_of_three("load-move");
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::RealTime)))).unwrap();
    load(&player, files.clone(), Some(1), Duration::from_millis(50));
    // Edits around the entry keep its place.
    player.send(Command::Move { from: 1, to: 0 }).unwrap();
    let s = settled(&player);
    assert_eq!((s.index, s.position), (Some(0), Duration::from_millis(50)));
    player.send(Command::Next).unwrap();
    let s = settled(&player);
    assert_eq!((s.status, s.index, s.position), (Status::Stopped, Some(1), Duration::ZERO));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unreachable_output_keeps_the_loaded_place() {
    let (dir, files) = queue_of_three("load-lost");
    let player = Player::spawn(Box::new(LocalRenderer::new(ClosedSink))).unwrap();
    let events = player.subscribe();
    load(&player, files, Some(2), Duration::from_millis(70));
    player.send(Command::Play).unwrap();
    wait_for(&events, |e| matches!(e, Event::OutputLost { .. }));
    let s = settled(&player);
    assert_eq!((s.status, s.index, s.position), (Status::Stopped, Some(2), Duration::from_millis(70)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An output with no device behind it.
#[derive(Debug)]
struct ClosedSink;

impl PcmSink for ClosedSink {
    fn name(&self) -> String {
        "no device".to_owned()
    }

    fn open(&mut self, _spec: StreamSpec) -> dsdamp_sink::Result<PcmStream> {
        Err(dsdamp_sink::Error::Device("unplugged".to_owned()))
    }
}
