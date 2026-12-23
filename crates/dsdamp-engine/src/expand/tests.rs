//! Folders given to `Open` and `Enqueue`, through the player and the null sink. In the crate, not
//! in `tests/`, because a read that hangs needs the hook in [`super`].
#![expect(clippy::unwrap_used, clippy::panic, reason = "test helpers fail the test by panicking")]
use crate::player::{Command, Event, Player, State, Status};
use crate::renderer::LocalRenderer;
use dsd2pcm::wav::{WavFormat, WavWriter};
use dsdamp_sink::pcm::{NullSink, Pace};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// A scratch folder with a WAV of silence (44.1 kHz, `frames` long) at each name.
fn scratch(name: &str, wavs: &[&str], frames: usize) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dsdamp-engine-folder-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for wav in wavs {
        let path = dir.join(wav);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = BufWriter::new(File::create(path).unwrap());
        let mut w = WavWriter::new(file, WavFormat::I16, 2, 44_100).unwrap();
        w.write_raw(&vec![0u8; frames * 4]).unwrap();
        w.finish().unwrap();
    }
    dir
}

fn player(pace: Pace) -> (Player, Receiver<Event>) {
    let player = Player::spawn(Box::new(LocalRenderer::new(NullSink::new(pace)))).unwrap();
    let events = player.subscribe();
    (player, events)
}

/// Events up to and including the first that `done` accepts.
fn wait_for(events: &Receiver<Event>, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = events.recv_timeout(left).unwrap_or_else(|_| panic!("timed out after {seen:?}"));
        let last = done(&e);
        seen.push(e);
        if last {
            return seen;
        }
    }
}

fn state(done: impl Fn(&State) -> bool) -> impl Fn(&Event) -> bool {
    move |e| matches!(e, Event::State(s) if done(s))
}

fn join(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|n| dir.join(n)).collect()
}

#[test]
fn an_opened_folder_plays_in_natural_order() {
    let dir = scratch("open", &["10.wav", "2.wav", "cd1/1.wav"], 100);
    fs::write(dir.join("cover.jpg"), b"x").unwrap();
    let (player, events) = player(Pace::Unpaced);
    player.send(Command::Open(vec![dir.clone()])).unwrap();
    let seen = wait_for(&events, |e| *e == Event::QueueEnded);
    assert!(!seen.iter().any(|e| matches!(e, Event::TrackFailed { .. })), "{seen:?}");
    let mut played: Vec<PathBuf> = Vec::new();
    for e in &seen {
        if let Event::State(State { track: Some(t), .. }) = e {
            if played.last() != Some(&t.path) {
                played.push(t.path.clone());
            }
        }
    }
    assert_eq!(played, join(&dir, &["2.wav", "10.wav", "cd1/1.wav"]));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn requests_after_a_folder_keep_their_order() {
    let dir = scratch("order", &["a/1.wav", "a/2.wav", "b.wav", "c/3.wav"], 100);
    let (player, events) = player(Pace::Unpaced);
    for name in ["a", "b.wav", "c"] {
        player.send(Command::Enqueue(vec![dir.join(name)])).unwrap();
    }
    wait_for(&events, state(|s| s.queue.len() == 4));
    let s = player.state();
    assert_eq!(s.queue, join(&dir, &["a/1.wav", "a/2.wav", "b.wav", "c/3.wav"]));
    assert_eq!(s.status, Status::Stopped);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn an_empty_folder_is_reported_and_the_rest_opens() {
    let dir = scratch("empty", &["1.wav"], 100);
    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    let (player, events) = player(Pace::Unpaced);
    let failed = |e: &Event| matches!(e, Event::TrackFailed { path, error } if *path == empty && error.contains("no playable files"));
    player.send(Command::Open(vec![empty.clone()])).unwrap();
    assert!(wait_for(&events, |e| *e == Event::QueueEnded).iter().any(failed));
    player.send(Command::Open(vec![empty.clone(), dir.join("1.wav")])).unwrap();
    assert!(wait_for(&events, |e| *e == Event::QueueEnded).iter().any(failed));
    assert_eq!(player.state().queue, [dir.join("1.wav")]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn stop_after_open_fills_the_queue_without_playing() {
    let dir = scratch("stop", &["1.wav", "2.wav"], 441_000);
    let (player, events) = player(Pace::RealTime);
    player.send(Command::Open(vec![dir.clone()])).unwrap();
    player.send(Command::Stop).unwrap();
    // Whichever comes first, the folder or Stop, the end is the same.
    wait_for(&events, state(|s| s.queue.len() == 2 && s.status == Status::Stopped));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!((player.state().status, player.state().queue.len()), (Status::Stopped, 2));
    player.send(Command::Play).unwrap();
    wait_for(&events, state(|s| s.status == Status::Playing && s.index == Some(0)));
    let _ = fs::remove_dir_all(dir);
}

/// Requests that can't finish until something writes to a pipe: a mount that doesn't answer.
/// The player refuses pipes, so the hook lets this one name through.
mod stuck {
    use super::*;

    /// A scratch folder as above, and a playlist in it whose reader waits for a writer.
    fn scratch_with_pipe(name: &str, wavs: &[&str]) -> (PathBuf, PathBuf) {
        let dir = scratch(name, wavs, 441_000);
        let pipe = dir.join(super::super::SLOW);
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        (dir, pipe)
    }

    #[test]
    fn the_player_answers_while_a_folder_is_read() {
        let (dir, pipe) = scratch_with_pipe("busy", &["now.wav", "album/1.wav", "late.wav"]);
        let (player, events) = player(Pace::RealTime);
        player.send(Command::Open(vec![dir.join("now.wav")])).unwrap();
        wait_for(&events, state(|s| s.status == Status::Playing));
        player.send(Command::Enqueue(vec![dir.join("album"), pipe.clone()])).unwrap();
        player.send(Command::Enqueue(vec![dir.join("late.wav")])).unwrap();
        player.send(Command::Pause).unwrap();
        wait_for(&events, state(|s| s.status == Status::Paused));
        assert_eq!(player.state().queue, [dir.join("now.wav")]);
        fs::write(&pipe, "cd2/2.wav\n").unwrap();
        wait_for(&events, state(|s| s.queue.len() == 4));
        let s = player.state();
        assert_eq!(s.queue, join(&dir, &["now.wav", "album/1.wav", "cd2/2.wav", "late.wav"]));
        assert_eq!((s.status, s.index), (Status::Paused, Some(0)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_open_replaces_one_that_hangs() {
        let (dir, pipe) = scratch_with_pipe("replace", &["album/1.wav", "2.wav"]);
        let (player, events) = player(Pace::RealTime);
        player.send(Command::Open(vec![dir.join("album"), pipe.clone()])).unwrap();
        // Play with nothing to play yet waits; it doesn't end the queue.
        player.send(Command::Play).unwrap();
        player.send(Command::Open(vec![dir.join("2.wav")])).unwrap();
        let seen = wait_for(&events, state(|s| s.status == Status::Playing));
        assert!(!seen.contains(&Event::QueueEnded), "{seen:?}");
        fs::write(&pipe, "late.wav\n").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(player.state().queue, [dir.join("2.wav")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dropping_the_player_does_not_wait_for_a_folder() {
        let (dir, pipe) = scratch_with_pipe("drop", &["album/1.wav"]);
        let (player, _events) = player(Pace::RealTime);
        player.send(Command::Open(vec![dir.join("album"), pipe.clone()])).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(player);
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        // Lets the reader go.
        let _ = fs::OpenOptions::new().read(true).write(true).open(&pipe).map(|mut f| {
            use std::io::Write as _;
            let _ = f.write_all(b"\n");
        });
        let _ = fs::remove_dir_all(dir);
    }
}
