//! Crossterm paint and input. A full redraw of the frame's lines: no diff, no cursor query,
//! no keyboard-enhancement query.

use std::io::{self, IsTerminal, Write as _};
use std::time::Duration;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use crossterm::style::{Attribute, Print, SetAttribute};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};
use dsdamp_control::{Event as PlayerEvent, Session};
use dsdamp_media as media;
use std::process::ExitCode;
use std::sync::mpsc::Receiver;

use super::model::{Order, Ui};
use super::view::{self, Pointer};

/// Runs the terminal UI on `session` until quit. The caller has already opened files.
pub(crate) fn run(session: &Session) -> Result<ExitCode, Box<dyn std::error::Error>> {
    if !io::stdout().is_terminal() {
        return Err("the terminal UI needs a terminal".into());
    }
    let _raw = RawTerm::enter()?;
    let events = session.subscribe();
    let (_media, asked) = media_controls(session);
    let mut ui = Ui::default();
    let mut size = terminal::size()?;
    let mut clear = true;
    loop {
        for action in asked.try_iter() {
            match action {
                media::Action::Send(command) => session.send(command)?,
                media::Action::Quit => return Ok(ExitCode::SUCCESS),
                _ => {}
            }
        }
        let state = take_state(session, &events, &mut ui);
        let vis = session.visualiser();
        let frame = view::draw(&mut ui, &state, &vis, size.0, size.1);
        paint(&frame, clear)?;
        clear = false;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        match event::read()? {
            Event::Resize(w, h) => {
                size = (w, h);
                clear = true;
            }
            Event::Key(key) => {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                if let Some(ch) = typed(key.code, key.modifiers).filter(|_| ui.typing()) {
                    ui.on_char(&state, ch);
                } else if let Some(token) = token(key.code, key.modifiers) {
                    if let Some(order) = ui.on_key(&state, &token)? {
                        if apply(session, order)? {
                            return Ok(ExitCode::SUCCESS);
                        }
                    }
                }
            }
            Event::Mouse(mouse) => {
                if let Some(pointer) = pointer(&mouse) {
                    if let Some(order) = view::on_pointer(&mut ui, &state, &frame, pointer) {
                        if apply(session, order)? {
                            return Ok(ExitCode::SUCCESS);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Media keys and "now playing" on the desktop, and what they ask for. The terminal does
/// without them where they can't start.
fn media_controls(session: &Session) -> (Option<media::Controls>, Receiver<media::Action>) {
    let player = media::Player {
        name: "dsdamp-cli",
        identity: "dsdamp (terminal)",
        desktop_entry: None,
        can_raise: false,
    };
    let (tx, asked) = std::sync::mpsc::channel();
    let events = session.subscribe();
    let act = move |action| {
        // The terminal UI has just closed: nobody is left to tell.
        let _ = tx.send(action);
    };
    (media::Controls::start(player, session.state(), events, act).ok(), asked)
}

fn take_state(session: &Session, events: &Receiver<PlayerEvent>, ui: &mut Ui) -> dsdamp_control::State {
    while let Ok(event) = events.try_recv() {
        match event {
            PlayerEvent::TrackFailed { path, error } => {
                ui.message = format!("skipped {}: {error}", path.display());
            }
            PlayerEvent::OutputLost { error } => ui.message = error,
            PlayerEvent::OutputSwitchFailed { error, .. } => {
                ui.message = format!("can't change the output: {error}");
            }
            PlayerEvent::QueueEnded if ui.message.is_empty() => {
                ui.message = "end of queue".to_string();
            }
            _ => {}
        }
    }
    session.state()
}

fn apply(session: &Session, order: Order) -> Result<bool, Box<dyn std::error::Error>> {
    match order {
        Order::Quit => Ok(true),
        Order::Send(command) => {
            session.send(command)?;
            Ok(false)
        }
    }
}

fn paint(frame: &view::Frame, clear: bool) -> io::Result<()> {
    let mut out = io::stdout();
    if clear {
        queue!(out, Clear(ClearType::All))?;
    }
    for (row, line) in frame.lines.iter().enumerate() {
        queue!(out, crossterm::cursor::MoveTo(0, u16_from(row)), Print(line))?;
    }
    if let Some(row) = frame.cursor_line {
        if let Some(line) = frame.lines.get(usize::from(row)) {
            queue!(
                out,
                crossterm::cursor::MoveTo(0, row),
                SetAttribute(Attribute::Reverse),
                Print(line),
                SetAttribute(Attribute::Reset),
            )?;
        }
    }
    out.flush()
}

fn pointer(mouse: &MouseEvent) -> Option<Pointer> {
    Some(match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => Pointer::Down(mouse.column, mouse.row),
        MouseEventKind::Drag(MouseButton::Left) => Pointer::Drag(mouse.column, mouse.row),
        MouseEventKind::Up(MouseButton::Left) => Pointer::Up,
        MouseEventKind::ScrollUp => Pointer::Scroll(-3),
        MouseEventKind::ScrollDown => Pointer::Scroll(3),
        _ => return None,
    })
}

/// The character a key types. Ctrl or Alt alone make it a shortcut; both together are how
/// Windows reports AltGr.
fn typed(code: KeyCode, mods: KeyModifiers) -> Option<char> {
    let KeyCode::Char(ch) = code else { return None };
    (mods.contains(KeyModifiers::CONTROL) == mods.contains(KeyModifiers::ALT)).then_some(ch)
}

/// The keymap token for a key, or `None` when the keymap has no such key.
pub(crate) fn token(code: KeyCode, mods: KeyModifiers) -> Option<String> {
    match code {
        KeyCode::Char(ch) => Some(char_token(ch, mods)),
        KeyCode::Enter => Some(modified("enter", mods)),
        KeyCode::Esc => Some(modified("esc", mods)),
        KeyCode::Backspace => Some(modified("backspace", mods)),
        KeyCode::Delete => Some(modified("delete", mods)),
        KeyCode::Insert => Some(modified("insert", mods)),
        KeyCode::Up => Some(modified("up", mods)),
        KeyCode::Down => Some(modified("down", mods)),
        KeyCode::Left => Some(modified("left", mods)),
        KeyCode::Right => Some(modified("right", mods)),
        KeyCode::F(n) => Some(modified(&format!("f{n}"), mods)),
        _ => None,
    }
}

fn char_token(ch: char, mods: KeyModifiers) -> String {
    let mut parts = Vec::new();
    if mods.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl");
    }
    let letter = ch.is_ascii_alphabetic();
    if letter && (mods.contains(KeyModifiers::SHIFT) || ch.is_ascii_uppercase()) {
        parts.push("shift");
    }
    if mods.contains(KeyModifiers::ALT) {
        parts.push("alt");
    }
    let base = if ch == ' ' {
        "space".to_string()
    } else if letter {
        ch.to_ascii_lowercase().to_string()
    } else {
        ch.to_string()
    };
    parts.push(&base);
    parts.join("+")
}

fn modified(base: &str, mods: KeyModifiers) -> String {
    let mut parts = Vec::new();
    if mods.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl");
    }
    if mods.contains(KeyModifiers::SHIFT) {
        parts.push("shift");
    }
    if mods.contains(KeyModifiers::ALT) {
        parts.push("alt");
    }
    parts.push(base);
    parts.join("+")
}

fn u16_from(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

struct RawTerm;

impl RawTerm {
    fn enter() -> io::Result<RawTerm> {
        enable_raw_mode_checked()?;
        Ok(RawTerm)
    }
}

fn enable_raw_mode_checked() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    if let Err(err) = execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, Hide) {
        let _ = terminal::disable_raw_mode();
        return Err(err);
    }
    Ok(())
}

impl Drop for RawTerm {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = execute!(out, DisableMouseCapture, LeaveAlternateScreen, Show);
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyModifiers};

    use super::{token, typed};

    #[test]
    fn keys_become_keymap_tokens() {
        let none = KeyModifiers::empty();
        assert_eq!(token(KeyCode::Char('q'), none).as_deref(), Some("q"));
        assert_eq!(token(KeyCode::Char('Q'), none).as_deref(), Some("shift+q"));
        assert_eq!(token(KeyCode::Char('l'), KeyModifiers::SHIFT).as_deref(), Some("shift+l"));
        assert_eq!(token(KeyCode::Char('c'), KeyModifiers::CONTROL).as_deref(), Some("ctrl+c"));
        assert_eq!(
            token(KeyCode::Char('z'), KeyModifiers::CONTROL | KeyModifiers::SHIFT).as_deref(),
            Some("ctrl+shift+z")
        );
        assert_eq!(token(KeyCode::Char(' '), KeyModifiers::CONTROL).as_deref(), Some("ctrl+space"));
        assert_eq!(token(KeyCode::Char('?'), KeyModifiers::SHIFT).as_deref(), Some("?"));
        assert_eq!(token(KeyCode::Left, KeyModifiers::CONTROL).as_deref(), Some("ctrl+left"));
        assert_eq!(token(KeyCode::F(1), none).as_deref(), Some("f1"));
        assert_eq!(token(KeyCode::F(10), none).as_deref(), Some("f10"));
        assert_eq!(token(KeyCode::Up, none).as_deref(), Some("up"));
        assert_eq!(token(KeyCode::Backspace, none).as_deref(), Some("backspace"));
        assert_eq!(token(KeyCode::Esc, none).as_deref(), Some("esc"));
    }

    #[test]
    fn a_text_field_takes_characters_and_not_shortcuts() {
        let none = KeyModifiers::empty();
        assert_eq!(typed(KeyCode::Char(' '), none), Some(' '));
        assert_eq!(typed(KeyCode::Char('Q'), KeyModifiers::SHIFT), Some('Q'));
        assert_eq!(typed(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT), Some('@'));
        assert_eq!(typed(KeyCode::Char('c'), KeyModifiers::CONTROL), None);
        assert_eq!(typed(KeyCode::Char('f'), KeyModifiers::ALT), None);
        assert_eq!(typed(KeyCode::Enter, none), None);
    }
}
