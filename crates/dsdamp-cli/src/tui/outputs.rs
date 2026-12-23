//! The list of outputs, in place of the queue: which row is selected, and which one a key or a
//! click chooses. What there is to choose from comes from the core ([`OutputList`]).

use dsdamp_control::{OutputEntry, OutputList, State};

use super::model::{Order, Pane, Ui};
use super::view::Pointer;

/// The state of the list. Closed when `list` is `None`.
#[derive(Debug)]
pub(crate) struct Outputs {
    list: Option<OutputList>,
    /// Starts looking for outputs. Tests put a list of their own here.
    pub find: fn() -> OutputList,
    cursor: usize,
    scroll: usize,
}

impl Default for Outputs {
    fn default() -> Outputs {
        Outputs { list: None, find: OutputList::discover, cursor: 0, scroll: 0 }
    }
}

impl Outputs {
    fn entries(&self) -> &[OutputEntry] {
        self.list.as_ref().map_or(&[], OutputList::entries)
    }

    /// Moves the selection by `rows`.
    pub(crate) fn step(&mut self, rows: i32) {
        let last = self.entries().len().saturating_sub(1);
        let by = usize::try_from(rows.unsigned_abs()).unwrap_or(0);
        self.cursor = if rows < 0 { self.cursor.saturating_sub(by) } else { (self.cursor + by).min(last) };
    }

    /// The text of the list in `rows` lines, and which line is selected. Takes in what
    /// discovery has found.
    pub(crate) fn lines(&mut self, state: &State, rows: usize) -> (Vec<String>, Option<usize>) {
        let Some(list) = &mut self.list else { return (Vec::new(), None) };
        list.poll(state);
        let status = list.status();
        // The status keeps the last line, unless that is the only one.
        let shown = if status.is_some() && rows > 1 { rows - 1 } else { rows };
        let entries = list.entries();
        self.cursor = self.cursor.min(entries.len().saturating_sub(1));
        self.scroll = self.scroll.min(self.cursor).max((self.cursor + 1).saturating_sub(shown));
        let mut lines: Vec<String> =
            entries.iter().skip(self.scroll).take(shown).map(|e| row(e, state)).collect();
        let selected = (!lines.is_empty()).then(|| self.cursor - self.scroll);
        if let Some(status) = status {
            if lines.len() < rows {
                lines.push(format!("   {status}"));
            }
        }
        (lines, selected)
    }
}

fn row(entry: &OutputEntry, state: &State) -> String {
    let mark = if entry.is_current(state) { '>' } else { ' ' };
    let opening = if entry.is_opening(state) { "  opening..." } else { "" };
    format!("{mark}  {}{opening}", entry.describe())
}

impl Ui {
    /// Opens the list and starts looking, or closes it.
    pub(crate) fn toggle_outputs(&mut self, state: &State) {
        if self.pane == Pane::Outputs {
            self.pane = Pane::Main;
            self.outputs.list = None;
            return;
        }
        let mut list = (self.outputs.find)();
        list.poll(state);
        self.outputs.cursor = list.entries().iter().position(|e| e.is_current(state)).unwrap_or(0);
        self.outputs.scroll = 0;
        self.outputs.list = Some(list);
        self.pane = Pane::Outputs;
    }

    /// Moves playback to the selected output and closes the list.
    pub(crate) fn choose_output(&mut self, state: &State) -> Option<Order> {
        let order = self.outputs.entries().get(self.outputs.cursor).map(|e| Order::Send(e.id.switch()))?;
        self.toggle_outputs(state);
        self.message.clear();
        Some(order)
    }

    /// A click or the wheel while the list is open. It has `rows` lines from line
    /// `origin` on.
    pub(crate) fn outputs_pointer(
        &mut self,
        state: &State,
        origin: u16,
        rows: u16,
        pointer: Pointer,
    ) -> Option<Order> {
        match pointer {
            Pointer::Scroll(delta) => self.outputs.step(delta.signum()),
            Pointer::Down(_, y) => {
                let line = usize::from(y.checked_sub(origin).filter(|line| *line < rows)?);
                let index = self.outputs.scroll + line;
                // The status line below a full list is not an output.
                let on_status = line + 1 == usize::from(rows)
                    && rows > 1
                    && self.outputs.list.as_ref().is_some_and(|l| l.status().is_some());
                if index < self.outputs.entries().len() && !on_status {
                    self.outputs.cursor = index;
                    return self.choose_output(state);
                }
            }
            Pointer::Drag(..) | Pointer::Up => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use dsdamp_control::{Command, OutputEntry, OutputKind, OutputList, State, Visualiser};

    use crate::tui::model::{Order, Pane, Ui, sample_playing};
    use crate::tui::view::{Frame, Pointer, draw, on_pointer};

    fn entry(id: &str, name: &str) -> OutputEntry {
        OutputEntry::new(id.parse().unwrap(), name, "")
    }

    /// Two outputs, and a search that never ends.
    fn some_outputs() -> OutputList {
        let known = vec![entry("system", "System default output"), entry("sonos:R1", "Kitchen")];
        let forever = Box::new(|| {
            loop {
                std::thread::park();
            }
        });
        OutputList::start(known, vec![(OutputKind::Cast, forever)])
    }

    fn many_outputs() -> OutputList {
        OutputList::start(
            (0..30).map(|i| entry(&format!("cast:TV {i}"), &format!("TV {i}"))).collect(),
            vec![],
        )
    }

    fn ui(find: fn() -> OutputList) -> (Ui, State) {
        let mut state = sample_playing();
        state.output_id = "sonos:R1".to_owned();
        let mut ui = Ui::default();
        ui.outputs.find = find;
        (ui, state)
    }

    fn key(ui: &mut Ui, state: &State, key: &str) -> Option<Order> {
        ui.on_key(state, key).unwrap_or_else(|err| panic!("{err}"))
    }

    fn screen(ui: &mut Ui, state: &State) -> Frame {
        draw(ui, state, &Visualiser::default(), 80, 12)
    }

    fn switch(id: &str) -> Option<Order> {
        Some(Order::Send(Command::SwitchOutput(id.to_owned())))
    }

    #[test]
    fn the_keyboard_opens_the_list_and_chooses() {
        let (mut ui, mut state) = ui(some_outputs);
        assert_eq!(key(&mut ui, &state, "u"), None);
        assert_eq!(ui.pane, Pane::Outputs);
        state.switching_to = Some("system".to_owned());
        let frame = screen(&mut ui, &state);
        let text = frame.lines.join("\n");
        assert!(text.contains(">  Kitchen (Sonos)"), "{text}");
        assert!(text.contains("   System default output  opening..."), "{text}");
        assert!(text.contains("Searching the network"), "{text}");
        // The selection starts on the output in use.
        assert_eq!(frame.cursor_line, Some(frame.playlist_origin + 1));
        // Playback keys do nothing here.
        assert_eq!(key(&mut ui, &state, "x"), None);
        assert_eq!(key(&mut ui, &state, "up"), None);
        assert_eq!(key(&mut ui, &state, "enter"), switch("system"));
        assert_eq!(ui.pane, Pane::Main);
        for close in ["esc", "q", "u"] {
            key(&mut ui, &state, "u");
            assert_eq!(key(&mut ui, &state, close), None);
            assert_eq!(ui.pane, Pane::Main, "{close}");
        }
    }

    #[test]
    fn the_mouse_opens_the_list_and_chooses() {
        let (mut ui, state) = ui(some_outputs);
        let frame = screen(&mut ui, &state);
        let open = Pointer::Down(frame.output.x, frame.output.y);
        assert_eq!(on_pointer(&mut ui, &state, &frame, open), None);
        assert_eq!(ui.pane, Pane::Outputs);
        let frame = screen(&mut ui, &state);
        // The line below the entries is the status.
        let status = Pointer::Down(4, frame.playlist_origin + 2);
        assert_eq!(on_pointer(&mut ui, &state, &frame, status), None);
        let first = Pointer::Down(4, frame.playlist_origin);
        assert_eq!(on_pointer(&mut ui, &state, &frame, first), switch("system"));
        // The same place closes it.
        on_pointer(&mut ui, &state, &frame, open);
        on_pointer(&mut ui, &state, &frame, open);
        assert_eq!(ui.pane, Pane::Main);
    }

    #[test]
    fn a_long_list_scrolls_with_the_selection() {
        let (mut ui, mut state) = ui(many_outputs);
        state.output_id = "cast:TV 0".to_owned();
        key(&mut ui, &state, "u");
        for _ in 0..40 {
            key(&mut ui, &state, "down");
        }
        let frame = screen(&mut ui, &state);
        assert!(frame.lines.iter().any(|l| l.contains("TV 29")), "{:?}", frame.lines);
        let selected = frame.cursor_line.and_then(|y| frame.lines.get(usize::from(y))).unwrap();
        assert!(selected.contains("TV 29"), "{selected}");
        on_pointer(&mut ui, &state, &frame, Pointer::Scroll(-3));
        assert_eq!(key(&mut ui, &state, "enter"), switch("cast:TV 28"));
        // A click counts from the scrolled window.
        key(&mut ui, &state, "u");
        for _ in 0..40 {
            key(&mut ui, &state, "j");
        }
        let frame = screen(&mut ui, &state);
        let line = frame.lines.iter().position(|l| l.contains("TV 27")).unwrap();
        let click = Pointer::Down(4, u16::try_from(line).unwrap());
        assert_eq!(on_pointer(&mut ui, &state, &frame, click), switch("cast:TV 27"));
    }
}
