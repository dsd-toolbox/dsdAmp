//! Moving playback to another output while the player runs. No device and no network: outputs
//! are a recording sink and a fake device that is handed whole tracks.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]

use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_engine::Error;
use dsdamp_engine::player::{Command, Event, OpenOutput, Opened, Player, Preset, Repeat, State, Status};
use dsdamp_engine::renderer::{LocalRenderer, MixerResampling, OutputInfo, Progress, Renderer};
use dsdamp_engine::source::Source;
use dsdamp_sink::pcm::{Gain, PcmSink, PcmStream, Shared, StreamInfo, StreamSpec, fill, ring_for};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RATE: u32 = 44_100;
/// A track's left sample is its frame number divided by this.
const STEP: usize = 16;

/// A track of `secs` seconds whose samples say where in it they are.
fn write_track(path: &Path, secs: usize) {
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut w = WavWriter::new(file, WavFormat::I16, 2, RATE).unwrap();
    let mut raw = Vec::new();
    for i in 0..secs * RATE as usize {
        raw.extend_from_slice(&i16::try_from(i / STEP).unwrap().to_le_bytes());
        raw.extend_from_slice(&0i16.to_le_bytes());
    }
    w.write_raw(&raw).unwrap();
    w.finish().unwrap();
}

/// The position a left sample stands for.
fn time_of(sample: f32) -> Duration {
    Duration::from_secs_f64(f64::from(sample * 32_768.0) * STEP as f64 / f64::from(RATE))
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dsdamp-switch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn tracks(&self, n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| {
                let path = self.0.join(format!("{i}.wav"));
                write_track(&path, 10);
                path
            })
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the outputs of one test were asked to do, in order.
#[derive(Clone, Debug, PartialEq)]
enum Did {
    Opened(String),
    /// The gain an output was given before it started anything.
    Gain(String, f32),
    /// A track started: seconds handed over, the position of its first sample, and whether it
    /// was presented as the whole file.
    Started(String, f64, Duration, bool),
    Paused(String, bool),
    Stopped(String),
    BitPerfect(String, bool),
}

type Log = Arc<Mutex<Vec<Did>>>;

/// A device that is handed whole tracks and can't seek.
#[derive(Debug)]
struct Device {
    name: String,
    log: Log,
    /// The error of every start.
    broken: Option<fn() -> Error>,
    started: Option<Instant>,
}

impl Device {
    fn did(&self, what: Did) {
        self.log.lock().unwrap().push(what);
    }
}

impl Renderer for Device {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn start(&mut self, mut source: Box<dyn Source>) -> dsdamp_engine::Result<OutputInfo> {
        if let Some(error) = self.broken {
            return Err(error());
        }
        let mut pcm = Vec::new();
        source.read(&mut pcm)?;
        let secs = source.info().duration().as_secs_f64();
        self.did(Did::Started(self.name.clone(), secs, time_of(pcm[0]), source.whole_file()));
        self.started = Some(Instant::now());
        Ok(OutputInfo::new(self.name.clone(), "PCM"))
    }

    fn set_paused(&mut self, paused: bool) -> dsdamp_engine::Result<()> {
        self.did(Did::Paused(self.name.clone(), paused));
        Ok(())
    }

    fn stop(&mut self) {
        if self.started.take().is_some() {
            self.did(Did::Stopped(self.name.clone()));
        }
    }

    fn poll(&mut self) -> dsdamp_engine::Result<Progress> {
        Ok(Progress::new(self.started.map_or(Duration::ZERO, |t| t.elapsed()), false))
    }

    fn set_gain(&mut self, gain: Gain, _snap: bool) {
        if self.started.is_none() {
            self.did(Did::Gain(self.name.clone(), gain.volume_db));
        }
    }

    fn set_bit_perfect(&mut self, on: bool) {
        self.did(Did::BitPerfect(self.name.clone(), on));
    }
}

/// A local output that records what reaches it, in real time.
#[derive(Debug)]
struct Recorder(Arc<Mutex<Vec<f32>>>);

struct Running(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        let _ = self.1.take().unwrap().join();
    }
}

impl PcmSink for Recorder {
    fn name(&self) -> String {
        "recorder".to_owned()
    }

    fn open(&mut self, spec: StreamSpec) -> dsdamp_sink::Result<PcmStream> {
        let info = StreamInfo {
            channels: spec.channels,
            rate: spec.rate,
            device: self.name(),
            mixer: MixerResampling::None,
        };
        let (producer, mut consumer) = ring_for(&info);
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (out, shared2, stop2) = (Arc::clone(&self.0), Arc::clone(&shared), Arc::clone(&stop));
        let channels = usize::from(info.channels);
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0.0; 441 * channels];
            while !stop2.load(Ordering::Relaxed) {
                let got = fill(&mut consumer, &shared2, channels, &mut buf);
                out.lock().unwrap().extend_from_slice(&buf[..got * channels]);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(PcmStream::new(info, producer, shared, Box::new(Running(stop, Some(thread)))))
    }
}

fn recorder() -> (Box<dyn Renderer>, Arc<Mutex<Vec<f32>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    (Box::new(LocalRenderer::new(Recorder(Arc::clone(&heard)))), heard)
}

/// A player on device `a`, whose opener knows these outputs:
/// `gone` can't be opened, `refuses` opens and then fails to start, `far` is unreachable at the
/// first start, `slow...` waits for the test, `buggy` panics; any other name is a good device.
struct Rig {
    player: Player,
    events: Receiver<Event>,
    log: Log,
    release: Sender<()>,
}

fn rig() -> Rig {
    let log: Log = Arc::default();
    let (release, wait) = channel();
    let wait = Mutex::new(wait);
    let device = |name: &str, broken, log: &Log| -> Box<dyn Renderer> {
        Box::new(Device { name: name.to_owned(), log: Arc::clone(log), broken, started: None })
    };
    let first = Opened { id: "a".to_owned(), renderer: device("a", None, &log) };
    let opener_log = Arc::clone(&log);
    let open: OpenOutput = Arc::new(move |id| {
        let broken: Option<fn() -> Error> = match id {
            "gone" => return Err(Error::OutputUnavailable("nobody answered".to_owned())),
            "buggy" => panic!("a bug in an output"),
            "refuses" => Some(|| Error::Renderer("format refused".to_owned())),
            "far" => Some(|| Error::OutputUnavailable("no route".to_owned())),
            _ => None,
        };
        if id.starts_with("slow") {
            let _ = wait.lock().unwrap().recv();
        }
        opener_log.lock().unwrap().push(Did::Opened(id.to_owned()));
        Ok(Opened { id: id.to_owned(), renderer: device(id, broken, &opener_log) })
    });
    let player = Player::spawn_switchable(first, open).unwrap();
    let events = player.subscribe();
    Rig { player, events, log, release }
}

impl Rig {
    fn send(&self, command: Command) {
        self.player.send(command).unwrap();
    }

    fn switch(&self, id: &str) {
        self.send(Command::SwitchOutput(id.to_owned()));
    }

    /// The first state that satisfies `want`.
    fn state(&self, want: impl Fn(&State) -> bool) -> State {
        match next(&self.events, |e| matches!(e, Event::State(s) if want(s))) {
            Event::State(s) => s,
            e => panic!("{e:?}"),
        }
    }

    fn failure(&self) -> (String, String) {
        match next(&self.events, |e| matches!(e, Event::OutputSwitchFailed { .. })) {
            Event::OutputSwitchFailed { output, error } => (output, error),
            e => panic!("{e:?}"),
        }
    }

    fn log(&self) -> Vec<Did> {
        self.log.lock().unwrap().clone()
    }

    fn starts(&self, name: &str) -> Vec<(f64, Duration, bool)> {
        let started = |d: Did| match d {
            Did::Started(n, secs, at, whole) if n == name => Some((secs, at, whole)),
            _ => None,
        };
        self.log().into_iter().filter_map(started).collect()
    }

    /// Plays for a moment, so there is a position to keep.
    fn play(&self, tracks: Vec<PathBuf>) {
        self.send(Command::Open(tracks));
        self.state(|s| s.status == Status::Playing);
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn next(events: &Receiver<Event>, want: impl Fn(&Event) -> bool) -> Event {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = events.recv_timeout(left).unwrap_or_else(|e| panic!("no such event: {e}"));
        if want(&event) {
            return event;
        }
    }
}

fn close(a: Duration, b: Duration) -> bool {
    a.abs_diff(b) < Duration::from_millis(5)
}

#[test]
fn a_playing_track_moves_and_keeps_its_place_and_settings() {
    let dir = Scratch::new("playing");
    let r = rig();
    r.send(Command::SetVolume(-20.0));
    r.send(Command::SetEqPreset(Preset::Jazz));
    r.send(Command::SetHeadroom(-3.0));
    r.send(Command::SetRepeat(Repeat::All));
    r.play(dir.tracks(3));
    r.send(Command::Next);
    r.state(|s| s.index == Some(1));
    std::thread::sleep(Duration::from_millis(200));
    let before = r.player.state();
    r.switch("b");
    let opening = r.state(|s| s.switching_to.is_some());
    assert_eq!((opening.output_id.as_str(), opening.status), ("a", Status::Playing));
    let after = r.state(|s| s.output_id == "b" && s.output.is_some());
    assert_eq!(after.switching_to, None);
    assert_eq!((after.status, after.index, &after.queue), (Status::Playing, Some(1), &before.queue));
    assert!(after.position >= before.position, "{:?} before {:?}", after.position, before.position);
    assert_eq!((after.volume_db, after.headroom_db, after.repeat), (-20.0, -3.0, Repeat::All));
    assert_eq!((after.equalizer, after.renderer.as_str()), (before.equalizer, "b"));

    // The device got the rest of the track, was told so, and had the volume before it started.
    let [(secs, at, whole)] = r.starts("b")[..] else { panic!("{:?}", r.log()) };
    assert!(close(at, after.position), "{at:?} is not {:?}", after.position);
    assert!((secs + at.as_secs_f64() - 10.0).abs() < 0.01, "{secs} s from {at:?}");
    assert!(!whole);
    let log = r.log();
    let stopped = log.iter().rposition(|d| *d == Did::Stopped("a".to_owned())).unwrap();
    let gain = log.iter().position(|d| matches!(d, Did::Gain(n, db) if n == "b" && *db <= -20.0)).unwrap();
    let started = log.iter().position(|d| matches!(d, Did::Started(n, ..) if n == "b")).unwrap();
    assert!(stopped < started && gain < started, "{log:?}");

    // Its own count begins at zero; the position does not.
    std::thread::sleep(Duration::from_millis(100));
    assert!(r.player.state().position > after.position);
    // The next track is a whole one again.
    r.send(Command::Next);
    let next = r.state(|s| s.index == Some(2));
    assert_eq!(next.position, Duration::ZERO);
    assert_eq!(r.starts("b")[1], (10.0, Duration::ZERO, true));
}

#[test]
fn a_local_output_resumes_at_the_sample_without_playing_the_beginning() {
    let dir = Scratch::new("local");
    let (renderer, heard) = recorder();
    let slot = Mutex::new(Some(renderer));
    let log: Log = Arc::default();
    let first = Device { name: "a".to_owned(), log: Arc::clone(&log), broken: None, started: None };
    let open: OpenOutput =
        Arc::new(move |id| Ok(Opened { id: id.to_owned(), renderer: slot.lock().unwrap().take().unwrap() }));
    let first = Opened { id: "a".to_owned(), renderer: Box::new(first) };
    let player = Player::spawn_switchable(first, open).unwrap();
    let events = player.subscribe();
    let is = |want: fn(&State) -> bool| move |e: &Event| matches!(e, Event::State(s) if want(s));
    player.send(Command::Open(dir.tracks(2))).unwrap();
    next(&events, is(|s| s.status == Status::Playing));
    std::thread::sleep(Duration::from_millis(300));
    player.send(Command::SwitchOutput("local".to_owned())).unwrap();
    let Event::State(state) = next(&events, is(|s| s.output_id == "local" && s.output.is_some())) else {
        panic!("no state");
    };
    assert!(state.position >= Duration::from_millis(280), "{:?}", state.position);
    std::thread::sleep(Duration::from_millis(300));
    let first = heard.lock().unwrap()[0];
    assert!(close(time_of(first), state.position), "{:?}, not {:?}", time_of(first), state.position);
    // Seeking is still in track time, back to before the change too.
    player.send(Command::Seek(Duration::from_millis(100))).unwrap();
    let Event::Position(p) =
        next(&events, |e| matches!(e, Event::Position(p) if *p < Duration::from_millis(200)))
    else {
        panic!("no position");
    };
    assert!(close(p, Duration::from_millis(100)), "{p:?}");
}

#[test]
fn a_paused_track_stays_paused_and_resumes_on_the_new_output() {
    let dir = Scratch::new("paused");
    let r = rig();
    r.play(dir.tracks(1));
    r.send(Command::Pause);
    let paused = r.state(|s| s.status == Status::Paused);
    r.switch("b");
    let moved = r.state(|s| s.output_id == "b");
    assert_eq!((moved.status, moved.position), (Status::Paused, paused.position));
    assert!(moved.track.is_some());
    std::thread::sleep(Duration::from_millis(80));
    assert!(r.starts("b").is_empty(), "a paused track was heard: {:?}", r.log());
    r.send(Command::Play);
    let resumed = r.state(|s| s.status == Status::Playing);
    assert!(close(resumed.position, paused.position));
    assert!(close(r.starts("b")[0].1, paused.position));

    // Seeking while it waits moves where it resumes.
    r.send(Command::Pause);
    r.state(|s| s.status == Status::Paused);
    r.switch("c");
    r.state(|s| s.output_id == "c");
    r.send(Command::Seek(Duration::from_secs(4)));
    r.send(Command::TogglePause);
    r.state(|s| s.status == Status::Playing);
    assert!(close(r.starts("c")[0].1, Duration::from_secs(4)), "{:?}", r.log());
}

#[test]
fn a_stopped_player_plays_on_the_new_output_next() {
    let dir = Scratch::new("stopped");
    let r = rig();
    r.send(Command::SetBitPerfect(true));
    r.switch("b");
    let state = r.state(|s| s.output_id == "b");
    assert_eq!((state.status, state.switching_to), (Status::Stopped, None));
    assert!(r.log().contains(&Did::BitPerfect("b".to_owned(), true)));
    r.play(dir.tracks(1));
    assert_eq!(r.starts("b"), [(10.0, Duration::ZERO, true)]);
    assert!(r.starts("a").is_empty());
}

#[test]
fn an_output_that_does_not_open_changes_nothing() {
    let dir = Scratch::new("gone");
    let r = rig();
    r.play(dir.tracks(1));
    for (id, why) in [("gone", "nobody answered"), ("buggy", "panicked")] {
        r.switch(id);
        let (output, error) = r.failure();
        assert_eq!(output, id);
        assert!(error.contains(why), "{error}");
        let state = r.player.state();
        assert_eq!((state.output_id.as_str(), state.status), ("a", Status::Playing));
        assert_eq!(state.switching_to, None);
    }
    assert_eq!(r.starts("a").len(), 1, "playback was interrupted: {:?}", r.log());
}

#[test]
fn an_output_that_refuses_the_track_gives_way_to_the_old_one() {
    let dir = Scratch::new("refuses");
    let r = rig();
    r.play(dir.tracks(2));
    let before = r.player.state().position;
    r.switch("refuses");
    assert_eq!(r.failure(), ("refuses".to_owned(), "renderer: format refused".to_owned()));
    let state = r.state(|s| s.output_id == "a" && s.output.is_some() && s.position >= before);
    assert_eq!((state.status, state.index), (Status::Playing, Some(0)));
    let starts = r.starts("a");
    assert_eq!(starts.len(), 2, "{:?}", r.log());
    assert!(starts[1].1 >= before && close(starts[1].1, state.position), "{starts:?}");

    // The same when the failure only shows on resuming.
    r.send(Command::Pause);
    let paused = r.state(|s| s.status == Status::Paused);
    r.switch("refuses");
    r.state(|s| s.output_id == "refuses");
    r.send(Command::Play);
    r.failure();
    let state = r.state(|s| s.status == Status::Playing);
    assert_eq!(state.output_id, "a");
    assert!(close(state.position, paused.position));
}

#[test]
fn an_unreachable_output_chosen_while_stopped_gives_way_on_play() {
    let dir = Scratch::new("far");
    let r = rig();
    // Two changes without a track in between: back to the one known to work.
    r.switch("far");
    r.state(|s| s.output_id == "far");
    r.switch("far2");
    r.state(|s| s.output_id == "far2");
    r.switch("far");
    r.state(|s| s.output_id == "far");
    r.send(Command::Open(dir.tracks(1)));
    assert_eq!(r.failure().0, "far");
    let state = r.state(|s| s.status == Status::Playing);
    assert_eq!((state.output_id.as_str(), state.index), ("a", Some(0)));
}

#[test]
fn the_last_of_two_quick_changes_wins() {
    let dir = Scratch::new("last");
    let r = rig();
    r.play(dir.tracks(1));
    r.switch("slow");
    r.switch("b");
    r.state(|s| s.output_id == "b" && s.output.is_some());
    // The first one opens late and is thrown away.
    r.release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(r.log().contains(&Did::Opened("slow".to_owned())));
    assert_eq!(r.player.state().output_id, "b");
    assert!(r.starts("slow").is_empty());

    // Asking for the output in use cancels a change.
    r.switch("slow");
    r.state(|s| s.switching_to.as_deref() == Some("slow"));
    r.switch("b");
    r.state(|s| s.switching_to.is_none());
    r.release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.player.state().output_id, "b");
    assert_eq!(r.starts("b").len(), 1, "playback was interrupted: {:?}", r.log());
}

#[test]
fn dropping_the_player_does_not_wait_for_an_output_being_opened() {
    let dir = Scratch::new("drop");
    let r = rig();
    r.play(dir.tracks(1));
    r.switch("slow");
    r.state(|s| s.switching_to.is_some());
    let Rig { player, release, log, .. } = r;
    let started = Instant::now();
    drop(player);
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let log = log.lock().unwrap();
    assert!(!log.iter().any(|d| matches!(d, Did::Started(n, ..) if n == "slow")), "{log:?}");
}

#[test]
fn a_player_without_an_opener_says_so() {
    let player = Player::spawn(recorder().0).unwrap();
    let events = player.subscribe();
    player.send(Command::SwitchOutput("b".to_owned())).unwrap();
    next(&events, |e| matches!(e, Event::OutputSwitchFailed { error, .. } if error.contains("can't change")));
}
