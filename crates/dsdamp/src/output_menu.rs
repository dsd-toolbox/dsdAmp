//! The menu of outputs, over the main window: which rows it shows and which one the pointer or
//! the arrow keys are on. What there is to choose from comes from the core ([`OutputList`]).

use dsdamp_control::{OutputEntry, OutputId, OutputList, State};
use dsdamp_skin::menu::{self, Item};
use dsdamp_skin::{Frame, font};

/// Where the menu's corner is: right of the clutterbar and below the title bar, so neither
/// button that opens it is covered.
const LEFT: i32 = 19;
const TOP: i32 = 14;
/// The window's height while the menu is open is at least this: the shaded main window alone
/// has no room for a menu. Six rows fit.
pub const MIN_HEIGHT: u32 = 14 + BORDER + 6 * ROW;
/// The height of a menu row and of both borders, as `dsdamp_skin::menu` draws them.
const ROW: u32 = 18;
const BORDER: u32 = 6;
/// The widest label that keeps the menu inside the window, at the menu's text size.
const LABEL_WIDTH: i32 = 200;
const LABEL_PX: f32 = 11.0;

/// An open menu.
#[derive(Debug)]
pub struct OutputMenu {
    list: OutputList,
    /// The first entry shown.
    top: usize,
    /// The highlighted entry.
    selected: Option<usize>,
}

impl OutputMenu {
    /// A menu of what `list` finds.
    pub fn new(list: OutputList) -> OutputMenu {
        OutputMenu { list, top: 0, selected: None }
    }

    /// Takes in what discovery has found. Returns whether to redraw, which stays true while
    /// there is more to come.
    pub fn poll(&mut self, state: &State) -> bool {
        self.list.poll(state) || !self.list.searching().is_empty()
    }

    /// How many rows fit in a window `height` high.
    fn room(height: u32) -> usize {
        usize::try_from(height.saturating_sub(TOP.unsigned_abs() + BORDER) / ROW).unwrap_or(0)
    }

    /// The last row, when there is something to say: how the search goes, or that there are
    /// more entries than fit.
    fn footer(&self, height: u32) -> Option<String> {
        let more = self.list.entries().len() > Self::room(height);
        self.list.status().or_else(|| more.then(|| "Scroll for more".to_owned()))
    }

    /// How many entries are shown in a window `height` high.
    fn rows(&self, height: u32) -> usize {
        Self::room(height).saturating_sub(usize::from(self.footer(height).is_some())).max(1)
    }

    fn shown(&self, height: u32) -> &[OutputEntry] {
        let entries = self.list.entries();
        let top = self.top.min(entries.len());
        &entries[top..entries.len().min(top + self.rows(height))]
    }

    fn items(&self, state: &State, height: u32) -> Vec<Item> {
        let label = |e: &OutputEntry| {
            let text = if e.is_opening(state) { format!("{}...", e.describe()) } else { e.describe() };
            font::ellipsize(&text, LABEL_PX, LABEL_WIDTH, false)
        };
        let mut items: Vec<Item> = self
            .shown(height)
            .iter()
            .map(|e| Item::action(e.id.to_string(), label(e)).checked(e.is_current(state)))
            .collect();
        if let Some(status) = self.footer(height) {
            let status = font::ellipsize(&status, LABEL_PX, LABEL_WIDTH, false);
            items.push(Item::action("", status).enabled(false));
        }
        items
    }

    /// Draws the menu into the window's `frame`.
    pub fn draw(&self, frame: &mut Frame, state: &State) {
        let (_, height) = frame.layout_size();
        let mut popup = Frame::new_like(frame, 1, 1);
        let highlighted = self.selected.and_then(|i| i.checked_sub(self.top));
        menu::draw(&mut popup, &self.items(state, height), highlighted);
        let (w, h) = popup.layout_size();
        let (w, h) = (i32::try_from(w).unwrap_or(0), i32::try_from(h).unwrap_or(0));
        frame.copy_from(&popup, 0, 0, w, h, LEFT, TOP);
    }

    /// Whether window point `(x, y)` is on the menu.
    pub fn contains(&self, x: i32, y: i32, state: &State, height: u32) -> bool {
        let (w, h) = menu::size(&self.items(state, height));
        let inside = |at: i32, size: u32| u32::try_from(at).is_ok_and(|at| at < size);
        inside(x - LEFT, w) && inside(y - TOP, h)
    }

    /// Highlights the entry at window point `(x, y)`, if any. Returns whether that changed.
    pub fn hover(&mut self, x: i32, y: i32, state: &State, height: u32) -> bool {
        let items = self.items(state, height);
        let width = i32::try_from(menu::size(&items).0).unwrap_or(0);
        let row = menu::hit(&items, x - LEFT, y - TOP, width).filter(|r| *r < self.shown(height).len());
        let selected = row.map(|r| r + self.top);
        std::mem::replace(&mut self.selected, selected) != selected
    }

    /// Moves the highlight one entry down or up, from the output in use at first, and scrolls
    /// to it.
    pub fn step(&mut self, down: bool, state: &State, height: u32) {
        let entries = self.list.entries();
        let Some(last) = entries.len().checked_sub(1) else { return };
        let next = match self.selected {
            Some(i) if down => (i + 1).min(last),
            Some(i) => i.saturating_sub(1),
            None => entries.iter().position(|e| e.is_current(state)).unwrap_or(0),
        };
        self.selected = Some(next);
        let rows = self.rows(height);
        self.top = self.top.min(next).max((next + 1).saturating_sub(rows));
    }

    /// Scrolls by `rows`.
    pub fn scroll(&mut self, rows: i32, height: u32) {
        let last = self.list.entries().len().saturating_sub(self.rows(height));
        let by = usize::try_from(rows.unsigned_abs()).unwrap_or(0);
        self.top = if rows < 0 { self.top.saturating_sub(by) } else { (self.top + by).min(last) };
        self.selected = None;
    }

    /// The highlighted output.
    pub fn chosen(&self) -> Option<&OutputId> {
        self.selected.and_then(|i| self.list.entries().get(i)).map(|e| &e.id)
    }
}
