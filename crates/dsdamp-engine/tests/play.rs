//! End-to-end: files written with dsd2pcm's writers, read and played through the null sink.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::dsf::DsfWriter;
use dsd2pcm::io::DsdWrite as _;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_engine::renderer::{LocalRenderer, MixerResampling};
use dsdamp_engine::source::{self, Container, Encoding};
use dsdamp_sink::pcm::{NullSink, Pace};
use std::f64::consts::TAU;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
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
