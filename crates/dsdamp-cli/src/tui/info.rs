//! File info, in place of the queue: the playing track, or a queue entry that is read on a
//! thread of its own, because a slow network mount can take long to answer. The facts and
//! their wording come from the core ([`FileInfo`]).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use dsdamp_control::State;
use dsdamp_control::file_info::FileInfo;

use super::model::{Dialog, Pane, Ui};
use super::view::wrap;

type Answer = Result<FileInfo, String>;

/// Which file is shown.
#[derive(Debug, Default)]
enum Shown {
    /// Whatever plays, as it changes.
    #[default]
    Playing,
    /// A queue entry. Dropping the receiver drops an answer that comes too late.
    Reading(PathBuf, Receiver<Answer>),
    /// A queue entry that was read.
    Read(PathBuf, Answer),
}

/// The state of the dialog.
#[derive(Debug)]
pub(crate) struct Info {
    shown: Shown,
    /// Reads a file. Tests put a slow or failing one here.
    pub read: fn(&Path) -> Answer,
    /// Opened from the playlist, so closing goes back there.
    from_playlist: bool,
}

impl Default for Info {
    fn default() -> Info {
        Info {
            shown: Shown::Playing,
            read: |path| FileInfo::read(path).map_err(|e| e.to_string()),
            from_playlist: false,
        }
    }
}

impl Info {
    fn start(&self, path: PathBuf) -> Shown {
        let (tx, rx) = mpsc::channel();
        let (read, file) = (self.read, path.clone());
        let thread = std::thread::Builder::new().name("dsdamp-info".to_owned()).spawn(move || {
            // Nobody waits any more when the dialog was closed.
            let _ = tx.send(read(&file));
        });
        match thread {
            Ok(_) => Shown::Reading(path, rx),
            Err(e) => Shown::Read(path, Err(e.to_string())),
        }
    }

    /// Takes in the answer, when there is one.
    fn poll(&mut self) {
        let Shown::Reading(path, answer) = &mut self.shown else { return };
        let answer = match answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("reading it failed".to_owned()),
        };
        self.shown = Shown::Read(std::mem::take(path), answer);
    }

    /// The text, in lines of `width` columns.
    pub(crate) fn lines(&mut self, state: &State, width: usize) -> Vec<String> {
        self.poll();
        match &self.shown {
            Shown::Playing => playing(state, width),
            // It plays by now: then there is more to say.
            Shown::Reading(path, _) | Shown::Read(path, _) if plays(state, path) => playing(state, width),
            Shown::Reading(path, _) => problem(path, "Reading...", width),
            Shown::Read(_, Ok(info)) => facts(info, width),
            Shown::Read(path, Err(e)) => problem(path, &format!("Can't read it: {e}"), width),
        }
    }
}

/// Whether `path` is the current entry and open.
fn plays(state: &State, path: &Path) -> bool {
    let current = state.index.and_then(|i| state.queue.get(i));
    state.track.is_some() && current.is_some_and(|p| p == path)
}

fn playing(state: &State, width: usize) -> Vec<String> {
    match FileInfo::playing(state) {
        Some(info) => facts(&info, width),
        None => vec!["File info".to_owned(), "No track.".to_owned()],
    }
}

fn facts(info: &FileInfo, width: usize) -> Vec<String> {
    let mut lines = wrap(&info.heading, width);
    let label = info.rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0) + 2;
    for (name, value) in &info.rows {
        // Too narrow for two columns: one under the other.
        let indent = if width >= label * 2 { label } else { 0 };
        let mut values = wrap(value, width - indent).into_iter();
        if indent == 0 {
            lines.push((*name).to_owned());
        } else {
            lines.push(format!("{name:indent$}{}", values.next().unwrap_or_default()));
        }
        lines.extend(values.map(|v| format!("{:indent$}{v}", "")));
    }
    lines.extend(wrap(&info.path.display().to_string(), width));
    lines
}

fn problem(path: &Path, what: &str, width: usize) -> Vec<String> {
    let mut lines = vec!["File info".to_owned()];
    lines.extend(wrap(what, width));
    lines.extend(wrap(&path.display().to_string(), width));
    lines
}

impl Ui {
    /// Opens file info: on the selected entry in the playlist, else on what plays.
    pub(crate) fn open_info(&mut self, state: &State) {
        self.info.from_playlist = self.pane == Pane::Playlist;
        let entry = state.queue.get(self.cursor).filter(|_| self.info.from_playlist);
        self.info.shown = match entry {
            Some(path) if !(state.track.is_some() && state.index == Some(self.cursor)) => {
                self.info.start(path.clone())
            }
            _ => Shown::Playing,
        };
        self.pane = Pane::Dialog(Dialog::FileInfo);
    }

    /// Closes file info. An answer still on its way is dropped.
    pub(crate) fn close_info(&mut self) {
        self.info.shown = Shown::Playing;
        self.pane = if self.info.from_playlist { Pane::Playlist } else { Pane::Main };
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use dsdamp_control::file_info::FileInfo;
    use dsdamp_control::{State, Visualiser};

    use crate::tui::model::{Pane, Ui, sample_playing};
    use crate::tui::view::{columns, draw};

    fn key(ui: &mut Ui, state: &State, key: &str) {
        assert_eq!(ui.on_key(state, key).unwrap_or_else(|err| panic!("{err}")), None);
    }

    fn screen(ui: &mut Ui, state: &State) -> String {
        draw(ui, state, &Visualiser::default(), 60, 24).lines.join("\n")
    }

    /// Draws until `text` shows.
    fn wait_for(ui: &mut Ui, state: &State, text: &str) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let shown = screen(ui, state);
            if shown.contains(text) {
                return shown;
            }
            assert!(Instant::now() < end, "no {text:?} in:\n{shown}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn never(_: &Path) -> Result<FileInfo, String> {
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn the_playing_track_is_shown_and_followed() {
        let mut state = sample_playing();
        let mut ui = Ui::default();
        key(&mut ui, &state, "f3");
        let shown = screen(&mut ui, &state);
        assert!(shown.contains("PCM, 44.1 kHz, 16 bit"), "{shown}");
        assert!(shown.contains("tone.wav"), "{shown}");
        if let Some(track) = &mut state.track {
            track.title = "The next one".to_owned();
        }
        assert!(screen(&mut ui, &state).contains("The next one"));
        state.track = None;
        assert!(screen(&mut ui, &state).contains("No track."));
        key(&mut ui, &state, "esc");
        assert_eq!(ui.pane, Pane::Main);
    }

    #[test]
    fn a_selected_entry_is_read_without_waiting() {
        let mut state = sample_playing();
        // A second copy of the entry that plays is another entry, and really read.
        state.queue[1] = state.queue[0].with_file_name("other.wav");
        std::fs::copy(&state.queue[0], &state.queue[1]).unwrap();
        let mut ui = Ui::default();
        key(&mut ui, &state, "down");
        key(&mut ui, &state, "f3");
        let shown = wait_for(&mut ui, &state, "PCM, 44.1 kHz, 16 bit");
        assert!(shown.contains("other.wav") && !shown.contains("Signal path"), "{shown}");
        key(&mut ui, &state, "esc");
        assert_eq!((&ui.pane, ui.cursor), (&Pane::Playlist, 1));

        // c.wav does not exist.
        key(&mut ui, &state, "down");
        key(&mut ui, &state, "f3");
        let shown = wait_for(&mut ui, &state, "Can't read it");
        assert!(shown.contains("c.wav"), "{shown}");
    }

    #[test]
    fn a_slow_file_shows_reading_and_its_late_answer_is_dropped() {
        let mut state = sample_playing();
        let mut ui = Ui::default();
        ui.info.read = never;
        key(&mut ui, &state, "down");
        key(&mut ui, &state, "f3");
        let shown = screen(&mut ui, &state);
        assert!(shown.contains("Reading...") && shown.contains("b.wav"), "{shown}");
        // It starts to play meanwhile.
        state.index = Some(1);
        assert!(screen(&mut ui, &state).contains("44.1 kHz"));
        state.index = Some(0);
        key(&mut ui, &state, "esc");
        // Another entry: the first one's answer has nowhere to go.
        ui.info.read = |path| Err(format!("asked for {}", path.display()));
        key(&mut ui, &state, "down");
        key(&mut ui, &state, "f3");
        let shown = wait_for(&mut ui, &state, "asked for");
        assert!(shown.contains("c.wav") && !shown.contains("b.wav"), "{shown}");
    }

    #[test]
    fn a_long_path_wraps_whole_and_every_size_draws() {
        let mut state = sample_playing();
        let long = format!("/music/{}/end.wav", "folder/".repeat(20));
        if let Some(track) = &mut state.track {
            track.path = long.clone().into();
        }
        let mut ui = Ui::default();
        key(&mut ui, &state, "f3");
        let frame = draw(&mut ui, &state, &Visualiser::default(), 60, 24);
        let joined: String = frame.lines.iter().map(|l| l.trim_end()).collect();
        assert!(joined.contains(&long), "{joined}");
        for width in [1, 2, 7, 20, 39] {
            let frame = draw(&mut ui, &state, &Visualiser::default(), width, 24);
            assert!(frame.lines.iter().all(|l| columns(l) == usize::from(width)));
        }
    }
}
