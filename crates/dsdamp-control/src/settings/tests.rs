use super::*;
use crate::{Event, OpenOutput, Opened, Status, outputs};
use dsdamp_engine::renderer::{OutputInfo, Progress, Renderer};
use dsdamp_engine::source::Source;
use dsdamp_sink::pcm::Gain;
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A folder of its own for one test; never the user's config folder.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dsdamp-settings-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn store(&self) -> Store {
        Store::at(self.0.join("dsdamp").join(FILE))
    }

    fn write(&self, bytes: &[u8]) -> Store {
        let store = self.store();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), bytes).unwrap();
        store
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.0.join("dsdamp"))
            .map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn quiet() -> Report {
    Box::new(|_| {})
}

fn collect() -> (Report, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    (Box::new(move |p| sink.lock().unwrap().push(p.to_owned())), seen)
}

fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn restored(store: Store, queue: bool) -> (Session, Option<String>) {
    let mut session = Session::start(outputs::null()).unwrap();
    let problem = session.restore(store, queue, quiet()).unwrap();
    (session, problem)
}

#[test]
fn everything_comes_back_and_nothing_plays() {
    let dir = Scratch::new();
    let track = dir.0.join("missing.dsf");
    let iso = dir.0.join("disc.iso#sacd:stereo:2");
    let meta = QueueMeta::new("Title", Some("Artist".to_owned()), Duration::from_secs(61));
    let set = [
        Command::SetVolume(-12.5),
        Command::SetBalance(-0.25),
        Command::SetMute(true),
        Command::SetPreamp(-3.0),
        Command::SetEqBand { band: 9, db: 4.5 },
        Command::SetEqEnabled(true),
        Command::SetBitPerfect(true),
        Command::SetHeadroom(-6.0),
        Command::SetFixedVolume(true),
        Command::SetPeakGuard(true),
        Command::SetShuffle(true),
        Command::SetRepeat(Repeat::One),
        Command::SetSacdArea(SacdArea::Multichannel),
        Command::LoadQueue {
            paths: vec![track.clone(), iso.clone()],
            meta: [(iso.clone(), meta)].into(),
            index: Some(1),
            position: Duration::from_millis(12_345),
        },
    ];
    let (session, problem) = restored(dir.store(), true);
    assert_eq!(problem, None);
    for command in set {
        session.send(command).unwrap();
    }
    // Dropping writes at once, before the delay is over.
    drop(session);
    assert_eq!(dir.files(), [FILE]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(dir.store().path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let mut session = Session::start(outputs::null()).unwrap();
    let events = session.subscribe();
    assert_eq!(session.restore(dir.store(), true, quiet()).unwrap(), None);
    eventually("the queue is back", || !session.state().queue.is_empty());
    let s = session.state();
    assert_eq!((s.volume_db, s.balance, s.muted), (-12.5, -0.25, true));
    assert!(s.equalizer.on);
    assert_eq!((s.equalizer.preamp_db, s.equalizer.bands_db[9]), (-3.0, 4.5));
    assert_eq!((s.bit_perfect, s.headroom_db, s.fixed_volume), (true, -6.0, true));
    assert!(s.peak_guard);
    assert_eq!((s.shuffle, s.repeat, s.sacd_area), (true, Repeat::One, SacdArea::Multichannel));
    assert_eq!(s.queue, [track, iso.clone()]);
    assert_eq!(s.queue_meta[&iso].title, "Title");
    assert_eq!((s.index, s.position), (Some(1), Duration::from_millis(12_345)));
    drop(session);
    // Nothing but stopped states: no start, no failed track.
    assert!(events.iter().all(|e| matches!(e, Event::State(s) if s.status == Status::Stopped)));
}

#[test]
fn a_missing_file_is_silent_and_an_idle_run_writes_nothing() {
    let dir = Scratch::new();
    let (session, problem) = restored(dir.store(), true);
    assert_eq!(problem, None);
    drop(session);
    assert!(dir.files().is_empty());

    // An idle second instance does not put its old copy over a change made meanwhile.
    let (idle, _) = restored(dir.store(), true);
    let (busy, _) = restored(dir.store(), true);
    busy.send(Command::SetVolume(-7.0)).unwrap();
    drop(busy);
    drop(idle);
    assert_eq!(dir.store().load::<Settings>().document.sound.volume_db, -7.0);
}

#[test]
fn unusable_files_are_reported_once_and_kept() {
    let too_large = vec![b' '; Settings::MAX_BYTES + 1];
    let deep = "[".repeat(100_000);
    let cases: [(&[u8], &str, &str); 9] = [
        (b"", "damaged", "settings.json.damaged"),
        (b"{\"version\": 1, \"shuf", "damaged", "settings.json.damaged"),
        (b"{\"shuffle\": true}", "damaged", "settings.json.damaged"),
        (b"{\"version\": 0}", "damaged", "settings.json.damaged"),
        (b"{\"version\": 1, \"sound\": {\"volume_db\": \"loud\"}}", "damaged", "settings.json.damaged"),
        (b"{\"version\": 1, \"queue\": {\"index\": -1}}", "damaged", "settings.json.damaged"),
        (deep.as_bytes(), "damaged", "settings.json.damaged"),
        (&too_large, "too large", "settings.json.damaged"),
        (b"{\"version\": 2, \"shuffle\": \"albums\"}", "newer", "settings.json.newer"),
    ];
    for (bytes, word, aside) in cases {
        let dir = Scratch::new();
        let (session, problem) = restored(dir.write(bytes), true);
        assert!(problem.unwrap().contains(word), "{word}");
        assert_eq!(session.state().volume_db, 0.0);
        session.send(Command::SetVolume(-1.0)).unwrap();
        drop(session);
        assert_eq!(dir.files(), [FILE, aside]);
        assert_eq!(fs::read(dir.0.join("dsdamp").join(aside)).unwrap(), bytes);
        // Reported once: the next start is an ordinary one.
        let (_session, problem) = restored(dir.store(), true);
        assert_eq!(problem, None);
    }
}

#[test]
fn earlier_kept_files_stay_and_a_full_shelf_stops_saving() {
    let dir = Scratch::new();
    for n in 0..20 {
        let loaded = dir.write(format!("bad {n}").as_bytes()).load::<Settings>();
        assert!(loaded.writable);
    }
    assert_eq!(dir.files().len(), 20);
    let (session, problem) = restored(dir.write(b"bad 20"), true);
    assert!(problem.unwrap().contains("nothing is saved"));
    session.send(Command::SetVolume(-1.0)).unwrap();
    drop(session);
    assert_eq!(fs::read(dir.store().path()).unwrap(), b"bad 20");
}

#[test]
fn what_is_not_a_file_is_left_alone() {
    let dir = Scratch::new();
    fs::create_dir_all(dir.store().path()).unwrap();
    let (session, problem) = restored(dir.store(), true);
    assert!(problem.unwrap().contains("can't read"));
    session.send(Command::SetVolume(-1.0)).unwrap();
    drop(session);
    assert!(dir.store().path().is_dir());
}

#[test]
fn values_out_of_range_are_brought_into_it() {
    let text = br#"{"version": 1, "sound": {"volume_db": 40, "balance": -9, "preamp_db": 1e300,
        "bands_db": [99, -99, 0, 0, 0, 0, 0, 0, 0, 1], "headroom_db": 3}, "repeat": "twice",
        "sacd_area": "front", "queue": {"index": 7, "position_ms": 18446744073709551615,
        "entries": [{"path": "/a", "meta": {"title": "a\u001b[2Jb\n"}}, {"path": "/100%zz%4", "escaped": true}]}}"#;
    let s: Settings = decode(text).unwrap();
    assert_eq!((s.sound.volume_db, s.sound.balance, s.sound.headroom_db), (0.0, -1.0, 0.0));
    assert_eq!((s.sound.preamp_db, s.sound.bands_db[0], s.sound.bands_db[1]), (0.0, 12.0, -12.0));
    assert_eq!((s.repeat.as_str(), s.sacd_area.as_str()), ("off", "stereo"));
    assert_eq!((s.queue.index, s.queue.position_ms), (None, 0));
    assert_eq!(s.queue.entries[0].meta.as_ref().unwrap().title, "a[2Jb");
    assert_eq!(s.queue.entries[1].path.to_path(), PathBuf::from("/100%zz%4"));
    assert_eq!(decode::<Settings>(&encode(&s).unwrap().0).unwrap(), s);
    // The longest position does not overflow anything on its way to the core.
    let dir = Scratch::new();
    let text =
        br#"{"version":1,"queue":{"index":0,"position_ms":18446744073709551615,"entries":[{"path":"/a"}]}}"#;
    let (session, _) = restored(dir.write(text), true);
    eventually("the entry is back", || session.state().index == Some(0));
}

#[test]
fn unknown_keys_survive_a_change() {
    let dir = Scratch::new();
    let store = dir.write(br#"{"version": 1, "output": {"name": "Living Room"}, "shuffle": true}"#);
    let (session, problem) = restored(store.clone(), true);
    assert_eq!(problem, None);
    session.send(Command::SetVolume(-2.0)).unwrap();
    drop(session);
    let saved = store.load::<Settings>().document;
    assert_eq!(saved.other["output"]["name"], "Living Room");
    assert!(saved.shuffle && !saved.other.contains_key("version"));
}

#[test]
fn paths_come_back_exactly() {
    let relative = SavedPath::new(Path::new("a.flac")).to_path();
    assert_eq!(relative, std::env::current_dir().unwrap().join("a.flac"));
    let text = Path::new("/m/100% Café \u{1}.flac");
    let saved = SavedPath::exact(text);
    assert!(!saved.escaped);
    assert_eq!(saved.to_path(), text);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"/m/Caf\xE9 100%41 \xFF\xC3.flac"));
        let mut settings = Settings::default();
        settings.queue.entries.push(SavedEntry::new(raw, None));
        assert_eq!(settings.queue.entries[0].path.path, "/m/Caf%E9 100%2541 %FF%C3.flac");
        let again: Settings = decode(&encode(&settings).unwrap().0).unwrap();
        assert_eq!(again.queue.entries[0].path.to_path(), raw);
    }
}

#[test]
fn a_queue_too_long_for_the_file_is_left_out_and_said() {
    let dir = Scratch::new();
    let entry = SavedEntry::new(Path::new(&format!("/{}", "x".repeat(Settings::MAX_BYTES))), None);
    let mut settings = Settings { shuffle: true, ..Settings::default() };
    settings.queue.entries.push(entry);
    assert!(dir.store().save(&settings).unwrap());
    let back = dir.store().load::<Settings>().document;
    assert!(back.shuffle && back.queue.entries.is_empty());
}

#[test]
fn a_dragged_slider_makes_one_write_and_failure_is_said_once() {
    let dir = Scratch::new();
    let store = dir.store();
    let (report, seen) = collect();
    let delays = Delays { gather: Duration::from_millis(800), position: Duration::from_secs(9) };
    let mut session = Session::start(outputs::null()).unwrap();
    session.restore_with(store.clone(), true, report, delays).unwrap();
    for step in 1..=20u8 {
        session.send(Command::SetVolume(-f32::from(step))).unwrap();
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(dir.files().is_empty(), "written before the drag was over");
    eventually("the change is written while running", || store.path().exists());
    assert_eq!(store.load::<Settings>().document.sound.volume_db, -20.0);
    assert!(seen.lock().unwrap().is_empty());

    fs::remove_dir_all(dir.0.join("dsdamp")).unwrap();
    fs::write(dir.0.join("dsdamp"), b"in the way").unwrap();
    session.send(Command::SetVolume(-3.0)).unwrap();
    eventually("the failure is reported", || !seen.lock().unwrap().is_empty());
    session.send(Command::SetVolume(-4.0)).unwrap();
    drop(session);
    let seen = seen.lock().unwrap();
    assert!(seen.len() == 1 && seen[0].contains("can't save"), "{seen:?}");
}

#[test]
fn files_to_play_replace_the_saved_queue_but_not_the_settings() {
    let dir = Scratch::new();
    let text = br#"{"version":1,"shuffle":true,"queue":{"index":0,"entries":[{"path":"/old"}]}}"#;
    let (session, _) = restored(dir.write(text), false);
    session.send(Command::Enqueue(vec!["/new".into()])).unwrap();
    eventually("the new entry", || !session.state().queue.is_empty());
    assert_eq!(session.state().queue, [PathBuf::from("/new")]);
    assert!(session.state().shuffle);
    drop(session);
    let saved = dir.store().load::<Settings>().document;
    assert_eq!(saved.queue.entries.len(), 1);
    assert_eq!(saved.queue.entries[0].path.to_path(), std::path::absolute("/new").unwrap());
}

#[test]
fn two_instances_writing_at_once_leave_a_whole_file() {
    let dir = Scratch::new();
    std::thread::scope(|scope| {
        for writer in 0..2u8 {
            let store = dir.store();
            scope.spawn(move || {
                let mut settings = Settings::default();
                let entry = SavedEntry::new(Path::new(&format!("/{writer}.flac")), None);
                settings.queue.entries = vec![entry; 500 * (usize::from(writer) + 1)];
                for _ in 0..20 {
                    store.save(&settings).unwrap();
                    let loaded = store.load::<Settings>();
                    assert_eq!(loaded.problem, None);
                    assert!([500, 1000].contains(&loaded.document.queue.entries.len()));
                }
            });
        }
    });
    assert_eq!(dir.files(), [FILE]);
}

/// A network speaker: it keeps its own volume and records every gain it is sent.
#[derive(Debug)]
struct Speaker(Arc<Mutex<Vec<(Gain, bool)>>>);

impl Renderer for Speaker {
    fn name(&self) -> String {
        "speaker".to_owned()
    }
    fn start(&mut self, _: Box<dyn Source>) -> Result<OutputInfo> {
        panic!("restoring started playback")
    }
    fn set_paused(&mut self, _: bool) -> Result<()> {
        Ok(())
    }
    fn stop(&mut self) {}
    fn poll(&mut self) -> Result<Progress> {
        Ok(Progress::default())
    }
    fn engine_gain(&self) -> bool {
        false
    }
    fn set_gain(&mut self, gain: Gain, snap: bool) {
        self.0.lock().unwrap().push((gain, snap));
    }
}

#[test]
fn a_speaker_with_its_own_volume_is_not_touched_and_does_not_replace_the_saved_one() {
    let dir = Scratch::new();
    let store = dir.write(br#"{"version":1,"sound":{"volume_db":-20},"shuffle":true}"#);
    let gains = Arc::new(Mutex::new(Vec::new()));
    let mut session = Session::start(Box::new(Speaker(Arc::clone(&gains)))).unwrap();
    session.restore(store.clone(), true, quiet()).unwrap();
    eventually("shuffle is back", || session.state().shuffle);
    // Only a snapped gain, which a speaker with its own volume records and does not apply.
    assert!(gains.lock().unwrap().iter().all(|(gain, snap)| *snap && gain.volume_db == -20.0));
    session.send(Command::SetVolume(-1.0)).unwrap();
    session.send(Command::SetShuffle(false)).unwrap();
    drop(session);
    let saved = store.load::<Settings>().document;
    assert_eq!((saved.sound.volume_db, saved.shuffle), (-20.0, false));
}

#[test]
fn moving_from_a_speaker_to_a_local_output_brings_the_saved_volume_not_full_volume() {
    let dir = Scratch::new();
    let store = dir.write(br#"{"version":1,"sound":{"volume_db":-20}}"#);
    let speaker = Opened { id: "speaker".to_owned(), renderer: Box::new(Speaker(Arc::default())) };
    let open: OpenOutput = Arc::new(|id| Ok(Opened { id: id.to_owned(), renderer: outputs::null() }));
    let mut session = Session::start_with(speaker, open).unwrap();
    session.restore(store.clone(), true, quiet()).unwrap();
    session.send(Command::SwitchOutput("null".to_owned())).unwrap();
    eventually("the output changed", || session.state().output_id == "null");
    let s = session.state();
    assert_eq!((s.volume_db, s.own_volume), (-20.0, false));
    // The engine applies volume now, so a change is saved.
    session.send(Command::SetVolume(-30.0)).unwrap();
    drop(session);
    assert_eq!(store.load::<Settings>().document.sound.volume_db, -30.0);
}
