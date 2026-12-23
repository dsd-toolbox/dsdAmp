//! Room correction through the player: what reaches the output, and when.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_engine::player::{Command, Event, Player, Status};
use dsdamp_engine::renderer::{LocalRenderer, MixerResampling};
use dsdamp_sink::pcm::{NullSink, Pace, PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const RATE: u32 = 44_100;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsdamp-room-play-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
    let raw: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let out = BufWriter::new(File::create(path).unwrap());
    let mut w = WavWriter::new(out, WavFormat::F32, channels, rate).unwrap();
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
}

/// A filter that only scales by `gain`, `delay` samples late.
fn write_gain(path: &Path, gain: f32, delay: usize) {
    let mut h = vec![0.0; delay + 500];
    h[delay] = gain;
    write(path, RATE, 1, &h);
}

/// Stereo noise, never silent.
fn noise(frames: usize) -> Vec<f32> {
    let mut seed = 1u32;
    (0..2 * frames)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            0.1 + (f64::from(seed) / f64::from(u32::MAX)) as f32 * 0.5
        })
        .collect()
}

/// Records what the output plays.
#[derive(Clone, Debug, Default)]
struct Capture {
    /// The device's only rate; any rate when `None`.
    rate: Option<u32>,
    real_time: bool,
    heard: Arc<Mutex<Vec<f32>>>,
}

struct Running(Arc<AtomicBool>, Option<JoinHandle<()>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

impl PcmSink for Capture {
    fn name(&self) -> String {
        "capture".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> dsdamp_sink::Result<PcmStream> {
        let info = StreamInfo {
            channels: spec.channels,
            rate: self.rate.unwrap_or(spec.rate),
            device: self.name(),
            mixer: MixerResampling::None,
        };
        let (producer, mut ring) = ring_for(&info);
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, out, counters) = (Arc::clone(&stop), Arc::clone(&self.heard), Arc::clone(&shared));
        let (channels, frames) = (usize::from(info.channels), 256);
        let period = Duration::from_secs_f64(frames as f64 / f64::from(info.rate));
        let real_time = self.real_time;
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0.0f32; frames * channels];
            while !stopped.load(Ordering::Relaxed) {
                let got = fill(&mut ring, &counters, channels, &mut buf);
                out.lock().unwrap().extend_from_slice(&buf[..got * channels]);
                if real_time || got == 0 {
                    std::thread::sleep(if real_time { period } else { Duration::from_millis(1) });
                }
            }
        });
        Ok(PcmStream::new(info, producer, shared, Box::new(Running(stop, Some(thread)))))
    }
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

/// Sends `setup`, plays `files` to the end and returns what was heard.
fn play(sink: Capture, setup: &[Command], files: &[&Path]) -> Vec<f32> {
    let heard = Arc::clone(&sink.heard);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    for command in setup {
        player.send(command.clone()).unwrap();
    }
    player.send(Command::Open(files.iter().map(|p| p.to_path_buf()).collect())).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    drop(player);
    heard.lock().unwrap().clone()
}

fn scaled(x: &[f32], by: f32) -> Vec<f32> {
    x.iter().map(|v| v * by).collect()
}

#[test]
fn off_is_bit_exact_and_on_is_heard_without_the_delay() {
    let dir = scratch("off");
    let (wav, half) = (dir.join("a.wav"), dir.join("half.wav"));
    let music = noise(9_000);
    write(&wav, RATE, 2, &music);
    write_gain(&half, 0.5, 300);
    let set = Command::SetRoomFilter(Some(half.clone()));
    let off = Command::SetRoomEnabled(false);
    assert_eq!(play(Capture::default(), &[], &[&wav]), music);
    assert_eq!(play(Capture::default(), &[set.clone(), off.clone()], &[&wav]), music);
    assert_eq!(play(Capture::default(), &[set.clone(), Command::SetBitPerfect(true)], &[&wav]), music);
    assert_eq!(play(Capture::default(), &[set.clone(), Command::SetRoomFilter(None)], &[&wav]), music);
    let on = scaled(&music, 0.5);
    assert_eq!(play(Capture::default(), std::slice::from_ref(&set), &[&wav]), on);
    assert_eq!(play(Capture::default(), &[set.clone(), off, Command::SetRoomEnabled(true)], &[&wav]), on);
    // It is a DSP path, so headroom applies: -6 dB on top.
    let down = play(Capture::default(), &[set, Command::SetHeadroom(-6.0)], &[&wav]);
    let want = scaled(&on, 10f32.powf(-0.3));
    assert_eq!(down.len(), want.len());
    assert!(down.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-6));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mono_gapless_and_resampled_tracks_keep_their_length() {
    let dir = scratch("gapless");
    let (a, b, half) = (dir.join("a.wav"), dir.join("b.wav"), dir.join("half.wav"));
    let music = noise(14_000);
    let (first, second) = music.split_at(2 * 6_001);
    write(&a, RATE, 2, first);
    write(&b, RATE, 2, second);
    write_gain(&half, 0.5, 2_000);
    let set = [Command::SetRoomFilter(Some(half))];
    // One stream: the filter runs across the join and nothing is lost there.
    assert_eq!(play(Capture::default(), &set, &[&a, &b]), scaled(&music, 0.5));
    write(&a, RATE, 1, first);
    assert_eq!(play(Capture::default(), &set, &[&a]), scaled(first, 0.5));
    // A 48 kHz device: the resampled tracks, halved.
    write(&a, RATE, 2, first);
    let sink = || Capture { rate: Some(48_000), ..Capture::default() };
    let (plain, corrected) = (play(sink(), &[], &[&a, &b]), play(sink(), &set, &[&a, &b]));
    assert_eq!(plain.len(), corrected.len());
    // Inside, away from the start and end of the noise, which are full-band steps.
    let inside = 2 * 2_000..plain.len() - 2 * 2_000;
    let error = |i: usize| f64::from(corrected[i]) - f64::from(plain[i]) / 2.0;
    let rms = (inside.clone().map(|i| error(i).powi(2)).sum::<f64>() / inside.len() as f64).sqrt();
    println!("resampled filter on a resampled track: error {:.1} dB", 20.0 * rms.log10());
    // What is left is the band edge at 22 kHz, which both the track and the filter pass through.
    assert!(rms < 3e-3, "{rms}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_change_while_playing_is_heard_at_once_and_a_seek_lands() {
    let dir = scratch("change");
    let (wav, half) = (dir.join("a.wav"), dir.join("half.wav"));
    let secs = 2;
    write(&wav, RATE, 2, &vec![0.5; 2 * RATE as usize * secs]);
    write_gain(&half, 0.5, 100);
    let sink = Capture { real_time: true, ..Capture::default() };
    let heard = Arc::clone(&sink.heard);
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::Open(vec![wav])).unwrap();
    let frames = || heard.lock().unwrap().len() / 2;
    let wait_frames = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while frames() < n && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait_frames(10_000);
    let asked = frames();
    player.send(Command::SetRoomFilter(Some(half.clone()))).unwrap();
    wait_frames(asked + 20_000);
    let room = player.state().room.unwrap();
    assert_eq!((room.path.as_path(), room.rate, room.taps, room.channels), (half.as_path(), RATE, 600, 1));
    assert!((room.peak_gain_db + 6.0206).abs() < 1e-3);
    assert!(player.state().room_enabled);
    // The ring holds 22,050 frames, so without the seek nothing would change before that.
    let changed = heard.lock().unwrap().iter().position(|s| (s - 0.25).abs() < 1e-6).unwrap() / 2;
    assert!(changed < asked + 11_025, "asked at {asked}, heard at {changed}");
    // The position carried on.
    let position = player.state().position.as_secs_f64();
    let played = frames() as f64 / f64::from(RATE);
    assert!((position - played).abs() < 0.15, "position {position}, played {played}");
    // Seeking with the filter on: the rest of the track, no more and no less.
    player.send(Command::Seek(Duration::from_millis(1_500))).unwrap();
    wait_for(&events, |e| matches!(e, Event::Position(p) if *p == Duration::from_millis(1_500)));
    let before = frames();
    wait_for(&events, |e| *e == Event::QueueEnded);
    let after = frames() - before;
    assert!(after.abs_diff(RATE as usize / 2) < 4_410, "{after} frames after the seek");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_that_cannot_be_used_leaves_the_filter_before_it() {
    let dir = scratch("failed");
    let (good, bad) = (dir.join("good.wav"), dir.join("bad.wav"));
    write_gain(&good, 0.5, 0);
    std::fs::write(&bad, b"not audio").unwrap();
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(Pace::Unpaced)))).unwrap();
    let events = player.subscribe();
    player.send(Command::SetRoomEnabled(true)).unwrap();
    player.send(Command::SetRoomFilter(Some(good.clone()))).unwrap();
    player.send(Command::SetRoomFilter(Some(bad.clone()))).unwrap();
    let seen = wait_for(&events, |e| matches!(e, Event::RoomFilterFailed { .. }));
    // Turning it on without a filter does nothing.
    assert!(matches!(&seen[0], Event::State(s) if !s.room_enabled && s.room.is_none()));
    assert!(matches!(seen.last(), Some(Event::RoomFilterFailed { path, .. }) if *path == bad));
    let state = player.state();
    assert_eq!(state.room.map(|r| r.path), Some(good));
    assert!(state.room_enabled);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_filter_follows_a_device_that_changes_rate() {
    let dir = scratch("rebuild");
    let (wav, half) = (dir.join("a.wav"), dir.join("half.wav"));
    write(&wav, RATE, 2, &noise(RATE as usize));
    write_gain(&half, 0.5, 400);
    let (sink, switch) = NullSink::new(Pace::RealTime).with_rate(48_000).with_rate_switch();
    let player = Player::spawn(Box::new(LocalRenderer::new(sink))).unwrap();
    let events = player.subscribe();
    player.send(Command::SetRoomFilter(Some(half))).unwrap();
    player.send(Command::Open(vec![wav])).unwrap();
    wait_for(&events, |e| matches!(e, Event::State(s) if s.status == Status::Playing));
    std::thread::sleep(Duration::from_millis(300));
    switch.set_rate(16_000);
    let seen = wait_for(&events, |e| matches!(e, Event::QueueEnded | Event::TrackFailed { .. }));
    assert_eq!(seen.last(), Some(&Event::QueueEnded), "{seen:?}");
    let at_16k =
        |e: &Event| matches!(e, Event::State(s) if s.output.as_ref().is_some_and(|o| o.rate == Some(16_000)));
    assert!(seen.iter().any(at_16k));
    let last = seen.iter().rev().find_map(|e| match e {
        Event::Position(p) => Some(*p),
        _ => None,
    });
    assert!(last.is_none_or(|p| p <= Duration::from_millis(1_050)), "{last:?}");
    let _ = std::fs::remove_dir_all(dir);
}
