//! Find: a search line and the queue entries that match it, in place of the queue. What
//! matches and what an entry is called come from the core ([`dsdamp_control::find`]).

use std::path::PathBuf;

use dsdamp_control::{Command, State, find};

use super::model::{Order, Pane, Ui};
use super::view::{Pointer, columns, tail};

/// The longest query kept, in characters.
const MAX_QUERY: usize = 200;

/// What was typed and which entry is selected.
#[derive(Debug, Default)]
pub(crate) struct Find {
    query: String,
    /// The selected entry. The path finds it again when the queue changes.
    selected: Option<(usize, PathBuf)>,
    /// First match shown.
    scroll: usize,
}

impl Find {
    fn select(&mut self, state: &State, index: Option<usize>) {
        self.selected = index.and_then(|i| state.queue.get(i).map(|p| (i, p.clone())));
    }

    /// The matches, and which of them is selected. The selection moves to a neighbour when its
    /// entry is gone.
    fn matches(&mut self, state: &State) -> (Vec<usize>, usize) {
        let matches = find::find(state, &self.query);
        let kept = self.selected.as_ref().and_then(|(index, path)| {
            let same = state.queue.get(*index) == Some(path);
            let index = if same { Some(*index) } else { state.queue.iter().position(|entry| entry == path) }?;
            matches.binary_search(&index).ok()
        });
        let row = kept.unwrap_or_else(|| {
            let near = self.selected.as_ref().map_or(0, |(index, _)| *index);
            matches.partition_point(|m| *m < near).min(matches.len().saturating_sub(1))
        });
        self.select(state, matches.get(row).copied());
        (matches, row)
    }

    /// Adds `ch` to the query and selects the first match.
    pub(crate) fn insert(&mut self, state: &State, ch: char) {
        if !ch.is_control() && self.query.chars().count() < MAX_QUERY {
            self.query.push(ch);
            self.search(state);
        }
    }

    /// Takes the last character off the query.
    pub(crate) fn erase(&mut self, state: &State) {
        if self.query.pop().is_some() {
            self.search(state);
        }
    }

    fn search(&mut self, state: &State) {
        self.scroll = 0;
        let first = if self.query.trim().is_empty() {
            state.index
        } else {
            find::find(state, &self.query).first().copied()
        };
        self.select(state, first);
    }

    /// Moves the selection by `rows` matches.
    pub(crate) fn step(&mut self, state: &State, rows: i32) {
        let (matches, row) = self.matches(state);
        let by = usize::try_from(rows.unsigned_abs()).unwrap_or(0);
        let to = if rows < 0 { row.saturating_sub(by) } else { row.saturating_add(by) };
        self.select(state, matches.get(to.min(matches.len().saturating_sub(1))).copied());
    }

    /// The search line and the matches in `rows` lines of `width` columns, and which line is
    /// selected.
    pub(crate) fn lines(&mut self, state: &State, rows: usize, width: usize) -> (Vec<String>, Option<usize>) {
        let (matches, row) = self.matches(state);
        let shown = rows.saturating_sub(1);
        self.scroll = self.scroll.min(row).max((row + 1).saturating_sub(shown));
        let count = format!("_  ({} of {})", matches.len(), state.queue.len());
        let room = width.saturating_sub("Find: ".len() + columns(&count));
        let mut lines = vec![format!("Find: {}{count}", tail(&self.query, room))];
        for index in matches.iter().skip(self.scroll).take(shown) {
            let mark = if state.index == Some(*index) { '>' } else { ' ' };
            let label = find::label(state, *index).unwrap_or_default();
            lines.push(format!("{mark}  {:3} {label}", index + 1));
        }
        let selected = (lines.len() > 1).then(|| row - self.scroll + 1);
        (lines, selected)
    }
}

impl Ui {
    /// Opens the search on every entry, at the current one.
    pub(crate) fn open_find(&mut self, state: &State) {
        self.find = Find::default();
        self.find.select(state, state.index);
        self.message.clear();
        self.pane = Pane::Find;
    }

    /// Plays the selected match and closes the search. Without a match it stays open.
    pub(crate) fn play_match(&mut self, state: &State) -> Option<Order> {
        let (matches, row) = self.find.matches(state);
        let index = matches.get(row).copied()?;
        self.select_row(index, state.queue.len());
        Some(Order::Send(Command::PlayIndex(index)))
    }

    /// A click or the wheel while the search is open. Its lines start at `origin`.
    pub(crate) fn find_pointer(
        &mut self,
        state: &State,
        origin: u16,
        rows: u16,
        pointer: Pointer,
    ) -> Option<Order> {
        match pointer {
            Pointer::Scroll(delta) => self.find.step(state, delta.signum()),
            Pointer::Down(_, y) => {
                let line = usize::from(y.checked_sub(origin).filter(|line| *line < rows)?);
                // The first line is the search line.
                let at = self.find.scroll + line.checked_sub(1)?;
                let index = self.find.matches(state).0.get(at).copied()?;
                self.find.select(state, Some(index));
                return self.play_match(state);
            }
            Pointer::Drag(..) | Pointer::Up => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use dsdamp_control::{Command, State, Visualiser};

    use crate::tui::model::{Order, Pane, Ui, sample_playing};
    use crate::tui::view::{Frame, Pointer, columns, draw, on_pointer};

    fn queue() -> State {
        let mut state = sample_playing();
        state.queue = ["Blue Train", "Quiet Nights", "Blue in Green", "So What"]
            .map(|n| format!("/m/{n}.flac").into())
            .into();
        state.index = Some(1);
        state
    }

    fn key(ui: &mut Ui, state: &State, key: &str) -> Option<Order> {
        ui.on_key(state, key).unwrap_or_else(|err| panic!("{err}"))
    }

    fn typed(ui: &mut Ui, state: &State, text: &str) {
        text.chars().for_each(|c| ui.on_char(state, c));
    }

    fn screen(ui: &mut Ui, state: &State, height: u16) -> Frame {
        draw(ui, state, &Visualiser::default(), 60, height)
    }

    fn selected(frame: &Frame) -> &str {
        frame.cursor_line.and_then(|y| frame.lines.get(usize::from(y))).map_or("", |l| l.trim_end())
    }

    fn play(index: usize) -> Option<Order> {
        Some(Order::Send(Command::PlayIndex(index)))
    }

    #[test]
    fn typing_filters_and_enter_plays_the_match() {
        let state = queue();
        let mut ui = Ui::default();
        assert_eq!(key(&mut ui, &state, "/"), None);
        let frame = screen(&mut ui, &state, 20);
        assert_eq!(selected(&frame), ">    2 Quiet Nights");
        assert!(frame.lines.iter().any(|l| l.contains("Find: _  (4 of 4)")), "{:?}", frame.lines);

        // Letters that are commands elsewhere, q and Space are typed here.
        assert!(ui.typing());
        typed(&mut ui, &state, "BLUE q");
        let frame = screen(&mut ui, &state, 20);
        assert_eq!(selected(&frame), "");
        assert!(frame.lines.iter().any(|l| l.contains("Find: BLUE q_  (0 of 4)")), "{:?}", frame.lines);
        assert_eq!(key(&mut ui, &state, "enter"), None);
        assert_eq!(ui.pane, Pane::Find, "nothing to play");

        key(&mut ui, &state, "backspace");
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "     1 Blue Train");
        key(&mut ui, &state, "down");
        key(&mut ui, &state, "down");
        assert_eq!(key(&mut ui, &state, "enter"), play(2));
        assert_eq!((&ui.pane, ui.cursor), (&Pane::Playlist, 2));
        assert!(!ui.typing());
    }

    #[test]
    fn esc_closes_and_the_next_search_starts_empty() {
        let state = queue();
        let mut ui = Ui::default();
        key(&mut ui, &state, "/");
        typed(&mut ui, &state, "what");
        assert_eq!(key(&mut ui, &state, "esc"), None);
        assert_eq!(ui.pane, Pane::Main);
        key(&mut ui, &state, "/");
        assert_eq!(selected(&screen(&mut ui, &state, 20)), ">    2 Quiet Nights");
        // Erasing an empty query does nothing.
        key(&mut ui, &state, "backspace");
        assert_eq!(key(&mut ui, &state, "enter"), play(1));
    }

    #[test]
    fn the_mouse_plays_a_match_and_the_wheel_moves() {
        let state = queue();
        let mut ui = Ui::default();
        key(&mut ui, &state, "/");
        typed(&mut ui, &state, "blue");
        let frame = screen(&mut ui, &state, 20);
        on_pointer(&mut ui, &state, &frame, Pointer::Scroll(3));
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "     3 Blue in Green");
        let origin = frame.playlist_origin;
        for nothing in [origin, origin + 3] {
            assert_eq!(on_pointer(&mut ui, &state, &frame, Pointer::Down(5, nothing)), None);
        }
        assert_eq!(on_pointer(&mut ui, &state, &frame, Pointer::Down(5, origin + 1)), play(0));
        assert_eq!(ui.pane, Pane::Playlist);
    }

    #[test]
    fn the_selection_follows_its_entry_when_the_queue_changes() {
        let mut state = queue();
        let mut ui = Ui::default();
        key(&mut ui, &state, "/");
        key(&mut ui, &state, "down");
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "     3 Blue in Green");
        state.queue.remove(0);
        state.index = Some(0);
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "     2 Blue in Green");
        // Its entry goes: a neighbour is selected.
        state.queue.remove(1);
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "     2 So What");
        state.queue.clear();
        state.index = None;
        assert_eq!(selected(&screen(&mut ui, &state, 20)), "");
        assert_eq!(key(&mut ui, &state, "down"), None);
        assert_eq!(key(&mut ui, &state, "enter"), None);
    }

    #[test]
    fn long_lists_and_queries_fit_every_size() {
        let mut state = queue();
        state.queue = (0..100).map(|i| format!("/m/Song {i}.flac").into()).collect();
        state.index = Some(99);
        let mut ui = Ui::default();
        key(&mut ui, &state, "/");
        assert_eq!(selected(&screen(&mut ui, &state, 12)), ">  100 Song 99");
        typed(&mut ui, &state, &"é".repeat(300));
        for (width, height) in [(60, 12), (5, 5), (1, 1), (20, 3)] {
            let frame = draw(&mut ui, &state, &Visualiser::default(), width, height);
            assert!(frame.lines.iter().all(|l| columns(l) == usize::from(width)));
        }
    }
}
