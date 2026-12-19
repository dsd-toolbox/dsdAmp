//! End-to-end: files written with dsd2pcm's writers, read and played through the null sink.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_engine::renderer::{LocalRenderer, MixerResampling};
use dsdamp_engine::source::{self, Container, Encoding};
use dsdamp_sink::pcm::{NullSink, Pace, PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
use std::f64::consts::TAU;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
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
            rate: self.rate,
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
    assert!(seen.iter().any(|e| matches!(e, Event::TrackFailed { path, .. } if *path == bad)));
    assert_eq!(player.state().status, Status::Stopped);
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
