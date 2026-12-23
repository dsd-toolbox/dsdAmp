//! The two windows that open beside the classic ones: Jump to File and File Info. What they
//! show and what a click or a key does in them; no window system here, so all of it runs in
//! tests. What matches a search and what a file holds come from the core
//! ([`dsdamp_control::find`], [`FileInfo`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use dsdamp_control::file_info::FileInfo;
use dsdamp_control::{Command, State, find};
use dsdamp_skin::library_window::{Field, Hot, inside};
use dsdamp_skin::{Frame, Skin, info_window, jump_window};

/// Two presses on one row within this time play it.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// The longest search text, in characters.
const MAX_QUERY: usize = 200;
/// The title bar's height, in layout pixels.
const TITLE_BAR: i32 = 20;

/// Keys these windows act on. Everything typed goes to [`Popup::text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Escape: close.
    Escape,
    /// Enter: play the selected match, or close File Info.
    Enter,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
}

/// What an input asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// Nothing beyond a redraw.
    Stay,
    /// Close this window.
    Close,
    /// Send this to the core and close this window.
    Play(Command),
    /// Move this window with the pointer.
    Drag,
}

/// The open window.
#[derive(Debug)]
pub enum Popup {
    /// Jump to File.
    Jump(Jump),
    /// File Info.
    Info(Info),
}

/// Jump to File: the search and its matches.
#[derive(Debug)]
pub struct Jump {
    search: Field,
    /// Queue indexes that match, in queue order.
    matches: Vec<usize>,
    /// The selected match, as a position in `matches`.
    selected: usize,
    top: usize,
    pressed: Option<Hot>,
    /// The last press on a row, for double clicks.
    last_press: Option<(usize, Duration)>,
}

/// What File Info is about.
#[derive(Debug)]
enum Subject {
    /// Whatever plays, as it changes.
    Playing,
    /// Another file, and what was read from it so far.
    File(PathBuf, Option<Result<FileInfo, String>>),
}

/// File Info.
#[derive(Debug)]
pub struct Info {
    subject: Subject,
    pressed: Option<Hot>,
}

impl Popup {
    /// Jump to File, on the current entry.
    pub fn jump(state: &State) -> Popup {
        let search = Field { focused: true, ..Field::new("") };
        let mut jump =
            Jump { search, matches: Vec::new(), selected: 0, top: 0, pressed: None, last_press: None };
        jump.search(state);
        Popup::Jump(jump)
    }

    /// File Info about the track that plays.
    pub fn playing() -> Popup {
        Popup::Info(Info { subject: Subject::Playing, pressed: None })
    }

    /// File Info about the file at `path`, which has to be read ([`Popup::read`]).
    pub fn file(path: PathBuf) -> Popup {
        Popup::Info(Info { subject: Subject::File(path, None), pressed: None })
    }

    /// The window's title for the desktop.
    pub fn title(&self) -> &'static str {
        match self {
            Popup::Jump(_) => "Jump to File",
            Popup::Info(_) => "File Info",
        }
    }

    /// What was read from the file at `path`. Ignored when this window is about something else
    /// by now.
    pub fn read(&mut self, path: &Path, result: Result<FileInfo, String>) {
        if let Popup::Info(Info { subject: Subject::File(wanted, answer), .. }) = self {
            if wanted == path {
                *answer = Some(result);
            }
        }
    }

    /// The queue changed: searches it again and keeps the selected entry, found by its path.
    pub fn queue_changed(&mut self, before: &State, state: &State) {
        let Popup::Jump(jump) = self else { return };
        let index = jump.matches.get(jump.selected).copied();
        let path = index.and_then(|i| before.queue.get(i));
        jump.matches = find::find(state, &jump.search.value);
        let kept = path.and_then(|path| {
            let at = index.filter(|i| state.queue.get(*i) == Some(path));
            let at = at.or_else(|| state.queue.iter().position(|p| p == path))?;
            jump.matches.binary_search(&at).ok()
        });
        jump.selected = kept.unwrap_or(jump.selected).min(jump.matches.len().saturating_sub(1));
        jump.last_press = None;
        jump.reveal();
    }

    /// The window's size, in layout pixels.
    pub fn size(&self, state: &State) -> (u32, u32) {
        match self {
            Popup::Jump(_) => (jump_window::WIDTH, jump_window::HEIGHT),
            Popup::Info(info) => (info_window::WIDTH, info_window::height(&info.view(state, true))),
        }
    }

    /// Draws the window into `frame` (whose scale is kept) and says what can be pressed where.
    pub fn render(
        &self,
        frame: &mut Frame,
        skin: &Skin,
        state: &State,
        focused: bool,
    ) -> Vec<(Hot, (i32, i32, i32, i32))> {
        match self {
            Popup::Jump(jump) => jump_window::draw(frame, skin, &jump.view(state, focused)),
            Popup::Info(info) => info_window::draw(frame, skin, &info.view(state, focused)),
        }
    }

    fn hit(&self, x: i32, y: i32, skin: &Skin, state: &State) -> Option<Hot> {
        let hots = self.render(&mut Frame::new(1, 1), skin, state, true);
        hots.into_iter().find(|(_, r)| inside(*r, x, y)).map(|(h, _)| h)
    }

    fn pressed(&mut self) -> &mut Option<Hot> {
        match self {
            Popup::Jump(jump) => &mut jump.pressed,
            Popup::Info(info) => &mut info.pressed,
        }
    }

    /// The pointer went down at layout point `(x, y)`, `now` after the program's start.
    pub fn press(&mut self, x: i32, y: i32, now: Duration, skin: &Skin, state: &State) -> Reply {
        let hot = self.hit(x, y, skin, state);
        (*self.pressed()).clone_from(&hot);
        match (self, hot) {
            (_, None) if y < TITLE_BAR => Reply::Drag,
            (Popup::Jump(jump), Some(Hot::Row(row))) => {
                let again = jump.last_press.is_some_and(|(r, at)| r == row && now - at <= DOUBLE_CLICK);
                jump.last_press = Some((row, now));
                jump.selected = row;
                if again { jump.play() } else { Reply::Stay }
            }
            _ => Reply::Stay,
        }
    }

    /// The pointer went up at layout point `(x, y)`: a click completes on the button it
    /// started on.
    pub fn release(&mut self, x: i32, y: i32, skin: &Skin, state: &State) -> Reply {
        let Some(pressed) = self.pressed().take() else { return Reply::Stay };
        if self.hit(x, y, skin, state).as_ref() != Some(&pressed) {
            return Reply::Stay;
        }
        match (self, pressed) {
            (_, Hot::Close) => Reply::Close,
            (_, Hot::Button(id)) if id == "close" => Reply::Close,
            (Popup::Jump(jump), Hot::Button(id)) if id == "play" => jump.play(),
            _ => Reply::Stay,
        }
    }

    /// The wheel turned by `rows`.
    pub fn wheel(&mut self, rows: i32) {
        if let Popup::Jump(jump) = self {
            let by = usize::try_from(rows.unsigned_abs()).unwrap_or(0);
            let last = jump.max_top();
            jump.top = if rows < 0 { jump.top.saturating_sub(by) } else { (jump.top + by).min(last) };
        }
    }

    /// Text was typed.
    pub fn text(&mut self, text: &str, state: &State) {
        let Popup::Jump(jump) = self else { return };
        let room = MAX_QUERY.saturating_sub(jump.search.value.chars().count());
        let text: String = text.chars().filter(|c| !c.is_control()).take(room).collect();
        if !text.is_empty() {
            jump.search.insert(&text);
            jump.search(state);
        }
    }

    /// A key went down.
    pub fn key(&mut self, key: Key, state: &State) -> Reply {
        let jump = match self {
            Popup::Jump(jump) => jump,
            Popup::Info(_) if matches!(key, Key::Escape | Key::Enter) => return Reply::Close,
            Popup::Info(_) => return Reply::Stay,
        };
        let page = isize::try_from(jump_window::View::default().visible_rows()).unwrap_or(1);
        match key {
            Key::Escape => return Reply::Close,
            Key::Enter => return jump.play(),
            Key::Up => jump.step(-1),
            Key::Down => jump.step(1),
            Key::PageUp => jump.step(-page),
            Key::PageDown => jump.step(page),
            Key::Left => jump.search.move_caret(-1),
            Key::Right => jump.search.move_caret(1),
            Key::Home => jump.search.caret = 0,
            Key::End => jump.search.end(),
            Key::Backspace | Key::Delete => {
                let before = jump.search.value.len();
                if key == Key::Backspace {
                    jump.search.backspace()
                } else {
                    jump.search.delete()
                }
                if jump.search.value.len() != before {
                    jump.search(state);
                }
            }
        }
        Reply::Stay
    }
}

impl Jump {
    /// Searches for what was typed. The first match is selected, or the current entry while
    /// nothing is typed.
    fn search(&mut self, state: &State) {
        self.matches = find::find(state, &self.search.value);
        let current = state.index.filter(|_| self.search.value.trim().is_empty());
        self.selected = current.and_then(|i| self.matches.binary_search(&i).ok()).unwrap_or(0);
        self.top = 0;
        self.last_press = None;
        self.reveal();
    }

    fn play(&self) -> Reply {
        self.matches.get(self.selected).map_or(Reply::Stay, |i| Reply::Play(Command::PlayIndex(*i)))
    }

    fn step(&mut self, rows: isize) {
        let last = self.matches.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(rows).min(last);
        self.reveal();
    }

    fn max_top(&self) -> usize {
        self.matches.len().saturating_sub(jump_window::View::default().visible_rows())
    }

    /// Scrolls so the selected match is visible.
    fn reveal(&mut self) {
        let rows = jump_window::View::default().visible_rows();
        self.top = self.top.min(self.selected).max((self.selected + 1).saturating_sub(rows));
        self.top = self.top.min(self.max_top());
    }

    fn view(&self, state: &State, focused: bool) -> jump_window::View {
        let visible = jump_window::View::default().visible_rows();
        let shown = self.top..self.top + visible;
        let row = |(n, i): (usize, &usize)| jump_window::Row {
            // Only the rows on screen need their text.
            text: if shown.contains(&n) {
                format!("{}. {}", i + 1, find::label(state, *i).unwrap_or_default())
            } else {
                String::new()
            },
            current: state.index == Some(*i),
        };
        jump_window::View {
            focused,
            search: self.search.clone(),
            rows: self.matches.iter().enumerate().map(row).collect(),
            selected: (!self.matches.is_empty()).then_some(self.selected),
            top: self.top,
            status: format!("{} of {}", self.matches.len(), state.queue.len()),
            pressed: self.pressed.clone(),
        }
    }
}

impl Info {
    fn view(&self, state: &State, focused: bool) -> info_window::View {
        let view = info_window::View { focused, pressed: self.pressed.clone(), ..Default::default() };
        let of = |info: FileInfo| info_window::View {
            heading: info.heading,
            rows: info.rows.into_iter().map(|(l, v)| (l.to_owned(), v)).collect(),
            place: info.path.display().to_string(),
            ..view.clone()
        };
        let plain = |heading: String, place: String| info_window::View { heading, place, ..view.clone() };
        match &self.subject {
            Subject::Playing => FileInfo::playing(state)
                .map_or_else(|| plain("Nothing is playing".to_owned(), String::new()), of),
            Subject::File(_, Some(Ok(info))) => of(info.clone()),
            Subject::File(path, None) => plain("Reading...".to_owned(), path.display().to_string()),
            Subject::File(path, Some(Err(error))) => info_window::View {
                rows: vec![("Error".to_owned(), error.clone())],
                ..plain("Can't read this file".to_owned(), path.display().to_string())
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(names: &[&str]) -> State {
        let mut state = State::default();
        state.queue = names.iter().map(|n| format!("/music/{n}.flac").into()).collect();
        state.index = Some(1);
        state
    }

    fn typed(popup: &mut Popup, state: &State, text: &str) {
        for c in text.chars() {
            popup.text(&c.to_string(), state);
        }
    }

    fn play(index: usize) -> Reply {
        Reply::Play(Command::PlayIndex(index))
    }

    /// The middle of what `hot` covers.
    fn at(popup: &Popup, state: &State, hot: &Hot) -> (i32, i32) {
        let hots = popup.render(&mut Frame::new(1, 1), &Skin::default_skin(), state, true);
        let (_, r) = hots.into_iter().find(|(h, _)| h == hot).unwrap();
        (r.0 + r.2 / 2, r.1 + r.3 / 2)
    }

    #[test]
    fn typing_searches_and_enter_plays() {
        let state = queue(&["Blue Train", "Moment's Notice", "Lazy Bird", "Blue in Green"]);
        let mut p = Popup::jump(&state);
        // It opens on the current entry.
        assert_eq!(p.key(Key::Enter, &state), play(1));
        typed(&mut p, &state, "blue");
        assert_eq!(p.key(Key::Enter, &state), play(0));
        p.key(Key::Down, &state);
        p.key(Key::PageDown, &state);
        assert_eq!(p.key(Key::Enter, &state), play(3));
        typed(&mut p, &state, " tr\n");
        assert_eq!(p.key(Key::Enter, &state), play(0));
        typed(&mut p, &state, "x");
        assert_eq!(p.key(Key::Enter, &state), Reply::Stay, "no match");
        for _ in 0..20 {
            p.key(Key::Backspace, &state);
        }
        assert_eq!(p.key(Key::Enter, &state), play(1));
        assert_eq!(p.key(Key::Escape, &state), Reply::Close);
    }

    #[test]
    fn the_mouse_selects_plays_moves_and_closes() {
        let skin = Skin::default_skin();
        let state = queue(&["a", "b", "c"]);
        let mut p = Popup::jump(&state);
        let ms = Duration::from_millis;
        let (x, y) = at(&p, &state, &Hot::Row(2));
        assert_eq!(p.press(x, y, ms(1000), &skin, &state), Reply::Stay);
        assert_eq!(p.press(x, y, ms(2000), &skin, &state), Reply::Stay, "too slow for a double click");
        assert_eq!(p.press(x, y, ms(2200), &skin, &state), play(2));
        let (x, y) = at(&p, &state, &Hot::Button("play".into()));
        p.press(x, y, ms(3000), &skin, &state);
        assert_eq!(p.release(0, 100, &skin, &state), Reply::Stay, "released elsewhere");
        p.press(x, y, ms(3000), &skin, &state);
        assert_eq!(p.release(x, y, &skin, &state), play(2));
        assert_eq!(p.press(60, 5, ms(4000), &skin, &state), Reply::Drag);
        for hot in [Hot::Close, Hot::Button("close".into())] {
            let (x, y) = at(&p, &state, &hot);
            p.press(x, y, ms(5000), &skin, &state);
            assert_eq!(p.release(x, y, &skin, &state), Reply::Close);
        }
    }

    #[test]
    fn a_long_list_scrolls_to_the_selection() {
        let names: Vec<String> = (0..60).map(|i| format!("song {i}")).collect();
        let mut state = queue(&names.iter().map(String::as_str).collect::<Vec<_>>());
        state.index = Some(50);
        let mut p = Popup::jump(&state);
        at(&p, &state, &Hot::Row(50));
        p.wheel(-1000);
        at(&p, &state, &Hot::Row(0));
        p.wheel(1000);
        at(&p, &state, &Hot::Row(59));
        p.key(Key::Up, &state);
        at(&p, &state, &Hot::Row(49));
    }

    #[test]
    fn the_selection_follows_its_entry_when_the_queue_changes() {
        let before = queue(&["a", "b", "c"]);
        let mut p = Popup::jump(&before);
        let after = queue(&["x", "y", "b", "c"]);
        p.queue_changed(&before, &after);
        assert_eq!(p.key(Key::Enter, &after), play(2));
        let gone = queue(&[]);
        p.queue_changed(&after, &gone);
        assert_eq!(p.key(Key::Enter, &gone), Reply::Stay);
        p.render(&mut Frame::new(1, 1), &Skin::default_skin(), &gone, false);
    }

    #[test]
    fn info_shows_the_answer_for_its_own_file_only() {
        let state = queue(&["a"]);
        let heading = |p: &Popup| match p {
            Popup::Info(info) => info.view(&state, true).heading,
            Popup::Jump(_) => String::new(),
        };
        assert_eq!(heading(&Popup::playing()), "Nothing is playing");
        let mut p = Popup::file("/music/a.flac".into());
        assert_eq!(heading(&p), "Reading...");
        p.read(Path::new("/music/b.flac"), Err("late".into()));
        assert_eq!(heading(&p), "Reading...");
        p.read(Path::new("/music/a.flac"), Err("no such file".into()));
        assert_eq!(heading(&p), "Can't read this file");
        assert_eq!(p.key(Key::Up, &state), Reply::Stay);
        assert_eq!(p.key(Key::Enter, &state), Reply::Close);
    }
}
