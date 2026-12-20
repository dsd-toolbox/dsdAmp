//! The classic windows, stacked and docked in one OS window: what they show and what a click
//! on them does. No window system here, so all of it runs in tests.
//!
//! The core's [`State`] comes in, [`Action`]s go out: a [`Command`] for the core, or window
//! chrome for the OS window (move, minimise, close). Window chrome (which windows are open,
//! windowshade) stays here and never goes into the control API (AGENTS.md).

use std::collections::BTreeSet;
use std::time::Duration;

use dsdamp_control::{Command, Event, State, Status, TrackInfo};
use dsdamp_skin::{Frame, Skin, eq_window, main_window, playlist_window};

/// The marquee's scroll speed, in pixels per second.
const SCROLL_PX_PER_S: f64 = 28.0;

/// How long a message replaces the title.
const MESSAGE_TIME: Duration = Duration::from_secs(4);

/// One of the classic windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The main window.
    Main,
    /// The equalizer.
    Eq,
    /// The playlist editor.
    Playlist,
}

/// What the OS window or the core should do after an input.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Send this to the core.
    Send(Command),
    /// Start moving the OS window with the pointer.
    DragWindow,
    /// Minimise the OS window.
    Minimize,
    /// Quit.
    Close,
    /// The OS window's size changed (open, closed or shaded windows).
    Resize,
}

/// A press in progress: where it started.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Main(main_window::Control),
    Eq(eq_window::Control),
    Playlist(playlist_window::Control),
}

/// The state of the classic windows.
#[derive(Debug)]
pub struct Ui {
    skin: Skin,
    state: State,
    position: Duration,
    show_eq: bool,
    show_playlist: bool,
    main_shade: bool,
    eq_shade: bool,
    playlist_shade: bool,
    focused: bool,
    press: Option<Press>,
    /// The position slider while it is dragged, 0..1.
    seeking: Option<f32>,
    selected: Option<usize>,
    playlist_top: usize,
    marquee: f64,
    message: Option<(String, Duration)>,
}

impl Ui {
    /// The windows drawn with `skin`, showing `state`.
    pub fn new(skin: Skin, state: State) -> Ui {
        Ui {
            skin,
            state,
            position: Duration::ZERO,
            show_eq: true,
            show_playlist: true,
            main_shade: false,
            eq_shade: false,
            playlist_shade: false,
            focused: true,
            press: None,
            seeking: None,
            selected: None,
            playlist_top: 0,
            marquee: 0.0,
            message: None,
        }
    }

    /// The open windows, top to bottom: which, where (y) and how tall.
    fn parts(&self) -> Vec<(Part, i32, u32)> {
        let mut out = Vec::new();
        let mut y = 0;
        let mut push = |part: Part, h: u32| {
            out.push((part, y, h));
            y += i32::try_from(h).unwrap_or(0);
        };
        push(Part::Main, if self.main_shade { main_window::SHADE_HEIGHT } else { main_window::HEIGHT });
        if self.show_eq {
            push(Part::Eq, if self.eq_shade { eq_window::SHADE_HEIGHT } else { eq_window::HEIGHT });
        }
        if self.show_playlist {
            push(Part::Playlist, self.playlist_view().size().1);
        }
        out
    }

    /// The size of all open windows, in layout pixels (1x).
    pub fn size(&self) -> (u32, u32) {
        let h = self.parts().iter().map(|(_, _, h)| *h).sum();
        (main_window::WIDTH, h)
    }

    /// The window part under layout point `(x, y)`, and the point inside it.
    fn at(&self, x: i32, y: i32) -> Option<(Part, i32, i32)> {
        self.parts().into_iter().find_map(|(part, top, h)| {
            let h = i32::try_from(h).ok()?;
            (y >= top && y < top + h).then_some((part, x, y - top))
        })
    }

    fn duration(&self) -> Option<Duration> {
        self.state.track.as_ref().map(TrackInfo::duration)
    }

    fn title(&self) -> String {
        let Some(t) = &self.state.track else { return String::new() };
        let n = self.state.index.map_or(String::new(), |i| format!("{}. ", i + 1));
        format!("{n}{} ({})", t.title, clock(t.duration()))
    }

    fn main_view(&self) -> main_window::View {
        let track = self.state.track.as_ref();
        main_window::View {
            state: match self.state.status {
                Status::Playing => main_window::PlayState::Playing,
                Status::Paused => main_window::PlayState::Paused,
                _ => main_window::PlayState::Stopped,
            },
            elapsed: self.position.as_secs_f64(),
            duration: self.duration().map(|d| d.as_secs_f64()),
            title: self.title(),
            scroll: self.marquee as i32,
            message: self.message.as_ref().map(|(m, _)| m.clone()),
            // The PCM rate the core delivers, as Winamp's two kHz digits show it.
            khz: track.map(|t| (t.rate / 1000).min(99)),
            stereo: track.map(|t| t.channels >= 2),
            seeking: self.seeking,
            eq_open: self.show_eq,
            playlist_open: self.show_playlist,
            focused: self.focused,
            shade: self.main_shade,
            pressed: match self.press {
                Some(Press::Main(c)) => Some(c),
                _ => None,
            },
            blink_on: true,
            ..Default::default()
        }
    }

    fn eq_view(&self) -> eq_window::View {
        eq_window::View {
            focused: self.focused,
            shade: self.eq_shade,
            pressed: match self.press {
                Some(Press::Eq(c)) => Some(c),
                _ => None,
            },
            ..Default::default()
        }
    }

    fn playlist_view(&self) -> playlist_window::View {
        let tracks = self
            .state
            .queue
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = p
                    .file_stem()
                    .map_or_else(|| p.display().to_string(), |s| s.to_string_lossy().into_owned());
                playlist_window::Track { title: format!("{}. {name}", i + 1), length: String::new() }
            })
            .collect();
        let mut v = playlist_window::View {
            width: playlist_window::MIN_WIDTH,
            height: 232,
            tracks,
            current: self.state.index,
            selected: self.selected.into_iter().collect::<BTreeSet<_>>(),
            top: self.playlist_top,
            focused: self.focused,
            shade: self.playlist_shade,
            pressed: match self.press {
                Some(Press::Playlist(c)) => Some(c),
                _ => None,
            },
            mini_time: clock(self.position),
            ..Default::default()
        };
        v.top = v.top.min(v.max_top());
        v
    }

    /// Draws every open window into `frame` (whose scale is kept).
    pub fn render(&self, frame: &mut Frame) {
        let (w, h) = self.size();
        frame.resize(w, h);
        for (part, y, ph) in self.parts() {
            let mut sub = Frame::new_like(frame, w, ph);
            match part {
                Part::Main => main_window::draw(&mut sub, &self.skin, &self.main_view()),
                Part::Eq => eq_window::draw(&mut sub, &self.skin, &self.eq_view()),
                Part::Playlist => playlist_window::draw(&mut sub, &self.skin, &self.playlist_view()),
            }
            let (sw, sh) = sub.layout_size();
            let (sw, sh) = (i32::try_from(sw).unwrap_or(0), i32::try_from(sh).unwrap_or(0));
            frame.copy_from(&sub, 0, 0, sw, sh, 0, y);
        }
    }

    /// The core's news.
    pub fn event(&mut self, event: Event) {
        match event {
            Event::State(s) => {
                if s.index != self.state.index {
                    self.marquee = 0.0;
                }
                self.position = s.position;
                self.state = s;
            }
            Event::Position(p) => self.position = p,
            Event::TrackFailed { path, error } => {
                let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                self.say(format!("CAN'T PLAY {name}: {error}"));
            }
            Event::QueueEnded => {}
            _ => {}
        }
    }

    /// Time passed: scrolls the title and ages the message. Returns whether to redraw.
    pub fn tick(&mut self, dt: Duration) -> bool {
        let mut redraw = false;
        if let Some((_, left)) = &mut self.message {
            *left = left.saturating_sub(dt);
            if left.is_zero() {
                self.message = None;
            }
            redraw = true;
        }
        if self.state.status == Status::Playing {
            self.marquee += dt.as_secs_f64() * SCROLL_PX_PER_S;
            redraw = true;
        }
        redraw
    }

    /// Shows `text` in the title for a few seconds.
    pub fn say(&mut self, text: String) {
        self.message = Some((text, MESSAGE_TIME));
    }

    /// The OS window gained or lost focus.
    pub fn focus(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// The pointer went down at layout point `(x, y)`.
    pub fn press(&mut self, x: i32, y: i32) -> Vec<Action> {
        let Some((part, x, y)) = self.at(x, y) else { return Vec::new() };
        self.press = match part {
            Part::Main => main_window::hit(x, y, self.main_shade).map(Press::Main),
            Part::Eq => eq_window::hit(x, y, self.eq_shade).map(Press::Eq),
            Part::Playlist => playlist_window::hit(&self.playlist_view(), x, y).map(Press::Playlist),
        };
        match self.press {
            Some(
                Press::Main(main_window::Control::TitleBar)
                | Press::Eq(eq_window::Control::TitleBar)
                | Press::Playlist(playlist_window::Control::TitleBar),
            ) => {
                self.press = None;
                vec![Action::DragWindow]
            }
            Some(Press::Main(main_window::Control::Position)) if self.duration().is_some() => {
                self.seeking = Some(main_window::position_at(x, self.main_shade));
                Vec::new()
            }
            Some(Press::Playlist(playlist_window::Control::Track(i))) => {
                self.selected = Some(i);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The pointer moved to layout point `(x, y)` with the button down.
    pub fn drag(&mut self, x: i32, _y: i32) {
        if self.seeking.is_some() {
            self.seeking = Some(main_window::position_at(x, self.main_shade));
        }
    }

    /// The pointer went up at layout point `(x, y)`: a click completes on the control it
    /// started on.
    pub fn release(&mut self, x: i32, y: i32) -> Vec<Action> {
        let press = self.press.take();
        if let Some(frac) = self.seeking.take() {
            let to = self.duration().map(|d| d.mul_f64(f64::from(frac.clamp(0.0, 1.0))));
            return to.map(|to| vec![Action::Send(Command::Seek(to))]).unwrap_or_default();
        }
        let here = self.at(x, y).and_then(|(part, x, y)| match part {
            Part::Main => main_window::hit(x, y, self.main_shade).map(Press::Main),
            Part::Eq => eq_window::hit(x, y, self.eq_shade).map(Press::Eq),
            Part::Playlist => playlist_window::hit(&self.playlist_view(), x, y).map(Press::Playlist),
        });
        match press {
            Some(p) if Some(p) == here => self.click(p),
            _ => Vec::new(),
        }
    }

    fn click(&mut self, p: Press) -> Vec<Action> {
        use main_window::Control as M;
        use playlist_window::{Control as P, Mini};
        let send = |c: Command| vec![Action::Send(c)];
        match p {
            Press::Main(M::Play) | Press::Playlist(P::Mini(Mini::Play)) => send(Command::Play),
            Press::Main(M::Pause) | Press::Playlist(P::Mini(Mini::Pause)) => send(Command::TogglePause),
            Press::Main(M::Stop) | Press::Playlist(P::Mini(Mini::Stop)) => send(Command::Stop),
            Press::Main(M::Next) | Press::Playlist(P::Mini(Mini::Next)) => send(Command::Next),
            Press::Main(M::Previous) | Press::Playlist(P::Mini(Mini::Previous)) => send(Command::Previous),
            Press::Main(M::Eject) | Press::Playlist(P::Mini(Mini::Eject)) => {
                self.say("DROP FILES ON THE WINDOW TO PLAY THEM".into());
                Vec::new()
            }
            Press::Main(M::Close) => vec![Action::Close],
            Press::Main(M::Minimize) => vec![Action::Minimize],
            Press::Main(M::Shade) => {
                self.main_shade = !self.main_shade;
                vec![Action::Resize]
            }
            Press::Main(M::Equalizer) | Press::Eq(eq_window::Control::Close) => {
                self.show_eq = !self.show_eq;
                vec![Action::Resize]
            }
            Press::Main(M::Playlist) | Press::Playlist(P::Close) => {
                self.show_playlist = !self.show_playlist;
                vec![Action::Resize]
            }
            Press::Eq(eq_window::Control::Shade) => {
                self.eq_shade = !self.eq_shade;
                vec![Action::Resize]
            }
            Press::Playlist(P::Shade) => {
                self.playlist_shade = !self.playlist_shade;
                vec![Action::Resize]
            }
            Press::Main(M::Volume | M::Balance | M::Shuffle | M::Repeat)
            | Press::Eq(
                eq_window::Control::On
                | eq_window::Control::Auto
                | eq_window::Control::Presets
                | eq_window::Control::Preamp
                | eq_window::Control::Band(_)
                | eq_window::Control::Volume
                | eq_window::Control::Balance,
            ) => {
                self.say("NOT IN THE CONTROL API YET".into());
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The mouse wheel over the windows: scrolls the playlist by `rows`.
    pub fn wheel(&mut self, rows: i32) {
        let v = self.playlist_view();
        let top = i64::try_from(v.top).unwrap_or(0) + i64::from(rows);
        self.playlist_top = usize::try_from(top.max(0)).unwrap_or(0).min(v.max_top());
    }

    /// Files dropped on the window: they replace the queue.
    pub fn drop_files(&mut self, files: Vec<std::path::PathBuf>) -> Vec<Action> {
        if files.is_empty() { Vec::new() } else { vec![Action::Send(Command::Open(files))] }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> Ui {
        Ui::new(Skin::default_skin(), State::default())
    }

    fn click(ui: &mut Ui, x: i32, y: i32) -> Vec<Action> {
        let mut a = ui.press(x, y);
        a.extend(ui.release(x, y));
        a
    }

    #[test]
    fn transport_buttons_send_commands() {
        let mut ui = ui();
        // The main window's transport row (Winamp 2 layout): previous at x 16, play 39,
        // pause 62, stop 85, next 108; y 88 to 106.
        assert_eq!(click(&mut ui, 20, 95), vec![Action::Send(Command::Previous)]);
        assert_eq!(click(&mut ui, 45, 95), vec![Action::Send(Command::Play)]);
        assert_eq!(click(&mut ui, 68, 95), vec![Action::Send(Command::TogglePause)]);
        assert_eq!(click(&mut ui, 90, 95), vec![Action::Send(Command::Stop)]);
        assert_eq!(click(&mut ui, 112, 95), vec![Action::Send(Command::Next)]);
    }

    #[test]
    fn a_click_needs_press_and_release_on_the_same_control() {
        let mut ui = ui();
        assert!(ui.press(45, 95).is_empty());
        assert!(ui.release(90, 95).is_empty());
    }

    #[test]
    fn title_bar_drags_and_windows_toggle() {
        let mut ui = ui();
        assert_eq!(ui.press(100, 5), vec![Action::DragWindow]);
        assert_eq!(ui.size(), (275, 116 + 116 + 232));
        // EQ and PL buttons beside the balance slider.
        assert_eq!(click(&mut ui, 222, 61), vec![Action::Resize]);
        assert_eq!(ui.size().1, 116 + 232);
        assert_eq!(click(&mut ui, 245, 61), vec![Action::Resize]);
        assert_eq!(ui.size().1, 116);
    }

    #[test]
    fn dropped_files_open_and_render_never_panics() {
        let mut ui = ui();
        let files = vec!["/music/a.dsf".into(), "/music/b.flac".into()];
        assert_eq!(ui.drop_files(files.clone()), vec![Action::Send(Command::Open(files.clone()))]);
        let mut state = State::default();
        (state.queue, state.index, state.status) = (files, Some(1), Status::Playing);
        ui.event(Event::State(state));
        assert!(ui.tick(Duration::from_millis(100)));
        ui.wheel(3);
        let mut f = Frame::new(1, 1);
        f.set_scale(2);
        ui.render(&mut f);
        assert_eq!((f.width, f.height), (550, 2 * (116 + 116 + 232)));
    }

    #[test]
    fn seeking_waits_for_the_release_and_needs_a_track() {
        let mut ui = ui();
        // No track: the position bar does nothing.
        assert!(click(&mut ui, 100, 75).is_empty());
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
        assert_eq!(clock(Duration::from_secs(5000)), "1:23:20");
    }
}
