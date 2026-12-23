//! Which row is selected, and which control-API command a key or click asks for.
//!
//! Playback, the queue and the volume live in the session. This module only remembers
//! the selection and turns the keymap into commands.

use std::collections::BTreeSet;
use std::time::Duration;

use dsdamp_control::{Command, State, Status, VOLUME_MAX_DB, VOLUME_MIN_DB};

use crate::keys;

use super::find::Find;
use super::info::Info;
use super::outputs::Outputs;

const VOLUME_STEP_DB: f32 = 1.0;

/// Which keymap context is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pane {
    /// Transport and readouts.
    Main,
    /// The queue list.
    Playlist,
    /// The keymap help list.
    Help,
    /// The outputs to choose from.
    Outputs,
    /// The search line and what matches it.
    Find,
    /// A short message that eats letter keys until it closes.
    Dialog(Dialog),
}

/// What a dialog is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dialog {
    /// Quit while a track is playing.
    Quit,
    /// The keymap names this and the core has no command for it yet.
    Unavailable,
    /// What a file holds, and how the playing one reaches the output.
    FileInfo,
}

/// Selection and overlays. Not playback.
#[derive(Debug)]
pub(crate) struct Ui {
    /// Active keymap context.
    pub pane: Pane,
    /// Selected queue row.
    pub cursor: usize,
    /// First visible queue row.
    pub scroll: usize,
    /// First visible help line.
    pub help_scroll: usize,
    /// Marked queue rows.
    pub marks: BTreeSet<usize>,
    /// Single-key shortcuts. The keymap defaults this to on.
    pub letters: bool,
    /// A line under the list: a skip, a lost output, or the end of the queue.
    pub message: String,
    /// The pointer is down on the progress bar.
    pub dragging: bool,
    /// The list of outputs.
    pub outputs: Outputs,
    /// The search.
    pub find: Find,
    /// File info.
    pub info: Info,
    /// Queue rows on the last frame. Keeps a moved selection on screen.
    rows: usize,
}

impl Default for Ui {
    fn default() -> Ui {
        Ui {
            pane: Pane::Main,
            cursor: 0,
            scroll: 0,
            help_scroll: 0,
            marks: BTreeSet::new(),
            letters: true,
            message: String::new(),
            dragging: false,
            outputs: Outputs::default(),
            find: Find::default(),
            info: Info::default(),
            rows: 0,
        }
    }
}

/// Something the screen asks the session to do.
#[derive(Debug, PartialEq)]
pub(crate) enum Order {
    /// A control-API command.
    Send(Command),
    /// Leave the terminal UI.
    Quit,
}

impl Ui {
    /// Drops marks and a cursor that point past the queue.
    pub(crate) fn sync(&mut self, state: &State) {
        let len = state.queue.len();
        if len == 0 {
            self.cursor = 0;
            self.scroll = 0;
            self.marks.clear();
            return;
        }
        if self.cursor >= len {
            self.cursor = len - 1;
        }
        self.marks.retain(|index| *index < len);
    }

    /// The keymap context name.
    pub(crate) fn focus(&self) -> &'static str {
        match self.pane {
            Pane::Main => "main",
            Pane::Playlist => "playlist",
            Pane::Help => "help",
            Pane::Outputs => "outputs",
            Pane::Find => "text",
            Pane::Dialog(_) => "dialog",
        }
    }

    /// Stops the window scrolling past the queue, and remembers `rows`.
    pub(crate) fn clamp_scroll(&mut self, rows: usize, len: usize) {
        self.rows = rows;
        if rows == 0 || len == 0 {
            self.scroll = 0;
            return;
        }
        let max = len.saturating_sub(rows);
        if self.scroll > max {
            self.scroll = max;
        }
    }

    /// Keeps `cursor` inside the visible window of `rows` lines.
    pub(crate) fn reveal(&mut self, rows: usize, len: usize) {
        if rows == 0 || len == 0 {
            self.scroll = 0;
            return;
        }
        let max = len.saturating_sub(rows);
        if self.scroll > max {
            self.scroll = max;
        }
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + rows {
            self.scroll = self.cursor + 1 - rows;
        }
    }

    /// Keeps the help window inside `lines`.
    pub(crate) fn clamp_help(&mut self, lines: usize, rows: usize) {
        let max = lines.saturating_sub(rows);
        if self.help_scroll > max {
            self.help_scroll = max;
        }
    }

    /// Moves the list by `delta` rows. Negative is toward the top.
    pub(crate) fn scroll_list(&mut self, len: usize, rows: usize, delta: i32) {
        self.scroll = scroll_window(self.scroll, len, rows, delta);
    }

    /// Moves the help text by `delta` lines.
    pub(crate) fn scroll_help(&mut self, lines: usize, rows: usize, delta: i32) {
        self.help_scroll = scroll_window(self.help_scroll, lines, rows, delta);
    }

    /// Selects `row` and shows the list.
    pub(crate) fn select_row(&mut self, row: usize, len: usize) {
        self.cursor = row.min(len.saturating_sub(1));
        self.pane = Pane::Playlist;
        self.reveal(self.rows, len);
    }

    /// What `key` asks for. `None` when the key only changes the screen.
    pub(crate) fn on_key(&mut self, state: &State, key: &str) -> Result<Option<Order>, String> {
        self.sync(state);
        let Some(hit) = keys::lookup("tui", self.focus(), self.letters, key)? else {
            return Ok(None);
        };
        Ok(self.act(state, &hit.action, key, hit.seek_secs, hit.confirm_if_playing))
    }

    /// Whether characters are typed into a field now, so [`Self::on_char`] takes them.
    pub(crate) fn typing(&self) -> bool {
        self.pane == Pane::Find
    }

    /// Types `ch` into the field.
    pub(crate) fn on_char(&mut self, state: &State, ch: char) {
        self.find.insert(state, ch);
    }

    fn act(
        &mut self,
        state: &State,
        action: &str,
        key: &str,
        seek_secs: Option<u32>,
        confirm: bool,
    ) -> Option<Order> {
        match action {
            "quit" => self.quit(state, confirm),
            "outputs" => {
                self.toggle_outputs(state);
                None
            }
            "choose-output" => self.choose_output(state),
            "close" => {
                self.close_dialog(state);
                None
            }
            "close-help" => {
                self.pane = Pane::Main;
                None
            }
            "help" => {
                self.pane = Pane::Help;
                self.help_scroll = 0;
                None
            }
            "move" if self.pane == Pane::Outputs => {
                self.outputs.step(if matches!(key, "up" | "k") { -1 } else { 1 });
                None
            }
            "move" if self.pane == Pane::Find => {
                self.find.step(state, if key == "up" { -1 } else { 1 });
                None
            }
            "play-selected" if self.pane == Pane::Find => self.play_match(state),
            "erase" => {
                self.find.erase(state);
                None
            }
            "find" => {
                self.open_find(state);
                None
            }
            "move" => {
                self.nudge(state, key);
                None
            }
            "mark" => {
                self.toggle_mark();
                None
            }
            "select-all" => {
                self.marks = (0..state.queue.len()).collect();
                None
            }
            "clear-marks" => {
                self.marks.clear();
                None
            }
            "file-info" => {
                self.open_info(state);
                None
            }
            "add-files" | "add-directory" | "preferences" | "menu" => {
                self.pane = Pane::Dialog(Dialog::Unavailable);
                None
            }
            // The screen hands typed characters to `on_char`, with their case.
            "character" => None,
            other => self.command(state, other, seek_secs).map(Order::Send),
        }
    }

    fn quit(&mut self, state: &State, confirm: bool) -> Option<Order> {
        if confirm && state.status == Status::Playing && !matches!(self.pane, Pane::Dialog(_)) {
            self.pane = Pane::Dialog(Dialog::Quit);
            None
        } else {
            Some(Order::Quit)
        }
    }

    fn close_dialog(&mut self, state: &State) {
        if self.pane == Pane::Outputs {
            self.toggle_outputs(state);
        }
        if self.pane == Pane::Dialog(Dialog::FileInfo) {
            self.close_info();
        }
        if matches!(self.pane, Pane::Dialog(_) | Pane::Find) {
            self.pane = Pane::Main;
        }
    }

    fn nudge(&mut self, state: &State, key: &str) {
        match key {
            "up" | "k" => {
                self.cursor = self.cursor.saturating_sub(1);
                self.pane = Pane::Playlist;
            }
            "down" | "j" => {
                if !state.queue.is_empty() {
                    self.cursor = (self.cursor + 1).min(state.queue.len() - 1);
                }
                self.pane = Pane::Playlist;
            }
            "left" | "h" => self.pane = Pane::Main,
            "right" | "l" => self.pane = Pane::Playlist,
            _ => {}
        }
        self.reveal(self.rows, state.queue.len());
    }

    fn toggle_mark(&mut self) {
        if !self.marks.insert(self.cursor) {
            self.marks.remove(&self.cursor);
        }
    }

    fn command(&mut self, state: &State, action: &str, seek_secs: Option<u32>) -> Option<Command> {
        Some(match action {
            "toggle-pause" => Command::TogglePause,
            "pause" => Command::Pause,
            "play" => Command::Play,
            "stop" => Command::Stop,
            "next" => Command::Next,
            "previous" => Command::Previous,
            "repeat" => Command::CycleRepeat,
            "shuffle" => Command::ToggleShuffle,
            "volume-up" => volume(state, true),
            "volume-down" => volume(state, false),
            "seek-forward" => seek_by(state, signed_secs(seek_secs, 1)),
            "seek-backward" => seek_by(state, signed_secs(seek_secs, -1)),
            "play-selected" => {
                if self.cursor < state.queue.len() {
                    Command::PlayIndex(self.cursor)
                } else {
                    return None;
                }
            }
            "remove" => return self.remove(state),
            _ => return None,
        })
    }

    fn remove(&mut self, state: &State) -> Option<Command> {
        if state.queue.is_empty() {
            return None;
        }
        let mut indexes: Vec<usize> = if self.marks.is_empty() {
            vec![self.cursor.min(state.queue.len() - 1)]
        } else {
            self.marks.iter().copied().filter(|index| *index < state.queue.len()).collect()
        };
        if indexes.is_empty() {
            return None;
        }
        indexes.sort_unstable();
        self.marks.clear();
        Some(Command::Remove(indexes))
    }
}

/// The transport button `index` (previous, play or pause, stop, next).
pub(crate) fn button_command(index: usize) -> Option<Command> {
    Some(match index {
        0 => Command::Previous,
        1 => Command::TogglePause,
        2 => Command::Stop,
        3 => Command::Next,
        _ => return None,
    })
}

/// Seek to `fraction` of the current track. `0` is the start and `1` is the end.
pub(crate) fn seek_fraction(state: &State, fraction: f32) -> Command {
    let fraction = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let total = state.track.as_ref().map(|track| track.duration().as_millis()).unwrap_or(0);
    let ms = u64::try_from(total).unwrap_or(u64::MAX);
    let at = ((ms as f64) * f64::from(fraction)).clamp(0.0, ms as f64);
    Command::Seek(Duration::from_millis(at as u64))
}

fn volume(state: &State, up: bool) -> Command {
    let step = if up { VOLUME_STEP_DB } else { -VOLUME_STEP_DB };
    Command::SetVolume((state.volume_db + step).clamp(VOLUME_MIN_DB, VOLUME_MAX_DB))
}

fn seek_by(state: &State, secs: i32) -> Command {
    let pos = if secs >= 0 {
        state.position.saturating_add(Duration::from_secs(u64::from(secs.unsigned_abs())))
    } else {
        state.position.saturating_sub(Duration::from_secs(u64::from(secs.unsigned_abs())))
    };
    Command::Seek(pos)
}

fn signed_secs(secs: Option<u32>, sign: i32) -> i32 {
    let secs = i32::try_from(secs.unwrap_or(10)).unwrap_or(10);
    sign * secs
}

/// A playing session on a one-second silent WAV, for the UI tests.
#[cfg(test)]
pub(crate) fn sample_playing() -> State {
    use std::sync::OnceLock;
    static TONE: OnceLock<std::path::PathBuf> = OnceLock::new();
    let path = TONE
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("dsdamp-tui-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("tone.wav");
            let partial = dir.join("tone.wav.part");
            std::fs::write(&partial, wav_bytes()).unwrap();
            std::fs::rename(&partial, &path).unwrap();
            path
        })
        .clone();
    let info = dsdamp_control::probe(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let dir = path.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
    let mut state = State::default();
    state.status = Status::Playing;
    state.queue = vec![path, dir.join("b.wav"), dir.join("c.wav")];
    state.index = Some(0);
    state.position = Duration::from_millis(500);
    state.renderer = "null".to_string();
    state.track = Some(info);
    state
}

#[cfg(test)]
fn wav_bytes() -> Vec<u8> {
    let frames = 44_100u32;
    let data_len = frames * 4;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&44_100u32.to_le_bytes());
    bytes.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(bytes.len() + data_len as usize, 0);
    bytes
}

fn scroll_window(scroll: usize, len: usize, rows: usize, delta: i32) -> usize {
    if delta == 0 || rows == 0 {
        return scroll;
    }
    let step = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
    let max = len.saturating_sub(rows);
    if delta < 0 { scroll.saturating_sub(step) } else { scroll.saturating_add(step).min(max) }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dsdamp_control::{Command, State, Status};

    use super::{Dialog, Order, Pane, Ui, sample_playing, seek_fraction};

    fn playing() -> State {
        sample_playing()
    }

    fn order(ui: &mut Ui, state: &State, key: &str) -> Option<Order> {
        ui.on_key(state, key).unwrap_or_else(|err| panic!("{err}"))
    }

    #[test]
    fn transport_keys_are_commands() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "space"), Some(Order::Send(Command::TogglePause)));
        assert_eq!(order(&mut ui, &state, "x"), Some(Order::Send(Command::Play)));
        assert_eq!(order(&mut ui, &state, "v"), Some(Order::Send(Command::Stop)));
        assert_eq!(order(&mut ui, &state, "b"), Some(Order::Send(Command::Next)));
        assert_eq!(order(&mut ui, &state, "z"), Some(Order::Send(Command::Previous)));
        assert_eq!(order(&mut ui, &state, "r"), Some(Order::Send(Command::CycleRepeat)));
        assert_eq!(order(&mut ui, &state, "s"), Some(Order::Send(Command::ToggleShuffle)));
    }

    #[test]
    fn quit_while_playing_asks_first_and_f10_leaves() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "q"), None);
        assert_eq!(ui.pane, Pane::Dialog(Dialog::Quit));
        assert_eq!(order(&mut ui, &state, "esc"), None);
        assert_eq!(ui.pane, Pane::Main);
        assert_eq!(order(&mut ui, &state, "f10"), Some(Order::Quit));
    }

    #[test]
    fn quit_while_stopped_leaves() {
        let mut state = playing();
        state.status = Status::Stopped;
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "q"), Some(Order::Quit));
    }

    #[test]
    fn arrows_move_the_selection_and_enter_plays_it() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "down"), None);
        assert_eq!(ui.cursor, 1);
        assert_eq!(ui.pane, Pane::Playlist);
        assert_eq!(order(&mut ui, &state, "enter"), Some(Order::Send(Command::PlayIndex(1))));
    }

    #[test]
    fn seek_and_volume_use_the_session_values() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(
            order(&mut ui, &state, "ctrl+right"),
            Some(Order::Send(Command::Seek(Duration::from_millis(10_500))))
        );
        assert_eq!(order(&mut ui, &state, "ctrl+left"), Some(Order::Send(Command::Seek(Duration::ZERO))));
        assert_eq!(order(&mut ui, &state, "ctrl+up"), Some(Order::Send(Command::SetVolume(0.0))));
        assert_eq!(order(&mut ui, &state, "ctrl+down"), Some(Order::Send(Command::SetVolume(-1.0))));
    }

    #[test]
    fn remove_marked_rows_and_a_plain_row() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "ctrl+a"), None);
        assert_eq!(order(&mut ui, &state, "delete"), Some(Order::Send(Command::Remove(vec![0, 1, 2]))));
        assert!(ui.marks.is_empty());
        ui.cursor = 2;
        assert_eq!(order(&mut ui, &state, "delete"), Some(Order::Send(Command::Remove(vec![2]))));
    }

    #[test]
    fn progress_fraction_is_the_track_position() {
        let state = playing();
        assert_eq!(seek_fraction(&state, 0.0), Command::Seek(Duration::ZERO));
        assert_eq!(seek_fraction(&state, 0.5), Command::Seek(Duration::from_millis(500)));
        assert_eq!(seek_fraction(&state, 1.0), Command::Seek(Duration::from_secs(1)));
        assert_eq!(seek_fraction(&state, f32::NAN), Command::Seek(Duration::ZERO));
    }

    #[test]
    fn help_and_unavailable_stay_on_screen() {
        let state = playing();
        let mut ui = Ui::default();
        assert_eq!(order(&mut ui, &state, "?"), None);
        assert_eq!(ui.pane, Pane::Help);
        assert_eq!(order(&mut ui, &state, "q"), None);
        assert_eq!(ui.pane, Pane::Main);
        assert_eq!(order(&mut ui, &state, "f2"), None);
        assert_eq!(ui.pane, Pane::Dialog(Dialog::Unavailable));
    }
}
